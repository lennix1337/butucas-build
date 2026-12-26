//! What a walk leaves and what its candidate code is given: the candidate body and its
//! commit, the registers read after X and into the body (as the analysis of lanes finds
//! them), their meanings, and the loads of the hit's fields.
//!
//! A register's meaning comes from what the walk writes to it: the triangle test's t or
//! barycentrics over the denominator, the hit kind of its sign, the instance's flip bit, a
//! pass count. A node pointer is told by its uses: read by the status test or as a load's
//! address; a load whose address takes a word another listed load gave is of the triangle,
//! else of the instance.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::gfx10::{Fields, Operand};
use crate::ir::{Inst, Program, Reg, Value};
use crate::structure::{Bool, Bools};

use super::super::{Body, Commit, Field, Meaning, Range, Site, is_exec};

use super::flow::{self, Def, is_compare, srcs, src_values};
use super::{Flow, Walked};

/// The values of the address a load reads.
pub(super) fn address_values(inst: &Inst) -> Vec<Value> {
    let ops: Vec<&Operand> = match &inst.fields {
        Fields::Flat { addr, saddr, .. } => addr.iter().chain(saddr.iter()).collect(),
        Fields::Smem { base, soffset, .. } => vec![base, soffset],
        _ => Vec::new(),
    };
    ops.into_iter().flat_map(flow::regs).filter_map(|r| inst.read(r)).collect()
}

/// The values the ALU instruction `inst` computes its results from: its data operands (not
/// a select's condition or a carry). The old value a write under EXEC keeps elsewhere is
/// not among them: the console compiler reuses registers, and a move's old value is
/// mostly another variable's.
pub(super) fn data_values(inst: &Inst) -> Vec<Value> {
    // (nor the lane a lane read picks)
    let take = match inst.name() {
        "v_cndmask_b32" => 2,
        "v_readlane_b32" => 1,
        _ => usize::MAX,
    };
    (0..srcs(inst).len().min(take)).flat_map(|k| src_values(inst, k)).collect()
}

/// The constant part of the address of the load `inst`: its immediate offset and what the
/// `or`s and adds of the low address word put in.
pub(super) fn address_constant(f: &Flow, inst: &Inst) -> Option<u32> {
    let (offset, base) = match &inst.fields {
        Fields::Flat { offset, addr, .. } => (i64::from(*offset), addr.as_ref()),
        Fields::Smem { offset, base, .. } => (i64::from(*offset), Some(base)),
        _ => return None,
    };
    let at = u32::try_from(offset).ok()?;
    let v = base.and_then(|op| flow::regs(op).first().copied()).and_then(|r| inst.read(r))?;
    at.checked_add(added(f, v, 8)?)
}

/// The constants the adds and `or`s that make `v` put in, `depth` of them deep.
fn added(f: &Flow, v: Value, depth: u32) -> Option<u32> {
    let Some((_, _, def)) = f.writer(v) else { return Some(0) };
    if depth == 0 {
        return Some(0);
    }
    if flow::is_move(def) || def.name() == "v_readfirstlane_b32" {
        return src_values(def, 0).first().map_or(Some(0), |&s| added(f, s, depth - 1));
    }
    // (a scalar walk picks the address by the node's type: the side with an offset, the
    // other being the pointer as it is)
    if flow::is_select(def.name()) {
        let side = |k: usize| match srcs(def).get(k).and_then(flow::constant) {
            Some(c) => Some(c),
            None => src_values(def, k).first().map_or(Some(0), |&s| added(f, s, depth - 1)),
        };
        return match (side(0)?, side(1)?) {
            (0, x) | (x, 0) => Some(x),
            (a, b) => (a == b).then_some(a),
        };
    }
    if !matches!(def.name(), "v_or_b32" | "s_or_b32" | "v_add_nc_u32" | "v_add_co_u32" | "s_add_u32" | "s_add_i32") {
        return Some(0);
    }
    let mut sum = 0u32;
    for (k, op) in srcs(def).iter().enumerate() {
        let part = match flow::constant(op) {
            Some(c) => c,
            None => src_values(def, k).first().map_or(Some(0), |&s| added(f, s, depth - 1))?,
        };
        sum = sum.checked_add(part)?;
    }
    Some(sum)
}

/// The candidate code of a walk, before its registers are known.
#[derive(Clone)]
pub(super) struct Shape {
    c: usize,
    j: usize,
    decision: u8,
    commit: Commit,
    /// The new side of each committed select: what the commit takes of the candidate.
    taken: Vec<(Reg, Value)>,
    /// (The committed register, the candidate's) of each committed select between two.
    stored: Vec<(Reg, Reg)>,
    /// The place of the compare that commits.
    pub(super) compare: (usize, usize),
}

impl Shape {
    /// Whether an instruction at a place is of the candidate code.
    pub(super) fn places(&self, p: &Program, w: &Walked) -> Result<impl Fn((usize, usize)) -> bool + use<>, String> {
        let range = super::super::body_range(p, &w.walk.blocks, self.c, self.j, w.entry)
            .map_err(|e| format!("walk at {:#x}: {e}", w.entry))?;
        Ok(move |at: (usize, usize)| range.contains(at.0, at.1))
    }
}

/// A walk's site before its results are read.
#[derive(Clone)]
pub(super) struct Draft {
    pub site: Site,
    pub body: Option<Shape>,
}

/// The offset [`super::super::body_range`] takes for the instruction at place `at`: its
/// block's where it is the block's first.
fn offset_of(p: &Program, at: (usize, usize)) -> usize {
    if at.1 == 0 { p.blocks[at.0].offset } else { p.blocks[at.0].insts[at.1].machine.offset }
}

