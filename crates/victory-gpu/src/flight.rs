//! The flight recorder: what every part of the layer did, from one run of the
//! release build, with no A/B and no diagnostics build. On by default;
//! `VICTORY_FLIGHT=0` switches it off (read once; with `VICTORY_AB` it can be A/B'd in a run).
//!
//! It keeps five things:
//! 1. A ring of binary events a thread, the last seconds of the run:
//!    spans of ours ([`crate::timeline::span`] sites, those that took 5 us or
//!    more), a mark at each present, and the card's own time of each
//!    submission. Each ring has one writer (its thread), so a write is a
//!    clock read ('rdtsc'), a few stores and one release store of the head:
//!    no lock, no allocation, no atomic read-modify-write. 32 bytes an event;
//!    32,768 events for each of the first 32 threads and 8,192 for 64 more:
//!    48 MiB at the most, made when a thread records its first event.
//! 2. The card's time: every submission is wrapped by two timestamps the card
//!    writes into memory the PC reads (`host/stamps.rs`); they are read in a batch
//!    at each present, never by waiting.
//! 3. Counters of what a switch did ([`tally!`]), and the registry of the
//!    switches read through the `toggled!` family of macros with the value each
//!    came out as.
//! 4. A line a second (target `victory_gpu::flight`) with the frame rate, the card
//!    ms a frame by kind, the counters that moved, and the dumps: the rings
//!    written as a Chrome/Perfetto trace in the run's folder on a freeze, a
//!    crash, the F10 key and at exit (`scripts/flight/summary.py` reads one).
//! 5. What a stall was: a span of 5 ms or more says how much of it its thread
//!    was on a processor, why it left it and what large allocations it made
//!    ([`dispatch`]); a list chunk or a reset that stands 8 ms has its stack
//!    taken ([`sampler`]); a frame far over the frames before it is marked
//!    ([`Pace`]).
//!
//! Where the bytes are: the rings are PC memory written by the thread that
//! owns them and read only when a dump is made. Nothing here moves a byte of
//! the title's or touches the card's queue but the timestamp lists.
//! The ring is allowed to be torn at the one slot its writer is on while a
//! dump copies it; events a lap behind the head are dropped.

pub(crate) mod dispatch;
pub(crate) mod sampler;
mod stream;

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// `VICTORY_FLIGHT_CARD` (on unless 0, read once; live with `VICTORY_AB`): the
/// timestamp lists around each submission. Off, the card's time is not read
/// ("card ? ms") and the submissions carry no extra list.
pub(crate) fn card_on() -> bool {
    crate::toggled!("VICTORY_FLIGHT_CARD")
}

/// Whether the recorder runs (`VICTORY_FLIGHT`, on unless it is `0`).
#[inline(always)]
pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_FLIGHT")
}

/// The processor's time-stamp counter: the recorder's clock (7 ns; the
/// performance counter takes 20 to 25). It is made seconds by [`hz`].
#[inline(always)]
pub(crate) fn now() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: the instruction exists on every x86-64 processor.
        unsafe { core::arch::x86_64::_rdtsc() }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        qpc()
    }
}

fn qpc() -> u64 {
    let mut ticks = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

fn qpc_frequency() -> u64 {
    static F: OnceLock<u64> = OnceLock::new();
    *F.get_or_init(|| {
        let mut f = 0;
        // SAFETY: a valid out pointer.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut f) };
        f.max(1) as u64
    })
}

struct Start {
    tsc: u64,
    at: Instant,
}

fn start() -> &'static Start {
    static START: OnceLock<Start> = OnceLock::new();
    START.get_or_init(|| Start {
        tsc: now(),
        at: Instant::now(),
    })
}

/// Ticks of [`now`] a second, from the time since the first event: more exact
/// the longer the run (a run shorter than 50 ms waits for it).
pub(crate) fn hz() -> f64 {
    #[cfg(not(target_arch = "x86_64"))]
    {
        qpc_frequency() as f64
    }
    #[cfg(target_arch = "x86_64")]
    {
        let s = start();
        let mut elapsed = s.at.elapsed().as_secs_f64();
        if elapsed < 0.05 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            elapsed = s.at.elapsed().as_secs_f64();
        }
        (now().wrapping_sub(s.tsc)) as f64 / elapsed
    }
}

/// Spans shorter than this many ticks are not kept (5 us; set at the first
/// present, from [`hz`]).
static MIN_TICKS: AtomicU64 = AtomicU64::new(10_000);
/// Spans of this many ticks or more say what their thread did ([`long_span`];
/// 5 ms, set as [`MIN_TICKS`] is).
static LONG_TICKS: AtomicU64 = AtomicU64::new(20_000_000);

/// A performance-counter reading as a reading of [`now`].
pub(crate) fn from_qpc(q: u64) -> u64 {
    let (qn, tn) = (qpc(), now());
    let back = qn.saturating_sub(q) as f64 / qpc_frequency() as f64 * hz();
    tn.saturating_sub(back as u64)
}

// --- the rings ---------------------------------------------------------------

/// What an event is.
const SPAN: u32 = 0;
const MARK: u32 = 1;
const CARD: u32 = 2;
/// A number of ours at a moment ([`value`]).
const VALUE: u32 = 3;
// Behind a long span's event, stamped at its end. `name` and `a` hold numbers:
/// `name`: a bit for each wait reason; `a`: context switches, then microseconds on a processor.
const RAN: u32 = 4;
/// `name`: KiB made, then freed; `a`: allocations, then frees (of [`dispatch::LARGE`] or more).
const HEAP: u32 = 5;
// A look of the sampler's at another thread. `SAMPLE`: the instruction pointer's module in
// `name`, its offset then the thread in `a`, from the span's beginning to the look.
const SAMPLE: u32 = 6;
/// As [`SAMPLE`], the thread in the kernel (just past a `syscall` instruction).
const SAMPLE_CALL: u32 = 7;
/// Behind a `SAMPLE`: a module the stack goes through, and the offset of its first return address.
const SAMPLE_THROUGH: u32 = 8;
/// Behind a `SAMPLE`: four offsets of return addresses in our executable (0: none).
const SAMPLE_OURS: u32 = 9;
/// Behind a `SAMPLE`: what the thread was doing just before it: `a`: its state, then why it
/// waited ([`crate::freeze::scheduled`]).
const SAMPLE_STATE: u32 = 10;
// The names of waits (`VICTORY_FLIGHT_NAMES`, `crate::watch::names`).
/// A lock that was held long enough to keep, by the thread of the ring: `name`: the file that asked for it; `a`:
/// the line, then the lock and whether alone ([`lock_word`]).
const HOLD: u32 = 11;
/// A write fault of the thread's: `name`: how it came out; `a`: the address. Behind it, its details:
const FAULT: u32 = 12;
/// `name`: the writing instruction's address; `a`: ticks / 16 changing protections, then (high half) landing.
const FAULT_CODE: u32 = 13;
/// Who had guarded the block: `name`: the file; `a`: the line, then the blocks of the range asked; `dt`: its first block.
const FAULT_GUARD: u32 = 14;
/// A lock the fault waited for: `name`: the holder's file (0: none seen); `a`: its line and the lock
/// ([`lock_word`]), then the holder's thread; `dt`: ticks / 16 waited.
const FAULT_WAIT: u32 = 15;
/// Behind a `FAULT_WAIT`: `name`: the file of a thread that waited to have the lock alone (0: none); `a`: its line,
/// then that thread; `dt`: ticks / 16 the holder had held it when the wait began.
const FAULT_HELD: u32 = 16;

/// The sampler's numbers ([`value`]): the process's page faults and, in the high half, its
/// commit in MiB; and its hard page faults.
const PROCESS_MEMORY: &str = "process memory: faults, commit MiB";
const PROCESS_HARD_FAULTS: &str = "process hard page faults";

/// 32 bytes: the begin (ticks), the name ([`crate::freeze::pack`]), one argument,
/// the length in 16-tick units and the kind.
#[derive(Clone, Copy)]
#[repr(C)]
struct Ev {
    t0: u64,
    name: u64,
    a: u64,
    dt: u32,
    kind: u32,
}
const _: () = assert!(size_of::<Ev>() == 32);

/// Seconds before the newest event that a dump keeps.
const KEPT_SECONDS: f64 = 20.0;

const RING_LEN: usize = 1 << 15;
/// Rings past the first [`FULL_RINGS`] are of this length: the pools' helpers, pipeline
/// makers and the title's other threads, which record little (with all 32 the only rings,
/// the helpers had none).
const SMALL_RING_LEN: usize = 1 << 13;
const FULL_RINGS: usize = 32;
const MAX_RINGS: usize = 96;

struct Ring {
    buf: *mut Ev,
    /// Events the buffer holds, a power of two.
    len: usize,
    /// Events ever written; only the owner stores it.
    head: AtomicU64,
    tid: AtomicU32,
    /// Spans that were too short to keep, counted by the owner (for the cost line).
    short: AtomicU64,
    /// A thread owns it (a finished thread's ring is taken by a new one).
    live: AtomicBool,
    name: Mutex<String>,
}

// SAFETY: one writer; readers copy events racily and discard what a lap of
// the writer may have touched (`snapshot`).
unsafe impl Send for Ring {}
// SAFETY: as above.
unsafe impl Sync for Ring {}

impl Ring {
    fn make(tid: u32, name: String, len: usize) -> Box<Ring> {
        let layout = std::alloc::Layout::array::<Ev>(len).expect("a small array");
        // SAFETY: not of no size; zeroed events are valid ones (t0 0: empty).
        let buf = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<Ev>();
        assert!(!buf.is_null(), "no memory for a flight ring");
        Box::new(Ring {
            buf,
            len,
            head: AtomicU64::new(0),
            tid: AtomicU32::new(tid),
            short: AtomicU64::new(0),
            live: AtomicBool::new(true),
            name: Mutex::new(name),
        })
    }

    #[inline(always)]
    fn push(&self, ev: Ev) {
        let h = self.head.load(Relaxed);
        // SAFETY: inside the buffer; this thread is the only writer.
        unsafe { self.buf.add(h as usize & (self.len - 1)).write_volatile(ev) };
        self.head.store(h + 1, Release);
    }

    /// The events that ended at or after `since`, oldest first (the last second or so: the ring is
    /// walked back from its head and left where the events are older).
    fn recent(&self, since: u64) -> Vec<Ev> {
        let h1 = self.head.load(Acquire);
        let floor = h1.saturating_sub(self.len as u64);
        let mut out = Vec::new();
        let mut i = h1;
        while i > floor {
            i -= 1;
            // SAFETY: inside the buffer; a racy copy of plain bytes.
            let e = unsafe { self.buf.add(i as usize & (self.len - 1)).read_volatile() };
            if e.t0 == 0 || e.t0 + (u64::from(e.dt) << 4) < since {
                break;
            }
            out.push(e);
        }
        // Those the writer may have overwritten meanwhile are the oldest, last in `out`; the
        // slot it is on now is one of them (its words may be of two kinds of event).
        let valid = h1.saturating_sub(
            (self.head.load(Acquire) + 1)
                .saturating_sub(self.len as u64)
                .max(floor),
        );
        out.truncate(valid as usize);
        out.reverse();
        out
    }

