//! Opt-in execution qualification of an external, exactly selected original.
//! Run alone in a fresh test process with VICTORY_DECAL_QUALIFY_CONTAINER,
//! VICTORY_TITLE_DIR, VICTORY_DECAL_DEFRAG_PATCH=1, and legacy patch, replacement,
//! native passes, promoted CBVs, index tables and raw twins off. No title
//! bytes or identities are stored here. This is a synthetic-layout test, not
//! evidence that every title heap satisfies the modeled layout invariants.
#![allow(clippy::undocumented_unsafe_blocks)]
use super::*;
use crate::{Container, FourCC, NativeProgram, RootType, native::ResourceType};
use crate::emit::{self, HostShader, host::{Dispatch, Host, Root, View}};
use crate::gfx10::{self, Fields, Operand};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4}};

const H: u32 = 8; // two dwords at each end of a synthetic block
const LOW: u32 = 0x00ff_ffff;
const SIGN: u32 = 1 << 31;
const GUARD_WORDS: usize = 16;

#[derive(Clone, Copy)]
struct Layout { shift: u32, bias: u32 }

impl Layout {
    const SYNTHETIC: Self = Self { shift: 2, bias: (2 * H) >> 2 };

    fn checked(cbv: &[u32]) -> Result<Self, &'static str> {
        let Some(&[shift, bias, boundary]) = cbv.get(3..6).and_then(|v| <&[u32; 3]>::try_from(v).ok()) else {
            return Err("missing heap layout fields");
        };
        // The selected scan and allocation suffix use these fields, with
        // two dwords at each boundary and exactly two boundaries per split.
        // Keep the admitted unit sizes narrow; no lossy rounded overhead.
        if !matches!(shift, 2 | 4) || boundary != H || bias != (2 * H) >> shift {
            return Err("unproved CBV heap layout");
        }
        Ok(Self { shift, bias })
    }
}

#[derive(Clone, Copy)]
struct Block { size: u32, allocated: bool, generation: u32 }

impl Block {
    fn word(self) -> u32 {
        assert!((1..=LOW).contains(&self.size) && self.generation < 128);
        self.size | (self.generation << 24) | if self.allocated { SIGN } else { 0 }
    }
}

#[derive(Clone, Copy)]
struct Boundaries { header: u32, footer: u32 }

struct Case {
    label: &'static str,
    blocks: Vec<Block>,
    cap: u32,
}

struct Fixture {
    heap: Vec<u32>,
    status: Vec<u32>,
    reloc: Vec<u32>,
    cbv: [u32; 64],
    boundaries: Vec<Boundaries>,
    layout: Layout,
}

fn canaries(n: usize, salt: u32) -> Vec<u32> {
    (0..n).map(|i| salt ^ (i as u32).wrapping_mul(0x9e37_79b9)).collect()
}

fn put(words: &mut [u32], byte: u32, value: u32) {
    assert_eq!(byte % 4, 0);
    words[(byte / 4) as usize] = value;
}

// Marker data comes from the actual selected stream, not a checked-in copy.
// The independent reference computes layout/relocations; these two literal
// payloads are part of the external input ABI, not a prediction of execution.
fn markers(native: &NativeProgram, suffix: usize) -> [u32; 2] {
    let insts = gfx10::decode(&native.code).expect("decode selected original");
    let marker = |reg| {
        let found: Vec<u32> = insts.iter().filter_map(|i| {
            if i.offset < suffix || i.name() != Some("s_mov_b32") { return None; }
            match i.fields(true) {
                Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 1 }), src, .. } if code == reg => {
                    match src.as_slice() { [Operand::Literal(word)] => Some(*word), _ => None }
                }
                _ => None,
            }
        }).collect();
        assert_eq!(found.len(), 1, "selected suffix marker is ambiguous");
        found[0]
    };
    [marker(29), marker(28)] // header, footer
}

impl Fixture {
    fn new(case: &Case, marker: [u32; 2]) -> Self {
        Self::new_with_layout(case, marker, Layout::SYNTHETIC, GUARD_WORDS)
    }

    fn new_with_layout(case: &Case, marker: [u32; 2], layout: Layout, guard_words: usize) -> Self {
        assert!(case.cap <= 1024);
        let mut next = (guard_words * 4) as u32;
        let mut boundaries = Vec::new();
        for block in &case.blocks {
            let footer = next.checked_add(H).unwrap().checked_add(block.size.checked_mul(1 << layout.shift).unwrap()).unwrap();
            boundaries.push(Boundaries { header: next, footer });
            next = footer.checked_add(H).unwrap();
        }
        assert!(next < i32::MAX as u32);
        let mut heap = canaries((next / 4) as usize + guard_words, 0xa4a4_0000);
        for (block, b) in case.blocks.iter().zip(&boundaries) {
            for (at, m) in [(b.header, marker[0]), (b.footer, marker[1])] {
                put(&mut heap, at, block.word());
                put(&mut heap, at + 4, m);
            }
        }
        let mut cbv = [0u32; 64];
        cbv[3] = layout.shift;
        cbv[4] = layout.bias;
        cbv[5] = H;
        cbv[6] = boundaries.first().map_or(u32::MAX, |b| b.header);
        cbv[7] = boundaries.last().map_or(u32::MAX, |b| b.footer);
        cbv[8] = case.cap;
        // Reserve the full capped output plus complete guard elements.
        Self { heap, status: canaries(18, 0xb5b5_0000), reloc: canaries(2 * case.cap as usize + 32, 0xc6c6_0000), cbv, boundaries, layout }
    }

