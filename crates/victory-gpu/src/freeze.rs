//! Freeze catcher: when no frame has been presented for a while, the log
//! says what each thread was inside of, and for how long.
//!
//! Every named stretch of work (a [`crate::timeline::span`], and the waits
//! and kernel calls that have no span: the guards' lock, `VirtualProtect`,
//! `GetWriteWatch`, `MakeResident`, fence waits) is a *phase* of the thread
//! that runs it: [`enter`] stores the name and the time in the thread's own
//! slot (two relaxed stores, no lock) and the guard it returns puts the
//! outer phase back. A watchdog thread wakes every 50 ms, reads the
//! presented-frame stamp and the slots, and:
//!
//! - when no frame was presented for `VICTORY_FREEZE_MS` (see
//!   [`threshold_ms`]), notes it at info, and says again (a warning) when the
//!   freeze has lasted 2, 4, 8 ... seconds, in case the run ends in it;
//! - when a frame comes, says in one line how long the freeze was, which pipelines the
//!   draws waited for (name, the title's shader hashes, compile time, why it was not ready:
//!   `pipeline::waits_text`), where the threads spent it, as sampled every 50 ms
//!   (a freeze of seconds is rarely one phase), and paging only when it was not trivial;
//! - keeps the same sampling per window of the frame-time line, for the perf-drop
//!   line of [`crate::frames`] ([`take_phases`]);
//! - at info, a second line says how the card and the PC stood: the card's
//!   memory as the system counts it, the queues' fences, the paging
//!   counters and the driver calls that ran long just before
//!   ([`call`]), so that a freeze with an idle card can be told from one
//!   behind a fence or a memory budget.
//!
//! Both builds have it: the lines are of the target `victory_gpu::freeze`.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Duration;

/// How often the watchdog looks.
const TICK: Duration = Duration::from_millis(50);

/// Microseconds since the first call.
fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

/// The calling thread, as the log's other lines name threads.
fn tid() -> u32 {
    #[cfg(windows)]
    {
        // SAFETY: a plain query.
        unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
    }
    #[cfg(not(windows))]
    {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        thread_local! { static ID: u32 = NEXT.fetch_add(1, Relaxed); }
        ID.with(|id| *id)
    }
}

// --- phases ---------------------------------------------------------------

/// A phase's name in one word: the address of its text (47 bits) and its
/// length (16), so that a reader never sees one name's address with
/// another's length. 0 is no phase (and what a name that does not fit packs
/// to: it is then no phase at all).
pub(crate) fn pack(name: &'static str) -> u64 {
    let (at, len) = (name.as_ptr() as u64, name.len() as u64);
    if at >> 47 != 0 || len >> 16 != 0 || len == 0 {
        return 0;
    }
    at | len << 47
}

/// The name [`pack`] made. A word of any other origin is a bug; 0 gives "".
pub(crate) fn unpack(word: u64) -> &'static str {
    if word == 0 {
        return "";
    }
    let (at, len) = ((word & ((1 << 47) - 1)) as usize, (word >> 47) as usize);
    // SAFETY: a word made by `pack` from a `&'static str`: valid UTF-8 for
    // the program's life.
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(at as *const u8, len)) }
}

/// What one thread is inside of: the packed name (0: nothing) and since
/// when ([`now_us`]).
struct Slot {
    tid: u32,
    name: String,
    what: AtomicU64,
    since: AtomicU64,
    fence_wait: Mutex<Option<FenceIdentity>>,
}

static SLOTS: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());

/// A thread's slot, in [`SLOTS`] while the thread lives.
struct Mine(Arc<Slot>);

impl Mine {
    fn new() -> Mine {
        let slot = Arc::new(Slot {
            tid: tid(),
            name: std::thread::current().name().unwrap_or_default().to_owned(),
            what: AtomicU64::new(0),
            since: AtomicU64::new(0),
            fence_wait: Mutex::new(None),
        });
        SLOTS.lock().unwrap_or_else(|e| e.into_inner()).push(slot.clone());
        Mine(slot)
    }
}

impl Drop for Mine {
    fn drop(&mut self) {
        SLOTS.lock().unwrap_or_else(|e| e.into_inner()).retain(|s| !Arc::ptr_eq(s, &self.0));
    }
}

thread_local! {
    static MINE: Mine = Mine::new();
}

/// The phase a thread was in before [`enter`], put back when dropped. Not
/// `Send`: the slot is the thread's own.
pub struct Held {
    /// The slot's words before; `None`: no slot (the thread is ending).
    before: Option<(u64, u64)>,
    _thread: std::marker::PhantomData<*const ()>,
}

/// The calling thread is inside `name` until the guard is dropped. Cost:
/// the thread's slot, a clock read and two relaxed stores.
#[inline]
pub(crate) fn enter(name: &'static str) -> Held {
    let before = MINE
        .try_with(|m| {
            let before = (m.0.what.load(Relaxed), m.0.since.load(Relaxed));
            m.0.since.store(now_us(), Relaxed);
            m.0.what.store(pack(name), Relaxed);
            before
        })
        .ok();
    Held { before, _thread: std::marker::PhantomData }
}

/// [`enter`] without the clock read: the phase's name only; the time it
/// began stays that of the phase it is inside (`VICTORY_SPAN_LIGHT`). What
/// is put back when dropped is the same pair as [`enter`] puts back.
#[cfg(not(all(windows, feature = "diagnostics")))]
#[inline]
pub(crate) fn enter_light(name: &'static str) -> Held {
    let before = MINE
        .try_with(|m| {
            let before = (m.0.what.load(Relaxed), m.0.since.load(Relaxed));
            if before.0 == 0 {
                // No phase yet: nothing to take the time from.
                m.0.since.store(now_us(), Relaxed);
            }
            m.0.what.store(pack(name), Relaxed);
            before
        })
        .ok();
    Held { before, _thread: std::marker::PhantomData }
}

impl Held {
    /// This phase ends here and another, `name`, begins; the outer phase
    /// that was before it is still the one put back.
    #[inline]
    pub(crate) fn next(&mut self, name: &'static str) {
        if self.before.is_some() {
            let _ = MINE.try_with(|m| {
                m.0.since.store(now_us(), Relaxed);
                m.0.what.store(pack(name), Relaxed);
            });
        }
    }
}

impl Drop for Held {
    #[inline]
    fn drop(&mut self) {
        if let Some((what, since)) = self.before {
            let _ = MINE.try_with(|m| {
                m.0.since.store(since, Relaxed);
                m.0.what.store(what, Relaxed);
            });
        }
    }
}

/// VICTORY_FREEZE_FENCE_WAIT=1 (off): keep the exact fence/value of a
/// blocking wait in the thread's existing freeze slot. The default adds
/// only a cached switch check at the instrumented wait sites.
fn fence_wait_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| threshold_ms() != 0 && std::env::var_os("VICTORY_FREEZE_FENCE_WAIT").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy)]
struct FenceIdentity {
    kind: &'static str,
    id: usize,
    value: u64,
    since: u64,
}

/// Restores the previous identity, including for nested waits and unwind.
/// Like `Held`, this guard stays on the calling thread.
pub(crate) struct FenceWait {
    before: Option<Option<FenceIdentity>>,
    _thread: std::marker::PhantomData<*const ()>,
}

#[inline]
pub(crate) fn fence_wait(kind: &'static str, id: usize, value: u64) -> FenceWait {
    begin_fence_wait(kind, id, value, fence_wait_on())
}

fn begin_fence_wait(kind: &'static str, id: usize, value: u64, on: bool) -> FenceWait {
    let before = if on {
        let current = FenceIdentity { kind, id, value, since: now_us() };
        MINE.try_with(|m| m.0.fence_wait.lock().unwrap_or_else(|e| e.into_inner()).replace(current)).ok()
    } else {
        None
    };
    FenceWait { before, _thread: std::marker::PhantomData }
}

impl Drop for FenceWait {
    fn drop(&mut self) {
        if let Some(before) = self.before {
            let _ = MINE.try_with(|m| *m.0.fence_wait.lock().unwrap_or_else(|e| e.into_inner()) = before);
        }
    }
}

