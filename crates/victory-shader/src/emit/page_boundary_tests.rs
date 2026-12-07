//! Independently mapped guest pages must not share a descriptor for a multi-dword access.
//! Only synthetic GFX10 instructions and synthetic host buffers are used.

use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, SLOT_FAULTS, SLOT_MEMORY, USER_MEMORY_BASE};
use crate::native::{ComputeIo, HwStage, NativeProgram, RootParam, RootType, StageIo};
use crate::{io, ir, resource, structure};

const PAGE_WORDS: usize = 1 << 14;
const OUTPUT_ADDRESS: u64 = 0x20000;
const S_ENDPGM: u32 = 0xBF81_0000;

const fn mov(dst: u32, source: u32) -> u32 {
    0x7E00_0200 | dst << 17 | source
}

fn global(opcode: u32, address: u32, data: u32, dst: u32, offset: u32) -> [u32; 2] {
    [
        0xDC00_8000 | opcode << 18 | offset,
        dst << 24 | 125 << 16 | data << 8 | address,
    ]
}

fn instructions(width: u8, read: bool, scalar: bool) -> Vec<u32> {
    assert!(!scalar || read);
    let mut words = vec![
        mov(0, 0), // Guest address from s[0:1] to v[0:1].
        mov(1, 1),
        mov(2, 2), // Output address from s[2:3] to v[2:3].
        mov(3, 3),
    ];
    if read {
        // Write known values via individual global stores. Those stores
        // resolve each guest page independently, unlike the vector load.
        for k in 0..u32::from(width) {
            words.extend([mov(4 + k, 255), 0xABCD_0100 + k]);
            words.extend(global(0x1C, 0, 4 + k, 0, 4 * k));
        }
        words.push(0xBF8C_0000); // s_waitcnt 0
        if scalar {
            assert!(matches!(width, 2 | 4 | 8 | 16));
            // s_load_dwordxN s[8..], s[0:1], null offset.
            words.extend([
                0xF400_0000 | u32::from(width).ilog2() << 18 | 8 << 6,
                125 << 25,
            ]);
            words.push(0xBF8C_0000);
            for k in 0..u32::from(width) {
                words.push(mov(12 + k, 8 + k));
            }
        } else {
            let vector_width = match width {
                2 => 1,
                3 => 3,
                4 => 2,
                _ => unreachable!(),
            };
            words.extend(global(0x0C + vector_width, 0, 0, 12, 0));
            words.push(0xBF8C_0000);
        }
        for k in 0..u32::from(width) {
            words.extend(global(0x1C, 2, 12 + k, 0, 4 * k));
        }
    } else {
        for k in 0..u32::from(width) {
            words.extend([mov(4 + k, 255), 0xABCD_0100 + k]);
        }
        let vector_width = match width {
            2 => 1,
            3 => 3,
            4 => 2,
            _ => unreachable!(),
        };
        words.extend(global(0x1C + vector_width, 0, 4, 0, 0));
    }
    words.push(S_ENDPGM);
    words
}

fn translate(words: &[u32], fast_memory: bool) -> HostShader {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            super::TEST_FAST_MEMORY.set(None);
        }
    }
    super::TEST_FAST_MEMORY.set(Some(fast_memory));
    let _restore = Restore;
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 4,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 4 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|word| word.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, false, native.vgprs).expect("IR");
    let st = structure::structure(&p).expect("structured");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("tracked");
    let io = io::raise(&p, &native).expect("IO");
    let container = crate::Container {
        digest: [0; 16],
        version: (1, 0),
        parts: Vec::new(),
    };
    super::emit(&container, &native, &p, &st, &io, &res).expect("translated")
}

fn check(
    host: &Host,
    width: u8,
    read: bool,
    boundary: u64,
    before: usize,
    fast_memory: bool,
    scalar: bool,
) {
    let shader = translate(&instructions(width, read, scalar), fast_memory);
    assert_eq!(shader.root_uavs, [SLOT_FAULTS]);
    assert!(shader.root_srvs.contains(&SLOT_MEMORY));
    let address = boundary - (before as u64) * 4;
    let first_page = boundary / 0x10000 - 1;
    let second_page = boundary / 0x10000;
    let output_page = OUTPUT_ADDRESS / 0x10000;
    let mut directory = vec![0; (second_page.max(output_page) as usize + 1) * 2];
    for (page, slot) in [(first_page, 1), (second_page, 2), (output_page, 3)] {
        directory[2 * page as usize] = slot;
    }
    let mut user = vec![0u32; shader.user_data_dwords() as usize];
    let args = [
        address as u32,
        (address >> 32) as u32,
        OUTPUT_ADDRESS as u32,
        0,
    ];
    for u in &shader.user_data {
        user[u.index as usize] = match u.root {
            RootType::Constants if u.slot == 0 => args[u.dword as usize],
            RootType::Other(USER_MEMORY_BASE) => 0,
            _ => panic!("unexpected user-data word: {u:?}"),
        };
    }
    let (root, pso) = host.compute_pipeline(&shader).expect("host compute PSO");
    let mut roots = vec![(0, Root::Constants(user))];
    let mut views: Vec<(u8, bool)> = shader
        .root_srvs
        .iter()
        .map(|&s| (s, true))
        .chain(shader.root_uavs.iter().map(|&s| (s, false)))
        .collect();
    views.sort_unstable();
    for (param, (slot, srv)) in views.into_iter().enumerate() {
        let root = match (slot, srv) {
            (SLOT_FAULTS, false) => Root::Uav(4096),
            (SLOT_MEMORY, true) => Root::View {
                srv: true,
                data: directory.clone(),
            },
            (super::SLOT_ARENA, true) => Root::View {
                srv: true,
                data: vec![0; 16],
            },
            _ => panic!("unexpected root view slot {slot}"),
        };
        roots.push((param as u32 + 1, root));
    }
    let result = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots,
                views: &[
                    View::RawUav(16),
                    View::RawUav(PAGE_WORDS as u32),
                    View::RawUav(PAGE_WORDS as u32),
                    View::RawUav(16),
                ],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .expect("shader dispatch");
    let expected = |k: usize| 0xABCD_0100 + k as u32;
    for k in 0..usize::from(width) {
        let index = PAGE_WORDS - before + k;
        let (page, word) = (index / PAGE_WORDS, index % PAGE_WORDS);
        assert_eq!(
            result[page + 1][word],
            expected(k),
            "guest page {page}, dword {k}, boundary {boundary:#x}"
        );
        if read {
            assert_eq!(
                result[3][k],
                expected(k),
                "loaded dword {k}, boundary {boundary:#x}"
            );
        }
    }
}

#[test]
fn dwords_cross_independent_guest_pages_and_the_32bit_address_wrap() {
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware, page-boundary test skipped");
        return;
    };
    for (boundary, before) in [(0x10000, 1), (0x1_0000_0000, 3)] {
        for width in [2, 3, 4] {
            check(&host, width, false, boundary, before, false, false);
            check(&host, width, true, boundary, before, false, false);
            check(&host, width, true, boundary, before, true, false);
        }
        for width in [2, 4, 8, 16] {
            check(&host, width, true, boundary, before, false, true);
        }
    }
}
