//! Experimental page-granular readback. Keep the existing dispatch and
//! results-ring layouts, but give each 4 KiB of a compare piece its own
//! 128-bit digest. The relay can audit or consume the resulting mask.

use super::{early_signals, relay, relay_copy, torn, two_queues};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const PAGE: usize = 4096;
const PAGES: usize = crate::land::BLOCK / PAGE;
pub(crate) const HASH_BYTES: u64 = PAGES as u64 * 16;
const TAG: u32 = 0x56ac_0000;
const TAG_BITS: u32 = 0xfffe_0000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Whole,
    Audit,
    Sparse,
}

/// The hash-buffer layout cannot change while a copy is alive. Keep this
/// experiment on the direct relay, without a folded-hash consumer or an
/// independent compute/copy queue. Early signals and the old Had skip
/// disallow sparse fetches even if switched on after the pipeline was made.
pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let requested = match std::env::var("VICTORY_RELAY_SUBPAGE").as_deref() {
            Ok("whole") => Mode::Whole,
            Ok("audit") => Mode::Audit,
            Ok("1") => Mode::Sparse,
            _ => return Mode::Off,
        };
        #[cfg(feature = "ab")]
        if crate::ab::bit("VICTORY_ASYNC_COMPUTE").is_some() {
            return Mode::Off;
        }
        if !relay() || relay_copy() || torn::on() || two_queues::on() || crate::marks::check() {
            Mode::Off
        } else {
            requested
        }
    })
}

pub(crate) fn hash_bytes() -> u64 {
    if mode() == Mode::Off { 16 } else { HASH_BYTES }
}

