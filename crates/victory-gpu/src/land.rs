//! What shaders wrote goes into title memory on a few threads
//! (`VICTORY_LAND`, on by default; `=0` merges piece by piece on the thread
//! that lands flights, as before).
//!
//! The relay's thread (`crate::host::relay`) was 58-60 ms of a 104 ms frame
//! landing (run record-1): some 1,500 pieces of 64 KiB, 98 MB, fetched from
//! copies in the card's memory, and each of them searched from both ends,
//! cleared room for, read from title memory, copied, merged and compared
//! again while it was put, one after the other; a lock and a protection
//! call to open the guard of each, and the kernel's fault on the first
//! write to each 4 KiB page of memory just made writable again.
//!
//! Here a piece is merged in one pass ([`crate::safecopy::merge`]): what
//! the card holds is compared with what it held 32 bytes at a time, title
//! memory is read only where they differ, just before the dwords that
//! change are stored. The pieces of a landing are cut into jobs for a few
//! threads kept for it ([`Pool`]).
//!
//! What stays in order: pieces in the same 64 KiB of title memory are in
//! one job, in the order they were given (two copies may hold the same
//! title memory); a landing's copies in the card's memory come before its
//! other copies; a landing is done, whole, before the title is told
//! anything and before the next one starts (`Host::relay_land`).
//!
//! With `VICTORY_LAND_BESIDE` (on by default) title memory that is a view of
//! the title's physical pages is written through a view of our own of the
//! same pages ([`crate::inplace::beside`]). The guards (`crate::watch`) are
//! read-only title views: they stay as they are, no protection changes, and
//! [`crate::watch::landed_beside`] notes the blocks written afterwards, so
//! that the next refresh takes them as before.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) mod census;
#[cfg(test)]
mod absence;
pub(crate) mod fault_sample;
pub(crate) mod merge_oracle;
mod newer_patch;
pub(crate) mod pool_commit;
#[cfg(test)]
mod section_authority;
pub(crate) mod snapshot_codec;

/// The unit pieces are cut in (of title memory), and the guards' blocks.
pub(crate) const BLOCK: usize = 64 << 10;
/// The unit title memory is there or not in.
const PAGE: usize = 4096;
/// About this many bytes to a job.
const JOB: usize = 256 << 10;

/// See the file.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_LAND").is_none_or(|v| v != "0") && crate::safecopy::on() && crate::shadow::exact_back()
    })
}

/// How many threads land, the relay's own counted (`VICTORY_LAND_THREADS`).
fn threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| {
        let asked = std::env::var("VICTORY_LAND_THREADS").ok().and_then(|v| v.trim().parse().ok());
        asked.unwrap_or_else(|| (crate::cpus::logical() / 4).clamp(1, 4)).clamp(1, 16)
    })
}

/// Whether views of the title's pages are written through one of ours.
fn beside_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_BESIDE").is_none_or(|v| v != "0"))
}

/// Whether pieces an earlier fetch holds as they are now are left out
/// ([`Had`]; `VICTORY_LAND_SKIP=1`, off by default: counted either way).
pub(crate) fn skip_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_SKIP").is_some_and(|v| v == "1"))
}

/// `VICTORY_LAND_BORROWED=1` (off): borrow immutable landing metadata
/// until the synchronous job pool joins; no change to fetch or merge policy.
pub(crate) fn borrowed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_BORROWED").is_some_and(|v| v == "1"))
}

/// `VICTORY_LAND_RANGE_PLAN=1`: reuse the union of the existing dirty/sent
/// exclusions for a same-copy run, instead of sorting a subset for every
/// piece. Experimental until measured; no change to which bytes are merged.
pub(crate) fn range_plan() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_RANGE_PLAN").is_some_and(|v| v == "1"))
}

/// `VICTORY_LAND_RANGE_STATS=1`: count the same-copy runs and exclusion
/// cardinality on either arm. The normal path does not collect them.
pub(crate) fn range_stats() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_RANGE_STATS").is_some_and(|v| v == "1"))
}

