//! The line of flights: the types `Sent`, `Flight`, `Late` and `Line`, the
//! lock on the line and the counters of how long it is held and why.
//! Taken by the submit, send and relay threads, always for a short time.
//! Guards rule 2: the order in which the title is told lists have run.
//! Neighbours: `relay`, `settle`, `late_helper`, `send_thread`.

use super::*;

/// Per host copy, the ranges a submission's shaders may write, as declared
/// (address, end).
pub(super) type Declared = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>);

/// What [`Host::submit`] hands back for a submission it sent and did not
/// wait for.
pub(super) struct Sent {
    /// Its number among the submissions started.
    pub(super) number: u64,
    pub(super) card: Option<CardPlan>,
    pub(super) card_late: Option<CardLate>,
    pub(super) back: Vec<Declared>,
    /// What was taken off it to be done on the card: the list in front of all
    /// its lists, if any, and those in front of parts joined to it
    /// (`VICTORY_JOIN_READS`), in the order they stand in.
    pub(super) own: Vec<card_steps::Taken>,
    /// Title-memory ranges written by its ordinary and texture read-backs.
    /// Not shadow writes: these bytes reach the title only at read_backs.
    pub(super) readback_ranges: Vec<(usize, usize)>,
    /// Its bottom-of-pipe writes.
    pub(super) writes: Vec<(usize, crate::queue::Written, usize)>,
}

/// A submission on the card that has not been waited for ([`late`]): its
/// host lists, taken from the title's (which it may reset meanwhile), and
/// what is to be done once it has run.
pub(super) struct Flight {
    pub(super) number: u64,
    /// The value signalled on the host's fence behind it.
    pub(super) fence: u64,
    pub(super) lists: Vec<crate::list::Detached>,
    pub(super) order: Vec<usize>,
    pub(super) card: Option<CardPlan>,
    /// Or where it will be ([`resolve_cards`]).
    pub(super) card_late: Option<CardLate>,
    pub(super) back: Vec<Declared>,
    /// The lists of ours that ran ahead of them ([`card_steps`]).
    pub(super) own: Vec<card_steps::Taken>,
    /// Presenter-list snapshot holds, transferred after submission and
    /// dropped only when this flight lands. The list itself is not detached.
    pub(super) _xess_snapshots: Vec<crate::streamline::XessListLease>,
    /// All deferred read-back destinations, retained until their landing.
    pub(super) readback_ranges: Vec<(usize, usize)>,
}

/// The ordinary pitched read-back's title-memory envelope, as in the
/// list summary. Padding between rows is conservatively included.
pub(super) fn readback_range(at: usize, [row, rows, pitch]: [usize; 3]) -> (usize, usize) {
    (at, at + rows.saturating_sub(1) * pitch + row)
}

pub(super) fn pending_write_ranges<'a>(back: &[Declared], readbacks: &'a [(usize, usize)]) -> impl Iterator<Item = (usize, usize)> + 'a {
    hot::hazards(back).into_iter().chain(readbacks.iter().copied())
}

/// Rebuild after a relay publication boundary. Read-backs of flights being
/// landed may still be owed (LAND_EARLY); all queued flights remain owed.
pub(super) fn rebuild_written(written: &mut Vec<(usize, usize)>, items: &[Late], mut owed: Vec<(usize, usize)>) -> usize {
    let mut lists = 0;
    for item in items {
        if let Late::Run(flight) = item {
            lists += flight.order.len().max(1);
            owed.extend(pending_write_ranges(&flight.back, &flight.readback_ranges));
        }
    }
    written.clear();
    join_ranges(written, owed);
    lists
}

/// One thing in the line of what waits for the card, in order.
pub(super) enum Late {
    Run(Box<Flight>),
    /// A bottom-of-pipe write of the flight before it: address, what, bytes.
    Write(usize, crate::queue::Written, usize),
    /// A fence signalled behind the flights before it, held until publication.
    Signal(crate::fence::OwnedFence, u64),
}