    /// Independent, restricted CPU heap allocator reference. Enumerates the
    /// two ordered boundary lists from the synthetic block layout (not ISA
    /// lane masks or a copy of the patch). Cases with several allocated blocks
    /// are deliberately no-fit; at most one source may have a destination.
    fn expected(&self, case: &Case, marker: [u32; 2]) -> Vec<Vec<u32>> {
        let mut heap = self.heap.clone();
        let mut status = self.status.clone();
        let mut reloc = self.reloc.clone();
        let cap = case.cap as usize;
        let free: Vec<_> = case.blocks.iter().enumerate().filter(|(_, b)| !b.allocated && b.size > 1).take(cap).collect();
        let allocated = case.blocks.iter().enumerate().rev().filter(|(_, b)| b.allocated).take(cap);
        let mut count = 0;
        for (source_index, source) in allocated {
            let from = self.boundaries[source_index];
            let required = source.size + self.layout.bias;
            let Some(&(dest_index, dest)) = free.iter().find(|&&(i, b)| self.boundaries[i].footer < from.header && b.size >= required) else { continue };
            assert_eq!(count, 0, "fixture would have contending sources");
            let to = self.boundaries[dest_index];
            let remaining = dest.size - required;
            let generation = (dest.generation + 1) & 127;
            let consume = remaining < 3;
            let size = if consume { dest.size } else { source.size };
            let end = to.header + H + (size << self.layout.shift);
            let target = Block { size, allocated: true, generation }.word();
            for (at, m) in [(to.header, marker[0]), (end, marker[1])] {
                put(&mut heap, at, target);
                put(&mut heap, at + 4, m);
            }
            if !consume {
                let tail = Block { size: remaining, allocated: false, generation }.word();
                let tail_start = end + H;
                assert_eq!(tail_start + H + (remaining << self.layout.shift), to.footer);
                // Suffix repairs the free header/footer words, not their
                // adjacent payload words. Compare those bytes as well.
                put(&mut heap, tail_start, tail);
                put(&mut heap, to.footer, tail);
            } else {
                assert_eq!(end, to.footer);
            }
            reloc[..2].copy_from_slice(&[from.header + H, to.header + H]);
            count += 1;
        }
        status[..3].copy_from_slice(&[count, 1, 1]);
        vec![heap, status, reloc]
    }

    /// Independent admissible outcomes for small sets of potentially moving
    /// sources. Free sizes only shrink, so a source with no initial fit can
    /// never acquire one. Each successful CAS linearizes one allocation; the
    /// failed CAS retries the same candidate, and a failed fit cannot later
    /// turn into a fit. Enumerate every source order as a conservative
    /// superset of legal GPU schedules (not an assumption of lane order).
    /// Output atomic increments need not follow CAS order; normalize only
    /// the written pair prefix, retaining every guard and unwritten word.
    fn admissible(&self, case: &Case, marker: [u32; 2]) -> Vec<Vec<Vec<u32>>> {
        #[derive(Clone)]
        struct Free { start: u32, end: u32, size: u32, generation: u32, consumed: bool }
        let cap = case.cap as usize;
        let free: Vec<_> = case.blocks.iter().zip(&self.boundaries)
            .filter(|(b, _)| !b.allocated && b.size > 1).take(cap)
            .map(|(b, at)| Free { start: at.header, end: at.footer, size: b.size, generation: b.generation, consumed: false }).collect();
        let mut sources: Vec<_> = case.blocks.iter().zip(&self.boundaries).rev()
            .filter(|(b, _)| b.allocated).take(cap)
            .filter(|(b, at)| free.iter().any(|f| f.end < at.header && f.size >= b.size + self.layout.bias))
            .map(|(b, at)| (b.size, at.header)).collect();
        assert!(sources.len() <= 4, "bound schedule enumeration to four possibly moving sources");
        fn permutations(xs: &mut [(u32, u32)], at: usize, visit: &mut impl FnMut(&[(u32, u32)])) {
            if at == xs.len() { visit(xs); return; }
            for i in at..xs.len() {
                xs.swap(at, i);
                permutations(xs, at + 1, visit);
                xs.swap(at, i);
            }
        }
        let mut outcomes = Vec::new();
        permutations(&mut sources, 0, &mut |order| {
            let mut free = free.clone();
            let mut heap = self.heap.clone();
            let mut status = self.status.clone();
            let mut reloc = self.reloc.clone();
            let mut pairs = Vec::new();
            for &(size, source) in order {
                let required = size + self.layout.bias;
                let Some(f) = free.iter_mut().find(|f| !f.consumed && f.end < source && f.size >= required) else { continue; };
                let remaining = f.size - required;
                f.generation = (f.generation + 1) & 127;
                let consume = remaining < 3;
                let placed_size = if consume { f.size } else { size };
                let end = f.start + H + (placed_size << self.layout.shift);
                let word = Block { size: placed_size, allocated: true, generation: f.generation }.word();
                for (at, m) in [(f.start, marker[0]), (end, marker[1])] {
                    put(&mut heap, at, word);
                    put(&mut heap, at + 4, m);
                }
                pairs.push([source + H, f.start + H]);
                if consume {
                    assert_eq!(end, f.end);
                    f.consumed = true;
                } else {
                    f.start = end + H;
                    f.size = remaining;
                    assert_eq!(f.start + H + (f.size << self.layout.shift), f.end);
                }
            }
            // Only the final remainder gets boundary-word repair by the
            // suffix. Intermediate LDS reservations are not heap stores.
            for f in &free {
                if !f.consumed {
                    let word = Block { size: f.size, allocated: false, generation: f.generation }.word();
                    put(&mut heap, f.start, word);
                    put(&mut heap, f.end, word);
                }
            }
            pairs.sort_unstable();
            for (i, pair) in pairs.iter().enumerate() { reloc[2*i..2*i+2].copy_from_slice(pair); }
            status[..3].copy_from_slice(&[pairs.len() as u32, 1, 1]);
            let outcome = vec![heap, status, reloc];
            if !outcomes.contains(&outcome) { outcomes.push(outcome); }
        });
        assert!(!outcomes.is_empty());
        outcomes
    }
}

