//! The memory census (`VICTORY_MEM_CENSUS=1`, off, read once; findings, claude/ram-32): one switch that makes the
//! stats lines say where the process's memory is and who holds it, in a release-like build. It changes no behaviour. What it
//! costs when on: a mask and two counters at each instrumented CPU read of a host copy, a stamp on each bind of a host pipeline,
//! a walk of the address space on a thread of its own every 60 s (about 0.5 s, low priority), and a table of the live
//! allocations of 1 MiB and more (with the call stack) in the global allocator wrapper [`Watch`].
//!
//! Lines (target `victory_gpu::memcensus`): "host copies by kind" (who reads the CPU side of a copy, after how long),
//! "host copies read by site", "host pipelines idle", "address space walk" (by kind, by maker, the driver's), "large heap
//! allocations by stack" and "process" (process counters read through mimalloc).
//! CPU read counts cover only the sites below; other CPU readers and GPU use are not counted.

use crate::flight::dispatch;
use std::alloc::{GlobalAlloc, Layout};
use std::collections::HashMap;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::ID3DDestructionNotifier;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

/// Whether the census is on.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEM_CENSUS").is_some_and(|v| v == "1"))
}

/// Instrumented places the CPU reads the CPU side of a host copy (see `Shadow::note_read`).
pub(crate) const SITES: [&str; 12] = [
    "verify (title against copy, whole range)",
    "ranges to scan (find_all)",
    "snapshot taken",
    "copy back, differing pieces",
    "copy back, bytes read",
    "differing (scan)",
    "sample compare",
    "refresh compare",
    "landing, first difference",
    "landing, merge",
    "landing, piece",
    "card held (diagnostic read)",
];
static READ_CALLS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
static READ_BYTES: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
static READ_BIG: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

/// One read of `n` bytes of a copy's CPU side at `site`.
pub(crate) fn read(site: usize, n: usize, big: bool) {
    READ_CALLS[site].fetch_add(1, Relaxed);
    READ_BYTES[site].fetch_add(n as u64, Relaxed);
    if big {
        READ_BIG[site].fetch_add(n as u64, Relaxed);
    }
}

/// Seconds since the first call.
pub(crate) fn seconds() -> u32 {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_secs() as u32
}

/// The host pipelines' last-bind stamps (seconds): one per pipeline made.
static STAMPS: Mutex<Vec<std::sync::Arc<AtomicU32>>> = Mutex::new(Vec::new());

/// A stamp for a host pipeline just made (None with the census off).
pub(crate) fn stamp() -> Option<std::sync::Arc<AtomicU32>> {
    if !on() {
        return None;
    }
    let s = std::sync::Arc::new(AtomicU32::new(seconds()));
    STAMPS.lock().unwrap_or_else(|e| e.into_inner()).push(s.clone());
    Some(s)
}

/// Who made a buffer of ours the CPU maps: heap kind and the place that asked.
type Maker = (&'static str, &'static Location<'static>);

/// What is remembered of one allocation base: who holds it now.
#[derive(Clone, Copy)]
struct Held {
    /// The last maker found in it.
    maker: Maker,
    /// Buffers in it still alive. At 0 the walk does not name it ours: the address may hold anything by
    /// then (the driver's own blocks, a heap of the runtime's).
    live: u32,
}

/// What one maker made since the start. Counted by maker and not by base: a base is used by several
/// makers over a run, and crediting its whole history to the last one gave one of them 1,790 MB
/// "made" where it had uploaded some 15 (19/12).
#[derive(Clone, Default)]
struct Tally {
    bases: std::collections::HashSet<usize>,
    buffers: u64,
    bytes: u64,
}

#[derive(Clone, Default)]
struct Makers {
    held: HashMap<usize, Held>,
    made: HashMap<Maker, Tally>,
}

/// Locked for map operations only, never across a call into the driver: a destruction callback
/// ([`gone`]) takes it inside a `Release`.
static MAKERS: Mutex<Option<Makers>> = Mutex::new(None);

/// A buffer of `size` bytes made by `at` is mapped at `data`: the allocation it lies in carries that name
/// while the buffer lives. Without the end of it a base once mapped by a buffer of ours kept the name for
/// the run, whatever lay there later (19/12: 537 MB under a maker whose live buffers were 64 KiB). The
/// same holds for a piece of a pool block, a buffer object of its own each time it is taken; a block the
/// pool keeps with no piece taken is therefore not named (the pools' own line counts those).
pub(crate) fn mapped_buffer(heap: &'static str, at: &'static Location<'static>, data: *const u8, size: u64, buffer: &ID3D12Resource) {
    if on() {
        track(heap, at, data, size, buffer);
    }
}

/// [`mapped_buffer`] with the census known to be on.
fn track(heap: &'static str, at: &'static Location<'static>, data: *const u8, size: u64, buffer: &ID3D12Resource) {
    let Some(base) = note_made(heap, at, data, size) else { return };
    // A buffer that cannot tell of its end keeps its name for the run.
    let Ok(notifier) = buffer.cast::<ID3DDestructionNotifier>() else { return };
    // SAFETY: the callback is a function of the image and its argument is a number, not a pointer it
    // reads through, so both outlive the buffer.
    let _ = unsafe { notifier.RegisterDestructionCallback(Some(gone), base as *const core::ffi::c_void) };
}

/// The destruction callback of [`track`]: `base` is the allocation base as a number. Called inside the
/// buffer's last `Release`, on the releasing thread; it calls nothing of the driver's.
unsafe extern "system" fn gone(base: *mut core::ffi::c_void) {
    let mut all = MAKERS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(held) = all.as_mut().and_then(|all| all.held.get_mut(&(base as usize))) {
        held.live = held.live.saturating_sub(1);
    }
}

/// Counts a buffer at `data` under the allocation it lies in and under its maker; that allocation's base.
fn note_made(heap: &'static str, at: &'static Location<'static>, data: *const u8, size: u64) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    if data.is_null() {
        return None;
    }
    // SAFETY: plain data filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer; any address may be asked.
    if unsafe { VirtualQuery(data.cast(), &mut m, size_of_val(&m)) } == 0 {
        return None;
    }
    let base = m.AllocationBase as usize;
    let maker = (heap, at);
    let mut all = MAKERS.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(Makers::default);
    let held = all.held.entry(base).or_insert(Held { maker, live: 0 });
    held.maker = maker;
    held.live += 1;
    let tally = all.made.entry(maker).or_default();
    tally.bases.insert(base);
    tally.buffers += 1;
    tally.bytes += size;
    Some(base)
}

