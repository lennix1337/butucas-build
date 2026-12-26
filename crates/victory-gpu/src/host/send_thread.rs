//! `VICTORY_SEND_THREAD=1` (step 5a; the recording on the thread is not
//! built: any other value is off). A submission sent ahead (`Host::submit`
//! with `late`) used to end, on the submitting thread (the one named
//! victory-submit in queue/behind.rs), with ExecuteCommandLists of its
//! lists, the Signal of its fence value, `awake::sent`, the timeline stamp
//! and `Host::card_sent`. With the switch the thread hands that tail to one
//! thread of ours, `victory-send`, and goes on to prepare the next
//! submission. The inline path calls the same [`Job::run`], so the old
//! behaviour is this code.
//!
//! Where the bytes are: none move here. By the time a job exists
//! `send::take` has frozen what the submission reads, and the lists are
//! closed. The thread only puts them on the card's queue.
//!
//! The order rules, which keep the card seeing what it saw before:
//!
//! 1. `send::take` has already frozen the submission's bytes when the job is
//!    handed over; nothing about the job reads title memory.
//! 2. The fence value is reserved by the submitting thread (`*submitted` was
//!    already incremented) and the `Flight` goes into `line()` from the
//!    submitting thread, as before, before the next submission looks at it.
//!    The value is not completed until this thread signals it, and every
//!    wait and every landing goes by completion, so no "sent" flag is kept.
//! 3. Everything that puts lists on the host queue from the submitting
//!    thread afterwards must come after this thread's jobs: `Host::card_before`
//!    calls [`wait_idle`] immediately before it executes its sync list. The
//!    other paths settle first, and a settle waits for the fences, which
//!    only this thread signals.
//! 4. The thread always signals: every job's fence value is signalled,
//!    whatever happened before it (an empty list, a panic, an error), so
//!    nothing that waits for a flight can wait for good.
//!
//! The thread never takes the queue-order lock, the submission lock or the
//! line lock: the submitting thread waits for it in [`wait_idle`] while it
//! holds the queue-order lock in `card_before`.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

use super::*;

/// Whether submissions sent ahead are sent by [`hand_over`]'s thread
/// (`VICTORY_SEND_THREAD=1`, only with `late()`). Any other value is off: the
/// recording on the thread (5b) is not built. Read once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| late() && std::env::var("VICTORY_SEND_THREAD").as_deref() == Ok("1"))
}

/// `VICTORY_RECORD_BEHIND=1` (off by default; in diagnostics builds it is
/// live through `VICTORY_AB`): the D3D12 recording of a submission's own lists
/// (the steps' list, the preludes, the compare) and the constant slots of its
/// steps are done by the send thread, at the start of the job and in the order
/// the submitting thread would have done them, not by the submitting thread.
/// What decides stays on the submitting thread (which steps, which states,
/// which ranges, every read of title memory); only the commands and the
/// descriptor writes that follow from those decisions are queued as [`Work`].
///
/// Where the bytes are: they move as before. The lists are closed by the job
/// right before ExecuteCommandLists, so the card sees the same lists in the
/// same order.
///
/// Holds only for a submission sent ahead by the send thread, with the relay's
/// own copy queue (`VICTORY_RELAY_COPY=1`: no fetch is put on the host queue
/// behind a flight) and no compute queue; in diagnostics builds also with no
/// per-command timing, device-removed notes, compare of uploads or card-time
/// stamps, which record into these lists from the submitting thread.
pub(super) fn behind() -> bool {
    if !on() || !relay_copy() || async_compute::tracking() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    {
        crate::asked_for!("VICTORY_RECORD_BEHIND") && !timing() && !dred_any() && !upcheck::on() && !card_time::on()
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        crate::asked_for!("VICTORY_RECORD_BEHIND")
    }
}

/// `VICTORY_SENDS_BEHIND=1` (off by default, live with `VICTORY_AB`; only with
/// [`behind`]): the list that brings the copies in the card's memory up to date
/// is recorded and put on the queue by the send thread too, at the start of the
/// submission's job. The bytes are taken by the submitting thread as before
/// (`send::take`), so later writes do not reach them; what is recorded names
/// only that memory and the copies, both held until the submission landed.
///
/// What it takes off the submitting thread (p2-1129-1404, 33 ms a frame): the
/// copies and hash passes recorded (6 % of it), and the wait for the job before
/// (`wait_idle`), which with [`behind`] includes that job's own recording.
pub(super) fn sends_behind() -> bool {
    crate::toggled_off!("VICTORY_SENDS_BEHIND")
}

/// `VICTORY_CARD_BEHIND=1` (off by default, live with `VICTORY_AB`; only with
/// [`behind`] and [`sends_behind`]): what is done for copies in the card's
/// memory once a submission is prepared (`Host::card_before`: the bytes taken
/// out of the CPU sides, the sends, the compare) is done by the send thread, at
/// the end of the work before the job's lists ([`Tail`]), and the submitting
/// thread goes on to prepare the next submission.
///
/// Where the bytes are: they make the same hops (title memory, CPU side, the
/// submission's send memory, card); the second hop is made by this thread and
/// may be made while the next submission's refreshes put newer title bytes in
/// the same CPU side. A take then sends bytes of the title's that are newer than
/// the submission, as a refresh a moment later would have had; the refresh notes
/// what it put in behind it, so the next submission sends it whole. What the
/// dirty lists held is taken by the submitting thread, with no refresh of its
/// under way, so no note is taken for bytes not in yet. Bytes our own steps put
/// in title memory (a title buffer copy done on the CPU) must not reach an
/// earlier submission: those steps wait for the takes before them
/// ([`wait_taken`]).
///
/// The flight goes into the line from the submitting thread as before, with a
/// place for its card plan, which this thread fills before it signals the
/// flight's fence; every reader of the plan comes after that signal.
pub(super) fn card_behind() -> bool {
    sends_behind() && crate::toggled_off!("VICTORY_CARD_BEHIND")
}