fn cut_supported() -> bool {
    #[cfg(feature = "ab")]
    if crate::ab::bit("VICTORY_LAZY_LANDING_ALIASED").is_some()
        || crate::ab::bit("VICTORY_EARLY_SIGNAL").is_some()
    {
        return false;
    }
    static ALIASED: OnceLock<bool> = OnceLock::new();
    mode() == Mode::Sparse
        && !early_signals()
        && !crate::land::skip_on()
        && !*ALIASED.get_or_init(|| {
            std::env::var_os("VICTORY_LAZY_LANDING_ALIASED").is_some_and(|v| v != "0")
        })
        && !crate::lazy::aliased::any()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fetch {
    Whole,
    Audit,
    Cut,
}

/// A sparse run starts with whole fetches and a byte-for-byte check of
/// the proposed omissions. Keep sampling after admission. A mismatch can
/// be a later flight's bytes rather than a bad digest; either way we do
/// not have proof to omit that readback in this process.
#[derive(Default)]
struct AuditGate {
    eligible_batches: AtomicU64,
    checked_spans: AtomicU64,
    failed: std::sync::atomic::AtomicBool,
}

impl AuditGate {
    const fn new() -> Self {
        Self {
            eligible_batches: AtomicU64::new(0),
            checked_spans: AtomicU64::new(0),
            failed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn decide(&self) -> Fetch {
        if self.failed.load(Ordering::Acquire) {
            return Fetch::Whole;
        }
        let batch = self.eligible_batches.fetch_add(1, Ordering::Relaxed);
        if batch < 32
            || self.checked_spans.load(Ordering::Acquire) < 4096
            || batch.is_multiple_of(16)
        {
            Fetch::Audit
        } else {
            Fetch::Cut
        }
    }

    fn checked(&self, spans: u64, mismatched: u64) {
        if mismatched != 0 {
            self.failed.store(true, Ordering::Release);
        }
        self.checked_spans.fetch_add(spans, Ordering::Release);
    }
}

static GATE: AuditGate = AuditGate::new();

pub(super) fn fetch_policy(eligible: bool) -> Fetch {
    match mode() {
        Mode::Audit if eligible => Fetch::Audit,
        Mode::Sparse if eligible && cut_supported() => GATE.decide(),
        _ => Fetch::Whole,
    }
}

/// Bit zero is still the old changed flag. A missing or malformed result
/// cannot authorize dropping any of a piece. In particular, stale zero is
/// not accepted as an observed clean mask.
pub(super) fn decode(word: u32) -> Option<u16> {
    let bits = (word >> 1) as u16;
    ((word & TAG_BITS) == TAG && (word & 1 != 0) == (bits != 0)).then_some(bits)
}

/// Union all compares of a selected piece, including zeros from later
/// compares that advance the baseline. One incomplete declaration or
/// unavailable result makes the entire original fetch mandatory.
#[derive(Default)]
pub(super) struct Evidence {
    bits: u16,
    saw: bool,
    uncertain: bool,
}

impl Evidence {
    pub(super) fn note(&mut self, full: bool, word: Option<u32>) {
        self.saw = true;
        match word.filter(|_| full).and_then(decode) {
            Some(bits) => self.bits |= bits,
            None => self.uncertain = true,
        }
    }

    pub(super) fn mask(&self) -> Option<u16> {
        (self.saw && !self.uncertain && self.bits != 0).then_some(self.bits)
    }
}

/// Avoid a copy command per dirty page: adjacent pages already form one
/// run. Rather than add more than three commands or save less than
/// 16 KiB, keep the original full-block copy.
pub(super) fn runs(mask: u16) -> impl Iterator<Item = (usize, usize)> {
    let mut bits = u32::from(bounded(mask));
    std::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let start = bits.trailing_zeros();
        let end = start + (bits >> start).trailing_ones();
        bits &= u32::MAX << end;
        Some((start as usize * PAGE, end as usize * PAGE))
    })
}

pub(crate) fn bounded(mask: u16) -> u16 {
    let changes = u32::from(mask) ^ (u32::from(mask) << 1);
    if mask.count_ones() >= 13 || changes.count_ones() > 6 {
        u16::MAX
    } else {
        mask
    }
}

static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(super) fn budget(full: u64, planned: u64, cut: bool) {
    STATS[0].fetch_add(full, Ordering::Relaxed);
    STATS[1].fetch_add(planned, Ordering::Relaxed);
    if cut {
        STATS[2].fetch_add(full - planned, Ordering::Relaxed);
    }
}

pub(crate) fn checked(spans: u64, mismatched: u64) {
    STATS[3].fetch_add(spans, Ordering::Relaxed);
    STATS[4].fetch_add(mismatched, Ordering::Relaxed);
    GATE.checked(spans, mismatched);
}

pub(super) fn log(frames: f64) {
    if mode() == Mode::Off {
        return;
    }
    let [full, planned, avoided, clean, mismatched] =
        STATS.each_ref().map(|a| a.swap(0, Ordering::Relaxed));
    let mb = |bytes| bytes as f64 / (frames * 1048576.0);
    tracing::info!(
        "relay subpage per frame: {:.2} MiB full / {:.2} planned / {:.2} avoided; {:.1} spans audited, {:.1} differed from held; omission vetoed: {}",
        mb(full),
        mb(planned),
        mb(avoided),
        clean as f64 / frames,
        mismatched as f64 / frames,
        GATE.failed.load(Ordering::Acquire),
    );
}

/// Replace only the hashing body. The single, joined and marked pipelines
/// retain their exact root constants, dispatch sizes and mark consumption.
pub(super) fn source(original: &str, marked: bool) -> String {
    let (prefix, _) = original
        .split_once("    uint piece = first + id.x;")
        .expect("compare shader body");
    let mut prefix = prefix.replacen(
        "groupshared uint4 parts[64];",
        r#"groupshared uint4 parts[64];
groupshared uint page_changed[16];
uint4 digest_step(uint4 h, uint4 x) {
    h = (h ^ x) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
    return h.yzwx ^ (h >> 15u);
}"#,
        1,
    );
    if marked {
        // The existing mark load and clear have already run. Its zero
        // exit may have been in the part of the old body we replaced.
        // Return a *tagged* zero even when there is no mark.
        const OLD_ZERO: &str = "if (thread == 0u) differs.Store(out_at + id.x * 4u, 0u);";
        if prefix.contains(OLD_ZERO) {
            prefix = prefix.replacen(
                OLD_ZERO,
                "if (thread == 0u) differs.Store(out_at + id.x * 4u, 0x56ac0000u);",
                1,
            );
        } else {
            prefix.push_str(
                r#"
    if (was == 0u) {
        if (thread == 0u) differs.Store(out_at + id.x * 4u, 0x56ac0000u);
        return;
    }
"#,
            );
        }
    }
    prefix.push_str(PAGE_HASH);
    prefix
}

const PAGE_HASH: &str = r#"
    uint piece = first + id.x;
    uint page = thread >> 2u;
    uint lane = thread & 3u;
    uint abs_lo = piece * 65536u + page * 4096u;
    uint abs_hi = abs_lo + 4096u;
    uint lo = (abs_lo > skew ? abs_lo - skew : 0u) & ~15u;
    uint hi = (min(abs_hi > skew ? abs_hi - skew : 0u, size) + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + lane;
    uint at = lo + lane * 16u;
    [loop]
    for (; at + 192u < hi; at += 256u) {
        uint4 v0 = now.Load4(at);
        uint4 v1 = now.Load4(at + 64u);
        uint4 v2 = now.Load4(at + 128u);
        uint4 v3 = now.Load4(at + 192u);
        h = digest_step(h, v0);
        h = digest_step(h, v1);
        h = digest_step(h, v2);
        h = digest_step(h, v3);
    }
    [loop]
    for (; at < hi; at += 64u) {
        h = digest_step(h, now.Load4(at));
    }
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
    if (lane == 0u) {
        uint changed = 0u;
        if (lo < hi) {
            h = digest_step(h, parts[thread + 1u]);
            h = digest_step(h, parts[thread + 2u]);
            h = digest_step(h, parts[thread + 3u]);
            uint slot = (piece * 16u + page) * 16u;
            if (compare != 0u) {
                if (any(h != hashes.Load4(slot))) changed = 1u << page;
            }
            if (compare == 0u || compare == 2u) hashes.Store4(slot, h);
        }
        if (compare != 0u) page_changed[page] = changed;
    }
    if (compare == 0u) return;
    GroupMemoryBarrierWithGroupSync();
    if (thread == 0u) {
        uint mask = 0u;
        [unroll]
        for (uint p = 0u; p < 16u; p++) mask |= page_changed[p];
        differs.Store(out_at + id.x * 4u, 0x56ac0000u | (mask << 1u) | (mask != 0u ? 1u : 0u));
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(mask: u16) -> u32 {
        TAG | (u32::from(mask) << 1) | u32::from(mask != 0)
    }

    #[test]
    fn masks_cover_all_dirty_bytes_or_fall_back_to_whole() {
        for mask in 0..=u16::MAX {
            let word = encode(mask);
            assert_eq!(decode(word), Some(mask));
            assert_eq!(decode(word ^ 1), None);
            let ranges: Vec<_> = runs(mask).collect();
            assert!(ranges.len() <= 3);
            assert!(ranges.windows(2).all(|r| r[0].1 < r[1].0));
            assert!(
                ranges
                    .iter()
                    .all(|&(lo, hi)| lo < hi && hi <= crate::land::BLOCK)
            );
            for i in 0..PAGES {
                if mask >> i & 1 != 0 {
                    assert!(
                        ranges
                            .iter()
                            .any(|&(lo, hi)| lo <= i * PAGE && (i + 1) * PAGE <= hi)
                    );
                }
            }
        }
    }

    #[test]
    fn later_zero_does_not_erase_an_earlier_positive() {
        let mut e = Evidence::default();
        assert_eq!(e.mask(), None);
        e.note(true, Some(encode(0x8081)));
        e.note(true, Some(encode(0)));
        e.note(true, Some(encode(0x0002)));
        assert_eq!(e.mask(), Some(0x8083));
        e.note(false, Some(encode(0)));
        assert_eq!(e.mask(), None);

        for missing in [None, Some(0), Some(encode(8) ^ 1)] {
            let mut e = Evidence::default();
            e.note(true, missing);
            e.note(true, Some(encode(2)));
            assert_eq!(e.mask(), None);
        }
    }

    #[test]
    fn byte_audit_limits_admission_and_latches_a_mismatch() {
        let gate = AuditGate::default();
        for _ in 0..48 {
            assert!(gate.decide() == Fetch::Audit);
        }
        gate.checked(4096, 0);
        assert!(gate.decide() == Fetch::Audit); // periodic audit, batch 48
        assert!(gate.decide() == Fetch::Cut);
        gate.checked(4, 1);
        gate.checked(4096, 0);
        assert!(gate.decide() == Fetch::Whole);

        let gate = AuditGate::default();
        gate.checked(4096, 0);
        assert!(gate.decide() == Fetch::Audit); // enough bytes, not enough batches
    }

    #[test]
    fn variant_generation_keeps_the_dispatch_and_mark_preludes() {
        let single = source(super::super::CARD_COMPARE, false);
        let joined = source(super::super::CARD_COMPARE_RUNS, false);
        let marked = source(&super::super::card_join::compare_runs_marked(false), true);
        assert!(single.contains("RootConstants(num32BitConstants=6, b0)"));
        assert!(joined.contains("RootConstants(num32BitConstants=52, b0)"));
        assert!(marked.contains("UAV(u2)"));
        assert!(marked.contains("marks.Store((idx + here) * 4u, 0u)"));
        assert_eq!(marked.matches("if (was == 0u)").count(), 1);
        for shader in [single, joined, marked] {
            assert_eq!(shader.matches("void main(").count(), 1);
            assert!(shader.contains("[numthreads(64, 1, 1)]"));
            assert!(!shader.contains("uint folded"));
            assert!(shader.contains("0x56ac0000u | (mask << 1u)"));
        }
    }

    fn compile(shader: &str, label: &str) -> windows::Win32::Graphics::Direct3D::ID3DBlob {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;

        let (mut code, mut error) = (None, None);
        // SAFETY: source and names stay alive; local blob slots are written by FXC.
        let compiled = unsafe {
            D3DCompile(
                shader.as_ptr().cast(),
                shader.len(),
                windows::core::s!("subpage compare"),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut error),
            )
        };
        if let Err(err) = compiled {
            let detail = error.as_ref().map_or_else(String::new, |blob| {
                // SAFETY: the error blob owns these bytes until the string is copied.
                let bytes = unsafe {
                    std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())
                };
                String::from_utf8_lossy(bytes).into_owned()
            });
            panic!("{label}: {err} {detail}");
        }
        code.expect("compiled shader")
    }

    #[test]
    fn all_subpage_shaders_compile_with_the_existing_fxc_profile() {
        let marked = super::super::card_join::compare_runs_marked(false);
        for (label, original, has_marks) in [
            ("single", super::super::CARD_COMPARE, false),
            ("joined", super::super::CARD_COMPARE_RUNS, false),
            ("marked", marked.as_str(), true),
        ] {
            let _ = compile(&source(original, has_marks), label);
        }
    }

    #[test]
    fn software_subpage_compare_flags_changes_and_advances_the_digest_only_in_mode_two() {
        use std::ffi::c_void;
        use std::mem::ManuallyDrop;
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        let Ok(adapter) = super::super::warp_adapter() else {
            eprintln!("WARP is not available; FXC compilation is checked separately");
            return;
        };
        const BLOCK: usize = crate::land::BLOCK;
        const DIRTY: u16 = (1 << 1) | (1 << 6) | (1 << 15);
        let shader = compile(&source(super::super::CARD_COMPARE, false), "WARP");
        // SAFETY: private device and allocated buffers; all commands finish
        // before CPU reads results or resources go out of scope.
        unsafe {
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
            let device = device.unwrap();
            let bytes = std::slice::from_raw_parts(
                shader.GetBufferPointer().cast(),
                shader.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).unwrap();
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pso)
                .unwrap();
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let buffer = |size, heap, flags, state| {
                let heap = D3D12_HEAP_PROPERTIES {
                    Type: heap,
                    CreationNodeMask: 1,
                    VisibleNodeMask: 1,
                    ..Default::default()
                };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: size,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                };
                let mut b: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut b,
                    )
                    .unwrap();
                b.unwrap()
            };
            let upload = buffer(
                2 * BLOCK as u64,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let hashes = buffer(
                HASH_BYTES,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let results = buffer(
                16,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let read = buffer(
                16,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let mut raw: *mut c_void = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut raw)).unwrap();
            let data = std::slice::from_raw_parts_mut(raw.cast::<u8>(), 2 * BLOCK);
            data.fill(11);
            for page in [1, 6, 15] {
                data[BLOCK + page * PAGE + 11] ^= 5;
            }
            upload.Unmap(0, None);
            list.SetComputeRootSignature(&root);
            list.SetComputeRootUnorderedAccessView(2, hashes.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, results.GetGPUVirtualAddress());
            for (mode, input, output) in [
                (0, 0, 0),
                (1, BLOCK, 0),
                (2, BLOCK, 4),
                (1, BLOCK, 8),
                (1, 0, 12),
            ] {
                let constants = [0u32, 0, BLOCK as u32, 1, output, mode];
                list.SetComputeRootShaderResourceView(
                    1,
                    upload.GetGPUVirtualAddress() + input as u64,
                );
                list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            pResource: ManuallyDrop::new(None),
                        }),
                    },
                }]);
            }
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: ManuallyDrop::new(Some(results.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            }]);
            list.CopyBufferRegion(&read, 0, &results, 0, 16);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            let wait = queue
                .Signal(&fence, 1)
                .and_then(|()| fence.SetEventOnCompletion(1, event));
            let signalled = wait.is_ok() && WaitForSingleObject(event, 15_000) == WAIT_OBJECT_0;
            let _ = CloseHandle(event);
            assert!(signalled && fence.GetCompletedValue() == 1);
            read.Map(0, None, Some(&mut raw)).unwrap();
            let words: [u32; 4] = raw.cast::<[u32; 4]>().read();
            read.Unmap(0, None);
            assert_eq!(
                words.map(decode),
                [Some(DIRTY), Some(DIRTY), Some(0), Some(DIRTY)]
            );
        }
    }
}
