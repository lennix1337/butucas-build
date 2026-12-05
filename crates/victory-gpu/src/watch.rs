//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`victory-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! The title shows one physical page at several addresses, and writes it
//! through one while the card reads it at another. So a block is clean, and
//! known by its bit, only while every view of its page is read-only
//! ([`cover`]): a write through any of them faults, opens them all and takes
//! clean and bit from all of them ([`open`]). A view mapped anew of a page
//! that is guarded elsewhere has the others looked at again
//! ([`views_mapped`]). What we write ourselves is told at one address and
//! counts at all ([`writing`], [`landed_beside`], [`wrote`]). Not so for a
//! page shown in more than [`MANY_VIEWS`] places (what the title shows where
//! it has nothing). `VICTORY_VIEW_GUARD=0`: each address for itself, as
//! before.

mod bits;
mod notes;
mod writers;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

pub(crate) use bits::port_guard_line;
use bits::{Bits, Claims, PORT6, in_word};
pub(crate) use notes::{asked_now, noted_since, port_journal_counts};
pub(crate) use writers::{last_told, tell_line};
#[cfg(test)]
use notes::{SHARD_SHIFT, SHARDS, Shard, pieces};
use notes::{ASKED, Ahead, Notes, PORT7, PageHash, next_asking, shards_of, shards_of_pages};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// The parts of a page.
const PARTS: usize = PAGE / KERNEL_PAGE;
/// All of them.
const WHOLE: u16 = u16::MAX;

/// Whether the parts of a page that the kernel names are kept, and a refresh
/// copies those (`VICTORY_PAGE_PARTS=0`: the 64 KiB page, as before).
///
/// The kernel says which 4 KiB pages were written, and a copy took the 64 KiB
/// around each: 29 MB a frame written so were most of 114 MB copied, and as
/// much sent up and hashed again on the card (session play-1125-0203, run
/// cpu-2). What is checked is as before, a page.
fn parts_on() -> bool {
    crate::toggled!("VICTORY_PAGE_PARTS")
}

/// Of the pages of a copy that were written after it took them (page number,
/// the asking it took the page at): the parts to take again, a bit for each
/// 4 KiB, in the same order.
pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    let j = journal();
    pages.iter().map(|&(page, taken)| j.notes.parts_since(page, taken)).collect()
}

/// A title-memory range whose changed pages another subsystem needs to read.
pub(crate) struct Tracked {
    start: usize,
    end: usize,
    seen: Mutex<BTreeMap<usize, u64>>,
}

/// Tracks a runtime GPU-memory range, including physical-page views when
/// `views` is true. Other process memory is not tracked.
pub(crate) fn track(start: usize, len: usize, views: bool) -> Option<Tracked> {
    let end = start.checked_add(len)?;
    if len == 0 || writes(start, end, views).is_none() {
        return None;
    }
    Some(Tracked {
        start,
        end,
        seen: Mutex::default(),
    })
}

struct Journal {
    /// Per page, the asking that last found it written, and its parts'
    /// ([`Shard`]).
    notes: Notes,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    ahead: Ahead,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
    /// The askings that stand beside each other with
    /// `VICTORY_PREP_WORKERS` above 1 ([`ask_once_standing`]), each with
    /// the number of its own; empty otherwise, and then nothing below
    /// differs from the single standing asking of `ahead`.
    standings: Vec<Standing>,
}

/// One submission's standing asking beside others' ([`ask_once_standing`]):
/// the page ranges its asking holds and the number it was made under. A
/// range is answered under the number of the asking that held it, never
/// under another's: a page the title wrote between two askings is in the
/// notes of the later asking's ranges only if that asking covered it.
struct Standing {
    handle: u64,
    number: u64,
    ahead: Ahead,
}

impl Journal {
    /// The number a range of pages `[first, last)` is answered under, if an
    /// asking that stands holds it: the single asking's ([`ask_once`],
    /// [`ask_ahead`]) or one of [`Self::standings`]. Where several hold it
    /// the lowest: a lower number only makes the refresh copy a page it
    /// need not, never miss one.
    fn holder(&self, first: usize, last: usize) -> Option<u64> {
        let own = self.ahead.holds(first, last).then_some(self.ahead_asked);
        let beside = self.standings.iter().filter(|s| s.ahead.holds(first, last)).map(|s| s.number).min();
        match (own, beside) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

/// Read by many threads at once (a submission's refreshes run on several),
/// written only to note an answer: the kernel is asked, and view memory
/// guarded, with the range held in [`ASKING`] and not under this lock. Under
/// one lock for all of it those threads ran one at a time: 22 of 96 looks at
/// the submitting thread, and one in six of those at the six threads beside
/// it, found it waiting for that lock (run pooloff1).
static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    notes: Notes::new(),
    ahead: Ahead::new(),
    ahead_asked: 0,
    kept: false,
    standings: Vec::new(),
});

fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    let began = std::time::Instant::now();
    let j = waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()));
    PORT7.waited_read(began);
    j
}

fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
    PORT7.alone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(j) = JOURNAL.try_write() {
        return j;
    }
    let began = std::time::Instant::now();
    let j = waited(2, || JOURNAL.write().unwrap_or_else(|e| e.into_inner()));
    PORT7.waited_alone(began);
    j
}

/// Renderer port #7 (`VICTORY_PORT_JOURNAL=0` disables it; read here,
/// and A/B-able in one run with `VICTORY_AB=<s>,VICTORY_PORT_JOURNAL`): the
/// journal's lock no longer makes the threads that read it wait for those
/// that note in it, nor those for each other, unless the standing asking
/// changes. (The switch also covers `crate::port_journal`'s heaps' records.)
///
/// What it was (runs guard-4, merge-4; ports 1, 2, 5, 6 on): every note in
/// the journal ([`JOURNAL`]) took it alone: the answers of askings found
/// written (`writes`, a submission's one asking, what shaders put in beside a
/// guard), and also what has nothing to change: each title buffer copy told
/// ([`wrote`]) with no asking standing, every flush's [`ask_ahead_done`] and
/// [`ask_once_end`]. 200 such takings a frame waited, 3-3.6 ms; the readers
/// (a refresh's every look, ~10,000 a frame on seven threads) waited 480
/// times, 5.4-5.9 ms; ~2.8 ms of it was the submitting thread's.
///
/// What it is with the switch: the pages' notes are in [`SHARDS`] parts of
/// their own ([`Notes`]), each with a lock of its own. What changes the
/// standing asking (its ranges, its number, whether it stands) still takes
/// the journal alone, and so does what our steps write while it stands
/// ([`wrote`], which moves its number). Noting an answer takes the journal
/// shared and the parts of its pages for writing ([`Notes::hold`]): an
/// asking about a range (`writes`), what shaders put in beside a guard
/// ([`landed_beside`]), and the pages a submission's asking found (noted
/// before its ranges and number are set, alone and briefly). What has
/// nothing to change looks first under the shared lock.
///
/// Why nothing is lost: an answer `(number, pages)` must hold every note of
/// a lower number of those pages. A number is taken only holding the parts
/// of the pages it notes or answers for (who takes a fresh number to answer
/// with holds the parts of its range for reading, switch or not), so a note
/// of a lower number is in, or its number is higher. The standing asking's
/// number is set with the journal held alone, after every shared holder that
/// took a lower one let go. A page's note only goes up ([`Shard::note`]).
/// Parts are taken in order, the journal's lock before them and never while
/// holding them, and no holder of a part waits for anything else: no two
/// wait for each other. Tests: `port7_tests`.
pub(crate) fn port_journal() -> bool {
    #[cfg(test)]
    if PORT_JOURNAL_IN_TEST.get() {
        return true;
    }
    crate::toggled!("VICTORY_PORT_JOURNAL")
}

#[cfg(test)]
thread_local! {
    /// [`port_journal`], for what this thread does.
    pub(crate) static PORT_JOURNAL_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Since the last line: waits and nanoseconds of waiting, of all threads, for
/// the ranges held ([`ASKING`]), the journal to read it, the journal to note
/// in it, and the guards (faults of the title's among them).
#[cfg(feature = "diagnostics")]
static WAITS: [[std::sync::atomic::AtomicU64; 2]; 4] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4];

#[cfg(feature = "diagnostics")]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let _phase = crate::freeze::enter(WAITING[what]);
    let began = std::time::Instant::now();
    let got = f();
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    got
}

#[cfg(not(feature = "diagnostics"))]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    let _phase = crate::freeze::enter(WAITING[what]);
    f()
}

/// What [`waited`] says a thread is waiting for (the freeze catcher's
/// phases), by the same numbers as [`WAITS`].
const WAITING: [&str; 4] = [
    "waiting for a range held (write watch)",
    "waiting for the write watch's journal (read)",
    "waiting for the write watch's journal (alone)",
    "waiting for the guards' lock",
];

/// [`WAITS`], taken, for the log: per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn lock_waits(frames: f64) -> String {
    let of = |what: usize| {
        let [n, ns] = [0, 1].map(|i| WAITS[what][i].swap(0, std::sync::atomic::Ordering::Relaxed));
        format!("{:.0} {:.2} ms", n as f64 / frames, ns as f64 / 1e6 / frames)
    };
    format!("ranges held {}, journal read {}, journal noted in {}, guards {}", of(0), of(1), of(2), of(3))
}

/// The page ranges some thread is asking about: asking forgets what it
/// answers, so until the answer is in the journal no other thread may ask
/// about any of the same pages (it would be told they were not written).
/// Taken before the journal's lock, never under it.
static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// Pages `[first, last)` held in [`ASKING`] until dropped.
struct Asking(usize, usize);

