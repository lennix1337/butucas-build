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

use std::alloc::{GlobalAlloc, Layout};
use std::collections::HashMap;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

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
/// By allocation base: maker, buffers made in it, bytes of them.
static MAKERS: Mutex<Option<HashMap<usize, (Maker, u64, u64)>>> = Mutex::new(None);

/// A buffer of `size` bytes made by `at` is mapped at `data`: remembers the allocation it lies in.
pub(crate) fn mapped_in(heap: &'static str, at: &'static Location<'static>, data: *const u8, size: u64) {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    if data.is_null() || !on() {
        return;
    }
    // SAFETY: plain data filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer; any address may be asked.
    if unsafe { VirtualQuery(data.cast(), &mut m, size_of_val(&m)) } == 0 {
        return;
    }
    let mut all = MAKERS.lock().unwrap_or_else(|e| e.into_inner());
    let e = all.get_or_insert_with(HashMap::new).entry(m.AllocationBase as usize).or_insert(((heap, at), 0, 0));
    e.0 = (heap, at);
    e.1 += 1;
    e.2 += size;
}

/// What the binary registers: process counters read through mimalloc, as text.
static HEAP_PROBE: OnceLock<fn() -> String> = OnceLock::new();

/// The binary gives the function that reads its process's counters.
pub fn set_heap_probe(f: fn() -> String) {
    let _ = HEAP_PROBE.set(f);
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
static LIVE: Mutex<[Slot; SLOTS]> = Mutex::new([Slot { ptr: 0, size: 0, frames: [0; FRAMES] }; SLOTS]);
static LIVE_ON: AtomicBool = AtomicBool::new(false);
static LIVE_LOST: AtomicU64 = AtomicU64::new(0);

/// The global allocator, wrapped: with the census on, allocations of 1 MiB and more are listed with where they were made.
pub struct Watch<A>(pub A);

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
    if let Some(slot) = live.iter_mut().find(|s| s.ptr == 0) {
        *slot = Slot { ptr: ptr as usize, size, frames: frames.map(|f| f as usize) };
    } else {
        LIVE_LOST.fetch_add(1, Relaxed);
    }
}

fn forget(ptr: *mut u8) {
    if let Ok(mut live) = LIVE.lock()
        && let Some(slot) = live.iter_mut().find(|s| s.ptr == ptr as usize)
    {
        slot.ptr = 0;
    }
}

