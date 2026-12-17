//! Certificate for the straight-line EXECZ constant-load form. A host wave
//! may take this skip together, even when it is only half a guest wave:
//! a half with no active lane has no observable work in the body.

use super::{EXEC, Exit, Fields, Inst, Operand, Program, Reg, Value};
use std::collections::HashSet;

fn scalar_load(inst: &Inst) -> bool {
    let Some(count) = inst.name().strip_prefix("s_buffer_load_dword").and_then(|n| match n {
        "" => Some(1),
        "x2" => Some(2),
        "x4" => Some(4),
        "x8" => Some(8),
        "x16" => Some(16),
        _ => None,
    }) else {
        return false;
    };
    let Fields::Smem { offset, soffset, cache, .. } = inst.fields else {
        return false;
    };
    // The resource certificate separately proves a static read-only CBV.
    // No variable offset, special destination, or coherent memory operation.
    matches!(soffset, Operand::Scalar { code: crate::gfx10::NULL, .. })
        && !cache.glc && !cache.slc && !cache.dlc
        && offset >= 0 && offset % 4 == 0
        && offset.checked_add(4 * count).is_some_and(|end| end <= 65536)
        && inst.writes.len() == count as usize
        && inst.writes.iter().all(|(r, _)| matches!(r, Reg::S(0..=105)))
}

fn lane_local(inst: &Inst) -> bool {
    let Fields::Valu(v) = &inst.fields else {
        return false;
    };
    // Keep this list explicit. A DPP move or a lane read with a VGPR
    // destination would otherwise pass a test based only on its writes.
    matches!(inst.name(),
        "v_mov_b32" | "v_mul_f32" | "v_add_f32" | "v_sub_f32" |
        "v_subrev_f32" | "v_fma_f32" | "v_fmac_f32" | "v_mad_f32")
        && v.dpp.is_none() && v.sdwa.is_none()
        && !inst.writes.is_empty()
        && inst.writes.iter().all(|(r, _)| matches!(r, Reg::V(_)))
}

fn site(p: &Program, b: usize) -> Option<usize> {
    let block = &p.blocks[b];
    let Exit::Branch { taken, not_taken } = block.exit else {
        return None;
    };
    if b == taken || b == not_taken || taken == not_taken {
        return None;
    }
    let branch = block.insts.last()?;
    let body = &p.blocks[not_taken];
    let join = &p.blocks[taken];
    if branch.name() != "s_cbranch_execz"
        || body.preds.as_slice() != [b]
        || body.exit != Exit::Jump(taken)
        || join.preds.len() != 2
        || !join.preds.contains(&b)
        || !join.preds.contains(&not_taken)
        || !body.insts.iter().any(scalar_load)
        || !body.insts.iter().any(lane_local)
        || !body.insts.iter().all(|i| scalar_load(i) || lane_local(i))
    {
        return None;
    }
    let exec = [Reg::S(EXEC), Reg::S(EXEC + 1)];
    let restore = join.insts.first()?;
    if restore.name() != "s_mov_b64"
        || restore.reads.len() != 2
        || !exec.iter().all(|&r| restore.write(r).is_some())
    {
        return None;
    }
    // The compare supplied both halves of the tested EXEC; the restore
    // must read the exact SSA pair saved before that compare.
    let cmp = block.insts.iter().rposition(|i| {
        i.name().starts_with("v_cmpx_")
            && exec.iter().all(|&r| i.write(r).is_some_and(|v| branch.read(r) == Some(v)))
    })?;
    let compare = &block.insts[cmp];
    if !block.insts[..cmp].iter().any(|i| {
        i.name() == "s_mov_b64"
            && i.reads.len() == 2
            && i.writes.len() == 2
            && restore.reads.iter().all(|&(r, v)| i.write(r) == Some(v))
            && exec.iter().all(|&r| i.read(r).is_some() && i.read(r) == compare.read(r))
    }) {
        return None;
    }
    // Scalar results may be different on the half that skipped. They
    // must not escape the body, not even through one dword of a wider load.
    let written: HashSet<Value> = body.insts.iter().flat_map(|i| {
        i.writes.iter().filter_map(|&(r, v)| matches!(r, Reg::S(_)).then_some(v))
    }).collect();
    if p.blocks.iter().enumerate().any(|(k, other)| {
        k != not_taken && (other.phis.iter().any(|phi| phi.args.iter().any(|v| written.contains(v)))
            || other.insts.iter().any(|i| i.reads.iter().any(|&(_, v)| written.contains(&v))))
    }) {
        return None;
    }
    Some(b)
}

/// Only this shape is eligible for a host-wave vote. The caller must also
/// prove every load's descriptor/address is uniform and read-only.
pub(crate) fn scalar_load_skip_sites(p: &Program) -> HashSet<usize> {
    if !p.wave64 || p.graphics {
        return HashSet::new();
    }
    (0..p.blocks.len()).filter_map(|b| site(p, b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir;

    fn program(opcode: u32, after: &[u32]) -> Program {
        let mut words = vec![
            0xBE94_047E, // s_mov_b64 s[20:21], exec
            0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
            0xBF88_0003, // skip the load and move
            0x3D << 26 | opcode << 18 | 12 << 6 | 4,
            125 << 25, // scalar buffer load to s12...
            0x7E00_020C, // v_mov_b32 v0, s12
            0xBEFE_0414, // s_mov_b64 exec, s[20:21]
        ];
        words.extend_from_slice(after);
        words.push(0xBF81_0000);
        let code: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        ir::build(&code, true, 8).unwrap()
    }

    #[test]
    fn scalar_load_skip_keeps_final_restore_and_vector_guard() {
        let p = program(8, &[]);
        let sites = scalar_load_skip_sites(&p);
        assert_eq!(sites.len(), 1);
        let b = *sites.iter().next().unwrap();
        let Exit::Branch { taken, not_taken } = p.blocks[b].exit else { panic!() };
        assert_eq!(p.blocks[taken].exit, Exit::End);
        let st = crate::structure::structure_load_skips(&p, &sites).unwrap();
        assert_eq!(st.load_skips, sites);
        assert!(!st.wide.contains(&b));
        assert_eq!(st.wave_any[b], Some(false));
        assert!(st.guards[not_taken][1].is_some());
    }

    #[test]
    fn scalar_load_skip_rejects_partial_scalar_live_out() {
        // x2 writes s12 and s13; the latter is read after restoring EXEC.
        assert!(scalar_load_skip_sites(&program(9, &[0x7E02_020D])).is_empty());
        assert!(scalar_load_skip_sites(&program(8, &[0x7E02_020C])).is_empty());
    }
}
