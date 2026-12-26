//! Data flow over a program in SSA form, for the walk recogniser: who defines a value, the
//! loops, the nearest common post-dominator, operands per dword, and the values a value can
//! be a copy of.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{Inst, Program, Reg, VCC, Value, idoms, reverse_postorder};

/// What makes a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Def {
    /// Instruction `.1` of block `.0`.
    Inst(usize, usize),
    /// Phi `.1` of block `.0`.
    Phi(usize, usize),
    /// A register on entry to the program (and any value nothing writes).
    Entry,
}

/// A natural loop.
#[derive(Debug)]
pub(super) struct Loop {
    pub header: usize,
    pub blocks: BTreeSet<usize>,
}

pub(super) struct Flow<'a> {
    pub p: &'a Program,
    defs: HashMap<Value, Def>,
    /// Blocks reached from the entry, in reverse postorder.
    pub order: Vec<usize>,
    /// Per block its place in [`Self::order`] (`usize::MAX`: not reached).
    index: Vec<usize>,
    idom: Vec<usize>,
}

impl<'a> Flow<'a> {
    pub(super) fn new(p: &'a Program) -> Self {
        let order = reverse_postorder(&p.blocks);
        let mut index = vec![usize::MAX; p.blocks.len()];
        for (i, &b) in order.iter().enumerate() {
            index[b] = i;
        }
        let idom = idoms(&p.blocks, &order, &index);
        let mut defs = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (k, ph) in block.phis.iter().enumerate() {
                defs.insert(ph.value, Def::Phi(b, k));
            }
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    defs.insert(v, Def::Inst(b, i));
                }
            }
        }
        Flow { p, defs, order, index, idom }
    }

    pub(super) fn def(&self, v: Value) -> Def {
        self.defs.get(&v).copied().unwrap_or(Def::Entry)
    }

    pub(super) fn inst(&self, at: (usize, usize)) -> &'a Inst {
        &self.p.blocks[at.0].insts[at.1]
    }

    /// The instruction that writes `v`, with its place.
    pub(super) fn writer(&self, v: Value) -> Option<(usize, usize, &'a Inst)> {
        match self.def(v) {
            Def::Inst(b, i) => Some((b, i, self.inst((b, i)))),
            _ => None,
        }
    }

    pub(super) fn dominates(&self, a: usize, mut b: usize) -> bool {
        if self.index[a] == usize::MAX || self.index[b] == usize::MAX {
            return false;
        }
        loop {
            if a == b {
                return true;
            }
            if self.idom[b] == b {
                return false;
            }
            b = self.idom[b];
        }
    }

    /// The natural loops, one per header.
    pub(super) fn loops(&self) -> Vec<Loop> {
        let mut by: HashMap<usize, BTreeSet<usize>> = HashMap::new();
        for &b in &self.order {
            for h in self.p.blocks[b].exit.successors() {
                if self.index[h] > self.index[b] || !self.dominates(h, b) {
                    continue;
                }
                let set = by.entry(h).or_default();
                set.insert(h);
                let mut work = vec![b];
                while let Some(x) = work.pop() {
                    if set.insert(x) {
                        work.extend(self.p.blocks[x].preds.iter().copied().filter(|&q| self.index[q] != usize::MAX));
                    }
                }
            }
        }
        let mut out: Vec<Loop> = by.into_iter().map(|(header, blocks)| Loop { header, blocks }).collect();
        out.sort_by_key(|l| (l.blocks.len(), l.header));
        out
    }

    /// The nearest block on every way from each of `from` to the program's end; `None` when
    /// there is none but the end itself.
    pub(super) fn common_post_dominator(&self, from: &[usize]) -> Option<usize> {
        let n = self.p.blocks.len();
        // Post-dominator sets as immediate post-dominators over the reversed graph, the
        // end a block of its own (`n`).
        let mut succ: Vec<Vec<usize>> = self.p.blocks.iter().map(|b| b.exit.successors()).collect();
        for s in &mut succ {
            if s.is_empty() {
                s.push(n);
            }
        }
        succ.push(Vec::new());
        let mut preds = vec![Vec::new(); n + 1];
        for (b, s) in succ.iter().enumerate() {
            for &t in s {
                preds[t].push(b);
            }
        }
        let mut seen = vec![false; n + 1];
        let mut post = Vec::new();
        let mut stack = vec![(n, 0usize)];
        seen[n] = true;
        while let Some((b, k)) = stack.pop() {
            if k < preds[b].len() {
                stack.push((b, k + 1));
                let t = preds[b][k];
                if !seen[t] {
                    seen[t] = true;
                    stack.push((t, 0));
                }
            } else {
                post.push(b);
            }
        }
        post.reverse();
        let mut index = vec![usize::MAX; n + 1];
        for (i, &b) in post.iter().enumerate() {
            index[b] = i;
        }
        let mut ip = vec![usize::MAX; n + 1];
        ip[n] = n;
        let meet = |ip: &[usize], mut a: usize, mut c: usize| {
            while a != c {
                while index[a] > index[c] {
                    a = ip[a];
                }
                while index[c] > index[a] {
                    c = ip[c];
                }
            }
            a
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &b in post.iter().skip(1) {
                let mut new = usize::MAX;
                for &q in succ[b].iter().filter(|&&q| ip[q] != usize::MAX) {
                    new = if new == usize::MAX { q } else { meet(&ip, q, new) };
                }
                if ip[b] != new {
                    ip[b] = new;
                    changed = true;
                }
            }
        }
        let mut common = *from.first()?;
        for &b in from {
            if ip[b] == usize::MAX {
                return None;
            }
            common = meet(&ip, common, b);
        }
        (common < n).then_some(common)
    }

    /// The values `v` can be a copy of: itself, and through phis, plain moves (with the old
    /// value the lanes outside the move's guard keep), first-lane reads, lane reads and
    /// writes of a spilled scalar, and, with `selects`, both sides of a select.
    pub(super) fn copies(&self, v: Value, selects: bool) -> BTreeSet<Value> {
        let mut seen = HashSet::new();
        let mut work = vec![v];
        let mut out = BTreeSet::new();
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            match self.def(v) {
                Def::Entry => {
                    out.insert(v);
                }
                Def::Phi(b, k) => work.extend(self.p.blocks[b].phis[k].args.iter().copied()),
                Def::Inst(b, i) => {
                    let inst = self.inst((b, i));
                    let name = inst.name();
                    if is_move(inst) {
                        let from = src_values(inst, 0);
                        work.extend(dword_of(inst, v, &from));
                        // (a guarded vector move keeps the old value in the other lanes)
                        if let Some(w) = inst.writes.iter().find(|w| w.1 == v) {
                            work.extend(inst.read(w.0));
                        }
                    } else if selects && is_select(name) {
                        work.extend(dword_of(inst, v, &src_values(inst, 0)));
                        work.extend(dword_of(inst, v, &src_values(inst, 1)));
                        if let Some(w) = inst.writes.iter().find(|w| w.1 == v) {
                            work.extend(inst.read(w.0));
                        }
                    } else {
                        out.insert(v);
                    }
                }
            }
        }
        out
    }
}