fn block(size: u32, allocated: bool) -> Block { Block { size, allocated, generation: 127 } }

fn cases() -> Vec<Case> {
    let mut out = vec![
        Case { label: "empty-sentinel", blocks: vec![], cap: 4 },
        Case { label: "cap-zero", blocks: vec![block(16, false), block(4, true)], cap: 0 },
        Case { label: "no-fit", blocks: vec![block(7, false), block(4, true)], cap: 4 },
        Case { label: "wrong-direction", blocks: vec![block(4, true), block(16, false)], cap: 4 },
        Case { label: "consume", blocks: vec![block(8, false), block(4, true)], cap: 4 },
        Case { label: "consume-small-remainder", blocks: vec![block(10, false), block(4, true)], cap: 4 },
        Case { label: "split-at-threshold", blocks: vec![block(11, false), block(4, true)], cap: 4 },
        Case { label: "split", blocks: vec![block(16, false), block(4, true)], cap: 4 },
        Case { label: "first-free-no-fit-cap-one", blocks: vec![block(2, false), block(16, false), block(4, true)], cap: 1 },
    ];
    for n in [63, 64, 65, 127, 128, 129] {
        for allocated in [false, true] {
            out.push(Case { label: "wave-boundary-no-match", blocks: vec![block(4, allocated); n], cap: 1024 });
        }
        let mut blocks = vec![block(2, false); n];
        blocks.extend([block(16, false), block(4, true)]);
        out.push(Case { label: "wave-boundary-late-match", blocks, cap: 1024 });
    }
    out
}

fn contention_cases() -> Vec<Case> {
    let mut out = vec![
        Case { label: "two-race-one-fit", blocks: vec![block(8, false), block(4, true), block(4, true)], cap: 4 },
        Case { label: "two-race-split-then-consume", blocks: vec![block(16, false), block(4, true), block(4, true)], cap: 4 },
        Case { label: "two-race-two-splits", blocks: vec![block(24, false), block(4, true), block(4, true)], cap: 4 },
        Case { label: "two-distinct-size-winners", blocks: vec![block(12, false), block(4, true), block(6, true)], cap: 4 },
        Case { label: "two-holes-three-sources", blocks: vec![block(12, false), block(8, false), block(4, true), block(6, true), block(4, true)], cap: 8 },
        Case { label: "direction-and-cap", blocks: vec![block(4, true), block(16, false), block(4, true), block(8, false), block(4, true)], cap: 2 },
    ];
    // A fitting hole exactly at the last admitted or first truncated slot.
    for (cap, fillers) in [(1023, 1022), (1023, 1023), (1024, 1023), (1024, 1024)] {
        let mut blocks = vec![block(2, false); fillers];
        blocks.extend([block(16, false), block(4, true), block(4, true)]);
        out.push(Case { label: "forward-cap-edge", blocks, cap });
    }
    // The only fitting source is at the last admitted or first truncated
    // reverse rank. Other sources are too large, so enumeration stays bounded.
    for fillers in [1023, 1024] {
        let mut blocks = vec![block(8, false), block(4, true)];
        blocks.extend(std::iter::repeat_n(block(32, true), fillers));
        out.push(Case { label: "backward-cap-edge", blocks, cap: 1024 });
    }
    out
}

fn compile_original(c: &Container, native: &NativeProgram) -> HostShader {
    let p = crate::spill::build(native).expect("build original IR");
    let st = crate::structure::structure(&p).expect("structure original");
    let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track original resources");
    let io = crate::io::raise(&p, native).expect("original I/O");
    emit::emit_with_retries(c, native, &p, &st, &io, &res).expect("emit original NVIDIA translation")
}

fn run(host: &Host, shader: &HostShader, input: &Fixture) -> Vec<Vec<u32>> {
    run_views(host, shader, &input.heap, &input.status, &input.reloc, &input.cbv, 8)
}

// Runtime VDECAP03 gathers only actual raw UAV descriptors; reproduce those
// views rather than the synthetic fixture's structured relocation view.
fn run_views(host: &Host, shader: &HostShader, heap: &[u32], status: &[u32], reloc: &[u32], cbv: &[u32], reloc_stride: u32) -> Vec<Vec<u32>> {
    assert!(shader.root_cbvs.is_empty() && shader.root_uavs.is_empty() && shader.table_cbvs.is_empty());
    assert!(shader.samplers.is_empty());
    let mut ud = vec![0; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        assert_eq!((u.root, u.slot), (RootType::Table, 1), "unexpected user data {u:?}");
        ud[u.index as usize] = 0; // title table starts at heap index zero
    }
    let mut roots = vec![(0, Root::Constants(ud))];
    let mut srvs = shader.root_srvs.clone();
    srvs.sort_unstable();
    srvs.dedup();
    for (n, slot) in srvs.into_iter().enumerate() {
        assert!(matches!(slot, emit::SLOT_STRIDES | emit::SLOT_TABLE_STRIDES), "unexpected root SRV");
        roots.push((1 + n as u32, Root::View { srv: true, data: vec![1, 12, 8, 0] }));
    }
    let views = [
        View::InitializedBufferUav { data: heap, stride: 1 },
        // Status is a byte-offset store despite the console's logical stride12.
        View::InitializedBufferUav { data: status, stride: 1 },
        View::InitializedBufferUav { data: reloc, stride: reloc_stride },
        View::Cbv(cbv),
    ];
    let (root, pso) = host.compute_pipeline(shader).expect("selected compute pipeline");
    host.dispatch(&root, &pso, &Dispatch { roots, views: &views, samplers: &[], groups: [1, 1, 1] })
        .expect("selected dispatch and full readback")
}

