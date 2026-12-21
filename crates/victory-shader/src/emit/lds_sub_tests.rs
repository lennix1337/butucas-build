//! Synthetic LDS subtraction with an explicit, thread-local choice of native or CAS lowering.
//! Unpaired controls run on hardware; CAS must run on hardware and WARP. Native subtraction
//! suspended WARP in gates-fixes2-lds-native, so that failed control is separate from this gate.
//! Paired cases require identical DXIL with the override off/on and execute the native form.

use super::*;

const LANES: usize = 64;
const WORDS: usize = LANES * 4;

#[derive(Clone, Copy, Debug)]
struct Operation {
    negated_add: bool,
    returns: bool,
}

const OPERATIONS: [Operation; 4] = [
    Operation { negated_add: false, returns: false },
    Operation { negated_add: false, returns: true },
    Operation { negated_add: true, returns: false },
    Operation { negated_add: true, returns: true },
];

fn at(op: u8, dst: u8, addr: u8, data: u8, offset: u8) -> [u32; 2] {
    let [word, regs] = ds(op, dst, addr, data);
    [word | u32::from(offset), regs]
}

fn shader(op: Operation, paired: bool, shared: bool, masked: bool, cas: bool) -> HostShader {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            lower::TEST_LDS_SUB_CAS.set(self.0);
        }
    }
    let _restore = Restore(lower::TEST_LDS_SUB_CAS.replace(Some(cas)));
    let mut body = Vec::new();
    let (save_exec, restore_exec) = if paired {
        (0xBE8C_246A, 0xBEFE_040C) // s[12:13], EXEC64
    } else {
        (0xBE8C_3C6A, 0xBEFE_030C) // s12, EXEC32
    };
    if shared {
        body.push(vop1(1, 5, 0x80)); // all lanes address the same three cells
    } else {
        body.push(vop2(0x1a, 5, 0x84, 0)); // 16 bytes per lane
    }
    body.push(vop1(1, 6, vgpr(4))); // retained when the instruction has no result or EXEC is off
    if shared {
        body.extend_from_slice(&[
            0x7D88_0081, // v_cmp_gt_u32 vcc, 1, v0: lane 0 initializes
            save_exec,
            0xBF88_0006, // s_cbranch_execz past the three writes
        ]);
    }
    body.extend_from_slice(&at(DS_WRITE_B32, 0, 5, 3, 0));
    body.extend_from_slice(&at(DS_WRITE_B32, 0, 5, 1, 4));
    body.extend_from_slice(&at(DS_WRITE_B32, 0, 5, 4, 8));
    if shared {
        body.push(restore_exec);
    }
    body.push(S_BARRIER);

    let data = if op.negated_add {
        body.push(vop2(0x26, 7, 0x80, 2)); // v_sub_nc_u32 v7, 0, v2
        7
    } else {
        2
    };
    if masked {
        body.extend_from_slice(&[
            0x7D88_0002, // v_cmp_gt_u32 vcc, s2, v0: active lane count
            save_exec,
            0xBF88_0002,
        ]);
    }
    let code = u8::from(!op.negated_add) | if op.returns { 0x20 } else { 0 };
    body.extend_from_slice(&at(code, 6, 5, data, 4));
    if masked {
        body.push(restore_exec);
    }
    body.push(S_BARRIER);
    body.extend_from_slice(&at(DS_READ_B32, 1, 5, 0, 4));
    body.extend_from_slice(&at(DS_READ_B32, 3, 5, 0, 0));
    body.extend_from_slice(&at(DS_READ_B32, 4, 5, 0, 8));
    body.push(vop2(0x1a, 7, 0x84, 0)); // four output dwords per console lane
    for (index, data) in [6, 1, 3, 4].into_iter().enumerate() {
        body.extend_from_slice(&[
            0xE070_1000 | (index as u32 * 4),
            0x8002_0007 | (data as u32) << 8,
        ]);
    }
    body.push(S_ENDPGM);

    let mut native = native_cs(&body, LANES as u32, if shared { 512 } else { 1024 });
    native.wave64 = paired;
    if !paired {
        return lower_cs(&native);
    }
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("LDS paired IR");
    let container = crate::Container { digest: [0; 16], version: (1, 0), parts: Vec::new() };
    let shader = super::super::with_test_host_wave(32, || {
        super::super::paired_form(&container, &native, &p)
    }).expect("LDS paired production translation");
    if let Ok(mut validator) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut dxil = shader.dxil.clone();
        validator.validate(&mut dxil).expect("LDS paired DXIL validation");
    }
    shader
}

