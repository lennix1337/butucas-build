//! Dirty-event epochs and the write-behind pump (`VICTORY_DIRTY_PUMP=1`, with
//! `VICTORY_DIRTY_CHECK=1` as its safety net).
//!
//! Where the bytes are: the title writes view memory (its own pages); a window
//! copy of it (`shadow::Shadow`, a buffer in the PC's memory or the staging
//! side of one in the card's) takes those bytes at a submission's front
//! refresh, on the submitting thread and the threads it spreads the work to,
//! and the submitting thread waits for the last of them (7 ms a frame of its
//! 33, most of it real copying and the guards' protections). Nothing here moves
//! a byte differently or adds a hop: the same [`Shadow::update`] runs on one
//! thread of ours beside, once the title's blocks have rested after their
//! writes ([`crate::watch::pump_quiet`]), so that the front refresh of a
//! submission finds those spans clean (the guards' bits, as it does for the 92 %
//! of spans it finds clean today) and has nothing to copy or protect.
//!
//! Why the title's bytes may be read early: the title cannot rewrite memory a
//! queued submission reads until that submission's fence is signalled, and our
//! fences are signalled after the flight lands (`queue::behind`, `late_signal`).
//! The bytes a queued submission reads therefore are in title memory from the
//! moment the title wrote them. The refresh reads them later than the title's
//! submit already; the pump reads them a few milliseconds after the title's
//! last write instead of at the submission.
//!
//! What it is not: not a skip of the front refresh (`VICTORY_REFRESH_MEMO`,
//! findings.md "Refreshes told from each copy's last answer": the check on the
//! submitting thread cost what the threads saved), not a second asking of the
//! kernel, not a change in protection counts (it protects what a refresh
//! protects, once, the way a refresh does), and not a different way to copy.
//! The submitting thread's path is unchanged: with the pump off, or wrong, or
//! slow, the front refresh does all of it, as before.
//!
//! Stage 1, the epochs. Every transition of title memory from "clean, known by
//! the guards' bits" ([`crate::watch`]'s `PUBLISHED`) to "maybe written" bumps a
//! global epoch and raises the epoch of its 64 KiB cell (a table indexed like
//! the guards' blocks, hashed: a collision can only make a cell look newer,
//! never older). The sources: a fault opening a block, the title's bytes put
//! beside a guard, our own writes (`wrote`, `landing`, `landed_beside`, the end
//! of `kernel_writing`), and changes of mapping. Each is told after its effect
//! is visible to an asking (the bit cleared, the note in the journal) and before
//! the write it makes room for runs: a copy that reads the epoch, then asks and
//! finds the span clean by the bits, then certifies it, either saw the effect
//! or finds an event above the epoch it read.
//!
//! Stage 2, the pump. One thread, below normal priority (normal for the length
//! of a copy: a submission declaring shader writes waits for it,
//! [`Shadow::pump_update`]). Every few ms it takes the window copies no
//! shader was ever declared to write, and for each whose last refreshed span has
//! an event newer than its certificate and no event for [`crate::watch::pump_quiet`]
//! (a block rests that long after a fault, and what is asked of it before is told
//! as written anyway) it calls the existing `Shadow::update` on that span. If the
//! guards then know the whole span clean (bits set), it is certified at the epoch
//! read before the copy: no copy of it is made until a cell of it has a later
//! event. Spans of copies in kernel-watched memory (nothing pushes there), whose
//! blocks are left open, or where a shader may write are never certified.
//!
//! `VICTORY_DIRTY_CHECK=1`: one in 64 spans the epochs call clean is copied
//! anyway; bytes found to copy with no event since the certificate mean an event
//! source is missing. The pump then stops for good and says so (the old path,
//! which is complete, does everything).
//!
//! Switches (read once, off by default, A/B-able with `VICTORY_AB=<s>,VICTORY_DIRTY_PUMP`
//! in a diagnostics build: events are recorded whenever the switch is armed, by
//! its variable or by `VICTORY_AB` naming it, so that turning it on in a run finds
//! the epochs complete):
//! - `VICTORY_DIRTY_PUMP=1`: events, and the pump thread.
//! - `VICTORY_DIRTY_CHECK=1`: the sampled check above.
//! - `VICTORY_DIRTY_PUMP_MS=<ms>` (default: [`crate::watch::pump_quiet`], the rest of a
//!   block after a fault and half a millisecond): how long a span must have had
//!   no event before the pump copies it.
//!
//! Per-frame budget: events are one `fetch_add` and one `fetch_max` a block opened
//! (about 600 a frame); the pump's work (the same copies, moved) is on its own
//! thread and counted in its line.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};

