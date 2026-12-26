//! Asking the write watch what changed: `ask_ahead`, `ask_once`, the early
//! asker, the union and the rest asks, and how asked ranges are joined.
//! Runs on the submit thread at a submission and on the early-ask thread.
//! Asking is mostly kernel plus a TLB flush, so it is done once per submission
//! (rule 1) and its result shared. Neighbours: `standing`, `noted_writes`,
//! `writers`, `crate::host::joins`.

use super::*;

/// The page ranges some thread is asking about: asking forgets what it
/// answers, so until the answer is in the journal no other thread may ask
/// about any of the same pages (it would be told they were not written).
/// Taken before the journal's lock, never under it.
pub(super) static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// Pages `[first, last)` held in [`ASKING`] until dropped.
pub(super) struct Asking(pub(super) usize, pub(super) usize);

impl Asking {
    pub(super) fn hold(first: usize, last: usize) -> Asking {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| a < last && first < b) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| a < last && first < b) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.push((first, last));
        Asking(first, last)
    }

    /// Everything: an asking for a whole submission.
    pub(super) fn hold_all() -> Asking {
        Asking::hold(0, usize::MAX)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|&r| r == (self.0, self.1)) {
            held.swap_remove(i);
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

thread_local! {
    /// Room for the kernel's answer.
    pub(super) static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The pages of `[first, last)` the kernel says were written since it was
/// last asked, in order, each once, with their written parts; `None` if the range is not write-watched
/// memory of one reservation. The caller holds the range ([`Asking`]).
/// The pages of `[first, last)` (64 KiB page numbers) the title wrote since they were last asked about, as
/// (page, 4 KiB parts): the kernel's answer, or for the regions of the heap the title's own statements cover,
/// theirs ([`crate::heapfeed`], `VICTORY_HEAP_FEED`). `None`: memory the kernel does not watch.
pub(super) fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    crate::heapfeed::ask(first, last, kernel_written_raw)
}

/// The kernel's own answer (`GetWriteWatch` with the reset flag).
pub(super) fn kernel_written_raw(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        let mut count = (last - first) * PAGE / KERNEL_PAGE;
        if found.len() < count {
            found.resize(count, 0);
        }
        let mut granularity = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let _phase = crate::freeze::enter("write watch: asking the kernel (GetWriteWatch)");
        // SAFETY: the answer buffer holds `count` entries.
        let failed = unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        } != 0;
        #[cfg(feature = "diagnostics")]
        {
            tally(10, u64::from(failed));
            tally(11, started.elapsed().as_nanos() as u64);
        }
        if IN_ONCE.get() {
            once_count(1, 1);
            once_count(2, u64::from(failed));
            if !failed {
                once_count(3, ((last - first) * (PAGE >> 10)) as u64);
            }
            crate::native_r2::kernel_asked(first * PAGE, (last - first) * PAGE);
        }
        if failed {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(12, count as u64);
            use crate::copystat::{C, add};
            add(C::Watches, 1);
            add(C::WatchUs, started.elapsed().as_micros() as u64);
            slow(started.elapsed().as_micros() as u64);
            tally(0, 1);
            tally(1, ((last - first) * (PAGE >> 10)) as u64);
        }
        let mut pages: Vec<(usize, u16)> = Vec::new();
        for &at in &found[..count] {
            let (page, part) = (at / PAGE, 1u16 << (at % PAGE / KERNEL_PAGE));
            match pages.last_mut() {
                Some((last, parts)) if *last == page => *parts |= part,
                _ => pages.push((page, part)),
            }
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::announce::asked(first, last, &pages);
        Some(pages)
    })
}

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range).
pub(super) const AHEAD_GAP: usize = (8 << 20) / PAGE;
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
pub(super) const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// The pages one page table of the kernel's maps: 2 MiB.
pub(super) const KERNEL_TABLE: usize = (2 << 20) / PAGE;