impl Asking {
    fn hold(first: usize, last: usize) -> Asking {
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
    fn hold_all() -> Asking {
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
    static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The pages of `[first, last)` the kernel says were written since it was
/// last asked, in order, each once, with their written parts; `None` if the range is not write-watched
/// memory of one reservation. The caller holds the range ([`Asking`]).
fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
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
const AHEAD_GAP: usize = (8 << 20) / PAGE;
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// The pages one page table of the kernel's maps: 2 MiB.
const KERNEL_TABLE: usize = (2 << 20) / PAGE;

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
fn tight_kb() -> Option<usize> {
    static GAP: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *GAP.get_or_init(|| {
        let kb = std::env::var("VICTORY_ASK_TIGHT_KB").ok()?.trim().parse::<usize>().ok()?;
        Some((kb << 10) / PAGE)
    })
}

#[cfg(test)]
thread_local! {
    /// [`tight`], for what this thread does.
    static TIGHT_IN_TEST: std::cell::Cell<Option<Option<usize>>> = const { std::cell::Cell::new(None) };
}

/// Whether a piece of pages from `next` on is asked together with a run of
/// pages that ends before `last`: closer than `gap`, or with [`tight`] in the
/// page table where the run ends.
fn joins(last: usize, next: usize, gap: usize, tight: bool) -> bool {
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
fn region_gap() -> Option<usize> {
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
fn join_gap() -> (usize, bool) {
    if let Some(gap) = region_gap() {
        return (gap, false);
    }
    let tight = tight();
    (tight.unwrap_or(AHEAD_GAP), tight.is_some())
}

/// With [`tight`]: the ranges of `ranges` that are asked about at all, cut
/// to whole pages, those that share pages as one, in order.
fn tight_ranges(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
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
static ONCE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

thread_local! {
    /// Whether this thread is in [`ask_once`]: its kernel askings count in [`ONCE`].
    static IN_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn once_count(what: usize, n: u64) {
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
fn ask_ahead_held(ranges: &[(usize, usize)], held: bool) {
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
fn note_shared(written: &[(usize, u16)]) -> u64 {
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
fn refused_as_view(start: usize, end: usize) -> bool {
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
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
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
fn early() -> Option<std::time::Duration> {
    // A/B runs: the switch turns the asking on (every 2 ms unless the
    // variable says otherwise) and off while the title runs.
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_EARLY") {
        return on.then(|| early_every().unwrap_or(std::time::Duration::from_millis(2)));
    }
    early_every()
}

/// [`early`] by the variable alone.
fn early_every() -> Option<std::time::Duration> {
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
static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// The pieces asked in a round, at most.
const EARLY_MOST: usize = 24;
/// The pages of a piece: 2 MiB.
const EARLY_PIECE: usize = (2 << 20) / PAGE;
/// Told when a submission asked.
static HOT_MOVED: Condvar = Condvar::new();

/// Since the last frame line: pieces asked early, the microseconds of it.
static EARLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`EARLY`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 2] {
    [0, 1].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// A submission's asking found `written` (pages).
fn note_hot(written: &[(usize, u16)]) {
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

fn ask_early(every: std::time::Duration) {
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
fn once_stands() -> bool {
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
/// ranges (`VICTORY_ASK_UNION=1`; off by default; live-toggleable with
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
fn union_on() -> bool {
    #[cfg(test)]
    if let Some(on) = UNION_IN_TEST.get() {
        return on;
    }
    crate::asked_for!("VICTORY_ASK_UNION")
}

#[cfg(test)]
thread_local! {
    /// [`union_on`], for what this thread does.
    static UNION_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Since the last frame line, with [`union_on`]: ranges given, pieces left
/// of them after merging those that share pages (the rest were inside
/// another), kernel runs asked.
#[cfg(feature = "diagnostics")]
static UNION: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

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
fn union_pieces(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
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
fn ask_run_union(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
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
fn ask_union(ranges: &[(usize, usize)]) {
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
fn runs_merged() -> bool {
    crate::toggled_off!("VICTORY_ASK_RUNS_MERGED")
}

/// Lone ranges this near (pages, 256 KiB) are asked together: the walk of
/// the pages between costs less than a call.
const RUNS_MERGED_GAP: usize = (256 << 10) / PAGE;

/// [`ask_once`] after its [`ask_ahead`]: what that left to `writes`, and the
/// asking stands.
fn ask_rest(ranges: &[(usize, usize)], held: bool) {
    let _all = (!held).then(Asking::hold_all);
    let mut ahead = {
        let mut j = journal_mut();
        j.ahead.take()
    };
    // What the first part asked, to look in by halves (with [`tight`] it
    // asked a few hundred runs).
    let mut known = Ahead::new();
    known.set(ahead.clone());
    let before = ahead.len();
    // `ask_ahead` leaves a range that lies alone to `writes`, which asks
    // once per flush: with one asking for the submission that was every
    // such range asked again at each of its 70 flushes (run 76: 2,300
    // askings a frame with the switch on, as without it). They are asked
    // here, once; what is not write-watched stays with `writes`.
    let mut written = Vec::new();
    let merged = runs_merged() || region_gap().is_some();
    let mut lone: Vec<(usize, usize)> = Vec::new();
    for &(start, end) in ranges {
        if start >= end || published(start, end) || refused_as_view(start, end) {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if merged {
            if !known.holds(first, last) {
                lone.push((first, last));
            }
        } else if !known.holds(first, last)
            && !ahead[before..].iter().any(|&(a, b)| a <= first && last <= b)
            && let Some(pages) = kernel_written(first, last)
        {
            written.extend(pages);
            ahead.push((first, last));
        }
    }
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

/// Handles of [`ask_once_standing`]'s askings.
static STANDING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

thread_local! {
    /// This thread prepares a submission beside others ([`alongside`]): its
    /// `ask_once` and `ask_once_end` are about an asking of its own that
    /// stands beside the others', not the journal's one.
    static ALONGSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The handle of the asking this thread's `ask_once` made, 0 if none.
    static MINE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Puts a thread in the mode of [`alongside`] until dropped.
pub(crate) struct Alongside(());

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
fn ask_once_standing(ranges: &[(usize, usize)]) {
    end_standing(MINE.replace(0));
    MINE.set(standing_in(ranges));
}

/// [`ask_once_standing`] without the thread's mode: the handle of the
/// asking that stands, 0 if nothing was asked.
fn standing_in(ranges: &[(usize, usize)]) -> u64 {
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
fn end_standing(handle: u64) {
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
static CARRIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Raised when title memory is mapped, unmapped or remapped: a carried asking
/// made before that is not used again ([`carry_use`]).
static CARRY_BREAKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// [`CARRY_BREAKS`] as it was before the carried asking was made.
static CARRY_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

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
fn carry_told(at: usize, len: usize) {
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
fn carry_break() {
    CARRY_BREAKS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    wrote_by(at, len, 0);
}

/// [`wrote`], through the copy with the id `by` ([`crate::fresh::own`]).
pub(crate) fn wrote_by(at: usize, len: usize, by: u64) {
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

fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() || len == 0 {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere(at / BLOCK * BLOCK, at.saturating_add(len))
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`]. Adds what was
/// asked to `asked` and the pages found written to `written`.
fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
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

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is not write-watched (nor,
/// with `guarded`, view memory, which is then guarded).
/// Diagnostics: nanoseconds of [`writes`] (all threads) in what it does: holding its
/// range, the kernel's answer, the guards, noting in the journal, and in all; how many
/// calls; those that were answered from the journal's earlier asking.
#[cfg(feature = "diagnostics")]
static WR: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

#[cfg(feature = "diagnostics")]
fn wr(i: usize, since: std::time::Instant) {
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
pub(crate) fn writes_above(start: usize, end: usize, guarded: bool, floor: u64) -> Option<(u64, Vec<(usize, u64)>)> {
    #[cfg(feature = "diagnostics")]
    let whole = std::time::Instant::now();
    #[cfg(feature = "diagnostics")]
    WR[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _phase = crate::freeze::enter("write watch: asking (journal, kernel, guards)");
    let r = writes_in(start, end, guarded, floor);
    #[cfg(feature = "diagnostics")]
    crate::origin::watched(
        start,
        end.saturating_sub(start),
        whole.elapsed().as_nanos() as u64,
        r.as_ref().map_or(0, |(n, pages)| pages.iter().filter(|p| p.1 == *n).count() as u64 * PAGE as u64),
    );
    #[cfg(feature = "diagnostics")]
    wr(0, whole);
    r
}

fn writes_in(start: usize, end: usize, guarded: bool, floor: u64) -> Option<(u64, Vec<(usize, u64)>)> {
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
    let ahead = |j: &Journal| j.holder(first, last).map(|number| (number, j.notes.range_above(first, last, floor)));
    // A fresh number and the notes of the range, its parts held meanwhile
    // (renderer port #7, switch or not: who notes shared takes its number
    // holding the parts it notes in).
    let fresh = || {
        let j = journal();
        let held = j.notes.hold(shards_of(first, last), false);
        (next_asking(), held.range_above(first, last, floor))
    };
    if let Some(known) = ahead(&journal()) {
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
        return Some(fresh());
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
    if let Some(known) = ahead(&journal()) {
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
        return Some(fresh());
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
        (now, held.range_above(first, last, floor))
    } else {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.notes.note(page, parts, now);
        }
        (now, j.notes.range_above(first, last, floor))
    };
    #[cfg(feature = "diagnostics")]
    wr(3, noting);
    // Noted: what the guards made clean of it is known by its bits from
    // now on. (The range is still held: no other asking of any of it came
    // between.)
    if guards_asked && light() {
        publish(&pages.iter().map(|p| p.0).collect::<Vec<_>>());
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
pub(crate) struct Look(std::sync::RwLockReadGuard<'static, Journal>);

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

fn nothing_new_in(j: &Journal, start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> bool {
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
    if notes_max() {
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
        return j.notes.all_below(first, last, floor, |page, write| write <= taken[page - first].max(ranged));
    }
    (ranged != 0 || taken.iter().all(|&at| at != 0))
        && j.notes.each(first, last, |page, write| write <= taken[page - first].max(ranged))
}

/// Whether [`nothing_new_in`] skips the journal's parts with no note above
/// what was taken (`VICTORY_NOTES_MAX`, off; ported from
/// maren-halv/VIctory-Fast 79a92c7).
fn notes_max() -> bool {
    crate::toggled_off!("VICTORY_NOTES_MAX")
}

impl Tracked {
    /// Takes changed pages of `[from, to)`, cut to the tracked range. A
    /// partial page stays changed so a later take can read its other bytes.
    pub(crate) fn take(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Vec::new();
        }
        // `VICTORY_NATIVE_R2`: the card's heap is not asked (the kernel cannot say what the title wrote there, and nothing of
        // ours reads it): only the parts outside it.
        if crate::native_r2::owns_range(from, to - from) {
            return crate::native_r2::outside(from, to - from)
                .into_iter()
                .filter(|&(_, len)| len != 0)
                .flat_map(|(at, len)| self.take(at, at + len))
                .collect();
        }
        let Some((_, pages)) = writes(from, to, true) else {
            return Vec::new();
        };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut new: Vec<(usize, u64)> = Vec::new();
        for (page, write) in pages {
            let last = seen.get(&page).copied();
            if last.is_some_and(|last| last >= write) || (page * PAGE).max(from) >= ((page + 1) * PAGE).min(to) {
                continue;
            }
            // Keep partial pages dirty: the caller has not taken the rest.
            if (page * PAGE).max(self.start) >= from
                && ((page + 1) * PAGE).min(self.end) <= to
            {
                seen.insert(page, write);
            }
            new.push((page, last.unwrap_or(0)));
        }
        // Of a page taken before, the parts written since, where they are
        // known (`VICTORY_TAKE_PARTS=0`: the page).
        let parts = if crate::toggled!("VICTORY_TAKE_PARTS") { parts_written(&new) } else { vec![WHOLE; new.len()] };
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (&(page, last), &parts) in new.iter().zip(&parts) {
            let mut parts = if last == 0 { WHOLE } else { parts };
            while parts != 0 {
                let first = parts.trailing_zeros() as usize;
                let past = first + (!(parts >> first)).trailing_zeros() as usize;
                parts &= if past >= PARTS { 0 } else { u16::MAX << past };
                let (start, end) = ((page * PAGE + first * KERNEL_PAGE).max(from), (page * PAGE + past.min(PARTS) * KERNEL_PAGE).min(to));
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some((_, last)) if *last == start => *last = end,
                    _ => ranges.push((start, end)),
                }
            }
        }
        ranges
    }
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Whether the refreshes of host copies go the light way
/// (`VICTORY_LIGHT_REFRESH=0`: as before): view memory nothing wrote since
/// it was last asked about is known by its bits ([`PUBLISHED`]), a copy
/// nothing of whose range changed is told so before any thread is woken
/// for it (`crate::host`, `Shadow::nothing_new`), and the ends of a range,
/// pages the range holds in part, are not copied again at every refresh
/// (`Shadow::copy_stale`).
///
/// A frame asked about view memory some 1,500 times, for nearly all of it
/// to hear that nothing was written, on up to seven threads at once, each
/// asking under the guards' one lock and behind [`ASKING`]'s: 94 ms a frame
/// of all threads' time (run record-1), most of it waiting.
pub(crate) fn light() -> bool {
    crate::toggled!("VICTORY_LIGHT_REFRESH")
}

/// Renderer port #6 (`VICTORY_PORT_GUARD=1`, off by default; read here, and
/// A/B-able in one run with `VICTORY_AB=<s>,VICTORY_PORT_GUARD`): the guards'
/// one lock no longer makes the title's write faults, and the refreshes'
/// looks at view memory, wait for one another.
///
/// What it was (run best-1, Series S, ports 1, 2 and 5 on): some 350 write
/// faults a frame, each taking [`GUARDS`] alone to give one block its write
/// access back, and some 220 refreshes a frame guarding view memory block by
/// block under the same lock (every `VirtualProtect` of theirs under it):
/// 450 waits for the lock, 58-62 ms a frame of all threads' time, 20 of it the
/// refreshes' (2.5-4.5 ms of the submitting thread's), the rest the title's
/// threads, mostly queued behind one another.
///
/// What it is with the switch: [`GUARDS`] is a lock for readers and one
/// writer. The sets of blocks in it are of atomic words, so what changes a
/// block's state needs no lock of all of them: a block's own claim does
/// ([`BUSY`]). A fault, a refresh guarding its range and a block made known
/// by its bits ([`publish`]) take the lock shared and the claims of the
/// blocks they change, so they wait only for those who change the same
/// block (a `VirtualProtect` of it) and for the few things that still take
/// the lock alone (a mapping changed, a kernel read, memory freed, the holes
/// looked at, ...), which take no claims: holding the lock alone, nobody
/// holds one. Who waits for a claim holds no other claim, or only claims of
/// lower blocks (faults take theirs in order); who holds claims and wants
/// more only tries for them (a refresh: what it cannot claim it leaves as it
/// is, written, told so at the next asking), so no two wait for each other.
///
/// Also with the switch:
/// - a block the title writes again soon after each time it was taken rests
///   longer ([`hot_rest`]; `VICTORY_GUARD_HOT=0`: 3 ms as before);
/// - view memory is not asked of the kernel, which refuses it
///   ([`VIEWS`]; ~300 refused askings a frame).
pub(crate) fn port_guard() -> bool {
    #[cfg(test)]
    if PORT_GUARD_IN_TEST.get() {
        return true;
    }
    crate::toggled_off!("VICTORY_PORT_GUARD")
}

/// With renderer port #6: whether a submission's look at which refreshes
/// copy nothing (`Shadow::nothing_new`, before the threads are woken for the
/// others) is made on the threads beside the submitting one, as it already
/// was for more than 256 refreshes (`VICTORY_PORT_GUARD_PLAN=0`: on the
/// submitting thread, as before; A/B-able by that name).
///
/// A look walks the journal's every page ever written in the range; one
/// submission a frame spent up to 6 ms in it alone, the six threads beside it
/// idle (runs lane-1, guard-3).
pub(crate) fn port_guard_plan() -> bool {
    port_guard() && crate::toggled!("VICTORY_PORT_GUARD_PLAN")
}

#[cfg(test)]
thread_local! {
    /// [`hot_rest`] in milliseconds, for what this thread does (0: as set).
    pub(crate) static HOT_IN_TEST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// [`port_guard`], for what this thread does.
    pub(crate) static PORT_GUARD_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The blocks known to be view memory (renderer port #6): guarded by us
/// once, or found a view by [`guard`]. The kernel refuses to ask about them
/// (its write watch is not kept for views), and with the switch such a
/// range goes to the guards at once. Forgotten when the memory is unmapped
/// or freed; a block wrongly here is only looked at by the guards, which
/// find it no view ([`is_view`]) and say the range is not watched.
static VIEWS: Bits = Bits::new();

/// Whether a block of `[first, last)` is known view memory and the kernel
/// need not be asked ([`VIEWS`]).
fn known_views(first: usize, last: usize) -> bool {
    port_guard() && light() && VIEWS.any(first, last)
}

/// The blocks that are read-only by our hand, not written since, and of
/// which the journal holds every write from before that: for those, what
/// [`writes`] answers is in the journal, and neither the kernel, nor the
/// guards' lock, nor [`ASKING`] need be asked.
///
/// Why that is so: a block's bit is set under the guards' lock while the
/// block is clean, by the asking that made it clean, after that asking noted
/// in the journal what it found ([`publish`]). It is cleared under the same
/// lock, before the block becomes writable again ([`open`]) or is forgotten
/// ([`title_memory_remapped`]). So while the bit is set nothing can have
/// written the block through this address, and who sees the bit and looks
/// at the journal after that finds every earlier write in it. A write that
/// comes while the bit is looked at is no different from one that comes just
/// after an asking: the next asking finds the block open.
///
/// So too for the blocks of placeholders that were copied as zeros
/// (`Guards::held`): nothing can be there before the runtime maps it, and
/// it tells of that ([`title_memory_remapped`]) before the title is.
static PUBLISHED: Bits = Bits::new();

/// A block is known by its bit no more ([`PUBLISHED`]): something may have been
/// written there that no asking has told. Tells the dirty epochs
/// ([`crate::dirty`], `VICTORY_DIRTY_PUMP`) after the bit is cleared and before
/// the caller lets the write go through (the protection is given back after
/// this): a copy that certified the block clean, reading the epoch before it
/// looked and the bit after, either sees the bit cleared or finds an event
/// above the epoch it read.
fn unpublish(block: usize) {
    PUBLISHED.clear(block);
    crate::dirty::event(block, block + 1);
}

/// The blocks read-only by our hand, or about to be: set under the guards'
/// lock ahead of the protection, cleared under it when the block is open
/// again. Who finds none set has no guard to open and need not wait for the
/// lock ([`writing`]): some 700 pieces a frame are landed in memory that is
/// no view.
static PROTECTED: Bits = Bits::new();

/// The blocks the title's bytes were put in beside their guards
/// ([`put_beside`]) and that no asking has told as written since. Such a
/// block is as it was else: read-only, clean, and an asking that finds its
/// bit here takes the bit and tells it as written.
///
/// The bit is set when the bytes are in, at every view of the page, and
/// [`PUBLISHED`]'s is cleared after that. So an asking either finds the bit
/// or came before the title's thread went on from its write; and who takes
/// the bit reads the bytes after.
static BESIDE: Bits = Bits::new();

/// How much was put into a block beside its guard since it was last told as
/// written (`crate::titlewrite::MOST`), by a few bits of its number.
static PUT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

fn put_count(block: usize) -> &'static std::sync::atomic::AtomicU32 {
    &PUT[block % PUT.len()]
}

/// Whether [`put_beside`] put it there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Beside {
    Done,
    /// The block has had its share.
    Full,
    /// Not guarded, or there is no other way to its page, or the runtime is
    /// changing a mapping.
    Cannot,
}

/// Whether a block of `[at, at + len)` is (or is about to be) read-only by
/// our hand. `len` is not 0.
#[inline]
pub(crate) fn guards_any(at: usize, len: usize) -> bool {
    PROTECTED.any(at / BLOCK, (at.saturating_add(len) - 1) / BLOCK + 1)
}

/// The title's bytes for a guarded block, put in by `put` at our own view of
/// the same page: it is given what to add to an address of the block (as by
/// `wrapping_add`). `weight`: how much of the block's share it is.
pub(crate) fn put_beside(block: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    use std::sync::atomic::Ordering::Relaxed;
    if !light() || !view_guard() || !PROTECTED.any(block, block + 1) {
        return Beside::Cannot;
    }
    let count = put_count(block);
    if count.load(Relaxed) + weight > crate::titlewrite::MOST {
        return Beside::Full;
    }
    // No mapping changes until all is told: a view of the page that came
    // after the look at them would not be.
    let Some(_reading) = title_memory_reading_now() else {
        return Beside::Cannot;
    };
    let Some((page, shown)) = crate::inplace::beside_page(block * BLOCK) else {
        return Beside::Cannot;
    };
    put(page.wrapping_sub(block * BLOCK));
    count.fetch_add(weight, Relaxed);
    for view in shown.iter().filter(|&&view| view != 0) {
        BESIDE.set(view / BLOCK);
    }
    for view in shown.iter().filter(|&&view| view != 0) {
        unpublish(view / BLOCK);
    }
    Beside::Done
}

/// A faulting store of the title's leaves `block` as it is: whether it may be
/// left out (until that has been so often, since the block was taken, that
/// the faults cost more than opening it).
pub(crate) fn nothing_put(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let count = put_count(block);
    count.load(Relaxed) < crate::titlewrite::MOST && count.fetch_add(1, Relaxed) < crate::titlewrite::MOST
}

/// Blocks of the chunk area that are guarded in the books alone (`VICTORY_NATIVE_RING=2`): no call made them
/// read-only, so none is made to open them.
static RING_SOFT: Bits = Bits::new();

/// Whether stage 2 is live now: armed and not given up, and (with `VICTORY_RING_LIVE` named in `VICTORY_AB`,
/// `VICTORY_RING_LIVE=1`) in a phase where it is on. Without that variable it is live for the whole run.
pub(crate) fn ring_on() -> bool {
    victory_core::ring::active() && ring_live()
}

fn ring_live() -> bool {
    static NAMED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*NAMED.get_or_init(|| std::env::var_os("VICTORY_RING_LIVE").is_some()) || crate::toggled_off!("VICTORY_RING_LIVE")
}

/// The title thread closes a list (stage 2): notes what it wrote, or, when an A/B phase turned the ring off, gives
/// the blocks guarded in the books alone back to the guards once.
pub(crate) fn ring_close() {
    static WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !victory_core::ring::active() {
        return;
    }
    if ring_live() {
        WAS.store(true, std::sync::atomic::Ordering::Relaxed);
        ring_noted(&victory_core::ring::closed());
    } else if WAS.swap(false, std::sync::atomic::Ordering::Relaxed) {
        ring_off();
    }
}

/// `VICTORY_NATIVE_RING=2`: the title thread closed a list; `ranges` are what it wrote since its last close
/// (the oracle's word). The blocks are opened as by a fault, and noted written: the copy of the list's
/// submission takes them. Called on the title's thread, before the list is handed on.
pub(crate) fn ring_noted(ranges: &[(usize, usize)]) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| victory_core::ring::set_check(crate::shadow::Shadow::ring_judge));
    let mut last = usize::MAX;
    for &(from, to) in ranges {
        // `VICTORY_NATIVE_R2`: the part inside the card's heap has no host copy to take and no guard to open.
        let parts = if crate::native_r2::owns_range(from, to.saturating_sub(from)) {
            crate::native_r2::outside(from, to.saturating_sub(from)).map(|(at, len)| (at, at + len))
        } else {
            [(from, to), (0, 0), (0, 0)]
        };
        for (from, to) in parts {
            for block in from / BLOCK..to.div_ceil(BLOCK) {
                if block != last {
                    open_faulted_work(block * BLOCK);
                    last = block;
                }
            }
        }
    }
}

/// The ring is given up: the blocks guarded in the books alone are opened (and so copied at the next asking), and
/// guarded for real from the next guarding on.
pub(crate) fn ring_off() {
    let g = guards();
    let Some((lo, hi)) = victory_core::ring::area() else { return };
    for block in lo / BLOCK..hi.div_ceil(BLOCK) {
        if RING_SOFT.any(block, block + 1) {
            RING_SOFT.clear(block);
            PROTECTED.clear(block);
            g.protected.remove(block);
            g.clean.remove(block);
            unpublish(block);
            g.opened(block);
        }
    }
}

/// The title is about to write block by block around `at`: as by a fault.
pub(crate) fn opened_for_writing(at: usize) {
    open_faulted(at);
}

/// Opens the guarded block at `at` for a write of the title's that faulted
/// there (or is about to be made), and notes it opened: how many blocks were
/// opened (0: it was not guarded, or another thread opened it first), and how
/// long the guards' lock was waited for.
///
/// With renderer port #6 the lock is taken shared and the claims of the block
/// and of its page's other views are waited for, in order: the block's state
/// is changed by nobody else meanwhile, and other faults go on beside this.
fn open_faulted(at: usize) -> (usize, std::time::Duration) {
    #[cfg(feature = "diagnostics")]
    {
        let began = std::time::Instant::now();
        let r = open_faulted_work(at);
        crate::origin::fault(at, began.elapsed().as_nanos() as u64);
        r
    }
    #[cfg(not(feature = "diagnostics"))]
    open_faulted_work(at)
}

fn open_faulted_work(at: usize) -> (usize, std::time::Duration) {
    let block = at / BLOCK;
    let began = std::time::Instant::now();
    if !port_guard() {
        let g = guards();
        let waited = began.elapsed();
        let opened = open(&g, at, at + 1);
        if opened != 0 {
            g.opened(block);
        }
        return (opened, waited);
    }
    let g = guards_shared();
    let waited = began.elapsed();
    PORT6.fault_wait_ns.fetch_add(waited.as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    let mut views: Vec<usize> = vec![block];
    loop {
        let _claims = Claims::wait_for(&views);
        if !g.protected.contains(block) {
            return (0, waited);
        }
        let given = if g.aliased.contains(block) {
            // (The views as the table has them now, as `open` looks them up;
            // a view mapped after this opens what is guarded of the page
            // again, holding the lock alone: `views_mapped`.)
            let mut now: Vec<usize> = crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect();
            now.push(block);
            now.sort_unstable();
            now.dedup();
            if now.iter().any(|b| views.binary_search(b).is_err()) {
                // Their claims too, in order: again.
                views = now;
                continue;
            }
            Some(now)
        } else {
            None
        };
        let opened = open_given(&g, at, at + 1, given.as_deref());
        if opened != 0 {
            g.opened(block);
            PORT6.faults.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        return (opened, waited);
    }
}

/// An asking made blocks of `pages` clean and noted them in the journal.
fn publish(pages: &[usize]) {
    if port_guard() {
        // A block's claim while its bit is set: a fault opening it meanwhile
        // clears the bit after this sets it, never before.
        let g = guards_shared();
        for &page in pages {
            let _claim = Claims::wait_for(&[page]);
            if g.clean.contains(page) || g.held.contains(page) {
                PUBLISHED.set(page);
                if BESIDE.any(page, page + 1) {
                    unpublish(page);
                }
            }
        }
        return;
    }
    let g = guards();
    for &page in pages {
        if g.clean.contains(page) || g.held.contains(page) {
            PUBLISHED.set(page);
            // (Put there since: whoever did clears the bit after this is
            // set, or its own bit is found here.)
            if BESIDE.any(page, page + 1) {
                unpublish(page);
            }
        }
    }
}

/// Whether placeholders are known for what they are (`VICTORY_KNOWN_HOLES=0`:
/// every hole is looked at at every asking, as before).
///
/// Most ranges asked about have holes, reservations the title maps its pages
/// into as it streams (231,000 regions, 1,125 of a frame's 1,530 asked view
/// ranges, run next1-1). Such a range was never known whole: each asking put
/// a question to Windows for each of its holes, under the guards' lock, and
/// 111 ms a frame of all threads' time went into waiting for that lock.
fn known_holes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KNOWN_HOLES").is_none_or(|v| v != "0") && light())
}

/// Whether `block` lies in a placeholder: a reservation in which pages come
/// to be only by mapping a view (or an allocation) in its place, which an
/// ordinary commit cannot do.
fn placeholder(block: usize) -> bool {
    /// `MEMORY_REGION_INFORMATION` (ntddk).
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        allocation_base: usize,
        allocation_protect: u32,
        region_type: u32,
        region_size: usize,
        commit_size: usize,
        partition_id: usize,
        node_preference: usize,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    // (Class 3 answers with the kind of memory in that word, not the flags.)
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    const PLACEHOLDER_RESERVATION: u32 = 1 << 8;
    let mut region = Region::default();
    // SAFETY: the answer's room and its size.
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (block * BLOCK) as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<Region>(),
            std::ptr::null_mut(),
        )
    };
    status >= 0 && region.region_type & PLACEHOLDER_RESERVATION != 0
}

/// Whether [`title_memory_allocated`] and [`look_at_holes`] inspect `g.held`
/// under a shared `GUARDS.read()` lock first (`VICTORY_HOLES_SHARED=1`, off by
/// default, read once) instead of taking exclusive `GUARDS.write()` every frame
/// or allocation.
fn holes_shared() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HOLES_SHARED").is_some_and(|v| v == "1"))
}

/// The runtime gave the title memory at `[at, at + len)`, allocated or
/// committed: what was known of holes there is asked again.
pub fn title_memory_allocated(at: usize, len: usize) {
    if len == 0 || !known_holes() {
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    if holes_shared() && !guards_shared().held.0.any(first, last) {
        crate::dirty::event_span(at, len);
        return;
    }
    let g = guards();
    let blocks: Vec<usize> = g.held.range(first..last).collect();
    for block in blocks {
        g.held.remove(block);
        unpublish(block);
    }
    drop(g);
    crate::dirty::event_span(at, len);
}

/// Once a frame: a hundredth of the known holes are looked at, in case one
/// was filled with nobody telling ([`title_memory_allocated`],
/// [`title_memory_remapped`]), which no title we know does.
pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let sample = |g: &Guards| -> Vec<usize> {
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let blocks = if holes_shared() { sample(&guards_shared()) } else { sample(&guards()) };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            // (Or unmapped memory was mapped since the part was taken: told
            // already, and forgotten.)
            let g = guards();
            if g.held.remove(block) {
                unpublish(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    // Info: the guard is forgotten here and the block told
                    // as written, so nothing is lost; the line only names a
                    // title that fills a placeholder without the runtime.
                    tracing::info!(
                        address = format_args!("{:#x}", block * BLOCK),
                        id = "E-GPU-WATCH-PLACEHOLDER-TITLE-S-FILLED",
                        "a placeholder of the title's was filled with nobody telling (VICTORY_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}

/// Whether a block of `[start, end)` is view memory read-only by our hand:
/// the kernel keeps no written pages of it and would refuse an asking.
pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

/// [`published`] for the write-behind pump's certificates
/// ([`crate::dirty`]): whether the guards know all of `[start, end)` clean,
/// and the journal holds every write of it.
pub(crate) fn known_clean(start: usize, end: usize) -> bool {
    start < end && published(start, end)
}

/// How long a block the title wrote must have been quiet before the
/// write-behind pump copies it ([`crate::dirty`]): what a block rests after a
/// fault ([`rest`], or [`hot_rest`] if longer), and half a millisecond more,
/// so that the pump's asking finds the block closed again and guards it.
pub(crate) fn pump_quiet() -> std::time::Duration {
    rest().max(hot_rest()) + std::time::Duration::from_micros(500)
}

/// Whether nothing of `[start, end)` can have been written since an asking
/// noted it in the journal ([`PUBLISHED`]).
fn published(start: usize, end: usize) -> bool {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (In this order: who puts something in beside a guard sets the one bit,
    // then clears the other, which an asking that is publishing the block may
    // just be setting.)
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last)
}

/// Since the last frame line: what asking about title memory was. Kernel
/// askings and the KiB they walked; view ranges answered by their bits, by
/// the guards whole clean, and block by block; blocks made read-only; blocks
/// opened by ourselves; nanoseconds waiting for the guards' lock and
/// nanoseconds of changing protections (all threads); questions to Windows
/// about holes; kernel askings refused; nanoseconds in kernel askings; the
/// 4 KiB pages they found written; the calls that changed protections of
/// title memory (`VirtualProtect`, all kinds); the blocks the calls of
/// [`unguard`] opened (against those calls: how well [`open_runs`] joins).
#[cfg(feature = "diagnostics")]
static ASKS: [std::sync::atomic::AtomicU64; 15] = [const { std::sync::atomic::AtomicU64::new(0) }; 15];

#[cfg(feature = "diagnostics")]
fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 15] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The guards' lock, the wait for it counted.
fn guards_timed() -> std::sync::RwLockWriteGuard<'static, Guards> {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// [`guards_shared`], the wait for it counted.
fn guards_timed_shared() -> std::sync::RwLockReadGuard<'static, Guards> {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards_shared();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// A set of blocks, a bit each: a fault, or a look at a range of thousands of
/// blocks, is a few words of it and no walk through a tree of every guarded
/// block there is. Of atomic words (renderer port #6): a thread holding
/// [`GUARDS`] shared changes the bits of the blocks it holds the claims of
/// ([`BUSY`]), while others read and change other blocks' bits of the same
/// words. Who holds the lock alone sees and changes them as before.
struct Blocks(Bits);

impl Blocks {
    /// The blocks of 4 GiB (a piece of [`Bits`]).
    #[cfg(test)]
    const IN_PIECE: usize = Bits::WORDS * 64;

    const fn new() -> Blocks {
        Blocks(Bits::new())
    }

    fn word(&self, word: usize) -> u64 {
        self.0.word(word)
    }

    fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    /// Whether it was not there.
    fn insert(&self, block: usize) -> bool {
        self.0.set_was(block) == Some(false)
    }

    /// Whether it was there.
    fn remove(&self, block: usize) -> bool {
        self.0.clear_was(block)
    }

    fn insert_all(&self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    /// Those of `range`, in order.
    fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        // (Exclusive. No block's number is near the top.)
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .max(first);
        self.0.set_in(first, last)
    }

    fn len(&self) -> usize {
        self.0.count()
    }
}

/// The bits of a word that are set, by number.
struct BitsOf(u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// Whether a write fault opens the view that was written and leaves the
/// page's other views read-only, not clean any more
/// (`VICTORY_OPEN_ONE_VIEW=0`: opens them all, as before).
///
/// The others were opened (a change of protection each, under the guards'
/// lock, with other faults waiting) and made read-only again when the page
/// was next taken, though the title writes through one of them: 586 faults a
/// frame opened 880 blocks (run faults-1). A write through one left as it was
/// faults, and opens it.
fn open_one_view() -> bool {
    crate::toggled!("VICTORY_OPEN_ONE_VIEW")
}

/// How long a block the title has just opened by a write is left open by
/// those that take it (`VICTORY_GUARD_REST=<microseconds>`, 3,000 unless
/// given; `0`: not at all, as before).
///
/// 220 of a frame's 586 faults came within 3 ms after a refresh had taken the
/// block and made it read-only, while the title was still writing it, and
/// what a refresh takes is asked about again by the next within a millisecond
/// (run faults-1): made read-only, written, opened, up to a dozen times a
/// frame. A block that rests counts as written at each asking, so nothing is
/// missed; it is read-only at the first asking after its rest, which the
/// title's later writes are seen by.
fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("VICTORY_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            std::env::var("VICTORY_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    /// [`rest`], for what this thread asks.
    static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

struct Guards {
    /// Blocks we made read-only.
    protected: Blocks,
    /// Of those, the ones not written since a copy took them.
    clean: Blocks,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: Blocks,
    /// Of those, the ones in placeholders ([`known_holes`]).
    held: Blocks,
    /// Blocks that were absent and turned out to be other memory than views
    /// when something was there again: never guarded, copied every time.
    foreign: BTreeSet<usize>,
    /// Blocks the runtime has unmapped in a change not yet done
    /// ([`title_memory_unmapping`]). Not in the sets above, and left as they
    /// are by [`guard`], which reports them written. Active kernel writes
    /// ([`kernel_writing`]) live in [`KERNEL_WRITES`] so streaming readers do
    /// not take `GUARDS` exclusively on every request.
    changing: Vec<(usize, usize)>,
    /// Blocks whose page is shown at other addresses too and that were made
    /// read-only together with those (which are in it as well): what opens
    /// one opens them all. (A write's range can be huge, `fread`'s, so only
    /// these are looked up.)
    aliased: Blocks,
    /// Blocks opened by a write fault, and when ([`rest`]); and how hot each
    /// is ([`hot_rest`]). Behind a lock of its own: faults note in it holding
    /// [`GUARDS`] shared.
    opened: Mutex<std::collections::HashMap<usize, Opened, std::hash::BuildHasherDefault<PageHash>>>,
}

/// When a write fault opened a block, and how often it had been written again
/// soon after it was taken ([`hot_rest`]).
#[derive(Clone, Copy)]
struct Opened {
    at: std::time::Instant,
    hot: u8,
}

/// How long a block the title writes again soon after each time it is taken
/// rests at most (renderer port #6, `VICTORY_GUARD_HOT=<ms>`; unset or 0:
/// off, [`rest`] for all). A block opened by a fault within its rest and
/// 50 ms more after it last was rests twice as long the next time, up to
/// this; one that stayed clean longer rests [`rest`] again. Such a block is
/// told as written at every asking while it rests (as a resting block always
/// was), so what is missed is nothing; what it costs is a look at its bytes
/// at every refresh of a copy over it instead of a protection change and a
/// fault each time.
fn hot_rest() -> std::time::Duration {
    #[cfg(test)]
    if HOT_IN_TEST.get() != 0 {
        return std::time::Duration::from_millis(HOT_IN_TEST.get());
    }
    #[cfg(feature = "ab")]
    if crate::ab::pick("VICTORY_GUARD_HOT") == Some(false) {
        return std::time::Duration::ZERO;
    }
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *MS.get_or_init(|| {
        std::env::var("VICTORY_GUARD_HOT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0).min(1000)
    });
    if ms == 0 || !port_guard() {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::from_millis(ms)
}

impl Opened {
    /// How long a block opened so rests.
    fn rest(&self, rest: std::time::Duration) -> std::time::Duration {
        if self.hot == 0 || rest.is_zero() {
            return rest;
        }
        let most = hot_rest();
        if most.is_zero() {
            return rest;
        }
        rest.saturating_mul(1 << self.hot.min(16)).min(most.max(rest))
    }
}

/// Blocks `(first, past_last)` currently being written by the kernel
/// ([`kernel_writing`]). Kept outside `GUARDS` so `kernel_writing` and its
/// `Drop` do not contend for an exclusive `GUARDS.write()` lock against list
/// threads, submit, and title write faults.
static KERNEL_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static KERNEL_WRITES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

impl Guards {
    fn left_alone(&self, block: usize) -> bool {
        if self.changing.iter().any(|&(first, last)| (first..last).contains(&block)) {
            return true;
        }
        if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return false;
        }
        let kw = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        kw.iter().any(|&(first, last)| (first..last).contains(&block))
    }

    /// Whether `block` is left open for now: the title has just written it.
    fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        if rest.is_zero() {
            return false;
        }
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        opened.get(&block).is_some_and(|o| {
            let elapsed = o.at.elapsed();
            let longer = o.rest(rest);
            if elapsed >= rest && elapsed < longer {
                PORT6.rested_hot.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            elapsed < longer
        })
    }

    /// A write fault opened `block`.
    fn opened(&self, block: usize) {
        const MANY: usize = 1 << 13;
        let rest = rest();
        let mut opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        if opened.len() >= MANY {
            let keep = std::time::Duration::from_millis(50).max(hot_rest() + std::time::Duration::from_millis(50));
            opened.retain(|_, o| o.at.elapsed() < keep);
            if opened.len() >= MANY {
                opened.clear();
            }
        }
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        let now = std::time::Instant::now();
        let hot = match opened.get(&block) {
            // Written again within its rest and a little more: hotter.
            Some(o) if !hot_rest().is_zero() && now.duration_since(o.at) < o.rest(rest) + std::time::Duration::from_millis(50) => {
                PORT6.hot.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                o.hot.saturating_add(1).min(16)
            }
            _ => 0,
        };
        opened.insert(block, Opened { at: now, hot });
    }
}

/// Read by many threads at once with renderer port #6 ([`port_guard`]), held
/// alone otherwise and by what changes more than single blocks' states.
static GUARDS: RwLock<Guards> = RwLock::new(Guards {
    protected: Blocks::new(),
    clean: Blocks::new(),
    absent: Blocks::new(),
    held: Blocks::new(),
    foreign: BTreeSet::new(),
    changing: Vec::new(),
    aliased: Blocks::new(),
    opened: Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())),
});

/// The guards, alone.
fn guards() -> std::sync::RwLockWriteGuard<'static, Guards> {
    if let Ok(g) = GUARDS.try_write() {
        return g;
    }
    waited(3, || GUARDS.write().unwrap_or_else(|e| e.into_inner()))
}

/// The guards, shared (renderer port #6): what changes a block's state holds
/// its claim ([`Claims`]).
fn guards_shared() -> std::sync::RwLockReadGuard<'static, Guards> {
    if let Ok(g) = GUARDS.try_read() {
        return g;
    }
    waited(3, || GUARDS.read().unwrap_or_else(|e| e.into_inner()))
}

/// The 4 KiB pages of title memory that what shaders wrote was put into,
/// and the frame it last was: in pieces made when first needed and never let
/// go. Some 20,000 pages a frame are noted by the relay and the landing
/// threads: in a map behind one lock that was 309 waits for it and 280 looks
/// at its table in the 40 s of a profile, as many as all else of the landings'
/// notes (run faults-5).
struct Landed([std::sync::atomic::AtomicPtr<LandedPiece>; Landed::PIECES]);

/// Of 256 MiB: the frame (its low 31 bits and one), 0 for never.
type LandedPiece = [std::sync::atomic::AtomicU32; Landed::PAGES];

impl Landed {
    const PAGES: usize = 1 << 16;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 19;

    fn stamp(frame: u64) -> u32 {
        (frame as u32 & 0x7fff_ffff) + 1
    }

    fn note(&self, page: usize, frame: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<LandedPiece> = Box::new([const { std::sync::atomic::AtomicU32::new(0) }; Landed::PAGES]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    // SAFETY: made just now, and another thread's is there.
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        // SAFETY: a piece, which is never freed.
        let at = unsafe { &(&*piece)[page % Landed::PAGES] };
        let stamp = Landed::stamp(frame);
        // (Most are noted several times a frame: no write then.)
        if at.load(Relaxed) != stamp {
            at.store(stamp, Relaxed);
        }
    }

    /// Whether `page` was noted in a frame from `since` on, up to `now`.
    fn since(&self, page: usize, since: u64, now: u64) -> bool {
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return false;
        };
        // SAFETY: null, or a piece, which is never freed.
        let Some(piece) = (unsafe { place.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
            return false;
        };
        let stamp = piece[page % Landed::PAGES].load(std::sync::atomic::Ordering::Relaxed);
        stamp != 0 && u64::from(Landed::stamp(now).wrapping_sub(stamp) & 0x7fff_ffff) <= now.saturating_sub(since)
    }
}

static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);

/// What shaders wrote is about to go into title memory at `[at, at + len)`.
pub(crate) fn landing(at: usize, len: usize) {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::card_wrote(at, len);
    {
        let frame = crate::frame::current();
        let (first, last) = (at / KERNEL_PAGE, (at + len.max(1) - 1) / KERNEL_PAGE);
        (first..=last).for_each(|page| LANDED.note(page, frame));
        for (block, others) in elsewhere(at, len) {
            let block = block / KERNEL_PAGE;
            let here = first.max(block)..=last.min(block + BLOCK / KERNEL_PAGE - 1);
            for other in others {
                here.clone().for_each(|page| LANDED.note(page - block + other / KERNEL_PAGE, frame));
            }
        }
    }
    writing_as(writers::Writer::Landed, at, len);
    // (The bytes go in after this returns; the event is after the opening, and
    // a block a refresh guards between the two faults for them, an event too.)
    crate::dirty::event_span(at, len);
}


/// What shaders wrote went into title memory through another view of the
/// same pages (`crate::inplace::beside`): `pages` (of 4 KiB, by number)
/// hold some of it, all of them in `spans` (address, bytes).
///
/// Nothing faulted and no guard was opened. A guarded block stays read-only,
/// clean, and known by its bit ([`PUBLISHED`]), all of which say that the
/// title wrote nothing there: our write is an entry of the journal, which
/// every answer about the block comes from, the quick ones and the guards'
/// alike (a block whose guard is off they report anyway). So neither the
/// guards' lock nor a protection is touched here, or by the next refresh.
/// Noted after the bytes are in, never before: a copy that read the block
/// before they were did so with the number of an asking made before that,
/// which is under the one given here, and takes it again; noted before, a
/// copy could read the older bytes with a number above the note's.
///
/// Returns the note's number, and for each 64 KiB block noted the number of
/// the block's last write before (0: none is known).
pub(crate) fn landed_beside(pages: &[usize], spans: &[(usize, usize)]) -> (u64, Vec<(usize, u64)>) {
    let mut before = Vec::with_capacity(spans.len());
    let noted;
    // The same pages at other addresses: copies of the memory there have not
    // what was put in either.
    let elsewhere: Vec<(usize, Vec<usize>)> = spans.iter().flat_map(|&(at, len)| elsewhere(at, len)).collect();
    {
        let frame = crate::frame::current();
        for &page in pages {
            LANDED.note(page, frame);
        }
        for (block, others) in &elsewhere {
            let first = block / KERNEL_PAGE;
            for &page in pages.iter().filter(|&&page| (first..first + BLOCK / KERNEL_PAGE).contains(&page)) {
                others.iter().for_each(|other| LANDED.note(page - first + other / KERNEL_PAGE, frame));
            }
        }
    }
    {
        let mut blocks: Vec<(usize, u16)> = Vec::with_capacity(spans.len());
        for &page in pages {
            let (block, part) = (page / PARTS, 1u16 << (page % PARTS));
            match blocks.last_mut() {
                Some((last, parts)) if *last == block => *parts |= part,
                _ => blocks.push((block, part)),
            }
        }
        let others = || elsewhere.iter().flat_map(|(_, others)| others.iter().map(|other| other / PAGE));
        if port_journal() {
            // Renderer port #7: shared, the parts of its pages held.
            let j = journal();
            let mut held = j.notes.hold(shards_of_pages(blocks.iter().map(|b| b.0).chain(others())), true);
            let now = next_asking();
            noted = now;
            for (block, parts) in blocks {
                before.push((block, held.note(block, parts, now)));
            }
            for other in others() {
                held.note(other, WHOLE, now);
            }
            PORT7.shared_notes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else {
            let mut j = journal_mut();
            let now = next_asking();
            noted = now;
            for (block, parts) in blocks {
                before.push((block, j.notes.note(block, parts, now)));
            }
            for other in others() {
                j.notes.note(other, WHOLE, now);
            }
        }
    }
    for &(at, len) in spans {
        // A placed texture there changes with no descriptor written.
        writers::told(writers::Writer::Beside, at, len);
        crate::descriptor::host::remapped(at, len);
    }
    for other in elsewhere.into_iter().flat_map(|(_, others)| others) {
        writers::told(writers::Writer::Beside, other, BLOCK);
        crate::descriptor::host::remapped(other, BLOCK);
        crate::dirty::event_span(other, BLOCK);
    }
    // After the notes (and the bytes, which are in): nothing faulted here, so
    // the dirty epochs are told by this alone.
    for &(at, len) in spans {
        crate::dirty::event_span(at, len);
    }
    (noted, before)
}

/// Whether every write of the title's to 64 KiB block `block` so far is in
/// the journal ([`PUBLISHED`]).
pub(crate) fn block_published(block: usize) -> bool {
    published(block * BLOCK, (block + 1) * BLOCK)
}

/// Whether shaders' writes went into a page of `[at, at + len)` in the last
/// `frames` frames.
pub(crate) fn landed_lately(at: usize, len: usize, frames: u64) -> bool {
    let now = crate::frame::current();
    (at / 4096..=(at + len.max(1) - 1) / 4096).any(|page| LANDED.since(page, now.saturating_sub(frames), now))
}

/// Whether every block of `[at, at + len)` is view memory written since a
/// host copy last took it: guarded then, and the guard is off. (Written by
/// the title, or by us putting a flight's shader writes into it, if not
/// beside the guard, [`landed_beside`].) Not for
/// blocks no copy ever took, which were never guarded: the caller's range
/// lies in a copy a flight was given, which took all of it. (Nor for blocks
/// read-only by way of another view of their page: whether they were written
/// since is not known.)
pub(crate) fn written_since_taken(at: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let g = guards();
    (at / BLOCK..=(at + len - 1) / BLOCK)
        .all(|b| !g.clean.contains(b) && !g.absent.contains(b) && !g.protected.contains(b))
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them. `None` if the memory is not a view.
/// Whether the looks of [`guard`] (which blocks of a range are clean or
/// holes: a question, nothing changed) take [`GUARDS`] shared, as with
/// renderer port #6, also without it (`VICTORY_GUARD_LOOK_SHARED=1`; off by
/// default; A/B-able with `VICTORY_AB=<s>,VICTORY_GUARD_LOOK_SHARED`). Alone,
/// every look of a refresh waited for the lock behind each other's, and the
/// title's faults', changes of protections: "looking at what is not clean" was
/// 5-8 ms a frame over the threads (run ab4). The sets are words read
/// atomically and nothing is kept from the look to the change that follows
/// (the lock is let go between them).
fn look_shared() -> bool {
    if port_guard() {
        return true;
    }
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_GUARD_LOOK_SHARED") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GUARD_LOOK_SHARED"))
}

fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards" (run 58).
    // `VICTORY_GUARD_ASK=1` asks every time, as before.
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let known = !*ASK.get_or_init(|| std::env::var_os("VICTORY_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1) || {
            // (Renderer port #6: shared, a look only.)
            let of = |g: &Guards| g.protected.contains(first) || g.absent.contains(first);
            if look_shared() { of(&guards_timed_shared()) } else { of(&guards_timed()) }
        });
    #[cfg(feature = "diagnostics")]
    WR[7].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    let view = known || is_view(start, end);
    #[cfg(feature = "diagnostics")]
    wr(8, t);
    if !view {
        return None;
    }
    install();
    // The holes that an ordinary commit may have filled, with no word of the
    // runtime's. Windows is asked with the lock not held (the range is, no
    // other thread asks about it: `ASKING`); what the runtime tells meanwhile
    // takes the block out of the set, and it is looked at as any other.
    let unsure: Vec<usize> = {
        let of = |g: &Guards| -> Option<Vec<usize>> {
            if g.clean.range(first..last).count() == last - first && !BESIDE.any(first, last) {
                return None;
            }
            Some(g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect())
        };
        // (Renderer port #6: shared, a look only. A block a fault opens
        // meanwhile was clean, read-only and unwritten when looked at.)
        #[cfg(feature = "diagnostics")]
        let t = std::time::Instant::now();
        let unsure = if look_shared() { of(&guards_timed_shared()) } else { of(&guards_timed()) };
        #[cfg(feature = "diagnostics")]
        wr(9, t);
        match unsure {
            Some(unsure) => unsure,
            None => {
                // Nothing written, mapped or new since the range was last taken.
                #[cfg(feature = "diagnostics")]
                tally(3, 1);
                return Some(Vec::new());
            }
        }
    };
    let mut came: Vec<(usize, bool)> = Vec::new();
    let mut uncommitted_until = first;
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    for block in unsure {
        // One question for the blocks of a region.
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block >= uncommitted_until {
            // The hole may have been given up, and its address be the
            // title's heap's, or code's, now: not ours to guard.
            came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
        }
    }
    #[cfg(feature = "diagnostics")]
    wr(10, t);
    let rest = rest();
    if port_guard() {
        // (Renderer port #6: known for a view from now on.)
        if !VIEWS.all(first, last) {
            (first..last).for_each(|block| VIEWS.set(block));
        }
        #[cfg(feature = "diagnostics")]
        let t = std::time::Instant::now();
        let r = guard_shared(first, last, &came, rest);
        #[cfg(feature = "diagnostics")]
        wr(12, t);
        return Some(r);
    }
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    let mut g = guards_timed();
    #[cfg(feature = "diagnostics")]
    wr(11, t);
    #[cfg(feature = "diagnostics")]
    let t = std::time::Instant::now();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    // The range's blocks that are neither clean nor known to be holes. A
    // frame asks about some 10 GB of view memory, 150,000 blocks, nearly all
    // clean.
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            protect(&g, from, to);
            run = None;
            // Faults of the title's wait for the lock: each block is done on
            // its own, and looked at anew below.
            drop(g);
            g = guards_timed();
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            // Read-only by way of another view of its page, or not clean
            // because one could not be made so. (Or clean, and bytes were put
            // in beside the guard: it stays.)
            if let Some((from, to)) = run.take() {
                protect(&g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            if cover(&g, block, block + 1, None) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect(&g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect(&g, from, to);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    wr(12, t);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    Some(written)
}

/// The rest of [`guard`] with renderer port #6: the lock shared, and a
/// block's claim held while its state changes. What a fault opens meanwhile
/// is opened before or after the block's state is looked at and changed,
/// never in between; a block whose claim another holds (a fault, a cover of
/// another range's) is left as it is, written: told so now, and looked at
/// again at the next asking.
fn guard_shared(first: usize, last: usize, came: &[(usize, bool)], rest: std::time::Duration) -> Vec<usize> {
    if !came.is_empty() {
        // (Changes no block's protection: the sets of what is where.)
        let mut g = guards_timed();
        for &(block, view) in came {
            if g.absent.remove(block) && !view {
                g.foreign.insert(block);
            }
        }
    }
    PORT6.guards.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let g = guards_timed_shared();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            protect_claimed(&g, from, to);
            run = None;
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            if let Some((from, to)) = run.take() {
                protect_claimed(&g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            // (No other claim is held here.)
            let mut claims = Claims::wait_for(&[block]);
            if g.protected.contains(block) && !g.clean.contains(block) && cover(&g, block, block + 1, Some(&mut claims)) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect_claimed(&g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect_claimed(&g, from, to);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    written
}

/// [`protect`] of `[from, to)` with the lock shared: of the blocks whose
/// claims can be had now, each run, its other views' blocks only where their
/// claims can be had too.
fn protect_claimed(g: &Guards, from: usize, to: usize) {
    let mut claims = Claims::none();
    let mut start = None;
    for block in from..to {
        if claims.try_one(block) {
            start.get_or_insert(block);
        } else if let Some(s) = start.take() {
            protect_run(g, s, block, &mut claims);
        }
    }
    if let Some(s) = start {
        protect_run(g, s, to, &mut claims);
    }
}

fn protect_run(g: &Guards, from: usize, to: usize, claims: &mut Claims) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to, Some(claims));
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (run 54: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
/// `VICTORY_GUARD_HOLES=0` looks at the first address only, as before.
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| std::env::var_os("VICTORY_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours), or
        // the answer as it was before.
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent. The same physical pages
/// at every other view of them are made read-only too: a write through
/// one of those is this memory written, and only a fault can say so.
/// `VICTORY_VIEW_GUARD=0` leaves the other views as they are, as before.
fn protect(g: &Guards, from: usize, to: usize) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to, None);
}

/// Views of one page past which its views are not guarded together.
pub(crate) const MANY_VIEWS: usize = 64;

/// Whether all the views of a guarded page are guarded together
/// (`VICTORY_VIEW_GUARD`).
fn view_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_GUARD").is_none_or(|v| v != "0"))
}

/// Diagnostics: blocks guarded together with their other views, blocks
/// opened because another view of theirs was written, and blocks opened
/// because a view of theirs was mapped; since the start.
#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the blocks `[from, to)`, which are read-only by our hand where they
/// can be: every other view of their pages is made read-only too. Where one
/// cannot be (the kernel writes through it now, or the runtime is changing
/// it), a write through it would not be seen: that block is not clean, and
/// told as written at every asking, until it can. Whether all are covered.
///
/// With the lock shared (renderer port #6), `claims` holds the claims of
/// `[from, to)`'s blocks, and gets those of the other views' blocks it can
/// have now; a view whose block's claim cannot be had is not covered.
fn cover(g: &Guards, from: usize, to: usize, mut claims: Option<&mut Claims>) -> bool {
    let mut all = true;
    for (page, others) in elsewhere(from * BLOCK, (to - from) * BLOCK) {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue; // not there, or not ours to guard
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.aliased.insert(block);
        let mut covered = true;
        for other in others {
            covered &= protect_alias(g, other / BLOCK, claims.as_deref_mut());
        }
        if !covered {
            all = false;
            g.clean.remove(block);
            crate::dirty::event(block, block + 1);
        }
    }
    all
}

/// The freeze catcher's phase of a change of protections of title memory
/// (`VirtualProtect`, which takes the address space's lock).
const PROTECTING: &str = "VirtualProtect (guarding title memory)";

/// Makes `block` read-only: another view of a page a copy is about to take
/// through its own, so that a write through this one faults too. It is not
/// noted clean: the copies of title memory at this view have not taken the
/// page ([`guard`] tells such a block as written, then notes it clean).
/// One that is clean stays so: had the page been written since its copies
/// took it, [`open`] would have opened it. Whether it is read-only now.
fn protect_alias(g: &Guards, block: usize, claims: Option<&mut Claims>) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    if let Some(claims) = claims
        && !claims.holds(block)
        && !claims.try_one(block)
    {
        // Another changes it now (a fault opens it): not covered.
        return false;
    }
    g.aliased.insert(block);
    if g.protected.contains(block) {
        return true;
    }
    if g.left_alone(block) || crate::lazy::overlaps(block * BLOCK, (block + 1) * BLOCK) {
        // (Or held on the card, no-access: a guard would open it.)
        return false;
    }
    // A view in the runtime's books alone ([`use_soft_views`]): guarded
    // there, with no call to the host, which has a placeholder and would
    // refuse. Nothing writes through it before a fault makes it real, which
    // opens it ([`title_memory_made_real`]).
    if soft_block(block) {
        PROTECTED.set(block);
        g.protected.insert(block);
        SOFT_GUARDS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    if g.rests(block, rest()) {
        return false;
    }
    // Ahead of the protection.
    PROTECTED.set(block);
    // Dekker with `kernel_writing` (`VICTORY_KERNEL_WRITE_SHARED=1`): if a
    // kernel reader registered `[first, last)` in `KERNEL_WRITES` + `KERNEL_ACTIVE`
    // (SeqCst) before observing `PROTECTED`, abort before `VirtualProtect`.
    if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) != 0 && g.left_alone(block) {
        PROTECTED.clear(block);
        return false;
    }
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let _phase = crate::freeze::enter(PROTECTING);
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(5, 1);
        tally(13, 1);
        tally(8, started.elapsed().as_nanos() as u64);
        crate::origin::guard(0, block * BLOCK, BLOCK, started.elapsed().as_nanos() as u64);
    }
    if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        g.protected.insert(block);
        #[cfg(feature = "diagnostics")]
        crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
        return true;
    }
    if done {
        // Not for us to guard: as it was.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
    }
    PROTECTED.clear(block);
    false
}

/// [`protect`] for one range, without the other views of its pages.
fn protect_here(g: &Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    // `VICTORY_NATIVE_RING=2`: whole blocks of the chunk area that are open now are guarded in the books alone,
    // with no call (the oracle tells their writes at the closes of lists); the rest as always.
    if ring_on()
        && let Some((lo, hi)) = victory_core::ring::area()
    {
        let (a, b) = (lo.div_ceil(BLOCK).max(from), (hi / BLOCK).min(to));
        if a < b {
            let mut run_from = from;
            for block in a..b {
                if g.protected.contains(block) {
                    continue;
                }
                if run_from < block {
                    protect_here(g, run_from, block);
                }
                PROTECTED.set(block);
                RING_SOFT.set(block);
                g.protected.insert(block);
                g.clean.insert(block);
                run_from = block + 1;
            }
            if run_from < to {
                protect_here(g, run_from, to);
            }
            return;
        }
    }
    let set = |from: usize, to: usize| {
        // Not over pieces left on the card (no-access): the protection a
        // call applies is the first page's, over every page.
        if crate::lazy::overlaps(from * BLOCK, to * BLOCK) {
            return false;
        }
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let _phase = crate::freeze::enter(PROTECTING);
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            // What is there is not for us to guard (code, or memory the
            // title protects itself): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(5, (to - from) as u64);
            tally(13, 1);
            tally(8, started.elapsed().as_nanos() as u64);
            crate::origin::guard(0, from * BLOCK, (to - from) * BLOCK, started.elapsed().as_nanos() as u64);
        }
        done
    };
    let note = |g: &Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
    };
    // Ahead of the protection (`PROTECTED`).
    (from..to).for_each(|block| PROTECTED.set(block));
    // Dekker with `kernel_writing` (`VICTORY_KERNEL_WRITE_SHARED=1`): if a
    // kernel reader registered `[first, last)` in `KERNEL_WRITES` + `KERNEL_ACTIVE`
    // (SeqCst) before observing `PROTECTED`, do not flip those blocks to
    // `PAGE_READONLY` underneath the kernel write.
    if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        let mut any_left = false;
        for block in from..to {
            if g.left_alone(block) {
                PROTECTED.clear(block);
                any_left = true;
            }
        }
        if any_left {
            let mut sub_from = None;
            for block in from..to {
                if !g.left_alone(block) {
                    sub_from.get_or_insert(block);
                } else {
                    PROTECTED.clear(block);
                    if let Some(s) = sub_from.take() {
                        protect_here(g, s, block);
                    }
                }
            }
            if let Some(s) = sub_from {
                protect_here(g, s, to);
            }
            return;
        }
    }
    // Views in the runtime's books alone ([`use_soft_views`]) are guarded
    // there: the host has a placeholder at their addresses, would refuse,
    // and the block would count as not there. Nothing writes through one
    // before a fault makes it real, which opens it
    // ([`title_memory_made_real`]).
    let soft = soft_runs(from * BLOCK, (to - from) * BLOCK);
    let in_books = |block: usize| soft.iter().any(|&(at, n)| at <= block * BLOCK && (block + 1) * BLOCK <= at + n);
    if soft.is_empty() && set(from, to) {
        note(g, from, to);
        return;
    }
    let mut uncommitted_until = from;
    for block in from..to {
        if in_books(block) {
            note(g, block, block + 1);
            SOFT_GUARDS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        // (Not one question a block of a region that is not there.)
        if block >= uncommitted_until && set(block, block + 1) {
            note(g, block, block + 1);
            continue;
        }
        PROTECTED.clear(block);
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block < uncommitted_until {
            g.absent.insert(block);
            if known_holes() && placeholder(block) {
                g.held.insert(block);
            }
        }
    }
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; how many there were. The same physical pages at
/// every other view of them are written by that too (the write that faulted,
/// or is ours, `crate::host::copy_mapped`, goes through one view): they are
/// clean no longer, whether they are opened as well ([`open_one_view`]) or
/// not.
fn open(g: &Guards, start: usize, end: usize) -> usize {
    open_given(g, start, end, None)
}

/// [`open`]; `given`: the blocks of the page's views, for a fault opening one
/// block with the lock shared, which holds their claims ([`open_faulted`]).
fn open_given(g: &Guards, start: usize, end: usize, given: Option<&[usize]>) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        for block in aliased {
            g.aliased.remove(block);
            let others: Vec<usize> = match given {
                Some(given) => given.to_vec(),
                None => crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect(),
            };
            for other in others {
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    unpublish(other);
                    continue;
                }
                g.aliased.remove(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

/// Gives write access back to `blocks`, guarded ones.
fn unguard(g: &Guards, blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let _phase = crate::freeze::enter(PROTECTING);
    // All of them before the first can be written: a write through one is a
    // write of the others' bytes.
    for &block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        unpublish(block);
    }
    // Blocks guarded in the books alone have no call to undo (`VICTORY_NATIVE_RING=2`).
    let soft: Vec<usize> = blocks.iter().copied().filter(|&b| RING_SOFT.any(b, b + 1)).collect();
    for &block in &soft {
        RING_SOFT.clear(block);
        PROTECTED.clear(block);
    }
    let blocks: Vec<usize> = if soft.is_empty() { blocks.to_vec() } else { blocks.iter().copied().filter(|b| !soft.contains(b)).collect() };
    let blocks = &blocks[..];
    // One block, with a call of its own.
    let one = |block: usize| {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        {
            tally(13, 1);
            tally(14, 1);
        }
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        // SAFETY: a block we made read-only.
        unsafe {
            if VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0
                && !matches!(old, PAGE_READONLY | PAGE_READWRITE)
            {
                // Not what we left there: the address is other memory's
                // (code's, say), which keeps its protection.
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::origin::guard(1, block * BLOCK, BLOCK, began.elapsed().as_nanos() as u64);
        PROTECTED.clear(block);
    };
    if open_runs() && blocks.len() > 1 {
        let mut sorted = blocks.to_vec();
        for (from, to) in block_runs(&mut sorted) {
            if to - from > 1 && open_run(from, to) {
                (from..to).for_each(|block| PROTECTED.clear(block));
            } else {
                (from..to).for_each(one);
            }
        }
    } else {
        blocks.iter().copied().for_each(one);
    }
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
    }
}

/// Whether the blocks [`unguard`] opens that follow one another are opened
/// with one `VirtualProtect` for the run (`VICTORY_OPEN_RUNS=1`, off by
/// default, read once; A/B-able with `VICTORY_AB=<s>,VICTORY_OPEN_RUNS`).
/// A call costs the address space's lock and a flush of the cores' tables
/// whatever it covers (about 17 us here: 9.4 ms of changing protections a
/// frame over ~550 calls, run lock1-1127-1716), so a run of n blocks is one
/// such cost, not n. It helps where one write covers many blocks (a file
/// read, a copy into title memory, views mapped), which hold the guards'
/// lock alone meanwhile; faults open one block each and gain nothing. A run
/// that spans views, or whose first block is not what we left there, is done
/// block by block as without the switch.
fn open_runs() -> bool {
    crate::toggled_off!("VICTORY_OPEN_RUNS")
}

/// `blocks` as runs `[from, to)` of consecutive blocks, each once, in order.
fn block_runs(blocks: &mut Vec<usize>) -> Vec<(usize, usize)> {
    blocks.sort_unstable();
    blocks.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &block in blocks.iter() {
        match runs.last_mut() {
            Some(run) if run.1 == block => run.1 += 1,
            _ => runs.push((block, block + 1)),
        }
    }
    runs
}

/// Makes the guarded blocks `[from, to)` writable with one call; whether it
/// did. A call that is refused (the run spans views: nothing changed) or that
/// finds the first block neither read-only nor writable (the run is put back
/// as that block was) leaves the blocks to be done one by one.
fn open_run(from: usize, to: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(13, 1);
        tally(14, (to - from) as u64);
    }
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    // SAFETY: blocks we made read-only; only their protection changes.
    let done = unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READWRITE, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    crate::origin::guard(1, from * BLOCK, (to - from) * BLOCK, began.elapsed().as_nanos() as u64);
    if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        // SAFETY: as above; the protection the first block had.
        unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
        return false;
    }
    done
}

/// Whether a guard of ours protects `block` ([`crate::announce`] then leaves it to the guard).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn census_guarded(block: usize) -> bool {
    PROTECTED.any(block, block + 1)
}

/// Runs `arm` with the guards held alone and no kernel write able to begin, giving it the test of a block that
/// neither has a hand in (the writer census, [`crate::announce`]).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn census_arming(arm: impl FnOnce(&dyn Fn(usize) -> bool)) {
    let g = guards();
    let writes = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    arm(&|block| {
        !PROTECTED.any(block, block + 1)
            && !g.held.contains(block)
            && !writes.iter().any(|&(first, last)| (first..last).contains(&block))
            && !g.changing.iter().any(|&(first, last)| (first..last).contains(&block))
    });
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks.
/// The runtime calls it (as `kernel_will_write`) before the title's kernel
/// reads into its own memory.
pub fn writing(at: usize, len: usize) {
    victory_core::finals::end(at, len);
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::told("runtime write notice", at, len);
    writing_as(writers::Writer::Notice, at, len);
    // DirectStorage also uses this notice after writing through its own view.
    // A pass made before that completion must not leave the old bytes out.
    crate::fresh::own(&[(at, at.saturating_add(len))], 0);
}

/// [`writing`], told as `who` for the ledger of writers ([`writers`]).
fn writing_as(who: writers::Writer, at: usize, len: usize) {
    // The length is the title's (`fread`'s size times count, saturated).
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let g = guards_timed();
        let opened = open(&g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    carry_told(at, len);
    // A placed texture there changes with no descriptor written.
    writers::told(who, at, len);
    crate::descriptor::host::remapped(at, len);
}

/// The kernel writes title memory `[at, at + len)` until what this returns
/// is dropped ([`kernel_writing`]).
pub struct KernelWrite(usize, usize);

/// Whether `kernel_writing` uses a shared `GUARDS.read()` lock when no block
/// in `[first, last)` is currently guarded (`VICTORY_KERNEL_WRITE_SHARED=1`,
/// off by default; live with `VICTORY_AB`).
///
/// Why: `dstorage`'s 16 streaming workers call `kernel_writing` on every read;
/// taking exclusive `GUARDS.write()` unconditionally serialized them behind
/// `guard_shared`'s `VirtualProtect` calls and accumulated 5.5 s/60 s in
/// "waiting for the guards' lock" (`pgo-rcbv5-1204-1200`). Dekker with
/// `KERNEL_ACTIVE` (SeqCst) and `PROTECTED` (SeqCst) keeps `protect_here` /
/// `protect_alias` from arming `PAGE_READONLY` under an active kernel write,
/// and `unguard` only clears `PROTECTED` after `VirtualProtect(PAGE_READWRITE)`.
fn kernel_write_shared() -> bool {
    crate::toggled_off!("VICTORY_KERNEL_WRITE_SHARED")
}

/// The runtime is about to have the kernel write title memory
/// `[at, at + len)` (a file read): its guarded blocks are opened, as by
/// [`writing`], and no refresh guards them again before what this returns is
/// dropped, at the end of that call. One that did would make the kernel's
/// write fail (the kernel does not fault into our handler): a read cut
/// short, which the title takes for what the file holds.
pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    victory_core::finals::end(at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    if len != 0 {
        {
            let mut kw = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            kw.push((first, last));
        }
        KERNEL_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    // After the write is listed: nothing arms these blocks from here to its end.
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::told("kernel write", at, len);
    let fast_done = kernel_write_shared()
        && port_guard()
        && !PROTECTED.any(first, last)
        && {
            let g = guards_timed_shared();
            if len != 0 {
                let absent: Vec<usize> = g.absent.range(first..last).collect();
                for block in absent {
                    g.absent.remove(block);
                    if g.held.remove(block) {
                        unpublish(block);
                    }
                }
            }
            !PROTECTED.any(first, last)
        };
    if !fast_done {
        // Exclusive `GUARDS` lock guarantees any concurrent `open_faulted`
        // (under `GUARDS.read()`) has finished `VirtualProtect(PAGE_READWRITE)`
        // before `kernel_writing` returns to the caller.
        let g = guards_timed();
        open(&g, at, at.saturating_add(len));
        if len != 0 {
            // Nothing known of them stands while they are left alone.
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    unpublish(block);
                }
            }
        }
    }
    carry_told(at, len);
    writers::told(writers::Writer::Kernel, at, len);
    crate::descriptor::host::remapped(at, len);
    // (The blocks it opens are events of their own; this is for the ones it
    // finds open, resting or not guarded: the kernel writes all of it.)
    crate::dirty::event(first, if len == 0 { first } else { last });
    KernelWrite(first, if len == 0 { first } else { last })
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        if self.0 == self.1 {
            return;
        }
        {
            let mut kw = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = kw.iter().position(|&r| r == (self.0, self.1)) {
                kw.swap_remove(i);
            }
            KERNEL_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
        // The end of the kernel's write: its bytes are all in now.
        crate::dirty::event(self.0, self.1);
        crate::fresh::own(&[(self.0 * BLOCK, self.1.saturating_mul(BLOCK))], 0);
    }
}

/// What `VICTORY_PAGE_WRITES` asks to be done with a write the guards do
/// not see once its bytes are there ([`title_memory_written`]), as bits:
/// 1, the guarded blocks under it are opened and count as written (host
/// copies of buffers and textures read through tables take them again);
/// 2, the placed textures picked by index that lie under it are due again;
/// 4, both also for reads to plain addresses when they have finished.
/// Unset or `guards`: bit 1 alone. `0`: nothing, counted only (the default
/// until run 199). `1`: bits 1 and 2. `slots`: bit 2 alone. `all`:
/// everything.
/// (Bit 1 by default: in every run 10,000 to 50,000 guarded blocks of host
/// copies lay under such writes and kept the bytes from before; runs 197
/// and 198 opened them, 9,766 and 10,796 blocks, with nothing worse for
/// it. Bit 2 makes texture slots due and is the one that flooded the
/// queue in an earlier form: still asked for by name.)
pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

/// Since the start: writes into physical pages through the runtime's own
/// views that landed at addresses the title has mapped (one for each run
/// of addresses); their bytes; guarded blocks that lay under them (host
/// copies that would otherwise keep the bytes from before); reads to
/// plain addresses that finished.
pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The bytes of a write the guards do not see are there: title memory
/// `[at, at + len)`. `pages`: DirectStorage wrote them into physical pages
/// through a view of the runtime's own, and this is an address where the
/// title has those pages mapped (no title address faulted, nothing was
/// mapped or unmapped; the shortcut this file's header names). Otherwise a
/// read to a plain address has finished, of which [`writing`] was told
/// before it began.
///
/// Upstream's c75fdba does the same for its trackers (its `Writing` marks
/// the pages once more when dropped; page destinations are reported at
/// each address showing them). Here it is counted always and acted on as
/// [`page_writes`] says. Called without the runtime's page-table lock;
/// takes the guards' lock when a guarded block may lie under it, then, alone,
/// the lock of the ranges kept for the texture pass.
///
/// Whether [`title_memory_written`] checks [`PROTECTED`] before taking the
/// exclusive guards lock (`VICTORY_WRITTEN_SKIP_UNGUARDED=1`, off by default,
/// read once).
///
/// Why: `title_memory_written` runs on every DirectStorage page-backed
/// completion (`xmem::pages_written`); taking `GUARDS.write()` unconditionally
/// serialized 16 `dstorage` workers and list threads behind `waiting for the
/// guards' lock`. `PROTECTED` (`SeqCst` bits) is set before a block becomes
/// read-only, so `!PROTECTED.any(first, last)` with `light()` leaves zero
/// guarded blocks to open (same contract as `writing_as`).
fn written_skip_unguarded() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITTEN_SKIP_UNGUARDED").is_some_and(|v| v == "1"))
}

fn written_needs_guards(skip_unguarded: bool, light_mode: bool, protected_any: bool) -> bool {
    !skip_unguarded || !light_mode || protected_any
}

pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::told(if pages { "streamed into pages" } else { "read finished" }, at, len);
    let mode = page_writes();
    let end = at.saturating_add(len);
    // Completion precedes the title's notification, even when the texture
    // notice is disabled. Take no guards' or page-table lock under this one.
    crate::fresh::own(&[(at, end)], 0);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            // Not acted on, but a writer all the same.
            carry_told(at, len);
            writers::told(writers::Writer::Plain, at, len);
            return;
        }
    }
    let (first, last) = (at / BLOCK, end.div_ceil(BLOCK));
    if written_needs_guards(written_skip_unguarded(), light(), PROTECTED.any(first, last)) {
        let g = guards_timed();
        let guarded = g.protected.range(first..last).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&g, at, end);
        }
    }
    carry_told(at, len);
    // A placed texture there changed with no descriptor written.
    writers::told(if pages { writers::Writer::Pages } else { writers::Writer::Plain }, at, len);
    crate::descriptor::host::page_written(at, len);
}

/// The runtime mapped a view of the physical bytes `[offset, offset + len)`
/// of `section` (`crate::inplace::title_memory_view`): the view is
/// writable, so the same bytes guarded at another view must be checked
/// again - and are, the pages noted written, which also has the next check
/// guard the new view ([`cover`]).
pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    if !view_guard() && !crate::dirty::armed() && !crate::fresh::armed() {
        return;
    }
    let ranges = crate::inplace::views_of_section(section, offset, len);
    // (Before anything is looked at: a copy that certified the span since is
    // told by this, and by the opening below if a block of it is guarded.)
    for &(at, n) in &ranges {
        crate::dirty::event_span(at, n);
    }
    // (A block is noted in `PROTECTED` ahead of the look at its page's views
    // that did not find this one yet.)
    // All of them, once one is guarded: another may have been made clean
    // since that look, relying on those that are opened here. And all
    // together: none may be writable while another is clean (who asks about
    // that one by its bits takes no lock).
    if view_guard() && ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        let g = guards();
        let blocks: Vec<usize> =
            ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
        #[cfg(feature = "diagnostics")]
        ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
        unguard(&g, &blocks);
    }
    if crate::fresh::armed() {
        let changed: Vec<(usize, usize)> = ranges.iter().map(|&(at, n)| (at, at.saturating_add(n))).collect();
        crate::fresh::own(&changed, 0);
    }
}

/// The runtime is about to unmap a view of which it maps a part again at
/// once ([`title_memory_unmapping`] of all of it comes next): the title's
/// threads may write through that part before we are told of it
/// ([`views_mapped`]). What is guarded of its pages at other views is opened,
/// and not guarded again before the change is done ([`Remapping`]).
pub fn title_memory_splitting(at: usize, len: usize) {
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    if others.is_empty() {
        return;
    }
    let mut g = guards();
    crate::dirty::event_span(at, len);
    for &other in &others {
        crate::dirty::event_span(other, BLOCK);
    }
    // (The view itself too: the part that stays is read-only until then. And
    // all of them told as written before the first is writable.)
    for &other in &others {
        g.clean.remove(other / BLOCK);
        unpublish(other / BLOCK);
    }
    open(&g, at, at.saturating_add(len));
    for other in others {
        open(&g, other, other + BLOCK);
        if CHANGING.get().0 {
            CHANGING.set((true, true));
            g.changing.push((other / BLOCK, other / BLOCK + 1));
        }
    }
}

/// Held shared by a read of title memory in place, and alone by the runtime
/// while it changes what title memory shows.
///
/// The runtime does not change a mapping in one step. To unmap one page of
/// a view it unmaps the whole view and maps what stays again
/// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
/// call commits it (`map`, then `commit`). For that moment pages the title
/// never gave up are "reserved, never committed", and a thread reading
/// them in place takes an access violation: run 71 in `Layout::detile`,
/// run 74 in the hash before it, both under `Staging::refresh_now`, which
/// had asked whether the texture was all mapped and been told yes. Asking
/// cannot help; not changing the mapping while such a read is under way
/// does.
static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping(
    #[allow(dead_code)] std::sync::RwLockWriteGuard<'static, ()>,
    /// When the lock was got; `Some` only with [`map_stats`] on.
    Option<std::time::Instant>,
);

/// Counters for what the title's remaps cost (`VICTORY_MAP_STATS=1`; always
/// on in diagnostics builds, which are stats only; off otherwise, and then
/// no clock is read). Read once. Taken apart by [`map_stats::take`] about
/// every 5 s by the storage summary. Nothing here changes behaviour: the
/// counters only look at the calls, the lock and the time between them.
pub mod map_stats {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Whether the counters run.
    pub fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| cfg!(feature = "diagnostics") || std::env::var_os("VICTORY_MAP_STATS").is_some_and(|v| v == "1"))
    }

    /// Slots: 0 copy-page-mappings calls, 1 their ns, 2 map-physical-pages
    /// calls, 3 their ns, 4 times the mapping lock was held, 5 ns held, 6 ns
    /// waited to get it, 7 the longest hold in ns.
    static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

    /// Adds one call of `what` (0 copy of mappings, 1 map of physical pages)
    /// that took `ns`.
    pub fn call(what: usize, ns: u64) {
        COUNTS[what * 2].fetch_add(1, Relaxed);
        COUNTS[what * 2 + 1].fetch_add(ns, Relaxed);
    }

    pub(super) fn held(waited: u64, ns: u64) {
        COUNTS[4].fetch_add(1, Relaxed);
        COUNTS[5].fetch_add(ns, Relaxed);
        COUNTS[6].fetch_add(waited, Relaxed);
        COUNTS[7].fetch_max(ns, Relaxed);
    }

    /// The sums since the last call, as one line, or `None` if nothing ran
    /// or the counters are off.
    pub fn take() -> Option<String> {
        if !on() {
            return None;
        }
        let n: [u64; 8] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
        let ms = |ns: u64| ns as f64 / 1e6;
        (n[0] + n[2] + n[4] > 0).then(|| {
            format!(
                "title remaps, the last window: {} page-mapping copies ({:.1} ms), {} XMem map calls ({:.1} ms); the mapping lock held {} times for {:.1} ms (longest {:.1} ms) after waiting {:.1} ms to get it (VICTORY_MAP_STATS)",
                n[0], ms(n[1]), n[2], ms(n[3]), n[4], ms(n[5]), ms(n[7]), ms(n[6])
            )
        })
    }
}

impl Drop for Remapping {
    fn drop(&mut self) {
        // The change is done: what is there now may be guarded.
        if CHANGING.replace((false, false)).1 {
            guards().changing.clear();
        }
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Last, so the hold counts the guard clearing too: the lock goes
        // when this body ends.
        if let Some((got, waited)) = self.1.take().zip(WAITED.take()) {
            map_stats::held(waited, got.elapsed().as_nanos() as u64);
        }
    }
}

/// How often the runtime began or ended a change of what title memory
/// shows: odd while one is under way.
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// Nanoseconds this thread waited for [`Remapping`], while it holds it
    /// (with [`map_stats`] on).
    static WAITED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// This thread holds [`Remapping`]; and put blocks in
    /// [`Guards::changing`].
    static CHANGING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// For [`again_after_change`]: to be asked before what may fail.
pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

/// `f` failed to read or write title memory, at some time since [`changes`]
/// said `since`. If the runtime changed a mapping in that time, the pages
/// may have been away for that moment only ([`MAPPING`]): again, when the
/// change is done. Whether `f` did it.
pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

/// Returns when the change of a mapping that is under way, if one is, is
/// over (or has been going on for 2 ms): pages it took away for its moment
/// are back. Another may have begun.
pub(crate) fn change_over() {
    let now = changes();
    if now.is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    while changes() == now && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
}

/// [`changes`], when no change is under way (or one has been for a second).
fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            return now;
        }
        // SAFETY: gives the processor to another thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

/// Faults of title threads that met a change of mapping and went on after
/// it ([`came_back`]).
static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A title thread's access to `at` (`write`: a write) faulted. Whether it
/// can be made now: if a change of mapping is under way, after it.
///
/// The console changes one page's mapping and no other's. Here the rest of
/// a view is unmapped and mapped again ([`MAPPING`]), and a title thread that
/// uses a page of it just then, which the title never gave up, faulted
/// ("reserved, never committed", or read-only for the moment between our
/// forgetting a guarded block and its unmapping). It waits here instead.
/// Memory that is not there with no change under way is not waited for.
fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        if !write {
            return readable_view(at);
        }
        // (A refresh may have guarded the page that came back.)
        open_faulted(at).0 != 0 || writable(at)
    };
    let before = changes();
    if there() || again_after_change(before, there) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Whether `at` is in a committed page of a view that can be read.
fn readable_view(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

/// Title memory that could not be written with what was to go there (what a
/// shader wrote, a title's copy): counted, and said at the 1st, 2nd, 4th, 8th
/// and so on. A page the title unmapped loses nothing by it; a page that is
/// there does.
pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, id = "E-GPU-WATCH-TITLE-MEMORY-WRITTEN", "title memory not written");
    }
}


/// The runtime is about to map, unmap or move physical pages of title
/// memory: until what it returns is dropped, no read of title memory in
/// place is under way and none begins ([`title_memory_reading`]). Taken
/// around the whole change, the unmapping and the mapping again.
pub fn title_memory_remapping() -> Remapping {
    // For the title's own threads ([`came_back`]).
    install();
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    let asked = map_stats::on().then(std::time::Instant::now);
    let changing = match MAPPING.try_write() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            // Named for the freeze catcher: the holders are reads of title
            // memory in place ([`title_memory_reading`]), which a long one
            // (or one that waits for a lock of its own) makes the title's
            // mapping call stand behind.
            let _phase = crate::freeze::enter("waiting for the mapping lock to change title memory (reads in place hold it)");
            MAPPING.write().unwrap_or_else(|e| e.into_inner())
        }
    };
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CHANGING.set((true, false));
    let got = asked.map(|asked| {
        let got = std::time::Instant::now();
        WAITED.set(Some(got.duration_since(asked).as_nanos() as u64));
        got
    });
    Remapping(changing, got)
}

/// `VICTORY_MAPPING_SPIN` (off by default, live with `VICTORY_AB` in the
/// `ab` build): a reader of title memory that finds the mapping lock taken
/// by a change of mapping (or one waiting for it) looks again for up to
/// [`SPIN_MAPPING_NS`] before it parks. The changes are short (the storage
/// summary of `VICTORY_MAP_STATS` in tl-1129-1144: about 4,500 holds in 5 s,
/// about 50 us each, longest 2 to 6 ms), but a reader that parks is woken by
/// the writer's release and then waits for a core, with 14.8 of 16 logical
/// CPUs busy (p4-1129-1516: the landing thread waited here 1,679 times for
/// 1,038 ms, 0.6 ms a time, and the list threads in `texback::Target::new`
/// 200 to 240 ms each). A reader that gets the lock inside the spin never
/// parks. Changes nothing about who holds the lock when: a longer change
/// still parks the reader.
fn spin_for_mapping() -> Option<std::sync::RwLockReadGuard<'static, ()>> {
    if !crate::toggled_off!("VICTORY_MAPPING_SPIN") {
        return None;
    }
    let started = std::time::Instant::now();
    loop {
        for _ in 0..32 {
            std::hint::spin_loop();
        }
        match MAPPING.try_read() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if started.elapsed().as_nanos() as u64 >= SPIN_MAPPING_NS {
            return None;
        }
    }
}

/// How long [`spin_for_mapping`] looks before it parks: a few times the
/// usual hold of a change of mapping, far under the wake-up it saves.
const SPIN_MAPPING_NS: u64 = 150_000;

/// What a read of title memory in place holds ([`title_memory_reading`]).
pub struct Reading(#[allow(dead_code)] std::sync::RwLockReadGuard<'static, ()>);

/// For reading title memory in place: until what it returns is dropped,
/// the runtime changes no mapping, so memory found mapped stays mapped.
/// Not to be taken twice by one thread, nor held across anything that
/// maps title memory.
pub fn title_memory_reading() -> Reading {
    match MAPPING.try_read() {
        Ok(guard) => Reading(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Reading(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => {
            if let Some(guard) = spin_for_mapping() {
                return Reading(guard);
            }
            // Named for the freeze catcher: the holder is the runtime's
            // change of a mapping ([`title_memory_remapping`]), which stands
            // in the kernel's address-space lock for as long as it takes.
            let _phase = crate::freeze::enter("waiting for the mapping lock to read title memory in place (a change of mapping holds it)");
            Reading(MAPPING.read().unwrap_or_else(|e| e.into_inner()))
        }
    }
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping (or waits to), for a caller that has another
/// way to read and would rather not wait.
pub fn title_memory_reading_now() -> Option<Reading> {
    match MAPPING.try_read() {
        Ok(guard) => Some(Reading(guard)),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(e.into_inner())),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// The runtime mapped title memory `[at, at + len)`: what it shows is new,
/// so it is no longer guarded (nor known unmapped), and read-write.
///
/// The view is there before we are told of it, and a copy's refresh on
/// another thread may have guarded its blocks in between (it finds blocks
/// it knew absent committed, and holds [`GUARDS`], which we wait for).
/// Forgetting such a block and leaving it read-only would make the title's
/// next write to it an access violation nobody takes (`on_write` finds it
/// neither guarded nor writable) and a kernel read into it fail, so the
/// write access is given back.
pub fn title_memory_remapped(at: usize, len: usize) {
    victory_core::finals::end(at, len);
    // What was found readable there is not known to be ("VICTORY_MAPPED_CACHE").
    crate::host::card_steps::invalidate_mapped_range(at, len);
    crate::texback::remapped(at, len);
    open(&title_memory_changed(at, len), at, at.saturating_add(len));
    // A mapping changed: what a copy took there is not what is there now.
    crate::dirty::event_span(at, len);
    crate::fresh::own(&[(at, at.saturating_add(len))], 0);
}

/// The runtime is about to unmap title memory `[at, at + len)`: it is
/// nothing of ours any more. Its protection goes with it. Until the change
/// is done ([`Remapping`]) no refresh guards what is there: one that did
/// before the unmapping would leave the address guarded, clean and known by
/// its bits ([`PUBLISHED`]) with no view behind it.
pub fn title_memory_unmapping(at: usize, len: usize) {
    victory_core::finals::end(at, len);
    crate::host::card_steps::invalidate_mapped_range(at, len);
    crate::texback::remapped(at, len);
    forget_views(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let mut g = title_memory_changed(at, len);
    if CHANGING.get().0 && len != 0 {
        CHANGING.set((true, true));
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        match g.changing.last_mut() {
            Some(before) if before.1 == first => before.1 = last,
            _ => g.changing.push((first, last)),
        }
    }
    let blocks: Vec<usize> = g.protected.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        unpublish(block);
        PROTECTED.clear(block);
    }
    crate::dirty::event_span(at, len);
}

/// The title is about to free or decommit memory of its own,
/// `[at, at + len)`, or with no length the whole allocation at `at`: what
/// was noted of its blocks (guarded, clean, absent) would be taken for true
/// of the next memory at the address.
pub fn title_memory_freed(at: usize, len: usize) {
    victory_core::finals::end(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    if crate::lazy::any() {
        crate::lazy::forget(at, if len != 0 { at.saturating_add(len) } else { allocation_end(at, at) });
    }
    let (cached_at, cached_len) = free_span(at, len);
    crate::host::card_steps::invalidate_mapped_range(cached_at, cached_len);
    crate::shadow::write_combined_freed(at, len);
    if crate::declare::any() {
        crate::declare::protection_freed(at, if len != 0 { at.saturating_add(len) } else { allocation_end(at, at) });
    }
    if len != 0 {
        forget_views(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    } else if VIEWS.any(at / BLOCK, at / BLOCK + 1) {
        forget_views(at / BLOCK, allocation_end(at, at).div_ceil(BLOCK).max(at / BLOCK + 1));
    }
    let mut g = guards();
    crate::dirty::event_span(at, if len != 0 { len } else { cached_len.min(usize::MAX - at) });
    let first = at / BLOCK;
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next().copied()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            unpublish(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    // (Memory that is still a view is not freed by that call, which fails:
    // it must not stay read-only.)
    open(&g, at, end * BLOCK);
    crate::dirty::event(first, end);
}

/// What a free of `[at, at + len)` takes away, for what is kept of readable
/// title memory (`VICTORY_MAPPED_CACHE`): with no length the whole
/// allocation at `at`, which only the system can say, and only before the
/// free. `len == 0` back means nothing is kept or nothing could be found
/// out: then it is all of the address space, which is forgotten.
pub fn free_span(at: usize, len: usize) -> (usize, usize) {
    if len != 0 || !crate::host::card_steps::mapped_cache_on() {
        return (at, len);
    }
    let end = allocation_end(at, at);
    if end > at { (at, end - at) } else { (0, usize::MAX) }
}

/// What was found readable in `span` (what [`free_span`] said) is forgotten,
/// and nothing else is done. Called after a free has returned, as a lookup
/// that read the pages while it was under way may have noted them since; and
/// by a free that has no other business with the guards. A no-op without
/// `VICTORY_MAPPED_CACHE=1`.
pub fn forget_readable(span: (usize, usize)) {
    crate::host::card_steps::invalidate_mapped_range(span.0, span.1);
}

/// The end of the allocation at `at`, if `inside` lies in it; else `at`.
fn allocation_end(at: usize, inside: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        next = ask(to);
    }
    end
}

/// What is known of `[first, last)` as view memory ([`VIEWS`]) is forgotten.
fn forget_views(first: usize, last: usize) {
    if !VIEWS.any(first, last) {
        return;
    }
    let set: Vec<usize> = VIEWS.set_in(first, last).collect();
    for block in set {
        VIEWS.clear(block);
    }
}

/// Tells what keeps track of what title memory shows; the guards, with no
/// block of the range known unmapped.
fn title_memory_changed(at: usize, len: usize) -> std::sync::RwLockWriteGuard<'static, Guards> {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::gone(at, len);
    // Before anything is looked at again, and once more by the callers after
    // their change (a copy that certified the span between the two is told by
    // the second).
    crate::dirty::event_span(at, len);
    // A placed texture there arrives, goes or changes with no descriptor
    // written.
    carry_break();
    writers::told(writers::Writer::Mapping, at, len);
    crate::descriptor::host::remapped(at, len);
    // The views the runtime told us of there are no longer what it shows.
    crate::inplace::views_gone(at, len);
    // And nothing stays in place over it.
    crate::inplace::title_memory_freeing(at, len);
    let mut g = guards();
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            unpublish(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    let aliased: Vec<usize> = g.aliased.range(range).collect();
    for block in aliased {
        g.aliased.remove(block);
    }
    g
}

/// The runtime's way to make title memory it mapped only in its books
/// real (`xmem`, `VICTORY_LAZY_VIEWS=1`): `(address, bytes)` makes every
/// such view that overlaps the range a mapping of the host's, and says
/// whether there was one (and all of them could be made).
static LAZY_VIEWS: std::sync::OnceLock<fn(usize, usize) -> bool> = std::sync::OnceLock::new();

/// The runtime maps title memory lazily: views it tells of (as mapped, by
/// [`title_memory_remapped`] and `title_memory_view`) may be no mapping of
/// the host's until something touches them. `materialize` makes them one.
pub fn use_lazy_views(materialize: fn(usize, usize) -> bool) {
    let _ = LAZY_VIEWS.set(materialize);
}

/// Makes title memory `[at, at + len)` that the runtime mapped lazily a
/// mapping of the host's ([`use_lazy_views`]); whether any of it was lazy.
/// Called before every touch of title memory the fault handler below does
/// not see: reads and writes through the kernel, protection changes, and
/// questions to Windows about the pages. (A fault in title memory, the
/// title's or ours, comes to [`install`]'s handler, which asks first.)
pub(crate) fn materialize(at: usize, len: usize) -> bool {
    match soft() {
        Some(soft) => (soft.materialize)(at, len.max(1)),
        None => LAZY_VIEWS.get().is_some_and(|f| f(at, len.max(1))),
    }
}

/// What the runtime gives for the views it keeps in its books alone
/// (`xmem`, `VICTORY_SOFT_VIEWS`): title memory it tells of as mapped
/// ([`title_memory_remapped`], `title_memory_view`) where the host has a
/// placeholder and no view, until the title's CPU touches it.
///
/// With these the GPU side leaves such a view as it is where it can: it
/// reads its bytes from the pages ([`SoftViews::read`], `crate::host`'s
/// reads; a texture all or partly in such views is read through a copy),
/// takes it for committed (`crate::texture::committed`) and guards it in
/// the books ([`protect_here`], [`protect_alias`]: no protection change, no
/// question to the host). Whatever else touches one makes it a mapping of
/// the host's first: a fault, the title's or ours (the handler below), and
/// what that handler does not see ([`materialize`]: our writes through the
/// kernel, the kernel's writes the runtime announces).
pub struct SoftViews {
    /// `(address, bytes)`: makes every such view that overlaps the range a
    /// mapping of the host's; whether there was one and all could be made.
    pub materialize: fn(usize, usize) -> bool,
    /// The same for an access that faulted: `(address, the code's address)`.
    pub fault: fn(usize, usize) -> bool,
    /// `(address, to, bytes)`: if such a view holds `address`, copies its
    /// bytes from there on to `to`, to the view's end at most, and says
    /// `(true, bytes copied)`; else `(false, n)`: the next `n` bytes (up to
    /// `bytes`) are in no such view, and are read as other memory is.
    pub read: fn(usize, *mut u8, usize) -> (bool, usize),
    /// `(address, bytes)`: the parts of the range such views show, in
    /// order, those that touch as one: `(address, bytes)`.
    pub runs: fn(usize, usize) -> Vec<(usize, usize)>,
}

static SOFT_VIEWS: std::sync::OnceLock<SoftViews> = std::sync::OnceLock::new();

/// The runtime keeps views in its books alone ([`SoftViews`]).
pub fn use_soft_views(hooks: SoftViews) {
    let _ = SOFT_VIEWS.set(hooks);
}

pub(crate) fn soft() -> Option<&'static SoftViews> {
    SOFT_VIEWS.get()
}

/// The parts of `[at, at + len)` that views in the runtime's books alone
/// show ([`SoftViews::runs`]); none without such views.
pub(crate) fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    match soft() {
        Some(soft) if len != 0 => (soft.runs)(at, len),
        _ => Vec::new(),
    }
}

/// Whether a view in the runtime's books alone shows all of `block`.
fn soft_block(block: usize) -> bool {
    soft_runs(block * BLOCK, BLOCK) == [(block * BLOCK, BLOCK)]
}

/// Since the start: blocks of views in the runtime's books alone guarded
/// there ([`protect_here`]), and such blocks guarded there as another view
/// of a page that is guarded ([`protect_alias`]).
static SOFT_GUARDS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`SOFT_GUARDS`], for the runtime's line about its views.
pub fn soft_view_guards() -> [u64; 2] {
    [0, 1].map(|i| SOFT_GUARDS[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// The runtime made a view it had in its books alone a mapping of the
/// host's, read-write, at `[at, at + len)` ([`SoftViews`]): from now on the
/// title writes through it without a fault. What was guarded of it in the
/// books is opened, and with it every other view of its pages
/// ([`open`]): all of them count as written at the next asking. Called when
/// the view is there (as [`title_memory_remapped`] is), with the runtime's
/// lock on its views held.
pub fn title_memory_made_real(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    open(&guards(), at, at.saturating_add(len));
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        // Debug strings and language exceptions also reach this handler,
        // including during process teardown after Rust's thread state is gone.
        // Only memory faults may enter the tracing machinery.
        #[cfg(all(windows, feature = "diagnostics"))]
        if crate::announce::stepped(info) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return match crate::safecopy::failing_exit(r.ExceptionAddress as usize) {
                Some(exit) => {
                    // SAFETY: the system's context, returning from our copy.
                    unsafe { (*(*info).ContextRecord).Rip = exit as u64 };
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let _fault = crate::timeline::span("a fault looked at");
        // What shaders wrote that stays on the card (`crate::lazy`): landed
        // before the access goes on, whoever makes it, ours included.
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && crate::lazy::fault(r.ExceptionInformation[1], r.ExceptionInformation[0] == 1)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // The writer census's own pages: noted and given back before anyone else looks.
        #[cfg(all(windows, feature = "diagnostics"))]
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS && crate::announce::fault(info) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        const READ: usize = 0;
        const WRITE: usize = 1;
        // A fault of our own copies (`crate::safecopy`): whatever it is, if
        // it is not a block we guard, the copy fails and goes on from there.
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        // SAFETY: as above.
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            // SAFETY: the context the system passes, to go on from.
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        // Memory the runtime mapped lazily: mapped now, and the access is
        // made again (any access, the title's or ours).
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && match soft() {
                // (Counted by whose code it was: the title's own touch of a
                // view is what the books cannot spare it.)
                Some(soft) => (soft.fault)(r.ExceptionInformation[1], r.ExceptionAddress as usize),
                None => materialize(r.ExceptionInformation[1], 1),
            }
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => fail(exit),
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        let block = at / BLOCK;
        #[cfg(all(windows, feature = "diagnostics"))]
        if PROTECTED.any(block, block + 1) {
            // SAFETY: the context the system passes.
            crate::announce::guard_fault(unsafe { &*context }, at);
        }
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            // SAFETY: the context the system passes, to go on from.
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // Another thread may have opened the block since this one faulted
        // (then nothing waits for the lock), and a copy may have guarded it
        // again since that (then it is ours again, not read-only for some
        // other reason).
        for _ in 0..3 {
            if !PROTECTED.any(block, block + 1) && writable(at) {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            // (Let go again before the next look: the runtime wants the
            // guards to end a change.)
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: the context the system passes.
                let rsp = unsafe { (*context).Rsp } as usize;
                crate::origin::fault_site(at, r.ExceptionAddress as usize, rsp);
            }
            let (opened, _waited) = open_faulted(at);
            #[cfg(feature = "diagnostics")]
            let waited = _waited;
            if opened != 0 {
                // Renderer port #2's fallback says who wrote a block of the heap.
                crate::port_descriptors::faulted(at, r.ExceptionAddress as usize);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = began.elapsed().saturating_sub(waited).as_nanos() as u64;
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                fault_ahead(block);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => EXCEPTION_CONTINUE_EXECUTION,
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

/// `VICTORY_FAULT_AHEAD=<n>` (read once; unset or 0: off, as before; at most 16): a
/// thread that faults on three blocks one after the other (a title writing a big
/// buffer front to back, about 312 faults a frame in the trace of 29/11) has the next
/// `n` guarded blocks opened by the third fault, as by faults of their own: the
/// exception round trip of each is not paid. The cost is the blocks of that run the
/// title does not write after all: they count as written at the next asking and are
/// copied again. Not measured in a run.
fn fault_ahead_blocks() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_FAULT_AHEAD").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(16))
}

thread_local! {
    /// The block this thread's last guard fault opened, and how many in a row
    /// followed the one before them.
    static LAST_FAULT: std::cell::Cell<(usize, u32)> = const { std::cell::Cell::new((usize::MAX - 1, 0)) };
}

/// The fault of this thread on `block` was taken: see [`fault_ahead_blocks`].
fn fault_ahead(block: usize) {
    let n = fault_ahead_blocks();
    if n == 0 || !crate::toggled!("VICTORY_FAULT_AHEAD_LIVE") {
        return;
    }
    let run = LAST_FAULT.with(|last| {
        let (before, run) = last.get();
        let run = if block == before.wrapping_add(1) { run + 1 } else { 0 };
        last.set((block, run));
        run
    });
    if run < 2 {
        return;
    }
    for next in block + 1..=block + n {
        // (Not ours to open: another thread's, or never guarded.)
        if !PROTECTED.any(next, next + 1) || open_faulted(next * BLOCK).0 == 0 {
            break;
        }
        LAST_FAULT.with(|last| last.set((next, run)));
    }
}

/// Whether `at` is committed read-write memory now.
fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

/// A runtime that keeps views in its books alone, for tests
/// ([`use_soft_views`]; one set of hooks for the whole test process).
#[cfg(test)]
pub(crate) mod test_books {
    /// What that runtime keeps in its books alone: address, bytes, and
    /// where their pages are (0: nowhere, never read); apart from each other.
    pub(crate) static IN_BOOKS: std::sync::Mutex<Vec<(usize, usize, usize)>> = std::sync::Mutex::new(Vec::new());

    /// Its hooks: the views are [`IN_BOOKS`], read from their pages; it
    /// makes none real itself.
    pub(crate) fn books() {
        super::use_soft_views(super::SoftViews {
            materialize: |_, _| false,
            fault: |_, _| false,
            read: |at, to, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let readable = |view: &&(usize, usize, usize)| view.2 != 0 && (view.0..view.0 + view.1).contains(&at);
                if let Some(&(base, bytes, pages)) = views.iter().find(readable) {
                    let n = (base + bytes - at).min(len);
                    // SAFETY: the test's pages hold the view's bytes, and
                    // its `to` as many as it asked for.
                    unsafe { std::ptr::copy_nonoverlapping((pages + (at - base)) as *const u8, to, n) };
                    return (true, n);
                }
                let next = views.iter().filter(|view| view.2 != 0).map(|view| view.0).filter(|&base| base > at).min();
                (false, next.map_or(len, |next| (next - at).min(len)))
            },
            runs: |at, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let mut runs: Vec<(usize, usize)> = views
                    .iter()
                    .map(|&(base, bytes, _)| (base.max(at), (base + bytes).min(at + len)))
                    .filter(|&(from, to)| from < to)
                    .map(|(from, to)| (from, to - from))
                    .collect();
                runs.sort_unstable();
                runs
            },
        });
    }
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    #[test]
    fn ranges_asked_ahead_hold_what_lies_in_one_of_them() {
        let all = [(10, 20), (12, 14), (30, 40), (15, 35), (50, 51)];
        let mut ahead = Ahead::new();
        ahead.set(all.to_vec());
        for first in 0..60 {
            for last in first + 1..62 {
                let slow = all.iter().any(|&(a, b)| a <= first && last <= b);
                assert_eq!(ahead.holds(first, last), slow, "{first}..{last}");
            }
        }
        assert!(!Ahead::new().holds(0, 1));
        assert_eq!(ahead.take().len(), all.len());
        assert!(ahead.is_empty() && !ahead.holds(10, 11));
    }

    #[test]
    fn the_parts_of_a_page_written_since_it_was_taken() {
        let mut j = Shard::new();
        assert_eq!(j.parts_since(7, 0), WHOLE);
        assert_eq!(j.note(7, WHOLE, 3), 0);
        // Parts 0 and 5 at 4, part 5 again at 6: at 2 the whole page is due.
        assert_eq!(j.note(7, 0b10_0001, 4), 3);
        assert_eq!(j.note(7, 0b10_0000, 6), 4);
        assert_eq!(j.parts_since(7, 2), WHOLE);
        assert_eq!(j.parts_since(7, 3), 0b10_0001);
        assert_eq!(j.parts_since(7, 4), 0b10_0000);
        assert_eq!(j.parts_since(7, 5), 0b10_0000);
        assert_eq!(j.parts_since(7, 6), 0);
        // Written whole: all of it, whoever took it before.
        assert_eq!(j.note(7, WHOLE, 8), 6);
        assert_eq!(j.parts_since(7, 7), WHOLE);
        // A page never written before: what was not named was never written.
        assert_eq!(j.note(9, 0b100, 9), 0);
        assert_eq!(j.parts_since(9, 5), 0b100);
    }
}

/// Serializes tests across modules that drive the process-wide
/// `ask_once`/`ask_ahead` submission state.
#[cfg(test)]
pub(crate) fn ask_once_test_lock() -> std::sync::MutexGuard<'static, ()> {
    tests::ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    #[test]
    fn blocks_to_open_are_joined_into_runs() {
        let runs = |mut blocks: Vec<usize>| block_runs(&mut blocks);
        assert_eq!(runs(vec![]), []);
        assert_eq!(runs(vec![7]), [(7, 8)]);
        // Out of order, repeated (a block shown at two addresses), and apart.
        assert_eq!(runs(vec![9, 4, 5, 5, 6, 12, 10]), [(4, 7), (9, 11), (12, 13)]);
        assert_eq!(runs(vec![3, 2, 1, 0]), [(0, 4)]);
    }

    /// One call opens a run of read-only blocks; a run that is not all ours
    /// (here: other memory's code protection first) is refused or put back and
    /// left to the blocks one by one.
    #[test]
    fn a_run_of_blocks_is_opened_with_one_call() {
        use windows_sys::Win32::System::Memory::{
            MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_READONLY, VirtualProtect, VirtualQuery,
        };
        let protection = |at: usize| {
            // SAFETY: plain data filled in by the query.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: a valid out pointer of the right size.
            unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
            info.Protect
        };
        // SAFETY: four blocks of ours, committed.
        let p = unsafe { VirtualAlloc(std::ptr::null(), 4 * BLOCK, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        let mut old = 0;
        // SAFETY: ours.
        assert_ne!(unsafe { VirtualProtect(p as *const _, 4 * BLOCK, PAGE_READONLY, &mut old) }, 0);
        assert!(open_run(p / BLOCK, p / BLOCK + 4));
        assert!((0..4).all(|i| protection(p + i * BLOCK) == PAGE_READWRITE));
        // The first block is code now: put back, and told not done.
        // SAFETY: ours.
        assert_ne!(unsafe { VirtualProtect(p as *const _, BLOCK, PAGE_EXECUTE_READ, &mut old) }, 0);
        assert!(!open_run(p / BLOCK, p / BLOCK + 4));
        assert_eq!(protection(p), PAGE_EXECUTE_READ);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn written_pages_are_reported_to_every_asker() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4 * PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(p, 0);
        let (start, end) = (p, p + 4 * PAGE);
        // The journal may hold pages of another test's memory that was here.
        let (none, before) = writes(start, end, false).expect("watched");
        assert!(before.iter().all(|&(_, w)| w < none), "{before:?}");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
        let (now, after) = writes(start, end, false).expect("watched");
        let new = |w: Vec<(usize, u64)>| w.into_iter().filter(|w| w.1 > none).collect::<Vec<_>>();
        assert_eq!(new(after), [(p / PAGE + 1, now)]);
        // Another asker after the kernel's bit was cleared still sees it.
        let (later, again) = writes(p + PAGE, p + 2 * PAGE, false).expect("watched");
        assert!(later > now);
        assert_eq!(new(again), [(p / PAGE + 1, now)]);
        let mut plain = vec![0u8; PAGE];
        assert!(
            writes(
                plain.as_mut_ptr() as usize,
                plain.as_ptr() as usize + PAGE,
                true
            )
            .is_none()
        );
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A kernel read into a guarded view block fails; opened first, it
    /// lands and the block counts as written.
    #[test]
    fn kernel_reads_into_guarded_blocks_after_opening() {
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK).Value as usize
        };
        assert_ne!(view, 0);
        assert!(guard(view, view + 2 * BLOCK).is_some()); // now read-only
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        // `ReadFile` inside: the kernel writes the view.
        let read = |file: &mut std::fs::File| {
            file.rewind().unwrap();
            // SAFETY: 13 bytes of our view, nothing else refers to them.
            let into = unsafe { std::slice::from_raw_parts_mut((view + 100) as *mut u8, 13) };
            file.read(into).is_ok_and(|n| n == 13)
        };
        assert!(
            !read(&mut file),
            "the kernel does not fault into our handler"
        );
        writing(view + 100, 13);
        assert!(read(&mut file));
        // SAFETY: the bytes just read.
        let landed = unsafe { std::slice::from_raw_parts((view + 100) as *const u8, 13) };
        assert_eq!(landed, b"from the disk");
        assert_eq!(
            guard(view, view + 2 * BLOCK),
            Some((view / PAGE..view / PAGE + 1).collect())
        );
        // Before the view goes, as the runtime does: the address may be
        // another test's the moment it is free.
        title_memory_unmapping(view, 2 * BLOCK);
        // SAFETY: our view.
        unsafe {
            UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                },
            )
        };
    }

    /// A placeholder of `blocks` blocks, each its own.
    fn placeholder(blocks: usize) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder, split.
        unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            for block in 0..blocks - 1 {
                assert_ne!(
                    VirtualFree((p + block * BLOCK) as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER),
                    0
                );
            }
            p
        }
    }

    /// Private memory of `protect` in place of the placeholder of one block.
    fn private_at(at: usize, protect: u32) {
        use windows_sys::Win32::System::Memory::{MEM_REPLACE_PLACEHOLDER, VirtualAlloc2};
        // SAFETY: our placeholder.
        let got = unsafe {
            VirtualAlloc2(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                at as *const _,
                BLOCK,
                MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
                protect,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(got as usize, at);
    }

    fn protection(at: usize) -> u32 {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: plain data the query fills in.
        unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.Protect
        }
    }

    /// A refresh between the opening of a kernel read's destination and the
    /// read itself leaves it open: the read lands, and is seen.
    #[test]
    fn a_refresh_leaves_open_what_the_kernel_is_writing() {
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
        assert!(writes(at, at + 2 * BLOCK, true).is_some());
        assert!(published(at, at + 2 * BLOCK) || !light());
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        file.rewind().unwrap();
        let writing = kernel_writing(at + 100, 13);
        // The refresh: the block being written is new to it every time, and
        // stays open; the other is as it was.
        for _ in 0..2 {
            assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
            let (now, found) = writes(at, at + BLOCK, true).expect("a view");
            assert!(found.contains(&(at / PAGE, now)));
            assert!(writable(at) && !writable(at + BLOCK));
            assert!(!published(at, at + BLOCK));
        }
        // SAFETY: 13 bytes of our view, nothing else refers to them.
        let into = unsafe { std::slice::from_raw_parts_mut((at + 100) as *mut u8, 13) };
        assert_eq!(file.read(into).expect("the kernel's write lands"), 13);
        assert_eq!(into, b"from the disk");
        drop(writing);
        // Seen by the next refresh, and guarded again.
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        assert!(!writable(at));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    /// A hole the kernel is to write is no known hole meanwhile, nor is one
    /// the runtime has begun to change; after that it is again.
    #[test]
    fn what_is_left_alone_is_no_known_hole() {
        let p = placeholder(3);
        let known = |block: usize| published(p + block * BLOCK, p + (block + 1) * BLOCK);
        let ask = || writes(p, p + 3 * BLOCK, true).expect("as a view");
        ask();
        let holes = known_holes();
        assert!((0..3).all(known) == holes);
        let writing = kernel_writing(p + BLOCK + 5, 100);
        for _ in 0..2 {
            assert!(known(0) == holes && !known(1) && known(2) == holes);
            let (now, written) = ask();
            assert!(written.contains(&(p / PAGE + 1, now)));
            assert!(written.iter().all(|w| w.0 == p / PAGE + 1 || w.1 < now));
        }
        assert!(!guards().held.contains(p / BLOCK + 1));
        drop(writing);
        ask();
        assert!((0..3).all(known) == holes);
        {
            let _changing = title_memory_remapping();
            title_memory_unmapping(p, BLOCK);
            ask();
            assert!(!known(0) && !guards().held.contains(p / BLOCK));
        }
        ask();
        assert!((0..3).all(known) == holes);
        title_memory_freed(p, BLOCK);
        assert!(!known(0) && !guards().held.contains(p / BLOCK));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A refresh during a change of mapping guards nothing the runtime has
    /// begun to unmap: no note of it stays behind.
    #[test]
    fn nothing_is_guarded_between_our_forgetting_it_and_its_unmapping() {
        use windows_sys::Win32::System::Memory::CreateFileMappingW;
        // SAFETY: a pagefile section of a block.
        let section =
            unsafe { CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null()) };
        assert!(!section.is_null());
        let at = view_kept(section, 0, BLOCK);
        assert!(writes(at, at + BLOCK, true).is_some());
        let changing = title_memory_remapping();
        title_memory_unmapping(at, BLOCK);
        assert!(writes(at, at + BLOCK, true).is_some());
        {
            let g = guards();
            assert!(!g.protected.contains(at / BLOCK) && !g.clean.contains(at / BLOCK));
        }
        assert!(!published(at, at + BLOCK));
        unmap_keeping(at);
        drop(changing);
        release_address(at, BLOCK);
        assert!(!guards().left_alone(at / BLOCK));
    }

    /// Memory at an address where blocks were guarded or absent is not
    /// taken for them: code stays code, private memory is not guarded.
    #[test]
    fn other_memory_at_a_guarded_address_keeps_its_protection() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MapViewOfFile3, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let p = placeholder(3);
        // SAFETY: a section's block in place of the first placeholder.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                p as *const _,
                0,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p);
        // One block guarded, two absent.
        assert_eq!(guard(p, p + 3 * BLOCK).map(|w| w.len()), Some(3));
        // Not told of what comes: the view goes, code is there; and private
        // memory in the holes.
        // SAFETY: our view.
        assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
        private_at(p, PAGE_EXECUTE_READ);
        private_at(p + BLOCK, PAGE_READWRITE);
        private_at(p + 2 * BLOCK, PAGE_EXECUTE_READWRITE);
        // (The runtime's allocations it tells of, or the holes stay known.)
        title_memory_allocated(p + BLOCK, 2 * BLOCK);
        let as_made = || {
            assert_eq!(protection(p), PAGE_EXECUTE_READ);
            assert_eq!(protection(p + BLOCK), PAGE_READWRITE);
            assert_eq!(protection(p + 2 * BLOCK), PAGE_EXECUTE_READWRITE);
        };
        let holes = [p / PAGE + 1, p / PAGE + 2];
        for _ in 0..2 {
            let written = guard(p, p + 3 * BLOCK).expect("as a view");
            assert!(holes.iter().all(|page| written.contains(page)), "copied every time");
            as_made();
            let g = guards();
            assert!(holes.iter().all(|&block| !g.held.contains(block) && !g.absent.contains(block)));
        }
        writing(p, BLOCK);
        as_made();
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our allocations.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// Memory the title frees leaves no note of its blocks, whether it names
    /// its length or the allocation.
    #[test]
    fn freed_memory_leaves_no_notes() {
        let p = placeholder(3);
        let noted = |block: usize| {
            let g = guards();
            let block = p / BLOCK + block;
            g.protected.contains(block) || g.clean.contains(block) || g.absent.contains(block)
        };
        assert!(guard(p, p + 3 * BLOCK).is_some());
        assert!(noted(0) && noted(1) && noted(2));
        // The middle allocation.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(0) && !noted(1) && noted(2));
        title_memory_freed(p, BLOCK);
        assert!(!noted(0) && noted(2));
        // Nothing noted there: nothing to do, and nothing beside it.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(2));
        title_memory_freed(p + 2 * BLOCK, 0);
        assert!(!noted(2));
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// [`tight`]: ranges join when near or in one kernel page table, and
    /// not across a gap that the spans' 8 MiB would have walked.
    #[test]
    fn tight_ranges_join_only_near_or_in_one_page_table() {
        let t = KERNEL_TABLE;
        // In the page table where the run ends, however far.
        assert!(joins(5 * t + 1, 6 * t - 1, 0, true));
        // The next page table: only within the gap.
        assert!(!joins(5 * t + 1, 6 * t, 0, true));
        assert!(joins(5 * t + 1, 6 * t, t, true));
        // A run that ends where a table ends is not in the next one.
        assert!(!joins(6 * t, 6 * t + 1, 0, true));
        // As before without the switch.
        assert!(joins(1, 1 + AHEAD_GAP, AHEAD_GAP, false));
        assert!(!joins(1, 2 + AHEAD_GAP, AHEAD_GAP, false));
        // Ranges that share pages are one, those that only meet are not
        // (a reservation may end there), in order.
        let at = 0x7ff1_0000_0000usize;
        let joined = tight_ranges(&[
            (at + 5 * PAGE, at + 6 * PAGE),
            (at + 100, at + PAGE + 1),
            (at + PAGE + 10, at + 2 * PAGE),
            (at + 2 * PAGE, at + 3 * PAGE),
            (at + 9 * PAGE, at + 9 * PAGE),
        ]);
        assert_eq!(joined, [(at, at + 2 * PAGE), (at + 2 * PAGE, at + 3 * PAGE), (at + 5 * PAGE, at + 6 * PAGE)]);
    }

    /// With [`tight`] a submission's one asking walks the ranges it is given
    /// and not the memory between them: a page written there is still the
    /// kernel's to report. What the ranges hold that was written is noted.
    /// Serializes tests that drive the process-wide `ask_once`/`ask_ahead`
    /// submission state (which in production has one submitting thread).
    pub(super) static ASK_ONCE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_tight_asking_leaves_the_memory_between_its_ranges_alone() {
        let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const LEN: usize = 8 << 20;
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) }
            as usize;
        assert_ne!(p, 0);
        let (a, between, b) = (p, p + (3 << 20), p + (6 << 20));
        // SAFETY: committed pages of ours.
        unsafe {
            for at in [a, between, b] {
                (at as *mut u8).write_volatile(1);
            }
        }
        TIGHT_IN_TEST.set(Some(Some(0)));
        // (6 MiB apart: the spans' gap would join them, and walk `between`.)
        ask_once(&[(a, a + PAGE), (b, b + PAGE)]);
        let (_, written) = writes(a, a + PAGE, false).expect("write-watched");
        ask_once_end();
        TIGHT_IN_TEST.set(None);
        assert!(written.iter().any(|w| w.0 == a / PAGE && w.1 > 0), "the write in the range was noted");
        let still = {
            let _held = Asking::hold(between / PAGE, between / PAGE + 1);
            kernel_written(between / PAGE, between / PAGE + 1).expect("write-watched")
        };
        assert_eq!(still.len(), 1, "the page between the ranges was asked about");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// Two submissions' askings stand beside each other, each answering for
    /// its own ranges under its own number: a page the title wrote between
    /// the first asking and the second, in the first's range, is answered
    /// under the first's number (which is older than the write), not the
    /// second's; ending one leaves the other; and once none holds the range
    /// the kernel finds the write and notes it above both numbers.
    #[test]
    fn askings_beside_each_other_answer_under_their_own_numbers() {
        let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let (a, b) = ([(p, p + 2 * PAGE)], [(p + 4 * PAGE, p + 6 * PAGE)]);
        let ha = standing_in(&a);
        // After A's asking, in A's range, before B's.
        // SAFETY: a committed page of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        let hb = standing_in(&b);
        assert!(ha != 0 && hb != 0 && ha != hb);
        let (na, noted_a) = writes(p, p + 2 * PAGE, false).expect("watched");
        let (nb, _) = writes(p + 4 * PAGE, p + 6 * PAGE, false).expect("watched");
        assert!(na < nb, "A's range is answered under A's number ({na}), not B's ({nb})");
        assert!(noted_a.iter().all(|&(_, at)| at <= na), "nobody noted the write yet: {noted_a:?}");
        // B ends: A's range is still answered from the journal, as before.
        end_standing(hb);
        assert_eq!(writes(p, p + 2 * PAGE, false).map(|a| a.0), Some(na));
        // A ends: the kernel is asked, and finds the write.
        end_standing(ha);
        assert!(journal().standings.is_empty());
        let (n3, found) = writes(p, p + 2 * PAGE, false).expect("watched");
        assert!(n3 > nb, "{n3} is not after {nb}");
        assert!(found.iter().any(|&(page, at)| page == p / PAGE + 1 && at > nb), "the write is noted above both askings: {found:?}");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A thread in the mode of [`alongside`] leaves the journal's one asking
    /// alone (and ends only its own), and its `wrote` moves only its own
    /// number.
    #[test]
    fn a_thread_beside_leaves_the_journals_one_asking_alone() {
        let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let (single, own) = ([(p, p + 2 * PAGE)], [(p + 4 * PAGE, p + 6 * PAGE)]);
        ask_once(&single);
        assert!(journal().kept);
        let n_single = journal().ahead_asked;
        let n_own = std::thread::scope(|s| {
            s.spawn(|| {
                let _beside = alongside();
                ask_once(&own);
                let n = journal().standings.iter().map(|s| s.number).max().expect("a standing asking");
                // Its own writes move its own number, not the single asking's.
                wrote(p + 4 * PAGE, 8);
                let after = journal().standings.iter().map(|s| s.number).max().unwrap();
                assert!(after > n, "{after} is not after {n}");
                assert_eq!(journal().ahead_asked, n_single);
                // (Dropped with the guard: the thread's asking ends.)
                after
            })
            .join()
            .unwrap()
        });
        assert!(n_own > n_single);
        assert!(journal().kept, "the single asking stands");
        assert_eq!(journal().ahead_asked, n_single);
        assert!(journal().standings.is_empty(), "the thread's own ended with it");
        ask_once_end();
        assert!(!journal().kept);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// Beside others, a thread's standing asking is the submission's one
    /// asking: a flush's `ask_ahead` makes no asking of the kernel (no new
    /// number) and `ask_ahead_done` leaves the journal's ranges alone, as with
    /// the journal's `kept` in the serial run.
    #[test]
    fn a_flush_after_a_standing_asking_asks_nothing() {
        let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let ranges = [(p, p + PAGE), (p + 2 * PAGE, p + 3 * PAGE), (p + 5 * PAGE, p + 6 * PAGE)];
        std::thread::scope(|s| {
            s.spawn(|| {
                let _beside = alongside();
                ask_once(&ranges);
                assert!(once_stands());
                let (asked, ahead_asked) = (ASKED.load(std::sync::atomic::Ordering::Relaxed), journal().ahead_asked);
                ask_ahead(&ranges);
                ask_ahead_done();
                assert_eq!(ASKED.load(std::sync::atomic::Ordering::Relaxed), asked, "the flush asked the kernel again");
                assert_eq!(journal().ahead_asked, ahead_asked);
            })
            .join()
            .unwrap();
        });
        assert!(!once_stands());
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A write between another thread's asking about a range and the second
    /// part of a submission's one asking is later than what that thread
    /// copied.
    #[test]
    fn the_rest_of_the_one_asking_has_a_number_of_its_own() {
        let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        // One range: `ask_ahead` leaves it.
        let ranges = [(p, p + 4 * PAGE)];
        ask_ahead(&ranges);
        let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_rest(&ranges, false);
        let last = journal().notes.range(p / PAGE + 1, p / PAGE + 2).first().map(|n| n.1);
        ask_once_end();
        assert!(last.is_some_and(|last| last > copied), "{last:?} is not after {copied}");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A carried asking (`VICTORY_ASK_LINE`) answers a later submission whose
    /// ranges it holds, under its own number: what was written before it is in
    /// the notes, what a told landing writes after it is noted above that
    /// number, and what the title writes after it is found by the asking that
    /// follows it (no bit was reset), above every number a copy could have been
    /// stamped with on the carried answers.
    #[test]
    fn a_carried_asking_leaves_no_write_unnoticed() {
        let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 16 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let page = |n: usize| p + n * PAGE;
        let (a, b) = ((page(0), page(4)), (page(4), page(8)));
        let write = |n: usize| {
            // SAFETY: a committed page of ours.
            unsafe { (page(n) as *mut u8).write_volatile(1) };
        };
        // Written before the asking, in both lists' ranges.
        write(1);
        write(5);
        let handle = carry_ask(&[a, b]);
        assert_ne!(handle, 0);
        // The first submission: answered under the carried asking's number.
        let (n1, found) = writes(a.0, a.1, false).expect("watched");
        assert!(found.iter().any(|&(pg, at)| pg == page(1) / PAGE && at <= n1 && at > 0), "page 1 is noted: {found:?}");
        ask_once_end();
        assert!(!journal().kept);
        // After the asking: a told landing in the first range, a write of the
        // title in the second (the kernel's bit for it stays set).
        writing_as(writers::Writer::Landed, page(2), 8);
        write(6);
        // The second submission is answered from the journal, under the same
        // number, and does not ask the kernel.
        assert!(carry_use(handle));
        let asked = ASKED.load(std::sync::atomic::Ordering::Relaxed);
        let (n2, found_b) = writes(b.0, b.1, false).expect("watched");
        assert_eq!(n2, n1, "the same number as the asking made");
        assert_eq!(ASKED.load(std::sync::atomic::Ordering::Relaxed), asked, "the carried asking asked the kernel again");
        assert!(found_b.iter().any(|&(pg, _)| pg == page(5) / PAGE), "page 5 was written before the asking: {found_b:?}");
        let (_, found_a) = writes(a.0, a.1, false).expect("watched");
        assert!(
            found_a.iter().any(|&(pg, at)| pg == page(2) / PAGE && at > n1),
            "a told landing is noted above the carried number: {found_a:?}"
        );
        ask_once_end();
        carry_end(handle);
        // Nothing stands: the kernel is asked and finds the late write, above
        // every number a copy taken on the carried answers carries.
        let (n3, found_late) = writes(b.0, b.1, false).expect("watched");
        assert!(n3 > n1);
        assert!(found_late.iter().any(|&(pg, at)| pg == page(6) / PAGE && at > n1), "page 6 is found: {found_late:?}");
        assert!(!carry_use(handle), "an ended asking is not used");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// What the carried asking saves, in kernel time: 9 submissions a frame
    /// over a 192 MiB heap write-watched with the title's threads running (6
    /// spinning, so that a flush of the page tables reaches their cores) and
    /// 1,500 pages written a frame, spread; each submission asked alone, or
    /// three at a time as the line allows. Run by hand: `cargo test --profile
    /// quick -p victory-gpu --lib carried_asking_microbench -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn carried_asking_microbench() {
        let _guard = ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const HEAP: usize = 192 << 20;
        const GROUPS: usize = 9;
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe { VirtualAlloc(std::ptr::null(), HEAP, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        let pages = HEAP / PAGE;
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut seed = 12345u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        // Each group's ranges: 24 pieces of 64 KiB to 2 MiB in the heap, as a
        // submission's spans are.
        let groups: Vec<Vec<(usize, usize)>> = (0..GROUPS)
            .map(|_| {
                (0..24)
                    .map(|_| {
                        let at = next(pages - 600);
                        (p + at * PAGE, p + (at + 16 + next(500)) * PAGE)
                    })
                    .collect()
            })
            .collect();
        let mut run = |carry: usize| -> (f64, u64) {
            let mut total = std::time::Duration::ZERO;
            let mut kernel = 0;
            for _ in 0..40 {
                let mut g = 0;
                while g < GROUPS {
                    // The title writes between submissions: ~170 pages.
                    for _ in 0..170 {
                        // SAFETY: committed memory of ours.
                        unsafe { ((p + next(pages) * PAGE) as *mut u8).write_volatile(1) };
                    }
                    let before = ASKED.load(std::sync::atomic::Ordering::Relaxed);
                    let began = std::time::Instant::now();
                    let upto = (g + carry).min(GROUPS);
                    let all: Vec<(usize, usize)> = groups[g..upto].iter().flatten().copied().collect();
                    if carry == 1 {
                        ask_once(&all);
                        ask_once_end();
                    } else {
                        let handle = carry_ask(&all);
                        ask_once_end();
                        carry_end(handle);
                    }
                    total += began.elapsed();
                    kernel += ASKED.load(std::sync::atomic::Ordering::Relaxed) - before;
                    g = upto;
                }
            }
            (total.as_secs_f64() * 1e3 / 40.0, kernel / 40)
        };
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(|| {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                });
            }
            for carry in [1, 2, 3, 4, 1] {
                let (ms, kernel) = run(carry);
                eprintln!("{carry} submissions to an asking: {ms:.2} ms a frame, {kernel} kernel askings a frame");
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The runtime maps a view and then tells us; a copy's refresh on another
    /// thread can guard it in between. Told, it is the title's to write: a
    /// block left read-only and forgotten would be an access violation in
    /// title code.
    #[test]
    fn a_block_guarded_before_we_were_told_of_its_view_can_be_written() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write; the
        // view holds it.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK);
            CloseHandle(section);
            view
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        // The refresh, then the runtime's word.
        assert!(guard(at, at + 2 * BLOCK).is_some());
        assert!(!writable(at) && !writable(at + BLOCK));
        title_memory_remapped(at, 2 * BLOCK);
        assert!(writable(at) && writable(at + BLOCK));
        // SAFETY: inside the view; a fault would end the process.
        unsafe { ((at + 8) as *mut u8).write_volatile(1) };
        // Looked at again as new, and guarded again.
        assert_eq!(
            guard(at, at + 2 * BLOCK),
            Some((at / PAGE..at / PAGE + 2).collect())
        );
        assert!(!writable(at));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    #[test]
    fn writes_in_partly_committed_view_blocks_are_reported() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            SEC_RESERVE, UnmapViewOfFile,
        };

        const SIZE: usize = 3 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                // SAFETY: our view is still mapped.
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        // SAFETY: a new reserved pagefile section. The view holds its own
        // reference after we close the handle, including on assertion failure.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SIZE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        let commit = |at: usize, len| {
            // SAFETY: these pages belong to our reserved view.
            let committed = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT, PAGE_READWRITE) };
            assert_eq!(committed as usize, at);
        };
        let early = start + BLOCK + 3 * KERNEL_PAGE;
        let late = start + 2 * BLOCK + 3 * KERNEL_PAGE;
        commit(start, BLOCK);
        commit(early, KERNEL_PAGE);
        let refresh = || guard(start, start + SIZE).unwrap();
        assert_eq!(refresh(), [start / PAGE, early / PAGE, late / PAGE]);
        // The last block is still entirely reserved.
        assert!(!refresh().contains(&(late / PAGE)));

        commit(late, KERNEL_PAGE); // Ordinary commit, without a runtime mapping notification.
        for at in [early, late] {
            assert!(writable(at));
            // SAFETY: each address is inside its committed read-write page.
            unsafe { (at as *mut u8).write_volatile(1) };
        }
        assert_eq!(refresh(), [early / PAGE, late / PAGE]);
    }

    /// A range of view memory whose first block is not mapped is a view
    /// all the same: its blocks are reported once, then the ones written
    /// or mapped since.
    #[test]
    fn a_range_that_begins_in_an_unmapped_block_is_guarded() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of three; the middle block is mapped first.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (3 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        // Nothing mapped at all: a view with every block absent.
        assert!(is_view(p, p + 3 * BLOCK));
        let middle = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        // The range begins in the placeholder, its middle block is a view.
        assert!(is_view(p, p + 3 * BLOCK));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()), "nothing written since");
        // SAFETY: inside the mapped middle block.
        unsafe { ((p + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        let first = map(0);
        title_memory_remapped(p, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(0).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        // Memory of ours that is no view stays none.
        let mut local = [0u8; 16];
        let at = local.as_mut_ptr() as usize;
        assert!(!is_view(at, at + local.len()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), middle, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// Blocks of a placeholder between views are reported once, then not
    /// again (they cannot be guarded) until the runtime maps them.
    #[test]
    fn unmapped_blocks_are_reported_once_until_mapped() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of two; block 0 shows the section's first block, as the
        // runtime maps physical pages.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let first = map(0);
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(
            guard(p, p + 3 * BLOCK),
            Some(Vec::new()),
            "nothing written since"
        );
        let second = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), second, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// A view of `bytes` of `section` from `offset`, mapped into a placeholder
    /// of its own (as the runtime maps title memory). Unmapped by
    /// [`unmap_keeping`] it leaves its address ours, so that no other test
    /// maps something there while a change of mapping that names the address
    /// is under way ([`Guards::changing`] holds it until the change is done:
    /// memory a test mapped there meanwhile would be left alone by every
    /// asking). Freed by [`release_address`] after the change.
    pub(super) fn view_kept(section: *mut std::ffi::c_void, offset: u64, bytes: usize) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder, replaced by a view of the section.
        unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                bytes,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            );
            assert!(!at.is_null(), "{}", std::io::Error::last_os_error());
            let view = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                at,
                offset,
                bytes,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value, at, "{}", std::io::Error::last_os_error());
            at as usize
        }
    }

    /// The view of [`view_kept`] is unmapped, and its address is a placeholder
    /// of ours again.
    pub(super) fn unmap_keeping(view: usize) {
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a view of ours.
        let done = unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }, MEM_PRESERVE_PLACEHOLDER)
        };
        assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
    }

    /// What the title's bytes put in beside a guard left noted for the blocks
    /// of `[at, at + bytes)` ([`BESIDE`]), which no asking took, is forgotten:
    /// it is of the view there, and the next memory at the address would be
    /// told as written by it, whatever test it is of. (Every view of a page
    /// is noted, so one that goes while another test's thread puts bytes in
    /// beside its own guard is noted too.)
    fn forget_beside(at: usize, bytes: usize) {
        (at / BLOCK..(at + bytes).div_ceil(BLOCK)).for_each(|block| BESIDE.clear(block));
    }

    /// The placeholder [`unmap_keeping`] left is given back.
    pub(super) fn release_address(at: usize, bytes: usize) {
        forget_beside(at, bytes);
        // SAFETY: our placeholder.
        assert_ne!(unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) }, 0);
    }

    /// A pagefile section mapped twice: two views of the same physical
    /// pages, the second left for the test; the section handle, the two
    /// addresses.
    pub(super) fn two_views(bytes: usize) -> (usize, usize, usize) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile,
        };
        // SAFETY: a fresh pagefile section, mapped twice; the views keep
        // the section alive and the handle is closed by the caller.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            assert_ne!(one, 0);
            assert_ne!(two, 0);
            crate::inplace::title_memory_view(one, bytes, section as usize, 0);
            crate::inplace::title_memory_view(two, bytes, section as usize, 0);
            (section as usize, one, two)
        }
    }

    /// The section of [`two_views`] is closed and its views unmapped; the
    /// guard is told they are gone first.
    pub(super) fn drop_views(section: usize, views: &[usize], bytes: usize) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        for &view in views {
            title_memory_remapped(view, bytes);
            forget_beside(view, bytes);
            // SAFETY: a view of the section mapped by `two_views`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                })
            };
        }
        // SAFETY: the section's last reference.
        unsafe { CloseHandle(section as *mut std::ffi::c_void) };
    }

    /// The title wrote the pages of a guarded texture through another view
    /// of them: the fault at that view is the guard's to see, and the
    /// guarded view's next check reports the pages written.
    #[test]
    fn a_write_through_another_view_is_reported_at_the_guarded_one() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        // The first check takes it in (and every view of its pages).
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        // Writing through the other view faults into the handler, which
        // opens that view and the guarded one: the next check sees it.
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A view of guarded pages is mapped anew: it is writable, so the
    /// guarded view checks its pages again (and guards the new view).
    #[test]
    fn a_view_mapped_beside_a_guarded_one_makes_it_check_again() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        title_memory_remapped(other, SIZE);
        crate::inplace::title_memory_view(other, SIZE, section, 0);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A write of the runtime's own, told at one view of the pages
    /// (`writing`): the other views' next checks report the pages written.
    #[test]
    fn a_write_told_at_one_view_is_reported_at_the_others() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        writing(other + BLOCK, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        // Half a page and the next: both blocks, not just the first's.
        writing(other + BLOCK / 2, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// Both views of the pages are checked, each for a copy of its own
    /// (the title shows one physical page at several addresses, and each
    /// address has its host copy): a write through either is reported at
    /// both, whichever is checked first. Guarding the pages for the first
    /// view's check must not note the second view clean, or its copy would
    /// keep the bytes from before the write.
    #[test]
    fn a_write_is_reported_at_every_checked_view() {
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages = |view: usize, block: usize| (view + block * BLOCK) / PAGE;
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0), pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0), pages(two, 1)]), "the second view's first check");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()), "nothing written yet");
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()), "nothing written yet");
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((two + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 1)]), "written through this view, checked second");
        // SAFETY: the first view, as above.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0)]));
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0)]), "written through this view, checked second");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()));
        drop_views(section, &[one, two], SIZE);
    }

    /// A write opens the view it goes through and no other: the others stay
    /// read-only, are told as written, and take writes of their own.
    #[test]
    fn a_write_opens_the_view_it_goes_through() {
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(writable(two) && !writable(one));
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert!(writable(two) && writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        // Written at the view that was left as it was, after the other.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "not clean, though never opened");
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // Of a page that was told at one view, a kernel write to the other
        // finds it open.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(!writable(one));
        writing(one, 8);
        assert!(writable(one));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block the title has just written is not made read-only, and is told
    /// as written at each asking, at every view of it, until it has rested.
    #[test]
    fn a_block_just_written_rests() {
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        let rests = |rests: bool| REST_IN_TEST.set(std::time::Duration::from_secs(if rests { 3600 } else { 0 }));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        rests(true);
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "nothing written: as it was");
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
            assert!(writable(two), "no fault for the next write");
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK) && !published(one, one + BLOCK));
            unsafe { ((two + 8) as *mut u8).write(1) };
        }
        rests(false);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What is put in beside a guard is told at every view, once, and the
    /// block stays read-only; until it has had its share.
    #[test]
    fn what_the_title_puts_in_beside_a_guard_is_told() {
        let (section, one, two) = two_views(BLOCK);
        crate::title_memory_section(section, BLOCK as u64, true);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        assert!(writes(one, one + BLOCK, true).is_some() && writes(two, two + BLOCK, true).is_some());
        put_count(one / BLOCK).store(0, std::sync::atomic::Ordering::Relaxed);
        let put = |byte: u8| loop {
            // SAFETY: a byte of the section's only page.
            let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(byte) });
            // (Other tests hold changes of mapping.)
            if done != Beside::Cannot {
                return done;
            }
        };
        for round in 1..4 {
            assert_eq!(put(round), Beside::Done);
            // SAFETY: the view the title reads it by.
            assert_eq!(unsafe { ((two + 100) as *const u8).read_volatile() }, round);
            assert!(!writable(one) && !writable(two) && !published(one, one + BLOCK) && !published(two, two + BLOCK));
            for view in [two, one] {
                assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
                assert_eq!(guard(view, view + BLOCK), Some(Vec::new()));
            }
        }
        for _ in 0..crate::titlewrite::MOST {
            assert_eq!(put(9), Beside::Done);
        }
        assert_eq!(put(9), Beside::Full);
        // A refresh between gives it its share again.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(put(9), Beside::Done);
        // Opened by a fault, it is told by that.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        // SAFETY: a view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(put_beside(one / BLOCK, 1, |_| panic!("it is not guarded")), Beside::Cannot);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
        crate::title_memory_section_gone(section);
    }

    /// Stores that fault, and copies, as the title makes them: what is there
    /// after, the block's guard and what the next asking says.
    #[test]
    fn stores_and_copies_of_the_title_leave_the_guard() {
        use std::sync::atomic::{AtomicU32, Ordering};
        unsafe extern "system-unwind" fn real(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            // SAFETY: by the caller.
            unsafe { std::ptr::copy(from, to, n) };
            to
        }
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        crate::title_memory_section(section, SIZE as u64, true);
        let pages = |view: usize| vec![view / PAGE, view / PAGE + 1];
        assert_eq!(guard(one, one + SIZE), Some(pages(one)));
        assert_eq!(guard(two, two + SIZE), Some(pages(two)));
        let copy = crate::titlewrite::import("memcpy", real as *const () as usize);
        crate::titlewrite::ON_IN_TEST.set(true);
        let copy = if copy == real as *const () as usize {
            crate::titlewrite::copy_for_test(real as *const () as usize)
        } else {
            copy
        };
        // SAFETY: of that signature.
        let copy: unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = unsafe { std::mem::transmute(copy) };
        // No change of mapping meanwhile but the other tests' moments of it:
        // a store that meets one opens the block, as before.
        let mut kept = 0;
        let quiet = || {
            while title_memory_reading_now().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        for round in 1..200u32 {
            quiet();
            // SAFETY (all): words of the view.
            unsafe { ((one + 64) as *mut u32).write_volatile(round) };
            let was = unsafe { AtomicU32::from_ptr((two + 64) as *mut u32) }.fetch_sub(1, Ordering::SeqCst);
            assert_eq!((was, unsafe { ((one + 64) as *const u32).read_volatile() }), (round, round - 1));
            let bytes = vec![round as u8; 3000 + round as usize];
            // Over the end of the first block.
            assert_eq!(unsafe { copy((one + BLOCK - 1000) as *mut u8, bytes.as_ptr(), bytes.len()) } as usize, one + BLOCK - 1000);
            let there = unsafe { std::slice::from_raw_parts((two + BLOCK - 1000) as *const u8, bytes.len()) };
            assert!(there == bytes && unsafe { ((two + BLOCK + 2000 + round as usize) as *const u8).read_volatile() } != round as u8);
            kept += usize::from(!writable(one) && !writable(two));
            for view in [one, two] {
                assert_eq!(guard(view, view + SIZE), Some(pages(view)), "round {round}");
                assert_eq!(guard(view, view + SIZE), Some(Vec::new()), "round {round}");
            }
        }
        assert!(kept > 10, "the guard stayed {kept} times: {:?}", crate::titlewrite::DONE);
        // What is there already is not written: nothing to tell.
        for k in 0..10 {
            // SAFETY (all): as above.
            unsafe { ((one + 64) as *mut u32).write_volatile(198) };
            let same = unsafe { std::slice::from_raw_parts((one + BLOCK - 900) as *const u8, 1500) }.to_vec();
            unsafe { copy((one + BLOCK - 900) as *mut u8, same.as_ptr(), same.len()) };
            assert!(!writable(one) && !writable(two), "{k}");
        }
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        // Many stores to a block: it is opened.
        quiet();
        for k in 0..20 {
            unsafe { ((one + 128 + k * 4) as *mut u32).write_volatile(7) };
        }
        assert!(writable(one));
        crate::titlewrite::ON_IN_TEST.set(false);
        drop_views(section, &[one, two], SIZE);
        crate::title_memory_section_gone(section);
    }

    /// Of a page taken before, what is taken again is the kernel's pages
    /// written since; where they are not known, all of it.
    #[test]
    fn what_is_taken_again_is_what_was_written() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            // SAFETY: committed pages of ours.
            unsafe { ((p + at) as *mut u8).write_volatile(1) }
        };
        let tracked = track(p, 4 * PAGE, false).expect("watched");
        // (Other tests' memory was here.)
        (0..4).for_each(|page| write(page * PAGE + 5));
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p, p + 4 * PAGE)], "never taken");
        assert!(tracked.take(p, p + 4 * PAGE).is_empty());
        write(PAGE + 5000);
        write(PAGE + 8192);
        write(PAGE + 65535);
        write(2 * PAGE);
        assert_eq!(
            tracked.take(p, p + 4 * PAGE),
            [(p + PAGE + 4096, p + PAGE + 3 * 4096), (p + 2 * PAGE - 4096, p + 2 * PAGE + 4096)]
        );
        write(2 * PAGE + 70);
        // Two askings' writes are in what is taken after both.
        assert!(writes(p, p + 4 * PAGE, false).is_some());
        write(2 * PAGE + 9000);
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p + 2 * PAGE, p + 2 * PAGE + 4096), (p + 2 * PAGE + 8192, p + 2 * PAGE + 12288)]);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The frames pages were last landed in.
    #[test]
    fn landed_pages_are_known_by_their_frame() {
        static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);
        let landed = &LANDED;
        for page in [0, 5, Landed::PAGES - 1, Landed::PAGES, 7 * Landed::PAGES + 3] {
            assert!(!landed.since(page, 0, 100));
            landed.note(page, 100);
            assert!(landed.since(page, 100, 100) && landed.since(page, 0, 100) && landed.since(page, 90, 110));
            assert!(!landed.since(page, 101, 110));
            landed.note(page, 0x1_0000_0005);
            assert!(landed.since(page, 0x1_0000_0000, 0x1_0000_0007) && !landed.since(page, 0x1_0000_0006, 0x1_0000_0007));
            assert!(!landed.since(page + 1, 0, 0x1_0000_0007));
        }
        landed.note(usize::MAX / 4096, 1);
        assert!(!landed.since(usize::MAX / 4096, 0, 1));
    }

    /// The set of blocks against another of the same.
    #[test]
    fn blocks_are_a_set() {
        let (set, mut other) = (Blocks::new(), BTreeSet::new());
        let mut seed = 1u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..40_000u32 {
            // About the ends of pieces and words.
            let block = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
            if next(3) == 0 {
                assert_eq!(set.remove(block), other.remove(&block));
            } else {
                assert_eq!(set.insert(block), other.insert(block));
            }
            assert_eq!(set.contains(block), other.contains(&block));
            if round.is_multiple_of(64) {
                let a = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
                let b = a + [next(10), next(300), 2 * Blocks::IN_PIECE + next(100)][next(3)];
                assert!(set.range(a..b).eq(other.range(a..b).copied()), "{a}..{b}");
                assert!(set.range(a..).eq(other.range(a..).copied()) && set.range(..).eq(other.iter().copied()));
                assert!(set.range(a..=b).eq(other.range(a..=b).copied()));
                assert_eq!(set.len(), other.len());
            }
        }
        assert_eq!(set.range(5..usize::MAX).next(), other.range(5..).next().copied());
    }

    /// What is known of a block by its bit is so at every view of its page:
    /// the write through one takes the bits of all.
    #[test]
    fn bits_go_at_every_view() {
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let ask = |at: usize| writes(at, at + SIZE, true).expect("a view");
        for at in [one, two, one, two] {
            ask(at);
        }
        assert!(published(one, one + SIZE) && published(two, two + SIZE));
        let (before, _) = ask(two);
        // SAFETY: the first view, opened by the handler.
        unsafe { ((one + BLOCK + 8) as *mut u8).write(1) };
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK), "the other block is as it was");
        assert!(!published(one + BLOCK, one + SIZE) && !published(two + BLOCK, two + SIZE));
        let told = |at: usize| ask(at).1.iter().find(|w| w.0 == (at + BLOCK) / PAGE).map_or(0, |w| w.1);
        assert!(told(two) > before && told(one) > before);
        drop_views(section, &[one, two], SIZE);
    }

    /// While the kernel writes through one view, the same page at another
    /// is told as written at every asking, and the first is not guarded.
    #[test]
    fn what_the_kernel_writes_through_is_not_guarded_for_another_view() {
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        let writing = kernel_writing(two, 100);
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]), "the kernel may be writing it");
            assert!(writable(two));
        }
        assert!(!written_since_taken(one, 8), "by whom is not known");
        drop(writing);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // SAFETY: opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A pass made while an asynchronous write was pending must be invalidated
    /// at completion, including copies at another view of the same pages.
    #[test]
    #[ignore = "run in a fresh process with VICTORY_MARKS=1"]
    fn marks_notice_kernel_completions_at_every_view() {
        assert!(crate::fresh::armed(), "set VICTORY_MARKS=1 for this test");
        let (section, one, two) = two_views(BLOCK);
        for completion in 0..4 {
            let writing = (completion == 0).then(|| kernel_writing(one, 8));
            let mark = crate::fresh::stamp();
            let pass = crate::fresh::stamp();
            let taken = [crate::fresh::Taken::default(), crate::fresh::Taken::default()];
            for (copy, at) in taken.iter().zip([one, two]) {
                copy.set(pass, at, at + BLOCK);
            }
            let fresh = |copy: usize, at: usize| {
                crate::fresh::look().fresh(&taken[copy], copy as u64 + 1, mark, at, at + BLOCK).is_some()
            };
            assert!(fresh(0, one) && fresh(1, two));
            match completion {
                0 => drop(writing),
                1 => title_memory_written(one, 8, false),
                2 => title_memory_written(one, 8, true),
                _ => super::writing(one, 8),
            }
            assert!(!fresh(0, one) && !fresh(1, two), "completion {completion} left a cached copy fresh");
        }
        let mark = crate::fresh::stamp();
        let pass = crate::fresh::stamp();
        let taken = crate::fresh::Taken::default();
        taken.set(pass, one, one + BLOCK);
        writing_as(writers::Writer::Landed, one, 8);
        crate::fresh::own(&[(one, one + 8)], 1);
        assert!(crate::fresh::look().fresh(&taken, 1, mark, one, one + BLOCK).is_some(), "a copy still holds its own landing");
        drop_views(section, &[one, two], BLOCK);
    }

    #[test]
    #[ignore = "run in a fresh process with VICTORY_MARKS=1"]
    fn marks_notice_remapped_memory_and_new_aliases() {
        assert!(crate::fresh::armed(), "set VICTORY_MARKS=1 for this test");
        let (section, one, two) = two_views(BLOCK);
        let mark = crate::fresh::stamp();
        let pass = crate::fresh::stamp();
        let taken = [crate::fresh::Taken::default(), crate::fresh::Taken::default()];
        let fresh = |copy: usize, at: usize| {
            crate::fresh::look().fresh(&taken[copy], copy as u64 + 1, mark, at, at + BLOCK).is_some()
        };
        taken[0].set(pass, one, one + BLOCK);
        assert!(fresh(0, one));
        title_memory_remapped(one, BLOCK);
        assert!(!fresh(0, one), "a retained copy still certifies the replaced mapping");

        // The mapping callback precedes registration of its physical alias.
        let pass = crate::fresh::stamp();
        for (copy, at) in taken.iter().zip([one, two]) {
            copy.set(pass, at, at + BLOCK);
        }
        assert!(fresh(0, one) && fresh(1, two));
        crate::inplace::title_memory_view(one, BLOCK, section, 0);
        assert!(!fresh(0, one) && !fresh(1, two), "the new alias leaves a retained copy fresh");
        drop_views(section, &[one, two], BLOCK);
    }

    /// What shaders wrote, put in past the guards and told at one view, is
    /// told at the others, whose copies have not got it; and so is what we
    /// wrote while a submission's one asking stands.
    #[test]
    fn what_is_put_in_beside_the_guards_is_told_at_every_view() {
        let (section, one, two) = two_views(BLOCK);
        writes(two, two + BLOCK, true).expect("a view");
        let (before, _) = writes(two, two + BLOCK, true).expect("a view");
        assert!(published(two, two + BLOCK));
        landed_beside(&[one / 4096 + 3], &[(one + 3 * 4096, 16)]);
        let (_, told) = writes(two, two + BLOCK, true).expect("a view");
        assert!(told.iter().any(|w| w.0 == two / PAGE && w.1 > before), "{told:?} after {before}");
        assert!(landed_lately(two + 3 * 4096, 16, 1) && !landed_lately(two + 4 * 4096, 16, 1));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A view is cut in two by the runtime: until that is done, its pages
    /// count as written wherever else they are shown.
    #[test]
    fn a_view_being_split_leaves_its_pages_unguarded_elsewhere() {
        const SIZE: usize = 3 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages: Vec<usize> = (0..3).map(|k| one / PAGE + k).collect();
        assert_eq!(guard(one, one + SIZE), Some(pages.clone()));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        let changing = title_memory_remapping();
        title_memory_splitting(two, SIZE);
        title_memory_unmapping(two, SIZE);
        for _ in 0..2 {
            assert_eq!(guard(one, one + SIZE), Some(pages.clone()), "written through the part that stays");
        }
        // The first and last page stay mapped.
        for k in [0, 2] {
            title_memory_remapped(two + k * BLOCK, BLOCK);
            crate::inplace::title_memory_view(two + k * BLOCK, BLOCK, section, (k * BLOCK) as u64);
        }
        drop(changing);
        assert_eq!(guard(one, one + SIZE), Some(pages));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert!(!writable(two) && writable(two + BLOCK) && !writable(two + 2 * BLOCK));
        drop_views(section, &[one, two], SIZE);
    }

    /// A page shown in more than `MANY_VIEWS` views is guarded at each by
    /// itself: the others stay writable, and nothing looks through them all.
    #[test]
    fn a_page_of_many_views_is_guarded_one_view_at_a_time() {
        let (section, one, two) = two_views(BLOCK);
        let filler = one + (1 << 45);
        for n in 0..MANY_VIEWS {
            crate::inplace::title_memory_view(filler + n * BLOCK, BLOCK, section, 0);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        assert!(writable(two), "another view of it is left alone");
        // SAFETY: the guarded view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        title_memory_remapped(filler, MANY_VIEWS * BLOCK);
        drop_views(section, &[one, two], BLOCK);
    }

    /// A write or mapping that runs past the end of the address space (a
    /// title's `fread` with a huge count) covers up to the end; the sum used
    /// to overflow. Up there no test has guarded blocks.
    #[test]
    fn ranges_past_the_address_space_end_do_not_overflow() {
        let top = usize::MAX - 16;
        writing(top, PAGE);
        title_memory_remapped(top, usize::MAX);
    }
}

#[cfg(test)]
mod mapping_tests {
    use super::{title_memory_reading, title_memory_remapping};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A change of mapping waits for a read in place that is under way, and
    /// a read in place waits for a change of mapping.
    #[test]
    fn reads_in_place_and_remappings_wait_for_each_other() {
        // A reader holds; the change does not begin until it lets go.
        let changed = Arc::new(AtomicBool::new(false));
        let reading = title_memory_reading();
        let (began, wait) = mpsc::channel();
        let change = {
            let changed = changed.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _changing = title_memory_remapping();
                changed.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!changed.load(Ordering::SeqCst), "the mapping changed under a read in place");
        drop(reading);
        change.join().unwrap();
        assert!(changed.load(Ordering::SeqCst));
        // A change holds; the read does not begin until it is done.
        let read = Arc::new(AtomicBool::new(false));
        let changing = title_memory_remapping();
        let (began, wait) = mpsc::channel();
        let reader = {
            let read = read.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _reading = title_memory_reading();
                read.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!read.load(Ordering::SeqCst), "a read in place began during a change of mapping");
        drop(changing);
        reader.join().unwrap();
        assert!(read.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod many_askers_tests {
    use super::{PAGE, writes};
    use windows_sys::Win32::System::Memory::*;

    /// Threads that write pages and ask about overlapping ranges at the same
    /// time: whoever wrote a page before asking is told of that write (by
    /// its own asking or by one that took the kernel's answer before it).
    #[test]
    fn no_write_is_lost_between_askers() {
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 48;
        const THREADS: usize = 8;
        // SAFETY: a reservation of our own, freed at the end.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert!(at != 0 && at.is_multiple_of(PAGE));
        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    let mut last = [0u64; PAGES];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..4000 {
                        let page = next(PAGES);
                        let from = page - next(page.min(12) + 1);
                        let to = page + 1 + next((PAGES - page).min(12));
                        // SAFETY: committed memory of ours; what the racing
                        // writers leave in it does not matter.
                        unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// The same of view memory, which is guarded: what its bits answer
    /// misses no write either, however often blocks are opened and guarded
    /// again between.
    #[test]
    fn no_write_to_views_is_lost_between_askers() {
        writes_to_views_are_not_lost::<1>(0, 0);
    }

    /// The same with renderer port #6 ([`super::port_guard`]): faults and
    /// refreshes beside one another under the shared lock, each block's state
    /// changed by the holder of its claim.
    #[test]
    fn no_write_to_views_is_lost_between_askers_with_port_6() {
        writes_to_views_are_not_lost::<1>(0, 1);
    }

    /// Pages at three addresses, a view coming and going, with port #6; and
    /// with half the threads under the shared lock and half under the lock
    /// alone (the switch changes in an A/B run).
    #[test]
    fn no_write_through_another_view_is_lost_with_port_6() {
        writes_to_views_are_not_lost::<3>(0, 1);
        writes_to_views_are_not_lost::<3>(0, 2);
    }

    /// Resting blocks with port #6, hot ones resting longer.
    #[test]
    fn no_write_to_resting_views_is_lost_with_port_6() {
        writes_to_views_are_not_lost::<3>(50, 1);
        writes_to_views_are_not_lost::<1>(50, 2);
    }

    /// The same with blocks that rest after a write ([`super::rest`]).
    #[test]
    fn no_write_to_resting_views_is_lost_between_askers() {
        writes_to_views_are_not_lost::<1>(50, 0);
        writes_to_views_are_not_lost::<3>(50, 0);
    }

    /// The same of pages shown at three addresses, each of which has copies
    /// of its own: a write through any of them, or put past the guards, is
    /// told at all. A fourth view comes and goes meanwhile, and is written
    /// too. (The first assertion fails within a few rounds if a guard holds
    /// for one address only, `VICTORY_VIEW_GUARD=0`.)
    #[test]
    fn no_write_through_another_view_is_lost_between_askers() {
        writes_to_views_are_not_lost::<3>(0, 0);
    }

    /// `port`: 0, renderer port #6 off; 1, on in all threads; 2, on in every
    /// other thread.
    fn writes_to_views_are_not_lost<const VIEWS: usize>(rest: u64, port: u8) {
        let rest = std::time::Duration::from_micros(rest);
        const PAGES: usize = 12;
        const THREADS: usize = 8;
        // SAFETY: views of a section of our own.
        let (section, all): (usize, [usize; VIEWS]) = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            crate::title_memory_section(section as usize, (PAGES * PAGE) as u64, true);
            let all = std::array::from_fn(|_| {
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
                assert!(at != 0 && at.is_multiple_of(PAGE));
                super::title_memory_remapped(at, PAGES * PAGE);
                crate::title_memory_view(at, PAGES * PAGE, section as usize, 0);
                at
            });
            (section as usize, all)
        };
        let by_bits = std::sync::atomic::AtomicUsize::new(0);
        let port6_before = [
            super::PORT6.faults.load(std::sync::atomic::Ordering::Relaxed),
            super::PORT6.guards.load(std::sync::atomic::Ordering::Relaxed),
        ];
        let past = std::sync::atomic::AtomicUsize::new(0);
        let title_beside = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            if VIEWS > 1 {
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::PORT_GUARD_IN_TEST.set(port == 1);
                    let mut last = [0u64; VIEWS];
                    for round in 0..300usize {
                        let (page, asked) = (round * 5 % PAGES, round % VIEWS);
                        // SAFETY (all): a view of one page of the section,
                        // this thread's alone.
                        let one = super::tests::view_kept(section as _, (page * PAGE) as u64, PAGE);
                        super::title_memory_remapped(one, PAGE);
                        crate::title_memory_view(one, PAGE, section, (page * PAGE) as u64);
                        unsafe { ((one + THREADS * 8) as *mut u64).write_volatile(round as u64) };
                        let (now, written) =
                            writes(all[asked] + page * PAGE, all[asked] + (page + 1) * PAGE, true).expect("a view");
                        let number = written.first().map_or(0, |w| w.1);
                        assert!(number > last[asked], "page {page}, through a new view: {number} is not after {}", last[asked]);
                        last[asked] = now.max(last[asked]);
                        {
                            let _changing = super::title_memory_remapping();
                            super::title_memory_unmapping(one, PAGE);
                            super::tests::unmap_keeping(one);
                        }
                        super::tests::release_address(one, PAGE);
                        last = [last[asked]; VIEWS];
                    }
                });
            }
            for t in 0..THREADS {
                let (by_bits, past, title_beside) = (&by_bits, &past, &title_beside);
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::PORT_GUARD_IN_TEST.set(port == 1 || port == 2 && t % 2 == 1);
                    super::HOT_IN_TEST.set(if rest.is_zero() { 0 } else { 20 });
                    let mut last = [[0u64; PAGES]; VIEWS];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..500 {
                        let page = next(PAGES);
                        let from = page - next(page.min(3) + 1);
                        let to = page + 1 + next((PAGES - page).min(3));
                        // Written through one view, asked about at another.
                        let (through, asked) = (all[next(VIEWS)], next(VIEWS));
                        #[allow(unused_assignments)]
                        let mut how = 0;
                        let (at, last) = (all[asked], &mut last[asked]);
                        if next(4) != 0 {
                            // As in the test above, or after a word of ours,
                            // or past the guard.
                            let word = through + page * PAGE + t * 8;
                            // SAFETY (both): as above.
                            // (Waited for: other tests hold changes of mapping.)
                            // (Some as a copy of the title's, or a store of it, does.)
                            if next(3) == 0
                                && super::put_beside(word / PAGE, 1, |delta| unsafe {
                                    (word.wrapping_add(delta) as *mut u64).write_volatile(3);
                                }) == super::Beside::Done
                            {
                                title_beside.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                                let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                                assert!(number > last[page], "page {page}, beside: {number} is not after {}", last[page]);
                                for l in &mut last[from..to] {
                                    *l = now;
                                }
                                continue;
                            }
                            let reading = (next(3) == 0).then(super::title_memory_reading);
                            how = usize::from(reading.is_some());
                            let beside = reading.as_ref().and_then(|_| crate::inplace::beside(word, 8));
                            if let Some(to) = beside {
                                unsafe { (to as *mut u64).write_volatile(2) };
                                super::landed_beside(&[word / 4096], &[(word, 8)]);
                                past.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                assert_eq!(unsafe { (word as *const u64).read_volatile() }, 2, "put elsewhere");
                            } else {
                                how += 2;
                                if next(4) == 0 {
                                    super::writing(word, 8);
                                    how += 4;
                                }
                                unsafe { (word as *mut u64).write_volatile(1) };
                            }
                        } else {
                            // Nothing written: what is asked counts as before.
                            by_bits.fetch_add(
                                usize::from(super::published(at + from * PAGE, at + to * PAGE)),
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            let (now, _) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                            for l in &mut last[from..to] {
                                *l = now;
                            }
                            continue;
                        }
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(
                            number > last[page],
                            "{VIEWS} views, page {page}, through {:x} ({how}), asked at {:x}: {number} is not after {}",
                            through / PAGE + page,
                            at / PAGE + page,
                            last[page]
                        );
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        if port != 0 {
            let after = [
                super::PORT6.faults.load(std::sync::atomic::Ordering::Relaxed),
                super::PORT6.guards.load(std::sync::atomic::Ordering::Relaxed),
            ];
            assert!(after[0] > port6_before[0] && after[1] > port6_before[1], "port 6: no fault or guard under the shared lock");
        }
        assert!(past.into_inner() > 0, "nothing was put past the guards");
        assert!(title_beside.into_inner() > 0, "nothing of the title's was put in beside the guards");
        // (The view stays: at its address other tests' memory would be told
        // of these writes.)
    }

    /// A range of a placeholder with views in it is known whole, its holes
    /// among it, until something is mapped into one, unmapped from it or
    /// allocated there. A hole that is no placeholder's is asked about.
    #[test]
    fn holes_are_known_until_the_runtime_tells() {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 8;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section)
        };
        let map = |block: usize| unsafe {
            let to = at + block * PAGE;
            VirtualFree(to as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            let view = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                to as *const _,
                (block * PAGE) as u64,
                PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, to);
            super::title_memory_remapped(to, PAGE);
        };
        map(1);
        map(5);
        assert!(super::placeholder(at / PAGE) && super::placeholder(at / PAGE + 7) && !super::placeholder(at / PAGE + 5));
        let end = at + BLOCKS * PAGE;
        let ask = |since: u64| -> (u64, Vec<usize>) {
            let (now, written) = writes(at, end, true).expect("a view");
            (now, written.into_iter().filter(|w| w.1 > since).map(|w| w.0 - at / PAGE).collect())
        };
        let (first, all) = ask(0);
        assert_eq!(all, (0..BLOCKS).collect::<Vec<_>>());
        assert!(super::published(at, end), "with its holes");
        // Written; mapped into; unmapped.
        unsafe { ((at + 5 * PAGE) as *mut u8).write_volatile(1) };
        assert!(!super::published(at, end));
        let (second, all) = ask(first);
        assert_eq!(all, [5]);
        map(2);
        assert!(!super::published(at, end));
        let (third, all) = ask(second);
        assert_eq!(all, [2]);
        unsafe { ((at + 2 * PAGE) as *mut u8).write_volatile(1) };
        let (fourth, all) = ask(third);
        assert_eq!(all, [2]);
        super::title_memory_unmapping(at + 5 * PAGE, PAGE);
        unsafe {
            let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: (at + 5 * PAGE) as *mut _ };
            UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER);
        }
        let (fifth, all) = ask(fourth);
        assert_eq!(all, [5]);
        assert!(super::published(at, end));
        // Told of memory there, though there is none: asked about again.
        super::title_memory_allocated(at, PAGE);
        assert!(!super::published(at, end));
        let (_, all) = ask(fifth);
        assert_eq!(all, []);
        // A reservation of the ordinary kind is no placeholder.
        let plain = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(!super::placeholder(plain / PAGE));
        super::look_at_holes();
        assert!(!super::published(at, end), "block 0 stays asked about");
        assert!(super::published(at + PAGE, end), "the others are as they were");
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// Pages mapped into a placeholder, written and unmapped again, each by a
    /// thread of its own as the runtime does it, while others ask about all
    /// of it: what was written, and that a page came or went, is told to
    /// whoever asks after it, and blocks are known by their bits meanwhile.
    #[test]
    fn no_mapping_is_lost_between_askers() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 12;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            for block in 0..BLOCKS - 1 {
                VirtualFree((at + block * PAGE) as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            }
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section as usize)
        };
        let end = at + BLOCKS * PAGE;
        let (stop, by_bits) = (AtomicBool::new(false), AtomicUsize::new(0));
        let number = |written: &[(usize, u64)], block: usize| written.iter().find(|w| w.0 == at / PAGE + block).map_or(0, |w| w.1);
        std::thread::scope(|s| {
            let mappers: Vec<_> = (0..4usize)
                .map(|t| {
                    let number = &number;
                    s.spawn(move || {
                        for round in 0..120 {
                            let block = t * 3 + round % 3;
                            let to = at + block * PAGE;
                            let (before, _) = writes(at, end, true).expect("a view");
                            unsafe {
                                let view = MapViewOfFile3(
                                    section as _,
                                    GetCurrentProcess(),
                                    to as *const _,
                                    (block * PAGE) as u64,
                                    PAGE,
                                    MEM_REPLACE_PLACEHOLDER,
                                    PAGE_READWRITE,
                                    std::ptr::null_mut(),
                                    0,
                                );
                                assert_eq!(view.Value as usize, to);
                                super::title_memory_remapped(to, PAGE);
                                (to as *mut u8).write_volatile(round as u8);
                            }
                            let (mapped, written) = writes(at, end, true).expect("a view");
                            assert!(number(&written, block) > before, "mapped and written: not told");
                            unsafe { ((to + 9) as *mut u8).write_volatile(round as u8) };
                            let (again, written) = writes(to, to + PAGE, true).expect("a view");
                            assert!(number(&written, block) > mapped, "written again: not told");
                            super::title_memory_unmapping(to, PAGE);
                            unsafe {
                                let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: to as *mut _ };
                                assert_ne!(UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER), 0);
                            }
                            let _ = again;
                        }
                    })
                })
                .collect();
            for t in 0..3usize {
                let (stop, by_bits) = (&stop, &by_bits);
                s.spawn(move || {
                    let mut k = t;
                    while !stop.load(Ordering::Relaxed) {
                        k = (k * 5 + 3) % 64;
                        let (from, to) = (at + k % 6 * PAGE, end - k / 8 % 5 * PAGE);
                        by_bits.fetch_add(usize::from(super::published(from, to)), Ordering::Relaxed);
                        assert!(writes(from, to, true).is_some());
                    }
                });
            }
            let failed = mappers.into_iter().map(|m| m.join()).filter(Result::is_err).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failed, 0);
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        // All unmapped: known whole, and nothing but holes.
        writes(at, end, true).expect("a view");
        assert!(super::published(at, end));
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// A block's bit goes with everything that makes it the title's to write,
    /// or forgets it.
    #[test]
    fn bits_go_with_the_guard() {
        // SAFETY: a view of a section of our own, which stays.
        let at = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * PAGE) as u32, std::ptr::null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE).Value as usize
        };
        let end = at + 2 * PAGE;
        let takes: [&dyn Fn(); 4] = [
            &|| super::title_memory_remapped(at, PAGE),
            // SAFETY: the view.
            &|| unsafe { ((at + 8) as *mut u8).write_volatile(1) },
            &|| super::writing(at, 1),
            // (Told again, as of a view mapped there next: it is read-only.)
            &|| {
                super::title_memory_unmapping(at, PAGE);
                assert!(!super::published(at, end), "forgotten");
                super::title_memory_remapped(at, PAGE);
                let mut old = 0;
                // SAFETY: the view.
                unsafe { VirtualProtect(at as *const _, PAGE, PAGE_READWRITE, &mut old) };
            },
        ];
        for (i, take) in takes.iter().enumerate() {
            writes(at, end, true).expect("a view");
            assert!(super::published(at, end), "{i}");
            take();
            assert!(!super::published(at, end), "{i}");
            assert!(super::published(at + PAGE, end), "{i}: the other block");
        }
        super::title_memory_unmapping(at, 2 * PAGE);
    }

    /// A range's bits are all of its blocks', whatever lies beside them.
    #[test]
    fn bits_of_ranges() {
        static BITS: super::Bits = super::Bits::new();
        let blocks = [0usize, 1, 63, 64, 65, 127, 128, 200, 65535, 65536, 65537, 1 << 20, (1 << 31) - 1];
        for &b in &blocks {
            assert!(!BITS.all(b, b + 1));
            BITS.set(b);
            assert!(BITS.all(b, b + 1));
        }
        assert!(BITS.all(0, 2) && BITS.all(63, 66) && BITS.all(127, 129) && BITS.all(65535, 65538));
        assert!(!BITS.all(0, 3) && !BITS.all(62, 64) && !BITS.all(65534, 65536) && !BITS.all(5, 5));
        for b in 300..700 {
            BITS.set(b);
        }
        assert!(BITS.all(300, 700) && !BITS.all(299, 700) && !BITS.all(300, 701));
        BITS.clear(511);
        assert!(!BITS.all(300, 700) && BITS.all(300, 511) && BITS.all(512, 700));
        assert!(!BITS.all(1 << 40, (1 << 40) + 1), "outside the address space");
    }
}