static RANGE_STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn range_run(planned: bool, pieces: usize, exclusions: usize, joined: usize) {
    for (counter, n) in RANGE_STATS.iter().zip([1, usize::from(planned), pieces, exclusions, joined, pieces.saturating_mul(exclusions)]) {
        counter.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// The same half-open subtraction as `shadow::outside`, but `skip` is
/// already sorted and joined. Results are offsets relative to `from`, as
/// `piece` needs them; retain the caller's allocation between pieces.
///
/// The union is local to a run and built from the same dirty/sent snapshot
/// under the existing merge lock. This is not a new ownership decision.
pub(crate) fn unskipped_parts(from: usize, to: usize, skip: &[(usize, usize)], out: &mut Vec<(usize, usize)>) {
    out.clear();
    if from >= to {
        return;
    }
    let first = skip.partition_point(|r| r.1 <= from);
    let mut at = from;
    for &(a, b) in &skip[first..] {
        if a >= to {
            break;
        }
        if a > at {
            out.push((at - from, a - from));
        }
        at = at.max(b);
        if at >= to {
            return;
        }
    }
    out.push((at - from, to - from));
}

/// Since the last frame-rate line; microseconds first.
pub(crate) mod stat {
    /// Which pieces to fetch; their list recorded and sent.
    pub(crate) const GATHER: usize = 0;
    /// Looking for what shaders wrote to copies in the PC's memory, the part
    /// done while the fetch was on its way.
    pub(crate) const SCAN_BESIDE: usize = 1;
    /// The same, with nothing else to wait for.
    pub(crate) const SCAN: usize = 2;
    /// Merging what was fetched: until the last job is done, and the jobs'
    /// time on all threads.
    pub(crate) const CARD: usize = 3;
    pub(crate) const CARD_ALL: usize = 4;
    /// Merging what the scan found.
    pub(crate) const BACK: usize = 5;
    pub(crate) const BACK_ALL: usize = 6;
    /// In the jobs: waiting for the lock against the title's bytes going in.
    pub(crate) const LOCK: usize = 7;
    /// In the jobs: guards opened before a write, or noted after one.
    pub(crate) const NOTES: usize = 8;
    /// The flights' ranges done with; reading back, resets; what the title
    /// is told; the rest (the line's account).
    pub(crate) const DONE: usize = 9;
    pub(crate) const READ_BACKS: usize = 10;
    pub(crate) const TOLD: usize = 11;
    pub(crate) const REST: usize = 12;
    /// Counts: pieces merged, those with a new byte, their 4 KiB pages,
    /// those with a new byte, blocks of 32 bytes with a new byte, dwords put.
    pub(crate) const PIECES: usize = 13;
    pub(crate) const NEW_PIECES: usize = 14;
    pub(crate) const PAGES: usize = 15;
    pub(crate) const NEW_PAGES: usize = 16;
    pub(crate) const NEW_BLOCKS: usize = 17;
    pub(crate) const DWORDS: usize = 18;
    /// Pieces put through a view of ours, through the title's; pages where
    /// title memory was not there.
    pub(crate) const BESIDE: usize = 19;
    pub(crate) const DIRECT: usize = 20;
    pub(crate) const MISSING: usize = 21;
    /// Bytes asked for twice in a landing (fetched once); pieces and bytes
    /// an earlier fetch held already.
    pub(crate) const TWICE: usize = 22;
    pub(crate) const HAD: usize = 23;
    pub(crate) const HAD_BYTES: usize = 24;
    /// Jobs.
    pub(crate) const JOBS: usize = 25;
    /// Equal immutable fetch slices for which the own-view title read was unnecessary.
    pub(crate) const EQUAL_BESIDE: usize = 26;
    pub(crate) const EQUAL_BESIDE_BYTES: usize = 27;
    /// Immutable card/held prefix comparisons not repeated on real retries.
    pub(crate) const RETRY_PREFIX_BYTES: usize = 28;
    /// Bytes of immutable readback borrowed instead of copied to patch scratch.
    pub(crate) const BORROWED_PATCH_BYTES: usize = 29;
    /// Equal edges of changed immutable direct pages not passed to merge.
    pub(crate) const EDGE_PAGES: usize = 30;
    pub(crate) const EDGE_BYTES: usize = 31;
    /// Actual omitted nonempty temporary metadata vectors and entries.
    pub(crate) const BORROWED_TITLES: usize = 32;
    pub(crate) const BORROWED_CUTS: usize = 33;
    pub(crate) const BORROWED_RUNS: usize = 34;
    pub(crate) const BORROWED_CARD_PIECES: usize = 35;
    pub(crate) const BORROWED_BACK_PIECES: usize = 36;
    pub(crate) const BORROWED_SORT_GROUPS: usize = 37;
    pub(crate) const BORROWED_SORT_INDICES: usize = 38;
    pub(crate) const BORROWED_CARD_JOBS: usize = 39;
    pub(crate) const COUNT: usize = 40;
}

static STATS: [AtomicU64; stat::COUNT] = [const { AtomicU64::new(0) }; stat::COUNT];

pub(crate) fn count(which: usize, n: u64) {
    STATS[which].fetch_add(n, Ordering::Relaxed);
}

/// Adds the microseconds since `from` to `which`; now.
pub(crate) fn spent(which: usize, from: std::time::Instant) -> std::time::Instant {
    let now = std::time::Instant::now();
    count(which, (now - from).as_micros() as u64);
    now
}

/// For the frame-rate line: where landing went, per frame.
pub(crate) fn log(frames: f64) {
    fault_sample::log();
    merge_oracle::log();
    crate::lazy::index_line(frames);
    if range_stats() {
        let [runs, planned, pieces, exclusions, joined, scan_bound] = RANGE_STATS.each_ref().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames);
        if runs > 0.0 {
            tracing::info!(runs, planned, pieces, exclusions, joined, scan_bound, "landing range plan per frame (old scan bound, not measured time)");
        }
    }
    let t: Vec<f64> = TAKEN.iter().map(|t| t.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if t[0] > 0.0 {
        tracing::info!(
            "blocks landed in beside the guards per frame: {:.0}, {:.0} of them held by the copy they were landed through, which takes \
             them no more (VICTORY_LAND_TAKEN={})",
            t[0],
            t[1],
            u8::from(taken()),
        );
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if s[stat::BORROWED_TITLES] + s[stat::BORROWED_CUTS] + s[stat::BORROWED_SORT_GROUPS] != 0.0 {
        let bytes = s[stat::BORROWED_CARD_PIECES] * std::mem::size_of::<(usize, usize)>() as f64
            + s[stat::BORROWED_BACK_PIECES] * std::mem::size_of::<(usize, usize)>() as f64
            + s[stat::BORROWED_CARD_PIECES] * std::mem::size_of::<(usize, usize, usize)>() as f64
            + s[stat::BORROWED_SORT_INDICES] * std::mem::size_of::<usize>() as f64;
        tracing::info!(title_vecs = s[stat::BORROWED_TITLES], cut_vecs = s[stat::BORROWED_CUTS],
            addressed_vecs = s[stat::BORROWED_RUNS], sort_vecs = s[stat::BORROWED_SORT_GROUPS],
            card_pieces = s[stat::BORROWED_CARD_PIECES], back_pieces = s[stat::BORROWED_BACK_PIECES],
            sort_indices = s[stat::BORROWED_SORT_INDICES], written_adds_omitted = s[stat::BORROWED_RUNS] - s[stat::BORROWED_CARD_JOBS],
            metadata_payload_bytes = bytes, "landing borrowed metadata omitted per frame (vector payload, not heap capacity or GPU bytes)");
    }
    if s[stat::PIECES] == 0.0 && s[stat::REST] == 0.0 {
        return;
    }
    let ms = |i: usize| s[i] / 1000.0;
    let mb = |v: f64| v / (1 << 20) as f64;
    if s[stat::EQUAL_BESIDE] != 0.0 {
        tracing::info!(slices = s[stat::EQUAL_BESIDE], bytes = s[stat::EQUAL_BESIDE_BYTES], "landing equal fetched own-view slices omitted per frame");
    }
    if s[stat::RETRY_PREFIX_BYTES] != 0.0 {
        tracing::info!(bytes = s[stat::RETRY_PREFIX_BYTES], "landing immutable retry prefix comparison bytes omitted per frame");
    }
    if s[stat::EDGE_PAGES] != 0.0 {
        tracing::info!(pages = s[stat::EDGE_PAGES], bytes = s[stat::EDGE_BYTES],
            "landing immutable direct equal edges omitted per frame");
    }
    if s[stat::BORROWED_PATCH_BYTES] != 0.0 {
        tracing::info!(bytes = s[stat::BORROWED_PATCH_BYTES], "landing immutable conflict scratch copy bytes omitted per frame");
    }
    tracing::info!(
        "landing per frame (VICTORY_LAND={}, {} threads): which pieces to fetch {:.2} ms, then the fetches (the relay's line); \
         looking through copies in the PC's memory {:.2} ms beside them and {:.2} ms more; merging what was fetched {:.2} ms \
         ({:.2} ms on all threads, {:.0} jobs), merging the others {:.2} ms ({:.2} on all threads); of the threads' time \
         {:.2} ms waiting for the title's bytes going in, {:.2} ms opening or noting guards; then ranges done with {:.2} ms, \
         read-backs and lists {:.2}, the title told {:.2}, the rest {:.2}",
        u8::from(on()),
        threads(),
        ms(stat::GATHER),
        ms(stat::SCAN_BESIDE),
        ms(stat::SCAN),
        ms(stat::CARD),
        ms(stat::CARD_ALL),
        s[stat::JOBS],
        ms(stat::BACK),
        ms(stat::BACK_ALL),
        ms(stat::LOCK),
        ms(stat::NOTES),
        ms(stat::DONE),
        ms(stat::READ_BACKS),
        ms(stat::TOLD),
        ms(stat::REST),
    );
    tracing::info!(
        "landed per frame: {:.0} pieces, {:.0} with a new byte; of their {:.0} pages of 4 KiB {:.0} with a new byte ({:.1} MB), \
         {:.1} MB in blocks of 32 bytes with one, {:.2} MB put as dwords; {:.0} pieces through a view of ours \
         (VICTORY_LAND_BESIDE={}), {:.0} through the title's; {:.0} pages not there; asked for twice in a landing {:.1} MB; \
         held already by an earlier fetch {:.0} pieces {:.1} MB (VICTORY_LAND_SKIP={})",
        s[stat::PIECES],
        s[stat::NEW_PIECES],
        s[stat::PAGES],
        s[stat::NEW_PAGES],
        mb(s[stat::NEW_PAGES] * PAGE as f64),
        mb(s[stat::NEW_BLOCKS] * 32.0),
        mb(s[stat::DWORDS] * 4.0),
        s[stat::BESIDE],
        u8::from(beside_on()),
        s[stat::DIRECT],
        s[stat::MISSING],
        mb(s[stat::TWICE]),
        s[stat::HAD],
        mb(s[stat::HAD_BYTES]),
        u8::from(skip_on()),
    );
}

/// Threads kept for landing, and the work they are at.
struct Pool {
    state: Mutex<State>,
    more: Condvar,
    idle: Condvar,
    /// Lock-free job cursor and batch length for the active batch.
    next: std::sync::atomic::AtomicUsize,
    count: std::sync::atomic::AtomicUsize,
    /// One batch at a time.
    turn: Mutex<()>,
    threads: usize,
    /// The flight record's names: of a helper's job, and of the caller's whole batch.
    span_name: &'static str,
    spread_name: &'static str,
}

struct State {
    /// What to do with each number below `count`.
    work: Option<Work>,
    /// Monotonic batch identifier so helpers never re-enter a finished batch.
    batch: u64,
    /// Helpers inside a batch.
    running: usize,
    panicked: bool,
    /// The batch wakes helpers one after another (`VICTORY_REST_LEAN`): a
    /// helper that takes a number wakes the next while numbers are left.
    chain: bool,
}

#[derive(Clone, Copy)]
struct Work(*const (dyn Fn(usize) + Sync));

// SAFETY: the closure may be called from any thread (`Sync`), and
// `Pool::each` keeps it alive until no helper is inside a call.
unsafe impl Send for Work {}

impl Pool {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn new(name: &'static str, threads: usize) -> &'static Pool {
        // A name of its own for each pool: under one name the submitting thread's and the heaps' batches were counted as
        // landing in every split of a flight record.
        let (span_name, spread_name) = match name {
            "victory-land" => ("a landing's job", "landing: spread over threads"),
            "victory-under" => ("under-writes pool job", "under-writes pool: spread over threads"),
            "victory-take" => ("card-take pool job", "card-take pool: spread over threads"),
            "victory-records" => ("records pool job", "records pool: spread over threads"),
            "victory-views" => ("views pool job", "views pool: spread over threads"),
            other => (other, other),
        };
        let pool: &'static Pool = Box::leak(Box::new(Pool {
            state: Mutex::new(State { work: None, batch: 0, running: 0, panicked: false, chain: false }),
            more: Condvar::new(),
            idle: Condvar::new(),
            next: std::sync::atomic::AtomicUsize::new(0),
            count: std::sync::atomic::AtomicUsize::new(0),
            turn: Mutex::new(()),
            threads,
            span_name,
            spread_name,
        }));
        for i in 1..threads {
            // (A helper that is not there is only missed.)
            let _ = std::thread::Builder::new().name(format!("{name}-{i}")).spawn(move || {
                if name == "victory-land" {
                    crate::cores::keep_helper_on_fast_cores(name);
                } else {
                    crate::cores::keep_many_on_fast_cores(name);
                }
                pool.help()
            });
        }
        pool
    }

    fn help(&self) {
        // (The thread that calls `each` waits for this one's share.)
        let mut priority = crate::cores::Priority::new();
        let mut seen_batch = 0u64;
        let mut state = self.state();
        loop {
            let Some(work) = state.work.filter(|_| state.batch != seen_batch) else {
                state = self.more.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            seen_batch = state.batch;
            let count = self.count.load(Ordering::Relaxed);
            let first = self.next.fetch_add(1, Ordering::Relaxed);
            if first >= count {
                continue;
            }
            state.running += 1;
            // A helper that finds numbers left wakes the next one, so a
            // batch the first helper and the caller finish between them
            // wakes no more than one thread.
            if state.chain && first + 1 < count {
                self.more.notify_one();
            }
            drop(state);
            priority.keep();
            let mut panicked = false;
            let mut i = first;
            loop {
                let working = crate::timeline::span(self.span_name);
                // SAFETY: counted in `running`, so `each_with` has not returned.
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { (*work.0)(i) }));
                working.end();
                if ran.is_err() {
                    panicked = true;
                    break;
                }
                i = self.next.fetch_add(1, Ordering::Relaxed);
                if i >= count {
                    break;
                }
            }
            priority.keep();
            state = self.state();
            state.running -= 1;
            state.panicked |= panicked;
            if state.running == 0 {
                self.idle.notify_all();
            }
        }
    }

    /// [`Pool::each`], or with `serial` (`VICTORY_VIEW_SERIAL` for the
    /// pools of descriptors, `VICTORY_LAND_SERIAL` for the landing pool; off
    /// by default, live with `VICTORY_AB`): the calling thread does the
    /// first numbers by itself and forks only if it is still at it after
    /// [`SERIAL_NS`], and then only for the numbers left. A batch of little
    /// work wakes no thread and does not wait for the pool's turn: in
    /// p8-1129-1902 the pools of records and views woke 51 and 15 times a
    /// frame for slices of 39 and 162 us of CPU, 4.4 ms a frame together,
    /// most of the small slices being the wake itself. Each number is
    /// called once either way, and `f` does not depend on the order.
    fn each_soon(&self, chain: bool, serial: bool, count: usize, f: &(dyn Fn(usize) + Sync)) {
        // `VICTORY_REST_LEAN` (off, live): the pools of descriptors work the
        // first numbers alone as with `VICTORY_VIEW_SERIAL` and then wake
        // their helpers one by one, as each finds work left (p10-1129-2144:
        // the wakes were 85 % of the CPU of the threads of these pools).
        // Only for the pools of descriptors (`chain`). The wake of the next
        // helper comes later than a wake of all at once: `VICTORY_AB` says
        // whether the lists and the submissions notice.
        let lean = chain && crate::toggled_off!("VICTORY_REST_LEAN");
        let serial = serial || lean;
        if !serial || count < 3 || self.threads < 2 {
            return self.each_with(lean, count, f);
        }
        let began = std::time::Instant::now();
        let mut done = 0;
        while done < count {
            f(done);
            done += 1;
            if count - done >= 2 && began.elapsed().as_nanos() as u64 >= SERIAL_NS {
                break;
            }
        }
        let rest = count - done;
        if rest > 0 {
            self.each_with(lean, rest, &|j| f(done + j));
        }
    }

    /// Calls `f` with every number below `count`, on the pool's threads and
    /// this one, and returns when every call has.
    fn each(&self, count: usize, f: &(dyn Fn(usize) + Sync)) {
        self.each_with(false, count, f);
    }

    /// [`Pool::each`], with `chain`: one helper is woken, and each helper
    /// that takes a number wakes the next while numbers are left.
    fn each_with(&self, chain: bool, count: usize, f: &(dyn Fn(usize) + Sync)) {
        if count < 2 || self.threads < 2 {
            (0..count).for_each(f);
            return;
        }
        let _spread = crate::timeline::span(self.spread_name);
        let _turn = match self.turn.try_lock() {
            Ok(turn) => turn,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let _wait = crate::timeline::span("waiting for a pool's turn");
                self.turn.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        // SAFETY: the lifetime is left out only until this call returns, and
        // it does not before no helper is inside `f` and none can enter.
        let work = Work(unsafe { std::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const (dyn Fn(usize) + Sync + 'static)>(f) });
        let mut state = self.state();
        self.count.store(count, Ordering::Relaxed);
        self.next.store(0, Ordering::Release);
        let batch = state.batch.wrapping_add(1);
        (state.work, state.batch, state.panicked, state.chain) = (Some(work), batch, false, chain);
        drop(state);
        if chain {
            self.more.notify_one();
        } else if count > self.threads {
            self.more.notify_all();
        } else {
            (1..count).for_each(|_| self.more.notify_one());
        }
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            loop {
                let i = self.next.fetch_add(1, Ordering::Relaxed);
                if i >= count {
                    break;
                }
                f(i);
            }
        }));
        // (After a panic here: nothing more is begun.)
        self.next.store(count, Ordering::Relaxed);
        let mut state = self.state();
        state.work = None;
        if state.running > 0 {
            // (The helpers have no ring in the flight recorder: what they did
            // shows only as the caller's wait here.)
            let _join = crate::timeline::span("a pool's last jobs");
            while state.running > 0 {
                state = self.idle.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        }
        let panicked = state.panicked;
        drop(state);
        if let Err(panic) = ran {
            std::panic::resume_unwind(panic);
        }
        assert!(!panicked, "a job of landing panicked");
    }
}

/// [`Pool::each`] on the threads kept for landing.
pub(crate) fn each(count: usize, f: &(dyn Fn(usize) + Sync)) {
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new("victory-land", threads())).each_soon(false, crate::toggled_off!("VICTORY_LAND_SERIAL"), count, f);
}

/// [`Pool::each`] on threads kept for the title's bytes under flights' writes
/// (`VICTORY_UNDER_THREADS`, 6 with this one).
pub(crate) fn each_under(count: usize, f: &(dyn Fn(usize) + Sync)) {
    // The send thread (`VICTORY_CARD_BEHIND`) has threads of its own for the
    // pairs it takes: it does not stand for the submitting thread's batch.
    if crate::host::on_send_thread() {
        static TAKE: OnceLock<&'static Pool> = OnceLock::new();
        return TAKE.get_or_init(|| Pool::new("victory-take", 3)).each(count, f);
    }
    static POOL: OnceLock<&'static Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("VICTORY_UNDER_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(6usize);
        Pool::new("victory-under", threads.clamp(1, 16))
    })
    .each(count, f);
}

