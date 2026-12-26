//! Reading the journal: `wrote`, `wrote_by`, `written_ranges`, `asked*`,
//! `writes*` and `nothing_new` that say which pages changed after a floor.
//! Called from the submit thread and the shadow refresh paths. Guards rule 1:
//! a copy is refreshed from title memory only for pages the journal says
//! changed. Neighbours: `journal`, `asking`, `crate::shadow::update`.

use super::*;

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    wrote_by(at, len, 0);
}

/// [`wrote`], through the copy with the id `by` ([`crate::fresh::own`]).
pub(crate) fn wrote_by(at: usize, len: usize, by: u64) {
    // (Told after the bytes are in: the heap's statements name these pages like the title's own.)
    crate::heapfeed::layer_wrote(at, len);
    crate::fresh::own(&[(at, at + len)], by);
    // (An event of the dirty epochs whether or not an asking stands: the bytes
    // are in, and a copy certified clean before now is not.)
    if crate::dirty::armed() {
        crate::dirty::event_span(at, len);
        for (_, others) in elsewhere(at, len) {
            for other in others {
                crate::dirty::event_span(other, BLOCK);
            }
        }
    }
    // Renderer port #7: with no asking standing there is nothing to note,
    // which is seen shared. (Standing, its number moves: alone, as before.)
    // (Askings that stand beside each other, `ask_once_standing`, count as
    // standing too: the pages are noted whole under a number above theirs,
    // so their answers hold the write as newer than any copy they were the
    // basis of.)
    if port_journal() && (len == 0 || {
        let j = journal();
        !j.kept && j.standings.is_empty()
    }) {
        PORT7.skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    let mut j = journal_mut();
    if (!j.kept && j.standings.is_empty()) || len == 0 {
        return;
    }
    let now = next_asking();
    // What is copied from now on counts as copied after these writes (fork
    // PR 410): answers older than the writes in them made every refresh
    // until the next asking copy the pages again. (With askings beside each
    // other, only the writer's own: another's number stays under the notes
    // of these pages, which then count as written after anything copied on
    // its answers.)
    let mine = MINE.get();
    if j.kept && !ALONGSIDE.get() {
        j.ahead_asked = now;
    }
    if let Some(own) = j.standings.iter_mut().find(|s| s.handle == mine && mine != 0) {
        own.number = now;
    }
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.notes.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.notes.note(other / PAGE, WHOLE, now);
        }
    }
}

/// The pages a write of ours at `[at, at + len)` leaves other than any host
/// copy took them, as (from, to) title addresses on page lines, unjoined: the
/// range widened to whole pages, then one page for each address
/// [`elsewhere`] gives. These are the pages [`wrote`] notes in the journal and
/// the two must name the same ones. It is not `wrote`'s return value because
/// `wrote` returns at once when no asking stands, while the caller must take
/// these pages off its own list either way, and needs them before the copy is
/// done. Empty for `len == 0`.
pub(crate) fn written_ranges(at: usize, len: usize) -> Vec<(usize, usize)> {
    if len == 0 {
        return Vec::new();
    }
    let end = at.saturating_add(len);
    let mut ranges = vec![(at / PAGE * PAGE, end.div_ceil(PAGE) * PAGE)];
    for (_, others) in elsewhere(at, len) {
        for other in others {
            let from = other / PAGE * PAGE;
            ranges.push((from, from + PAGE));
        }
    }
    ranges
}

/// The blocks of `[at, at + len)` whose pages the title shows at other
/// addresses too, and there.
pub(crate) fn elsewhere_of(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    elsewhere(at, len)
}