    /// The events still in the ring, oldest first.
    fn snapshot(&self) -> Vec<Ev> {
        let h1 = self.head.load(Acquire);
        let from = h1.saturating_sub(self.len as u64);
        let mut out = Vec::with_capacity((h1 - from) as usize);
        for i in from..h1 {
            // SAFETY: inside the buffer; a racy copy of plain bytes.
            out.push(unsafe { self.buf.add(i as usize & (self.len - 1)).read_volatile() });
        }
        // What the writer may have overwritten while it was copied, the slot it is on now too.
        let h2 = self.head.load(Acquire);
        let lapped = (h2 + 1).saturating_sub(self.len as u64).saturating_sub(from) as usize;
        out.drain(..lapped.min(out.len()));
        out.retain(|e| e.t0 != 0);
        out
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        let layout = std::alloc::Layout::array::<Ev>(self.len).expect("a small array");
        // SAFETY: make allocated this buffer with the same layout. Published
        // rings stay alive for their thread and dump readers; only unshared rings drop.
        unsafe { std::alloc::dealloc(self.buf.cast(), layout) };
    }
}

static RINGS: [AtomicPtr<Ring>; MAX_RINGS] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; MAX_RINGS];

/// The ring of this thread, and whether it has none to be had.
struct Mine {
    ring: Cell<*const Ring>,
    full: Cell<bool>,
}

impl Drop for Mine {
    fn drop(&mut self) {
        // SAFETY: rings are never freed.
        if let Some(r) = unsafe { self.ring.get().as_ref() } {
            r.live.store(false, Release);
        }
    }
}

thread_local! {
    static MINE: Mine = const { Mine { ring: Cell::new(std::ptr::null()), full: Cell::new(false) } };
}

#[cold]
fn register(mine: &Mine) -> *const Ring {
    start();
    let tid = thread_id();
    let current = std::thread::current();
    let name = current
        .name()
        .map_or_else(|| format!("thread {tid}"), str::to_owned);
    for (at, slot) in RINGS.iter().enumerate() {
        let p = slot.load(Acquire);
        if p.is_null() {
            let len = if at < FULL_RINGS { RING_LEN } else { SMALL_RING_LEN };
            let ring = Box::into_raw(Ring::make(tid, name.clone(), len));
            if slot
                .compare_exchange(std::ptr::null_mut(), ring, Release, Acquire)
                .is_ok()
            {
                mine.ring.set(ring);
                return ring;
            }
            // SAFETY: the failed CAS did not publish this Box::into_raw pointer;
            // no recorder or dump can read it. Drop frees its PC buffer too.
            unsafe { drop(Box::from_raw(ring)) };
            continue;
        }
        // SAFETY: rings are never freed.
        let r = unsafe { &*p };
        if r.live
            .compare_exchange(false, true, Acquire, Relaxed)
            .is_ok()
        {
            r.head.store(0, Release);
            r.tid.store(tid, Relaxed);
            *r.name.lock().unwrap_or_else(|e| e.into_inner()) = name;
            mine.ring.set(r);
            return r;
        }
    }
    mine.full.set(true);
    std::ptr::null()
}

fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[inline(always)]
fn put(name: &'static str, t0: u64, dt_ticks: u64, a: u64, kind: u32) {
    push(Ev {
        t0,
        name: crate::freeze::pack(name),
        a,
        dt: (dt_ticks >> 4).min(u64::from(u32::MAX)) as u32,
        kind,
    });
}

/// `ev` into this thread's ring.
#[inline(always)]
fn push(ev: Ev) {
    let _ = MINE.try_with(|m| {
        let mut r = m.ring.get();
        if r.is_null() {
            if m.full.get() {
                return;
            }
            r = register(m);
            if r.is_null() {
                return;
            }
        }
        // SAFETY: rings are never freed.
        unsafe { (*r).push(ev) };
    });
}

/// The number `v` under `name` in this thread's ring, stamped now (the ring
/// is in the order its events ended, which [`Ring::recent`] goes by): an
/// instant event with `args.value` in the dump. For the parts of a span that
/// ran long, which has no spans of its own inside.
pub(crate) fn value(name: &'static str, v: u64) {
    if on() {
        put(name, now(), 0, v, VALUE);
    }
}

/// What a span holds from its beginning to its end.
#[derive(Clone, Copy, Default)]
pub(crate) struct Began {
    /// [`now`] at the beginning (0: not recorded).
    pub(crate) tsc: u64,
    /// The thread's counters then ([`dispatch::read`]).
    reading: dispatch::Reading,
    /// Its large allocations so far ([`dispatch::heap`]).
    heap: [u32; 4],
}

/// A span of ours began: what to hand to [`span_end`]. A clock read and a read of the
/// thread's counters (about 20 ns together; `the_record_path_costs_little`).
#[inline(always)]
pub(crate) fn span_begin() -> Began {
    if !on() {
        return Began::default();
    }
    let reading = dispatch::read().unwrap_or_default();
    Began {
        tsc: now(),
        reading,
        heap: dispatch::heap(),
    }
}

/// A span too short to keep: counted in its thread's ring (one thread writes it).
#[inline(always)]
fn count_short() {
    let _ = MINE.try_with(|m| {
        // SAFETY: rings are never freed.
        if let Some(r) = unsafe { m.ring.get().as_ref() } {
            r.short.store(r.short.load(Relaxed) + 1, Relaxed);
        }
    });
}

/// The span `name` that began at `began` ends now; for one of 5 ms or more, the
/// microseconds its thread was on a processor (`None`: a shorter one, or not told).
#[inline(always)]
pub(crate) fn span_end(name: &'static str, began: Began) -> Option<u32> {
    span_end_with_arg(name, began, 0)
}

/// What the thread did in a span of 5 ms or more that ends at `t`, in events behind the
/// span's: its time on a processor and why it left it ([`RAN`]), and its large allocations
/// ([`HEAP`]). Much less time on a processor than the span's length: it was blocked (the
/// reasons say by what) or another had its processor; near it: it was busy.
#[cold]
fn long_span(began: Began, t: u64) -> Option<u32> {
    let ran = dispatch::read()
        .filter(|_| began.reading.cycles != 0)
        .map(|r| {
            let us = (r.cycles.saturating_sub(began.reading.cycles) as f64 / hz_cached() * 1e6)
                .min(f64::from(u32::MAX - 1)) as u32;
            let switches = r.switches.wrapping_sub(began.reading.switches);
            push(Ev {
                t0: t,
                name: dispatch::reasons_since(began.reading.switches),
                a: u64::from(switches) | u64::from(us) << 32,
                dt: 0,
                kind: RAN,
            });
            us
        });
    let heap = dispatch::heap();
    let [made_kib, made, freed_kib, freed] =
        std::array::from_fn(|i| u64::from(heap[i].wrapping_sub(began.heap[i])));
    if made != 0 || freed != 0 {
        push(Ev {
            t0: t,
            name: made_kib | freed_kib << 32,
            a: made | freed << 32,
            dt: 0,
            kind: HEAP,
        });
    }
    ran
}

/// A look of the sampler at thread `tid`, in a span it has stood in since `since`: its
/// instruction pointer at `offset` of `module`, in the kernel or not ([`SAMPLE`]), and `was`
/// what it was doing before it was suspended.
fn sample(module: &'static str, since: u64, tid: u32, offset: u64, syscall: bool, was: Option<(u32, u32)>) {
    put(
        module,
        since,
        now().saturating_sub(since),
        offset.min(u64::from(u32::MAX)) | u64::from(tid) << 32,
        if syscall { SAMPLE_CALL } else { SAMPLE },
    );
    if let Some((state, wait)) = was {
        push(Ev {
            t0: now(),
            name: 0,
            a: u64::from(state) | u64::from(wait) << 32,
            dt: 0,
            kind: SAMPLE_STATE,
        });
    }
}

/// Behind [`sample`]: the stack goes through `module` (first return address at `offset`).
fn sample_through(module: &'static str, offset: u64) {
    put(module, now(), 0, offset, SAMPLE_THROUGH);
}

/// Behind [`sample`]: four offsets of return addresses in our executable.
fn sample_ours(at: [u32; 4]) {
    push(Ev {
        t0: now(),
        name: u64::from(at[0]) | u64::from(at[1]) << 32,
        a: u64::from(at[2]) | u64::from(at[3]) << 32,
        dt: 0,
        kind: SAMPLE_OURS,
    });
}

// --- the names of waits (`crate::watch::names`) -------------------------------------------

/// A line, a lock ([`crate::watch::names::LOCK_NAMES`]) and whether it is held alone, in the low word of `a`.
fn lock_word(line: u32, lock: u8, alone: bool) -> u64 {
    u64::from(line.min(0xff_ffff)) | u64::from(lock & 0xf) << 24 | u64::from(alone) << 28
}

/// A lock got at `at` at `since` ([`now`]) by this thread was let go: kept if it was held as long as a span is.
pub(crate) fn held(lock: u8, alone: bool, at: &'static std::panic::Location<'static>, since: u64) {
    let dt = now().wrapping_sub(since);
    if dt >= MIN_TICKS.load(Relaxed) {
        put(at.file(), since, dt, lock_word(at.line(), lock, alone), HOLD);
    }
}

/// A write fault, as [`crate::watch::names`] saw it.
pub(crate) struct Faulted<'a> {
    pub(crate) began: u64,
    pub(crate) at: usize,
    pub(crate) code: usize,
    pub(crate) outcome: &'static str,
    /// Ticks changing protections, and landing what the card held.
    pub(crate) protect: u64,
    pub(crate) land: u64,
    pub(crate) guard: Option<crate::watch::names::Guarded>,
    pub(crate) waits: &'a [crate::watch::names::Waited],
}