/// What the binary registers: process counters read through mimalloc, as text.
static HEAP_PROBE: OnceLock<fn() -> String> = OnceLock::new();
/// Optional, read-only lookup into mimalloc's registered page map, not proof of a live allocation.
static HEAP_REGION_PROBE: OnceLock<fn(usize) -> bool> = OnceLock::new();

/// The binary gives the function that reads its process's counters.
pub fn set_heap_probe(f: fn() -> String) {
    let _ = HEAP_PROBE.set(f);
}

/// Lightweight allocator accounting, independent of hot-path census flags.
pub(crate) fn heap_sample() -> Option<String> {
    HEAP_PROBE.get().map(|probe| probe())
}

/// Registered by the binary using mimalloc; a positive identifies a page, never an entire reservation.
pub fn set_heap_region_probe(f: fn(usize) -> bool) {
    if on() {
        let _ = HEAP_REGION_PROBE.set(f);
    }
}

// ---- the allocator wrapper: live allocations of 1 MiB and more, with their call stacks.

const LARGE: usize = 1 << 20;
const SLOTS: usize = 512;
const FRAMES: usize = 8;
#[derive(Clone, Copy)]
struct Slot {
    ptr: usize,
    size: usize,
    frames: [usize; FRAMES],
}
impl Slot {
    const EMPTY: Self = Self { ptr: 0, size: 0, frames: [0; FRAMES] };
}
static LIVE: Mutex<[Slot; SLOTS]> = Mutex::new([Slot::EMPTY; SLOTS]);
static LIVE_ON: AtomicBool = AtomicBool::new(false);
static LIVE_LOST: AtomicU64 = AtomicU64::new(0);

/// The global allocator, wrapped: allocations and frees of 64 KiB and more are counted a thread for the
/// flight recorder's long spans ([`crate::flight::dispatch`]; thread-local, no lock), and with the census on
/// allocations of 1 MiB and more are listed with where they were made.
pub struct Watch<A>(pub A);

/// A large allocation of `size` bytes was made at `ptr` (not null).
#[inline]
fn counted(ptr: *mut u8, size: usize) {
    if size >= dispatch::LARGE && !ptr.is_null() {
        dispatch::made(size);
    }
}

/// Called by the binary at start: turns the table on when the census is.
pub fn start() {
    if on() {
        LIVE_ON.store(true, Relaxed);
    }
}

