//! Asks that stand across submissions: `ask_once_standing`, the handles of
//! carried asks (`carry_ask`, `carry_use`, `carry_end`) and `Alongside`.
//! Runs on the submit thread; the handle is shared with the early-ask thread.
//! Guards rule 1 (one ask answers several submissions only while nothing was
//! written in between). Neighbours: `asking`, `noted_writes`.

use super::*;

/// Handles of [`ask_once_standing`]'s askings.
pub(super) static STANDING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

thread_local! {
    /// This thread prepares a submission beside others ([`alongside`]): its
    /// `ask_once` and `ask_once_end` are about an asking of its own that
    /// stands beside the others', not the journal's one.
    pub(super) static ALONGSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The handle of the asking this thread's `ask_once` made, 0 if none.
    pub(super) static MINE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Puts a thread in the mode of [`alongside`] until dropped.
pub(crate) struct Alongside(pub(super) ());

/// With `VICTORY_PREP_WORKERS` above 1 (`crate::host::prep`), for the thread
/// that prepares one submission: until the guard is dropped, `ask_once` makes
/// an asking that stands beside the other submissions' (and so is not the
/// journal's one, which the others would end), `ask_once_end` ends the
/// thread's own, and `wrote` moves only its own number. Else these are as
/// they always were.
pub(crate) fn alongside() -> Alongside {
    ALONGSIDE.set(true);
    Alongside(())
}

impl Drop for Alongside {
    fn drop(&mut self) {
        end_standing(MINE.replace(0));
        ALONGSIDE.set(false);
    }
}

/// [`ask_once`] for a submission that is prepared beside others
/// ([`alongside`]): asks about `ranges` as `ask_once` does, and lets the asking
/// stand beside those of the other submissions being prepared until
/// [`ask_once_end`]. The thread's earlier asking, if it has one, is
/// replaced.
///
/// What differs from `ask_once`: the journal's one standing asking (its
/// ranges and its number) is not touched, so another submission's stays; and
/// the asking is answered under a number of its own ([`Journal::holder`]).
/// One shared number would not do. Ask A's ranges under number 5, then B's
/// under number 9, and a page of A's that the title wrote between the two is
/// in nobody's notes (B did not ask about it, and A's asking was before the
/// write). Answered for under 9, a copy of it is stamped 9, as new as B's
/// asking, which it is not an answer to: a later asking that finds the page
/// written notes it under a number above 9, but one that came between
/// (another submission's, at 7) would be taken as before the copy and the
/// page not copied again. Under A's own number, 5, the copy is stamped as old
/// as the asking that was made about it.
///
/// Which thread: the one that prepares the submission. Ranges are asked
/// under [`Asking::hold_all`], as `ask_once` does, so two submissions' askings
/// do not interleave in the kernel's bits.
pub(super) fn ask_once_standing(ranges: &[(usize, usize)]) {
    end_standing(MINE.replace(0));
    MINE.set(standing_in(ranges));
}

/// [`ask_once_standing`] without the thread's mode: the handle of the
/// asking that stands, 0 if nothing was asked.
pub(super) fn standing_in(ranges: &[(usize, usize)]) -> u64 {
    let joined;
    let ranges = if tight().is_some() {
        joined = tight_ranges(ranges);
        &joined[..]
    } else {
        ranges
    };
    let _all = Asking::hold_all();
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    // The first part, as `ask_ahead_held` does it: runs of ranges close
    // together, one kernel asking each.
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1 && !published(r.0, r.1) && !refused_as_view(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    if pieces.len() >= 2 {
        pieces.sort_unstable();
        let (gap, tight) = join_gap();
        let mut i = 0;
        while i < pieces.len() {
            let first = pieces[i].0;
            let mut last = pieces[i].1;
            let mut k = i + 1;
            while k < pieces.len()
                && joins(last, pieces[k].0, gap, tight)
                && last.max(pieces[k].1) - first <= AHEAD_MAX
            {
                last = last.max(pieces[k].1);
                k += 1;
            }
            ask_run(&pieces[i..k], &mut asked, &mut written);
            i = k;
        }
    }
    // The second part, as `ask_rest` does it: the ranges that lie alone.
    let mut known = Ahead::new();
    known.set(asked.clone());
    let before = asked.len();
    for &(start, end) in ranges {
        if start >= end || published(start, end) || refused_as_view(start, end) {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if !known.holds(first, last)
            && !asked[before..].iter().any(|&(a, b)| a <= first && last <= b)
            && let Some(pages) = kernel_written(first, last)
        {
            written.extend(pages);
            asked.push((first, last));
        }
    }
    note_hot(&written);
    if asked.is_empty() {
        return 0;
    }
    let handle = STANDING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut ahead = Ahead::new();
    ahead.set(asked);
    // The number is taken after the kernel's answers, as in `ask_rest`, and
    // the asking stands only once the pages are noted under it.
    if port_journal() {
        let number = note_shared(&written);
        journal_mut().standings.push(Standing { handle, number, ahead });
        return handle;
    }
    let mut j = journal_mut();
    let number = next_asking();
    for (page, parts) in written {
        j.notes.note(page, parts, number);
    }
    j.standings.push(Standing { handle, number, ahead });
    handle
}

/// The asking of `handle` stands no longer; the others' stay.
pub(super) fn end_standing(handle: u64) {
    if handle == 0 {
        return;
    }
    if port_journal() && !journal().standings.iter().any(|s| s.handle == handle) {
        PORT7.skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    journal_mut().standings.retain(|s| s.handle != handle);
}

/// Standing askings made by [`carry_ask`] and not yet ended (0 or 1: the
/// submitting thread keeps one). While one stands, the places that tell of
/// title memory written without a fault the journal can hear ([`carry_told`])
/// note the pages, as [`wrote`] does.
pub(super) static CARRIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Raised when title memory is mapped, unmapped or remapped: a carried asking
/// made before that is not used again ([`carry_use`]).
pub(super) static CARRY_BREAKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// [`CARRY_BREAKS`] as it was before the carried asking was made.
pub(super) static CARRY_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `VICTORY_ASK_LINE` (`crate::host::ask_line`): [`ask_once`] for the ranges
/// of a submission and of the lists behind it in the line, made as an asking
/// that stands beside the journal's own ([`standing_in`], under a number of its
/// own) and that the caller keeps until it ends it ([`carry_end`]), so that the
/// next submission, whose lists were all in the line before this asking began,
/// is answered from the journal ([`carry_use`]) and asks the kernel nothing.
/// Returns the asking's handle, 0 if the kernel was asked about nothing.
///
/// Why a later submission may use it: the title wrote what a list reads before
/// it submitted the list, and may not write it again until it is told the list
/// has run, so every write that submission needs is behind this asking; what is
/// written after it is for lists submitted later, which are not covered and
/// ask the kernel as before, or lies in a page the title shares with other
/// data, which a later asking finds still marked (nothing here resets a bit
/// after the one asking). The number the answers are given under stays that of
/// the asking, never newer, so a copy taken on them is stamped as old as the
/// asking that was made: a page noted after it is taken again, never missed.
pub(crate) fn carry_ask(ranges: &[(usize, usize)]) -> u64 {
    ask_once_end();
    let at = CARRY_BREAKS.load(std::sync::atomic::Ordering::Acquire);
    let handle = standing_in(ranges);
    if handle == 0 {
        return 0;
    }
    CARRY_AT.store(at, std::sync::atomic::Ordering::Release);
    CARRIES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    carry_use(handle);
    handle
}

/// The submission about to be prepared is answered by the carried asking
/// `handle`: the journal's one asking is set to what that asking holds, under
/// its number, as after an [`ask_once`], and ends with [`ask_once_end`] as
/// that does. False if the asking is gone or title memory was mapped or
/// unmapped since it was made: then the caller asks anew.
pub(crate) fn carry_use(handle: u64) -> bool {
    if CARRY_BREAKS.load(std::sync::atomic::Ordering::Acquire) != CARRY_AT.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let mut j = journal_mut();
    let Some(s) = j.standings.iter().find(|s| s.handle == handle) else {
        return false;
    };
    let (number, ranges) = (s.number, s.ahead.ranges().to_vec());
    j.ahead.set(ranges);
    j.ahead_asked = number;
    j.kept = true;
    true
}

/// The carried asking `handle` stands no longer.
pub(crate) fn carry_end(handle: u64) {
    if handle == 0 {
        return;
    }
    end_standing(handle);
    CARRIES.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
}

/// Title memory `[at, at + len)` is about to be written, or was, by someone
/// the kernel's bits would tell of at the next asking, which a carried asking
/// leaves out: its pages are noted written, as [`wrote`] notes ours, under a
/// number above the carried asking's. A copy taken on the carried asking's
/// answers is stamped with that older number, so it takes these pages again.
pub(super) fn carry_told(at: usize, len: usize) {
    if len == 0 || CARRIES.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return;
    }
    let mut j = journal_mut();
    if j.standings.is_empty() {
        return;
    }
    let now = next_asking();
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.notes.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.notes.note(other / PAGE, WHOLE, now);
        }
    }
}

/// Title memory was mapped, unmapped or remapped: no carried asking made
/// before now is used again.
pub(super) fn carry_break() {
    CARRY_BREAKS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}
