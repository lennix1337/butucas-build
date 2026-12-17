//! What was sent to a copy's card side and what is dirty there: the runs of
//! a submission (`SentRuns`), `card_dirty`, `stale_pages`, the spans and
//! pieces of the compare (`CardSpan`), and the joining of runs.
//! Runs on the submit and send threads. Guards rule 3: only what changed is
//! sent, and once. Neighbours: `card_side`, `host::card_work`, `merge_back`.

use super::*;

/// What went up, by send: its number, and the offsets, in order and joined
/// (a refresh sends thousands of runs of a few words).
#[derive(Default)]
pub(super) struct SentRuns(pub(super) Vec<(u64, Vec<(usize, usize)>)>);

impl SentRuns {
    #[cfg(test)]
    pub(super) fn note(&mut self, number: u64, ranges: Vec<(usize, usize)>) {
        self.note_joined(number, joined(ranges));
    }

    /// `ranges` are in order and joined.
    pub(super) fn note_joined(&mut self, number: u64, ranges: Vec<(usize, usize)>) {
        if ranges.is_empty() {
            return;
        }
        match self.0.iter_mut().find(|s| s.0 == number) {
            Some((_, all)) => *all = joined([std::mem::take(all), ranges].concat()),
            None => self.0.push((number, ranges)),
        }
    }

    /// Sends up to `number` are of no use any more.
    pub(super) fn forget(&mut self, number: u64) {
        self.0.retain(|s| s.0 > number);
    }

    /// Adds to `out` what sends after `number` took of `[from, to)`.
    pub(super) fn near(&self, number: u64, from: usize, to: usize, out: &mut Vec<(usize, usize)>) {
        for (_, ranges) in self.0.iter().filter(|s| s.0 > number) {
            let first = ranges.partition_point(|r| r.1 <= from);
            out.extend(ranges[first..].iter().take_while(|r| r.0 < to).copied());
        }
    }

    #[cfg(test)]
    pub(super) fn of(all: &[(usize, usize, u64)]) -> SentRuns {
        let mut sent = SentRuns::default();
        for &(a, b, number) in all {
            sent.note(number, vec![(a, b)]);
        }
        sent
    }
}

/// The copies in the card's memory whose CPU side changed since they were
/// last asked: each with the changed offsets, in order and joined where
/// they touch. The ranges are taken: the caller copies them to the card's
/// side (`Host::card_before`).
///
/// With [`relay`], `sent_as` is the number of the send that takes them
/// (`crate::host`'s order of the queue): each range is noted with it, in
/// the same lock that took it, so that a merge of pieces fetched before
/// that send knows the card did not hold these bytes yet
/// ([`Shadow::card_merge_relay`]). Notes of sends that every fetch still to
/// be merged came after are dropped.
pub(crate) fn card_dirty(sent_as: u64) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    let mut out = Vec::new();
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    // What one copy has to give: its changed ranges, if any.
    let take = |shadow: &Arc<Shadow>| -> Vec<(usize, usize)> {
        shadow
            .card
            .as_ref()
            .filter(|c| c.touched.swap(false, Ordering::AcqRel))
            .map(|c| {
                let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                // What stays on the card (`crate::lazy`) is newer there than
                // on the CPU's side: it never goes up.
                let ranges = crate::lazy::cut(shadow, joined(std::mem::take(&mut *dirty)));
                #[cfg(feature = "diagnostics")]
                for &(from, to) in &ranges {
                    crate::origin::sent(shadow.start as usize + from, to - from);
                }
                if relay() {
                    let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                    sent.forget(fetched);
                    sent.note_joined(sent_as, ranges.clone());
                }
                ranges
            })
            .unwrap_or_default()
    };
    if touched_only() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        // The ids are taken before any flag is cleared: a copy touched after
        // its flag was cleared puts its id in again. One that is in twice
        // finds its flag clear the second time and gives nothing.
        let mut ids = std::mem::take(&mut *TOUCHED_IDS.lock().unwrap_or_else(|e| e.into_inner()));
        ids.sort_unstable();
        ids.dedup();
        let mut by_id = CARDED_BY_ID.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(by_id) = by_id.as_mut() {
            for id in ids {
                match by_id.get(&id).and_then(std::sync::Weak::upgrade) {
                    Some(shadow) => {
                        let ranges = take(&shadow);
                        if !ranges.is_empty() {
                            out.push((shadow, ranges));
                        }
                    }
                    None => {
                        by_id.remove(&id);
                    }
                }
            }
            // Copies let go that were not touched since stay listed until now.
            if CALLS.fetch_add(1, Ordering::Relaxed).is_multiple_of(512) {
                by_id.retain(|_, w| w.strong_count() > 0);
                CARDED.lock().unwrap_or_else(|e| e.into_inner()).retain(|w| w.strong_count() > 0);
            }
        }
        return out;
    }
    // (Every flag is cleared below, so the ids noted so far say nothing.)
    TOUCHED_IDS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let mut carded = CARDED.lock().unwrap_or_else(|e| e.into_inner());
    carded.retain(|weak| {
        let Some(shadow) = weak.upgrade() else {
            return false;
        };
        let ranges = take(&shadow);
        if !ranges.is_empty() {
            out.push((shadow, ranges));
        }
        true
    });
    out
}