/// The fault `f` of this thread ended now: its event and, behind it, its details.
pub(crate) fn faulted(f: &Faulted<'_>) {
    let end = now();
    let dt = end.wrapping_sub(f.began);
    if dt < MIN_TICKS.load(Relaxed) {
        return;
    }
    let short = |ticks: u64| (ticks >> 4).min(u64::from(u32::MAX));
    put(f.outcome, f.began, dt, f.at as u64, FAULT);
    push(Ev { t0: end, name: f.code as u64, a: short(f.protect) | short(f.land) << 32, dt: 0, kind: FAULT_CODE });
    if let Some(g) = f.guard {
        push(Ev {
            t0: end,
            name: crate::freeze::pack(g.by.file()),
            a: u64::from(g.by.line()) | u64::from(g.blocks) << 32,
            dt: g.first,
            kind: FAULT_GUARD,
        });
    }
    let file = |at: Option<&'static std::panic::Location<'static>>| at.map_or((0, 0), |at| (crate::freeze::pack(at.file()), at.line()));
    for (lock, w) in f.waits.iter().enumerate() {
        if w.ticks == 0 {
            continue;
        }
        let (name, line) = file(w.holder_at);
        push(Ev {
            t0: end,
            name,
            a: lock_word(line, lock as u8, false) | u64::from(w.holder) << 32,
            dt: short(w.ticks) as u32,
            kind: FAULT_WAIT,
        });
        let (name, line) = file(w.writer_at);
        push(Ev { t0: end, name, a: u64::from(line) | u64::from(w.writer) << 32, dt: short(w.held_before) as u32, kind: FAULT_HELD });
    }
}

/// A job (`job` not `u64::MAX`) or a task's body of the title's ran for `ticks` from `began`
/// (`crate::job_times`): its function's offsets in the title's image, `job` then `inner`.
pub(crate) fn job(job: u64, inner: u64, began: u64, ticks: u64) {
    if on() && ticks >= MIN_TICKS.load(Relaxed) {
        let (name, job) = if job == u64::MAX { ("title task", 0) } else { ("title job", job) };
        put(name, began, ticks, job & 0xffff_ffff | inner << 32, SPAN);
    }
}

/// Events of these kinds are details of the one before them.
fn is_detail(kind: u32) -> bool {
    matches!(kind, RAN | HEAP | SAMPLE_THROUGH | SAMPLE_OURS | SAMPLE_STATE | FAULT_CODE | FAULT_GUARD | FAULT_WAIT | FAULT_HELD)
}

/// Whether an event's `name` is a text's ([`crate::freeze::pack`]) and not a number.
fn named(kind: u32) -> bool {
    !matches!(kind, RAN | HEAP | SAMPLE_OURS | SAMPLE_STATE | FAULT_CODE)
}

/// A named span attributed to one monotonic host submission number. Used
/// only by the explicitly enabled gather probe; `a` is NOT a frame index,
/// GPU fence, GPU timestamp slot, or a displayed-frame identifier.
#[inline(always)]
pub(crate) fn span_end_with_arg(name: &'static str, began: Began, submission: u64) -> Option<u32> {
    if began.tsc != 0 {
        let t = now();
        let dt = t.wrapping_sub(began.tsc);
        if dt >= MIN_TICKS.load(Relaxed) {
            put(name, began.tsc, dt, submission, SPAN);
            if dt >= LONG_TICKS.load(Relaxed) {
                return long_span(began, t);
            }
        } else {
            count_short();
        }
    }
    None
}

/// `VICTORY_SUBMIT_GATHER_FLIGHT=1`: the clock anchors of the gathering
/// ([`gather_clock_anchor`]); off, none. Its parts are spans of their own
/// whenever the recorder is on: a part under the ring's least is only counted.
fn gather_anchors_on() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("VICTORY_SUBMIT_GATHER_FLIGHT").is_some_and(|v| v == "1")) && on()
}

/// Records the exact scope, preserving each function's return and operation
/// order. `submission` is allocated under the existing submit lock.
#[inline(always)]
pub(crate) fn gather_phase<T>(enabled: bool, submission: u64, name: &'static str, operation: impl FnOnce() -> T) -> T {
    let began = if enabled { span_begin() } else { Began::default() };
    let answer = operation();
    span_end_with_arg(name, began, submission);
    answer
}

/// Pair QPC and TSC on the submission's own thread, bracketing the QPC
/// read with two TSC reads. Its midpoint and uncertainty are distinguishable
/// from true GPU timestamps, display changes, and Present events.
pub(crate) fn gather_clock_anchor(enabled: bool) {
    if !enabled || !gather_anchors_on() {
        return;
    }
    clock_anchor("gather: QPC/TSC anchor");
}

fn clock_anchor(name: &'static str) -> u64 {
    let before = now();
    let q = qpc();
    let after = now();
    if q != 0 {
        let bracket = after.wrapping_sub(before);
        put(name, before.wrapping_add(bracket / 2), bracket, q, MARK);
    }
    q
}

/// Use the very same QPC boundary for the frame series and the flight ring
/// in the explicit hitch diagnostic. No independent interpolated endpoint.
#[cfg(not(feature = "diagnostics"))]
pub(crate) fn hitch_boundary_qpc() -> Option<u64> {
    (on() && crate::asked_for!("VICTORY_HITCH_FLIGHT_50") && present_qpc_anchor_on())
        .then(|| clock_anchor("present: QPC/TSC anchor"))
        .filter(|&q| q != 0)
}

/// `VICTORY_FLIGHT_QPC_ANCHOR=1`: make a sparse QPC/TSC pair on the
/// presenting thread. The ordinary flight ring can lose older marks under
/// heavy translation; periodic anchors remain useful in its surviving tail.
/// Off by default, so normal Present does not query QPC.
fn present_qpc_anchor_on() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("VICTORY_FLIGHT_QPC_ANCHOR").is_some_and(|v| v == "1"))
}

fn should_anchor_present(frame: u64) -> bool {
    frame == 1 || (frame != 0 && frame.is_multiple_of(64))
}

/// Lists went to the card: the sending that began at `t0` ([`now`]) ends now, behind them the
/// fence value `fence`.
#[cfg(not(feature = "diagnostics"))]
pub(crate) fn sent(t0: u64, fence: u64, _stamp: Option<usize>, compute: bool) {
    if on() && t0 != 0 {
        let t = now();
        put(
            if compute {
                "ExecuteCommandLists (title compute queue)"
            } else {
                "ExecuteCommandLists"
            },
            t0,
            t.wrapping_sub(t0),
            fence,
            SPAN,
        );
        SUBMITTED.fetch_add(1, Relaxed);
        if let Some(s) = _stamp {
            HANDED[s % HANDED.len()].store(t0, Relaxed);
            note_sent(s);
        }
    }
}

/// When the lists of the submission at each stamp slot were sent ([`now`]).
static SENT: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

/// The lists of the submission with the stamps at `slot` were just sent.
pub(crate) fn note_sent(slot: usize) {
    SENT[slot % SENT.len()].store(now(), Relaxed);
}

/// When the submission at each stamp slot was handed over by the line's thread to the one that sends
/// (or began to be sent where there is no send thread), and when the send thread took it up (0: not
/// known). With [`SENT`] they cut the card's idle stretch before that submission into its causes
/// ([`idle_why`]).
static HANDED: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];
static STARTED: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

/// The stamp slot `slot` was given to a submission: what is noted of its past use goes.
pub(crate) fn slot_given(slot: usize) {
    HANDED[slot % HANDED.len()].store(0, Relaxed);
    STARTED[slot % STARTED.len()].store(0, Relaxed);
}

/// The send thread took up the submission with the stamps at `slot`.
pub(crate) fn note_started(slot: usize) {
    STARTED[slot % STARTED.len()].store(now(), Relaxed);
}

/// When the title called ExecuteCommandLists, on any queue, the last 256 ([`now`]).
static TITLE_CALLS: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];
static TITLE_CALLED: AtomicU64 = AtomicU64::new(0);

/// The title called ExecuteCommandLists (on its thread, at the call): one clock read and a store.
pub(crate) fn title_called() {
    if on() {
        let n = TITLE_CALLED.fetch_add(1, Relaxed) as usize;
        TITLE_CALLS[n % TITLE_CALLS.len()].store(now(), Relaxed);
    }
}

/// Presents so far, and the frames whose submissions carry stamps: one in `VICTORY_FLIGHT_CARD_EVERY`
/// (4 without it; 1 is every frame). Each stamp list costs the thread that sends 7 to 15 us of CPU
/// (`stamps::cost::stamps_cost`: +10 to +23 us for two lists, +15 us for one, a noisy figure), a frame
/// has about 10 submissions: every frame would be 0.1 ms or more, one in four 0.025.
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static SAMPLED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn card_every() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_FLIGHT_CARD_EVERY")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(4)
            .max(1)
    })
}

/// Whether the submissions of the frame now going carry stamps.
pub(crate) fn card_sample() -> bool {
    PRESENTS.load(Relaxed).is_multiple_of(card_every())
}

static SUBMITTED: AtomicU64 = AtomicU64::new(0);

// --- the card ------------------------------------------------------------------

/// Pseudo threads of the trace: the card's submissions by kind.
const CARD_TID: [u32; 2] = [0x7fff_0001, 0x7fff_0002];
const CARD_NAME: [&str; 2] = [
    "card: our submissions",
    "card: title compute-queue submissions",
];

fn card_ring(compute: bool) -> &'static Ring {
    CARD_MADE[usize::from(compute)].get_or_init(|| {
        Box::leak(Ring::make(
            CARD_TID[usize::from(compute)],
            CARD_NAME[usize::from(compute)].to_owned(),
            RING_LEN,
        ))
    })
}