/// Renderer port #7 ([`port_journal`]): the journal's notes in parts.
#[cfg(test)]
mod port7_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use windows_sys::Win32::System::Memory::*;

    fn rng(seed: &mut u64, n: usize) -> usize {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*seed >> 33) as usize % n.max(1)
    }

    /// The parts of a range, its pieces, and what is read of it a part at a
    /// time or holding its parts, over ranges across the parts' bounds.
    #[test]
    fn parts_pieces_and_ranges_agree() {
        const P: usize = 1 << SHARD_SHIFT;
        assert_eq!(shards_of(0, 0), 0);
        assert_eq!(shards_of(0, 1), 1);
        assert_eq!(shards_of(P - 1, P + 1), 0b11);
        assert_eq!(shards_of(63 * P, 65 * P), 1 << 63 | 1);
        assert_eq!(shards_of(5, 5 + SHARDS * P), u64::MAX);
        assert_eq!(pieces(P - 2, 2 * P + 3), Some(vec![(P - 2, P), (P, 2 * P), (2 * P, 2 * P + 3)]));
        assert_eq!(pieces(0, 1 << 40), None);
        let notes = Notes::new();
        let mut want: BTreeMap<usize, u64> = BTreeMap::new();
        let mut seed = 7;
        for n in 1..4000u64 {
            let page = rng(&mut seed, 70 * P);
            let mut held = notes.hold(shards_of_pages([page]), true);
            held.note(page, WHOLE, n);
            want.insert(page, n);
        }
        for _ in 0..500 {
            let first = rng(&mut seed, 70 * P);
            let last = first + rng(&mut seed, 3 * P);
            let expected: Vec<(usize, u64)> = want.range(first..last).map(|(&p, &w)| (p, w)).collect();
            assert_eq!(notes.range(first, last), expected, "{first}..{last} a part at a time");
            assert_eq!(notes.hold(shards_of(first, last), false).range(first, last), expected, "{first}..{last} held");
            // With a floor (`VICTORY_ASK_PRUNE`): the notes above it, no more, no fewer.
            let floor = rng(&mut seed, 4200) as u64;
            let above: Vec<(usize, u64)> = expected.iter().copied().filter(|n| n.1 > floor).collect();
            assert_eq!(notes.range_above(first, last, floor), above, "{first}..{last} above {floor}");
            assert_eq!(notes.hold(shards_of(first, last), false).range_above(first, last, floor), above, "{first}..{last} held above {floor}");
        }
        // The whole space: each part once.
        assert_eq!(notes.range(0, usize::MAX / 2), want.iter().map(|(&p, &w)| (p, w)).collect::<Vec<_>>());
        assert_eq!(notes.hold(u64::MAX, false).range(0, usize::MAX / 2).len(), want.len());
    }

    /// Noted out of order (shared noters' numbers may come in any order): a
    /// page's note, and its parts', only go up.
    #[test]
    fn notes_only_go_up() {
        let mut s = Shard::new();
        assert_eq!(s.note(3, WHOLE, 9), 0);
        assert_eq!(s.note(3, 0b11, 5), 9);
        assert_eq!(s.written[&3], 9);
        assert_eq!(s.parts_since(3, 8), WHOLE, "all of it at 9");
        assert_eq!(s.note(3, 0b100, 12), 9);
        assert_eq!(s.parts_since(3, 9), 0b100);
        // An older whole note leaves the newer part as it is.
        assert_eq!(s.note(3, WHOLE, 10), 12);
        assert_eq!(s.parts_since(3, 10), 0b100);
        assert_eq!(s.parts_since(3, 9), WHOLE);
        assert_eq!(s.written[&3], 12);
    }

    /// Many threads note pages (holding their parts for writing, a number
    /// taken under them) and read ranges with a fresh number (holding their
    /// parts for reading), the parts taken in any mix: every reader sees
    /// every note of a lower number of its range's pages (what keeps a write
    /// from being lost), and nobody waits for ever. (A watchdog fails the
    /// test after 60 s.)
    #[test]
    fn a_fresh_number_sees_every_lower_note_and_nobody_deadlocks() {
        const P: usize = 1 << SHARD_SHIFT;
        const THREADS: usize = 8;
        const ROUNDS: usize = 3000;
        static NOTES: Notes = Notes::new();
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // Per thread: what it noted (page, number) and what it read
            // (first, last, number, the notes read).
            type Read = (usize, usize, u64, Vec<(usize, u64)>);
            let logs: Vec<(Vec<(usize, u64)>, Vec<Read>)> = std::thread::scope(|s| {
                let all: Vec<_> = (0..THREADS)
                    .map(|t| {
                        s.spawn(move || {
                            let mut seed = t as u64 * 104_729 + 3;
                            let (mut noted, mut read) = (Vec::new(), Vec::new());
                            for _ in 0..ROUNDS {
                                let first = rng(&mut seed, 200 * P);
                                if rng(&mut seed, 2) == 0 {
                                    // A few pages, some far apart.
                                    let mut pages: Vec<usize> =
                                        (0..1 + rng(&mut seed, 6)).map(|_| first + rng(&mut seed, 3 * P)).collect();
                                    if rng(&mut seed, 4) == 0 {
                                        pages.push(rng(&mut seed, 200 * P));
                                    }
                                    let mut held = NOTES.hold(shards_of_pages(pages.iter().copied()), true);
                                    let now = NUMBER.fetch_add(1, Relaxed) + 1;
                                    for &p in &pages {
                                        held.note(p, WHOLE, now);
                                        noted.push((p, now));
                                    }
                                } else {
                                    let last = first + 1 + rng(&mut seed, 3 * P);
                                    let held = NOTES.hold(shards_of(first, last), false);
                                    let now = NUMBER.fetch_add(1, Relaxed) + 1;
                                    read.push((first, last, now, held.range(first, last)));
                                }
                            }
                            (noted, read)
                        })
                    })
                    .collect();
                all.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let mut by_page: std::collections::HashMap<usize, Vec<u64>> = Default::default();
            for (noted, _) in &logs {
                for &(p, n) in noted {
                    by_page.entry(p).or_default().push(n);
                }
            }
            by_page.values_mut().for_each(|v| v.sort_unstable());
            let mut checked = 0;
            for (_, read) in &logs {
                for (first, last, now, seen) in read {
                    let seen: std::collections::HashMap<usize, u64> = seen.iter().copied().collect();
                    for (&p, ns) in by_page.iter().filter(|(p, _)| (*first..*last).contains(*p)) {
                        // The highest note below the reader's number.
                        let below = ns.partition_point(|n| n < now);
                        if below > 0 {
                            let wanted = ns[below - 1];
                            let got = seen.get(&p).copied().unwrap_or(0);
                            assert!(got >= wanted, "page {p}: read {got} with number {now}, note {wanted} missed");
                            checked += 1;
                        }
                    }
                }
            }
            assert!(checked > 1000, "only {checked} checks");
            done.send(()).unwrap();
        });
        wait.recv_timeout(std::time::Duration::from_secs(60)).expect("the parts' holders deadlocked (or a check failed)");
    }

    /// The journal's functions themselves, with the switch on in all threads
    /// and in every other one (as in an A/B run): writers and askers of one
    /// region; a submission's one asking standing over another region, its
    /// thread writing there (told with `wrote` or found by its asking), and
    /// other threads asking about that region meanwhile. Whoever wrote a page
    /// before asking is told of that write.
    #[test]
    fn no_write_is_lost_with_port_7() {
        let _guard = super::tests::ASK_ONCE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        askers_and_a_submission(1);
        askers_and_a_submission(2);
    }

    /// `port`: 1, renderer port #7 on in all threads; 2, in every other.
    fn askers_and_a_submission(port: u8) {
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 48;
        const HALF: usize = PAGES / 2;
        const THREADS: usize = 6;
        // SAFETY: a reservation of our own, freed at the end.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert!(at != 0 && at.is_multiple_of(PAGE));
        let shared_before = PORT7.shared_notes.load(Relaxed);
        let skipped_before = PORT7.skipped.load(Relaxed);
        std::thread::scope(|s| {
            // Writers and askers of the first half.
            for t in 0..THREADS {
                s.spawn(move || {
                    PORT_JOURNAL_IN_TEST.set(port == 1 || t % 2 == 0);
                    let mut last = [0u64; HALF];
                    let mut seed = t as u64 * 7919 + 1;
                    for _ in 0..2500 {
                        let page = rng(&mut seed, HALF);
                        let from = page - rng(&mut seed, page.min(8) + 1);
                        let to = page + 1 + rng(&mut seed, (HALF - page).min(8));
                        // SAFETY: committed memory of ours.
                        unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                        // Now and then a no-op of the standing asking's.
                        if rng(&mut seed, 16) == 0 {
                            wrote(at + page * PAGE, 8);
                            ask_ahead_done();
                        }
                    }
                });
            }
            // Askers of the second half that write nothing there: they take
            // the kernel's answers from the submission's thread.
            for t in 0..2 {
                s.spawn(move || {
                    PORT_JOURNAL_IN_TEST.set(port == 1 || t == 0);
                    let mut seed = t as u64 * 31 + 5;
                    for _ in 0..3000 {
                        let page = HALF + rng(&mut seed, HALF);
                        let to = (page + 1 + rng(&mut seed, 4)).min(PAGES);
                        let _ = writes(at + page * PAGE, at + to * PAGE, false);
                    }
                });
            }
            // The submission: writes pages of the second half, asks once over
            // all of it, writes more and tells `wrote`, reads everything from
            // the standing asking, ends it.
            s.spawn(move || {
                let mut last = [0u64; HALF];
                let mut seed = 99;
                for round in 0..400 {
                    PORT_JOURNAL_IN_TEST.set(port == 1 || round % 2 == 0);
                    let before: Vec<usize> = (0..3).map(|_| rng(&mut seed, HALF)).collect();
                    for &p in &before {
                        // SAFETY: committed memory of ours.
                        unsafe { ((at + (HALF + p) * PAGE) as *mut u64).write_volatile(round) };
                    }
                    let ranges: Vec<(usize, usize)> =
                        (0..4).map(|k| (at + (HALF + k * 6) * PAGE, at + (HALF + k * 6 + 6) * PAGE)).collect();
                    ask_once(&ranges);
                    let told = rng(&mut seed, HALF);
                    // SAFETY: committed memory of ours.
                    unsafe { ((at + (HALF + told) * PAGE + 64) as *mut u64).write_volatile(round) };
                    wrote(at + (HALF + told) * PAGE + 64, 8);
                    let mut read: Vec<usize> = before.iter().copied().chain([told]).collect();
                    read.sort_unstable();
                    read.dedup();
                    for p in read {
                        let (now, written) =
                            writes(at + (HALF + p) * PAGE, at + (HALF + p + 1) * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + HALF + p).map_or(0, |w| w.1);
                        assert!(number > last[p], "round {round}, page {p}: {number} is not after {}", last[p]);
                        last[p] = now;
                    }
                    ask_ahead_done();
                    ask_once_end();
                }
            });
        });
        assert!(PORT7.shared_notes.load(Relaxed) > shared_before, "the shared notings ran");
        assert!(PORT7.skipped.load(Relaxed) > skipped_before, "needless takings alone were left out");
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}


