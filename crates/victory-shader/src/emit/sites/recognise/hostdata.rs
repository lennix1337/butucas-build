//! The loads of the committed hit's data that are no single register of the query
//! ([`super::super::hostdata`]): ObjectToWorld, the two words of the format, the vertex
//! positions, and the code's test that the hit's node is a triangle.
//!
//! **Which vertex a position load reads** is computed by the code from the node's type and
//! the node's order word: `12 * slot` of the node. The recogniser works that arithmetic out
//! for a node of type 0 whose order word is [`ORDER_WORD`] (the word the host gives), with
//! the structure's bases 0: what is left of the address is `12 * slot`, and with that word
//! slot k holds vertex k. An instruction the evaluation does not know refuses the program.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::ir::{EXEC, Inst, Program, Reg, Value};

use super::super::Field;
use super::super::hostdata::ORDER_WORD;
use super::flow::{Def, Flow, is_compare, src_values, srcs};
use super::flow;

/// The field a load of the hit's data gives, of the loads [`super::results`] does not read
/// itself: `based`, its address takes a base another listed load gave; `offset`, the constant
/// part of it; `pointers`, whether it takes a node pointer itself. A position load's vertex is
/// not known yet ([`vertex`]).
pub(super) fn field(load: &Inst, based: bool, offset: Option<u32>, pointers: bool) -> Option<Field> {
    match (load.name(), based, offset) {
        ("global_load_dword", true, Some(60)) => Some(if pointers { Field::OrderByte } else { Field::HeaderFrame }),
        ("global_load_dwordx3" | "global_load_dwordx4", false, Some(row @ (0 | 16 | 32))) => {
            Some(Field::ObjectToWorld((row / 16) as u8))
        }
        ("global_load_dwordx3", true, _) if pointers => Some(Field::VertexPosition(0)),
        _ => None,
    }
}

/// What a value of a position load's address is, for a node of type 0, the bases 0 and the
/// order word [`ORDER_WORD`].
pub(super) struct Offsets<'f, 'p> {
    pub f: &'f Flow<'p>,
    /// Values a listed load gave: the field.
    pub listed: &'f dyn Fn(Value) -> Option<Field>,
    /// Whether register `r`'s value `v` is a node pointer a walk left.
    pub pointer: &'f dyn Fn(Reg, Value) -> bool,
}

impl Offsets<'_, '_> {
    /// The vertex the position load `load` reads: its low address word over 12.
    pub(super) fn vertex(&self, load: &Inst) -> Option<u8> {
        let crate::gfx10::Fields::Flat { addr: Some(addr), offset, .. } = &load.fields else { return None };
        let low = *flow::regs(addr).first()?;
        let at = self.value(low, load.read(low)?, &mut HashMap::new(), &mut HashSet::new())?;
        let at = at.checked_add(u32::try_from(*offset).ok()?)?;
        (at % 12 == 0 && at < 36).then_some((at / 12) as u8)
    }

    fn value(&self, reg: Reg, v: Value, known: &mut HashMap<Value, u32>, open: &mut HashSet<Value>) -> Option<u32> {
        if let Some(&k) = known.get(&v) {
            return Some(k);
        }
        if let Some(field) = (self.listed)(v) {
            return match field {
                Field::Base => Some(0),
                Field::OrderByte => Some(ORDER_WORD),
                _ => None,
            };
        }
        if (self.pointer)(reg, v) {
            return Some(0);
        }
        if !open.insert(v) {
            return None;
        }
        let out = match self.f.def(v) {
            Def::Entry => None,
            Def::Phi(b, k) => {
                let phi = &self.f.p.blocks[b].phis[k];
                let mut all = phi.args.iter().map(|&a| self.value(phi.reg, a, known, open));
                let first = all.next()??;
                all.all(|x| x == Some(first)).then_some(first)
            }
            Def::Inst(b, i) => self.result(self.f.inst((b, i)), v, known, open),
        };
        open.remove(&v);
        if let Some(k) = out {
            known.insert(v, k);
        }
        out
    }

