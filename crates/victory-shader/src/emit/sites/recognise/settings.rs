//! The settings of a walk's query: the ray flags, the instance inclusion mask, t min, the
//! cap, and where the walk asks whether a triangle is opaque.
//!
//! The console compiler folds D3D12's ray flags into the walk. Culling is a factor of the
//! word of flags each instance builds (1 back faces, -1 front faces, 0 none, or two bits of
//! a register), forced opacity a constant or-ed into it (or the instance's own bits),
//! accept-first a select of the walk's state. The mask is a compare of the instance's word
//! at +48, t min a compare of the triangle's t.
//!
//! **Every** compare of the walk whose operands come from the triangle test's result, from
//! the instance's word or flags, from the word of ray flags or from the register that
//! holds them must be one of the forms named here ([`account`]); any other refuses the
//! program. So does a compare that tells one instance or triangle from another (its
//! index, its hit group, its primitive), one of the walk's values against a value from
//! outside the walk that is no bound of its passes, and a bound too small for what
//! [`cap`] reads. A rule of the console's walk that is not looked for would be dropped
//! silently; this is what stops that.

use std::collections::{BTreeSet, HashSet};

use crate::gfx10::Fields;
use crate::ir::{Inst, Reg, Value};

use super::super::{Cap, Mask, Tmin};
use super::flow::{self, Def, is_compare, srcs, src_values};
use super::results::{self, data_values};
use super::Walked;

/// What the walk's code says of its query.
#[derive(Debug, Default)]
pub(super) struct Settings {
    /// The fixed ray flags.
    pub flags: u32,
    /// The register the other ray flags come from.
    pub flags_reg: Option<Reg>,
    /// Every triangle the culls keep is committed ([`super::super::Flags::commits_all`]).
    pub commits_all: bool,
    pub mask: Option<Mask>,
    pub tmin: Option<Tmin>,
    pub cap: Option<Cap>,
    /// The compares that ask whether a triangle is opaque (places in the program): the
    /// walk runs code for the others.
    pub opacity: Vec<(usize, usize)>,
}

/// D3D12's ray flags.
const FORCE_OPAQUE: u32 = 0x1;
const FORCE_NON_OPAQUE: u32 = 0x2;
pub(super) const ACCEPT_FIRST_HIT: u32 = 0x4;
const CULL_BACK: u32 = 0x10;
const CULL_FRONT: u32 = 0x20;
const CULL_NON_OPAQUE: u32 = 0x80;

/// What a compare's operands come from that a walk's rules are made of.
#[derive(Debug, Default, Clone, Copy)]
struct Reads {
    /// The triangle test's t, denominator or barycentrics: a copy of one, or float
    /// arithmetic over one.
    math: bool,
    /// The instance's word at +48 (its ID and mask).
    word: bool,
    /// The instance's flags (the top byte at +52).
    flags_byte: bool,
    /// The culling or opacity bits of the word of ray flags.
    state: bool,
    /// The register that holds the ray flags.
    register: bool,
}

impl Reads {
    fn any(self) -> bool {
        self.math || self.word || self.flags_byte || self.state || self.register
    }
}

/// A compare: its relation (`lt`, `eq`, ...) and whether it compares floats.
struct Relation {
    rel: &'static str,
    float: bool,
}

fn relation(inst: &Inst) -> Option<Relation> {
    let name = inst.name();
    let rest = ["v_cmpx_", "v_cmp_", "s_cmpk_", "s_cmp_"].iter().find_map(|p| name.strip_prefix(p))?;
    let (rel, ty) = rest.split_once('_')?;
    let rel = ["lt", "le", "gt", "ge", "eq", "ne", "lg"].into_iter().find(|&r| r == rel)?;
    Some(Relation { rel: if rel == "lg" { "ne" } else { rel }, float: ty.starts_with('f') })
}

/// The relation with its operands changed over.
fn swapped(rel: &str) -> &'static str {
    match rel {
        "lt" => "gt",
        "gt" => "lt",
        "le" => "ge",
        "ge" => "le",
        "eq" => "eq",
        _ => "ne",
    }
}

impl Walked<'_, '_> {
    /// The instance word (`dword` 0) or the word after it (1): a dword of a four-dword load
    /// at header or instance offset +48, made in this walk (a register still holding an
    /// earlier walk's is not read by this one's rules).
    fn instance_load(&self, v: Value, dword: usize) -> bool {
        self.f.writer(v).is_some_and(|(b, _, inst)| {
            self.inside(b) && matches!(inst.name(), "global_load_dwordx4" | "s_load_dwordx4")
                && inst.writes.iter().position(|w| w.1 == v) == Some(dword)
                && results::address_constant(self.f, inst) == Some(48)
        })
    }

    /// Whether `v` can be a copy of the instance's word (as [`Walked::channel`], other
    /// paths' uses of the register let be).
    fn is_word(&self, v: Value) -> bool {
        self.f.copies(v, false).iter().any(|&c| self.instance_load(c, 0))
    }

