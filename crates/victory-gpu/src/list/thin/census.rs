//! Opt-in census of the exact list translation paths. Counts are local to
//! one translated chunk; only completed chunks publish counters. The wall
//! clock is integrated at chunk boundaries and at the existing stats line,
//! so overlapping translators are counted once in the union. No frame or
//! submission dependency is inferred from the union.
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(crate) enum Metric {
    DirectGroup, FreshGroup, DirectEntry, EntryMemo,
    HashRecord, FillSlot, FreshReuse, FreshNew,
    MirrorCall, MirrorQuick, MirrorFallback, StageBuild, StageCopy, MirrorNull, MirrorRemake,
    Observed, Distinct, Retained, UniqueOverflow, Chunks,
    ClassifyNs, DirectNs, FreshNs,
    RingReadyCandidate, RingReadyCandidateEntries, RingReadyPlan, RingReadyEntries,
    FreshRingCandidate, FreshRingHit, FreshRingHashRemoved,
}
const N: usize = Metric::FreshRingHashRemoved as usize + 1;
const DISTINCT_MAX: usize = 4096;
const NAMES: [&str; N] = [
    "direct_groups", "fresh_groups", "direct_entries", "entry_memo",
    "hash_records", "fill_slots", "fresh_reuse", "fresh_new",
    "mirror_calls", "mirror_quick", "mirror_fallback", "stage_build_attempts",
    "stage_copy", "mirror_null", "ordinary_remake",
    "observed", "distinct_lower_bound", "retained", "unique_overflow_chunks", "chunks",
    "classify_ns", "direct_ns", "fresh_ns",
    "ring_ready_candidates", "ring_ready_candidate_entries", "ring_ready_plans", "ring_ready_entries",
    "fresh_ring_candidates", "fresh_ring_hits", "fresh_ring_hash_removed",
];

/// VICTORY_LIST_CENSUS=1 (diagnostics only, off, read once): only count within the existing
/// thin translator's chunk, without changing descriptor reads, lifetimes or
/// readiness. Use with the existing detailed stats and flight recorder.
#[inline]
fn enabled() -> bool {
    #[cfg(feature = "diagnostics")]
    {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_LIST_CENSUS"))
    }
    #[cfg(not(feature = "diagnostics"))]
    { false }
}

struct Counts {
    values: [u64; N],
    distinct: HashSet<(u64, [u32; 3])>,
    overflow: bool,
}
impl Counts {
    fn new() -> Self {
        Self { values: [0; N], distinct: HashSet::new(), overflow: false }
    }
    fn reset(&mut self) {
        self.values = [0; N];
        self.distinct.clear();
        self.overflow = false;
    }
    fn add(&mut self, kind: Metric, n: u64) {
        self.values[kind as usize] += n;
    }
    fn observe(&mut self, at: u64, words: [u32; 3]) {
        self.add(Metric::Observed, 1);
        let pair = (at, words);
        if self.distinct.len() < DISTINCT_MAX {
            self.distinct.insert(pair);
        } else if !self.distinct.contains(&pair) {
            self.overflow = true;
        }
    }
    fn complete(&mut self) -> [u64; N] {
        self.values[Metric::Distinct as usize] = self.distinct.len() as u64;
        self.values[Metric::UniqueOverflow as usize] = u64::from(self.overflow);
        self.values[Metric::Chunks as usize] = 1;
        self.values
    }
}

struct Local {
    active: bool,
    counts: Counts,
}
thread_local! {
    static LOCAL: RefCell<Option<Local>> = const { RefCell::new(None) };
}

#[inline]
pub(crate) fn add(kind: Metric, n: u64) {
    if enabled() {
        LOCAL.with_borrow_mut(|local| {
            if let Some(l) = local.as_mut().filter(|l| l.active) {
                l.counts.add(kind, n);
            }
        });
    }
}

pub(super) fn observe(at: u64, words: [u32; 3]) {
    if enabled() {
        LOCAL.with_borrow_mut(|local| {
            if let Some(l) = local.as_mut().filter(|l| l.active) {
                l.counts.observe(at, words);
            }
        });
    }
}