/// Diagnostics (`crate::host::upcheck`, nothing in the air): copies whose
/// pages the write watch and the guards hold for unchanged since they were
/// taken, compared with title memory, `most` bytes a call in turn. `say` gets
/// the copy, the title address of a page that is not the same, the words that
/// differ and the first of them (its address, the copy's value, title
/// memory's). Returns the bytes compared.
pub(crate) fn stale_pages(most: usize, say: &mut dyn FnMut(&Shadow, usize, usize, (usize, u32, u32))) -> usize {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut all: Vec<Arc<Shadow>> = buffers_read().values().filter_map(|e| e.shadow.clone()).collect();
    all.extend(LOOSE.write().unwrap_or_else(|e| e.into_inner()).values().cloned());
    all.retain(|s| s.place.is_none() && s.watched.load(Ordering::Relaxed) == 1);
    all.sort_by_key(|s| s.id);
    let next = NEXT.load(Ordering::Relaxed);
    let turn = all.partition_point(|s| s.id < next);
    let mut done = 0;
    let mut title = vec![0u8; PAGE];
    for shadow in all[turn..].iter().chain(&all[..turn]) {
        if done >= most {
            NEXT.store(shadow.id, Ordering::Relaxed);
            break;
        }
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        // (What it finds written stays noted for the next refresh.)
        let Some((_, written)) = crate::watch::writes(start, end, true) else {
            continue;
        };
        let written: std::collections::HashMap<usize, u64> = written.into_iter().collect();
        let copied = shadow.copied.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for (i, &at) in copied.iter().enumerate() {
            let page = start / PAGE + i;
            if at == 0 || written.get(&page).is_some_and(|&w| w > at) {
                continue;
            }
            let (lo, hi) = ((page * PAGE).max(start), ((page + 1) * PAGE).min(end));
            let title = &mut title[..hi - lo];
            if !crate::host::read_into(lo as *const u8, title) {
                continue;
            }
            done += hi - lo;
            shadow.note_read(0, hi - lo);
            // SAFETY: inside the mapping; nothing is in the air and the
            // submission lock is held.
            let held = unsafe { std::slice::from_raw_parts(shadow.data.add(lo - start).cast_const(), hi - lo) };
            if held == title {
                continue;
            }
            let word = |b: &[u8], k: usize| u32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
            let differ: Vec<usize> = (0..(hi - lo) & !3).step_by(4).filter(|&k| word(held, k) != word(title, k)).collect();
            // Written meanwhile: not stale, and the next refresh sees it.
            let again = crate::watch::writes(lo, hi, true).is_none_or(|(_, w)| w.iter().any(|&(p, w)| p == page && w > at));
            if let Some(&k) = differ.first()
                && !again
            {
                say(shadow, lo, differ.len(), (lo + k, word(held, k), word(title, k)));
            }
        }
    }
    done
}

fn tune_copy_sources(copies: impl IntoIterator<Item = (usize, usize, usize)>) {
    // 32:9 patch (`crate::aspect`): the title's fresh projections are
    // rewritten in its own memory before the copy takes them, so title, held
    // copy and card all agree on the wide matrix and nothing re-syncs the
    // narrow one back. Only runs when VICTORY_ASPECT is set.
    if crate::aspect::target().is_some() {
        for (src, _, len) in copies {
            // SAFETY: the caller's ranges, the same assumption the copies
            // below make of these very bytes.
            crate::aspect::tune(unsafe { std::slice::from_raw_parts_mut(src as *mut u8, len) });
        }
    }
}