fn note(ptr: *mut u8, size: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    if ptr.is_null() {
        return;
    }
    let mut frames = [std::ptr::null_mut::<core::ffi::c_void>(); FRAMES];
    // SAFETY: a buffer of FRAMES entries, our own thread's stack.
    unsafe { RtlCaptureStackBackTrace(2, FRAMES as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let Ok(mut live) = LIVE.try_lock() else {
        LIVE_LOST.fetch_add(1, Relaxed);
        return;
    };
    if !insert_slot(&mut *live, Slot { ptr: ptr as usize, size, frames: frames.map(|f| f as usize) }) {
        LIVE_LOST.fetch_add(1, Relaxed);
    }
}

fn insert_slot(live: &mut [Slot], value: Slot) -> bool {
    // A zero pointer with nonzero size reserves a slot during realloc.
    let Some(slot) = live.iter_mut().find(|s| s.size == 0) else { return false };
    *slot = value;
    true
}

fn forget(ptr: *mut u8) {
    if let Ok(mut live) = LIVE.lock()
        && let Some(slot) = live.iter_mut().find(|s| s.ptr == ptr as usize)
    {
        *slot = Slot::EMPTY;
    }
}

/// Hide the old address while it is still ours. Reserve its table slot until
/// the allocator returns, so failure restores its original stack even if
/// concurrent allocations fill the table. Do not hold a lock over realloc.
fn tracked_realloc(table: &Mutex<[Slot]>, ptr: *mut u8, run: impl FnOnce() -> *mut u8) -> *mut u8 {
    let reserved = table.lock().ok().and_then(|mut live| {
        let (index, slot) = live.iter_mut().enumerate().find(|(_, s)| s.ptr == ptr as usize)?;
        let old = *slot;
        slot.ptr = 0;
        Some((index, old))
    });
    let p = run();
    if let Some((index, old)) = reserved {
        // No other allocation can claim this slot while its size is nonzero.
        let mut live = table.lock().unwrap_or_else(|e| e.into_inner());
        live[index] = if p.is_null() { old } else { Slot::EMPTY };
    }
    p
}

// SAFETY: every call is forwarded to the wrapped allocator with the same arguments; the table is only a side record.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Watch<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller's.
        let p = unsafe { self.0.alloc(layout) };
        counted(p, layout.size());
        if layout.size() >= LARGE && LIVE_ON.load(Relaxed) {
            note(p, layout.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller's.
        let p = unsafe { self.0.alloc_zeroed(layout) };
        counted(p, layout.size());
        if layout.size() >= LARGE && LIVE_ON.load(Relaxed) {
            note(p, layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() >= LARGE && LIVE_ON.load(Relaxed) {
            forget(ptr);
        }
        if layout.size() >= dispatch::LARGE {
            dispatch::freed(layout.size());
        }
        // SAFETY: as the caller's.
        unsafe { self.0.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let old_large = layout.size() >= LARGE && LIVE_ON.load(Relaxed);
        // SAFETY: as the caller's; invoked exactly once in either branch.
        let run = || unsafe { self.0.realloc(ptr, layout, new) };
        let p = if old_large { tracked_realloc(&LIVE, ptr, run) } else { run() };
        // (Counted as a free of the old and an allocation of the new, moved or not.)
        if !p.is_null() && layout.size() >= dispatch::LARGE {
            dispatch::freed(layout.size());
        }
        counted(p, new);
        if !p.is_null() && new >= LARGE && LIVE_ON.load(Relaxed) {
            note(p, new);
        }
        p
    }
}

fn large_lines() -> Vec<String> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // SAFETY: the calling process's own module.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let live: Vec<Slot> = LIVE.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|s| s.ptr != 0).copied().collect();
    let total: usize = live.iter().map(|s| s.size).sum();
    let mut groups: HashMap<[usize; 4], (usize, usize)> = HashMap::new();
    for s in &live {
        let key = [s.frames[0], s.frames[1], s.frames[2], s.frames[3]];
        let g = groups.entry(key).or_default();
        g.0 += 1;
        g.1 += s.size;
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g.1.1));
    let text: Vec<String> = groups
        .iter()
        .take(14)
        .map(|(k, (n, bytes))| {
            let rva: Vec<String> = k.iter().map(|&a| format!("{:x}", a.wrapping_sub(base))).collect();
            format!("{} MB in {n}: victory.exe+{}", bytes >> 20, rva.join(" +"))
        })
        .collect();
    vec![format!(
        "large heap allocations by stack (1 MiB and more, {} live, {} MB; {} not listed): {}",
        live.len(),
        total >> 20,
        LIVE_LOST.load(Relaxed),
        text.join("; ")
    )]
}

// ---- the walk of the address space.

static WALKING: AtomicBool = AtomicBool::new(false);
static LAST_WALK: AtomicUsize = AtomicUsize::new(0);
/// Committed bytes of 1 GiB private reservations and valid bytes in their untracked group at the last walk.
/// Allocation size alone does not identify the owner or prove pipeline memory.
pub(crate) static RESERVATION: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

// These are after-the-fact snapshots: VirtualQuery has no allocator call stack.
type Region = (usize, usize, usize, bool, u32, u32);

#[derive(Clone, Copy, Default)]
struct Alloc {
    whole: usize,
    committed: usize,
    first: usize,
    kind: u32,
    wc: bool,
    /// The protection of the first committed region.
    protect: u32,
    committed_spans: usize,
    reserved_spans: usize,
    private_committed_spans: usize,
    other_committed_spans: usize,
}

fn allocations_by_base(regions: &[Region]) -> HashMap<usize, Alloc> {
    use windows_sys::Win32::System::Memory::{MEM_PRIVATE, PAGE_WRITECOMBINE};
    let mut allocs: HashMap<usize, Alloc> = HashMap::new();
    for &(base, start, bytes, is_committed, kind, protect) in regions {
        let a = allocs.entry(base).or_insert(Alloc { kind, ..Alloc::default() });
        a.whole += bytes;
        if is_committed {
            if a.first == 0 {
                a.first = start;
                a.protect = protect;
            }
            a.committed += bytes;
            a.committed_spans += 1;
            if kind == MEM_PRIVATE {
                a.private_committed_spans += 1;
            } else {
                a.other_committed_spans += 1;
            }
            a.wc |= protect & PAGE_WRITECOMBINE != 0;
        } else {
            a.reserved_spans += 1;
        }
    }
    allocs
}

fn one_gib_private_candidate(a: &Alloc) -> bool {
    // Without committed pages the VAD's Type is unknown. Keep reserve-only
    // candidates to avoid mistaking a full MEM_DECOMMIT for a release.
    a.whole == 1 << 30 && a.other_committed_spans == 0 && (a.private_committed_spans > 0 || a.committed == 0)
}

#[derive(Clone, Copy)]
struct ReservationSample {
    committed: u64,
    valid: u64,
    committed_spans: usize,
    reserved_spans: usize,
    private_type_confirmed: bool,
    maker_recorded: bool,
}

#[derive(Default)]
struct ReservationHistory {
    walk: u64,
    previous: HashMap<usize, (u64, u64, ReservationSample)>, // first walk, sightings, prior values
}

/// Address-space snapshots, not allocation events. The same base can be
/// released and reused between walks; a maker record is not an owner claim.
fn reservation_lifetime_lines(history: &mut ReservationHistory, samples: &[(usize, ReservationSample)]) -> Vec<String> {
    history.walk += 1;
    let mut previous = std::mem::take(&mut history.previous);
    let mut lines = Vec::with_capacity(samples.len() + previous.len() + 1);
    let mut confirmed_private = 0usize;
    let mut maker_seen = 0usize;
    for &(base, now) in samples {
        confirmed_private += usize::from(now.private_type_confirmed);
        maker_seen += usize::from(now.maker_recorded);
        let (first_walk, consecutive, delta) = if let Some((first, count, old)) = previous.remove(&base) {
            (first, count + 1, Some(now.committed as i128 - old.committed as i128))
        } else {
            (history.walk, 1, None)
        };
        history.previous.insert(base, (first_walk, consecutive, now));
        lines.push(format!(
            "address space walk, 1 GiB reservation observation at {base:#x}: committed {} MiB, valid {} MiB, {} committed spans, {} reserved spans; Type=MEM_PRIVATE confirmed by committed page: {}; maker mapping recorded at base: {} (may be stale, not owner); first observed walk {first_walk}, same base in {consecutive} consecutive walks, commit delta {} (not origin stack or proof of release; base reuse possible)",
            now.committed >> 20,
            now.valid >> 20,
            now.committed_spans,
            now.reserved_spans,
            now.private_type_confirmed,
            now.maker_recorded,
            delta.map_or_else(|| "not observed".to_string(), |d| format!("{d:+} bytes")),
        ));
    }
    for (base, _) in previous {
        lines.push(format!(
            "address space walk, 1 GiB reservation base {base:#x} not observed in walk {} (release NOT proven: size/type/address could have changed; no native stack)",
            history.walk
        ));
    }
    lines.insert(
        0,
        format!(
            "address space walk, 1 GiB reservation observations walk {}: {} candidates, {confirmed_private} with committed MEM_PRIVATE evidence, {maker_seen} with recorded mapped buffers (not whole-reservation owners); origin stacks unavailable from VirtualQuery",
            history.walk,
            samples.len()
        ),
    );
    lines
}

/// Per holder: valid bytes, valid bytes divided by max(ShareCount, 1), and valid bytes with ShareCount 0.
/// ShareCount is the number of sharing processes, capped at 7; the weighted value is not unique physical memory.
type Valid = (u64, f64, u64);

fn credit_reservation(by_base: &mut HashMap<usize, Valid>, base: usize, bytes: u64, share: usize) {
    let entry = by_base.entry(base).or_default();
    entry.0 += bytes;
    entry.1 += bytes as f64 / share.max(1) as f64;
    if share == 0 {
        entry.2 += bytes;
    }
}

fn resident(
    asked: &mut Vec<[usize; 2]>,
    stands: &mut Vec<(usize, u64, Option<usize>)>,
    valid: &mut HashMap<usize, Valid>,
    reservations: &mut HashMap<usize, Valid>,
) {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: our own process; entries of two words each, as the call fills them in.
    let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } != 0;
    if ok {
        for (a, &(key, bytes, reservation)) in asked.iter().zip(stands.iter()) {
            if a[1] & 1 != 0 {
                let share = (a[1] >> 1) & 7;
                let e = valid.entry(key).or_default();
                e.0 += bytes;
                e.1 += bytes as f64 / share.max(1) as f64;
                if share == 0 {
                    e.2 += bytes;
                }
                if let Some(base) = reservation {
                    credit_reservation(reservations, base, bytes, share);
                }
            }
        }
    }
    asked.clear();
    stands.clear();
}

fn mapped_name(at: usize) -> String {
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut buf = [0u16; 512];
    // SAFETY: a buffer of 512 units for the name.
    let n = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), at as *const _, buf.as_mut_ptr(), 512) } as usize;
    if n == 0 {
        return String::new();
    }
    let s = String::from_utf16_lossy(&buf[..n]);
    s.rsplit('\\').next().unwrap_or("").to_string()
}