/// The write-behind pump's events and verdicts ([`crate::dirty`]) against real
/// faults: a store that comes between the guard's protection and the copy, a
/// block that rests, a mapping that changes, the other sources of an event.
#[cfg(test)]
mod dirty_tests {
    use super::tests::{drop_views, two_views};
    use super::*;
    use crate::dirty::{Ahead, State, Visit, visit};
    use std::sync::Mutex;

    const SIZE: usize = 2 * BLOCK;
    const QUIET: u64 = 3;

    /// A copy of two blocks of a section's pages, taken as `Shadow::update` takes
    /// one: the asking (which guards), then the pages it names, read at `one`.
    struct Copy {
        one: usize,
        two: usize,
        /// Per block: the asking after which it was taken (0: never).
        taken: Mutex<[u64; 2]>,
        bytes: Mutex<Vec<u8>>,
        /// Run after the asking, before the bytes are read: the title's write that
        /// comes between the protection and the copy.
        between: Mutex<Option<Box<dyn FnMut() + Send>>>,
        copies: std::sync::atomic::AtomicUsize,
    }

    impl Copy {
        fn new(one: usize, two: usize) -> Copy {
            Copy {
                one,
                two,
                taken: Mutex::new([0; 2]),
                bytes: Mutex::new(vec![0; SIZE]),
                between: Mutex::new(None),
                copies: Default::default(),
            }
        }