/// An instruction that copies its source.
pub(super) fn is_move(inst: &Inst) -> bool {
    let plain = match &inst.fields {
        Fields::Valu(v) => v.sdwa.is_none() && v.dpp.is_none() && v.neg == 0 && v.abs == 0 && !v.clamp && v.omod == 0,
        _ => true,
    };
    plain
        && matches!(
            inst.name(),
            "v_mov_b32" | "s_mov_b32" | "s_mov_b64" | "v_readfirstlane_b32" | "v_readlane_b32" | "v_writelane_b32"
        )
}

pub(super) fn is_select(name: &str) -> bool {
    matches!(name, "v_cndmask_b32" | "s_cselect_b32" | "s_cselect_b64")
}

/// The source operands of `inst`, in assembler order.
pub(super) fn srcs(inst: &Inst) -> Vec<Operand> {
    match &inst.fields {
        Fields::Valu(v) => v.src.clone(),
        Fields::Sop { src, imm, .. } => {
            let mut out = src.clone();
            if let Some(imm) = imm {
                out.push(Operand::Literal(u32::from(*imm)));
            }
            out
        }
        Fields::Image { addr, rsrc, .. } => addr.iter().copied().chain([*rsrc]).collect(),
        Fields::Flat { addr, saddr, data, .. } => addr.iter().chain(saddr.iter()).chain(data.iter()).copied().collect(),
        Fields::Smem { base, soffset, .. } => vec![*base, *soffset],
        Fields::Buffer { addr, rsrc, soffset, data, .. } => {
            let mut out = vec![*addr, *rsrc, *soffset];
            if inst.name().contains("store") || inst.name().contains("atomic") {
                out.extend(data.iter().copied());
            }
            out
        }
        Fields::Ds { addr, data, .. } => addr.iter().copied().chain(data.iter().copied()).collect(),
        _ => Vec::new(),
    }
}

