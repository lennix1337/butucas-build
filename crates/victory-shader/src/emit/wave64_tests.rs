//! A console wave64 compute program on a host of 32-lane waves: a wave reduction inside a
//! per-lane branch, with that branch taken wave-wide ([`crate::structure::structure_wide`])
//! so that the two host waves can exchange their halves inside it. Lowered, validated by
//! `dxil.dll` when present, and run on the host GPU when it takes waves of 32.
#![allow(clippy::undocumented_unsafe_blocks)]

use std::collections::HashSet;

use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};

#[path = "paired_tests.rs"]
mod paired_tests;

const S_ENDPGM: u32 = 0xBF81_0000;

/// 64 threads in one console wave. Each thread t holds the bit `1 << (t >> 1)`; the threads
/// below s0 (a root constant) OR theirs over the wave inside `if (t < s0) { ... }` and store
/// the result to dword 0 of the raw UAV.
/// `skip`: the branch past the body when no thread is below s0: `s_cbranch_execz`, or
/// `s_cbranch_scc0` on the SCC `s_and_saveexec` sets ("some lane is left").
fn program(skip: u32) -> NativeProgram {
    let mut words = vec![
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x2C0C_0081, // v_lshrrev_b32 v6, 1, v0
        0x340E_0B06, // v_lshlrev_b32 v7, v6, v5
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        skip | 23,   // the branch to the restore of EXEC
    ];
    words.extend_from_slice(&super::wave::WAVE_OR_V7_TO_S7);
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    native(&words)
}

/// A wave64 compute program of 64 threads (one console wave; the thread index in v0) with 4
/// root constants in s0..s3 and a raw UAV's descriptor in s[8:11], then `body`.
fn native(body: &[u32]) -> NativeProgram {
    native_of(body, true, 64)
}

/// The same for a console of 32-lane waves when `wave64` is not set, with `threads` threads.
fn native_of(body: &[u32], wave64: bool, threads: u32) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 16,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
            threads: [threads, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// `program()` for a host of 32-lane waves, with the branches closing `wide` taken wave-wide.
fn lowered(native: &NativeProgram, p: &ir::Program, wide: &HashSet<usize>) -> Result<HostShader, ShaderError> {
    lowered_on(native, p, wide, 32)
}

/// [`lowered`] for a host whose waves have at most `host_wave` lanes.
fn lowered_on(
    native: &NativeProgram,
    p: &ir::Program,
    wide: &HashSet<usize>,
    host_wave: u32,
) -> Result<HostShader, ShaderError> {
    lowered_counted(native, p, wide, host_wave, false)
}

fn lowered_counted(
    native: &NativeProgram,
    p: &ir::Program,
    wide: &HashSet<usize>,
    host_wave: u32,
    counted: bool,
) -> Result<HostShader, ShaderError> {
    let st = structure::structure_wide(p, wide).expect("structure");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(p, native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(host_wave));
    let lowered = lower::lower_counted(&lower::Parts {
        native,
        p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    }, counted);
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered?;
    Ok(HostShader {
        heap_structures: false,
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        table_cbvs: lowered.table_cbvs,
        root_indexed_views: res.root_indexed_views,
        table_reads: Vec::new(),
        writes_buffers: false,
        stores_textures: false,
        mesh_compute: None,
    })
}

/// A select by a mask the code holds as a number (`s_cselect_b32` of a root
/// constant or zero, on a compare) takes the lane's own bit of it, which needs
/// the console's lane numbers. A program made from pieces gets them; it used
/// to reach the select with the host's lanes (the debug assertion of
/// `cross_lane`, and wrong lanes in a release build). A title's program is
/// decided as it was and is not lowered here: it stops at that assertion.
#[test]
fn a_select_by_a_number_in_a_program_made_from_pieces_has_console_lanes() {
    let mut native = native_of(
        &[
            0xBF06_8001, // s_cmp_eq_u32 s1, 0
            0x8506_8002, // s_cselect_b32 s6, s2, 0
            0xD501_0001,
            0x001A_0702, // v_cndmask_b32 v1, v2, v3, s6
            0x38 << 26 | 0x1C << 18,
            0x80 << 24 | 2 << 16 | 1 << 8, // buffer_store_dword v1, off, s[8:11], 0
        ],
        false,
        32,
    );
    native.layout.push(RootParam {
        root: RootType::Other(crate::native::COMPUTE_PIECES),
        table_offset_dwords: 0,
        sgprs: 0,
        base_register: 0,
        user_data: 0,
        slot: u8::MAX,
    });
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = lowered(&native, &p, &HashSet::new()).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
}

#[test]
fn a_sum_of_halves_over_the_wave_is_the_consoles_tree_bit_for_bit() {
    // thread t holds the 16-bit float with bits 0x3C00 + 37 t (1.0 and up, with odd
    // mantissas, so that additions round); all of them store the wave's sum
    let mut words = vec![
        0x340C_0085, // v_lshlrev_b32 v6, 5, v0
        0x340E_0082, // v_lshlrev_b32 v7, 2, v0
        0x4A0E_0F06, // v_add_nc_u32 v7, v6, v7
        0x4A0E_0F00, // v_add_nc_u32 v7, v0, v7
        0x4A0E_0EFF,
        0x0000_3C00, // v_add_nc_u32 v7, 0x3c00, v7
    ];
    // (the wave OR's words with v_add_f16 for v_or_b32: opcode 50 for 28)
    words.extend(super::wave::WAVE_OR_V7_TO_S7.iter().map(|&w| if w >> 25 == 28 { w & 0x01FF_FFFF | 50 << 25 } else { w }));
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ]);
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert_eq!(p.blocks.iter().flat_map(|b| &b.insts).filter(|i| i.name() == "v_add_f16").count(), 6);
    let shader = lowered(&native, &p, &HashSet::new()).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // the console's sum: lanes 2k and 2k+1, then pairs, ... each addition rounded to 16 bits
    // (to nearest, ties to even); values here are normal numbers
    let wide = |h: u16| f32::from_bits((u32::from(h >> 10) + 112) << 23 | u32::from(h & 0x3FF) << 13);
    let narrow = |f: f32| {
        let b = f.to_bits();
        let h = ((b >> 23) - 112) << 10 | (b >> 13 & 0x3FF);
        let rest = b & 0x1FFF;
        (h + u32::from(rest > 0x1000 || rest == 0x1000 && h & 1 == 1)) as u16
    };
    let add = |a: u16, b: u16| narrow(wide(a) + wide(b));
    let terms: Vec<u16> = (0..64u16).map(|t| 0x3C00 + 37 * t).collect();
    let mut tree = terms.clone();
    while tree.len() > 1 {
        tree = tree.chunks(2).map(|c| add(c[0], c[1])).collect();
    }
    let in_a_row = terms.iter().copied().reduce(add).unwrap();
    assert_ne!(tree[0], in_a_row, "these terms tell the tree from another order");
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let (root, pso) = match host.compute_pipeline(&shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program (waves of 32?): {e}; not run");
            return;
        }
    };
    let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(1)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    // (the high half is lane 0's term's: zero)
    assert_eq!(out[0][0], u32::from(tree[0]), "tree {:#x}, in a row {in_a_row:#x}", tree[0]);
    eprintln!("ran on the hardware device: the sum {:#x} of the console's tree", tree[0]);
}

/// "Some lane is left" of a mask operation as a number: an upscaler's programs wait for
/// other groups in a loop that ends when every lane saw its flag, or after enough rounds:
/// both tests become -1 or 0 and SCC of `timeout | ~waiting` ends it.
#[test]
fn some_lane_of_a_mask_is_a_number_the_whole_wave_agrees_on() {
    let native = native(&[
        0xD765_0001,
        0x0001_00C1, // v_mbcnt_lo_u32_b32 v1, -1, 0
        0xD766_0001,
        0x0002_02C1, // v_mbcnt_hi_u32_b32 v1, -1, v1
        0x7D84_0200, // v_cmp_eq_u32 vcc, s0, v1
        0x8792_7E6A, // s_and_b64 s[18:19], vcc, exec
        0x8592_80C1, // s_cselect_b64 s[18:19], -1, 0
        0xBF09_8501, // s_cmp_ge_u32 s1, 5
        0x8594_80C1, // s_cselect_b64 s[20:21], -1, 0
        0x8B92_1214, // s_orn2_b64 s[18:19], s[20:21], s[18:19]
        0x8506_8081, // s_cselect_b32 s6, 1, 0
        0x7E04_0206, // v_mov_b32 v2, s6
        0xE070_0000,
        0x8002_0200, // buffer_store_dword v2, off, s[8:11], 0
    ]);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = on_64_lanes(&native, &p);
    // (lane s0 waits, if there is one; s1 rounds)
    for (wait, rounds, done) in [(0, 0, 0), (37, 4, 0), (63, 4, 0), (64, 0, 1), (37, 5, 1), (64, 9, 1)] {
        let Some(out) = dispatched(&shader, &[wait, rounds]) else {
            return;
        };
        assert_eq!(out, done, "lane {wait} after {rounds} rounds");
    }
}

/// `native` for a host of 64-lane waves.
fn on_64_lanes(native: &NativeProgram, p: &ir::Program) -> HostShader {
    let st = structure::structure(p).expect("structure");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(p, native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(64));
    let lowered = lower::lower(&lower::Parts {
        native,
        p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("lower");
    assert_eq!(lowered.wave_size, Some(64));
    let shader = HostShader {
        heap_structures: false,
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        table_cbvs: lowered.table_cbvs,
        root_indexed_views: res.root_indexed_views,
        table_reads: Vec::new(),
        writes_buffers: false,
        stores_textures: false,
        mesh_compute: None,
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    shader
}

/// Dword 0 of the UAV after `shader` ran with root constants `constants`; none without a
/// device that takes it.
fn dispatched(shader: &HostShader, constants: &[u32]) -> Option<u32> {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return None;
    };
    let (root, pso) = match host.compute_pipeline(shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program (waves of 64?): {e}; not run");
            return None;
        }
    };
    let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        if u.root == RootType::Constants {
            ud[u.index as usize] = constants.get(u.dword as usize).copied().unwrap_or(0);
        }
    }
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(1)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    Some(out[0][0])
}

