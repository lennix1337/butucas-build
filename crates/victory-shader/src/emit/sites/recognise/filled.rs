//! Registers a counted loop discards what it is entered with: the compiler's arrays of as many
//! slots as the loop has passes, rotated through registers and filled by `v_cndmask`s whose
//! masks are EXEC on one pass and empty on the others. The analysis of lanes does not count
//! passes, so it holds such a register live from whatever wrote it before the loop (a walk, for
//! its working values) to the reads in and after the loop.
//!
//! So the loop is run here, pass by pass, on one question a register: whether anything computed
//! from the value it is entered with can be seen. Sums of constants decide the selects' masks
//! and the loop's end; the value may pass through vector arithmetic and selects, must reach no
//! other instruction, and nothing may hold it when the loop ends. A loop that cannot be run so
//! discards nothing.

use std::collections::HashMap;

use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Exit, Inst, Program, Reg, VCC};

use super::flow::{Flow, Loop, constant, regs, srcs};

/// The most passes a loop is run for.
const PASSES: usize = 16;

/// Per edge into a loop, (the block before, the header): the vector registers whose values on
/// that edge the loop discards, in the lanes of the EXEC it is entered with.
pub(in crate::emit::sites) fn discarded(p: &Program) -> HashMap<(usize, usize), Vec<Reg>> {
    let f = Flow::new(p);
    let loops = f.loops();
    let mut out = HashMap::new();
    for l in &loops {
        // (one loop at a time: an inner one's passes are not counted)
        if loops.iter().any(|o| o.header != l.header && l.blocks.contains(&o.header)) {
            continue;
        }
        let order: Vec<usize> = f.order.iter().copied().filter(|b| l.blocks.contains(b)).collect();
        let selects = order.iter().flat_map(|&b| &p.blocks[b].insts).any(|i| i.name() == "s_cselect_b32" && exec_or_zero(i));
        if !selects {
            continue;
        }
        let held: Vec<Reg> = p.blocks[l.header]
            .phis
            .iter()
            .map(|ph| ph.reg)
            .filter(|r| matches!(r, Reg::V(_)))
            .filter(|&r| run(p, l, &order, r))
            .collect();
        if held.is_empty() {
            continue;
        }
        for &q in p.blocks[l.header].preds.iter().filter(|q| !l.blocks.contains(q)) {
            out.insert((q, l.header), held.clone());
        }
    }
    out
}

/// `s_cselect_b32 s, exec_lo, 0`: a mask that is every running lane or none.
fn exec_or_zero(inst: &Inst) -> bool {
    let src = srcs(inst);
    src.first() == Some(&Operand::Scalar { code: EXEC, dwords: 1 }) && src.get(1).and_then(constant) == Some(0)
}

/// What a scalar register holds on the pass being run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scalar {
    Number(u32),
    /// The lanes of an EXEC the run has seen ([`Lanes`]).
    Exec(usize),
}

/// The EXECs of a run, each a part of the one it narrowed; 0 is the one the loop was entered
/// with.
struct Lanes(Vec<usize>);

impl Lanes {
    fn narrowed(&mut self, of: usize) -> usize {
        self.0.push(of);
        self.0.len() - 1
    }

    /// Whether every lane of `part` is one of `whole`.
    fn within(&self, mut part: usize, whole: usize) -> bool {
        while part != whole && part != 0 {
            part = self.0[part];
        }
        part == whole
    }
}

/// The registers on the way into an instruction, as far as the run knows them.
#[derive(Debug, Clone, Default)]
struct State {
    /// The vector registers that hold, in some lane, something computed from the followed value,
    /// each with the EXECs in whose lanes it has been written anew since.
    tainted: HashMap<Reg, Vec<usize>>,
    /// The scalar registers, EXEC, VCC and SCC (1 or 0) with a known value.
    known: HashMap<Reg, Scalar>,
}

impl State {
    fn join(&mut self, other: &State) {
        for (r, anew) in &mut self.tainted {
            if let Some(theirs) = other.tainted.get(r) {
                anew.retain(|t| theirs.contains(t));
            }
        }
        for (r, theirs) in &other.tainted {
            self.tainted.entry(*r).or_insert_with(|| theirs.clone());
        }
        self.known.retain(|r, v| other.known.get(r) == Some(v));
    }

