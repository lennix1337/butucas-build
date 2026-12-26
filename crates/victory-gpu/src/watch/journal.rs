//! The journal of title writes: the note of each page's last write
//! (`Journal`, `Standing`), `Tracked` ranges, parts of a page written, the lock
//! wait counters and `port_journal`.
//! Written on the thread that sees a title write (the fault handler, the
//! kernel-write hooks) and read by the submit thread. Guards rule 1: what the
//! title wrote before a submission is known at the submission.
//! Neighbours: `notes`, `noted_writes`, `asking`, `crate::shadow`.

use super::*;

/// Whether the parts of a page that the kernel names are kept, and a refresh
/// copies those (`VICTORY_PAGE_PARTS=0`: the 64 KiB page, as before).
///
/// The kernel says which 4 KiB pages were written, and a copy took the 64 KiB
/// around each: 29 MB a frame written so were most of 114 MB copied, and as
/// much sent up and hashed again on the card (session play-1125-0203, run
/// cpu-2). What is checked is as before, a page.
pub(super) fn parts_on() -> bool {
    crate::toggled!("VICTORY_PAGE_PARTS")
}

/// Of the pages of a copy that were written after it took them (page number,
/// the asking it took the page at): the parts to take again, a bit for each
/// 4 KiB, in the same order.
pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    if pages.is_empty() {
        return Vec::new();
    }
    let j = journal();
    pages.iter().map(|&(page, taken)| j.notes.parts_since(page, taken)).collect()
}

/// A title-memory range whose changed pages another subsystem needs to read.
pub(crate) struct Tracked {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) seen: Mutex<BTreeMap<usize, u64>>,
}

/// Tracks a runtime GPU-memory range, including physical-page views when
/// `views` is true. Other process memory is not tracked.
#[track_caller]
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

pub(super) struct Journal {
    /// Per page, the asking that last found it written, and its parts'
    /// ([`Shard`]).
    pub(super) notes: Notes,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    pub(super) ahead: Ahead,
    pub(super) ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    pub(super) kept: bool,
    /// The askings that stand beside each other with
    /// `VICTORY_PREP_WORKERS` above 1 ([`ask_once_standing`]), each with
    /// the number of its own; empty otherwise, and then nothing below
    /// differs from the single standing asking of `ahead`.
    pub(super) standings: Vec<Standing>,
}

/// One submission's standing asking beside others' ([`ask_once_standing`]):
/// the page ranges its asking holds and the number it was made under. A
/// range is answered under the number of the asking that held it, never
/// under another's: a page the title wrote between two askings is in the
/// notes of the later asking's ranges only if that asking covered it.
pub(super) struct Standing {
    pub(super) handle: u64,
    pub(super) number: u64,
    pub(super) ahead: Ahead,
}

impl Journal {
    /// The number a range of pages `[first, last)` is answered under, if an
    /// asking that stands holds it: the single asking's ([`ask_once`],
    /// [`ask_ahead`]) or one of [`Self::standings`]. Where several hold it
    /// the lowest: a lower number only makes the refresh copy a page it
    /// need not, never miss one.
    pub(super) fn holder(&self, first: usize, last: usize) -> Option<u64> {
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
pub(super) static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    notes: Notes::new(),
    ahead: Ahead::new(),
    ahead_asked: 0,
    kept: false,
    standings: Vec::new(),
});

pub(super) fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    let began = std::time::Instant::now();
    let j = waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()));
    PORT7.waited_read(began);
    j
}

pub(super) fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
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
pub(super) static WAITS: [[std::sync::atomic::AtomicU64; 2]; 4] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4];

#[cfg(feature = "diagnostics")]
pub(super) fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let _phase = crate::freeze::enter(WAITING[what]);
    let began = std::time::Instant::now();
    let got = f();
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    got
}

#[cfg(not(feature = "diagnostics"))]
pub(super) fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    let _phase = crate::freeze::enter(WAITING[what]);
    f()
}

/// What [`waited`] says a thread is waiting for (the freeze catcher's
/// phases), by the same numbers as [`WAITS`].
pub(super) const WAITING: [&str; 4] = [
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

impl Tracked {
    /// Takes changed pages of `[from, to)`, cut to the tracked range. A
    /// partial page stays changed so a later take can read its other bytes.
    #[track_caller]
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
