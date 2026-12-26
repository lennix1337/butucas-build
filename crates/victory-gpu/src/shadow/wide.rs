//! The fork-join pool of the layer (`victory-wide-*`): jobs of copies,
//! compares and merges are fanned out over kept threads and the caller is
//! one more worker; also `SideHold` and `solo_thread`.
//! The caller is usually the submit thread or the relay. Moves no bytes of its
//! own; it carries the copies of rule 3. Neighbours: `fanout`, `snapshots`.

use super::*;

/// The unit shader writes are looked for and put back in.
pub(super) const PIECE: usize = 64 << 10;

/// Calls `f` with `[from, to)` cut at multiples of [`PIECE`].
pub(super) fn for_pieces_of(from: usize, to: usize, mut f: impl FnMut(usize, usize)) {
    let mut at = from;
    while at < to {
        let next = ((at / PIECE + 1) * PIECE).min(to);
        f(at, next);
        at = next;
    }
}

/// Copies `len` bytes, on several threads if they are many: a snapshot of
/// the world's big heap is 100-170 MB per submission, 2-4 GB a frame, and
/// one thread copies some 8 GB/s.
///
/// # Safety
/// Both ranges are valid for `len` bytes and do not overlap.
pub(super) unsafe fn copy_wide(src: *const u8, dst: *mut u8, len: usize) {
    const PER_THREAD: usize = 16 << 20;
    let threads = (len / PER_THREAD).clamp(1, 6);
    if threads == 1 {
        // SAFETY: the caller's.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
        return;
    }
    let (src, dst, each) = (src as usize, dst as usize, len.div_ceil(threads));
    std::thread::scope(|s| {
        for i in 0..threads {
            let at = (i * each).min(len);
            let n = each.min(len - at);
            s.spawn(move || {
                // SAFETY: a part of the caller's ranges.
                unsafe { std::ptr::copy_nonoverlapping((src + at) as *const u8, (dst + at) as *mut u8, n) };
            });
        }
    });
}

/// Whether the snapshots of a submission's shader-written ranges, and the
/// compare that finds what the shaders wrote, run on several threads
/// across ranges (`VICTORY_WIDE_BACK=1`; off by default).
///
/// Both ran range by range on the submitting thread, a range on several
/// threads only if it was 16 MiB or more. The ranges left on the CPU's side
/// since the big buffers went to the card are small and many: in run 86,
/// 7,024 declared ranges a frame, 375 MB of them compared after the card
/// ran in 563 pieces of work, none of 16 MiB: 51 ms a frame of snapshots
/// and 35 ms of comparing, one thread, bound by one core's memory speed.
///
/// With the switch a submission's snapshots are noted as it is prepared
/// and taken together when its refreshes are done, just before it goes to
/// the card ([`take_snapshots`]), and the compares of everything declared
/// run together after the card ([`find_all`]), both cut into pieces of
/// work of about 1 MiB for a few threads that are kept ([`wide`]). The
/// bytes taken and the bytes compared are the same ones: a range's bytes
/// cannot change between the moment it is declared and the end of the
/// preparing (a declared range is left alone by every refresh, the title's
/// own copies write title memory and not the copy, and the card runs the
/// lists only afterwards).
pub(crate) fn wide_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default; `VICTORY_WIDE_BACK=0` turns it off.
    *ON.get_or_init(|| std::env::var_os("VICTORY_WIDE_BACK").is_none_or(|v| v != "0"))
}

pub(super) type Job = Box<dyn FnOnce() + Send>;

/// Threads kept for [`wide`]: what they are to do, and the word that there
/// is something.
pub(super) struct Workers {
    pub(super) jobs: Mutex<std::collections::VecDeque<Job>>,
    pub(super) more: std::sync::Condvar,
    /// How many jobs there are, for [`spin`].
    pub(super) there: std::sync::atomic::AtomicUsize,
    /// How many helpers wait on `more`, counted under the `jobs` lock (for
    /// `VICTORY_WIDE_WAKE_SLEEPERS`).
    pub(super) sleeping: std::sync::atomic::AtomicUsize,
}

