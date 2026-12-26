//! The buffer side of the heap pass: ranges of the title's buffers that views name, the sweep that
//! makes buffer-view slots (`heap_buffer_pass_with`), and the warm pass during the loading screen.
//! Runs on the list threads and on the aside thread (warm pass); never on the title's own threads.
//! Must not make slots one after another under a lock other threads need every frame.
//! Neighbours: `heap_sweep.rs` and `heap_sweep_tests.rs` (declared in `draw.rs`), `heap_textures.rs`.

use super::*;

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree; with `VICTORY_VIEW_EXTENT=0` it counts the views that were
/// read stale.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Of the passes, nanoseconds since the last frame line: looking at slots,
/// the spans and refreshes of their copies, the texture side.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SPLIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Passes after which every buffer slot of the heap was looked at again.
pub(super) const HEAP_ROUND: u64 = 16;

/// Whether the slots looked at again for no write are a part of them at
/// every pass, each slot at every sixteenth (`VICTORY_HEAP_SPREAD=0`: all of
/// them at every sixteenth pass, as before).
///
/// All at once was some 115 ms on a thread that records the frame, every
/// sixteenth frame (72,000 slots; run record-1: 11 ms a pass in the lines
/// without such a pass, 22 in those of ten frames with one). A slot is
/// looked at as often as before.
fn heap_spread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SPREAD").is_none_or(|v| v != "0"))
}

/// The host copy and range the buffer view of each of a heap's slots reads
/// ([`State::heap_buffers`]), by slot.
#[derive(Default)]
pub(super) struct HeapRanges<T>(pub(super) Vec<Option<(T, u64, u64)>>);

/// Descriptor-derived references belong to the heap that produced them.
#[derive(Default)]
pub(crate) struct BufferSweep {
    passes: u64,
    ranges: heap_sweep::Sweep<crate::shadow::Shadow>,
    // Last refresh frame and covered interval for throttled, unwatched copies.
    unwatched: std::collections::HashMap<u64, (u64, u64, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>>,
    // Slots the warm pass (`VICTORY_HEAP_PASS_WARM`) took from the title's
    // changes and has not looked at yet; the next real pass looks at them.
    // Empty with the switch off.
    backlog: Vec<u32>,
    // Per slot, the record key its range was found from ([`heap_verdicts`],
    // `VICTORY_HEAP_INCREMENTAL`): 8 bytes a slot up to the highest buffer
    // slot, some 10 MB at most.
    verdict: Vec<AtomicU64>,
    // With `VICTORY_HEAP_INCREMENTAL`: per slot, the mark ([`copies_mark`]) its
    // range was found at; and the refreshes the last pass returned, which the
    // next one returns again while no range changed. Empty / None with the
    // switch off.
    verdict_marks: Vec<AtomicU64>,
    cache: Option<Vec<crate::host::aside::Refresh>>,
    published: Option<PublishedRefresh>,
    incremental: bool,
}

/// One current raw generation and its exact clamped refresh ranges. The
/// Shadow's start/length are immutable after construction; no watch verdict
/// or copied-byte state is included here.
struct PublishedRefresh {
    raw: std::sync::Arc<[crate::host::aside::Refresh]>,
    ready: std::sync::Arc<[crate::host::aside::Refresh]>,
    bytes: u64,
}

fn published_heap_spans() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_PUBLISHED_SPANS"))
}

// Real passes, raw reuse, clamped reuse, new clamped arrays, members returned
// without a fresh producer Vec. The list still acquires its own Shadow pins;
// this is not a count of net reference operations saved end to end.
static HEAP_PUBLISHED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn clamp_published<T>(raw: &std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]>, left: impl Fn(&T, u64) -> u64) -> std::sync::Arc<[(std::sync::Arc<T>, u64, u64)]> {
    if raw.iter().all(|(s, from, to)| *to <= *from + left(s, *from)) {
        raw.clone()
    } else {
        raw.iter().map(|(s, from, to)| (s.clone(), *from, (*to).min(*from + left(s, *from)))).collect()
    }
}

fn publish_refreshes(
    cache: &mut Option<PublishedRefresh>,
    raw: std::sync::Arc<[crate::host::aside::Refresh]>,
    raw_reused: bool,
) -> (crate::host::aside::RefreshBatch, u64) {
    use std::sync::Arc;
    let reused = cache.as_ref().is_some_and(|p| Arc::ptr_eq(&p.raw, &raw));
    if !reused {
        let bytes = raw.iter().map(|(_, from, to)| to - from).sum();
        let ready = clamp_published(&raw, crate::shadow::Shadow::left);
        if !Arc::ptr_eq(&raw, &ready) {
            HEAP_PUBLISHED[3].fetch_add(1, Ordering::Relaxed);
        }
        *cache = Some(PublishedRefresh { raw, ready, bytes });
    }
    let p = cache.as_ref().expect("published generation");
    HEAP_PUBLISHED[1].fetch_add(u64::from(raw_reused), Ordering::Relaxed);
    HEAP_PUBLISHED[2].fetch_add(u64::from(reused), Ordering::Relaxed);
    if reused {
        HEAP_PUBLISHED[4].fetch_add(p.ready.len() as u64, Ordering::Relaxed);
    }
    let n = HEAP_PUBLISHED[0].fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(passes = n, raw_reused = HEAP_PUBLISHED[1].load(Ordering::Relaxed),
            ready_reused = HEAP_PUBLISHED[2].load(Ordering::Relaxed),
            clamped_arrays = HEAP_PUBLISHED[3].load(Ordering::Relaxed),
            reused_result_members = HEAP_PUBLISHED[4].load(Ordering::Relaxed),
            "heap published spans");
    }
    (crate::host::aside::RefreshBatch::Shared(p.ready.clone()), p.bytes)
}