        fn same(&self) -> bool {
            let held = self.bytes.lock().unwrap();
            // SAFETY: the test's views, committed and readable.
            let there = unsafe { std::slice::from_raw_parts(self.one as *const u8, SIZE) };
            *held == there
        }
    }

    impl Ahead for Copy {
        fn view(&self) -> Option<(usize, usize)> {
            Some((self.one, self.one + SIZE))
        }

        fn copy(&self, from: usize, to: usize) -> Option<usize> {
            self.copies.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // (Both views are asked, as the guards need to know the page at
            // each; the copy reads one.)
            let _ = writes(self.two, self.two + (to - from), true)?;
            let (now, written) = writes(from, to, true)?;
            if let Some(between) = self.between.lock().unwrap().as_mut() {
                between();
            }
            let mut taken = self.taken.lock().unwrap();
            let mut held = self.bytes.lock().unwrap();
            let mut copied = 0;
            for (page, note) in written {
                let at = page - self.one / PAGE;
                if at < 2 && (taken[at] == 0 || note > taken[at]) {
                    // SAFETY: the test's view, committed and readable.
                    let there = unsafe { std::slice::from_raw_parts((self.one + at * BLOCK) as *const u8, BLOCK) };
                    held[at * BLOCK..(at + 1) * BLOCK].copy_from_slice(there);
                    taken[at] = now;
                    copied += BLOCK;
                }
            }
            Some(copied)
        }

