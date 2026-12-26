//! The walks of a program found from its code, by data flow from the node test
//! (`VICTORY_RT_AUTO`, [`super::auto`]). What it proposes is checked and substituted as the
//! table's sites are ([`super::check_all`]); it never guesses: anything it does not know is
//! refused with the walk and the reason, and a program is substituted only when every one
//! of its walks is read.
//!
//! - **The walk**: the outermost of the innermost loops around its node tests; E is its
//!   header, X the nearest block all its exits reach.
//! - **The ray** is what the node test names, held in the same registers at E.
//! - **The structure view** is what the walk's root load takes its address from: the root
//!   (header +48) is loaded before the walk and flows into the node address.
//! - **The settings** ([`settings`]): cull, opacity and accept-first as the walk builds its
//!   word of flags, the mask from the compare of the instance's word, t min and the cap.
//!   Every compare of the walk that reads the ray's settings or the triangle test's result
//!   must be one of the known forms: a form not known refuses the program.
//! - **The results** ([`results`]): the registers the analysis of lanes finds read after X,
//!   the loads of the hit's fields, and, where the walk runs title code for a non-opaque
//!   candidate, that code's bounds, commit, candidate registers and loads.

mod candidates;
mod facing;
pub(super) mod filled;
mod flow;
pub(super) mod hostdata;
mod leaves;
mod opacity;
mod results;
mod scratch;
mod settings;

use std::collections::{BTreeMap, HashSet};

use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{Inst, Program, Reg, Value};

use super::{Cap, Flags, Mask, Site, Tmin, View};
use flow::{Def, Flow, srcs, src_values};

/// A walk as the loops show it.
struct Walk {
    /// E: the header of the walk's loop.
    header: usize,
    /// X: where the walk leaves to.
    exit: usize,
    /// W: the blocks reached from E without passing X.
    blocks: Vec<bool>,
    /// The node tests in W, the one of the outer loop first.
    tests: Vec<(usize, usize)>,
}

/// One walk with what every part of the recogniser asks of it.
struct Walked<'f, 'p> {
    f: &'f Flow<'p>,
    walk: Walk,
    /// The offset E.
    entry: usize,
    /// The test whose result is a triangle's: the walk's own (64-bit form) or the bottom
    /// level's.
    triangle: (usize, usize),
    /// The ray as the node test names it: t max, origin, direction.
    ray: [u8; 7],
    /// The values the t max register holds on the way into the walk.
    entering: HashSet<Value>,
}

