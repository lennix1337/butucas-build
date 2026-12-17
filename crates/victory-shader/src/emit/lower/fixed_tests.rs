//! Tests that a lowering made from reused indices (`Fixed`) matches one made from fresh
//! indices, with a phi that goes missing between attempts. Uses bytes built here only.

use super::*;

fn same(a: Result<Lowered, Stop>, b: Result<Lowered, Stop>) {
    match (a, b) {
        (Ok(a), Ok(b)) => {
            assert_eq!(a.dxil, b.dxil);
            assert_eq!(a.cmp_samplers, b.cmp_samplers);
            assert_eq!(a.root_cbvs, b.root_cbvs);
            assert_eq!(a.root_srvs, b.root_srvs);
            assert_eq!(a.root_uavs, b.root_uavs);
            assert_eq!(a.table_cbvs, b.table_cbvs);
            assert_eq!(a.user_data, b.user_data);
            assert_eq!(a.samplers, b.samplers);
            assert_eq!(a.wave_size, b.wave_size);
        }
        (Err(Stop::Retry(a, aw)), Err(Stop::Retry(b, bw))) => assert_eq!((a, aw), (b, bw)),
        (Err(Stop::Fail(a)), Err(Stop::Fail(b))) => assert_eq!(a, b),
        _ => panic!("a reused input index changed the lowering's outcome"),
    }
}

#[test]
fn fixed_indices_match_fresh_attempts_with_a_changed_missing_phi() {
    // Two scalar control-flow paths join a register, then read it
    // for another branch. No captured program data is used.
    let words = [
        0xBE86_0381u32, // s_mov_b32 s6, 1
        0xBF06_8000, // s_cmp_eq_u32 s0, 0
        0xBF85_0001, // skip the overwrite
        0xBE86_0380, // s_mov_b32 s6, 0
        0xBF07_8006, // s_cmp_lg_u32 s6, 0
        0xBF85_0001, // skip the following move
        0xBE83_0380,
        0xBF81_0000,
    ];
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(crate::native::ComputeIo { rsrc2: 1 << 7, threads: [1, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = crate::ir::build(&native.code, false, 256).unwrap();
    let st = crate::structure::structure(&p).unwrap();
    let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = crate::io::raise(&p, &native).unwrap();
    let parts = Parts { native: &native, p: &p, st: &st, io: &io, res: &res,
        inputs: vec![], outputs: vec![], prims: vec![], mesh_stride: 0 };
    let fixed = Fixed::new(&p);
    let mut bad = HashMap::new();
    let phi = p.blocks.iter().flat_map(|b| &b.phis).find(|p| p.reg == Reg::S(6)).expect("join of s6").value;
    // Rebuild the original lookup tables with the original walks.
    for (b, block) in p.blocks.iter().enumerate() {
        for (i, phi) in block.phis.iter().enumerate() {
            assert_eq!(fixed.phi_at.get(&phi.value), Some(&(b, i)));
            assert_eq!(fixed.def_block.get(&phi.value), Some(&b));
        }
        for i in &block.insts {
            for (_, v) in &i.writes {
                assert_eq!(fixed.def_block.get(v), Some(&b));
            }
        }
    }
    assert_eq!(fixed.whole_blocks(&st), all_lane_blocks(&st).as_deref());
    for missing in [false, true, false] {
        if missing {
            bad.insert(phi, "test missing phi");
        } else {
            bad.clear();
        }
        let warm = Lower::new(&parts, &bad, &fixed);
        // Exercise the existing production lazy lookup methods even
        // if this simple program needs no descriptor lowering.
        let _ = warm.readers(phi);
        assert!(warm.descriptor_uses((0, 0)).is_empty());
        let fresh = Fixed::new(&p);
        same(warm.run(false), Lower::new(&parts, &bad, &fresh).run(false));
    }
    assert!(fixed.readers.get().is_some() && fixed.descriptor_uses.get().is_some());
}