pub(super) fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() || len == 0 {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere(at / BLOCK * BLOCK, at.saturating_add(len))
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`]. Adds what was
/// asked to `asked` and the pages found written to `written`.
pub(super) fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, asked, written);
    ask_run(b, asked, written);
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked.
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    j.holder(first, last).map(|number| (number, j.notes.range(first, last)))
}

/// Same ahead coverage as `asked`, but a pure predicate over the actual
/// journal entries instead of a temporary ordered snapshot.
pub(crate) fn asked_any(start: usize, end: usize, pred: impl FnMut(usize, u64) -> bool) -> Option<bool> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    j.holder(first, last).map(|_| j.notes.any(first, last, pred))
}

/// `VICTORY_WATCH_SCAN_REUSE=1` (off, fixed for the run): no intermediate
/// piece vector, boolean-only queries and bounded caller-owned answers.
pub(crate) fn scan_reuse() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WATCH_SCAN_REUSE").is_some_and(|v| v == "1"))
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is not write-watched (nor,
/// with `guarded`, view memory, which is then guarded).
/// Diagnostics: nanoseconds of [`writes`] (all threads) in what it does: holding its
/// range, the kernel's answer, the guards, noting in the journal, and in all; how many
/// calls; those that were answered from the journal's earlier asking.
#[cfg(feature = "diagnostics")]
pub(super) static WR: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

#[cfg(feature = "diagnostics")]
pub(super) fn wr(i: usize, since: std::time::Instant) {
    WR[i].fetch_add(since.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// [`WR`], taken, for the frame line.
#[cfg(feature = "diagnostics")]
pub(crate) fn writes_line(frames: f64) {
    let n: Vec<f64> = WR.iter().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed) as f64).collect();
    tracing::info!(
        "write-watch questions per frame, all threads: {:.0} in {:.2} ms; holding the range {:.2} ms, the kernel {:.2} ms, the guards {:.2} ms, noting in the journal {:.2} ms; {:.0} answered at once",
        n[4] / frames,
        n[0] / 1e6 / frames,
        n[6] / 1e6 / frames,
        n[1] / 1e6 / frames,
        n[2] / 1e6 / frames,
        n[3] / 1e6 / frames,
        n[5] / frames,
    );
    tracing::info!(
        "the guards' question per frame, all threads: {:.0} in all; {:.2} ms asking whether the range is view memory, {:.2} ms looking at what is not clean, {:.2} ms asking Windows about holes, {:.2} ms getting the lock, {:.2} ms under it or in the port's way (protecting included)",
        n[7] / frames,
        n[8] / 1e6 / frames,
        n[9] / 1e6 / frames,
        n[10] / 1e6 / frames,
        n[11] / 1e6 / frames,
        n[12] / 1e6 / frames,
    );
}

#[track_caller]
pub(crate) fn writes(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    writes_above(start, end, guarded, 0)
}

/// The journal's notes of pages `[start, end)` as they stand, no asking made.
pub(crate) fn noted(start: usize, end: usize) -> Vec<(usize, u64)> {
    journal().notes.range(start / PAGE, end.div_ceil(PAGE))
}

/// [`writes`] with only the notes above `floor` in the answer (`VICTORY_ASK_PRUNE`):
/// the caller knows every page of the range it will look at was taken after
/// `floor`, so a note at or below it changes nothing there. Notes are made
/// as before; 0 answers as [`writes`] always did.
#[track_caller]
pub(crate) fn writes_above(start: usize, end: usize, guarded: bool, floor: u64) -> Option<(u64, Vec<(usize, u64)>)> {
    let mut out = Vec::new();
    let now = writes_above_into(start, end, guarded, floor, &mut out)?;
    Some((now, out))
}

/// Caller-owned answer storage. No change to asking, guards, publication,
/// floor or locking; only the journal's answer allocation is reused.
#[track_caller]
pub(crate) fn writes_above_into(start: usize, end: usize, guarded: bool, floor: u64, out: &mut Vec<(usize, u64)>) -> Option<u64> {
    out.clear();
    #[cfg(feature = "diagnostics")]
    let whole = std::time::Instant::now();
    #[cfg(feature = "diagnostics")]
    WR[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _phase = crate::freeze::enter("write watch: asking (journal, kernel, guards)");
    let r = writes_in(start, end, guarded, floor, out);
    #[cfg(feature = "diagnostics")]
    crate::origin::watched(
        start,
        end.saturating_sub(start),
        whole.elapsed().as_nanos() as u64,
        r.map_or(0, |n| out.iter().filter(|p| p.1 == n).count() as u64 * PAGE as u64),
    );
    #[cfg(feature = "diagnostics")]
    wr(0, whole);
    r
}

#[track_caller]
pub(super) fn writes_in(start: usize, end: usize, guarded: bool, floor: u64, out: &mut Vec<(usize, u64)>) -> Option<u64> {
    // Guarding asks Windows about the pages and protects them: a lazy view
    // is none to it yet. (Not so a view in the books alone, which is
    // guarded there: [`use_soft_views`].)
    if guarded && soft().is_none() {
        materialize(start, end.saturating_sub(start));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // Asked ahead with the submission's other ranges: the journal has it.
    // (The standing number changes only with the journal held alone, so its
    // notes are all in: a part at a time will do.)
    let ahead = |j: &Journal, out: &mut Vec<(usize, u64)>| {
        let number = j.holder(first, last)?;
        j.notes.range_above_into(first, last, floor, out);
        Some(number)
    };
    // A fresh number and the notes of the range, its parts held meanwhile
    // (renderer port #7, switch or not: who notes shared takes its number
    // holding the parts it notes in).
    let fresh = |out: &mut Vec<(usize, u64)>| {
        let j = journal();
        let held = j.notes.hold(shards_of(first, last), false);
        let now = next_asking();
        held.range_above_into(first, last, floor, out);
        now
    };
    if let Some(known) = ahead(&journal(), out) {
        #[cfg(feature = "diagnostics")]
        WR[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Some(known);
    }
    // Read-only since an asking noted it: the bits first, then the journal.
    if guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        return Some(fresh(out));
    }
    // Renderer port #6: view memory, which the kernel would refuse, and the
    // caller does not ask the guards (textures, which then guard by a way of
    // their own): no kernel call, ~300 a frame (run guard-2).
    if !guarded && refused_as_view(start, end) {
        return None;
    }
    // Asked, and the answer noted, with the range held: nothing else asks
    // about any of it in between.
    #[cfg(feature = "diagnostics")]
    let holding = std::time::Instant::now();
    let _range = Asking::hold(first, last);
    #[cfg(feature = "diagnostics")]
    wr(6, holding);
    if let Some(known) = ahead(&journal(), out) {
        return Some(known);
    }
    let mut guards_asked = false;
    // (View memory read-only by our hand: the kernel would refuse. With
    // renderer port #6 also view memory known as such, [`VIEWS`].)
    let protected = guarded && light() && PROTECTED.any(first, last);
    let viewed = guarded && !protected && known_views(first, last);
    if viewed {
        PORT6.not_asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let refused = protected || viewed;
    #[cfg(feature = "diagnostics")]
    let kernel = std::time::Instant::now();
    let asked = if refused { None } else { kernel_written(first, last) };
    #[cfg(feature = "diagnostics")]
    wr(1, kernel);
    let pages = match asked {
        Some(pages) => pages,
        None => {
            guards_asked = true;
            if !guarded {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            #[cfg(feature = "diagnostics")]
            let under = std::time::Instant::now();
            let mut written = guard(first * PAGE, last * PAGE).map(|pages| pages.into_iter().map(|p| (p, WHOLE)).collect::<Vec<_>>());
            #[cfg(feature = "diagnostics")]
            wr(2, under);
            if written.is_none() && viewed {
                // Not a view after all (other memory there now): forgotten as
                // one, and the kernel asked as before.
                (first..last).for_each(|block| VIEWS.clear(block));
                if let Some(pages) = kernel_written(first, last) {
                    guards_asked = false;
                    written = Some(pages);
                }
            }
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        // Nothing to note: the others may go on reading.
        return Some(fresh(out));
    }
    #[cfg(feature = "diagnostics")]
    let noting = std::time::Instant::now();
    let answer = if port_journal() {
        // Renderer port #7: shared, the range's parts held for writing (the
        // range is held too: no other asking notes any of it meanwhile).
        let j = journal();
        let mut held = j.notes.hold(shards_of(first, last) | shards_of_pages(pages.iter().map(|p| p.0)), true);
        let now = next_asking();
        for &(page, parts) in &pages {
            held.note(page, parts, now);
        }
        PORT7.shared_notes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        held.range_above_into(first, last, floor, out);
        now
    } else {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.notes.note(page, parts, now);
        }
        j.notes.range_above_into(first, last, floor, out);
        now
    };
    #[cfg(feature = "diagnostics")]
    wr(3, noting);
    // Noted: what the guards made clean of it is known by its bits from
    // now on. (The range is still held: no other asking of any of it came
    // between.)
    if guards_asked && light() {
        publish(pages.iter().map(|p| p.0));
    }
    Some(answer)
}

/// Whether nothing of `[start, end)` was written that a copy with the notes
/// `copied` (the asking after which each page from page `base` on was taken)
/// and `ranged` (the asking after which a range that holds this one was
/// taken whole, or 0) does not hold, as [`writes`] would answer with nothing
/// asked: the submission's asking covers the range, or its blocks are known
/// by their bits. `false` if something would have to be asked.
pub(crate) fn nothing_new(start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> bool {
    nothing_new_in(&journal(), start, end, base, copied, ranged)
}

/// The journal held shared for several questions in a row
/// ([`Look::nothing_new`]): each [`nothing_new`] takes the journal's lock on
/// its own, a count that every thread of a submission's refreshes changes
/// together (17,000 times a frame).
pub(crate) struct Look(pub(super) std::sync::RwLockReadGuard<'static, Journal>);

/// Holds the journal shared until the result is dropped. Nothing that takes
/// the journal alone, or reads it again with a writer waiting, may be done
/// while it is held.
pub(crate) fn look() -> Look {
    Look(journal())
}

impl Look {
    /// [`nothing_new`] with the journal already held.
    pub(crate) fn nothing_new(&self, start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> bool {
        nothing_new_in(&self.0, start, end, base, copied, ranged)
    }

    /// Whether the journal holds every write of `[start, end)` up to now
    /// that the kernel or the guards would tell, as [`nothing_new`] needs:
    /// its blocks are known by their bits, or the asking standing holds it.
    pub(crate) fn current(&self, start: usize, end: usize) -> bool {
        published(start, end) || self.0.holder(start / PAGE, end.div_ceil(PAGE)).is_some()
    }
}

pub(super) fn nothing_new_in(j: &Journal, start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // The bits first, then the journal, as in `writes`.
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    if !known && j.holder(first, last).is_none() {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied.get(from..last - base)) else {
        return false;
    };
    let grouped = crate::toggled_off!("VICTORY_NOTES_GROUP_QUERY");
    if grouped || notes_max() {
        let floor = if ranged != 0 {
            ranged
        } else {
            let mut least = u64::MAX;
            for &at in taken {
                if at == 0 {
                    return false;
                }
                least = least.min(at);
            }
            least
        };
        let current = |page: usize, write: u64| write <= taken[page - first].max(ranged);
        return if grouped {
            j.notes.all_below_grouped(first, last, floor, current)
        } else {
            j.notes.all_below(first, last, floor, current)
        };
    }
    (ranged != 0 || taken.iter().all(|&at| at != 0))
        && j.notes.each(first, last, |page, write| write <= taken[page - first].max(ranged))
}

/// Whether [`nothing_new_in`] skips the journal's parts with no note above
/// what was taken (`VICTORY_NOTES_MAX`, off; ported from
/// maren-halv/VIctory-Fast 79a92c7).
pub(super) fn notes_max() -> bool {
    crate::toggled_off!("VICTORY_NOTES_MAX")
}
