//! Paired wave64 execution keeps inactive lanes' register values available to lane reads.
//! All programs are synthetic instruction words; the expected words follow the console ISA.

use super::*;

fn paired(body: &[u32]) -> HostShader {
    let native = native_of(body, true, 64);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let c = crate::Container { digest: [0; 16], version: (1, 0), parts: Vec::new() };
    // Exercise the production retry that keeps EXEC guards around dormant VGPR writes.
    let shader = super::super::with_test_host_wave(32, || {
        super::super::paired_form(&c, &native, &p)
    }).expect("paired wave32 production translation");
    let thread = std::thread::current();
    let case = thread.name().unwrap_or("<unnamed>");
    match validator::Validator::load(validator::Validator::default_path().as_deref()) {
        Ok(mut validator) => {
            let mut dxil = shader.dxil.clone();
            validator.validate(&mut dxil).expect("paired DXIL validation");
            eprintln!("paired DXIL validated case={case} hot={} bytes={}",
                crate::emit::shader_hot(), dxil.len());
        }
        Err(error) => eprintln!("paired DXIL unavailable case={case}: {error}"),
    }
    shader
}

fn check(shader: &HostShader, cases: &[[u32; 4]], expected: impl Fn([u32; 4]) -> Vec<u32>) {
    let _one = super::super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; paired execution not run");
        return;
    };
    let (root, pso) = host.compute_pipeline(shader).expect("paired compute pipeline");
    for &constants in cases {
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            if u.root == RootType::Constants && u.slot == 0 && (u.dword as usize) < constants.len() {
                ud[u.index as usize] = constants[u.dword as usize];
            }
        }
        let out = host.dispatch(&root, &pso, &Dispatch {
            roots: vec![(0, Root::Constants(ud))],
            views: &[View::RawUav(128)],
            samplers: &[],
            groups: [1, 1, 1],
        }).expect("paired dispatch");
        assert_eq!(&out[0][..128], expected(constants).as_slice(), "constants {constants:?}");
    }
}

// Each reader has two output dwords: console lanes 31 and 63's saved values. The body is
// large enough for the joint form's block guard; these source lanes need not enter it.
const READ_DORMANT: &[u32] = &[
    0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0: readers t < s0
    0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
    0xBF88_000A, // s_cbranch_execz restore
    0xD760_0006, 0x0001_3F02, // v_readlane_b32 s6, v2, 31
    0xD760_0007, 0x0001_7F02, // v_readlane_b32 s7, v2, 63
    0x7E06_0206, // v_mov_b32 v3, s6
    0x7E08_0207, // v_mov_b32 v4, s7
    0xE070_1000, 0x8002_0301, // buffer_store_dword v3, v1, s[8:11], 0 offen
    0xE070_1004, 0x8002_0401, // buffer_store_dword v4, v1, s[8:11], 0 offen offset:4
    0xBEFE_040C, // restore: s_mov_b64 exec, s[12:13]
];

#[test]
fn paired_reads_lanes_31_and_63_outside_the_readers_mask() {
    let mut body = vec![
        0x3402_0083, // v_lshlrev_b32 v1, 3, v0: two output dwords per lane
        0x4A04_0001, // v_add_nc_u32 v2, s1, v0: initialize all 64 register values
    ];
    body.extend_from_slice(READ_DORMANT);
    let shader = paired(&body);
    let cases: Vec<_> = [0, 1, 8, 16, 31, 32, 40, 64].into_iter()
        .flat_map(|readers| [100, 0xffff_fff0].map(|seed| [readers, seed, 0, 0]))
        .collect();
    check(&shader, &cases, |[readers, seed, _, _]| {
        let mut out = vec![0; 128];
        for lane in 0..readers.min(64) as usize {
            out[2 * lane] = seed.wrapping_add(31);
            out[2 * lane + 1] = seed.wrapping_add(63);
        }
        out
    });
}

#[test]
fn paired_keeps_values_from_a_disjoint_producer_region() {
    let mut body = vec![
        0x3402_0083, // v_lshlrev_b32 v1, 3, v0
        0x4A04_0001, // v_add_nc_u32 v2, s1, v0
        0x7D82_0002, // v_cmp_lt_u32 vcc, s2, v0: producers t > s2
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0006, // s_cbranch_execz restore
        0x7E0C_0502, // v_readfirstlane_b32 s6, v2
        0x4A04_0406, // v_add_nc_u32 v2, s6, v2
        0x4A04_0403, // four additions keep the producer above the block-guard threshold
        0x4A04_0403,
        0x4A04_0403,
        0x4A04_0403,
        0xBEFE_040C, // restore: s_mov_b64 exec, s[12:13]
    ];
    body.extend_from_slice(READ_DORMANT);
    let shader = paired(&body);
    check(&shader, &[[16, 100, 47, 7], [8, 200, 23, 3], [16, 0xffff_fff0, 47, 9]],
        |[readers, seed, cutoff, add]| {
            let value = |lane: u32| {
                let old = seed.wrapping_add(lane);
                if lane > cutoff {
                    old.wrapping_add(seed.wrapping_add(cutoff + 1)).wrapping_add(add.wrapping_mul(4))
                } else {
                    old
                }
            };
            let mut out = vec![0; 128];
            for lane in 0..readers.min(64) as usize {
                out[2 * lane] = value(31);
                out[2 * lane + 1] = value(63);
            }
            out
        });
}