    fn result(&self, inst: &Inst, v: Value, known: &mut HashMap<Value, u32>, open: &mut HashSet<Value>) -> Option<u32> {
        let ops = srcs(inst);
        // (the dword of the result `v` is, and of each source the same one)
        let at = inst.writes.iter().position(|w| w.1 == v)?;
        let mut source = |k: usize, dword: usize| -> Option<u32> {
            let op = ops.get(k)?;
            if let Some(c) = flow::constant(op) {
                return Some(if dword == 0 { c } else { 0 });
            }
            let reg = *flow::regs(op).get(dword)?;
            self.value(reg, inst.read(reg)?, known, open)
        };
        let mask = |width: u32| (1u32 << (width & 31)) - 1;
        let name = inst.name();
        if at != 0 && name != "v_lshlrev_b64" {
            return None;
        }
        Some(match name {
            "v_mov_b32" | "s_mov_b32" | "v_readfirstlane_b32" => source(0, 0)?,
            "v_and_b32" | "s_and_b32" => source(0, 0)? & source(1, 0)?,
            "v_or_b32" | "s_or_b32" => source(0, 0)? | source(1, 0)?,
            "v_or3_b32" => source(0, 0)? | source(1, 0)? | source(2, 0)?,
            "v_and_or_b32" => source(0, 0)? & source(1, 0)? | source(2, 0)?,
            "v_lshl_or_b32" => source(0, 0)? << (source(1, 0)? & 31) | source(2, 0)?,
            "v_lshlrev_b32" => source(1, 0)? << (source(0, 0)? & 31),
            "v_lshrrev_b32" => source(1, 0)? >> (source(0, 0)? & 31),
            "s_lshl_b32" => source(0, 0)? << (source(1, 0)? & 31),
            "s_lshr_b32" => source(0, 0)? >> (source(1, 0)? & 31),
            "v_bfe_u32" => source(0, 0)? >> (source(1, 0)? & 31) & mask(source(2, 0)?),
            "v_mul_u32_u24" => (source(0, 0)? & 0x00FF_FFFF).wrapping_mul(source(1, 0)? & 0x00FF_FFFF),
            "v_add_nc_u32" | "v_add_co_u32" | "s_add_u32" | "s_add_i32" => source(0, 0)?.wrapping_add(source(1, 0)?),
            "v_lshl_add_u32" => (source(0, 0)? << (source(1, 0)? & 31)).wrapping_add(source(2, 0)?),
            "v_add_lshl_u32" => source(0, 0)?.wrapping_add(source(1, 0)?) << (source(2, 0)? & 31),
            "v_add3_u32" => source(0, 0)?.wrapping_add(source(1, 0)?).wrapping_add(source(2, 0)?),
            "v_lshlrev_b64" => {
                let shift = source(0, 0)? & 63;
                let low = source(1, 0)?;
                let high = source(1, 1)?;
                let all = (u64::from(high) << 32 | u64::from(low)) << shift;
                if at == 0 { all as u32 } else { (all >> 32) as u32 }
            }
            _ => return None,
        })
    }
}

/// The code's test that the hit's node is a triangle, before each position load of `loads`
/// (offsets with their fields): the offsets of the compares. Each test is
/// `4 > (pointer & 7)` into EXEC, the loads under it are of vertices 0, 1 and 2, and EXEC is
/// not written from the test to a load.
pub(in super::super) fn position_gates(p: &Program, loads: &[(usize, Field)]) -> Result<Vec<usize>, String> {
    if !loads.iter().any(|l| matches!(l.1, Field::VertexPosition(_))) {
        return Ok(Vec::new());
    }
    let f = Flow::new(p);
    let insts = || {
        p.blocks
            .iter()
            .enumerate()
            .flat_map(|(b, block)| block.insts.iter().enumerate().map(move |(i, inst)| ((b, i), inst)))
    };
    let constant = |inst: &Inst, k: usize| srcs(inst).get(k).and_then(flow::constant);
    // `v_cmpx_gt_u32 exec, 4, v<pointer & 7>`
    let is_test = |inst: &Inst| {
        is_compare(inst)
            && matches!(inst.name(), "v_cmpx_gt_u32")
            && constant(inst, 0) == Some(4)
            && src_values(inst, 1).first().is_some_and(|&v| {
                f.writer(v).is_some_and(|(_, _, and)| {
                    and.name() == "v_and_b32" && (0..2).any(|k| constant(and, k) == Some(7))
                })
            })
    };
    let tests: Vec<((usize, usize), &Inst)> = insts().filter(|(_, i)| is_test(i)).collect();
    let mut gates: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    for &(offset, field) in loads {
        let Field::VertexPosition(vertex) = field else { continue };
        for ((b, i), load) in insts().filter(|(_, i)| i.machine.offset == offset) {
            let before = |t: &(usize, usize)| if t.0 == b { t.1 < i } else { f.dominates(t.0, b) };
            // (the nearest one: the last in the code of those every way to the load passes)
            let Some(&(_, test)) = tests.iter().filter(|t| before(&t.0)).max_by_key(|t| t.1.machine.offset) else {
                return Err(format!("no test that the hit is a triangle before the position load at {offset:#x}"));
            };
            let from = test.machine.offset;
            let narrowed = insts().any(|(_, other)| {
                other.machine.offset > from
                    && other.machine.offset < load.machine.offset
                    && other.write(Reg::S(EXEC)).is_some()
            });
            if narrowed {
                return Err(format!("EXEC changes from the triangle test to the position load at {offset:#x}"));
            }
            let seen = gates.entry(from).or_default();
            if !seen.contains(&vertex) {
                seen.push(vertex);
            }
        }
    }
    gates.values_mut().for_each(|v| v.sort_unstable());
    if let Some((at, _)) = gates.iter().find(|(_, v)| v[..] != [0, 1, 2]) {
        return Err(format!("the positions under the triangle test at {at:#x} are not of the three vertices"));
    }
    Ok(gates.into_keys().collect())
}