/// At most 16 evenly spaced probes across committed private spans, including gaps between spans.
/// A positive means mimalloc registered that page, not that its contents are still allocated.
fn probe_committed_regions(spans: &[(usize, usize)], mut is_heap_page: impl FnMut(usize) -> bool) -> (usize, usize) {
    const MOST: usize = 16;
    let total: usize = spans.iter().map(|&(_, bytes)| bytes).sum();
    let count = MOST.min(total);
    if count == 0 {
        return (0, 0);
    }
    let (mut seen, mut hits, mut passed) = (0usize, 0usize, 0usize);
    for &(start, bytes) in spans {
        let end = passed + bytes;
        while seen < count {
            // The only callers probe 1 GiB reservations; use u64 to avoid 32-bit multiplication overflow.
            let offset = (total as u64 * (2 * seen + 1) as u64 / (2 * count) as u64) as usize;
            if offset >= end {
                break;
            }
            if is_heap_page(start + offset - passed) {
                hits += 1;
            }
            seen += 1;
        }
        passed = end;
    }
    (hits, seen)
}

/// The group an allocation is counted under. `name` is the mapped file's (empty for a section of the
/// paging file, or not a mapping), `maker` who has a live buffer at its base. A mapped file is named
/// wherever it lies: our own allocations lie below 1 TiB on this PC too, so the address says nothing
/// of the owner.
fn label(a: &Alloc, base: usize, name: &str, maker: Option<Maker>) -> String {
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_MAPPED};
    if a.kind == MEM_IMAGE {
        "programs and libraries".to_string()
    } else if a.kind == MEM_MAPPED {
        if !name.is_empty() {
            format!("mapped file {name}")
        } else if base >= 1 << 40 {
            format!("mapped, no file, host address, {} MB", a.whole >> 20)
        } else if a.whole >= 1 << 30 {
            // Too large to leave unknown: where it lies and how it was mapped, to match against the log's
            // own lines of reservations and views.
            format!(
                "mapped view below 1 TiB, no file, {} MB at {base:#x}, protection {:#x} (owner not identified)",
                a.whole >> 20,
                a.protect
            )
        } else {
            "mapped views below 1 TiB, no file (owner not identified)".to_string()
        }
    } else if let Some((heap, at)) = maker {
        let bar = heap.starts_with("card, mapped");
        format!(
            "ours, {}{} at {}:{}",
            heap,
            if bar { " (card memory through the BAR, not RAM)" } else { "" },
            at.file().rsplit(['/', '\\']).next().unwrap_or(""),
            at.line()
        )
    } else if a.wc {
        format!("write-combined, no maker (owner not identified), {:.0} MB blocks", a.whole as f64 / (1 << 20) as f64)
    } else if a.whole == 0xfd_0000 {
        "private, 15.8 MiB allocations (owner not identified)".to_string()
    } else if a.whole == 1 << 30 {
        "private, 1 GiB reservation (owner not identified)".to_string()
    } else {
        format!("private, no maker (title heaps or untracked), {} MiB class", a.whole.next_power_of_two() >> 20)
    }
}