/// The same sum inside `if (t >= s0) { ... }` on a host of 64-lane waves: the lanes below s0
/// are elsewhere, and count as +0 in the console's tree.
#[test]
fn a_sum_of_halves_where_not_every_lane_runs_on_a_wave_of_64() {
    let mut words = vec![
        0x340C_0085, // v_lshlrev_b32 v6, 5, v0
        0x340E_0082, // v_lshlrev_b32 v7, 2, v0
        0x4A0E_0F06, // v_add_nc_u32 v7, v6, v7
        0x4A0E_0F00, // v_add_nc_u32 v7, v0, v7
        0x4A0E_0EFF,
        0x0000_3C00, // v_add_nc_u32 v7, 0x3c00, v7
        0x7D86_0000, // v_cmp_le_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | 23, // s_cbranch_execz to the restore of EXEC
    ];
    words.extend(super::wave::WAVE_OR_V7_TO_S7.iter().map(|&w| if w >> 25 == 28 { w & 0x01FF_FFFF | 50 << 25 } else { w }));
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = on_64_lanes(&native, &p);
    let wide = |h: u16| match h {
        0 => 0.0,
        h => f32::from_bits((u32::from(h >> 10) + 112) << 23 | u32::from(h & 0x3FF) << 13),
    };
    let narrow = |f: f32| {
        if f == 0.0 {
            return 0;
        }
        let b = f.to_bits();
        let h = ((b >> 23) - 112) << 10 | (b >> 13 & 0x3FF);
        let rest = b & 0x1FFF;
        (h + u32::from(rest > 0x1000 || rest == 0x1000 && h & 1 == 1)) as u16
    };
    for from in [0u32, 1, 5, 31, 32, 37, 63] {
        let mut tree: Vec<u16> = (0..64u16).map(|t| if u32::from(t) < from { 0 } else { 0x3C00 + 37 * t }).collect();
        while tree.len() > 1 {
            tree = tree.chunks(2).map(|c| narrow(wide(c[0]) + wide(c[1]))).collect();
        }
        let Some(out) = dispatched(&shader, &[from]) else {
            return;
        };
        assert_eq!(out, u32::from(tree[0]), "lanes from {from}");
    }
}

/// The console's 16-bit wave sum where the lanes at or past s0 have left the program (a
/// thread past the end of the data): on the console they add +0, and after each step of the
/// tree they hold their run's partial sum all the same. On a host of 64-lane waves (AMD) the
/// lanes that are here read each partner run's sum from a lane of it that is here.
#[test]
fn a_sum_of_halves_where_lanes_have_left_is_the_consoles_tree_bit_for_bit() {
    let mut words = vec![
        0x7DA8_0000, // v_cmpx_gt_u32 exec, s0, v0: the lanes below s0 stay
        0, // s_cbranch_execz to the end (filled in below)
        0x340C_0085, // v_lshlrev_b32 v6, 5, v0
        0x340E_0082, // v_lshlrev_b32 v7, 2, v0
        0x4A0E_0F06, // v_add_nc_u32 v7, v6, v7
        0x4A0E_0F00, // v_add_nc_u32 v7, v0, v7
        0x4A0E_0EFF,
        0x0000_3C00, // v_add_nc_u32 v7, 0x3c00, v7
    ];
    words.extend(super::wave::WAVE_OR_V7_TO_S7.iter().map(|&w| if w >> 25 == 28 { w & 0x01FF_FFFF | 50 << 25 } else { w }));
    words.extend_from_slice(&[
        0x7E00_0207, // v_mov_b32 v0, s7
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ]);
    // past every word after it, to the program's end
    words[1] = 0xBF88_0000 | (words.len() as u32 - 2);
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = lowered_on(&native, &p, &HashSet::new(), 64).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let wide = |h: u16| {
        if h == 0 {
            0.0
        } else {
            f32::from_bits((u32::from(h >> 10) + 112) << 23 | u32::from(h & 0x3FF) << 13)
        }
    };
    let narrow = |f: f32| {
        if f == 0.0 {
            return 0;
        }
        let b = f.to_bits();
        let h = ((b >> 23) - 112) << 10 | (b >> 13 & 0x3FF);
        let rest = b & 0x1FFF;
        (h + u32::from(rest > 0x1000 || rest == 0x1000 && h & 1 == 1)) as u16
    };
    let add = |a: u16, b: u16| narrow(wide(a) + wide(b));
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut ran = false;
    for stay in [64u32, 63, 40, 33, 32, 17, 5, 1] {
        let terms: Vec<u16> = (0..64u32)
            .map(|t| if t < stay { (0x3C00 + 37 * t) as u16 } else { 0 })
            .collect();
        let mut tree = terms.clone();
        while tree.len() > 1 {
            tree = tree.chunks(2).map(|c| add(c[0], c[1])).collect();
        }
        let Some(got) = on_the_card(&shader, [stay, 0]) else {
            return;
        };
        ran = true;
        // (the high half is lane 0's term's: zero)
        assert_eq!(got, u32::from(tree[0]), "{stay} lanes stay: got {got:#x}, the console's tree {:#x}", tree[0]);
    }
    if ran {
        eprintln!("ran on the hardware device: the console's tree with lanes gone, in every case");
    }
}

/// One `v_add_f16` whose exact result lies between two halves: 1 + 3/1024 (0x3C03) plus 2
/// (0x4000) is 3 + 1.5 steps of that range, which the console rounds up to 0x4202. The
/// host's `f32tof16` may give 0x4201 (toward zero); with `VICTORY_F16_NEAREST=1` the
/// translation gives the console's whatever the host does.
#[test]
fn a_16_bit_sum_rounds_to_nearest_when_asked_to() {
    let words = [
        0x7E0E_02FF,
        0x0000_3C03, // v_mov_b32 v7, 0x3c03
        0x7E0C_02FF,
        0x0000_4000, // v_mov_b32 v6, 0x4000
        0x6400_0D07, // v_add_f16 v0, v7, v6
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ];
    let native = native(&words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert!(p.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == "v_add_f16"));
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for nearest in [false, true] {
        let was = lower::TEST_F16_NEAREST.replace(Some(nearest));
        let shader = lowered(&native, &p, &HashSet::new());
        lower::TEST_F16_NEAREST.set(was);
        let shader = shader.expect("lower");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let Ok(host) = Host::new(false) else {
            eprintln!("no SM 6.6 hardware device; not run");
            return;
        };
        let Ok((root, pso)) = host.compute_pipeline(&shader) else {
            eprintln!("the hardware device does not take this program; not run");
            return;
        };
        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(1)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        let got = out[0][0] & 0xFFFF;
        eprintln!("v_add_f16 0x3c03 + 0x4000 on the hardware device, nearest {nearest}: {got:#x}");
        if nearest {
            assert_eq!(got, 0x4202);
        } else {
            assert!(got == 0x4201 || got == 0x4202, "{got:#x}");
        }
    }
}

#[test]
fn a_wave_or_inside_a_lane_branch_needs_the_branch_wave_wide() {
    for (skip, name) in [(0xBF88_0000, "s_cbranch_execz"), (0xBF84_0000, "s_cbranch_scc0")] {
        a_wave_or_inside(skip, name);
    }
}

fn a_wave_or_inside(skip: u32, name: &str) {
    let native = program(skip);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let branch = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == name))
        .expect("the branch");
    // per lane, the two host waves cannot meet inside the branch
    lower::take_needs();
    let per_lane = lowered(&native, &p, &HashSet::new());
    assert!(
        matches!(&per_lane, Err(ShaderError::Unsupported { what, .. }) if *what == "a wave reduction where not every lane runs"),
        "{:?}",
        per_lane.err()
    );
    // ... and the lowering names the block, around which that branch is the one to widen
    let needs = lower::take_needs();
    let st = structure::structure(&p).expect("structure");
    assert_eq!(lower::branches_around(&st, &needs), Some(vec![branch]));
    // (taken, past the body, when every lane's bit is clear)
    assert_eq!(st.wave_any[branch], Some(false));
    // wave-wide, every lane runs the reduction (EXEC stays a guard on what it does there)
    let wide = HashSet::from([branch]);
    let st = structure::structure_wide(&p, &wide).expect("structure");
    let inside = match p.blocks[branch].exit {
        ir::Exit::Branch { not_taken, .. } => not_taken,
        _ => unreachable!(),
    };
    assert!(st.guards[inside].iter().any(Option::is_some));
    let shader = lowered(&native, &p, &wide).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // On a GPU that takes waves of 32 (two host waves for the console's one): the OR is of
    // both halves, whichever half's lanes take the branch.
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let (root, pso) = match host.compute_pipeline(&shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program (waves of 32?): {e}; not run");
            return;
        }
    };
    // (threads below s0 take the branch; thread t gives bit t >> 1)
    for (below, expected) in [(64u32, u32::MAX), (40, 0x000F_FFFF), (33, 0x0001_FFFF), (10, 0x1F), (1, 1)] {
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                ud[u.index as usize] = below;
            }
        }
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(1)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        assert_eq!(out[0][0], expected, "{name}: {below} threads in the branch");
    }
    eprintln!("ran on the hardware device ({name}): the OR of both halves in every case");
}

/// Runs `shader` on the hardware device with the root constants `s0`, `s1` and gives dword 0
/// of the UAV; None (and a line) without a device that takes it.
fn on_the_card(shader: &HostShader, constants: [u32; 2]) -> Option<u32> {
    whole_uav(shader, constants, 1).map(|out| out[0])
}

