//! Which processors our own threads run on, where a processor has two kinds
//! of cores. `cpu_sets` and `keep_on_fast_cores` are fxceless/victory-fork's
//! (`framelog.rs`, commit 0b0074e0, GPL-3.0-or-later, as this).

use crate::placement;

/// The system's processor sets of group 0: each one's id and its efficiency
/// class (higher is faster).
fn cpu_sets() -> Vec<(u32, u8)> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) };
    let mut sets = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        if info.Size == 0 {
            break;
        }
        // SAFETY: the record's type is CpuSet (the only one there is).
        let set = unsafe { &info.Anonymous.CpuSet };
        if set.Group == 0 {
            sets.push((set.Id, set.EfficiencyClass));
        }
        at += info.Size as usize;
    }
    sets
}

/// The sets of the fastest class, if there are slower ones too.
fn fast_of(sets: &[(u32, u8)]) -> Vec<u32> {
    let best = sets.iter().map(|c| c.1).max().unwrap_or(0);
    let fast: Vec<u32> = sets.iter().filter(|c| c.1 == best).map(|c| c.0).collect();
    if fast.len() == sets.len() { Vec::new() } else { fast }
}

/// The CPU set ids of the fast kind of core; empty where all are alike.
pub(crate) fn fast_ids() -> Vec<u32> {
    fast_of(&cpu_sets())
}

/// `VICTORY_FAST_CORES`: 0: no thread asks; 1: the threads a frame waits for
/// one by one; 2 (the default): the threads they share their work with too;
/// 3: those that work beside the rest as well (lists translated, descriptors
/// made): more threads by then than the fast cores run at a time, while the
/// slow ones stood idle.
fn stage() -> u32 {
    static STAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *STAGE.get_or_init(|| std::env::var("VICTORY_FAST_CORES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2))
}

/// Asks the system to run the calling thread, which a frame waits for, on
/// the fast cores only, where the processor has two kinds. That fork's submit
/// thread was found on a slow one in 1,529 looks of 24,021. (A selection of
/// processors is a preference the scheduler keeps unless nothing of it is
/// free.) The title's threads are not asked for.
/// What each frame thread runs first, set once by who places the title's threads
/// (`VICTORY_PLACEMENT`, `victory_hle`'s placement). Called from the `keep_*` functions, which
/// such threads call as they start.
static ON_FRAME_THREAD: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

pub fn on_frame_thread(start: fn()) {
    let _ = ON_FRAME_THREAD.set(start);
}

fn frame_thread() {
    if let Some(start) = ON_FRAME_THREAD.get() {
        start();
    }
}

pub(crate) fn keep_on_fast_cores(what: &str) {
    frame_thread();
    ask(what, 1);
}

/// [`keep_on_fast_cores`] for one of the threads a submission's preparing or
/// a landing shares its work with.
pub(crate) fn keep_helper_on_fast_cores(what: &str) {
    frame_thread();
    ask(what, 2);
}

/// [`keep_on_fast_cores`] for one of many threads whose work is ahead of what
/// a frame waits for.
pub(crate) fn keep_many_on_fast_cores(what: &str) {
    frame_thread();
    ask(what, 3);
}

/// The priority our own threads that a frame waits for, and those they share
/// their work with, run at (`VICTORY_HELPER_PRIORITY=<n>`, a thread priority
/// from -2 to 2; not given: as made, normal, the submitting thread above
/// normal). A frame's timeline in the first gameplay area (run timeline,
/// 2026-11-26) had such threads woken and not running yet for 4-11 ms of its
/// chain: the listing threads up to 5.4 ms at a time, while the title's own
/// workers held every processor.
fn helper_priority() -> Option<i32> {
    static PRIORITY: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *PRIORITY.get_or_init(|| {
        std::env::var("VICTORY_HELPER_PRIORITY").ok().and_then(|v| v.trim().parse::<i32>().ok()).map(|p| p.clamp(-2, 2))
    })
}

fn ask(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, SetThreadSelectedCpuSets};
    if let Some(priority) = helper_priority() {
        // SAFETY: this thread's own priority.
        let set = unsafe { SetThreadPriority(GetCurrentThread(), priority) } != 0;
        tracing::debug!(what, priority, set, "the thread's priority (VICTORY_HELPER_PRIORITY)");
    }
    if stage() < from {
        return;
    }
    static FAST: std::sync::OnceLock<(Vec<u32>, usize)> = std::sync::OnceLock::new();
    let (fast, of) = FAST.get_or_init(|| {
        let sets = cpu_sets();
        // Not the cores of their own that `placement` keeps for the submitting
        // and relay threads (`VICTORY_SUBMIT_CORE`): their siblings stay to nobody.
        let taken = crate::placement::taken();
        let mut fast = fast_of(&sets);
        fast.retain(|id| !taken.contains(id));
        // Nor the last core `VICTORY_CORE_SPLIT` keeps for the sending threads.
        if let Some(split) = split() {
            fast.retain(|id| !split.last.contains(id));
        }
        (fast, sets.len())
    });
    // All alike (or nothing known): nothing to ask for.
    if fast.is_empty() {
        return;
    }
    // SAFETY: our own thread and a list of the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), fast.as_ptr(), fast.len() as u32) };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), id = "E-GPU-CORES-THREAD-COULD-KEPT-FAST", "the thread could not be kept on the fast cores");
    } else {
        tracing::info!(what, fast = fast.len(), of, "the thread is kept on the fast cores (VICTORY_FAST_CORES=0: not)");
    }
}