    /// Whether `v` is the instance's word or bits of it: a copy, or the word through ands,
    /// shifts and extracts, which is every form a test of the mask takes. A node pointer
    /// the word's bits are or-ed into or chosen by is not.
    fn masks_word(&self, v: Value) -> bool {
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            if self.instance_load(v, 0) {
                return true;
            }
            match self.f.def(v) {
                Def::Entry => {}
                Def::Phi(b, k) => work.extend(self.f.p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) => {
                    let inst = self.f.inst((b, i));
                    let name = inst.name();
                    let masking = ["_and_b32", "_lshr", "_ashr", "_bfe_"].iter().any(|k| name.contains(k));
                    if masking || flow::is_move(inst) {
                        work.extend(data_values(inst));
                    }
                }
            }
        }
        false
    }

    /// Whether `v` can be the walk's state: what moves and selects give from the 3 (go on)
    /// and 0 the walk writes it.
    fn is_state(&self, v: Value) -> bool {
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match self.f.def(v) {
                Def::Entry => {}
                Def::Phi(b, k) => work.extend(self.f.p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) => {
                    let inst = self.f.inst((b, i));
                    let sides = (self.constant_source(inst, 0), self.constant_source(inst, 1));
                    if inst.name() == "v_cndmask_b32" && matches!(sides, (Some(3), Some(0)) | (Some(0), Some(3))) {
                        return true;
                    }
                    if flow::is_move(inst) || flow::is_select(inst.name()) {
                        work.extend(data_values(inst));
                    }
                }
            }
        }
        false
    }

    /// The word of ray flags read for `bits` bits at `at`: a bit-field extract of it.
    fn field_of(&self, v: Value, at: u32) -> bool {
        self.f.writer(v).is_some_and(|(_, _, inst)| {
            matches!(inst.name(), "v_bfe_i32" | "v_bfe_u32" | "s_bfe_i32" | "s_bfe_u32") && {
                match inst.name().starts_with('v') {
                    true => self.constant_source(inst, 1) == Some(at) && self.constant_source(inst, 2) == Some(2),
                    false => self.constant_source(inst, 1) == Some(at | 2 << 16),
                }
            }
        })
    }

    /// What the value `v` is computed from ([`Reads`]), through data operands and joins.
    /// `run`: the values of the register the ray flags come from.
    fn reads(&self, v: Value, run: &HashSet<Value>) -> Reads {
        let mut out = Reads { word: self.masks_word(v), math: self.channel(v).is_some(), ..Reads::default() };
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            out.register |= run.contains(&v);
            match self.f.def(v) {
                Def::Entry => {}
                Def::Phi(b, k) => work.extend(self.f.p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) => {
                    let inst = self.f.inst((b, i));
                    let name = inst.name();
                    // (a compare's answer is a decision, not the setting it read: that compare
                    // is one of the walk's own, accounted for by itself, or a rule of code
                    // outside the walk)
                    if name.contains("load") || name.starts_with("image_") || name.starts_with("ds_") || is_compare(inst) {
                        continue;
                    }
                    // (the word of ray flags: how it is built is read on its own, its culling
                    // factor and forced opacity; here its bits are the ray's settings. A walk
                    // builds its own word, as it loads its own instance's: a register that still
                    // holds bits of an earlier walk's is not read by this one's rules)
                    if self.field_of(v, 2) || self.field_of(v, 4) || self.forced_source(inst).is_some() {
                        out.state |= self.inside(b);
                        continue;
                    }
                    let values = data_values(inst);
                    let float = name.ends_with("_f32") || name == "v_mul_i32_i24";
                    out.math |= float && values.iter().any(|&a| self.channel(a).is_some());
                    let shifted = name == "v_lshrrev_b32" && self.constant_source(inst, 0) == Some(24)
                        || name == "s_lshr_b32" && self.constant_source(inst, 1) == Some(24);
                    let byte = match &inst.fields {
                        Fields::Valu(f) => f.sdwa.is_some_and(|s| s.src_sel.contains(&3)),
                        _ => false,
                    };
                    out.flags_byte |= (shifted || byte) && values.iter().any(|&a| self.all_copies(a, |a| self.instance_load(a, 1)));
                    work.extend(values);
                }
            }
        }
        out
    }

    /// The factor the word of ray flags culls by: `K` in `K * (s * (s & 1))`, `s` the
    /// instance's sign bits. `Ok(Err(reg))` for two bits of a register.
    fn cull(&self) -> Result<Result<u32, Reg>, String> {
        let mul = |v: Value| -> Option<(Value, Value, &Inst)> {
            let (_, _, inst) = self.f.writer(v)?;
            (inst.name() == "v_mul_i32_i24")
                .then(|| Some((*src_values(inst, 0).first()?, *src_values(inst, 1).first()?, inst)))
                .flatten()
        };
        let low_bit = |v: Value, of: Value| -> bool {
            self.f.writer(v).is_some_and(|(_, _, inst)| {
                matches!(inst.name(), "v_and_b32" | "s_and_b32")
                    && (0..2).any(|k| {
                        self.constant_source(inst, k) == Some(1)
                            && src_values(inst, 1 - k).first().is_some_and(|&x| self.f.copies(x, false) == self.f.copies(of, false))
                    })
            })
        };
        let flip = |v: Value| mul(v).is_some_and(|(a, b, _)| low_bit(a, b) || low_bit(b, a));
        let mut found: Option<Result<u32, Reg>> = None;
        for (_, inst) in self.insts() {
            if inst.name() != "v_mul_i32_i24" {
                continue;
            }
            let Some(other) = (0..2).find(|&k| src_values(inst, k).first().is_some_and(|&v| flip(v))).map(|k| 1 - k) else { continue };
            let k = match self.constant_source(inst, other) {
                Some(k) => Ok(k),
                None => {
                    let register = src_values(inst, other).first().and_then(|&v| {
                        // (both faces culled clamped to front faces: `max(-1, field)`)
                        let v = self.clamped_cull(v);
                        let (_, _, bfe) = self.f.writer(v)?;
                        self.field_of(v, 4).then(|| srcs(bfe).first().map(flow::regs))?
                    });
                    match register.as_deref() {
                        Some([r]) => Err(*r),
                        _ => return self.refuse(format!("a culling factor at {:#x} of an unknown form", inst.machine.offset)),
                    }
                }
            };
            if found.is_some_and(|f| f != k) {
                return self.refuse("two culling factors");
            }
            found = Some(k);
        }
        match found {
            Some(k) => Ok(k),
            None => self.refuse("the walk's word of flags does not show its culling"),
        }
    }

    /// The source of `inst` that is or-ed into the culling as forced opacity: the third of
    /// `v_and_or_b32(cull, 3, ..)`, or, where the two are apart, the one of `v_or_b32`
    /// beside the `cull & 3` made before it.
    fn forced_source(&self, inst: &Inst) -> Option<usize> {
        match inst.name() {
            "v_and_or_b32" => (self.constant_source(inst, 1) == Some(3)).then_some(2),
            "v_or_b32" => (0..2).find(|&k| {
                src_values(inst, 1 - k).first().is_some_and(|&v| {
                    self.f.writer(v).is_some_and(|(_, _, and)| {
                        and.name() == "v_and_b32"
                            && (0..2).any(|k| {
                                self.constant_source(and, k) == Some(3)
                                    && src_values(and, 1 - k).first().is_some_and(|&c| {
                                        self.f.writer(c).is_some_and(|(_, _, mul)| mul.name() == "v_mul_i32_i24")
                                    })
                            })
                    })
                })
            }),
            _ => None,
        }
    }

    /// The values or-ed into the word of flags as forced opacity ([`Walked::forced_source`]),
    /// and the register of ray flags where its bits are taken over the instance's.
    fn forced(&self) -> Result<(Option<u32>, Option<(Reg, Value)>), Option<()>> {
        let mut found: Option<Option<u32>> = None;
        let mut register: Option<(Reg, Value)> = None;
        for (_, inst) in self.insts() {
            let Some(source) = self.forced_source(inst) else { continue };
            let now = match self.constant_source(inst, source) {
                Some(k) => Some(k),
                // (the instance's own force-opaque and force-non-opaque bits, or the
                // ray flags' over them)
                None => {
                    let Some(&v) = src_values(inst, source).first() else { return Err(Some(())) };
                    let own = self.f.writer(v).is_some_and(|(_, _, and)| {
                        and.name() == "v_and_b32" && (0..2).any(|k| self.constant_source(and, k) == Some(12))
                    }) || self.instance_force(v);
                    if !own {
                        let Some(read) = self.register_force(v) else { return Err(Some(())) };
                        if register.is_some_and(|r| self.flag_base(r.1) != self.flag_base(read.1)) {
                            return Err(Some(()));
                        }
                        register = Some(read);
                    }
                    None
                }
            };
            if found.is_some_and(|f| f != now) {
                return Err(Some(()));
            }
            found = Some(now);
        }
        if let Some(k) = found {
            return Ok((k, register));
        }
        // (no forced opacity beside the culling: the instance's own bits are `or`-ed in)
        match self.instance_word_of_flags() {
            true => Ok((None, None)),
            false => Err(None),
        }
    }
}