fn fence_wait_text(now: u64) -> String {
    let slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut waits = Vec::new();
    let mut missed = 0;
    for slot in &slots {
        // The reporter never waits behind an instrumented thread, even if
        // that thread is stopped between publishing its fields.
        match slot.fence_wait.try_lock() {
            Ok(identity) => {
                if let Some(wait) = *identity {
                    waits.push((slot, wait));
                }
            }
            Err(_) => missed += 1,
        }
    }
    waits.sort_unstable_by_key(|(_, wait)| wait.since);
    let total = waits.len();
    let said = waits.iter().take(16).map(|(slot, wait)| format!(
        "{}: {} fence {:#x} value {} for {:.1} ms",
        who(slot.tid, &slot.name), wait.kind, wait.id, wait.value, now.saturating_sub(wait.since) as f64 / 1e3
    )).collect::<Vec<_>>().join("; ");
    format!("instrumented fence waits currently active {total}, reporting up to 16, slots unavailable {missed}: {said}")
}

/// A thread inside a phase.
struct Row {
    tid: u32,
    #[cfg_attr(not(test), allow(dead_code))]
    thread: String,
    what: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    since: u64,
}

/// Every thread that is inside a phase.
fn rows() -> Vec<Row> {
    let slots: Vec<Arc<Slot>> = SLOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    slots
        .iter()
        .filter_map(|s| {
            let what = s.what.load(Relaxed);
            let since = s.since.load(Relaxed);
            (what != 0).then(|| Row { tid: s.tid, thread: s.name.clone(), what, since })
        })
        .collect()
}

/// Thread names by id, for the lines of threads no longer inside a phase.
fn thread_name(tid: u32) -> String {
    let slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    slots.iter().find(|s| s.tid == tid).map(|s| s.name.clone()).unwrap_or_default()
}

fn who(tid: u32, name: &str) -> String {
    if name.is_empty() { format!("thread {tid}") } else { format!("thread {tid} ({name})") }
}

// --- the freeze -------------------------------------------------------------

/// What the watchdog found at a tick.
#[derive(Debug, PartialEq)]
enum Event {
    /// No frame for this many microseconds, and that is the threshold.
    Begin(u64),
    /// Still none, at 2, 4, 8 ... seconds.
    Still(u64),
    /// A frame came, this long after the one before.
    End(u64),
}

/// The bookkeeping of the watchdog: no clock, no threads.
struct Watch {
    /// When the last present seen was (0: none yet).
    seen: u64,
    /// When the last tick was.
    ticked: u64,
    frozen: bool,
    /// The idle time at which [`Event::Still`] is next.
    still_at: u64,
    /// Microseconds each (thread, phase) was seen in since the last frame.
    spent: Vec<(u32, u64, u64)>,
    /// `spent` of the frame that ended last, for the line that says so.
    finished: Vec<(u32, u64, u64)>,
}

impl Watch {
    fn new(now: u64) -> Watch {
        Watch { seen: 0, ticked: now, frozen: false, still_at: 0, spent: Vec::new(), finished: Vec::new() }
    }

    /// One look at `now` with the last frame's present at `last` and the
    /// threads' phases (`tid`, packed name).
    fn tick(&mut self, now: u64, last: u64, threshold: u64, phases: &[(u32, u64)]) -> Option<Event> {
        let spell = now.saturating_sub(std::mem::replace(&mut self.ticked, now));
        if last != self.seen {
            let was = std::mem::replace(&mut self.seen, last);
            let frozen = std::mem::replace(&mut self.frozen, false);
            self.finished = std::mem::take(&mut self.spent);
            return (frozen && was != 0).then(|| Event::End(last.saturating_sub(was)));
        }
        if last == 0 {
            return None;
        }
        for &(tid, what) in phases {
            match self.spent.iter_mut().find(|s| s.0 == tid && s.1 == what) {
                Some(s) => s.2 += spell,
                None => self.spent.push((tid, what, spell)),
            }
        }
        let idle = now.saturating_sub(last);
        if !self.frozen && idle >= threshold {
            self.frozen = true;
            self.still_at = 2_000_000.max(threshold * 2);
            return Some(Event::Begin(idle));
        }
        if self.frozen && idle >= self.still_at {
            self.still_at *= 2;
            return Some(Event::Still(idle));
        }
        None
    }

    /// Where the threads spent the frame, by phase over all threads (thread
    /// time, so more than the frame when threads wait side by side): the
    /// `most` longest, "'phase' ms".
    fn top_phases(spent: &[(u32, u64, u64)], most: usize) -> String {
        let mut by: Vec<(u64, u64)> = Vec::new();
        for &(_, what, us) in spent {
            match by.iter_mut().find(|p| p.0 == what) {
                Some(p) => p.1 += us,
                None => by.push((what, us)),
            }
        }
        by.sort_by_key(|p| std::cmp::Reverse(p.1));
        let said: Vec<String> = by.iter().take(most).map(|&(what, us)| format!("'{}' {:.0} ms", unpack(what), us as f64 / 1e3)).collect();
        if said.is_empty() { "no thread was inside a named phase".into() } else { said.join(", ") }
    }

    /// What a stand of `idle` microseconds has to add to its phases when they cover less
    /// than half of it: the longest phases alone read as the cause (the freeze of 20/12
    /// said one of 51 ms in 16 s, a timed round of a helper). The sum is thread time, so
    /// what is left of `idle` is at least what no thread spent in a named phase.
    fn outside(spent: &[(u32, u64, u64)], idle: u64) -> String {
        if spent.is_empty() || !Self::uncovered(spent, idle) {
            return String::new();
        }
        let named: u64 = spent.iter().map(|s| s.2).sum();
        format!(
            "; for at least {:.0} ms of it no thread of the layer was in a named phase (the wait is the title's own, \
             or one the layer does not name)",
            (idle - named) as f64 / 1e3
        )
    }

    /// Whether the phases cover less than half of a stand of `idle` microseconds: they then do
    /// not say what it waits on, and the threads' stacks are asked ([`say_standing`]).
    fn uncovered(spent: &[(u32, u64, u64)], idle: u64) -> bool {
        spent.iter().map(|s| s.2).sum::<u64>() < idle / 2
    }
}

// --- paging -----------------------------------------------------------------

/// The PC's and the process's counters of memory.
#[derive(Clone, Copy, Default, Debug)]
struct Mem {
    /// Page faults of this process (soft and hard).
    faults: u64,
    /// Pages the system read from disk to resolve faults (all processes),
    /// and the reads that took.
    read_pages: u64,
    reads: u64,
    working_set: u64,
    /// Private commit charge of this process, in bytes; absent on query failure.
    process_commit: Option<u64>,
    /// Pages of RAM available, committed, and the commit limit.
    avail: u64,
    committed: u64,
    limit: u64,
}

#[cfg(windows)]
fn mem_now() -> Mem {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: i32, info: *mut core::ffi::c_void, len: u32, returned: *mut u32) -> i32;
    }
    let mut mem = Mem::default();
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0 {
        (mem.faults, mem.working_set) = (u64::from(c.PageFaultCount), c.WorkingSetSize as u64);
        mem.process_commit = Some(c.PagefileUsage as u64);
    }
    // SystemPerformanceInformation (class 2): 32-bit counters from byte 44
    // on (AvailablePages, CommittedPages, CommitLimit, PeakCommitment,
    // PageFaultCount, ... PageReadCount at 80, PageReadIoCount at 84).
    let mut info = [0u32; 128];
    let mut returned = 0;
    // SAFETY: a buffer of 512 bytes, which the call fills in at most.
    let status = unsafe { NtQuerySystemInformation(2, info.as_mut_ptr().cast(), size_of_val(&info) as u32, &mut returned) };
    if status >= 0 && returned >= 88 {
        mem.avail = u64::from(info[11]);
        mem.committed = u64::from(info[12]);
        mem.limit = u64::from(info[13]);
        mem.read_pages = u64::from(info[20]);
        mem.reads = u64::from(info[21]);
    }
    mem
}

#[cfg(not(windows))]
fn mem_now() -> Mem {
    Mem::default()
}

/// Pages the PC read from disk within a freeze or window from which paging is said
/// (10 MiB), and the commit left below which it is said whatever was read (2 GiB).
const PAGED_PAGES: u64 = 2560;
const COMMIT_LOW_PAGES: u64 = 524_288;