#[derive(Default)]
pub(super) struct Line {
    pub(super) line: Vec<Late>,
    /// The title memory the flights' shaders and all read-backs may write
    /// (address, end), in order and joined.
    pub(super) written: Vec<(usize, usize)>,
    /// Host lists in the flights.
    pub(super) lists: usize,
    /// The value signalled on the host's fence behind the last flight.
    pub(super) target: u64,
    /// A settle has taken the line and is not done: a signal still goes
    /// behind it.
    pub(super) settling: bool,
    /// Something was settled away from a queue's own calls: the helper
    /// thread looks at what queues hold.
    pub(super) poke: bool,
    /// Host lists of settled flights, reset and given back outside the
    /// submission lock ([`land`]: a settle may run under a caller's own
    /// locks).
    pub(super) landed: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    /// With [`relay`]: the unpublished bottom-of-pipe writes taken out of
    /// `line`, for [`late_met`]. Each leaves before its value becomes visible.
    pub(super) in_hand: std::collections::VecDeque<(usize, crate::queue::Written, usize)>,
    /// With [`card_steps`]: what the flights being landed write.
    pub(super) landing: Vec<card_steps::Writer>,
    /// With [`relay`]: things (flights, writes, signals) landed so far, and
    /// the number taken out of `line` that are being landed now. Together
    /// with `line.len()` they say how many things were ever put in the line
    /// up to now, so that a settle can wait for exactly those
    /// ([`settle_now`] with [`settle_unlocked`]).
    pub(super) landed_total: u64,
    pub(super) landing_n: usize,
}

// SAFETY: D3D12 objects (free-threaded) and host lists nothing records
// into; touched under the lock.
unsafe impl Send for Line {}

pub(super) static LINE: Mutex<Line> = Mutex::new(Line {
    line: Vec::new(),
    written: Vec::new(),
    lists: 0,
    target: 0,
    settling: false,
    poke: false,
    landed: Vec::new(),
    in_hand: std::collections::VecDeque::new(),
    landing: Vec::new(),
    landed_total: 0,
    landing_n: 0,
});
/// Told when a flight joins [`LINE`] or it is poked.
pub(super) static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Wakes [`late_helper`] for a line that moved (a flight or a signal put in).
/// With the relay on, the helper leaves its wait only for a poke (what
/// [`late_helper`] checks first; flights are the relay's then), so a wake
/// without one found it asleep again: the woken thread took a core and the
/// line's lock for nothing. `VICTORY_LATE_QUIET_WAKE=1`
/// (off by default, read once, live with `VICTORY_AB`) leaves those out; the
/// wakes that follow a poke are still sent where it is set.
pub(super) fn wake_late_helper() {
    if !(relay() && (crate::toggled_off!("VICTORY_LATE_QUIET_WAKE") || late_poke::on())) {
        LINE_MOVED.notify_one();
    }
}

pub(super) fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title may reuse a label as soon as its write wakes it. Retire that
/// prediction first, without holding the line's lock during publication.
pub(super) fn publish_relay_write(pending: &Mutex<Line>, publish: impl FnOnce()) {
    {
        let mut line = pending.lock().unwrap_or_else(|e| e.into_inner());
        let retired = line.in_hand.pop_front();
        debug_assert!(retired.is_some(), "each relay write has an unpublished prediction");
    }
    publish();
}

/// Who held the submission lock ([`LOCK_HELD`]'s kinds).
pub(super) const HOLD_SUBMIT: usize = 0;
pub(super) const HOLD_SYNC: usize = 1;
pub(super) const HOLD_VALUE: usize = 2;
pub(super) const HOLD_FENCE: usize = 3;
pub(super) const HOLD_OTHER: usize = 4;
pub(super) const HOLD_CARD_DONE: usize = 5;
pub(super) const HOLD_KINDS: usize = 6;

/// Holder spans overlap the owner's work spans; do not add their durations.
const HOLD_NAMES: [&str; HOLD_KINDS] = [
    "submission lock held: submission",
    "submission lock held: present/sync settle",
    "submission lock held: memory value settle",
    "submission lock held: fence settle",
    "submission lock held: other settle",
    "submission lock held: card-done helper",
];