        fn certified(&self, from: usize, to: usize) -> bool {
            known_clean(from, to)
        }
    }

    fn later() -> u64 {
        crate::dirty::now_ms() + 50
    }

    /// Takes the copy once and has the pump certify it.
    fn certify(copy: &Copy, st: &mut State) {
        crate::dirty::event_span(copy.one, 8);
        for _ in 0..8 {
            match visit(copy, st, later(), QUIET, false) {
                Visit::Copied(_, true) | Visit::Clean => return,
                other => assert!(matches!(other, Visit::Copied(_, false) | Visit::Waiting), "{other:?}"),
            }
            std::thread::sleep(std::time::Duration::from_millis(QUIET * 3));
        }
        panic!("not certified: the guards do not know the span clean");
    }

    /// A store that faults after the epoch was read and the span asked: the
    /// pump's certificate does not hold it clean; what is there is copied by
    /// the next visit.
    #[test]
    fn a_store_between_protect_and_copy_is_copied_by_the_next_visit() {
        let _lock = super::ask_once_test_lock();
        let (section, one, two) = two_views(SIZE);
        let copy = Copy::new(one, two);
        let mut st = State::default();
        // SAFETY (all stores): the second view, opened by the handler if guarded.
        unsafe { (two as *mut u8).write(1) };
        certify(&copy, &mut st);
        assert!(copy.same());
        let taken = copy.copies.load(std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(visit(&copy, &mut st, later(), QUIET, false), Visit::Clean));
        assert_eq!(copy.copies.load(std::sync::atomic::Ordering::Relaxed), taken, "certified: nothing copied");
        // The title writes (a fault: an event); and again while the pump is
        // between its asking and its copy.
        unsafe { ((two + BLOCK + 40) as *mut u8).write(5) };
        *copy.between.lock().unwrap() = Some(Box::new(move || unsafe { ((two + 24) as *mut u8).write(7) }));
        let seen = crate::dirty::newest_epoch(one, one + SIZE);
        let first = visit(&copy, &mut st, later(), QUIET, false);
        assert!(matches!(first, Visit::Copied(..)), "{first:?}");
        assert!(crate::dirty::newest_epoch(one, one + SIZE) > seen, "the stores were events");
        if let Visit::Copied(_, certified) = first {
            assert!(!certified, "the block the store opened is not known clean");
        }
        *copy.between.lock().unwrap() = None;
        // (The store during the copy is an event the copy's own end reads in: no
        // newer event, so the pump looks again after its long wait, passed here
        // by the clock it is given.)
        for round in 0..8 {
            std::thread::sleep(std::time::Duration::from_millis(QUIET * 3));
            if matches!(visit(&copy, &mut st, later() + 1000 * (round + 1), QUIET, false), Visit::Clean) {
                break;
            }
        }
        assert!(copy.same(), "the copy holds every store");
        drop_views(section, &[one, two], SIZE);
    }