impl<'p> Walked<'_, 'p> {
    fn refuse<T>(&self, why: impl std::fmt::Display) -> Result<T, String> {
        Err(format!("walk at {:#x}: {why}", self.entry))
    }

    fn inside(&self, b: usize) -> bool {
        self.walk.blocks[b]
    }

    /// The instructions of W in code order, with their places.
    fn insts(&self) -> Vec<((usize, usize), &'p Inst)> {
        let p = self.f.p;
        let mut out: Vec<_> = p
            .blocks
            .iter()
            .enumerate()
            .filter(|(b, _)| self.inside(*b))
            .flat_map(|(b, block)| block.insts.iter().enumerate().map(move |(i, inst)| ((b, i), inst)))
            .collect();
        out.sort_by_key(|(at, inst)| (inst.machine.offset, *at));
        out
    }

    /// The channel of the triangle test's result `v` is (0: the numerator of t, 1: the
    /// denominator, 2 and 3: the numerators of I and J).
    fn triangle_channel(&self, v: Value) -> Option<usize> {
        let (b, i, inst) = self.f.writer(v)?;
        ((b, i) == self.triangle).then(|| inst.writes.iter().position(|w| w.1 == v)).flatten()
    }

    /// Whether every value `v` can be a copy of satisfies `is` (values from before the
    /// program aside), and one does.
    fn all_copies(&self, v: Value, is: impl Fn(Value) -> bool) -> bool {
        let mut any = false;
        for c in self.f.copies(v, false) {
            if self.f.def(c) == Def::Entry {
                continue;
            }
            if !is(c) {
                return false;
            }
            any = true;
        }
        any
    }

    /// The one channel of the triangle test `v` can be a copy of. A register another path
    /// of the walk also uses (a box node's, an instance's) holds that path's value too, in
    /// lanes that do not come here: those copies are let be.
    fn channel(&self, v: Value) -> Option<usize> {
        let mut found = None;
        for c in self.f.copies(v, false) {
            if let Some(channel) = self.triangle_channel(c) {
                if found.is_some_and(|f| f != channel) {
                    return None;
                }
                found = Some(channel);
            }
        }
        found
    }

    /// `rcp` of the triangle test's denominator.
    fn reciprocal(&self, v: Value) -> bool {
        self.f.copies(v, false).iter().any(|&c| {
            self.f.writer(c).is_some_and(|(_, _, i)| {
                i.name() == "v_rcp_f32" && src_values(i, 0).first().is_some_and(|&a| self.channel(a) == Some(1))
            })
        })
    }

    /// The numerator's channel where `v` is a numerator of the triangle test over its
    /// denominator: t (0), I (2), J (3).
    fn quotient(&self, v: Value) -> Option<usize> {
        let mut found = None;
        for c in self.f.copies(v, false) {
            if self.f.def(c) == Def::Entry {
                continue;
            }
            let (_, _, inst) = self.f.writer(c)?;
            if !matches!(inst.name(), "v_mul_f32" | "v_mul_legacy_f32") {
                return None;
            }
            let args: Vec<Value> = (0..2).filter_map(|k| src_values(inst, k).first().copied()).collect();
            if args.len() != 2 || !args.iter().any(|&a| self.reciprocal(a)) {
                return None;
            }
            let channel = args.iter().find_map(|&a| self.channel(a).filter(|&c| c != 1))?;
            if found.is_some_and(|f| f != channel) {
                return None;
            }
            found = Some(channel);
        }
        found
    }

    /// Whether `v` is the committed t so far: what the t max register held on the way in,
    /// shortened by the commits.
    fn committed_t(&self, v: Value) -> bool {
        self.f.copies(v, true).iter().any(|c| self.entering.contains(c))
    }

    /// The constant `v` is, where every value it can be a copy of is one constant the code
    /// writes.
    fn number(&self, v: Value) -> Option<u32> {
        let mut found: Option<u32> = None;
        let mut work = vec![v];
        let mut seen = HashSet::new();
        let take = |found: &mut Option<u32>, k: u32| {
            let same = found.is_none_or(|f| f == k);
            *found = Some(k);
            same.then_some(())
        };
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match self.f.def(v) {
                Def::Entry => return None,
                Def::Phi(b, i) => work.extend(self.f.p.blocks[b].phis[i].args.iter().copied()),
                Def::Inst(b, i) => {
                    let inst = self.f.inst((b, i));
                    let written = srcs(inst).first().and_then(flow::constant);
                    match (inst.name(), written) {
                        ("s_brev_b32", Some(c)) => take(&mut found, c.reverse_bits())?,
                        ("s_movk_i32", _) => match &inst.fields {
                            Fields::Sop { imm: Some(imm), .. } => take(&mut found, i32::from(*imm as i16) as u32)?,
                            _ => return None,
                        },
                        (_, Some(c)) if flow::is_move(inst) => take(&mut found, c)?,
                        (_, None) if flow::is_move(inst) => work.extend(src_values(inst, 0)),
                        _ => return None,
                    }
                }
            }
        }
        found
    }

    /// Source `k` of `inst` as a constant: written in the instruction, or a register set to
    /// one before.
    fn constant_source(&self, inst: &Inst, k: usize) -> Option<u32> {
        let op = *srcs(inst).get(k)?;
        match flow::constant(&op) {
            Some(c) => Some(c),
            None => self.number(*src_values(inst, k).first()?),
        }
    }
}

fn walks(f: &Flow) -> Result<Vec<Walk>, String> {
    let p = f.p;
    let loops = f.loops();
    let mut tests = Vec::new();
    for &b in &f.order {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if inst.name().starts_with("image_bvh") {
                tests.push((b, i));
            }
        }
    }
    let at = |t: (usize, usize)| format!("{:#x}", f.inst(t).machine.offset);
    let mut inner = Vec::new();
    for &t in &tests {
        // (the loops come smallest first)
        let l = loops
            .iter()
            .position(|l| l.blocks.contains(&t.0))
            .ok_or_else(|| format!("walk at {}: a node test in no loop", at(t)))?;
        inner.push(l);
    }
    let mut by: BTreeMap<usize, Vec<(usize, (usize, usize))>> = BTreeMap::new();
    for &t in &tests {
        let top = inner
            .iter()
            .copied()
            .filter(|&l| loops[l].blocks.contains(&t.0))
            .max_by_key(|&l| loops[l].blocks.len())
            .ok_or_else(|| format!("walk at {}: no walk loop", at(t)))?;
        let depth = loops.iter().filter(|l| l.blocks.contains(&t.0)).count();
        by.entry(top).or_default().push((depth, t));
    }
    let mut out = Vec::new();
    for (l, mut ts) in by {
        ts.sort();
        let lp = &loops[l];
        let targets: Vec<usize> = lp
            .blocks
            .iter()
            .flat_map(|&b| p.blocks[b].exit.successors())
            .filter(|s| !lp.blocks.contains(s))
            .collect();
        let exit = f
            .common_post_dominator(&targets)
            .ok_or_else(|| format!("walk at {}: no block its exits all reach", at(ts[0].1)))?;
        let mut blocks = vec![false; p.blocks.len()];
        blocks[lp.header] = true;
        let mut work = vec![lp.header];
        while let Some(b) = work.pop() {
            for s in p.blocks[b].exit.successors() {
                if s != exit && !blocks[s] {
                    blocks[s] = true;
                    work.push(s);
                }
            }
        }
        out.push(Walk { header: lp.header, exit, blocks, tests: ts.into_iter().map(|t| t.1).collect() });
    }
    out.sort_by_key(|w| p.blocks[w.header].offset);
    Ok(out)
}