/// Since the last frame-rate line, per kind of holder of the submission lock
/// (3 places each): times taken, microseconds held, and of those the
/// microseconds the holder stood waiting for landings or the card
/// (`relay_wait`, settles without the relay) with the lock in hand. A holder
/// that waits with it keeps every other submitter, present and fence wait
/// out for as long.
pub(super) static LOCK_HELD: [std::sync::atomic::AtomicU64; 3 * HOLD_KINDS] = [const { std::sync::atomic::AtomicU64::new(0) }; 3 * HOLD_KINDS];

thread_local! {
    /// Microseconds this thread waited for landings or the card since it
    /// took the submission lock (read when it lets go, [`Held`]).
    pub(super) static HELD_WAITING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The submission lock, held: counts what it is held for and how long
/// ([`LOCK_HELD`]), two clock reads a hold.
pub(super) struct Held<'a> {
    pub(super) guard: std::sync::MutexGuard<'a, u64>,
    pub(super) kind: usize,
    pub(super) since: std::time::Instant,
    flight_began: u64,
}

impl Host {
    /// Takes the submission lock for `kind` of holder.
    pub(super) fn hold(&self, kind: usize) -> Held<'_> {
        let guard = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        HELD_WAITING.with(|w| w.set(0));
        // VICTORY_SUBMIT_LOCK_FLIGHT=1: record actual slow holder intervals
        // in the release flight recorder for tail attribution. Off otherwise.
        let flight_began = if crate::asked_for!("VICTORY_SUBMIT_LOCK_FLIGHT") { crate::flight::span_begin() } else { 0 };
        Held { guard, kind, since: std::time::Instant::now(), flight_began }
    }
}

impl std::ops::Deref for Held<'_> {
    type Target = u64;
    fn deref(&self) -> &u64 {
        &self.guard
    }
}

impl std::ops::DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut u64 {
        &mut self.guard
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let us = self.since.elapsed().as_micros() as u64;
        let waited = HELD_WAITING.with(|w| w.replace(0)).min(us);
        let at = 3 * self.kind;
        LOCK_HELD[at].fetch_add(1, Ordering::Relaxed);
        LOCK_HELD[at + 1].fetch_add(us, Ordering::Relaxed);
        LOCK_HELD[at + 2].fetch_add(waited, Ordering::Relaxed);
        if self.flight_began != 0 && us >= 1_000 {
            crate::flight::span_end(HOLD_NAMES[self.kind], self.flight_began);
        }
    }
}

/// [`Held`]'s kind for a settle for reason `why` (one of the `WHY_` places).
pub(super) fn hold_kind(why: usize) -> usize {
    match why {
        WHY_SYNC => HOLD_SYNC,
        WHY_VALUE => HOLD_VALUE,
        WHY_FENCE => HOLD_FENCE,
        _ => HOLD_OTHER,
    }
}

/// With [`relay`]: whether a settle outside a submission waits for the
/// landings without the submission lock (`VICTORY_SETTLE_UNLOCKED=1`; off by
/// default; `VICTORY_AB` may name it).
///
/// What the lock protects at a settle: that no submission is half prepared
/// (its flight not yet in the line) when the settle looks at the line, so
/// that "everything given to the card before this call" is in it. The wait
/// itself needs no lock: with the relay [`Host::settle`] touches nothing the
/// lock guards (the thread that lands flights does the work and never takes
/// it). Held through the wait, the lock kept the submitting thread out for
/// as long as a present or a fence wait of the title stood for the card and
/// the landings (the submitting thread waited 12.6 ms a frame for it while
/// threads of the title waited 22.9 ms at presents, run fg1-1127-1703).
/// With the switch the lock is taken, the things in the line counted, and it
/// is let go before the wait, which is for those things only.
pub(super) fn settle_unlocked() -> bool {
    crate::asked_for!("VICTORY_SETTLE_UNLOCKED")
}

/// How many things were ever put in the line, as of now: those landed, those
/// being landed, those in the line ([`Line::landed_total`]).
pub(super) fn put_in_line(landed_total: u64, landing: usize, in_line: usize) -> u64 {
    landed_total + landing as u64 + in_line as u64
}

