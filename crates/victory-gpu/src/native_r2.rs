//! `VICTORY_NATIVE_R2` (off by default, read once): the part of the title's graphics heap that only its CPU writes
//! (the constant chunks, descriptor tables and allocator nodes, called R2 in the notes) kept where the card reads it.
//!
//! Where the bytes are, and who moves them. Today the title writes R2 in PC memory, the layer watches the pages, copies
//! what changed into the card's copy of the heap, compares that copy and reads constants out of it again for fills. The
//! design (docs/findings.md, "Phase 1, native memory") puts the title's R2 pointers in card memory the CPU maps
//! (a `GPU_UPLOAD` heap): one move per byte, the title's store, and nothing of ours reads R2 with the CPU, since a
//! scalar read of that memory costs 0.5 to 1.6 microseconds. The condition is therefore a count: every read of R2 by
//! code of ours, per frame, on a stats line.
//!
//! This module is the counter, and the place: the card's heap and where the title's block goes so that R2 to R4 lie on it
//! (stage B, below). The title facts it needs are in the title folder (`r2.area_global`, `r2.records_global`,
//! `r2.chunk_global`: image offsets; `r2.heap_bytes`: the bytes of R2, R3 and R4 together, which the title lays out
//! one after the other at the end of its graphics block); without them the range is unknown and nothing is counted or
//! placed.
//!
//! Stage B. The title reserves one block for its graphics heap (`XMemVirtualAlloc`, 32-bit, placeholder) and cuts it
//! into five regions in one order: R0, R1, R2, R3, R4. R2 to R4 are the last `r2.heap_bytes` of it, so the block's
//! size says where R2 starts. At launch (`prepare`) the layer makes one `GPU_UPLOAD` heap of that size (card memory the
//! CPU maps through the resizable BAR) with the address space closed around `CreateHeap` but one hole below 4 GiB,
//! where the driver maps it (measured: the mapping lands on the hole's start; `tests/native_mem_probe.rs`), and keeps a
//! free margin below the hole. When the title asks for the block, `block` says where: the margin's end, so that the
//! block's tail is the mapping. The title's own calls over that tail (splitting the reservation, committing, mapping
//! physical pages) are answered as done, since the memory is there (`owns_range`). Buffers and windows over it are
//! placed in the heap (`place_for`, shaped as the other title memory in place: no host copy, no write watch, no refresh,
//! no compare). Any step that fails leaves everything as without the switch, and says so once.
//!
//! Where the bytes are, and who moves them, in stage B: the title's CPU writes them once, into the card's memory (the
//! move it makes anyway); shaders read them where they are; a fill of constants or a copy whose source lies there is a
//! copy on the card (`HostList::card_fill`), not a read of ours. A CPU read of the heap by any code of ours is counted.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows_sys::Win32::System::Memory as mem;
use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

use crate::inplace::Placed;

const MIB: usize = 1 << 20;
const GIB: usize = 1 << 30;
/// The unit the system reserves and heaps are cut in.
const GRAIN: usize = 64 << 10;
/// Free address space kept below the hole for R0 and R1 (11.5 MB in the title), given back at `block`.
const MARGIN: usize = 64 * MIB;
/// Rooms left open above 4 GiB while the heap is made: smaller than the heap, so the driver cannot map it there, and
/// as large as that allows, since they are all the address space the process has meanwhile: the driver's own threads
/// (made with the device, before the heap) may allocate in it. Of our threads only the launching one exists then (it
/// runs `prepare` before the image is loaded and before any worker or the title's threads are started, and the log
/// writes in the calling thread), and it allocates nothing between the first reservation and the release but the
/// vector of reservations, sized beforehand.
const ROOM: usize = 128 * MIB;
/// The least a GPU upload heap can be to be mapped in its hole (probe, `tests/native_mem_probe.rs`).
const MIN_HEAP: usize = 32 * MIB;

/// The switch: 0 off, 1 the whole of R2 to R4 on the card (parked: the title's descriptor tables are in R2 and the layer
/// reads them), 2 the same with the front of R2 left as PC memory for the tables (`victory_core::r2gap`: the title's table
/// allocation takes a ring there, R2 is made that much longer and its chunk allocator never hands the front out), so that
/// nothing the CPU reads is on the card.
/// Read once, at launch (the heap is made then).
pub(crate) fn level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = match std::env::var("VICTORY_NATIVE_R2").as_deref() {
            // A frame recorder cannot save this memory: the buffer over it is reserved, so it has no heap properties
            // to be taken in with, and a replay then ran the title's culling on zeros (19/12). Recorded without it
            // the same frame replays to the same picture bytes.
            _ if std::env::var_os("VICTORY_RECORD").is_some() => 0,
            Ok("1") => 1,
            Ok("2") => 2,
            _ => 0,
        };
        // (Not `asked_for!`: that would make it live with `VICTORY_AB`, and the heap is made at launch.)
        crate::flight::read("VICTORY_NATIVE_R2", match level {
            2 => "gap",
            1 => "on",
            _ => "off",
        });
        level
    })
}

/// The mapped heap's bytes and the ordinary tail after it, for R2 to R4 of `all` bytes, a front `gap` of PC memory and (when
/// known) R2's `r2` bytes: R2 less the gap padded to the least a mapped heap can be, or all of the rest.
fn layout(all: usize, gap: usize, r2: Option<usize>) -> (usize, usize) {
    match r2 {
        Some(r2) => {
            let bytes = (r2 - gap).max(MIN_HEAP).min(all - gap);
            (bytes, all - gap - bytes)
        }
        None => (all - gap, 0),
    }
}