/// The walk. Allocation = one VirtualAlloc or one mapped view. Groups: (class, label). Valid = the page table says the page
/// is mapped in the process; for card memory the CPU maps (resizable BAR) that bit is also set, so the makers say which.
fn walk() -> Vec<String> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    const STEP: usize = 64 << 10;
    let began = std::time::Instant::now();
    // allocation base, region start, bytes, committed, type, protect
    let mut regions: Vec<Region> = Vec::new();
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State != MEM_FREE {
            regions.push((m.AllocationBase as usize, m.BaseAddress as usize, m.RegionSize, m.State == MEM_COMMIT, m.Type, m.Protect));
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    // Per allocation: whole size (reserved too), commit, first address, type and span counts.
    let allocs = allocations_by_base(&regions);
    // Class of an allocation: a group key and its label.
    let makers = MAKERS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let mut labels: Vec<String> = Vec::new();
    let mut label_of: HashMap<String, usize> = HashMap::new();
    let mut key_of: HashMap<usize, usize> = HashMap::new();
    for (&base, a) in &allocs {
        if a.committed == 0 {
            continue;
        }
        let name = if a.kind == MEM_MAPPED { mapped_name(a.first) } else { String::new() };
        let maker = makers.held.get(&base).filter(|m| m.live > 0).map(|m| m.maker);
        let label = label(a, base, &name, maker);
        let i = *label_of.entry(label.clone()).or_insert_with(|| {
            labels.push(label);
            labels.len() - 1
        });
        key_of.insert(base, i);
    }
    // Committed and valid by label (one page of 64 KiB asked, standing for 64 KiB).
    let mut committed: HashMap<usize, (u64, u64)> = HashMap::new(); // label -> (allocations, committed)
    let mut valid: HashMap<usize, Valid> = HashMap::new();
    let mut asked: Vec<[usize; 2]> = Vec::with_capacity(4096);
    let mut stands: Vec<(usize, u64, Option<usize>)> = Vec::with_capacity(4096);
    // Attribution remains unknown, but per-allocation deltas can distinguish
    // growth and retirement instead of assigning the entire driver group to PSOs.
    let mut reservation_valid: HashMap<usize, Valid> = HashMap::new();
    let mut reservation_commit: HashMap<usize, u64> = HashMap::new();
    let heap_region_probe = HEAP_REGION_PROBE.get().copied();
    let mut reservation_spans: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    let mut res_c = 0u64;
    let mut seen_alloc: std::collections::HashSet<usize> = Default::default();
    for r in regions.iter().filter(|r| r.3) {
        let Some(&k) = key_of.get(&r.0) else { continue };
        let e = committed.entry(k).or_default();
        if seen_alloc.insert(r.0) {
            e.0 += 1;
        }
        e.1 += r.2 as u64;
        let reservation = r.4 != MEM_MAPPED && r.4 != MEM_IMAGE && allocs[&r.0].whole == 1 << 30;
        if reservation {
            res_c += r.2 as u64;
            *reservation_commit.entry(r.0).or_default() += r.2 as u64;
            if heap_region_probe.is_some() && r.4 == MEM_PRIVATE {
                reservation_spans.entry(r.0).or_default().push((r.1, r.2));
            }
        }
        let mut off = 0;
        while off < r.2 {
            asked.push([r.1 + off, 0]);
            stands.push((k, STEP.min(r.2 - off) as u64, reservation.then_some(r.0)));
            if asked.len() == 4096 {
                resident(&mut asked, &mut stands, &mut valid, &mut reservation_valid);
            }
            off += STEP;
        }
    }
    if !asked.is_empty() {
        resident(&mut asked, &mut stands, &mut valid, &mut reservation_valid);
    }
    // The 1 GiB reservations' valid bytes: asked again by label.
    let reservation_label: Vec<usize> =
        labels.iter().enumerate().filter(|(_, l)| l.starts_with("private, 1 GiB reservation")).map(|(i, _)| i).collect();
    let res_v: u64 = reservation_label.iter().map(|i| valid.get(i).map_or(0, |v| v.0)).sum();
    RESERVATION[0].store(res_c, Relaxed);
    RESERVATION[1].store(res_v, Relaxed);
    let mut order: Vec<usize> = committed.keys().copied().collect();
    order.sort_by_key(|k| std::cmp::Reverse(committed[k].1));
    let (mut tc, mut tv) = (0u64, 0u64);
    let rows: Vec<String> = order
        .iter()
        .map(|k| {
            let (n, c) = committed[k];
            let v = valid.get(k).copied().unwrap_or_default();
            tc += c;
            tv += v.0;
            format!("{} MB committed, {} MB valid, {} MB valid / max(ShareCount, 1), {} MB valid with share count 0, {n} allocations: {}", c >> 20, v.0 >> 20, v.1 as u64 >> 20, v.2 >> 20, labels[*k])
        })
        .collect();
    let mut lines = vec![format!(
        "address space walk ({} regions, {} ms): {} MB committed, {} MB valid in all; holder weights divide valid bytes by max(ShareCount, 1), where ShareCount counts sharing processes, capped at 7; weighting does not deduplicate physical memory; \"valid\" also includes card memory mapped through the BAR, so compare with the private working set of the capture",
        regions.len(),
        began.elapsed().as_millis(),
        tc >> 20,
        tv >> 20
    )];
    for chunk in rows.chunks(8) {
        lines.push(format!("address space walk, by holder: {}", chunk.join("; ")));
    }
    // Addresses are diagnostics in the private capture log only; no title
    // allocation address or driver identity is embedded in source or artifacts.
    let mut reservation_rows: Vec<_> = reservation_commit.into_iter().collect();
    reservation_rows.sort_unstable_by_key(|&(base, _)| base);
    for (base, bytes) in reservation_rows {
        let (valid, weighted, unshared) = reservation_valid.get(&base).copied().unwrap_or_default();
        let page_note = if let (Some(probe), Some(spans)) = (heap_region_probe, reservation_spans.get(&base)) {
            let (hits, checked) = probe_committed_regions(spans, probe);
            if hits == 0 {
                format!("; mimalloc page not identified in {checked} committed-page probes (does not exclude mimalloc)")
            } else {
                format!("; mimalloc page identified in {hits}/{checked} committed-page probes (not a live-block or whole-reservation claim)")
            }
        } else {
            String::new()
        };
        lines.push(format!(
            "address space walk, private 1 GiB reservation at {base:#x}: {} MB committed, {} MB valid, {} MB valid / max(ShareCount,1), {} MB valid with share count 0; owner unknown (not proof of reclaim){page_note}",
            bytes >> 20,
            valid >> 20,
            weighted as u64 >> 20,
            unshared >> 20
        ));
    }
    // Also retain reserve-only 1 GiB candidates: their Type cannot be inferred,
    // but a full decommit must not become a claimed release.
    let mut observations: Vec<(usize, ReservationSample)> = allocs
        .iter()
        .filter(|(_, a)| one_gib_private_candidate(a))
        .map(|(&base, a)| {
            let v = reservation_valid.get(&base).copied().unwrap_or_default();
            (
                base,
                ReservationSample {
                    committed: a.committed as u64,
                    valid: v.0,
                    committed_spans: a.committed_spans,
                    reserved_spans: a.reserved_spans,
                    private_type_confirmed: a.private_committed_spans > 0,
                    maker_recorded: makers.held.get(&base).is_some_and(|m| m.live > 0),
                },
            )
        })
        .collect();
    observations.sort_unstable_by_key(|&(base, _)| base);
    static HISTORY: OnceLock<Mutex<ReservationHistory>> = OnceLock::new();
    let history = HISTORY.get_or_init(|| Mutex::new(ReservationHistory::default()));
    lines.extend(reservation_lifetime_lines(&mut history.lock().unwrap_or_else(|e| e.into_inner()), &observations));
    // The makers' own tally: buffers made against what is committed.
    let mut mk: Vec<_> = makers.made.iter().collect();
    mk.sort_by_key(|m| std::cmp::Reverse(m.1.bytes));
    let text: Vec<String> = mk
        .iter()
        .take(16)
        .map(|((h, at), t)| {
            format!("{h} at {}:{}: {} allocations, {} buffers, {} MB made in them", at.file().rsplit(['/', '\\']).next().unwrap_or(""), at.line(), t.bases.len(), t.buffers, t.bytes >> 20)
        })
        .collect();
    lines.push(format!("address space walk, makers (made since the start): {}", text.join("; ")));
    lines
}