/// Whether the ranges a submission asks about ([`ask_once`], [`ask_ahead`])
/// are joined into one asking only when they share pages, are less than
/// `VICTORY_ASK_TIGHT_KB` KiB apart, or meet in one 2 MiB page table (read
/// here; off unless given, A/B-able with `VICTORY_AB=<s>,VICTORY_ASK_TIGHT_KB`,
/// 512 KiB then unless the variable says otherwise). The gap, in pages.
///
/// Without it ranges within 8 MiB of each other are one asking
/// ([`AHEAD_GAP`]), which walks the pages between them: 1.2 GB a frame in
/// 183 askings, 2.7-3.7 ms of the submitting thread (runs keep128-1126-1912,
/// arrbase2-1126-2004). The ranges stay those the host gives, per copy the
/// span of its refreshes: with `VICTORY_JOIN_PARTS` the refreshes are done
/// and looked up by those spans (`front_spans` in `host.rs`), and a span
/// that no asking holds would ask the kernel on its own.
///
/// What an asking costs (`GetWriteWatch` with reset, RTX 4070 SUPER PC, 6
/// to 12 other threads of the process writing): 2-4.5 ns per 4 KiB page
/// walked, about 0.4 us a call, and 3-4 us for each 2 MiB page table in
/// which it finds pages written (a TLB flush on every core the process
/// runs on); pages written in the same table cost little more. So a gap
/// costs its walk, but two askings into one page table may flush it twice.
///
/// Nothing is seen later than before: every range given lies in one range
/// asked (`Ahead::holds`), as without the switch.
pub(crate) fn tight() -> Option<usize> {
    #[cfg(test)]
    if let Some(gap) = TIGHT_IN_TEST.get() {
        return gap;
    }
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_TIGHT_KB") {
        return on.then(|| tight_kb().unwrap_or((512 << 10) / PAGE));
    }
    tight_kb()
}

/// [`tight`] by the variable alone.
pub(super) fn tight_kb() -> Option<usize> {
    static GAP: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| {
        let kb = std::env::var("VICTORY_ASK_TIGHT_KB").ok()?.trim().parse::<usize>().ok()?;
        Some((kb << 10) / PAGE)
    })
}

#[cfg(test)]
thread_local! {
    /// [`tight`], for what this thread does.
    pub(super) static TIGHT_IN_TEST: std::cell::Cell<Option<Option<usize>>> = const { std::cell::Cell::new(None) };
}

/// Whether a piece of pages from `next` on is asked together with a run of
/// pages that ends before `last`: closer than `gap`, or with [`tight`] in the
/// page table where the run ends.
pub(super) fn joins(last: usize, next: usize, gap: usize, tight: bool) -> bool {
    next <= last + gap || tight && next / KERNEL_TABLE <= last.saturating_sub(1) / KERNEL_TABLE
}

/// `VICTORY_ASK_REGION=<MB>` (off by default; `1` is 32 MB; A/B-able with `VICTORY_AB=<s>,VICTORY_ASK_REGION`, then the
/// variable's MB or 32): the ranges of a submission that lie less than this far apart are asked in one call, whatever
/// the page table, so a submission makes a call for each stretch of the title's memory it works in and not for each
/// cluster of ranges (276 kernel askings a frame, 24 for a submission, 8 us each, for 906 MB of ranges, wd4-1203).
/// The pages the call walks between the ranges cost 2-4.5 ns each (a 32 MB gap is 8,192 pages, 16 to 37 us, which
/// is the call it saves), and a page it finds written between them is noted in the journal under the asking's number
/// like the ones in the ranges: the same superset the 512 KiB gap of [`tight`] makes, only wider. A run that holds
/// two reservations is refused by the kernel and split by halves ([`ask_run`]), counted as refused in the line of
/// the submissions' askings. Nothing is seen later than without it: every range given lies in a run asked.
/// Returns the gap in pages.
pub(super) fn region_gap() -> Option<usize> {
    static MB: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let mb = *MB.get_or_init(|| {
        let v = std::env::var("VICTORY_ASK_REGION").ok()?;
        let v = v.trim();
        if v == "0" || v.is_empty() { None } else { Some(v.parse::<usize>().map_or(32, |n| if n == 1 { 32 } else { n })) }
    });
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_REGION") {
        return on.then(|| (mb.unwrap_or(32) << 20) / PAGE);
    }
    mb.map(|mb| (mb << 20) / PAGE)
}

/// The gap that joins pieces of one asking, in pages, and whether the ones in one page table join too
/// ([`region_gap`], else [`tight`], else [`AHEAD_GAP`]).
pub(super) fn join_gap() -> (usize, bool) {
    if let Some(gap) = region_gap() {
        return (gap, false);
    }
    let tight = tight();
    (tight.unwrap_or(AHEAD_GAP), tight.is_some())
}