// Compare every word, but don't print the private input's literal payloads or
// dump entire resources into a test failure.
fn same_bytes(got: &[Vec<u32>], expected: &[Vec<u32>], label: &str) {
    assert_eq!(got.len(), expected.len(), "{label}: UAV count");
    for (resource, (a, b)) in got.iter().zip(expected).enumerate() {
        assert_eq!(a.len(), b.len(), "{label}: UAV {resource} length");
        if let Some(word) = a.iter().zip(b).position(|(x, y)| x != y) {
            panic!("{label}: UAV {resource} mismatch at byte {}", word * 4);
        }
    }
}

fn normalize_pairs(mut got: Vec<Vec<u32>>, cap: u32, label: &str) -> Vec<Vec<u32>> {
    assert_eq!(got.len(), 3, "{label}: resource count");
    assert!(got[1].len() >= 3, "{label}: short status");
    assert!(got[1][0] <= cap, "{label}: count exceeds cap");
    let n = got[1][0] as usize;
    assert!(2*n <= got[2].len(), "{label}: short relocation buffer");
    let mut pairs: Vec<[u32; 2]> = got[2][..2*n].as_chunks::<2>().0.to_vec();
    pairs.sort_unstable();
    assert!(pairs.windows(2).all(|p| p[0][0] != p[1][0]), "{label}: duplicate relocation source");
    for (i, p) in pairs.iter().enumerate() { got[2][2*i..2*i+2].copy_from_slice(p); }
    got
}

#[test]
fn admissible_contention_oracle_is_bounded_and_order_independent() {
    let marker = [0x1234, 0x5678]; // synthetic markers, no external fixture
    for case in cases() {
        let input = Fixture::new(&case, marker);
        assert_eq!(input.admissible(&case, marker), vec![input.expected(&case, marker)], "{}", case.label);
    }
    let cases = contention_cases();
    for case in &cases {
        let input = Fixture::new(case, marker);
        let outcomes = input.admissible(case, marker);
        assert!((1..=24).contains(&outcomes.len()));
        for outcome in outcomes {
            assert_eq!(&outcome[1][1..3], &[1, 1]);
            let n = outcome[1][0] as usize;
            assert_eq!(&outcome[2][2*n..], &input.reloc[2*n..]);
            let mut reordered = outcome.clone();
            if n > 1 { reordered[2][..2*n].rotate_left(2); }
            assert_eq!(normalize_pairs(reordered, case.cap, case.label), outcome);
        }
    }
    let first = &cases[0];
    let outcomes = Fixture::new(first, marker).admissible(first, marker);
    assert_eq!(outcomes.len(), 2, "either source can win the single hole");
    assert!(outcomes.iter().all(|o| o[1][0] == 1));
    let second = &cases[1];
    let outcomes = Fixture::new(second, marker).admissible(second, marker);
    assert_eq!(outcomes.len(), 2, "both sources fit, either may occupy either position");
    assert!(outcomes.iter().all(|o| o[1][0] == 2));
}