/// The two pseudo rings, once made.
static CARD_MADE: [OnceLock<&'static Ring>; 2] = [OnceLock::new(), OnceLock::new()];

/// The kinds of what the card ran, by the stamp behind it (`host/stamps.rs`): what is in the window of
/// a stamp is what was sent on its queue since the stamp before (the direct queue runs in order), so
/// every kind of send on the direct queue carries its own stamp and what is left between them is
/// idle time. The title's submissions hold the title's lists with our compares and copies and, in a
/// frame, DLSS (see [`DLSS_NS`]); the compute queue's overlap the direct ones.
pub(crate) const K_TITLE: u8 = 0;
pub(crate) const K_COMPUTE: u8 = 1;
/// A submission of lists of ours alone: the present's composite (and the panel, the menu), settled
/// copies and the like (`Host::execute`, `execute_own`).
pub(crate) const K_OWN: u8 = 2;
/// The send of the host copies in the card's memory: the compare and the copies a submission is
/// prepared with, when they go as a submission of their own (`card_before`).
pub(crate) const K_SENDS: u8 = 3;
/// The relay's fetch of what shaders wrote, back to PC memory (`relay_card_back`, `card_back`).
pub(crate) const K_FETCH: u8 = 4;
pub(crate) const KINDS: usize = 5;
const KIND_LABEL: [&str; KINDS] = ["title lists", "title compute queue", "own lists (present)", "our sends", "fetch"];
const KIND_EVENT: [&str; KINDS] = ["submission", "title compute submission", "own submission", "our sends", "fetch"];

/// Sums of the card's time since the last line (ticks of [`now`]) by kind ([`K_TITLE`] on), then
/// the idle time between submissions of the direct queue, the longest
/// submission, submissions counted, and stamps lost.
static CARD_TICKS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
/// What the card ran inside lists of ours or the title's, by marks in the list (`stamps::Probe`): the
/// stretches between marks, by label. DLSS (inside a title list), then the list that sends the host
/// copies (all of it, its copies, its gather and pair passes, its hash passes), then the present's
/// list (the composite, the rest). Parts of [`K_TITLE`], [`K_SENDS`] and [`K_OWN`] and not added to them: what
/// a kind has more than its parts is waits before the list (fences) and the drain between lists.
pub(crate) const P_DLSS: u8 = 0;
pub(crate) const P_SEND_COPIES: u8 = 1;
pub(crate) const P_SEND_PASSES: u8 = 2;
pub(crate) const P_SEND_HASHES: u8 = 3;
pub(crate) const P_PRESENT_COMPOSE: u8 = 4;
pub(crate) const P_PRESENT_REST: u8 = 5;
pub(crate) const P_XESS_SR: u8 = 6;
const PARTS: usize = 7;
static PART_NS: [AtomicU64; PARTS] = [const { AtomicU64::new(0) }; PARTS];
static PART_N: [AtomicU64; PARTS] = [const { AtomicU64::new(0) }; PARTS];

/// A stretch of `ns` on the card was labelled `label`.
pub(crate) fn part(label: u8, ns: u64) {
    let at = usize::from(label).min(PARTS - 1);
    PART_NS[at].fetch_add(ns, Relaxed);
    PART_N[at].fetch_add(1, Relaxed);
}
static CARD_IDLE: AtomicU64 = AtomicU64::new(0);
/// What each idle stretch of the direct queue waited for, in ticks, in the order of [`WHY_LABEL`].
const WHY: usize = 6;
const WHY_LABEL: [&str; WHY] = [
    "the title had not called yet",
    "ours before the hand-over",
    "handed over, not taken up",
    "the send thread's work and call",
    "after the call returned",
    "sent by another path",
];
static CARD_IDLE_WHY: [AtomicU64; WHY] = [const { AtomicU64::new(0) }; WHY];
static CARD_LONGEST: AtomicU64 = AtomicU64::new(0);
static CARD_SUBS: AtomicU64 = AtomicU64::new(0);
pub(crate) static CARD_LOST: AtomicU64 = AtomicU64::new(0);
static CARD_LAST_END: AtomicU64 = AtomicU64::new(0);

/// A submission ran on the card from `from` to `to` (performance counter), the
/// `slot`th of the stamps. Called by the one thread that reads them
/// (`host/stamps.rs` `resolve`).
pub(crate) fn card(kind: u8, from: Option<u64>, to: u64, slot: u64) {
    if !on() {
        return;
    }
    let compute = kind == K_COMPUTE;
    // With `VICTORY_ASYNC_COMPUTE` off, title compute lists still execute on
    // the direct queue; keeping `CARD_LAST_END` updated prevents the next
    // direct submission (`our sends`) from absorbing the compute submission's
    // GPU duration.
    let on_compute_queue = compute && crate::host::async_compute::tracking();
    let t1 = from_qpc(to);
    // The start: the stamp ahead if there is one, else the moment the lists were sent or the end of the
    // submission before, whichever is later (the card runs a queue's work in order).
    let sent = SENT[slot as usize % SENT.len()].load(Relaxed);
    let last = CARD_LAST_END.load(Relaxed);
    let t0 = from
        .map_or_else(|| if on_compute_queue { sent } else { sent.max(last) }, from_qpc)
        .min(t1);
    let dt = t1.saturating_sub(t0);
    CARD_TICKS[usize::from(kind).min(KINDS - 1)].fetch_add(dt, Relaxed);
    CARD_SUBS.fetch_add(1, Relaxed);
    CARD_LONGEST.fetch_max(dt, Relaxed);
    if !on_compute_queue {
        CARD_LAST_END.store(t1, Relaxed);
        // (A gap over 25 ms is the frames between two stamped ones, not idle time.)
        if last != 0 && t0 > last && (t0 - last) as f64 / hz_cached() < 0.025 {
            CARD_IDLE.fetch_add(t0 - last, Relaxed);
            idle_why(last, t0, slot);
        }
    }
    let ring = card_ring(compute);
    ring.push(Ev {
        t0,
        name: crate::freeze::pack(KIND_EVENT[usize::from(kind).min(KINDS - 1)]),
        a: slot,
        dt: (dt >> 4).min(u64::from(u32::MAX)) as u32,
        kind: CARD,
    });
}

/// The card stood idle from `last` to `t0`, when the stamp at `slot` began to run: cut into what came
/// between, in order. The title's first call of ExecuteCommandLists after `last` (and before the
/// hand-over) ends "the title had not called yet": a submission standing in the line before the card
/// went idle has none of it, so its wait is ours from the start. Then, for a submission the line handed
/// to the send thread: the line's work and the lists' translation up to the hand-over, the hand-over
/// until the send thread took it up, its work and the call until the lists were sent, and what is left
/// to the stamp (queue waits, the driver). A submission sent by another path ([`K_SENDS`], [`K_FETCH`],
/// no hand-over noted) has the rest in one. The stretches add up to the idle time; stamps without a
/// hand-over time (diagnostics builds) end in the last. Read by the thread that reads the stamps.
fn idle_why(last: u64, t0: u64, slot: u64) {
    let i = slot as usize % SENT.len();
    let (handed, started, sent) = (HANDED[i].load(Relaxed), STARTED[i].load(Relaxed), SENT[i].load(Relaxed));
    let upto = if handed != 0 { handed } else { t0 };
    let title = TITLE_CALLS
        .iter()
        .map(|c| c.load(Relaxed))
        .filter(|&c| c >= last && c <= upto)
        .min()
        .unwrap_or(last);
    let mut at = last;
    let mut mark = |to: u64, why: usize| {
        let to = to.clamp(at, t0);
        CARD_IDLE_WHY[why].fetch_add(to - at, Relaxed);
        at = to;
    };
    mark(title, 0);
    if handed == 0 {
        mark(t0, 5);
        return;
    }
    mark(handed, 1);
    mark(if started != 0 { started } else { handed }, 2);
    mark(sent, 3);
    mark(t0, 4);
}

// --- counters and the switches ---------------------------------------------------

/// A count of something a switch did, and what it did it to (bytes, say):
/// one per site, made by [`tally!`]. Listed on its first use; a line a second
/// says those that moved.
pub struct Counter {
    name: &'static str,
    n: AtomicU64,
    sum: AtomicU64,
    last: [AtomicU64; 2],
    listed: AtomicBool,
}

static COUNTERS: Mutex<Vec<&'static Counter>> = Mutex::new(Vec::new());

impl Counter {
    pub const fn new(name: &'static str) -> Counter {
        Counter {
            name,
            n: AtomicU64::new(0),
            sum: AtomicU64::new(0),
            last: [const { AtomicU64::new(0) }; 2],
            listed: AtomicBool::new(false),
        }
    }

    /// One more, of `sum` (bytes, microseconds: the name says which).
    #[inline]
    pub fn add(&'static self, sum: u64) {
        self.add_many(1, sum);
    }

    /// `n` more at once, of `sum` in all.
    #[inline]
    pub fn add_many(&'static self, n: u64, sum: u64) {
        if !on() {
            return;
        }
        self.n.fetch_add(n, Relaxed);
        if sum != 0 {
            self.sum.fetch_add(sum, Relaxed);
        }
        if !self.listed.load(Relaxed) && !self.listed.swap(true, Relaxed) {
            COUNTERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(self);
        }
    }
}

/// `tally!("switch.what")` counts one more of what a switch did at this place;
/// `tally!("switch.what", bytes)` also adds an amount to it. Give the unit in the
/// name (`native_r2.bytes`). Not for a place that runs per draw: it is a shared
/// atomic; count there into a local and tally once a list.
#[macro_export]
macro_rules! tally {
    ($name:literal) => {
        $crate::tally!($name, 0)
    };
    ($name:literal, $sum:expr) => {{
        static COUNTER: $crate::flight::Counter = $crate::flight::Counter::new($name);
        COUNTER.add(($sum) as u64);
    }};
}

/// The switches the `toggled!` family read, and what each came out as.
static SWITCHES: Mutex<Vec<(&'static str, &'static str)>> = Mutex::new(Vec::new());

/// A switch was read (once a site) and came out `shown` (`on`, `off` or
/// `ab`: decided while the title runs, by `VICTORY_AB`).
pub(crate) fn read(name: &'static str, shown: &'static str) {
    let mut s = SWITCHES.lock().unwrap_or_else(|e| e.into_inner());
    if !s.iter().any(|(n, v)| *n == name && *v == shown) {
        s.push((name, shown));
    }
}

/// `VICTORY_*` variables set in this process, as `NAME=value` (values cut at 80).
fn env_set() -> Vec<String> {
    let mut v: Vec<String> = std::env::vars_os()
        .filter_map(|(k, val)| {
            let k = k.to_string_lossy().into_owned();
            let secret = ["TOKEN", "SECRET", "PASSWORD"]
                .iter()
                .any(|s| k.contains(s));
            (k.starts_with("VICTORY_") && !secret).then(|| {
                let val = val.to_string_lossy();
                format!("{k}={}", val.chars().take(80).collect::<String>())
            })
        })
        .collect();
    v.sort();
    v
}

fn switches_text() -> String {
    let mut s: Vec<(&str, &str)> = SWITCHES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    s.sort();
    s.iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

// --- the line a second -----------------------------------------------------------------

struct Sec {
    at_us: f64,
    secs: f64,
    frames: u64,
    busy_ms: [f64; 2],
    /// The card's ms a frame by kind ([`K_TITLE`] on), and DLSS's of the title lists'.
    kinds_ms: [f64; KINDS],
    dlss_ms: f64,
    xess_sr_ms: f64,
    idle_ms: f64,
    /// [`idle_ms`] cut by [`WHY_LABEL`].
    idle_why_ms: [f64; WHY],
    subs: f64,
    longest_ms: f64,
    lost: u64,
    events: f64,
    /// At the second's end; `faults` in it is the second's own.
    memory: crate::freeze::MemoryState,
    counters: Vec<(&'static str, u64, u64)>,
}

struct State {
    last: u64,
    last_events: u64,
    last_submitted: u64,
    last_lane: u64,
    last_counted: u64,
    last_squares: u64,
    frames: u64,
    history: VecDeque<Sec>,
    presents: u64,
    key_down: bool,
    stamps_started: bool,
    last_short: u64,
    dump_next: usize,
    last_faults: u64,
    pace: Pace,
}

static STATE: Mutex<State> = Mutex::new(State {
    last: 0,
    last_events: 0,
    last_submitted: 0,
    last_lane: 0,
    last_counted: 0,
    last_squares: 0,
    frames: 0,
    history: VecDeque::new(),
    presents: 0,
    key_down: false,
    stamps_started: false,
    last_short: 0,
    dump_next: 0,
    last_faults: 0,
    pace: Pace::new(),
});

/// Seconds of lines kept for a dump.
const HISTORY: usize = 600;

/// The frames before this one, to tell a long one.
const PACE_KEPT: usize = 64;
/// No frame is judged against fewer than these.
const PACE_LEAST: usize = 16;
/// An interval this long is no frame (a load, a freeze with lines of its own).
const PACE_GAP_US: u64 = 2_000_000;

/// The last frames' times in microseconds, and when the last present was ([`now`]).
struct Pace {
    last: u64,
    kept: [u32; PACE_KEPT],
    frames: usize,
}

impl Pace {
    const fn new() -> Pace {
        Pace {
            last: 0,
            kept: [0; PACE_KEPT],
            frames: 0,
        }
    }

    /// The frame that took `us`: when it is long, over half as long again as the median
    /// of the frames before it and over 8 ms past it, that median.
    fn frame(&mut self, us: u32) -> Option<u32> {
        let n = self.frames.min(PACE_KEPT);
        let long = (n >= PACE_LEAST)
            .then(|| {
                let mut sorted = self.kept;
                let median = *sorted[..n].select_nth_unstable(n / 2).1;
                (us > (median + median / 2).max(median.saturating_add(8_000))).then_some(median)
            })
            .flatten();
        self.kept[self.frames % PACE_KEPT] = us;
        self.frames += 1;
        long
    }
}

/// Whether the window in front is one of this process (a user32 read, no kernel call).
fn in_front() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut owner = 0;
    // SAFETY: plain queries with a valid out pointer; a null window leaves `owner` 0.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut owner);
        owner == windows_sys::Win32::System::Threading::GetCurrentProcessId()
    }
}

/// Costs the cost line multiplies by, in nanoseconds (microbench `the_record_path_costs_little` and
/// `stamps::cost::stamps_cost`, this PC, `quick` profile): a span too short to keep, the extra of a
/// span that is kept, and the CPU of a submission's stamps (two lists in the call, the slot, the read).
const SHORT_NS: f64 = 23.0;
const KEPT_NS: f64 = 30.0;
const STAMP_NS: f64 = 10_000.0 / 4.0;

fn total_short() -> u64 {
    RINGS
        .iter()
        .map(|r| {
            // SAFETY: rings are never freed.
            unsafe { r.load(Acquire).as_ref() }.map_or(0, |r| r.short.load(Relaxed))
        })
        .sum()
}

/// `VICTORY_FLIGHT_DUMP_AT=<s>[,<s>..]`: the rings are written (reason `at`) when the run is that many
/// seconds old (from the recorder's first event, near the process's start). For a run the capture scripts
/// end without a normal exit; `capture.sh` sets it to the middle of the measure window.
fn dump_at() -> &'static [f64] {
    static AT: OnceLock<Vec<f64>> = OnceLock::new();
    AT.get_or_init(|| {
        let mut v: Vec<f64> = std::env::var("VICTORY_FLIGHT_DUMP_AT")
            .map(|s| s.split(',').filter_map(|p| p.trim().parse().ok()).collect())
            .unwrap_or_default();
        v.sort_by(f64::total_cmp);
        v
    })
}