/// Whether the instruction is part of making the hit kind from the denominator's sign,
/// which the walk does before the title's code.
fn hit_kind_part(w: &Walked, inst: &Inst) -> bool {
    let kind = |k: Option<u32>| matches!(k, Some(0xFE | 0xFF));
    match inst.name() {
        "v_mov_b32" => kind(w.constant_source(inst, 0)),
        "v_cndmask_b32" => kind(w.constant_source(inst, 0)) || kind(w.constant_source(inst, 1)),
        "v_bfe_u32" => w.constant_source(inst, 1) == Some(1) && w.constant_source(inst, 2) == Some(1),
        "v_cmp_lt_f32" | "v_cmp_gt_f32" => {
            (0..2).any(|k| w.constant_source(inst, k) == Some(0))
                && (0..2).any(|k| src_values(inst, k).first().is_some_and(|&v| w.reciprocal(v)))
        }
        _ => false,
    }
}

/// The candidate code of the walk: `None` where it asks no triangle's opacity. C is the
/// first instruction after the compare of opacity (the making of the hit kind aside); the
/// commit is the compare whose mask chooses between the candidate's t and the committed t;
/// J is that compare, or the first committed select where the code's own selects use its
/// mask before.
pub(super) fn body(w: &Walked, opacity: &[(usize, usize)]) -> Result<Option<Shape>, String> {
    let p = w.f.p;
    let &[opacity] = opacity else {
        return match opacity {
            [] => Ok(None),
            _ => w.refuse("two compares of opacity"),
        };
    };
    // (only opaque triangles go on, or every one the culls keep does: the walk runs no
    // code of the title's)
    if w.keeps_opaque_only(opacity) || w.only_culls_non_opaque(opacity) {
        return Ok(None);
    }
    // The commit: (the compare's place, whether the new value is the select's first source).
    let mut commit: Option<((usize, usize), bool)> = None;
    for (_, inst) in w.insts() {
        if inst.name() != "v_cndmask_b32" {
            continue;
        }
        let sides: Vec<Option<Value>> = (0..2).map(|k| src_values(inst, k).first().copied()).collect();
        let t = |v: Option<Value>| v.is_some_and(|v| w.quotient(v) == Some(0));
        let old = |v: Option<Value>| v.is_some_and(|v| w.quotient(v).is_none() && w.committed_t(v));
        let new_first = match (t(sides[0]) && old(sides[1]), t(sides[1]) && old(sides[0])) {
            (true, false) => true,
            (false, true) => false,
            _ => continue,
        };
        let compare = flow::select_mask(inst).and_then(|m| w.f.writer(m));
        let Some((b, i, compare)) = compare.filter(|c| is_compare(c.2)) else {
            return w.refuse(format!("the commit at {:#x} is not chosen by a compare", inst.machine.offset));
        };
        let _ = compare;
        if commit.is_some_and(|c| c != ((b, i), new_first)) {
            return w.refuse("two commits of the hit's t");
        }
        commit = Some(((b, i), new_first));
    }
    let Some((at, new_first)) = commit else {
        return w.refuse("opacity is asked and no commit of the hit's t is found");
    };
    let compare = w.f.inst(at);
    let eq = match compare.name() {
        "v_cmp_eq_u32" | "v_cmp_eq_i32" => true,
        "v_cmp_ne_u32" | "v_cmp_ne_i32" => false,
        other => return w.refuse(format!("the commit is chosen by {other}, not by a compare of a decision")),
    };
    let decided = (0..2).find_map(|k| {
        let value = w.constant_source(compare, k)?;
        let [Reg::V(register)] = flow::regs(srcs(compare).get(1 - k)?)[..] else { return None };
        Some((register, value))
    });
    let Some((decision, value)) = decided else {
        return w.refuse("the commit compare is not of a register with a constant");
    };
    // The new value is the first source: chosen where the mask is clear.
    let commit = if eq != new_first { Commit::Eq(value) } else { Commit::Ne(value) };
    // C: after the opacity compare, the making of the hit kind aside; where the walk goes on
    // with its own tests first and narrows EXEC to the non-opaque lanes later, after that.
    let (mut b, mut i) = w.gate(opacity).unwrap_or((opacity.0, opacity.1 + 1));
    let mut passed = Vec::new();
    loop {
        if i >= p.blocks[b].insts.len() {
            // (into the block the compare's EXEC runs: the one that follows)
            let next = match p.blocks[b].exit {
                crate::ir::Exit::Jump(t) => t,
                crate::ir::Exit::Branch { not_taken, .. } => not_taken,
                _ => return w.refuse("no code after the compare of opacity"),
            };
            (b, i) = (next, 0);
            continue;
        }
        let inst = &p.blocks[b].insts[i];
        if matches!(inst.fields, Fields::Sopp { .. }) || inst.name() == "s_nop" || hit_kind_part(w, inst) {
            if hit_kind_part(w, inst) {
                passed.push((b, i));
            }
            i += 1;
            continue;
        }
        break;
    }
    let from = |c: usize| super::super::body_range(p, &w.walk.blocks, c, offset_of(p, at), w.entry).map_err(|e| format!("walk at {:#x}: {e}", w.entry));
    let mut c = offset_of(p, (b, i));
    let mut range = from(c)?;
    // (the title's code stands between the parts of the hit kind: it starts with them)
    if super::facing::reads_passed(p, &range, &passed)
        && let Some(&first) = passed.first()
    {
        c = offset_of(p, first);
        range = from(c)?;
    }
    // Whether no instruction from C to the commit computes `v`: what the walk gave the
    // code, or had before it.
    let given = |v: Value| {
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match w.f.def(v) {
                Def::Entry => {}
                Def::Phi(b, k) => work.extend(p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) => {
                    if range.contains(b, i) {
                        return false;
                    }
                }
            }
        }
        true
    };
    let mask: Vec<Value> = compare.writes.iter().map(|w| w.1).collect();
    let mut selects = p.blocks[at.0]
        .insts
        .iter()
        .enumerate()
        .skip(at.1 + 1)
        .filter(|(_, s)| s.name() == "v_cndmask_b32" && flow::select_mask(s).is_some_and(|m| mask.contains(&m)));
    let mut own = false;
    let mut taken = Vec::new();
    let mut stored = Vec::new();
    let mut first = None;
    let new = usize::from(!new_first);
    for (k, select) in &mut selects {
        let side = srcs(select).get(new).map(flow::regs).unwrap_or_default();
        let value = src_values(select, new).first().copied();
        // (a select of the code's own computes a side of it there)
        let ready = |k: usize| w.constant_source(select, k).is_some() || src_values(select, k).first().copied().is_some_and(given);
        if !(ready(0) && ready(1)) {
            own = true;
            continue;
        }
        first.get_or_insert(k);
        if let (&[reg], Some(v)) = (&side[..], value) {
            taken.push((reg, v));
            if let Some(&[kept]) = srcs(select).get(1 - new).map(flow::regs).as_deref() {
                stored.push((kept, reg));
            }
        }
    }
    let j = match first {
        Some(k) if own => offset_of(p, (at.0, k)),
        Some(_) => offset_of(p, at),
        None => return w.refuse("no select takes the candidate at the commit"),
    };
    Ok(Some(Shape { c, j, decision, commit, taken, stored, compare: at }))
}