#[test]
#[ignore = "external selected container; isolated NVIDIA GPU execution"]
fn selected_decal_full_heap_differential() {
    let path = std::path::PathBuf::from(std::env::var_os("VICTORY_DECAL_QUALIFY_CONTAINER").expect("external selected container"));
    victory_core::ensure_outside_repo(&path).expect("private input only");
    assert!(decal_on() && !on() && !tile_alloc_on() && restore_enabled());
    assert!(!emit::root_cbv() && !emit::constants_raw() && emit::raw_views() == 0 && emit::index_tables() == 0);
    assert!(!emit::store_marks(), "baseline fixture has no store-mark buffers");
    let bytes = std::fs::read(path).expect("read selected container");
    let c = Container::parse(&bytes).expect("parse selected container");
    let raw = crate::native::native_programs_raw(c.part(FourCC::DXIL).unwrap().data).unwrap();
    let rule = restore_rule(&raw, restore_rules().unwrap()).expect("exact unique selected rule");
    let n = &raw[0];
    let bindings: Vec<_> = n.used.iter().map(|u| (u.kind, u.root, u.slot, u.user_data, u.table_offset_dwords, u.stride)).collect();
    assert_eq!(bindings, vec![
        (ResourceType::Uav, RootType::Table, 1, 5, 0, 1),
        (ResourceType::Uav, RootType::Table, 1, 5, 8, 12),
        (ResourceType::Uav, RootType::Table, 1, 5, 16, 8),
        (ResourceType::Cbv, RootType::Table, 1, 5, 24, 0),
    ], "external fixture has a different resource ABI");
    let marker = markers(n, rule.to);
    let host = Host::new(false).expect("hardware SM6.6 device required");
    // The fixture is deliberately NVIDIA-specific. The original translation
    // uses emulated Wave64 on this device, not native console execution.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_eq!(adapter.GetDesc1().unwrap().VendorId, 0x10de);
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut options).cast(), size_of_val(&options) as u32).unwrap();
        assert_eq!((options.WaveLaneCountMin, options.WaveLaneCountMax), (32, 32));
    }
    let was = emit::host_nvidia();
    emit::set_host_nvidia(true);
    struct Restore(bool);
    impl Drop for Restore { fn drop(&mut self) { emit::set_host_nvidia(self.0); } }
    let _restore = Restore(was);
    let hash = blake3::hash(&bytes).to_hex();
    let (original, patched) = emit::with_test_host_wave(32, || emit::with_shader(&hash[..16], || {
        assert!(decal_selected(&bytes));
        let programs = crate::native::container_programs(&bytes, &c).unwrap();
        assert!(programs[0].code != n.code, "selected decode did not apply the patch");
        (compile_original(&c, n), emit::translate(&bytes).expect("emit selected patched program"))
    }));
    assert!(original.dxil != patched.dxil, "selected original and patch emitted identical code");
    for (i, case) in cases().iter().enumerate() {
        let input = Fixture::new(case, marker);
        let expected = input.expected(case, marker);
        let fixed = run(&host, &patched, &input);
        same_bytes(&fixed, &expected, &format!("case {i} {}: patched vs restricted CPU reference", case.label));
        let stock = run(&host, &original, &input);
        same_bytes(&stock, &expected, &format!("case {i} {}: original NVIDIA translation vs CPU reference, not independent native golden", case.label));
        same_bytes(&fixed, &stock, &format!("case {i} {}: differential", case.label));
    }
    for (i, case) in contention_cases().iter().enumerate() {
        let input = Fixture::new(case, marker);
        let outcomes = input.admissible(case, marker);
        for (form, shader) in [("patched", &patched), ("original NVIDIA (not native golden)", &original)] {
            let label = format!("contention {i} {}: {form}", case.label);
            // Exercise more than one scheduling opportunity. Both forms must
            // independently belong to the CPU oracle, not agree on a winner.
            for _ in 0..3 {
                let got = normalize_pairs(run(&host, shader, &input), case.cap, &label);
                assert!(outcomes.contains(&got), "{label}: no admissible full-resource outcome");
            }
        }
    }
}

// Exact writer format in victory-gpu draw/decal_capture.rs. No title bytes
// are embedded in this test or printed on failure. Treat metadata as an
// untrusted diagnostic, not a proof of the title's allocator contract.
const CAPTURE_HEADER: usize = 236;
const CAPTURE_LIMIT: usize = 16 << 20;
const MAX_REPLAY_BLOCKS: usize = 8192;
const MAX_ORACLE_BYTES: usize = 64 << 20;

struct Captured {
    heap: Vec<u32>,
    status: Vec<u32>,
    reloc: Vec<u32>,
    cbv: Vec<u32>,
}

fn parse_capture(bytes: &[u8], digest: &[u8; 32]) -> Result<Captured, &'static str> {
    if bytes.len() < CAPTURE_HEADER || bytes.len() > CAPTURE_HEADER + CAPTURE_LIMIT {
        return Err("capture size outside budget");
    }
    if &bytes[..8] != b"VDECAP03" || &bytes[8..40] != digest {
        return Err("capture version or exact original identity differs");
    }
    let q = |at: usize| u64::from_le_bytes(bytes[at..at+8].try_into().unwrap());
    let w = |at: usize| u32::from_le_bytes(bytes[at..at+4].try_into().unwrap());
    // serial, ordinal, actual submission, private domain, exact fence value,
    // dynamic table base, and original CBV address. Never dereference these.
    if q(40) == 0 || q(48) == 0 || q(56) == 0 || q(56) == u64::MAX || q(64) == 0 || q(72) != 1
        || q(80) > u64::from(u32::MAX / 32) || q(88) == 0 {
        return Err("invalid recording or private completion metadata");
    }
    if [w(96), w(100), w(104)] != [1,1,1] { return Err("unsupported dispatch dimensions"); }
    let sizes = [w(108), w(112), w(116), w(120)];
    if sizes.iter().any(|&n| n == 0 || n % 4 != 0) || sizes[1] < 12 || sizes[2] < 8
        || sizes[2] % 8 != 0 || !(36..=65536).contains(&sizes[3]) {
        return Err("invalid complete view lengths");
    }
    let payload = sizes.iter().try_fold(0usize, |n,&s| n.checked_add(s as usize)).ok_or("view length overflow")?;
    if payload > CAPTURE_LIMIT - 32 || CAPTURE_HEADER.checked_add(payload) != Some(bytes.len()) {
        return Err("capture payload is incomplete or has trailing bytes");
    }
    // Three UAV metadata entries: guest address, shadow id, offset, host
    // resource identity. Reject overlapping guest ranges or backing aliases.
    let mut ranges = [(0u64,0u64); 4];
    let mut identities = [0u64; 3];
    for i in 0..3 {
        let at = 124 + 32*i;
        let start=q(at);
        let end=start.checked_add(u64::from(sizes[i])).ok_or("UAV address overflow")?;
        let offset=q(at+16);
        let id=q(at+24);
        if start == 0 || q(at+8) == 0 || id == 0 || offset % 16 != 0
            || offset.checked_add(u64::from(sizes[i])).is_none() || identities[..i].contains(&id) {
            return Err("invalid or aliased raw UAV backing");
        }
        identities[i]=id;
        ranges[i]=(start,end);
    }
    ranges[3]=(q(88),q(88).checked_add(u64::from(sizes[3])).ok_or("CBV address overflow")?);
    for i in 0..4 {
        if ranges[..i].iter().any(|&(a,b)| ranges[i].0 < b && a < ranges[i].1) { return Err("overlapping captured views"); }
    }
    let (root,va)=(q(220),q(228));
    if (root==0)!=(va==0) || (root!=0 && (va%16!=0 || identities.contains(&root))) {
        return Err("invalid promoted root CBV metadata");
    }
    let mut at=CAPTURE_HEADER;
    let mut take=|n:u32| {
        let end=at+n as usize;
        let out=bytes[at..end].as_chunks::<4>().0.iter().map(|b|u32::from_le_bytes(*b)).collect::<Vec<_>>();
        at=end;
        out
    };
    Ok(Captured { heap:take(sizes[0]),status:take(sizes[1]),reloc:take(sizes[2]),cbv:take(sizes[3]) })
}