/// [`each_under`] for a batch of unknown cost, that most of the time is small
/// (p5-1129-1709: `stale_from_spans` forks and joins some 61 wakes a frame,
/// 3.55 ms running and 1.4 ms blocked on the submitting thread, and the
/// threads' wake-ups cost more than a small job). Two switches, each off by
/// default and live with `VICTORY_AB`:
/// - `VICTORY_UNDER_SERIAL`: the calling thread does the first numbers by
///   itself and forks only if it is still at it after [`UNDER_SERIAL_NS`]
///   (100 us), and then only for the numbers left. A batch of little work
///   wakes no thread.
/// - `VICTORY_UNDER_CHUNK`: what is forked goes in at most [`UNDER_JOBS`]
///   jobs, job k taking k, k + jobs, and so on, so the threads take their
///   next job from the pool's lock a few times and not once per number.
///
/// Each number is called once either way; `f` does not depend on the order.
pub(crate) fn each_under_soon(count: usize, f: &(dyn Fn(usize) + Sync)) {
    let serial = crate::toggled_off!("VICTORY_UNDER_SERIAL");
    let chunk = crate::toggled_off!("VICTORY_UNDER_CHUNK");
    if !serial && !chunk {
        return each_under(count, f);
    }
    let mut done = 0;
    if serial {
        let began = std::time::Instant::now();
        while done < count {
            f(done);
            done += 1;
            if count - done >= 2 && began.elapsed().as_nanos() as u64 >= UNDER_SERIAL_NS {
                break;
            }
        }
    }
    let rest = count - done;
    if rest == 0 {
        return;
    }
    if chunk && rest > UNDER_JOBS {
        each_under(UNDER_JOBS, &|k| (k..rest).step_by(UNDER_JOBS).for_each(|j| f(done + j)));
    } else {
        each_under(rest, &|j| f(done + j));
    }
}