/// What paging did between `from` and `to`, only when it was not trivial: the
/// PC read a good deal from disk, `hard_faults` of ours (the process's look, if
/// there is one) were many, or the commit is nearly at its limit.
fn paging_text(from: &Mem, to: &Mem, hard_faults: Option<u32>) -> Option<String> {
    const PAGE: f64 = 4096.0;
    let gib = |pages: u64| pages as f64 * PAGE / (1u64 << 30) as f64;
    let read = to.read_pages.wrapping_sub(from.read_pages);
    let hard = hard_faults.unwrap_or(0);
    let left = to.limit.saturating_sub(to.committed);
    // (No figures at all, as off Windows: nothing to say.)
    if to.limit == 0 || (read < PAGED_PAGES && hard < 50 && left >= COMMIT_LOW_PAGES) {
        return None;
    }
    let mut text = format!(
        "paging: disk_pages_read={read} hard_faults={hard} commit_left={:.1}GiB ram_free={:.1}GiB",
        gib(left),
        gib(to.avail),
    );
    // The system limit may change as the page file grows. Compare absolute
    // charges, not just the remaining headroom, and keep process and system
    // counters separate (the working set is not a commit charge).
    use std::fmt::Write as _;
    let _ = write!(text, " system_commit={:.1}GiB system_commit_limit={:.1}GiB", gib(to.committed), gib(to.limit));
    if let Some(commit) = to.process_commit {
        let bytes_gib = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
        let _ = write!(text, " process_commit={:.1}GiB process_ws={:.1}GiB", bytes_gib(commit), bytes_gib(to.working_set));
    }
    Some(text)
}

/// The paging counters now, and this process's hard faults, to give [`paging_since`] later.
pub(crate) struct PagingMark(Mem, Option<u32>);

pub(crate) fn paging_mark() -> PagingMark {
    PagingMark(mem_now(), look().map(|l| l.hard_faults))
}

/// The paging text since `mark` ([`paging_text`]): `None` when it was trivial. The flag says whether the
/// paging was ours (50 hard faults of this process, or commit nearly gone): the disk pages the whole PC
/// read are mostly the title's streaming reading its files through the system's cache, which is not
/// paging and is no cause of a slow window by itself (a spinning run of 3/12 read 66,756 pages a window
/// with 0 hard faults of ours, and the line blamed paging).
pub(crate) fn paging_since(mark: &PagingMark) -> Option<(String, bool)> {
    let now = mem_now();
    let hard = match (mark.1, look().map(|l| l.hard_faults)) {
        (Some(before), Some(after)) => Some(after.wrapping_sub(before)),
        _ => None,
    };
    let ours = hard.is_some_and(|h| h >= 50) || (now.limit != 0 && now.limit.saturating_sub(now.committed) < COMMIT_LOW_PAGES);
    paging_text(&mark.0, &now, hard).map(|text| (text, ours))
}

/// What a long session changes under the layer, for the flight record's line a
/// second: the PC's free memory and commit left, this process's page faults
/// since it began (soft and hard), the card's memory as the sampler last read
/// it (0: not read; no call of the driver's here), and whether the layer holds
/// itself short of PC memory (`residency::pressured`). All in bytes but the
/// faults.
#[cfg(windows)]
#[derive(Clone, Copy, Default)]
pub(crate) struct MemoryState {
    pub(crate) ram_free: u64,
    pub(crate) commit_left: u64,
    pub(crate) faults: u64,
    pub(crate) card_used: u64,
    pub(crate) card_budget: u64,
    pub(crate) pressured: bool,
}

/// [`MemoryState`] now: two calls of the system, a few microseconds.
#[cfg(windows)]
pub(crate) fn memory_state() -> MemoryState {
    let mem = mem_now();
    let (card_budget, card_used) = card::memory();
    MemoryState {
        ram_free: mem.avail * 4096,
        commit_left: mem.limit.saturating_sub(mem.committed) * 4096,
        faults: mem.faults,
        card_used,
        card_budget,
        pressured: crate::residency::pressured(),
    }
}

// --- the process's threads ----------------------------------------------------

/// What the system says of one thread of ours: where it stands and the
/// CPU time it has had (100 ns).
#[derive(Clone, Copy, Debug, PartialEq)]
struct ThreadLook {
    tid: u32,
    cpu: u64,
    /// 2 running, 1 ready, 5 waiting.
    state: u32,
    /// Why it waits (`KWAIT_REASON`).
    wait: u32,
}

/// The process's hard page faults and its threads, at one moment.
#[derive(Clone, Debug, Default)]
struct Look {
    hard_faults: u32,
    threads: Vec<ThreadLook>,
}

/// The threads of this process from `SystemProcessInformation` (class 5),
/// one call that holds every process's: the entry of ours, found by its
/// id (byte 80), starts with its counters (`HardFaultCount` at byte 16) and
/// ends, at byte 256, in an array of 80-byte thread entries (CPU times at 0
/// and 8, the id at 48, state at 68 and wait reason at 72).
fn parse_look(buffer: &[u8], pid: u32) -> Option<Look> {
    let word = |at: usize, n: usize| -> Option<u64> {
        let b = buffer.get(at..at + n)?;
        Some(b.iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b)))
    };
    let mut at = 0;
    loop {
        let (next, threads) = (word(at, 4)? as usize, word(at + 4, 4)? as usize);
        if word(at + 80, 8)? == u64::from(pid) {
            let threads = (0..threads)
                .map(|i| {
                    let t = at + 256 + i * 80;
                    Some(ThreadLook {
                        tid: word(t + 48, 8)? as u32,
                        cpu: word(t, 8)?.wrapping_add(word(t + 8, 8)?),
                        state: word(t + 68, 4)? as u32,
                        wait: word(t + 72, 4)? as u32,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            return Some(Look { hard_faults: word(at + 16, 4)? as u32, threads });
        }
        if next == 0 {
            return None;
        }
        at += next;
    }
}

#[cfg(windows)]
fn look() -> Option<Look> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: i32, info: *mut core::ffi::c_void, len: u32, returned: *mut u32) -> i32;
    }
    // SAFETY: a plain query.
    let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
    // 8-byte aligned, grown while the answer does not fit.
    let mut buffer = vec![0u64; 1 << 17];
    for _ in 0..4 {
        let mut returned = 0;
        // SAFETY: a buffer of the length given, which the call fills in at most.
        let status = unsafe { NtQuerySystemInformation(5, buffer.as_mut_ptr().cast(), (buffer.len() * 8) as u32, &mut returned) };
        if status >= 0 {
            // SAFETY: the same bytes, seen as such.
            let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8) };
            return parse_look(bytes, pid);
        }
        // STATUS_INFO_LENGTH_MISMATCH
        if status as u32 != 0xC000_0004 {
            return None;
        }
        buffer = vec![0u64; (returned as usize).max(buffer.len() * 8) / 8 + (1 << 14)];
    }
    None
}

#[cfg(not(windows))]
fn look() -> Option<Look> {
    None
}

/// Words of stack read of a thread that is looked at.
#[cfg(windows)]
pub(crate) const STACK_WORDS: usize = 2048;

/// Held by whoever suspends another thread of ours while the process runs on: [`stand`] and a
/// landing that holds every other thread (`lazy::others_held`). Two such threads that
/// suspend each other never run again, and the landing suspends every thread, ours too.
/// Its holder waits for no other thread, so a suspended one may be waiting for it.
pub(crate) static SUSPENDING: Mutex<()> = Mutex::new(());

/// What the system says `thread` (a handle with `THREAD_QUERY_INFORMATION`) is doing:
/// its state (1 ready, 2 running, 3 standby, 5 waiting) and why it waits (`KWAIT_REASON`).
/// `ThreadSystemThreadInformation`: 80 bytes as in `SystemProcessInformation`, the state at
/// byte 68 and the wait reason at 72. No allocation and no lock.
#[cfg(windows)]
pub(crate) fn scheduled(thread: *mut core::ffi::c_void) -> Option<(u32, u32)> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationThread(thread: *mut core::ffi::c_void, class: i32, info: *mut core::ffi::c_void, len: u32, returned: *mut u32) -> i32;
    }
    let mut info = [0u32; 20];
    // SAFETY: a buffer of the 80 bytes of that answer.
    let status = unsafe { NtQueryInformationThread(thread, 40, info.as_mut_ptr().cast(), 80, std::ptr::null_mut()) };
    (status >= 0).then(|| (info[17], info[18]))
}

