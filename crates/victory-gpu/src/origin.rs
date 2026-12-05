//! A census of title memory by origin (`VICTORY_ORIGIN_CENSUS=1`; off without it), and by class
//! (`VICTORY_MEM_CENSUS=1`, below).
//!
//! Every address range the title gets from `XMemVirtualAlloc`, `XMemAlloc` or
//! `XMemMapPhysicalPages` is tagged with the title's code that asked: the three
//! return addresses above the runtime call (the caller, its caller, and the one
//! above). What the layer then does with bytes of that range is added to the tag:
//! bytes refreshed from title memory (and the time the copy took, diagnostics
//! builds), bytes sent up to the card, bytes the card compared and fetched,
//! bytes landed back in title memory. Nothing here moves or changes a byte.
//!
//! Where the bytes are: this only reads addresses and adds to counters. A
//! lookup takes one lock; it is for a diagnostics run, not for play. The
//! mapped views and the reservations are two tables (a view lies inside a
//! reservation): a lookup tries the views first. Limits: a view replaced by
//! another keeps the older entry until the next map at the same base;
//! a title pool carved by the title's own allocator has the origin of the pool,
//! not of the buffer carved from it.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;

/// Whether `name` is set to 1, read once into `cell`.
fn flag(cell: &AtomicU8, name: &str) -> bool {
    match cell.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var_os(name).is_some_and(|v| v == "1");
            cell.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

/// Whether the per-origin lines are on (`VICTORY_ORIGIN_CENSUS=1`), read once.
fn detail() -> bool {
    static CELL: AtomicU8 = AtomicU8::new(0);
    flag(&CELL, "VICTORY_ORIGIN_CENSUS")
}

/// Whether the census by class is on (`VICTORY_MEM_CENSUS=1`, off by default, read once). It adds up what the
/// origin tags hold, by what the memory is for, and adds the readers of ours by call site (`read`), the ranges
/// shaders are bound to (`bound`) and the title's placed descriptor heaps (`heap`). It changes no byte and no
/// order: it only counts, under one lock a call, so it belongs to a diagnostics run. The line it writes is
/// "memory census by class".
pub(crate) fn classes() -> bool {
    static CELL: AtomicU8 = AtomicU8::new(0);
    flag(&CELL, "VICTORY_MEM_CENSUS")
}

/// Whether any census is on: the tags are kept, the counters added to.
pub(crate) fn on() -> bool {
    static CELL: AtomicU8 = AtomicU8::new(0);
    // (Either switch; the first call reads both.)
    match CELL.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = detail() || classes();
            CELL.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

const KINDS: [&str; 3] = ["virtual", "alloc", "map"];

#[derive(Default, Clone)]
struct Origin {
    kind: usize,
    sites: [usize; 3],
    regions: u64,
    bytes: u64,
    freed: u64,
    life_frames: u64,
    refresh_calls: u64,
    refresh_bytes: u64,
    refresh_ns: u64,
    sent: u64,
    compared: u64,
    fetched: u64,
    landed: u64,
    declared_calls: u64,
    declared: u64,
    /// Copy destinations (exact ranges) and shader-bound ranges that are not the whole heap.
    /// Guards of title memory: protect, unguard, fault opened (calls, bytes, ns).
    guard_calls: [u64; 3],
    guard_bytes: [u64; 3],
    guard_ns: [u64; 3],
    copy_calls: u64,
    copy_bytes: u64,
    narrow_calls: u64,
    narrow_bytes: u64,
    args_calls: u64,
    args: u64,
    watch_calls: u64,
    watch_bytes: u64,
    watch_ns: u64,
    /// Bytes the asks found written since the asking before (new pages only): what skipping the ask would have lost.
    watch_found: u64,
    fill_calls: u64,
    fill_bytes: u64,
    asks: u64,
    updates: u64,
    empties: u64,
    update_ns: u64,
    other_calls: u64,
    other_bytes: u64,
    other_ns: u64,
    /// Sticky, for the class: a fetch or a landing (the card wrote here), a send or a refresh (the CPU wrote here).
    card_wrote: bool,
    cpu_wrote: bool,
    /// Ranges shaders were bound to here (draws and dispatches), and of them as unordered access.
    bound_calls: u64,
    bound: u64,
    bound_uav: u64,
}

thread_local! {
    /// Set while `Batch::update` runs a refresh on this thread: copies then are refreshes,
    /// the others are fills and what else reads title memory.
    static UPDATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A span refresh begins (`true`) or ends (`false`) on this thread.
pub(crate) fn updating(on: bool) {
    UPDATING.set(on);
}

/// A span refresh at `at` copied `copied` bytes and took `ns` (empty ones too).
pub(crate) fn updated(at: usize, copied: usize, ns: u64) {
    if on() {
        with(at, |o| {
            o.updates += 1;
            o.update_ns += ns;
            if copied == 0 {
                o.empties += 1;
            }
        });
    }
}

#[derive(Default)]
struct State {
    ids: HashMap<(usize, [usize; 3]), usize>,
    origins: Vec<Origin>,
    /// Reservations and allocations: base -> (length, origin, born frame).
    regions: BTreeMap<usize, (usize, usize, u64)>,
    /// Mapped views, the same.
    views: BTreeMap<usize, (usize, usize, u64)>,
    /// Bytes of refresh, sent, ... at addresses no region holds.
    unknown: Origin,
    /// Bytes in R2's bump chunks ([`CHUNKS`]).
    bump: Origin,
    /// The title's descriptor heaps that live in its own memory (placed): start -> (length, shader visible).
    heaps: BTreeMap<usize, (usize, bool)>,
    /// What lies in those heaps (they are inside the chunk area, or elsewhere).
    heap: Origin,
    /// Readers of ours by class and call site: calls, bytes, ns.
    readers: BTreeMap<(usize, &'static str, u32), [u64; 3]>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

#[inline(never)]
fn sites() -> [usize; 3] {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut::<std::ffi::c_void>(); 3];
    // SAFETY: three slots of output, no hash. Frame 0 is this function, 1 the
    // caller of it in this module, 2 the runtime's entry: the title's code is 3.
    unsafe { RtlCaptureStackBackTrace(3, 3, frames.as_mut_ptr(), std::ptr::null_mut()) };
    [frames[0] as usize, frames[1] as usize, frames[2] as usize]
}

/// `len` bytes at `at` were given to the title: kind 0 `XMemVirtualAlloc`, 1
/// `XMemAlloc`, 2 `XMemMapPhysicalPages`. Called straight from the runtime's
/// entry point (the title's call site is read from the stack).
#[inline(never)]
pub fn region(kind: usize, at: usize, len: usize) {
    crate::announce::region(kind, at, len);
    if !on() || at == 0 || len == 0 {
        return;
    }
    let sites = sites();
    let frame = crate::frames_begun();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(State::default);
    let id = *state.ids.entry((kind, sites)).or_insert_with(|| {
        state.origins.push(Origin { kind, sites, ..Origin::default() });
        state.origins.len() - 1
    });
    let o = &mut state.origins[id];
    o.regions += 1;
    o.bytes += len as u64;
    let table = if kind == 2 { &mut state.views } else { &mut state.regions };
    table.insert(at, (len, id, frame));
}

/// The title gave back `[at, at + len)`.
pub fn freed(at: usize, len: usize) {
    crate::announce::gone(at, len);
    if !on() {
        return;
    }
    let frame = crate::frames_begun();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else { return };
    for table in [0, 1] {
        let map = if table == 0 { &mut state.regions } else { &mut state.views };
        let end = if len == 0 { at.saturating_add(1) } else { at.saturating_add(len) };
        let hit: Vec<usize> = map.range(at..end).map(|(&k, _)| k).collect();
        for k in hit {
            if let Some((_, id, born)) = map.remove(&k) {
                let o = &mut state.origins[id];
                o.freed += 1;
                o.life_frames += frame.saturating_sub(born);
            }
        }
    }
}

/// Where an address lies: a placed descriptor heap, R2's chunk area, a region some call of the title made, or none.
#[derive(Clone, Copy)]
enum Where {
    Heap,
    Bump,
    Id(usize),
    Unknown,
}

fn locate(state: &State, at: usize) -> Where {
    let find = |m: &BTreeMap<usize, (usize, usize, u64)>| {
        m.range(..=at).next_back().filter(|&(&b, &(l, _, _))| at < b + l).map(|(_, &(_, id, _))| id)
    };
    if state.heaps.range(..=at).next_back().is_some_and(|(&b, &(l, _))| at < b + l) {
        return Where::Heap;
    }
    let (lo, hi) = (CHUNKS.0.load(std::sync::atomic::Ordering::Relaxed), CHUNKS.1.load(std::sync::atomic::Ordering::Relaxed));
    if at >= lo && at < hi {
        return Where::Bump;
    }
    match find(&state.views).or_else(|| find(&state.regions)) {
        Some(id) => Where::Id(id),
        None => Where::Unknown,
    }
}

fn origin_of(state: &mut State, w: Where) -> &mut Origin {
    match w {
        Where::Heap => &mut state.heap,
        Where::Bump => &mut state.bump,
        Where::Id(id) => &mut state.origins[id],
        Where::Unknown => &mut state.unknown,
    }
}

fn with(at: usize, add: impl FnOnce(&mut Origin)) {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else { return };
    let w = locate(state, at);
    add(origin_of(state, w));
}

/// The classes of memory, by what it is for (see [`class`]).
const CLASS_NAMES: [&str; 5] = [
    "descriptor heaps the title keeps in its own memory (placed)",
    "R2 chunk area outside those heaps (constants, list nodes, tables)",
    "regions the card wrote into (a fetch or a landing seen): rings, pools",
    "regions only the CPU wrote and the card read (a send or a refresh, no fetch)",
    "regions the write watch asked about and nothing was copied from or sent",
];

/// The class of an origin's counters. Sticky flags: a region is "card-written" from its first fetch or landing
/// on, so the first lines of a run may place a region in a later class than it ends in.
fn class(w: Where, o: &Origin) -> usize {
    match w {
        Where::Heap => 0,
        Where::Bump => 1,
        _ if o.card_wrote => 2,
        _ if o.cpu_wrote => 3,
        _ => 4,
    }
}

/// The layer's CPU read `len` bytes of title memory at `at` (a refresh, a fill, a step's copy, a descriptor
/// record, a texture or a program), in `ns`, at call site `site`: the readers of ours, by class. Every one of them
/// is a stall of 0.5 to 1.6 microseconds a scalar load if the memory were the card's.
pub(crate) fn read(at: usize, len: usize, ns: u64, site: &'static std::panic::Location<'static>) {
    if !classes() {
        return;
    }
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else { return };
    let w = locate(state, at);
    let c = class(w, origin_of(state, w));
    let e = state.readers.entry((c, site.file(), site.line())).or_default();
    e[0] += 1;
    e[1] += len as u64;
    e[2] += ns;
}

/// Shaders are bound to `[at, at + len)` of title memory (a draw's or a dispatch's view of a buffer, brought up
/// to date; `uav` for unordered access): the card's readers, and its possible writers, by class.
pub(crate) fn bound(at: usize, len: usize, uav: bool) {
    if classes() {
        with(at, |o| {
            o.bound_calls += 1;
            o.bound += len as u64;
            if uav {
                o.bound_uav += len as u64;
            }
        });
    }
}

/// The title made a descriptor heap in its own memory (placed) at `at`.
pub(crate) fn heap(at: usize, len: usize, visible: bool) {
    if classes() && len != 0 {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert_with(State::default).heaps.insert(at, (len, visible));
    }
}

/// The descriptor heap at `at` is gone.
pub(crate) fn heap_gone(at: usize) {
    if classes() {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_mut() {
            state.heaps.remove(&at);
        }
    }
}

/// `len` bytes at title address `at` were copied to a host copy, in `ns`.
pub(crate) fn refreshed(at: usize, len: usize, ns: u64) {
    if on() {
        let refresh = UPDATING.get();
        with(at, |o| {
            if refresh {
                o.refresh_calls += 1;
                o.refresh_bytes += len as u64;
                o.refresh_ns += ns;
            } else {
                o.other_calls += 1;
                o.other_bytes += len as u64;
                o.other_ns += ns;
            }
        });
    }
}

/// Bytes at title address `at` of a copy went up to the card.
pub(crate) fn sent(at: usize, len: usize) {
    if on() {
        with(at, |o| {
            o.sent += len as u64;
            o.cpu_wrote = true;
        });
    }
}

/// Bytes at `at` were hashed and compared on the card.
pub(crate) fn compared(yes: bool, at: usize, pieces: usize) {
    if yes && on() {
        with(at, |o| o.compared += pieces as u64 * 65536);
    }
}

/// Bytes at `at` came down from the card as changed by shaders.
pub(crate) fn fetched(at: usize, len: usize) {
    if on() {
        with(at, |o| {
            o.fetched += len as u64;
            o.card_wrote = true;
        });
    }
}

/// Bytes at `at` were written into title memory (what shaders wrote).
pub(crate) fn landed(at: usize, len: usize) {
    if on() {
        with(at, |o| {
            o.landed += len as u64;
            o.card_wrote = true;
        });
    }
}

/// Shaders of a list were declared to write `len` bytes at `at` (unordered
/// access or a copy destination): what a fetch that finds nothing changed cannot show.
pub(crate) fn declared(at: usize, len: usize) {
    if on() {
        with(at, |o| {
            o.declared_calls += 1;
            o.declared += len as u64;
            if len < (64 << 20) {
                o.narrow_calls += 1;
                o.narrow_bytes += len as u64;
            }
        });
    }
}

/// A guard change (0 protect, 1 unguard, 2 a write fault opened it) of `len` bytes at `at`.
pub(crate) fn guard(kind: usize, at: usize, len: usize, ns: u64) {
    if on() {
        with(at, |o| {
            o.guard_calls[kind] += 1;
            o.guard_bytes[kind] += len as u64;
            o.guard_ns[kind] += ns;
        });
    }
}

/// Write faults opened, by the thread's name: (calls, ns) since the last line.
static FAULTS: Mutex<BTreeMap<String, (u64, u64)>> = Mutex::new(BTreeMap::new());

/// A write fault at `at` was opened, in `ns`, on this thread.
pub(crate) fn fault(at: usize, ns: u64) {
    if !on() {
        return;
    }
    with(at, |o| {
        o.guard_calls[2] += 1;
        o.guard_ns[2] += ns;
    });
    let t = std::thread::current();
    let name = t.name().map_or("title".to_string(), |n| n.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-').to_string());
    let mut m = FAULTS.lock().unwrap_or_else(|e| e.into_inner());
    let e = m.entry(name).or_default();
    e.0 += 1;
    e.1 += ns;
}

/// Faults in the chunk area by the title's faulting instruction and the oracle's state of the chunk.
static SITES: Mutex<BTreeMap<(u8, usize), (u64, [usize; 3])>> = Mutex::new(BTreeMap::new());

/// A write fault at `at` by the instruction at `rip`, the thread's stack pointer `rsp`: counted by instruction
/// (image offset) and by what the oracle holds of the chunk, with the three words at the stack pointer that look
/// like code of the image (a guess at the callers).
pub(crate) fn fault_site(at: usize, rip: usize, rsp: usize) {
    if !on() || victory_core::ring::area().is_none_or(|(lo, hi)| at < lo || at >= hi) {
        return;
    }
    let base = IMAGE.load(std::sync::atomic::Ordering::Acquire);
    let rva = |v: usize| if v >= base && v < base + (400 << 20) { v - base } else { 0 };
    let mut stack = [0usize; 3];
    let mut n = 0;
    for i in 0..48 {
        // SAFETY: the faulting thread's own stack, words above its stack pointer.
        let v = unsafe { ((rsp + i * 8) as *const usize).read_unaligned() };
        if rva(v) != 0 && n < 3 {
            stack[n] = rva(v);
            n += 1;
        }
    }
    let state = victory_core::ring::state(at);
    let mut m = SITES.lock().unwrap_or_else(|e| e.into_inner());
    let key = if rva(rip) != 0 { rva(rip) } else { rip };
    let e = m.entry((state, key)).or_insert((0, stack));
    e.0 += 1;
}

/// The title's chunk globals, read once the title runs: `[start, end)` of the chunk area.
pub fn image(base: usize) {
    IMAGE.store(base, std::sync::atomic::Ordering::Release);
    crate::native_r2::image(base);
    crate::announce::start(base);
}
/// `[start, end)` of the title's chunk area (R2's bump chunks), set from its globals at each line.
static CHUNKS: (std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicUsize) =
    (std::sync::atomic::AtomicUsize::new(usize::MAX), std::sync::atomic::AtomicUsize::new(0));

/// Sets [`CHUNKS`] from the title's chunk globals ([`crate::native_r2::area`]).
fn chunk_globals(log: bool) {
    let Some(a) = crate::native_r2::area() else { return };
    CHUNKS.0.store(a.start, std::sync::atomic::Ordering::Relaxed);
    CHUNKS.1.store(a.end, std::sync::atomic::Ordering::Relaxed);
    if log {
        tracing::info!("origin: chunk area {:#x}..{:#x} ({:.1} MB), {} records of chunk size {:#x}", a.start, a.end, (a.end - a.start) as f64 / 1e6, a.records, a.chunk);
    }
}

static IMAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A copy of the title's writes `len` bytes at `at` on the card: an exact range, not a binding.
pub(crate) fn copied_to(at: usize, len: usize) {
    if on() {
        with(at, |o| {
            o.copy_calls += 1;
            o.copy_bytes += len as u64;
        });
    }
}

/// An ExecuteIndirect of the title names `len` bytes of arguments at `at`.
pub(crate) fn args(at: usize, len: usize) {
    if on() {
        with(at, |o| {
            o.args_calls += 1;
            o.args += len as u64;
        });
    }
}

/// The write watch was asked about `[at, at + len)`, taking `ns`.
pub(crate) fn watched(at: usize, len: usize, ns: u64, found: u64) {
    if on() {
        with(at, |o| {
            o.watch_calls += 1;
            o.watch_bytes += len as u64;
            o.watch_ns += ns;
            o.watch_found += found;
        });
    }
}

/// A fill step will copy `len` bytes of title memory at `at` into scratch.
pub(crate) fn filled(at: usize, len: usize) {
    if on() {
        with(at, |o| {
            o.fill_calls += 1;
            o.fill_bytes += len as u64;
        });
    }
}

/// The census line: the origins that moved the most bytes or time since the
/// last one, per frame; region counts are totals so far.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else { return };
    let detail = detail();
    chunk_globals(detail);
    if detail && victory_core::ring::area().is_some() {
        tracing::info!("origin: {}", victory_core::ring::line(frames));
    }
    let mb = |v: u64| v as f64 / 1e6 / frames;
    {
        let mut m = SITES.lock().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<_> = m.iter().map(|(k, v)| (*k, *v)).collect();
        v.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
        for ((state, rip), (n, st)) in v.iter().take(if detail { 12 } else { 0 }) {
            tracing::info!(
                "origin: chunk-area write faults by instruction: {:.1} a frame, oracle state {} (0 none, 1 free, 2 below top, 3 allocated, 4 free but was current, 5 free tail node, 6 free with references, 255 busy), instruction at image offset {:#x}, stack words {:#x} {:#x} {:#x}",
                *n as f64 / frames, state, rip, st[0], st[1], st[2]
            );
        }
        m.clear();
    }
    {
        let mut m = FAULTS.lock().unwrap_or_else(|e| e.into_inner());
        let all: Vec<String> = m.iter().map(|(k, (n, ns))| format!("{k} {:.1} faults {:.3} ms ({:.1} us each)", *n as f64 / frames, *ns as f64 / 1e6 / frames, if *n > 0 { *ns as f64 / 1e3 / *n as f64 } else { 0.0 })).collect();
        if detail || classes() {
            tracing::info!("origin: write faults opened per frame by thread: {}", all.join("; "));
        }
        m.clear();
    }
    let mut live: HashMap<usize, (u64, u64)> = HashMap::new();
    for (&at, &(len, id, _)) in state.regions.iter().chain(state.views.iter()) {
        let _ = at;
        let e = live.entry(id).or_default();
        e.0 += 1;
        e.1 += len as u64;
    }
    let mut rows: Vec<(usize, Origin)> = state.origins.iter().cloned().enumerate().collect();
    rows.push((usize::MAX, state.unknown.clone()));
    rows.push((usize::MAX - 1, state.bump.clone()));
    rows.sort_by_key(|(_, o)| std::cmp::Reverse(o.refresh_ns + o.refresh_bytes / 4));
    if detail {
        tracing::info!("origin census: title memory by the title's code that asked for it, per frame since the last line");
    }
    if classes() {
        class_lines(state, &live, frames);
    }
    for (id, o) in rows.iter().take(if detail { 40 } else { 0 }) {
        if o.refresh_bytes + o.sent + o.compared + o.fetched + o.landed + o.declared + o.guard_calls.iter().sum::<u64>() + o.copy_bytes + o.args + o.watch_bytes + o.watch_found + o.fill_bytes + o.updates + o.other_bytes == 0 {
            continue;
        }
        let (n, b) = live.get(id).copied().unwrap_or_default();
        tracing::info!(
            "  origin {} {:#x} < {:#x} < {:#x}: live {} regions {:.1} MB (made {} of {:.1} MB, freed {} after {:.0} frames each); refresh {:.2} MB {:.0} calls {:.2} ms, sent {:.2} MB, compared {:.2} MB, fetched {:.2} MB, landed {:.2} MB",
            if *id == usize::MAX { "none/unknown" } else if *id == usize::MAX - 1 { "R2 BUMP CHUNKS" } else { KINDS[o.kind] },
            o.sites[0],
            o.sites[1],
            o.sites[2],
            n,
            b as f64 / 1e6,
            o.regions,
            o.bytes as f64 / 1e6,
            o.freed,
            if o.freed > 0 { o.life_frames as f64 / o.freed as f64 } else { 0.0 },
            mb(o.refresh_bytes),
            o.refresh_calls as f64 / frames,
            o.refresh_ns as f64 / 1e6 / frames,
            mb(o.sent),
            mb(o.compared),
            mb(o.fetched),
            mb(o.landed),
        );
        tracing::info!(
            "    origin {} {:#x} (same): declared shader writes {:.1} calls {:.2} MB (under 64 MB: {:.1} calls {:.2} MB), copy destinations {:.1} calls {:.3} MB, guards: protect {:.1} calls {:.2} MB {:.2} ms, unguard {:.1} calls {:.2} MB {:.2} ms, write faults {:.1}, indirect arguments {:.1} calls {:.2} MB, write watch {:.1} asks {:.2} MB asked, {:.4} MB found written, {:.2} ms, fills {:.1} calls {:.2} MB, span refreshes {:.1} ({:.1} empty, {:.2} ms), other title reads {:.1} calls {:.2} MB {:.2} ms",
            if *id == usize::MAX { "none/unknown" } else if *id == usize::MAX - 1 { "R2 BUMP CHUNKS" } else { KINDS[o.kind] },
            o.sites[0],
            o.declared_calls as f64 / frames,
            mb(o.declared),
            o.narrow_calls as f64 / frames,
            mb(o.narrow_bytes),
            o.copy_calls as f64 / frames,
            mb(o.copy_bytes),
            o.guard_calls[0] as f64 / frames,
            mb(o.guard_bytes[0]),
            o.guard_ns[0] as f64 / 1e6 / frames,
            o.guard_calls[1] as f64 / frames,
            mb(o.guard_bytes[1]),
            o.guard_ns[1] as f64 / 1e6 / frames,
            o.guard_calls[2] as f64 / frames,
            o.args_calls as f64 / frames,
            mb(o.args),
            o.watch_calls as f64 / frames,
            mb(o.watch_bytes),
            mb(o.watch_found),
            o.watch_ns as f64 / 1e6 / frames,
            o.fill_calls as f64 / frames,
            mb(o.fill_bytes),
            o.updates as f64 / frames,
            o.empties as f64 / frames,
            o.update_ns as f64 / 1e6 / frames,
            o.other_calls as f64 / frames,
            mb(o.other_bytes),
            o.other_ns as f64 / 1e6 / frames,
        );
    }
    for o in state.origins.iter_mut().chain([&mut state.unknown, &mut state.bump]) {
        o.refresh_calls = 0;
        o.refresh_bytes = 0;
        o.refresh_ns = 0;
        o.sent = 0;
        o.compared = 0;
        o.fetched = 0;
        o.landed = 0;
        o.declared_calls = 0;
        o.declared = 0;
        o.guard_calls = [0; 3];
        o.guard_bytes = [0; 3];
        o.guard_ns = [0; 3];
        o.copy_calls = 0;
        o.copy_bytes = 0;
        o.narrow_calls = 0;
        o.narrow_bytes = 0;
        o.args_calls = 0;
        o.args = 0;
        o.watch_calls = 0;
        o.watch_bytes = 0;
        o.watch_ns = 0;
        o.watch_found = 0;
        o.fill_calls = 0;
        o.fill_bytes = 0;
        o.asks = 0;
        o.updates = 0;
        o.empties = 0;
        o.update_ns = 0;
        o.other_calls = 0;
        o.other_bytes = 0;
        o.other_ns = 0;
        o.bound_calls = 0;
        o.bound = 0;
        o.bound_uav = 0;
    }
    state.heap = Origin { card_wrote: state.heap.card_wrote, cpu_wrote: state.heap.cpu_wrote, ..Origin::default() };
    state.readers.clear();
}

/// The class line group, per frame since the last line. Thread milliseconds are summed over threads, so they
/// exceed the frame; in a diagnostics build they are inflated (2.4 times on 2/12): the shares hold, the
/// absolute figures of the chain are the release log's `prep model sections`. Asks and compares are attributed to
/// the first address of the range asked (a 182 MB ask counts under the region it starts in); refreshes, fills,
/// reads, guards, sends, fetches and landings are exact.
fn class_lines(state: &State, live: &HashMap<usize, (u64, u64)>, frames: f64) {
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let ms = |v: u64| v as f64 / 1e6 / frames;
    let per = |v: u64| v as f64 / frames;
    let mut members: Vec<(usize, Where, &Origin)> = vec![(0, Where::Heap, &state.heap), (1, Where::Bump, &state.bump)];
    for (i, o) in state.origins.iter().enumerate() {
        members.push((i, Where::Id(i), o));
    }
    members.push((0, Where::Unknown, &state.unknown));
    let (mut live_bytes, mut live_n) = ([0u64; 6], [0u64; 6]);
    let mut sums: Vec<Origin> = vec![Origin::default(); 6];
    let mut top: Vec<Vec<(u64, String)>> = vec![Vec::new(); 6];
    for &(i, w, o) in &members {
        let c = if matches!(w, Where::Unknown) { 5 } else { class(w, o) };
        let (n, b) = live.get(&i).copied().unwrap_or_default();
        if let Where::Id(_) = w {
            live_n[c] += n;
            live_bytes[c] += b;
        } else if let Where::Bump = w {
            let (lo, hi) = (CHUNKS.0.load(Relaxed), CHUNKS.1.load(Relaxed));
            live_bytes[c] += hi.saturating_sub(lo) as u64;
            live_n[c] += 1;
        } else if let Where::Heap = w {
            live_n[c] += state.heaps.len() as u64;
            live_bytes[c] += state.heaps.values().map(|&(l, _)| l as u64).sum::<u64>();
        }
        let t = &mut sums[c];
        t.refresh_calls += o.refresh_calls;
        t.refresh_bytes += o.refresh_bytes;
        t.refresh_ns += o.refresh_ns;
        t.updates += o.updates;
        t.empties += o.empties;
        t.update_ns += o.update_ns;
        t.watch_calls += o.watch_calls;
        t.watch_bytes += o.watch_bytes;
        t.watch_ns += o.watch_ns;
        t.watch_found += o.watch_found;
        t.fill_calls += o.fill_calls;
        t.fill_bytes += o.fill_bytes;
        t.other_calls += o.other_calls;
        t.other_bytes += o.other_bytes;
        t.other_ns += o.other_ns;
        for k in 0..3 {
            t.guard_calls[k] += o.guard_calls[k];
            t.guard_bytes[k] += o.guard_bytes[k];
            t.guard_ns[k] += o.guard_ns[k];
        }
        t.sent += o.sent;
        t.compared += o.compared;
        t.fetched += o.fetched;
        t.landed += o.landed;
        t.declared += o.declared;
        t.narrow_bytes += o.narrow_bytes;
        t.args += o.args;
        t.args_calls += o.args_calls;
        t.copy_bytes += o.copy_bytes;
        t.bound_calls += o.bound_calls;
        t.bound += o.bound;
        t.bound_uav += o.bound_uav;
        let weight = o.refresh_ns + o.watch_ns + o.other_ns + o.guard_ns.iter().sum::<u64>() + o.sent;
        if weight > 0 {
            let name = match w {
                Where::Heap => "placed descriptor heaps".to_string(),
                Where::Bump => "R2 chunk area".to_string(),
                Where::Unknown => "no region".to_string(),
                Where::Id(_) => format!("{} {:#x} live {:.1} MB", KINDS[o.kind], o.sites[0], b as f64 / 1e6),
            };
            top[c].push((weight, format!("{name} (refresh {:.2} MB {:.2} ms, asks {:.0} / {:.0} MB {:.2} ms, sent {:.2} MB, fetched {:.2} MB)", mb(o.refresh_bytes), ms(o.refresh_ns), per(o.watch_calls), mb(o.watch_bytes), ms(o.watch_ns), mb(o.sent), mb(o.fetched))));
        }
    }
    tracing::info!("memory census by class (VICTORY_MEM_CENSUS), per frame since the last line; thread ms, summed over threads, inflated in a diagnostics build (shares hold); asks and compares by the first address of the range:");
    for c in 0..6 {
        let t = &sums[c];
        let name = CLASS_NAMES.get(c).copied().unwrap_or("addresses no region of the title holds");
        let guard_ms = ms(t.guard_ns[0] + t.guard_ns[1]);
        tracing::info!(
            "  class {c} {name}: live {} regions {:.1} MB; write watch {:.1} asks {:.0} MB asked, {:.3} MB found written, {:.2} ms; refreshes {:.1} spans ({:.1} empty, {:.2} ms), {:.1} copies {:.3} MB {:.2} ms; fills {:.0} calls {:.2} MB; other reads {:.0} calls {:.2} MB {:.2} ms; guards protect {:.1} unguard {:.1} calls {:.2} ms, write faults {:.1} {:.2} ms; sent {:.2} MB, compared {:.1} MB, fetched {:.2} MB, landed {:.3} MB; card readers: bound {:.1} ranges {:.1} MB ({:.1} MB unordered), indirect arguments {:.1} uses, shader writes declared {:.1} MB, copy destinations {:.3} MB",
            live_n[c],
            live_bytes[c] as f64 / 1e6,
            per(t.watch_calls),
            mb(t.watch_bytes),
            mb(t.watch_found),
            ms(t.watch_ns),
            per(t.updates),
            per(t.empties),
            ms(t.update_ns),
            per(t.refresh_calls),
            mb(t.refresh_bytes),
            ms(t.refresh_ns),
            per(t.fill_calls),
            mb(t.fill_bytes),
            per(t.other_calls),
            mb(t.other_bytes),
            ms(t.other_ns),
            per(t.guard_calls[0]),
            per(t.guard_calls[1]),
            guard_ms,
            per(t.guard_calls[2]),
            ms(t.guard_ns[2]),
            mb(t.sent),
            mb(t.compared),
            mb(t.fetched),
            mb(t.landed),
            per(t.bound_calls),
            mb(t.bound),
            mb(t.bound_uav),
            per(t.args_calls),
            mb(t.declared),
            mb(t.copy_bytes),
        );
        top[c].sort_by_key(|(w, _)| std::cmp::Reverse(*w));
        for (_, line) in top[c].iter().take(4) {
            tracing::info!("    member: {line}");
        }
        let mut sites: Vec<_> = state.readers.iter().filter(|((k, _, _), _)| *k == c).collect();
        sites.sort_by_key(|(_, v)| std::cmp::Reverse(v[2]));
        for ((_, file, line), v) in sites.into_iter().take(6) {
            tracing::info!("    read by the layer at {file}:{line}: {:.1} calls {:.3} MB {:.2} ms ({:.1} us a call)", per(v[0]), mb(v[1]), ms(v[2]), if v[0] > 0 { v[2] as f64 / 1e3 / v[0] as f64 } else { 0.0 });
        }
    }
}