/// How long [`Pool::each_soon`] works alone before it forks.
const SERIAL_NS: u64 = 100_000;

/// How long [`each_under_soon`] works alone before it forks.
const UNDER_SERIAL_NS: u64 = 100_000;

/// The most jobs [`each_under_soon`] forks with `VICTORY_UNDER_CHUNK`.
const UNDER_JOBS: usize = 12;

/// Calls `f` with every number below `count`, on this thread and on threads
/// kept for making descriptors (`VICTORY_VIEW_THREADS`, 4 with this one, 6 for records; 1:
/// on this one alone). Those for `records`, the heaps' records copied as
/// bytes, are others than those for the views picked by index: submissions
/// wait for the first, lists for the second, and each kept the other waiting.
pub(crate) fn each_view(records: bool, count: usize, f: &(dyn Fn(usize) + Sync)) {
    static POOLS: [OnceLock<&'static Pool>; 2] = [const { OnceLock::new() }; 2];
    POOLS[usize::from(records)]
        .get_or_init(|| {
            let threads = std::env::var("VICTORY_VIEW_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(if records { 6usize } else { 4 });
            Pool::new(if records { "victory-records" } else { "victory-views" }, threads.clamp(1, 16))
        })
        .each_soon(true, (records && records_alone_first()) || crate::toggled_off!("VICTORY_VIEW_SERIAL"), count, f);
}

/// Whether a batch of the heaps' records is begun on the calling thread alone, the others woken only if it is still at
/// it after [`SERIAL_NS`] (`VICTORY_RECORDS_ALONE=0`: every batch of three jobs or more wakes them, as before). A round
/// for a submission finds some 20 changed pages, less work than the wakes: the bench of the round
/// (`descriptor::sync_bench`, 20 pages, the player's switches) took 0.11 to 0.13 thread ms alone against 0.22 to 0.24
/// forked, for 0.01 ms more of the round's wall time, of some 15 rounds a frame. A trade: it is wall time of the
/// heap-sync thread, which the submissions of the logs of 19/12 did not wait for. Not measured in the game. The pool of
/// the views picked by index keeps its fork: the lists' close waits for that pass.
fn records_alone_first() -> bool {
    crate::toggled!("VICTORY_RECORDS_ALONE")
}

/// A piece to land: the copy's number, the title address, its bytes.
pub(crate) type Piece = (u64, usize, usize);

/// `pieces` in the order they are landed: by the 64 KiB block of title
/// memory they lie in, those in one block in the order given (each is
/// within one block). Where one copy alone has pieces in a block, those
/// that overlap or touch are one piece: a landing's flights declare parts
/// of the same memory, and what overlapped came down and was merged twice.
/// Each with the number of the piece given that it begins with.
pub(crate) fn ordered(pieces: &[Piece]) -> Vec<(usize, usize, usize)> {
    // VICTORY_LAND_COMPACT_ORDER=1 (or VICTORY_LAND_BORROWED=1): sort same-copy
    // pieces in the existing index buffer and aggregate overlap accounting.
    ordered_with(pieces, borrowed() || crate::toggled_off!("VICTORY_LAND_COMPACT_ORDER"))
}

fn ordered_with(pieces: &[Piece], borrowed: bool) -> Vec<(usize, usize, usize)> {
    let mut order: Vec<usize> = (0..pieces.len()).collect();
    order.sort_by_key(|&i| pieces[i].1 / BLOCK);
    let mut out: Vec<(usize, usize, usize)> = Vec::with_capacity(order.len());
    let (mut groups, mut indices, mut twice) = (0, 0, 0u64);
    for group in order.chunk_by_mut(|&a, &b| pieces[a].1 / BLOCK == pieces[b].1 / BLOCK) {
        let alone = group.len() > 1 && group.iter().all(|&i| pieces[i].0 == pieces[group[0]].0);
        if !alone {
            out.extend(group.iter().map(|&i| (i, pieces[i].1, pieces[i].2)));
            continue;
        }
        // All entries of this block belong to the same copy. Stable-sort
        // the indices in their existing allocation; the other blocks and
        // the order of tied indices are unchanged.
        let mut copied;
        let sorted = if borrowed {
            groups += 1;
            indices += group.len();
            group
        } else {
            copied = group.to_vec();
            copied.as_mut_slice()
        };
        sorted.sort_by_key(|&i| pieces[i].1);
        let begun = out.len();
        for &i in sorted.iter() {
            let (_, at, len) = pieces[i];
            match out[begun..].last_mut() {
                Some(last) if at <= last.1 + last.2 => {
                    let end = (last.1 + last.2).max(at + len);
                    let overlap = (last.2 + len - (end - last.1)) as u64;
                    if borrowed {
                        twice += overlap;
                    } else {
                        count(stat::TWICE, overlap);
                    }
                    last.2 = end - last.1;
                }
                _ => out.push((i, at, len)),
            }
        }
    }
    if groups != 0 {
        count(stat::BORROWED_SORT_GROUPS, groups);
        count(stat::BORROWED_SORT_INDICES, indices as u64);
    }
    if twice != 0 {
        count(stat::TWICE, twice);
    }
    out
}

/// Pieces (title address, bytes; in [`ordered`]'s order) as jobs: runs of
/// about [`JOB`] bytes that end where a block ends.
pub(crate) fn jobs(pieces: &[(usize, usize)]) -> Vec<std::ops::Range<usize>> {
    jobs_from(pieces.iter().copied())
}

/// The same partition over borrowed metadata, without collecting the keys.
pub(crate) fn jobs_from(pieces: impl ExactSizeIterator<Item = (usize, usize)>) -> Vec<std::ops::Range<usize>> {
    let count = pieces.len();
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    let (mut from, mut bytes) = (0, 0);
    let mut last_block = None;
    for (i, (at, len)) in pieces.enumerate() {
        let block = at / BLOCK;
        if bytes >= JOB && last_block != Some(block) {
            out.push(from..i);
            (from, bytes) = (i, 0);
        }
        last_block = Some(block);
        bytes += len;
    }
    if from < count {
        out.push(from..count);
    }
    out
}

/// What earlier fetches brought, for as long as a flight they ran behind
/// has not landed: per fetch, the value the host's fence had been given
/// behind the last flight sent before it, and by copy (its number) and
/// piece the offsets it brought.
///
/// A fetch on the drawing queue runs behind everything sent before it, so
/// it brings what those flights' shaders wrote too, and the merge of it put
/// that into title memory. Their own landings flag the same pieces and
/// fetched them again, to find every byte merged. A piece that a fetch held
/// whole, behind the flight that flags it, has nothing more of that flight.
/// (Bytes left out of that merge, the title's that went up behind the
/// fetch, went up behind that flight too, and stand over what it wrote.)
#[derive(Default)]
pub(crate) struct Had(Vec<(u64, std::collections::HashMap<(u64, usize), (usize, usize)>)>);

impl Had {
    /// Flights from the one behind which `fence` is signalled on are landed
    /// next: what is of no use to them is dropped.
    pub(crate) fn landing(&mut self, fence: u64) {
        self.0.retain(|had| had.0 >= fence);
    }

    /// A fetch that ran behind every flight up to `fence` brought (copy,
    /// title address, bytes) `pieces`. They are merged before the next ask.
    pub(crate) fn fetched(&mut self, fence: u64, pieces: impl Iterator<Item = Piece>) {
        let mut all = std::collections::HashMap::new();
        for (copy, at, len) in pieces {
            // (Two parts of a block that do not touch: the longer one.)
            let had = all.entry((copy, at / BLOCK)).or_insert((at, at + len));
            if len > had.1 - had.0 {
                *had = (at, at + len);
            }
        }
        self.0.push((fence, all));
    }

    /// Whether a fetch behind the flight of `fence` brought all of the
    /// piece.
    pub(crate) fn holds(&self, fence: u64, (copy, at, len): Piece) -> bool {
        self.0.iter().any(|(behind, all)| {
            *behind >= fence && all.get(&(copy, at / BLOCK)).is_some_and(|had| had.0 <= at && at + len <= had.1)
        })
    }
}

/// Whether a piece is put through a view of ours while the runtime changes
/// a mapping too (`VICTORY_LAND_ANYTIME=0`: through the title's address, as
/// before).
///
/// While the world streams a change is under way nearly all the time (pages
/// are mapped in groups, eight threads side by side: 28 of 1,620 pieces a
/// frame went through a view of ours in run textures-4, 630 in run n03). Put
/// through the title's address a piece opens the guards of its blocks, 5,000
/// changes of protection a frame, which wait for the address-space lock the
/// mapping wants as well, and every refresh guards them again: the frame went
/// from 105 to 140 ms. The record names a run of a section only while it is
/// mapped there (it is taken out before a view goes and put in when one is
/// there), so the change is one of other memory, or one the title makes of
/// memory its shaders are writing at that moment, which it may not (its
/// fences are signalled after the landing).
fn anytime() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_ANYTIME").is_none_or(|v| v != "0"))
}

/// What a job wrote beside the guards, to be noted ([`Notes::flush`]).
#[derive(Default)]
pub(crate) struct Notes {
    /// Pages of 4 KiB, by number.
    pages: Vec<usize>,
    /// Per piece, from the first such page to the last: address, bytes.
    spans: Vec<(usize, usize)>,
    /// Per piece put beside the guards, all of it: its 64 KiB block and the
    /// copy it was landed through (which the job holds until the flush).
    landed: Vec<(usize, *const crate::shadow::Shadow)>,
    /// Pieces of the run in hand that go through the title's own address,
    /// looked at before the first of them is put ([`open_ahead`]).
    ahead: Vec<Ahead>,
    /// Title memory the guards of which [`open_ahead`] opened for this run.
    opened: Vec<(usize, usize)>,
    /// The counters of [`stat`] this job added, and the bytes put, added to
    /// the shared ones once, at the end of the job (`VICTORY_LAND_TALLY`).
    tally: [u64; 32],
    put: [u64; 2],
}

// SAFETY: the pointers are used by the job that has the notes, in `flush`.
unsafe impl Send for Notes {}

/// `VICTORY_LAND_TALLY=0` adds each count of a piece to the shared counters
/// as it is made, as before. On (read once), a job keeps them in its notes
/// and adds them once: every piece made a dozen read-modify-writes of the
/// same few cache lines that all the landing threads write.
fn tally_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_TALLY").is_none_or(|v| v != "0"))
}