/// As [`on_the_card`], and gives the first `dwords` dwords of the UAV.
fn whole_uav(shader: &HostShader, constants: [u32; 2], dwords: u32) -> Option<Vec<u32>> {
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return None;
    };
    let Ok((root, pso)) = host.compute_pipeline(shader) else {
        eprintln!("the hardware device does not take this program; not run");
        return None;
    };
    let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        if let (RootType::Constants, 0, d @ 0..=1) = (u.root, u.slot, u.dword) {
            ud[u.index as usize] = constants[d as usize];
        }
    }
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(dwords)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    Some(out[0].clone())
}

/// A 32-lane console wave. A register holds a lane mask on one path (the lanes below s0)
/// and a number on the other, and is read as a number after the join, as the trace programs
/// keep their lanes' masks and their node numbers on one stack
/// (a laser light shadow ray tracing program). The
/// mask arrives as the ballot of its lanes.
#[test]
fn a_lane_mask_joined_with_a_number_is_read_as_the_number_it_is() {
    let words = [
        0x7D88_0000, // v_cmp_gt_u32 vcc_lo, s0, v0
        0xBE94_036A, // s_mov_b32 s20, vcc_lo
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0xBF85_0001, // s_cbranch_scc1 over the next
        0xBE94_0385, // s_mov_b32 s20, 5
        0x7E00_0214, // v_mov_b32 v0, s20
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16, // buffer_store_dword v0, off, s[8:11], 0
    ];
    let native = native_of(&words, false, 32);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let shader = lowered(&native, &p, &HashSet::new()).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (below, other, expected) in [(32u32, 0u32, u32::MAX), (10, 0, 0x3FF), (0, 0, 0), (10, 1, 5)] {
        let Some(got) = on_the_card(&shader, [below, other]) else { return };
        assert_eq!(got, expected, "{below} lanes in the mask, s1 = {other}");
    }
    eprintln!("ran on the hardware device: the mask's bits, or the number");
}

/// A 32-lane console wave. `if (t < s0) { ... SCC = (s1 == 7) }` and a branch on SCC after
/// the join: the skip brings the SCC of `s_and_saveexec` ("some lane is left") along
/// (a directional shadow trace program). On the console
/// the skip is taken by the wave, so with some lane inside every lane sees the inner test.
/// A lane that skipped on its own would see "some lane is left" instead: refused per lane,
/// right with the branch taken wave-wide. Lane 31 stores what it saw.
#[test]
fn scc_of_a_mask_operation_joined_with_a_scalar_test_needs_the_skip_wave_wide() {
    let words = [
        0x7D88_0000, // v_cmp_gt_u32 vcc_lo, s0, v0
        0xBE8D_3C6A, // s_and_saveexec_b32 s13, vcc_lo
        0xBF88_0001, // s_cbranch_execz over the next
        0xBF06_8701, // s_cmp_eq_u32 s1, 7
        0xBEFE_030D, // s_mov_b32 exec_lo, s13
        0xBF85_0002, // s_cbranch_scc1 to "seven"
        0x7E0A_0281, // v_mov_b32 v5, 1
        0xBF82_0001, // s_branch over the next
        0x7E0A_0282, // seven: v_mov_b32 v5, 2
        0x7DA4_009F, // v_cmpx_eq_u32 exec_lo, 31, v0
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | 2 << 16 | 5 << 8, // buffer_store_dword v5, off, s[8:11], 0
    ];
    let native = native_of(&words, false, 32);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let branch = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execz"))
        .expect("the skip");
    lower::take_needs();
    let per_lane = lowered(&native, &p, &HashSet::new());
    assert!(
        matches!(&per_lane, Err(ShaderError::Unsupported { what, .. }) if *what == "a lane mask read as data"),
        "{:?}",
        per_lane.err()
    );
    let st = structure::structure(&p).expect("structure");
    assert_eq!(lower::branches_around(&st, &lower::take_needs()), Some(vec![branch]));
    let shader = lowered(&native, &p, &HashSet::from([branch])).expect("lower");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // (lanes below s0 inside, s1) -> what lane 31 stores: 2 if SCC was set at the branch
    for (below, s1, expected) in [(0u32, 7u32, 1u32), (10, 7, 2), (10, 3, 1), (32, 3, 1), (32, 7, 2)] {
        let Some(got) = on_the_card(&shader, [below, s1]) else { return };
        assert_eq!(got, expected, "{below} lanes inside, s1 = {s1}");
    }
    eprintln!("ran on the hardware device: the inner test's SCC for every lane once some lane is inside");
}

/// A dispatch counted in threads: of the last group only the lanes below the
/// count store (after DexNom/VIctory bc3cd4b0).
#[test]
fn the_lanes_past_a_count_of_threads_do_not_run() {
    // Each lane that runs adds 1 to counter[local x].
    let native = native(&[
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0x7e04_0281, // v_mov_b32 v2, 1
        0xe0c8_1000, 0x8002_0201, // buffer_atomic_add v2, v1, s[8:11], 0 offen
    ]);
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let shader = lowered_counted(&native, &p, &HashSet::new(), 64, true).unwrap();
    let limit = shader
        .user_data
        .iter()
        .find(|u| u.root == RootType::Other(super::USER_DISPATCH_THREADS_X))
        .unwrap();
    assert_eq!((limit.slot, limit.dword), (0, 64));
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(true) else { return };
    let Ok((root, pso)) = host.compute_pipeline(&shader) else { return };
    for count in [0u32, 1, 7, 63, 64, 65, 74, 77, 127, 128] {
        let mut constants = vec![0; shader.user_data_dwords() as usize];
        constants[limit.index as usize] = count;
        let result = host
            .dispatch(&root, &pso, &Dispatch {
                roots: vec![(0, Root::Constants(constants))],
                views: &[View::RawUav(68)],
                samplers: &[],
                groups: [2, 1, 1],
            })
            .unwrap();
        let active = if count == 0 { 128 } else { count };
        for (i, &word) in result[0].iter().enumerate().take(64) {
            let i = i as u32;
            assert_eq!(word, u32::from(i < active) + u32::from(i + 64 < active), "count {count}, word {i}");
        }
    }
}

/// The wave size a lowering of `native` at a host of 32-lane waves asks for, and the shader.
fn lowered_with_wave(
    native: &NativeProgram,
    p: &ir::Program,
    wide: &HashSet<usize>,
) -> (Option<u32>, HostShader) {
    let st = structure::structure_wide(p, wide).expect("structure");
    let res = resource::track(p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(p, native).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let lowered = lower::lower(&lower::Parts {
        native,
        p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("lower");
    let shader = HostShader {
        heap_structures: false,
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        table_cbvs: lowered.table_cbvs,
        root_indexed_views: res.root_indexed_views,
        table_reads: Vec::new(),
        writes_buffers: false,
        stores_textures: false,
        mesh_compute: None,
    };
    (lowered.wave_size, shader)
}

/// Two console waves in a group of 128 threads, each run as two host waves of 32. Lane t goes
/// round a per-lane loop (t >> 4) + 1 times: it writes its sum to LDS and adds that of lane
/// t ^ 63 (in the other host wave of its console wave) with no barrier between, as one console
/// wave may; after the loop every lane adds lane 63's sum (`v_readlane_b32`). The loop's back
/// edge is taken as the console takes it, by each console wave as a whole, and the two console
/// waves go round 4 and 8 times: their host waves meet per console wave
/// ([`lower::with_pair_meetings`]). A group barrier in the loop would wait for the threads of
/// the console wave that left it (a heap defragmentation program, groups of 128, whose
/// console waves walk a heap each its own way).
#[test]
fn console_waves_of_one_group_meet_on_their_own_in_loops_of_their_own() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0: this lane's LDS dword
        0x3A06_00BF, // v_xor_b32 v3, 63, v0
        0x3406_0682, // v_lshlrev_b32 v3, 2, v3: the partner lane's (other half, same wave)
        0x4A04_0000, // v_add_nc_u32 v2, s0, v0: the sum starts at s0 + t
        0x2C0E_0084, // v_lshrrev_b32 v7, 4, v0
        0x4A0E_0E81, // v_add_nc_u32 v7, 1, v7: rounds (t >> 4) + 1
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        0xD834_0000,
        0x0000_0201, // loop: ds_write_b32 v1, v2
        0xD8D8_0000,
        0x0400_0003, // ds_read_b32 v4, v3
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x4A04_0902, // v_add_nc_u32 v2, v2, v4
        0x4A0A_0A81, // v_add_nc_u32 v5, 1, v5
        0x7DA8_0B07, // v_cmpx_gt_u32 exec, v7, v5: the lanes with rounds left
        0xBF89_FFF7, // s_cbranch_execnz loop
        0xBEFE_040E, // s_mov_b64 exec, s[14:15]
        0xD760_0007,
        0x0001_7F02, // v_readlane_b32 s7, v2, 63
        0x4A04_0407, // v_add_nc_u32 v2, s7, v2
        0xE070_1000,
        0x8002_0201, // buffer_store_dword v2, v1, s[8:11], 0 offen
    ];
    let mut native = native_of(&words, true, 128);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let back = (0..p.blocks.len())
        .find(|&b| p.blocks[b].insts.last().is_some_and(|i| i.name() == "s_cbranch_execnz"))
        .expect("the back edge");
    // per lane, the loop's LDS write and read stand where not every lane runs: still 64 lanes,
    // and the lowering names the loop
    lower::take_needs();
    let (wave, _) = lower::with_pair_meetings(|| lowered_with_wave(&native, &p, &HashSet::new()));
    assert_eq!(wave, Some(64));
    let needs = lower::take_needs();
    let st = structure::structure(&p).expect("structure");
    assert_eq!(lower::with_pair_meetings(|| lower::branches_around(&st, &needs)), Some(vec![back]));
    // the back edge taken per console wave: waves of 32, meeting per console wave
    let wide = HashSet::from([back]);
    let (wave, shader) = lower::with_pair_meetings(|| lowered_with_wave(&native, &p, &wide));
    assert_eq!(wave, Some(32));
    assert!(lower::take_needs().is_empty());
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    // the console: each wave's lanes in step, writes before reads
    let console = |s0: u32| {
        let mut out = [0u32; 128];
        let mut lds = [0u32; 128];
        for w in 0..2u32 {
            let lanes = 64 * w..64 * w + 64;
            let mut sum: Vec<u32> = lanes.clone().map(|t| s0.wrapping_add(t)).collect();
            for round in 0..8 {
                let on: Vec<u32> = lanes.clone().filter(|t| round < (t >> 4) + 1).collect();
                if on.is_empty() {
                    break;
                }
                for &t in &on {
                    lds[t as usize] = sum[(t - 64 * w) as usize];
                }
                for &t in &on {
                    let k = (t - 64 * w) as usize;
                    sum[k] = sum[k].wrapping_add(lds[(t ^ 63) as usize]);
                }
            }
            let last = sum[63];
            for t in lanes {
                out[t as usize] = sum[(t - 64 * w) as usize].wrapping_add(last);
            }
        }
        out
    };
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let (root, pso) = match host.compute_pipeline(&shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program: {e}; not run");
            return;
        }
    };
    for s0 in [0u32, 1000, 0xFFFF_FF00] {
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                ud[u.index as usize] = s0;
            }
        }
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(128)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        let want = console(s0);
        assert_eq!(&out[0][..128], &want[..], "s0 = {s0:#x}");
    }
    eprintln!("ran on the hardware device: both console waves' loops, as the console runs them");
}