impl Walked<'_, '_> {
    /// Whether `v` is a field of the hit that tells one instance or triangle from another,
    /// or bits of one: a load of the walk at +48 (geometry), +52 (hit group, primitive),
    /// +56 (primitive) or +112 (instance index), or the second word of the instance's four
    /// (its hit group). The first word and the flags byte are [`Reads`]'s. `Some(true)`
    /// where the load can be a pointer (+48 and +56), which the walk tests against 0.
    fn field_of_hit(&self, v: Value) -> Option<bool> {
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match self.f.def(v) {
                Def::Entry => {}
                Def::Phi(b, k) => work.extend(self.f.p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) => {
                    let inst = self.f.inst((b, i));
                    let name = inst.name();
                    if name.starts_with("global_load") || name.starts_with("s_load") {
                        if !self.inside(b) {
                            continue;
                        }
                        let at = results::address_constant(self.f, inst);
                        let dword = inst.writes.iter().position(|w| w.1 == v);
                        match (name.ends_with("_dword"), at, dword) {
                            (true, Some(at @ (48 | 56)), _) => return Some(at == 48 || at == 56),
                            (true, Some(52 | 112), _) => return Some(false),
                            (false, Some(48), Some(1)) => return Some(false),
                            _ => {}
                        }
                    } else if flow::is_move(inst) || ["_and", "_lshr", "_ashr", "_bfe_", "_or", "_add_"].iter().any(|k| name.contains(k)) {
                        work.extend(data_values(inst));
                    }
                }
            }
        }
        None
    }

    /// Whether every value `v` can be a copy of is made outside the walk.
    fn outside(&self, v: Value) -> bool {
        self.f.copies(v, false).iter().all(|&c| match self.f.def(c) {
            Def::Entry => true,
            Def::Inst(b, _) | Def::Phi(b, _) => !self.inside(b),
        })
    }

    /// A compare of the walk that reads none of the query's settings and bounds no pass,
    /// but that a ray query cannot be told: which hit it is, a value from outside the
    /// walk, or a bound of the passes too small to be read as one.
    fn other_rule(&self, inst: &Inst, values: &[Option<Value>]) -> Option<&'static str> {
        let constant = [self.constant_source(inst, 0), self.constant_source(inst, 1)];
        for x in 0..2 {
            let Some(v) = values[x].filter(|_| constant[x].is_none()) else { continue };
            // (all ones is no record; 0 is no pointer)
            if let Some(pointer) = self.field_of_hit(v)
                && !(constant[1 - x] == Some(u32::MAX) || pointer && constant[1 - x] == Some(0))
            {
                return Some("a compare that tells hits apart");
            }
        }
        if let [Some(a), Some(b)] = values[..]
            && constant == [None, None]
            && self.outside(a) != self.outside(b)
        {
            return Some("a compare of the walk with a value from outside it");
        }
        // (the walk's own small numbers reach 7: a node's type and its stack's steps)
        if (0..2).any(|x| values[x].is_some_and(|v| counter(self, v)) && constant[1 - x].is_some_and(|k| (8..0x100).contains(&k))) {
            return Some("a small bound of a count");
        }
        None
    }
}