/// The last physical core and the rest, for `VICTORY_CORE_SPLIT`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Split {
    /// CPU set ids of the last core's logical processors.
    pub(crate) last: Vec<u32>,
    /// CPU set ids of every other core the process may use.
    pub(crate) rest: Vec<u32>,
    /// Bits of the last core's logical processors (group 0).
    pub(crate) mask: usize,
}

/// Where the line is drawn: the last usable core (by its lowest logical
/// processor, whatever the order the system listed them in) against the rest.
/// `fast` is the CPU set ids of the fast kind of core (empty where all are
/// alike), `allowed` the processors of group 0 the process may run on. With
/// fewer than four physical cores, or too few left for the rest, nothing is
/// split.
fn split_plan(cores: &[placement::Core], fast: &[u32], allowed: usize) -> Option<Split> {
    if cores.len() < 4 {
        return None;
    }
    let mut cores: Vec<&placement::Core> = cores.iter().collect();
    cores.sort_by_key(|c| c.mask.trailing_zeros());
    let usable = |c: &placement::Core| c.mask & allowed == c.mask && (fast.is_empty() || c.cpus.iter().all(|p| fast.contains(&p.1)));
    let at = cores.iter().rposition(|c| usable(c))?;
    let last = cores[at];
    let rest: Vec<u32> = cores
        .iter()
        .enumerate()
        .filter(|(i, c)| *i != at && c.mask & allowed == c.mask)
        .flat_map(|(_, c)| c.cpus.iter().map(|p| p.1))
        .collect();
    if rest.len() < 4 {
        return None;
    }
    Some(Split { last: last.cpus.iter().map(|p| p.1).collect(), rest, mask: last.mask })
}

