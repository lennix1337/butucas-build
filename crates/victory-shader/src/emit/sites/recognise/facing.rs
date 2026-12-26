//! A candidate body that makes the hit kind itself: the walk was compiled with code of the
//! title's between the parts of the hit kind, so that code starts with them. It reads the
//! denominator's sign and the instance's flip bit. The query says front or back, so the
//! first is given as 1 with the sign that makes the body's own select give 0xFE on a front
//! face, and the second as 0 (the query's front face holds the instance's winding).

use crate::ir::{Inst, Program, Reg, Value};

use super::super::{Meaning, Range, range_insts, reads_of};
use super::Walked;
use super::flow::{self, Def, src_values};

/// Whether the candidate code reads the answer of a compare at one of `passed`, the places
/// of the hit kind's parts that stand before it.
pub(super) fn reads_passed(p: &Program, range: &Range, passed: &[(usize, usize)]) -> bool {
    let masks: Vec<Value> = passed
        .iter()
        .map(|&(b, i)| &p.blocks[b].insts[i])
        .filter(|i| flow::is_compare(i))
        .flat_map(|i| i.writes.iter().map(|w| w.1))
        .collect();
    range_insts(p, range).any(|i| i.reads.iter().any(|r| masks.contains(&r.1)))
}

/// The meaning of candidate register `reg` where the body reads what it brings in only to
/// make the hit kind: the reciprocal of the denominator by its sign, or the word of the
/// flip bit by that bit.
pub(super) fn candidate(w: &Walked, range: &Range, reg: Reg) -> Option<Meaning> {
    let p = w.f.p;
    // (what the walk brings in: the values the candidate code reads and does not make)
    let brought = |v: Value| match w.f.def(v) {
        Def::Inst(b, i) => !range.contains(b, i),
        Def::Phi(b, _) => b == range.c.0 || !range.blocks[b],
        Def::Entry => false,
    };
    // (its operands: not the old value a guarded write keeps)
    let operand = |i: &Inst| reads_of(p, i).contains(&reg).then(|| i.read(reg)).flatten();
    let read: Vec<Value> = range_insts(p, range).filter_map(operand).filter(|&v| brought(v)).collect();
    let read = read.as_slice();
    let reads = |i: &Inst| operand(i).is_some_and(|v| read.contains(&v));
    let mut readers = range_insts(p, range).filter(|i| reads(i)).peekable();
    let first = *readers.peek()?;
    if first.name() == "v_bfe_u32" {
        let flip = |i: &Inst| i.name() == "v_bfe_u32" && w.constant_source(i, 1) == Some(1) && w.constant_source(i, 2) == Some(1);
        return readers.all(flip).then_some(Meaning::Zero);
    }
    if !read.iter().all(|&v| w.reciprocal(v)) {
        return None;
    }
    let mut front_positive = None;
    for compare in readers {
        let positive = front_is_positive(w, range, compare, read)?;
        if front_positive.is_some_and(|f| f != positive) {
            return None;
        }
        front_positive = Some(positive);
    }
    front_positive.map(Meaning::Facing)
}

/// For `compare`, a sign test of a value of `read` whose answer only chooses between the
/// hit kinds: whether a front face's value is the positive one.
fn front_is_positive(w: &Walked, range: &Range, compare: &Inst, read: &[Value]) -> Option<bool> {
    let value = |k: usize| src_values(compare, k).first().is_some_and(|v| read.contains(v));
    let zero = |k: usize| w.constant_source(compare, k) == Some(0);
    // (whether a positive value sets the answer)
    let sets = match compare.name() {
        "v_cmp_lt_f32" if zero(0) && value(1) => true,
        "v_cmp_lt_f32" if value(0) && zero(1) => false,
        "v_cmp_gt_f32" if zero(0) && value(1) => false,
        "v_cmp_gt_f32" if value(0) && zero(1) => true,
        _ => return None,
    };
    let answers: Vec<Value> = compare.writes.iter().map(|w| w.1).collect();
    let mut front = None;
    for user in range_insts(w.f.p, range).filter(|i| i.reads.iter().any(|r| answers.contains(&r.1) && r.0 != Reg::Scc)) {
        if user.name() != "v_cndmask_b32" {
            return None;
        }
        // (the side chosen where the answer is set, and the other)
        let positive = match (w.constant_source(user, 1), w.constant_source(user, 0)) {
            (Some(0xFE), Some(0xFF)) => sets,
            (Some(0xFF), Some(0xFE)) => !sets,
            _ => return None,
        };
        if front.is_some_and(|f| f != positive) {
            return None;
        }
        front = Some(positive);
    }
    front
}
