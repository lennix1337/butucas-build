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

/// The title memory a flight still owes: what its shaders were declared to
/// write, then its read backs' ranges, the gaps between their rows included.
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
    line: Vec<Late>,
    /// The title memory the flights' shaders and all read-backs may write
    /// (address, end), in order and joined.
    written: Vec<(usize, usize)>,
    /// Host lists in the flights.
    lists: usize,
    /// The value signalled on the host's fence behind the last flight.
    target: u64,
    /// A settle has taken the line and is not done: a signal still goes
    /// behind it.
    settling: bool,
    /// Something was settled away from a queue's own calls: the helper
    /// thread looks at what queues hold.
    poke: bool,
    /// Host lists of settled flights, reset and given back outside the
    /// submission lock ([`land`]: a settle may run under a caller's own
    /// locks).
    landed: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    /// With [`relay`]: the unpublished bottom-of-pipe writes taken out of
    /// `line`, for [`late_met`]. Each leaves before its value becomes visible.
    in_hand: std::collections::VecDeque<(usize, crate::queue::Written, usize)>,
    /// With [`card_steps`]: what the flights being landed write.
    landing: Vec<card_steps::Writer>,
    /// With [`relay`]: things (flights, writes, signals) landed so far, and
    /// the number taken out of `line` that are being landed now. Together
    /// with `line.len()` they say how many things were ever put in the line
    /// up to now, so that a settle can wait for exactly those
    /// ([`settle_now`] with [`settle_unlocked`]).
    landed_total: u64,
    landing_n: usize,
}

impl Line {
    pub(super) fn items(&self) -> &[Late] {
        &self.line
    }

    pub(super) fn in_hand(&self) -> &std::collections::VecDeque<(usize, crate::queue::Written, usize)> {
        &self.in_hand
    }

    pub(super) fn landing(&self) -> &[card_steps::Writer] {
        &self.landing
    }

    pub(super) fn written(&self) -> &[(usize, usize)] {
        &self.written
    }

    pub(super) fn lists(&self) -> usize {
        self.lists
    }

    pub(super) fn target(&self) -> u64 {
        self.target
    }

    pub(super) fn is_empty(&self) -> bool {
        self.line.is_empty()
    }

    pub(super) fn is_settling(&self) -> bool {
        self.settling
    }

    pub(super) fn has_flying_runs(&self) -> bool {
        self.settling || self.line.iter().any(|l| matches!(l, Late::Run(_)))
    }

    pub(super) fn flying_run_count(&self) -> usize {
        self.line.iter().filter(|l| matches!(l, Late::Run(_))).count()
    }

    pub(super) fn has_pending_signal(&self, fence: usize, value: u64) -> bool {
        self.line.iter().any(|l| matches!(l, Late::Signal(f, v) if f.addr() == fence && *v >= value))
    }

    pub(super) fn landed_total(&self) -> u64 {
        self.landed_total
    }

    #[cfg(test)]
    pub(super) fn landing_n(&self) -> usize {
        self.landing_n
    }

    pub(super) fn total_enqueued(&self) -> u64 {
        put_in_line(self.landed_total, self.landing_n, self.line.len())
    }

    pub(super) fn enqueue_flight(
        &mut self,
        flight: Flight,
        lists_added: usize,
        writes: Vec<(usize, crate::queue::Written, usize)>,
    ) -> bool {
        join_ranges(
            &mut self.written,
            pending_write_ranges(&flight.back, &flight.readback_ranges),
        );
        self.lists += lists_added;
        self.target = flight.fence;
        self.line.push(Late::Run(Box::new(flight)));
        tell_writes(&mut self.line, writes);
        self.lists >= late_most()
    }

    pub(super) fn enqueue_signal(&mut self, fence: usize, value: u64) -> bool {
        if self.line.is_empty() && !self.settling {
            return false;
        }
        self.line.push(Late::Signal(crate::fence::OwnedFence::retain(fence as crate::object::This), value));
        true
    }

    pub(super) fn take_poke(&mut self) -> bool {
        std::mem::take(&mut self.poke)
    }

    pub(super) fn set_poke(&mut self, poke: bool) {
        self.poke = poke;
    }

    pub(super) fn try_batch_poke(&mut self, min_landed: u64) -> bool {
        if self.poke || (self.landed.len() as u64) < min_landed {
            return false;
        }
        self.poke = true;
        true
    }