/// `VICTORY_LAND_OPEN_AHEAD=0` opens the guards of each piece as it is put,
/// as before. On (read once), the pieces of a run of one copy that go
/// through the title's own address are looked at first, and the guards of
/// pieces whose pages touch are opened with one call ([`open_ahead`]).
fn open_ahead_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_OPEN_AHEAD").is_none_or(|v| v != "0"))
}

/// Whether [`open_ahead`] is to be asked.
pub(crate) fn open_ahead_wanted() -> bool {
    open_ahead_on() && beside_on()
}

/// What [`direct_plan`] found for a piece, kept for [`piece_at`].
struct Ahead {
    /// The piece's title address and end, and whether its edges are bounded:
    /// the plan is used only by the same call that asked for it.
    key: (usize, usize, bool),
    plan: Option<Plan>,
}

/// The pages of a piece put through the title's address that differ from
/// the CPU's side, and where the guards have to be open for them.
#[derive(Clone, Copy)]
struct Plan {
    differing: [bool; BLOCK / PAGE + 1],
    edges: [(usize, usize); BLOCK / PAGE + 1],
    /// The address range the guards are opened for.
    from: usize,
    to: usize,
}

/// Which pages of the piece differ, before any is written (a direct piece).
/// `None`: none does. Reads `now` and `held` only, which nothing else
/// writes during the landing (the merge lock, and the pieces of a copy do
/// not overlap), never title memory.
///
/// # Safety
/// `now` and `held` are readable from 0 to the last part's end.
unsafe fn direct_plan(title: usize, now: *const u8, held: *mut u8, parts: &[(usize, usize)], end: usize, bound_edges: bool) -> Option<Plan> {
    let mut differing = [false; BLOCK / PAGE + 1];
    let mut edges = [(0usize, PAGE); BLOCK / PAGE + 1];
    let base = title / PAGE;
    for_pages(title, parts, |from, n| {
        let page = (title + from) / PAGE - base;
        if bound_edges && n == PAGE {
            // SAFETY: both inputs cover the full page and are stable for this direct merge.
            if let Some(bounds) = unsafe { crate::safecopy::immutable_page_edges(now.add(from), held.add(from)) } {
                edges[page] = bounds;
                differing[page] = true;
            }
        // SAFETY: `now` and `held` are readable for `[from, from + n)` per caller contract.
        } else if unsafe { crate::safecopy::differ(now.add(from), held.add(from), n) } {
            differing[page] = true;
        }
    });
    let first = differing.iter().position(|&d| d)?;
    let last = differing.iter().rposition(|&d| d).unwrap_or(first);
    let (from, to) = (((base + first) * PAGE).max(title), ((base + last + 1) * PAGE).min(title + end));
    Some(Plan { differing, edges, from, to })
}

/// Whether the edges of a direct piece's full pages are bounded
/// (`VICTORY_LAND_IMMUTABLE_EDGES`), for a fetched piece with these parts.
fn fetched_bound_edges(parts: &[(usize, usize)]) -> bool {
    crate::toggled_off!("VICTORY_LAND_IMMUTABLE_EDGES") && parts.windows(2).all(|w| w[0].1 <= w[1].0)
}

/// Before the pieces of one run of a copy are put: each that will go
/// through the title's own address is looked at (what [`piece_at`] would do
/// first), and the guards of runs of such pieces whose pages touch are
/// opened with one call to [`crate::watch::landing`], not one for each.
/// The pages told are the same ones, as the plans are the same: a call
/// takes the guards' lock, a protection call and the lists of views for the
/// range it is given, whatever it covers, so n pieces side by side cost n.
///
/// Races. The compares read the card's bytes and the CPU's side, which this
/// run owns under the copy's merge lock, and not title memory: nothing the
/// title writes changes a plan. The guards are open a little earlier than
/// each piece's turn (by the pieces of the run before it: a job is some
/// 256 KiB); a refresh that guards a block in that time makes the piece's
/// store fault as it did between the opening and the store before, and the
/// merge handles it as it did (retry after the change, or take it). A piece
/// that finds a view of ours when it comes (a mapping changed meanwhile) is
/// put through it and the opening was only early; one that was thought to
/// have a view and has none opens its own guards. The notes ([`piece_at`])
/// say what was opened.
///
/// # Safety
/// `now` and `held` of each item are readable to the end of its last part,
/// and the pieces are the ones the caller puts next, in this order.
pub(crate) unsafe fn open_ahead<'a>(notes: &mut Notes, items: impl Iterator<Item = (usize, *const u8, *mut u8, &'a [(usize, usize)])>) {
    if !open_ahead_on() || !beside_on() {
        return;
    }
    let mut group: Option<(usize, usize)> = None;
    for (title, now, held, parts) in items {
        let Some(end) = parts.last().map(|p| p.1) else {
            continue;
        };
        // The choice [`piece_at`] makes, without keeping the lock.
        let reading = crate::watch::title_memory_reading_now();
        let through_ours = if reading.is_some() || anytime() { crate::inplace::beside(title, end).is_some() } else { false };
        drop(reading);
        if through_ours {
            continue;
        }
        let bound = fetched_bound_edges(parts);
        // SAFETY: the caller's.
        let plan = unsafe { direct_plan(title, now, held, parts, end, bound) };
        let hull = plan.map(|p| (p.from, p.to));
        notes.ahead.push(Ahead { key: (title, end, bound), plan });
        let Some((from, to)) = hull else {
            continue;
        };
        group = match group {
            Some((a, b)) if from >= a && from <= b => Some((a, b.max(to))),
            Some(done) => {
                notes.open(done);
                Some((from, to))
            }
            None => Some((from, to)),
        };
    }
    if let Some(done) = group {
        notes.open(done);
    }
}

