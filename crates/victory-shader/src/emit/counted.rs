//! Loops that count to a literal (`VICTORY_COUNTED_LOOPS`, `lower::counted_loops`): they end by what the code
//! states, so the hang guard (`lower::LOOP_LIMIT`, 128 passes in a pixel program, 256 in a vertex or mesh one)
//! only cuts them short and is left off.
//!
//! The shape, on the IR's SSA values: the header has one back edge, from a block ending in `s_cbranch_scc0/1`;
//! SCC there is a 32-bit `s_cmp`/`s_cmpk` of a value with a constant; that value is a join of the header plus
//! constants, and the join takes one constant from every entry and itself plus a constant from the back edge
//! (scalar adds and plain copies only, so a merge of two paths stops the walk and the loop keeps the guard). Every
//! pass goes through the one back edge, so the count is an upper bound whatever other exits the loop has.

use std::collections::HashMap;

use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, Inst, Program, Reg, Value};

/// A loop that counts further keeps the guard: an unexpectedly large pixel
/// loop can hold the card for seconds even if it eventually exits. This covers
/// fixed-count lighting integrations while avoiding the upstream million-pass cap.
const FOLLOWED: u32 = 1 << 12;

fn immediate(op: Operand) -> Option<u32> {
    match op {
        // the integers 0 to 64 and -1 to -16, not the float constants
        Operand::Const(c @ 128..=208) => crate::resource::inline(c),
        Operand::Literal(n) => Some(n),
        _ => None,
    }
}

/// A 32-bit compare of a register with a constant: relation, whether signed, the constant, the register's value.
fn compare(inst: &Inst) -> Option<(&'static str, bool, u32, Value)> {
    let name = inst.name();
    let (short, rest) = match name.strip_prefix("s_cmpk_") {
        Some(rest) => (true, rest),
        None => (false, name.strip_prefix("s_cmp_")?),
    };
    let (rel, ty) = rest.split_once('_')?;
    let signed = match ty {
        "i32" => true,
        "u32" => false,
        _ => return None,
    };
    let rel = *["eq", "lg", "gt", "ge", "lt", "le"].iter().find(|&&r| r == rel)?;
    let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
    let k = match (short, src.as_slice(), imm) {
        (true, [Operand::Scalar { dwords: 1, .. }], Some(k)) if signed => *k as i16 as i32 as u32,
        (true, [Operand::Scalar { dwords: 1, .. }], Some(k)) => u32::from(*k),
        (false, [Operand::Scalar { dwords: 1, .. }, k], _) => immediate(*k)?,
        _ => return None,
    };
    let [(Reg::S(_), v)] = inst.reads.as_slice() else { return None };
    Some((rel, signed, k, *v))
}

fn holds(rel: &str, signed: bool, a: u32, b: u32) -> bool {
    let order = if signed { (a as i32).cmp(&(b as i32)) } else { a.cmp(&b) };
    match rel {
        "eq" => order.is_eq(),
        "lg" => order.is_ne(),
        "gt" => order.is_gt(),
        "ge" => order.is_ge(),
        "lt" => order.is_lt(),
        _ => order.is_le(),
    }
}

/// A register stepped by a constant: the value stepped and the step.
fn stepped(inst: &Inst) -> Option<(Value, u32)> {
    let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
    let [(Reg::S(_), from)] = inst.reads.as_slice() else { return None };
    let step = match (inst.name(), src.as_slice(), imm) {
        ("s_add_i32" | "s_add_u32", [Operand::Scalar { dwords: 1, .. }, k], _)
        | ("s_add_i32" | "s_add_u32", [k, Operand::Scalar { dwords: 1, .. }], _) => immediate(*k)?,
        ("s_sub_i32" | "s_sub_u32", [Operand::Scalar { dwords: 1, .. }, k], _) => immediate(*k)?.wrapping_neg(),
        ("s_addk_i32", [], Some(k)) => *k as i16 as i32 as u32,
        _ => return None,
    };
    Some((*from, step))
}

/// A program's values by the instruction that makes each.
pub(super) struct Counted<'a> {
    p: &'a Program,
    made: HashMap<Value, (usize, usize)>,
}