/// What a value of the walk is, by the instructions that can give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Made {
    T,
    BaryI,
    BaryJ,
    HitKind,
    /// The instance's flip bit.
    Flip,
    Count,
    /// The flag of having stopped at the cap.
    GaveUp,
    /// Anything else: a node pointer, or nothing known.
    Other,
}

/// What `v` can be, of the values `ours` (instructions by place) makes.
fn made(w: &Walked, v: Value, ours: &dyn Fn(usize, usize) -> bool) -> BTreeSet<Made> {
    let mut out = BTreeSet::new();
    let mut work = vec![v];
    let mut seen = HashSet::new();
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        match w.f.def(v) {
            Def::Entry => {}
            Def::Phi(b, k) => work.extend(w.f.p.blocks[b].phis[k].args.iter().copied()),
            Def::Inst(b, i) => {
                let inst = w.f.inst((b, i));
                let kind = |k: usize| matches!(w.constant_source(inst, k), Some(0xFE | 0xFF));
                if flow::is_move(inst) {
                    match w.constant_source(inst, 0) {
                        Some(_) => {}
                        None => work.extend(data_values(inst)),
                    }
                } else if inst.name() == "v_cndmask_b32" && kind(0) && kind(1) {
                    if ours(b, i) {
                        out.insert(Made::HitKind);
                    }
                } else if inst.name() == "v_cndmask_b32" {
                    // (the flag of a walk that gave up at its cap: the query does not)
                    let flag = [w.constant_source(inst, 0), w.constant_source(inst, 1)] == [Some(0), Some(u32::MAX)];
                    if flag && ours(b, i) && flow::select_mask(inst).is_some_and(|m| from_cap(w, m)) {
                        out.insert(Made::GaveUp);
                    }
                    work.extend(data_values(inst));
                } else if ours(b, i) {
                    out.insert(match w.quotient(v) {
                        Some(0) => Made::T,
                        Some(2) => Made::BaryI,
                        Some(3) => Made::BaryJ,
                        _ if flipped_kind(w, inst) => Made::HitKind,
                        _ if hit_kind_part(w, inst) && inst.name() == "v_bfe_u32" => Made::Flip,
                        _ if matches!(inst.name(), "v_add_nc_u32" | "s_add_i32" | "s_add_u32")
                            && (0..2).any(|k| w.constant_source(inst, k) == Some(1)) => Made::Count,
                        _ => Made::Other,
                    });
                }
            }
        }
    }
    out
}

/// Whether the lane mask `mask` says the walk's pass count passed its cap.
fn from_cap(w: &Walked, mask: Value) -> bool {
    let mut work = vec![mask];
    let mut seen = HashSet::new();
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        match w.f.def(v) {
            Def::Entry => {}
            Def::Phi(b, k) => work.extend(w.f.p.blocks[b].phis[k].args.iter().copied()),
            Def::Inst(b, i) => {
                let inst = w.f.inst((b, i));
                if is_compare(inst) {
                    let values: Vec<Option<Value>> = (0..2).map(|k| src_values(inst, k).first().copied()).collect();
                    if super::settings::cap(w, inst, &values).is_some() {
                        return true;
                    }
                }
                // (through the select of the compare's answer and the test of it)
                work.extend(inst.reads.iter().filter(|r| !is_exec(w.f.p, r.0)).map(|r| r.1));
            }
        }
    }
    false
}

/// The walks whose value `v` can be: the walk that wrote it last on each way here. A value
/// a later walk writes too is the later one's, but with `skipped` also the earlier one's:
/// lanes outside that walk's EXEC keep what they had.
fn origins(walked: &[Walked], v: Value, skipped: bool) -> BTreeSet<usize> {
    let f = walked[0].f;
    let mut out = BTreeSet::new();
    let mut work = vec![v];
    let mut seen = HashSet::new();
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        let at = match f.def(v) {
            Def::Entry => continue,
            Def::Phi(b, _) | Def::Inst(b, _) => b,
        };
        if let Some(k) = walked.iter().position(|w| w.inside(at)) {
            out.insert(k);
            if skipped
                && let Def::Phi(b, n) = f.def(v)
                && b == walked[k].walk.header
            {
                let block = &f.p.blocks[b];
                let before = block.preds.iter().zip(&block.phis[n].args).filter(|(q, _)| !walked[k].inside(**q));
                work.extend(before.map(|(_, a)| *a));
            }
            continue;
        }
        match f.def(v) {
            Def::Phi(b, k) => work.extend(f.p.blocks[b].phis[k].args.iter().copied()),
            Def::Inst(b, i) => {
                let inst = f.inst((b, i));
                if flow::is_move(inst) || flow::is_select(inst.name()) {
                    // (not the value a write under EXEC keeps elsewhere: the code after
                    // reads what it wrote)
                    work.extend(data_values(inst));
                }
            }
            Def::Entry => {}
        }
    }
    out
}

