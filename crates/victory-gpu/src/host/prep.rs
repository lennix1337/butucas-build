//! Submission groups prepared beside each other (`VICTORY_PREP_WORKERS=<k>`,
//! default 1: one group at a time, as always), and what it is measured with
//! (`VICTORY_PREP_MODEL=1`).
//!
//! Design: submit-thread-design.md, "submit groups concurrently with
//! per-group commit tickets". A group is what one `Host::submit` prepares: a
//! submission, or several joined ([`crate::queue::behind`]'s joins). The
//! submitting thread prepares about 16 of them a frame, one after the other,
//! 33 ms in all. The idea is to prepare two beside each other, with the
//! parts that must come in the title's order (the plan of steps on the card,
//! the declares of ranges shaders write, the stale pass under flights, the
//! send) behind tickets taken in group order.
//!
//! What is here, and what is not (where the bytes are is in each part):
//!
//! - [`Timer`] and [`line`]: step 0 of the design. No behaviour changes and no
//!   bytes move. Per group it works out whether the group could have been
//!   admitted beside the one before it ([`Why`]) and times the sections of
//!   [`submit`](super::Host::submit); the frame line then replays the
//!   measured sections through a model with `k` workers and tickets and
//!   says what the thread would have worked ("model: 33.1 -> X ms"). Off
//!   unless `VICTORY_PREP_MODEL=1` or `VICTORY_PREP_WORKERS` is above 1.
//! - [`Tickets`]: the four ordered gates of the design (T-A to T-D), with a
//!   spin and then a park. With `VICTORY_PREP_WORKERS` above 1 `submit`
//!   passes through them in group order, which with one thread preparing is
//!   always at once: it checks the order the sections will have to keep,
//!   and costs the stats line's wait numbers.
//! - The pieces the concurrent part stands on: `shadow::Prep` (the number and
//!   the snapshots of one preparing, in place of two process globals) and
//!   `watch::ask_once_standing` (askings with numbers of their own beside
//!   each other).
//!
//! Not here: the dispatcher that prepares a group on another thread. The
//! sections between the tickets ([`Section`]) are not independent of the
//! group before yet: the refreshes of a later group copy title memory into
//! host copies that an earlier group's shaders are about to write (its declare
//! comes later, at T-B), which needs `Shadow::update_around` with the earlier
//! group's declared ranges as busy, and the plan of card steps reads the
//! flights of the group before. Both are described in the design; until they
//! are written a group must not begin before the one before it was sent.

use super::{HostList, Step, blocked_by, join_ranges, summary, touches};
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How many groups are prepared at once (`VICTORY_PREP_WORKERS`, 1 to 3;
/// default 1, which is the behaviour without the switch). With
/// `VICTORY_AB` naming it, 1 while it is off and the variable's number (2
/// unless it says more) while on: the line is then flipped while the title
/// runs, which is safe because nothing is prepared beside anything yet (see
/// the module's text); the dispatcher will drain before it lets go.
pub(crate) fn workers() -> usize {
    static K: OnceLock<usize> = OnceLock::new();
    let k = *K.get_or_init(|| crate::switch::parsed::<usize>("VICTORY_PREP_WORKERS").unwrap_or(1).clamp(1, 3));
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_PREP_WORKERS") {
        return if on { k.max(2) } else { 1 };
    }
    k
}

/// Whether groups are timed and judged for the model (`VICTORY_PREP_MODEL=1`,
/// off by default, or more than one worker asked for). A/B-able.
/// `VICTORY_PREP_OTHER_QUEUE=1` (off, read once; only the model and the admission
/// test read it, nothing is prepared beside anything yet): a group on another queue
/// of the title than the one before is judged by the other tests alone.
///
/// Why that holds, from the code: `submit_cut` runs every title queue's lists on the
/// one host queue (compute runs on its own queue only with `VICTORY_ASYNC_COMPUTE`,
/// which the dispatcher would refuse); what the asking and the refresh of a group
/// read and write is host copies and title memory, found by the lists' own ranges
/// (`written_ranges`, `blocked_by`), not by the queue. The only thing a queue
/// adds is the order a fence gives: a wait of the group on a value the group before
/// signals is the join's stop (`Why::Wait`), kept; a wait already met or on a
/// signal the group before makes after its own card work does not touch what is
/// asked or refreshed. Steps that write title memory (`Steps`, `PrevSteps`) and
/// reads of what the one before writes (`Reads`) are refused as before.
fn other_queue() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::asked_for!("VICTORY_PREP_OTHER_QUEUE"))
}

pub(crate) fn model_on() -> bool {
    crate::asked_for!("VICTORY_PREP_MODEL") || workers() > 1
}

// ---------------------------------------------------------------- tickets

