//! A selected straight-line EXECZ region may use a host-wave vote.
//! Only read-only static constant-buffer loads and guarded lane-local
//! arithmetic are allowed. No guest-wave exchange or shared storage.

use super::{Container, FourCC, HostShader, HwStage, NativeProgram, ir, io, lower, resource, structure};

/// `VICTORY_EXEC_LOAD_SKIPS=1` (off): exact digest selection from the
/// external title facts. Both the switch and list are cache-key inputs.
fn kernels() -> &'static [[u8; 16]] {
    static LIST: std::sync::OnceLock<Vec<[u8; 16]>> = std::sync::OnceLock::new();
    LIST.get_or_init(|| {
        if std::env::var_os("VICTORY_EXEC_LOAD_SKIPS").is_none_or(|v| v != "1") {
            return Vec::new();
        }
        victory_core::title::list("emit.exec_load_skips")
            .into_iter()
            .filter_map(|s| victory_core::title::hex(s)?.try_into().ok())
            .collect()
    })
}

pub(super) fn selected(c: &Container, native: &NativeProgram) -> bool {
    native.stage == HwStage::Cs
        && native.wave64
        && lower::host_max_wave() == 32
        && kernels().contains(&c.digest)
        && !super::wide_kernel(c, native)
}

/// Try only after the normal exact direct form succeeds. Existing retries,
/// including paired lowering, retain their normal priority.
#[allow(clippy::too_many_arguments)]
pub(super) fn replacement(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
    original: &HostShader,
    wave: Option<u32>,
) -> Option<HostShader> {
    if wave == Some(64) || !st.wide.is_empty() || !st.wave_scc.is_empty() || !res.proven.is_empty() {
        return None;
    }
    let sites = ir::scalar_load_skip_sites(p);
    if sites.is_empty() {
        return None;
    }
    let fixed = structure::structure_load_skips(p, &sites).ok()?;
    let traced = resource::track(p, &native.layout, native.stage, Some(&fixed)).ok()?;
    if traced != *res {
        return None;
    }
    for &b in &sites {
        let ir::Exit::Branch { not_taken: body, .. } = p.blocks[b].exit else {
            return None;
        };
        for (i, inst) in p.blocks[body].insts.iter().enumerate() {
            if matches!(inst.fields, crate::gfx10::Fields::Smem { .. }) {
                if !resource::static_cbv_load(p, native, &traced, (body, i)) {
                    return None;
                }
            } else if fixed.guards[body][i].is_none() {
                // Every vector result must still preserve inactive lanes.
                return None;
            }
        }
    }
    if super::barriers_of(&original.dxil) != Some(0) {
        return None;
    }
    let emitted = super::emit_program(c, native, p, &fixed, io, &traced);
    lower::take_needs();
    let (candidate, candidate_wave) = emitted.ok()?;
    if candidate_wave != wave || super::barriers_of(&candidate.dxil) != Some(0) {
        return None;
    }
    let old = Container::parse(&original.dxil).ok()?;
    let new = Container::parse(&candidate.dxil).ok()?;
    if old.part(FourCC::PSV0)?.data != new.part(FourCC::PSV0)?.data {
        return None;
    }
    // Compare every binding and all other host metadata, independently of
    // the changed shader code.
    let mut metadata = candidate.clone();
    metadata.dxil = original.dxil.clone();
    if metadata != *original {
        return None;
    }
    Some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{ComputeIo, ResourceType, RootParam, RootType, StageIo, UsedResource};

    // No title bytes: a CBV load, a lane-local move and a post-restore
    // UAV store. Two independent guest waves fit in this thread group.
    fn fixture(kind: ResourceType) -> NativeProgram {
        let words: [u32; 16] = [
            0xBE85_0380, // s_mov_b32 s5, 0
            0x3D << 26 | 2 << 18 | 8 << 6 | 2,
            125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
            0x3D << 26 | 2 << 18 | 16 << 6 | 2,
            125 << 25 | 32, // s_load_dwordx4 s[16:19], s[4:5], 32
            0xBE94_047E, // s_mov_b64 s[20:21], exec
            0x7DA4_0080, // v_cmpx_eq_u32 exec, 0, v0
            0xBF88_0003, // s_cbranch_execz
            0x3D << 26 | 8 << 18 | 12 << 6 | 4,
            125 << 25, // s_buffer_load_dword s12, s[8:11], 0
            0x7E00_020C, // v_mov_b32 v0, s12
            0xBEFE_0414, // s_mov_b64 exec, s[20:21]
            0x38 << 26 | 0x1C << 18,
            0x80 << 24 | 4 << 16, // buffer_store_dword v0, off, s[16:19], 0
            0xBF8C_0000,
            0xBF81_0000,
        ];
        let used = |kind, table_offset_dwords| UsedResource {
            kind, root: RootType::Table, table_offset_dwords, lower_bound: 0,
            stride: 0, dwords: 4, user_data: 4, slot: 1,
        };
        NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table, table_offset_dwords: 0, sgprs: 1,
                base_register: 0, user_data: 4, slot: 1,
            }],
            used: vec![used(kind, 0), used(ResourceType::Uav, 8)],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [128, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    #[test]
    fn static_cbv_skip_emits_a_vote_without_new_barriers() {
        super::super::with_test_host_wave(32, || {
            let native = fixture(ResourceType::Cbv);
            let bytes = super::super::container::build(&[]);
            let c = Container::parse(&bytes).unwrap();
            let p = ir::build(&native.code, true, native.vgprs).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = io::raise(&p, &native).unwrap();
            let (base, wave) = super::super::emit_program(&c, &native, &p, &st, &io, &res).unwrap();
            let fixed = replacement(&c, &native, &p, &st, &io, &res, &base, wave)
                .expect("the static CBV fixture is certified");
            let features = |dxil: &[u8]| {
                let c = Container::parse(dxil).unwrap();
                u64::from_le_bytes(c.part(FourCC::SFI0).unwrap().data.try_into().unwrap())
            };
            assert_eq!(features(&base.dxil) & 0x4000, 0);
            assert_ne!(features(&fixed.dxil) & 0x4000, 0);
            assert_eq!(super::super::barriers_of(&fixed.dxil), Some(0));
            assert_ne!(base.dxil, fixed.dxil);
            // A UAV with the exact same instructions is not a read-only CBV.
            let writable = fixture(ResourceType::Uav);
            assert!(replacement(&c, &writable, &p, &st, &io, &res, &base, wave).is_none());
        });
    }
}