pub(crate) struct PathTime {
    kind: Metric,
    began: Option<Instant>,
}
pub(crate) fn time(kind: Metric) -> PathTime {
    PathTime { kind, began: enabled().then(Instant::now) }
}
impl Drop for PathTime {
    fn drop(&mut self) {
        if let Some(began) = self.began {
            add(self.kind, began.elapsed().as_nanos() as u64);
        }
    }
}

struct Wall {
    last: Instant,
    active: u32,
    elapsed: Duration,
    union: Duration,
    sum: Duration,
    counts: [u64; N],
}
impl Wall {
    fn new(now: Instant) -> Self {
        Self { last: now, active: 0, elapsed: Duration::ZERO,
            union: Duration::ZERO, sum: Duration::ZERO, counts: [0; N] }
    }
    fn advance(&mut self, now: Instant) {
        let dt = now.duration_since(self.last);
        self.last = now;
        self.elapsed += dt;
        if self.active != 0 {
            self.union += dt;
            self.sum += dt * self.active;
        }
    }
    fn begin(&mut self, now: Instant) {
        self.advance(now);
        self.active += 1;
    }
    fn end(&mut self, now: Instant, counts: [u64; N]) {
        self.advance(now);
        self.active -= 1;
        for (total, n) in self.counts.iter_mut().zip(counts) {
            *total += n;
        }
    }
    fn take(&mut self, now: Instant) -> (Duration, Duration, Duration, [u64; N], u32) {
        self.advance(now);
        (std::mem::take(&mut self.elapsed), std::mem::take(&mut self.union),
         std::mem::take(&mut self.sum), std::mem::replace(&mut self.counts, [0; N]), self.active)
    }
}
fn wall() -> &'static Mutex<Wall> {
    static WALL: OnceLock<Mutex<Wall>> = OnceLock::new();
    WALL.get_or_init(|| Mutex::new(Wall::new(Instant::now())))
}

/// Release-mode receipt for the actual fresh-key branch only. No hash
/// sets, path timers or wall/union instrumentation. Publish one coherent
/// tuple after the translation chunk returns, including replayed work;
/// this is not a claim that the list submitted or completed on the GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FreshRingCounts {
    candidates: u64,
    hits: u64,
    hash_removed: u64,
    chunks_with_candidates: u64,
}

impl FreshRingCounts {
    const ZERO: Self = Self { candidates: 0, hits: 0, hash_removed: 0, chunks_with_candidates: 0 };

    fn candidate(&mut self) {
        self.candidates += 1;
    }

    fn hit(&mut self, records: u64) {
        debug_assert!(self.hits < self.candidates);
        self.hits += 1;
        self.hash_removed += records;
    }

    fn publish(&mut self, chunk: Self) {
        if chunk.candidates != 0 {
            self.candidates += chunk.candidates;
            self.hits += chunk.hits;
            self.hash_removed += chunk.hash_removed;
            self.chunks_with_candidates += 1;
        }
    }
}

thread_local! {
    static FRESH_RING: std::cell::Cell<Option<FreshRingCounts>> = const { std::cell::Cell::new(None) };
}

static FRESH_RING_WINDOW: Mutex<FreshRingCounts> = Mutex::new(FreshRingCounts::ZERO);

fn fresh_ring_update(update: impl FnOnce(&mut FreshRingCounts)) {
    FRESH_RING.with(|cell| {
        if let Some(mut counts) = cell.get() {
            update(&mut counts);
            cell.set(Some(counts));
        }
    });
}

/// The admitted identity was built; the optimization may still miss.
pub(crate) fn fresh_ring_candidate() {
    fresh_ring_update(FreshRingCounts::candidate);
}

/// The entire hash loop was actually bypassed. The count is its exact
/// record-mask population, not physical work completion or frame savings.
pub(crate) fn fresh_ring_hit(records: u64) {
    fresh_ring_update(|counts| counts.hit(records));
}