/// Which LDS accesses need the host waves of their console wave to meet
/// ([`lower::LdsOrder`]): before a barrier a lane writes its dword and reads it back (the
/// order counts); after it the lanes read and add with atomics only (it does not: a read
/// there may see another lane's atomic, so it is not taken as alike in every lane).
#[test]
fn lds_accesses_after_the_last_plain_write_need_no_meeting() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0xD834_0000,
        0x0000_0001, // ds_write_b32 v1, v0
        0xD8D8_0000,
        0x0400_0001, // ds_read_b32 v4, v1
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBF8A_0000, // s_barrier
        0xD8D8_0000,
        0x0500_0001, // ds_read_b32 v5, v1
        0xD800_0000,
        0x0000_0001, // ds_add_u32 v1, v0
    ];
    let mut native = native_of(&words, true, 128);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15;
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let order = lower::lds_order(&p, &st);
    let name = |&(b, i): &(usize, usize)| (p.blocks[b].insts[i].name(), p.blocks[b].insts[i].machine.offset);
    let mut unordered: Vec<_> = order.unordered.iter().map(name).collect();
    unordered.sort_unstable_by_key(|x| x.1);
    let unstable: Vec<_> = order.unstable.iter().map(name).collect();
    assert_eq!(unordered.iter().map(|x| x.0).collect::<Vec<_>>(), ["ds_read_b32", "ds_add_u32"]);
    assert_eq!(unstable.iter().map(|x| x.0).collect::<Vec<_>>(), ["ds_read_b32"]);
    assert!(unordered[0].1 > 0x10, "the read after the barrier");
}

/// 128 threads (two console waves) with LDS: the threads below s0 take slots from a counter
/// in LDS the way a title allocates: a ballot, the first lane adding the wave's count with
/// `ds_add_rtn_u32`, every lane adding the base to its rank among the wanting lanes.
/// `first_lane_only`: the add runs under the first lane's EXEC (else every lane adds the wave's
/// total, which is not the idiom). `tail`: more code, after the slots were taken.
fn slots(first_lane_only: bool, tail: &[u32]) -> NativeProgram {
    let mut words = vec![
        0x7D88_0000,              // v_cmp_gt_u32 vcc, s0, v0
        0x878C_7E6A,              // s_and_b64 s[12:13], vcc, exec
        0xBE8E_100C,              // s_bcnt1_i32_b64 s14, s[12:13]
        0xD765_0002, 0x0001_00C1, // v_mbcnt_lo_u32_b32 v2, -1, 0
        0xD766_0004, 0x0002_04C1, // v_mbcnt_hi_u32_b32 v4, -1, v2
        0xD765_0003, 0x0001_000C, // v_mbcnt_lo_u32_b32 v3, s12, 0
        0xD766_0002, 0x0002_060D, // v_mbcnt_hi_u32_b32 v2, s13, v3
        0xBE90_147E,              // s_ff1_i32_b64 s16, exec
        0xBE92_047E,              // s_mov_b64 s[18:19], exec
    ];
    if first_lane_only {
        words.push(0x7D24_0810); // v_cmpx_eq_i32 exec, s16, v4
    }
    words.extend_from_slice(&[
        0x7E06_0280,              // v_mov_b32 v3, 0
        0x7E08_020E,              // v_mov_b32 v4, s14
        0xD880_0004, 0x0300_0403, // ds_add_rtn_u32 v3, v3, v4 offset:4
        0xBEFE_0412,              // s_mov_b64 exec, s[18:19]
        0xBF8C_C07F,              // s_waitcnt lgkmcnt(0)
        0x7E34_0503,              // v_readfirstlane_b32 s26, v3
        0x4A04_041A,              // v_add_nc_u32 v2, s26, v2
    ]);
    words.extend_from_slice(tail);
    let mut native = native_of(&words, true, 128);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15;
    }
    native
}

/// `buffer_store_dword v<data>, off, s[8:11], 0`.
fn store_of(data: u32) -> [u32; 2] {
    [0x38 << 26 | 0x1C << 18, 0x80 << 24 | 2 << 16 | data << 8]
}

fn idiom_of(native: &NativeProgram) -> Result<(), (usize, &'static str)> {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    lower::wave_local(&p, &st)
}

/// The slots a wave reserves on a counter in LDS are the allocation idiom, as those on a
/// buffer counter are: each host wave may reserve its own, the counter does not care.
#[test]
fn a_wave_reserving_slots_on_a_counter_in_lds_is_the_allocation_idiom() {
    assert_eq!(idiom_of(&slots(true, &store_of(2))), Ok(()));
}

/// Every lane adding the wave's total is a tile's result used as data: not the idiom.
#[test]
fn every_lane_adding_the_wave_total_to_a_counter_in_lds_is_not_the_idiom() {
    let r = idiom_of(&slots(false, &store_of(2)));
    assert!(r.is_err_and(|(_, why)| why.contains("count or sum")), "{r:?}");
}

/// A write under a mask of its own over a register still holding the first lane's total
/// leaves that total in the other lanes. Where only lanes of the same mask read it, it is
/// never looked at; where others do, the register mixes the two.
#[test]
fn a_masked_write_over_a_wave_total_mixes_it_only_for_readers_outside_the_mask() {
    let masked = [
        0xBE94_047E, // s_mov_b64 s[20:21], exec
        0x7DA8_0001, // v_cmpx_gt_u32 exec, s1, v0
        0x7E08_0287, // v_mov_b32 v4, 7
    ];
    let inside = [&masked[..], &[0x4A0A_0904, 0xBEFE_0414][..], &store_of(5)[..]].concat();
    assert_eq!(idiom_of(&slots(true, &inside)), Ok(()));
    let outside = [&masked[..], &[0xBEFE_0414][..], &store_of(4)[..]].concat();
    let r = idiom_of(&slots(true, &outside));
    assert!(r.is_err_and(|(_, why)| why.contains("some paths only")), "{r:?}");
}

/// Thread 0's read and write of a counter in a lane branch (one thread: nothing of its
/// console wave's other half to be ordered against), then a lane number. `compare` is the
/// first word of the VOP3 compare of v0 with 0 that picks the thread.
fn thread_zero(compare: u32) -> NativeProgram {
    let mut native = native_of(
        &[
            compare,
            0x0002_0080, // v_cmp_xx_u32 s[22:23], 0, v0
            0xBE98_2416, // s_and_saveexec_b64 s[24:25], s[22:23]
            0xBF88_0006, // s_cbranch_execz over the body
            0x7E02_0280, // v_mov_b32 v1, 0
            0xD8D8_0008,
            0x0200_0001, // ds_read_b32 v2, v1 offset:8
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0xD834_0008,
            0x0000_0201, // ds_write_b32 v1, v2 offset:8
            0xBEFE_0418, // s_mov_b64 exec, s[24:25]
            0xD765_0007,
            0x0001_00C1, // v_mbcnt_lo_u32_b32 v7, -1, 0
        ],
        true,
        128,
    );
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15;
    }
    native
}

const V_CMP_EQ_U32: u32 = 0xD4C2_0016;
const V_CMP_NE_U32: u32 = 0xD4CA_0016;

fn single_thread_accesses(native: &NativeProgram) -> Vec<&'static str> {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let mut names: Vec<_> = lower::single_thread_lds(&p, &st, [128, 1, 1])
        .iter()
        .map(|&(b, i)| (p.blocks[b].insts[i].machine.offset, p.blocks[b].insts[i].name()))
        .collect();
    names.sort_unstable();
    names.into_iter().map(|x| x.1).collect()
}

#[test]
fn the_lds_accesses_of_a_block_one_thread_runs_need_no_meeting() {
    assert_eq!(single_thread_accesses(&thread_zero(V_CMP_EQ_U32)), ["ds_read_b32", "ds_write_b32"]);
}

#[test]
fn the_lds_accesses_of_a_block_many_threads_run_are_not_one_threads() {
    assert!(single_thread_accesses(&thread_zero(V_CMP_NE_U32)).is_empty());
}

/// Where the console leaves thread 0's read and write with no barrier, the host waves of a
/// wave64 program with LDS and a lane number (`v_mbcnt`) would have to meet inside a lane
/// branch, which they cannot; each host wave on its own, with thread 0's accesses taken as no
/// one's to race with, it runs in waves of 32.
#[test]
fn a_wave64_program_with_one_threads_lds_accesses_runs_in_host_waves_on_their_own() {
    let native = thread_zero(V_CMP_EQ_U32);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let go = || {
        lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
    };
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let (whole, local) = (go(), lower::with_local_waves(go));
    lower::TEST_HOST_WAVE.set(was);
    // (as before: 64 lanes, which this host cannot run, or refused)
    assert!(whole.as_ref().map_or(true, |l| l.wave_size == Some(64)));
    assert_eq!(local.expect("lowered per host wave").wave_size, Some(32));
}