fn run(
    shader: &HostShader,
    name: &str,
    devices: &[(&str, bool)],
    cases: &[[u32; 4]],
    mut check: impl FnMut(&str, [u32; 4], &[u32]),
) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for &(backend, warp) in devices {
        eprintln!("LDS {name} on {backend}: running {} cases", cases.len());
        let host = Host::new(warp).unwrap_or_else(|e| {
            panic!("{name} on {backend}: this LDS regression requires an SM 6.6 device; execution cannot be skipped: {e}")
        });
        let (root, pso) = host.compute_pipeline(shader)
            .unwrap_or_else(|e| panic!("{name} on {backend}: LDS pipeline: {e}"));
        for (case, &inputs) in cases.iter().enumerate() {
            let mut ud = vec![0; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) => inputs[u.dword as usize],
                    (RootType::Table, 1) => 0,
                    other => panic!("unexpected LDS user data {other:?}"),
                };
            }
            let result = host.dispatch(&root, &pso, &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(WORDS as u32)],
                samplers: &[],
                groups: [1, 1, 1],
            }).unwrap_or_else(|e| panic!("{name} on {backend}: LDS dispatch case {case}, inputs {inputs:?}: {e}"));
            check(backend, inputs, &result[0][..WORDS]);
        }
        eprintln!("LDS {name} on {backend}: {} cases passed", cases.len());
    }
}

#[test]
fn inactive_lds_reads_use_a_safe_address_and_keep_the_destination() {
    let mut body = vec![
        vop2(0x1a, 5, 0x82, 0), // one initialized dword per lane
    ];
    body.extend_from_slice(&at(DS_WRITE_B32, 0, 5, 1, 0));
    body.extend_from_slice(&[
        S_BARRIER,
        vop1(1, 5, vgpr(2)), // stale address, possibly outside LDS
        vop1(1, 6, vgpr(4)), // destination retained by inactive lanes
        0x7D88_0002, // v_cmp_gt_u32 vcc, s2, v0
        0xBE8C_3C6A, // s_and_saveexec_b32 s12, vcc
        vop1(1, 5, 0x80), // active lanes use dword zero
    ]);
    body.extend_from_slice(&at(DS_READ_B32, 6, 5, 0, 0));
    body.extend_from_slice(&[
        0xBEFE_030C, // restore EXEC32
        vop2(0x1a, 7, 0x84, 0), // one output per lane, four dwords apart
        0xE070_1000,
        0x8002_0607, // store v6 at v7
        S_ENDPGM,
    ]);
    let native = native_cs(&body, LANES as u32, 512);
    let control = lower::with_idle_lds_reads(false, || lower_cs(&native));
    let candidate = lower::with_idle_lds_reads(true, || lower_cs(&native));
    assert_ne!(control.dxil, candidate.dxil, "guarded LDS read was not changed");
    assert_eq!(control.dxil, lower_cs(&native).dxil, "per-program setting leaked");
    let check = |backend: &str, [value, _, active, sentinel]: [u32; 4], words: &[u32]| {
        for (lane, got) in words.as_chunks::<4>().0.iter().enumerate() {
            assert_eq!(got[0], if lane < active as usize { value } else { sentinel }, "{backend}: lane {lane}");
        }
    };
    let safe = [0, 1, 31, 32, 33, 63, 64].map(|active| [17, 4, active, 99]);
    let stale = [0, 1, 31, 32, 33, 63, 64].map(|active| [17, 0xffff_fffc, active, 99]);
    run(&control, "idle reads control", &[("hardware", false)], &safe, check);
    run(&candidate, "idle reads safe", &[("hardware", false)], &safe, check);
    run(&candidate, "idle reads stale address", &[("hardware", false)], &stale, check);
}