    /// The value of source `k` of `inst`.
    fn source(&self, inst: &Inst, k: usize) -> Option<Scalar> {
        let op = *srcs(inst).get(k)?;
        if let Some(c) = constant(&op) {
            return Some(Scalar::Number(c));
        }
        let Operand::Scalar { code, dwords: 1 } = op else { return None };
        self.known.get(&Reg::S(code)).copied()
    }

    fn number(&self, inst: &Inst, k: usize) -> Option<u32> {
        match self.source(inst, k)? {
            Scalar::Number(n) => Some(n),
            Scalar::Exec(_) => None,
        }
    }

    fn set(&mut self, r: Reg, v: Option<Scalar>) {
        match v {
            Some(v) => self.known.insert(r, v),
            None => self.known.remove(&r),
        };
    }

    /// Runs `inst`; `false`: the followed value reaches something that is not followed, or EXEC
    /// is not a part of the one the loop was entered with.
    fn step(&mut self, inst: &Inst, lanes: &mut Lanes) -> bool {
        let name = inst.name();
        let Some(&Scalar::Exec(exec)) = self.known.get(&Reg::S(EXEC)) else { return false };
        // What the instruction takes of the vector registers: of a select whose mask is all or
        // nothing, the one source every running lane takes.
        // (of a vector instruction its operands, not the old value of what it writes, which
        // only the lanes outside EXEC keep; an accumulating one adds to what it writes)
        let mut taken: Vec<Reg> = match &inst.fields {
            Fields::Valu(_) => {
                let sums = name.starts_with("v_mac_") || name.starts_with("v_fmac_");
                let added = sums.then(|| inst.writes.iter().map(|w| w.0)).into_iter().flatten();
                srcs(inst).iter().flat_map(regs).chain(added).collect()
            }
            _ => inst.reads.iter().map(|r| r.0).collect(),
        };
        taken.retain(|r| matches!(r, Reg::V(_)));
        if name == "v_cndmask_b32" && matches!(&inst.fields, Fields::Valu(v) if v.sdwa.is_none() && v.dpp.is_none()) {
            let mask = match srcs(inst).get(2) {
                Some(&Operand::Scalar { code, .. }) => Reg::S(code),
                _ => Reg::S(VCC),
            };
            let side = match self.known.get(&mask) {
                Some(&Scalar::Exec(m)) if lanes.within(exec, m) => Some(1),
                Some(Scalar::Number(0)) => Some(0),
                _ => None,
            };
            if let Some(side) = side {
                taken = match srcs(inst).get(side) {
                    Some(&Operand::Vector { reg, .. }) => vec![Reg::V(reg)],
                    _ => Vec::new(),
                };
            }
        }
        let carried =
            taken.iter().any(|r| self.tainted.get(r).is_some_and(|anew| !anew.iter().any(|&t| lanes.within(exec, t))));
        if carried {
            let arithmetic = matches!(&inst.fields, Fields::Valu(v) if v.dpp.is_none())
                && !name.starts_with("v_cmp")
                && !name.starts_with("v_read")
                && !name.starts_with("v_writelane")
                && !name.starts_with("v_permlane")
                // (a carry out is VCC)
                && inst.writes.iter().all(|w| matches!(w.0, Reg::V(_)));
            if !arithmetic {
                return false;
            }
        }
        // Scalar results, from the registers as they were.
        let number = |v: u32| Some(Scalar::Number(v));
        let result = match name {
            "s_mov_b32" => self.source(inst, 0),
            "s_add_i32" | "s_add_u32" => self.number(inst, 0).zip(self.number(inst, 1)).and_then(|(a, b)| number(a.wrapping_add(b))),
            "s_lshr_b32" => self.number(inst, 0).zip(self.number(inst, 1)).and_then(|(a, b)| number(a >> (b & 31))),
            "s_cselect_b32" => match self.known.get(&Reg::Scc) {
                Some(Scalar::Number(1)) => self.source(inst, 0),
                Some(Scalar::Number(0)) => self.source(inst, 1),
                _ => None,
            },
            "s_cmp_eq_u32" | "s_cmp_eq_i32" => {
                self.number(inst, 0).zip(self.number(inst, 1)).and_then(|(a, b)| number(u32::from(a == b)))
            }
            // (saves the EXEC it found)
            "s_and_saveexec_b32" => Some(Scalar::Exec(exec)),
            _ => None,
        };
        let narrows = name == "s_and_saveexec_b32" || name.starts_with("v_cmpx");
        for &(r, _) in &inst.writes {
            match r {
                // (`v_writelane` writes one lane, whatever EXEC)
                Reg::V(_) if name.starts_with("v_writelane") => {}
                Reg::V(_) if carried => {
                    self.tainted.insert(r, Vec::new());
                }
                Reg::V(_) if exec == 0 => {
                    self.tainted.remove(&r);
                }
                Reg::V(_) => {
                    if let Some(anew) = self.tainted.get_mut(&r) {
                        anew.push(exec);
                    }
                }
                Reg::S(EXEC) => {
                    let new = if narrows { Some(Scalar::Exec(lanes.narrowed(exec))) } else { result };
                    self.set(r, new);
                }
                // (SCC of anything but the compares run here is not known)
                Reg::Scc if !name.starts_with("s_cmp_eq_") => self.set(r, None),
                _ => self.set(r, result),
            }
        }
        true
    }
}