/// Waits awake until `there` says so, `VICTORY_WIDE_SPIN` microseconds at
/// most (0, the default: not at all): asleep, a thread is woken in 50 us and
/// more, 95 times a frame.
pub(super) fn spin(there: impl Fn() -> bool) {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_mut))]
    let mut most = *MOST.get_or_init(|| crate::switch::parsed("VICTORY_WIDE_SPIN").unwrap_or(0));
    // In an A/B run (`VICTORY_AB=..,VICTORY_WIDE_SPIN_ON`): the variable's
    // microseconds when on (200 if it is not given), none when off.
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_WIDE_SPIN_ON") {
        most = if on { if most == 0 { 200 } else { most } } else { 0 };
    }
    if most == 0 {
        return;
    }
    let began = std::time::Instant::now();
    while !there() && (began.elapsed().as_micros() as u64) < most {
        for _ in 0..16 {
            std::hint::spin_loop();
        }
    }
}

/// How many threads are kept for [`wide`] and work at once.
pub(super) fn wide_threads() -> usize {
    if wide_more() { wide_started() } else { wide_base() }
}

pub(super) fn wide_base() -> usize {
    (crate::cpus::logical() / 4).clamp(2, 6)
}

/// How many are started: with [`wide_more`] all of them work, else the
/// first [`wide_base`].
pub(super) fn wide_started() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let more = std::env::var("VICTORY_WIDE_MORE_THREADS").ok().and_then(|v| v.trim().parse().ok());
        more.unwrap_or_else(|| (crate::cpus::logical() / 2).clamp(2, 10)).max(wide_base())
    })
}

/// Whether more threads than [`wide_base`] share the work of [`wide`]
/// (`VICTORY_WIDE_MORE=1`, off by default; A/B-able in one run with
/// `VICTORY_AB=<s>,VICTORY_WIDE_MORE`; `VICTORY_WIDE_MORE_THREADS=<n>`: how
/// many in all, else half the logical processors, 10 at most): the
/// submission's refreshes wait for the slowest thread's last piece, and the
/// submitting thread is one of five.
pub(super) fn wide_more() -> bool {
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_WIDE_MORE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WIDE_MORE"))
}

pub(super) fn workers() -> &'static Workers {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let workers = WORKERS.get_or_init(|| Workers {
        jobs: Mutex::new(std::collections::VecDeque::new()),
        more: std::sync::Condvar::new(),
        there: std::sync::atomic::AtomicUsize::new(0),
        sleeping: std::sync::atomic::AtomicUsize::new(0),
    });
    STARTED.call_once(|| {
        for i in 0..wide_started() {
            let _ = std::thread::Builder::new().name(format!("victory-wide-{i}")).spawn(move || {
                // (Those past the first few take no work while the switch is off.)
                let extra = i >= wide_base();
                crate::cores::keep_helper_on_fast_cores("victory-wide");
                // (The submitting thread waits for its jobs.)
                let mut priority = crate::cores::Priority::new();
                let workers = WORKERS.get().expect("made above");
                loop {
                    priority.keep();
                    let job = {
                        // A little while awake first: the next work comes
                        // within microseconds more often than not.
                        spin(|| workers.there.load(Ordering::Acquire) > 0);
                        let mut jobs = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if (!extra || wide_more())
                                && let Some(job) = jobs.pop_front()
                            {
                                workers.there.fetch_sub(1, Ordering::AcqRel);
                                break job;
                            }
                            workers.sleeping.fetch_add(1, Ordering::Relaxed);
                            jobs = workers.more.wait(jobs).unwrap_or_else(|e| e.into_inner());
                            workers.sleeping.fetch_sub(1, Ordering::Relaxed);
                        }
                    };
                    // With [`wide_lazy_wake`]: work is still queued, so wake
                    // one more helper from here (after the lock is let go, so
                    // it does not wake into a held lock).
                    if wide_lazy_wake() && workers.there.load(Ordering::Acquire) > 0 {
                        workers.more.notify_one();
                    }
                    priority.keep();
                    let _working = crate::timeline::span("a job for another thread");
                    job();
                }
            });
        }
    });
    workers
}