impl<'a> Counted<'a> {
    pub(super) fn new(p: &'a Program) -> Self {
        let mut made = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    made.insert(v, (b, i));
                }
            }
        }
        Self { p, made }
    }

    fn inst(&self, v: Value) -> Option<&'a Inst> {
        let &(b, i) = self.made.get(&v)?;
        Some(&self.p.blocks[b].insts[i])
    }

    /// `v`, or what it is a plain scalar copy of.
    fn source(&self, mut v: Value) -> Value {
        for _ in 0..8 {
            let Some(inst) = self.inst(v) else { break };
            let Fields::Sop { src, .. } = &inst.fields else { break };
            let ("s_mov_b32", [Operand::Scalar { dwords: 1, .. }], [(Reg::S(_), from)]) =
                (inst.name(), src.as_slice(), inst.reads.as_slice())
            else {
                break;
            };
            v = *from;
        }
        v
    }

    /// `v` as a value plus a constant, under its constant steps and copies.
    fn plus(&self, v: Value) -> (Value, u32) {
        let (mut v, mut by) = (self.source(v), 0u32);
        for _ in 0..64 {
            let Some((from, step)) = self.inst(v).and_then(stepped) else { break };
            by = by.wrapping_add(step);
            v = self.source(from);
        }
        (v, by)
    }

    /// The constant `v` is, where one instruction says so.
    fn constant(&self, v: Value) -> Option<u32> {
        let inst = self.inst(self.source(v))?;
        let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
        match (inst.name(), src.as_slice(), imm) {
            ("s_mov_b32", [k], _) => immediate(*k),
            ("s_movk_i32", [], Some(k)) => Some(*k as i16 as i32 as u32),
            _ => None,
        }
    }

    /// The passes the loop at `header` makes per entry, if it counts to a literal. `back` tells which of the
    /// header's predecessors are back edges.
    pub(super) fn passes(&self, header: usize, back: impl Fn(usize) -> bool) -> Option<u32> {
        let h = &self.p.blocks[header];
        let mut latches = h.preds.iter().enumerate().filter(|&(_, &q)| back(q));
        let (at, &latch) = latches.next()?;
        if latches.next().is_some() {
            return None;
        }
        let l = &self.p.blocks[latch];
        let Exit::Branch { taken, not_taken } = l.exit else { return None };
        if (taken == header) == (not_taken == header) {
            return None;
        }
        let branch = l.insts.last()?;
        let on = match branch.name() {
            "s_cbranch_scc1" => true,
            "s_cbranch_scc0" => false,
            _ => return None,
        };
        // the back edge is taken while the compare gives this
        let stays = on == (taken == header);
        let scc = branch.reads.iter().find(|r| r.0 == Reg::Scc)?.1;
        let (rel, signed, k, tested) = compare(self.inst(scc)?)?;
        let (join, ahead) = self.plus(tested);
        let join = h.phis.iter().find(|f| f.value == join)?;
        if join.args.len() != h.preds.len() {
            return None;
        }
        let (mut start, mut step) = (None, 0);
        for (i, &arg) in join.args.iter().enumerate() {
            if i == at {
                let (from, by) = self.plus(arg);
                if from != join.value || by == 0 {
                    return None;
                }
                step = by;
            } else {
                let c = self.constant(arg)?;
                if start.is_some_and(|s| s != c) {
                    return None;
                }
                start = Some(c);
            }
        }
        let mut c = start?;
        for n in 1..=FOLLOWED {
            if holds(rel, signed, c.wrapping_add(ahead), k) != stays {
                return Some(n);
            }
            c = c.wrapping_add(step);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::Counted;
    use crate::ir;

    fn passes(words: &[u32]) -> Option<u32> {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = ir::build(&code, false, 256).expect("synthetic scalar loop");
        let header = p
            .blocks
            .iter()
            .enumerate()
            .find(|(i, b)| b.preds.contains(i))
            .map(|(i, _)| i)
            .expect("single loop header");
        Counted::new(&p).passes(header, |pred| pred == header)
    }

    fn sample_loop(samples: u32) -> Vec<u32> {
        vec![
            0xBE80_0380, // s_mov_b32 s0, 0
            0x8000_8100, // s_add_u32 s0, s0, 1
            0xBF07_FF00, // s_cmp_lg_u32 s0, literal
            samples,
            0xBF85_FFFC, // s_cbranch_scc1 back to the add
            0xBF81_0000, // s_endpgm
        ]
    }

    #[test]
    fn fixed_count_pixel_integrations_can_finish_after_the_old_guard() {
        assert_eq!(passes(&sample_loop(256)), Some(256));
        assert_eq!(passes(&sample_loop(512)), Some(512));
        assert_eq!(passes(&sample_loop(1024)), Some(1024));
    }

    #[test]
    fn data_dependent_and_excessive_loops_keep_the_guard() {
        let mut variable = sample_loop(512);
        variable[2] = 0xBF07_0100; // s_cmp_lg_u32 s0, s1 (unknown at entry)
        variable.remove(3); // no literal operand
        variable[3] = 0xBF85_FFFD; // branch offset after removing the literal
        assert_eq!(passes(&variable), None);
        assert_eq!(passes(&sample_loop(4097)), None);
    }

    #[test]
    fn several_constant_steps_per_pass_are_counted_together() {
        let mut words = sample_loop(1024);
        words.insert(2, 0x8000_8100); // second increment on each pass
        words[5] = 0xBF85_FFFB; // back to the first increment
        assert_eq!(passes(&words), Some(512));
    }

    #[test]
    fn scalar_counter_can_wrap_32_bits_and_still_terminate() {
        let mut words = sample_loop(2);
        // s_mov_b32 s0, literal -2, so four additions reach 2 across 0.
        words[0] = 0xBE80_03FF;
        words.insert(1, 0xFFFF_FFFE);
        assert_eq!(passes(&words), Some(4));
    }

    #[test]
    fn unreachable_scalar_comparison_never_loses_its_guard() {
        // Counter visits only even numbers; an equality test for 1 cannot end.
        let mut words = sample_loop(1);
        words[1] = 0x8000_8200; // s_add_u32 s0, s0, 2
        assert_eq!(passes(&words), None);
        assert_eq!(passes(&sample_loop(4096)), Some(4096));
        assert_eq!(passes(&sample_loop(4097)), None);
    }
}
