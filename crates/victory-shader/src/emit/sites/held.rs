//! What a compare of a register with a constant says of the lanes that pass it. The compiler
//! writes a flag as a number (`v_mov_b32 v, -1` in a branch, another number before it) and asks
//! for it later with `v_cmpx_eq`; the conditions of the lanes hold the compare as an atom of its
//! own, so a lane that passes it is not known to have taken the branch, and a register the
//! branch wrote anew stays live for it. Here the guards under such a compare also say that the
//! lane is one in which the register may hold the constant: the same set of lanes, named closer.

use std::collections::HashMap;

use super::Lanes;
use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Reg, Value, reverse_postorder};
use crate::structure::Bool;

/// The constant and vector register `inst`, a `v_cmpx_eq` of 32 bits, compares.
fn compared(inst: &Inst) -> Option<(u32, Reg)> {
    if !matches!(inst.name(), "v_cmpx_eq_u32" | "v_cmpx_eq_i32") {
        return None;
    }
    let Fields::Valu(v) = &inst.fields else { return None };
    if v.sdwa.is_some() || v.dpp.is_some() {
        return None;
    }
    let &[a, b, ..] = v.src.as_slice() else { return None };
    match (super::constant(&a), super::constant(&b), a, b) {
        (Some(k), None, _, Operand::Vector { reg, .. }) | (None, Some(k), Operand::Vector { reg, .. }, _) => Some((k, Reg::V(reg))),
        _ => None,
    }
}

impl Lanes<'_> {
    /// Names the lanes of each guard under a compare of a register with a constant closer, by
    /// the writes of the register that reach the compare.
    pub(super) fn narrow_by_constants(&mut self) {
        let p = self.p;
        for block in &p.blocks {
            for inst in &block.insts {
                let Some((k, reg)) = compared(inst) else { continue };
                let (Some(value), Some(exec)) = (inst.read(reg), inst.write(Reg::S(EXEC))) else { continue };
                let held = self.may_hold(reg, value, k);
                // (code kept outside the walks must not come to run under a condition of a
                // walk's, which the substitution takes away)
                if held == Bool::TRUE || self.forget_walks(held) != held {
                    continue;
                }
                for (b, block) in p.blocks.iter().enumerate() {
                    for (i, under) in block.insts.iter().enumerate() {
                        if under.read(Reg::S(EXEC)) == Some(exec) {
                            let guard = match self.guards[b][i] {
                                Some(g) => self.b.and(g, held),
                                None => held,
                            };
                            self.guards[b][i] = Some(guard);
                        }
                    }
                }
            }
        }
    }

    /// The lanes in which `value`, of the vector register `reg`, may be `k`: those where no
    /// write of another constant was the last. Entry values and every other write may.
    fn may_hold(&mut self, reg: Reg, value: Value, k: u32) -> Bool {
        let p = self.p;
        let order = reverse_postorder(&p.blocks);
        // (values of the register nothing writes: whatever the lane came in with)
        let mut of: HashMap<Value, Bool> = HashMap::new();
        for block in &p.blocks {
            let read = block.insts.iter().filter_map(|i| i.read(reg));
            let joined = block.phis.iter().filter(|ph| ph.reg == reg).flat_map(|ph| ph.args.iter().copied());
            for v in read.chain(joined) {
                if !self.defs.contains_key(&v) {
                    of.insert(v, Bool::TRUE);
                }
            }
        }
        let mut changed = true;
        while changed && !self.b.overflowed() {
            changed = false;
            for &b in &order {
                let block = &p.blocks[b];
                for ph in block.phis.iter().filter(|ph| ph.reg == reg) {
                    let c = self.phi(&of, b, ph);
                    changed |= super::raise(self, &mut of, ph.value, c);
                }
                for (i, inst) in block.insts.iter().enumerate() {
                    let Some(w) = inst.write(reg) else { continue };
                    let other = inst.name() == "v_mov_b32"
                        && matches!(&inst.fields, Fields::Valu(v) if v.sdwa.is_none() && v.dpp.is_none()
                            && v.src.first().and_then(super::constant).is_some_and(|c| c != k));
                    let new = if other { Bool::FALSE } else { Bool::TRUE };
                    let c = self.written(&of, inst, b, i, reg, new);
                    changed |= super::raise(self, &mut of, w, c);
                }
            }
        }
        match of.get(&value) {
            _ if self.b.overflowed() => Bool::TRUE,
            Some(&c) => c,
            None => Bool::FALSE,
        }
    }
}