/// `VICTORY_CORE_SPLIT` (0 or unset: off; read once): on the console the
/// title has seven of the eight cores and the eighth is the system's; here
/// the title's threads, our thirty and the driver's all share every logical
/// processor, and a trace showed about 40% of the critical chain as threads
/// ready and waiting for one, the submitting thread (about 97% busy, the
/// frame's cycle) among them. With the switch the process's default CPU sets
/// become every core but the last, and the last core (both its logical
/// processors) is kept for `victory-submit` and `victory-send` (1), and also
/// `victory-relay` and `victory-late-wait` (2). Not taken together with
/// `VICTORY_SUBMIT_CORE` / `VICTORY_RELAY_CORE` (those set the default sets
/// themselves). A hard affinity of the title's wins over these sets; see
/// `victory-hle`'s count of what it asks for. Not live: the sets are made
/// once and threads are placed as they start. Not measured yet. Level 2 may be
/// worse than level 1: `victory-submit` (about 97% busy) then shares the two
/// logical processors with `victory-send`, `victory-relay` and
/// `victory-late-wait`, and the last two can take time from it and from its
/// sibling. Compare the levels in one run (`VICTORY_AB`) before keeping 2.
fn split_level() -> u32 {
    static LEVEL: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| std::env::var("VICTORY_CORE_SPLIT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0).min(2))
}

fn split() -> Option<&'static Split> {
    static SPLIT: std::sync::OnceLock<Option<Split>> = std::sync::OnceLock::new();
    SPLIT
        .get_or_init(|| {
            if split_level() == 0 {
                return None;
            }
            if !placement::taken().is_empty() {
                tracing::warn!(id = "E-GPU-CORES-VICTORY-CORE-SPLIT-APPLIED", "VICTORY_CORE_SPLIT is not applied: VICTORY_SUBMIT_CORE / VICTORY_RELAY_CORE took cores of their own");
                return None;
            }
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask, SetProcessDefaultCpuSets};
            let (mut process, mut system) = (0usize, 0usize);
            // SAFETY: our own process and two places for the masks.
            let got = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
            let all = placement::cores();
            let Some(plan) = split_plan(&all, &fast_ids(), if got { process } else { usize::MAX }) else {
                tracing::warn!(cores = all.len(), id = "E-GPU-CORES-VICTORY-CORE-SPLIT-APPLIED-2", "VICTORY_CORE_SPLIT is not applied: fewer than four cores, or too few left for the rest");
                return None;
            };
            // SAFETY: our own process and a list of the system's own set ids.
            let ok = unsafe { SetProcessDefaultCpuSets(GetCurrentProcess(), plan.rest.as_ptr(), plan.rest.len() as u32) };
            if ok == 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), id = "E-GPU-CORES-VICTORY-CORE-SPLIT-PROCESS", "VICTORY_CORE_SPLIT: the process's default CPU sets could not be set");
                return None;
            }
            tracing::info!(
                level = split_level(),
                last = format_args!("{:#x}", plan.mask),
                rest = plan.rest.len(),
                "core split: the title and our other threads run off the last core (VICTORY_CORE_SPLIT)"
            );
            Some(plan)
        })
        .as_ref()
}

/// Logical processors (bits of group 0) of the last core while the split
/// is on, else 0. For the log of what the title asks for.
pub fn split_mask() -> usize {
    split().map_or(0, |s| s.mask)
}

/// CPU set ids of the last core while the split is on, else none.
pub fn split_cpu_sets() -> &'static [u32] {
    split().map_or(&[], |s| &s.last)
}

/// Called at the start of a thread that may be given the last core: `from`
/// is the lowest `VICTORY_CORE_SPLIT` value that names it (1: the submitting
/// and sending threads; 2: the relay and the late wait). After the general
/// asks (`keep_on_fast_cores`), which this selection replaces.
pub(crate) fn place_split(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    if split_level() < from {
        return;
    }
    let Some(split) = split() else {
        return;
    };
    // SAFETY: our own thread and a list of the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), split.last.as_ptr(), split.last.len() as u32) };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), id = "E-GPU-CORES-THREAD-COULD-GIVEN-LAST", "the thread could not be given the last core (VICTORY_CORE_SPLIT)");
    } else {
        tracing::info!(what, mask = format_args!("{:#x}", split.mask), "the thread is on the last core (VICTORY_CORE_SPLIT)");
    }
}