impl Captured {
    // Prove the whole contiguous two-boundary layout independently of either
    // translated shader. Unknown allocator formats, unusual generation words,
    // invalid boundaries, and too much work all refuse before GPU.
    fn checked_layout(&self, marker: [u32;2]) -> Result<(Case, Vec<Boundaries>, usize), &'static str> {
        if self.cbv.len()<9 { return Err("missing heap bounds"); }
        let layout=Layout::checked(&self.cbv)?;
        let (start,end,cap)=(self.cbv[6],self.cbv[7],self.cbv[8]);
        if cap>1024 || (cap as usize)*2>self.reloc.len() { return Err("candidate or relocation cap out of bounds"); }
        let mut case=Case { label:"captured checked layout", blocks:Vec::new(),cap };
        let mut boundaries=Vec::new();
        if start==u32::MAX && end==u32::MAX { return Ok((case,boundaries,0)); }
        let heap_bytes=u32::try_from(self.heap.len()*4).map_err(|_|"heap length overflow")?;
        // The original and scalar scan both test next header <= terminal
        // footer (unsigned) and previous footer >= initial header (signed)
        // before loading. At start zero the previous footer is -H; it is
        // rejected by the signed comparison. No extra guard bytes are read.
        // Bound the complete recurrence, including the terminal +/- H,
        // within signed 32-bit arithmetic and require the full last footer.
        if start%4!=0 || end%4!=0 || end<start
            || end.checked_add(H).is_none_or(|n|n>heap_bytes || n>i32::MAX as u32) { return Err("unproved heap boundary extent"); }
        let mut cursor=start;
        let mut matching_markers = true;
        loop {
            if case.blocks.len()>=MAX_REPLAY_BLOCKS { return Err("heap traversal work budget exceeded"); }
            let at=(cursor/4) as usize;
            let word=*self.heap.get(at).ok_or("header outside view")?;
            if word&LOW==0 || self.heap.get(at+1).is_none() { return Err("invalid block header"); }
            matching_markers &= self.heap.get(at+1)==Some(&marker[0]);
            let size=word&LOW;
            let footer=cursor.checked_add(H).and_then(|v|v.checked_add(size.checked_mul(1<<layout.shift)?)).ok_or("block end overflow")?;
            if footer>end || self.heap.get((footer/4) as usize)!=Some(&word)
                || self.heap.get((footer/4+1) as usize).is_none() { return Err("invalid reciprocal footer"); }
            matching_markers &= self.heap.get((footer/4+1) as usize)==Some(&marker[1]);
            case.blocks.push(Block { size,allocated:word&SIGN!=0,generation:(word>>24)&127 });
            boundaries.push(Boundaries {header:cursor,footer});
            if footer==end { break; }
            cursor=footer.checked_add(H).ok_or("cursor overflow")?;
            if cursor>=end { return Err("unreachable terminal footer"); }
        }
        // Same ordered candidate lists as the restricted independent oracle.
        // Count potentially moving sources, not the number of candidates.
        let free:Vec<_>=case.blocks.iter().zip(&boundaries).filter(|(b,_)|!b.allocated && b.size>1).take(cap as usize).collect();
        let moving=case.blocks.iter().zip(&boundaries).rev().filter(|(b,_)|b.allocated).take(cap as usize)
            .filter(|(b,at)|free.iter().any(|(f,pos)|pos.footer<at.header && f.size>=b.size+layout.bias)).count();
        // Both selected scans read only the first boundary dword. The
        // second dword is written when a relocation allocates its target,
        // not a scan discriminator. Admit arbitrary existing adjacent
        // words only for the strictly all-free case: no allocated source
        // can enter the relocation path. The oracle still compares every
        // adjacent byte and all UAVs. Other layouts retain the stricter
        // marker check until their captured relocation paths are proved.
        if !matching_markers && case.blocks.iter().any(|b| b.allocated) {
            return Err("unproved existing marker with allocated source");
        }
        if moving>4 { return Err("contention outside proved bounded oracle"); }
        let outcomes=(1..=moving).product::<usize>();
        let uav_bytes=(self.heap.len()+self.status.len()+self.reloc.len())*4;
        if outcomes.checked_mul(uav_bytes).is_none_or(|n|n>MAX_ORACLE_BYTES) { return Err("CPU outcome memory budget exceeded"); }
        Ok((case,boundaries,moving))
    }
}