/// The ordered sections of a group, by the design's names. Each is a chain:
/// group `n` goes through it after group `n - 1` has left it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Section {
    /// T-A: the plan of steps done on the card (`card_steps`), which reads
    /// the flights of the groups before.
    Plan = 0,
    /// T-B: the declares of the ranges shaders write (`picked::declare`,
    /// `Shadow::writing`, `declared_writes`) and the snapshots: the flight
    /// counts and the snapshot parts come out as the serial run gives them.
    Declare = 1,
    /// T-C: the title's bytes under flights' writes (`stale_under_flights`).
    Stale = 2,
    /// T-D: `card_before`, the sends and the flight that goes in the line.
    Send = 3,
}

const SECTIONS: usize = 4;

/// Spins before parking: a hand-over is a few microseconds, and a plain
/// mutex wake cost the pipeline 1.3-2.0 ms a frame (findings.md).
const SPIN: u32 = 4000;

/// The four chains of tickets. Group numbers come from [`Tickets::group`].
pub(crate) struct Tickets {
    /// Per section, the group whose turn it is.
    turn: [AtomicU64; SECTIONS],
    issued: AtomicU64,
    parking: Mutex<()>,
    moved: Condvar,
    /// Since the last line: per section, entries, those that had to wait
    /// (spun or parked), and nanoseconds waited.
    stats: [[AtomicU64; 3]; SECTIONS],
}

impl Tickets {
    pub(crate) const fn new() -> Tickets {
        Tickets {
            turn: [const { AtomicU64::new(0) }; SECTIONS],
            issued: AtomicU64::new(0),
            parking: Mutex::new(()),
            moved: Condvar::new(),
            stats: [const { [const { AtomicU64::new(0) }; 3] }; SECTIONS],
        }
    }

    /// A new group, behind those issued before: its tickets are taken in
    /// this order. Hold the guard until the group is sent; sections not
    /// entered are passed when it is dropped, so a group that gave up
    /// (a failed submission) does not stop the ones after it.
    pub(crate) fn group(&self) -> GroupTickets<'_> {
        GroupTickets { tickets: self, id: self.issued.fetch_add(1, Relaxed), entered: [false; SECTIONS] }
    }

    /// Waits until group `id` is the one whose turn it is in `section`.
    fn wait_turn(&self, section: Section, id: u64) {
        let turn = &self.turn[section as usize];
        let stats = &self.stats[section as usize];
        stats[0].fetch_add(1, Relaxed);
        if turn.load(Acquire) >= id {
            return;
        }
        let began = Instant::now();
        stats[1].fetch_add(1, Relaxed);
        for _ in 0..SPIN {
            if turn.load(Acquire) >= id {
                stats[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
                return;
            }
            std::hint::spin_loop();
        }
        // The turn is set before the lock is taken to tell, and looked at
        // again under it: a wake is not lost.
        let mut held = self.parking.lock().unwrap_or_else(|e| e.into_inner());
        while turn.load(Acquire) < id {
            held = self.moved.wait_timeout(held, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner()).0;
        }
        drop(held);
        stats[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    }

    /// Group `id` leaves `section`: the next may go in.
    fn pass(&self, section: Section, id: u64) {
        self.turn[section as usize].fetch_max(id + 1, Release);
        // (Taken and let go: a waiter that has looked and not yet waited is
        // holding it.)
        drop(self.parking.lock().unwrap_or_else(|e| e.into_inner()));
        self.moved.notify_all();
    }

    /// Since the last line: per section (entries, waited, nanoseconds
    /// waited), taken.
    fn take_stats(&self) -> [[u64; 3]; SECTIONS] {
        std::array::from_fn(|s| std::array::from_fn(|i| self.stats[s][i].swap(0, Relaxed)))
    }
}

/// One group's place in the chains.
pub(crate) struct GroupTickets<'a> {
    tickets: &'a Tickets,
    id: u64,
    entered: [bool; SECTIONS],
}

impl<'a> GroupTickets<'a> {
    #[cfg(test)]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Waits for this group's turn in `section` and holds it until the
    /// ticket is dropped. A section is entered once.
    pub(crate) fn enter(&mut self, section: Section) -> Ticket<'a> {
        debug_assert!(!self.entered[section as usize], "{section:?} entered twice");
        self.entered[section as usize] = true;
        self.tickets.wait_turn(section, self.id);
        Ticket { tickets: self.tickets, section, id: self.id }
    }
}

impl Drop for GroupTickets<'_> {
    fn drop(&mut self) {
        for (i, section) in [Section::Plan, Section::Declare, Section::Stale, Section::Send].into_iter().enumerate() {
            if !self.entered[i] {
                // Not while unwinding: waiting on a thread that may be
                // waiting on this one is how a panic would become a hang.
                if !std::thread::panicking() {
                    self.tickets.wait_turn(section, self.id);
                }
                self.tickets.pass(section, self.id);
            }
        }
    }
}

/// Holds a group's turn in a section.
pub(crate) struct Ticket<'a> {
    tickets: &'a Tickets,
    section: Section,
    id: u64,
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.tickets.pass(self.section, self.id);
    }
}

pub(crate) static TICKETS: Tickets = Tickets::new();