/// The hit kind turned over by the instance's flip bit.
fn flipped_kind(w: &Walked, inst: &Inst) -> bool {
    if inst.name() != "v_xor_b32" {
        return false;
    }
    let of = |k: usize, pick: &dyn Fn(&Inst) -> bool| {
        src_values(inst, k).first().is_some_and(|&v| {
            w.f.copies(v, false).iter().any(|&c| w.f.writer(c).is_some_and(|(_, _, d)| pick(d)))
        })
    };
    let flip = |d: &Inst| d.name() == "v_bfe_u32" && hit_kind_part(w, d);
    let kind = |d: &Inst| d.name() == "v_cndmask_b32" && hit_kind_part(w, d);
    of(0, &flip) && of(1, &kind) || of(1, &flip) && of(0, &kind)
}

/// Whether a register with `meaning` by what is written to it may also be a node pointer:
/// not the pass count, nor the floats of a triangle test.
fn may_point(meaning: Option<Meaning>) -> bool {
    !matches!(meaning, Some(Meaning::Facing(_) | Meaning::Zero | Meaning::Count | Meaning::GaveUp | Meaning::T | Meaning::CommittedTOrEntry | Meaning::BaryI | Meaning::BaryJ))
}

/// The one meaning a value made so has at `after` (a committed one) or for a candidate;
/// `None`: a pointer or unknown.
fn meaning(made: &BTreeSet<Made>, committed: bool) -> Option<Meaning> {
    // (the pass count lives through the whole walk, so its register holds nothing else
    // at X: what else it can be is another value's use of the register on the way)
    // (the code of a candidate runs below the cap: it reads no count the query keeps)
    if made.contains(&Made::Count) {
        return Some(if committed { Meaning::Count } else { Meaning::Zero });
    }
    if made.contains(&Made::GaveUp) {
        return Some(if committed { Meaning::GaveUp } else { Meaning::Zero });
    }
    if made.len() != 1 {
        return None;
    }
    Some(match made.first()? {
        Made::T if committed => Meaning::CommittedTOrEntry,
        Made::T => Meaning::T,
        Made::BaryI => Meaning::BaryI,
        Made::BaryJ => Meaning::BaryJ,
        Made::HitKind => Meaning::HitKind,
        Made::Flip | Made::Count | Made::GaveUp => Meaning::Zero,
        Made::Other => return None,
    })
}

impl Field {
    /// A field of the hit triangle's records, read at a base the instance gives.
    fn of_triangle(self) -> bool {
        matches!(self, Field::Geometry | Field::Primitive | Field::OrderByte | Field::VertexPosition(_))
    }
}

/// Which lanes reach each block and run each instruction, as the structured program's
/// conditions say.
pub(super) struct Under {
    b: std::cell::RefCell<Bools>,
    reach: Vec<Bool>,
    guards: Vec<Vec<Option<Bool>>>,
}

impl Under {
    pub(super) fn new(native: &crate::NativeProgram, p: &Program) -> Result<Self, String> {
        crate::structure::with_free_memo(|| {
            let st = crate::structure::structure(p).map_err(|e| format!("structurisation: {e}"))?;
            let res = crate::resource::track(p, &native.layout, native.stage, Some(&st)).ok();
            let lanes = super::super::Lanes::new(p, &st, res.as_ref())?;
            Ok(Self { b: std::cell::RefCell::new(lanes.b), reach: lanes.reach, guards: lanes.guards })
        })
    }

    /// Of the lanes `lanes`, those that also enter block `block`; `None` where there are
    /// none.
    fn entering(&self, lanes: Bool, block: usize) -> Option<Bool> {
        let both = self.b.borrow_mut().and(lanes, self.reach[block]);
        (both != Bool::FALSE).then_some(both)
    }

    /// The lanes that run the instruction at `at`.
    fn running(&self, at: (usize, usize)) -> Bool {
        let mut b = self.b.borrow_mut();
        b.and(self.reach[at.0], self.guards[at.0][at.1].unwrap_or(Bool::TRUE))
    }

    /// Of the lanes `lanes`, those the vector instruction at `at` writes and those it
    /// passes by, which keep what the register had; `None` where there are none. (Without
    /// a condition of its own, reaching it is enough: it writes every lane there is.)
    fn split(&self, lanes: Bool, at: (usize, usize)) -> (Option<Bool>, Option<Bool>) {
        let Some(lanes) = self.entering(lanes, at.0) else { return (None, None) };
        let Some(guard) = self.guards[at.0][at.1] else { return (Some(lanes), None) };
        let mut b = self.b.borrow_mut();
        let written = b.and(lanes, guard);
        let off = b.not(guard);
        let kept = b.and(lanes, off);
        ((written != Bool::FALSE).then_some(written), (kept != Bool::FALSE).then_some(kept))
    }
}

/// A load of a structure through walk pointers: its offset, the field, the sites whose
/// pointers its address takes, and the registers.
struct Read {
    at: usize,
    field: Field,
    sites: BTreeSet<usize>,
    /// (site, register) of the pointers its address takes itself.
    pointers: Vec<(usize, Reg)>,
}