#[test]
fn paired_first_lane_uses_the_active_upper_bank() {
    let shader = paired(&[
        0x3402_0083, // v_lshlrev_b32 v1, 3, v0
        0x4A04_0001, // v_add_nc_u32 v2, s1, v0
        0x7D82_0000, // v_cmp_lt_u32 vcc, s0, v0: active lanes t > s0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0008, // s_cbranch_execz restore
        0x7E0C_0502, // v_readfirstlane_b32 s6, v2
        0x4A06_0006, // v_add_nc_u32 v3, s6, v0
        0x4A06_0603, // four additions exercise a guarded block without changing its mask
        0x4A06_0603,
        0x4A06_0603,
        0x4A06_0603,
        0xE070_1000, 0x8002_0301, // buffer_store_dword v3, v1, s[8:11], 0 offen
        0xBEFE_040C, // restore: s_mov_b64 exec, s[12:13]
    ]);
    check(&shader, &[[0, 100, 0, 7], [31, 200, 0, 3], [40, 300, 0, 9], [62, 400, 0, 1], [63, 500, 0, 2]],
        |[cutoff, seed, _, add]| {
            let mut out = vec![0; 128];
            for lane in cutoff + 1..64 {
                out[2 * lane as usize] = seed.wrapping_add(cutoff + 1).wrapping_add(lane).wrapping_add(add * 4);
            }
            out
        });
}

#[test]
fn paired_readlane_wraps_dynamic_indices_to_six_bits() {
    let shader = paired(&[
        0x3402_0083, // v_lshlrev_b32 v1, 3, v0
        0x4A04_0001, // v_add_nc_u32 v2, s1, v0
        0xD760_0006, 0x0000_0502, // v_readlane_b32 s6, v2, s2
        0xD760_0007, 0x0000_0702, // v_readlane_b32 s7, v2, s3
        0x7E06_0206, // v_mov_b32 v3, s6
        0x7E08_0207, // v_mov_b32 v4, s7
        0xE070_1000, 0x8002_0301, // buffer_store_dword v3, v1, s[8:11], 0 offen
        0xE070_1004, 0x8002_0401, // buffer_store_dword v4, v1, s[8:11], 0 offen offset:4
    ]);
    let cases: Vec<_> = [[0, 31], [32, 63], [64, 95], [96, 127], [128, u32::MAX]]
        .into_iter()
        .flat_map(|[a, b]| [100, 0xffff_fff0].map(|seed| [0, seed, a, b]))
        .collect();
    check(&shader, &cases, |[_, seed, a, b]| {
        let mut out = vec![0; 128];
        // V_READLANE_B32 uses S1[5:0], including when S1 is an SGPR.
        for pair in out.as_chunks_mut::<2>().0 {
            pair[0] = seed.wrapping_add(a & 63);
            pair[1] = seed.wrapping_add(b & 63);
        }
        out
    });
}

#[test]
fn paired_reads_values_of_lanes_that_already_left_a_loop() {
    let shader = paired(&[
        0x3402_0083, // v_lshlrev_b32 v1, 3, v0
        0x4A04_0001, // v_add_nc_u32 v2, s1, v0: saved value in every lane
        0x4A08_00FF, 0xFFFF_FFC0, // v_add_nc_u32 v4, -64, v0: lane i needs 64-i rounds
        0x7E06_0280, // v_mov_b32 v3, 0
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x7D88_0000, // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A, // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0012, // s_cbranch_execz restore: 18 dwords after the branch
        0xBE8E_0480, // s_mov_b64 s[14:15], 0: lanes that have finished
        0x4A04_0481, // loop: v_add_nc_u32 v2, 1, v2
        0xD760_0006, 0x0001_3F02, // v_readlane_b32 s6, v2, 31
        0xD760_0007, 0x0001_7F02, // v_readlane_b32 s7, v2, 63
        0x7E06_0206, // v_mov_b32 v3, s6
        0x7E0A_0207, // v_mov_b32 v5, s7
        0x4A08_0881, // v_add_nc_u32 v4, 1, v4
        0x7D84_0880, // v_cmp_eq_u32 vcc, 0, v4
        0x888E_0E6A, // s_or_b64 s[14:15], vcc, s[14:15]
        0x8AFE_0E7E, // s_andn2_b64 exec, exec, s[14:15]
        0xBF89_FFF4, // s_cbranch_execnz loop: 12 dwords back from the next instruction
        0x88FE_0E7E, // s_or_b64 exec, exec, s[14:15]
        0xE070_1000, 0x8002_0301, // buffer_store_dword v3, v1, s[8:11], 0 offen
        0xE070_1004, 0x8002_0501, // buffer_store_dword v5, v1, s[8:11], 0 offen offset:4
        0xBEFE_040C, // restore: s_mov_b64 exec, s[12:13]
    ]);
    let cases: Vec<_> = [64, 48, 32, 1, 0].into_iter()
        .flat_map(|readers| [100, 0xffff_fff0].map(|seed| [readers, seed, 0, 0]))
        .collect();
    check(&shader, &cases, |[readers, seed, _, _]| {
        let mut out = vec![0; 128];
        for lane in 0..readers.min(64) {
            let rounds = 64 - lane;
            for (bank, source) in [31, 63].into_iter().enumerate() {
                // A source outside the outer mask never runs. A source that finishes
                // earlier keeps its final VGPR for readers still taking later rounds.
                let updates = if source < readers { rounds.min(64 - source) } else { 0 };
                out[2 * lane as usize + bank] = seed.wrapping_add(source).wrapping_add(updates);
            }
        }
        out
    });
}