    /// A block that rests after a fault is left open by the asking: the pump
    /// copies what was written, never certifies it, and does after the rest.
    #[test]
    fn a_resting_block_is_not_certified_until_it_rests_no_more() {
        let _lock = super::ask_once_test_lock();
        let (section, one, two) = two_views(SIZE);
        let copy = Copy::new(one, two);
        let mut st = State::default();
        unsafe { (two as *mut u8).write(1) };
        certify(&copy, &mut st);
        REST_IN_TEST.set(std::time::Duration::from_secs(3600));
        // SAFETY (stores): the view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(2) };
        let outcome = visit(&copy, &mut st, later(), QUIET, false);
        assert!(matches!(outcome, Visit::Copied(_, false)), "{outcome:?}");
        // Written again with no fault (it rests, it is open): never skipped.
        unsafe { ((two + 16) as *mut u8).write(3) };
        let outcome = visit(&copy, &mut st, later() + 1000, QUIET, false);
        assert!(matches!(outcome, Visit::Copied(_, false)), "{outcome:?}");
        assert!(copy.same(), "what was written while it rested is in the copy");
        REST_IN_TEST.set(std::time::Duration::ZERO);
        for round in 0..6 {
            if matches!(visit(&copy, &mut st, later() + 5000 * (round + 1), QUIET, false), Visit::Clean) {
                break;
            }
        }
        assert!(copy.same());
        assert!(matches!(visit(&copy, &mut st, later() + 60_000, QUIET, false), Visit::Clean), "closed again, certified");
        drop_views(section, &[one, two], SIZE);
    }