/// Once a second, from the stats line: the census lines. `frames` is the frames since the last call.
pub(crate) fn tick(frames: f64) {
    if !on() {
        return;
    }
    for line in crate::shadow::census_lines() {
        tracing::info!("memory census, {line}");
    }
    let calls: Vec<String> = (0..SITES.len())
        .filter_map(|i| {
            let (c, b, big) = (READ_CALLS[i].swap(0, Relaxed), READ_BYTES[i].swap(0, Relaxed), READ_BIG[i].swap(0, Relaxed));
            (c > 0).then(|| format!("{}: {:.0} reads, {:.2} MB a frame, of them {:.2} MB in copies of 64 MiB and more", SITES[i], c as f64 / frames, b as f64 / frames / 1e6, big as f64 / frames / 1e6))
        })
        .collect();
    tracing::info!("memory census, CPU reads of host copies' CPU sides recorded per frame: {}", calls.join("; "));
    // Host pipelines idle.
    {
        let now = seconds();
        let mut stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
        stamps.retain(|s| std::sync::Arc::strong_count(s) > 1);
        let idle = |sec: u32| stamps.iter().filter(|s| now.saturating_sub(s.load(Relaxed)) > sec).count();
        let (c, v) = (RESERVATION[0].load(Relaxed), RESERVATION[1].load(Relaxed));
        tracing::info!(
            "memory census, host pipelines idle: {} alive, {} unbound for over 60 s, {} over 300 s, {} over 900 s; the 1 GiB private reservations hold {} MB committed, their untracked group {} MB valid at the last walk ({:.2} MB valid / live pipelines, ratio only; ownership not identified)",
            stamps.len(),
            idle(60),
            idle(300),
            idle(900),
            c >> 20,
            v >> 20,
            v as f64 / (1 << 20) as f64 / stamps.len().max(1) as f64
        );
    }
    for line in large_lines() {
        tracing::info!("memory census, {line}");
    }
    if let Some(f) = HEAP_PROBE.get() {
        tracing::info!("memory census, process: {}", f());
    }
    let at = seconds() as usize;
    if at >= 20 && at >= LAST_WALK.load(Relaxed) + 60 && !WALKING.swap(true, Relaxed) {
        LAST_WALK.store(at, Relaxed);
        let _ = std::thread::Builder::new().name("victory-mem-census".into()).spawn(|| {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
            // SAFETY: the calling thread's own priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
            for line in walk() {
                tracing::info!("memory census, {line}");
            }
            WALKING.store(false, Relaxed);
        });
    }
}

#[cfg(test)]
mod reservation_tests {
    use super::*;

    #[test]
    fn realloc_attribution_does_not_remove_reused_address() {
        let old = Slot { ptr: 0x1000, size: LARGE, frames: [1; FRAMES] };
        let other = Slot { ptr: old.ptr, size: 2 * LARGE, frames: [2; FRAMES] };
        let table = Mutex::new([old, Slot::EMPTY]);
        let moved = 0x2000 as *mut u8;
        let p = tracked_realloc(&table, old.ptr as *mut u8, || {
            // Model an inner allocator which moves the block and lets another
            // allocation claim the old address before returning to its caller.
            let mut live = table.lock().unwrap();
            assert_eq!(live[0].ptr, 0);
            assert!(insert_slot(&mut *live, other));
            moved
        });
        assert_eq!(p, moved);
        let mut live = table.lock().unwrap();
        assert!(insert_slot(&mut *live, Slot { ptr: p as usize, size: 3 * LARGE, frames: [3; FRAMES] }));
        assert_eq!(live[0].ptr, moved as usize);
        assert_eq!((live[1].ptr, live[1].size, live[1].frames), (other.ptr, other.size, other.frames));
    }