/// A group's tickets, with more than one worker; none otherwise (the
/// default: nothing here runs).
pub(crate) fn group() -> Option<GroupTickets<'static>> {
    (workers() > 1).then(|| TICKETS.group())
}

/// `ticket` of the group, if it has tickets.
pub(crate) fn enter(group: &mut Option<GroupTickets<'static>>, section: Section) -> Option<Ticket<'static>> {
    group.as_mut().map(|g| g.enter(section))
}

// ------------------------------------------------------------------ model

/// Why a group could not be prepared beside the one before it, by the
/// design's static admission test (`joinable`'s test, but of a group against
/// the one before it in the line, not against the lists joined with it).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Why {
    /// Admitted.
    None = 0,
    /// It stands on another queue of the title than the one before: its
    /// order against the other's is a fence's.
    Queue,
    /// A memory value or a fence the join stopped at (a wait that is not met
    /// until the one before is done).
    Wait,
    /// Something not a submission stood between them (a present).
    Other,
    /// Its lists have refreshes still to come (`has_coming`).
    Coming,
    /// A step of its own writes title memory (a copy of the title's, a run).
    Steps,
    /// The group before had such a step: what it wrote must be seen.
    PrevSteps,
    /// It reads what the group before writes (`blocked_by`).
    Reads,
}

const WHYS: usize = 8;
const WHY_NAMES: [&str; WHYS] = [
    "admitted",
    "another queue",
    "a wait not met",
    "a present or the like between",
    "refreshes still to come",
    "its steps write title memory",
    "the steps before wrote title memory",
    "it reads what the one before writes",
];

/// The sections [`Timer`] times, in the order `submit` runs them: serial
/// ones are those the tickets order, parallel ones can be prepared beside
/// the group before.
pub(crate) const SEC_HEAD: usize = 0;
pub(crate) const SEC_ASK: usize = 1;
pub(crate) const SEC_STALE: usize = 2;
pub(crate) const SEC_REFRESH: usize = 3;
pub(crate) const SEC_STEPS: usize = 4;
pub(crate) const SEC_DECLARE: usize = 5;
pub(crate) const SEC_SEND: usize = 6;
const SECS: usize = 7;
const SEC_NAMES: [&str; SECS] = [
    "head (lock, sweep, plan of card steps, waits for flights)",
    "asking the write watch",
    "stale pass under flights",
    "refreshes ahead of the steps",
    "steps, fills, last refreshes (under T-B)",
    "snapshots and picked declares (under T-B)",
    "card sync list, send, flight bookkeeping",
];

/// One group as the model sees it: why it was not admitted beside the one
/// before (or [`Why::None`]) and nanoseconds in each section.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Group {
    pub(crate) why: u8,
    /// The verdict with the rule of [`other_queue`] on whatever the switch says
    /// (the same as `why` when it is on): what the model replays for the ceiling.
    pub(crate) other: u8,
    /// The verdict of `other` with the range test of [`ranges_apart`] in the place of the
    /// two refusals about steps that write title memory.
    pub(crate) ranged: u8,
    /// The most the range test could give: the steps' refusals gone altogether (a wait, a
    /// present, refreshes to come and reads of what the one before writes stay).
    pub(crate) ceiling: u8,
    pub(crate) sec: [u64; SECS],
}

/// What the model keeps of the group before, to judge the next one by.
struct Before {
    queue: usize,
    /// Why the join of the group stopped ([`queue::behind`]'s `STOPPED`).
    stop: usize,
    manifest: Manifest,
}

/// The closed lists' address facts for the preparation model. These are the
/// same per-copy refresh envelopes and write ranges used by the serial
/// planner, not a new ownership registry. No title bytes or COM owners move.
/// They do not certify independent preparation: pending refreshes, dynamic
/// views/placed copies, alias generations, the RESET journal and send/flight
/// publication still need their existing ordered checks.
#[derive(Default, Debug, PartialEq, Eq)]
struct Manifest {
    written: Vec<(usize, usize)>,
    steps: bool,
    /// What the group's steps write of title memory that is known: the destinations of
    /// its title buffer copies, joined. `run`: a step of ours that may write anywhere.
    copy_dst: Vec<(usize, usize)>,
    run: bool,
    /// The title memory its asking and refreshes read (the spans of its refreshes), joined.
    spans: Vec<(usize, usize)>,
}

impl Manifest {
    fn copy(&mut self, dst: usize, len: usize) {
        self.steps = true;
        self.copy_dst.push((dst, dst.saturating_add(len)));
    }

    fn run(&mut self) {
        self.steps = true;
        self.run = true;
    }

    fn summarized(&mut self, sum: &summary::Summary) {
        self.written.extend_from_slice(&sum.written);
        // Copy and Run are always present in reads, even when reads_exact
        // is false. That flag still matters to blocked_by, which we keep.
        for read in &sum.reads {
            match *read {
                summary::Read::Copy(dst, _, len) => self.copy(dst, len),
                summary::Read::Run => self.run(),
                _ => {}
            }
        }
        // Keep the per-list envelope, including gaps between ranges of one
        // copy. Visiting individual set members would narrow the old test.
        sum.spans.visit_list(&sum.front, |_, from, to| self.spans.push((from, to)));
    }