/// Why flights were settled ([`LATE_STATS`]' places from 2 on).
pub(super) const WHY_SYNC: usize = 2;
pub(super) const WHY_CARD_DONE: usize = 3;
pub(super) const WHY_VALUE: usize = 4;
pub(super) const WHY_STALE: usize = 5;
pub(super) const WHY_READ: usize = 6;
pub(super) const WHY_RUN: usize = 7;
pub(super) const WHY_MOST: usize = 8;
pub(super) const WHY_WRITES: usize = 9;
pub(super) const WHY_FENCE: usize = 10;

/// Since the last frame-rate line: submissions sent without a wait;
/// settles; settles by reason ([`WHY_SYNC`]..); flights settled;
/// microseconds settles waited for the card; value waits met by a flight's
/// bottom-of-pipe write; fence signals set behind flights.
/// Then: the settles for title memory read, by what read it (a buffer
/// copy, a fill of upload memory, a texture).
pub(super) static LATE_STATS: [std::sync::atomic::AtomicU64; 18] = [const { std::sync::atomic::AtomicU64::new(0) }; 18];

/// `VICTORY_WAIT_SPLIT=1`: stats only, read once. Splits the waits for
/// landings over title memory read or changed by whether the card had
/// already run every flight when the wait began (what is left is the relay
/// thread landing them) or flights were still on the card (the wait is the
/// card finishing them).
pub(super) fn wait_split() -> bool {
    crate::asked_for!("VICTORY_WAIT_SPLIT")
}

/// Since the last frame-rate line, for [`wait_split`]: waits begun after the
/// card had run every flight; their microseconds; waits begun with flights
/// still on the card; their microseconds; the sum over waits of the flights
/// in the line when the wait began.
pub(super) static WAIT_SPLIT: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the last frame-rate line: the microseconds settles waited for the
/// card, by why they settled (the `WHY_` places).
pub(super) static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] = [const { std::sync::atomic::AtomicU64::new(0) }; 11];


#[cfg(test)]
mod readback_hazard_tests {
    use super::*;

    fn queued(number: u64, ranges: Vec<(usize, usize)>) -> Late {
        Late::Run(Box::new(Flight {
            number, fence: number, lists: Vec::new(), order: Vec::new(),
            card: None, card_late: None, back: Vec::new(), own: Vec::new(),
            _xess_snapshots: Vec::new(), readback_ranges: ranges,
        }))
    }

    #[test]
    fn readback_destinations_survive_early_and_full_rebuild() {
        let compact_qword = readback_range(0x1000, [8, 1, 8]);
        let pitched = readback_range(0x2000, [8, 3, 32]);
        assert_eq!(compact_qword, (0x1000, 0x1008));
        assert_eq!(pitched, (0x2000, 0x2048));
        let mut written = Vec::new();
        // The normal enqueue path uses this same range iterator.
        join_ranges(&mut written, pending_write_ranges(&[], &[compact_qword]));
        assert!(touches(&written, 0x1000, 0x1008));
        assert!(!touches(&written, 0x1008, 0x1010));
        let future = vec![queued(2, vec![pitched]), queued(3, vec![(0x3000, 0x3008)])];
        // LAND_EARLY: the first flight's shadow work is done, but its
        // read-back and all future read-backs still owe CPU publication.
        assert_eq!(rebuild_written(&mut written, &future, vec![compact_qword]), 2);
        assert_eq!(written, vec![compact_qword, pitched, (0x3000, 0x3008)]);
        assert!(touches(&written, 0x2040, 0x2048));
        // Full landing of only the first flight cannot remove the future.
        assert_eq!(rebuild_written(&mut written, &future, Vec::new()), 2);
        assert_eq!(written, vec![pitched, (0x3000, 0x3008)]);
        assert!(!touches(&written, 0x1000, 0x1008));
        // A later flight overlapping the earlier one preserves the overlap.
        let same = vec![queued(4, vec![compact_qword])];
        rebuild_written(&mut written, &same, Vec::new());
        assert_eq!(written, vec![compact_qword]);
        rebuild_written(&mut written, &[], Vec::new());
        assert!(written.is_empty());
    }
}