#[cfg(test)]
#[test]
fn published_clamp_preserves_identity_when_possible_and_order_when_needed() {
    use std::sync::Arc;
    let a = Arc::new(100u64);
    let b = Arc::new(50u64);
    let raw: Arc<[(Arc<u64>, u64, u64)]> = Arc::from([(a.clone(), 10, 80), (b.clone(), 20, 40)]);
    let left = |end: &u64, from: u64| end.saturating_sub(from);
    let same = clamp_published(&raw, left);
    assert!(Arc::ptr_eq(&raw, &same));
    let wide: Arc<[(Arc<u64>, u64, u64)]> = Arc::from([(a, 10, 120), (b, 20, 40)]);
    let clamped = clamp_published(&wide, left);
    assert!(!Arc::ptr_eq(&wide, &clamped));
    assert_eq!((clamped[0].1, clamped[0].2, clamped[1].1, clamped[1].2), (10, 100, 20, 40));
    assert!(Arc::ptr_eq(&clamped[0].0, &wide[0].0) && Arc::ptr_eq(&clamped[1].0, &wide[1].0));
    assert_eq!(wide[0].2, 120);
}

/// Whether the pass over the heap's buffer views looks again only at the
/// slots whose record, or whose host copy or view, changed
/// (`VICTORY_HEAP_INCREMENTAL=1`; off by default, and then the pass is as it
/// was; flips live under `VICTORY_AB`).
///
/// What it was: every pass looked at the slots the title wrote since the last
/// and a sixteenth of all the others (the title's records are the same nearly
/// always), each look reading the record, finding the view, finding the host
/// copy and its range (14 ms a frame on the thread beside the recording,
/// run causal-1129-1128), then walked all 70,000 ranges to join them into a
/// span a copy, and made the same 7,000 refreshes as the pass before.
///
/// What it is: a slot is skipped if its record is the one its range was found
/// from and still the one its host slot was made from, and none of the
/// things its range was found from changed since: the table of host copies
/// of buffers and of windows ([`crate::shadow::copies_mark`]: a copy made,
/// let go, replaced or taken in place), the views of the registry
/// ([`crate::descriptor::views_gone`]: a view freed, or its resource
/// released) and the copy itself (`Shadow::is_dead`). A skipped slot keeps its
/// range as it is. Each slot is looked at in full every 16 rounds anyway
/// ([`RELOOK`]), for what no mark tells. The refreshes of the pass are the
/// last pass's while no slot's range changed. Not with the warm pass, nor with
/// picked writes (they read what each look found).
fn heap_incremental() -> bool {
    crate::asked_for!("VICTORY_HEAP_INCREMENTAL")
}

/// Whether a slot of the pass's own round (not one written since the last pass) is left as it stands where nothing its
/// range was found from can have changed: its record is the one the range was found from and still the one its host
/// slot was made from, the view the record names lives, no draw's table holds it, and its copy is not dead. What a full
/// look would find again is what the slot shows: a host descriptor is made again only for another record, and then the
/// slot is among the written ones. A slot is still looked at in full at every [`RELOOK`]th of its rounds, so every 256th
/// pass where it was every 16th. On, but for the bench and the test that compare both ([`pass_bench`]).
///
/// The title writes a buffer view's record when it makes the view; the console's card read it where it lay. The round
/// looked at a sixteenth of 65,000 to 93,000 slots a pass in full (4,400 looks a pass, of some 6,000). The bench of the
/// pass (70,000 views of 3,600 buffers, 1,500 written a pass, the player's switches) takes 0.8 to 1.4 thread ms less, a
/// fifth to a third; not measured in the game.
fn heap_verdicts() -> bool {
    #[cfg(test)]
    if let Some(on) = pass_bench::VERDICTS.get() {
        return on;
    }
    true
}

/// Whether a slot's range is as it was.
pub(super) fn same_range<T>(
    old: Option<(&std::sync::Arc<T>, u64, u64)>,
    new: &Option<(std::sync::Arc<T>, u64, u64)>,
) -> bool {
    match (old, new) {
        (None, None) => true,
        (Some((copy, from, to)), Some(b)) => std::sync::Arc::ptr_eq(copy, &b.0) && from == b.1 && to == b.2,
        _ => false,
    }
}

/// Rounds of [`HEAP_ROUND`] passes after which a slot is looked at in full,
/// whatever its marks say.
const RELOOK: u64 = 16;

/// Since the last frame line: slots looked at in full, slots skipped by their
/// marks, skipped slots looked at in full after all (no range, or a copy
/// dead), passes, passes that returned the last pass's refreshes, and
/// nanoseconds the passes took.
pub(crate) static HEAP_INC: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// What a look at one slot found.
enum Looked {
    /// The slot's range stands as it is.
    Same,
    /// The slot's range now (and whether it is an unordered view's).
    Now(Option<((std::sync::Arc<crate::shadow::Shadow>, u64, u64), bool)>),
}