fn private_read(var:&str, limit:usize) -> Vec<u8> {
    use std::io::Read;
    let path=std::path::PathBuf::from(std::env::var_os(var).expect("private input path required"));
    let path=std::fs::canonicalize(path).expect("resolve private input");
    victory_core::ensure_outside_repo(&path).expect("private input only");
    let file=std::fs::File::open(path).expect("open private input");
    let mut bytes=Vec::new();
    file.take((limit+1) as u64).read_to_end(&mut bytes).expect("read private input");
    assert!(bytes.len()<=limit,"private input exceeds budget");
    bytes
}

#[test]
fn private_capture_parser_and_layout_reject_incomplete_or_unproved_inputs() {
    let marker=[0x1234,0x5678];
    let case=Case {label:"synthetic capture",blocks:vec![block(16,false),block(4,true)],cap:4};
    let fixture=Fixture::new(&case,marker);
    let digest=[7u8;32];
    let mut bytes=Vec::new();
    bytes.extend_from_slice(b"VDECAP03");
    bytes.extend_from_slice(&digest);
    for n in [1u64,1,1,1,1,32,0x40000] { bytes.extend_from_slice(&n.to_le_bytes()); }
    let parts=[fixture.heap.as_slice(),fixture.status.as_slice(),fixture.reloc.as_slice(),fixture.cbv.as_slice()];
    for n in [1u32,1,1].into_iter().chain(parts.iter().map(|p|(p.len()*4) as u32)) { bytes.extend_from_slice(&n.to_le_bytes()); }
    for i in 1..=3u64 {
        for n in [i*0x10000,i,0,i] { bytes.extend_from_slice(&n.to_le_bytes()); }
    }
    bytes.extend_from_slice(&[0;16]);
    assert_eq!(bytes.len(),CAPTURE_HEADER);
    for part in parts { for n in part { bytes.extend_from_slice(&n.to_le_bytes()); } }
    let parsed=parse_capture(&bytes,&digest).expect("complete synthetic capture");
    assert_eq!(parsed.checked_layout(marker).unwrap().2,1);
    assert!(parse_capture(&bytes,&[0;32]).is_err());
    assert!(parse_capture(&bytes[..bytes.len()-1],&digest).is_err());
    for at in [0,48,72,96,108,140,148,220] {
        let mut bad=bytes.clone();
        bad[at]^=1;
        assert!(parse_capture(&bad,&digest).is_err(),"malformed metadata at {at}");
    }
    let mut bad=parse_capture(&bytes,&digest).unwrap();
    bad.cbv[8]=1025;
    assert!(bad.checked_layout(marker).is_err());
    let mut bad=parse_capture(&bytes,&digest).unwrap();
    bad.heap[(bad.cbv[7]/4) as usize]^=1;
    assert!(bad.checked_layout(marker).is_err());
}

#[test]
fn checked_boundary_layout_accepts_zero_start_and_exact_terminal_footer() {
    let marker = [0x1234, 0x5678];
    let layout = Layout { shift: 4, bias: 1 };
    for (blocks, moving) in [
        (vec![block(32, false)], 0),
        (vec![block(5, false), block(4, true)], 1), // consume
        (vec![block(8, false), block(4, true)], 1), // exact split threshold
        (vec![block(32, false), block(4, true), block(4, true)], 2),
    ] {
        let case = Case { label: "generated edge layout", blocks, cap: 4 };
        let fixture = Fixture::new_with_layout(&case, marker, layout, 0);
        assert_eq!(fixture.cbv[6], 0);
        assert_eq!(fixture.cbv[7] as usize + H as usize, fixture.heap.len() * 4);
        let input = Captured { heap: fixture.heap.clone(), status: fixture.status.clone(), reloc: fixture.reloc.clone(), cbv: fixture.cbv.to_vec() };
        let (checked, boundaries, count) = input.checked_layout(marker).unwrap();
        assert_eq!(count, moving);
        assert_eq!(boundaries.len(), case.blocks.len());
        // Adjacent metadata may be arbitrary on a wholly free heap. An
        // allocated source retains the prior conservative marker check.
        let mut different_marker = Captured { heap: input.heap.clone(), status: input.status.clone(), reloc: input.reloc.clone(), cbv: input.cbv.clone() };
        different_marker.heap[(boundaries[0].header / 4 + 1) as usize] ^= 1;
        assert_eq!(different_marker.checked_layout(marker).is_ok(), case.blocks.iter().all(|b| !b.allocated));
        let outcomes = fixture.admissible(&checked, marker);
        if moving <= 1 {
            assert_eq!(outcomes, vec![fixture.expected(&case, marker)]);
        } else {
            assert_eq!(outcomes.len(), 2);
            assert!(outcomes.iter().all(|o| o[1][0] == 2));
        }
        // A one-dword truncation loses the footer marker, even though the
        // footer's size word is still present. No speculative guard is used.
        let mut truncated = Captured { heap: input.heap.clone(), status: input.status.clone(), reloc: input.reloc.clone(), cbv: input.cbv.clone() };
        truncated.heap.pop();
        assert!(truncated.checked_layout(marker).is_err());
        for (field, value) in [(3, 31), (4, 2), (5, 4), (6, 1), (7, u32::MAX), (8, 1025)] {
            let mut bad = Captured { heap: input.heap.clone(), status: input.status.clone(), reloc: input.reloc.clone(), cbv: input.cbv.clone() };
            bad.cbv[field] = value;
            assert!(bad.checked_layout(marker).is_err());
        }
    }
}