    #[test]
    fn failed_realloc_restores_original_slot_even_with_full_table() {
        let old = Slot { ptr: 0x1000, size: LARGE, frames: [7; FRAMES] };
        let other = Slot { ptr: 0x2000, size: 2 * LARGE, frames: [8; FRAMES] };
        let table = Mutex::new([old, Slot::EMPTY]);
        let p = tracked_realloc(&table, old.ptr as *mut u8, || {
            let mut live = table.lock().unwrap();
            assert_eq!(live[0].ptr, 0);
            assert!(insert_slot(&mut *live, other));
            assert!(!insert_slot(&mut *live, other));
            std::ptr::null_mut()
        });
        assert!(p.is_null());
        let live = table.lock().unwrap();
        assert_eq!((live[0].ptr, live[0].size, live[0].frames), (old.ptr, old.size, old.frames));
        assert_eq!((live[1].ptr, live[1].size, live[1].frames), (other.ptr, other.size, other.frames));
    }

    #[test]
    fn raw_win32_one_gib_reservation_has_no_origin_and_decommit_is_not_release() {
        use std::ffi::c_void;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_FREE, MEM_PRIVATE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE,
            VirtualAlloc, VirtualFree, VirtualQuery,
        };

        const GIB: usize = 1 << 30;
        const MIB: usize = 1 << 20;
        struct Owned(*mut c_void);
        impl Drop for Owned {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: this guard owns the one reserve-only Win32 allocation.
                    unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
                }
            }
        }
        let snapshot = |base: usize| -> Option<Alloc> {
            let mut regions = Vec::new();
            let mut at = base;
            while at < base + GIB {
                // SAFETY: VirtualQuery fills a plain metadata structure for any address.
                let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: the address is within the initially reserved virtual range.
                assert_ne!(unsafe { VirtualQuery(at as *const c_void, &mut m, size_of_val(&m)) }, 0);
                if m.State != MEM_FREE {
                    regions.push((
                        m.AllocationBase as usize,
                        m.BaseAddress as usize,
                        m.RegionSize,
                        m.State == MEM_COMMIT,
                        m.Type,
                        m.Protect,
                    ));
                }
                let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
                assert!(next > at);
                at = next;
            }
            allocations_by_base(&regions).get(&base).copied()
        };
        // SAFETY: reserve 1 GiB of virtual address space; no physical commit yet.
        let mut owned = Owned(unsafe { VirtualAlloc(std::ptr::null(), GIB, MEM_RESERVE, PAGE_READWRITE) });
        assert!(!owned.0.is_null());
        let base = owned.0 as usize;
        let reserved = snapshot(base).expect("the raw Win32 reservation exists");
        assert_eq!(reserved.whole, GIB);
        assert_eq!(reserved.committed, 0);
        assert_eq!(reserved.private_committed_spans, 0, "MEM_RESERVE alone does not identify the Type or its owner");
        assert!(one_gib_private_candidate(&reserved));

        // SAFETY: commit only 1 MiB inside the existing reservation.
        assert_eq!(unsafe { VirtualAlloc(owned.0, MIB, MEM_COMMIT, PAGE_READWRITE) }, owned.0);
        // SAFETY: exactly the two touched bytes are within the committed MiB.
        unsafe {
            owned.0.cast::<u8>().write(7);
            owned.0.cast::<u8>().add(MIB - 1).write(9);
        }
        let committed = snapshot(base).expect("the same AllocationBase after commit");
        assert_eq!(committed.committed, MIB);
        assert_eq!(committed.private_committed_spans, 1);
        assert!(committed.reserved_spans >= 1);
        assert_eq!(committed.other_committed_spans, 0);
        assert_eq!(committed.kind, MEM_PRIVATE);
        let sample = |a: Alloc| ReservationSample {
            committed: a.committed as u64,
            valid: 0,
            committed_spans: a.committed_spans,
            reserved_spans: a.reserved_spans,
            private_type_confirmed: a.private_committed_spans > 0,
            maker_recorded: false, // Raw VirtualAlloc has no mapped_buffer caller attribution.
        };
        let mut history = ReservationHistory::default();
        let first = reservation_lifetime_lines(&mut history, &[(base, sample(committed))]);
        assert!(first.iter().any(|line| line.contains("origin stacks unavailable from VirtualQuery")));

        // SAFETY: decommit the 1 MiB we committed, retaining the 1 GiB reservation.
        assert_ne!(unsafe { VirtualFree(owned.0, MIB, MEM_DECOMMIT) }, 0);
        let decommitted = snapshot(base).expect("MEM_DECOMMIT retains AllocationBase");
        assert_eq!(decommitted.committed, 0);
        assert!(one_gib_private_candidate(&decommitted));
        let second = reservation_lifetime_lines(&mut history, &[(base, sample(decommitted))]);
        assert!(!second.iter().any(|line| line.contains("not observed in walk")));
        assert_eq!(history.previous[&base].1, 2);

        // SAFETY: release the original reserved base completely.
        assert_ne!(unsafe { VirtualFree(owned.0, 0, MEM_RELEASE) }, 0);
        owned.0 = std::ptr::null_mut();
        assert!(snapshot(base).is_none());
        let third = reservation_lifetime_lines(&mut history, &[]);
        assert!(third.iter().any(|line| line.contains("release NOT proven")));
        assert!(history.previous.is_empty());
    }

    #[test]
    fn individual_reservations_do_not_inherit_each_others_valid_pages() {
        let mut by_base = HashMap::new();
        credit_reservation(&mut by_base, 0x1000, 64 << 10, 0);
        credit_reservation(&mut by_base, 0x2000, 128 << 10, 2);
        credit_reservation(&mut by_base, 0x1000, 32 << 10, 1);
        assert_eq!(by_base.len(), 2);
        assert_eq!(by_base[&0x1000], (96 << 10, (96 << 10) as f64, 64 << 10));
        assert_eq!(by_base[&0x2000], (128 << 10, (64 << 10) as f64, 0));
    }

    #[test]
    fn committed_region_probes_are_bounded_and_span_disjoint_regions() {
        let left = 0x1000usize;
        let right = 0x2000_0000usize;
        let mut sampled = Vec::new();
        let (hits, checked) = probe_committed_regions(&[(left, 8 << 20), (right, 8 << 20)], |address| {
            sampled.push(address);
            address < right
        });
        assert_eq!((hits, checked), (8, 16));
        assert_eq!(sampled.len(), 16);
        assert!(sampled[..8].iter().all(|&at| at >= left && at < left + (8 << 20)));
        assert!(sampled[8..].iter().all(|&at| at >= right && at < right + (8 << 20)));
        assert_eq!(probe_committed_regions(&[], |_| true), (0, 0));
    }
}