/// Copies of memory (from, to, bytes: apart), on several threads if they are
/// many.
pub(crate) fn copy_all(copies: Vec<(usize, usize, usize)>) {
    tune_copy_sources(copies.iter().copied());
    let bytes: usize = copies.iter().map(|c| c.2).sum();
    copy_all_iter(copies, bytes);
}

/// Stream the already-owned send ranges without an intermediate Vec. The
/// caller supplies the exact sum of these lengths from its send accounting.
/// The source tuning pass must still precede every copy, including wide jobs.
pub(crate) fn copy_all_borrowed(copies: impl Iterator<Item = (usize, usize, usize)> + Clone, bytes: usize) {
    tune_copy_sources(copies.clone());
    copy_all_iter(copies, bytes);
}

fn copy_all_iter(copies: impl IntoIterator<Item = (usize, usize, usize)>, bytes: usize) {
    if bytes > 4 << 20 {
        wide(copy_jobs(copies));
        return;
    }
    // `VICTORY_TAKE_COPY_POOL` (off by default; live with `VICTORY_AB`): a
    // take of 512 KiB to 4 MiB (most of a frame's 45 to 57 MB come in such
    // takes, about 15 a frame; `copy_all` was 4.3 % of the submitting thread
    // in p5-1129-1709) is cut in the pieces of [`copy_jobs`] and copied on the
    // threads of `land::each_under` and this one, as the pairs of the same
    // take are, not by this thread alone. The same bytes go to the same
    // places; the call returns when every piece is done.
    if bytes >= 512 << 10 && crate::toggled_off!("VICTORY_TAKE_COPY_POOL") {
        let jobs: Vec<Mutex<Option<Job>>> = copy_jobs_of(copies, 256 << 10).into_iter().map(|j| Mutex::new(Some(j))).collect();
        crate::land::each_under(jobs.len(), &|i| {
            let job = jobs[i].lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(job) = job {
                job();
            }
        });
        return;
    }
    for (src, dst, len) in copies {
        // SAFETY: the caller's ranges.
        unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
    }
}

/// A title buffer copy was done on the CPU into `[dst, dst + len)`: all of it
/// goes up to the copies in the card's memory that hold it, whether their
/// CPU side held the same before or not. Left out is what shaders in the air
/// may be writing (such a copy waits for them, or is done on the card).
pub(crate) fn send_copied(dst: usize, len: usize) {
    let started = std::time::Instant::now();
    let end = dst.saturating_add(len);
    let found: Vec<Arc<Shadow>> = CARDED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter(|s| (s.start as usize) < end && ((s.start + s.len) as usize) > dst)
        .collect();
    // the look alone: the bytes of the copies found below are not its cost.
    let looked = started.elapsed();
    let mut hits = 0;
    for shadow in found {
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        let (from, to) = (dst.max(start), (dst + len).min(end));
        if from >= to {
            continue;
        }
        hits += 1;
        let mut busy: Vec<(usize, usize)> =
            shadow.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().filter(|&(a, b)| a < to && b > from).collect();
        busy.extend(crate::lazy::held_in(&shadow, from, to));
        for (a, b) in outside(from, to, busy) {
            shadow.copy(a, b);
        }
    }
    SEND_COPIED[0].fetch_add(1, Ordering::Relaxed);
    SEND_COPIED[1].fetch_add(looked.as_nanos() as u64, Ordering::Relaxed);
    SEND_COPIED[2].fetch_add(hits, Ordering::Relaxed);
}

/// The copies in the card's memory (diagnostics: `crate::host::upcheck`).
pub(crate) fn carded_copies() -> Vec<Arc<Shadow>> {
    CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(std::sync::Weak::upgrade).collect()
}

/// Ranges in order, those that overlap or touch as one.
pub(super) fn joined(ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    join_policy(ranges, crate::asked_for!("VICTORY_JOIN_RANGES_IN_PLACE"))
}