/// The compares that ask whether a triangle is opaque: `1` against the node's opaque bit
/// with the opacity bits of the word of ray flags.
pub(super) fn opacity_compares(w: &Walked) -> Vec<(usize, usize)> {
    w.insts()
        .into_iter()
        .filter(|(_, inst)| {
            relation(inst).is_some_and(|r| matches!(r.rel, "eq" | "ne"))
                && (0..2).any(|k| w.constant_source(inst, k) == Some(1) && src_values(inst, 1 - k).first().is_some_and(|&v| asks_opacity(w, v)))
        })
        .map(|(at, _)| at)
        .collect()
}

/// `(node & 1) | opacity`, the two bits of opacity from the word of ray flags.
fn asks_opacity(w: &Walked, v: Value) -> bool {
    w.f.writer(v).is_some_and(|(_, _, or)| {
        or.name() == "v_and_or_b32"
            && w.constant_source(or, 1) == Some(1)
            && src_values(or, 2).first().is_some_and(|&s| w.all_copies(s, |s| w.field_of(s, 4)))
    })
}

/// The ray flags, the mask, t min and the cap of the walk, whose candidate code is at the
/// places `body` holds for and whose compares of opacity are `opacity`.
pub(super) fn settings(
    w: &Walked,
    opacity_at: &[(usize, usize)],
    body: Option<&dyn Fn((usize, usize)) -> bool>,
    commit: Option<(usize, usize)>,
) -> Result<Settings, String> {
    let mut out = Settings { opacity: opacity_at.to_vec(), ..Settings::default() };
    let cull = w.cull()?;
    let run: HashSet<Value> = match cull {
        Err(reg) => {
            out.flags_reg = Some(reg);
            w.insts().iter().filter_map(|(_, i)| i.read(reg)).collect()
        }
        Ok(k) => {
            out.flags = match k {
                0 => 0,
                1 => CULL_BACK,
                u32::MAX => CULL_FRONT,
                other => return w.refuse(format!("a culling factor of {other:#x}")),
            };
            HashSet::new()
        }
    };
    let found = account(w, &run, opacity_at, body)?;
    // The console's walk tests every instance's mask: a walk where none is seen is one
    // whose instance load or test is in a form not known.
    if found.mask.is_none() {
        return w.refuse("no test of an instance's mask is found");
    }
    out.mask = found.mask;
    out.tmin = found.tmin;
    out.cap = found.cap;
    if out.tmin.is_none() {
        return w.refuse("no compare of the hit's t with a t min");
    }
    if found.tmax.is_empty() {
        return w.refuse("no compare of the hit's t with the committed t");
    }
    if matches!(cull, Ok(1 | u32::MAX)) && !found.culls {
        return w.refuse("a culling factor and no compare that culls");
    }
    // Opacity: forced opaque where the walk never asks; else as the word of flags says.
    let forced = w.forced();
    let (forced, forced_by) = match forced {
        Ok((k, register)) => (Ok(k), register),
        Err(e) => (Err(e), None),
    };
    let opaque_only = body.is_none() && matches!(out.opacity[..], [at] if w.keeps_opaque_only(at));
    out.commits_all = body.is_none() && matches!(out.opacity[..], [at] if w.only_culls_non_opaque(at));
    if out.commits_all && (found.by_opacity.is_none() || !matches!(forced, Ok(Some(0) | None))) {
        return w.refuse("every triangle is committed and the word of flags culls or forces them in a form not known");
    }
    let opacity = match (out.opacity.is_empty(), forced) {
        // (the trace settles it lane by lane)
        _ if out.commits_all => 0,
        // (the instance's own forced opacity stands, as the host applies it first)
        (false, Ok(Some(0) | None)) if opaque_only => CULL_NON_OPAQUE,
        (false, _) if opaque_only => return w.refuse("only opaque triangles go on beside a forced opacity"),
        (true, Ok(Some(8))) => return w.refuse("forced non-opaque with no compare of opacity"),
        (true, Err(_)) => return w.refuse("no compare of opacity, and the word of flags does not say what forces it"),
        (true, Ok(_)) => FORCE_OPAQUE,
        (false, Ok(Some(4))) => FORCE_OPAQUE,
        (false, Ok(Some(8))) => FORCE_NON_OPAQUE,
        (false, Ok(Some(0) | None)) => 0,
        (false, _) => return w.refuse("opacity is asked and the word of flags does not say what forces it"),
    };
    // Every other bit the walk reads of a register is of the one register the query takes
    // its flags from, as it holds it at E.
    for (reg, v) in forced_by.into_iter().chain(found.by_opacity) {
        let Some(flags) = out.flags_reg else {
            return w.refuse(format!("bits of the ray flags in {reg:?} beside a fixed culling"));
        };
        if w.entry_base(flags) != Some(w.flag_base(v)) {
            return w.refuse(format!("the ray flags in {reg:?} and the culling's register {flags:?} may differ"));
        }
    }
    // (never an opacity bit the register can set too)
    if out.flags_reg.is_some() && opacity != 0 {
        return w.refuse("forced opacity beside ray flags from a register");
    }
    out.flags |= opacity;
    if accepts_first(w, &found.tmax, commit, body) {
        out.flags |= ACCEPT_FIRST_HIT;
    }
    Ok(out)
}