    pub(super) fn take_landed_to_recycle(&mut self, keep: usize) -> Vec<(Vec<crate::list::Detached>, Vec<usize>)> {
        let n = self.landed.len().saturating_sub(keep);
        self.landed.drain(..n).collect()
    }

    pub(super) fn extend_landed(&mut self, landed: impl IntoIterator<Item = (Vec<crate::list::Detached>, Vec<usize>)>) {
        self.landed.extend(landed);
    }

    pub(super) fn take_all_for_settle(&mut self) -> Option<Vec<Late>> {
        if self.line.is_empty() {
            self.settling = false;
            return None;
        }
        self.settling = true;
        self.written.clear();
        self.lists = 0;
        Some(std::mem::take(&mut self.line))
    }

    pub(super) fn take_ready_for_relay(&mut self, n: usize, track_card_steps: bool) -> Vec<Late> {
        self.settling = true;
        self.landing_n = n;
        let items: Vec<Late> = self.line.drain(..n).collect();
        self.in_hand = items
            .iter()
            .filter_map(|l| match l {
                Late::Write(at, what, bytes) => Some((*at, *what, *bytes)),
                _ => None,
            })
            .collect();
        if track_card_steps {
            self.landing = card_steps::writers(&items);
        }
        items
    }

    pub(super) fn pop_in_hand(&mut self) -> Option<(usize, crate::queue::Written, usize)> {
        self.in_hand.pop_front()
    }

    pub(super) fn publish_land_early(&mut self, owed: Vec<(usize, usize)>) {
        // (As at the end of the landing, from what is in the line now.)
        rebuild_written(&mut self.written, &self.line, owed);
        LAND_EARLY_OUT.store(true, Ordering::Relaxed);
    }

    pub(super) fn finish_relay_landing(&mut self, landed: Vec<(Vec<crate::list::Detached>, Vec<usize>)>) {
        self.landed_total += self.landing_n as u64;
        self.landing_n = 0;
        self.landed.extend(landed);
        self.in_hand.clear();
        self.landing.clear();
        // What is still in the air, from the flights that are.
        self.lists = rebuild_written(&mut self.written, &self.line, Vec::new());
        self.settling = false;
        // The landed lists are reset, and what queues hold looked at,
        // by the helper thread (they take locks a waiter may hold).
        self.poke = true;
    }

