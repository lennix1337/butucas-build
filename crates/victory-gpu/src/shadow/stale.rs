//! Which pages of a copy are stale against the write watch, and how a
//! landing is cut into parts (`by_parts`).
//! Runs on the submit thread and the relay. Guards rule 1: title writes seen
//! by the watch up to the submission are brought into the copy.
//! Neighbours: `crate::watch`, `update`, `under_writes`.

use super::*;

/// The pages of `[a, e)` (title addresses, `a < e`) that a copy whose
/// first page is `base` must take from title memory before it holds the
/// title's bytes: those it never took (`copied` 0), whether or not the
/// title wrote them since tracking began, and those `written` (as
/// `crate::watch::writes` gives it, by page in order) shows written after
/// the copy took them. As [`Shadow::copy_stale`] decides it.
///
/// [`Shadow::stale_under_writes`] and [`Shadow::merge_under_writes`] looked
/// at `written` alone, so a page of a range shaders may be writing that the
/// copy never took, and the title had not written lately, was neither
/// merged nor a reason to settle; the refresh leaves such ranges alone, and
/// shaders read zeros there (fxceless/victory-fork#206: missing geometry
/// with `VICTORY_LATE_WAIT`/`VICTORY_RELAY`).
pub(super) fn stale_pages_in(base: usize, copied: &[u64], a: usize, e: usize, written: &[(usize, u64)]) -> Vec<usize> {
    stale_pages_iter(base, copied, a, e, written).collect()
}

/// The journal gives one note per page, in ascending page order. Both the
/// copied stamps and notes are ordered: seek once, then merge in one pass,
/// including unnoted zero stamps. No repeated binary search per copied page.
/// Boolean callers can stop at the first stale page without allocating.
pub(super) fn stale_pages_iter<'a>(base: usize, copied: &'a [u64], a: usize, e: usize, written: &'a [(usize, u64)]) -> impl Iterator<Item = usize> + 'a {
    let from = (a / PAGE).saturating_sub(base).min(copied.len());
    let to = e.div_ceil(PAGE).saturating_sub(base).min(copied.len());
    let from = from.min(to);
    let mut notes = &written[written.partition_point(|&(page, _)| page < base + from)..];
    copied[from..to].iter().enumerate().filter_map(move |(i, &at)| {
        let page = base + from + i;
        let write = match notes.first() {
            Some(&(p, w)) if p == page => { notes = &notes[1..]; w }
            _ => 0,
        };
        (at == 0 || write > at).then_some(page)
    })
}