/// Whether the walk leaves at its first commit: a select of its state between 3 (go on)
/// and 0 whose condition comes from a compare of t with the committed t, from the compare
/// that commits after the title's code (at `commit`), or from the candidate code's decision
/// (at the places `body` holds for).
fn accepts_first(
    w: &Walked,
    tmax: &BTreeSet<usize>,
    commit: Option<(usize, usize)>,
    body: Option<&dyn Fn((usize, usize)) -> bool>,
) -> bool {
    w.insts().iter().any(|(_, inst)| {
        if inst.name() != "v_cndmask_b32" {
            return false;
        }
        let sides = [w.constant_source(inst, 0), w.constant_source(inst, 1)];
        if !(sides == [Some(3), Some(0)] || sides == [Some(0), Some(3)]) {
            return false;
        }
        let Some(mask) = flow::select_mask(inst) else { return false };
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
                    if commit == Some((b, i)) {
                        return true;
                    }
                    if is_compare(inst) {
                        if tmax.contains(&inst.machine.offset) || body.is_some_and(|in_body| in_body((b, i))) {
                            return true;
                        }
                        // (a mask kept as a number and asked for again: the number's)
                        for k in 0..2 {
                            if w.constant_source(inst, k).is_some() {
                                work.extend(src_values(inst, 1 - k).first().copied());
                            }
                        }
                    } else if inst.name() == "v_cndmask_b32" && (0..2).all(|k| w.constant_source(inst, k).is_some()) {
                        work.extend(flow::select_mask(inst));
                    } else if inst.name().starts_with("s_") {
                        work.extend(inst.reads.iter().filter(|r| r.0 != Reg::Scc).map(|r| r.1));
                    }
                }
            }
        }
        false
    })
}

/// What the compares of a walk say.
#[derive(Default)]
pub(super) struct Account {
    pub mask: Option<Mask>,
    pub tmin: Option<Tmin>,
    cap: Option<Cap>,
    /// The offsets of the compares of t with the committed t.
    tmax: BTreeSet<usize>,
    culls: bool,
    /// The register whose bits cull opaque or non-opaque triangles, and its value read.
    by_opacity: Option<(Reg, Value)>,
}