    #[cfg(test)]
    pub(super) fn new_for_test(
        in_hand: std::collections::VecDeque<(usize, crate::queue::Written, usize)>,
        line: Vec<Late>,
        settling: bool,
        landing_n: usize,
    ) -> Self {
        Self { in_hand, line, settling, landing_n, ..Self::default() }
    }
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

/// Flights of landed lists the helper lets pile up above [`bury_lag`]
/// before a send wakes it.
const POKE_SLACK: u64 = 4;

/// `VICTORY_LATE_POKE_BATCH=1` (off by default, read once, live with
/// `VICTORY_AB`; only with the relay): the wake that follows each send is
/// for the helper's list resets, and one flight's lists are recycled as
/// well with five as with one. With the switch a send pokes only when the
/// landed flights above the lag are [`POKE_SLACK`] or more, and not at all
/// when a poke is already waiting for the helper.
pub(super) fn poke_batch_on() -> bool {
    relay() && crate::toggled_off!("VICTORY_LATE_POKE_BATCH")
}

/// After a send: pokes the helper, as the switch says.
pub(super) fn poke_after_send() {
    if poke_batch_on() {
        let should_notify = line().try_batch_poke(bury_lag() + POKE_SLACK);
        if should_notify {
            LINE_MOVED.notify_one();
        }
        return;
    }
    line().set_poke(true);
    LINE_MOVED.notify_all();
}

/// Wakes [`late_helper`] for a line that moved (a flight or a signal put in).
/// With the relay on, the helper leaves its wait only for a poke (what
/// [`late_helper`] checks first; flights are the relay's then), so a wake
/// without one found it asleep again: the woken thread took a core and the
/// line's lock for nothing. `VICTORY_LATE_QUIET_WAKE=1`
/// (off by default, read once, live with `VICTORY_AB`) leaves those out; the
/// wakes that follow a poke are still sent where it is set.
pub(super) fn wake_late_helper() {
    if !(relay() && (crate::toggled_off!("VICTORY_LATE_QUIET_WAKE") || poke_batch_on())) {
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
        let retired = line.pop_in_hand();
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
    flight_began: crate::flight::Began,
}

impl Host {
    /// Takes the submission lock for `kind` of holder.
    pub(super) fn hold(&self, kind: usize) -> Held<'_> {
        let guard = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        HELD_WAITING.with(|w| w.set(0));
        // VICTORY_SUBMIT_LOCK_FLIGHT=1: record actual slow holder intervals
        // in the release flight recorder for tail attribution. Off otherwise.
        let flight_began = if crate::asked_for!("VICTORY_SUBMIT_LOCK_FLIGHT") { crate::flight::span_begin() } else { Default::default() };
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
        if self.flight_began.tsc != 0 && us >= 1_000 {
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
/// landings without the submission lock (`VICTORY_SETTLE_UNLOCKED`, on; `0`
/// holds it through the wait, as before; `VICTORY_AB` may name it).
///
/// What the lock protects at a settle: that no submission is half prepared
/// (its flight not yet in the line) when the settle looks at the line, so
/// that "everything given to the card before this call" is in it. The wait
/// itself needs no lock: with the relay [`Host::settle`] touches nothing the
/// lock guards (the thread that lands flights does the work and never takes
/// it). The lock is taken, the things in the line counted, and it is let go
/// before the wait, which is for those things only. What a caller has on
/// return is the same either way: all that was in the line when it called
/// has landed, and new submissions may follow at once.
///
/// Held through the wait, the lock kept the submitting thread out for as
/// long as the caller stood for the card. In the flight records of 20/12 a
/// list thread's [`settle_for_fence`] did that in 10 of 44 waits of 2 ms or
/// more for the lock, 128 ms of 550; 33 others were the texture bake's own
/// submission ([`Host::execute_sync_internal`]). It was off before that:
/// noise in lock1-1127-1716, where every holder of the lock was a submission.
pub(super) fn settle_unlocked() -> bool {
    crate::toggled!("VICTORY_SETTLE_UNLOCKED")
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
        // One row of 8 bytes, and three rows of 8 pitched 32.
        let compact_qword = (0x1000, 0x1008);
        let pitched = (0x2000, 0x2048);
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

    #[test]
    fn flight_line_lifecycle_and_poke_batching_in_process() {
        let mut line = Line::default();
        assert!(line.is_empty());
        assert!(!line.is_settling());
        assert!(!line.has_flying_runs());
        assert_eq!(line.total_enqueued(), 0);

        let f1 = Flight {
            number: 1,
            fence: 10,
            lists: Vec::new(),
            order: Vec::new(),
            card: None,
            card_late: None,
            back: Vec::new(),
            own: Vec::new(),
            _xess_snapshots: Vec::new(),
            readback_ranges: vec![(0x1000, 0x1020)],
        };
        let f2 = Flight {
            number: 2,
            fence: 20,
            lists: Vec::new(),
            order: Vec::new(),
            card: None,
            card_late: None,
            back: Vec::new(),
            own: Vec::new(),
            _xess_snapshots: Vec::new(),
            readback_ranges: vec![(0x2000, 0x2040)],
        };
        line.enqueue_flight(f1, 1, vec![(0x4000, crate::queue::Written::Value(7), 8)]);
        line.enqueue_flight(f2, 2, Vec::new());
        assert_eq!(line.target(), 20);
        assert_eq!(line.lists(), 3);
        assert_eq!(line.total_enqueued(), 3);
        assert_eq!(line.written(), &[(0x1000, 0x1020), (0x2000, 0x2040)]);

        // Take flight 1 + its trailing write for relay landing.
        let taken = line.take_ready_for_relay(2, false);
        assert_eq!(taken.len(), 2);
        assert!(line.is_settling());
        assert_eq!(line.landing_n(), 2);
        assert_eq!(line.in_hand().len(), 1);
        assert_eq!(line.total_enqueued(), 3);

        // Retire the unpublished write prediction, then finish landing.
        assert!(line.pop_in_hand().is_some());
        assert!(line.in_hand().is_empty());
        line.finish_relay_landing(vec![(Vec::new(), Vec::new())]);
        assert!(!line.is_settling());
        assert_eq!(line.landed_total(), 2);
        assert_eq!(line.landing_n(), 0);
        assert_eq!(line.lists(), 1);
        assert_eq!(line.written(), &[(0x2000, 0x2040)]);
        assert!(line.take_poke());
        assert!(!line.take_poke());

        // Poke batching waits until min_landed is reached.
        assert!(!line.try_batch_poke(3));
        line.extend_landed([(Vec::new(), Vec::new()), (Vec::new(), Vec::new())]);
        assert!(line.try_batch_poke(3));
        assert!(!line.try_batch_poke(3));
        assert!(line.take_poke());
    }
}