#[test]
#[ignore = "private VDECAP03 input; isolated NVIDIA GPU replay with bounded child"]
fn selected_decal_private_capture_replay() {
    // The existing host fixture's completion loop has no wall timeout. Run
    // in a separate test process so even a driver stall is bounded here.
    const CHILD:&str="VICTORY_DECAL_REPLAY_CHILD";
    if std::env::var_os(CHILD).as_deref()!=Some(std::ffi::OsStr::new("1")) {
        let module=module_path!().split_once("::").expect("test module path").1;
        let test=format!("{module}::selected_decal_private_capture_replay");
        let mut child=std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", &test, "--ignored", "--nocapture"]).env(CHILD,"1").spawn().expect("start isolated replay");
        let deadline=std::time::Instant::now()+std::time::Duration::from_secs(90);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => { assert!(status.success(),"private replay child failed"); return; }
                Ok(None) if std::time::Instant::now()<deadline => std::thread::sleep(std::time::Duration::from_millis(50)),
                _ => { let _=child.kill(); let _=child.wait(); panic!("private replay child timed out or could not be monitored"); }
            }
        }
    }
    assert!(decal_on() && !on() && !tile_alloc_on() && restore_enabled());
    assert!(!emit::root_cbv() && !emit::constants_raw() && emit::raw_views()==0 && emit::index_tables()==0 && !emit::store_marks());
    let bytes=private_read("VICTORY_DECAL_QUALIFY_CONTAINER",1<<20);
    let input=parse_capture(&private_read("VICTORY_DECAL_CAPTURE_FILE",CAPTURE_HEADER+CAPTURE_LIMIT),blake3::hash(&bytes).as_bytes()).expect("invalid private capture");
    let c=Container::parse(&bytes).expect("parse selected original");
    let raw=crate::native::native_programs_raw(c.part(FourCC::DXIL).expect("DXIL part").data).expect("decode selected original");
    let rule=restore_rule(&raw,restore_rules().expect("selected rules")).expect("exact unique selected rule");
    let n=&raw[0];
    let bindings:Vec<_>=n.used.iter().map(|u|(u.kind,u.root,u.slot,u.user_data,u.table_offset_dwords,u.stride)).collect();
    assert!(bindings==[(ResourceType::Uav,RootType::Table,1,5,0,1),(ResourceType::Uav,RootType::Table,1,5,8,12),(ResourceType::Uav,RootType::Table,1,5,16,8),(ResourceType::Cbv,RootType::Table,1,5,24,0)],"unsupported captured resource ABI");
    let marker=markers(n,rule.to);
    let (case,boundaries,moving)=input.checked_layout(marker).expect("private heap layout not proved; replay refused");
    // The CPU reference consumes the exact captured UAV bytes, including
    // every preexisting payload/guard/unused relocation word. Its CBV is
    // irrelevant to the reference after the layout check; GPU sees full CBV.
    let layout=Layout::checked(&input.cbv).expect("checked layout fields");
    let fixture=Fixture {heap:input.heap,status:input.status,reloc:input.reloc,cbv:[0;64],boundaries,layout};
    let outcomes=fixture.admissible(&case,marker);
    let host=Host::new(false).expect("hardware SM6.6 device required");
    unsafe {
        let factory:IDXGIFactory4=CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter:IDXGIAdapter1=factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
        assert_eq!(adapter.GetDesc1().unwrap().VendorId,0x10de);
        let mut options=D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1,(&raw mut options).cast(),size_of_val(&options) as u32).unwrap();
        assert_eq!((options.WaveLaneCountMin,options.WaveLaneCountMax),(32,32));
    }
    emit::set_host_nvidia(true); // isolated process, no other tests
    let hash=blake3::hash(&bytes).to_hex();
    let (original,patched)=emit::with_test_host_wave(32,||emit::with_shader(&hash[..16],||{
        // Admission includes the host wave width: test it only after the
        // actual adapter's vendor and wave limits have been established.
        assert!(restore_candidate(&bytes,&c),"not an exact original container");
        assert!(decal_selected(&bytes),"external original not admitted");
        let programs=crate::native::container_programs(&bytes,&c).expect("selected decode");
        assert!(programs[0].code!=n.code,"selected patch not applied");
        (compile_original(&c,n),emit::translate(&bytes).expect("emit selected patched program"))
    }));
    assert!(original.dxil!=patched.dxil,"identical translations");
    for _ in 0..if moving>1 {3} else {1} {
        let replay=|shader:&HostShader|run_views(&host,shader,&fixture.heap,&fixture.status,&fixture.reloc,&input.cbv,1);
        let stock=replay(&original);
        let fixed=replay(&patched);
        if moving<=1 {
            assert_eq!(outcomes.len(),1);
            same_bytes(&stock,&outcomes[0],"original NVIDIA translation vs checked CPU reference (not native golden)");
            same_bytes(&fixed,&outcomes[0],"patch vs checked CPU reference");
            same_bytes(&stock,&fixed,"full captured UAV differential");
        } else {
            // Only the proven written relocation-pair prefix is unordered.
            // Independently require the whole heap, status, pair identities,
            // untouched relocation tail and every guard to match an outcome.
            for (label,got) in [("original NVIDIA translation",stock),("patched",fixed)] {
                let got=normalize_pairs(got,case.cap,label);
                assert!(outcomes.contains(&got),"{label}: no admissible full captured UAV outcome");
            }
        }
    }
}