/// A first-lane read where only the lanes above s0 run (the console reads the first lane
/// there, which may be in the upper host wave): the two exchanges it makes, whether each half
/// has a lane and the first lane's value, go through LDS in one round with
/// `VICTORY_FIRSTLANE_FUSE` ([`lower::with_firstlane_fuse`]) and give what the console gives,
/// in both forms. The program is built here from instruction words; no title bytes.
#[test]
fn a_first_lane_read_in_two_host_waves_gives_the_consoles_first_lane_fused_or_not() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0: this lane's output dword
        0x4A04_0000, // v_add_nc_u32 v2, s0, v0: a value of its own in every lane
        0xD760_0007,
        0x0001_7F02, // v_readlane_b32 s7, v2, 63 (a read across the halves: two host waves)
        0x7D82_0000, // v_cmp_lt_u32 vcc, s0, v0: the lanes above s0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0x7E0C_0502, // v_readfirstlane_b32 s6, v2
        0x7E08_0207, // v_mov_b32 v4, s7
        0x4A08_0806, // v_add_nc_u32 v4, s6, v4
        0xE070_1000,
        0x8002_0401, // buffer_store_dword v4, v1, s[8:11], 0 offen
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ];
    let mut native = native_of(&words, true, 64);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15;
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let make = |on: bool| lower::with_firstlane_fuse(on, || lowered_with_wave(&native, &p, &HashSet::new()));
    let (wave_a, plain) = make(false);
    let (wave_b, fused) = make(true);
    assert_eq!((wave_a, wave_b), (Some(32), Some(32)), "two host waves of 32 either way");
    assert_ne!(plain.dxil, fused.dxil, "the fused form is another translation");
    for shader in [&plain, &fused] {
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
    }
    // the console: the lanes above s0 store (first active lane's s0 + t) + (s0 + 63)
    let console = |s0: u32| {
        let mut out = [0u32; 64];
        let first = s0.wrapping_add(1);
        for t in 0..64u32 {
            if t > s0 {
                out[t as usize] = s0.wrapping_add(first).wrapping_add(s0.wrapping_add(63));
            }
        }
        out
    };
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    for (name, shader) in [("plain", &plain), ("fused", &fused)] {
        let (root, pso) = match host.compute_pipeline(shader) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("the hardware device does not take this program: {e}; not run");
                return;
            }
        };
        // 31 and 40: the first lane that runs is in the upper half, which only it can tell
        for s0 in [0u32, 10, 31, 40, 63] {
            let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                    ud[u.index as usize] = s0;
                }
            }
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[View::RawUav(64)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
            assert_eq!(&out[0][..64], &console(s0)[..], "{name}, s0 = {s0}");
        }
    }
    eprintln!("ran on the hardware device: plain and fused first-lane reads, as the console runs them");
}


/// Two first-lane reads in a row, each where only the lanes above one root constant run, the
/// second above a larger one, so that the exchanges of the first and the second go through the
/// same LDS slots one after the other. Translated as plain, fused, and with each cut of
/// `VICTORY_SHADER_HOT` (`emit::with_hot`), and run: every form must give what the console
/// gives, wherever the first lane of each read is (in either host wave). The program is built
/// here from instruction words; no title bytes.
#[test]
fn chained_first_lane_reads_give_the_consoles_value_under_every_hot_cut() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0: this lane's output dword
        0x4A04_0000, // v_add_nc_u32 v2, s0, v0: a value of its own in every lane
        0xD760_0007,
        0x0001_7F02, // v_readlane_b32 s7, v2, 63 (a read across the halves: two host waves)
        0x7D82_0000, // v_cmp_lt_u32 vcc, s0, v0: the lanes above s0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0x7E0C_0502, // v_readfirstlane_b32 s6, v2
        0x7E08_0207, // v_mov_b32 v4, s7
        0x4A08_0806, // v_add_nc_u32 v4, s6, v4
        0xE070_1000,
        0x8002_0401, // buffer_store_dword v4, v1, s[8:11], 0 offen
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        0x7D82_0001, // v_cmp_lt_u32 vcc, s1, v0: the lanes above s1
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0x7E0C_0502, // v_readfirstlane_b32 s6, v2
        0x4A08_0806, // v_add_nc_u32 v4, s6, v4
        0xE070_1000,
        0x8002_0401, // buffer_store_dword v4, v1, s[8:11], 0 offen
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ];
    let mut native = native_of(&words, true, 64);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15;
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let make = |fuse: bool, hot: u32| {
        super::with_hot(hot, || lower::with_firstlane_fuse(fuse, || lowered_with_wave(&native, &p, &HashSet::new())))
    };
    let forms = [
        ("plain", make(false, 0)),
        ("fused", make(true, 0)),
        ("hot fuse", make(false, super::hot::FUSE)),
        ("hot fuse+trail", make(false, super::hot::FUSE | super::hot::TRAIL)),
        ("hot all", make(false, super::hot::ALL)),
    ];
    for (name, (wave, shader)) in &forms {
        assert_eq!(*wave, Some(32), "{name}: two host waves of 32");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).unwrap_or_else(|e| panic!("{name}: DXIL validation failed: {e:?}"));
        }
    }
    assert_ne!(forms[1].1.1.dxil, forms[3].1.1.dxil, "the trail is another translation");
    // the console: the lanes above s1 add the first lane's value of the second read
    let console = |s0: u32, s1: u32| {
        let mut out = [0u32; 64];
        let first0 = s0.wrapping_add(s0.wrapping_add(1));
        let r1 = first0.wrapping_add(s0.wrapping_add(63));
        let first1 = s0.wrapping_add(s1.wrapping_add(1));
        for t in 0..64u32 {
            if t > s0 {
                out[t as usize] = r1;
            }
            if t > s1 {
                out[t as usize] = r1.wrapping_add(first1);
            }
        }
        out
    };
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    for (name, (_, shader)) in &forms {
        let (root, pso) = match host.compute_pipeline(shader) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("the hardware device does not take this program: {e}; not run");
                return;
            }
        };
        // the first lane of each read in the lower half, in the upper half, and one of each
        for (s0, s1) in [(0u32, 10), (10, 31), (31, 40), (40, 50), (20, 62), (0, 63)] {
            let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                if let (RootType::Constants, 0) = (u.root, u.slot) {
                    match u.dword {
                        0 => ud[u.index as usize] = s0,
                        1 => ud[u.index as usize] = s1,
                        _ => {}
                    }
                }
            }
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[View::RawUav(64)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
            assert_eq!(&out[0][..64], &console(s0, s1)[..], "{name}, s0 = {s0}, s1 = {s1}");
        }
    }
    eprintln!("ran on the hardware device: chained first-lane reads, plain, fused and every hot cut");
}


/// A console wave32 program with console lanes (`v_mbcnt`) in a 32 x 2 group: thread (x, y)
/// stores 1 at dword 32y + x. Every dword must be written once: the host's relabelled thread
/// ids are a bijection of the group. A 32-lane host need not give a host wave a 32-aligned run
/// of flat ids (2-D groups are filled from 16 x 2 tiles on NVIDIA and RDNA), so the first flat
/// id of a wave rounded down gave two waves the same ids (issue #1243); the waves now take
/// their threads from a group counter. With `VICTORY_THREAD_TICKET=0` (the old rounding) the
/// count of dwords written is printed, not checked: it depends on the card.
#[test]
fn the_console_threads_of_a_two_dimensional_group_are_each_given_once() {
    let words = [
        0xD765_0003, // v_mbcnt_lo_u32_b32 v3, exec_lo, 0
        0x0001_007E,
        0x3408_0285, // v_lshlrev_b32 v4, 5, v1
        0x4A08_0104, // v_add_nc_u32 v4, v4, v0
        0x3408_0882, // v_lshlrev_b32 v4, 2, v4
        0x7E0A_0281, // v_mov_b32 v5, 1
        0x38 << 26 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 5 << 8 | 4, // buffer_store_dword v5, v4, s[8:11], 0 offen
    ];
    let mut native = native_of(&words, false, 64);
    native.io = StageIo::Cs(ComputeIo {
        rsrc2: 5 << 1 | 1 << 11, // 5 user SGPRs, thread ids x and y in v0, v1
        threads: [32, 2, 1],
    });
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let lower_with = |ticket: bool| {
        // SAFETY: tests that read this switch hold ONE_AT_A_TIME
        unsafe { std::env::set_var("VICTORY_THREAD_TICKET", if ticket { "1" } else { "0" }) };
        let shader = lowered_on(&native, &p, &HashSet::new(), 32);
        unsafe { std::env::remove_var("VICTORY_THREAD_TICKET") };
        shader.expect("lower")
    };
    let shader = lower_with(true);
    let old = lower_with(false);
    assert_ne!(shader.dxil, old.dxil, "the counter is used for a group of two host waves");
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    let run = |shader: &HostShader| -> Option<Vec<u32>> {
        let (root, pso) = match host.compute_pipeline(shader) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("the hardware device does not take this program: {e}; not run");
                return None;
            }
        };
        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        let out = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(64)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
        Some(out[0][..64].to_vec())
    };
    let Some(got) = run(&shader) else { return };
    let missing: Vec<usize> = (0..64).filter(|&i| got[i] != 1).collect();
    assert!(missing.is_empty(), "dwords not written once: {missing:?}");
    if let Some(before) = run(&old) {
        let written = before.iter().filter(|&&d| d == 1).count();
        eprintln!("the old rounding on this device: {written} of 64 dwords written");
    }
    eprintln!("ran on the hardware device: 64 of 64 console threads, each once");
}


