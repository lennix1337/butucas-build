//! What a walk does with the opacity of a triangle where the answer is not a constant: forced
//! opacity from the instance's flags or the register of ray flags, the culling of opaque or
//! non-opaque triangles by that register, and the narrowing of EXEC to the lanes that run the
//! title's code.

use std::collections::{BTreeSet, HashSet};

use crate::gfx10::Fields;
use crate::ir::{EXEC, Inst, Reg, Value};

use super::flow::{self, Def, srcs, src_values};
use super::Walked;

/// The bits of the register of ray flags a walk tests one by one: forced opacity (0x1, 0x2),
/// culling by face (0x10, 0x20) and by opacity (0x40, 0x80).
const TESTED: u32 = 0xF3;
/// D3D12's cull-opaque and cull-non-opaque.
const CULL_OPAQUE: u32 = 0x40;
const CULL_NON_OPAQUE: u32 = 0x80;

impl Walked<'_, '_> {
    /// The values `v` is made from, moves, joins and `or`s of constants that leave the tested
    /// bits alone aside: two registers with one such set hold the same tested bits.
    pub(super) fn flag_base(&self, v: Value) -> BTreeSet<Value> {
        let mut out = BTreeSet::new();
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match self.f.def(v) {
                Def::Entry => {
                    out.insert(v);
                }
                Def::Phi(b, k) => work.extend(self.f.p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) => {
                    let inst = self.f.inst((b, i));
                    let or = matches!(inst.name(), "v_or_b32" | "s_or_b32");
                    let through = (0..2).find(|&k| or && self.constant_source(inst, 1 - k).is_some_and(|c| c & TESTED == 0));
                    if flow::is_move(inst) || inst.name() == "v_readfirstlane_b32" {
                        work.extend(src_values(inst, 0));
                    } else if let Some(k) = through {
                        work.extend(src_values(inst, k));
                    } else {
                        out.insert(v);
                    }
                }
            }
        }
        out
    }

    /// The value register `reg` holds on every way into the walk, where they agree on the
    /// tested bits: what a query traced at E reads of it.
    pub(super) fn entry_base(&self, reg: Reg) -> Option<BTreeSet<Value>> {
        let p = self.f.p;
        let mut out: Option<BTreeSet<Value>> = None;
        let header = &p.blocks[self.walk.header];
        for &q in header.preds.iter().filter(|&&q| !self.inside(q)) {
            let base = self.flag_base(self.reaching(reg, q)?);
            if out.as_ref().is_some_and(|o| *o != base) {
                return None;
            }
            out = Some(base);
        }
        out
    }

    /// The value of `reg` at the end of block `b`.
    fn reaching(&self, reg: Reg, mut b: usize) -> Option<Value> {
        let p = self.f.p;
        for _ in 0..p.blocks.len() {
            let block = &p.blocks[b];
            if let Some(v) = block.insts.iter().rev().find_map(|i| i.write(reg)) {
                return Some(v);
            }
            if let Some(ph) = block.phis.iter().find(|ph| ph.reg == reg) {
                return Some(ph.value);
            }
            match block.preds.first() {
                Some(&q) => b = q,
                // (not written before: what the program was entered with, as any read on the
                // way names it)
                None => return block.insts.iter().find_map(|i| i.read(reg)),
            }
        }
        None
    }

    /// Whether `v` is the instance's force-opaque and force-non-opaque bits (4 and 8 of the
    /// instance flags, the top byte of the word at +52).
    pub(super) fn instance_force(&self, v: Value) -> bool {
        self.f.writer(v).is_some_and(|(_, _, and)| {
            matches!(and.name(), "v_and_b32" | "s_and_b32")
                && (0..2).any(|k| {
                    self.constant_source(and, k) == Some(12)
                        && src_values(and, 1 - k).first().is_some_and(|&byte| {
                            self.f.writer(byte).is_some_and(|(_, _, shift)| {
                                shift.name() == "v_lshrrev_b32" && self.constant_source(shift, 0) == Some(24)
                                    || shift.name() == "s_lshr_b32" && self.constant_source(shift, 1) == Some(24)
                            })
                        })
                })
        })
    }

    /// The register of ray flags, and the value read of it, where `v` is the forced opacity
    /// the flags take over the instance's: `(flags << 2) & 12` where that is not 0, else the
    /// instance's bits.
    pub(super) fn register_force(&self, v: Value) -> Option<(Reg, Value)> {
        let (_, _, select) = self.f.writer(v)?;
        if select.name() != "v_cndmask_b32" || !src_values(select, 0).first().is_some_and(|&x| self.instance_force(x)) {
            return None;
        }
        let taken = *src_values(select, 1).first()?;
        let (_, _, test) = self.f.writer(flow::select_mask(select)?)?;
        if test.name() != "v_cmp_ne_u32"
            || self.constant_source(test, 0) != Some(0)
            || src_values(test, 1).first() != Some(&taken)
        {
            return None;
        }
        let (_, _, and) = self.f.writer(taken)?;
        if and.name() != "v_and_b32" {
            return None;
        }
        let shifted = (0..2).find_map(|k| (self.constant_source(and, k) == Some(12)).then(|| src_values(and, 1 - k).first().copied())?)?;
        let (_, _, shift) = self.f.writer(shifted)?;
        if shift.name() != "v_lshlrev_b32" || self.constant_source(shift, 0) != Some(2) {
            return None;
        }
        let [reg] = flow::regs(srcs(shift).get(1)?)[..] else { return None };
        Some((reg, *src_values(shift, 1).first()?))
    }

    /// Whether the walk builds its word of flags from the instance's bits alone: those
    /// `or`-ed with the culling (`and 3`).
    pub(super) fn instance_word_of_flags(&self) -> bool {
        self.insts().iter().any(|(_, or)| {
            or.name() == "v_or_b32"
                && (0..2).any(|k| {
                    src_values(or, k).first().is_some_and(|&v| self.instance_force(v))
                        && src_values(or, 1 - k).first().is_some_and(|&c| {
                            self.f.writer(c).is_some_and(|(_, _, and)| {
                                and.name() == "v_and_b32" && (0..2).any(|k| self.constant_source(and, k) == Some(3))
                            })
                        })
                })
        })
    }

    /// Whether the compare at `opacity` only picks the bit of the ray flags the walk culls
    /// the non-opaque triangles by (`opaque ? 0 : 0x80`): the walk goes on with a
    /// non-opaque triangle it keeps as with an opaque one, so it runs no code of the
    /// title's for it, and no flag culls its opaque ones.
    pub(super) fn only_culls_non_opaque(&self, opacity: (usize, usize)) -> bool {
        let compare = self.f.inst(opacity);
        if compare.name().starts_with("v_cmpx") {
            return false;
        }
        let eq = compare.name().contains("_eq_");
        let answers: Vec<Value> = compare.writes.iter().map(|w| w.1).collect();
        let answer = |v: &Value| answers.contains(v);
        if self.f.p.blocks.iter().any(|b| b.phis.iter().any(|ph| ph.args.iter().any(answer))) {
            return false;
        }
        let mut users = self.f.p.blocks.iter().flat_map(|b| b.insts.iter()).filter(|i| i.reads.iter().any(|r| answer(&r.1))).peekable();
        users.peek().is_some()
            && users.all(|u| {
                let sides = (self.constant_source(u, 0), self.constant_source(u, 1));
                let sides = if eq { sides } else { (sides.1, sides.0) };
                u.name() == "v_cndmask_b32"
                    && flow::select_mask(u).is_some_and(|m| answer(&m))
                    && sides == (Some(CULL_NON_OPAQUE), Some(0))
            })
    }

    /// Where the compare `inst` asks whether the register of ray flags culls this triangle
    /// for its opacity (`0 == flags & (opaque ? 0x40 : 0x80)`, or `opaque ? 0 : 0x80` where
    /// the walk never culls an opaque one): the register and the value read of it. `opacity`
    /// are the compares that ask a triangle's opacity.
    pub(super) fn culls_by_opacity(&self, inst: &Inst, opacity: &[(usize, usize)]) -> Option<(Reg, Value)> {
        if !matches!(inst.name(), "v_cmp_eq_u32" | "v_cmp_ne_u32" | "v_cmpx_eq_u32" | "v_cmpx_ne_u32") {
            return None;
        }
        let tested = (0..2).find_map(|k| (self.constant_source(inst, k) == Some(0)).then(|| src_values(inst, 1 - k).first().copied())?)?;
        let (_, _, and) = self.f.writer(tested)?;
        if and.name() != "v_and_b32" {
            return None;
        }
        (0..2).find_map(|k| {
            let (_, _, select) = self.f.writer(*src_values(and, k).first()?)?;
            if select.name() != "v_cndmask_b32" {
                return None;
            }
            let mask = flow::select_mask(select)?;
            let (b, i, compare) = self.f.writer(mask)?;
            if !opacity.contains(&(b, i)) {
                return None;
            }
            // (the bit of the side chosen where the mask holds is the opaque one for `eq`)
            let sides = (self.constant_source(select, 0)?, self.constant_source(select, 1)?);
            let sides = if compare.name().contains("_eq_") { sides } else { (sides.1, sides.0) };
            let right = sides == (CULL_NON_OPAQUE, CULL_OPAQUE) || sides == (CULL_NON_OPAQUE, 0) && self.only_culls_non_opaque((b, i));
            if !right {
                return None;
            }
            let [reg] = flow::regs(srcs(and).get(1 - k)?)[..] else { return None };
            Some((reg, *src_values(and, 1 - k).first()?))
        })
    }

    /// `v` without the clamp `max(-1, v)`, which a signed two-bit field needs when a ray may
    /// cull both faces (D3D12 does not let it).
    pub(super) fn clamped_cull(&self, v: Value) -> Value {
        let inner = self.f.writer(v).and_then(|(_, _, max)| {
            let k = (0..2).find(|&k| self.constant_source(max, k) == Some(u32::MAX))?;
            (max.name() == "v_max_i32").then(|| src_values(max, 1 - k).first().copied())?
        });
        inner.unwrap_or(v)
    }

    /// Whether the walk goes on with the opaque lanes alone after the compare at `opacity`:
    /// its answer narrows EXEC as it is (or is EXEC, `v_cmpx_eq`) and is negated nowhere, so
    /// no code of the walk's runs for a non-opaque triangle. A query does that with
    /// `RAY_FLAG_CULL_NON_OPAQUE`.
    pub(super) fn keeps_opaque_only(&self, opacity: (usize, usize)) -> bool {
        let compare = self.f.inst(opacity);
        if compare.name().contains("_ne_") {
            return false;
        }
        let mut masks: HashSet<Value> = compare.writes.iter().map(|w| w.1).collect();
        let mut narrows = compare.name().starts_with("v_cmpx");
        loop {
            let before = masks.len();
            for (_, inst) in self.insts() {
                let taken = |k: usize| src_values(inst, k).first().is_some_and(|v| masks.contains(v));
                if !inst.reads.iter().any(|r| masks.contains(&r.1) && r.0 != Reg::S(EXEC)) {
                    continue;
                }
                let name = inst.name();
                let negates = name == "s_not_b32"
                    || name == "s_xor_b32"
                    || matches!(name, "s_andn2_b32" | "s_andn2_saveexec_b32") && !(name == "s_andn2_b32" && taken(0) && !taken(1))
                    || name == "s_orn2_b32";
                if negates {
                    return false;
                }
                if name == "s_and_saveexec_b32" {
                    narrows = true;
                } else if name.starts_with("s_and_b32") || flow::is_move(inst) {
                    masks.extend(inst.writes.iter().filter(|w| w.0 != Reg::Scc).map(|w| w.1));
                }
            }
            if masks.len() == before {
                return narrows;
            }
        }
    }

    /// The place of the first instruction the title's code runs at, where the walk narrows
    /// EXEC to the non-opaque lanes by the opacity compare at `opacity` apart from that
    /// compare itself: a `saveexec` of the compare's negated answer (of the answer itself
    /// for a `ne`). `None` where it does not.
    pub(super) fn gate(&self, opacity: (usize, usize)) -> Option<(usize, usize)> {
        let compare = self.f.inst(opacity);
        if compare.name().starts_with("v_cmpx") {
            return None;
        }
        let ne = compare.name().contains("_ne_");
        let answers: Vec<Value> = compare.writes.iter().map(|w| w.1).collect();
        // Whether the mask `v` holds the lanes whose triangle is not opaque, and possibly
        // fewer: the answer (negated for `eq`), and-ed with other masks.
        let not_opaque = |v: Value| -> bool {
            let mut work = vec![(v, !ne)];
            let mut seen = HashSet::new();
            while let Some((v, negate)) = work.pop() {
                if !seen.insert((v, negate)) {
                    continue;
                }
                if answers.contains(&v) {
                    if !negate {
                        return true;
                    }
                    continue;
                }
                let Some((_, _, inst)) = self.f.writer(v) else { continue };
                let name = inst.name();
                let data = inst.reads.iter().filter(|r| r.0 != Reg::Scc && r.0 != Reg::S(EXEC));
                if name == "s_xor_b32" && (0..2).any(|k| self.constant_source(inst, k) == Some(u32::MAX)) || name == "s_not_b32" {
                    work.extend(data.map(|r| (r.1, !negate)));
                } else if name == "s_and_b32" && !negate {
                    work.extend(data.map(|r| (r.1, false)));
                } else if flow::is_move(inst) {
                    work.extend(data.map(|r| (r.1, negate)));
                }
            }
            false
        };
        let mut found = None;
        for (at, inst) in self.insts() {
            if inst.name() != "s_and_saveexec_b32" || !matches!(inst.fields, Fields::Sop { .. }) {
                continue;
            }
            if src_values(inst, 0).first().is_some_and(|&v| not_opaque(v)) {
                if found.is_some() {
                    return None;
                }
                found = Some((at.0, at.1 + 1));
            }
        }
        found
    }
}
