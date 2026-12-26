//! What a walk leaves in one register, as the code after it reads it.

use std::collections::HashSet;

use crate::gfx10::Operand;
use crate::ir::{Reg, Value};

use super::flow::{Def, srcs};
use super::Walked;

impl Walked<'_, '_> {
    /// Whether the walk uses `reg` only to spill scalars into its lanes: it writes it a lane at
    /// a time (`v_writelane_b32`), and otherwise only to fill it first from a scalar or a
    /// constant.
    pub(super) fn only_lane_writes(&self, reg: Reg) -> bool {
        let mut lanes = false;
        let spill = self.insts().into_iter().filter(|(_, i)| i.write(reg).is_some()).all(|(_, i)| {
            let lane = i.name() == "v_writelane_b32";
            lanes |= lane;
            lane || i.name() == "v_mov_b32" && !matches!(srcs(i).first(), Some(Operand::Vector { .. }) | None)
        });
        spill && lanes
    }

    /// The values of this walk's that register `reg` can still hold where it has value `v`:
    /// back through joins and through the writes of `reg` outside the walk, which keep the
    /// old value in the lanes they pass by. What such a write itself puts there (a move from
    /// another register among them) is not the walk's value of `reg`.
    pub(super) fn left_in(&self, reg: Reg, v: Value) -> Vec<Value> {
        let p = self.f.p;
        let mut out = Vec::new();
        let mut work = vec![v];
        let mut seen = HashSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match self.f.def(v) {
                Def::Entry => {}
                Def::Phi(b, k) if !self.inside(b) => work.extend(p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) if !self.inside(b) => work.extend(p.blocks[b].insts[i].read(reg)),
                _ => out.push(v),
            }
        }
        out
    }
}