/// The registers of a node test's address operands, one a dword.
fn test_registers(inst: &Inst) -> Vec<Reg> {
    match &inst.fields {
        Fields::Image { addr, .. } => addr.iter().flat_map(flow::regs).collect(),
        _ => Vec::new(),
    }
}

/// The walk as the ray and the node test show it.
fn walked<'f, 'p>(f: &'f Flow<'p>, walk: Walk) -> Result<Walked<'f, 'p>, String> {
    let p = f.p;
    let entry = p.blocks[walk.header].offset;
    let refuse = |why: String| format!("walk at {entry:#x}: {why}");
    for &b in &[walk.header, walk.exit] {
        let offset = p.blocks[b].offset;
        if p.blocks.iter().filter(|x| x.offset == offset).count() != 1 {
            return Err(refuse(format!("the block at {offset:#x} was copied")));
        }
    }
    let test = f.inst(walk.tests[0]);
    let long = test.name() == "image_bvh64_intersect_ray";
    if walk.tests.len() != if long { 1 } else { 2 } || walk.tests.iter().any(|&t| f.inst(t).name() != test.name()) {
        return Err(refuse(format!("{} node tests of an unknown form", walk.tests.len())));
    }
    let regs = test_registers(test);
    let node = if long { 2 } else { 1 };
    if regs.len() != node + 10 {
        return Err(refuse("a node test with other operands than a ray's".into()));
    }
    let mut ray = [0; 7];
    for (k, r) in regs[node..node + 7].iter().enumerate() {
        let Reg::V(v) = *r else { return Err(refuse("a ray not in VGPRs".into())) };
        ray[k] = v;
    }
    // Each ray register holds at E what the test reads through the walk.
    let mut entering = HashSet::new();
    for (k, &r) in ray.iter().enumerate() {
        let reg = Reg::V(r);
        let read = test.read(reg).ok_or_else(|| refuse(format!("the node test does not read v{r}")))?;
        let among = f.copies(read, true);
        let header = &p.blocks[walk.header];
        let outside: Vec<Value> = match header.phis.iter().find(|ph| ph.reg == reg) {
            Some(ph) => header.preds.iter().zip(&ph.args).filter(|(q, _)| !walk.blocks[**q]).map(|(_, a)| *a).collect(),
            // (not written in the loop: the value the test reads)
            None => vec![read],
        };
        if !outside.iter().all(|&a| f.copies(a, true).iter().any(|c| among.contains(c))) {
            return Err(refuse(format!("v{r} of the node test's ray does not hold it at E")));
        }
        if k == 0 {
            for a in outside {
                entering.extend(f.copies(a, true));
            }
        }
    }
    let triangle = *walk.tests.last().expect("a walk has a test");
    Ok(Walked { f, walk, entry, triangle, ray, entering })
}