/// Whether the threads that the submitting thread waits for run at its
/// priority (`VICTORY_HELPER_PRIORITY`, off unless set and not `0`; with
/// `VICTORY_AB` naming it, on and off while the title runs). They are the
/// threads that spread its work (`shadow::wide`, the pools of `land`), the one
/// that makes the heaps' records and the one that passes over the heap's
/// views beside the lists. They run at normal priority, while the thread that
/// prepares submissions runs above it (`queue::behind`): with every core
/// busy (the title's threads, the list translators) a helper that the
/// submission waits for may stand ready and not run. Raised, a helper never
/// goes above the submitting thread's priority, and none goes below what it
/// had.
fn helpers_raised() -> bool {
    crate::toggled_off!("VICTORY_HELPER_PRIORITY")
}

/// The priority of the thread that prepares submissions, as it last said.
static SUBMITTER: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// The priority the submitting thread last reported (0 before it has).
pub(crate) fn submitter_priority() -> i32 {
    SUBMITTER.load(std::sync::atomic::Ordering::Relaxed)
}

/// Called by the thread that prepares a submission: its priority is the
/// one its helpers are raised to ([`Priority`]).
pub(crate) fn note_submitter() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: a plain query of our own thread (on failure it returns 0x7fffffff, not a priority).
    let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
    // At most above normal: `placement` raises the thread of a core of its own
    // to the highest, and its helpers on the shared cores must not follow.
    let priority = priority.min(THREAD_PRIORITY_ABOVE_NORMAL);
    if (-15..=15).contains(&priority) {
        SUBMITTER.store(priority, std::sync::atomic::Ordering::Relaxed);
    }
}

/// What a helper that had `base` runs at: `submitter` if it is raised and
/// that is higher, else `base`.
fn helper_priority_of(base: i32, submitter: i32, raised: bool) -> i32 {
    if raised { base.max(submitter) } else { base }
}

/// One helper thread's priority ([`helpers_raised`]). [`Self::keep`] is called
/// before each piece of work; it asks the system only when what the thread
/// should run at has changed.
pub(crate) struct Priority {
    base: i32,
    applied: i32,
}

impl Priority {
    /// Made on the helper's own thread, which runs at its `base` priority.
    pub(crate) fn new() -> Self {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_NORMAL};
        // SAFETY: a plain query of our own thread.
        let base = unsafe { GetThreadPriority(GetCurrentThread()) };
        let base = if (-15..=15).contains(&base) { base } else { THREAD_PRIORITY_NORMAL };
        Self { base, applied: base }
    }

    pub(crate) fn keep(&mut self) {
        self.keep_as(helpers_raised(), SUBMITTER.load(std::sync::atomic::Ordering::Relaxed));
    }

    /// At `at` while `on`, else at the priority it was made with.
    pub(crate) fn keep_at(&mut self, on: bool, at: i32) {
        self.keep_as(on, at);
    }

    fn keep_as(&mut self, raised: bool, submitter: i32) {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        let want = helper_priority_of(self.base, submitter, raised);
        if want == self.applied {
            return;
        }
        // SAFETY: our own thread.
        if unsafe { SetThreadPriority(GetCurrentThread(), want) } != 0 {
            self.applied = want;
        }
    }
}