/// The loads among `loads` (in code order) whose address takes a node pointer the walks
/// gave: `given` says which (site, register) a value read outside them is; `inside` which
/// loads to follow through.
fn reads(
    f: &Flow,
    under: &Under,
    loads: &[(usize, usize)],
    given: &dyn Fn(Reg, Value) -> Vec<usize>,
    pointer: &dyn Fn(usize, Reg) -> bool,
) -> Result<Vec<Read>, String> {
    let mut out: Vec<Read> = Vec::new();
    // Listed loads' results.
    let mut listed: BTreeMap<Value, usize> = BTreeMap::new();
    for &at in loads {
        let load = f.inst(at);
        // (each value with the lanes that read it: a register written under EXEC holds in
        // the other lanes what it held)
        let lanes = under.running(at);
        let mut work: Vec<(Reg, Value, Bool)> = load
            .reads
            .iter()
            .filter(|r| address_values(load).contains(&r.1))
            .map(|r| (r.0, r.1, lanes))
            .collect();
        let mut seen = HashSet::new();
        let (mut sites, mut pointers, mut based) = (BTreeSet::new(), Vec::new(), false);
        while let Some((reg, v, lanes)) = work.pop() {
            if !seen.insert((v, lanes)) {
                continue;
            }
            if let Some(&k) = listed.get(&v) {
                // (a base, and the word a position's offset comes from: another field's value
                // is no part of a structure address, as the frame word that picks a row of a
                // table in the code)
                if out[k].field != Field::HeaderFrame {
                    sites.extend(out[k].sites.iter().copied());
                    based = true;
                }
                continue;
            }
            let from = given(reg, v);
            if !from.is_empty() {
                for k in from.into_iter().filter(|&k| pointer(k, reg)) {
                    sites.insert(k);
                    if !pointers.contains(&(k, reg)) {
                        pointers.push((k, reg));
                    }
                }
                continue;
            }
            match f.def(v) {
                Def::Entry => {}
                Def::Phi(b, k) => {
                    let block = &f.p.blocks[b];
                    let phi = &block.phis[k];
                    for (&q, &a) in block.preds.iter().zip(&phi.args) {
                        // (over a back edge the conditions are another pass's: all lanes)
                        let lanes = if f.p.blocks[q].offset >= block.offset { Some(Bool::TRUE) } else { under.entering(lanes, q) };
                        work.extend(lanes.map(|l| (phi.reg, a, l)));
                    }
                }
                Def::Inst(b, i) => {
                    let inst = f.inst((b, i));
                    let (written, kept) = if inst.name().starts_with("v_") { under.split(lanes, (b, i)) } else { (Some(lanes), None) };
                    if let Some(kept) = kept
                        && let Some(w) = inst.writes.iter().find(|w| w.1 == v)
                        && let Some(old) = inst.read(w.0)
                    {
                        work.push((w.0, old, kept));
                    }
                    let Some(lanes) = written else { continue };
                    if inst.name().contains("load") || inst.name().starts_with("image_") || inst.name().starts_with("ds_") {
                        continue;
                    }
                    // (address arithmetic is integer arithmetic: a float the address is
                    // computed from, such as a hit's distance, is no pointer)
                    if inst.name().contains("_f32") {
                        continue;
                    }
                    let data = data_values(inst);
                    work.extend(inst.reads.iter().filter(|r| data.contains(&r.1)).map(|r| (r.0, r.1, lanes)));
                }
            }
        }
        if sites.is_empty() {
            continue;
        }
        let offset = address_constant(f, load);
        let unknown = || format!("a load of the hit at {:#x} of an unknown field ({})", load.machine.offset, load.name());
        // (a matrix row, a position, a word of the format: `hostdata.rs`)
        let other = super::hostdata::field(load, based, offset, !pointers.is_empty());
        let field = match other {
            Some(Field::VertexPosition(_)) => {
                let listed = |v: Value| listed.get(&v).map(|&k| out[k].field);
                let walk = |reg: Reg, v: Value| given(reg, v).into_iter().any(|k| pointer(k, reg));
                let offsets = super::hostdata::Offsets { f, listed: &listed, pointer: &walk };
                Field::VertexPosition(offsets.vertex(load).ok_or_else(|| {
                    format!("the vertex the position load at {:#x} reads is not worked out", load.machine.offset)
                })?)
            }
            Some(field) => field,
            None => match (load.name(), based, offset) {
                ("global_load_dword", true, Some(48)) => Field::Geometry,
                ("global_load_dword", true, Some(52 | 56)) => Field::Primitive,
                ("global_load_dword", false, Some(48)) => Field::InstanceId,
                ("global_load_dword", false, Some(52)) => Field::Contribution,
                ("global_load_dword", false, Some(56 | 60)) => Field::Base,
                ("global_load_dword", false, Some(112)) => Field::InstanceIndex,
                _ => return Err(unknown()),
            },
        };
        if let [(_, value)] = load.writes[..] {
            listed.insert(value, out.len());
        }
        out.push(Read { at: load.machine.offset, field, sites, pointers });
    }
    // Only the pointers a listed load feeds further loads through (a base).
    Ok(out)
}

/// Whether pointer `(k, reg)` is an instance's: a load of an instance's field takes it
/// with no word another load gave. A triangle's fields are read at a base of the instance,
/// so its pointer is only in loads that take one.
fn of_instance(reads: &[Read], k: usize, reg: Reg) -> bool {
    reads.iter().any(|r| !r.field.of_triangle() && r.pointers.contains(&(k, reg)))
}

/// The registers read after each walk and into its candidate code, as the analysis of
/// lanes finds them with the sites as they stand.
struct Live {
    after: Vec<Vec<Reg>>,
    /// Of `after`, those a lane reads of its own: the others are kept by a read of another
    /// lane's register alone.
    own: Vec<Vec<Reg>>,
    into: Vec<Vec<Reg>>,
}