/// DPP row_mask is relative to the console's wave64, not the host wave32.
/// This program uses only intra-row DPP, so the driver splits without exchange.
/// An identity quad permutation writes 7 in enabled rows/banks, leaving 2 in
/// disabled lanes. Both values are nonzero: a missing UAV store cannot pass.
#[test]
fn dpp_row_mask_uses_console_wave64_rows_on_wave32_host() {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let host = Host::new(false).ok();
    for threads in [64u32, 128] {
        for (rows, banks) in [(0xCu32, 0xF), (0x3, 0xF), (0x5, 0xF), (0xF, 0x5), (0xF, 0xF)] {
            let words = [
                0x3402_0082, // v_lshlrev_b32 v1, 2, v0: byte address
                0x7E04_0282, // v_mov_b32 v2, 2: old destination
                0x7E06_0287, // v_mov_b32 v3, 7: new value
                0x7E04_02FA, // v_mov_b32 v2, v3 DPP
                (rows << 28) | (banks << 24) | (0xE4 << 8) | 3, // quad_perm:[0,1,2,3]
                0xE070_1000,
                0x8002_0201, // buffer_store_dword v2, v1, s[8:11], 0 offen
            ];
            let native = native_of(&words, true, threads);
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir");
            let (wave, shader) = lowered_with_wave(&native, &p, &HashSet::new());
            assert_eq!(wave, Some(32), "must exercise split console wave64");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            let Some(host) = &host else { continue };
            let (root, pso) = host.compute_pipeline(&shader).expect("wave32 DPP pipeline");
            let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            let out = host.dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud))],
                    views: &[View::RawUav(threads as _)],
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            ).expect("DPP dispatch");
            for t in 0..threads {
                let row = (t % 64) / 16;
                let bank = (t % 16) / 4;
                let expected = if (rows >> row) & (banks >> bank) & 1 != 0 { 7 } else { 2 };
                assert_eq!(out[0][t as usize], expected,
                    "threads={threads}, rows={rows:x}, banks={banks:x}, thread={t}");
            }
        }
    }
    if host.is_none() {
        eprintln!("no SM 6.6 hardware device; translated but not run");
    }
}


/// `VICTORY_WAVE_BARRIER_CUT`: a console wave's lanes write their own LDS dword, read the
/// partner lane's (the other host wave) twice and their own once, write the sum, and read the
/// partner's again. The reads after the first need no meeting of the host waves (nothing was
/// written since); the write after the reads and the read after it do. With the switch the
/// translation has two meetings fewer (one barrier each, or three with console waves meeting
/// on their own), and the values are the console's.
#[test]
fn reads_after_reads_of_lds_need_no_meeting_of_the_host_waves() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0: this lane's LDS dword
        0x3A06_00BF, // v_xor_b32 v3, 63, v0
        0x3406_0682, // v_lshlrev_b32 v3, 2, v3: the partner lane's (other half, same wave)
        0x4A04_0000, // v_add_nc_u32 v2, s0, v0
        0xD834_0000,
        0x0000_0201, // ds_write_b32 v1, v2
        0xD8D8_0000,
        0x0400_0003, // ds_read_b32 v4, v3
        0xD8D8_0000,
        0x0500_0003, // ds_read_b32 v5, v3 (no meeting: only reads since)
        0xD8D8_0000,
        0x0600_0001, // ds_read_b32 v6, v1 (no meeting either)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x4A0E_0B04, // v_add_nc_u32 v7, v4, v5
        0x4A0E_0D07, // v_add_nc_u32 v7, v7, v6
        0xD834_0000,
        0x0000_0701, // ds_write_b32 v1, v7 (a meeting: the reads before it)
        0xD8D8_0000,
        0x0800_0003, // ds_read_b32 v8, v3 (a meeting: the write before it)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xD760_0007,
        0x0001_7F08, // v_readlane_b32 s7, v8, 63 (the console's lanes: 64-lane order)
        0x4A10_1007, // v_add_nc_u32 v8, s7, v8
        0xE070_1000,
        0x8002_0801, // buffer_store_dword v8, v1, s[8:11], 0 offen
    ];
    // what the last read finds: the partner's sum, written by it; plus lane 63's of the wave
    let console = |s0: u32, threads: u32| -> Vec<u32> {
        let found = |t: u32| {
            let partner = (t & !63) | ((t & 63) ^ 63);
            s0.wrapping_add(t).wrapping_mul(2).wrapping_add(s0.wrapping_add(partner))
        };
        (0..threads).map(|t| found(t).wrapping_add(found((t & !63) | 63))).collect()
    };
    for (threads, pairs) in [(64u32, false), (128, true)] {
        let mut native = native_of(&words, true, threads);
        if let StageIo::Cs(cs) = &mut native.io {
            cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
        }
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let lower_with = |cut: bool| {
            super::TEST_BARRIER_CUT.set(Some(cut));
            super::TEST_BARRIERS.set(0);
            let made = if pairs {
                lower::with_pair_meetings(|| lowered_with_wave(&native, &p, &HashSet::new()))
            } else {
                lowered_with_wave(&native, &p, &HashSet::new())
            };
            super::TEST_BARRIER_CUT.set(None);
            (made, super::TEST_BARRIERS.get())
        };
        let ((wave, _), n0) = lower_with(false);
        let ((wave_cut, shader), n1) = lower_with(true);
        assert_eq!(wave, Some(32), "threads {threads}");
        assert_eq!(wave_cut, Some(32), "threads {threads}");
        let per = if pairs { 3 } else { 1 };
        assert_eq!(n0 - n1, 2 * per, "threads {threads}: barriers {n0} -> {n1}");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(host) = Host::new(false) else {
            eprintln!("no SM 6.6 hardware device; not run");
            continue;
        };
        let (root, pso) = match host.compute_pipeline(&shader) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("the hardware device does not take this program: {e}; not run");
                continue;
            }
        };
        for s0 in [0u32, 1000, 0xFFFF_FF00] {
            let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                    ud[u.index as usize] = s0;
                }
            }
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[View::RawUav(threads)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
            assert_eq!(&out[0][..threads as usize], &console(s0, threads)[..], "threads {threads}, s0 = {s0:#x}");
        }
    }
}

/// `VICTORY_WAVE_BARRIER_CUT` with `VICTORY_FIRSTLANE_FUSE`, in every combination of the two:
/// the LDS exchange of the barrier-cut test above, then a first-lane read where only the lanes
/// above s0 run (two exchanges through LDS, in one round with the fuse). The cut must leave the
/// exchanges' own meetings alone: they are not LDS accesses of the title's, and the title's
/// accesses it leaves unmet must not be moved across them. One console wave of 64 threads (two
/// host waves, group barriers). The program is built here from instruction words; no title bytes.
#[test]
fn the_barrier_cut_and_the_first_lane_fuse_are_independent_and_both_give_the_consoles_values() {
    let words = [
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0: this lane's LDS dword
        0x3A06_00BF, // v_xor_b32 v3, 63, v0
        0x3406_0682, // v_lshlrev_b32 v3, 2, v3: the partner lane's (other half)
        0x4A04_0000, // v_add_nc_u32 v2, s0, v0
        0xD834_0000,
        0x0000_0201, // ds_write_b32 v1, v2
        0xD8D8_0000,
        0x0400_0003, // ds_read_b32 v4, v3
        0xD8D8_0000,
        0x0500_0003, // ds_read_b32 v5, v3 (no meeting with the cut)
        0xD8D8_0000,
        0x0600_0001, // ds_read_b32 v6, v1 (none either)
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x4A0E_0B04, // v_add_nc_u32 v7, v4, v5
        0x4A0E_0D07, // v_add_nc_u32 v7, v7, v6
        0xD834_0000,
        0x0000_0701, // ds_write_b32 v1, v7
        0xD8D8_0000,
        0x0800_0003, // ds_read_b32 v8, v3
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xD760_0007,
        0x0001_7F08, // v_readlane_b32 s7, v8, 63
        0x4A10_1007, // v_add_nc_u32 v8, s7, v8
        0x7D82_0000, // v_cmp_lt_u32 vcc, s0, v0: the lanes above s0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0x7E0C_0508, // v_readfirstlane_b32 s6, v8
        0x4A08_1006, // v_add_nc_u32 v4, s6, v8
        0xE070_1000,
        0x8002_0401, // buffer_store_dword v4, v1, s[8:11], 0 offen
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ];
    let mut native = native_of(&words, true, 64);
    if let StageIo::Cs(cs) = &mut native.io {
        cs.rsrc2 |= 1 << 15; // 512 bytes of LDS
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let make = |cut: bool, fuse: bool| {
        super::TEST_BARRIER_CUT.set(Some(cut));
        super::TEST_BARRIERS.set(0);
        let (wave, shader) = lower::with_firstlane_fuse(fuse, || lowered_with_wave(&native, &p, &HashSet::new()));
        super::TEST_BARRIER_CUT.set(None);
        assert_eq!(wave, Some(32), "cut {cut}, fuse {fuse}");
        (shader, super::TEST_BARRIERS.get())
    };
    let mut all = Vec::new();
    for fuse in [false, true] {
        let (plain, n0) = make(false, fuse);
        let (cut, n1) = make(true, fuse);
        assert!(n1 < n0, "fuse {fuse}: the cut leaves meetings out ({n0} -> {n1})");
        assert_ne!(plain.dxil, cut.dxil, "fuse {fuse}: the cut is another translation");
        all.push((format!("fuse {fuse}, no cut"), plain));
        all.push((format!("fuse {fuse}, cut"), cut));
    }
    // each switch changes the translation by itself
    assert_ne!(all[0].1.dxil, all[2].1.dxil, "the fuse is another translation");
    for (_, shader) in &all {
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
    }
    // the console: the lanes above s0 store v8 + the first of them's v8
    let console = |s0: u32| {
        let found = |t: u32| {
            let partner = (t & !63) | ((t & 63) ^ 63);
            s0.wrapping_add(t).wrapping_mul(2).wrapping_add(s0.wrapping_add(partner))
        };
        let v8 = |t: u32| found(t).wrapping_add(found(63));
        let mut out = [0u32; 64];
        for t in 0..64u32 {
            if t > s0 {
                out[t as usize] = v8(t).wrapping_add(v8(s0 + 1));
            }
        }
        out
    };
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return;
    };
    for (name, shader) in &all {
        let (root, pso) = match host.compute_pipeline(shader) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("the hardware device does not take this program: {e}; not run");
                return;
            }
        };
        for s0 in [0u32, 10, 31, 40, 62, 63] {
            let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                    ud[u.index as usize] = s0;
                }
            }
            let out = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[View::RawUav(64)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
            assert_eq!(&out[0][..64], &console(s0)[..], "{name}, s0 = {s0}");
        }
    }
    eprintln!("ran on the hardware device: barrier cut and first-lane fuse, each on and off");
}