/// Reads every compare of the walk outside `body` (a test of places), and refuses one that
/// reads a sensitive value in a form not known.
pub(super) fn account(
    w: &Walked,
    run: &HashSet<Value>,
    opacity_at: &[(usize, usize)],
    body: Option<&dyn Fn((usize, usize)) -> bool>,
) -> Result<Account, String> {
    let mut out = Account::default();
    for (at, inst) in w.insts() {
        if !is_compare(inst) || body.is_some_and(|b| b(at)) {
            continue;
        }
        let offset = inst.machine.offset;
        if let Some(read) = w.culls_by_opacity(inst, opacity_at) {
            if out.by_opacity.is_some_and(|r| w.flag_base(r.1) != w.flag_base(read.1)) {
                return w.refuse("two registers cull by opacity");
            }
            out.by_opacity = Some(read);
            continue;
        }
        let values: Vec<Option<Value>> = (0..2).map(|k| src_values(inst, k).first().copied()).collect();
        let reads = values.iter().flatten().fold(Reads::default(), |a, &v| {
            let b = w.reads(v, run);
            Reads {
                math: a.math || b.math,
                word: a.word || b.word,
                flags_byte: a.flags_byte || b.flags_byte,
                state: a.state || b.state,
                register: a.register || b.register,
            }
        });
        let unknown = || format!("an unrecognised compare of the ray's settings or hit at {offset:#x} ({})", inst.name());
        let Some(Relation { rel, float }) = relation(inst) else {
            // (a bit test, a class test)
            if reads.any() {
                return w.refuse(unknown());
            }
            continue;
        };
        if !reads.any() {
            if let Some(cap) = cap(w, inst, &values) {
                if let Some(bound) = w.pass_bound(at, inst, &values, cap)?
                    && out.cap.replace(bound).is_some_and(|other| other != bound)
                {
                    return w.refuse("two bounds of its passes");
                }
                continue;
            }
            if let Some(why) = w.other_rule(inst, &values) {
                return w.refuse(format!("{why} at {offset:#x} ({})", inst.name()));
            }
            continue;
        }
        if reads.flags_byte || reads.register {
            return w.refuse(unknown());
        }
        // The walk's state against 3 (go on) or 0 (leave): no rule of the ray's, though the
        // lanes the analysis cannot tell apart give its register the word of flags' bits too.
        if !reads.math
            && !reads.word
            && matches!(rel, "eq" | "ne")
            && (0..2).any(|k| matches!(w.constant_source(inst, k), Some(0 | 3)) && values[1 - k].is_some_and(|v| w.is_state(v)))
        {
            continue;
        }
        // Each form, its operands in either order.
        let known = [(0, 1, rel), (1, 0, swapped(rel))].into_iter().try_fold(false, |found, (x, y, rel)| {
            if found {
                return Ok::<_, String>(true);
            }
            let (Some(constant), Some(value)) = (Some(w.constant_source(inst, x)), values[y]) else { return Ok(false) };
            if reads.math && float {
                // t against the committed t
                if w.quotient(value) == Some(0) {
                    if let Some(other) = values[x].filter(|&o| w.committed_t(o))
                        && w.quotient(other).is_none()
                        && matches!(rel, "lt" | "le" | "gt" | "ge")
                    {
                        out.tmax.insert(offset);
                        return Ok(true);
                    }
                    // t against t min: `x > t` rejects, `x <= t` accepts
                    if matches!(rel, "gt" | "le")
                        && let Some(tmin) = tmin(w, inst, x, constant)
                    {
                        if out.tmin.is_some_and(|t| !same_tmin(t, tmin)) {
                            return w.refuse("two t min");
                        }
                        out.tmin = Some(tmin);
                        return Ok(true);
                    }
                }
                // the face, for the hit kind
                if constant == Some(0) && w.reciprocal(value) && matches!(rel, "lt" | "gt") && used_for_kind(w, inst) {
                    return Ok(true);
                }
                // the committed t made a finite extent for the box tests
                if constant == Some(0) && rel == "le" && w.committed_t(value) && used_as_extent(w, inst, value) {
                    return Ok(true);
                }
                return Ok(false);
            }
            if reads.math {
                let culled = w.f.writer(value).is_some_and(|(_, _, mul)| {
                    mul.name() == "v_mul_i32_i24"
                        && src_values(mul, 0).first().is_some_and(|&d| w.channel(d) == Some(1))
                        && src_values(mul, 1).first().is_some_and(|&s| w.all_copies(s, |s| w.field_of(s, 2)))
                });
                if culled && (constant == Some(0) && rel == "gt" || constant == Some(u32::MAX) && rel == "lt") {
                    out.culls = true;
                    return Ok(true);
                }
                return Ok(false);
            }
            // the opacity of a triangle: its node's bit with the bits of the word of flags
            if asks_opacity(w, value) {
                return Ok(constant == Some(1) && matches!(rel, "eq" | "ne"));
            }
            if reads.word {
                if pair_bit(w, value) && constant == Some(0) && matches!(rel, "eq" | "ne") {
                    return Ok(true);
                }
                if let Some(mask) = mask(w, constant, value, rel) {
                    if out.mask.is_some_and(|m| m != mask) {
                        return w.refuse("two instance masks");
                    }
                    out.mask = Some(mask);
                    return Ok(true);
                }
                return Ok(false);
            }
            Ok(false)
        })?;
        if !known {
            return w.refuse(unknown());
        }
    }
    Ok(out)
}

fn same_tmin(a: Tmin, b: Tmin) -> bool {
    match (a, b) {
        (Tmin::Const(a), Tmin::Const(b)) => a.to_bits() == b.to_bits(),
        (Tmin::Reg { reg: a, .. }, Tmin::Reg { reg: b, .. }) => a == b,
        _ => false,
    }
}