impl<T> HeapRanges<T> {
    pub(super) fn set(&mut self, slot: u32, range: Option<(T, u64, u64)>) {
        let slot = slot as usize;
        if range.is_none() && slot >= self.0.len() {
            return;
        }
        if slot >= self.0.len() {
            self.0.resize_with(slot + 1, || None);
        }
        self.0[slot] = range;
    }

    /// Forgets the slots of one of `parts` parts
    /// (`HostHeap::buffer_slots_of`).
    pub(super) fn forget_part(&mut self, part: u32, parts: u32) {
        self.0.iter_mut().skip(part as usize).step_by(parts as usize).for_each(|r| *r = None);
    }

    pub(super) fn ranges(&self) -> impl Iterator<Item = &(T, u64, u64)> {
        self.0.iter().flatten()
    }
}

#[cfg(test)]
mod heap_range_tests {
    use super::{HEAP_ROUND, HeapRanges};

    /// Round by round every slot is looked at again once, whatever was
    /// written between, and what a slot holds is what was found last.
    #[test]
    fn every_slot_is_looked_at_again_in_a_round() {
        const SLOTS: u32 = 1000;
        let mut ranges = HeapRanges(Vec::new());
        ranges.set(7, None);
        assert_eq!(ranges.ranges().count(), 0);
        for slot in (0..SLOTS).step_by(3) {
            ranges.set(slot, Some(((), 0, 1)));
        }
        let parts = HEAP_ROUND as u32;
        for pass in 1..=HEAP_ROUND {
            let part = (pass % HEAP_ROUND) as u32;
            ranges.forget_part(part, parts);
            for slot in (0..SLOTS).step_by(3).filter(|slot| slot % parts == part) {
                assert!(ranges.0[slot as usize].is_none(), "slot {slot} not forgotten");
                ranges.set(slot, Some(((), pass, pass)));
            }
            assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize);
        }
        assert!(ranges.ranges().all(|r| r.1 != 0), "a slot not looked at in a round");
        ranges.set(3, None);
        assert_eq!(ranges.ranges().count(), SLOTS.div_ceil(3) as usize - 1);
    }

    /// The spans of 4,400 copies from the ranges of 72,000 slots, as a pass
    /// makes them, by slot and from the table they were in. Run with
    /// `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn spans_of_a_pass() {
        use std::collections::HashMap;
        use std::sync::Arc;
        let copies: Vec<Arc<u64>> = (0..4400).map(Arc::new).collect();
        let (mut table, mut slots) = (HashMap::new(), HeapRanges(Vec::new()));
        for slot in 0..72_000u32 {
            let copy = &copies[slot as usize * 7919 % 4400];
            table.insert(slot, (copy.clone(), u64::from(slot), u64::from(slot) + 64));
            slots.set(slot, Some((copy.clone(), u64::from(slot), u64::from(slot) + 64)));
        }
        fn join<S: std::hash::BuildHasher + Default>(ranges: &mut dyn Iterator<Item = &(Arc<u64>, u64, u64)>) -> usize {
            let mut spans: HashMap<usize, (Arc<u64>, u64, u64), S> = HashMap::default();
            for (copy, from, to) in ranges {
                let span = spans.entry(Arc::as_ptr(copy) as usize).or_insert_with(|| (copy.clone(), *from, *to));
                span.1 = span.1.min(*from);
                span.2 = span.2.max(*to);
            }
            spans.len()
        }
        let best = |f: &mut dyn FnMut() -> usize| {
            (0..30)
                .map(|_| {
                    let t = std::time::Instant::now();
                    assert_eq!(f(), 4400);
                    t.elapsed().as_secs_f64() * 1e3
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "{:.2} ms from the table, {:.2} ms by slot",
            best(&mut || join::<std::hash::RandomState>(&mut table.values())),
            best(&mut || join::<std::hash::BuildHasherDefault<crate::host::AddressHash>>(&mut slots.ranges())),
        );
    }
}

/// Whether the heap's buffer views are made during the loading screen
/// (`VICTORY_HEAP_PASS_WARM=1`, off; read once).
///
/// The first world frame made 56,000 to 58,000 buffer-view slots at once
/// (the pass's first, and what the load wrote), the worst freeze of each of
/// seven load runs at 1.5 to 2.9 s (abwide 2761, abwideA 1520, abwideB 1762,
/// probes 2865, wide1b 2613, up1 2463, up1skip 1805 ms; "heap views: a slot
/// made" 0.9 to 1.5 s of it). While frames carry few draws, the aside thread
/// runs the pass in slices of [`WARM_MS`] a frame, so the world's pass finds
/// the slots made and only the slots written since to look at. Not measured
/// in the game: read the line "heap pass warm" for slots, time and backlog.
pub(crate) fn warm_on() -> bool {
    crate::asked_for!("VICTORY_HEAP_PASS_WARM")
}

/// Milliseconds a slice of the warm pass takes at most.
const WARM_MS: u64 = 3;
/// Slots a thread makes at a time in the warm pass, and per batch.
const WARM_PIECE: usize = 32;
const WARM_BATCH: usize = 2 * WARM_PIECE;
/// A frame with fewer draws than this is a loading screen's.
const WARM_BELOW: u64 = 100;