fn total_events() -> u64 {
    RINGS
        .iter()
        .map(|r| {
            // SAFETY: rings are never freed.
            unsafe { r.load(Acquire).as_ref() }.map_or(0, |r| r.head.load(Relaxed))
        })
        .sum()
}

/// A frame was presented (the host's frame counter). Marks it in the
/// presenting thread's ring, reads the card's stamps, and once a second says
/// what the last second held.
pub(crate) fn presented() {
    if !on() {
        return;
    }
    let t = now();
    put("present", t, 0, 0, MARK);
    if card_sample() {
        SAMPLED.fetch_add(1, Relaxed);
    }
    let present_number = PRESENTS.fetch_add(1, Relaxed) + 1;
    if present_qpc_anchor_on() && should_anchor_present(present_number) {
        clock_anchor("present: QPC/TSC anchor");
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.presents += 1;
    st.frames += 1;
    // A frame far over the ones before it is marked, with what it took and their median
    // (a 5 s window's p95 does not see one). Frames behind another window, and intervals of
    // 2 s or more, are neither judged nor counted.
    let before = std::mem::replace(&mut st.pace.last, t);
    if before != 0 && in_front() {
        let us = (t.wrapping_sub(before) as f64 / hz_cached() * 1e6) as u64;
        if us < PACE_GAP_US
            && let Some(median) = st.pace.frame(us as u32)
        {
            value("long frame: us, median us", us | u64::from(median) << 32);
            crate::tally!("frame.long_us", us);
        }
    }
    if st.presents == 1 {
        MIN_TICKS.store((hz() * 5e-6) as u64, Relaxed);
        LONG_TICKS.store((hz() * 5e-3) as u64, Relaxed);
        st.last = t;
        sampler::start();
        if crate::watch::names::on() {
            stream::spawn();
        }
        // Switches read by crates that cannot call the registry.
        let lane = victory_shader::emit::lane_exit().0;
        read(
            "VICTORY_LOOP_LANE_EXIT",
            ["off", "1", "2"][usize::from(lane.min(2))],
        );
        read(
            "VICTORY_STORE_MARKS",
            if victory_shader::emit::store_marks() {
                "on"
            } else {
                "off"
            },
        );
        read(
            "VICTORY_NATIVE_RING",
            match std::env::var("VICTORY_NATIVE_RING").as_deref() {
                Err(_) | Ok("0") => "off",
                Ok("1") => "1",
                Ok("2") => "2",
                Ok(_) => "on",
            },
        );
        tracing::info!(target: "victory_gpu::flight", "flight recorder on (VICTORY_FLIGHT=0 switches it off; F10 writes a trace); VICTORY variables set in this process: {}", env_set().join(" "));
    }
    if !st.stamps_started && st.presents >= 120 && crate::host::stamps::host_ready() {
        st.stamps_started = true;
        // Made off the title's threads: some hundreds of small lists.
        let _ = std::thread::Builder::new()
            .name("victory-flight-init".into())
            .spawn(crate::host::stamps::timeline_ready);
    }
    crate::host::stamps::resolve();
    if st.presents.is_multiple_of(8) {
        // SAFETY: a plain query of the key's state.
        let down = unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(i32::from(
                windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F10,
            ))
        } < 0;
        if down && !st.key_down {
            dump_async("key");
        }
        st.key_down = down;
    }
    let hz = hz_cached();
    if let Some(&at) = dump_at().get(st.dump_next)
        && t.wrapping_sub(start().tsc) as f64 / hz >= at
    {
        st.dump_next += 1;
        dump_async("at");
    }
    let since = t.wrapping_sub(st.last);
    if (since as f64) < hz {
        return;
    }
    let secs = since as f64 / hz;
    let frames = std::mem::take(&mut st.frames).max(1);
    let f = frames as f64;
    let window_from = st.last;
    st.last = t;
    let ms = |ticks: u64| ticks as f64 / hz * 1e3;
    // (The card's figures are over the frames that were stamped.)
    let sampled = SAMPLED.swap(0, Relaxed).max(1) as f64;
    let kinds = std::array::from_fn::<f64, KINDS, _>(|k| ms(CARD_TICKS[k].swap(0, Relaxed)) / sampled);
    // (Direct queue: all but the compute queue's, which overlaps it.)
    let busy = [kinds.iter().enumerate().filter(|&(k, _)| k != usize::from(K_COMPUTE)).map(|(_, v)| v).sum::<f64>(), kinds[usize::from(K_COMPUTE)]];
    let parts = std::array::from_fn::<f64, PARTS, _>(|k| PART_NS[k].swap(0, Relaxed) as f64 / 1e6 / sampled);
    let dlss_n = PART_N[usize::from(P_DLSS)].swap(0, Relaxed);
    let xess_sr_n = PART_N[usize::from(P_XESS_SR)].swap(0, Relaxed);
    PART_N.iter().for_each(|n| n.store(0, Relaxed));
    let dlss_ms = parts[usize::from(P_DLSS)];
    let xess_sr_ms = parts[usize::from(P_XESS_SR)];
    let idle = ms(CARD_IDLE.swap(0, Relaxed)) / sampled;
    let why = std::array::from_fn::<f64, WHY, _>(|k| ms(CARD_IDLE_WHY[k].swap(0, Relaxed)) / sampled);
    let subs = CARD_SUBS.swap(0, Relaxed) as f64 / sampled;
    let longest = ms(CARD_LONGEST.swap(0, Relaxed));
    let lost = CARD_LOST.swap(0, Relaxed);
    let events_now = total_events();
    let events = events_now.saturating_sub(st.last_events) as f64 / f;
    st.last_events = events_now;
    let submitted = SUBMITTED.load(Relaxed);
    let sent = (submitted - st.last_submitted) as f64 / f;
    let short_now = total_short();
    let short = short_now.saturating_sub(st.last_short) as f64 / f;
    st.last_short = short_now;
    // What the recorder cost the CPU a frame: the spans at the microbench's costs
    // (`the_record_path_costs_little`) and the card's stamps at theirs.
    let cost_ms = (short * SHORT_NS + events * KEPT_NS + sent * STAMP_NS) / 1e6;
    st.last_submitted = submitted;
    let mut moved = Vec::new();
    for c in COUNTERS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let (n, s) = (c.n.load(Relaxed), c.sum.load(Relaxed));
        let (dn, ds) = (
            n - c.last[0].swap(n, Relaxed),
            s - c.last[1].swap(s, Relaxed),
        );
        if dn != 0 || ds != 0 {
            moved.push((c.name, dn, ds));
        }
    }
    let lane = victory_shader::emit::lane_exit().1;
    if lane != st.last_lane {
        moved.push(("loop_lane_exit.loops", lane - st.last_lane, 0));
        st.last_lane = lane;
    }
    let (counted, squares) = victory_shader::emit::guards_left_off();
    let seen = &mut *st;
    for (name, now, last) in [
        ("translator.counted_loops", counted, &mut seen.last_counted),
        ("translator.self_muls", squares, &mut seen.last_squares),
    ] {
        if now != *last {
            moved.push((name, now - *last, 0));
            *last = now;
        }
    }
    let card = if subs > 0.0 {
        format!(
            "card {:.2} ms/frame ({:.1} submissions: {}), of which DLSS {dlss_ms:.2} ms ({dlss_n} timed) and XeSS SR {xess_sr_ms:.2} ms ({xess_sr_n} timed) inside the title lists; in the list of our sends {:.2} ms (copies {:.2}, gather and pairs {:.2}, hashes {:.2}; the rest of its kind is waits before it and drains), in the present's list {:.2} ms (composite {:.2}, rest {:.2}); {idle:.2} ms/frame idle between sends ({}), longest {longest:.2} ms, {lost} stamps lost",
            busy[0] + busy[1],
            subs,
            kinds
                .iter()
                .zip(KIND_LABEL)
                .map(|(v, name)| format!("{name} {v:.2} ms"))
                .collect::<Vec<_>>()
                .join(", "),
            parts[1] + parts[2] + parts[3],
            parts[1],
            parts[2],
            parts[3],
            parts[4] + parts[5],
            parts[4],
            parts[5],
            WHY_LABEL.iter().zip(why).map(|(name, v)| format!("{name} {v:.2}")).collect::<Vec<_>>().join(", "),
        )
    } else {
        "card ? ms (no stamps read yet)".to_owned()
    };
    let counters = moved
        .iter()
        .map(|(n, dn, ds)| {
            if *ds != 0 {
                format!("{n}={dn}/{ds}")
            } else {
                format!("{n}={dn}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(
        target: "victory_gpu::flight",
        "flight: {:.1} fps over {secs:.1} s; {card}; {sent:.1} sends, {events:.0} events kept and {short:.0} spans too short to keep a frame; recorder about {cost_ms:.3} ms/frame of CPU{}{}",
        f / secs,
        if counters.is_empty() { "" } else { "; counters/sum: " },
        counters,
    );
    if st.presents / 60 % 20 == 1 && st.presents < 60 * 90 {
        // Once the run has read most of its switches (the first minutes).
        tracing::info!(target: "victory_gpu::flight", "flight: switches read so far: {}", switches_text());
    }
    // What the record says of memory each second, to date what a long session
    // changes against its frames: a full card, a PC short of memory, paging.
    let mut memory = crate::freeze::memory_state();
    let faults = memory.faults;
    memory.faults = if st.last_faults == 0 { 0 } else { faults.saturating_sub(st.last_faults) };
    st.last_faults = faults;
    // The long pole of the slowest frame of the second, worked out beside the title (below).
    let _ = pole_worker().send((window_from, t));
    if st.history.len() == HISTORY {
        st.history.pop_front();
    }
    st.history.push_back(Sec {
        at_us: t.wrapping_sub(start().tsc) as f64 / hz * 1e6,
        secs,
        frames,
        busy_ms: busy,
        kinds_ms: kinds,
        dlss_ms,
        xess_sr_ms,
        idle_ms: idle,
        idle_why_ms: why,
        subs,
        longest_ms: longest,
        lost,
        events,
        memory,
        counters: moved,
    });
}

fn hz_cached() -> f64 {
    static HZ: AtomicU64 = AtomicU64::new(0);
    let v = HZ.load(Relaxed);
    if v != 0 {
        return f64::from_bits(v);
    }
    let h = hz();
    HZ.store(h.to_bits(), Relaxed);
    h
}

// --- dumps ---------------------------------------------------------------------------------

fn run_log() -> Option<&'static PathBuf> {
    static LOG: OnceLock<Option<PathBuf>> = OnceLock::new();
    LOG.get_or_init(|| {
        std::env::var_os("VICTORY_LOG_FILE")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
    })
    .as_ref()
}

/// Where a dump for `reason` goes: beside the run's log (`flight-<run>-<reason>.json`), or
/// in the folder of the executable.
fn dump_path(reason: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = run_log()
        .and_then(|l| l.parent().map(Path::to_path_buf))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(Path::to_path_buf))
        })
        .unwrap_or_default();
    let stem = run_log().and_then(|l| l.file_stem()).map_or_else(
        || format!("{}", std::process::id()),
        |s| s.to_string_lossy().replacen("play-", "", 1),
    );
    dir.join(format!(
        "flight-{stem}-{reason}-{}.json",
        N.fetch_add(1, Relaxed)
    ))
}