fn fresh_ring_line(frames: f64) {
    if !crate::switch::fresh_ring_keys() {
        return;
    }
    let counts = std::mem::take(&mut *FRESH_RING_WINDOW.lock().unwrap_or_else(|e| e.into_inner()));
    let FreshRingCounts { candidates, hits, hash_removed, chunks_with_candidates } = counts;
    tracing::info!(
        "fresh ring receipt (returned translation chunks; includes replay, not frame-causal): candidates={candidates} hits={hits} hash_records_removed={hash_removed} chunks_with_candidates={chunks_with_candidates} frames={frames:.2}; per frame candidates={:.2} hits={:.2} hash_records_removed={:.2}",
        candidates as f64 / frames, hits as f64 / frames, hash_removed as f64 / frames,
    );
}

// Compact release-mode evidence, independent of the diagnostic census.
thread_local! {
    static ROOT_WORDS: std::cell::Cell<Option<[u64; 3]>> = const { std::cell::Cell::new(None) };
}
static ROOT_WORD_WINDOW: Mutex<[u64; 3]> = Mutex::new([0; 3]);

pub(crate) fn root_word_payload(hit: bool, visits: u64) {
    ROOT_WORDS.with(|cell| {
        if let Some(mut counts) = cell.get() {
            counts[0] += 1;
            counts[1] += u64::from(hit);
            counts[2] += if hit { visits } else { 0 };
            cell.set(Some(counts));
        }
    });
}