/// The dword load before the walk that gives the node address its root pointer, and the
/// structure view it takes its address from. `all`: every walk's blocks.
fn roots(w: &Walked, all: &[Vec<bool>]) -> Result<(Vec<usize>, View), String> {
    let f = w.f;
    let test = f.inst(w.walk.tests[0]);
    let regs = test_registers(test);
    let node = if w.walk.tests.len() == 1 { 2 } else { 1 };
    // Back from the node address to the loads before every walk at header +48.
    let mut work: Vec<Value> = regs[..node].iter().filter_map(|&r| test.read(r)).collect();
    let mut seen = HashSet::new();
    let mut found: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        match f.def(v) {
            Def::Entry => {}
            Def::Phi(b, k) => work.extend(f.p.blocks[b].phis[k].args.iter().copied()),
            Def::Inst(b, i) => {
                let inst = f.inst((b, i));
                let name = inst.name();
                if matches!(name, "global_load_dword" | "s_load_dword") {
                    if !all.iter().any(|x| x[b]) && results::address_constant(f, inst) == Some(48) {
                        found.insert(inst.machine.offset, (b, i));
                    } else {
                        // (a pointer a load inside the walk gives, through the structure)
                        work.extend(results::address_values(inst));
                    }
                    continue;
                }
                if name.contains("load") || name.starts_with("image_") || name.starts_with("ds_") {
                    continue;
                }
                work.extend(results::data_values(inst));
            }
        }
    }
    // Of the roots every way to E passes, the last one: an earlier walk's register may
    // still hold its root.
    let last = found
        .into_iter()
        .filter(|(_, at)| f.dominates(at.0, w.walk.header))
        .reduce(|a, b| {
            let later = if a.1.0 == b.1.0 { b.1.1 > a.1.1 } else { f.dominates(a.1.0, b.1.0) };
            if later { b } else { a }
        });
    let Some((offset, at)) = last else {
        return w.refuse("no load of a structure's root before the walk gives the node address");
    };
    // The view: the descriptor load the root's address comes from.
    let mut work = results::address_values(f.inst(at));
    let mut seen = HashSet::new();
    let mut views = BTreeMap::new();
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        match f.def(v) {
            Def::Entry => {}
            Def::Phi(b, k) => work.extend(f.p.blocks[b].phis[k].args.iter().copied()),
            Def::Inst(b, i) => {
                let inst = f.inst((b, i));
                if inst.name() == "s_load_dwordx4" {
                    views.insert(inst.machine.offset, inst);
                } else if !inst.name().contains("load") {
                    work.extend(results::data_values(inst));
                }
            }
        }
    }
    let mut views = views.into_iter();
    let (Some((view, load)), None) = (views.next(), views.next()) else {
        return w.refuse("the root's address does not come from one structure view");
    };
    let picked = match &load.fields {
        Fields::Smem { soffset: Operand::Scalar { code, .. }, .. } => *code != NULL,
        Fields::Smem { soffset: Operand::Vector { .. }, .. } => true,
        _ => false,
    };
    Ok((vec![offset], if picked { View::Heap(view) } else { View::Table(view) }))
}

/// The walks of `p` as sites, or why one of them is not read (all or none).
pub(super) fn recognise(native: &crate::NativeProgram, p: &Program) -> Result<Vec<Site>, String> {
    let f = Flow::new(p);
    let found = walks(&f)?;
    if found.is_empty() {
        return Err("no walk".into());
    }
    let all: Vec<Vec<bool>> = found.iter().map(|w| w.blocks.clone()).collect();
    let mut drafts = Vec::new();
    let mut walked_all = Vec::new();
    for (k, walk) in found.into_iter().enumerate() {
        let w = walked(&f, walk)?;
        let (roots, view) = roots(&w, &all)?;
        let opacity = settings::opacity_compares(&w);
        let body = results::body(&w, &opacity)?;
        let inside = body.as_ref().map(|b| b.places(p, &w)).transpose()?;
        let commit = body.as_ref().map(|b| b.compare);
        let settings = settings::settings(&w, &opacity, inside.as_ref().map(|r| r as &dyn Fn((usize, usize)) -> bool), commit)?;
        let test = f.inst(w.walk.tests[0]).machine.offset;
        let bottom = w.walk.tests.get(1).map(|&t| f.inst(t).machine.offset);
        drafts.push(results::Draft {
            site: Site {
                entry: w.entry,
                exit: p.blocks[w.walk.exit].offset,
                test,
                bottom,
                ray: w.ray,
                view,
                roots: roots.leak(),
                flags: Flags { fixed: settings.flags, reg: settings.flags_reg, commits_all: settings.commits_all },
                mask: settings.mask.unwrap_or(Mask::Const(0xFF)),
                tmin: settings.tmin.unwrap_or(Tmin::Const(0.0)),
                cap: settings.cap.unwrap_or(Cap::None),
                outputs: &[],
                loads: &[],
                body: None,
                group: k,
            },
            body,
        });
        walked_all.push(w);
    }
    results::results(native, p, &walked_all, drafts)
}

#[cfg(test)]
mod recognise_tests;