fn live(
    native: &crate::NativeProgram,
    p: &Program,
    sites: &[Site],
    narrow: bool,
) -> Result<Live, String> {
    use super::super::{ANYWHERE, End, Lanes, lane_live_in, may_read, other_lanes, range_insts, vcc_keeper, walk_defs, x_reach};
    crate::structure::with_free_memo(|| {
        let st = crate::structure::structure(p).map_err(|e| format!("structurisation: {e}"))?;
        let mut res = crate::resource::track(p, &native.layout, native.stage, Some(&st)).ok();
        let mut walks = Vec::new();
        let mut ends = Vec::new();
        let mut kept = Vec::new();
        for site in sites {
            let at = |why: String| format!("walk at {:#x}: {why}", site.entry);
            let w = super::super::check_site(site, p).map_err(at)?;
            let range = match &site.body {
                Some(b) => Some(super::super::body_range(p, &w, b.c, b.j, site.entry).map_err(at)?),
                None => None,
            };
            let vcc = match &range {
                Some(r) => vcc_keeper(p, &w, r).map_err(at)?,
                None => None,
            };
            let (e, x) = (
                super::super::block_at(p, site.entry).ok_or_else(|| at("no block at E".into()))?,
                super::super::block_at(p, site.exit).ok_or_else(|| at("no block at X".into()))?,
            );
            ends.push(End { e, x, site, body: range, vcc_kept: vcc.is_some() });
            kept.push(vcc.is_some());
            walks.push(w);
        }
        if let Some(res) = &mut res {
            for range in ends.iter().filter_map(|e| e.body.as_ref()) {
                super::super::bodies::own_first_lanes(res, range_insts(p, range));
            }
        }
        let mut lanes = Lanes::new(p, &st, res.as_ref())?;
        lanes.set_walks(&walks);
        if narrow {
            lanes.narrow_by_constants();
        }
        let (live, at_c) = lane_live_in(p, &mut lanes, &ends, &|_, _| false)?;
        let mut out = Live { after: Vec::new(), own: Vec::new(), into: Vec::new() };
        for (k, (w, end)) in walks.iter().zip(&ends).enumerate() {
            let defined = walk_defs(p, w, end.body.as_ref(), kept[k]);
            let x = x_reach(&mut lanes, k, end.x);
            let after: Vec<Reg> = live[end.x]
                .iter()
                .filter(|(r, reads)| !is_exec(p, **r) && defined.contains(r) && may_read(&mut lanes, x, reads))
                .map(|(r, _)| *r)
                .collect();
            let own = after
                .iter()
                .filter(|r| {
                    let reads = live[end.x][*r].iter().filter(|(at, _)| **at != ANYWHERE).map(|(&at, &c)| (at, c)).collect();
                    may_read(&mut lanes, x, &reads)
                })
                .copied()
                .collect();
            out.own.push(own);
            out.after.push(after);
            // (what check 4 counts as read by the body: a read filed under one of its
            // blocks, or one of other lanes that an instruction of the body makes)
            let into = match &end.body {
                Some(range) => at_c[k]
                    .iter()
                    .filter(|(r, reads)| {
                        !is_exec(p, **r)
                            && defined.contains(r)
                            && reads.keys().any(|&b| {
                                if b == ANYWHERE {
                                    range_insts(p, range).any(|i| other_lanes(i, &lanes.own) && i.read(**r).is_some())
                                } else {
                                    range.blocks[b]
                                }
                            })
                    })
                    .map(|(r, _)| *r)
                    .collect(),
                None => Vec::new(),
            };
            out.into.push(into);
        }
        if lanes.b.overflowed() {
            return Err("lane conditions too large".into());
        }
        Ok(out)
    })
}

/// The sites of the drafts with their results read. Where one is not understood, it is read
/// again with the guards under flag compares named closer (`held.rs`): fewer registers may
/// then be live, at the cost of larger conditions.
pub(super) fn results(
    native: &crate::NativeProgram,
    p: &Program,
    walked: &[Walked],
    drafts: Vec<Draft>,
) -> Result<Vec<Site>, String> {
    let again: Vec<Draft> = drafts.clone();
    read_results(native, p, walked, drafts, false).or_else(|why| read_results(native, p, walked, again, true).map_err(|_| why))
}

fn read_results(
    native: &crate::NativeProgram,
    p: &Program,
    walked: &[Walked],
    drafts: Vec<Draft>,
    narrow: bool,
) -> Result<Vec<Site>, String> {
    let mut shapes = Vec::new();
    let mut sites = Vec::new();
    for d in drafts {
        let mut site = d.site;
        if let Some(s) = &d.body {
            site.body = Some(Body { c: s.c, j: s.j, decision: s.decision, commit: s.commit, candidates: &[], loads: &[] });
        }
        sites.push(site);
        shapes.push(d.body);
    }
    let Some(f) = walked.first().map(|w| w.f) else { return Ok(sites) };
    // The values an instruction of walk `k`'s gives (`candidate code` aside).
    let ranges: Vec<Option<Range>> = sites
        .iter()
        .zip(walked)
        .map(|(s, w)| s.body.as_ref().and_then(|b| super::super::body_range(p, &w.walk.blocks, b.c, b.j, s.entry).ok()))
        .collect();
    let in_walk = |k: usize, b: usize, i: usize| walked[k].inside(b) && !ranges[k].as_ref().is_some_and(|r| r.contains(b, i));
    let from_walk = |k: usize, v: Value| origins(walked, v, false).contains(&k);
    // The loads outside every walk, in code order.
    let mut outside: Vec<(usize, usize)> = Vec::new();
    for (b, block) in p.blocks.iter().enumerate() {
        if walked.iter().any(|w| w.inside(b)) {
            continue;
        }
        outside.extend(block.insts.iter().enumerate().filter(|(_, i)| i.name().starts_with("global_load")).map(|(i, _)| (b, i)));
    }
    outside.sort_by_key(|&at| f.inst(at).machine.offset);
    let under = Under::new(native, p)?;
    // The registers first: which are read after X and into the body does not hang on
    // what they hold, but listing them changes what the analysis lets through the loop
    // head, so it is asked again until it says the same.
    let mut seen: Vec<(Vec<Reg>, Vec<Reg>)> = vec![Default::default(); sites.len()];
    for _ in 0..8 {
        let Live { after, own, into } = live(native, p, &sites, narrow)?;
        let now: Vec<(Vec<Reg>, Vec<Reg>)> = after
            .into_iter()
            .zip(into)
            .enumerate()
            .map(|(k, (mut after, mut into))| {
                // (what the commit takes of the candidate as a pointer: the pointer, though
                // the code itself may not read it)
                if let Some(s) = &shapes[k] {
                    for &(reg, v) in &s.taken {
                        let ours = |b: usize, i: usize| in_walk(k, b, i);
                        if made(&walked[k], v, &ours) == BTreeSet::from([Made::Other]) && !into.contains(&reg) {
                            into.push(reg);
                        }
                    }
                }
                after.sort();
                into.sort();
                (after, into)
            })
            .collect();
        if now == seen {
            assemble(&under, walked, &shapes, &mut sites, &seen, &own, &outside, &ranges, &in_walk, &from_walk)?;
            return Ok(sites);
        }
        seen = now;
        for (k, (after, into)) in seen.iter().enumerate() {
            let outputs: Vec<(u8, Meaning)> =
                after.iter().filter_map(|&r| if let Reg::V(v) = r { Some((v, Meaning::Zero)) } else { None }).collect();
            sites[k].outputs = outputs.leak();
            if let Some(body) = &mut sites[k].body {
                // (a committed register keeps what it holds, which the walks before may
                // have to give)
                let kept = |r: Reg| shapes[k].as_ref().is_some_and(|s| s.stored.iter().any(|s| s.0 == r));
                body.candidates = into.iter().map(|&r| (r, if kept(r) { Meaning::Keep } else { Meaning::Zero })).collect::<Vec<_>>().leak();
            }
        }
    }
    Err(format!("walk at {:#x}: the registers the walks leave do not settle", walked[0].entry))
}