/// Source `x` of the compare `inst` as a t min: a constant, or a VGPR the walk does not
/// write.
fn tmin(w: &Walked, inst: &Inst, x: usize, constant: Option<u32>) -> Option<Tmin> {
    if let Some(bits) = constant {
        return Some(Tmin::Const(f32::from_bits(bits)));
    }
    let [Reg::V(reg)] = flow::regs(srcs(inst).get(x)?)[..] else { return None };
    let written = w.insts().iter().any(|(_, i)| i.write(Reg::V(reg)).is_some());
    (!written).then_some(Tmin::Reg { reg, test: inst.machine.offset })
}

/// The instructions that read the lane mask `inst` writes.
fn users<'p>(w: &Walked<'_, 'p>, inst: &Inst) -> Vec<&'p Inst> {
    let masks: HashSet<Value> = inst.writes.iter().map(|w| w.1).collect();
    w.f.p.blocks.iter().flat_map(|b| b.insts.iter()).filter(|i| i.reads.iter().any(|r| masks.contains(&r.1))).collect()
}

/// Whether the compare only chooses between the two triangle hit kinds.
fn used_for_kind(w: &Walked, inst: &Inst) -> bool {
    let users = users(w, inst);
    !users.is_empty()
        && users.iter().all(|u| {
            u.name() == "v_cndmask_b32"
                && (0..2).all(|k| matches!(w.constant_source(u, k), Some(0xFE | 0xFF)))
        })
}

/// Whether the compare only replaces a negative or unordered committed t by a constant.
fn used_as_extent(w: &Walked, inst: &Inst, t: Value) -> bool {
    let users = users(w, inst);
    !users.is_empty()
        && users.iter().all(|u| {
            u.name() == "v_cndmask_b32"
                && w.constant_source(u, 0).is_some()
                && src_values(u, 1).first() == Some(&t)
        })
}

/// Whether `v` holds bit 7 of the instance's word: which of a node's two triangles the
/// walk goes on to.
fn pair_bit(w: &Walked, v: Value) -> bool {
    w.f.writer(v).is_some_and(|(_, _, and)| {
        matches!(and.name(), "v_and_b32" | "s_and_b32")
            && (0..2).any(|k| {
                src_values(and, k).first().is_some_and(|&s| {
                    w.f.writer(s).is_some_and(|(_, _, shift)| {
                        shift.name() == "v_lshrrev_b32"
                            && w.constant_source(shift, 0) == Some(7)
                            && src_values(shift, 1).first().is_some_and(|&x| w.is_word(x))
                    })
                })
            })
    })
}

/// The mask the compare `constant rel value` tests the instance's word for, where the lane
/// goes on when a bit of the mask is set.
fn mask(w: &Walked, constant: Option<u32>, value: Value, rel: &str) -> Option<Mask> {
    let of_top = |bits: u32| (bits & 0x00FF_FFFF == 0 && bits != 0).then_some(Mask::Const(bits >> 24));
    // `constant < word`, `constant <= word`: the word above the constant
    if w.is_word(value) {
        let above = match (rel, constant?) {
            ("lt", k) => k,
            ("le", k) => k.checked_sub(1)?,
            // `0 > word` as a signed number: the top bit
            ("gt", 0) => return Some(Mask::Const(0x80)),
            _ => return None,
        };
        let power = above.checked_add(1)?;
        return (power.is_power_of_two() && power >= 1 << 24).then(|| Mask::Const((0xFFu32 << (power.trailing_zeros() - 24)) & 0xFF));
    }
    if rel == "ne" && constant == Some(0) && let Some(register) = register_mask(w, value) {
        return Some(Mask::Reg(register));
    }
    let (bits, single) = word_bits(w, value)?;
    let goes_on = rel == "ne" && constant == Some(0) || single && rel == "eq" && constant == Some(1);
    if goes_on { of_top(bits) } else { None }
}

/// The bits of the instance's word `v` is not zero for, and whether `v` is then 1.
fn word_bits(w: &Walked, v: Value) -> Option<(u32, bool)> {
    let (_, _, inst) = w.f.writer(v)?;
    let source = |k: usize| src_values(inst, k).first().copied();
    let word_at = |k: usize| source(k).is_some_and(|x| w.is_word(x));
    // `word >> n`: (the value shifted, n), by the operand order of each form
    let shift = match inst.name() {
        "v_lshrrev_b32" => source(1).zip(w.constant_source(inst, 0)),
        "s_lshr_b32" => source(0).zip(w.constant_source(inst, 1)),
        _ => None,
    };
    if let Some((x, n)) = shift {
        return (w.is_word(x) && (24..32).contains(&n)).then(|| (u32::MAX << n, n == 31));
    }
    if !matches!(inst.name(), "v_and_b32" | "s_and_b32") {
        return None;
    }
    (0..2).find_map(|k| {
        // the word and a constant
        if word_at(1 - k)
            && let Some(bits) = w.constant_source(inst, k)
        {
            return Some((bits, false));
        }
        // the word shifted, and 1 or a predicate that is 0 or 1: its one bit
        let one = w.constant_source(inst, k) == Some(1)
            || source(k).is_some_and(|x| {
                w.f.writer(x).is_some_and(|(_, _, select)| {
                    select.name() == "v_cndmask_b32"
                        && w.constant_source(select, 0) == Some(0)
                        && w.constant_source(select, 1) == Some(1)
                })
            });
        let shifted = word_bits(w, source(1 - k)?)?;
        one.then(|| (shifted.0 & shifted.0.wrapping_neg(), true))
    })
}