/// What is left of a submission's preparing ([`card_behind`]): runs on the send
/// thread behind [`Job::with_before`]'s work; says what list goes to the queue
/// behind the job's lists.
pub(super) struct Tail(Box<dyn FnOnce(&Host) -> Option<ID3D12CommandList> + 'static>);

// SAFETY: as for `Work`: it owns all it touches.
unsafe impl Send for Tail {}

impl Tail {
    pub(super) fn new(f: impl FnOnce(&Host) -> Option<ID3D12CommandList> + 'static) -> Tail {
        Tail(Box::new(f))
    }
}

thread_local! {
    /// This is the send thread.
    static HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this is the send thread.
pub(super) fn here() -> bool {
    HERE.get()
}

/// Jobs whose tails are done ([`wait_taken`]).
static TAKEN: AtomicU64 = AtomicU64::new(0);
/// Jobs handed over with a tail.
static TAILS: AtomicU64 = AtomicU64::new(0);
/// Waits in [`wait_taken`] that found a tail to wait for, nanoseconds of them,
/// nanoseconds of the tails.
static TAIL_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Returns once the tails of every job handed over have run: what they take of
/// the CPU sides is taken. At once on the send thread and without tails.
pub(super) fn wait_taken() {
    wait_taken_at(0);
}

/// [`TAIL_SITES`], by what waits: a step, the look under flights, a submission
/// that prepares its card copies itself.
static TAIL_SITES: [[AtomicU64; 2]; 3] = [const { [const { AtomicU64::new(0) }; 2] }; 3];

pub(super) fn wait_taken_at(site: usize) {
    wait_taken_upto(TAILS.load(Ordering::Acquire), site);
}

/// [`wait_taken_at`] for the tails up to the one numbered `tails` (the
/// numbers [`tail_takes`] gives: the first tail is 1): the tails run in order,
/// so the takes of the others behind it are not waited for
/// ([`super::placed_wait`]).
pub(super) fn wait_taken_upto(tails: u64, site: usize) {
    let tails = tails.min(TAILS.load(Ordering::Acquire));
    if TAKEN.load(Ordering::Acquire) >= tails || here() {
        return;
    }
    let began = Instant::now();
    while TAKEN.load(Ordering::Acquire) < tails && began.elapsed().as_micros() < 50 {
        std::hint::spin_loop();
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    while TAKEN.load(Ordering::Acquire) < tails && state.handed != state.done {
        state = IDLE.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    drop(state);
    let ns = began.elapsed().as_nanos() as u64;
    TAIL_STATS[0].fetch_add(1, Ordering::Relaxed);
    TAIL_STATS[1].fetch_add(ns, Ordering::Relaxed);
    TAIL_SITES[site][0].fetch_add(1, Ordering::Relaxed);
    TAIL_SITES[site][1].fetch_add(ns, Ordering::Relaxed);
}

/// `VICTORY_PLACED_BEHIND=1` (off by default, live with `VICTORY_AB`; only with
/// [`card_behind`]): a submission with copies done at their place in its lists
/// ([`super::place`]) has its copies in the card's memory prepared by the send
/// thread too. Without it such a submission did that on the submitting thread,
/// after a wait for the tails before it; with some 26 such copies a frame in
/// some ten groups nearly every group did (`card_before` was 10 % of that
/// thread's CPU in p10-1129-2144, and `VICTORY_CARD_BEHIND` did nothing).
///
/// What the order needs: the references take the bytes of such a copy behind
/// the take of the submission's own sends ([`PlacedBehind::put`], at the same
/// place in the tail as before in `Host::submit`), and before the next
/// submission compares title memory with them under the flights' writes, which
/// waits for it ([`wait_placed`]). Both sides of the landing come behind the
/// fence, which is signalled behind the tail.
pub(super) fn placed_behind() -> bool {
    crate::toggled_off!("VICTORY_PLACED_BEHIND")
}

thread_local! {
    /// This thread runs a tail that has not said that its takes are done.
    static IN_TAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What the references get when they are.
    static PUT: std::cell::RefCell<Option<PlacedBehind>> = const { std::cell::RefCell::new(None) };
}

/// For the tail that runs on this thread.
pub(super) fn put_when_taken(placed: Option<PlacedBehind>) {
    PUT.set(placed);
}

/// The tail that runs on this thread, if one does, has taken what it takes of
/// the CPU sides (`Host::card_before`, behind its takes): those who wait for it
/// ([`wait_taken`]) need not wait for the recording that follows.
pub(super) fn took() {
    if !IN_TAIL.replace(false) {
        return;
    }
    if let Some(placed) = PUT.take() {
        placed.put();
    }
    TAKEN.fetch_add(1, Ordering::Release);
    drop(STATE.lock().unwrap_or_else(|e| e.into_inner()));
    IDLE.notify_all();
}

/// The title memory (address, end; joined) whose bytes the tails not run yet
/// take of the CPU sides, by the tails' numbers.
static TAKES: Mutex<VecDeque<(u64, Vec<(usize, usize)>)>> = Mutex::new(VecDeque::new());

/// The tail about to be handed over (by the thread that prepares, with the
/// submission lock) takes these.
pub(super) fn tail_takes(ranges: Vec<(usize, usize)>) {
    let mut takes = TAKES.lock().unwrap_or_else(|e| e.into_inner());
    let taken = TAKEN.load(Ordering::Acquire);
    while takes.front().is_some_and(|t| t.0 <= taken) {
        takes.pop_front();
    }
    takes.push_back((TAILS.load(Ordering::Acquire) + 1, ranges));
}

/// Whether a tail not run yet takes bytes of `[from, to)`, there or at another
/// address of the same pages.
pub(super) fn takes_pending(from: usize, to: usize) -> bool {
    let mut takes = TAKES.lock().unwrap_or_else(|e| e.into_inner());
    let taken = TAKEN.load(Ordering::Acquire);
    while takes.front().is_some_and(|t| t.0 <= taken) {
        takes.pop_front();
    }
    let hit = |from: usize, to: usize| takes.iter().any(|t| super::touches(&t.1, from, to));
    !takes.is_empty()
        && (hit(from, to)
            || crate::watch::elsewhere_of(from, to - from).iter().any(|(_, others)| others.iter().any(|&at| hit(at, at + 0x1_0000))))
}

/// A step of ours is about to write `[from, to)` of title memory: what an
/// earlier submission's tail takes of it is taken first ([`card_behind`]); with
/// [`placed_behind`] only a tail that does take of it is waited for (a tail
/// takes what was noted before it was handed over, and nothing else).
pub(super) fn wait_taken_of(from: usize, to: usize) {
    if !placed_behind() || takes_pending(from, to) {
        wait_taken();
    }
}

/// Tails handed over that still have bytes to put in references.
static PLACED: AtomicU64 = AtomicU64::new(0);

/// What copies done in lists put in the references of their destinations, until
/// the send thread has ([`placed_behind`]).
pub(super) struct PlacedBehind(Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, Vec<u8>)>, u64);

impl PlacedBehind {
    pub(super) fn new(placed: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, Vec<u8>)>) -> PlacedBehind {
        PLACED.fetch_add(1, Ordering::AcqRel);
        // (The number of the tail this goes with, as `tail_takes` numbers it: the
        // caller holds the submission lock until the tail is handed over.)
        let tail = TAILS.load(Ordering::Acquire) + 1;
        super::placed_wait::add(tail, &placed);
        PlacedBehind(placed, tail)
    }

    /// The submission's sends are taken: the references take the bytes.
    pub(super) fn put(self) {
        for (shadow, at, bytes) in &self.0 {
            shadow.placed_copy(*at, bytes);
        }
    }
}

impl Drop for PlacedBehind {
    // (With a tail that panicked too: a waiter must not wait for good.)
    fn drop(&mut self) {
        super::placed_wait::remove(self.1);
        PLACED.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether a tail handed over has bytes left to put in references.
pub(super) fn placed_pending() -> bool {
    PLACED.load(Ordering::Acquire) > 0
}

/// Returns once no tail handed over has bytes left to put in references.
pub(super) fn wait_placed() {
    if PLACED.load(Ordering::Acquire) > 0 {
        wait_taken_at(1);
    }
}

/// A piece of work the send thread does at the start of a job: recording
/// into a list that it closes, or writing descriptors the job's lists read.
/// It owns everything it touches (clones of COM objects, plain numbers) and
/// reads no title memory.
pub(super) struct Work(Box<dyn FnOnce(&Host) + 'static>);

// SAFETY: D3D12 objects are free-threaded; a list is recorded by one thread
// at a time, and the thread that queued the work does not touch what the
// work records into until the job has run (the lists wait in the job).
unsafe impl Send for Work {}

/// Work that is done now, or left to the send thread ([`behind`]).
pub(super) struct Later {
    behind: bool,
    work: Vec<Work>,
}

impl Later {
    pub(super) fn new(behind: bool) -> Later {
        Later { behind, work: Vec::new() }
    }

    /// Whether work given to [`Later::then`] is left to the send thread.
    pub(super) fn is_behind(&self) -> bool {
        self.behind
    }

    /// Does `f` now, or queues it behind the work queued before it.
    pub(super) fn then(&mut self, host: &Host, f: impl FnOnce(&Host) + 'static) {
        if self.behind {
            self.work.push(Work(Box::new(f)));
        } else {
            f(host);
        }
    }

    /// Queues `f` behind the work queued before it; only for a `Later` that
    /// [`is_behind`](Later::is_behind).
    pub(super) fn push(&mut self, f: impl FnOnce(&Host) + 'static) {
        debug_assert!(self.behind);
        self.work.push(Work(Box::new(f)));
    }

    /// Does the work queued so far, in order.
    pub(super) fn run(&mut self, host: &Host) {
        for work in self.take() {
            (work.0)(host);
        }
    }

    /// The work queued so far, in order, for the job.
    pub(super) fn take(&mut self) -> Vec<Work> {
        std::mem::take(&mut self.work)
    }
}

/// The tail of a submission sent ahead: its closed lists and the fence value
/// to signal behind them.
pub(super) struct Job {
    /// The lists in the order they go to the queue.
    lists: Vec<Option<ID3D12CommandList>>,
    /// The places in `lists` where another ExecuteCommandLists call begins,
    /// after the first (`cuts` in `Host::submit`).
    cuts: Vec<usize>,
    /// The value signalled behind the lists.
    fence: u64,
    /// The pieces' copy fence value the lists have to be behind (`VICTORY_PIECES`; 0: none).
    pieces: u64,
    /// Work to do first, in order ([`Later`]); empty without
    /// `VICTORY_RECORD_BEHIND`.
    before: Vec<Work>,
    /// Then this ([`card_behind`]), and where in `lists` the list it makes goes.
    tail: Option<(Tail, usize)>,
    /// The card plan's number of the submission, 0 when it has none; only
    /// used to check the order the jobs come in.
    sent_as: u64,
    /// Set once the fence value was signalled, so a panic after that does
    /// not signal it a second time.
    signalled: bool,
    /// Native BVH receipts of the exact direct command lists. Rescue never
    /// issues their private signal; async compute needs its own join proof.
    receipts: Option<Box<QualificationReceipts>>,
    rt_tops: Option<Box<crate::rt::TopExecution>>,
    rt_order: bool,
    /// With `VICTORY_ASYNC_COMPUTE`, for a submission with a part on the
    /// compute queue or waits for one: the calls to the queues in place of
    /// the one call and signal below (empty: as before), and how far they got.
    ops: Vec<async_compute::Op>,
    at: usize,
    /// Ticks before sending, the stamp place and whether it is a compute
    /// queue's title submission (the arguments of `crate::timeline::sent`).
    timeline: Option<(u64, Option<usize>, bool)>,
}

// Keep the normal queue item compact: no heap allocation when both
// qualification paths are disabled, and no new lock on the normal send path.
#[derive(Default)]
struct QualificationReceipts {
    rt_posts: Vec<std::sync::Arc<crate::rt::PostBuild>>,
    packed_draws: Vec<packed_draw_proof::Receipt>,
    workload: workload_receipt::Batch,
    #[cfg(feature = "diagnostics")]
    decal_captures: Vec<std::sync::Arc<crate::draw::decal_capture::Snapshot>>,
}

// SAFETY: closed lists of free-threaded D3D12 objects; nothing records into them again.
unsafe impl Send for Job {}

impl Job {
    /// A job for `lists` (cut where `cuts` say), to be followed by `fence`.
    pub(super) fn new(lists: Vec<Option<ID3D12CommandList>>, cuts: Vec<usize>, fence: u64, sent_as: u64) -> Job {
        Job {
            lists,
            cuts,
            fence,
            pieces: 0,
            before: Vec::new(),
            tail: None,
            sent_as,
            signalled: false,
            receipts: None,
            rt_tops: None,
            rt_order: false,
            ops: Vec::new(),
            at: 0,
            timeline: None,
        }
    }

    /// Work that comes before the lists go to the queue.
    pub(super) fn with_before(mut self, before: Vec<Work>) -> Job {
        self.before = before;
        self
    }

    /// [`Job::pieces`].
    pub(super) fn with_pieces(mut self, value: u64) -> Job {
        self.pieces = value;
        self
    }

    /// [`Job::tail`].
    pub(super) fn with_tail(mut self, tail: Option<(Tail, usize)>) -> Job {
        self.tail = tail;
        self
    }

    /// The submission goes to the queues by `ops` ([`async_compute::flight`]).
    pub(super) fn with_ops(mut self, ops: Vec<async_compute::Op>) -> Job {
        self.ops = ops;
        self
    }

    pub(super) fn with_rt_posts(mut self, posts: Vec<std::sync::Arc<crate::rt::PostBuild>>) -> Job {
        if !posts.is_empty() {
            self.receipts.get_or_insert_with(Default::default).rt_posts = posts;
        }
        self
    }

    pub(super) fn with_rt_tops(mut self, tops: Option<crate::rt::TopExecution>, ordered: bool) -> Job {
        self.rt_tops = tops.map(Box::new);
        self.rt_order = ordered;
        self
    }

    #[cfg(feature = "diagnostics")]
    pub(super) fn with_decal_captures(mut self, captures: Vec<std::sync::Arc<crate::draw::decal_capture::Snapshot>>) -> Job {
        if !captures.is_empty() {
            self.receipts.get_or_insert_with(Default::default).decal_captures = captures;
        }
        self
    }

    pub(super) fn with_packed_draws(mut self, draws: Vec<packed_draw_proof::Receipt>) -> Job {
        if !draws.is_empty() {
            self.receipts.get_or_insert_with(Default::default).packed_draws = draws;
        }
        self
    }

    pub(super) fn with_workload(mut self, workload: workload_receipt::Batch) -> Job {
        if workload_receipt::enabled() || workload.has_warp() { self.receipts.get_or_insert_with(Default::default).workload = workload; }
        self
    }

    /// Notes what the timeline and the flight recorder record when the lists are sent.
    pub(super) fn timed(mut self, ticks: u64, stamp: Option<usize>, compute: bool) -> Job {
        self.timeline = Some((ticks, stamp, compute));
        self
    }

    /// Sends the lists, signals the fence, and notes it, in the order
    /// `Host::submit` always did. The signal's result is returned; the
    /// caller fails the run on an error, after the bookkeeping it owes.
    pub(super) fn run(&mut self, host: &Host) -> windows::core::Result<()> {
        if let Some((_, Some(slot), _)) = self.timeline {
            crate::flight::note_started(slot);
        }
        // The recording and the descriptors the lists need, in the order
        // they were queued. A panic here is the job's panic: the fence value
        // is signalled by the caller's rescue, as for any other.
        if !self.before.is_empty() {
            let began = Instant::now();
            let n = self.before.len() as u64;
            for work in std::mem::take(&mut self.before) {
                (work.0)(host);
            }
            STATS[5].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
            STATS[6].fetch_add(n, Ordering::Relaxed);
        }
        if let Some((tail, at)) = self.tail.take() {
            let began = Instant::now();
            // (Said even if it panics: a waiter must not wait for good.)
            struct Said;
            impl Drop for Said {
                fn drop(&mut self) {
                    took();
                }
            }
            IN_TAIL.set(true);
            let said = Said;
            let check = (tail.0)(host);
            drop(said);
            if let Some(check) = check {
                let at = at.min(self.lists.len());
                self.lists.insert(at, Some(check));
            }
            TAIL_STATS[2].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        super::pieces_queue::behind(&host.queue, self.pieces);
        if !self.ops.is_empty()
            && let Some(queue) = async_compute::compute_queue()
        {
            super::pieces_queue::behind(&queue, self.pieces);
        }
        let signal = if self.ops.is_empty() {
            // New buffers of the lists, enqueued to be made resident
            // (`VICTORY_RESIDENT_ASYNC`): the queue waits for them first.
            paged_before(&host.queue, &HOST_PAGED);
            // SAFETY: closed lists; the fence is ours.
            unsafe {
                let _call = crate::freeze::call("ExecuteCommandLists (the send thread)", 0);
                let mut from = 0;
                for to in self.cuts.iter().copied().chain([self.lists.len()]) {
                    if let Some(receipts) = &self.receipts {
                        packed_draw_proof::reserve(&receipts.packed_draws, &self.lists[from..to], &host.fence, self.fence);
                    }
                    if let Some(tops) = &mut self.rt_tops { tops.prepare(&self.lists[from..to]); }
                    let workload_start = workload_receipt::begin();
                    host.queue.ExecuteCommandLists(&self.lists[from..to]);
                    if let Some(receipts) = &mut self.receipts {
                        workload_receipt::submitted(&mut receipts.workload, &self.lists[from..to], workload_start, self.fence, host);
                    }
                    if let Some(receipts) = &self.receipts {
                        packed_draw_proof::executed(&receipts.packed_draws, &self.lists[from..to], &host.fence, self.fence);
                    }
                    from = to;
                }
                if let Some(receipts) = &self.receipts {
                    if receipts.workload.remaining() { workload_receipt::gap("unmatched-title-list", self.fence); }
                    crate::rt::issue_post_builds(&host.device, &host.queue, &receipts.rt_posts);
                    #[cfg(feature = "diagnostics")]
                    for capture in &receipts.decal_captures { capture.issue(&host.queue, self.fence); }
                }
                if let Some(tops) = &mut self.rt_tops { tops.issue(&host.device, &host.queue); }
                host.queue.Signal(&host.fence, self.fence)
            }
        } else {
            // (The signals are in the calls; the retire queue makes the
            // fence's value for a submission with a compute part.)
            // The async route is not certified here. Quarantine its potential
            // writes to a sampled query before either queue can execute it.
            if let Some(receipts) = &self.receipts {
                packed_draw_proof::unsupported(&receipts.packed_draws);
            }
            let workload = if workload_receipt::async_link::enabled() {
                if let Some(receipts) = &mut self.receipts {
                    Some(workload_receipt::async_link::Job::new(&mut receipts.workload, self.fence, self.at))
                } else {
                    workload_receipt::gap("async-missing-batch", self.fence);
                    None
                }
            } else {
                workload_receipt::gap("async-compute-unsupported", self.fence);
                None
            };
            async_compute::run(&self.ops, &mut self.at, &self.lists, host, workload, self.rt_tops.as_deref_mut(), self.rt_order);
            Ok(())
        };
        if signal.is_err() && let Some(receipts) = &self.receipts {
            for post in &receipts.rt_posts { post.revoke(); }
        }
        self.signalled = true;
        if self.ops.is_empty() {
            workload_receipt::normal_signal(host, self.fence, signal.is_ok());
            if let Some(receipts) = &self.receipts { receipts.workload.warp_signalled(self.fence, signal.is_ok()); }
            // A panic rescue does not enter this normal-success path.
            if signal.is_ok() && let Some(receipts) = &self.receipts {
                packed_draw_proof::signalled(&receipts.packed_draws, &host.fence, self.fence, &host.device);
            }
            // For the freeze catcher's look at the queues.
            SIGNALLED_ON_QUEUE.fetch_max(self.fence, std::sync::atomic::Ordering::Release);
        }
        awake::sent(&host.device);
        if let Some((ticks, stamp, compute)) = self.timeline {
            crate::timeline::sent(ticks, self.fence, stamp, compute);
        }
        host.card_sent();
        signal
    }
}

/// `VICTORY_PRESENT_BEHIND=1` (off by default, live with `VICTORY_AB`; only with
/// `VICTORY_SEND_THREAD=1`): the swap chain's `Present` is called by the send
/// thread, queued behind the jobs handed over before it (the present's copy is
/// one of them), and the submitting thread goes on at once; it used to wait
/// there for the jobs before it (`wait_idle`) and then for the call itself.
///
/// Where the bytes are: none move; only who makes the call.
///
/// What holds it together: (1) the queue is first in, first out, so the call
/// runs after the copy's ExecuteCommandLists, as before; (2) the next present
/// does not ask the swap chain for its back buffer ([`wait_presented`]) until
/// the call before it has run, so the index it reads is the one after that
/// Present; (3) the resize and the end of the swap chain wait the same way
/// (`present_planes_with`, `drop_presenter`); (4) the title is not let go
/// earlier than before: the line's count of presents in the air stays up until
/// the call has run (`crate::queue::hold_present`), so `VICTORY_SUBMIT_FRAMES`
/// still bounds the frames in flight. Present failures are logged with their
/// frame and route. Not with frame generation or Reflex marks (the caller checks).
pub(super) fn present_behind() -> bool {
    on() && crate::toggled_off!("VICTORY_PRESENT_BEHIND")
}

/// Presents queued with [`queue_present`], and presents that ran.
static PRESENT_QUEUED: AtomicU64 = AtomicU64::new(0);
static PRESENT_RAN: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds the submitting thread waited in [`wait_presented`], the waits.
static PRESENT_WAIT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Queues the swap chain's Present behind the jobs handed over so far. Inside
/// the line's present job the line's count of presents stays up until the call
/// has run. `false` when it could not be queued (nothing was changed: the
/// caller presents itself).
pub(super) fn queue_present(swap_chain: IDXGISwapChain3, frame: u64) -> bool {
    let held = crate::queue::hold_present();
    let deadline = crate::frame::present_deadline();
    PRESENT_QUEUED.fetch_add(1, Ordering::AcqRel);
    let queued = hand_call(move |_| {
        // Said even if Present panics: a waiter must not wait for good.
        struct Ran(bool);
        impl Drop for Ran {
            fn drop(&mut self) {
                PRESENT_RAN.fetch_add(1, Ordering::Release);
                drop(STATE.lock().unwrap_or_else(|e| e.into_inner()));
                IDLE.notify_all();
                if self.0 {
                    crate::queue::release_present();
                }
            }
        }
        let _ran = Ran(held);
        let _showing = crate::timeline::span("the host's Present (the send thread)");
        // `VICTORY_PRESENT_DEADLINE`: held to the frame's tick here, on this thread.
        crate::frame::hold_present(deadline, Some(&card_done));
        // Timed from here: the hold above is ours and up to a tick long on purpose,
        // and inside the call's clock it was listed as a slow driver call (the
        // freeze lines of floor-ctl2 name "Present (the send thread) 20.3 ms"), which
        // hid the calls that were slow in the driver.
        let _call = crate::freeze::call("Present (the send thread)", 0);
        // SAFETY: our swap chain, held by this clone; only this thread calls Present
        // while the submitting thread waits for it in `wait_presented` before it
        // touches the buffers, and its copy is on the queue before this call.
        super::present::note_present_result(frame, "send_thread", unsafe { swap_chain.Present(super::present::present_interval(), DXGI_PRESENT(0)) });
    });
    if !queued {
        PRESENT_QUEUED.fetch_sub(1, Ordering::AcqRel);
        if held {
            crate::queue::unhold_present();
        }
    }
    queued
}

/// The frame pacer's hand-over (`pace_thread.rs`), queued where [`queue_present`] would queue the
/// Present: behind the composite on the queue, and the line's present stays counted until then, so
/// the title is let go at the same moment with the pacer as without. `false` when it could not be
/// queued (`hand` is dropped unrun: the caller does it).
pub(super) fn queue_paced(hand: impl FnOnce() + 'static) -> bool {
    let held = crate::queue::hold_present();
    let queued = hand_call(move |_| {
        struct Released(bool);
        impl Drop for Released {
            fn drop(&mut self) {
                if self.0 {
                    crate::queue::release_present();
                }
            }
        }
        let _released = Released(held);
        hand();
    });
    if !queued && held {
        crate::queue::unhold_present();
    }
    queued
}

/// `VICTORY_PRESENT_DEADLINE`: waits, for at most `limit`, until the card has run
/// what this thread queued before now (a fence of ours signalled on the host's
/// queue, which orders it after every list executed so far), so the Present that
/// follows flips at once and the flip lands at the tick. `true` if the card is
/// done. On the send thread only (the fence and its event are this thread's);
/// the title's threads are not held.
fn card_done(limit: std::time::Duration) -> bool {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    thread_local! {
        static GATE: std::cell::RefCell<Option<(windows::Win32::Graphics::Direct3D12::ID3D12Fence, HANDLE, u64)>> = const { std::cell::RefCell::new(None) };
    }
    let Some(host) = super::host() else { return true };
    GATE.with(|gate| {
        let mut gate = gate.borrow_mut();
        if gate.is_none() {
            // SAFETY: plain creation calls on the host's device.
            let made = unsafe {
                host.device
                    .CreateFence(0, windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE)
                    .ok()
                    .zip(CreateEventW(None, false, false, None).ok())
            };
            *gate = made.map(|(f, e)| (f, e, 0));
        }
        let Some((fence, event, value)) = gate.as_mut() else { return true };
        *value += 1;
        // SAFETY: our fence and event, used by this thread only; the queue is the host's.
        unsafe {
            if host.queue.Signal(&*fence, *value).is_err() {
                return true;
            }
            if fence.GetCompletedValue() >= *value {
                return true;
            }
            if limit >= std::time::Duration::from_millis(1) && fence.SetEventOnCompletion(*value, *event).is_ok() {
                WaitForSingleObject(*event, limit.as_millis() as u32);
            }
            fence.GetCompletedValue() >= *value
        }
    })
}

/// Returns once every present queued has run (at once without any, and on the
/// send thread). Before the swap chain's back buffer is asked for, resized or let go.
pub(super) fn wait_presented() {
    if here() || PRESENT_RAN.load(Ordering::Acquire) >= PRESENT_QUEUED.load(Ordering::Acquire) {
        return;
    }
    let began = Instant::now();
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    while PRESENT_RAN.load(Ordering::Acquire) < PRESENT_QUEUED.load(Ordering::Acquire) {
        state = IDLE.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    drop(state);
    PRESENT_WAIT[0].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    PRESENT_WAIT[1].fetch_add(1, Ordering::Relaxed);
}

/// What the thread is handed: a submission's tail, or (`VICTORY_PRESENT_BEHIND`,
/// [`hand_call`]) a call that must come after the jobs handed before it.
enum Item {
    Job(Job),
    Call(Work),
}

/// What the thread and its waiters share.
struct State {
    /// Items not taken by the thread yet, in the order they were handed over.
    jobs: VecDeque<Item>,
    /// Jobs handed over so far.
    handed: u64,
    /// Jobs the thread is finished with (sent, or failed and noted).
    done: u64,
}

/// The last fence value a signal on the host queue was handed over for
/// (the call returned) by this thread: `Host::queue_fences`.
static SIGNALLED_ON_QUEUE: AtomicU64 = AtomicU64::new(0);

pub(super) fn signalled_on_queue() -> u64 {
    SIGNALLED_ON_QUEUE.load(std::sync::atomic::Ordering::Acquire)
}

static STATE: Mutex<State> = Mutex::new(State { jobs: VecDeque::new(), handed: 0, done: 0 });
/// The thread waits here for a job.
static WORK: Condvar = Condvar::new();
/// Threads in [`wait_idle`] wait here for `done` to reach `handed`.
static IDLE: Condvar = Condvar::new();

/// Jobs, nanoseconds the thread was busy in `run`, waits of the submitting
/// thread that found it busy, nanoseconds of those waits, order violations.
/// Then (`VICTORY_RECORD_BEHIND`): nanoseconds in the work done before the
/// sends, and how many pieces of work.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Queues `job` for the thread, starting it on the first call. `Err(job)`
/// gives the job back when the thread could not be made (said once, never
/// tried again): the caller sends it itself.
// (The job comes back whole when the thread is gone; with diagnostics and the ops of
// `VICTORY_ASYNC_COMPUTE` it is past the lint's size, and is moved once per submission.)
#[allow(clippy::result_large_err)]
pub(super) fn hand_over(job: Job) -> Result<(), Job> {
    if !start() {
        return Err(job);
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if job.tail.is_some() {
        TAILS.fetch_add(1, Ordering::Release);
    }
    state.jobs.push_back(Item::Job(job));
    state.handed += 1;
    drop(state);
    WORK.notify_one();
    Ok(())
}

/// Starts the thread once; whether there is one.
fn start() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| match std::thread::Builder::new().name("victory-send".into()).spawn(worker) {
        Ok(_) => {
            tracing::info!("submissions sent ahead are sent by a thread of their own (VICTORY_SEND_THREAD=1)");
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-HOST-SEND-THREAD-THREAD-SEND-SUBMISSIONS-THEY", "no thread to send submissions with: they are sent by the submitting thread (VICTORY_SEND_THREAD=1)");
            false
        }
    })
}

/// Queues `f` behind every job handed over before it (`VICTORY_PRESENT_BEHIND`):
/// the thread runs it, in order, between the jobs. `false` when there is no
/// thread (`f` is dropped unrun: the caller does it itself).
///
/// SAFETY of the boundary: `f` owns what it touches (clones of COM objects, plain
/// numbers); the queueing thread does not touch those objects' state again
/// until `f` has run (the caller waits for it where it matters), and `f` takes
/// none of the host's locks, as the module's text requires of the thread.
pub(super) fn hand_call(f: impl FnOnce(&Host) + 'static) -> bool {
    if !on() || !start() {
        return false;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.jobs.push_back(Item::Call(Work(Box::new(f))));
    state.handed += 1;
    drop(state);
    WORK.notify_one();
    true
}

/// Returns once the thread has sent everything handed over so far; at once
/// when nothing is outstanding (always, with the switch off). Called by the
/// submitting thread before it puts a list of its own on the queue, so that
/// list comes after the jobs.
pub(super) fn wait_idle() {
    if here() {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.handed == state.done {
        return;
    }
    let began = Instant::now();
    while state.handed != state.done {
        state = IDLE.wait(state).unwrap_or_else(|e| e.into_inner());
    }
    drop(state);
    STATS[2].fetch_add(1, Ordering::Relaxed);
    STATS[3].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Whether a job comes in the order it was reserved in: its fence value is
/// above the last job's, and a card plan number (non-zero) is not below the
/// largest seen. `last` holds (last fence, largest plan number) and moves on
/// to this job whatever the answer.
fn in_order(last: &mut (u64, u64), fence: u64, sent_as: u64) -> bool {
    let ok = fence > last.0 && (sent_as == 0 || sent_as >= last.1);
    last.0 = fence;
    last.1 = last.1.max(sent_as);
    ok
}

/// The thread: takes jobs in the order they were handed over and runs them.
/// It does nothing else, and takes none of the host's other locks.
fn worker() {
    crate::cores::keep_on_fast_cores("victory-send");
    // VICTORY_CORE_SPLIT: the last core, from level 1.
    crate::cores::place_split("victory-send", 1);
    HERE.set(true);
    let mut priority = crate::cores::Priority::new();
    let Some(host) = host() else {
        fail(format_args!("no host device for the thread that sends submissions (VICTORY_SEND_THREAD=1)"));
    };
    let mut last = (0u64, 0u64);
    loop {
        // wait for the next job
        let item = {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(item) = state.jobs.pop_front() {
                    break item;
                }
                state = WORK.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        let mut job = match item {
            Item::Job(job) => job,
            Item::Call(work) => {
                let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| (work.0)(host)));
                {
                    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                    state.done += 1;
                }
                IDLE.notify_all();
                if outcome.is_err() {
                    fail(format_args!("a call queued behind the sends panicked on the thread that sends submissions"));
                }
                continue;
            }
        };
        if job.tail.is_some() {
            priority.keep();
        }
        // a job out of order is counted and said a few times, then run
        // anyway: holding it back would leave its fence value unsignalled
        if !in_order(&mut last, job.fence, job.sent_as) {
            if job.rt_order { fail(format_args!("an RT submission reached the send thread out of order")); }
            workload_receipt::gap("send-thread-out-of-order", job.fence);
            let seen = STATS[4].fetch_add(1, Ordering::Relaxed);
            if seen < 4 {
                tracing::warn!(
                    fence = job.fence,
                    sent_as = job.sent_as,
                    id = "E-GPU-HOST-SEND-THREAD-SUBMISSION-REACHED-THREAD-SENDS",
                    "a submission reached the thread that sends out of order (VICTORY_SEND_THREAD=1)"
                );
            }
        }
        let began = Instant::now();
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| job.run(host)));
        let busy = began.elapsed().as_nanos() as u64;
        // the signal comes first when a panic skipped it, so nothing that
        // waits for this flight waits for good
        let panicked = outcome.is_err();
        if panicked { workload_receipt::gap("send-thread-panic", job.fence); }
        if panicked && !job.signalled {
            // Before publishing any rescue fence, revoke private RT
            // receipts, including a private signal issued before the panic.
            if let Some(receipts) = &job.receipts {
                for post in &receipts.rt_posts { post.revoke(); }
            }
            if job.ops.is_empty() {
                // SAFETY: our queue and fence; the value was reserved for this job.
                let _ = unsafe { host.queue.Signal(&host.fence, job.fence) };
            } else {
                async_compute::rescue(&job.ops, &mut job.at, host);
            }
        }
        // book the job as done and wake waiters before anything that can end the run
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(busy, Ordering::Relaxed);
        {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            state.done += 1;
        }
        IDLE.notify_all();
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(e)) => fail(format_args!("a submission sent ahead could not be followed by a signal ({e})")),
            Err(_) => fail(format_args!("the thread that sends submissions panicked")),
        }
    }
}

/// The counters, per frame, for the frame-rate line (called from
/// `submit_split_line`); nothing is logged when no job was sent.
pub(super) fn line(frames: f64) {
    let frames = frames.max(1.0);
    let s: [f64; 7] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64);
    if s[0] <= 0.0 && s[2] <= 0.0 && s[4] <= 0.0 {
        return;
    }
    tracing::info!(
        "submissions sent by a thread of their own per frame (VICTORY_SEND_THREAD=1): {:.1} jobs, {:.2} ms in the sends on it, \
         the submitting thread waited {:.2} ms in {:.1} waits before putting its next list on the queue, {:.0} sent out of order",
        s[0] / frames,
        s[1] / 1e6 / frames,
        s[3] / 1e6 / frames,
        s[2] / frames,
        s[4] / frames
    );
    let t: [f64; 3] = std::array::from_fn(|i| TAIL_STATS[i].swap(0, Ordering::Relaxed) as f64);
    if t[2] > 0.0 {
        tracing::info!(
            "copies in the card's memory prepared by the send thread per frame (VICTORY_CARD_BEHIND=1): {:.2} ms; waited for {:.1} times, {:.2} ms",
            t[2] / 1e6 / frames,
            t[0] / frames,
            t[1] / 1e6 / frames
        );
        super::placed_wait::line(frames);
        let s: Vec<f64> = TAIL_SITES.iter().flatten().map(|n| n.swap(0, Ordering::Relaxed) as f64).collect();
        tracing::info!(
            "of those waits: steps {:.1}, {:.2} ms; the look under flights {:.1}, {:.2} ms; a submission that prepares its own {:.1}, {:.2} ms",
            s[0] / frames, s[1] / 1e6 / frames, s[2] / frames, s[3] / 1e6 / frames, s[4] / frames, s[5] / 1e6 / frames
        );
    }
    let w: [f64; 2] = std::array::from_fn(|i| PRESENT_WAIT[i].swap(0, Ordering::Relaxed) as f64);
    if w[1] > 0.0 {
        tracing::info!(
            "presents called by the send thread (VICTORY_PRESENT_BEHIND=1): the submitting thread waited for the one before {:.1} times a frame, {:.2} ms",
            w[1] / frames,
            w[0] / 1e6 / frames
        );
    }
    if s[6] > 0.0 {
        tracing::info!(
            "recording and constant slots done by the send thread per frame (VICTORY_RECORD_BEHIND=1): {:.2} ms in {:.1} pieces of work",
            s[5] / 1e6 / frames,
            s[6] / frames
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rising_fences_are_in_order() {
        let mut last = (0, 0);
        assert!(in_order(&mut last, 1, 0));
        assert!(in_order(&mut last, 2, 0));
        assert!(in_order(&mut last, 5, 0));
        assert_eq!(last.0, 5);
    }

    #[test]
    fn a_plan_number_of_zero_is_ignored() {
        let mut last = (0, 0);
        assert!(in_order(&mut last, 1, 7));
        assert!(in_order(&mut last, 2, 0));
        assert!(in_order(&mut last, 3, 7));
        assert!(in_order(&mut last, 4, 9));
    }

    #[test]
    fn a_lower_plan_number_is_flagged() {
        let mut last = (0, 0);
        assert!(in_order(&mut last, 1, 9));
        assert!(!in_order(&mut last, 2, 8));
        // the largest stays the largest after a violation
        assert_eq!(last.1, 9);
        assert!(!in_order(&mut last, 3, 8));
    }

    #[test]
    fn a_repeated_or_lower_fence_is_flagged() {
        let mut last = (0, 0);
        assert!(in_order(&mut last, 4, 0));
        assert!(!in_order(&mut last, 4, 0));
        assert!(!in_order(&mut last, 3, 0));
        assert!(in_order(&mut last, 5, 0));
    }

    // The queue state machine (hand_over, the thread, wait_idle against
    // card_before) needs a Host and is not unit-tested. A run with
    // VICTORY_SEND_THREAD=1 must show: the sending and copies-in-the-card rows
    // of the preparing line down, zero sent out of order on this module's line,
    // and the landing never blocked.
}