    /// Every source of an event leaves the span above its certificate.
    #[test]
    fn every_source_of_an_event_uncertifies_the_span() {
        let _lock = super::ask_once_test_lock();
        let (section, one, two) = two_views(SIZE);
        crate::title_memory_section(section, SIZE as u64, true);
        let copy = Copy::new(one, two);
        let mut st = State::default();
        unsafe { (two as *mut u8).write(1) };
        certify(&copy, &mut st);
        let mut round = 1u64;
        let mut check = |name: &str, source: &dyn Fn()| {
            // Certified at the moment: clean.
            for _ in 0..8 {
                round += 1;
                if matches!(visit(&copy, &mut st, later() + 100_000 * round, QUIET, false), Visit::Clean) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(QUIET * 3));
            }
            assert!(matches!(visit(&copy, &mut st, later() + 100_000 * round, QUIET, false), Visit::Clean), "{name}: certified before");
            let before = crate::dirty::newest_epoch(one, one + SIZE);
            source();
            assert!(crate::dirty::newest_epoch(one, one + SIZE) > before, "{name} made no event");
            round += 1;
            assert!(!matches!(visit(&copy, &mut st, later() + 100_000 * round, QUIET, false), Visit::Clean), "{name}: still called clean");
        };
        // A fault opening a block.
        check("fault", &|| unsafe { ((two + 64) as *mut u8).write(9) });
        // Our own write, told.
        check("wrote", &|| wrote(one + 100, 8));
        // The kernel's write, begun and ended.
        check("kernel_writing", &|| drop(kernel_writing(one, BLOCK)));
        // Shaders' bytes put beside the guards.
        check("landed_beside", &|| {
            landed_beside(&[one / KERNEL_PAGE], &[(one, KERNEL_PAGE)]);
        });
        // The title's bytes put beside the guards.
        check("put_beside", &|| {
            for _ in 0..1000 {
                // SAFETY: a byte of the section's page.
                let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(4) });
                if done != Beside::Cannot {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // (Not guarded or mapping changes under way all the while: a fault is the event then.)
            crate::dirty::event_span(one, 8);
        });
        // A view mapped beside it, and a mapping changed under it (which takes the
        // views the runtime told of away: last).
        check("views_mapped", &|| views_mapped(section, 0, SIZE));
        check("title_memory_remapped", &|| title_memory_remapped(one, BLOCK));
        drop_views(section, &[one, two], SIZE);
        crate::title_memory_section_gone(section);
    }

    #[test]
    fn written_skip_unguarded_still_opens_when_protected() {
        assert!(!written_needs_guards(true, true, false));
        assert!(written_needs_guards(true, true, true));
        assert!(written_needs_guards(true, false, false));
        assert!(written_needs_guards(false, true, false));
    }
}

/// [`union_on`]: the one pass over the union of a submission's ranges.
#[cfg(test)]
mod union_tests {
    use super::*;
    use windows_sys::Win32::System::Memory::*;

    const LEN: usize = 16 << 20;
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    fn region() -> usize {
        // SAFETY: a fresh write-watched allocation; each test frees its own.
        let p = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
        assert!(!p.is_null());
        p as usize
    }

    fn touch(at: usize) {
        // SAFETY: committed pages of ours.
        unsafe { (at as *mut u8).write_volatile(1) };
    }

    fn free(p: usize) {
        // SAFETY: the allocation of `region`.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// Ranges that share pages are one piece, those that only meet stay two,
    /// empty ones are left out, in order.
    #[test]
    fn union_pieces_merge_what_shares_pages_and_dedupe() {
        let at = 0x7ff2_0000_0000usize;
        let pieces = union_pieces(&[
            (at + 8 * PAGE, at + 9 * PAGE),
            (at, at + 4 * PAGE),
            (at + PAGE, at + 2 * PAGE),
            (at + 3 * PAGE, at + 5 * PAGE),
            (at + 5 * PAGE, at + 6 * PAGE),
            (at + 8 * PAGE, at + 9 * PAGE),
            (at + 7 * PAGE, at + 7 * PAGE),
        ]);
        let page = at / PAGE;
        assert_eq!(pieces, [(page, page + 5), (page + 5, page + 6), (page + 8, page + 9)]);
    }

    /// Every range given lies in one asked, the page between ranges stays
    /// the kernel's, a write between two askings is found by the second,
    /// and the journal holds what the per-window asking held.
    #[test]
    fn a_union_asking_holds_every_range_and_misses_no_write() {
        let _one = ask_once_test_lock();
        TIGHT_IN_TEST.set(Some(Some(0)));
        let mut regions = Vec::new();
        for union in [false, true] {
            // A region of its own for each, as the journal keeps its notes.
            let p = region();
            let (b, far) = (p + 2 * PAGE, p + (9 << 20));
            let given =
                [(p, p + 3 * PAGE), (b, b + 4 * PAGE), (p + 6 * PAGE, p + 7 * PAGE), (far, far + PAGE), (p, p + PAGE)];
            let between = p + (4 << 20);
            UNION_IN_TEST.set(Some(union));
            // Written before the asking: noted by it.
            touch(p + PAGE);
            touch(far);
            touch(between);
            ask_once(&given);
            for &(s, e) in &given {
                let (_, written) = asked(s, e).unwrap_or_else(|| panic!("union {union}: {s:#x} is not held"));
                if s == far {
                    assert!(written.iter().any(|w| w.1 > 0), "union {union}: the write in the range was noted");
                }
            }
            let note_of = |page: usize| {
                let (_, written) = asked(p, p + 7 * PAGE).expect("held");
                written.iter().find(|w| w.0 == p / PAGE + page).map(|w| w.1)
            };
            assert!(note_of(1).is_some(), "union {union}: the page written before was noted");
            // (An address another test used may have notes of its own.)
            let before = note_of(5);
            // A write between two askings: the asking that stands ends, the
            // page is written, the next finds it.
            ask_once_end();
            touch(p + 5 * PAGE);
            ask_once(&given);
            assert!(note_of(5) > before, "union {union}: the write between askings was missed");
            ask_once_end();
            // The page between the ranges was not asked about.
            let still = {
                let _held = Asking::hold(between / PAGE, between / PAGE + 1);
                kernel_written(between / PAGE, between / PAGE + 1).expect("write-watched")
            };
            assert_eq!(still.len(), 1, "union {union}: the page between the ranges was asked about");
            // (Kept until both are done: an address given again would bring
            // the journal's notes of the first with it.)
            regions.push(p);
        }
        UNION_IN_TEST.set(None);
        TIGHT_IN_TEST.set(None);
        regions.into_iter().for_each(free);
    }

    /// The same range given twice in one submission is asked once: the
    /// second is inside the first, and a range alone is asked too.
    #[test]
    fn a_range_given_twice_is_asked_once() {
        let _one = ask_once_test_lock();
        let p = region();
        UNION_IN_TEST.set(Some(true));
        TIGHT_IN_TEST.set(None);
        ask_once(&[(p, p + 2 * PAGE), (p, p + 2 * PAGE), (p + PAGE, p + 2 * PAGE)]);
        assert!(journal().kept);
        assert!(asked(p, p + PAGE).is_some() && asked(p + PAGE, p + 2 * PAGE).is_some());
        ask_once_end();
        assert!(!journal().kept);
        UNION_IN_TEST.set(None);
        free(p);
    }
}