/// VICTORY_JOIN_RANGES_IN_PLACE=1: reuse the consumed vector after sorting;
/// no change to the union of ranges or the callers' copy/retirement order.
pub(super) fn join_policy(mut ranges: Vec<(usize, usize)>, in_place: bool) -> Vec<(usize, usize)> {
    // (The sort that finds what is in order already: they come as a few
    // stretches of tens of thousands in order, put behind one another.)
    ranges.sort();
    if in_place {
        let mut write = 0;
        for read in 0..ranges.len() {
            let (from, to) = ranges[read];
            if write != 0 && from <= ranges[write - 1].1 {
                ranges[write - 1].1 = ranges[write - 1].1.max(to);
            } else {
                ranges[write] = (from, to);
                write += 1;
            }
        }
        ranges.truncate(write);
        return ranges;
    }
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// Runs of pieces to hash again (`Host::card_before`), those that overlap
/// or touch as one, in order: every piece of `runs` is in the result once
/// and no other piece is. Ranges sent up lie close together (514 a frame
/// for 87 MB in run 102), and each had a pass of its own over its pieces,
/// so a piece that held several ranges was hashed once for each.
pub(crate) fn joined_piece_runs(mut runs: Vec<CardSpan>) -> Vec<CardSpan> {
    runs.sort_unstable_by_key(|r| r.first);
    let mut out: Vec<CardSpan> = Vec::new();
    for run in runs {
        match out.last_mut() {
            Some(last) if run.first <= last.first + last.pieces => {
                last.pieces = last.pieces.max(run.first + run.pieces - last.first);
                last.to = last.to.max(run.to);
            }
            _ => out.push(run),
        }
    }
    out
}

/// A declared range of a copy in the card's memory, as the compare on the
/// card takes it: its offsets in the copy, its first 64 KiB piece (pieces
/// are cut at multiples of 64 KiB of title memory; piece 0 holds offset
/// 0), how many pieces hold it, and where the copy starts in piece 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
    /// The number of its first piece in the store marks' space, when the compare takes the
    /// marks' word for each piece (`crate::marks`); [`crate::marks::NONE`] otherwise.
    pub(crate) mark: u32,
}

/// [`CardSpan`] for offsets `[from, to)` (`from < to`) of a copy of title
/// memory from `start` on.
pub(super) fn card_span_of(start: usize, from: usize, to: usize) -> CardSpan {
    let pieces = pieces_of(start, from, to);
    CardSpan {
        from: from as u32,
        to: to as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (start % PIECE) as u32,
        mark: u32::MAX,
    }
}

/// The offsets of piece `i` of `span` that lie in the span, for a copy of
/// `len` bytes of title memory from `start` on: what is fetched and merged
/// of a piece the compare found differing.
pub(super) fn card_piece_of(start: usize, len: usize, span: &CardSpan, i: u32) -> (usize, usize) {
    let (lo, hi) = piece_at(start, len, (span.first + i) as usize);
    (lo.max(span.from as usize), hi.min(span.to as usize))
}

/// The offsets [`Shadow::card_hashed`] gives, for a card's buffer of `size`
/// bytes for title memory from `start` on.
pub(super) fn card_hashed_of(start: usize, size: usize, piece: usize) -> (usize, usize) {
    let (lo, hi) = piece_at(start, size, piece);
    (lo & !15, hi.next_multiple_of(16))
}

#[cfg(test)]
mod card_tests {
    use super::{CardSpan, PIECE, card_hashed_of, card_piece_of, card_span_of, joined, joined_piece_runs};

    #[test]
    fn optional_physical_ram_floor_queries_only_when_enabled() {
        use super::{host_ram_admits, host_ram_floor_from};
        for value in [None, Some("0"), Some("invalid")] {
            assert!(host_ram_admits(host_ram_floor_from(value, || panic!("disabled floor queried total RAM")), || panic!("disabled floor queried available RAM")));
        }
        let floor = host_ram_floor_from(Some(" 768 "), || panic!("fixed floor queried total RAM"));
        assert_eq!(floor, 768);
        assert!(!host_ram_admits(floor, || Some((768 << 20) - 1)));
        assert!(host_ram_admits(floor, || Some(768 << 20)));
        assert!(host_ram_admits(floor, || None));
    }

    #[test]
    fn adaptive_physical_ram_floor_scales_and_preserves_admission_boundaries() {
        use super::{host_ram_admits, host_ram_floor_from};
        for (total, expected) in [(None, 768), (Some(4 << 30), 768), (Some(8 << 30), 1024), (Some(16 << 30), 2048), (Some(32 << 30), 4096), (Some(64 << 30), 4096)] {
            let floor = host_ram_floor_from(Some(" auto "), || total);
            assert_eq!(floor, expected);
            assert!(!host_ram_admits(floor, || Some((floor << 20) - 1)));
            assert!(host_ram_admits(floor, || Some(floor << 20)));
            assert!(host_ram_admits(floor, || None));
        }
        assert_eq!(host_ram_floor_from(Some("18446744073709551615"), || panic!("fixed floor queried total RAM")), 1 << 26);
    }