/// Whether a copy a landing went through is noted as up to date with it
/// (`VICTORY_LAND_TAKEN=0`: it is not, and the next refresh copies the 64
/// KiB again and sends them up to the card, as before).
///
/// What a landing puts into title memory the copy holds already: the card
/// wrote it there, and a copy in the card's memory was given it on the CPU's
/// side by the same merge. But the block counted as written, for that copy
/// as for every other one, so the next refresh copied the whole block, sent
/// it up and had the card hash it again: some 900 blocks a frame landed
/// beside the guards, of the 103 MB a frame that went up (run record-1).
///
/// Why it may be left out ([`crate::shadow::Shadow::landed`]): the copy held
/// title memory's bytes of the block before the landing, if it had taken it
/// after the block's last noted write and no write was to be noted (the
/// block's bit, `crate::watch::block_published`), and the landing put the
/// same bytes into both. Only where one copy alone landed in the block.
fn taken() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_TAKEN").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line: blocks landed in beside the guards, and
/// those of them the copy was noted as up to date with.
static TAKEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Notes {
    /// Counts `n` more of `which` ([`stat`], below 32): in the notes, added
    /// at the end of the job, or at once with `VICTORY_LAND_TALLY=0`.
    fn add(&mut self, which: usize, n: u64) {
        if tally_on() {
            self.tally[which] += n;
        } else {
            count(which, n);
        }
    }

    /// Bytes put as dwords: the counters of the copies' puts.
    fn put_dwords(&mut self, dwords: u64) {
        if tally_on() {
            self.put[0] += u64::from(dwords > 0);
            self.put[1] += dwords * 4;
        } else {
            crate::shadow::PUT[0].fetch_add(u64::from(dwords > 0), Ordering::Relaxed);
            crate::shadow::PUT[2].fetch_add(dwords * 4, Ordering::Relaxed);
        }
    }

    /// Opens the guards of `[from, to)` for the run: once, and noted.
    fn open(&mut self, (from, to): (usize, usize)) {
        let opening = std::time::Instant::now();
        crate::watch::landing(from, to - from);
        spent(stat::NOTES, opening);
        self.opened.push((from, to));
    }

    /// Whether [`open_ahead`] opened all of `[from, to)`.
    fn covers(&self, from: usize, to: usize) -> bool {
        self.opened.iter().any(|&(a, b)| a <= from && to <= b)
    }

    /// What [`open_ahead`] found for the piece with this key, if it did.
    fn take_ahead(&mut self, key: (usize, usize, bool)) -> Option<Option<Plan>> {
        let at = self.ahead.iter().position(|a| a.key == key)?;
        Some(self.ahead.swap_remove(at).plan)
    }

    /// The run of one copy is done: what was opened or looked at for it is
    /// of no use to the next (another copy may show the same memory, and
    /// tells it again).
    pub(crate) fn end_run(&mut self) {
        self.ahead.clear();
        self.opened.clear();
    }

    /// Adds the job's counts to the shared ones.
    fn pay(&mut self) {
        for (which, n) in self.tally.iter_mut().enumerate() {
            if *n != 0 {
                count(which, std::mem::take(n));
            }
        }
        if self.put != [0, 0] {
            crate::shadow::PUT[0].fetch_add(self.put[0], Ordering::Relaxed);
            crate::shadow::PUT[2].fetch_add(self.put[1], Ordering::Relaxed);
            self.put = [0, 0];
        }
    }

    /// At the end of a job: what it wrote beside the guards is noted.
    pub(crate) fn flush(&mut self) {
        self.pay();
        self.end_run();
        if self.pages.is_empty() {
            return;
        }
        let noting = std::time::Instant::now();
        let (now, blocks) = crate::watch::landed_beside(&self.pages, &self.spans);
        TAKEN[0].fetch_add(blocks.len() as u64, Ordering::Relaxed);
        if taken() {
            for (block, before) in blocks {
                let mut through = self.landed.iter().filter(|l| l.0 == block).map(|l| l.1);
                let Some(copy) = through.next() else {
                    continue;
                };
                if !copy.is_null() && through.all(|other| other == copy) {
                    // SAFETY: the job holds its copies until this is done.
                    let copy = unsafe { &*copy };
                    TAKEN[1].fetch_add(u64::from(copy.landed(block, before, now)), Ordering::Relaxed);
                }
            }
        }
        self.pages.clear();
        self.spans.clear();
        self.landed.clear();
        spent(stat::NOTES, noting);
    }
}

impl Drop for Notes {
    fn drop(&mut self) {
        // (A job that did not flush loses no count.)
        self.pay();
    }
}

/// `VICTORY_LAND_NEWER=1` (off by default; live with `VICTORY_AB`): a dword of
/// title memory that is not what was last seen there was written by the title
/// since, and stays: what a shader wrote over it before is older. With the
/// title's fences set at the send (`VICTORY_EARLY_SIGNAL`) the title uses memory
/// again that a landing is still to come for.
fn newer() -> bool {
    crate::toggled_off!("VICTORY_LAND_NEWER")
}

/// Dwords the title had written over ([`newer`]).
pub(crate) static NEWER_KEPT: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    static TEST_EQUAL_BESIDE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
pub(crate) unsafe fn newer_patch_bench(seen: &[u8], had: &[u8], card: &[u8], patched: &mut [u8]) -> u64 {
    // SAFETY: caller ensures equal lengths and AVX2.
    unsafe { newer_patch::vector_sparse(seen, had, card, patched) }
}

/// What [`crate::safecopy::merge`] is to take for the card's `n` bytes at `now`
/// for [`newer`]: the dwords of `held` where title memory is neither.
///
/// # Safety
/// As [`crate::safecopy::merge`]; `n` is at most a page.
#[allow(clippy::too_many_arguments)]
unsafe fn newer_kept(title: usize, now: *const u8, held: *const u8, n: usize, patched: &mut [u8; PAGE], immutable: bool, active: std::ops::Range<usize>) -> (*const u8, bool) {
    // Still snapshot ALL original title bytes, even when the completed
    // fetch proves some edges equal. A fault anywhere keeps the original
    // all-or-nothing conflict decision and its handler effects.
    let raw = now.wrapping_add(active.start);
    let mut seen = std::mem::MaybeUninit::<[u8; PAGE]>::uninit();
    // SAFETY: `seen` has `PAGE >= n` writable bytes; `safecopy::copy` writes all `n` on true.
    if !title.is_multiple_of(4) || n > PAGE || !unsafe { crate::safecopy::copy(seen.as_mut_ptr().cast::<u8>(), title as *const u8, n) } {
        return (raw, title.is_multiple_of(4));
    }
    // SAFETY: `safecopy::copy` initialized the first `n` bytes of `seen`.
    let seen_all = unsafe { std::slice::from_raw_parts(seen.as_ptr().cast::<u8>(), n) };
    let n = active.len();
    let seen = &seen_all[active.clone()];
    // SAFETY: the caller's complete original ranges, active is a subrange.
    let (card, had) = unsafe { (std::slice::from_raw_parts(raw, n), std::slice::from_raw_parts(held.add(active.start), n)) };
    // VICTORY_LAND_NEWER_VECTOR=1: same three stable CPU snapshots, but
    // vector conflict resolution. No new transfers or changed fault path.
    let vector = crate::toggled_off!("VICTORY_LAND_NEWER_VECTOR") && std::is_x86_feature_detected!("avx2");
    let sparse = immutable && crate::toggled_off!("VICTORY_LAND_PATCH_SPARSE") && std::is_x86_feature_detected!("avx2");
    let kept = if sparse {
        // SAFETY: completed immutable fetch, stable held and seen snapshots.
        let kept = unsafe { newer_patch::vector_sparse(&seen[..n], had, card, &mut patched[..n]) };
        if kept == 0 {
            return (raw, false);
        }
        kept
    } else if vector && immutable {
        // SAFETY: feature checked; the completed readback is immutable.
        unsafe { newer_patch::vector_from(&seen[..n], had, card, &mut patched[..n]) }
    } else {
        patched[..n].copy_from_slice(card);
        if vector {
            // SAFETY: feature checked, slices have the same length and do not alias.
            unsafe { newer_patch::vector(&seen[..n], had, &mut patched[..n]) }
        } else {
            newer_patch::scalar(&seen[..n], had, &mut patched[..n])
        }
    };
    if kept > 0 {
        NEWER_KEPT.fetch_add(kept, Ordering::Relaxed);
    }
    (patched.as_ptr(), false)
}