// SAFETY: every call is forwarded to the wrapped allocator with the same arguments; the table is only a side record.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Watch<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller's.
        let p = unsafe { self.0.alloc(layout) };
        if layout.size() >= LARGE && LIVE_ON.load(Relaxed) {
            note(p, layout.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller's.
        let p = unsafe { self.0.alloc_zeroed(layout) };
        if layout.size() >= LARGE && LIVE_ON.load(Relaxed) {
            note(p, layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() >= LARGE && LIVE_ON.load(Relaxed) {
            forget(ptr);
        }
        // SAFETY: as the caller's.
        unsafe { self.0.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let old_large = layout.size() >= LARGE && LIVE_ON.load(Relaxed);
        // SAFETY: as the caller's.
        let p = unsafe { self.0.realloc(ptr, layout, new) };
        if !p.is_null() {
            if old_large {
                forget(ptr);
            }
            if new >= LARGE && LIVE_ON.load(Relaxed) {
                note(p, new);
            }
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

/// Per holder: valid bytes, valid bytes divided by max(ShareCount, 1), and valid bytes with ShareCount 0.
/// ShareCount is the number of sharing processes, capped at 7; the weighted value is not unique physical memory.
type Valid = (u64, f64, u64);

fn resident(asked: &mut Vec<[usize; 2]>, stands: &mut Vec<(usize, u64)>, valid: &mut HashMap<usize, Valid>) {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: our own process; entries of two words each, as the call fills them in.
    let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), asked.as_mut_ptr().cast(), (asked.len() * 16) as u32) } != 0;
    if ok {
        for (a, &(key, bytes)) in asked.iter().zip(stands.iter()) {
            if a[1] & 1 != 0 {
                let share = (a[1] >> 1) & 7;
                let e = valid.entry(key).or_default();
                e.0 += bytes;
                e.1 += bytes as f64 / share.max(1) as f64;
                if share == 0 {
                    e.2 += bytes;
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

/// The walk. Allocation = one VirtualAlloc or one mapped view. Groups: (class, label). Valid = the page table says the page
/// is mapped in the process; for card memory the CPU maps (resizable BAR) that bit is also set, so the makers say which.
fn walk() -> Vec<String> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    const STEP: usize = 64 << 10;
    const HOST: usize = 1 << 40;
    let began = std::time::Instant::now();
    // allocation base, region start, bytes, committed, type, protect
    let mut regions: Vec<(usize, usize, usize, bool, u32, u32)> = Vec::new();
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
    // Per allocation: whole size (reserved too), committed, first committed address, type, write-combined.
    struct Alloc {
        whole: usize,
        committed: usize,
        first: usize,
        kind: u32,
        wc: bool,
    }
    let mut allocs: HashMap<usize, Alloc> = HashMap::new();
    for r in &regions {
        let a = allocs.entry(r.0).or_insert(Alloc { whole: 0, committed: 0, first: 0, kind: r.4, wc: false });
        a.whole += r.2;
        if r.3 {
            if a.first == 0 {
                a.first = r.1;
            }
            a.committed += r.2;
            a.wc |= r.5 & PAGE_WRITECOMBINE != 0;
        }
    }
    // Class of an allocation: a group key and its label.
    let makers = MAKERS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let mut labels: Vec<String> = Vec::new();
    let mut label_of: HashMap<String, usize> = HashMap::new();
    let mut key_of: HashMap<usize, usize> = HashMap::new();
    for (&base, a) in &allocs {
        if a.committed == 0 {
            continue;
        }
        let console = base < HOST;
        let label = if a.kind == MEM_IMAGE {
            "programs and libraries".to_string()
        } else if a.kind == MEM_MAPPED {
            let name = mapped_name(a.first);
            if console {
                if a.whole >= 1 << 30 { "mapped views below 1 TiB, allocations of 1 GiB and more (owner not identified)" } else { "mapped views below 1 TiB (owner not identified)" }.to_string()
            } else if name.is_empty() {
                format!("mapped, no file, host address, {} MB", a.whole >> 20)
            } else {
                format!("mapped file {name}")
            }
        } else if let Some(((heap, at), ..)) = makers.get(&base) {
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
        };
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
    let mut stands: Vec<(usize, u64)> = Vec::with_capacity(4096);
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
        }
        let mut off = 0;
        while off < r.2 {
            asked.push([r.1 + off, 0]);
            stands.push((k, STEP.min(r.2 - off) as u64));
            if asked.len() == 4096 {
                resident(&mut asked, &mut stands, &mut valid);
            }
            off += STEP;
        }
    }
    if !asked.is_empty() {
        resident(&mut asked, &mut stands, &mut valid);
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
    // The makers' own tally: buffers made against what is committed.
    let mut by_maker: HashMap<Maker, (u64, u64, u64)> = HashMap::new();
    for (m, buffers, bytes) in makers.values() {
        let e = by_maker.entry(*m).or_default();
        e.0 += 1;
        e.1 += buffers;
        e.2 += bytes;
    }
    let mut mk: Vec<_> = by_maker.into_iter().collect();
    mk.sort_by_key(|m| std::cmp::Reverse(m.1.2));
    let text: Vec<String> = mk
        .iter()
        .take(16)
        .map(|((h, at), (allocs, buffers, bytes))| {
            format!("{h} at {}:{}: {allocs} allocations, {buffers} buffers, {} MB made in them", at.file().rsplit(['/', '\\']).next().unwrap_or(""), at.line(), bytes >> 20)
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