/// Writes the rings as a trace in the run's folder, on another thread
/// (not the caller's: a freeze or a present).
pub(crate) fn dump_async(reason: &'static str) {
    if !on() {
        return;
    }
    let _ = std::thread::Builder::new().name("victory-flight-dump".into()).spawn(move || {
        let path = dump_path(reason);
        match dump_to(&path, reason) {
            Ok(n) => tracing::info!(target: "victory_gpu::flight", "flight recorder: {n} events written to {} ({reason})", path.display()),
            Err(e) => tracing::info!(target: "victory_gpu::flight", "flight recorder: {} not written: {e}", path.display()),
        }
    });
}

/// Writes the rings as a trace here and now (exit, crash).
pub fn dump_now(reason: &str) {
    if on() {
        let path = dump_path(reason);
        let _ = dump_to(&path, reason);
    }
}

/// The crash reporter's own file name for the dump.
pub fn dump_crash(path: &Path) {
    if on() {
        let _ = dump_to(path, "crash");
    }
}

fn json(s: &str, w: &mut impl std::io::Write) -> std::io::Result<()> {
    w.write_all(b"\"")?;
    for c in s.chars() {
        match c {
            '"' => w.write_all(b"\\\"")?,
            '\\' => w.write_all(b"\\\\")?,
            c if (c as u32) < 0x20 => write!(w, "\\u{:04x}", c as u32)?,
            c => write!(w, "{c}")?,
        }
    }
    w.write_all(b"\"")
}