use crate::watch::PAGE as BLOCK;

/// Cells of the table: a block's number, hashed by its low bits (1 MiB).
const CELLS: usize = 1 << 17;

/// The milliseconds an event carries with its epoch, in the table's low bits.
const TIME_BITS: u32 = 24;
const TIME_MASK: u64 = (1 << TIME_BITS) - 1;

/// Events so far.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// Per cell: the newest event's epoch (above the time's bits) and the
/// millisecond it was made (in them), by `fetch_max`, so that the newer event
/// of two is the larger value.
static CELL: [AtomicU64; CELLS] = [const { AtomicU64::new(0) }; CELLS];

/// Set for good by the check ([`DIRTY_CHECK`]) when an event source is missing.
static FAILED: AtomicBool = AtomicBool::new(false);

fn pack(epoch: u64, ms: u64) -> u64 {
    epoch << TIME_BITS | ms & TIME_MASK
}

/// The epoch of a table value.
fn epoch_of(value: u64) -> u64 {
    value >> TIME_BITS
}

/// Milliseconds from `then` (a table value's) to `now`, in the time's own
/// 24 bits (a wrap after four and a half hours shows an old event as young for
/// a while, which only waits).
fn age_ms(value: u64, now: u64) -> u64 {
    now.wrapping_sub(value) & TIME_MASK
}

pub(crate) fn now_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Whether events are recorded: `VICTORY_DIRTY_PUMP=1`, or `VICTORY_AB` names
/// it (then the pump is on and off while the title runs and the epochs stay
/// complete either way). Read once. In tests, always.
pub(crate) fn armed() -> bool {
    #[cfg(test)]
    {
        true
    }
    #[cfg(not(test))]
    {
        static ARMED: OnceLock<bool> = OnceLock::new();
        *ARMED.get_or_init(|| {
            #[cfg(feature = "ab")]
            if crate::ab::bit("VICTORY_DIRTY_PUMP").is_some() {
                return true;
            }
            std::env::var_os("VICTORY_DIRTY_PUMP").is_some_and(|v| v == "1")
        })
    }
}

/// Whether the pump runs now (`VICTORY_DIRTY_PUMP`, flipped by `VICTORY_AB`
/// where it names it) and was not stopped by its check.
fn live() -> bool {
    armed() && crate::asked_for!("VICTORY_DIRTY_PUMP") && !FAILED.load(Relaxed)
}

/// Whether one in 64 clean verdicts is checked (`VICTORY_DIRTY_CHECK=1`).
fn check_on() -> bool {
    crate::asked_for!("VICTORY_DIRTY_CHECK")
}

/// The blocks `[first, last)` (numbers of 64 KiB blocks of title memory) may
/// hold bytes no copy has taken: one event.
#[inline]
pub(crate) fn event(first: usize, last: usize) {
    if !armed() || first >= last {
        return;
    }
    let value = pack(EPOCH.fetch_add(1, SeqCst) + 1, now_ms());
    // (A range over the whole table is every cell; a mapping change of a
    // gigabyte is 16,000 stores, once.)
    for block in first..first + (last - first).min(CELLS) {
        CELL[block & (CELLS - 1)].fetch_max(value, SeqCst);
    }
}