    /// Joined runs hold every piece of the runs given, once, and no other.
    #[test]
    fn piece_runs_join_without_losing_or_adding_pieces() {
        let run = |first: u32, pieces: u32| CardSpan {
            from: first * 65536,
            to: (first + pieces) * 65536,
            first,
            pieces,
            skew: 7,
            mark: u32::MAX,
        };
        let runs = vec![run(40, 1), run(3, 2), run(4, 1), run(5, 3), run(40, 1), run(9, 1), run(41, 2), run(100, 1)];
        let mut wanted: Vec<u32> = runs.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let joined = joined_piece_runs(runs);
        let got: Vec<u32> = joined.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        assert_eq!(got, wanted);
        assert_eq!(joined.iter().map(|r| (r.first, r.pieces)).collect::<Vec<_>>(), [(3, 5), (9, 1), (40, 3), (100, 1)]);
        assert!(joined.iter().all(|r| r.skew == 7));
        assert!(joined_piece_runs(Vec::new()).is_empty());
    }

    /// The offsets the compare's shader takes for a piece (`CARD_COMPARE`
    /// in host.rs), before it widens them to 16 bytes.
    fn shader_piece(span: &CardSpan, i: u32) -> (u32, u32) {
        let piece = span.first + i;
        let lo = piece * 65536;
        let lo = if lo > span.skew { lo - span.skew } else { 0 };
        let hi = (piece + 1) * 65536 - span.skew;
        (lo.max(span.from), hi.min(span.to))
    }

    /// The pieces of a span cover it without gaps, and the shader's
    /// arithmetic names the same bytes as ours.
    #[test]
    fn the_shader_and_the_merge_cut_the_same_pieces() {
        for start in [0usize, 4096, PIECE - 16, PIECE, 3 * PIECE + 0x1f00, 0xd_b790_df00] {
            let len = 5 * PIECE + 4096;
            for (from, to) in [(0, len), (0, 1), (16, PIECE), (PIECE - 4, PIECE + 4), (2 * PIECE, len), (12345, 4 * PIECE + 7)] {
                let span = card_span_of(start, from, to);
                let mut at = from;
                for i in 0..span.pieces {
                    let (lo, hi) = card_piece_of(start, len, &span, i);
                    assert_eq!(lo, at, "{start:#x} {from} {to} piece {i}");
                    assert!(hi > lo && hi - lo <= PIECE);
                    assert_eq!(shader_piece(&span, i), (lo as u32, hi as u32), "{start:#x} {from} {to} piece {i}");
                    at = hi;
                }
                assert_eq!(at, to, "{start:#x} {from} {to}");
            }
        }
    }

    /// Changed ranges are joined where they overlap or touch, and only there.
    /// What is fetched of a piece to hash it is what the shader hashes.
    #[test]
    fn a_piece_is_hashed_here_as_on_the_card() {
        for start in [0usize, 0x10_0000, 0xd_5edb_c780, 0x12_3456_7008] {
            for size in [1usize << 16, 5 << 16, 0x20_0000] {
                let span = card_span_of(start, 0, size);
                for i in 0..span.pieces {
                    // As `CARD_COMPARE` has it.
                    let (piece, skew, size) = (span.first + i, span.skew, size as u32);
                    let lo = (piece * 65536).saturating_sub(skew);
                    let hi = ((piece + 1) * 65536 - skew).min(size);
                    let shader = (lo & !15, (hi + 15) & !15);
                    let here = card_hashed_of(start, size as usize, piece as usize);
                    assert_eq!((here.0 as u32, here.1 as u32), shader, "start {start:#x} size {size:#x} piece {piece}");
                }
            }
        }
    }

    #[test]
    fn ranges_join_where_they_touch() {
        assert_eq!(joined(vec![(8, 12), (0, 4), (4, 6), (10, 20), (30, 31)]), [(0, 6), (8, 20), (30, 31)]);
        assert!(joined(Vec::new()).is_empty());
    }

    #[test]
    fn in_place_range_union_matches_reference_and_reuses_allocation() {
        for input in [vec![], vec![(4, 4)], vec![(8, 12), (0, 4), (4, 6), (10, 20), (30, 31), (8, 9)], vec![(usize::MAX - 1, usize::MAX), (0, 0)]] {
            let mut input = input;
            input.reserve(32);
            let expected = super::join_policy(input.clone(), false);
            let ptr = input.as_ptr();
            let result = super::join_policy(input, true);
            assert_eq!(result, expected);
            assert_eq!(result.as_ptr(), ptr);
        }
    }
}