/// Writes the trace to `path` (Chrome trace format, for Perfetto or
/// `chrome://tracing`); the events written.
fn dump_to(path: &Path, reason: &str) -> std::io::Result<usize> {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Acquire) {
        return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "another flight dump is in progress"));
    }
    struct Free;
    impl Drop for Free {
        fn drop(&mut self) {
            BUSY.store(false, Release);
        }
    }
    let _free = Free;
    let hz = hz();
    let s = start();
    let us = |t: u64| t.wrapping_sub(s.tsc) as f64 / hz * 1e6;
    let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
    w.write_all(b"{\"traceEvents\":[")?;
    let mut first = true;
    let mut written = 0usize;
    let mut sep = |w: &mut std::io::BufWriter<std::fs::File>| -> std::io::Result<()> {
        if !std::mem::replace(&mut first, false) {
            w.write_all(b",\n")?;
        }
        Ok(())
    };
    let rings: Vec<&Ring> = RINGS
        .iter()
        // SAFETY: rings are never freed.
        .filter_map(|r| unsafe { r.load(Acquire).as_ref() })
        .chain(CARD_MADE.iter().filter_map(|r| r.get().copied()))
        .collect();
    // Only the last seconds of the run go into a file (a ring of a busy thread holds
    // less than that; the quiet ones hold more).
    let snaps: Vec<(&Ring, Vec<Ev>)> = rings.into_iter().map(|r| (r, r.snapshot())).collect();
    let newest = snaps
        .iter()
        .flat_map(|(_, s)| s.iter().map(|e| e.t0))
        .max()
        .unwrap_or(0);
    let cutoff = newest.saturating_sub((hz * KEPT_SECONDS) as u64);
    // What lies at a faulting block, asked once a block: a dump of a busy run holds some 100,000 faults, and an
    // ask reads the layer's registries under their locks.
    let mut classes = std::collections::HashMap::new();
    for (r, events) in snaps {
        let tid = r.tid.load(Relaxed);
        sep(&mut w)?;
        write!(
            w,
            "{{\"ph\":\"M\",\"name\":\"thread_name\",\"pid\":1,\"tid\":{tid},\"args\":{{\"name\":"
        )?;
        json(&r.name.lock().unwrap_or_else(|e| e.into_inner()), &mut w)?;
        w.write_all(b"}}")?;
        let mut events = events.into_iter().filter(|e| e.t0 >= cutoff).peekable();
        while let Some(e) = events.next() {
            // (What follows a span or a sample and belongs to it; alone, its event was
            // lapped or is older than the cut.)
            if is_detail(e.kind) {
                continue;
            }
            sep(&mut w)?;
            written += 1;
            // (`name` is a text's address in these kinds, numbers in some passed over.)
            let name = if e.name == 0 {
                "?"
            } else {
                crate::freeze::unpack(e.name)
            };
            let ts = us(e.t0);
            if e.kind == SAMPLE || e.kind == SAMPLE_CALL {
                let stood = (u64::from(e.dt) << 4) as f64 / hz * 1e6;
                write!(
                    w,
                    "{{\"ph\":\"i\",\"s\":\"t\",\"pid\":1,\"tid\":{},\"ts\":{:.1},\"name\":\"stack of a long span\",\"args\":{{\"stood_us\":{stood:.0},\"syscall\":{},\"at\":",
                    e.a >> 32,
                    ts + stood,
                    e.kind == SAMPLE_CALL,
                )?;
                json(&format!("{name}+{:#x}", e.a as u32), &mut w)?;
                let mut through = Vec::new();
                let mut ours = Vec::new();
                let mut was = None;
                while let Some(more) = events.next_if(|m| matches!(m.kind, SAMPLE_THROUGH | SAMPLE_OURS | SAMPLE_STATE)) {
                    if more.kind == SAMPLE_STATE {
                        was = Some((more.a as u32, (more.a >> 32) as u32));
                    } else if more.kind == SAMPLE_THROUGH {
                        through.push(format!("{}+{:#x}", crate::freeze::unpack(more.name), more.a));
                    } else {
                        ours.extend(
                            [more.name as u32, (more.name >> 32) as u32, more.a as u32, (more.a >> 32) as u32]
                                .into_iter()
                                .filter(|&at| at != 0),
                        );
                    }
                }
                w.write_all(b",\"through\":[")?;
                for (i, t) in through.iter().enumerate() {
                    if i > 0 {
                        w.write_all(b",")?;
                    }
                    json(t, &mut w)?;
                }
                let ours: Vec<String> = ours.iter().map(u32::to_string).collect();
                write!(w, "],\"ours\":[{}]", ours.join(","))?;
                if let Some((state, wait)) = was {
                    write!(w, ",\"state\":{state},\"wait\":{wait}")?;
                }
                w.write_all(b"}}")?;
            } else if e.kind == HOLD {
                let dur = (u64::from(e.dt) << 4) as f64 / hz * 1e6;
                let lock = crate::watch::names::LOCK_NAMES.get((e.a >> 24) as usize & 0xf).copied().unwrap_or("?");
                write!(w, "{{\"ph\":\"X\",\"pid\":1,\"tid\":{tid},\"ts\":{ts:.1},\"dur\":{dur:.1},\"name\":\"held: {lock}\",\"args\":{{\"alone\":{},\"at\":", e.a >> 28 & 1 != 0)?;
                json(&format!("{name}:{}", e.a & 0xff_ffff), &mut w)?;
                w.write_all(b"}}")?;
            } else if e.kind == FAULT {
                let dur = (u64::from(e.dt) << 4) as f64 / hz * 1e6;
                let us16 = |v: u64| (v << 4) as f64 / hz * 1e6;
                let (class, start, len) = *classes.entry(e.a >> 16).or_insert_with(|| crate::watch::names::class_of(e.a as usize));
                write!(w, "{{\"ph\":\"X\",\"pid\":1,\"tid\":{tid},\"ts\":{ts:.1},\"dur\":{dur:.1},\"name\":\"fault\",\"args\":{{\"address\":{},\"class\":\"{class}\",\"class_start\":{start},\"class_len\":{len},\"outcome\":", e.a)?;
                json(name, &mut w)?;
                let file = |packed: u64, line: u64| if packed == 0 { String::new() } else { format!("{}:{line}", crate::freeze::unpack(packed)) };
                let mut waits = 0;
                while let Some(m) = events.next_if(|m| matches!(m.kind, FAULT_CODE | FAULT_GUARD | FAULT_WAIT | FAULT_HELD)) {
                    match m.kind {
                        FAULT_CODE => write!(w, ",\"code\":{},\"protect_us\":{:.1},\"land_us\":{:.1}", m.name, us16(m.a & 0xffff_ffff), us16(m.a >> 32))?,
                        FAULT_GUARD => {
                            write!(w, ",\"guard_first\":{},\"guard_blocks\":{},\"guard_by\":", m.dt, m.a >> 32)?;
                            json(&file(m.name, m.a & 0xffff_ffff), &mut w)?;
                        }
                        FAULT_WAIT => {
                            let lock = crate::watch::names::LOCK_NAMES.get((m.a >> 24) as usize & 0xf).copied().unwrap_or("?");
                            waits += 1;
                            write!(w, ",\"wait{waits}\":{{\"lock\":\"{lock}\",\"us\":{:.1},\"holder\":{},\"holder_at\":", us16(u64::from(m.dt)), m.a >> 32)?;
                            json(&file(m.name, m.a & 0xff_ffff), &mut w)?;
                            if let Some(h) = events.next_if(|h| h.kind == FAULT_HELD) {
                                write!(w, ",\"held_before_us\":{:.1},\"writer\":{},\"writer_at\":", us16(u64::from(h.dt)), h.a >> 32)?;
                                json(&file(h.name, h.a & 0xffff_ffff), &mut w)?;
                            }
                            w.write_all(b"}")?;
                        }
                        _ => {}
                    }
                }
                w.write_all(b"}}")?;
            } else if e.kind == VALUE {
                write!(
                    w,
                    "{{\"ph\":\"i\",\"s\":\"t\",\"pid\":1,\"tid\":{tid},\"ts\":{ts:.1},\"name\":"
                )?;
                json(name, &mut w)?;
                write!(w, ",\"args\":{{\"value\":{}}}}}", e.a)?;
            } else if e.kind == MARK {
                write!(
                    w,
                    "{{\"ph\":\"i\",\"s\":\"t\",\"pid\":1,\"tid\":{tid},\"ts\":{ts:.1},\"name\":"
                )?;
                json(name, &mut w)?;
                if e.a != 0 {
                    // Only opt-in QPC/TSC anchor marks currently carry data;
                    // regular Present marks still carry no invented IDs.
                    write!(w, ",\"args\":{{\"qpc_tick\":{},\"tsc_bracket_ticks\":{}}}", e.a, u64::from(e.dt) << 4)?;
                }
                w.write_all(b"}")?;
            } else {
                let dur = (u64::from(e.dt) << 4) as f64 / hz * 1e6;
                write!(
                    w,
                    "{{\"ph\":\"X\",\"pid\":1,\"tid\":{tid},\"ts\":{ts:.1},\"dur\":{dur:.1},\"name\":"
                )?;
                json(name, &mut w)?;
                write!(w, ",\"args\":{{\"a\":{}", e.a)?;
                while let Some(more) = events.next_if(|m| matches!(m.kind, RAN | HEAP)) {
                    let (low, high) = (more.a as u32, more.a >> 32);
                    if more.kind == RAN {
                        write!(w, ",\"ran_us\":{high},\"switches\":{low},\"waits\":{}", more.name)?;
                    } else {
                        write!(
                            w,
                            ",\"made_kib\":{},\"made\":{low},\"freed_kib\":{},\"freed\":{high}",
                            more.name as u32,
                            more.name >> 32
                        )?;
                    }
                }
                w.write_all(b"}}")?;
            }
        }
    }
    // (try: a crash on the thread that holds it must not wait for itself)
    let st = STATE.try_lock().ok();
    let empty = VecDeque::new();
    let history = st.as_ref().map_or(&empty, |s| &s.history);
    for sec in history {
        sep(&mut w)?;
        write!(
            w,
            "{{\"ph\":\"C\",\"pid\":1,\"name\":\"card ms per frame\",\"ts\":{:.1},\"args\":{{\"ours\":{:.3},\"compute\":{:.3},\"idle\":{:.3}}}}}",
            sec.at_us, sec.busy_ms[0], sec.busy_ms[1], sec.idle_ms
        )?;
    }
    w.write_all(b"],\"displayTimeUnit\":\"ms\",\"otherData\":{\"reason\":")?;
    json(reason, &mut w)?;
    write!(
        w,
        ",\"ticks_per_second\":{hz:.0},\"qpc_ticks_per_second\":{},\"dumped_at_us\":{:.1},\"switches\":",
        qpc_frequency(),
        us(now())
    )?;
    json(&switches_text(), &mut w)?;
    w.write_all(b",\"env\":")?;
    json(&env_set().join(" "), &mut w)?;
    // Which executable the offsets of the sampled stacks are in.
    if let Ok(exe) = std::env::current_exe() {
        w.write_all(b",\"exe\":")?;
        json(&exe.to_string_lossy(), &mut w)?;
        write!(w, ",\"exe_bytes\":{}", std::fs::metadata(&exe).map_or(0, |m| m.len()))?;
    }
    w.write_all(b",\"seconds\":[")?;
    for (i, sec) in history.iter().enumerate() {
        if i > 0 {
            w.write_all(b",")?;
        }
        write!(
            w,
            "{{\"at_us\":{:.0},\"secs\":{:.2},\"frames\":{},\"card_ours_ms\":{:.3},\"card_compute_ms\":{:.3},\"idle_ms\":{:.3},\"idle_why_ms\":[{:.3},{:.3},{:.3},{:.3},{:.3},{:.3}],\"card_kinds_ms\":[{:.3},{:.3},{:.3},{:.3},{:.3}],\"dlss_ms\":{:.3},\"xess_sr_ms\":{:.3},\"subs\":{:.2},\"longest_ms\":{:.2},\"lost\":{},\"events\":{:.1},\"ram_free_mib\":{},\"commit_left_mib\":{},\"page_faults\":{},\"card_used_mib\":{},\"card_budget_mib\":{},\"ram_pressure\":{},\"counters\":{{",
            sec.at_us,
            sec.secs,
            sec.frames,
            sec.busy_ms[0],
            sec.busy_ms[1],
            sec.idle_ms,
            sec.idle_why_ms[0],
            sec.idle_why_ms[1],
            sec.idle_why_ms[2],
            sec.idle_why_ms[3],
            sec.idle_why_ms[4],
            sec.idle_why_ms[5],
            sec.kinds_ms[0],
            sec.kinds_ms[1],
            sec.kinds_ms[2],
            sec.kinds_ms[3],
            sec.kinds_ms[4],
            sec.dlss_ms,
            sec.xess_sr_ms,
            sec.subs,
            sec.longest_ms,
            sec.lost,
            sec.events,
            sec.memory.ram_free >> 20,
            sec.memory.commit_left >> 20,
            sec.memory.faults,
            sec.memory.card_used >> 20,
            sec.memory.card_budget >> 20,
            u8::from(sec.memory.pressured)
        )?;
        for (j, (n, dn, ds)) in sec.counters.iter().enumerate() {
            if j > 0 {
                w.write_all(b",")?;
            }
            json(n, &mut w)?;
            write!(w, ":[{dn},{ds}]")?;
        }
        w.write_all(b"}}")?;
    }
    w.write_all(b"]}}\n")?;
    w.flush()?;
    Ok(written)
}

// --- the long pole of the slowest frame ------------------------------------------------------------

/// Sends the span of ticks of a second to the thread that works out what the slowest frame in it waited on
/// (it reads the rings, which takes a few milliseconds a second: not on the title's or the present's thread).
fn pole_worker() -> &'static std::sync::mpsc::Sender<(u64, u64)> {
    static TX: OnceLock<std::sync::mpsc::Sender<(u64, u64)>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(u64, u64)>();
        let _ = std::thread::Builder::new()
            .name("victory-flight-pole".into())
            .spawn(move || {
                // SAFETY: this thread's own priority.
                unsafe {
                    use windows_sys::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                while let Ok((from, to)) = rx.recv() {
                    // (Only the newest second if it fell behind.)
                    let (mut from, mut to) = (from, to);
                    while let Ok((f, t)) = rx.try_recv() {
                        (from, to) = (f, t);
                    }
                    if let Some(line) = pole(from, to) {
                        // The driver calls of 5 ms or more that ended in the
                        // second (`freeze::call`: a heap's creation, `MakeResident`,
                        // a queue's submission, `Present`): the spans of the rings
                        // name what the layer's threads did, and a thread that stood
                        // in the driver shows there as one long call with no name of
                        // what it waited for. Without this a slow second whose pole
                        // says "did not wait in a named span" could not be told from
                        // a stall of the driver (floor-ctl2: a 64 MB heap made on the
                        // send thread for 16 ms, seen only in a perf-drop line). Log
                        // text only.
                        let slow = crate::freeze::slow_in_window(1_050_000, 3).map_or_else(String::new, |s| format!("; driver calls of 5 ms or more in that second: {s}"));
                        tracing::info!(target: "victory_gpu::flight", "flight pole: {line}{slow}");
                    }
                }
            });
        tx
    })
}