/// [`event`] for the bytes `[at, at + len)`.
#[inline]
pub(crate) fn event_span(at: usize, len: usize) {
    if len != 0 {
        event(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    }
}

/// The epoch of the newest event in `[from, to)`, for tests.
#[cfg(test)]
pub(crate) fn newest_epoch(from: usize, to: usize) -> u64 {
    epoch_of(newest(from, to))
}

/// The number of events so far.
fn epoch() -> u64 {
    EPOCH.load(SeqCst)
}

/// The newest value in the table for the bytes `[from, to)` (0: no event).
fn newest(from: usize, to: usize) -> u64 {
    let (first, last) = (from / BLOCK, to.div_ceil(BLOCK));
    (first..last.min(first + CELLS)).map(|block| CELL[block & (CELLS - 1)].load(SeqCst)).max().unwrap_or(0)
}

/// The longest span the pump looks after for one copy (windows are 4 MiB or
/// less).
const MOST: usize = 8 << 20;

/// What the pump needs of a copy: [`crate::shadow::Shadow`], and in tests a
/// copy of a few guarded blocks.
pub(crate) trait Ahead {
    /// The span (title addresses) the copy's last refresh covered, if the pump
    /// may copy it.
    fn view(&self) -> Option<(usize, usize)>;
    /// The existing refresh of `[from, to)`; the bytes it copied, `None` if it
    /// was not done.
    fn copy(&self, from: usize, to: usize) -> Option<usize>;
    /// Whether the guards know all of `[from, to)` clean, as of the copy just made.
    fn certified(&self, from: usize, to: usize) -> bool;
}

impl Ahead for crate::shadow::Shadow {
    fn view(&self) -> Option<(usize, usize)> {
        // Normal priority for the locks it takes (`memo`): a holder preempted at
        // below normal would stall the threads that need them.
        let _raised = Raised::new();
        self.pump_view()
    }

    fn copy(&self, from: usize, to: usize) -> Option<usize> {
        // At normal priority for the copy: the submission that declares shader
        // writes waits for it.
        let _raised = Raised::new();
        self.pump_update(from, to)
    }

    fn certified(&self, from: usize, to: usize) -> bool {
        let _raised = Raised::new();
        self.pump_certified(from, to)
    }
}

/// What the pump knows of one copy.
#[derive(Default)]
pub(crate) struct State {
    /// The span certified or being looked after, the union of the spans the
    /// copy's refreshes covered (a certificate is of the span it was made for).
    span: (usize, usize),
    /// The epoch read before the copy that certified the span (0: none).
    pumped: u64,
    /// Not before this millisecond (a copy that left blocks open).
    retry: u64,
    /// The newest epoch of the span as of the end of the last copy that could
    /// not certify it (0: none): the pump's own askings raise events too (a
    /// cover that fails), and are read in. Nothing newer, nothing to try.
    tried: u64,
    /// Without a newer event, not before this millisecond (64 quiet times after
    /// the copy that could not certify: for blocks left open, whose writes are no
    /// events).
    idle: u64,
    /// Copies in a row that could not certify the span: the retry waits twice as
    /// long for each (up to 64 times).
    fails: u32,
    /// The millisecond the span was last certified.
    at: u64,
    /// Rewrites of a certified span soon after its certificate, in a row: the
    /// title's second fault on a block that the pump guarded early.
    bursts: u32,
    /// The span is the title's to keep open until this millisecond: it was
    /// written again soon after each of two certificates.
    hot_until: u64,
}

/// A certified span written again within this many ms of its certificate is a
/// rewrite the pump's early guard made the title fault for once more.
const SOON_MS: u64 = 50;
/// A span so rewritten twice in a row is left to the front refresh for this long.
const HOT_MS: u64 = 250;

/// What a visit came to.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Visit {
    /// The pump may not copy this one (shader writes, not guarded, no span).
    Passed,
    /// No event has ever been made in its span: the front refresh is the first.
    Untouched,
    /// Certified and no event since.
    Clean,
    /// Certified, no event since, and copied anyway by the check: nothing found.
    Checked,
    /// An event is younger than the quiet time.
    Young,
    /// Not copied: written again soon after twice, left to the front refresh.
    Hot,
    /// Not copied: the last copy could not certify the span, no event is newer
    /// than it and the long wait is not over.
    Stalled,
    /// Left open blocks: not before the retry time.
    Waiting,
    /// Copied (bytes), and certified or not.
    Copied(usize, bool),
    /// Certified with no event since, and the check found bytes to copy: an
    /// event source is missing.
    Missing(usize),
}