/// The registers of an operand, per dword.
pub(super) fn regs(op: &Operand) -> Vec<Reg> {
    match *op {
        Operand::Scalar { code, dwords } if code != NULL => (0..dwords).map(|k| Reg::S(code + k)).collect(),
        Operand::Vector { reg, dwords } => (0..dwords).map(|k| Reg::V(reg + k)).collect(),
        _ => Vec::new(),
    }
}

/// The values source `k` of `inst` reads, one per dword. A select's condition that is
/// the implicit VCC is found too.
pub(super) fn src_values(inst: &Inst, k: usize) -> Vec<Value> {
    srcs(inst).get(k).map(|o| regs(o).iter().filter_map(|&r| inst.read(r)).collect()).unwrap_or_default()
}

/// The value of `from` (one per dword of a source) that the write of `v` takes: for a
/// wider instruction the dword at `v`'s place among the writes.
fn dword_of(inst: &Inst, v: Value, from: &[Value]) -> Option<Value> {
    let at = inst.writes.iter().position(|w| w.1 == v).unwrap_or(0);
    from.get(at).or_else(|| from.first()).copied()
}

/// The value of an integer or float constant operand, as its bits.
pub(super) fn constant(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Const(c @ 128..=192) => Some(u32::from(c - 128)),
        Operand::Const(c @ 193..=208) => Some((192 - i32::from(c)) as u32),
        Operand::Const(240) => Some(0.5f32.to_bits()),
        Operand::Const(241) => Some((-0.5f32).to_bits()),
        Operand::Const(242) => Some(1.0f32.to_bits()),
        Operand::Const(243) => Some((-1.0f32).to_bits()),
        Operand::Const(244) => Some(2.0f32.to_bits()),
        Operand::Const(245) => Some((-2.0f32).to_bits()),
        Operand::Literal(x) => Some(x),
        _ => None,
    }
}

/// Whether `inst` is a compare: its result a lane mask or SCC.
pub(super) fn is_compare(inst: &Inst) -> bool {
    let name = inst.name();
    name.starts_with("v_cmp") || name.starts_with("s_cmp") || name.starts_with("s_bitcmp")
}

/// The mask register a select reads.
pub(super) fn select_mask(inst: &Inst) -> Option<Value> {
    match inst.name() {
        "v_cndmask_b32" => {
            let reg = match srcs(inst).get(2) {
                Some(&Operand::Scalar { code, .. }) => Reg::S(code),
                _ => Reg::S(VCC),
            };
            inst.read(reg)
        }
        _ => inst.read(Reg::Scc),
    }
}
