//! The analysis of lanes on made-up instructions.

use super::*;

/// The bytes of the instruction words.
fn code(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn block_of(p: &Program, name: &str) -> usize {
    p.blocks.iter().position(|b| b.insts.iter().any(|i| i.name() == name)).expect(name)
}

/// Under wave-wide branches lanes outside EXEC reach a walk's entry, so the entry runs
/// under a condition. A query writes its outputs in EXEC: a read of one after the walk, in
/// those lanes, is no read of what the register held before the walk.
#[test]
fn an_output_of_a_walk_under_exec_is_dead_before_it() {
    let p = crate::ir::build(
        &code(&[
            0x7DA8_0084, // v_cmpx_gt_u32 exec, 4, v0
            0x7E0A_0287, // walk: v_mov_b32 v5, 7
            0x7D84_0A80, //       v_cmp_eq_u32 vcc, 0, v5
            0xBF87_FFFD, //       s_cbranch_vccnz walk
            0x7E0C_0305, // v_mov_b32 v6, v5
            0xBF81_0000, // s_endpgm
        ]),
        false,
        8,
    )
    .expect("built");
    let st = crate::structure::structure(&p).expect("structured");
    let (e, x) = (block_of(&p, "v_cmp_eq_u32"), block_of(&p, "s_endpgm"));
    assert_ne!(e, x);
    let site = Site {
        entry: p.blocks[e].offset,
        exit: p.blocks[x].offset,
        test: 0,
        bottom: None,
        ray: [1; 7],
        view: View::Table(0),
        roots: &[],
        flags: Flags { fixed: 0, reg: None, commits_all: false },
        mask: Mask::Const(0xFF),
        tmin: Tmin::Const(0.0),
        cap: Cap::None,
        outputs: &[(5, Meaning::Hit)],
        loads: &[],
        body: None,
        group: 0,
    };
    let walk: Vec<bool> = (0..p.blocks.len()).map(|b| b == e).collect();
    let mut lanes = Lanes::new(&p, &st, None).expect("lanes");
    lanes.set_walks(std::slice::from_ref(&walk));
    let ends = [End { e, x, site: &site, body: None, vcc_kept: false }];
    let (live, _) = lane_live_in(&p, &mut lanes, &ends, &|_, _| false).expect("live");
    assert!(live[x].contains_key(&Reg::V(5)), "the read after the walk");
    assert!(!live[e].contains_key(&Reg::V(5)), "kept live before the walk: {:?}", live[e].get(&Reg::V(5)));
}

/// A read of other lanes' registers after a walk keeps a register of the walk's live only
/// where the value read is the walk's: not where the program wrote the register again
/// (first-lane and wave-sum code reads any lane, whatever wrote it).
#[test]
fn a_read_across_lanes_takes_the_value_made_for_it() {
    let live_at_x = |after: &[u32]| {
        let words = [
            &[
                0x7E00_0280, // v_mov_b32 v0, 0
                0x7E0A_0287, // walk: v_mov_b32 v5, 7
                0x7D84_0A80, //       v_cmp_eq_u32 vcc, 0, v5
                0xBF87_FFFD, //       s_cbranch_vccnz walk
            ][..],
            after,
            &[0x7E08_0505, 0xBF81_0000], // v_readfirstlane_b32 s4, v5; s_endpgm
        ]
        .concat();
        let p = crate::ir::build(&code(&words), false, 8).expect("built");
        let st = crate::structure::structure(&p).expect("structured");
        let (e, x) = (block_of(&p, "v_cmp_eq_u32"), block_of(&p, "v_readfirstlane_b32"));
        let site = Site {
            entry: p.blocks[e].offset,
            exit: p.blocks[x].offset,
            test: 0,
            bottom: None,
            ray: [1; 7],
            view: View::Table(0),
            roots: &[],
            flags: Flags { fixed: 0, reg: None, commits_all: false },
            mask: Mask::Const(0xFF),
            tmin: Tmin::Const(0.0),
            cap: Cap::None,
            outputs: &[],
            loads: &[],
            body: None,
            group: 0,
        };
        let walk: Vec<bool> = (0..p.blocks.len()).map(|b| b == e).collect();
        let mut lanes = Lanes::new(&p, &st, None).expect("lanes");
        lanes.set_walks(std::slice::from_ref(&walk));
        let ends = [End { e, x, site: &site, body: None, vcc_kept: false }];
        let (live, _) = lane_live_in(&p, &mut lanes, &ends, &|_, _| false).expect("live");
        live[x].contains_key(&Reg::V(5))
    };
    assert!(live_at_x(&[]), "the walk's value is read across lanes");
    assert!(!live_at_x(&[0x7E0A_0281]), "v_mov_b32 v5, 1: the walk's value is gone");
}