/// One visit of one copy at `now` (ms); the quiet time in ms; whether the
/// check is on and this visit takes the sample.
pub(crate) fn visit<A: Ahead + ?Sized>(a: &A, st: &mut State, now: u64, quiet: u64, sample: bool) -> Visit {
    let Some((from, to)) = a.view() else {
        *st = State::default();
        return Visit::Passed;
    };
    if st.span == (0, 0) {
        st.span = (from, to);
    } else if from < st.span.0 || to > st.span.1 {
        // Not what was certified: it is certified for the part it was.
        st.span = (st.span.0.min(from), st.span.1.max(to));
        st.pumped = 0;
    }
    let (lo, hi) = st.span;
    if hi - lo > MOST {
        return Visit::Passed;
    }
    let latest = newest(lo, hi);
    let e = epoch_of(latest);
    if e == 0 {
        return Visit::Untouched;
    }
    if st.pumped != 0 && e <= st.pumped {
        if !sample {
            return Visit::Clean;
        }
        // The check: what the front refresh would do. It is a copy like any.
        let Some(bytes) = a.copy(lo, hi) else {
            return Visit::Passed;
        };
        if bytes == 0 {
            return Visit::Checked;
        }
        // An event made while it ran is not a missing one.
        if epoch_of(newest(lo, hi)) <= st.pumped {
            return Visit::Missing(bytes);
        }
        return Visit::Copied(bytes, false);
    }
    if st.pumped != 0 {
        // Written after the certificate: if soon after it, the pump's guard made
        // the title take a second fault on the block; twice in a row and the span
        // is hot (the title writes it in bursts more than the quiet time apart).
        st.bursts = if now.saturating_sub(st.at) < SOON_MS { st.bursts + 1 } else { 0 };
        COUNTS.refaults.fetch_add(1, Relaxed);
        if st.bursts >= 2 {
            st.bursts = 0;
            st.hot_until = now + HOT_MS;
        }
        st.pumped = 0;
    }
    if now < st.hot_until {
        return Visit::Hot;
    }
    // No event newer than the last copy that could not certify: only a block
    // the title keeps open (its writes are no events) can have changed, and it
    // is looked at again after a long wait.
    if st.tried != 0 && e <= st.tried && now < st.idle {
        return Visit::Stalled;
    }
    if age_ms(latest, now) < quiet {
        return Visit::Young;
    }
    if now < st.retry {
        return Visit::Waiting;
    }
    // Before the copy: an event after this is above it.
    let t = epoch();
    let Some(bytes) = a.copy(lo, hi) else {
        st.retry = now + quiet.max(1) * 4;
        return Visit::Passed;
    };
    let certified = a.certified(lo, hi);
    if certified {
        st.pumped = t.max(1);
        st.retry = 0;
        st.tried = 0;
        st.fails = 0;
        st.at = now;
    } else {
        // Left open (it rests), or in the kernel's hands, or not ours to know
        // (foreign, absent, aliased): its bytes were taken as far as they were
        // written. Try again only for a newer event (the pump's own asking made
        // some: those are read in here), and after a wait that doubles.
        st.pumped = 0;
        st.tried = epoch_of(newest(lo, hi));
        st.idle = now + quiet.max(1) * 64;
        st.fails = (st.fails + 1).min(6);
        st.retry = now + ((quiet.max(1) * 2) << (st.fails - 1));
    }
    Visit::Copied(bytes, certified)
}

/// The pump's counters, since its line.
struct Counts {
    visits: AtomicU64,
    passed: AtomicU64,
    untouched: AtomicU64,
    clean: AtomicU64,
    checked: AtomicU64,
    young: AtomicU64,
    hot: AtomicU64,
    stalled: AtomicU64,
    refaults: AtomicU64,
    waiting: AtomicU64,
    copies: AtomicU64,
    open: AtomicU64,
    bytes: AtomicU64,
    ns: AtomicU64,
    missing: AtomicU64,
}

static COUNTS: Counts = Counts {
    visits: AtomicU64::new(0),
    passed: AtomicU64::new(0),
    untouched: AtomicU64::new(0),
    clean: AtomicU64::new(0),
    checked: AtomicU64::new(0),
    young: AtomicU64::new(0),
    hot: AtomicU64::new(0),
    stalled: AtomicU64::new(0),
    refaults: AtomicU64::new(0),
    waiting: AtomicU64::new(0),
    copies: AtomicU64::new(0),
    open: AtomicU64::new(0),
    bytes: AtomicU64::new(0),
    ns: AtomicU64::new(0),
    missing: AtomicU64::new(0),
};