/// Since the last line: slots made, microseconds, slices, slices cut by the
/// deadline, and the slots still waiting (last value).
static HEAP_WARM: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static WARM_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Up to [`WARM_BATCH`] slots off the end of `backlog`.
fn warm_batch(backlog: &mut Vec<u32>) -> Vec<u32> {
    let at = backlog.len().saturating_sub(WARM_BATCH);
    backlog.split_off(at)
}

/// Whether a frame with `draws` draws is one the warm pass runs at: a
/// loading screen's. From 1000 draws on it is the world, and between the
/// two the pass leaves the threads to the title.
fn warm_wants(draws: u64) -> bool {
    draws < WARM_BELOW
}

/// A frame was presented with `draws` draws since the one before: begins a
/// slice of the warm pass beside, unless one is still at it. Called from the
/// present; only queues a job.
pub(crate) fn warm_tick(draws: u64) {
    if !warm_on() || !warm_wants(draws) || WARM_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    crate::host::aside::beside(|| {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(WARM_MS);
        let _span = crate::timeline::span("beside: the heap's views, warm");
        // (However it ends: a panic must not end the aside thread, which the
        // lists' passes run on, nor leave the flag set.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::descriptor::each_view_heap(|heap| {
                if let Some(host) = heap.host()
                    && std::time::Instant::now() < until
                {
                    heap_buffer_pass_with(heap, host, crate::frame::current(), Some(until));
                }
            });
        }));
        WARM_BUSY.store(false, Ordering::Release);
    });
}

/// The warm pass's line, with what it did since the last: only when it did
/// something.
pub(crate) fn warm_log() {
    if !warm_on() {
        return;
    }
    let [slots, micros, slices, cut] = [0, 1, 2, 3].map(|i| HEAP_WARM[i].swap(0, Ordering::Relaxed));
    if slices > 0 {
        tracing::info!(
            slots,
            ms = micros / 1000,
            slices,
            cut,
            backlog = HEAP_WARM[4].load(Ordering::Relaxed),
            "heap pass warm: buffer-view slots made during the loading screen since the last line"
        );
    }
}

#[cfg(test)]
pub(super) mod pass_bench;

#[cfg(test)]
mod warm_tests {
    use super::*;

    /// A loading screen's frames are warmed at, the world's are not.
    #[test]
    fn only_frames_with_few_draws_are_warmed_at() {
        assert!(warm_wants(0));
        assert!(warm_wants(WARM_BELOW - 1));
        assert!(!warm_wants(WARM_BELOW));
        assert!(!warm_wants(1000));
    }

    /// Batches leave nothing out and take nothing twice.
    #[test]
    fn batches_take_every_slot_once() {
        let mut backlog: Vec<u32> = (0..(3 * WARM_BATCH as u32 + 5)).collect();
        let mut seen = Vec::new();
        while !backlog.is_empty() {
            let batch = warm_batch(&mut backlog);
            assert!(!batch.is_empty() && batch.len() <= WARM_BATCH);
            seen.extend(batch);
        }
        seen.sort_unstable();
        assert!(seen.iter().copied().eq(0..(3 * WARM_BATCH as u32 + 5)));
    }
}

/// Whether the heap pass leaves out the slots it made itself from the next
/// pass's changes, and each slot written twice is made once
/// (`VICTORY_HEAP_QUIET`, off; ported from maren-halv/VIctory-Fast 7da8eb5,
/// 79a92c7).
pub(crate) fn heap_quiet() -> bool {
    crate::toggled_off!("VICTORY_HEAP_QUIET")
}

/// Whether the pass over the buffer views holds the copies it spans by
/// reference (`VICTORY_SPANS_BORROW`, off by default, live): see
/// [`heap_buffer_pass_with`]. Same refreshes either way.
fn spans_borrow() -> bool {
    crate::toggled_off!("VICTORY_SPANS_BORROW")
}

/// Maintain each copy's bounding span as the heap's observed slots change
/// (VICTORY_INDEX_HEAP_SPANS=1; off by default, read once, live with VICTORY_AB).
/// This replaces only CPU aggregation: descriptor invalidation, warm work,
/// incremental verdicts and the refreshes' bytes and timing remain as before.
/// The legacy backend still honors VICTORY_SPANS_BORROW. The indexed backend
/// already holds one reference per copy, so it needs no borrowed span table.
fn indexed_heap_spans() -> bool {
    crate::asked_for!("VICTORY_INDEX_HEAP_SPANS")
}

/// The pass over the buffer views of `heap` that shaders pick by index
/// ([`State::heap_buffers`]): their host slots are made, and the host copies
/// they show are to be refreshed.
fn heap_buffer_pass(heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap, frame: u64) -> crate::host::aside::RefreshBatch {
    heap_buffer_pass_with(heap, host, frame, None)
}