/// `VICTORY_NATIVE_R2_ARENA_MB=<n>` (level 2; off by default, read once): the card's mapped heap reaches `n` MB from R2's first byte,
/// instead of R2's chunk area padded to 32 MiB. The title's CPU reads the per-frame pools' records and the allocator's headers (the
/// stats line's pool spans and sampler blocks say where): `n` is the start of what it reads, and everything after stays on the
/// watch path. Not a measured gain until a run says so.
fn arena_end_mb() -> Option<usize> {
    static END: OnceLock<Option<usize>> = OnceLock::new();
    *END.get_or_init(|| {
        let mb = std::env::var("VICTORY_NATIVE_R2_ARENA_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n >= 40);
        if let Some(mb) = mb {
            tracing::info!(mb, "VICTORY_NATIVE_R2_ARENA_MB: the card's mapped heap reaches this far from R2's first byte");
        }
        mb
    })
}

/// `VICTORY_NATIVE_R2_LAYOUT=wide` (read once; off by default): see [`make`].
fn layout_wide() -> bool {
    static WIDE: OnceLock<bool> = OnceLock::new();
    *WIDE.get_or_init(|| std::env::var("VICTORY_NATIVE_R2_LAYOUT").is_ok_and(|v| v == "wide"))
}

/// Whether the switch is on.
pub(crate) fn enabled() -> bool {
    level() > 0
}

/// Level 2: the bytes at the front of R2 that stay PC memory, for the ring of tables (`VICTORY_NATIVE_R2_GAP_MB`, 8 by default: 64
/// chunks, a ring of 16 slabs for about four frames of tables at 1.6 MB a frame (a slab is read again three presents after it was left), read once). A whole number of the title's chunks (0x20000 in
/// the street save, checked when the title builds its records) and of grains.
fn gap_bytes() -> usize {
    if level() < 2 {
        return 0;
    }
    // Series X allocates ~2.6 MB/frame of descriptor tables (vs ~1.8 MB on Series S),
    // overflowing an 8 MiB ring into 16 ms slab waits and BAR reads (sx5-1203-1828).
    let default_mb = if crate::console::current() == crate::console::Console::SeriesX { 16 } else { 8 };
    let mb = std::env::var("VICTORY_NATIVE_R2_GAP_MB").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(default_mb);
    mb.clamp(1, 24) * MIB
}

static IMAGE: AtomicUsize = AtomicUsize::new(0);

/// Where the title's main image is mapped.
pub fn image(base: usize) {
    IMAGE.store(base, Relaxed);
}

/// The state of the title's chunk pool, for the stats line and the freeze's: every record's ticket (+0x18: -1 free, -2
/// taken, else the fence of the submission that last held the chunk, passed or not), of them those the layer keeps for the
/// ring, and the count the title budgets its recorders with (a few less than it). The taken ones that are not kept are in
/// lists not yet submitted. Read where the title keeps them, with no lock: the numbers are of about one moment. `None`
/// as [`area`] says, or if a record cannot be read. Any thread of ours; nothing on the title's threads.
pub(crate) fn pool_state() -> Option<String> {
    let a = area()?;
    let base = IMAGE.load(Relaxed);
    let configured = victory_core::title::number("r2.config.count_global")
        .and_then(|rva| title_bytes(base + rva as usize))
        .map(u32::from_le_bytes);
    let (mut free, mut taken, mut fenced) = (0usize, 0usize, 0usize);
    for i in 0..a.records {
        // Record `i` of the title's array, which `area` walked (88 bytes each).
        match u64::from_le_bytes(title_bytes(a.records_at + i * 88 + 0x18)?) {
            u64::MAX => free += 1,
            t if t == u64::MAX - 1 => taken += 1,
            _ => fenced += 1,
        }
    }
    let kept = victory_core::r2gap::counts().4 as usize;
    Some(format!(
        "title chunk pool: {} records, {kept} kept for the ring, {free} free, {fenced} with a fence (passed or not), {} in lists not submitted; the title budgets with {}; ring status {}",
        a.records,
        taken.saturating_sub(kept),
        configured.map_or_else(|| "an unknown count".into(), |n| n.to_string()),
        victory_core::r2gap::status(),
    ))
}

/// The chunk area of the title's constant allocator: R2.
pub(crate) struct Area {
    pub start: usize,
    pub end: usize,
    pub records: usize,
    pub chunk: usize,
    /// Where the first record lies.
    pub records_at: usize,
}

/// `N` bytes of title memory, `None` where it is not mapped.
fn title_bytes<const N: usize>(at: usize) -> Option<[u8; N]> {
    let mut raw = [0u8; N];
    crate::host::read_into(at as *const u8, &mut raw).then_some(raw)
}

/// Reads the title's chunk globals (places from the title facts). The count of records is the run of records whose
/// base lies in the area, as the title's allocator lays them out. `None` unless the loader saw the build the facts
/// describe, or before the title made its records. (`read_into` comes back here through [`read`] only one time in
/// 4096, so the nesting ends.)
pub(crate) fn area() -> Option<Area> {
    let base = IMAGE.load(Relaxed);
    if base == 0 || !victory_core::r2gap::build_confirmed() {
        return None;
    }
    let at = |key: &str| victory_core::title::number(key).map(|rva| base + rva as usize);
    let (area_at, records_at, chunk_at) = (at("r2.area_global")?, at("r2.records_global")?, at("r2.chunk_global")?);
    let area = usize::from_le_bytes(title_bytes(area_at)?);
    let records = usize::from_le_bytes(title_bytes(records_at)?);
    let size = u32::from_le_bytes(title_bytes(chunk_at)?) as usize;
    if area == 0 || records == 0 || size == 0 || size > (16 << 20) {
        return None;
    }
    let mut n = 0usize;
    let mut top = area;
    while n < 4096 {
        let Some(at) = records.checked_add(n * 88 + 0x10).and_then(title_bytes) else { break };
        let b = usize::from_le_bytes(at);
        if b < area || b >= area.saturating_add(256 << 20) || !(b - area).is_multiple_of(size) {
            break;
        }
        top = top.max(b + size);
        n += 1;
    }
    (n > 0).then_some(Area { start: area, end: top, records: n, chunk: size, records_at: records })
}

static LO: AtomicUsize = AtomicUsize::new(usize::MAX);
static HI: AtomicUsize = AtomicUsize::new(0);
static LOOKS: AtomicUsize = AtomicUsize::new(0);
static CHUNKS: AtomicUsize = AtomicUsize::new(0);
static CHUNK: AtomicUsize = AtomicUsize::new(0);
static READS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

/// The layer read `len` bytes of title memory at `src` with the CPU (a refresh into a host copy, a fill, a copy
/// step). Counted when they lie in R2, or, with the heap placed, anywhere in it (every read of it crosses the bus).
#[inline]
#[track_caller]
pub(crate) fn read(src: usize, len: usize) {
    if !enabled() {
        return;
    }
    let (mut lo, mut hi) = (LO.load(Relaxed), HI.load(Relaxed));
    if hi == 0
        && LOOKS.fetch_add(1, Relaxed).is_multiple_of(4096)
        && let Some(a) = area()
    {
        LO.store(a.start, Relaxed);
        HI.store(a.end, Relaxed);
        CHUNKS.store(a.records, Relaxed);
        CHUNK.store(a.chunk, Relaxed);
        (lo, hi) = (a.start, a.end);
    }
    if ACTIVE.load(Relaxed) {
        (lo, hi) = (BASE.load(Relaxed), BASE.load(Relaxed) + SIZE.load(Relaxed));
    }
    let in_second = ACTIVE.load(Relaxed) && segs()[1].1 > segs()[1].0 && src < segs()[1].1 && src + len > segs()[1].0;
    if (src < hi && src + len > lo) || in_second {
        READS.fetch_add(1, Relaxed);
        BYTES.fetch_add(len as u64, Relaxed);
        crate::tally!("native_r2.cpu_read_bytes", len);
        // Who asked, by the line of the call that reached `copy_mapped`, `read_into` or `read_there`.
        let at = std::panic::Location::caller();
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        let e = sites.entry((at.file(), at.line())).or_default();
        *e = (e.0 + 1, e.1 + len as u64);
    }
}

/// The CPU reads of the heap by call site since the last stats line: (file, line) to (calls, bytes).
static SITES: Mutex<std::collections::BTreeMap<(&'static str, u32), (u64, u64)>> = Mutex::new(std::collections::BTreeMap::new());

/// Reads `len` bytes at `src` into `dst` if they lie in the placed heap, with streaming loads (`movntdqa`), and says
/// so. A scalar read of that memory costs 0.5 to 1.6 microseconds and a sequential one runs at 0.015 GB/s; streaming
/// loads 0.92 GB/s (`tests/native_mem_probe.rs`, 4070 SUPER), 60 times as fast. The memory is always mapped, so no
/// fault handling is needed. `false`: not the heap's, the caller reads as before.
pub(crate) fn stream_read(dst: *mut u8, src: *const u8, len: usize) -> bool {
    if len < 64 || !owns(src as u64, len as u64) || !std::arch::is_x86_feature_detected!("sse4.1") {
        return false;
    }
    // Scalar up to the next 64 bytes of the source, streaming loads of whole lines, scalar for the tail.
    let head = src.align_offset(64).min(len);
    let lines = (len - head) / 64;
    // SAFETY: `src..src + len` lies in the mapped heap (checked above) and `dst` has `len` bytes of the caller's;
    // the head makes the source 64-aligned for the streaming loads; sse4.1 was detected.
    unsafe {
        std::ptr::copy_nonoverlapping(src, dst, head);
        stream_lines(dst.add(head), src.add(head), lines);
        let done = head + lines * 64;
        std::ptr::copy_nonoverlapping(src.add(done), dst.add(done), len - done);
    }
    STREAMED.fetch_add(len as u64, Relaxed);
    true
}

/// `lines` lines of 64 bytes from `src` (64-aligned, in the heap) to `dst`.
///
/// # Safety
/// `src` and `dst` are valid for `lines * 64` bytes, `src` is 64-aligned, and the CPU has sse4.1.
#[target_feature(enable = "sse4.1")]
unsafe fn stream_lines(mut dst: *mut u8, mut src: *const u8, lines: usize) {
    use std::arch::x86_64::{__m128i, _mm_storeu_si128, _mm_stream_load_si128};
    for _ in 0..lines {
        // SAFETY: as the function's contract says.
        unsafe {
            for k in 0..4 {
                let v = _mm_stream_load_si128(src.add(16 * k).cast::<__m128i>().cast_mut());
                _mm_storeu_si128(dst.add(16 * k).cast(), v);
            }
            src = src.add(64);
            dst = dst.add(64);
        }
    }
}

static STREAMED: AtomicU64 = AtomicU64::new(0);
static PREV_ALLOCS: AtomicU64 = AtomicU64::new(0);
static PREV_BYTES: AtomicU64 = AtomicU64::new(0);

/// Bytes of the heap's buffer the write watch was asked about, and bytes copied from title memory into its host copy, by 16 MiB from
/// R2's first byte (up to 192 MiB): where the watch path's work lies, for the next step (R3 and R4 in the card's memory).
static ASKED: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
static COPIED: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
/// Kernel askings of the submissions' one asking by 16 MiB from R2's first byte (the last place: anywhere else): the
/// calls, and the MB they walked.
static KERNEL: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
static KERNEL_MB: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// Spans of copies the front's flushes looked at (by where the span starts, as [`kernel_asked`]) and of them those the memo told
/// to copy nothing. Counted one look in 16 (a count of every look is an atomic add on a line every thread writes).
static LOOKED: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
static CLEAN: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// A front's span of `from` was looked at by the memo; `told`: it copies nothing.
pub(crate) fn refresh_looked(from: usize, told: bool) {
    thread_local! {
        static NTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    if !ACTIVE.load(Relaxed) || !NTH.replace(NTH.get().wrapping_add(1)).is_multiple_of(16) {
        return;
    }
    let Some(a) = arena() else { return };
    let first = a.base - a.gap;
    let bucket = if from >= first && from < first + (192 << 20) { (from - first) >> 24 } else { 12 };
    LOOKED[bucket].fetch_add(16, Relaxed);
    if told {
        CLEAN[bucket].fetch_add(16, Relaxed);
    }
}

/// A kernel asking of a submission about `[from, from + len)`, counted where it starts.
pub(crate) fn kernel_asked(from: usize, len: usize) {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let Some(a) = arena() else { return };
    let first = a.base - a.gap;
    let bucket = if from >= first && from < first + (192 << 20) { (from - first) >> 24 } else { 12 };
    KERNEL[bucket].fetch_add(1, Relaxed);
    KERNEL_MB[bucket].fetch_add(len as u64, Relaxed);
}

fn spread(table: &[AtomicU64; 12], from: usize, len: usize) {
    let Some(a) = arena() else { return };
    let first = a.base - a.gap;
    // (A range that runs past the heap's end, or a length that wraps, is cut to the heap: the last bucket held 3.7e11 MB in ms2.)
    let (mut at, end) = (from.max(first), from.saturating_add(len).min(first + (192 << 20)));
    while at < end {
        let bucket = ((at - first) >> 24).min(11);
        let stop = (first + ((bucket + 1) << 24)).min(end);
        table[bucket].fetch_add((stop - at) as u64, Relaxed);
        at = if bucket == 11 { end } else { stop };
    }
}

/// The refresh asked the write watch about `[from, from + len)` of the heap's buffer.
#[inline]
pub(crate) fn asked(from: usize, len: usize) {
    if ACTIVE.load(Relaxed) {
        spread(&ASKED, from, len);
    }
}

/// The refresh copied `[from, from + len)` of title memory into the heap's buffer's host copy.
#[inline]
pub(crate) fn copied(from: usize, len: usize) {
    if ACTIVE.load(Relaxed) {
        spread(&COPIED, from, len);
    }
}

/// Where the title's per-frame pools lie (title folder: `r2.pools.bases`, `.sizes`, `.counts`, image offsets of three tables of six
/// pools: each pool's ring of slot bases at 24 bytes a pool, its slot size and its slot count). Read in the decompiler (the pool
/// setup carves the pools one after the other from the first bytes of two of the graphics block's regions; the bump allocator's pool
/// 1 gives the 64-byte records the title's culling reads). Said as the span of each pool in MiB from R2's first byte, once the
/// title has made them; empty before.
fn pool_spans() -> Option<String> {
    let base = IMAGE.load(Relaxed);
    let a = arena()?;
    if base == 0 || !victory_core::r2gap::build_confirmed() {
        return None;
    }
    let at = |key: &str| victory_core::title::number(key).map(|rva| base + rva as usize);
    let (bases, sizes, counts) = (at("r2.pools.bases")?, at("r2.pools.sizes")?, at("r2.pools.counts")?);
    let first = a.base - a.gap;
    let mut out = Vec::new();
    for k in 0..6usize {
        // SAFETY: the title's own globals at places its facts name; unaligned reads, the slot count bounded.
        let (size, count, slots) = unsafe {
            let size = ((sizes + 4 * k) as *const u32).read_unaligned() as usize;
            let count = (((counts + 4 * k) as *const u32).read_unaligned() as usize).min(8);
            let slots: Vec<usize> = (0..count).map(|i| ((bases + 24 * k + 8 * i) as *const usize).read_unaligned()).collect();
            (size, count, slots)
        };
        let (Some(lo), Some(hi)) = (slots.iter().copied().filter(|&p| p != 0).min(), slots.iter().copied().max()) else { continue };
        if count == 0 {
            continue;
        }
        if lo < first || lo >= first + (256 << 20) {
            out.push(format!("pool {k}: {count} slots of {:.2} MiB at {lo:#x}..{:#x} (not in the heap)", size as f64 / MIB as f64, hi + size));
            continue;
        }
        out.push(format!("pool {k}: {count} slots of {:.2} MiB from {:.2} to {:.2} MiB", size as f64 / MIB as f64, (lo - first) as f64 / MIB as f64, (hi + size - first) as f64 / MIB as f64));
    }
    (!out.is_empty()).then(|| out.join("; "))
}

/// The stats line.
pub(crate) fn log(frames: f64) {
    if !enabled() {
        return;
    }
    let (reads, bytes) = (READS.swap(0, Relaxed), BYTES.swap(0, Relaxed));
    let sites = {
        let mut all: Vec<_> = std::mem::take(&mut *SITES.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
        all.sort_by_key(|s| std::cmp::Reverse(s.1.1));
        all.iter()
            .take(8)
            .map(|((file, line), (n, b))| format!("{}:{line} {:.1} calls {:.3} MB", file.rsplit(['/', '\\']).next().unwrap_or(file), *n as f64 / frames, *b as f64 / 1e6 / frames))
            .collect::<Vec<_>>()
            .join("; ")
    };
    if !sites.is_empty() {
        tracing::info!(target: "victory_gpu::frames", "native r2: reads of the heap by call site per frame (streamed so far {:.1} MB): {sites}", STREAMED.load(Relaxed) as f64 / 1e6);
    }
    let (lo, hi) = (LO.load(Relaxed), HI.load(Relaxed));
    let placed = if ACTIVE.load(Relaxed) {
        format!(
            "; placed on the card at {:#x}+{:#x}: {} buffers or windows in it, {:.1} fills or copies a frame done on the card ({:.1} more answered by one made before in the list, VICTORY_CARD_FILL_ONCE; {:.3} MB a frame; {:.1} lists of fills and {:.1} chunk moves a frame, one barrier call a list, none inside the lists that read; {:.1} a frame copied where read, the list having written their source), {} title calls over it answered as done, {:.1} MB of it zeroed on decommits and releases",
            BASE.load(Relaxed),
            SIZE.load(Relaxed),
            PLACED.load(Relaxed),
            CARD_FILLS.swap(0, Relaxed) as f64 / frames,
            CARD_SAME.swap(0, Relaxed) as f64 / frames,
            CARD_BYTES.swap(0, Relaxed) as f64 / 1e6 / frames,
            CARD_LISTS.swap(0, Relaxed) as f64 / frames,
            CARD_CHUNKS.swap(0, Relaxed) as f64 / frames,
            CARD_AT_READ.swap(0, Relaxed) as f64 / frames,
            ANSWERED.load(Relaxed),
            WIPED.load(Relaxed) as f64 / 1e6,
        )
    } else {
        String::new()
    };
    let placed = if level() == 2 {
        let (allocs, bytes, wraps, passed, kept) = victory_core::r2gap::counts();
        format!(
            "{placed}; gap (tables in PC memory): chunks kept from the title {kept} (status {}), {:.0} table allocations and {:.2} MB a frame in the ring ({} in all, {wraps} wraps, {passed} passed to the title's allocator, {} calls waited for the next slab's lists to run ({:.0} ms in all), {} of them gave up after 16 ms and took a table from the title's allocator (card memory); pointer reads by the layer's CPU of the title's records and table words in card memory a frame: {:.1}, of which {:.1} in a table that gave up (descriptor handles, the tables' words in the draw's translation, the submission's second look); submissions begun {}, finished {}, in the line {}, presents {})",
            victory_core::r2gap::status(),
            (allocs - PREV_ALLOCS.swap(allocs, Relaxed).min(allocs)) as f64 / frames,
            (bytes - PREV_BYTES.swap(bytes, Relaxed).min(bytes)) as f64 / 1e6 / frames,
            allocs,
            victory_core::r2gap::busy().0,
            victory_core::r2gap::waited_ms(),
            victory_core::r2gap::busy().1,
            {
                let now = TABLE_READS.load(Relaxed);
                (now - TABLE_READS_PREV.swap(now, Relaxed).min(now)) as f64 / frames
            },
            {
                let now = TABLE_READS_FELL.load(Relaxed);
                (now - TABLE_READS_FELL_PREV.swap(now, Relaxed).min(now)) as f64 / frames
            },
            crate::host::submissions().0,
            crate::host::submissions().1,
            crate::queue::queued(),
            crate::queue::presents_asked(),
        )
    } else {
        placed
    };
    let placed = if ACTIVE.load(Relaxed) && level() == 2 {
        let per = |t: &[AtomicU64; 12]| {
            t.iter()
                .enumerate()
                .map(|(i, b)| (i, b.swap(0, Relaxed)))
                .filter(|(_, n)| *n > 0)
                .map(|(i, n)| format!("{}-{} MiB {:.2}", i * 16, i * 16 + 16, n as f64 / 1e6 / frames))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let kernel = (0..13)
            .map(|i| (i, KERNEL[i].swap(0, Relaxed), KERNEL_MB[i].swap(0, Relaxed)))
            .filter(|k| k.1 > 0)
            .map(|(i, n, mb)| {
                let at = if i == 12 { "elsewhere".to_string() } else { format!("{}-{} MiB", i * 16, i * 16 + 16) };
                format!("{at} {:.1} askings {:.1} MB", n as f64 / frames, mb as f64 / 1e6 / frames)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let looked = (0..13)
            .map(|i| (i, LOOKED[i].swap(0, Relaxed), CLEAN[i].swap(0, Relaxed)))
            .filter(|k| k.1 > 0)
            .map(|(i, n, clean)| {
                let at = if i == 12 { "elsewhere".to_string() } else { format!("{}-{} MiB", i * 16, i * 16 + 16) };
                format!("{at} {:.0} looked {:.0} copy nothing", n as f64 / frames, clean as f64 / frames)
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{placed}; watch path by 16 MiB from R2's first byte, MB a frame: asked [{}], copied [{}]; kernel askings of the submissions' one asking a frame [{kernel}]; spans of the front's refreshes by where they start, a frame (sampled one in 16) [{looked}]",
            per(&ASKED),
            per(&COPIED)
        )
    } else {
        placed
    };
    let placed = match pool_spans() {
        Some(spans) => format!("{placed}; the title's per-frame pools from R2's first byte: {spans}"),
        None => placed,
    };
    #[cfg(windows)]
    let placed = match sampler::text() {
        Some(said) => format!("{placed}; {said}"),
        None => placed,
    };
    let placed = match pool_state() {
        Some(state) => format!("{placed}; {state}"),
        None => placed,
    };
    if hi == 0 {
        // Without the title's facts the loader already said so once (E-TITLE-FACTS-MISSING): no line every second for it.
        if !victory_core::facts::lacks("native_r2") {
            tracing::info!(target: "victory_gpu::frames", "native r2: range of R2 not known (the title has not made it yet or its hooks did not apply){placed}");
        }
        return;
    }
    tracing::info!(
        target: "victory_gpu::frames", "native r2: R2 {lo:#x}..{hi:#x} ({:.1} MB, {} chunks of {:#x}); reads of it by the layer's CPU per frame: {:.1} calls, {:.3} MB (each one is a stall of 0.5 to 1.6 microseconds if R2 were card memory){placed}",
        (hi - lo) as f64 / 1e6,
        CHUNKS.load(Relaxed),
        CHUNK.load(Relaxed),
        reads as f64 / frames,
        bytes as f64 / 1e6 / frames,
    );
}

// ---- stage B: the card's heap, and where the title's block goes ----

/// The mapped heap: the CPU's pointer, the heap and one buffer over all of it.
struct Arena {
    base: usize,
    size: usize,
    heap: ID3D12Heap,
    /// The buffer shaders read, from R2's first byte (`base - gap`): the placed buffer over the heap, or, with a gap, a
    /// reserved buffer of gap and heap whose first tiles are not mapped (nothing of the card reads them).
    whole: ID3D12Resource,
    /// The placed buffer the CPU pointer comes from, kept alive.
    _mapped: ID3D12Resource,
    /// Bytes of PC memory before `base` that belong to R2 (level 2), else 0.
    gap: usize,
    /// The free room below the hole, reserved until `block` gives it back: base and bytes.
    margin: Mutex<Option<(usize, usize)>>,
    /// Bytes of the span that are ordinary memory (R3 and R4 outside the mapped heaps), 0 if the card holds all of R2 to R4.
    tail: usize,
    /// Bytes from `base` to the end of R4: the mapped heap (or two), the ordinary parts between and after.
    span: usize,
    /// The second mapped heap (`VICTORY_NATIVE_R2_LAYOUT=wide`), after an ordinary part.
    second: Option<Seg>,
    /// The device-local heaps under the ordinary parts' tiles of `whole`, kept alive.
    _copies: Vec<ID3D12Heap>,
    /// The free room inside the span (between the heaps, after the last), reserved until `block_holds` gives it back: base and bytes.
    holds: Mutex<Vec<(usize, usize)>>,
}

/// A second mapped heap of the arena.
struct Seg {
    base: usize,
    size: usize,
    heap: ID3D12Heap,
    _mapped: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded; the mapping is plain memory.
unsafe impl Send for Arena {}
// SAFETY: as above; the margin is behind its lock.
unsafe impl Sync for Arena {}

static ARENA: OnceLock<Option<Arena>> = OnceLock::new();
/// The title's block was placed on the arena: the memory is the card's from here on.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
/// The second mapped heap (wide layout), 0 if none.
static BASE2: AtomicUsize = AtomicUsize::new(0);
static SIZE2: AtomicUsize = AtomicUsize::new(0);
static PLACED: AtomicU64 = AtomicU64::new(0);
static ANSWERED: AtomicU64 = AtomicU64::new(0);
static WIPED: AtomicU64 = AtomicU64::new(0);
static CARD_FILLS: AtomicU64 = AtomicU64::new(0);
static CARD_BYTES: AtomicU64 = AtomicU64::new(0);
static CARD_SAME: AtomicU64 = AtomicU64::new(0);
/// Of the fills, those made where they are read, the list having written their source (`host/card_order.rs`).
static CARD_AT_READ: AtomicU64 = AtomicU64::new(0);

/// One fill was made where it is read.
pub(crate) fn card_filled_at_read() {
    CARD_AT_READ.fetch_add(1, Relaxed);
}

static CARD_LISTS: AtomicU64 = AtomicU64::new(0);
static CARD_CHUNKS: AtomicU64 = AtomicU64::new(0);

fn arena() -> Option<&'static Arena> {
    ARENA.get().and_then(Option::as_ref)
}

/// Said once: a step of stage B did not hold and the run goes on as without the switch.
fn fall_back(why: &str) {
    // (Counted every time; the reason is said once, below.)
    crate::tally!("native_r2.fell_back");
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!("VICTORY_NATIVE_R2: falls back to the old path (R2 stays in the PC): {why}");
    }
}

/// At launch, with the switch set: the host device and the heap are made now, before the title has a thread
/// (`CreateHeap` takes seconds with the address space closed).
pub fn prepare() {
    if !enabled() {
        return;
    }
    let started = Instant::now();
    let made = ARENA.get_or_init(make).is_some();
    tracing::info!(made, ms = started.elapsed().as_secs_f64() * 1e3, "VICTORY_NATIVE_R2: the card's heap made at launch");
}

fn make() -> Option<Arena> {
    let Some(all) = victory_core::title::number("r2.heap_bytes").map(|n| n as usize).filter(|n| n.is_multiple_of(GRAIN) && *n >= 16 * MIB)
    else {
        fall_back("the title folder has no r2.heap_bytes");
        return None;
    };
    // Level 2: the front of R2 is not the card's. A GPU upload heap under 32 MiB is not mapped on its hole (probe).
    let gap = gap_bytes();
    if gap != 0 && (!gap.is_multiple_of(GRAIN) || all < gap + 64 * MIB || gap > MARGIN / 2) {
        fall_back("the gap does not fit the heap");
        return None;
    }
    // Level 2: the title's R2 is made longer by the gap (`r2gap::grow`), so that the ring takes none of its chunks.
    // `r2.bytes`, `r2.heap_bytes` and the places of the wide layout are the title's own, without the gap: everything from
    // R2's chunks on lies that much later.
    let all = all + gap;
    // Level 2: the card's memory holds R2's chunk area and no more (a GPU upload heap under 32 MiB is not mapped in its hole,
    // so the area is padded with the first bytes of R3 up to that), and R3 and R4 stay ordinary cacheable memory: the
    // title's CPU reads there (culling records and their bitsets, sampled 3/12 at 72-76, 92-96, 108-116 and 172-176 MiB
    // from R2's first byte, none in 24-40 MiB) and a read of write-combined memory costs 0.5 to 1.6 microseconds.
    // The tail keeps its copy on the card (a device-local heap mapped into the same reserved buffer), refreshed from the
    // title's memory by the write watch as before. Without `r2.bytes` in the title folder the whole of R2 to R4 is on the card.
    let r2_bytes = victory_core::title::number("r2.bytes").map(|n| n as usize + gap).filter(|n| level() == 2 && n.is_multiple_of(GRAIN) && *n > gap);
    // `VICTORY_NATIVE_R2_LAYOUT=wide` (level 2, off by default): two mapped heaps, the title folder's `r2.wide.a_end_mb` (the first
    // reaches there from R2's first byte), `r2.wide.b_from_mb` and `r2.wide.b_to_mb` (the second); everything else, with the title's
    // CPU reads (the per-frame pools the culling reads, the allocator's last blocks), stays ordinary memory with a copy on the card.
    let wide = if level() == 2 && layout_wide() {
        let at = |k: &str| victory_core::title::number(k).map(|n| n as usize * MIB / 2 + gap);
        // (The keys are in half MiB: 117.5 MiB is 235.)
        match (at("r2.wide.a_end_half_mb"), at("r2.wide.b_from_half_mb"), at("r2.wide.b_to_half_mb")) {
            (Some(a), Some(b0), Some(b1)) if gap < a && a - gap >= MIN_HEAP && b0 > a && b1 > b0 && b1 - b0 >= MIN_HEAP && b1 <= all && [a, b0, b1].iter().all(|n| n.is_multiple_of(GRAIN)) => {
                Some((a, b0, b1))
            }
            _ => {
                fall_back("VICTORY_NATIVE_R2_LAYOUT=wide: the title folder's r2.wide keys are missing or do not fit; the narrow layout is used");
                None
            }
        }
    } else {
        None
    };
    let (bytes, tail) = match arena_end_mb() {
        Some(end) if level() == 2 => {
            // The mapped heap reaches `end` MB from R2's first byte (past R2: R3 and the front of R4 are the card's too); what lies
            // after it, with the title's CPU reads there, stays ordinary memory. At least 32 MiB, and a grain of tail.
            let bytes = (end * MIB).saturating_sub(gap).clamp(MIN_HEAP, all - gap - GRAIN);
            (bytes, all - gap - bytes)
        }
        _ => layout(all, gap, r2_bytes),
    };
    let Some(host) = crate::host::host() else {
        fall_back("no host device");
        return None;
    };
    if !host.mapped_card_memory() {
        fall_back("the card offers no CPU-mapped memory (GPU upload heaps)");
        return None;
    }
    // Offsets are from R2's first byte; the first heap starts after the gap.
    let (bytes, tail, second) = match wide {
        Some((a, b0, b1)) => (a - gap, all - gap - (a - gap) - (b1 - b0), Some((b0 - gap, b1 - b0))),
        None => (bytes, tail, None),
    };
    let mut why = String::new();
    for attempt in 1..=2 {
        match map_in_hole(host, bytes, gap, all - gap, second) {
            Ok(arena) => {
                victory_core::r2gap::plan(gap);
                tracing::info!(
                    mapped = format_args!("{:#x}", arena.base),
                    mb = bytes / MIB,
                    second_mb = second.map_or(0, |s| s.1 / MIB),
                    tail_mb = tail / MIB,
                    attempt,
                    "VICTORY_NATIVE_R2: a heap of the card's memory, mapped for the CPU below 4 GiB"
                );
                return Some(arena);
            }
            Err(e) => why = e,
        }
    }
    fall_back(&format!("the heap could not be mapped below 4 GiB in two tries: {why}"));
    None
}

/// The address space reserved while the heap is made: released on drop.
#[derive(Default)]
struct Reserved(Vec<usize>);

impl Reserved {
    /// Reserves `[base, base + size)`, in halves where a whole run is refused.
    fn run(&mut self, base: usize, size: usize) {
        if size < GRAIN {
            return;
        }
        // SAFETY: reserves address space only, at an address we name; a refusal is handled.
        let got = unsafe { mem::VirtualAlloc(base as *const _, size, mem::MEM_RESERVE, mem::PAGE_NOACCESS) };
        if !got.is_null() {
            self.0.push(got as usize);
        } else if size > GRAIN {
            let half = (size / 2) / GRAIN * GRAIN;
            self.run(base, half);
            self.run(base + half, size - half);
        }
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        for &b in &self.0 {
            // SAFETY: a reservation of ours, released whole.
            unsafe { mem::VirtualFree(b as *mut _, 0, mem::MEM_RELEASE) };
        }
    }
}

/// The free runs of `[lo, hi)` in grains: `(base, size)`.
fn free_runs(lo: usize, hi: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = lo;
    while at < hi {
        // SAFETY: a query of the address space; `info` is written.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries virtual memory into a writable local struct of matching size.
        if unsafe { mem::VirtualQuery(at as *const _, &mut info, size_of_val(&info)) } == 0 {
            break;
        }
        let base = info.BaseAddress as usize;
        let end = base.saturating_add(info.RegionSize).min(hi);
        if info.State == mem::MEM_FREE {
            let (b, e) = (base.max(at).div_ceil(GRAIN) * GRAIN, end / GRAIN * GRAIN);
            if e > b {
                out.push((b, e - b));
            }
        }
        if end <= at {
            break;
        }
        at = end;
    }
    out
}

/// One try. The driver picks the CPU address of a GPU upload heap when the heap is made (measured on the 4070 SUPER:
/// the later calls, residency, the buffer, `Map`, missed a hole every time), so the address space is closed around
/// `CreateHeap` and only it: reserved but one hole of the heap's size below 4 GiB and two small rooms above, with a
/// margin below the hole kept for the title's R0 and R1. The mapping lands on the hole's start. Seconds with the space
/// closed, which is why it is done at launch.
fn map_in_hole(host: &crate::host::Host, bytes: usize, gap: usize, span: usize, wide: Option<(usize, usize)>) -> Result<Arena, String> {
    // Everything the walks need is made before the address space closes: allocations of ours while it is closed
    // could fail.
    // SAFETY: fills `sys`.
    let top = {
        // SAFETY: all-zero `SYSTEM_INFO` is valid and overwritten by `GetSystemInfo`.
        let mut sys: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: fills `sys` with the system's address-space bounds.
        unsafe { GetSystemInfo(&mut sys) };
        sys.lpMaximumApplicationAddress as usize + 1
    };
    let low = free_runs(GRAIN, 4 * GIB);
    let above = free_runs(4 * GIB, top);
    let hole_at = low
        .iter()
        .rev()
        .find_map(|&(b, s)| {
            let end = (b + s) / GRAIN * GRAIN;
            (end >= span + MARGIN && end - span - MARGIN >= b).then_some(end - span)
        })
        .ok_or("no free hole below 4 GiB")?;
    // The ordinary memory inside the span (after the first heap; between the two heaps and after the second), kept reserved like
    // the margin until `block_holds`: base and bytes.
    let mut wanted: Vec<(usize, usize)> = Vec::new();
    match wide {
        None => {
            if span > bytes {
                wanted.push((hole_at + bytes, span - bytes));
            }
        }
        Some((b_off, b_bytes)) => {
            wanted.push((hole_at + bytes, b_off - bytes));
            if span > b_off + b_bytes {
                wanted.push((hole_at + b_off + b_bytes, span - b_off - b_bytes));
            }
        }
    }
    // SAFETY: reserves address space only; kept (not in `reserved`) until `block`.
    let margin = unsafe { mem::VirtualAlloc((hole_at - MARGIN) as *const _, MARGIN, mem::MEM_RESERVE, mem::PAGE_NOACCESS) };
    if margin.is_null() {
        return Err("the margin below the hole is not free".into());
    }
    let mut holds: Vec<(usize, usize)> = Vec::new();
    let release_all = |margin: *mut std::ffi::c_void, holds: &[(usize, usize)]| {
        // SAFETY: the reservations made above.
        unsafe {
            mem::VirtualFree(margin, 0, mem::MEM_RELEASE);
            for &(at, _) in holds {
                mem::VirtualFree(at as *mut _, 0, mem::MEM_RELEASE);
            }
        }
    };
    for &(at, len) in &wanted {
        // SAFETY: reserves address space only; kept until `block_holds`.
        let hold = unsafe { mem::VirtualAlloc(at as *const _, len, mem::MEM_RESERVE, mem::PAGE_NOACCESS) };
        if hold.is_null() {
            release_all(margin, &holds);
            return Err("the room inside the span is not free".into());
        }
        holds.push((at, len));
    }
    let device = &host.device;
    let upload = |size: usize| D3D12_HEAP_DESC {
        SizeInBytes: size as u64,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        Alignment: 0,
        Flags: crate::host::not_resident() | D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let mut heap_b: Option<ID3D12Heap> = None;
    let mut reserved = Reserved::default();
    reserved.0.reserve(low.len() + above.len() + 8);
    let closed = Instant::now();
    let mut rooms = 0;
    for (b, s) in above {
        let (mut from, to) = (b, b + s);
        if rooms < 2 && to - from > 2 * ROOM && ROOM < bytes {
            from += ROOM;
            rooms += 1;
        }
        reserved.run(from, to - from);
    }
    for (b, s) in low {
        let (from, to) = (b, b + s);
        if from <= hole_at && hole_at < to {
            // The margin and the holds are reserved already; the holes are left free.
            reserved.run(from, hole_at - MARGIN - from);
            reserved.run(hole_at + span, to - (hole_at + span));
        } else {
            reserved.run(from, to - from);
        }
    }
    // SAFETY: plain creation of a heap; the call that makes the driver pick its CPU address. The first heap is the larger one, so
    // that it cannot be taken for the second's hole.
    let made = unsafe { device.CreateHeap(&upload(bytes), &mut heap) };
    let made_b = match (&made, wide) {
        // SAFETY: as above, for the second hole (the first is taken by now).
        (Ok(()), Some((_, b_bytes))) => unsafe { device.CreateHeap(&upload(b_bytes), &mut heap_b) },
        _ => Ok(()),
    };
    drop(reserved);
    tracing::info!(closed_ms = closed.elapsed().as_secs_f64() * 1e3, "VICTORY_NATIVE_R2: the address space was closed around the heap's creation");
    let fail = |why: String| {
        release_all(margin, &holds);
        Err(why)
    };
    if let Err(e) = made.and(made_b) {
        return fail(format!("no heap: {e}"));
    }
    let Some(heap) = heap else { return fail("no heap".into()) };
    if wide.is_some() && heap_b.is_none() {
        return fail("no second heap".into());
    }
    // One buffer over all of a heap and the CPU's pointer to it.
    let map_heap = |heap: &ID3D12Heap, size: usize| -> Result<(ID3D12Resource, usize), String> {
        let mut whole: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: residency of the heap, then one buffer over all of it and the CPU's pointer to it.
        let mapped = unsafe {
            crate::host::resident(device, heap)
                .and_then(|()| crate::host::mapped(device))
                .and_then(|()| {
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: size as u64,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        // Shaders may write what the title declares writable; the CPU only writes.
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    };
                    device.CreatePlacedResource(heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut whole)
                })
                .and_then(|()| match &whole {
                    Some(w) => w.Map(0, None, Some(&mut data)),
                    None => Err(windows::core::Error::empty()),
                })
        };
        mapped.map_err(|e| format!("the heap could not be made resident or mapped: {e}"))?;
        whole.map(|w| (w, data as usize)).ok_or_else(|| "no buffer".to_string())
    };
    let (mapped, ptr) = match map_heap(&heap, bytes) {
        Ok(m) => m,
        Err(e) => return fail(e),
    };
    if ptr != hole_at {
        return fail(format!("the mapping at {ptr:#x} is not on the hole at {hole_at:#x} (stolen, or the driver chose)"));
    }
    let second = match (&heap_b, wide) {
        (Some(h), Some((b_off, b_bytes))) => match map_heap(h, b_bytes) {
            Ok((m, p)) if p == hole_at + b_off => Some(Seg { base: p, size: b_bytes, heap: h.clone(), _mapped: m }),
            Ok((_, p)) => return fail(format!("the second mapping at {p:#x} is not on its hole at {:#x}", hole_at + b_off)),
            Err(e) => return fail(e),
        },
        _ => None,
    };
    let mut whole = mapped.clone();
    let mut copies: Vec<ID3D12Heap> = Vec::new();
    if gap != 0 {
        // R2 from its first byte: tiles of 64 KiB, the first `gap` bytes not mapped to anything, the mapped heaps' tiles to them and
        // the ordinary parts' tiles to device-local heaps that hold the card's copy of them (refreshed by the write watch).
        let desc = D3D12_RESOURCE_DESC {
            Width: (gap + span) as u64,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let mut reserved: Option<ID3D12Resource> = None;
        // SAFETY: a reserved buffer; its tiles are mapped on the host queue before any list that names it.
        let made = unsafe { device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut reserved) };
        match (made, reserved) {
            (Ok(()), Some(reserved)) => {
                crate::memory::queue_tile_map(reserved.clone(), (gap / GRAIN) as u32, (bytes / GRAIN) as u32, heap.clone());
                if let Some(seg) = &second {
                    crate::memory::queue_tile_map(reserved.clone(), ((gap + (seg.base - hole_at)) / GRAIN) as u32, (seg.size / GRAIN) as u32, seg.heap.clone());
                }
                for &(at, len) in &wanted {
                    // A device-local heap that holds the card's copy of an ordinary part (R3 and R4 outside the mapped heaps).
                    let desc = D3D12_HEAP_DESC {
                        SizeInBytes: len as u64,
                        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        Alignment: 0,
                        Flags: crate::host::not_resident() | D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                    };
                    let mut copy_heap: Option<ID3D12Heap> = None;
                    // SAFETY: plain creation of a heap, then residency.
                    let made = unsafe { device.CreateHeap(&desc, &mut copy_heap) }.and_then(|()| match &copy_heap {
                        Some(h) => crate::host::resident(device, h),
                        None => Err(windows::core::Error::empty()),
                    });
                    let (Ok(()), Some(copy_heap)) = (made, copy_heap) else { return fail("no device-local heap for the copy of R3 and R4".into()) };
                    crate::memory::queue_tile_map(reserved.clone(), ((gap + (at - hole_at)) / GRAIN) as u32, (len / GRAIN) as u32, copy_heap.clone());
                    copies.push(copy_heap);
                }
                whole = reserved;
            }
            (made, _) => return fail(format!("no reserved buffer for the heap with a gap: {made:?}")),
        }
    }
    let tail = span - bytes - second.as_ref().map_or(0, |s| s.size);
    Ok(Arena {
        base: ptr,
        size: bytes,
        heap,
        whole,
        _mapped: mapped,
        gap,
        margin: Mutex::new(Some((hole_at - MARGIN, MARGIN))),
        tail,
        span,
        second,
        _copies: copies,
        holds: Mutex::new(holds),
    })
}

/// The title asks for its graphics block: `size` bytes, 32-bit, reserved as placeholders. If the heap is mapped and
/// `size` leaves room for it, the bytes of the block that come before the heap: the caller reserves
/// `[base, base + len)` (the margin below the mapping, given back now) and no more, and says so with [`block_placed`].
/// `None`: the block is made as before.
pub fn block(size: usize) -> Option<(usize, usize)> {
    let a = arena()?;
    // A gap is only the layer's when the title made R2 that much longer: without that the block is the title's own size,
    // the heap would lie one gap off its R2, and the ring would have to come out of its chunks.
    if a.gap != 0 && victory_core::r2gap::grown() != a.gap {
        // (The block's own size without the raise; the title's much larger reservations made before say nothing of it.)
        if (a.span - a.gap..=a.span + MARGIN).contains(&size) {
            fall_back("the title's chunk count was not raised for the table ring (a place of the title not hooked, or its numbers not as expected)");
            give_back(a);
        }
        return None;
    }
    // Other 32-bit reservations of the title that are no bigger than the heap are not the block: no word about them.
    let below = size.checked_sub(a.span).filter(|b| *b > 0)?;
    if below > MARGIN || !below.is_multiple_of(GRAIN) {
        fall_back(&format!("the block of {size:#x} bytes needs {below:#x} below the heap of {:#x}: not a whole number of grains, or more than the margin", a.size));
        return None;
    }
    let (at, _) = a.margin.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    // SAFETY: the reservation made at launch, given back whole so that the caller can reserve inside it.
    unsafe { mem::VirtualFree(at as *mut _, 0, mem::MEM_RELEASE) };
    Some((a.base - below, below))
}

/// After [`block`]: the ordinary parts of the span (after the mapped heap, between two of them, after the last), given back now:
/// the caller reserves each `[base, base + len)` the same way, as a placeholder of its own. Empty when the card holds all of R2 to R4.
pub fn block_holds() -> Vec<(usize, usize)> {
    let Some(a) = arena() else { return Vec::new() };
    let held = std::mem::take(&mut *a.holds.lock().unwrap_or_else(|e| e.into_inner()));
    for &(at, _) in &held {
        // SAFETY: the reservation made at launch, given back whole so that the caller can reserve inside it.
        unsafe { mem::VirtualFree(at as *mut _, 0, mem::MEM_RELEASE) };
    }
    held
}

/// The block was reserved as [`block`] and [`block_tail`] said: the heap is the title's R2 from here on, and R3 and R4 ordinary memory.
/// The title's present (its thread): tells the ring of tables how many submissions the title has made by now.
#[cfg(windows)]
pub(crate) fn present(submitted: u64) {
    if ACTIVE.load(Relaxed) && level() == 2 {
        victory_core::r2gap::tick(submitted);
    }
}

pub fn block_placed() {
    #[cfg(windows)]
    sampler::start();
    let a = arena().expect("block_placed follows block");
    BASE.store(a.base, Relaxed);
    SIZE.store(a.size, Relaxed);
    if let Some(b) = &a.second {
        BASE2.store(b.base, Relaxed);
        SIZE2.store(b.size, Relaxed);
    }
    ACTIVE.store(true, Relaxed);
    if a.gap != 0 {
        victory_core::r2gap::set_gap(a.base - a.gap, a.base);
        victory_core::r2gap::set_finished(|| crate::host::submissions().1);
        crate::watch::open_table_ring();
    }
    crate::tally!("native_r2.block_placed", a.size);
    tracing::info!(at = format_args!("{:#x}", a.base), mb = a.size / MIB, second_mb = a.second.as_ref().map_or(0, |s| s.size / MIB), tail_mb = a.tail / MIB, "VICTORY_NATIVE_R2: the title's R2 (and R3's first bytes, when the tail is ordinary memory) are the card's memory the CPU maps");
}

/// The block could not be reserved where [`block`] said: made as before; the heap stays unused.
pub fn block_refused() {
    fall_back("the block could not be reserved below the heap");
    if let Some(a) = arena() {
        give_back(a);
    }
}

/// The title's block is made without the arena, for the whole run: its heaps (about 170 MiB of the card's memory) are
/// evicted. The objects and the mapping stay, since the arena is handed out as `&'static`; nothing of the card or of
/// ours reads or writes them when [`ACTIVE`] is never set.
fn give_back(a: &Arena) {
    static GIVEN: AtomicBool = AtomicBool::new(false);
    let Some(host) = crate::host::host() else { return };
    if ACTIVE.load(Relaxed) || GIVEN.swap(true, Relaxed) {
        return;
    }
    crate::memory::forget_tile_maps(&a.whole);
    let heaps: Vec<Option<ID3D12Pageable>> = std::iter::once(&a.heap)
        .chain(a.second.iter().map(|s| &s.heap))
        .chain(&a._copies)
        .filter_map(|heap| heap.cast().ok().map(Some))
        .collect();
    // SAFETY: live heaps of the device's, each made resident once (`map_in_hole`); no list names them.
    if let Err(e) = unsafe { host.device.Evict(&heaps) } {
        tracing::info!("VICTORY_NATIVE_R2: the unused heap stays in the card's memory: {e}");
    }
}

/// The mapped heaps as (first byte, end): the second is (0, 0) without the wide layout.
#[inline]
fn segs() -> [(usize, usize); 2] {
    let (b, s) = (BASE.load(Relaxed), SIZE.load(Relaxed));
    let (b2, s2) = (BASE2.load(Relaxed), SIZE2.load(Relaxed));
    [(b, b + s), (b2, b2 + s2)]
}

/// Whether `[start, start + len)` shares a byte with a placed heap.
pub fn owns_range(start: usize, len: usize) -> bool {
    ACTIVE.load(Relaxed) && segs().iter().any(|&(b, e)| e > b && start < e && start.saturating_add(len.max(1)) > b)
}

/// The title asked (split, join, commit, mapped pages over) a range that lies whole inside the heap: nothing to do,
/// the memory is there. A range that only overlaps the heap is not answered: [`outside`] gives the parts the real
/// call is still made for.
pub fn answered(start: usize, len: usize) -> bool {
    let own = owns(start as u64, len as u64);
    if own {
        ANSWERED.fetch_add(1, Relaxed);
    }
    own
}

/// Whether `[start, start + len)` ends exactly where the placed heap begins. The block's reservation stops there (it holds
/// only R0 and R1), so the title's last split of it (`VirtualFree` with `MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER` over R1,
/// which in the title's own reservation leaves R2 to R4 as the rest) names the whole of what is left of the placeholder:
/// Windows refuses such a split (ERROR_INVALID_ADDRESS, measured with a probe), the title then gives up its graphics
/// memory and stops at a trap. There is nothing to split, so the call is answered as done.
pub fn ends_at_heap(start: usize, len: usize) -> bool {
    ACTIVE.load(Relaxed) && len != 0 && start.checked_add(len) == Some(BASE.load(Relaxed))
}

/// The parts of `[start, start + len)` that lie outside the placed heaps (empty ones have length 0): below the first, between the
/// two, above the last. Used when a range overlaps a heap without lying inside it.
pub fn outside(start: usize, len: usize) -> [(usize, usize); 3] {
    let stop = start.saturating_add(len);
    let mut parts = [(start, 0); 3];
    let mut at = start;
    let mut n = 0;
    for (b, e) in segs() {
        if e > b {
            parts[n] = (at, b.min(stop).saturating_sub(at));
            at = at.max(e);
            n += 1;
        }
    }
    parts[n] = (at, stop.saturating_sub(at));
    parts
}

/// Whether a mapped heap lies in `[from, to)`, the gap between two ranges asked about as one.
pub fn between(from: usize, to: usize) -> bool {
    from < to && segs().iter().any(|&(b, e)| e > b && b < to && e > from)
}

/// A decommit or a release reached a range of the heap: the memory stays (it is the card's) and reads as zero when
/// the title commits it again, as decommitted pages do. Zeroes the part of `[start, start + len)` inside the heap.
pub fn wipe(start: usize, len: usize) {
    if !owns_range(start, len) {
        return;
    }
    for (base, end) in segs() {
        let (from, to) = (start.max(base), start.saturating_add(len).min(end));
        if from < to {
            // SAFETY: inside a mapped heap, which lives for the process; the title gave these pages back.
            unsafe { std::ptr::write_bytes(from as *mut u8, 0, to - from) };
            WIPED.fetch_add((to - from) as u64, Relaxed);
        }
    }
}

/// `VICTORY_R2_READ_SAMPLE=1` (level 2; a diagnostic, off): where the title's own CPU reads of the heap are. The title's culling
/// loop reads 64-byte records through a pointer it holds in rbp (run nn2-1203-1203-0741: 22 % of the title's running samples,
/// none with the heap in PC memory); a thread of ours looks at one title thread every 2 ms (suspend, read the registers,
/// resume) and, when it stands inside the loop's instructions (`r2.sample.from`, `r2.sample.to`, relative addresses in the title
/// folder), counts which part of the heap rbp points into. The line of the stats says it. Costs a suspension per 2 ms.
#[cfg(windows)]
mod sampler {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME};

    /// Looks taken; looks whose Rip lay in the title's image; those inside the loop (`r2.sample.from..to`); and, of the
    /// looks in the image, where each of six registers pointed when it pointed into the card's heap (or the gap): bucketed by
    /// 4 MiB from R2's first byte (up to 256 MiB), one row per register.
    static LOOKS: AtomicU64 = AtomicU64::new(0);
    static IN_IMAGE: AtomicU64 = AtomicU64::new(0);
    static INSIDE: AtomicU64 = AtomicU64::new(0);
    const REGS: [&str; 6] = ["rbp", "rax", "rcx", "rdx", "rsi", "rdi"];
    static BUCKETS: [[AtomicU64; 64]; 6] = [const { [const { AtomicU64::new(0) }; 64] }; 6];
    /// Rip (relative to the image) of looks where some register pointed into the heap, with a count (at most 512 places).
    static HOT: std::sync::Mutex<Vec<(usize, u64)>> = std::sync::Mutex::new(Vec::new());
    /// The same looks by what the register pointed at: (register, 256 KiB block from R2's first byte) with a count (at most 512).
    static HOT_BLOCKS: std::sync::Mutex<Vec<(usize, usize, u64)>> = std::sync::Mutex::new(Vec::new());

    #[repr(C, align(16))]
    struct Aligned(CONTEXT);

    pub(super) fn start() {
        if !crate::switch::on("VICTORY_R2_READ_SAMPLE") || super::level() != 2 {
            return;
        }
        let (Some(from), Some(to)) = (victory_core::title::number("r2.sample.from"), victory_core::title::number("r2.sample.to")) else { return };
        let _ = std::thread::Builder::new().name("victory-r2-read-sample".into()).spawn(move || run(from as usize, to as usize));
    }

    /// The title's image is the one the loader placed (`r2gap::image`), not this process's executable: Rip is compared as an
    /// absolute address against `[image, image + SizeOfImage)`.
    fn run(from: usize, to: usize) {
        let image = loop {
            let image = victory_core::r2gap::image();
            if image != 0 {
                break image;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        // SAFETY: the loader mapped the title's PE image at `image`; its headers are readable (e_lfanew at 0x3c, SizeOfImage at +0x50 of the NT headers).
        let size = unsafe {
            let nt = image + (image as *const u32).byte_add(0x3c).read_unaligned() as usize;
            (nt as *const u32).byte_add(0x50).read_unaligned() as usize
        };
        let (lo, hi) = (image + from, image + to);
        let mut threads: Vec<u32> = Vec::new();
        let mut next = 0usize;
        let mut listed = std::time::Instant::now() - std::time::Duration::from_secs(10);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(1));
            if threads.is_empty() || listed.elapsed().as_secs() >= 2 {
                threads = list();
                listed = std::time::Instant::now();
                if threads.is_empty() {
                    continue;
                }
            }
            next = (next + 1) % threads.len();
            // SAFETY: a thread of our own process, suspended for the time of one context read.
            let seen = unsafe {
                let thread = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, threads[next]);
                if thread.is_null() {
                    continue;
                }
                let mut context = Aligned(std::mem::zeroed());
                context.0.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
                let mut seen = None;
                if SuspendThread(thread) != u32::MAX {
                    if GetThreadContext(thread, &mut context.0) != 0 {
                        let c = &context.0;
                        seen = Some((c.Rip as usize, [c.Rbp as usize, c.Rax as usize, c.Rcx as usize, c.Rdx as usize, c.Rsi as usize, c.Rdi as usize]));
                    }
                    ResumeThread(thread);
                }
                CloseHandle(thread);
                seen
            };
            let Some((rip, regs)) = seen else { continue };
            LOOKS.fetch_add(1, Relaxed);
            if !(image..image + size).contains(&rip) {
                continue;
            }
            IN_IMAGE.fetch_add(1, Relaxed);
            if (lo..hi).contains(&rip) {
                INSIDE.fetch_add(1, Relaxed);
            }
            let Some((start, heap_size, gap_from)) = super::heap_span() else { continue };
            let mut any = false;
            for (r, &value) in regs.iter().enumerate() {
                if value >= gap_from && value < start + heap_size {
                    BUCKETS[r][((value - gap_from) >> 22).min(63)].fetch_add(1, Relaxed);
                    any = true;
                    let block = (value - gap_from) >> 18;
                    if let Ok(mut hot) = HOT_BLOCKS.lock() {
                        if let Some(entry) = hot.iter_mut().find(|e| e.0 == r && e.1 == block) {
                            entry.2 += 1;
                        } else if hot.len() < 512 {
                            hot.push((r, block, 1));
                        }
                    }
                }
            }
            if any {
                let at = rip - image;
                if let Ok(mut hot) = HOT.lock() {
                    if let Some(entry) = hot.iter_mut().find(|(a, _)| *a == at) {
                        entry.1 += 1;
                    } else if hot.len() < 512 {
                        hot.push((at, 1));
                    }
                }
            }
        }
    }

    fn list() -> Vec<u32> {
        let mut found = Vec::new();
        // SAFETY: plain queries over a snapshot of the process's threads.
        unsafe {
            let (me, pid) = (GetCurrentThreadId(), GetCurrentProcessId());
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot.is_null() || snapshot as isize == -1 {
                return found;
            }
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid && entry.th32ThreadID != me {
                    found.push(entry.th32ThreadID);
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        found
    }

    /// For the stats line: what was counted since the start.
    pub(super) fn text() -> Option<String> {
        if LOOKS.load(Relaxed) == 0 {
            return None;
        }
        let mut out = format!(
            "title read sample: {} looks, {} in the title's image, {} inside the loop",
            LOOKS.load(Relaxed),
            IN_IMAGE.load(Relaxed),
            INSIDE.load(Relaxed)
        );
        for (r, name) in REGS.iter().enumerate() {
            let buckets: Vec<String> =
                BUCKETS[r].iter().enumerate().filter(|(_, b)| b.load(Relaxed) > 0).map(|(i, b)| format!("{}-{} MiB {}", i * 4, i * 4 + 4, b.load(Relaxed))).collect();
            if !buckets.is_empty() {
                out += &format!("; {name} in the heap from R2's first byte [{}]", buckets.join(", "));
            }
        }
        if let Ok(hot) = HOT.lock() {
            let mut top = hot.clone();
            top.sort_by_key(|a| std::cmp::Reverse(a.1));
            let top: Vec<String> = top.iter().take(8).map(|(a, n)| format!("{a:#x} {n}")).collect();
            out += &format!("; rip (image offsets) with a register in the heap [{}]", top.join(", "));
        }
        if let Ok(hot) = HOT_BLOCKS.lock() {
            let mut top = hot.clone();
            top.sort_by_key(|a| std::cmp::Reverse(a.2));
            let top: Vec<String> = top.iter().take(12).map(|(r, b, n)| format!("{} {:.2} MiB {n}", REGS[*r], *b as f64 / 4.0)).collect();
            out += &format!("; blocks of 256 KiB from R2's first byte that registers pointed at [{}]", top.join(", "));
        }
        Some(out)
    }
}

/// The card's heap: its first byte, its size with the ordinary tail after it (the sampler wants the whole of R2 to R4) and R2's
/// first byte (the gap before it is PC memory), when placed.
fn heap_span() -> Option<(usize, usize, usize)> {
    arena().map(|a| (a.base, a.span, a.base - a.gap))
}

/// The buffer over R2's first byte and all that follows to the end of R4, whose tiles are the card's mapped heap (R2 and the
/// padding) and a device-local copy (the rest, refreshed by the write watch like any title buffer), when the title's buffer
/// `[start, start + len)` is that one and reaches past the mapped heap. The caller makes its card side of it.
pub(crate) fn mixed_card(start: u64, len: u64) -> Option<ID3D12Resource> {
    let a = arena()?;
    if a.tail == 0 || !ACTIVE.load(Relaxed) {
        return None;
    }
    let end = start.checked_add(len)?;
    ((start == (a.base - a.gap) as u64) && end > (a.base + a.size) as u64 && end <= (a.base + a.span) as u64).then(|| a.whole.clone())
}

/// Whether `buffer` is the heap's one buffer (R2's tiles are the card's mapped memory).
pub(crate) fn is_whole(buffer: &ID3D12Resource) -> bool {
    // By the pointer alone: `==` on two interfaces that are not one asks each for its `IUnknown` (two
    // `QueryInterface`s and two `Release`s through the runtime's layers), at every refresh of every other buffer.
    // A copy of `whole` is the one interface pointer.
    arena().is_some_and(|a| a.whole.as_raw() == buffer.as_raw())
}

/// The title address of the first byte of `buffer` that has memory on the card, if the bytes in front of it have none:
/// with a gap (level 2) the heap's one buffer is a reserved buffer whose first `gap` bytes are mapped to no tile
/// ([`map_in_hole`]), so what a copy puts there is dropped by the card and no shader can read it back. 0 for every
/// other buffer. The gap is the title's table ring (`r2gap`): the layer's CPU reads it in title memory, not in a copy.
pub(crate) fn untiled_below(buffer: &ID3D12Resource) -> usize {
    match arena() {
        Some(a) if a.gap != 0 && a.whole.as_raw() == buffer.as_raw() => a.base,
        _ => 0,
    }
}

/// Reads of a descriptor record (the title's table, through a handle) that lay in the card's memory: the layer's CPU stalls
/// 0.5 to 1.6 microseconds on each. Counted at the layer's record reads (`descriptor.rs`, `descriptor/host.rs`); with the
/// tables in the ring this stays 0, and a count says a table fell to the title's allocator.
static TABLE_READS: AtomicU64 = AtomicU64::new(0);
static TABLE_READS_PREV: AtomicU64 = AtomicU64::new(0);
/// Of them, the reads of a table the title's allocator made for a call of the ring that gave up.
static TABLE_READS_FELL: AtomicU64 = AtomicU64::new(0);
static TABLE_READS_FELL_PREV: AtomicU64 = AtomicU64::new(0);

/// A descriptor record is about to be read at `handle`: counts it if it is in the card's memory. Returns the handle.
#[inline]
pub(crate) fn seen(handle: u64) -> u64 {
    if ACTIVE.load(Relaxed) && segs().iter().any(|&(b, e)| handle >= b as u64 && handle < e as u64) {
        TABLE_READS.fetch_add(1, Relaxed);
        if victory_core::r2gap::fallen(handle as usize) {
            TABLE_READS_FELL.fetch_add(1, Relaxed);
        }
    }
    handle
}

/// Whether `[start, start + len)` lies inside the placed heap.
pub(crate) fn owns(start: u64, len: u64) -> bool {
    ACTIVE.load(Relaxed) && segs().iter().any(|&(b, e)| e > b && start >= b as u64 && start.saturating_add(len.max(1)) <= e as u64)
}

/// The heap's one buffer and the place in it of the `len` bytes at `address`, if they lie in the card's mapped memory
/// ([`owns`]): what a copy on the card reads them from. Every buffer or window of the title's over them is this buffer
/// at this place ([`place_for`]). `None` for an address of a piece (`crate::pieces`), which is its own buffer's.
pub(crate) fn source(address: u64, len: u64) -> Option<(&'static ID3D12Resource, u64)> {
    if !owns(address, len) || crate::pieces::holds(address, len) {
        return None;
    }
    let a = arena()?;
    Some((&a.whole, address - (a.base - a.gap) as u64))
}

/// A buffer or window over title memory `[start, start + len)` in the heap, placed in it: no copy of ours.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    // Level 2: also the one buffer that begins at R2's first byte and reaches into the card's memory (the title's heap
    // resource): the gap is PC memory the card never reads (tables), and what is there in the buffer is not mapped.
    let from_r2 = ACTIVE.load(Relaxed) && arena().is_some_and(|a| a.gap != 0 && start == (a.base - a.gap) as u64 && start + len > a.base as u64 && start + len <= (a.base + a.size) as u64);
    if !owns(start, len) && !from_r2 {
        return None;
    }
    let a = arena()?;
    // (With a gap the buffer starts at R2's first byte, in front of the mapping.)
    let bias = start - (a.base - a.gap) as u64;
    // SAFETY: a live buffer.
    let gpu = unsafe { a.whole.GetGPUVirtualAddress() } + bias;
    crate::inplace::counted(window, len);
    PLACED.fetch_add(1, Relaxed);
    crate::tally!("native_r2.placed_bytes", len);
    Some(Placed { buffer: a.whole.clone(), heap: a.heap.clone(), gpu, bias })
}

/// A list of card fills was closed, with `barriers` chunks moved to their read states (one barrier call).
pub(crate) fn card_list(barriers: u64) {
    CARD_LISTS.fetch_add(1, Relaxed);
    CARD_CHUNKS.fetch_add(barriers, Relaxed);
    crate::tally!("native_r2.card_fill_lists", barriers);
}

/// `made` fills or copies of `bytes` in all were done on the card out of the heap by one list, and `same` fills were
/// left out because the list made them already (`VICTORY_CARD_FILL_ONCE`).
pub(crate) fn card_filled_many(made: u64, bytes: u64, same: u64) {
    CARD_FILLS.fetch_add(made, Relaxed);
    CARD_BYTES.fetch_add(bytes, Relaxed);
    CARD_SAME.fetch_add(same, Relaxed);
    if made != 0 {
        static FILLED: crate::flight::Counter = crate::flight::Counter::new("native_r2.card_fill_bytes");
        FILLED.add_many(made, bytes);
    }
}

#[cfg(test)]
mod tests {
    /// The street save's sizes: the mapped heap is 32 MiB (R2 less the gap is under that), the rest of R2 to R4 is the tail, and
    /// the parts of a range outside the mapping are the gap's side and the tail's side.
    #[test]
    fn the_tail_is_what_the_mapped_heap_leaves() {
        let (all, gap, r2) = (182_452_224usize, 8 << 20, 28_311_552usize);
        let (bytes, tail) = super::layout(all, gap, Some(r2));
        assert_eq!(bytes, 32 << 20);
        assert_eq!(gap + bytes + tail, all);
        assert_eq!(super::layout(all, gap, None), (all - gap, 0));
        super::BASE.store(0x1000_0000 + gap, std::sync::atomic::Ordering::Relaxed);
        super::SIZE.store(bytes, std::sync::atomic::Ordering::Relaxed);
        super::ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        let first = 0x1000_0000;
        let end = first + all;
        let [below, above, none] = super::outside(first, all);
        assert_eq!(below, (first, gap));
        assert_eq!(above, (first + gap + bytes, end - (first + gap + bytes)));
        assert_eq!(none.1, 0);
        // Two mapped heaps: the parts outside are the gap, what lies between them and what lies after the second.
        let (b_at, b_len) = (first + gap + bytes + (8 << 20), 40usize << 20);
        super::BASE2.store(b_at, std::sync::atomic::Ordering::Relaxed);
        super::SIZE2.store(b_len, std::sync::atomic::Ordering::Relaxed);
        let [p0, p1, p2] = super::outside(first, all);
        assert_eq!(p0, (first, gap));
        assert_eq!(p1, (first + gap + bytes, 8 << 20));
        assert_eq!(p2, (b_at + b_len, end - (b_at + b_len)));
        assert!(super::owns(b_at as u64, 4096) && !super::owns((b_at - 4096) as u64, 8192));
        super::BASE2.store(0, std::sync::atomic::Ordering::Relaxed);
        super::SIZE2.store(0, std::sync::atomic::Ordering::Relaxed);
        // A range inside the tail is wholly outside, one inside the mapping wholly in.
        assert!(!super::owns_range(first + gap + bytes, 4096));
        assert!(super::owns_range(first + gap + 4096, 4096));
        super::ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// The streaming copy puts every byte where the plain one does, for lengths that are not whole lines.
    #[test]
    fn streamed_lines_copy_what_a_plain_copy_does() {
        let src: Vec<u8> = (0..4096u32).map(|i| (i * 7 + 3) as u8).collect();
        let at = src.as_ptr().align_offset(64);
        let mut dst = vec![0u8; 1024];
        // SAFETY: both buffers are big enough; `at` makes the source 64-aligned; sse4.1 is on every x86-64-v2 CPU.
        unsafe { super::stream_lines(dst.as_mut_ptr(), src.as_ptr().add(at), 16) };
        assert_eq!(&dst[..], &src[at..at + 1024]);
    }
}