fn count(visit: Visit) {
    let one = |n: &AtomicU64| {
        n.fetch_add(1, Relaxed);
    };
    one(&COUNTS.visits);
    match visit {
        Visit::Passed => one(&COUNTS.passed),
        Visit::Untouched => one(&COUNTS.untouched),
        Visit::Clean => one(&COUNTS.clean),
        Visit::Checked => {
            one(&COUNTS.clean);
            one(&COUNTS.checked);
        }
        Visit::Young => one(&COUNTS.young),
        Visit::Hot => one(&COUNTS.hot),
        Visit::Stalled => one(&COUNTS.stalled),
        Visit::Waiting => one(&COUNTS.waiting),
        Visit::Copied(bytes, certified) => {
            one(&COUNTS.copies);
            COUNTS.bytes.fetch_add(bytes as u64, Relaxed);
            if !certified {
                one(&COUNTS.open);
            }
        }
        Visit::Missing(bytes) => {
            one(&COUNTS.missing);
            COUNTS.bytes.fetch_add(bytes as u64, Relaxed);
        }
    }
}

/// The pump runs at normal priority while this is held, below normal else.
struct Raised;

impl Raised {
    fn new() -> Raised {
        set_priority(windows_sys::Win32::System::Threading::THREAD_PRIORITY_NORMAL);
        Raised
    }
}

impl Drop for Raised {
    fn drop(&mut self) {
        set_priority(windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
    }
}

fn set_priority(priority: i32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: the calling thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

/// How often the pump looks, and what it waits before copying a span.
fn quiet_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        let ms = std::env::var("VICTORY_DIRTY_PUMP_MS").ok().and_then(|v| v.trim().parse::<f64>().ok());
        ms.map_or_else(|| crate::watch::pump_quiet().as_secs_f64() * 1e3, |ms| ms.max(0.0)).ceil() as u64
    })
}

/// Called once a frame by the title's present: starts the pump thread when the
/// switch is armed.
pub(crate) fn per_frame() {
    if !armed() {
        return;
    }
    static STARTED: OnceLock<bool> = OnceLock::new();
    STARTED.get_or_init(|| {
        let made = std::thread::Builder::new().name("victory-dirty-pump".into()).spawn(worker).is_ok();
        if !made {
            tracing::warn!(id = "E-GPU-DIRTY-WRITE-BEHIND-PUMP-S", "the write-behind pump's thread could not be started (VICTORY_DIRTY_PUMP)");
        }
        made
    });
}