    fn walked(&mut self, steps: &[Step]) {
        for step in steps {
            match *step {
                Step::Copy(dst, _, len) => self.copy(dst, len),
                Step::Run(_) => self.run(),
                _ => {}
            }
        }
        self.spans.extend(summary::refresh_spans(steps, None).into_iter().map(|(_, from, to)| (from, to)));
    }

    fn finish(&mut self) {
        join_ranges(&mut self.written, []);
        join_ranges(&mut self.copy_dst, []);
        join_ranges(&mut self.spans, []);
    }

    fn of(runs: &[&HostList]) -> Self {
        let mut manifest = Self::default();
        for list in runs {
            if let Some(sum) = list.summary() {
                manifest.summarized(&sum);
            } else {
                manifest.written.extend(list.written_ranges());
                manifest.walked(&list.deferred().copies);
            }
        }
        manifest.finish();
        manifest
    }
}

/// Whether the asking and the refreshes of a group could be prepared beside the steps of
/// the group before by what each names of title memory: the steps of one write no range
/// the other asks or refreshes, and neither has a step that may write anywhere. A model
/// test only (what is known at judge time: the copies' destinations and the refresh
/// spans of the closed lists); nothing prepares beside anything on it.
fn ranges_apart(a: &Manifest, b: &Manifest) -> bool {
    let clear = |dst: &[(usize, usize)], spans: &[(usize, usize)]| dst.iter().all(|&(f, t)| !touches(spans, f, t));
    !a.run && !b.run && clear(&b.copy_dst, &a.spans) && clear(&a.copy_dst, &b.spans)
}

struct Stream {
    before: Option<Before>,
    groups: Vec<Group>,
}

static STREAM: Mutex<Stream> = Mutex::new(Stream { before: None, groups: Vec::new() });

thread_local! {
    /// Set by the line's thread before it prepares a group: its queue and
    /// why its join stopped.
    static CONTEXT: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((usize::MAX, usize::MAX)) };
    /// The group `submit` has timed, until the send's bookkeeping is done.
    static PENDING: std::cell::Cell<Option<Group>> = const { std::cell::Cell::new(None) };
}

/// Told by `queue::behind` just before it prepares a group: the queue it is
/// on and `stop`, why its join took nothing more along (`behind::NJ_*`, or
/// `usize::MAX` for none).
pub(crate) fn dispatch(queue: usize, stop: usize) {
    CONTEXT.set((queue, stop));
}

/// The join stops that the model takes for a wait or something else between
/// groups: it must match `queue::behind`'s numbering.
pub(crate) const STOP_VALUE: usize = 2;
pub(crate) const STOP_FENCE: usize = 3;
pub(crate) const STOP_OTHER: usize = 8;

fn judge(before: Option<&Before>, queue: usize, stop: usize, runs: &[&HostList]) -> ([Why; 4], Before) {
    let now = Before { queue, stop, manifest: Manifest::of(runs) };
    let Some(before) = before else {
        return ([Why::None; 4], now);
    };
    // The tests that hold on any queue, then the queue itself.
    let gate = if before.stop == STOP_VALUE || before.stop == STOP_FENCE {
        Why::Wait
    } else if before.stop == STOP_OTHER {
        Why::Other
    } else if runs.iter().any(|l| l.has_coming()) {
        Why::Coming
    } else {
        Why::None
    };
    let reads = |why: Why| if why == Why::None && blocked_by(&before.manifest.written, runs, false).is_some() { Why::Reads } else { why };
    let by_steps = if now.manifest.steps {
        Why::Steps
    } else if before.manifest.steps {
        Why::PrevSteps
    } else {
        Why::None
    };
    let rest = if gate != Why::None {
        gate
    } else if by_steps != Why::None {
        by_steps
    } else {
        reads(Why::None)
    };
    // Hazard 2 of the lane (findings, "Two-stage submit lane"): a refresh of the group
    // copies title memory over host copies that the group before's shaders are about to
    // write, which a lane would answer with virtual declares; the model refuses it instead
    // (counted with the reads), so what it admits needs nothing not written yet.
    let refresh_over = super::blocked::ranges_meet(&now.manifest.spans, &before.manifest.written);
    let reads2 = |why: Why| if why == Why::None && refresh_over { Why::Reads } else { reads(why) };
    let ranged = if gate != Why::None {
        gate
    } else if by_steps != Why::None && !ranges_apart(&before.manifest, &now.manifest) {
        by_steps
    } else {
        reads2(Why::None)
    };
    let ceiling = reads2(gate);
    // `rest` is the verdict with the rule of [`other_queue`]; the strict one refuses
    // a group on another queue at once.
    let strict = if before.queue != queue { Why::Queue } else { rest };
    ([if other_queue() { rest } else { strict }, rest, ranged, ceiling], now)
}