/// [`heap_buffer_pass`]; `warm` a deadline: the warm pass of the loading
/// screen (see [`warm_tick`]). It makes the slots of the backlog (all of the
/// heap's at its first pass, then what the title wrote since) a few at a
/// time until the deadline, keeps what they show in `ranges`, and returns no
/// refreshes: the real pass derives its refreshes from all of `ranges`, so
/// none is lost, and it looks at what the warm pass left in the backlog.
/// Where the bytes are: nothing here touches title bytes or the card, only
/// host descriptors (the same ones the real pass makes).
fn heap_buffer_pass_with(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    frame: u64,
    warm: Option<std::time::Instant>,
) -> crate::host::aside::RefreshBatch {
    let started = std::time::Instant::now();
    // Per host heap: the host copy and range each slot's buffer view
    // reads, kept from pass to pass. Only the slots written since the
    // last pass are looked at again (83,000 slots a pass otherwise, 0.1 s
    // at best); all of them every 16 passes, because a view of a
    // released resource goes stale without a write, and a slot written
    // before its memory had a host copy is only made then.
    let mut kept = host.buffer_sweep.lock().unwrap_or_else(|e| e.into_inner());
    let BufferSweep { passes, ranges, unwatched, backlog, verdict, verdict_marks, cache, published, incremental } = &mut *kept;
    let indexed = indexed_heap_spans();
    if ranges.is_indexed() != indexed {
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        ranges.select(indexed);
        *published = None;
        #[cfg(feature = "diagnostics")]
        tracing::info!(
            indexed,
            ms = began.elapsed().as_secs_f64() * 1000.0,
            "heap span backend changed"
        );
    }
    let mut changed = host.buffer_changes();
    let all = warm.is_none() && (*passes == 0 || (*passes % HEAP_ROUND == 0 && !heap_spread()));
    let inc = warm.is_none() && heap_incremental() && !crate::picked::on();
    // The ranges stay from pass to pass, with what each was found from: for the marks of
    // `heap_incremental`, or for [`heap_verdicts`].
    let verdicts = warm.is_none() && !inc && heap_verdicts() && !crate::picked::on();
    let keep = inc || verdicts;
    if keep != *incremental {
        // A flip: what the verdicts say of the ranges is not known.
        verdict.iter().for_each(|v| v.store(0, Ordering::Relaxed));
        *cache = None;
        *incremental = keep;
    }
    // Whether any slot's range changed in this pass.
    let mut dirty = all || warm.is_some() || !inc;
    let mut slots = if warm.is_some() {
        if *passes == 0 {
            // The first pass's "all", done a piece at a time: the real
            // pass then is the second, and looks at the written ones.
            *passes = 1;
            ranges.clear();
            backlog.extend(host.buffer_slots());
        }
        backlog.append(&mut changed);
        Vec::new()
    } else if all {
        ranges.clear_for_rebuild();
        // (No range stands now: no verdict either.)
        verdict.iter().for_each(|v| v.store(0, Ordering::Relaxed));
        host.buffer_slots()
    } else if heap_spread() {
        // The written ones, and this pass's part of the others.
        let (part, parts) = ((*passes % HEAP_ROUND) as u32, HEAP_ROUND as u32);
        let mut slots;
        if keep {
            // The ranges stay; those of the part that hold no buffer view
            // now are the ones `forget_part` would have dropped for good.
            slots = host.buffer_slots_of(part, parts);
            for index in (part as usize..ranges.slot_len()).step_by(parts as usize) {
                if !host.is_buffer_slot(index as u32) && ranges.get(index as u32).is_some() {
                    ranges.set(index as u32, None);
                    if let Some(v) = verdict.get(index) {
                        v.store(0, Ordering::Relaxed);
                    }
                    dirty = true;
                }
            }
        } else {
            ranges.forget_part(part, parts);
            slots = host.buffer_slots_of(part, parts);
        }
        slots.extend_from_slice(&changed);
        slots
    } else {
        changed.clone()
    };
    if warm.is_none() && !backlog.is_empty() {
        // What the warm pass did not get to.
        if verdicts {
            changed.extend_from_slice(backlog);
            changed.sort_unstable();
        }
        slots.extend(std::mem::take(backlog));
    }
    if heap_quiet() || keep {
        // A slot written twice since the last pass is made once.
        slots.sort_unstable();
        slots.dedup();
    }
    if warm.is_none() {
        *passes += 1;
    }
    // The mark the verdicts of this pass are made at, read before any look:
    // what changes during the pass is looked at again by the next.
    let mark = if inc { crate::shadow::copies_mark().wrapping_add(crate::descriptor::views_gone()) } else { 0 };
    if keep && let Some(&last) = slots.last() {
        // (Sorted: the last is the highest.)
        let need = last as usize + 1;
        if verdict.len() < need {
            verdict.resize_with(need, Default::default);
        }
        if inc && verdict_marks.len() < need {
            verdict_marks.resize_with(need, Default::default);
        }
    }
    let verdict: &[AtomicU64] = verdict;
    let verdict_marks: &[AtomicU64] = verdict_marks;
    let round = *passes / HEAP_ROUND;
    // Slots skipped, looked at in full, and skipped but looked at in full.
    let (mut skipped, mut looked_full, mut relooked) = (0u64, 0u64, 0u64);
    // Whether the device was there before the pass: a view that removes
    // it is named below.
    static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
    let mut unordered = Vec::new();
    /// The title's heap, for the threads that look.
    struct Shared<'a>(&'a crate::descriptor::Heap);
    // SAFETY: a heap is free-threaded (its methods are called by any thread of
    // the title's), and it lives until all of them have looked.
    unsafe impl Sync for Shared<'_> {}
    impl Shared<'_> {
        fn handle(&self, index: u32) -> Option<u64> {
            self.0.handle(index)
        }
    }
    let heap = Shared(heap);
    // The warm pass never records the slots it makes as changed: the next
    // slice would take them into its backlog again and make them for ever
    // (the title's own writes still record themselves).
    let quiet = heap_quiet() || warm.is_some();
    // What a slot of the title's shows: its copy and range, and whether it is
    // an unordered view.
    // `waits` is set for a slot that shows another copy than its memory's and is to be asked
    // about again ([`crate::descriptor::host::HostHeap::follow_copy`]).
    let full = |index: u32, waits: &mut bool| {
        // A draw's table's: the draw brings what it reads up to date.
        if host.copied_tabled(index, frame) {
            return None;
        }
        let handle = heap.handle(index)?;
        // (Named for `freeze`: what a pass of seconds waits in.)
        let making = crate::timeline::span("heap views: a slot made");
        let view = crate::slowmake::mirror(|| host.mirror_heap_pass_as(index, handle, quiet))?;
        drop(making);
        // The copy the slot shows (`buffer_copy`), not the one the
        // view's range alone would find.
        let _finding = crate::timeline::span("heap views: the host copy of a view found");
        let (shadow, address, len) = crate::descriptor::host::buffer_copy(&view)?;
        #[cfg(feature = "diagnostics")]
        if host.shows(index, &shadow.buffer) == Some(false) {
            HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
        }
        // (The warm pass's slots were made now, on the copies of now.)
        if warm.is_none() {
            *waits = host.follow_copy(index, handle, &shadow.buffer);
        }
        let written = crate::picked::on() && view_kind(&view) == Some(ResourceType::Uav);
        #[cfg(feature = "diagnostics")]
        {
            crate::census::heap_view(view_kind(&view), &shadow, len);
            crate::origin::bound(address as usize, len as usize, view_kind(&view) == Some(ResourceType::Uav));
        }
        Some(((shadow, address, address + len), written))
    };
    // With `VICTORY_HEAP_INCREMENTAL`: a slot whose record is the one its
    // range was found from, still the one its host slot was made from, with
    // nothing marked since ([`heap_incremental`]), stands as it is. The
    // verdict (key, mark) is cleared before a full look and set after it only
    // if the record did not change under the look and was found to be made.
    let skipping = keep && !all;
    let look = |index: u32, force: bool| -> Looked {
        let Some(v) = verdict.get(index as usize) else {
            return Looked::Now(full(index, &mut false));
        };
        if skipping
            && !force
            && !(u64::from(index) + round).is_multiple_of(RELOOK)
            && !host.copied_tabled(index, frame)
            && let Some(handle) = heap.handle(index)
            && let Some(key) = crate::descriptor::host::HostHeap::record_key(handle)
            && host.made_from(index, key)
            && v.load(Ordering::Relaxed) == key
            && if inc {
                verdict_marks.get(index as usize).is_some_and(|m| m.load(Ordering::Relaxed) == mark)
            } else {
                // A slot written since the last pass is looked at in full. One of the round
                // whose view was freed with no write is made null by the full look.
                changed.binary_search(&index).is_err() && crate::descriptor::view_lives(key)
            }
        {
            return Looked::Same;
        }
        v.store(0, Ordering::Relaxed);
        let before = heap.handle(index).and_then(crate::descriptor::host::HostHeap::record_key);
        let mut waits = false;
        let found = full(index, &mut waits);
        // (No verdict for a slot that waits: it is looked at in full again.)
        if !waits
            && found.is_some()
            && let Some(key) = before
            && heap.handle(index).and_then(crate::descriptor::host::HostHeap::record_key) == Some(key)
            && host.made_from(index, key)
        {
            if let Some(m) = verdict_marks.get(index as usize) {
                m.store(mark, Ordering::Relaxed);
            }
            v.store(key, Ordering::Relaxed);
        }
        Looked::Now(found)
    };
    // Some slots at a time, on several threads (`piece` slots to a thread).
    let mut run = |slots: &[u32], piece: usize| {
        let parts: Vec<&[u32]> = slots.chunks(piece).collect();
        let found: Vec<std::sync::OnceLock<Vec<_>>> = parts.iter().map(|_| Default::default()).collect();
        let one = |n: usize| {
            let looked: Vec<_> = parts[n].iter().map(|&index| (index, look(index, false))).collect();
            // (After each piece while the device lives: a cheap query.)
            if alive
                && let Some(why) = crate::descriptor::host::device_removed()
                && !GONE.swap(true, Ordering::Relaxed)
            {
                let last: Vec<String> = parts[n]
                    .iter()
                    .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                    .map(|s| s.chars().take(200).collect())
                    .collect();
                tracing::error!(why, id = "E-GPU-DRAW-HOST-DEVICE-WENT-WHILE", "the host device was found removed by the pass that makes buffer views of the heap (a poll after each piece: the removal may be older, so these views are no sign of its cause); the views of that piece: {last:#?}");
                crate::host::log_removal_context();
            }
            let _ = found[n].set(looked);
        };
        crate::land::each_view(false, parts.len(), &one);
        for (index, shows) in found.into_iter().filter_map(std::sync::OnceLock::into_inner).flatten() {
            let shows = match shows {
                Looked::Same => match ranges.get(index) {
                    // (A copy let go for good, or no range after all: in full.)
                    Some((held, _, _)) if !held.is_dead() => {
                        skipped += 1;
                        continue;
                    }
                    _ => {
                        relooked += 1;
                        look(index, true)
                    }
                },
                now => now,
            };
            let Looked::Now(shows) = shows else { continue };
            looked_full += 1;
            let range = shows.map(|(range, written)| {
                if written {
                    unordered.push(range.clone());
                }
                range
            });
            if inc && !dirty && !same_range(ranges.get(index), &range) {
                dirty = true;
            }
            ranges.set(index, range);
        }
    };
    if let Some(until) = warm {
        // A few slots at a time (two pieces: two threads at most, since the
        // title's streaming takes the rest) until the deadline.
        let mut made = 0u64;
        let mut cut = false;
        while !backlog.is_empty() {
            if std::time::Instant::now() >= until {
                cut = true;
                break;
            }
            let batch = warm_batch(backlog);
            made += batch.len() as u64;
            run(&batch, WARM_PIECE);
        }
        if crate::picked::on() {
            crate::picked::shown(unordered, false);
        }
        HEAP_WARM[0].fetch_add(made, Ordering::Relaxed);
        HEAP_WARM[1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        HEAP_WARM[2].fetch_add(1, Ordering::Relaxed);
        HEAP_WARM[3].fetch_add(u64::from(cut), Ordering::Relaxed);
        HEAP_WARM[4].store(backlog.len() as u64, Ordering::Relaxed);
        // The warm pass does not publish. Release any obsolete cached pins;
        // a real pass will finish the index and derive a new generation.
        if let Some(sweep) = ranges.indexed_mut() {
            sweep.forget_publication();
        }
        *published = None;
        drop(kept);
        // The loading-screen pass returns here, before the real pass's
        // first-send prewarm. Start the same reservation while there is time
        // for it to become idle before the world's first large submission.
        crate::host::send_ahead_warm();
        return crate::host::aside::RefreshBatch::default();
    }
    run(&slots, 256);
    if crate::picked::on() {
        crate::picked::shown(unordered, all);
    }
    let looked_ms = started.elapsed().as_millis();
    #[cfg(feature = "diagnostics")]
    let looked = std::time::Instant::now();
    // Memory that is not write-watched is copied whole by every refresh.
    // It was once refreshed only every 120 frames (unmapped pages read
    // one by one cost 14 GB a frame in run 11, before they were
    // remembered): streamed geometry then drew from stale buffers, and
    // the garbage ended runs (the card stopped answering 14-90 frames
    // into the opening cutscene; with every frame it ran on). The pass
    // costs some 30 ms a frame this way.
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        std::env::var("VICTORY_UNWATCHED_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    });
    // The last pass's refreshes again while no range changed (`dirty`):
    // the spans are a function of the ranges and of nothing else (a copy's
    // `left` is its own length), unless unwatched copies are thinned by
    // frame.
    let share = published_heap_spans() && every <= 1 && ranges.is_indexed();
    let reuse = if !share && inc && !dirty && every <= 1 { cache.clone() } else { None };
    let (found, views, copies, bytes) = if share {
        // No throttling or write-watch decisions are cached. Finish every
        // real pass before publishing, retaining the index's original order.
        let sweep = ranges.indexed_mut().expect("indexed backend");
        let (raw, reused) = sweep.publish();
        let views = sweep.views();
        let copies = raw.len();
        let (found, bytes) = publish_refreshes(published, raw, reused);
        *cache = None;
        unwatched.clear();
        (found, views, copies, bytes)
    } else if let Some(last) = reuse {
        HEAP_INC[4].fetch_add(1, Ordering::Relaxed);
        (crate::host::aside::RefreshBatch::Owned(last), 0u32, 0usize, 0u64)
    } else {
        // Per host copy, the span its picked views cover.
        ranges.finish();
        let indexed = ranges.indexed();
        let mut views = indexed.map_or(0, |sweep| sweep.views());
        let mut spans: crate::host::ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
        // `VICTORY_SPANS_BORROW`: the spans hold the copies by reference
        // (`ranges` keeps them alive for the pass), and a copy's count is
        // touched once, when it goes into `found`, not twice. Those counts
        // are lines the list threads write all the time (profile
        // f-prof-1129-1107: the span loop is 30 % of the aside thread).
        let mut borrowed: crate::host::ByCopy<(&std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
        let borrow = spans_borrow();
        if let Some(legacy) = ranges.legacy() {
            for (shadow, from, to) in legacy.ranges() {
                views += 1;
                let key = std::sync::Arc::as_ptr(shadow) as usize;
                let span = if borrow {
                    let b = borrowed.entry(key).or_insert((shadow, *from, *to));
                    (&mut b.1, &mut b.2)
                } else {
                    let s = spans.entry(key).or_insert_with(|| (shadow.clone(), *from, *to));
                    (&mut s.1, &mut s.2)
                };
                *span.0 = (*span.0).min(*from);
                *span.1 = (*span.1).max(*to);
            }
        }
        let bytes: u64 = if let Some(indexed) = indexed {
            indexed.values().map(|s| s.2 - s.1).sum()
        } else if borrow {
            borrowed.values().map(|s| s.2 - s.1).sum()
        } else {
            spans.values().map(|s| s.2 - s.1).sum()
        };
        let distinct = if let Some(indexed) = indexed {
            indexed.len()
        } else if borrow {
            borrowed.len()
        } else {
            spans.len()
        };
        let mut found = Vec::with_capacity(distinct);
        let mut next_unwatched: std::collections::HashMap<u64, (u64, u64, u64), std::hash::BuildHasherDefault<crate::host::AddressHash>> =
            std::collections::HashMap::default();
        let mut emit = |shadow: &std::sync::Arc<crate::shadow::Shadow>, from: u64, to: u64| {
            if every > 1 && shadow.unwatched() {
                let id = shadow.id();
                if let Some(&(last, low, high)) = unwatched.get(&id)
                    && frame >= last && frame - last < every && low <= from && to <= high
                {
                    next_unwatched.insert(id, (last, low, high));
                    return;
                }
                next_unwatched.insert(id, (frame, from, to));
            }
            found.push((shadow.clone(), from, to.min(from + shadow.left(from))));
        };
        if let Some(indexed) = indexed {
            indexed.values().for_each(|(shadow, from, to)| emit(shadow, *from, *to));
        } else if borrow {
            borrowed.values().for_each(|&(shadow, from, to)| emit(shadow, from, to));
        } else {
            spans.values().for_each(|(shadow, from, to)| emit(shadow, *from, *to));
        }
        *unwatched = next_unwatched;
        *cache = (inc && every <= 1).then(|| found.clone());
        (crate::host::aside::RefreshBatch::Owned(found), views, distinct, bytes)
    };
    if inc {
        for (count, n) in HEAP_INC.iter().zip([looked_full, skipped, relooked, 1]) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        HEAP_INC[5].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    drop(kept);
    #[cfg(feature = "diagnostics")]
    let refreshed = std::time::Instant::now();
    crate::watch::look_at_holes();
    crate::dirty::per_frame();
    crate::shadow::pretake_per_frame();
    crate::host::send_ahead();
    #[cfg(feature = "diagnostics")]
    for (sum, time) in HEAP_SPLIT.iter().zip([looked - started, refreshed - looked]) {
        sum.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
    }
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    // The first pass and every growth of the set by half.
    let seen = LOGGED.load(Ordering::Relaxed);
    if u64::from(views) > seen + seen / 2 {
        LOGGED.store(u64::from(views), Ordering::Relaxed);
        tracing::info!(
            slots = slots.len(),
            views,
            copies,
            mb = bytes >> 20,
            ms = started.elapsed().as_millis(),
            looked_ms,
            "buffer views of the heap made ready for shaders that pick them by index"
        );
    }
    found
}

impl State {
    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    pub(super) fn heap_buffers(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Stride buffers have aligned GPU addresses. Tag the list key so it
        // is distinct from aligned guest resource pointers.
        if !list.first_use_heap(gpu as usize | 1) {
            return Some(gpu);
        }
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.strides_buffer() {
            list.keep_resource(buffer);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame (2026-11-24, run 11).
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        let frame = crate::frame::current();
        let shared = crate::host::aside::shared_pass_on();
        if shared {
            let id = host.id();
            let coming = host.buffer_pass.acquire(frame, || {
                let pin = heap.pin_for_pass();
                move || {
                    crate::descriptor::with_heap(pin.address(), |heap| {
                        heap.host().filter(|h| h.id() == id && h.strides_gpu() == Some(gpu))
                            .map(|h| heap_buffer_pass(heap, h, frame))
                    }).flatten().expect("pinned heap generation must remain registered")
                }
            });
            list.attach_refreshes(coming);
        }
        if host.buffer_frame.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        let mut stage = crate::timeline::span("the heap pass: begun, or done here");
        if shared {
            // Every list already holds the shared buffer generation. Only
            // the legacy once-a-frame texture scheduling below is unique.
        } else if crate::host::aside::on() {
            let at = std::ptr::from_ref(heap) as usize;
            list.refreshes_coming(move || {
                crate::descriptor::with_heap(at, |heap| {
                    // The list retains the original stride buffer. A newly
                    // allocated heap at the same CPU address has another one.
                    heap.host().filter(|h| h.strides_gpu() == Some(gpu)).map(|h| heap_buffer_pass(heap, h, frame))
                })
                    .flatten()
                    .unwrap_or_default()
            });
        } else {
            for (shadow, from, to) in heap_buffer_pass(heap, host, frame).as_slice() {
                shadow.refresh(list, *from, *to - *from);
            }
        }
        #[cfg(feature = "diagnostics")]
        let refreshed = std::time::Instant::now();
        stage.next("the heap pass: textures");
        let _ = self.heap_textures(list, heap, host, None);
        stage.end();
        #[cfg(feature = "diagnostics")]
        HEAP_SPLIT[2].fetch_add(refreshed.elapsed().as_nanos() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        Some(gpu)
    }

    /// The GPU address of the bound view heap's stride/kind table without
    /// running the bindless heap buffer/texture sweep (for shaders that only
    /// inspect descriptors already mirrored via their descriptor tables).
    pub(super) fn heap_strides(&self, list: &HostList) -> Option<u64> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        // Tag bit 1 (distinct from `heap_buffers`'s `| 1` and aligned guest pointers).
        if list.first_use(gpu as usize | 2)
            && let Some(buffer) = host.strides_buffer()
        {
            list.keep_resource(buffer);
        }
        Some(gpu)
    }
}