/// `VICTORY_HELPERS_LOW=1` (off by default; with `VICTORY_AB` naming it, on and
/// off while the title runs): our threads that are not on the frame's critical
/// chain run below the title's recording threads. The recorders run at the
/// title's relative priority 0 (mask 0x1f00, priority boost off for the whole
/// process) while our helpers run at 11, above them: in a trace each recorder
/// stood ready for 1.8-2.0 s against 2.1 s running (audit 1128, point 5), and
/// a thread of ours that no frame waits for took the processor from it. With
/// this on, the threads that [`register_off_chain_thread`] was called on (the one that
/// lets retired objects go, the one that makes host lists ahead, the pipeline
/// book's, the streaming readers) run one level below normal, under the
/// recorders, and never above what they had. They are not the ones a frame
/// waits for (`victory-submit`, `-wide`, `-list`, `-send`, `-relay`,
/// `-late-wait`, the landing pools, `-heap-sync`, `-aside`), which are left
/// alone. Not measured: nothing here was run in the game.
///
/// `VICTORY_TITLE_BOOST=1` (off by default, `VICTORY_AB` too) turns the
/// process's priority boost back on, so that a recorder that waited gets a
/// step up when its wait ends, as an ordinary thread does. It is the process's
/// own flag, so it covers every thread, ours too: `placement`'s thread with a
/// core of its own has its own flag, which a process-wide call also sets, and
/// that is why this is a separate switch. What the process had is put back when
/// it goes off.
///
/// Priority inversion: windows gives no priority to a thread that holds a
/// lock a higher one waits for, and the machine has about 0.1 idle CPUs. A
/// lowered `victory-bury` preempted inside a driver or dxgkrnl release path
/// can make the submit or send thread wait on what it holds; a starved
/// `victory-lists-ahead` leaves the submit thread to make its own lists (about
/// 7 % of it, on the critical chain); the `dstorage` workers lowered to -1, as
/// the title's pager is, may delay texture streaming (pop-in, not damage).
/// Read the "priority set again" lines and the pair medians together. With
/// `VICTORY_TITLE_BOOST` on, a lowered helper gets a boost when it wakes,
/// which partly undoes this switch.
///
/// Live: [`keep_off_chain`], called at each present after `VICTORY_AB` has
/// stored the phase, sets the registered threads' priority (a handle of ours to
/// each) and the process's boost again when a switch flipped: two atomic
/// compares when nothing did.
struct OffChain {
    handle: usize,
    base: i32,
}

static OFF_CHAIN: std::sync::Mutex<Vec<OffChain>> = std::sync::Mutex::new(Vec::new());
/// 1 while the registered threads are lowered.
static OFF_LOW_APPLIED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// The state the boost switch was last acted on (1 enabled by us), so that a
/// failing call is not tried again at every present.
static BOOST_SEEN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// What the process's boost flag was before we enabled it (1 disabled, 0
/// enabled), and whether we hold it changed.
struct BoostState {
    before: i32,
    applied: bool,
}
static BOOST_STATE: std::sync::Mutex<BoostState> = std::sync::Mutex::new(BoostState { before: 1, applied: false });
/// The level the lowered threads run at: below the recorders' normal.
const OFF_CHAIN_PRIORITY: i32 = windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL;

/// Whether either switch is named at all (variable or `VICTORY_AB`): if not,
/// nothing is looked at or touched.
fn off_chain_named() -> bool {
    static NAMED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *NAMED.get_or_init(|| {
        ["VICTORY_HELPERS_LOW", "VICTORY_TITLE_BOOST"].iter().any(|name| {
            #[cfg(feature = "ab")]
            if crate::ab::bit(name).is_some() {
                return true;
            }
            // exactly "1", as `asked_for!` reads them, so that another value
            // cannot leave a switch named while it reads as off.
            std::env::var_os(name).is_some_and(|v| v == "1")
        })
    })
}

/// What a registered thread that had `base` runs at with the switch `low`.
fn off_chain_priority_of(base: i32, low: bool) -> i32 {
    if low { base.min(OFF_CHAIN_PRIORITY) } else { base }
}