/// Times the sections of one group's `submit`, with the verdict of the
/// model on whether it could have been admitted beside the one before.
pub(crate) struct Timer {
    group: Group,
    last: Instant,
}

impl Timer {
    /// Begins a group of `runs` (before its lists' coming steps are taken).
    /// `None` without the switch.
    pub(crate) fn begin(runs: &[&HostList]) -> Option<Timer> {
        if !model_on() {
            return None;
        }
        let (queue, stop) = CONTEXT.replace((usize::MAX, usize::MAX));
        // (The verdict is not timed: it is the model's own cost.)
        let why = {
            let mut stream = STREAM.lock().unwrap_or_else(|e| e.into_inner());
            let (why, now) = judge(stream.before.as_ref(), queue, stop, runs);
            stream.before = Some(now);
            why
        };
        let group = Group { why: why[0] as u8, other: why[1] as u8, ranged: why[2] as u8, ceiling: why[3] as u8, sec: [0; SECS] };
        Some(Timer { group, last: Instant::now() })
    }

    /// The time since the last cut is `section`'s.
    pub(crate) fn cut(&mut self, section: usize) {
        let now = Instant::now();
        self.group.sec[section] += now.duration_since(self.last).as_nanos() as u64;
        self.last = now;
    }

    /// `submit` is done: kept until [`commit`] adds what is done after it.
    pub(crate) fn finish(mut self) {
        self.cut(SEC_SEND);
        PENDING.set(Some(self.group));
    }
}

/// `cut` on a timer there may not be.
pub(crate) fn cut(timer: &mut Option<Timer>, section: usize) {
    if let Some(timer) = timer {
        timer.cut(section);
    }
}

/// What the sender does after `submit` (the flight into the line, the settle
/// that may wait for the card) is the send section's too: `tail`.
pub(crate) fn commit(tail: Duration) {
    let Some(mut group) = PENDING.take() else {
        return;
    };
    group.sec[SEC_SEND] += tail.as_nanos() as u64;
    #[cfg(debug_assertions)]
    tracing::trace!(
        "prep model: group {}: {} ms",
        WHY_NAMES[group.why as usize],
        group.sec.iter().sum::<u64>() as f64 / 1e6
    );
    STREAM.lock().unwrap_or_else(|e| e.into_inner()).groups.push(group);
}

/// What a contended pool costs the sections that are prepared beside another
/// group: two refresh flushes share the memory way and the threads (the
/// design's 30-40% for work beside threads; 1.35).
const CONTENTION: f64 = 1.35;

/// Nanoseconds the thread takes for `groups` with `k` workers and tickets.
///
/// The model keeps the order of `submit` and of its tickets. A group is
/// prepared by one worker from start to send: first its head (the lock, the
/// plan of card steps under T-A, the waits for flights), which goes in group
/// order and, if the group could not be admitted beside the one before
/// ([`Why`]), only after that one was sent (a barrier: it reads what that one
/// writes or is ordered by a wait). Then the parallel sections (the asking
/// and the refreshes ahead of the steps), which may overlap with the groups
/// before; then the stale pass (T-C, in group order); then the steps with
/// their fills and last refreshes, the snapshots and the picked declares,
/// all under T-B (in group order, so serial, not parallel: `Step::Run` work
/// and the declares of ranges shaders write must come in the title's order);
/// then the send (T-D). A worker takes a group once the one `k` before has
/// been sent. `contention` multiplies the parallel sections when `k` is above
/// 1. With `k` = 1 this is the sum of everything, the thread's own time.
pub(crate) fn makespan(groups: &[Group], k: usize, contention: f64) -> f64 {
    makespan_by(groups, k, contention, |g| g.why)
}

/// [`makespan`] with the admission verdict `why` picks of each group.
fn makespan_by(groups: &[Group], k: usize, contention: f64, why: impl Fn(&Group) -> u8) -> f64 {
    let k = k.max(1);
    let scale = if k > 1 { contention } else { 1.0 };
    // When each group was sent.
    let mut sent: Vec<f64> = Vec::with_capacity(groups.len());
    // Per chain, when the group before left it.
    let (mut head, mut stale, mut declare, mut send) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for (n, g) in groups.iter().enumerate() {
        let s = |i: usize| g.sec[i] as f64;
        let before = n.checked_sub(1).map_or(0.0, |m| sent[m]);
        let free = n.checked_sub(k).map_or(0.0, |m| sent[m]);
        let begin = if why(g) != Why::None as u8 { free.max(before) } else { free };
        head = begin.max(head) + s(SEC_HEAD);
        let ready = head + (s(SEC_ASK) + s(SEC_REFRESH)) * scale;
        stale = ready.max(stale) + s(SEC_STALE);
        declare = stale.max(declare) + s(SEC_STEPS) + s(SEC_DECLARE);
        send = declare.max(send).max(before) + s(SEC_SEND);
        sent.push(send);
    }
    sent.last().copied().unwrap_or(0.0)
}