/// Runs loop `l` (`order`: its blocks in reverse postorder) with `held`'s value on the way in
/// followed; whether nothing sees it.
fn run(p: &Program, l: &Loop, order: &[usize], held: Reg) -> bool {
    let latches: Vec<usize> = p.blocks[l.header].preds.iter().copied().filter(|q| l.blocks.contains(q)).collect();
    let &[latch] = latches.as_slice() else { return false };
    // The way in: EXEC as it is, and the counters' constants.
    let mut entry = State { tainted: HashMap::from([(held, Vec::new())]), known: HashMap::from([(Reg::S(EXEC), Scalar::Exec(0))]) };
    let mut lanes = Lanes(vec![0]);
    for (reg, value) in entered(p, l) {
        entry.known.insert(reg, Scalar::Number(value));
    }
    for _ in 0..PASSES {
        let mut after: HashMap<usize, State> = HashMap::new();
        for &b in order {
            let mut state = if b == l.header {
                entry.clone()
            } else {
                let mut ins = p.blocks[b].preds.iter().filter_map(|q| after.get(q));
                let Some(mut state) = ins.next().cloned() else { return false };
                ins.for_each(|o| state.join(o));
                state
            };
            if !p.blocks[b].insts.iter().all(|inst| state.step(inst, &mut lanes)) {
                return false;
            }
            // (no way out but by the back edge's block)
            if b != latch && p.blocks[b].exit.successors().iter().any(|s| !l.blocks.contains(s)) {
                return false;
            }
            after.insert(b, state);
        }
        let Some(end) = after.remove(&latch) else { return false };
        let Exit::Branch { taken, not_taken } = p.blocks[latch].exit else { return false };
        let wanted = match p.blocks[latch].insts.last().map(Inst::name) {
            Some("s_cbranch_scc0") => 0,
            Some("s_cbranch_scc1") => 1,
            _ => return false,
        };
        let Some(&Scalar::Number(scc)) = end.known.get(&Reg::Scc) else { return false };
        match if scc == wanted { taken } else { not_taken } {
            s if s == l.header => entry = end,
            s if !l.blocks.contains(&s) => return end.tainted.is_empty(),
            _ => return false,
        }
    }
    false
}

/// The scalar registers that hold one constant on every way into loop `l`, as moves before it
/// give them.
fn entered(p: &Program, l: &Loop) -> Vec<(Reg, u32)> {
    let header = &p.blocks[l.header];
    header
        .phis
        .iter()
        .filter(|ph| matches!(ph.reg, Reg::S(_)))
        .filter_map(|ph| {
            let mut values = header.preds.iter().zip(&ph.args).filter(|(q, _)| !l.blocks.contains(q)).map(|(_, &a)| {
                let writer = p.blocks.iter().flat_map(|b| &b.insts).find(|i| i.writes.iter().any(|w| w.1 == a))?;
                (writer.name() == "s_mov_b32").then(|| srcs(writer).first().and_then(constant)).flatten()
            });
            let first = values.next()??;
            values.all(|v| v == Some(first)).then_some((ph.reg, first))
        })
        .collect()
}