/// Since the last frame line, of [`wide`] calls with two jobs or more:
/// [0] calls, [1] nanoseconds this thread worked before the join, [2]
/// nanoseconds it waited at the join.
pub(super) static WIDE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Logs and clears [`WIDE`], per frame; nothing if no call was counted.
pub(crate) fn wide_line(frames: f64) {
    let a: [u64; 4] = std::array::from_fn(|i| ADAPT[i].swap(0, Ordering::Relaxed));
    if a[0] + a[1] > 0 {
        let frames = frames.max(1.0);
        tracing::info!(
            "adaptive fork-joins (VICTORY_WIDE_ADAPT), per frame: {:.1} done on the calling thread alone, {:.1} woke helpers; {:.1} helper wakes asked, {:.1} with the switch off",
            a[0] as f64 / frames,
            a[1] as f64 / frames,
            a[2] as f64 / frames,
            a[3] as f64 / frames
        );
    }
    let c: [u64; 3] = std::array::from_fn(|i| WIDE[i].swap(0, Ordering::Relaxed));
    if c[0] == 0 {
        return;
    }
    let frames = frames.max(1.0);
    tracing::info!(
        "fork-joins on the kept threads, per frame (every caller of the kept threads: refreshes, snapshots, merges): {:.1} calls, this thread worked {:.2} ms before the join and waited {:.2} ms at it",
        c[0] as f64 / frames,
        c[1] as f64 / 1e6 / frames,
        c[2] as f64 / 1e6 / frames
    );
}

/// The lock of a copy's CPU side held by a refresh with `VICTORY_DECLARE_BOUND`
/// (see [`Shadow::update`]), with [`wide`] run serially on this thread until
/// it is let go, and the time held counted.
pub(super) struct SideHold<'a> {
    pub(super) _guard: std::sync::MutexGuard<'a, Option<Vec<u8>>>,
    pub(super) was_solo: bool,
    pub(super) since: std::time::Instant,
}

impl<'a> SideHold<'a> {
    pub(super) fn take(lock: &'a Mutex<Option<Vec<u8>>>) -> SideHold<'a> {
        // Solo first: nothing is popped from the shared queue while this
        // thread waits for the lock either.
        let was_solo = SOLO.replace(true);
        let _guard = crate::lazy::waited(lock, crate::lazy::WAIT_SIDE);
        SideHold { _guard, was_solo, since: std::time::Instant::now() }
    }
}

impl Drop for SideHold<'_> {
    fn drop(&mut self) {
        crate::declare::held_side(self.since.elapsed().as_nanos() as u64);
        SOLO.set(self.was_solo);
    }
}