/// A thread's registers and how many words of its stack were copied ([`stand`]).
#[cfg(windows)]
#[repr(C, align(16))]
pub(crate) struct Stood {
    /// (`GetThreadContext` wants it 16-byte aligned: it is first.)
    pub(crate) context: windows_sys::Win32::System::Diagnostics::Debug::CONTEXT,
    pub(crate) words: usize,
    /// What it was doing just before it was suspended ([`scheduled`]).
    pub(crate) was: Option<(u32, u32)>,
}

/// Where thread `tid` of this process stands: what it was doing, its registers and, in
/// `words`, its stack from its stack pointer to the end of the committed region. Under
/// [`SUSPENDING`]. `still` is asked while it is
/// suspended (`None` if it says no). The thread may hold any lock of the process, the heap's
/// too: between its suspension and its resume nothing here allocates, locks or calls anything
/// but the kernel, and `still` must not either. A thread that waits for a page is given back
/// once the page is there.
#[cfg(windows)]
pub(crate) fn stand(tid: u32, words: &mut [usize], still: impl FnOnce() -> bool) -> Option<Stood> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
    };
    // SAFETY: zeroed is a valid CONTEXT; a thread of our own process, which runs on before
    // anything here allocates or locks; its stack is read from its pointer to the end of
    // the committed region, no more than `words` holds.
    unsafe {
        let thread = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, tid);
        if thread.is_null() {
            return None;
        }
        let _one = SUSPENDING.lock().unwrap_or_else(|e| e.into_inner());
        let mut stood = Stood { context: std::mem::zeroed(), words: 0, was: scheduled(thread) };
        stood.context.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
        let mut found = false;
        if SuspendThread(thread) != u32::MAX {
            if GetThreadContext(thread, &mut stood.context) != 0 && still() {
                let sp = stood.context.Rsp as usize & !7;
                let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                // (A plain stack only: a read of a page we keep from being read would run
                // our fault handler here, with the thread still suspended.)
                if VirtualQuery(sp as *const _, &mut info, size_of_val(&info)) != 0 && info.Protect == PAGE_READWRITE {
                    stood.words = ((info.BaseAddress as usize + info.RegionSize - sp) / 8).min(words.len());
                    std::ptr::copy_nonoverlapping(sp as *const usize, words.as_mut_ptr(), stood.words);
                }
                found = true;
            }
            ResumeThread(thread);
        }
        CloseHandle(thread);
        found.then_some(stood)
    }
}

/// The module `address` is in: its base and its file's name. It takes the loader's lock:
/// never with a thread suspended.
#[cfg(windows)]
pub(crate) fn module_at(address: u64) -> Option<(usize, String)> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    let mut path = [0u16; 260];
    // SAFETY: an address, no name; plain queries.
    unsafe {
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, address as *const u16, &mut module) == 0 {
            return None;
        }
        let len = GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize;
        let path = String::from_utf16_lossy(&path[..len]);
        Some((module as usize, path.rsplit('\\').next().unwrap_or("?").to_owned()))
    }
}

/// Our executable's base.
#[cfg(windows)]
pub(crate) fn own_base() -> usize {
    // SAFETY: the process's own module.
    unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize }
}

/// The process's hard page faults since it began (a walk of every process's threads, about
/// 1.2 ms: the sampler's once a second, never a frame thread's).
pub(crate) fn hard_faults() -> Option<u32> {
    look().map(|l| l.hard_faults)
}

/// The most threads one [`say_standing`] line holds.
const STOOD_MOST: usize = 12;

/// The threads asked in a stand its phases do not cover, of those the layer has seen in a phase
/// (`(tid, name)`): the line's, the send thread and the relay, then the title's own (`title-main`,
/// and those with no name, as the title's `CreateThread` makes them; its presents and submissions
/// come from these). Our workers that sleep between jobs are left out.
fn awaited(threads: &[(u32, String)]) -> Vec<u32> {
    const LINE: [&str; 3] = ["victory-submit", "victory-send", "victory-relay"];
    let ours = LINE.iter().filter_map(|&n| threads.iter().find(|t| t.1 == n));
    let main = threads.iter().filter(|t| t.1 == "title-main");
    let unnamed = threads.iter().filter(|t| t.1.is_empty());
    ours.chain(main).chain(unnamed).map(|t| t.0).collect()
}

/// Where the threads of a freeze stand: those that wait for a page of the disk or stand in our
/// handler of faults (three at most), and with `uncovered` (the phases cover less than half of the
/// stand) those of [`awaited`] too. The line holds the addresses of our code on their stacks
/// (`llvm-symbolizer --relative-address`). Written by a thread of its own: a context is not given
/// before a page waited for is there. Which thread calls: the watchdog's.
#[cfg(windows)]
fn say_standing(now: &Look, inside: &[(u32, u64)], uncovered: bool, loud: bool) {
    fn module(address: u64) -> String {
        module_at(address).map_or_else(|| format!("{address:#x}"), |(base, name)| format!("{name}+{:#x}", address - base as u64))
    }
    let faulting = inside.iter().filter(|r| unpack(r.1) == "a fault looked at").map(|r| r.0);
    let paging = now.threads.iter().filter(|t| t.state == 5 && matches!(t.wait, 2 | 9)).map(|t| t.tid);
    let mut waiting: Vec<u32> = faulting.chain(paging).take(3).collect();
    if uncovered {
        let known: Vec<(u32, String)> =
            SLOTS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| (s.tid, s.name.clone())).collect();
        for tid in awaited(&known) {
            if !waiting.contains(&tid) {
                waiting.push(tid);
            }
        }
        waiting.truncate(STOOD_MOST);
    }
    if waiting.is_empty() {
        return;
    }
    let work = move || {
        let mut said = Vec::new();
        let mut words = vec![0usize; STACK_WORDS];
        for tid in waiting {
            let Some(stood) = stand(tid, &mut words, || true) else { continue };
            let (rip, n) = (stood.context.Rip, stood.words);
            let base = own_base();
            let ours: Vec<String> =
                words[..n].iter().filter_map(|w| w.checked_sub(base)).filter(|at| (0x1000..0x200_0000).contains(at)).take(40).map(|at| format!("{at:#x}")).collect();
            said.push(format!("{} at {}: {}", who(tid, &thread_name(tid)), module(rip), ours.join(" ")));
        }
        // Addresses of our code, not names: `llvm-symbolizer --relative-address -e victory.exe`
        // (with its .pdb beside it) names them; a table of names in this process would be read
        // from a 50 MB file in the moment the PC is short of memory.
        let text = said.join("; ");
        if loud {
            tracing::warn!(id = "E-GPU-FREEZE-STANDING", "where threads stand in a freeze (offsets in victory.exe, for llvm-symbolizer --relative-address): {text}");
        } else {
            tracing::info!(id = "E-GPU-FREEZE-STANDING", "where threads stand in a freeze (offsets in victory.exe, for llvm-symbolizer --relative-address): {text}");
        }
    };
    let _ = std::thread::Builder::new().name("victory-freeze-look".into()).spawn(work);
}

#[cfg(not(windows))]
fn say_standing(_now: &Look, _inside: &[(u32, u64)], _uncovered: bool, _loud: bool) {}

/// The hard page faults of ours between two looks.
fn hard_faults_between(begun: &Look, now: &Look) -> u32 {
    now.hard_faults.wrapping_sub(begun.hard_faults)
}

// --- driver calls that ran long ------------------------------------------------

/// A call into the driver that takes this long (microseconds) or more is kept.
const SLOW_US: u64 = 5_000;
/// How many of them are kept (the newest).
const SLOW_KEPT: usize = 32;

/// One slow call.
struct Slow {
    tid: u32,
    what: &'static str,
    us: u64,
    /// Of `us`, the microseconds its thread was on a processor ([`crate::flight::span_end`]).
    ran: Option<u32>,
    bytes: u64,
    from: Option<&'static std::panic::Location<'static>>,
    /// When it ended ([`now_us`]).
    ended: u64,
}