/// The double sum of a console wave64 (`WaveActiveSum` of 64-bit floats: the compiler's tree of
/// `v_add_f64` over DPP moves, two reads of lanes 32 and 0 at the end), in two host waves, over
/// every combination of `VICTORY_WAVE_BARRIER_CUT` and `VICTORY_FIRSTLANE_FUSE`, for one console
/// wave in the group (the halves exchange through LDS with group barriers) and for two (they
/// meet on their own). What the double sum's exchange of two values does with each:
/// - one console wave, cut and fuse: one round of group barriers for both values (four fewer of 9);
/// - one console wave, cut without the fuse: the second pair of dwords is not reserved, so two
///   exchanges as before (no change);
/// - two console waves, cut (either fuse): one meeting for both values (six fewer of 13);
/// - no cut: as before.
///
/// With two console waves the cut also puts the exchange buffers on a multiple of four dwords:
/// with them an odd dword off, the driver's one 64-bit store of the two values lost the first
/// (the low words of the sum came out as the upper half's high words). Every translation gives the console's sum, bit for bit (lane values are 1 + k / 256 for small k, plus 2^-21 in the upper half's lanes, so
/// any order of the additions gives the same double). The program is built here from words.
#[test]
fn the_double_sum_of_a_console_wave_gives_the_consoles_value_whatever_the_cut_and_the_fuse() {
    let words = [
        0x3412_0082, // v_lshlrev_b32 v9, 2, v0: this thread's output dword
        0x4A14_0000, // v_add_nc_u32 v10, s0, v0
        0x360E_00A0, // v_and_b32 v7, 32, v0
        0x340E_0E9A, // v_lshlrev_b32 v7, 26, v7: bit 31 in the upper half's lanes
        0x3410_148C, // v_lshlrev_b32 v8, 12, v10
        0x3810_10FF,
        0x3FF0_0000, // v_or_b32 v8, 0x3ff00000, v8: this lane's term, 1 + (s0 + lane) / 256, + 2^-21 above lane 31
        0xBE84_25C1, // s_or_saveexec_b64 s[4:5], -1: every lane takes part
        0xD501_0001,
        0x0012_0E80, // v_cndmask_b32 v1, 0, v7, s[4:5]
        0xD501_0002,
        0x0012_1080, // v_cndmask_b32 v2, 0, v8, s[4:5]
        // 1, 2, 4 lanes: dpp8 neighbours, pairs, quads (the pair of dwords moved, then added)
        0x7E06_02E9,
        0xDE54_C101, // v_mov_b32 v3, v1 dpp8:[1,0,3,2,5,4,7,6]
        0x7E08_02E9,
        0xDE54_C102, // v_mov_b32 v4, v2 dpp8:[1,0,3,2,5,4,7,6]
        0xD564_0001,
        0x0002_0701, // v_add_f64 v[1:2], v[1:2], v[3:4]
        0x7E06_02E9,
        0x9360_1201, // v_mov_b32 v3, v1 dpp8:[2,2,0,0,6,6,4,4]
        0x7E08_02E9,
        0x9360_1202, // v_mov_b32 v4, v2 dpp8:[2,2,0,0,6,6,4,4]
        0xD564_0001,
        0x0002_0701, // v_add_f64 v[1:2], v[1:2], v[3:4]
        0x7E06_02E9,
        0x0009_2401, // v_mov_b32 v3, v1 dpp8:[4,4,4,4,0,0,0,0]
        0x7E08_02E9,
        0x0009_2402, // v_mov_b32 v4, v2 dpp8:[4,4,4,4,0,0,0,0]
        0xD564_0001,
        0x0002_0701, // v_add_f64 v[1:2], v[1:2], v[3:4]
        // 8 lanes: the row's other half; 16: the other row of the half
        0x7E06_02FA,
        0xFF09_4001, // v_mov_b32 v3, v1 row_mirror bound_ctrl:1
        0x7E08_02FA,
        0xFF09_4002, // v_mov_b32 v4, v2 row_mirror bound_ctrl:1
        0xD564_0001,
        0x0002_0701, // v_add_f64 v[1:2], v[1:2], v[3:4]
        0xD778_0003,
        0x0201_0101, // v_permlanex16_b32 v3, v1, 0, 0
        0xD778_0004,
        0x0201_0102, // v_permlanex16_b32 v4, v2, 0, 0
        0xD564_0001,
        0x0002_0701, // v_add_f64 v[1:2], v[1:2], v[3:4]
        // 32 lanes: the upper half's sum, read from lane 32 and added in each lane
        0xD760_0006,
        0x0001_4101, // v_readlane_b32 s6, v1, 32
        0xD760_0007,
        0x0001_4102, // v_readlane_b32 s7, v2, 32
        0xD564_0001,
        0x0002_0206, // v_add_f64 v[1:2], s[6:7], v[1:2]
        0xD760_0006,
        0x0001_0101, // v_readlane_b32 s6, v1, 0: the wave's total
        0xD760_0007,
        0x0001_0102, // v_readlane_b32 s7, v2, 0
        0xBEFE_0404, // s_mov_b64 exec, s[4:5]
        0x7E0A_0206, // v_mov_b32 v5, s6
        0x7E0C_0207, // v_mov_b32 v6, s7
        0xE070_1000,
        0x8002_0509, // buffer_store_dword v5, v9, s[8:11], 0 offen
        0xE070_1200,
        0x8002_0609, // buffer_store_dword v6, v9, s[8:11], 0 offen offset:512
    ];
    let console = |s0: u32, threads: u32| -> Vec<u64> {
        (0..threads)
            .map(|t| {
                let base = t & !63;
                (base..base + 64)
                    .map(|l| f64::from_bits(u64::from(0x3FF0_0000 | (s0 + l) << 12) << 32 | u64::from(l & 32) << 26))
                    .sum::<f64>()
                    .to_bits()
            })
            .collect()
    };
    for (threads, pairs) in [(64u32, false), (128, true)] {
        let native = native_of(&words, true, threads);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let make = |cut: bool, fuse: bool| {
            super::TEST_BARRIER_CUT.set(Some(cut));
            super::TEST_BARRIERS.set(0);
            let (wave, shader) = lower::with_firstlane_fuse(fuse, || {
                if pairs {
                    lower::with_pair_meetings(|| lowered_with_wave(&native, &p, &HashSet::new()))
                } else {
                    lowered_with_wave(&native, &p, &HashSet::new())
                }
            });
            super::TEST_BARRIER_CUT.set(None);
            assert_eq!(wave, Some(32), "threads {threads}, cut {cut}, fuse {fuse}");
            (shader, super::TEST_BARRIERS.get())
        };
        let mut all = Vec::new();
        for fuse in [false, true] {
            let (plain, n0) = make(false, fuse);
            let (cut, n1) = make(true, fuse);
            // (the number of group barriers each translation has; see the comment above)
            let expect = match (pairs, fuse) {
                (true, _) => n0 - 6,
                (false, true) => n0 - 4,
                (false, false) => n0,
            };
            assert_eq!(n1, expect, "threads {threads}, fuse {fuse}: barriers {n0} -> {n1}");
            all.push((format!("threads {threads}, fuse {fuse}, no cut"), plain));
            all.push((format!("threads {threads}, fuse {fuse}, cut"), cut));
        }
        for (_, shader) in &all {
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
        }
        let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(host) = Host::new(false) else {
            eprintln!("no SM 6.6 hardware device; not run");
            continue;
        };
        for (name, shader) in &all {
            let (root, pso) = match host.compute_pipeline(shader) {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("the hardware device does not take this program: {e}; not run");
                    break;
                }
            };
            for s0 in [0u32, 5, 100] {
                let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                for u in &shader.user_data {
                    if let (RootType::Constants, 0, 0) = (u.root, u.slot, u.dword) {
                        ud[u.index as usize] = s0;
                    }
                }
                let out = host
                    .dispatch(
                        &root,
                        &pso,
                        &Dispatch {
                            roots: vec![(0, Root::Constants(ud))],
                            views: &[View::RawUav(256)],
                            samplers: &[],
                            groups: [1, 1, 1],
                        },
                    )
                    .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
                let got: Vec<u64> =
                    (0..threads as usize).map(|t| u64::from(out[0][t]) | u64::from(out[0][128 + t]) << 32).collect();
                assert_eq!(got, console(s0, threads), "{name}, s0 = {s0}");
            }
        }
    }
}

/// Runs `f` with `VICTORY_WAVE_RECOVER` on (`on`) or off, for this thread only.
fn with_recover<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ir::TEST_RECOVER.set(None);
        }
    }
    ir::TEST_RECOVER.set(Some(on));
    let _reset = Reset;
    f()
}