fn worker() {
    set_priority(windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL);
    tracing::info!(
        quiet_ms = quiet_ms(),
        check = check_on(),
        "the write-behind pump is running (VICTORY_DIRTY_PUMP; waits {} ms after the last write to a span, VICTORY_DIRTY_PUMP_MS)",
        quiet_ms()
    );
    let mut states: HashMap<u64, State> = HashMap::new();
    let (mut seen, mut again) = (0, false);
    let (mut sampled, mut line) = (0u64, std::time::Instant::now());
    loop {
        std::thread::sleep(std::time::Duration::from_millis(2));
        if line.elapsed().as_secs() >= 5 {
            line = std::time::Instant::now();
            report();
        }
        if !live() {
            // (Not looking: the epochs go on, and certificates stay as they were.)
            std::thread::sleep(std::time::Duration::from_millis(18));
            continue;
        }
        let now_epoch = epoch();
        if now_epoch == seen && !again {
            continue;
        }
        seen = now_epoch;
        again = false;
        let started = std::time::Instant::now();
        // (Normal priority for the lock on the copies: a writer of it waits.)
        let candidates = {
            let _raised = Raised::new();
            crate::shadow::pump_candidates()
        };
        let now = now_ms();
        let quiet = quiet_ms();
        let check = check_on();
        let mut live_ids = Vec::with_capacity(candidates.len());
        for shadow in &candidates {
            live_ids.push(shadow.id());
            let state = states.entry(shadow.id()).or_default();
            sampled += 1;
            let sample = check && sampled.is_multiple_of(64);
            let outcome = visit(&**shadow, state, now, quiet, sample);
            count(outcome);
            match outcome {
                Visit::Young | Visit::Waiting | Visit::Copied(_, false) => again = true,
                // (Hot and stalled spans wait for an event, which wakes the pass.)
                Visit::Missing(bytes) => {
                    FAILED.store(true, Relaxed);
                    tracing::warn!(
                        copy = shadow.id(),
                        span = format_args!("{:#x}..{:#x}", state.span.0, state.span.1),
                        bytes,
                        id = "E-GPU-DIRTY-VICTORY-DIRTY-CHECK-BYTES",
                        "VICTORY_DIRTY_CHECK: bytes of a span the epochs called clean were found changed (an event source is missing); the write-behind pump stops, the front refresh does it all"
                    );
                    break;
                }
                _ => {}
            }
        }
        // (Copies let go are forgotten, and the state of a pass's candidates only.)
        live_ids.sort_unstable();
        states.retain(|id, _| live_ids.binary_search(id).is_ok());
        // Dropped here, not held across the sleep: `let_go_idle` needs the copies
        // to have no other holder.
        drop(candidates);
        COUNTS.ns.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// The pump's line, every 5 s while it has anything to say.
fn report() {
    let take = |n: &AtomicU64| n.swap(0, Relaxed);
    let visits = take(&COUNTS.visits);
    static LAST: AtomicU64 = AtomicU64::new(0);
    let events = epoch() - LAST.swap(epoch(), Relaxed);
    if visits == 0 {
        return;
    }
    tracing::info!(
        "write-behind pump per 5 s: {visits} visits ({} passed, {} never written, {} certified clean of which {} checked, {} too young, {} waiting to retry, {} held back as hot, {} with no event since a copy that could not certify); {} copies ({:.1} MB, {} left blocks open); {} certified spans written again soon after (the title's second fault on a block the pump guarded early); {events} events of title memory (faults and our own writes); {:.1} ms of the thread; {} missing events",
        take(&COUNTS.passed),
        take(&COUNTS.untouched),
        take(&COUNTS.clean),
        take(&COUNTS.checked),
        take(&COUNTS.young),
        take(&COUNTS.waiting),
        take(&COUNTS.hot),
        take(&COUNTS.stalled),
        take(&COUNTS.copies),
        take(&COUNTS.bytes) as f64 / 1e6,
        take(&COUNTS.open),
        take(&COUNTS.refaults),
        take(&COUNTS.ns) as f64 / 1e6,
        take(&COUNTS.missing),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the test `k` has its blocks: cells no other test of the table's has
    /// (the table is hashed by the low bits of the block's number, and every test
    /// of this process shares it).
    fn place(k: usize) -> usize {
        0x7e00_0000_0000 + k * (1 << 24)
    }

    #[test]
    fn events_pack_epoch_and_time_in_one_ordered_word() {
        let (a, b) = (pack(5, 1000), pack(6, 3));
        assert!(b > a, "a later event is the larger value whatever its clock");
        assert_eq!((epoch_of(a), epoch_of(b)), (5, 6));
        assert_eq!(age_ms(a, 1010), 10);
        // The 24 bits wrap.
        assert_eq!(age_ms(pack(1, TIME_MASK - 1), 3), 5);
    }

    #[test]
    fn an_event_raises_its_cells_and_no_others() {
        // Blocks no other test touches (a high address of a made-up space).
        let at = place(1);
        let before = epoch();
        assert_eq!(newest(at, at + 3 * BLOCK), 0);
        event_span(at + BLOCK + 5, 10);
        let v = newest(at, at + 3 * BLOCK);
        assert!(epoch_of(v) > before);
        assert_eq!(newest(at, at + BLOCK), 0);
        assert_eq!(newest(at + 2 * BLOCK, at + 3 * BLOCK), 0);
        assert_eq!(newest(at + BLOCK, at + 2 * BLOCK), v);
        // An empty range is no event.
        let now = epoch();
        event(at / BLOCK, at / BLOCK);
        event_span(at, 0);
        assert_eq!(epoch(), now);
    }

    /// A copy of ours with a script: spans, copies taken and what they find.
    struct Fake {
        span: std::cell::Cell<Option<(usize, usize)>>,
        copies: std::cell::RefCell<Vec<(usize, usize)>>,
        /// What the next copy takes, and whether it leaves the span clean.
        takes: std::cell::Cell<usize>,
        clean: std::cell::Cell<bool>,
        /// Called inside the copy: a write that comes while it runs.
        during: std::cell::RefCell<Option<Box<dyn FnMut()>>>,
    }

    impl Fake {
        fn new(at: usize) -> Fake {
            Fake {
                span: std::cell::Cell::new(Some((at, at + 2 * BLOCK))),
                copies: Default::default(),
                takes: std::cell::Cell::new(0),
                clean: std::cell::Cell::new(true),
                during: Default::default(),
            }
        }
    }

    impl Ahead for Fake {
        fn view(&self) -> Option<(usize, usize)> {
            self.span.get()
        }
        fn copy(&self, from: usize, to: usize) -> Option<usize> {
            self.copies.borrow_mut().push((from, to));
            if let Some(during) = self.during.borrow_mut().as_mut() {
                during();
            }
            Some(self.takes.replace(0))
        }
        fn certified(&self, _: usize, _: usize) -> bool {
            self.clean.get()
        }
    }

    #[test]
    fn a_span_is_copied_when_quiet_certified_and_left_alone_until_the_next_event() {
        let at = place(2);
        let fake = Fake::new(at);
        let mut st = State::default();
        assert_eq!(visit(&fake, &mut st, 100, 4, false), Visit::Untouched, "no event: the front refresh is the first");
        event_span(at + 10, 8);
        let ms = now_ms();
        assert_eq!(visit(&fake, &mut st, ms, 4, false), Visit::Young, "just written: it may rest");
        fake.takes.set(4096);
        assert_eq!(visit(&fake, &mut st, ms + 5, 4, false), Visit::Copied(4096, true));
        assert_eq!(fake.copies.borrow().len(), 1);
        assert_eq!(visit(&fake, &mut st, ms + 50, 4, false), Visit::Clean);
        assert_eq!(fake.copies.borrow().len(), 1, "certified: no copy");
        // The next write is an event above the certificate.
        event_span(at + BLOCK, 8);
        assert_eq!(visit(&fake, &mut st, now_ms() + 60, 4, false), Visit::Copied(0, true));
        assert_eq!(fake.copies.borrow().len(), 2);
        // The span the copy asks for and the certificate: a larger span is not certified.
        fake.span.set(Some((at, at + 3 * BLOCK)));
        let n = fake.copies.borrow().len();
        event_span(at + 2 * BLOCK, 8);
        assert!(matches!(visit(&fake, &mut st, now_ms() + 80, 4, false), Visit::Copied(..)));
        assert_eq!(fake.copies.borrow().len(), n + 1);
        assert_eq!(fake.copies.borrow().last().copied(), Some((at, at + 3 * BLOCK)));
    }

    /// A store that comes between the epoch the pump reads and its copy: its event is above
    /// the certificate, the next visit copies again.
    #[test]
    fn a_store_between_the_epoch_and_the_copy_is_not_called_clean() {
        let at = place(3);
        let fake = Fake::new(at);
        let mut st = State::default();
        event_span(at, 8);
        let ms = now_ms();
        // The title's write comes while the copy runs (after the epoch was read).
        *fake.during.borrow_mut() = Some(Box::new(move || event_span(at + 16, 8)));
        assert!(matches!(visit(&fake, &mut st, ms + 10, 4, false), Visit::Copied(_, true)));
        *fake.during.borrow_mut() = None;
        let n = fake.copies.borrow().len();
        assert!(matches!(visit(&fake, &mut st, now_ms() + 20, 4, false), Visit::Copied(..)), "the late store has an event above the certificate");
        assert_eq!(fake.copies.borrow().len(), n + 1);
        assert_eq!(visit(&fake, &mut st, now_ms() + 30, 4, false), Visit::Clean);
    }

    /// A block left open (resting) is not certified: tried again after the wait, never skipped.
    #[test]
    fn a_resting_block_is_never_certified() {
        let at = place(4);
        let fake = Fake::new(at);
        fake.clean.set(false);
        let mut st = State::default();
        event_span(at, 8);
        let ms = now_ms();
        assert_eq!(visit(&fake, &mut st, ms + 10, 4, false), Visit::Copied(0, false));
        // No event since the copy that could not certify: nothing to try.
        assert_eq!(visit(&fake, &mut st, ms + 11, 4, false), Visit::Stalled);
        assert_eq!(visit(&fake, &mut st, ms + 100, 4, false), Visit::Stalled);
        assert_eq!(fake.copies.borrow().len(), 1);
        assert_eq!(st.pumped, 0);
        // A newer event. Rebase the retry deadline to the observation time:
        // suite scheduling can exceed the original 8 ms backoff before this
        // statement runs, so the old deadline cannot prove a Waiting verdict.
        assert_eq!(st.retry, ms + 18);
        event_span(at, 8);
        let ms = now_ms();
        st.retry = ms + 8;
        assert_eq!(visit(&fake, &mut st, ms + 5, 4, false), Visit::Waiting);
        assert_eq!(fake.copies.borrow().len(), 1);
        fake.clean.set(true);
        assert_eq!(visit(&fake, &mut st, ms + 30, 4, false), Visit::Copied(0, true));
        assert_eq!(visit(&fake, &mut st, ms + 40, 4, false), Visit::Clean);
    }

    /// A span that cannot be certified is copied once per event and the waits
    /// between copies double: not once per pass.
    #[test]
    fn an_uncertifiable_span_backs_off() {
        let at = place(7);
        let fake = Fake::new(at);
        fake.clean.set(false);
        let mut st = State::default();
        event_span(at, 8);
        let b = now_ms();
        let mut t = b + 10;
        let mut copies = 0;
        for _ in 0..20 {
            if matches!(visit(&fake, &mut st, t, 4, false), Visit::Copied(..)) {
                copies += 1;
            }
            t += 3;
        }
        assert_eq!(copies, 1, "no event since the first copy: no more");
        // An event each pass: the waits grow (8, 16, 32 ms ...).
        let mut copies = 0;
        for _ in 0..20 {
            event_span(at, 8);
            if matches!(visit(&fake, &mut st, t, 4, false), Visit::Copied(..)) {
                copies += 1;
            }
            t += 3;
        }
        assert!(copies <= 3, "{copies} copies in 60 ms of events");
    }

    /// A certified span the title writes again soon after, twice in a row, is
    /// left to the front refresh for a while.
    #[test]
    fn a_span_written_again_soon_after_each_certificate_goes_hot() {
        let at = place(8);
        let fake = Fake::new(at);
        let mut st = State::default();
        event_span(at, 8);
        let b = now_ms();
        assert!(matches!(visit(&fake, &mut st, b + 10, 4, false), Visit::Copied(_, true)));
        // Rewritten 20 ms later, and copied again.
        event_span(at, 8);
        assert!(matches!(visit(&fake, &mut st, b + 30, 4, false), Visit::Copied(_, true)));
        // Rewritten once more soon after: hot.
        event_span(at, 8);
        assert_eq!(visit(&fake, &mut st, b + 50, 4, false), Visit::Hot);
        assert_eq!(fake.copies.borrow().len(), 2);
        // Later it is looked after again.
        assert!(matches!(visit(&fake, &mut st, b + 50 + HOT_MS + 10, 4, false), Visit::Copied(..)));
    }

    /// The check: a certified span that has bytes to copy and no event since is a
    /// missing event source; one with an event made meanwhile is not.
    #[test]
    fn the_check_finds_a_missing_event_and_forgives_a_late_one() {
        let at = place(5);
        let fake = Fake::new(at);
        let mut st = State::default();
        event_span(at, 8);
        let ms = now_ms();
        assert!(matches!(visit(&fake, &mut st, ms + 10, 4, false), Visit::Copied(_, true)));
        // Nothing to find.
        assert_eq!(visit(&fake, &mut st, ms + 20, 4, true), Visit::Checked);
        // A write nobody told: the front refresh would copy this.
        fake.takes.set(4096);
        assert_eq!(visit(&fake, &mut st, ms + 30, 4, true), Visit::Missing(4096));
        // One that is told while the check copies.
        fake.takes.set(4096);
        *fake.during.borrow_mut() = Some(Box::new(move || event_span(at, 8)));
        assert_eq!(visit(&fake, &mut st, ms + 40, 4, true), Visit::Copied(4096, false));
    }

    /// A copy that may not be pumped (shader writes declared) forgets what it was.
    #[test]
    fn a_copy_shaders_write_is_passed_and_forgotten() {
        let at = place(6);
        let fake = Fake::new(at);
        let mut st = State::default();
        event_span(at, 8);
        let ms = now_ms();
        assert!(matches!(visit(&fake, &mut st, ms + 10, 4, false), Visit::Copied(..)));
        fake.span.set(None);
        assert_eq!(visit(&fake, &mut st, ms + 20, 4, false), Visit::Passed);
        assert_eq!(st.pumped, 0);
        assert_eq!(st.span, (0, 0));
    }
}