/// Called on a thread of ours that no frame waits for, once, before its loop.
/// Does nothing unless a switch above is named. Keeps a handle of the thread
/// and applies the state the switches are in now.
pub fn register_off_chain_thread() {
    use windows_sys::Win32::Foundation::DuplicateHandle;
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, HANDLE};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_NORMAL};
    if !off_chain_named() {
        return;
    }
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates this thread's pseudo handle into a real one of our
    // own process; `own` is a place for the new handle.
    let copied = unsafe { DuplicateHandle(GetCurrentProcess(), GetCurrentThread(), GetCurrentProcess(), &mut own, 0, 0, DUPLICATE_SAME_ACCESS) };
    if copied == 0 || own.is_null() {
        tracing::warn!(error = %std::io::Error::last_os_error(), id = "E-GPU-CORES-OFF-CHAIN-THREADS-THREAD", "off-chain threads: a thread's handle could not be kept (VICTORY_HELPERS_LOW)");
        return;
    }
    // SAFETY: a plain query of our own thread.
    let base = unsafe { GetThreadPriority(GetCurrentThread()) };
    let base = if (-15..=15).contains(&base) { base } else { THREAD_PRIORITY_NORMAL };
    // A thread started after the switch was on (or a player build, where
    // nothing flips later) takes the state at once; the others were set when
    // it flipped. Under the lock, so that a flip cannot pass it by.
    let mut list = OFF_CHAIN.lock().unwrap_or_else(|e| e.into_inner());
    if crate::asked_for!("VICTORY_HELPERS_LOW") {
        // SAFETY: a handle of ours to this thread.
        unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(own, off_chain_priority_of(base, true)) };
        OFF_LOW_APPLIED.store(1, std::sync::atomic::Ordering::Relaxed);
    }
    list.push(OffChain { handle: own as usize, base });
    drop(list);
    // The process's boost, once, for a player build.
    keep_off_chain();
}

/// The present is over (after `ab::presented` stored the phase's switches) or
/// a thread was registered: sets the registered threads' priority and the
/// process's boost again if a switch flipped since.
pub(crate) fn keep_off_chain() {
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessPriorityBoost, SetProcessPriorityBoost, SetThreadPriority};
    if !off_chain_named() {
        return;
    }
    let low = crate::asked_for!("VICTORY_HELPERS_LOW");
    let boost = crate::asked_for!("VICTORY_TITLE_BOOST");
    // Both checks come before any lock, so that a present where nothing
    // flipped costs two atomic loads.
    if OFF_LOW_APPLIED.load(Relaxed) != u8::from(low) {
        let list = OFF_CHAIN.lock().unwrap_or_else(|e| e.into_inner());
        // Looked at again under the lock: a thread registering at the same
        // time may have taken the state already.
        if OFF_LOW_APPLIED.swap(u8::from(low), Relaxed) != u8::from(low) {
            let mut failed = 0usize;
            for t in list.iter() {
                // SAFETY: a handle of ours to one of our threads.
                failed += usize::from(unsafe { SetThreadPriority(t.handle as HANDLE, off_chain_priority_of(t.base, low)) } == 0);
            }
            let threads = list.len();
            drop(list);
            tracing::info!(low, threads, failed, "off-chain threads: priority set again (VICTORY_HELPERS_LOW)");
        }
    }
    if BOOST_SEEN.load(Relaxed) != u8::from(boost) {
        // The whole read-then-set is under one lock: `dstorage` registers many
        // workers at once, and two of them must not both read the flag before
        // either has changed it (the second would keep the first's change as
        // "what the process had" and put the wrong value back).
        let mut state = BOOST_STATE.lock().unwrap_or_else(|e| e.into_inner());
        if BOOST_SEEN.load(Relaxed) != u8::from(boost) {
            // The attempt is recorded whether it worked or not, so that a
            // failing call is logged once per flip and not at every present.
            BOOST_SEEN.store(u8::from(boost), Relaxed);
            let mut before = 0i32;
            // SAFETY: our own process and a place for the flag.
            let ok = unsafe {
                if boost {
                    GetProcessPriorityBoost(GetCurrentProcess(), &mut before) != 0 && {
                        state.before = before;
                        let set = SetProcessPriorityBoost(GetCurrentProcess(), 0) != 0;
                        state.applied = set;
                        set
                    }
                } else if state.applied {
                    // Restores the process flag, which also makes every thread
                    // boost-off again, `placement`'s thread included.
                    let set = SetProcessPriorityBoost(GetCurrentProcess(), state.before) != 0;
                    state.applied = !set;
                    set
                } else {
                    true
                }
            };
            let was_disabled = state.before;
            drop(state);
            tracing::info!(boost, ok, was_disabled, "the process's priority boost set again (VICTORY_TITLE_BOOST)");
        }
    }
}