/// Puts the meanings and loads into the sites for the registers `live` (after X, into the
/// candidate code).
#[allow(clippy::too_many_arguments)]
fn assemble(
    under: &Under,
    walked: &[Walked],
    shapes: &[Option<Shape>],
    sites: &mut [Site],
    live: &[(Vec<Reg>, Vec<Reg>)],
    own: &[Vec<Reg>],
    outside: &[(usize, usize)],
    ranges: &[Option<Range>],
    in_walk: &dyn Fn(usize, usize, usize) -> bool,
    from_walk: &dyn Fn(usize, Value) -> bool,
) -> Result<(), String> {
    let f = walked[0].f;
    let p = f.p;
    // The reads after X of each register a walk leaves: (instruction, value).
    let after_reads = |k: usize, reg: Reg| -> Vec<(&Inst, Value)> {
        p.blocks
            .iter()
            .enumerate()
            // (another walk's reads too: its ray may be what this one left)
            .filter(|(b, _)| !walked[k].inside(*b))
            .flat_map(|(_, block)| block.insts.iter())
            .filter_map(|i| {
                i.read(reg)
                    .filter(|&v| crate::ir::operand_reads(p, i).contains(&reg) && origins(walked, v, true).contains(&k))
                    .map(|v| (i, v))
            })
            .collect()
    };
    let mut outputs: Vec<Vec<(u8, Option<Meaning>)>> = Vec::new();
    for (k, w) in walked.iter().enumerate() {
        let mut list = Vec::new();
        for &reg in &live[k].0 {
            let Reg::V(v) = reg else { return w.refuse(format!("the walk leaves {reg:?}, which is read after it")) };
            let ours = |b: usize, i: usize| in_walk(k, b, i);
            let mut values: Vec<Value> = after_reads(k, reg).iter().flat_map(|r| w.left_in(reg, r.1)).collect();
            // (kept for lanes whose read is not seen as one of this walk's: what the walk
            // writes to it)
            if values.is_empty() {
                let written = w.insts().into_iter().filter(|(at, _)| ours(at.0, at.1)).filter_map(|(_, i)| i.write(reg));
                values.extend(written);
            }
            let all: BTreeSet<Made> = values.into_iter().flat_map(|value| made(w, value, &ours)).collect();
            list.push((v, meaning(&all, true)));
        }
        outputs.push(list);
    }
    // Pointers are told by their use, whatever else passes through their register on
    // other ways: every register left but the pass count may be one.
    let pointer = |k: usize, reg: Reg| matches!(reg, Reg::V(v) if outputs[k].iter().any(|o| o.0 == v && may_point(o.1)));
    // (every walk whose pointer it can be: one load after several takes the hit of
    // whichever ran last for the lane, and those share their fields' registers)
    let given = |_: Reg, v: Value| origins(walked, v, true).into_iter().collect::<Vec<_>>();
    let committed = reads(f, under, outside, &given, &pointer).map_err(|why| format!("walk at {:#x}: {why}", walked[0].entry))?;
    // Groups: the sites one load's address takes.
    let mut group: Vec<usize> = (0..sites.len()).collect();
    for read in &committed {
        let lowest = read.sites.iter().map(|&k| group[k]).min().expect("a read has a site");
        let merged: BTreeSet<usize> = read.sites.iter().map(|&k| group[k]).collect();
        for g in &mut group {
            if merged.contains(g) {
                *g = lowest;
            }
        }
    }
    for (k, w) in walked.iter().enumerate() {
        let mut list = Vec::new();
        let mut hits = 0;
        for &(v, m) in &outputs[k] {
            let reg = Reg::V(v);
            let loaded = committed.iter().any(|r| r.pointers.contains(&(k, reg)));
            let tested = after_reads(k, reg).iter().any(|(i, _)| super::super::status_test(i, reg));
            // (the pass count; else what takes it as an address; else what was written to
            // it; else a status test, which a hit kind takes too)
            let m = match m {
                Some(m @ (Meaning::Zero | Meaning::Count | Meaning::GaveUp)) => m,
                _ if of_instance(&committed, k, reg) => Meaning::Instance,
                _ if loaded => Meaning::Hit,
                Some(m) => m,
                // (the walk's own spill of scalars into lanes of the register: the console
                // code cannot read them as this register's value, so the read is of what it
                // had at E, in lanes the analysis cannot tell from the written ones)
                None if w.only_lane_writes(reg) => Meaning::Keep,
                None if tested => Meaning::Hit,
                // (no lane reads its own value of it, and no read takes a value the walk
                // gave: what keeps it is a read of another lane's register, which after the
                // walk the code writes in its own lanes alone. On the console such a lane
                // holds the walk's working value, which nothing can use; it is given 0)
                None if !own[k].contains(&reg) && after_reads(k, reg).is_empty() => Meaning::Zero,
                None => {
                    let all = after_reads(k, reg).iter().flat_map(|&(_, v)| made(w, v, &|b, i| in_walk(k, b, i))).collect::<BTreeSet<_>>();
                    let values: Vec<Value> = after_reads(k, reg).iter().map(|r| r.1).collect();
                    if !w.scratch(&all, &values) {
                        return w.refuse(format!("the walk leaves v{v} ({all:?}), whose value after it is not understood"));
                    }
                    Meaning::Keep
                }
            };
            hits += usize::from(m == Meaning::Hit);
            list.push((v, m));
        }
        sites[k].group = group[k];
        let loads: Vec<(usize, Field)> = committed
            .iter()
            .filter(|r| r.sites.iter().next() == Some(&k))
            .map(|r| (r.at, r.field))
            .collect();
        sites[k].loads = loads.leak();
        let one_hit = |hits: usize| match hits {
            1 => Ok(()),
            _ => w.refuse(format!("{hits} registers read after the walk as its committed triangle")),
        };
        let Some(shape) = &shapes[k] else {
            one_hit(hits)?;
            sites[k].outputs = list.leak();
            continue;
        };
        let range = ranges[k].as_ref().ok_or_else(|| format!("walk at {:#x}: its candidate code has no bounds", w.entry))?;
        let ours = |b: usize, i: usize| in_walk(k, b, i);
        let mut found = Vec::new();
        for &reg in &live[k].1 {
            let read = super::super::range_insts(p, range)
                .find_map(|i| i.read(reg).filter(|_| super::super::reads_of(p, i).contains(&reg)))
                .into_iter()
                .chain(shape.taken.iter().filter(|t| t.0 == reg).map(|t| t.1));
            if let Some(m) = super::facing::candidate(w, range, reg) {
                found.push((reg, Some(m)));
                continue;
            }
            let all: BTreeSet<Made> = read.flat_map(|v| made(w, v, &ours)).collect();
            found.push((reg, meaning(&all, false)));
        }
        let is_pointer = |r: Reg| found.iter().any(|f| f.0 == r && may_point(f.1));
        let mut inside: Vec<(usize, usize)> = Vec::new();
        for (b, block) in p.blocks.iter().enumerate() {
            inside.extend(
                block
                    .insts
                    .iter()
                    .enumerate()
                    .filter(|(i, inst)| range.contains(b, *i) && inst.name().starts_with("global_load"))
                    .map(|(i, _)| (b, i)),
            );
        }
        inside.sort_by_key(|&at| f.inst(at).machine.offset);
        let given = |reg: Reg, v: Value| {
            // (the value as the body finds it: what the body computes is followed)
            let outside_body = match f.def(v) {
                Def::Inst(b, i) => !range.contains(b, i),
                Def::Phi(b, _) => b == range.c.0 || !range.blocks[b],
                Def::Entry => false,
            };
            if outside_body && is_pointer(reg) && from_walk(k, v) { vec![k] } else { Vec::new() }
        };
        let loads = reads(f, under, &inside, &given, &|_, r| is_pointer(r)).map_err(|why| format!("walk at {:#x}: {why}", w.entry))?;
        let mut candidates = Vec::new();
        for &(reg, m) in &found {
            let loaded = loads.iter().any(|r| r.pointers.contains(&(k, reg)));
            // A committed register the body reads holds what the commits before this
            // candidate left in it: with the walk ending at its first commit there were
            // none, so it holds what it held at E.
            if shape.stored.iter().any(|s| s.0 == reg) {
                if sites[k].flags.fixed & super::settings::ACCEPT_FIRST_HIT == 0 {
                    return w.refuse(format!("the candidate code reads the committed {reg:?} of a walk that goes on"));
                }
                candidates.push((reg, Meaning::Keep));
                continue;
            }
            let m = match m {
                Some(m @ (Meaning::Zero | Meaning::Facing(_))) => m,
                _ if of_instance(&loads, k, reg) => Meaning::Instance,
                _ if loaded => Meaning::Hit,
                Some(m) => m,
                None => Meaning::Hit,
            };
            candidates.push((reg, m));
        }
        let triangle_field = |r: Reg| loads.iter().any(|l| l.field.of_triangle() && l.pointers.contains(&(k, r)));
        super::candidates::one_triangle(&mut candidates, &triangle_field, &|r| shape.stored.iter().any(|s| s.1 == r));
        let inside_hits = candidates.iter().filter(|c| c.1 == Meaning::Hit).count();
        if inside_hits != 1 {
            return w.refuse(format!("{inside_hits} registers of the candidate code as its triangle"));
        }
        // A walk whose committed triangle nothing reads after it still keeps it: where the
        // commit stores the candidate's.
        if hits == 0 {
            let candidate = candidates.iter().find(|c| c.1 == Meaning::Hit).map(|c| c.0);
            let kept = shape.stored.iter().find(|s| Some(s.1) == candidate).map(|s| s.0);
            if let Some(Reg::V(v)) = kept
                && !list.iter().any(|o| o.0 == v)
            {
                list.push((v, Meaning::Hit));
                hits = 1;
            }
        }
        one_hit(hits)?;
        sites[k].outputs = list.leak();
        let body = sites[k].body.as_mut().expect("a shape has a body");
        body.candidates = candidates.leak();
        body.loads = loads.iter().map(|r| (r.at, r.field)).collect::<Vec<_>>().leak();
    }
    Ok(())
}