/// A wave64 program of 128 threads (two console waves) that leaves early when no lane of its
/// wave is below s0, as the console's compiler does when the end of the program is too far for
/// a branch: `s_cbranch_execnz` over a far jump to the end. `extra` are words that go into the
/// far jump's block before it, and `work_at_end` puts an instruction between the jump's target
/// and the end of the program. Then the gate: every thread stores 1, or 2 when some lane of its
/// console wave that is still running has the thread number s1 (the lanes that fail a test).
/// (Ported from DoubleGhosty 0da18ad4.)
fn far_early_out(extra: &[u32], work_at_end: bool) -> NativeProgram {
    let gate = [
        0x7D84_0001, // v_cmp_eq_u32 vcc, s1, v0
        0xBE90_106A, // s_bcnt1_i32_b64 s16, vcc
        0xBF06_8010, // s_cmp_eq_u32 s16, 0
        0x8511_8281, // s_cselect_b32 s17, 1, 2
        0x7E02_0211, // v_mov_b32 v1, s17
        0x3404_0082, // v_lshlrev_b32 v2, 2, v0
        0x38 << 26 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 1 << 8 | 2, // buffer_store_dword v1, v2, s[8:11], 0 offen
    ];
    let jump = [
        0xBE8E_1F00, // s_getpc_b64 s[14:15]
        0x800E_FF0E,
        4 * (4 + gate.len() as u32), // s_add_u32 s14, s14, the way to the end
        0x820F_800F, // s_addc_u32 s15, s15, 0
        0xBE80_200E, // s_setpc_b64 s[14:15]
    ];
    let mut words = vec![
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF89_0000 | (extra.len() + jump.len()) as u32, // s_cbranch_execnz over the jump
    ];
    words.extend_from_slice(extra);
    words.extend_from_slice(&jump);
    words.extend_from_slice(&gate);
    if work_at_end {
        words.push(0x7E06_0281); // v_mov_b32 v3, 1
    }
    native_of(&words, true, 128)
}

fn branches_named(p: &ir::Program, name: &str) -> usize {
    p.blocks.iter().filter(|b| b.insts.last().is_some_and(|i| i.name() == name)).count()
}

/// What the gate of [`far_early_out`] stores in each of 128 threads.
fn gate_expected(below: u32, failing: u32) -> Vec<u32> {
    (0..128u32)
        .map(|t| {
            let some_fail = failing < below && failing / 64 == t / 64;
            match (t < below, some_fail) {
                (false, _) => 0,
                (true, false) => 1,
                (true, true) => 2,
            }
        })
        .collect()
}

#[test]
fn a_far_early_out_is_left_out_and_the_gate_counts_the_lanes_of_both_halves() {
    let native = far_early_out(&[], false);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    assert_eq!(branches_named(&p, "s_cbranch_execnz"), 1);
    // off (the default): the far early-out stays
    with_recover(false, || {
        assert!(ir::without_early_outs(&p).is_none());
        assert!(ir::without_skips(&p, false).is_none());
    });
    lower::take_needs();
    let kept = lowered(&native, &p, &HashSet::new());
    assert!(
        matches!(&kept, Err(ShaderError::Unsupported { what, .. }) if what.ends_with("where not every lane runs")),
        "{:?}",
        kept.err()
    );
    with_recover(true, || {
        for (name, form) in [("early-outs", ir::without_early_outs(&p)), ("skips", ir::without_skips(&p, false))] {
            let form = form.unwrap_or_else(|| panic!("without {name}: the far early-out stays"));
            assert_eq!(branches_named(&form, "s_cbranch_execnz"), 0, "without {name}");
        }
        let form = ir::without_early_outs(&p).expect("left out");
        let shader = lowered(&native, &form, &HashSet::new()).expect("lower");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        // (threads below s0 are in bounds; the one thread s1 fails the test) A failing thread of
        // the upper half gives 2 to the lower half's threads as well, and a failing thread out of
        // bounds counts for nothing
        for (below, failing) in [(128u32, 40u32), (128, 100), (128, 63), (40, 50), (40, 10), (33, 32), (1, 0), (0, 5)] {
            let Some(got) = whole_uav(&shader, [below, failing], 128) else { return };
            assert_eq!(got, gate_expected(below, failing), "{below} threads in bounds, thread {failing} fails");
        }
        eprintln!("ran on the hardware device: the gate's count over both halves of each console wave");
    });
}

#[test]
fn a_far_jump_that_does_work_is_not_an_early_out() {
    // work in the jump's block, and work between the jump's target and the end
    with_recover(true, || {
        for (name, native) in [
            ("work in the jump", far_early_out(&[0xBE94_0385], false)), // s_mov_b32 s20, 5
            ("work at the target", far_early_out(&[], true)),
        ] {
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            assert_eq!(branches_named(&p, "s_cbranch_execnz"), 1, "{name}");
            assert!(ir::without_early_outs(&p).is_none(), "{name}");
            assert!(ir::without_skips(&p, false).is_none(), "{name}");
            assert!(ir::without_skips(&p, true).is_none(), "{name}");
        }
    });
}

/// `if (t < s0) { park s[20:21]; if (s1 == 0) {..} else {..}; take it back }` and a read of
/// s[20:21] after the join, as the console's compiler leaves a parked scalar across an inner
/// branch. `then` is the inner branch's first arm; the second one leaves the parked scalar alone.
fn parked_across_an_inner_branch(then: u32) -> ir::Program {
    let body = [
        0xBE96_0414, // s_mov_b64 s[22:23], s[20:21]
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0xBF85_0002, // s_cbranch_scc1 to the second arm
        then,
        0xBF82_0001, // s_branch to the join
        0xBE98_0382, // s_mov_b32 s24, 2
        0xBE94_0416, // s_mov_b64 s[20:21], s[22:23]
    ];
    let mut words = vec![
        0xBE94_0406, // s_mov_b64 s[20:21], s[6:7]
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | body.len() as u32, // s_cbranch_execz past the body
    ];
    words.extend_from_slice(&body);
    words.extend_from_slice(&[
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        0x7E02_0214, // v_mov_b32 v1, s20
    ]);
    let native = native(&words);
    ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build")
}

#[test]
fn a_skip_whose_parked_scalars_pass_an_inner_branch_unchanged_is_left_out() {
    let p = parked_across_an_inner_branch(0xBE96_0314); // s_mov_b32 s22, s20
    assert_eq!(branches_named(&p, "s_cbranch_execz"), 1);
    // (s22 comes back through a phi of the inner join whose two arguments are copies of one
    // value: only `deep` with `VICTORY_WAVE_RECOVER` follows it)
    assert!(ir::without_skips(&p, false).is_none());
    with_recover(false, || assert!(ir::without_skips(&p, true).is_none()));
    let deep = with_recover(true, || ir::without_skips(&p, true)).expect("left out");
    assert_eq!(branches_named(&deep, "s_cbranch_execz"), 0);
}

#[test]
fn a_skip_whose_parked_scalar_an_inner_branch_changes_is_kept() {
    let p = parked_across_an_inner_branch(0xBE96_0387); // s_mov_b32 s22, 7
    assert_eq!(branches_named(&p, "s_cbranch_execz"), 1);
    assert!(ir::without_skips(&p, false).is_none());
    with_recover(true, || assert!(ir::without_skips(&p, true).is_none()));
}

/// Runs `f` with `VICTORY_SCC_WAVE` on (`on`) or off, for this thread only.
fn with_scc_wave<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            structure::TEST_SCC_WAVE.set(None);
        }
    }
    structure::TEST_SCC_WAVE.set(Some(on));
    let _reset = Reset;
    f()
}

/// A scalar `s_cbranch_scc0` on the SCC of `s_and_b64 s[18:19], vcc, exec` (a mask operation
/// that does not write EXEC) inside a lane branch: one lane that has the bit is enough for the
/// whole wave (ported from DoubleGhosty 9a4aa8d3, d2f23973). Constructed words.
fn mask_scc_branch() -> NativeProgram {
    let mut body = vec![
        0xBF8C_0000, // s_waitcnt 0: wait for the fixture's scalar descriptor load
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | 9, // s_cbranch_execz to the restore
        0x7D84_0001, // v_cmp_eq_u32 vcc, s1, v0
        0x8792_7E6A, // s_and_b64 s[18:19], vcc, exec
    ];
    body.extend_from_slice(&[
        0xBF84_0002, // s_cbranch_scc0 to the value 1
        0x7E04_0282, // v_mov_b32 v2, 2
        0xBF82_0001, // s_branch to the store
        0x7E04_0281, // v_mov_b32 v2, 1
        0x3402_0082, // v_lshlrev_b32 v1, 2, v0
        0xE070_1000,
        0x8002_0201, // buffer_store_dword v2, v1, s[8:11], 0 offen
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
    ]);
    native(&body)
}

#[test]
fn a_branch_on_a_mask_scc_is_the_waves_only_with_the_switch() {
    let native = mask_scc_branch();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    let off = with_scc_wave(false, || structure::structure(&p).expect("structure"));
    assert!(off.wave_scc.is_empty());
    let on = with_scc_wave(true, || structure::structure(&p).expect("structure"));
    assert_eq!(on.wave_scc.len(), 1, "the one scc0 branch is wave-wide");
    let split = with_scc_wave(true, || structure::with_per_lane(|| structure::structure(&p).expect("structure")));
    assert!(split.wave_scc.is_empty(), "split per lane as without the switch");
}

#[test]
fn a_program_with_a_mask_scc_branch_translates_with_and_without_the_switch() {
    let native = mask_scc_branch();
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    for on in [false, true] {
        with_scc_wave(on, || {
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
            let io = io::raise(&p, &native).expect("io");
            let c = crate::Container { digest: [0; 16], version: (1, 0), parts: Vec::new() };
            let was = lower::TEST_HOST_WAVE.replace(Some(32));
            let r = super::emit(&c, &native, &p, &st, &io, &res);
            lower::TEST_HOST_WAVE.set(was);
            let shader = r.unwrap_or_else(|e| panic!("switch {on}: {e}"));
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                v.validate(&mut shader.dxil.clone()).expect("DXIL validation");
            }
        });
    }
}