/// `VICTORY_BURN=<n>` (builds with the `ab` feature, which diagnostics builds have; off by default, joins `VICTORY_AB`
/// as `VICTORY_BURN`): a probe of what a logical CPU is worth to the frame.
/// `n` threads of ours (2 when the variable is not set and `VICTORY_AB` names
/// it; at most 15) spin while it is on, each taking a logical CPU when the
/// scheduler gives it one, at the priority our threads that a frame waits for
/// run at: above normal in a process of the above-normal class
/// (`victory-hle` `ahead_of_other_programs`), 11 of 31, below the title's
/// 12-15. An in-run A/B of it gives the ms of frame per logical CPU taken,
/// which no run has measured: the price of the CPU any design adds. The CPU
/// the threads got is in [`burn_line`]. Off, the threads sleep and look again
/// every 10 ms.
#[cfg(feature = "ab")]
fn burning() -> bool {
    static ASKED: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
    match *ASKED.get_or_init(|| match crate::ab::bit("VICTORY_BURN") {
        Some(bit) => Err(bit),
        None => Ok(burn_threads() > 0),
    }) {
        Ok(on) => on,
        Err(bit) => crate::ab::on(bit),
    }
}

/// `VICTORY_BURN_MORE` (joins `VICTORY_AB` as such, with `VICTORY_BURN=4`): the
/// burning threads from the third on follow this switch instead, so that one
/// run has the frame with none, two and four of them spinning.
#[cfg(feature = "ab")]
fn burning_at(index: u32) -> bool {
    match (index >= 2).then(|| crate::ab::bit("VICTORY_BURN_MORE")).flatten() {
        Some(bit) => crate::ab::on(bit),
        None => burning(),
    }
}

/// How many threads [`burning`] spins on.
#[cfg(feature = "ab")]
fn burn_threads() -> u32 {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let default = if crate::ab::bit("VICTORY_BURN").is_some() { 2 } else { 0 };
        crate::switch::parsed::<u32>("VICTORY_BURN").unwrap_or(default).min(15)
    })
}

/// 100 ns units of CPU the burning threads got since the last [`burn_line`].
#[cfg(feature = "ab")]
static BURNED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The title presented (diagnostics builds): the first time, the threads of
/// [`burning`] are started if it is ever to be on. They run as long as the
/// process does and touch nothing of ours or the title's.
#[cfg(feature = "ab")]
pub(crate) fn burn_frame() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let n = burn_threads();
        for i in 0..n {
            let spawned = std::thread::Builder::new().name(format!("victory-burn-{i}")).spawn(move || burn(i));
            if let Err(e) = spawned {
                tracing::warn!(error = %e, id = "E-GPU-CORES-BURNING-THREAD-STARTED-VICTORY", "a burning thread was not started (VICTORY_BURN)");
            }
        }
        if n > 0 {
            tracing::info!(threads = n, "threads that burn a logical CPU each while VICTORY_BURN is on");
        }
    });
}

/// One thread of [`burning`].
#[cfg(feature = "ab")]
fn burn(index: u32) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: our own thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    let cpu = || {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut made, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: our own thread, four valid out pointers.
        unsafe { GetThreadTimes(GetCurrentThread(), &mut made, &mut ended, &mut kernel, &mut user) };
        let of = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        of(kernel) + of(user)
    };
    let mut last = cpu();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    loop {
        if !burning_at(index) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        // Spins a millisecond at a time, then looks at the switch again.
        let from = std::time::Instant::now();
        while from.elapsed() < std::time::Duration::from_millis(1) {
            for _ in 0..256 {
                x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407));
            }
        }
        let now = cpu();
        BURNED.fetch_add(now.saturating_sub(last), std::sync::atomic::Ordering::Relaxed);
        last = now;
    }
}