/// `word & (register << 24)`: the instance's mask byte against the low byte of a register the
/// walk does not write, a mask picked as the program runs.
fn register_mask(w: &Walked, value: Value) -> Option<Reg> {
    let (_, _, and) = w.f.writer(value)?;
    if !matches!(and.name(), "v_and_b32" | "s_and_b32") {
        return None;
    }
    (0..2).find_map(|k| {
        src_values(and, k).first().copied().filter(|&x| w.is_word(x))?;
        let (_, _, shift) = w.f.writer(*src_values(and, 1 - k).first()?)?;
        let (register, by) = match shift.name() {
            "s_lshl_b32" => (0, 1),
            "v_lshlrev_b32" => (1, 0),
            _ => return None,
        };
        if w.constant_source(shift, by) != Some(24) {
            return None;
        }
        let [register] = flow::regs(srcs(shift).get(register)?)[..] else { return None };
        (!w.insts().iter().any(|(_, i)| i.write(register).is_some())).then_some(register)
    })
}

/// Whether `v` can be a count: what 1 was added to.
fn counter(w: &Walked, v: Value) -> bool {
    w.f.copies(v, true).iter().any(|&c| {
        w.f.writer(c).is_some_and(|(_, _, add)| {
            matches!(add.name(), "v_add_nc_u32" | "s_add_i32" | "s_add_u32")
                && (0..2).any(|k| w.constant_source(add, k) == Some(1))
        })
    })
}

/// Whether `add` adds 1.
fn adds_one(w: &Walked, add: &Inst) -> bool {
    matches!(add.name(), "v_add_nc_u32" | "s_add_i32" | "s_add_u32") && (0..2).any(|k| w.constant_source(add, k) == Some(1))
}

impl Walked<'_, '_> {
    /// What the compare `inst` at `at` of a count with `cap` leaves of candidates. `None`:
    /// the value compared only can be the count (a flag the bound's compare chose, a place
    /// of the stack), and bounds no pass.
    ///
    /// The bound is the first count the compare does not let go on: `count < k` and
    /// `count >= k` part at k, `count <= k` and `count > k` at k + 1. A walk that compares
    /// before the triangle test runs a candidate's code only for a count the compare lets
    /// go on; one that compares after it has run the code already, one candidate more.
    fn pass_bound(&self, at: (usize, usize), inst: &Inst, values: &[Option<Value>], cap: Cap) -> Result<Option<Cap>, String> {
        let Some(x) = (0..2).find(|&x| values[x].is_some_and(|v| counter(self, v))) else { return Ok(None) };
        let mut count = values[x];
        while let Some((_, _, from)) = count.and_then(|v| self.f.writer(v))
            && flow::is_move(from)
        {
            count = src_values(from, 0).first().copied();
        }
        // (what the add of this pass wrote)
        if !count.and_then(|v| self.f.writer(v)).is_some_and(|(_, _, add)| adds_one(self, add)) {
            return Ok(None);
        }
        let Some(Relation { rel, .. }) = relation(inst) else { return Ok(None) };
        let through = matches!(if x == 0 { rel } else { swapped(rel) }, "le" | "gt");
        let test = self.triangle;
        let early = if at.0 == test.0 { at.1 < test.1 } else { self.f.dominates(at.0, test.0) };
        Ok(Some(match cap {
            Cap::Const(k) => Cap::Const(k.saturating_add(u32::from(through)).saturating_sub(u32::from(early))),
            Cap::Reg { reg, .. } if !through => Cap::Reg { reg, early },
            _ => return self.refuse(format!("a bound of its passes in a form not known at {:#x}", inst.machine.offset)),
        }))
    }
}

/// A compare of the walk's pass counter: the value it is held against.
pub(super) fn cap(w: &Walked, inst: &Inst, values: &[Option<Value>]) -> Option<Cap> {
    let x = (0..2).find(|&x| values[x].is_some_and(|v| counter(w, v)))?;
    let other = 1 - x;
    let imm = match &inst.fields {
        Fields::Sop { imm: Some(imm), .. } => Some(u32::from(*imm)),
        _ => None,
    };
    match imm.or_else(|| w.constant_source(inst, other)) {
        Some(k) => (k >= 0x100).then_some(Cap::Const(k)),
        None => match flow::regs(srcs(inst).get(other)?)[..] {
            [reg] => (!w.insts().iter().any(|(_, i)| i.write(reg).is_some())).then_some(Cap::Reg { reg, early: false }),
            _ => None,
        },
    }
}