/// With [`tight`]: the ranges of `ranges` that are asked about at all, cut
/// to whole pages, those that share pages as one, in order.
pub(super) fn tight_ranges(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut pages: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1 && !published(r.0, r.1) && !refused_as_view(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    pages.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(pages.len());
    for (first, last) in pages {
        match joined.last_mut() {
            Some(run) if first < run.1 => run.1 = run.1.max(last),
            _ => joined.push((first, last)),
        }
    }
    joined.into_iter().map(|(first, last)| (first * PAGE, last * PAGE)).collect()
}

/// Since the last frame line, of the submissions' own askings
/// ([`ask_once`]): submissions, kernel askings, of them refused, KiB walked,
/// KiB of the ranges given, nanoseconds.
pub(super) static ONCE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

thread_local! {
    /// Whether this thread is in [`ask_once`]: its kernel askings count in [`ONCE`].
    pub(super) static IN_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn once_count(what: usize, n: u64) {
    ONCE[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ONCE`], taken, for the frame line.
pub(crate) fn once_line(frames: f64) {
    let n: Vec<f64> = ONCE.iter().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames).collect();
    let tight = match tight() {
        Some(gap) => format!("{} KiB", (gap * PAGE) >> 10),
        None => "off".into(),
    };
    tracing::info!(
        "the submissions' own askings per frame (VICTORY_ASK_TIGHT_KB is {tight}): {:.1} submissions, {:.0} kernel askings \
         ({:.0} refused) over {:.0} MB for {:.0} MB of ranges given (summed; with the switch, those that share pages \
         as one), {:.2} ms",
        n[0],
        n[1],
        n[2],
        n[3] / 1024.0,
        n[4] / 1024.0,
        n[5] / 1e6,
    );
    #[cfg(feature = "diagnostics")]
    {
        let hits = super::notes::AHEAD_COVER_HITS.swap(0, std::sync::atomic::Ordering::Relaxed);
        if hits > 0 {
            tracing::info!("same-asking continuous-cover hits per frame: {:.1} (lookup count, not kernel calls avoided)", hits as f64 / frames);
        }
    }
}

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in run 14). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    ask_ahead_held(ranges, false);
}

/// Whether the submission's one asking stands ([`once_stands`]): a call of
/// [`ask_ahead`] then does nothing, and its ranges need not be gathered
/// (`VICTORY_ASK_STANDS_FIRST`).
pub(crate) fn ask_stands() -> bool {
    crate::toggled_off!("VICTORY_ASK_STANDS_FIRST") && once_stands()
}

/// [`ask_ahead`]; `held`: the caller holds everything ([`Asking::hold_all`]).
pub(super) fn ask_ahead_held(ranges: &[(usize, usize)], held: bool) {
    // `VICTORY_ASK_STANDS_FIRST` (off by default; live with `VICTORY_AB`): a
    // submission's one asking that stands makes this return below, after the
    // ranges were filtered (`published`, `refused_as_view` for each) and
    // sorted; asked first, it returns before them, the same way.
    if crate::toggled_off!("VICTORY_ASK_STANDS_FIRST") && once_stands() {
        return;
    }
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        // Not view memory known by its bits: the kernel would refuse the
        // asking (and, asked together with others, theirs).
        .filter(|r| r.0 < r.1 && !published(r.0, r.1) && !refused_as_view(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    if pieces.len() < 2 {
        return;
    }
    pieces.sort_unstable();
    // The submission's one asking stands ([`ask_once`]): what it does not
    // hold is left to `writes`.
    if once_stands() {
        return;
    }
    let _all = (!held).then(Asking::hold_all);
    let (mut asked, mut written) = (Vec::new(), Vec::new());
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
    note_hot(&written);
    if port_journal() {
        // Renderer port #7: the pages noted shared, under their parts; then
        // the number and the ranges, alone (no shared holder with a lower
        // number is left by then).
        let now = note_shared(&written);
        let mut j = journal_mut();
        j.ahead_asked = now;
        j.ahead.set(asked);
        return;
    }
    let mut j = journal_mut();
    j.ahead_asked = next_asking();
    j.ahead.set(asked);
    let now = j.ahead_asked;
    for (page, parts) in written {
        j.notes.note(page, parts, now);
    }
}

/// Renderer port #7: notes `written` (pages and their parts) as found by an
/// asking with a number taken now, holding the journal shared and their
/// parts for writing; the number.
pub(super) fn note_shared(written: &[(usize, u16)]) -> u64 {
    let j = journal();
    let mut held = j.notes.hold(shards_of_pages(written.iter().map(|w| w.0)), true);
    let now = next_asking();
    for &(page, parts) in written {
        held.note(page, parts, now);
    }
    PORT7.shared_notes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    now
}

/// Whether the kernel would refuse to ask about `[start, end)` for its view
/// memory (renderer port #6): read-only by our hand, or known a view
/// ([`VIEWS`]). Such a range is left to [`writes`], which goes to the guards
/// at once; asked with others it failed their asking too, which was then
/// asked again by halves.
pub(super) fn refused_as_view(start: usize, end: usize) -> bool {
    if !port_guard() || !light() {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let refused = PROTECTED.any(first, last) || VIEWS.any(first, last);
    if refused {
        PORT6.not_asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    refused
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in run 75 the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
pub(super) static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
pub(super) fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// Whether a thread asks, between a submission's askings, about the memory
/// they found written (`VICTORY_ASK_EARLY=<ms>` between its rounds; off
/// unless given: in run cpu-2 the submissions' own askings were none the
/// cheaper for its 650 a frame, 12 to 18 ms where 9 were).
///
/// An asking's cost is the pages it finds written and resets, some 1.4
/// microseconds each, and the title writes 7,000 a frame: the first
/// submission that refreshes its 174 MB heap stood 8 to 10 ms in one call
/// (session play-1125-0203). Asked a little at a time while the title
/// records, the same pages are in the journal when the submission comes, and
/// its own asking finds those written since.
///
/// Nothing is seen later than before: a page goes into the journal as found
/// written by an asking of its own number, as from any thread that asks, and
/// the submission still asks for itself. A page the title writes again after
/// such a round faults once more.
///
/// Why it moves little off the submitting thread (the frame line's "asked
/// early ... 0 pieces" is the variable unset: no thread is started): most of
/// an asking's cost is the flush of each 2 MiB page table it finds written
/// ([`tight`]), on every core the process runs on, the submitting thread's
/// too. A piece asked early that the title writes again before the
/// submission is flushed twice; the walk stays the submission's.
pub(super) fn early() -> Option<std::time::Duration> {
    // A/B runs: the switch turns the asking on (every 2 ms unless the
    // variable says otherwise) and off while the title runs.
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_EARLY") {
        return on.then(|| early_every().unwrap_or(std::time::Duration::from_millis(2)));
    }
    early_every()
}

/// [`early`] by the variable alone.
pub(super) fn early_every() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = match std::env::var("VICTORY_ASK_EARLY") {
            Ok(v) => v.trim().parse::<f64>().unwrap_or(2.0),
            Err(_) => 0.0,
        };
        std::time::Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| !d.is_zero())
    })
}

/// The pieces of memory (by [`EARLY_PIECE`] pages) that submissions' askings
/// found written lately: how many pages each, halved every round of 64.
pub(super) static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// The pieces asked in a round, at most.
pub(super) const EARLY_MOST: usize = 24;
/// The pages of a piece: 2 MiB.
pub(super) const EARLY_PIECE: usize = (2 << 20) / PAGE;
/// Told when a submission asked.
pub(super) static HOT_MOVED: Condvar = Condvar::new();

/// Since the last frame line: pieces asked early, the microseconds of it.
pub(super) static EARLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`EARLY`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 2] {
    [0, 1].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// A submission's asking found `written` (pages).
pub(super) fn note_hot(written: &[(usize, u16)]) {
    let Some(every) = early() else {
        return;
    };
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    for (page, _) in written {
        let n = hot.entry(page / EARLY_PIECE).or_default();
        *n = (*n + 1).min(1 << 10);
    }
    HOT_MOVED.notify_one();
    drop(hot);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ask-early".into()).spawn(move || ask_early(every));
    });
}

pub(super) fn ask_early(every: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    // So many rounds without a submission's asking: wait for one.
    const IDLE: u32 = 100;
    let mut round = 0u32;
    let mut idle = 0;
    let mut last = 0u64;
    loop {
        std::thread::sleep(every);
        if early().is_none() {
            continue;
        }
        let pieces: Vec<usize> = {
            let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
            let now = ASKED.load(std::sync::atomic::Ordering::Relaxed);
            idle = if now == last { idle + 1 } else { 0 };
            while idle > IDLE {
                hot = HOT_MOVED.wait(hot).unwrap_or_else(|e| e.into_inner());
                idle = 0;
            }
            round += 1;
            if round.is_multiple_of(64) {
                hot.retain(|_, n| {
                    *n /= 2;
                    *n > 0
                });
            }
            // The most written: a piece with a few pages is as dear to ask as
            // one with many.
            let mut most: Vec<(u32, usize)> = hot.iter().filter(|h| *h.1 >= 16).map(|(&p, &n)| (n, p)).collect();
            most.sort_unstable_by(|a, b| b.cmp(a));
            most.into_iter().take(EARLY_MOST).map(|(_, p)| p).collect()
        };
        let began = std::time::Instant::now();
        let mut asked = 0;
        for piece in pieces {
            // (A submission's asking stands: what it holds is answered from
            // the journal, and costs nothing here.)
            if published(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE) {
                continue;
            }
            asked += 1;
            let _ = writes(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE, false);
        }
        EARLY[0].fetch_add(asked, Relaxed);
        EARLY[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        last = ASKED.load(std::sync::atomic::Ordering::Relaxed);
    }
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    // Renderer port #7: nothing to change is seen shared.
    if port_journal() {
        let stands = once_stands();
        if stands || journal().ahead.is_empty() {
            PORT7.skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
    }
    let stands = once_stands();
    let mut j = journal_mut();
    if !stands {
        j.ahead.clear();
    }
}

/// Whether a submission's one asking stands for this thread: the journal's
/// ([`ask_once`], `kept`), or, for a thread preparing beside others
/// ([`alongside`]), its own standing asking ([`ask_once_standing`], whose
/// handle is `MINE`; 0 when nothing was asked, as `kept` is false then).
/// The serial run's `kept` is what `ask_ahead` and `ask_ahead_done` go by, so
/// a flush of a submission that has its one asking makes no asking of the
/// kernel again and leaves `journal.ahead` (the single asking's) alone,
/// alongside or not.
pub(super) fn once_stands() -> bool {
    (ALONGSIDE.get() && MINE.get() != 0) || journal().kept
}

/// Whether a submission asks the kernel once, before its first refresh,
/// about every range its lists refresh (`VICTORY_ASK_ONCE=1`; off by
/// default).
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. With the switch the journal answers all of them from one
/// asking made when the submission starts.
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default since run 81 (with card buffers: 375-450 ms a frame
    // against 573-647, the picture unchanged over four minutes);
    // `VICTORY_ASK_ONCE=0` asks per range, as before.
    *ON.get_or_init(|| std::env::var_os("VICTORY_ASK_ONCE").is_none_or(|v| v != "0"))
}

/// With [`once`]: asks about `ranges` (everything a submission's lists
/// refresh) as [`ask_ahead`] does, and lets that asking stand until
/// [`ask_once_end`].
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    if !once() {
        return;
    }
    if ALONGSIDE.get() {
        ask_once_standing(ranges);
        return;
    }
    ask_once_end();
    let started = std::time::Instant::now();
    if union_on() {
        once_count(0, 1);
        let given: usize = ranges.iter().map(|r| r.1.saturating_sub(r.0)).sum();
        once_count(4, (given >> 10) as u64);
        IN_ONCE.set(true);
        let _all = Asking::hold_all();
        ask_union(ranges);
        IN_ONCE.set(false);
        once_count(5, started.elapsed().as_nanos() as u64);
        return;
    }
    // ([`tight`]: those that share pages as one, in order.)
    let joined;
    let ranges = if tight().is_some() {
        joined = tight_ranges(ranges);
        &joined[..]
    } else {
        ranges
    };
    once_count(0, 1);
    let given: usize = ranges.iter().map(|r| r.1.saturating_sub(r.0)).sum();
    once_count(4, (given >> 10) as u64);
    IN_ONCE.set(true);
    // Both parts under one hold of everything: a second hold waited for the
    // other threads' askings again, and no other asking comes between the
    // two parts.
    let _all = Asking::hold_all();
    ask_ahead_held(ranges, true);
    ask_rest(ranges, true);
    IN_ONCE.set(false);
    once_count(5, started.elapsed().as_nanos() as u64);
}

/// Whether [`ask_once`] makes its asking in one pass over the union of the
/// ranges (on by default; `VICTORY_ASK_UNION=0` asks as before; live-toggleable with
/// `VICTORY_AB=<s>,VICTORY_ASK_UNION`, read when a submission asks).
///
/// Without it the ranges are filtered and sorted three times (in
/// [`tight_ranges`], in [`ask_ahead_held`] and in [`ask_rest`], each time
/// asking [`published`] and [`refused_as_view`] of every range), the first
/// part asks the runs of two or more ranges, and the second looks in them
/// for each lone range and asks it. With the switch: filter and sort once,
/// merge ranges that share pages, join runs as before ([`joins`], [`tight`]),
/// ask every run, lone ones too, and note the answers under one number.
///
/// Kernel askings are the same runs, so the flushes of page tables (the
/// larger part of what an asking costs, see [`tight`]) do not change: what
/// goes is the bookkeeping on the submitting thread, which grows with the
/// ranges given (the second part's search is quadratic in the lone ones).
/// A union across submissions is not made: a page written between two
/// submissions' askings must be found by the second, and the asking that
/// stands ends with its submission ([`ask_once_end`]).
///
/// Nothing is seen later than before: every range given that the kernel
/// can be asked about lies in one range asked (`Ahead::holds`), under the
/// one hold of everything that [`ask_once`] takes, and what is written
/// after the asking is the journal's to hear of ([`wrote`]) or the next
/// asking's.
pub(super) fn union_on() -> bool {
    #[cfg(test)]
    if let Some(on) = UNION_IN_TEST.get() {
        return on;
    }
    // On unless `VICTORY_ASK_UNION=0`: the kernel is asked the same runs
    // either way (the 29/11 A/B of the union, -0.03 ms p50, was noise), and
    // the three filters and sorts of ranges, with the quadratic search among
    // the lone ones, are done once.
    crate::toggled!("VICTORY_ASK_UNION")
}

#[cfg(test)]
thread_local! {
    /// [`union_on`], for what this thread does.
    pub(super) static UNION_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Since the last frame line, with [`union_on`]: ranges given, pieces left
/// of them after merging those that share pages (the rest were inside
/// another), kernel runs asked.
#[cfg(feature = "diagnostics")]
pub(super) static UNION: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`UNION`], taken, for the frame line; nothing is said while it is off.
#[cfg(feature = "diagnostics")]
pub(crate) fn union_line(frames: f64) {
    let n: Vec<f64> = UNION.iter().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames).collect();
    if n[0] > 0.0 {
        tracing::info!(
            "the submissions' union asking (VICTORY_ASK_UNION) per frame: {:.0} ranges given, {:.0} left after merging \
             those that share pages, {:.0} runs asked",
            n[0],
            n[1],
            n[2],
        );
    }
}

/// The pieces a submission asks about, as page ranges in order with those
/// that share pages merged; those the kernel would refuse, or that are
/// published views, are left to [`writes`].
pub(super) fn union_pieces(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut pages: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1 && !published(r.0, r.1) && !refused_as_view(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    pages.sort_unstable();
    // Meeting is not sharing: a reservation may end where one begins, and
    // [`ask_run_union`] splits a run there if the kernel refuses it.
    pages.dedup_by(|next, run| {
        let shares = next.0 < run.1;
        if shares {
            run.1 = run.1.max(next.1);
        }
        shares
    });
    pages
}

/// [`ask_run`], and a piece alone is asked too. Not write-watched memory is
/// left to [`writes`].
pub(super) fn ask_run_union(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    let Some(first) = pieces.first().map(|p| p.0) else { return };
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    if pieces.len() < 2 {
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run_union(a, asked, written);
    ask_run_union(b, asked, written);
}

/// [`ask_once`] with [`union_on`]: everything under the caller's hold of
/// everything, and the asking stands until [`ask_once_end`]. Runs on the
/// submitting thread.
pub(super) fn ask_union(ranges: &[(usize, usize)]) {
    let pieces = union_pieces(ranges);
    let (mut asked, mut written) = (Vec::new(), Vec::new());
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
        ask_run_union(&pieces[i..k], &mut asked, &mut written);
        i = k;
    }
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        UNION[0].fetch_add(ranges.len() as u64, Relaxed);
        UNION[1].fetch_add(pieces.len() as u64, Relaxed);
        UNION[2].fetch_add(asked.len() as u64, Relaxed);
    }
    note_hot(&written);
    let kept = !asked.is_empty();
    // One number for the whole asking: no other asking came between its
    // runs (the caller holds everything).
    if port_journal() {
        // Renderer port #7: noted shared first (see `ask_ahead_held`).
        let now = note_shared(&written);
        let mut j = journal_mut();
        j.ahead_asked = now;
        j.kept = kept;
        j.ahead.set(asked);
        return;
    }
    let mut j = journal_mut();
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.notes.note(page, parts, now);
    }
    j.kept = kept;
    j.ahead.set(asked);
}

/// Whether [`ask_rest`] asks the lone ranges in runs, one kernel call for
/// ranges that share pages or lie within [`RUNS_MERGED_GAP`] (or [`tight`]'s
/// gap) of each other, instead of one call for each range
/// (`VICTORY_ASK_RUNS_MERGED=1`, off by default; read per submission, so
/// `VICTORY_AB=<s>,VICTORY_ASK_RUNS_MERGED` flips it live).
///
/// Profile f-prof-1129-1107: `ask_rest` is 3.4 % of the submitting thread's
/// CPU, `kernel_written` all of it (a call is 0.4 us plus a TLB flush per
/// page table that has written pages, see [`tight`]). The first part
/// ([`ask_ahead`]) already asks runs of two ranges or more; this does the
/// same for the ranges it left alone. Nothing is seen later than before: a
/// run holds every range given in it (a superset, as the first part's runs
/// do), the pages the kernel finds written in it, between the ranges too, are
/// noted in the journal under the number of this asking, and a run the
/// kernel refuses is split by halves down to the single range, as one by one.
pub(super) fn runs_merged() -> bool {
    crate::toggled_off!("VICTORY_ASK_RUNS_MERGED")
}

/// Lone ranges this near (pages, 256 KiB) are asked together: the walk of
/// the pages between costs less than a call.
pub(super) const RUNS_MERGED_GAP: usize = (256 << 10) / PAGE;

/// Whether a non-dominated interval map contains `[first, last)` in O(log n).
/// Invariant: keys (`start`) and values (`end`) are both strictly increasing.
pub(super) fn frontier_contains(frontier: &BTreeMap<usize, usize>, first: usize, last: usize) -> bool {
    frontier.range(..=first).next_back().is_some_and(|(_, &end)| end >= last)
}

/// Inserts `[first, last)` into the non-dominated interval map when not already covered.
pub(super) fn frontier_insert(frontier: &mut BTreeMap<usize, usize>, first: usize, last: usize) {
    if frontier_contains(frontier, first, last) {
        return;
    }
    let dominated: Vec<usize> = frontier
        .range(first..)
        .take_while(|&(_, &end)| end <= last)
        .map(|(&start, _)| start)
        .collect();
    for start in dominated {
        frontier.remove(&start);
    }
    frontier.insert(first, last);
}

/// [`ask_once`] after its [`ask_ahead`]: what that left to `writes`, and the
/// asking stands.
pub(super) fn ask_rest(ranges: &[(usize, usize)], held: bool) {
    let _all = (!held).then(Asking::hold_all);
    let ahead = {
        let mut j = journal_mut();
        j.ahead.take()
    };
    // What the first part asked, moved in without cloning (with [`tight`] it
    // asked a few hundred runs).
    let mut known = Ahead::new();
    known.set(ahead);
    // `ask_ahead` leaves a range that lies alone to `writes`, which asks
    // once per flush: with one asking for the submission that was every
    // such range asked again at each of its 70 flushes (run 76: 2,300
    // askings a frame with the switch on, as without it). They are asked
    // here, once; what is not write-watched stays with `writes`.
    let mut written = Vec::new();
    let merged = runs_merged() || region_gap().is_some();
    let mut lone: Vec<(usize, usize)> = Vec::new();
    let mut extra: Vec<(usize, usize)> = Vec::new();
    let mut extra_frontier: BTreeMap<usize, usize> = BTreeMap::new();
    for &(start, end) in ranges {
        if start >= end || published(start, end) || refused_as_view(start, end) {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if merged {
            if !known.holds(first, last) {
                lone.push((first, last));
            }
        } else if !known.holds(first, last) {
            let seen = if !extra_frontier.is_empty() {
                frontier_contains(&extra_frontier, first, last)
            } else {
                extra.iter().any(|&(a, b)| a <= first && last <= b)
            };
            if !seen && let Some(pages) = kernel_written(first, last) {
                written.extend(pages);
                extra.push((first, last));
                if !extra_frontier.is_empty() {
                    frontier_insert(&mut extra_frontier, first, last);
                } else if extra.len() >= 16 {
                    for &(a, b) in &extra {
                        frontier_insert(&mut extra_frontier, a, b);
                    }
                }
            }
        }
    }
    let mut ahead = known.take();
    if merged {
        // Sorted, those that share pages as one, near ones as one asking
        // ([`joins`]), each run by halves if the kernel refuses it.
        lone.sort_unstable();
        lone.dedup_by(|next, run| {
            let shares = next.0 < run.1;
            if shares {
                run.1 = run.1.max(next.1);
            }
            shares
        });
        let (gap, tight) = match region_gap() {
            Some(gap) => (gap, false),
            None => (tight().unwrap_or(RUNS_MERGED_GAP), tight().is_some()),
        };
        let mut i = 0;
        while i < lone.len() {
            let first = lone[i].0;
            let mut last = lone[i].1;
            let mut k = i + 1;
            while k < lone.len() && joins(last, lone[k].0, gap, tight) && last.max(lone[k].1) - first <= AHEAD_MAX {
                last = last.max(lone[k].1);
                k += 1;
            }
            let mut asked = Vec::new();
            ask_run_union(&lone[i..k], &mut asked, &mut written);
            ahead.extend(asked);
            i = k;
        }
    } else {
        ahead.extend(extra);
    }
    note_hot(&written);
    // A number of its own, and the one this asking stands under: between
    // the two parts another thread may have asked about a range of the
    // second, copied it, and the title written it since. Under the first
    // part's number that write was older than the copy, and never copied.
    if port_journal() {
        // Renderer port #7: noted shared first (see `ask_ahead_held`).
        let now = note_shared(&written);
        let mut j = journal_mut();
        j.ahead_asked = now;
        j.kept = !ahead.is_empty();
        j.ahead.set(ahead);
        return;
    }
    let mut j = journal_mut();
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.notes.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    j.ahead.set(ahead);
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    if ALONGSIDE.get() {
        end_standing(MINE.replace(0));
        return;
    }
    // Renderer port #7: none standing is seen shared.
    if port_journal() && !journal().kept {
        PORT7.skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    let mut j = journal_mut();
    if j.kept {
        j.kept = false;
        j.ahead.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_respects_gap_and_tight_page_table_boundary() {
        // Exactly at gap joins; one page past does not.
        assert!(joins(10, 14, 4, false));
        assert!(!joins(10, 15, 4, false));

        // Inside the same 2 MiB kernel page table, tight=true joins even with gap=0.
        const { assert!(KERNEL_TABLE >= 4) };
        assert!(joins(2, 3, 0, true));
        assert!(!joins(2, 3, 0, false));
        // Crossing the page table boundary with a gap of 1 page does not join with gap=0.
        assert!(joins(KERNEL_TABLE, KERNEL_TABLE, 0, true));
        assert!(!joins(KERNEL_TABLE, KERNEL_TABLE + 1, 0, true));
        // Ending at the last page of the table (exclusive end == KERNEL_TABLE) stays in table 0.
        assert!(joins(KERNEL_TABLE, KERNEL_TABLE - 1, 0, true));
    }

    #[test]
    fn ahead_holds_single_and_continuous_cover() {
        let mut ahead = Ahead::new();
        assert!(ahead.is_empty());
        assert!(!ahead.holds_with_cover(0, 1, || false));
        assert!(!ahead.holds_with_cover(0, 1, || true));

        ahead.set(vec![(10, 14), (2, 5), (5, 8), (12, 16)]);
        assert_eq!(ahead.ranges(), &[(2, 5), (5, 8), (10, 14), (12, 16)]);

        // Single-interval containment.
        assert!(ahead.holds_with_cover(2, 5, || false));
        assert!(ahead.holds_with_cover(3, 4, || false));
        assert!(!ahead.holds_with_cover(0, 2, || false));
        assert!(!ahead.holds_with_cover(14, 17, || false));

        // Adjacent/overlapping intervals without cover=true are rejected; with cover=true accepted.
        assert!(!ahead.holds_with_cover(2, 8, || false));
        assert!(ahead.holds_with_cover(2, 8, || true));
        assert!(!ahead.holds_with_cover(10, 16, || false));
        assert!(ahead.holds_with_cover(10, 16, || true));

        // Straddling an uncovered gap [8, 10) must always be false.
        assert!(!ahead.holds_with_cover(6, 12, || true));
    }

    #[test]
    fn frontier_matches_exact_single_interval_containment() {
        let inputs = [(5, 10), (20, 25), (10, 15), (7, 12), (4, 16), (12, 14), (20, 30)];
        let mut seen = Vec::new();
        let mut frontier = BTreeMap::new();
        for (a, b) in inputs {
            let brute = seen.iter().any(|&(x, y)| x <= a && b <= y);
            assert_eq!(frontier_contains(&frontier, a, b), brute, "before inserting ({a}, {b})");
            frontier_insert(&mut frontier, a, b);
            seen.push((a, b));
        }
        // Invariant: keys and values strictly increase.
        let pairs: Vec<(usize, usize)> = frontier.iter().map(|(&k, &v)| (k, v)).collect();
        for w in pairs.windows(2) {
            assert!(w[0].0 < w[1].0 && w[0].1 < w[1].1, "broken frontier invariant: {pairs:?}");
        }
        // Exhaustive small grid check against brute-force containment.
        for first in 0..34 {
            for last in (first + 1)..35 {
                let brute = seen.iter().any(|&(x, y)| x <= first && last <= y);
                assert_eq!(frontier_contains(&frontier, first, last), brute, "query [{first}, {last})");
            }
        }
    }
}