/// The CPU the threads of [`burning`] got, per frame, for the frame line;
/// nothing when there are none.
#[cfg(feature = "ab")]
pub(crate) fn burn_line(frames: f64) {
    let n = burn_threads();
    if n == 0 {
        return;
    }
    let ms = BURNED.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e4 / frames.max(1.0);
    tracing::info!(
        "burning threads (VICTORY_BURN): {n} of them, on {}, {ms:.2} ms of CPU per frame between them (by the system's \
         thread times, which count in ticks of the clock)",
        burning()
    );
}

/// Reads `dst.len()` bytes of the title's memory at `src` without faulting
/// (false if a page is not readable). For the title's own pointers in the
/// import wrappers of `victory-hle`, which are untrusted.
pub fn read_title_bytes(src: *const u8, dst: &mut [u8]) -> bool {
    crate::host::read_into(src, dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_off_chain_thread_goes_below_normal_and_never_above_what_it_had() {
        assert_eq!(off_chain_priority_of(0, true), -1);
        assert_eq!(off_chain_priority_of(0, false), 0);
        assert_eq!(off_chain_priority_of(-2, true), -2, "not raised");
        assert_eq!(off_chain_priority_of(1, true), -1);
    }

    #[test]
    fn the_fast_cores_are_those_of_the_best_class_if_there_is_a_worse_one() {
        assert_eq!(fast_of(&[(256, 1), (257, 1), (258, 0)]), [256, 257]);
        assert!(fast_of(&[(256, 0), (257, 0)]).is_empty());
        assert!(fast_of(&[]).is_empty());
        assert!(!cpu_sets().is_empty());
        std::thread::spawn(|| keep_on_fast_cores("test")).join().unwrap();
    }

    #[test]
    fn the_last_core_is_split_off_from_four_cores_up() {
        let eight: Vec<placement::Core> = (0..8u32)
            .map(|c| placement::Core { mask: 3 << (2 * c), cpus: vec![(2 * c, 100 + 2 * c), (2 * c + 1, 101 + 2 * c)] })
            .collect();
        let s = split_plan(&eight, &[], usize::MAX).unwrap();
        assert_eq!((s.last.clone(), s.mask, s.rest.len()), (vec![114, 115], 3 << 14, 14));
        assert!(!s.rest.contains(&114));
        // listed in another order, the last is still the highest
        let mut shuffled = eight.clone();
        shuffled.reverse();
        assert_eq!(split_plan(&shuffled, &[], usize::MAX), Some(s));
        assert!(split_plan(&eight[..3], &[], usize::MAX).is_none(), "fewer than four cores");
        // the process may not use the last core: the one before it is taken
        assert_eq!(split_plan(&eight, &[], (1 << 14) - 1).unwrap().mask, 3 << 12);
        // the last two are the slow kind
        let fast: Vec<u32> = (100..112).collect();
        assert_eq!(split_plan(&eight, &fast, usize::MAX).unwrap().mask, 3 << 10);
    }

    #[test]
    fn a_helper_is_raised_to_the_submitting_threads_priority_and_never_above() {
        assert_eq!(helper_priority_of(0, 1, true), 1);
        assert_eq!(helper_priority_of(0, 1, false), 0);
        assert_eq!(helper_priority_of(0, -1, true), 0, "not lowered to a slower submitter");
        assert_eq!(helper_priority_of(2, 1, true), 2, "not lowered");
        std::thread::spawn(|| {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
            // SAFETY: a plain query of our own thread.
            let now = || unsafe { GetThreadPriority(GetCurrentThread()) };
            let mut priority = Priority::new();
            assert_eq!(now(), 0);
            priority.keep_as(true, 1);
            assert_eq!(now(), 1);
            priority.keep_as(true, -1);
            assert_eq!(now(), 0, "the submitter came down, and the helper with it");
            priority.keep_as(true, 1);
            priority.keep_as(false, 1);
            assert_eq!(now(), 0, "switched off while the title runs");
        })
        .join()
        .unwrap();
    }
}