/// What a thread did in a frame: ticks of work and of waits (a span whose name says "wait", not counting
/// the spans inside it), and the biggest span of each.
#[derive(Default)]
struct Spent {
    work: u64,
    wait: u64,
    top_work: (u64, &'static str),
    top_wait: (u64, &'static str),
}

/// The slowest frame between `from` and `to` ([`now`] ticks): who presented it, what that thread waited in,
/// and the threads that worked most in it (the span with the most time of its own in each). The same chain
/// the diagnostics timeline's report draws from waits and wake-ups, shortened to what the spans say.
fn pole(from: u64, to: u64) -> Option<String> {
    let hz = hz_cached();
    let rings: Vec<&Ring> = RINGS
        .iter()
        // SAFETY: rings are never freed.
        .filter_map(|r| unsafe { r.load(Acquire).as_ref() })
        .collect();
    let evs: Vec<Vec<Ev>> = rings.iter().map(|r| r.recent(from)).collect();
    let mut marks: Vec<(u64, usize)> = Vec::new();
    for (i, e) in evs.iter().enumerate() {
        marks.extend(
            e.iter()
                .filter(|e| {
                    e.kind == MARK && e.t0 <= to && crate::freeze::unpack(e.name) == "present"
                })
                .map(|e| (e.t0, i)),
        );
    }
    marks.sort_unstable();
    let (i, gap) = marks
        .windows(2)
        .enumerate()
        .map(|(i, w)| (i, w[1].0 - w[0].0))
        .max_by_key(|&(_, g)| g)?;
    let (a, b, presenter) = (marks[i].0, marks[i + 1].0, marks[i + 1].1);
    let mut spent: Vec<Spent> = Vec::new();
    for e in &evs {
        let mut spans: Vec<(u64, u64, &'static str)> = e
            .iter()
            .filter(|e| e.kind == SPAN)
            .map(|e| {
                (
                    e.t0.max(a),
                    (e.t0 + (u64::from(e.dt) << 4)).min(b),
                    crate::freeze::unpack(e.name),
                )
            })
            .filter(|s| s.1 > s.0)
            .collect();
        spans.sort_unstable_by_key(|s| (s.0, std::cmp::Reverse(s.1)));
        // Time of its own: the span's length less that of the spans directly inside it.
        let mut own: Vec<u64> = spans.iter().map(|s| s.1 - s.0).collect();
        let mut stack: Vec<usize> = Vec::new();
        for k in 0..spans.len() {
            while stack.last().is_some_and(|&p| spans[p].1 <= spans[k].0) {
                stack.pop();
            }
            if let Some(&p) = stack.last() {
                own[p] = own[p].saturating_sub(spans[k].1 - spans[k].0);
            }
            stack.push(k);
        }
        let mut s = Spent::default();
        for (sp, &o) in spans.iter().zip(&own) {
            if sp.2.contains("wait") {
                s.wait += o;
                s.top_wait = s.top_wait.max((o, sp.2));
            } else {
                s.work += o;
                s.top_work = s.top_work.max((o, sp.2));
            }
        }
        spent.push(s);
    }
    let ms = |t: u64| t as f64 / hz * 1e3;
    let name = |i: usize| {
        rings[i]
            .name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    };
    let p = &spent[presenter];
    let waited = if p.wait > 0 {
        format!(
            "the presenting thread '{}' waited {:.1} ms in '{}'",
            name(presenter),
            ms(p.wait),
            p.top_wait.1
        )
    } else {
        format!(
            "the presenting thread '{}' did not wait in a named span",
            name(presenter)
        )
    };
    let mut order: Vec<usize> = (0..spent.len()).filter(|&i| spent[i].work > 0).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(spent[i].work));
    let busiest: Vec<String> = order
        .iter()
        .take(3)
        .map(|&i| {
            format!(
                "'{}' {:.1} ms ('{}', {:.1})",
                name(i),
                ms(spent[i].work),
                spent[i].top_work.1,
                ms(spent[i].top_work.0)
            )
        })
        .collect();
    Some(format!(
        "the slowest frame of the second took {:.1} ms: {waited}; most work of its own in it: {}",
        ms(gap),
        if busiest.is_empty() {
            "none in named spans".to_owned()
        } else {
            busiest.join(", ")
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gather_probe_off_preserves_call_order_and_return_values() {
        let mut order = Vec::new();
        let first = gather_phase(false, 71, "gather: shadow preparing", || {
            order.push(1);
            "shadow-result"
        });
        let second = gather_phase(false, 71, "gather: pieces send", || {
            order.push(2);
            0xfeed_u64
        });
        assert_eq!(order, [1, 2]);
        assert_eq!(first, "shadow-result");
        assert_eq!(second, 0xfeed_u64);
    }

    #[test]
    fn gather_clock_calibration_is_noop_when_disabled() {
        // No read of the high-resolution counter, no ring allocation,
        // and no sleep or GPU operation is needed on the normal path.
        gather_clock_anchor(false);
    }

    #[test]
    fn sparse_present_anchors_include_first_and_every_sixty_fourth_frame() {
        let selected: Vec<u64> = (1..=200).filter(|&n| should_anchor_present(n)).collect();
        assert_eq!(selected, [1, 64, 128, 192]);
        assert!(!should_anchor_present(0));
    }

    /// What a write costs, and that the ring keeps the latest events.
    #[test]
    fn the_record_path_costs_little() {
        let ring = Ring::make(1, "test".into(), RING_LEN);
        let name = "a span";
        let n = 4_000_000u64;
        let t = Instant::now();
        let t0 = now();
        for i in 0..n {
            ring.push(Ev {
                t0: t0 + i + 1,
                name: crate::freeze::pack(name),
                a: i,
                dt: 7,
                kind: SPAN,
            });
        }
        let push_ns = t.elapsed().as_nanos() as f64 / n as f64;
        let snap = ring.snapshot();
        // All but the slot the writer would be on next, which a dump never takes.
        assert_eq!(snap.len(), RING_LEN - 1);
        assert_eq!(snap.last().map(|e| e.a), Some(n - 1));
        // The whole path of a recorded span: two clock reads, the thread's ring, the push.
        let t = Instant::now();
        let m = 2_000_000u64;
        for _ in 0..m {
            let b = now();
            span_end_forced(name, b);
        }
        let span_ns = t.elapsed().as_nanos() as f64 / m as f64;
        // A span that is too short to keep: the two clock reads and a compare.
        MIN_TICKS.store(u64::MAX, Relaxed);
        let t = Instant::now();
        for _ in 0..m {
            let b = span_begin();
            span_end(name, b);
        }
        let short_ns = t.elapsed().as_nanos() as f64 / m as f64;
        // What a span reads besides the clock, and what each of the others costs a frame.
        let each = |m: u64, f: &mut dyn FnMut()| {
            let t = Instant::now();
            for _ in 0..m {
                f();
            }
            t.elapsed().as_nanos() as f64 / m as f64
        };
        let read_ns = each(m, &mut || {
            std::hint::black_box(dispatch::read());
        });
        let clock_ns = each(m, &mut || {
            std::hint::black_box(now());
        });
        let watch_ns = each(m, &mut || drop(sampler::watch()));
        let heap_ns = each(m, &mut || dispatch::made(std::hint::black_box(1 << 16)));
        // A span of 5 ms or more: its end reads the counters and writes up to three events.
        LONG_TICKS.store(0, Relaxed);
        MIN_TICKS.store(0, Relaxed);
        let long_ns = each(200_000, &mut || {
            let b = span_begin();
            dispatch::made(1 << 16);
            span_end(name, b);
        });
        LONG_TICKS.store(u64::MAX, Relaxed);
        let mut pace = Pace::new();
        let mut us = 0u32;
        let pace_ns = each(200_000, &mut || {
            us = us.wrapping_mul(31).wrapping_add(17) % 40_000;
            std::hint::black_box(pace.frame(us));
        });
        let front_ns = each(200_000, &mut || {
            std::hint::black_box(in_front());
        });
        println!(
            "flight: a read of the thread's counters {read_ns:.1} ns (the clock {clock_ns:.1} ns), a watched span's marks {watch_ns:.1} ns, a large allocation counted {heap_ns:.1} ns, a long span with its details {long_ns:.0} ns, a frame judged {pace_ns:.0} ns, the window in front asked {front_ns:.0} ns"
        );
        MIN_TICKS.store(10_000, Relaxed);
        // A trace to look at with the summary script (`VICTORY_FLIGHT_TEST_OUT=<file>`).
        if let Some(out) = std::env::var_os("VICTORY_FLIGHT_TEST_OUT") {
            for i in 0..50u64 {
                let t = now();
                put("test: a span", t, 40_000 + i * 100, i, SPAN);
                put("present", t, 0, 0, MARK);
            }
            println!("flight: test trace {:?}", dump_to(Path::new(&out), "test"));
        }
        // The long pole of a made-up frame: a wait of 4 ms and work of 1 ms between two presents.
        let t = now();
        let ms = (hz() / 1000.0) as u64;
        put("present", t, 0, 0, MARK);
        put("a submission waits for room in the line", t + ms, 4 * ms, 0, SPAN);
        put("submit: sending", t + 5 * ms, ms, 0, SPAN);
        put("present", t + 7 * ms, 0, 0, MARK);
        let line = pole(t, t + 8 * ms).expect("two presents make a frame");
        println!("flight: {line}");
        assert!(line.contains("waited 4.0 ms in 'a submission waits for room in the line'"), "{line}");
        println!(
            "flight: push {push_ns:.1} ns, a recorded span end {span_ns:.1} ns, a span too short to keep (open and close) {short_ns:.1} ns"
        );
    }

    /// The causes of an idle stretch add up to the stretch, whatever order the noted times come in.
    #[test]
    fn an_idle_stretch_is_cut_into_causes_that_add_up() {
        let total = || CARD_IDLE_WHY.iter().map(|c| c.load(Relaxed)).sum::<u64>();
        CARD_IDLE_WHY.iter().for_each(|c| c.store(0, Relaxed));
        let slot = 7u64;
        let i = slot as usize;
        // title call 100 after the card went idle, handed over at 300, taken up at 350, sent at 500, stamp at 520
        TITLE_CALLS[0].store(1_100, Relaxed);
        HANDED[i].store(1_300, Relaxed);
        STARTED[i].store(1_350, Relaxed);
        SENT[i].store(1_500, Relaxed);
        idle_why(1_000, 1_520, slot);
        let cut: Vec<u64> = CARD_IDLE_WHY.iter().map(|c| c.swap(0, Relaxed)).collect();
        assert_eq!(cut, vec![100, 200, 50, 150, 20, 0]);
        // Times noted out of order (a stale slot): still within the stretch and adding up.
        HANDED[i].store(9_000, Relaxed);
        STARTED[i].store(10, Relaxed);
        SENT[i].store(0, Relaxed);
        idle_why(1_000, 1_520, slot);
        assert_eq!(total(), 520);
        CARD_IDLE_WHY.iter().for_each(|c| c.store(0, Relaxed));
        // No hand-over noted: all of it after the title's call goes to the other paths.
        HANDED[i].store(0, Relaxed);
        idle_why(1_000, 1_520, slot);
        assert_eq!(CARD_IDLE_WHY[5].swap(0, Relaxed), 420);
        TITLE_CALLS[0].store(0, Relaxed);
    }

    fn span_end_forced(name: &'static str, began: u64) {
        let t = now();
        put(name, began, t.wrapping_sub(began).max(1 << 20), 0, SPAN);
    }
}