/// Lands one piece: `parts` (offsets from and to) of the bytes at `now`,
/// which the card wrote, go into title memory from `title` on and into
/// `held` ([`crate::safecopy::merge`] says how, and what `take` is). The
/// piece lies in one 64 KiB block of title memory. Returns the bytes put.
///
/// # Safety
/// `now` and `held` are ours from 0 to the last part's end, and nothing but
/// the card writes `now` there, nothing but this call `held`.
pub(crate) unsafe fn piece(
    title: usize,
    now: *const u8,
    held: *mut u8,
    parts: &[(usize, usize)],
    take: bool,
    notes: &mut Notes,
    copy: *const crate::shadow::Shadow,
) -> u64 {
    // SAFETY: the caller's.
    unsafe { piece_at(title, now, held, parts, take, notes, beside_on(), copy, Source::Live) }
}

#[derive(Clone, Copy)]
enum Source {
    Live,
    Fetched { omit_equal: bool, bound_edges: bool },
}

/// Landing of a completed, immutable GPU readback. Unlike a live mapped
/// buffer this source cannot change during the comparisons and merge.
///
/// # Safety
/// As `piece`, and `now` remains unchanged through the whole call.
pub(crate) unsafe fn piece_fetched(
    title: usize,
    now: *const u8,
    held: *mut u8,
    parts: &[(usize, usize)],
    notes: &mut Notes,
    copy: *const crate::shadow::Shadow,
) -> u64 {
    let source = Source::Fetched {
        omit_equal: crate::toggled!("VICTORY_LAND_EQUAL_BESIDE"),
        bound_edges: crate::toggled_off!("VICTORY_LAND_IMMUTABLE_EDGES"),
    };
    // SAFETY: the caller owns the completed readback and held ranges.
    unsafe { piece_at(title, now, held, parts, true, notes, beside_on(), copy, source) }
}