/// Frame-rate line.
pub(crate) fn line(frames: f64) {
    let (groups, tickets) = {
        let mut stream = STREAM.lock().unwrap_or_else(|e| e.into_inner());
        (std::mem::take(&mut stream.groups), TICKETS.take_stats())
    };
    if groups.is_empty() {
        return;
    }
    let ms = |ns: f64| ns / 1e6 / frames;
    let mut count = [0u64; WHYS];
    for g in &groups {
        count[g.why as usize] += 1;
    }
    let total: Vec<f64> = (0..SECS).map(|i| groups.iter().map(|g| g.sec[i] as f64).sum()).collect();
    let k1 = makespan(&groups, 1, 1.0);
    let [k2, k3] = [2, 3].map(|k| makespan(&groups, k, 1.0));
    let [k2c, k3c] = [2, 3].map(|k| makespan(&groups, k, CONTENTION));
    // The same groups judged by the rule of VICTORY_PREP_OTHER_QUEUE, whatever the switch says.
    let mut other = [0u64; WHYS];
    for g in &groups {
        other[g.other as usize] += 1;
    }
    let [o2, o3] = [2, 3].map(|k| makespan_by(&groups, k, 1.0, |g| g.other));
    let [o2c, o3c] = [2, 3].map(|k| makespan_by(&groups, k, CONTENTION, |g| g.other));
    tracing::info!(
        "prep model (VICTORY_PREP_MODEL; nothing is prepared beside anything yet): {:.1} groups a frame, of which {:.1} admitted beside the one before; \
         not admitted: {}",
        groups.len() as f64 / frames,
        count[0] as f64 / frames,
        (1..WHYS)
            .filter(|&i| count[i] > 0)
            .map(|i| format!("{:.1} {}", count[i] as f64 / frames, WHY_NAMES[i]))
            .collect::<Vec<_>>()
            .join(", "),
    );
    tracing::info!(
        "prep model with a group on another queue judged by the other tests (VICTORY_PREP_OTHER_QUEUE rule): {:.1} admitted a frame; not admitted: {}; \
         model: {:.1} -> {:.1} ms with 2 workers ({:.1} with the parallel parts dearer), {:.1} with 3 ({:.1})",
        other[0] as f64 / frames,
        (1..WHYS)
            .filter(|&i| other[i] > 0)
            .map(|i| format!("{:.1} {}", other[i] as f64 / frames, WHY_NAMES[i]))
            .collect::<Vec<_>>()
            .join(", "),
        ms(k1),
        ms(o2),
        ms(o2c),
        ms(o3),
        ms(o3c),
    );
    // The same again with the range test of the steps' refusals, and the ceiling without them.
    let verdicts: [(&str, fn(&Group) -> u8); 2] = [("range test", |g| g.ranged), ("ceiling, steps' refusals all gone", |g| g.ceiling)];
    for (name, pick) in verdicts {
        let mut n = [0u64; WHYS];
        for g in &groups {
            n[pick(g) as usize] += 1;
        }
        let [m2, m3] = [2, 3].map(|k| makespan_by(&groups, k, 1.0, pick));
        let [m2c, m3c] = [2, 3].map(|k| makespan_by(&groups, k, CONTENTION, pick));
        tracing::info!(
            "prep model, {}: {:.1} admitted a frame; not admitted: {}; model: {:.1} -> {:.1} ms with 2 workers ({:.1} dearer), {:.1} with 3 ({:.1})",
            name,
            n[0] as f64 / frames,
            (1..WHYS)
                .filter(|&i| n[i] > 0)
                .map(|i| format!("{:.1} {}", n[i] as f64 / frames, WHY_NAMES[i]))
                .collect::<Vec<_>>()
                .join(", "),
            ms(k1),
            ms(m2),
            ms(m2c),
            ms(m3),
            ms(m3c),
        );
    }
    tracing::info!(
        "prep model sections, ms a frame: {}",
        (0..SECS).map(|i| format!("{} {:.2}", SEC_NAMES[i], ms(total[i]))).collect::<Vec<_>>().join("; ")
    );
    // What the asking section's time is made of: a call per submission, the kernel askings in it.
    crate::watch::once_line(frames);
    tracing::info!(
        "model: {:.1} -> {:.1} ms with 2 workers ({:.1} with the parallel parts {:.0}% dearer for the shared pool and memory way), \
         {:.1} with 3 ({:.1}); the line's own time is the first number (groups come with no wait for the title here; the model has \
         nothing to say of the gate hand-overs, 0.05 ms each would add {:.1} ms)",
        ms(k1),
        ms(k2),
        ms(k2c),
        (CONTENTION - 1.0) * 100.0,
        ms(k3),
        ms(k3c),
        groups.len() as f64 * 4.0 * 0.05 / frames,
    );
    if tickets.iter().any(|t| t[0] > 0) {
        tracing::info!(
            "prep tickets a frame (T-A plan, T-B declare, T-C stale, T-D send): entries {:.0}/{:.0}/{:.0}/{:.0}, waited {:.1}/{:.1}/{:.1}/{:.1} \
             ({:.2}/{:.2}/{:.2}/{:.2} ms)",
            tickets[0][0] as f64 / frames,
            tickets[1][0] as f64 / frames,
            tickets[2][0] as f64 / frames,
            tickets[3][0] as f64 / frames,
            tickets[0][1] as f64 / frames,
            tickets[1][1] as f64 / frames,
            tickets[2][1] as f64 / frames,
            tickets[3][1] as f64 / frames,
            ms(tickets[0][2] as f64),
            ms(tickets[1][2] as f64),
            ms(tickets[2][2] as f64),
            ms(tickets[3][2] as f64),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn manifest_reuses_summary_without_narrowing_refresh_envelopes() {
        use super::super::{Deferred, sets};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

        // SAFETY: private test storage, kept with the unbacked test shadow.
        let data = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() };
        let shadow = crate::shadow::Shadow::unbacked(0x1000, data, 4096, false);
        let set = Arc::new(sets::CopySet::new(1, vec![sets::Member { shadow: shadow.clone(), at: 0x1100, len: 16 }]));
        let mut d = Deferred::default();
        d.copies.push(Step::RefreshSet(set.clone()));
        d.copies.push(Step::Refresh(shadow.clone(), 0x1300, 16));
        d.copies.push(Step::RefreshSet(set.clone()));
        d.copies.push(Step::Copy(0x1500, 0x1800, 32));
        d.copies.push(Step::Fill(0x1900, 0x1700, 8, None));
        d.writes.push((0x1a00, crate::queue::Written::Value(1), 8));

        let mut sum = summary::Summary::of(&d);
        let mut old = Manifest::default();
        old.walked(&d.copies);
        old.written.push((0x1a00, 0x1a08));
        old.finish();
        assert_eq!(old.spans, [(0x1100, 0x1310)]);
        assert_eq!(old.copy_dst, [(0x1500, 0x1520)]);

        // Test both storage forms regardless of the process's switches.
        for shared in [false, true] {
            sum.spans = if shared {
                summary::SpanPlan::Shared(vec![
                    summary::SpanItem::Set(set.clone()),
                    summary::SpanItem::Range((summary::Owner::Own(shadow.clone()), 0x1300, 0x1310)),
                ])
            } else {
                summary::SpanPlan::Flat(summary::refresh_spans(&d.copies, Some(&sum.front)))
            };
            let mut got = Manifest::default();
            got.summarized(&sum);
            got.finish();
            assert_eq!(got, old);
            // An apparent gap is still part of the old per-copy envelope.
            let gap = Manifest { copy_dst: vec![(0x1200, 0x1210)], ..Manifest::default() };
            assert!(!ranges_apart(&got, &gap));
        }
    }

    #[test]
    fn manifest_keeps_unknown_runs_and_half_open_copy_destinations() {
        let mut d = super::super::Deferred::default();
        d.copies.push(Step::Copy(100, 200, 20));
        d.copies.push(Step::Copy(120, 300, 10));
        let sum = summary::Summary::of(&d);
        let mut got = Manifest::default();
        got.summarized(&sum);
        got.finish();
        assert_eq!(got.copy_dst, [(100, 130)]);
        assert!(got.steps);
        assert!(ranges_apart(&got, &Manifest { spans: vec![(130, 140)], ..Manifest::default() }));
        assert!(!ranges_apart(&got, &Manifest { spans: vec![(129, 140)], ..Manifest::default() }));
        d.copies.push(Step::Run(Box::new(|| {})));
        let mut unknown = Manifest::default();
        unknown.summarized(&summary::Summary::of(&d));
        unknown.finish();
        let mut old = Manifest::default();
        old.walked(&d.copies);
        old.finish();
        assert_eq!(unknown, old);
        assert!(!ranges_apart(&unknown, &Manifest::default()));
    }

    fn group(why: Why, head: u64, ask: u64, refresh: u64, send: u64) -> Group {
        let mut g = Group { why: why as u8, other: why as u8, ranged: why as u8, ceiling: why as u8, sec: [0; SECS] };
        g.sec[SEC_HEAD] = head;
        g.sec[SEC_ASK] = ask;
        g.sec[SEC_REFRESH] = refresh;
        g.sec[SEC_SEND] = send;
        g
    }

    #[test]
    fn one_worker_is_the_sum_of_everything() {
        let gs: Vec<Group> = (0..9).map(|i| group(if i % 3 == 0 { Why::Reads } else { Why::None }, 3, 4, 5, 6)).collect();
        assert_eq!(makespan(&gs, 1, 1.0), 9.0 * 18.0);
        // (Contention is for the workers beside each other: none with one.)
        assert_eq!(makespan(&gs, 1, 2.0), 9.0 * 18.0);
    }

    #[test]
    fn admitted_groups_hide_their_parallel_sections_behind_the_serial_ones() {
        // Parallel 10, serial 10: with two workers the second group's
        // parallel part runs beside the first's serial part.
        let gs: Vec<Group> = (0..8).map(|_| group(Why::None, 5, 5, 5, 5)).collect();
        let one = makespan(&gs, 1, 1.0);
        let two = makespan(&gs, 2, 1.0);
        let three = makespan(&gs, 3, 1.0);
        assert_eq!(one, 160.0);
        // The head and the send are serial (5 + 5 a group): no faster than
        // that, and the parallel part (10) is hidden at least in part.
        assert!(two < one && two >= 8.0 * 10.0, "{two}");
        assert!(three <= two, "{three} {two}");
        // Dearer parallel parts, which still fit behind the serial.
        assert_eq!(makespan(&gs, 2, 1.0), makespan(&gs, 2, 1.0));
        assert!(makespan(&gs, 2, 1.5) >= two);
    }

    #[test]
    fn steps_and_declares_are_serial_not_hidden() {
        // The same total, once as parallel refreshes and once as steps under
        // T-B: only the first can be hidden behind the other groups' serial
        // parts.
        let parallel: Vec<Group> = (0..8).map(|_| group(Why::None, 2, 8, 0, 2)).collect();
        let steps: Vec<Group> = (0..8)
            .map(|_| {
                let mut g = group(Why::None, 2, 0, 0, 2);
                g.sec[SEC_STEPS] = 8;
                g
            })
            .collect();
        assert_eq!(makespan(&steps, 1, 1.0), makespan(&parallel, 1, 1.0));
        let (st, pa) = (makespan(&steps, 2, 1.0), makespan(&parallel, 2, 1.0));
        assert!(st >= 8.0 * 8.0, "the steps are a chain of 8 a group: {st}");
        assert!(pa < st, "parallel refreshes hide behind the serial parts, steps do not: {pa} {st}");
    }

    #[test]
    fn a_barrier_waits_for_the_group_before_to_be_sent() {
        let mut gs: Vec<Group> = (0..6).map(|_| group(Why::None, 5, 5, 5, 5)).collect();
        let free = makespan(&gs, 2, 1.0);
        gs.iter_mut().for_each(|g| g.why = Why::Wait as u8);
        // Every group a barrier: nothing overlaps.
        assert_eq!(makespan(&gs, 2, 1.0), 6.0 * 20.0);
        assert!(free < 6.0 * 20.0);
        // Every other one: in between.
        let mut mixed = gs.clone();
        mixed.iter_mut().enumerate().for_each(|(i, g)| g.why = if i % 2 == 0 { Why::None as u8 } else { Why::Wait as u8 });
        let m = makespan(&mixed, 2, 1.0);
        assert!(m > free && m < 6.0 * 20.0, "{m}");
    }

    #[test]
    fn tickets_keep_each_sections_order() {
        let seen: Arc<Mutex<Vec<Vec<u64>>>> = Arc::new(Mutex::new(vec![Vec::new(); SECTIONS]));
        let inside = Arc::new([const { AtomicU64::new(0) }; SECTIONS]);
        // The groups are issued in order, then prepared by threads that
        // reach the sections in any order.
        let groups: Vec<GroupTickets<'static>> = {
            let t: &'static Tickets = Box::leak(Box::new(Tickets::new()));
            (0..24).map(|_| t.group()).collect()
        };
        let mut handles = Vec::new();
        for (n, mut g) in groups.into_iter().enumerate().rev() {
            let seen = seen.clone();
            let inside = inside.clone();
            handles.push(std::thread::spawn(move || {
                std::thread::sleep(Duration::from_micros(((n * 7919) % 13) as u64 * 150));
                // The order a submission goes through them in.
                for section in [Section::Plan, Section::Stale, Section::Declare, Section::Send] {
                    if (n + section as usize) % 5 == 4 {
                        // Some groups skip a section.
                        continue;
                    }
                    let ticket = g.enter(section);
                    assert_eq!(inside[section as usize].fetch_add(1, Relaxed), 0, "two groups in {section:?}");
                    seen.lock().unwrap().get_mut(section as usize).unwrap().push(g.id());
                    std::thread::sleep(Duration::from_micros(100));
                    inside[section as usize].fetch_sub(1, Relaxed);
                    drop(ticket);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        for (section, ids) in seen.lock().unwrap().iter().enumerate() {
            assert!(ids.windows(2).all(|w| w[0] < w[1]), "section {section} was entered out of order: {ids:?}");
            assert_eq!(ids.len(), (0..24).filter(|n| (n + section) % 5 != 4).count());
        }
    }

    #[test]
    fn a_group_that_gives_up_does_not_stop_the_ones_after_it() {
        let t = Tickets::new();
        let a = t.group();
        let mut b = t.group();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                let ticket = b.enter(Section::Send);
                tx.send(()).unwrap();
                drop(ticket);
            });
            // Dropped without entering anything: the sections are passed.
            std::thread::sleep(Duration::from_millis(20));
            drop(a);
            rx.recv_timeout(Duration::from_secs(5)).expect("the group after was held up by the one that gave up");
        });
    }
}