fn check_forms(
    op: Operation,
    paired: bool,
    shared: bool,
    masked: bool,
    cases: &[[u32; 4]],
    mut check: impl FnMut(&str, [u32; 4], &[u32]),
) {
    let native = shader(op, paired, shared, masked, false);
    let candidate = shader(op, paired, shared, masked, true);
    if paired {
        assert!(native.dxil == candidate.dxil, "paired {op:?}: CAS override changed the native control");
        run(&candidate, &format!("paired native control {op:?}"), &[("hardware", false)], cases, check);
    } else {
        assert!(native.dxil != candidate.dxil, "unpaired {op:?}: CAS override did not change the emitted shader");
        run(&native, &format!("unpaired native control {op:?}"), &[("hardware", false)], cases, &mut check);
        run(&candidate, &format!("unpaired CAS {op:?}"), &[("hardware", false), ("warp", true)], cases, check);
    }
}

fn cells(paired: bool, masked: bool) {
    let values: [u32; 9] = [0, 1, 3, 5, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff, 0x1234_5678, 0xdead_beef];
    let cases: Vec<_> = if masked {
        [0, 1, 31, 32, 33, 63, 64].into_iter().flat_map(|active| {
            [0, 0x8000_0000].map(|old| [old, 0xffff_ffff, active, 0xa5c3_2dfe])
        }).collect()
    } else {
        values.into_iter().flat_map(|old| {
            values.map(|data| [old, data, 0x1357_9bdf, 0xa5c3_2dfe])
        }).collect()
    };
    for op in OPERATIONS {
        check_forms(op, paired, false, masked, &cases, |backend, [old, data, left, right], words| {
            for (lane, got) in words.as_chunks::<4>().0.iter().enumerate() {
                let active = !masked || lane < left as usize;
                let want = [
                    if op.returns && active { old } else { right },
                    if active { old.wrapping_sub(data) } else { old },
                    left,
                    right,
                ];
                assert_eq!(*got, want, "{backend}, paired={paired}, {op:?}, lane={lane}, old={old:#x}, data={data:#x}");
            }
        });
    }
}

fn contended(paired: bool, masked: bool) {
    let counts: &[u32] = if masked { &[0, 1, 31, 32, 33, 47, 63] } else { &[0x1357_9bdf] };
    let mut cases = Vec::new();
    for &left in counts {
        for old in [0u32, 5, 0x8000_0001] {
            for data in [0, 1, 0xffff_ffff, 0x8000_0000] {
                cases.push([old, data, left, 0xa5c3_2dfe]);
            }
        }
    }
    for op in OPERATIONS {
        check_forms(op, paired, true, masked, &cases, |backend, [old, data, left, right], words| {
            let active = if masked { left as usize } else { LANES };
            let final_value = old.wrapping_sub(data.wrapping_mul(active as u32));
            for (lane, got) in words.as_chunks::<4>().0.iter().enumerate() {
                assert_eq!(&got[1..], &[final_value, left, right], "{backend}, paired={paired}, {op:?}, active={active}, lane={lane}");
                if !op.returns || lane >= active {
                    assert_eq!(got[0], right, "a non-returning or inactive LDS operation changed v6: lane={lane}, active={active}");
                }
            }
            if op.returns {
                let mut actual: Vec<_> = words.as_chunks::<4>().0.iter().take(active).map(|w| w[0]).collect();
                let mut expected: Vec<_> = (0..active as u32)
                    .map(|i| old.wrapping_sub(data.wrapping_mul(i))).collect();
                actual.sort_unstable();
                expected.sort_unstable();
                assert_eq!(actual, expected, "{backend}, paired={paired}, {op:?}, active={active}: each active atomic must return exactly one predecessor");
            }
        });
    }
}

#[test]
fn lds_sub_cas_wraps_returns_and_preserves_neighbors() {
    cells(false, false);
}

#[test]
fn lds_sub_paired_wraps_returns_and_preserves_neighbors() {
    cells(true, false);
}

#[test]
fn lds_sub_cas_contention_keeps_every_update_and_return() {
    contended(false, false);
}

#[test]
fn lds_sub_paired_contention_keeps_every_update_and_return() {
    contended(true, false);
}

#[test]
fn lds_sub_paired_exec_mask_keeps_inactive_values() {
    cells(true, true);
}

#[test]
fn lds_sub_paired_contention_with_partial_exec_keeps_each_return() {
    contended(true, true);
}