static SLOW: Mutex<(Vec<Slow>, usize)> = Mutex::new((Vec::new(), 0));

/// A call this long (microseconds) or more is a span of its own in the flight
/// record, under its name. Shorter ones are left out: a list's reset and an
/// allocator's come hundreds of times a frame.
#[cfg(windows)]
const FLIGHT_US: u64 = 1_000;

/// A call into the driver (or the system) that a freeze or a long frame may
/// sit in: a creation or a release of card memory, a reset of a list or an
/// allocator, `MakeResident`, `Present`, a queue's submission. Two clock
/// reads; a lock only when the call took [`SLOW_US`] or more (those are said
/// with the freeze's snapshot and the slow window's line); a span in the
/// flight record from [`FLIGHT_US`] on, which names what a thread stood in.
/// `bytes` is what the call was for (0 when it is not about memory).
pub(crate) struct Call {
    what: &'static str,
    bytes: u64,
    /// Where the call was asked for, for those that pass it on ([`call_from`]).
    from: Option<&'static std::panic::Location<'static>>,
    began: std::time::Instant,
    /// The beginning for the flight recorder.
    #[cfg(windows)]
    flight: crate::flight::Began,
}

/// Starts a [`Call`]: it ends when the guard is dropped.
#[inline]
pub(crate) fn call(what: &'static str, bytes: u64) -> Call {
    begin(what, bytes, None)
}

/// [`call`] that says who asked for it: a creation is made in one function for many callers, and a
/// slow one names them (`from` is the caller's of a `#[track_caller]` maker).
#[inline]
pub(crate) fn call_from(what: &'static str, bytes: u64, from: &'static std::panic::Location<'static>) -> Call {
    begin(what, bytes, Some(from))
}

#[inline]
fn begin(what: &'static str, bytes: u64, from: Option<&'static std::panic::Location<'static>>) -> Call {
    Call {
        what,
        bytes,
        from,
        began: std::time::Instant::now(),
        #[cfg(windows)]
        flight: crate::flight::span_begin(),
    }
}

impl Drop for Call {
    #[inline]
    fn drop(&mut self) {
        let us = self.began.elapsed().as_micros() as u64;
        #[cfg(windows)]
        let ran = if us >= FLIGHT_US { crate::flight::span_end(self.what, self.flight) } else { None };
        #[cfg(not(windows))]
        let ran = None;
        if us >= SLOW_US {
            slow(self.what, us, self.bytes, ran, self.from);
        }
    }
}

#[cold]
fn slow(what: &'static str, us: u64, bytes: u64, ran: Option<u32>, from: Option<&'static std::panic::Location<'static>>) {
    let entry = Slow { tid: tid(), what, us, ran, bytes, from, ended: now_us() };
    let mut ring = SLOW.lock().unwrap_or_else(|e| e.into_inner());
    let at = ring.1 % SLOW_KEPT;
    if ring.0.len() < SLOW_KEPT {
        ring.0.push(entry);
    } else {
        ring.0[at] = entry;
    }
    ring.1 += 1;
}