thread_local! {
    /// Set on the write-behind pump's thread while it copies: [`wide`] runs the
    /// jobs there in order and never uses the shared queue.
    pub(super) static SOLO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// This thread runs the jobs it would give to [`wide`] itself, always.
pub(crate) fn solo_thread() {
    SOLO.set(true);
}

/// Whether [`wide`] wakes its helpers in a chain instead of one wake for each
/// from the calling thread, and looks awake for a short while at the join
/// when one piece is left (`VICTORY_WIDE_LAZY_WAKE=1`, off by default; read
/// per call, so `VICTORY_AB=<s>,VICTORY_WIDE_LAZY_WAKE` flips it live).
///
/// Off: the calling thread (the submitting thread) makes a wake call to the
/// kernel for each job, up to all helpers (profile f-prof-1129-1107:
/// `shadow::wide` is 26 % of the thread, ~13 % of it futex wakes and waits).
/// On: it makes one; each helper that takes a job from a queue that is not
/// empty makes the next, on its own time. A job taken by this thread first
/// is as before, and the queue is always drained by this thread too, so a
/// broken chain only costs parallelism. Safe to flip at any moment: it only
/// changes who calls `notify_one`.
pub(super) fn wide_lazy_wake() -> bool {
    crate::toggled_off!("VICTORY_WIDE_LAZY_WAKE")
}

/// Whether [`wide`] wakes only the helpers that are asleep
/// (`VICTORY_WIDE_WAKE_SLEEPERS=1`, off by default; read per call). Safe to
/// flip at any moment: it only changes how many `notify_one` calls are made.
pub(super) fn wide_wake_sleepers() -> bool {
    crate::toggled_off!("VICTORY_WIDE_WAKE_SLEEPERS")
}

/// Whether [`wide`] counts its jobs done with an atomic and wakes the one
/// thread that waits for the last (`VICTORY_WIDE_JOIN_ATOMIC=1`, off by
/// default; read per call, so `VICTORY_AB=<s>,VICTORY_WIDE_JOIN_ATOMIC` flips
/// it live).
///
/// Off: each job takes a mutex to count itself done, and the last calls
/// `notify_all` on a condvar while still holding it, so the waiting thread
/// (the submitting thread, 5.8 % of it in `futex_wait` in f-prof-1129-1107,
/// ~95 joins a frame) wakes into a lock it cannot take yet and sleeps again
/// until the notifier lets go. On: one `fetch_sub` per job, one `unpark` of
/// the waiter by the last job, no lock and no second allocation of a condvar
/// on the path. The jobs run as before and `wide` still returns only when
/// all are done (the safety of [`wide_map`] rests on that, and it holds: the
/// count reaches 0 only after the last job's closure has finished, also on
/// unwind, as `Done` drops then). Safe to flip at any moment: each call
/// reads it once and uses the one mechanism start to end.
pub(super) fn wide_join_atomic() -> bool {
    crate::toggled_off!("VICTORY_WIDE_JOIN_ATOMIC")
}

/// How long [`wide`] looks awake at its join for the last piece, with
/// [`wide_lazy_wake`].
pub(super) const LAZY_SPIN: std::time::Duration = std::time::Duration::from_micros(40);

/// Runs `jobs` on the kept threads and on this one, and returns when all
/// of them are done. The jobs copy and compare memory; they do not panic.
///
/// Each job a thread runs is a span of the flight recorder named by the file
/// that forked it (its argument: the line), so a dump says what the pool's
/// time goes to. The recorder's read is about 20 ns a job.
#[track_caller]
pub(super) fn wide(jobs: Vec<Job>) {
    let forked_at = std::panic::Location::caller();
    // The write-behind pump's thread does its jobs itself ([`Shadow::pump_update`]).
    if jobs.len() < 2 || SOLO.get() {
        for job in jobs {
            job();
        }
        return;
    }
    let workers = workers();
    let _wide = crate::timeline::span("work spread over threads");
    // Split in two for [`WIDE`]: what this thread did itself, and what it
    // stood for after that.
    let began = std::time::Instant::now();
    // Helpers woken: one for each job beyond the one this thread takes
    // first, at most all of them. All were woken for every call (4 for 2
    // jobs), and those that found nothing went back to sleep; a helper busy
    // meanwhile looks at the queue before it sleeps again, and this thread
    // takes what nobody took.
    let wake = (jobs.len() - 1).min(wide_threads());
    let atomic_join = wide_join_atomic();
    let left = Arc::new((Mutex::new(jobs.len()), std::sync::Condvar::new()));
    // With `VICTORY_WIDE_WAKE_SLEEPERS` (off, live): the helpers asleep,
    // counted under the lock the jobs are queued under, and no more woken
    // than that. Off, each call wakes up to every helper (a `notify_all` of
    // eight when the call has eight jobs), and those already awake find the
    // queue empty and sleep again: a wake is ~10-50 us of the waker's time
    // and the sleeper's (`ntdll` wait and wake were 63 % of the helpers'
    // CPU in profile f-prof-1129-1107). A helper busy meanwhile looks at the
    // queue before it sleeps, and this thread takes what nobody does.
    let asleep = wide_wake_sleepers();
    let mut sleeping = usize::MAX;
    // With [`wide_join_atomic`]: the number of jobs not done, and the thread
    // that waits for it to reach 0.
    let remaining = Arc::new(std::sync::atomic::AtomicUsize::new(jobs.len()));
    let waiter = std::thread::current();
    {
        let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if asleep {
            sleeping = workers.sleeping.load(Ordering::Relaxed);
        }
        for job in jobs {
            let left = left.clone();
            let (remaining, waiter) = (remaining.clone(), waiter.clone());
            workers.there.fetch_add(1, Ordering::AcqRel);
            queue.push_back(Box::new(move || {
                struct Done(Arc<(Mutex<usize>, std::sync::Condvar)>, Arc<std::sync::atomic::AtomicUsize>, std::thread::Thread, bool);
                impl Drop for Done {
                    fn drop(&mut self) {
                        if self.3 {
                            // The release makes the job's writes the waiter's
                            // to see; the last job to finish wakes that one
                            // thread (a condvar's notify under its lock woke
                            // the waiter into a lock still held).
                            if self.1.fetch_sub(1, Ordering::AcqRel) == 1 {
                                self.2.unpark();
                            }
                            return;
                        }
                        let mut n = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
                        *n -= 1;
                        if *n == 0 {
                            self.0.1.notify_all();
                        }
                    }
                }
                let _done = Done(left, remaining, waiter, atomic_join);
                let began = crate::flight::span_begin();
                job();
                crate::flight::span_end_with_arg(forked_at.file(), began, u64::from(forked_at.line()));
            }));
        }
    }
    if asleep && !wide_lazy_wake() {
        (0..wake.min(sleeping)).for_each(|_| workers.more.notify_one());
    } else if wide_lazy_wake() {
        // One wake from here; each helper that takes a job wakes the next
        // while the queue is not empty. A helper that is busy or may not
        // work (past [`wide_base`]) ends the chain, and this thread takes
        // what is left below, so nothing waits for a wake.
        workers.more.notify_one();
    } else if wake >= wide_threads() {
        workers.more.notify_all();
    } else {
        (0..wake).for_each(|_| workers.more.notify_one());
    }
    loop {
        let job = workers.jobs.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        match job {
            Some(job) => {
                workers.there.fetch_sub(1, Ordering::AcqRel);
                job()
            }
            None => break,
        }
    }
    let worked = began.elapsed();
    spin(|| if atomic_join { remaining.load(Ordering::Acquire) == 0 } else { left.0.try_lock().is_ok_and(|n| *n == 0) });
    if wide_lazy_wake() {
        // One piece left, about to finish: a short look awake is cheaper
        // than sleeping and being woken (50 us and more).
        let began = std::time::Instant::now();
        while began.elapsed() < LAZY_SPIN && if atomic_join { remaining.load(Ordering::Acquire) == 1 } else { left.0.try_lock().is_ok_and(|n| *n == 1) } {
            for _ in 0..16 {
                std::hint::spin_loop();
            }
        }
    }
    if atomic_join {
        // (A park that comes early or twice does no harm: the count is read
        // again each time, and a token left over only makes a later park of
        // this thread return once without cause.)
        while remaining.load(Ordering::Acquire) > 0 {
            std::thread::park();
        }
    } else {
        let mut n = left.0.lock().unwrap_or_else(|e| e.into_inner());
        while *n > 0 {
            n = left.1.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        drop(n);
    }
    let waited = began.elapsed().saturating_sub(worked);
    WIDE[0].fetch_add(1, Ordering::Relaxed);
    WIDE[1].fetch_add(worked.as_nanos() as u64, Ordering::Relaxed);
    WIDE[2].fetch_add(waited.as_nanos() as u64, Ordering::Relaxed);
}

/// [`wide`], for the host's own work on host copies (a submission's
/// refreshes, the merge of what shaders wrote to card copies).
#[track_caller]
pub(crate) fn wide_run(jobs: Vec<Box<dyn FnOnce() + Send>>) {
    wide(jobs);
}

/// Bytes as the 4 KiB a copy's `heat` counts (up, saturating).
pub(crate) fn heat_units(bytes: usize) -> u32 {
    u32::try_from(bytes.div_ceil(4096)).unwrap_or(u32::MAX)
}

/// Whether [`wide_each`] and [`wide_map`] start on this thread alone and wake
/// helpers only for the work that is left (`VICTORY_WIDE_ADAPT=1`, off by
/// default; read per call, so `VICTORY_AB=<s>,VICTORY_WIDE_ADAPT` flips it live).
///
/// Off: every call queues one job for each thread it may use and wakes them
/// all; the profile of a world run has the pool's threads in park and unpark
/// (`NtWaitForAlertByThreadId`) for 55 % of their time, and most flushes are
/// tiny (median 94 us, 92 % of refreshes copy nothing), so the helpers wake,
/// find the counter run out by the submitting thread, and sleep again. On:
/// this thread takes numbers until [`ADAPT_WAKE_NS`] have passed; if it ran
/// out first, no thread was woken; if not, the time per number so far says
/// how many helpers the rest needs (one per [`ADAPT_WAKE_NS`] of work left),
/// and only those are woken. The cost is that a call with a few long numbers
/// starts its helpers after the first number or the window, whichever is later.
pub(super) fn wide_adapt() -> bool {
    crate::toggled_off!("VICTORY_WIDE_ADAPT")
}

/// What a wake of one helper is worth: below this much work left, running it
/// here is cheaper than the park and unpark (~10-50 us of the helper's and
/// the waker's time together; a guess, not measured).
pub(super) const ADAPT_WAKE_NS: u128 = 30_000;

/// With [`wide_adapt`], since the last frame line: [0] calls that finished on
/// the calling thread without waking anyone, [1] calls that woke helpers, [2]
/// helper jobs those calls queued, [3] helper jobs the same calls would have
/// queued with the switch off.
pub(super) static ADAPT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The inline window of [`wide_adapt`]: claims numbers from `next` below `n`
/// and calls `run` with each (it says whether to go on) until
/// [`ADAPT_WAKE_NS`] have passed. `None` if the numbers ran out or `run`
/// stopped; else how many jobs (this thread's among them, at least two) the
/// rest wants. Counts into [`ADAPT`]. Runs on the calling thread only.
pub(super) fn adapt_window(n: usize, next: &std::sync::atomic::AtomicUsize, run: impl Fn(usize) -> bool) -> Option<usize> {
    let would = ((wide_threads() + 1).min(n) as u64).saturating_sub(1);
    let began = std::time::Instant::now();
    let mut done = 0u128;
    loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        if i >= n {
            ADAPT[0].fetch_add(1, Ordering::Relaxed);
            ADAPT[3].fetch_add(would, Ordering::Relaxed);
            return None;
        }
        let go = run(i);
        done += 1;
        if !go {
            return None;
        }
        let took = began.elapsed().as_nanos();
        if took >= ADAPT_WAKE_NS {
            let left = n.saturating_sub(next.load(Ordering::Relaxed));
            if left == 0 {
                ADAPT[0].fetch_add(1, Ordering::Relaxed);
                ADAPT[3].fetch_add(would, Ordering::Relaxed);
                return None;
            }
            let rest = took * left as u128 / done;
            let cap = (wide_threads() + 1).min(left + 1).max(2);
            let jobs = (rest.div_ceil(ADAPT_WAKE_NS) as usize + 1).clamp(2, cap);
            ADAPT[1].fetch_add(1, Ordering::Relaxed);
            ADAPT[2].fetch_add(jobs as u64 - 1, Ordering::Relaxed);
            ADAPT[3].fetch_add(would, Ordering::Relaxed);
            return Some(jobs);
        }
    }
}

/// Calls `work` with every number under `n`, on the kept threads and on
/// this one, the next number to whichever is free: for thousands of small
/// pieces of work, where a job each ([`wide`]) is mostly the jobs' queue.
#[track_caller]
pub(crate) fn wide_each(n: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    wide_each_solo(n, n, work);
}

/// Whether [`wide_each_solo`] takes the numbers past its solo prefix a few at
/// a time (`VICTORY_WIDE_CHUNK=1`, off by default; read per call, so
/// `VICTORY_AB=<s>,VICTORY_WIDE_CHUNK` flips it live).
///
/// A front is some 600 spans, 92 % of which copy nothing and cost about a
/// microsecond; nine threads each `fetch_add` on one counter for each, and
/// the line it is on goes from core to core every time (a contended atomic
/// costs 100 ns and more, a tenth of such a span or worse). Taking up to
/// [`CHUNK_MOST`] at a time cuts those hand-overs by that factor. Which
/// numbers run is not changed, only who takes them and how many at once.
pub(super) fn wide_chunk() -> bool {
    crate::toggled_off!("VICTORY_WIDE_CHUNK")
}

/// The most numbers taken at once by [`wide_each_solo`]. Small, because one
/// of a chunk's numbers may be a copy that takes a millisecond, and the
/// others of its chunk wait behind it.
pub(super) const CHUNK_MOST: usize = 4;

/// [`wide_each`], the first `solo` numbers one at a time (the caller put its
/// heavy ones there) and, with [`wide_chunk`], the rest in chunks of up to
/// [`CHUNK_MOST`], fewer as they run out so that the last are spread.
#[track_caller]
pub(crate) fn wide_each_solo(n: usize, solo: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    let chunked = wide_chunk() && n > solo.saturating_add(64);
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let work = Arc::new(work);
    let mut threads = (wide_threads() + 1).min(n);
    if threads >= 2 && wide_adapt() {
        match adapt_window(n, &next, |i| {
            work(i);
            true
        }) {
            None => return,
            Some(jobs) => threads = jobs,
        }
    }
    let jobs = (0..threads)
        .map(|_| {
            let (next, work) = (next.clone(), work.clone());
            let helpers = threads;
            Box::new(move || {
                loop {
                    // The counter only grows: a look at it that finds it at
                    // `solo` or more is true of the claim after it too, so
                    // the claim never reaches into the solo prefix.
                    let take = if chunked {
                        let at = next.load(Ordering::Relaxed);
                        if at >= solo { (n.saturating_sub(at) / (helpers * 8)).clamp(1, CHUNK_MOST) } else { 1 }
                    } else {
                        1
                    };
                    let i = next.fetch_add(take, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    for k in i..(i + take).min(n) {
                        work(k);
                    }
                }
            }) as Job
        })
        .collect();
    wide(jobs);
}

/// [`wide_each`] for a borrowed `work` (`VICTORY_GROUP_PASS`, in place of the
/// landing pool's `each_under` for the stale pass). Returns when every number
/// has been called, as [`wide_map`] does.
#[track_caller]
pub(crate) fn wide_each_borrowed(n: usize, work: &(dyn Fn(usize) + Sync)) {
    // SAFETY: `wide` blocks until every queued job has finished (also on
    // unwind of a job, by `Done::drop`), so the borrow outlives every call.
    let work: &'static (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute(work) };
    wide_each(n, work);
}

/// Calls `work(i)` for every `i in 0..n` on the kept worker threads and this
/// thread, returning the results in index order without per-slot mutexes or
/// caller-side `unsafe`.
#[track_caller]
pub(crate) fn wide_map<T: Send + 'static>(n: usize, work: impl Fn(usize) -> T + Send + Sync) -> Vec<T> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![work(0)];
    }
    struct Slots<T>(*mut Option<T>);
    // SAFETY: each index `i in 0..n` is claimed at most once by `next.fetch_add`,
    // so every worker writes a disjoint slot; `out` lives until `wide` joins all workers.
    unsafe impl<T: Send> Send for Slots<T> {}
    // SAFETY: as above.
    unsafe impl<T: Send> Sync for Slots<T> {}

    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<Option<T>> = (0..n).map(|_| None).collect();
    let slots = Arc::new(Slots(out.as_mut_ptr()));
    let panic: Arc<Mutex<Option<Box<dyn std::any::Any + Send>>>> = Arc::new(Mutex::new(None));
    let mut threads = (wide_threads() + 1).min(n);

    // SAFETY: `wide` blocks on its condvar until every queued job finishes
    // (guaranteed even on unwind by `Done::drop`), so `next` and `work` outlive
    // every worker execution.
    let next_ref: &'static std::sync::atomic::AtomicUsize = unsafe { &*std::ptr::from_ref(&next) };
    let work_ref: &(dyn Fn(usize) -> T + Send + Sync) = &work;
    // SAFETY: as above; erasing only the local borrow lifetime across `wide`.
    let work_static: &'static (dyn Fn(usize) -> T + Send + Sync) = unsafe { std::mem::transmute(work_ref) };

    // With [`wide_adapt`] this thread takes the first indices before any
    // helper is woken (same claim, slot and panic handling as the jobs).
    if threads >= 2 && wide_adapt() {
        let window = adapt_window(n, next_ref, |i| match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work_static(i))) {
            Ok(val) => {
                // SAFETY: `i < n` and claimed once by `next`; no helper exists yet, and
                // the slot is initialized to `None`.
                unsafe { *slots.0.add(i) = Some(val) };
                true
            }
            Err(err) => {
                let mut slot = panic.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(err);
                }
                false
            }
        });
        match window {
            Some(jobs) => threads = jobs,
            None => {
                if let Some(err) = panic.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    std::panic::resume_unwind(err);
                }
                return out.into_iter().map(|v| v.expect("every wide_map index visited")).collect();
            }
        }
    }

    let jobs = (0..threads)
        .map(|_| {
            let (slots, panic) = (slots.clone(), panic.clone());
            Box::new(move || {
                loop {
                    let i = next_ref.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work_static(i))) {
                        Ok(val) => {
                            // SAFETY: `i < n` and unique to this worker; slot is initialized to `None`.
                            unsafe { *slots.0.add(i) = Some(val) };
                        }
                        Err(err) => {
                            let mut slot = panic.lock().unwrap_or_else(|e| e.into_inner());
                            if slot.is_none() {
                                *slot = Some(err);
                            }
                            break;
                        }
                    }
                }
            }) as Job
        })
        .collect();
    wide(jobs);
    if let Some(err) = panic.lock().unwrap_or_else(|e| e.into_inner()).take() {
        std::panic::resume_unwind(err);
    }
    out.into_iter().map(|v| v.expect("every wide_map index visited")).collect()
}