// `VICTORY_WATCH_SCAN_REUSE=1`: reusable answer storage, never a new
// source of journal authority.
thread_local! {
    pub(super) static WATCH_ANSWER: std::cell::RefCell<Vec<(usize, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Move scratch out of TLS while asking/copying: reentrant work gets its
/// own vector rather than borrowing a RefCell across a fault or callback.
/// A rare large range does not pin an unbounded answer on each worker.
pub(super) struct WatchAnswer {
    pub(super) pages: Vec<(usize, u64)>,
    pub(super) reuse: bool,
}

impl WatchAnswer {
    pub(super) fn new() -> Self {
        Self::with_reuse(crate::watch::scan_reuse())
    }

    fn with_reuse(reuse: bool) -> Self {
        let pages = if reuse { WATCH_ANSWER.with(|s| std::mem::take(&mut *s.borrow_mut())) } else { Vec::new() };
        Self { pages, reuse }
    }
}

impl Drop for WatchAnswer {
    fn drop(&mut self) {
        if self.reuse && self.pages.capacity() <= (2 * 1024 * 1024) / std::mem::size_of::<(usize, u64)>() {
            self.pages.clear();
            let _ = WATCH_ANSWER.try_with(|s| {
                let mut s = s.borrow_mut();
                if s.capacity() < self.pages.capacity() {
                    std::mem::swap(&mut *s, &mut self.pages);
                }
            });
        }
    }
}

/// A never-taken page is stale even if the journal has no note for it.
/// Upstream's note-only predicate is insufficient for this fork.
pub(super) fn never_taken(base: usize, copied: &[u64], a: usize, e: usize) -> bool {
    let first = (a / PAGE).saturating_sub(base);
    let last = e.div_ceil(PAGE).saturating_sub(base).min(copied.len());
    first < last && copied[first..last].contains(&0)
}

pub(super) fn stale_note(base: usize, copied: &[u64], page: usize, write: u64) -> bool {
    page.checked_sub(base).and_then(|i| copied.get(i)).is_some_and(|&at| at == 0 || write > at)
}

pub(super) struct RangedStale {
    pub(super) runs: Vec<(usize, usize, bool)>,
    pub(super) again_at: Vec<(usize, u64)>,
}

/// Exact sparse equivalent of the full page walk when a nonzero ranged
/// stamp covers the entire requested span and no pages are skipped.
/// Every unnoted page has taken >= ranged > 0, so it cannot be stale.
/// Notes are unique, in page order, and clipped to the span by the journal.
/// The caller still holds the copied lock; partial edges and leave_out keep
/// their prior page stamps exactly as the dense walk does.
pub(super) fn ranged_stale(
    span: std::ops::Range<usize>,
    copy: std::ops::Range<usize>,
    copied: &mut [u64],
    now: u64,
    ranged: u64,
    written: &[(usize, u64)],
    leave_out: bool,
) -> RangedStale {
    debug_assert!(
        ranged > 0 && copy.start <= span.start && span.end <= copy.end && span.start < span.end
    );
    debug_assert!(written.windows(2).all(|w| w[0].0 < w[1].0));
    let base = copy.start / PAGE;
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    let mut again_at = Vec::new();
    for &(page, write) in written {
        let at = &mut copied[page - base];
        let taken = (*at).max(ranged);
        if write <= taken {
            continue;
        }
        let (a, b) = (page * PAGE, (page + 1) * PAGE);
        debug_assert!(a < span.end && b > span.start);
        if a.max(copy.start) >= span.start && b.min(copy.end) <= span.end && !leave_out {
            *at = now;
        }
        again_at.push((page, taken));
        let (a, b) = (a.max(span.start), b.min(span.end));
        match runs.last_mut() {
            Some((_, end, true)) if *end == a => *end = b,
            _ => runs.push((a, b, true)),
        }
    }
    RangedStale { runs, again_at }
}

/// `runs` (from, to, whether the copy held it before), cut in those of pages
/// held before (`pages`: page number and asking, in order) to the parts of
/// each page that were written since (`parts`: a bit for each 4 KiB).
pub(super) fn by_parts(runs: Vec<(usize, usize, bool)>, pages: &[(usize, u64)], parts: &[u16]) -> Vec<(usize, usize, bool)> {
    // VICTORY_REFRESH_MASK_RUNS=1: visit contiguous mask runs rather than
    // each 4 KiB part. The journal, clipped edges and uploaded bytes agree.
    if crate::toggled_off!("VICTORY_REFRESH_MASK_RUNS") {
        by_parts_with::<true>(runs, pages, parts)
    } else {
        by_parts_with::<false>(runs, pages, parts)
    }
}

fn by_parts_with<const MASK_RUNS: bool>(
    runs: Vec<(usize, usize, bool)>,
    pages: &[(usize, u64)],
    parts: &[u16],
) -> Vec<(usize, usize, bool)> {
    const PART: usize = PAGE / 16;
    if parts.iter().all(|&p| p == u16::MAX) {
        return runs;
    }
    let mut out: Vec<(usize, usize, bool)> = Vec::with_capacity(runs.len() + pages.len());
    let mut pages = pages.iter().zip(parts).peekable();
    for (from, to, known) in runs {
        if !known {
            out.push((from, to, known));
            continue;
        }
        while let Some((&(page, _), &parts)) = pages.next_if(|((page, _), _)| page * PAGE < to) {
            let page = page * PAGE;
            let mut append = |first: usize, end: usize| {
                let (a, b) = ((page + first * PART).max(from), (page + end * PART).min(to));
                if a >= b {
                    return;
                }
                match out.last_mut() {
                    Some((_, end, true)) if *end == a => *end = b,
                    _ => out.push((a, b, true)),
                }
            };
            if MASK_RUNS && parts == u16::MAX {
                append(0, 16);
            } else if MASK_RUNS && (parts ^ (parts << 1)).count_ones() <= 8 {
                // Dense, alternating masks are cheaper with the fixed walk.
                // Widen before shifting: a full page, or a run extending
                // to bit 15, can consume all 16 bits.
                let mut bits = u32::from(parts);
                while bits != 0 {
                    let first = bits.trailing_zeros();
                    let end = first + (bits >> first).trailing_ones();
                    append(first as usize, end as usize);
                    bits &= u32::MAX << end;
                }
            } else {
                for k in (0..16).filter(|k| parts >> k & 1 != 0) {
                    append(k, k + 1);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod landing_tests {
    use super::{KERNEL_PAGE, Shadow};

    /// A page that only a landing wrote is not sent up again; one the title
    /// wrote too is, and so is every page no landing was noted in.
    #[test]
    fn what_a_landing_wrote_is_not_sent_up_again() {
        const PAGES: usize = 6;
        let room = vec![7u8; (PAGES + 1) * KERNEL_PAGE];
        let title = room.as_ptr() as usize;
        let title = title.next_multiple_of(KERNEL_PAGE);
        let mut side = vec![7u8; PAGES * KERNEL_PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        let write = |page: usize| {
            // SAFETY: in `room`.
            unsafe { ((title + page * KERNEL_PAGE + 9) as *mut u8).write_volatile(8) }
        };
        let page = |from: usize, to: usize| (title + from * KERNEL_PAGE, title + to * KERNEL_PAGE);
        copy.note_landing(KERNEL_PAGE, 4 * KERNEL_PAGE);
        // Page 2: the title's too.
        write(2);
        let (from, to) = page(0, 6);
        copy.take_landed(from, to);
        let mut dirty = copy.take_dirty();
        dirty.sort_unstable();
        let part = |a: usize, b: usize| (a * KERNEL_PAGE, b * KERNEL_PAGE);
        assert_eq!(super::joined(dirty), [part(0, 1), part(2, 3), part(4, 6)]);
        assert_eq!(side[2 * KERNEL_PAGE + 9], 8);
        // Looked at: from here on as any other.
        let (from, to) = page(1, 2);
        copy.take_landed(from, to);
        assert_eq!(copy.take_dirty(), [part(1, 2)]);
        // In part: looked at again when the rest is.
        copy.note_landing(3 * KERNEL_PAGE, 3 * KERNEL_PAGE + 1);
        let (from, to) = page(3, 4);
        copy.take_landed(from, from + 100);
        copy.take_landed(from, to);
        assert_eq!(copy.take_dirty(), []);
        drop(room);
    }
}

#[cfg(test)]
mod parts_tests {
    use super::{PAGE, by_parts, by_parts_with, probes_equal};

    #[test]
    fn one_differing_probe_proves_a_change() {
        let title = [[1u8; 16], [2u8; 16], [3u8; 16]];
        let mut held = title;
        assert!(probes_equal(&title, &held));
        held[2][15] ^= 1;
        assert!(!probes_equal(&title, &held));
    }

    #[test]
    fn runs_are_cut_to_the_parts_written() {
        const P: usize = PAGE / 16;
        let at = |page: usize, part: usize| page * PAGE + part * P;
        // Pages 10 and 11 again (from the middle of 10's part 1 on), 12
        // never taken, 14 again.
        let runs = vec![
            (at(10, 1) + 100, at(12, 0), true),
            (at(12, 0), at(13, 0), false),
            (at(14, 0), at(14, 9) + 7, true),
        ];
        let pages = [(10, 5), (11, 5), (14, 6)];
        assert_eq!(by_parts(runs.clone(), &pages, &[u16::MAX; 3]), runs);
        assert_eq!(
            by_parts(runs, &pages, &[0b1000_0000_0000_0011, 0b11, 0b10_0000_0000]),
            [
                (at(10, 1) + 100, at(10, 2), true),
                (at(10, 15), at(11, 2), true),
                (at(12, 0), at(13, 0), false),
                (at(14, 9), at(14, 9) + 7, true),
            ]
        );
    }

    #[test]
    fn mask_runs_match_all_bit_patterns_and_partial_edges() {
        let p = PAGE / 16;
        let pages = [(10, 5), (11, 12), (12, 17), (15, 19)];
        for bits in 0..=u16::MAX {
            let masks = [u16::MAX, bits, u16::MAX, !bits];
            let runs = vec![
                (10 * PAGE + 13 * p + 1, 13 * PAGE - p - 1, true),
                (13 * PAGE + 3, 14 * PAGE, false),
                (15 * PAGE + 1, 16 * PAGE - 3, true),
            ];
            assert_eq!(
                by_parts_with::<true>(runs.clone(), &pages, &masks),
                by_parts_with::<false>(runs, &pages, &masks),
                "mask {bits:016b}",
            );
        }
    }
}

#[cfg(test)]
mod stale_tests {
    use super::*;

    #[test]
    fn ranged_sparse_matches_dense_planner() {
        let base = 17;
        let copy = base * PAGE + 7..(base + 80) * PAGE - 11;
        // Exercise partial edges, old/current/newer page stamps, zero
        // stamps covered by the range, absent notes, and sparse runs.
        for seed in 0..128usize {
            let from = copy.start + (seed % 7) * (PAGE / 2);
            let to = copy.end - (seed % 11) * (PAGE / 3);
            let ranged = 9;
            let now = 31;
            let initial: Vec<u64> = (0..80).map(|i| ((i * 13 + seed * 7) % 23) as u64).collect();
            let notes: Vec<_> = (from / PAGE..to.div_ceil(PAGE))
                .filter(|p| (p * 7 + seed) % 5 != 0)
                .map(|p| (p, ((p * 11 + seed * 3) % 37) as u64))
                .collect();
            for leave_out in [false, true] {
                let mut expected = initial.clone();
                let mut runs: Vec<(usize, usize, bool)> = Vec::new();
                let mut again = Vec::new();
                for p in from / PAGE..to.div_ceil(PAGE) {
                    let w = notes.iter().find(|n| n.0 == p).map_or(0, |n| n.1);
                    let taken = expected[p - base].max(ranged);
                    if w <= taken {
                        continue;
                    }
                    again.push((p, taken));
                    if (p * PAGE).max(copy.start) >= from
                        && ((p + 1) * PAGE).min(copy.end) <= to
                        && !leave_out
                    {
                        expected[p - base] = now;
                    }
                    let (a, b) = ((p * PAGE).max(from), ((p + 1) * PAGE).min(to));
                    if let Some((_, end, _)) = runs.last_mut().filter(|r| r.1 == a) {
                        *end = b;
                    } else {
                        runs.push((a, b, true));
                    }
                }
                // The range certificate also permits pruning every note at
                // or below the range stamp, without changing the plan.
                let pruned: Vec<_> = notes.iter().copied().filter(|n| n.1 > ranged).collect();
                let mut actual = initial.clone();
                let plan = ranged_stale(
                    from..to,
                    copy.clone(),
                    &mut actual,
                    now,
                    ranged,
                    &pruned,
                    leave_out,
                );
                assert_eq!(plan.runs, runs, "seed {seed}");
                assert_eq!(plan.again_at, again, "seed {seed}");
                assert_eq!(actual, expected, "seed {seed}");
            }
        }
    }

    #[test]
    fn pages_never_taken_are_stale_written_or_not() {
        let base = 0x100;
        let copied = [5, 0, 5, 5];
        let at = |page: usize| page * PAGE;
        // Page 0x101 was never taken; page 0x102 was written after it was
        // taken, page 0x103 before.
        let written = [(0x102, 6), (0x103, 4)];
        assert_eq!(stale_pages_in(base, &copied, at(0x100), at(0x104), &written), [0x101, 0x102]);
        // Part of a page counts as the page; pages outside the copy do not.
        assert_eq!(stale_pages_in(base, &copied, at(0x101) + 8, at(0x101) + 16, &[]), [0x101]);
        assert!(stale_pages_in(base, &copied, at(0x104), at(0x106), &[(0x104, 9)]).is_empty());
    }

    #[test]
    fn stale_note_merge_matches_original_binary_search() {
        let base = 17;
        for seed in 0..128usize {
            let copied: Vec<u64> = (0..33).map(|i| ((i * 13 + seed * 7) % 19) as u64).collect();
            let notes: Vec<_> = (9..58).filter(|p| (p * 7 + seed) % 5 != 0)
                .map(|p| (p, ((p * 11 + seed * 3) % 31) as u64)).collect();
            for a in (14 * PAGE..54 * PAGE).step_by(PAGE / 2) {
                for e in (a..56 * PAGE).step_by(PAGE + 3) {
                    let expected: Vec<_> = (a / PAGE..e.div_ceil(PAGE)).filter(|&p| p >= base)
                        .filter(|&p| match copied.get(p - base) {
                            None => false,
                            Some(0) => true,
                            Some(&at) => notes.binary_search_by_key(&p, |&(q, _)| q).is_ok_and(|i| notes[i].1 > at),
                        }).collect();
                    assert_eq!(stale_pages_in(base, &copied, a, e, &notes), expected);
                    assert_eq!(stale_pages_iter(base, &copied, a, e, &notes).next(), expected.first().copied());
                }
            }
        }
    }

    #[test]
    fn stale_boolean_preserves_unnoted_and_partial_pages() {
        let base = 17;
        let notes = [(16, 9), (18, 5), (20, 8), (21, 7), (24, 10)];
        for copied in [[0, 7, 2, 7, 7], [7, 7, 7, 7, 7], [7, 7, 7, 0, 7]] {
            for first in 15 * PAGE..25 * PAGE {
                if first % (PAGE / 2) != 7 { continue; }
                for last in (first + 1..26 * PAGE).step_by(PAGE / 2) {
                    let want = !stale_pages_in(base, &copied, first, last, &notes).is_empty();
                    let actual = never_taken(base, &copied, first, last) || notes.iter().any(|&(p, w)| {
                        first / PAGE <= p && p < last.div_ceil(PAGE) && stale_note(base, &copied, p, w)
                    });
                    assert_eq!(actual, want, "{first}..{last}");
                }
            }
        }
    }
}

#[cfg(test)]
mod under_watch_reuse_tests {
    use super::{WatchAnswer, WATCH_ANSWER};

    #[test]
    fn owned_answers_are_independent_and_recycle_only_empty_storage() {
        std::thread::spawn(|| {
            let mut first = WatchAnswer::with_reuse(true);
            first.pages.reserve(64);
            first.pages.extend([(4, 7), (9, 11)]);
            let original = first.pages.as_ptr();
            let mut second = WatchAnswer::with_reuse(true);
            assert!(second.pages.is_empty());
            second.pages.push((1, 99));
            assert_eq!(first.pages, [(4, 7), (9, 11)]);
            drop(second);
            drop(first);
            let off = WatchAnswer::with_reuse(false);
            assert!(off.pages.is_empty());
            drop(off);
            let mut reused = WatchAnswer::with_reuse(true);
            assert!(reused.pages.is_empty());
            assert_eq!(reused.pages.as_ptr(), original);
            // A failed asking also drops its private buffer: partial answers
            // cannot leak to a later asking, including a different range.
            reused.pages.push((123, 456));
            drop(reused);
            let again = WatchAnswer::with_reuse(true);
            assert!(again.pages.is_empty());
            assert_eq!(again.pages.as_ptr(), original);
            drop(again);
            assert!(WATCH_ANSWER.with(|v| v.borrow().is_empty()));
        }).join().unwrap();
    }

    #[test]
    fn oversized_answer_is_not_retained() {
        std::thread::spawn(|| {
            let mut answer = WatchAnswer::with_reuse(true);
            answer.pages.reserve_exact(2 * 1024 * 1024 / std::mem::size_of::<(usize, u64)>() + 1);
            drop(answer);
            assert_eq!(WATCH_ANSWER.with(|v| v.borrow().capacity()), 0);
        }).join().unwrap();
    }
}