#[cfg(test)]
mod holder_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    fn alloc(kind: u32, whole: usize, wc: bool) -> Alloc {
        Alloc { kind, whole, wc, ..Alloc::default() }
    }

    fn held(at: &'static Location<'static>) -> (usize, u32) {
        let all = MAKERS.lock().unwrap();
        let (&base, held) = all.as_ref().and_then(|a| a.held.iter().find(|(_, h)| std::ptr::eq(h.maker.1, at))).expect("held");
        (base, held.live)
    }

    fn live(base: usize) -> u32 {
        MAKERS.lock().unwrap().as_ref().unwrap().held[&base].live
    }

    fn made(at: &'static Location<'static>) -> (usize, u64, u64) {
        let all = MAKERS.lock().unwrap();
        let (_, t) = all.as_ref().and_then(|a| a.made.iter().find(|(m, _)| std::ptr::eq(m.1, at))).expect("tallied");
        (t.bases.len(), t.buffers, t.bytes)
    }

    #[test]
    fn a_mapped_file_is_named_wherever_it_lies() {
        use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEM_PRIVATE};
        let big = Alloc { protect: 4, ..alloc(MEM_MAPPED, 8 << 30, false) };
        assert_eq!(label(&big, 0x2_0000_0000, "pipelines.bin", None), "mapped file pipelines.bin");
        assert_eq!(label(&big, 1 << 41, "pipelines.bin", None), "mapped file pipelines.bin");
        assert_eq!(
            label(&big, 0x2_0000_0000, "", None),
            "mapped view below 1 TiB, no file, 8192 MB at 0x200000000, protection 0x4 (owner not identified)"
        );
        // With no live buffer of ours at its base an allocation is the driver's or unknown, as before any was made.
        assert!(label(&alloc(MEM_PRIVATE, 21 << 20, true), 0x1000_0000, "", None).starts_with("write-combined, no maker"));
        let maker: Maker = ("upload", Location::caller());
        assert!(label(&alloc(MEM_PRIVATE, 21 << 20, true), 0x1000_0000, "", Some(maker)).starts_with("ours, upload at memcensus.rs:"));
    }

    #[test]
    fn what_was_made_stays_with_its_maker_when_another_takes_the_base() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // An allocation of its own that is never released: no other test's buffer can lie at its base.
        // SAFETY: a fresh allocation.
        let block = unsafe { VirtualAlloc(std::ptr::null(), 64 << 10, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *const u8;
        assert!(!block.is_null());
        let (first, second) = (Location::caller(), Location::caller());
        let base = note_made("upload", first, block, 100).expect("noted");
        note_made("upload", first, block, 100).expect("noted");
        assert_eq!(note_made("shared", second, block, 5), Some(base));
        assert_eq!(base, block as usize);
        assert_eq!(made(first), (1, 2, 200));
        assert_eq!(made(second), (1, 1, 5));
        assert_eq!(held(second).0, base, "the base carries the last maker's name");
    }

    fn buffer_desc(bytes: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        }
    }

    fn mapped(buffer: &ID3D12Resource) -> *const u8 {
        let mut data = std::ptr::null_mut();
        // SAFETY: an upload buffer of the tests'.
        unsafe { buffer.Map(0, None, Some(&mut data)) }.expect("mapped");
        data.cast()
    }

    /// On the software adapter: a buffer of ours is named while it lives and not after.
    #[test]
    fn warp_a_buffer_leaves_the_makers_when_it_is_destroyed() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of an upload buffer.
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(4 << 20), D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer)
                .expect("an upload buffer");
        }
        let buffer = buffer.expect("a buffer");
        let at = Location::caller();
        track("upload", at, mapped(&buffer), 4 << 20, &buffer);
        let (base, count) = held(at);
        assert_eq!(count, 1);
        let second = buffer.clone();
        drop(buffer);
        assert_eq!(live(base), 1, "a reference is left");
        drop(second);
        assert_eq!(live(base), 0);
        assert_eq!(made(at), (1, 1, 4 << 20), "gone, and still counted as made");
    }

    /// The pools' case: pieces placed in one block are buffers of their own, so the block is named while
    /// any piece is taken and not after, though the block itself stays.
    #[test]
    fn warp_a_blocks_name_lasts_as_long_as_its_pieces() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        const PIECE: u64 = 64 << 10;
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: 2 * PIECE,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { device.CreateHeap(&desc, &mut heap) }.expect("a heap");
        let heap = heap.expect("a heap");
        let at = Location::caller();
        let pieces: Vec<ID3D12Resource> = [0, PIECE]
            .into_iter()
            .map(|offset| {
                let mut piece: Option<ID3D12Resource> = None;
                // SAFETY: a range of the heap no other piece has.
                unsafe { device.CreatePlacedResource(&heap, offset, &buffer_desc(PIECE), D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut piece) }
                    .expect("a placed buffer");
                let piece = piece.expect("a buffer");
                track("upload", at, mapped(&piece), PIECE, &piece);
                piece
            })
            .collect();
        let (bases, buffers, bytes) = made(at);
        assert_eq!((buffers, bytes), (2, 2 * PIECE));
        let bases_of: Vec<usize> = MAKERS.lock().unwrap().as_ref().unwrap().made[&("upload", at)].bases.iter().copied().collect();
        assert_eq!(bases_of.len(), bases);
        assert_eq!(bases_of.iter().map(|&b| live(b)).sum::<u32>(), 2);
        drop(pieces);
        assert_eq!(bases_of.iter().map(|&b| live(b)).sum::<u32>(), 0, "the heap stays, its name does not");
        drop(heap);
    }
}