#[cfg(test)]
mod wide_tests {
    use super::{Job, PIECE, WIDE_JOB, copy_jobs, find_pieces, wide};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Every job runs once, however many there are, and `wide` returns
    /// only when all have.
    #[test]
    fn all_jobs_run_before_wide_returns() {
        for n in [0usize, 1, 2, 7, 300] {
            let ran = Arc::new(AtomicUsize::new(0));
            let jobs: Vec<Job> = (0..n)
                .map(|i| {
                    let ran = ran.clone();
                    Box::new(move || {
                        ran.fetch_add(i + 1, Ordering::Relaxed);
                    }) as Job
                })
                .collect();
            wide(jobs);
            assert_eq!(ran.load(Ordering::Relaxed), n * (n + 1) / 2, "{n} jobs");
        }
    }

    /// Copies cut into jobs copy every byte once: long ones, short ones
    /// and empty ones.
    #[test]
    fn copies_cut_into_jobs_copy_the_same_bytes() {
        let len = 3 * WIDE_JOB + 12345;
        let src: Vec<u8> = (0..len).map(|i| (i * 31 + i / 977) as u8).collect();
        let mut dst = vec![0u8; len];
        let (s, d) = (src.as_ptr() as usize, dst.as_mut_ptr() as usize);
        // Ranges of the buffer, each to the same offsets of the other.
        let cuts = [0, 1, 1, 4096, 70_000, WIDE_JOB + 3, 2 * WIDE_JOB + 3, 2 * WIDE_JOB + 9, len];
        let copies: Vec<(usize, usize, usize)> = cuts.windows(2).map(|w| (s + w[0], d + w[0], w[1] - w[0])).collect();
        let jobs = copy_jobs(copies);
        assert!(jobs.len() >= 3);
        wide(jobs);
        assert!(src == dst);
    }