/// A [`Slow`] copied out of the lock: thread, what, us, us on a processor, bytes, end, asked from.
type SlowRow = (u32, &'static str, u64, Option<u32>, u64, u64, Option<&'static std::panic::Location<'static>>);

fn row(c: &Slow) -> SlowRow {
    (c.tid, c.what, c.us, c.ran, c.bytes, c.ended, c.from)
}

/// The slow calls, the newest first, as the log says them.
fn format_slow_entry(&(tid, what, us, ran, bytes, ended, from): &SlowRow, now: u64) -> String {
    let ran = ran.map_or_else(String::new, |r| format!(" ({:.1} ms of it on a processor)", f64::from(r) / 1e3));
    let size = match bytes {
        0 => String::new(),
        1..0x10_0000 => format!(" for {} KB", bytes >> 10),
        _ => format!(" for {} MB", bytes >> 20),
    };
    // (The file's name alone: the path is this tree's.)
    let from = from.map_or_else(String::new, |at| {
        format!(" asked at {}:{}", at.file().rsplit(['/', '\\']).next().unwrap_or_default(), at.line())
    });
    format!(
        "{what}{size}{from} {:.1} ms{ran} on {} ended {:.1} s ago",
        us as f64 / 1e3,
        who(tid, &thread_name(tid)),
        now.saturating_sub(ended) as f64 / 1e6
    )
}

fn slow_text(now: u64) -> String {
    let mut kept: Vec<SlowRow> = {
        let ring = SLOW.lock().unwrap_or_else(|e| e.into_inner());
        ring.0.iter().map(row).collect()
    };
    if kept.is_empty() {
        return "no driver call took 5 ms or more before".to_string();
    }
    kept.sort_by_key(|c| std::cmp::Reverse(c.5));
    let said: Vec<String> = kept.iter().map(|c| format_slow_entry(c, now)).collect();
    format!("driver calls of 5 ms or more, newest first: {}", said.join("; "))
}

/// Slowest driver calls (>= 5 ms) that ended within `within_us`, ordered slowest first.
pub(crate) fn slow_in_window(within_us: u64, limit: usize) -> Option<String> {
    let now = now_us();
    let cutoff = now.saturating_sub(within_us);
    let mut kept: Vec<SlowRow> = {
        let ring = SLOW.lock().unwrap_or_else(|e| e.into_inner());
        ring.0.iter().filter(|c| c.ended >= cutoff).map(row).collect()
    };
    if kept.is_empty() {
        return None;
    }
    kept.sort_by_key(|c| std::cmp::Reverse(c.2));
    kept.truncate(limit);
    let said: Vec<String> = kept.iter().map(|c| format_slow_entry(c, now)).collect();
    Some(said.join("; "))
}

// --- the card and its queues ------------------------------------------------------

/// The card's memory and its queues' fences, sampled from a thread of its
/// own: `QueryVideoMemoryInfo` takes a lock of the video memory manager,
/// which a driver call that stands for a second may hold, and the watchdog
/// must go on saying what it sees while one stands. It reads the last
/// sample, and how long the sampler has been inside its call, which says by
/// itself that the lock is held.
#[cfg(windows)]
mod card {
    use super::{Mutex, Relaxed, now_us, pack, unpack};
    use crate::host::QueueFence;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::time::Duration;

    /// How often it looks, and how often while a freeze lasts.
    const EVERY: Duration = Duration::from_millis(250);
    const EVERY_FROZEN: Duration = Duration::from_millis(100);

    #[derive(Clone, Copy)]
    struct Sample {
        /// When it was taken ([`now_us`]) and how long the calls took.
        at: u64,
        took: u64,
        /// For the card's own memory and the PC's shared with it: budget,
        /// use, what could still be reserved, what is reserved.
        memory: Option<[[u64; 4]; 2]>,
        fences: [QueueFence; 2],
    }

    static LATEST: Mutex<Option<Sample>> = Mutex::new(None);
    /// The last sample taken while no freeze was on.
    static BEFORE: Mutex<Option<Sample>> = Mutex::new(None);
    /// The call the sampler is inside of (packed name, 0: none) and since when.
    static INSIDE_WHAT: AtomicU64 = AtomicU64::new(0);
    static INSIDE_SINCE: AtomicU64 = AtomicU64::new(0);
    /// A freeze is on (set and cleared by the watchdog).
    pub(super) static FROZEN: AtomicBool = AtomicBool::new(false);

    pub(super) fn run() {
        loop {
            std::thread::sleep(if FROZEN.load(Relaxed) { EVERY_FROZEN } else { EVERY });
            let Some(host) = crate::host::host() else { continue };
            let began = now_us();
            INSIDE_SINCE.store(began, Relaxed);
            INSIDE_WHAT.store(pack("the queues' fences (GetCompletedValue)"), Relaxed);
            let fences = host.queue_fences();
            INSIDE_WHAT.store(pack("QueryVideoMemoryInfo"), Relaxed);
            let memory = host.video_memory_groups();
            INSIDE_WHAT.store(0, Relaxed);
            let at = now_us();
            let sample = Sample { at, took: at.saturating_sub(began), memory, fences };
            *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(sample);
            if !FROZEN.load(Relaxed) {
                *BEFORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(sample);
            }
        }
    }

    fn memory_text(m: &[[u64; 4]; 2]) -> String {
        let mb = |v: u64| v >> 20;
        let one = |g: &[u64; 4]| {
            format!("use {} of budget {} MB, {} MB could be reserved, {} MB reserved", mb(g[1]), mb(g[0]), mb(g[2]), mb(g[3]))
        };
        format!("the card's own: {}; the PC's shared with the card: {}", one(&m[0]), one(&m[1]))
    }

    fn fences_text(f: &[QueueFence; 2]) -> String {
        let one = |name: &str, q: &QueueFence| {
            let numbered = q.numbered.map_or_else(|| "(held by a submission)".to_string(), |n| n.to_string());
            if q.done == u64::MAX {
                return format!("{name}: numbered {numbered}, signal handed over for {}, GetCompletedValue returned UINT64_MAX (device removed)", q.handed);
            }
            format!(
                "{name}: numbered {numbered}, signal handed over for {}, reached {} ({} handed over and not reached)",
                q.handed,
                q.done,
                q.handed.saturating_sub(q.done)
            )
        };
        format!("{}; {}", one("drawing queue", &f[0]), one("relay's fetch fence", &f[1]))
    }

    #[cfg(test)]
    #[test]
    fn removed_device_fence_does_not_look_completed() {
        let removed = QueueFence { numbered: Some(9), handed: 8, done: u64::MAX };
        let normal = QueueFence { numbered: Some(7), handed: 6, done: 5 };
        let text = fences_text(&[removed, normal]);
        assert!(text.contains("GetCompletedValue returned UINT64_MAX (device removed)"));
        assert!(text.contains("reached 5 (1 handed over and not reached)"));
        assert!(!text.contains("reached 18446744073709551615"));
    }

    /// The card's own memory in the last sample: budget and use, in bytes
    /// (0, 0: none taken, or the system does not name the adapter).
    pub(super) fn memory() -> (u64, u64) {
        LATEST.lock().unwrap_or_else(|e| e.into_inner()).and_then(|s| s.memory).map_or((0, 0), |m| (m[0][0], m[0][1]))
    }

    /// The sampler's side of the snapshot at `now`.
    pub(super) fn text(now: u64) -> String {
        let inside = INSIDE_WHAT.load(Relaxed);
        let since = INSIDE_SINCE.load(Relaxed);
        let stuck = if inside != 0 && now.saturating_sub(since) >= 100_000 {
            format!(
                "the sampler has been inside '{}' for {:.0} ms (that driver lock is held); ",
                unpack(inside),
                now.saturating_sub(since) as f64 / 1e3
            )
        } else {
            String::new()
        };
        let latest = *LATEST.lock().unwrap_or_else(|e| e.into_inner());
        let before = *BEFORE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(latest) = latest else { return format!("{stuck}no sample of the card yet") };
        let mut text = format!(
            "{stuck}last sample {:.0} ms old (its calls took {:.2} ms): ",
            now.saturating_sub(latest.at) as f64 / 1e3,
            latest.took as f64 / 1e3
        );
        match &latest.memory {
            Some(m) => text += &memory_text(m),
            None => text += "no video memory figures (the system does not name the adapter)",
        }
        text += &format!("; {}", fences_text(&latest.fences));
        if let Some(b) = before
            && b.at < latest.at
            && let (Some(bm), Some(lm)) = (b.memory, latest.memory)
        {
            let delta = |i: usize| (lm[i][1] as i64 - bm[i][1] as i64) >> 20;
            text += &format!(
                "; since the sample {:.1} s before this one, use of the card's own memory {:+} MB and of the PC's shared {:+} MB, budget of the card's own {:+} MB",
                latest.at.saturating_sub(b.at) as f64 / 1e6,
                delta(0),
                delta(1),
                (lm[0][0] as i64 - bm[0][0] as i64) >> 20
            );
        }
        text
    }
}

#[cfg(not(windows))]
mod card {
    pub(super) static FROZEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub(super) fn run() {}
    pub(super) fn text(_now: u64) -> String {
        "no card".to_string()
    }
}

/// Whether a freeze is a fault worth a warning: only once the world's frames
/// have begun. Before that the title is loading (mapping, streaming and
/// making memory and pipelines on every core, 250 to 1,500 ms without a
/// present in a normal boot), so its freeze reports are info.
pub(crate) fn in_world() -> bool {
    #[cfg(windows)]
    {
        crate::pipeline::failures::world_up()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// The second line of a freeze's report: the card, the queues, the paging
/// counters and the slow driver calls. It only reads, and waits for nothing
/// the driver holds.
fn snapshot(what: &str, now: u64, hard_faults: Option<u32>) {
    let mem = mem_now();
    let gib = |pages: u64| pages as f64 * 4096.0 / (1u64 << 30) as f64;
    macro_rules! say {
        ($level:ident) => {
            tracing::$level!(
                target: "victory_gpu::freeze",
                id = "E-GPU-FREEZE-CARD-MEMORY-SNAPSHOT",
                "{what}: the card and the PC: {}; commit left {:.1} GiB, {:.1} GiB of RAM free{}; {}",
                card::text(now),
                gib(mem.limit.saturating_sub(mem.committed)),
                gib(mem.avail),
                hard_faults.map_or_else(String::new, |n| format!(", {n} hard page faults of ours since the start")),
                slow_text(now),
            )
        };
    }
    // Always info: it explains the freeze line before it (which warns, in the
    // world), and nothing in it is a fault of its own to act on.
    say!(info);
    if fence_wait_on() {
        tracing::info!(target: "victory_gpu::freeze", "{what}: {}", fence_wait_text(now));
    }
}

// --- the watchdog -----------------------------------------------------------

/// When the last frame was presented ([`now_us`]; 0: none yet).
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);

/// How long without a frame is a freeze, in milliseconds
/// (`VICTORY_FREEZE_MS`, read once; 250 by default; 0: the watchdog is not
/// started and nothing is said).
pub(crate) fn threshold_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| std::env::var("VICTORY_FREEZE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(250))
}

/// A frame was presented: stamps it, and starts the watchdog on the first.
pub(crate) fn presented() {
    static START: Once = Once::new();
    LAST_PRESENT.store(now_us().max(1), Relaxed);
    if !START.is_completed() {
        START.call_once(|| {
            let ms = threshold_ms();
            if ms > 0 {
                let _ = std::thread::Builder::new().name("victory-freeze".into()).spawn(move || watch(ms * 1000));
                let _ = std::thread::Builder::new().name("victory-freeze-card".into()).spawn(card::run);
            }
        });
    }
}

/// Thread time spent in each phase since the last [`take_phases`], summed over
/// the threads, sampled by the watchdog at every tick (the sampling it does for
/// a freeze, kept for every window): the perf-drop line's stage.
static WINDOW: Mutex<Vec<(u64, u64, u64)>> = Mutex::new(Vec::new());

/// The phases the threads were seen in since the last call, the longest first:
/// (name, total thread milliseconds, max single stall milliseconds). Which thread: any (the present line's).
pub(crate) fn take_phases() -> Vec<(&'static str, u64, u64)> {
    let mut all = std::mem::take(&mut *WINDOW.lock().unwrap_or_else(|e| e.into_inner()));
    all.sort_by_key(|p| std::cmp::Reverse(p.1));
    all.into_iter().map(|(what, us, max_us)| (unpack(what), us / 1000, max_us / 1000)).collect()
}

/// The pipelines the draws waited for between `since` ([`crate::host::now_us`]) and
/// now, as the freeze and perf-drop lines say them: (ms waited, draws dropped, text).
pub(crate) fn pipeline_waits(since: u64) -> Option<(u64, u64, String)> {
    #[cfg(windows)]
    {
        crate::pipeline::waits_text(since, 3)
    }
    #[cfg(not(windows))]
    {
        let _ = since;
        None
    }
}

/// `VICTORY_FREEZE_DUMP_WORLD` (on unless `0`): see the quota in [`watch`].
fn world_dump_quota() -> bool {
    #[cfg(windows)]
    {
        crate::toggled!("VICTORY_FREEZE_DUMP_WORLD")
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn watch(threshold: u64) {
    let mut watch = Watch::new(now_us());
    let mut base = mem_now();
    // The threads as the first line of the freeze found them.
    let mut begun: Option<Look> = None;
    let mut ticked = now_us();
    loop {
        std::thread::sleep(TICK);
        let (now, last) = (now_us(), LAST_PRESENT.load(Relaxed));
        let inside = rows();
        let spell = now.saturating_sub(std::mem::replace(&mut ticked, now));
        if !inside.is_empty() {
            let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
            for r in &inside {
                let run_us = now.saturating_sub(r.since);
                match window.iter_mut().find(|p| p.0 == r.what) {
                    Some(p) => {
                        p.1 += spell;
                        p.2 = p.2.max(run_us);
                    }
                    None => window.push((r.what, spell, run_us)),
                }
            }
        }
        let phases: Vec<(u32, u64)> = inside.iter().map(|r| (r.tid, r.what)).collect();
        let before = watch.seen;
        let Some(event) = watch.tick(now, last, threshold, &phases) else {
            if watch.seen != before {
                base = mem_now();
            }
            continue;
        };
        match event {
            Event::Begin(idle) | Event::Still(idle) => {
                let began = matches!(event, Event::Begin(_));
                let found = look();
                if let Some(l) = &found {
                    // A warning only where the freeze lines are (a freeze still going in the world):
                    // a load stands in faults and page waits as a matter of course.
                    // The stacks of a stand with no phase to name are asked from 2 s on: a load's
                    // first quarter second is often outside every phase and no fault.
                    say_standing(l, &phases, !began && Watch::uncovered(&watch.spent, idle), !began && in_world());
                }
                if begun.is_none() {
                    begun = found;
                }
                // One line per freeze, said when it ends. The first, at the threshold, is for
                // the log of a run that ends inside it, and only info: a run that ends there has
                // the later lines; one that goes on has the line of its end.
                macro_rules! say {
                    ($level:ident) => {
                        tracing::$level!(
                            target: "victory_gpu::freeze",
                            id = "E-GPU-FREEZE-FRAME-PRESENTED-MS",
                            "{}: no frame presented for {:.0} ms; in: {}{}",
                            if began { "frozen" } else { "still frozen" },
                            idle as f64 / 1e3,
                            Watch::top_phases(&watch.spent, 3),
                            Watch::outside(&watch.spent, idle),
                        )
                    };
                }
                if !began && in_world() {
                    say!(warn);
                    // A recorder that finds the title's chunk pool empty sleeps and asks again: the pool's state says
                    // whether that is what the frame waits on (the freeze of 20/12 was).
                    if let Some(pool) = crate::native_r2::pool_state() {
                        tracing::warn!(target: "victory_gpu::freeze", id = "E-GPU-FREEZE-CHUNK-POOL", "{pool}");
                    }
                } else {
                    say!(info);
                }
                card::FROZEN.store(true, Relaxed);
                // The rings of the flight recorder: what every thread did up to here
                // (the first three freezes of a run). `VICTORY_FREEZE_DUMP_WORLD`
                // (on; `=0` for the old single quota): the freezes of the world have
                // three of their own, apart from those of the boot and the load. In
                // the capture floor-ctl2 the load's three (boot, boot, load) were
                // spent before the world's freezes at 63, 69 and 72 s, which then
                // left no ring to read what each thread stood in. It only decides
                // whether a file is written (on a thread of its own, as before), so
                // nothing the title or the card does changes; at most three more
                // files a run, written only when the world itself freezes.
                static DUMPED: [std::sync::atomic::AtomicU32; 2] = [const { std::sync::atomic::AtomicU32::new(0) }; 2];
                let quota = usize::from(in_world() && world_dump_quota());
                if began && DUMPED[quota].fetch_add(1, Relaxed) < 3 {
                    crate::flight::dump_async("freeze");
                }
                snapshot(if began { "frozen" } else { "still frozen" }, now, begun.as_ref().map(|l| l.hard_faults));
            }
            Event::End(total) => {
                let ended = look();
                let hard_faults = ended.as_ref().map(|l| l.hard_faults);
                let hard = match (begun.take(), &ended) {
                    (Some(begun), Some(now)) => Some(hard_faults_between(&begun, now)),
                    _ => None,
                };
                let paging = paging_text(&base, &mem_now(), hard).map_or_else(String::new, |p| format!("; {p}"));
                // The pipelines the draws waited for in the freeze.
                let pipes = pipeline_waits(crate::host::now_us().saturating_sub(total))
                    .map_or_else(String::new, |(ms, drops, text)| format!("; pipelines waited {ms} ms, {drops} draws dropped: {text}"));
                let slow = slow_in_window(total.saturating_add(100_000), 4)
                    .map_or_else(String::new, |s| format!("; slow calls: {s}"));
                macro_rules! say {
                    ($level:ident) => {
                        tracing::$level!(
                            target: "victory_gpu::freeze",
                            id = "E-GPU-FREEZE-FREEZE-OVER-FRAME-TOOK",
                            "freeze: the frame took {:.0} ms; threads' time by phase: {}{pipes}{paging}{slow}",
                            total as f64 / 1e3,
                            Watch::top_phases(&watch.finished, 4),
                        )
                    };
                }
                if in_world() {
                    say!(warn);
                } else {
                    say!(info);
                }
                snapshot("freeze over", now, hard_faults);
                card::FROZEN.store(false, Relaxed);
                base = mem_now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This thread's phase, by name.
    fn mine() -> Vec<&'static str> {
        rows().iter().filter(|r| r.tid == tid()).map(|r| unpack(r.what)).collect()
    }

    #[test]
    fn a_phase_is_named_until_its_guard_ends_and_the_outer_one_comes_back() {
        assert!(mine().is_empty());
        let outer = enter("outer");
        assert_eq!(mine(), ["outer"]);
        {
            let mut inner = enter("inner");
            assert_eq!(mine(), ["inner"]);
            inner.next("inner two");
            assert_eq!(mine(), ["inner two"]);
        }
        assert_eq!(mine(), ["outer"]);
        drop(outer);
        assert!(mine().is_empty());
    }

    #[test]
    fn a_fence_wait_identity_is_exact_and_restores_the_outer_wait() {
        let current = || MINE.with(|m| *m.0.fence_wait.lock().unwrap());
        assert!(current().is_none());
        let outer = begin_fence_wait("drawing queue", 17, 123, true);
        let before = current().unwrap();
        assert_eq!((before.kind, before.id, before.value), ("drawing queue", 17, 123));
        {
            let _inner = begin_fence_wait("relay fetch", 18, u64::MAX - 1, true);
            let inner = current().unwrap();
            assert_eq!((inner.kind, inner.id, inner.value), ("relay fetch", 18, u64::MAX - 1));
        }
        let restored = current().unwrap();
        assert_eq!((restored.kind, restored.id, restored.value, restored.since), (before.kind, before.id, before.value, before.since));
        drop(outer);
        assert!(current().is_none());
        let _off = begin_fence_wait("drawing queue", 19, 456, false);
        assert!(current().is_none());
    }

    #[test]
    fn another_threads_fence_wait_is_reported_until_the_guard_ends() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let _held = begin_fence_wait("test wait", 0x1234, 987654321, true);
            tx.send(()).unwrap();
            wait.recv().unwrap();
        });
        rx.recv().unwrap();
        let label = "test wait fence 0x1234 value 987654321";
        assert!(fence_wait_text(now_us()).contains(label));
        go.send(()).unwrap();
        worker.join().unwrap();
        assert!(!fence_wait_text(now_us()).contains(label));
    }

    #[test]
    fn a_phase_keeps_when_it_began_across_an_inner_one() {
        let _outer = enter("outer");
        let began = rows().iter().find(|r| r.tid == tid()).unwrap().since;
        std::thread::sleep(Duration::from_millis(5));
        drop(enter("inner"));
        assert_eq!(rows().iter().find(|r| r.tid == tid()).unwrap().since, began);
    }

    #[test]
    fn another_threads_phase_is_seen_by_the_watchdog_and_gone_with_the_thread() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::Builder::new()
            .name("a worker".into())
            .spawn(move || {
                let _held = enter("working");
                tx.send(tid()).unwrap();
                wait.recv().unwrap();
            })
            .unwrap();
        let worker_tid = rx.recv().unwrap();
        let seen: Vec<_> = rows().into_iter().filter(|r| r.tid == worker_tid).collect();
        assert_eq!((seen.len(), unpack(seen[0].what), seen[0].thread.as_str()), (1, "working", "a worker"));
        go.send(()).unwrap();
        worker.join().unwrap();
        assert!(rows().iter().all(|r| r.tid != worker_tid));
    }

    #[test]
    fn a_timeline_span_is_a_phase_in_every_build() {
        let mut span = crate::timeline::span("a span of the timeline");
        assert_eq!(mine(), ["a span of the timeline"]);
        span.next("the next span");
        assert_eq!(mine(), ["the next span"]);
        span.end();
        assert!(mine().is_empty());
    }

    #[test]
    fn names_survive_the_packing() {
        for name in ["a", "the title's Present", "write watch: asking the kernel (GetWriteWatch)"] {
            assert_eq!(unpack(pack(name)), name);
        }
        assert_eq!(unpack(0), "");
    }

    const T: u64 = 250_000;

    /// A watch that has seen a present at 1 s, ticking every 50 ms from it.
    fn ticking() -> (Watch, u64) {
        let mut w = Watch::new(900_000);
        assert_eq!(w.tick(1_000_000, 1_000_000, T, &[]), None);
        (w, 1_000_000)
    }

    #[test]
    fn a_stand_its_phases_do_not_cover_says_so() {
        let spent = [(7, pack("a copy's refresh"), 50_000)];
        assert!(Watch::outside(&spent, 16_000_000).starts_with("; for at least 15950 ms of it no thread"));
        assert_eq!(Watch::outside(&spent, 90_000), "");
        assert_eq!(Watch::outside(&[], 16_000_000), "");
    }

    #[test]
    fn a_frame_in_time_is_no_freeze() {
        let (mut w, mut now) = ticking();
        let mut last = now;
        for _ in 0..100 {
            now += 50_000;
            if now - last >= 200_000 {
                last = now;
            }
            assert_eq!(w.tick(now, last, T, &[(1, pack("work"))]), None);
        }
    }

    #[test]
    fn a_freeze_is_said_once_at_the_threshold_again_at_two_seconds_and_ends_with_the_frame() {
        let (mut w, start) = ticking();
        let phase = [(7, pack("a copy's refresh"))];
        let mut said = Vec::new();
        let mut now = start;
        while now < start + 2_500_000 {
            now += 50_000;
            if let Some(e) = w.tick(now, start, T, &phase) {
                said.push(e);
            }
        }
        assert_eq!(said, [Event::Begin(250_000), Event::Still(2_000_000)]);
        // The frame comes at 2.6 s: how long it took, and where it went.
        now += 50_000;
        let last = start + 2_600_000;
        assert_eq!(w.tick(now.max(last), last, T, &[]), Some(Event::End(2_600_000)));
        assert!(w.spent.is_empty());
        // What the threads were seen in is what the line of the end says.
        assert_eq!(w.finished.iter().map(|s| s.1).collect::<Vec<_>>(), [pack("a copy's refresh")]);
        assert!(w.finished[0].2 >= 2_500_000, "{:?}", w.finished);
        // And nothing is said again.
        assert_eq!(w.tick(now + 50_000, last, T, &[]), None);
    }

    #[test]
    fn the_time_of_a_freeze_is_counted_to_the_phases_the_threads_were_seen_in() {
        let (mut w, start) = ticking();
        let (copy, wait) = (pack("a copy's refresh"), pack("the guards' lock"));
        let mut now = start;
        for i in 0..20 {
            now += 50_000;
            // 15 ticks in the copy, 5 in the wait; another thread waits all along.
            let phases = [(7, if i < 15 { copy } else { wait }), (9, wait)];
            w.tick(now, start, T, &phases);
        }
        let spent = |tid, what| w.spent.iter().find(|s| s.0 == tid && s.1 == what).map(|s| s.2);
        assert_eq!(spent(7, copy), Some(750_000));
        assert_eq!(spent(7, wait), Some(250_000));
        assert_eq!(spent(9, wait), Some(1_000_000));
        // By phase over the threads: the wait of both (1,250 ms) before the copy (750 ms).
        let text = Watch::top_phases(&w.spent, 4);
        assert_eq!(text, "'the guards' lock' 1250 ms, 'a copy's refresh' 750 ms");
    }

    #[test]
    fn nothing_is_said_before_the_first_frame() {
        let mut w = Watch::new(0);
        for i in 1..100 {
            assert_eq!(w.tick(i * 50_000, 0, T, &[(1, pack("loading"))]), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_process_look_finds_this_thread_and_its_hard_faults() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let sleeper = std::thread::spawn(move || {
            tx.send(tid()).unwrap();
            wait.recv().unwrap();
        });
        let sleeper_tid = rx.recv().unwrap();
        // Until it waits, and the system says so.
        let found = (0..200).find_map(|_| {
            std::thread::sleep(Duration::from_millis(10));
            look().filter(|l| l.threads.iter().any(|t| t.tid == sleeper_tid && t.state == 5))
        });
        let found = found.expect("the look found the waiting thread");
        let me = found.threads.iter().find(|t| t.tid == tid()).expect("this thread");
        assert_eq!(me.state, 2, "this thread runs: {me:?}");
        // (Of the faults, hard ones are the fewer; CPU times tick every 15 ms.)
        assert!(u64::from(found.hard_faults) <= mem_now().faults, "{found:?}");
        go.send(()).unwrap();
        sleeper.join().unwrap();
    }

    #[test]
    fn a_look_that_is_cut_short_is_none_not_a_panic() {
        assert!(parse_look(&[0; 100], 1).is_none());
        // One entry of 256 bytes for process 7 that claims 3 threads and has none.
        let mut one = vec![0u8; 256];
        one[4] = 3;
        one[80] = 7;
        assert!(parse_look(&one, 7).is_none());
        assert!(parse_look(&one, 8).is_none());
    }

    #[test]
    fn hard_faults_of_a_freeze_are_the_difference_of_two_looks() {
        let begun = Look { hard_faults: 10, threads: vec![] };
        let now = Look { hard_faults: 40, threads: vec![] };
        assert_eq!(hard_faults_between(&begun, &now), 30);
    }

    #[test]
    fn paging_is_said_only_when_it_was_not_trivial() {
        let (gib, mem) = (262_144u64, |read_pages, committed| Mem { read_pages, committed, limit: 8 * 262_144, avail: 262_144, ..Mem::default() });
        let from = mem(0, 4 * gib);
        assert_eq!(paging_text(&from, &mem(100, 4 * gib), Some(3)), None);
        assert!(paging_text(&from, &mem(5000, 4 * gib), None).unwrap().contains("disk_pages_read=5000"));
        assert!(paging_text(&from, &mem(0, 4 * gib), Some(80)).unwrap().contains("hard_faults=80"));
        assert!(paging_text(&from, &mem(0, 7 * gib + gib / 2), None).unwrap().contains("commit_left=0.5GiB"));
    }

    #[cfg(windows)]
    #[test]
    fn the_pc_counters_read() {
        let m = mem_now();
        assert!(m.faults > 0 && m.working_set > 0 && m.avail > 0 && m.limit >= m.committed && m.read_pages > 0, "{m:?}");
        assert!(m.process_commit.is_some_and(|bytes| bytes > 0), "{m:?}");
    }

    #[test]
    fn paging_distinguishes_process_charge_from_system_commit_and_missing_samples() {
        let gib = 1u64 << 30;
        let mut to = Mem { limit: 32 * 262_144, committed: 31 * 262_144, avail: 262_144, ..Mem::default() };
        let text = paging_text(&Mem::default(), &to, None).unwrap();
        assert!(text.contains("system_commit=31.0GiB system_commit_limit=32.0GiB"));
        assert!(!text.contains("process_commit="));
        to.process_commit = Some(12 * gib);
        to.working_set = 16 * gib;
        let text = paging_text(&Mem::default(), &to, None).unwrap();
        assert!(text.contains("process_commit=12.0GiB process_ws=16.0GiB"));
    }
}