/// [`piece`], and whether a view of ours is looked for.
///
/// # Safety
/// [`piece`]'s.
#[allow(clippy::too_many_arguments)]
unsafe fn piece_at(
    title: usize,
    now: *const u8,
    held: *mut u8,
    parts: &[(usize, usize)],
    take: bool,
    notes: &mut Notes,
    beside: bool,
    copy: *const crate::shadow::Shadow,
    source: Source,
) -> u64 {
    let Some(end) = parts.last().map(|p| p.1) else {
        return 0;
    };
    // What another flight left on the card through views of these pages
    // (`crate::lazy::aliased`) lands first: a merge through our own view of the
    // section would not fault on it, and the order of the flights is kept.
    if crate::lazy::aliased::any() {
        crate::lazy::aliased::land_range(title, title + end);
    }
    // From here until the piece is put the runtime changes no mapping: our
    // view's address stays where the title sees `title`. Not waited for: if
    // a change is under way, what the record of the views says now does
    // ([`anytime`]), or the title's own address.
    let reading = beside.then(crate::watch::title_memory_reading_now).flatten();
    let beside = if reading.is_some() || beside && anytime() { crate::inplace::beside(title, end) } else { None };
    let immutable = matches!(source, Source::Fetched { .. });
    // Only completed immutable GPU readback, never live mapped card bytes.
    // This changes no fault, retry admission, guard, or snapshot decision.
    let retry_prefix = immutable && beside.is_none() && crate::toggled_off!("VICTORY_LAND_RETRY_PREFIX");
    // A page of a completed fetch whose bytes equal what the CPU's side held
    // changes nothing: `safecopy::merge` stores only where the card's bytes
    // differ from `held`, and `newer_kept` only replaces dwords where the card
    // differs from `held` too, so for an equal page it reads title memory
    // (4 KiB copied, two 4 KiB arrays zeroed and a conflict pass) and finds
    // nothing. Leaving that out is exact for any title contents, with or
    // without the mapping lease: the only thing the old path did there was a
    // read of our own view. A live card source may change between the
    // compare and the merge and keeps the old reads; so does the direct path,
    // whose `differing` pass above already skips equal pages.
    // `VICTORY_LAND_EQUAL_BESIDE=0` puts the old reads back (it was off, and
    // asked for a lease on top, before: tried.md, "Landing PGO qualification").
    let omit_equal = matches!(source, Source::Fetched { omit_equal: true, .. }) && beside.is_some() && newer();
    // Only full direct pages, disjoint sorted parts, and an immutable fetch.
    // The lock and job ownership exclude writes to held until this landing.
    // A partial slice (including multiple parts in one page) retains the
    // original per-page plan and full merge.
    let bound_edges = matches!(source, Source::Fetched { bound_edges: true, .. })
        && beside.is_none() && parts.windows(2).all(|w| w[0].1 <= w[1].0);
    notes.add(stat::PIECES, 1);
    notes.add(if beside.is_some() { stat::BESIDE } else { stat::DIRECT }, 1);
    // The pages that differ, before any is written: none, and the guard
    // stays; else it is opened once for the piece (or was, with its
    // neighbours', by [`open_ahead`]).
    let mut differing = [true; BLOCK / PAGE + 1];
    let mut edges = [(0usize, PAGE); BLOCK / PAGE + 1];
    let base = title / PAGE;
    if beside.is_none() {
        drop(reading);
        let key = (title, end, bound_edges);
        let plan = match notes.take_ahead(key) {
            Some(plan) => plan,
            // SAFETY: `now` and `held` are readable through the last part's end per caller contract.
            None => unsafe { direct_plan(title, now, held, parts, end, bound_edges) },
        };
        let Some(plan) = plan else {
            for_pages(title, parts, |_, _| notes.add(stat::PAGES, 1));
            return 0;
        };
        (differing, edges) = (plan.differing, plan.edges);
        if !notes.covers(plan.from, plan.to) {
            let opening = std::time::Instant::now();
            crate::watch::landing(plan.from, plan.to - plan.from);
            spent(stat::NOTES, opening);
        }
    }
    let into = beside.unwrap_or(title);
    let since = crate::watch::changes();
    let sample_faults = beside.is_none() && fault_sample::on();
    let (mut pages, mut new_pages, mut blocks, mut dwords, mut missing) = (0, 0u64, 0, 0, 0);
    let (mut omitted, mut omitted_bytes) = (0, 0);
    let mut retry_prefix_bytes = 0u64;
    let mut borrowed_patch_bytes = 0u64;
    let (mut edge_pages, mut edge_bytes) = (0u64, 0u64);
    let mut span: Option<(usize, usize)> = None;
    // `VICTORY_LAND_NEWER_FUSED=1` (off by default, live with `VICTORY_AB`):
    // on own-view immutable fetches, fuse the `LAND_NEWER` 3-way conflict check
    // directly into a single AVX2 `safecopy::merge_newer` pass over 32-byte
    // blocks, skipping the 4 KiB `seen`/`patched` stack copies and `differ`
    // pre-pass. Exact on `beside` views (no VEH guard side effects).
    let fused_newer = immutable
        && beside.is_some()
        && newer()
        && crate::toggled_off!("VICTORY_LAND_NEWER_FUSED")
        && std::is_x86_feature_detected!("avx2");
    let mut patched: Option<[u8; PAGE]> = None;
    for_pages(title, parts, |from, n| {
        pages += 1;
        if !differing[(title + from) / PAGE - base] {
            return;
        }
        if fused_newer && into.wrapping_add(from).is_multiple_of(32) && n.is_multiple_of(32) {
            // SAFETY: immutable completed readback, exclusive held slice, own
            // section view (`beside`) aligned to 32 bytes.
            let (done, kept) = unsafe {
                crate::safecopy::merge_newer(
                    into.wrapping_add(from) as *mut u8,
                    now.add(from),
                    held.add(from),
                    n,
                    take,
                )
            };
            if kept > 0 {
                NEWER_KEPT.fetch_add(kept, Ordering::Relaxed);
            }
            blocks += done.new;
            dwords += done.dwords;
            missing += u64::from(!done.there);
            if done.new > 0 {
                new_pages += 1;
                crate::port_descriptors::landed(title + from, n);
                // SAFETY: the job holds its copies ([`Notes::landed`]).
                if let Some(copy) = unsafe { copy.as_ref() } {
                    crate::host::hot::wrote(copy, title + from);
                }
                let page = (title + from) / PAGE;
                if notes.pages.last() != Some(&page) {
                    notes.pages.push(page);
                }
                let s = span.get_or_insert((title + from, title + from + n));
                s.1 = title + from + n;
            }
            return;
        }
        // SAFETY: both inputs are stable and in range. When equal, the
        // conflict predicate is false for every dword regardless of the
        // title snapshot; merge would read/write no title byte and note
        // no change. The own-view read has no handler side effects.
        if omit_equal && !unsafe { crate::safecopy::differ(now.add(from), held.add(from), n) } {
            omitted += 1;
            omitted_bytes += n as u64;
            return;
        }
        let mut sample = if sample_faults { fault_sample::Sample::start(n, take) } else { None };
        // SAFETY: the caller's.
        let check_newer = newer();
        let (lo, hi) = if bound_edges && n == PAGE { edges[(title + from) / PAGE - base] } else { (0, n) };
        let merge_from = from + lo;
        let merge_n = hi - lo;
        if merge_n != n {
            edge_pages += 1;
            edge_bytes += (n - merge_n) as u64;
        }
        let original = now.wrapping_add(from);
        let raw = original.wrapping_add(lo);
        let (card, snapshot_failed) = if check_newer {
            // The full title snapshot stays in the old fault/guard domain.
            let buf = patched.get_or_insert([0u8; PAGE]);
            // SAFETY: `original` and `held` cover `[from, from + n)` and `buf` holds a full page.
            unsafe { newer_kept(into.wrapping_add(from), original, held.add(from), n, buf, immutable, lo..hi) }
        } else {
            (raw, false)
        };
        if check_newer && immutable && card == raw && !snapshot_failed && into.wrapping_add(from).is_multiple_of(4) {
            borrowed_patch_bytes += merge_n as u64;
        }
        if let Some(s) = sample.as_mut() {
            s.snapshot(snapshot_failed);
        }
        // SAFETY: the caller's; title memory, by an address that shows it
        // (`beside`) or the title's own; `card` is `now` or `patched`.
        let resume = retry_prefix && into.wrapping_add(merge_from).is_multiple_of(32) && merge_n.is_multiple_of(32);
        let card = std::cell::Cell::new(card);
        let mut cursor = 0;
        // SAFETY: `into` is title memory (or its alias view), `card` is `now` or `patched`,
        // and `held` covers `[merge_from, merge_from + merge_n)` exclusively.
        let mut merge = |take| unsafe {
            if resume {
                // Every block before the cursor was compared equal, or was
                // merged and copied to held by the earlier actual attempt.
                // Immutable card and exclusive held make that prefix equal
                // now, independently of subsequent writes/remaps to title.
                // The legacy retry would not touch title there either.
                retry_prefix_bytes += cursor as u64;
                let (result, completed) = crate::safecopy::merge_aligned_progress(
                    into.wrapping_add(merge_from + cursor) as *mut u8,
                    card.get().add(cursor), held.add(merge_from + cursor), merge_n - cursor, take,
                );
                cursor += completed;
                result
            } else {
                crate::safecopy::merge(into.wrapping_add(merge_from) as *mut u8, card.get(), held.add(merge_from), merge_n, take)
            }
        };
        // The look at the title's page failed ([`newer_kept`]): the merge would fail at its first new block, by a fault
        // of its own. A page not there met three of them a landing (the look, the merge, the take), some 1.7 us each,
        // and 128 to 500 pages of a frame's landings are not there.
        let gone = snapshot_failed && beside.is_none();
        // A page that could not be looked at is looked at again before anything is put in it once it is back: what the
        // title wrote there after the card's copy was taken stays, as on every other page. False: still not there.
        let mut looked_again = || {
            let buf = patched.get_or_insert([0u8; PAGE]);
            // SAFETY: as at the first look: `original` and `held` cover `[from, from + n)` and `buf` holds a full page.
            let (now, failed) = unsafe { newer_kept(into.wrapping_add(from), original, held.add(from), n, buf, immutable, lo..hi) };
            card.set(now);
            !failed
        };
        // (By default: nothing new, nothing put, not there.)
        let mut done = if gone { crate::safecopy::Merged::default() } else { merge(take && beside.is_some()) };
        if let Some(s) = sample.as_mut() { s.first(!done.there); }
        let mut final_take = false;
        if !done.there && beside.is_none() {
            // Away only while the runtime changes a mapping beside it: the
            // rest of it when that is done. What is still not there then is
            // taken as the caller says.
            let mut put = done.dwords;
            let mut retries = 0;
            let again = crate::watch::again_after_change(since, || {
                retries += 1;
                if gone && !looked_again() {
                    return false;
                }
                done = merge(false);
                put += done.dwords;
                done.there
            });
            if let Some(s) = sample.as_mut() { s.retry(retries); }
            if !again && take {
                final_take = true;
                // Where no mapping has changed since before the look, or a second look failed, the page is still not
                // there, and a merge would only fault to find that out: the CPU's side takes the card's bytes, as that
                // merge would have it. (A look that failed leaves `card` at the card's own bytes.)
                if gone && (since.is_multiple_of(2) && crate::watch::changes() == since || !looked_again()) {
                    // SAFETY: `card` and `held` cover `[merge_from, merge_from + merge_n)`, ours and apart.
                    unsafe { std::ptr::copy_nonoverlapping(card.get(), held.add(merge_from), merge_n) };
                } else {
                    done = merge(true);
                    put += done.dwords;
                }
            }
            done.dwords = put;
            // (What was new to the first try was new.)
            done.new = done.new.max(1);
        }
        if let Some(s) = sample { s.finish(into.wrapping_add(from), !done.there, final_take); }
        blocks += done.new;
        dwords += done.dwords;
        missing += u64::from(!done.there);
        if done.new > 0 {
            new_pages += 1;
            crate::port_descriptors::landed(title + from, n);
            // SAFETY: the job holds its copies ([`Notes::landed`]).
            if let Some(copy) = unsafe { copy.as_ref() } {
                crate::host::hot::wrote(copy, title + from);
            }
            if beside.is_some() {
                let page = (title + from) / PAGE;
                // (Two parts in one page.)
                if notes.pages.last() != Some(&page) {
                    notes.pages.push(page);
                }
                let s = span.get_or_insert((title + from, title + from + n));
                s.1 = title + from + n;
            }
        }
    });
    if let Some((from, to)) = span {
        notes.spans.push((from, to - from));
        // Not through a copy that is not to be noted, if that is asked: the
        // block then has two.
        let through = if missing == 0 { copy } else { std::ptr::null() };
        notes.landed.push((title / BLOCK, through));
    }
    notes.add(stat::NEW_PIECES, u64::from(new_pages > 0));
    notes.add(stat::PAGES, pages);
    notes.add(stat::NEW_PAGES, new_pages);
    notes.add(stat::NEW_BLOCKS, blocks);
    notes.add(stat::DWORDS, dwords);
    notes.add(stat::MISSING, missing);
    if edge_pages != 0 {
        notes.add(stat::EDGE_PAGES, edge_pages);
        notes.add(stat::EDGE_BYTES, edge_bytes);
    }
    if borrowed_patch_bytes != 0 {
        notes.add(stat::BORROWED_PATCH_BYTES, borrowed_patch_bytes);
    }
    if retry_prefix_bytes != 0 {
        notes.add(stat::RETRY_PREFIX_BYTES, retry_prefix_bytes);
    }
    if omitted != 0 {
        notes.add(stat::EQUAL_BESIDE, omitted);
        notes.add(stat::EQUAL_BESIDE_BYTES, omitted_bytes);
        #[cfg(test)]
        TEST_EQUAL_BESIDE.with(|c| {
            let (slices, bytes) = c.get();
            c.set((slices + omitted, bytes + omitted_bytes));
        });
    }
    notes.put_dwords(dwords);
    dwords * 4
}

/// `parts` of a piece that begins at `title`, cut where 4 KiB pages of title
/// memory end: offset and bytes.
fn for_pages(title: usize, parts: &[(usize, usize)], mut f: impl FnMut(usize, usize)) {
    for &(from, to) in parts {
        let mut at = from;
        while at < to {
            let n = (PAGE - (title + at) % PAGE).min(to - at);
            f(at, n);
            at += n;
        }
    }
}

#[cfg(test)]
mod tests;