    /// The pieces found on several threads are the ones a walk piece by
    /// piece finds, for copies that start anywhere in a 64 KiB piece of
    /// title memory and ranges that start and end anywhere.
    #[test]
    fn pieces_found_wide_are_those_found_one_by_one() {
        let len = 5 * WIDE_JOB / 2 + 777;
        let old: Vec<u8> = (0..len).map(|i| (i * 7 + i / 513) as u8).collect();
        let mut now = old.clone();
        // Changes: single bytes at piece edges, a run across two pieces,
        // the last byte, and nothing in between.
        for at in [0usize, 1, PIECE - 1, PIECE, 3 * PIECE + 5, WIDE_JOB - 1, WIDE_JOB, WIDE_JOB + PIECE / 2, 2 * WIDE_JOB + 9, len - 1] {
            now[at] ^= 0x5a;
        }
        for byte in &mut now[9 * PIECE - 40..9 * PIECE + 40] {
            *byte ^= 0x01;
        }
        let (data, before) = (now.as_ptr() as usize, old.as_ptr() as usize);
        let mut scans = Vec::new();
        let mut wanted = Vec::new();
        for start in [0usize, 4096, PIECE - 16, 0xd_b790_df00] {
            for (from, to) in [(0, len), (0, 1), (1, 2), (PIECE - 1, PIECE + 1), (3 * PIECE, 3 * PIECE), (12345, len - 1), (WIDE_JOB - 3, 2 * WIDE_JOB + 10)] {
                scans.push((data, before, start, from, to));
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    if now[at..at + n] != old[at..at + n] {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                wanted.push(pieces);
            }
        }
        // A scan of nothing (a range whose snapshot is gone).
        scans.push((0, 0, 0, 0, 0));
        wanted.push(Vec::new());
        assert_eq!(find_pieces(scans), wanted);
    }
}

#[cfg(test)]
mod side_hold_tests {
    use super::{SOLO, SideHold, wide_run};
    use std::sync::{Arc, Mutex};

    /// A refresh holding a copy's CPU-side lock (`VICTORY_DECLARE_BOUND`) must
    /// run its jobs on its own thread: a job popped from the shared queue may
    /// be another refresh that wants the same, non-reentrant lock.
    #[test]
    fn jobs_stay_on_the_thread_that_holds_the_side() {
        let lock: Mutex<Option<Vec<u8>>> = Mutex::new(None);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let me = std::thread::current().id();
        {
            let _hold = SideHold::take(&lock);
            assert!(SOLO.get());
            let jobs: Vec<Box<dyn FnOnce() + Send>> = (0..16)
                .map(|_| {
                    let seen = seen.clone();
                    Box::new(move || seen.lock().unwrap().push(std::thread::current().id())) as Box<dyn FnOnce() + Send>
                })
                .collect();
            wide_run(jobs);
        }
        assert!(!SOLO.get(), "left as it was");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 16);
        assert!(seen.iter().all(|&t| t == me));
        // Inside the pump's own solo (the pump refreshes too): still solo after.
        SOLO.set(true);
        drop(SideHold::take(&lock));
        assert!(SOLO.get());
        SOLO.set(false);
    }
}