fn root_words_line(frames: f64) {
    if !crate::switch::root_word_payloads() {
        return;
    }
    let [candidates, hits, visits_removed] = std::mem::take(&mut *ROOT_WORD_WINDOW.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::info!(
        "root word payload receipt (returned translation chunks, includes replay): candidates={candidates} hits={hits} word_visits_removed={visits_removed} frames={frames:.2}; per frame candidates={:.2} hits={:.2} word_visits_removed={:.2}",
        candidates as f64 / frames, hits as f64 / frames, visits_removed as f64 / frames);
}

pub(super) struct Chunk {
    full: bool,
    fresh_ring: bool,
    root_words: bool,
}

pub(super) fn begin() -> Chunk {
    let root_words = crate::switch::root_word_payloads();
    if root_words {
        ROOT_WORDS.with(|cell| {
            debug_assert!(cell.get().is_none());
            cell.set(Some([0; 3]));
        });
    }
    let fresh_ring = crate::switch::fresh_ring_keys();
    if fresh_ring {
        FRESH_RING.with(|cell| {
            debug_assert!(cell.get().is_none());
            cell.set(Some(FreshRingCounts::ZERO));
        });
    }
    if !enabled() {
        return Chunk { full: false, fresh_ring, root_words };
    }
    LOCAL.with_borrow_mut(|local| {
        let l = local.get_or_insert_with(|| Local { active: false, counts: Counts::new() });
        debug_assert!(!l.active);
        l.counts.reset();
        l.active = true;
    });
    wall().lock().unwrap_or_else(|e| e.into_inner()).begin(Instant::now());
    Chunk { full: true, fresh_ring, root_words }
}
impl Drop for Chunk {
    fn drop(&mut self) {
        if self.root_words {
            let counts = ROOT_WORDS.with(|cell| cell.take().expect("active root-word chunk"));
            if counts[0] != 0 && !std::thread::panicking() {
                let mut total = ROOT_WORD_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
                for (dst, n) in total.iter_mut().zip(counts) {
                    *dst += n;
                }
            }
        }
        if self.fresh_ring {
            let counts = FRESH_RING.with(|cell| cell.take().expect("active fresh-ring chunk"));
            if counts.candidates != 0 && !std::thread::panicking() {
                FRESH_RING_WINDOW.lock().unwrap_or_else(|e| e.into_inner()).publish(counts);
            }
        }
        if !self.full {
            return;
        }
        let counts = LOCAL.with_borrow_mut(|local| {
            let l = local.as_mut().expect("active census chunk");
            l.active = false;
            l.counts.complete()
        });
        wall().lock().unwrap_or_else(|e| e.into_inner()).end(Instant::now(), counts);
    }
}

pub(super) fn line(frames: f64) {
    fresh_ring_line(frames);
    root_words_line(frames);
    if !enabled() {
        return;
    }
    let (elapsed, union, sum, counts, active) =
        wall().lock().unwrap_or_else(|e| e.into_inner()).take(Instant::now());
    let mut fields = String::new();
    use std::fmt::Write as _;
    for (name, n) in NAMES.iter().zip(counts) {
        let _ = write!(fields, " {name}={:.2}", n as f64 / frames);
    }
    let misses = counts[Metric::MirrorCall as usize].saturating_sub(counts[Metric::MirrorQuick as usize]);
    tracing::info!(
        "list census (completed chunks/frame; path ns sums, distinct within each chunk, overflow is lower bound):{fields} mirror_no_quick={:.2}; chunk wall window {:.3} ms, union {:.3} ms, overlapped sum {:.3} ms, active at boundary {active}; not frame-causal",
        misses as f64 / frames, elapsed.as_secs_f64() * 1000.0,
        union.as_secs_f64() * 1000.0, sum.as_secs_f64() * 1000.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn census_wall_counts_overlap_once_and_splits_at_reporting_boundary() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut w = Wall::new(t);
        w.begin(at(1));
        w.begin(at(3));
        let mut counts = [0; N];
        counts[Metric::DirectEntry as usize] = 7;
        w.end(at(5), counts);
        let (elapsed, union, sum, seen, active) = w.take(at(6));
        assert_eq!((elapsed, union, sum), (Duration::from_millis(6), Duration::from_millis(5), Duration::from_millis(7)));
        assert_eq!(seen, counts);
        assert_eq!(active, 1);
        w.end(at(9), counts);
        let (elapsed, union, sum, seen, active) = w.take(at(10));
        assert_eq!((elapsed, union, sum), (Duration::from_millis(4), Duration::from_millis(3), Duration::from_millis(3)));
        assert_eq!(seen, counts);
        assert_eq!(active, 0);
    }

    #[test]
    fn census_distinct_is_exact_until_bound_and_preserves_aba_identity() {
        let mut c = Counts::new();
        let a = [1, 2, 3];
        let b = [1, 2, 4];
        for words in [a, a, b, a] {
            c.observe(32, words);
        }
        c.observe(32 + 4096 * 32, a);
        let result = c.complete();
        assert_eq!(result[Metric::Observed as usize], 5);
        assert_eq!(result[Metric::Distinct as usize], 3);
        assert_eq!(result[Metric::UniqueOverflow as usize], 0);
        c.reset();
        for i in 0..DISTINCT_MAX {
            c.observe(i as u64, a);
        }
        c.observe(0, a);
        assert_eq!(c.complete()[Metric::UniqueOverflow as usize], 0);
        c.observe(0, b);
        assert_eq!(c.complete()[Metric::Distinct as usize], DISTINCT_MAX as u64);
        assert_eq!(c.complete()[Metric::UniqueOverflow as usize], 1);
        c.reset();
        assert_eq!(c.complete()[Metric::Distinct as usize], 0);
    }


    #[test]
    fn fresh_ring_release_receipts_count_only_returned_chunks_and_actual_hits() {
        let mut total = FreshRingCounts::ZERO;
        let mut pending = FreshRingCounts::ZERO;
        pending.candidate();
        pending.hit(12);
        pending.candidate(); // miss, no omitted records
        assert_eq!(total, FreshRingCounts::ZERO);
        total.publish(pending);
        assert_eq!(total, FreshRingCounts { candidates: 2, hits: 1, hash_removed: 12, chunks_with_candidates: 1 });
        total.publish(FreshRingCounts::ZERO);
        let mut next = FreshRingCounts::ZERO;
        next.candidate();
        next.hit(3);
        next.candidate();
        next.hit(64);
        total.publish(next);
        let window = std::mem::take(&mut total);
        assert_eq!(window, FreshRingCounts { candidates: 4, hits: 3, hash_removed: 79, chunks_with_candidates: 2 });
        assert_eq!(total, FreshRingCounts::ZERO);
        // Outside a chunk no counters may leak into the next window.
        assert!(FRESH_RING.with(|cell| cell.get().is_none()));
        fresh_ring_candidate();
        fresh_ring_hit(64);
        assert!(FRESH_RING.with(|cell| cell.get().is_none()));
    }
}
