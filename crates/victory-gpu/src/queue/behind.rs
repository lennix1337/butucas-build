//! Submissions prepared and sent by a thread of ours, in order, instead of by
//! the thread of the title that submits them (`VICTORY_ASYNC_SUBMIT=1`).
//!
//! The idea and the argument are fxceless/victory-fork's, commit f85101b6
//! (GPL-3.0-or-later, as this): a profile had the title's render thread inside
//! `queue::execute` for 202 of 292 ms of a frame while its recording threads
//! and the card stood idle, and the title does nothing with the result of that
//! work: it only has to be done before the lists run, in order. (Here, at
//! 77-79 ms a frame: 58 ms of it in the submit calls, the card idle for 37 ms
//! behind them.) What differs from that commit: one line for all queues, kept
//! in the order of the title's calls; the present stands in it too; nobody but
//! our thread runs what is in it.
//!
//! With the switch a submission's lists are taken from the title's lists (as
//! they are for every flight, `crate::list::detach`) and put in the [`Lane`],
//! with what they wait for, the queues' fence waits and signals, and the
//! presents. [`Lane::serve`], on a thread of ours, takes from it whatever is
//! free to run, the oldest first; within a queue the order is the title's,
//! always. What tells the title that work is done (fence values,
//! bottom-of-pipe writes) is told by the flights as before, when the card has
//! run them: later than the title's call by more than before, never earlier.
//!
//! What the title may do between its submit call and the moment our thread
//! prepares the lists, and why that is all right:
//!
//! - Reset or release the lists and allocators: their host sides, upload
//!   memory and draw state were taken out of them.
//! - Write upload memory, descriptors, constants for later lists: those of
//!   lists submitted are the card's to read until a fence behind them is
//!   reached, on the console as here; no fence behind them is reached before
//!   the lists have run ([`signal`] goes into the line behind them).
//! - Signal, wait, present on the queue: in the line behind them.
//! - Write a fence or a value in memory by the CPU: at once; our thread looks
//!   at what it stands at again ([`wake`], and every millisecond).
//! - Map pages (`CopyPageMappingsBatchX`): at once, as before, where the lists
//!   on the card may be reading them too; the bytes of uploads were read when
//!   the lists were recorded.
//! - Ask for something that has to see earlier submissions done (a read-back,
//!   a fence waited for without an event): [`drain`] first.
//! - Release a texture or a view's memory: what is retired waits for what is
//!   in the line too ([`queued`]).
//!
//! The line is bounded: a present returns when the one before it was shown
//! ([`frames_most`]), and a submission when at most [`runs_most`] are in the
//! line.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::This;

/// What accepting an entry established, from the same observation that let
/// it pass. A separate look before or after acceptance can miss a publication.
#[derive(Default)]
pub(super) struct Accepted {
    runs: bool,
    needs_freshness: bool,
    raises: bool,
}

impl Accepted {
    fn value(met: bool) -> Self {
        if met {
            crate::fresh::count(crate::fresh::RAISED_VALUE, 1);
        }
        Self { needs_freshness: met, raises: met, ..Self::default() }
    }

    fn fence(met: bool) -> Self {
        // The descriptor round follows a fence even when the group signals
        // it; MARKS follows a CPU publication only when memory met the wait.
        if met {
            crate::fresh::count(crate::fresh::RAISED_FENCE, 1);
        }
        Self { needs_freshness: met, raises: true, ..Self::default() }
    }
}

/// One thing in the line: what it stands at, if it does, and what it does.
pub(super) trait Work: Send {
    /// What has to be met before it goes.
    type Ask;
    fn ask(&self) -> Option<Self::Ask>;
    /// Whether it may pass, and what that same observation says about writes
    /// the CPU may have published. Marks are kept even for a forced wait.
    fn ready(ask: &Self::Ask) -> (bool, Accepted);
    /// Whether nothing announces that a head standing at `ask` may go, so that only looking again
    /// tells: the line spins (`VICTORY_LINE_SPIN`) for such a stand alone, and is woken by what meets
    /// the others.
    fn polled(_: &Self::Ask) -> bool {
        true
    }
    /// Why a head standing at `ask` does not pass, for the line's stats of stands
    /// ([`STAND_US`]): 1 a fence, 2 a memory value, 3 a translation, 0 anything else.
    fn cause(_: &Self::Ask) -> usize {
        0
    }
    /// Whether `ask` waits for the translation of a submission whose first list is already
    /// translated.
    fn ready_prefix(_: &Self::Ask) -> bool {
        false
    }
    /// For one standing at a translation: where the first list not translated is
    /// ([`crate::list::thin::stand_state`]), for the line's stats of stands. Locks of the lists'.
    fn translation(_: &Self::Ask) -> Option<usize> {
        None
    }
    /// Whether it is a present: everything before it goes first, met or not.
    fn shows(&self) -> bool;
    /// Whether it is a submission.
    fn runs(&self) -> bool;
    /// Whether it stands for other work, which takes its place in the line
    /// once it is free to go ([`Work::unfold`]).
    fn folded(&self) -> bool {
        false
    }
    fn unfold(self) -> Vec<Self>
    where
        Self: Sized,
    {
        vec![self]
    }
    /// Waits until a folded one is free to go.
    fn settle(_: &Self::Ask) {}
    /// Takes `next`, what its queue was given behind it, along to be done with
    /// it; or gives it back. The result keeps the observation that accepted
    /// a wait, so its marks cannot come from an earlier look at memory.
    fn take_along(&mut self, next: Self) -> Result<Accepted, Self>
    where
        Self: Sized,
    {
        Err(next)
    }
    /// Does it. `forced`: its wait was not met.
    fn go(self, forced: bool);
    /// What it is, for the line that tells where the line stands (`Lane::stood_long`).
    fn describe(&self) -> String {
        String::new()
    }
    /// For a wait that goes unmet: what it waits for and whether anything of `left`, what stands
    /// in the line behind it, writes that. Under the line's lock. `None`: nothing to say.
    fn passed(&self, _left: &mut dyn Iterator<Item = &Self>) -> Option<String> {
        None
    }
    /// `VICTORY_STUCK_WAIT_MS`: how long the line may stand at waits nothing meets, with no present in it to
    /// pass them, before the oldest goes regardless. `None`: never (the default).
    fn stuck_after() -> Option<Duration> {
        None
    }
    /// Renderer port #7 (`crate::port_journal`, from renderer patch #4): a mark taken when an entry is
    /// put in the line (by the thread that puts it, before the line's lock):
    /// the round of the heaps' records begun after that. 0: none.
    fn mark_now() -> u64 {
        0
    }
    /// A mark taken when a wait goes or is taken along (on our thread): a
    /// round that begins after.
    fn mark_later() -> u64 {
        0
    }
    /// Whether what other queues have in the line may be taken along too
    /// ([`Lane::step`]).
    fn across() -> bool {
        false
    }
    /// Told just before [`Work::go`] of a submission: the highest mark of
    /// what it is made of and of the waits its queue went past.
    fn marked(&mut self, _mark: u64) {}
    /// Puts what it writes of title memory in `out` (`crate::host::front_ahead`);
    /// false: not known.
    fn facts(&self, _out: &mut Vec<Facts>) -> bool {
        true
    }
}

use crate::host::front_ahead::{self, Facts};

struct Entry<W> {
    number: u64,
    queue: usize,
    what: W,
    /// [`Work::mark_now`] when it was put in the line.
    mark: u64,
    /// [`crate::fresh::stamp`] when it was.
    stamp: u64,
}

struct State<W> {
    /// In the order of the title's calls, whatever queue they were made on.
    items: VecDeque<Entry<W>>,
    /// The number the next entry gets.
    next: u64,
    /// The queues whose entries are being done now (they are no longer in
    /// `items`; what those queues are given stays behind them all the same).
    running: Vec<usize>,
    /// Times a look at the line was asked for, and the last of them that a
    /// whole look has followed.
    asked: u64,
    served: u64,
    /// Presents and submissions in the line or being done.
    presents: usize,
    runs: usize,
    /// Per queue, the highest [`Work::mark_later`] of the waits it went past:
    /// what is behind a wait may have been written only before the wait was
    /// met, not before it was put in the line.
    floors: Vec<(usize, u64)>,
    /// Per queue, the stamp ([`crate::fresh`]) of the last wait the CPU may
    /// have met that it went past.
    met: Vec<(usize, u64)>,
    /// With `VICTORY_FRONT_AHEAD`: the lists taken out of `items` that are
    /// being done now; `None`: not known (one that stands for others is being
    /// looked at, or a list that has no summary is among them).
    doing: Option<Vec<Facts>>,
    /// The line stands at waits nothing can pass (no present in it forces them): since when, when it was last
    /// seen so (a stand that was broken and begins again is a new one), and whether it was told of.
    stuck: Option<(Instant, Instant, bool)>,
}

impl<W: Work> State<W> {
    /// `what` was taken out of `items`, to be done.
    fn taken(&mut self, what: &W) {
        if front_ahead::on() && (what.folded() || !self.doing.as_mut().is_none_or(|d| what.facts(d))) {
            self.doing = None;
        }
    }
}

impl<W> State<W> {
    fn floor(&self, queue: usize) -> u64 {
        self.floors.iter().find(|f| f.0 == queue).map_or(0, |f| f.1)
    }

    fn met(&self, queue: usize) -> u64 {
        self.met.iter().find(|f| f.0 == queue).map_or(0, |f| f.1)
    }

    fn raise_met(&mut self, queue: usize, stamp: u64) {
        match self.met.iter_mut().find(|f| f.0 == queue) {
            Some(f) => f.1 = f.1.max(stamp),
            None => self.met.push((queue, stamp)),
        }
    }

    fn raise(&mut self, queue: usize, mark: u64) {
        match self.floors.iter_mut().find(|f| f.0 == queue) {
            Some(f) => f.1 = f.1.max(mark),
            None => self.floors.push((queue, mark)),
        }
    }
}

/// See the module's text.
pub(super) struct Lane<W: Work> {
    state: Mutex<State<W>>,
    /// Something to look at.
    work: Condvar,
    /// Something was done, or a look at the line ended.
    moved: Condvar,
    /// Whether a head of the last look that found nothing free stands at what only a look can tell
    /// ([`Work::polled`]). Written and read by the line's thread.
    polled: std::sync::atomic::AtomicBool,
}

impl<W: Work> Lane<W> {
    pub(super) const fn new() -> Self {
        Lane {
            state: Mutex::new(State {
                items: VecDeque::new(),
                next: 0,
                running: Vec::new(),
                asked: 0,
                served: 0,
                presents: 0,
                runs: 0,
                floors: Vec::new(),
                met: Vec::new(),
                doing: Some(Vec::new()),
                stuck: None,
            }),
            work: Condvar::new(),
            moved: Condvar::new(),
            polled: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<W>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(state: &mut State<W>, queue: usize, what: W, mark: u64, stamp: u64) {
        state.presents += usize::from(what.shows());
        state.runs += usize::from(what.runs());
        let number = state.next;
        state.next += 1;
        state.items.push_back(Entry { number, queue, what, mark, stamp });
    }

    /// Adds to the end of the line, and has it looked at.
    pub(super) fn push(&self, queue: usize, what: impl IntoIterator<Item = W>) {
        let _ = self.push_ticket(queue, what);
    }

    /// Like [`Self::push`], returning the entry number of the last item pushed
    /// (or `0` if empty).
    pub(super) fn push_ticket(&self, queue: usize, what: impl IntoIterator<Item = W>) -> u64 {
        let what: Vec<W> = what.into_iter().collect();
        let mark = if what.iter().any(W::runs) { W::mark_now() } else { 0 };
        let stamp = crate::fresh::stamp();
        let mut state = self.lock();
        let mut last = 0;
        for what in what {
            last = state.next;
            Self::put(&mut state, queue, what, mark, stamp);
        }
        state.asked += 1;
        drop(state);
        crate::tally!("async_submit.pushes");
        self.work.notify_one();
        front_ahead::wake();
        last
    }

    /// Number of entries still queued (plus 1 if currently running) on `queue`
    /// with entry number `<= ticket`.
    pub(super) fn count_up_to(&self, queue: usize, ticket: u64) -> usize {
        let state = self.lock();
        let queued = state.items.iter().filter(|e| e.queue == queue && e.number <= ticket).count();
        queued + usize::from(state.running.contains(&queue))
    }

    /// Adds `what` if `queue` has anything in the line or being done (or
    /// `always`); else does `now`, with nothing of the queue's able to come
    /// in between.
    pub(super) fn push_behind(&self, queue: usize, always: bool, what: W, now: impl FnOnce()) {
        let mut state = self.lock();
        if always || state.running.contains(&queue) || state.items.iter().any(|e| e.queue == queue) {
            Self::put(&mut state, queue, what, 0, crate::fresh::stamp());
        } else {
            now();
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Has the line looked at: something an entry stands at may have moved.
    pub(super) fn wake(&self) {
        let mut state = self.lock();
        if state.items.is_empty() {
            return;
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Waits until everything in the line that is free to run has been done
    /// (what comes in after this call may not be).
    pub(super) fn drain(&self) {
        let folded: Vec<W::Ask> =
            self.lock().items.iter().filter(|e| e.what.folded()).filter_map(|e| e.what.ask()).collect();
        folded.iter().for_each(W::settle);
        let mut state = self.lock();
        if state.items.is_empty() && state.running.is_empty() {
            return;
        }
        state.asked += 1;
        let ticket = state.asked;
        self.work.notify_one();
        while state.served < ticket {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Request a look, but return at the requested marker rather than
    /// waiting for the entire scan or synchronously settling folded jobs.
    /// Both step() and serve() notify moved with the state lock protocol.
    fn scan_until(&self, ready: impl Fn() -> bool) -> bool {
        let mut state = self.lock();
        if ready() {
            return true;
        }
        state.asked += 1;
        let scan = state.asked;
        self.work.notify_one();
        while !ready() && state.served < scan {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        ready()
    }

    /// Waits until at most `most` presents are in the line.
    pub(super) fn wait_presents(&self, most: usize) {
        let mut state = self.lock();
        while state.presents > most {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until at most `most` submissions are in the line, or what is
    /// left of it stands at something.
    pub(super) fn wait_runs(&self, most: usize) {
        let mut state = self.lock();
        while state.runs > most && state.served < state.asked {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The line stands at waits that nothing meets and no present forces. Whether the oldest is to go
    /// regardless now (`Work::stuck_after`); after `STUCK_SAY` it says, once a stand, where the queues stand.
    /// Runs on our thread, which looks at the line every millisecond while it stands.
    fn stood_long(state: &mut State<W>, limit: u64) -> bool {
        let now = Instant::now();
        let (since, said) = match state.stuck {
            Some((since, last, said)) if now.duration_since(last) < Duration::from_millis(100) => (since, said),
            _ => (now, false),
        };
        let stood = now.duration_since(since);
        let release = W::stuck_after().is_some_and(|after| stood >= after);
        let mut said = said;
        if (release || stood >= STUCK_SAY) && (release || !said) {
            static TOLD: AtomicU64 = AtomicU64::new(0);
            if TOLD.fetch_add(1, Relaxed) < 16 {
                let mut queues: Vec<usize> = Vec::new();
                let mut heads = Vec::new();
                for e in state.items.iter().take_while(|e| e.number < limit) {
                    if !queues.contains(&e.queue) {
                        queues.push(e.queue);
                        heads.push(format!("queue {:#x} at {}", e.queue, e.what.describe()));
                    }
                }
                tracing::warn!(
                    stood_ms = stood.as_millis() as u64,
                    entries = state.items.len(),
                    released = release,
                    heads = heads.join("; "),
                    id = "E-GPU-QUEUE-BEHIND-LINE-STUCK",
                    "the line stands at waits nothing meets, with no present in it to pass them{}",
                    if release { ": the oldest goes regardless (VICTORY_STUCK_WAIT_MS)" } else { "" }
                );
            }
            said = true;
        }
        state.stuck = Some((since, now, said));
        release
    }

    /// Looks at the line for as long as the process runs.
    fn serve(&self) -> ! {
        #[cfg(windows)]
        let mut priority = crate::cores::Priority::new();
        // `VICTORY_LINE_SPIN`: when the stand began (None: not standing).
        let mut stood_since: Option<Instant> = None;
        loop {
            // `VICTORY_SUBMIT_HIGH=1` (off by default): this thread runs at the highest priority there is
            // short of the realtime class. It is busy 81 % of the frame and stood ready without a core for
            // much of the rest (f-prof-1129-1107), below the title's workers.
            #[cfg(windows)]
            priority.keep_at(
                crate::toggled_off!("VICTORY_SUBMIT_HIGH"),
                windows_sys::Win32::System::Threading::THREAD_PRIORITY_TIME_CRITICAL,
            );
            let (asked, limit) = {
                let mut state = self.lock();
                while state.asked == state.served {
                    let stood = Instant::now();
                    if state.items.is_empty() {
                        stood_since = None;
                        state = self.work.wait(state).unwrap_or_else(|e| e.into_inner());
                        STATS[IDLE_EMPTY].fetch_add(stood.elapsed().as_micros() as u64, Relaxed);
                    } else if line_spin()
                        .is_some_and(|s| stood_since.get_or_insert(stood).elapsed() < s && self.polled.load(Relaxed))
                    {
                        // `VICTORY_LINE_SPIN`: it stands at a memory value the CPU may write
                        // without a call of ours, and this thread is the frame's cycle (busy 14 to
                        // 16 ms of 18, standing 2.5 to 3.0 ms in these waits). A timed wait of 1 ms
                        // takes 1 to 2 ms to come back whenever the value lands inside it; so for the
                        // first `spin` of a stand the line is looked at again every
                        // [`SPIN_EVERY`] without sleeping, on this thread alone.
                        drop(state);
                        let until = Instant::now() + SPIN_EVERY;
                        while Instant::now() < until {
                            std::hint::spin_loop();
                        }
                        state = self.lock();
                        STATS[SPUN].fetch_add(stood.elapsed().as_micros() as u64, Relaxed);
                        STATS[IDLE_STUCK].fetch_add(stood.elapsed().as_micros() as u64, Relaxed);
                        stood_by(stood.elapsed().as_micros() as u64);
                        break;
                    } else {
                        // Past the spin, or at translations alone, whose
                        // end wakes it ([`Work::polled`]).
                        let (back, out) =
                            self.work.wait_timeout(state, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner());
                        state = back;
                        STATS[IDLE_STUCK].fetch_add(stood.elapsed().as_micros() as u64, Relaxed);
                        if !self.polled.load(Relaxed) {
                            STATS[STAND_ALONE].fetch_add(stood.elapsed().as_micros() as u64, Relaxed);
                        }
                        stood_by(stood.elapsed().as_micros() as u64);
                        if out.timed_out() {
                            break;
                        }
                    }
                }
                (state.asked, state.next)
            };
            if self.look_did(limit) && stood_since.take().is_some() {
                // Met: how long the stand lasted, and whether the spin caught it.
                STATS[STANDS].fetch_add(1, Relaxed);
                STATS[STAND_N + (BLOCKED.load(Relaxed) & 15)].fetch_add(1, Relaxed);
            }
            let mut state = self.lock();
            state.served = state.served.max(asked);
            drop(state);
            self.moved.notify_all();
        }
    }

    /// Does what is free to run of the entries before number `limit`.
    #[cfg(test)]
    pub(super) fn look(&self, limit: u64) {
        self.look_did(limit);
    }

    /// [`Lane::look`], saying whether it did anything.
    fn look_did(&self, limit: u64) -> bool {
        let mut did = false;
        while self.step(limit) {
            did = true;
        }
        did
    }

    /// Inserts the already-unfolded `parts` of `entry`'s metadata at `entry.number`.
    /// Callers run `entry.what.unfold()` outside `self.lock()` so other threads are
    /// not stalled while lists detach and recordings drop.
    fn insert_unfolded(state: &mut State<W>, number: u64, queue: usize, runs: usize, mark: u64, stamp: u64, parts: Vec<W>) {
        let at = state.items.iter().position(|e| e.number > number).unwrap_or(state.items.len());
        state.runs -= runs;
        state.runs += parts.iter().filter(|p| p.runs()).count();
        for (i, what) in parts.into_iter().enumerate() {
            state.items.insert(at + i, Entry { number, queue, what, mark, stamp });
        }
    }

    /// The parts of `entry`, which stands for them, in place `at`.
    fn unfold(state: &mut State<W>, at: usize, entry: Entry<W>) {
        let began = Instant::now();
        let (number, queue, runs) = (entry.number, entry.queue, usize::from(entry.what.runs()));
        let (mark, stamp) = (entry.mark, entry.stamp);
        let parts = entry.what.unfold();
        STATS[UNFOLDING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        state.runs -= runs;
        state.runs += parts.iter().filter(|p| p.runs()).count();
        for (i, what) in parts.into_iter().enumerate() {
            state.items.insert(at + i, Entry { number, queue, what, mark, stamp });
        }
    }

    /// Does one entry: the oldest that is the first of its queue and free to
    /// run. Whether there was one. Only one thread calls this.
    fn step(&self, limit: u64) -> bool {
        // Each queue's first entry, oldest first.
        let mut heads: Vec<(u64, usize, Option<W::Ask>, bool, bool)> = Vec::new();
        // Whether one of them stands for others not known yet.
        let mut folded = false;
        {
            let state = self.lock();
            for e in state.items.iter().take_while(|e| e.number < limit) {
                if !heads.iter().any(|h| h.1 == e.queue) {
                    heads.push((e.number, e.queue, e.what.ask(), e.what.shows(), e.what.folded()));
                    folded |= e.what.folded();
                }
            }
        }
        let Some(&(first, ..)) = heads.first() else {
            return false;
        };
        let mut first_marks = Accepted::default();
        let ready = heads.iter().find_map(|(number, _, ask, shows, folded)| {
            let (ready, accepted) = match ask {
                Some(ask) => W::ready(ask),
                // A present comes behind everything given before it.
                None => (!shows || *number == first || !super::forces(), Accepted::default()),
            };
            if ready {
                Some((*number, *folded, accepted))
            } else {
                if *number == first {
                    first_marks = accepted;
                }
                None
            }
        });
        let (number, forced, was_folded, accepted) = match ready {
            Some((number, folded, accepted)) => (number, false, folded, accepted),
            None => {
                // What the stand that follows is at (the oldest head, and whether any head waits
                // for a translation), for [`STAND_US`].
                let mut mask = 0usize;
                for (_, _, ask, ..) in &heads {
                    if let Some(ask) = ask {
                        mask |= 1 << W::cause(ask);
                    }
                }
                let oldest = heads.first().and_then(|h| h.2.as_ref()).map_or(0, W::cause);
                // Where the list is that the oldest head at a translation waits for.
                let list = heads.iter().filter_map(|h| h.2.as_ref()).find_map(W::translation);
                BLOCKED.store(oldest | mask << 4 | list.map_or(0, |state| state + 1) << 8, Relaxed);
                READY_PREFIX.store(heads.first().and_then(|h| h.2.as_ref()).is_some_and(W::ready_prefix), Relaxed);
                self.polled.store(heads.iter().any(|h| h.2.as_ref().is_some_and(W::polled)), Relaxed);
                // Nothing is free to run. With a present in the line the
                // oldest goes on regardless: a wait is not kept across
                // frames (`super::present`). (Not while there is work whose
                // parts are not known: it may be what is waited for.)
                if folded {
                    return false;
                }
                let mut state = self.lock();
                if !super::forces() || !state.items.iter().any(|e| e.number < limit && e.what.shows()) {
                    // No present to force it. A title thread that waits for a fence this line gives behind
                    // the wait never reaches its next present: say so, and with `VICTORY_STUCK_WAIT_MS`
                    // let the oldest go (the title's own watchdog ends the run at 30 s).
                    if !Self::stood_long(&mut state, limit) {
                        return false;
                    }
                }
                (first, true, false, first_marks)
            }
        };
        let mut entry = {
            let mut state = self.lock();
            let Some(at) = state.items.iter().position(|e| e.number == number) else {
                return false;
            };
            let Some(entry) = state.items.remove(at) else {
                return false;
            };
            if was_folded && !entry.what.folded() {
                // Its parts took its place meanwhile (`Lane::front`): what
                // was met was not this.
                state.items.insert(at, entry);
                return true;
            }
            state.running.clear();
            state.running.push(entry.queue);
            state.taken(&entry.what);
            state.stuck = None;
            entry
        };
        if forced {
            let what = {
                let state = self.lock();
                let mut left = state.items.iter().map(|e| &e.what);
                entry.what.passed(&mut left)
            };
            if let Some(what) = what {
                tell_passed(what);
            }
        }
        let (shows, mut runs) = (entry.what.shows(), usize::from(entry.what.runs()));
        // The highest mark of what it is made of (renderer port #7).
        let (mut mark, mut stamp) = (entry.mark, entry.stamp);
        if accepted.needs_freshness {
            self.lock().raise_met(entry.queue, crate::fresh::stamp());
        }
        if accepted.raises {
            // A wait that goes: what its queue has behind it was written
            // before it was met, which is now at the latest.
            let later = W::mark_later();
            self.lock().raise(entry.queue, later);
        }
        if entry.what.folded() {
            // Unfold outside `LANE`'s lock so title submit/signal/wait threads
            // are not blocked while lists detach and recordings drop; reinsert
            // at `entry.number` once ready.
            let began = Instant::now();
            let (number, queue, runs) = (entry.number, entry.queue, usize::from(entry.what.runs()));
            let (mark, stamp) = (entry.mark, entry.stamp);
            let parts = entry.what.unfold();
            STATS[UNFOLDING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
            let mut state = self.lock();
            state.running.clear();
            state.doing = Some(Vec::new());
            Self::insert_unfolded(&mut state, number, queue, runs, mark, stamp, parts);
            drop(state);
            self.moved.notify_all();
            return true;
        }
        // What follows it in its queue, if that can go with it. (Nobody else
        // takes anything out, and what comes in goes to the end.)
        STOPPED.set(usize::MAX);
        // With [`Work::across`] what any queue has next, in the order of the
        // line, up to a present; not what is behind a wait that is not met
        // (`stood`: those queues; looked at again when more was taken, which
        // may meet it) or behind lists that are not translated.
        let across = W::across();
        let mut stood: Vec<usize> = Vec::new();
        while runs > 0 && !forced {
            let next = {
                let mut state = self.lock();
                let at = if across {
                    state
                        .items
                        .iter()
                        .take_while(|e| e.number < limit && !e.what.shows())
                        .position(|e| !stood.contains(&e.queue))
                } else {
                    state.items.iter().position(|e| e.queue == entry.queue && e.number < limit)
                };
                let next = at.and_then(|at| Some((at, state.items.remove(at)?)));
                if let Some((_, next)) = &next
                    && !next.what.folded()
                {
                    state.taken(&next.what);
                }
                next
            };
            let Some((at, next)) = next else {
                NOT_JOINED[NJ_EMPTY].fetch_add(1, Relaxed);
                STOPPED.set(NJ_EMPTY);
                break;
            };
            // (Back where it was: parts of one submission share a number.)
            if next.what.folded() {
                let free = next.what.ask().is_none_or(|ask| W::ready(&ask).0);
                if free {
                    let began = Instant::now();
                    let (number, queue, runs) = (next.number, next.queue, usize::from(next.what.runs()));
                    let (mark, stamp) = (next.mark, next.stamp);
                    let parts = next.what.unfold();
                    STATS[UNFOLDING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                    let mut state = self.lock();
                    Self::insert_unfolded(&mut state, number, queue, runs, mark, stamp, parts);
                    continue;
                }
                let mut state = self.lock();
                let queue = next.queue;
                state.items.insert(at, next);
                NOT_JOINED[NJ_UNTRANSLATED].fetch_add(1, Relaxed);
                STOPPED.set(NJ_UNTRANSLATED);
                if across {
                    stood.push(queue);
                    continue;
                }
                break;
            }
            let Entry { number, queue, what, mark: theirs, stamp: given } = next;
            let wait = what.ask().is_some();
            match entry.what.take_along(what) {
                Ok(accepted) => {
                    runs += usize::from(accepted.runs);
                    mark = mark.max(theirs);
                    stamp = stamp.max(given);
                    if across {
                        stood.clear();
                    }
                    let mut state = self.lock();
                    if !state.running.contains(&queue) {
                        state.running.push(queue);
                    }
                    if accepted.needs_freshness {
                        state.raise_met(queue, crate::fresh::stamp());
                    }
                    if accepted.raises {
                        let later = W::mark_later();
                        state.raise(queue, later);
                    }
                }
                Err(what) => {
                    self.lock().items.insert(at, Entry { number, queue, what, mark: theirs, stamp: given });
                    if across && wait {
                        stood.push(queue);
                        continue;
                    }
                    break;
                }
            }
        }
        if runs > 0 {
            let state = self.lock();
            let floor = state.running.iter().map(|&q| state.floor(q)).max().unwrap_or(0);
            let met = state.running.iter().map(|&q| state.met(q)).max().unwrap_or(0);
            drop(state);
            entry.what.marked(mark.max(floor));
            crate::fresh::set_mark(if forced { crate::fresh::NOW } else { stamp.max(met) });
        }
        entry.what.go(forced);
        crate::fresh::set_mark(crate::fresh::NOW);
        {
            let mut state = self.lock();
            state.running.clear();
            state.doing = Some(Vec::new());
            // A present whose call was queued behind the sends stays counted
            // until that call has run ([`release_present`]).
            state.presents -= usize::from(shows && !HELD.take());
            state.runs -= runs;
        }
        self.moved.notify_all();
        front_ahead::wake();
        true
    }
}

/// A wait that went although it was not met: what runs behind it runs before what it waited for
/// was written. Said at the 1st, 2nd, 4th, 8th .. with its number: a few as the world appears
/// (seen in 20 of 37 openings) and some every frame do not read the same.
fn tell_passed(what: String) {
    static PASSED: AtomicU64 = AtomicU64::new(0);
    let nth = PASSED.fetch_add(1, Relaxed) + 1;
    if nth.is_power_of_two() {
        tracing::warn!(
            what,
            nth,
            id = "E-GPU-QUEUE-BEHIND-QUEUE-STILL-STOOD-WAIT",
            "a queue still stood at a wait and was passed: it was not met (said at the 1st, 2nd, 4th, 8th ..)"
        );
    }
}

/// The host lists of the translated submissions still in the line (not the
/// one being prepared), in the line's order, at most `most` of them, as
/// `VICTORY_ASK_LINE` needs them: up to a present or a submission whose
/// lists are not translated yet. Each was put in the line before this call
/// returns, so the title had submitted it. Takes the line's lock for the
/// time of `f`, which must not wait for anything.
pub(crate) fn with_line_lists<R>(most: usize, f: impl FnOnce(&[&crate::host::HostList]) -> R) -> R {
    let state = LANE.lock();
    let mut hosts: Vec<&crate::host::HostList> = Vec::new();
    'items: for entry in &state.items {
        let lists: &[crate::list::Detached] = match &entry.what {
            Job::Run(_, lists, _) | Job::Joined(_, lists, ..) => lists,
            Job::Present(..) | Job::Lists(..) | Job::SizeBarrier(..) => break,
            _ => continue,
        };
        for list in lists {
            if hosts.len() >= most {
                break 'items;
            }
            hosts.push(list.host());
        }
    }
    f(&hosts)
}

impl Lane<Job> {
    /// Wait only for folded predecessors on the marker's own title queue.
    /// A job removed by the lane has already been translated; all others
    /// retain their recording generation through this Arc snapshot.
    fn translate_size_predecessors(&self, queue: usize, ticket: u64) {
        let folded: Vec<Recordings> = self.lock().items.iter()
            .filter(|e| e.queue == queue && e.number <= ticket)
            .filter_map(|e| match &e.what {
                Job::Lists(_, recordings) => Some(recordings.clone()),
                _ => None,
            })
            .collect();
        for recordings in folded {
            recordings.iter().for_each(|r| r.wait());
        }
    }

    /// For a thread of `crate::host::front_ahead`: the first list in the line
    /// that nobody began and whose title memory is as its shaders are to see
    /// it (that module's text), with everything before it whose writes it must
    /// not be ahead of (and its own submission's lists).
    ///
    /// A submission whose lists are all translated is unfolded here, as the
    /// submitting thread would when it comes to it.
    fn front(&self) -> Option<(Facts, Vec<Facts>)> {
        let mut state = self.lock();
        let mut before = state.doing.clone()?;
        // (A list being prepared that writes title memory.)
        if before.iter().any(Facts::writes_title) {
            return None;
        }
        let mut stands: Vec<usize> = Vec::new();
        let mut signals: Vec<(usize, u64)> = Vec::new();
        let mut at = 0;
        while at < state.items.len() {
            let queue = state.items[at].queue;
            if let Job::Lists(_, lists) = &state.items[at].what {
                if !lists.iter().all(|r| r.done()) {
                    return None;
                }
                let entry = state.items.remove(at)?;
                Self::unfold(&mut state, at, entry);
                continue;
            }
            match &state.items[at].what {
                Job::Wait(fence, value) => {
                    let (fence, value) = (fence.addr(), *value);
                    if !stands.contains(&queue)
                        && crate::fence::completed(fence as This) < value
                        && !signals.iter().any(|&(f, v)| f == fence && v >= value)
                        && !late_fence_pending(fence, value)
                    {
                        stands.push(queue);
                    }
                }
                Job::Signal(fence, value) => {
                    let (fence, value) = (fence.addr(), *value);
                    if !stands.contains(&queue) {
                        signals.push((fence, value));
                    }
                }
                Job::Value(_, wait) => {
                    if !stands.contains(&queue)
                        && !wait.met()
                        && crate::host::late_met_known(wait) != Some(true)
                        && !state.items.iter().take(at).any(|e| match &e.what {
                            Job::Run(q, lists, order) => {
                                !stands.contains(q) && order.iter().any(|&i| crate::host::will_meet(lists[i].host(), wait))
                            }
                            _ => false,
                        })
                    {
                        stands.push(queue);
                    }
                }
                Job::Run(_, lists, order) => {
                    let first = before.len();
                    for &i in order {
                        before.push(Facts::of(lists[i].host())?);
                    }
                    if !stands.contains(&queue)
                        && let Some(mine) = before[first..].iter().find(|f| f.open()).cloned()
                        && mine.begin()
                    {
                        return Some((mine, before));
                    }
                    if before[first..].iter().any(Facts::writes_title) {
                        return None;
                    }
                }
                Job::Present(..) => {}
                Job::Lists(..) | Job::Joined(..) | Job::SizeBarrier(..) => return None,
            }
            at += 1;
        }
        None
    }
}

impl Lane<Job> {
    /// For `crate::host::front_ahead::joint`: what `own`, which is about to be
    /// done, and the submissions standing in the line behind it refresh and
    /// write, in order, each with whether its lists may be begun ahead; up to
    /// and with the first that writes title memory on the CPU, and not past
    /// one that is not translated. The rules are [`Lane::front`]'s. Runs on
    /// the submitting thread.
    fn standing(&self, own: &Job) -> Vec<(Vec<Facts>, bool)> {
        let mut mine = Vec::new();
        if !own.facts(&mut mine) || mine.is_empty() {
            return Vec::new();
        }
        let mut signals: Vec<(usize, u64)> = match own {
            Job::Joined(.., signals) => signals.iter().map(|(f, v)| (f.addr(), *v)).collect(),
            _ => Vec::new(),
        };
        let stop = mine.iter().any(Facts::writes_title);
        let mut groups = vec![(mine, true)];
        if stop {
            return groups;
        }
        let meets = |job: &Job, wait: &crate::list::ValueWait| match job {
            Job::Run(_, lists, order) | Job::Joined(_, lists, order, ..) => {
                order.iter().any(|&i| crate::host::will_meet(lists[i].host(), wait))
            }
            _ => false,
        };
        let mut stands: Vec<usize> = Vec::new();
        let mut state = self.lock();
        let mut at = 0;
        while at < state.items.len() {
            let queue = state.items[at].queue;
            if let Job::Lists(_, lists) = &state.items[at].what {
                if !lists.iter().all(|r| r.done()) {
                    break;
                }
                let Some(entry) = state.items.remove(at) else { break };
                Self::unfold(&mut state, at, entry);
                continue;
            }
            match &state.items[at].what {
                Job::Wait(fence, value) => {
                    let (fence, value) = (fence.addr(), *value);
                    if !stands.contains(&queue)
                        && crate::fence::completed(fence as This) < value
                        && !signals.iter().any(|&(f, v)| f == fence && v >= value)
                        && !late_fence_pending(fence, value)
                    {
                        stands.push(queue);
                    }
                }
                Job::Signal(fence, value) => {
                    let (fence, value) = (fence.addr(), *value);
                    if !stands.contains(&queue) {
                        signals.push((fence, value));
                    }
                }
                Job::Value(_, wait) => {
                    if !stands.contains(&queue)
                        && !wait.met()
                        && crate::host::late_met_known(wait) != Some(true)
                        && !meets(own, wait)
                        && !state.items.iter().take(at).any(|e| !stands.contains(&e.queue) && meets(&e.what, wait))
                    {
                        stands.push(queue);
                    }
                }
                Job::Run(_, lists, order) => {
                    let Some(facts) = order.iter().map(|&i| Facts::of(lists[i].host())).collect::<Option<Vec<_>>>() else { break };
                    let stop = facts.iter().any(Facts::writes_title);
                    groups.push((facts, !stands.contains(&queue)));
                    if stop {
                        break;
                    }
                }
                Job::Present(..) => {}
                Job::Lists(..) | Job::Joined(..) | Job::SizeBarrier(..) => break,
            }
            at += 1;
        }
        groups
    }
}

/// [`Lane::front`] of the line.
pub(super) fn front() -> Option<(Facts, Vec<Facts>)> {
    LANE.front()
}

type Recordings = std::sync::Arc<[std::sync::Arc<crate::list::thin::Recording>]>;

/// What the title's queues put in the line.
enum Job {
    /// The queue waits for the fence (its address) to reach the value.
    Wait(crate::fence::OwnedFence, u64),
    /// A part of a submission to the queue (its address) waits for a memory
    /// value.
    Value(usize, crate::list::ValueWait),
    /// A submission, or a part of one: the lists' host sides and the order
    /// they run in.
    Run(usize, Vec<crate::list::Detached>, Vec<usize>),
    /// A submission whose lists are being translated ([`crate::list::thin`]):
    /// the parts of it are known when they are.
    Lists(usize, Recordings),
    /// Parts taken along with a submission ([`crate::host::joins`]): where they
    /// begin in the order, and the signals given behind them.
    Joined(usize, Vec<crate::list::Detached>, Vec<usize>, Vec<usize>, Vec<(crate::fence::OwnedFence, u64)>),
    /// Ordered marker after all parts of a size-producing submission.
    /// Never joined and never waits on the submitting worker.
    SizeBarrier(std::sync::Arc<SizeBarrier>),
    /// A signal of the queue's.
    Signal(crate::fence::OwnedFence, u64),
    /// A frame is shown: the base texture (and optional overlay plane) and the states their lists leave them in.
    Present(
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        super::Shown,
    ),
}

// SAFETY: D3D12 objects are free-threaded; a job is touched by whoever put it
// in the line and then, once it is taken out, by our thread alone (the flights
// it becomes are handed to other threads the same way).
unsafe impl Send for Job {}

enum Ask {
    Wait(crate::fence::OwnedFence, u64),
    Value(crate::list::ValueWait),
    Lists(Recordings),
}

impl Work for Job {
    type Ask = Ask;

    fn ask(&self) -> Option<Ask> {
        match self {
            Job::Wait(fence, value) => Some(Ask::Wait(fence.clone(), *value)),
            Job::Value(_, wait) => Some(Ask::Value(*wait)),
            Job::Lists(_, lists) => Some(Ask::Lists(lists.clone())),
            _ => None,
        }
    }

    fn folded(&self) -> bool {
        matches!(self, Job::Lists(..))
    }

    fn unfold(self) -> Vec<Self> {
        let Job::Lists(queue, recordings) = self else {
            return vec![self];
        };
        let lists: Vec<This> = recordings.iter().map(|r| r.back()).collect();
        let jobs = jobs_of(queue as This, &lists);
        // It stood for one submission not begun.
        let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
        QUEUED.fetch_add(runs, Relaxed);
        QUEUED.fetch_sub(1, Relaxed);
        STATS[RUNS].fetch_add(runs, Relaxed);
        jobs
    }

    fn describe(&self) -> String {
        match self {
            Job::Wait(fence, value) => {
                format!("a fence {:#x} at {} for {value}", fence.addr(), crate::fence::completed(fence.as_this()))
            }
            Job::Value(_, wait) => wait.describe(),
            Job::Run(_, lists, _) | Job::Joined(_, lists, ..) => format!("a submission of {} lists", lists.len()),
            Job::Lists(..) => "a submission being translated".into(),
            Job::SizeBarrier(..) => "a BVH size publication boundary".into(),
            Job::Signal(fence, value) => format!("a signal of fence {:#x} to {value}", fence.addr()),
            Job::Present(..) => "a present".into(),
        }
    }

    /// `VICTORY_STUCK_WAIT_MS` (off by default, read once): milliseconds the line may stand at waits nothing
    /// meets with no present in it before the oldest goes regardless, as a present would send it. The line
    /// holds a wait until memory or a fence meets it and lets it go only at a present
    /// (`VICTORY_WAIT_FORCE`); a title thread that waits for a fence signalled behind such a wait never
    /// presents, and the title's own watchdog ends the run at 30 s. 0 or unset: the line only says so
    /// (`E-GPU-QUEUE-BEHIND-LINE-STUCK`, after 4 s).
    fn stuck_after() -> Option<Duration> {
        static AFTER: OnceLock<Option<Duration>> = OnceLock::new();
        *AFTER.get_or_init(|| {
            std::env::var("VICTORY_STUCK_WAIT_MS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&ms| ms > 0)
                .map(Duration::from_millis)
        })
    }

    fn polled(ask: &Ask) -> bool {
        // The title's processor writes a memory value with no call of ours, and a landing sets a
        // fence or writes a value without waking the line (`crate::host::relay`). Only a
        // translation that ends is told ([`Lane::wake`] through `queue::line_moved`), so spinning
        // for one only took a processor's time.
        !matches!(ask, Ask::Lists(_))
    }

    fn cause(ask: &Ask) -> usize {
        match ask {
            Ask::Wait(..) => 1,
            Ask::Value(_) => 2,
            Ask::Lists(_) => 3,
        }
    }

    fn ready_prefix(ask: &Ask) -> bool {
        matches!(ask, Ask::Lists(recordings) if recordings.first().is_some_and(|r| r.done()))
    }

    fn translation(ask: &Ask) -> Option<usize> {
        match ask {
            Ask::Lists(recordings) => crate::list::thin::stand_state(recordings),
            _ => None,
        }
    }

    fn settle(ask: &Ask) {
        if let Ask::Lists(recordings) = ask {
            recordings.iter().for_each(|r| r.wait());
        }
    }

    fn mark_now() -> u64 {
        if crate::port_journal::on() { crate::descriptor::round_after_now() } else { 0 }
    }

    fn mark_later() -> u64 {
        // (Asked for now: the round runs while the line does what is before
        // the part behind the wait.)
        if crate::port_journal::on() { crate::descriptor::round_after_now() } else { 0 }
    }

    fn marked(&mut self, mark: u64) {
        crate::port_journal::set_mark(mark);
    }

    fn facts(&self, out: &mut Vec<Facts>) -> bool {
        match self {
            Job::Run(_, lists, order) | Job::Joined(_, lists, order, ..) => {
                order.iter().all(|&i| Facts::of(lists[i].host()).map(|f| out.push(f)).is_some())
            }
            Job::Lists(..) | Job::SizeBarrier(..) => false,
            _ => true,
        }
    }

    fn ready(ask: &Ask) -> (bool, Accepted) {
        match ask {
            Ask::Wait(fence, value) => {
                let (fence, value) = (fence.addr(), *value);
                // A past queue signal cannot rule out a later CPU signal or
                // another fence at the same address.
                let met = crate::fence::completed(fence as This) >= value;
                if !met && late_fence_ahead(fence, value) {
                    return (true, Accepted::fence(false));
                }
                (met, Accepted::fence(met))
            }
            Ask::Value(wait) => {
                // The CPU may republish the value of an earlier EOP write.
                let met = wait.met();
                if met || !crate::host::late() {
                    return (met, Accepted::value(met));
                }
                match crate::host::late_met_known(wait) {
                    Some(met) => (met, Accepted::value(false)),
                    None => {
                        // The settling helper can accept a later memory read
                        // without exposing its source. Keep that acceptance
                        // conservative instead of reading memory again.
                        let met = crate::host::late_met(wait);
                        (met, Accepted::value(met))
                    }
                }
            }
            Ask::Lists(recordings) => (recordings.iter().all(|r| r.done()), Accepted::default()),
        }
    }

    /// `VICTORY_JOIN_QUEUES=1` (off by default; live with `VICTORY_AB`): a
    /// submission takes along what the other queues have behind it in the
    /// line, where it took only what its own had (`VICTORY_JOIN_PARTS`). The
    /// title gives its queues work in turns, so of some 61 submissions a frame
    /// 21 groups stayed, 17 of them ended by another queue's entry, most at a
    /// memory value the other queue's next list writes (fj2-1129-1849); each
    /// group asks the write watch, gives refreshes to the pool's threads and
    /// looks under the flights by itself. All queues' lists run on one host
    /// queue, in this order, so no order of the card's changes. What may be
    /// taken along is what it was: a wait is met, or its writer is in the
    /// group before it; a part's own steps read nothing that those before it
    /// write ([`crate::host::joinable`]); nothing goes past a present.
    fn across() -> bool {
        crate::toggled_off!("VICTORY_JOIN_QUEUES") && !crate::host::two_queues::on()
    }

    fn shows(&self) -> bool {
        matches!(self, Job::Present(..))
    }

    fn passed(&self, left: &mut dyn Iterator<Item = &Self>) -> Option<String> {
        match self {
            // A fence that never gets to the value is a signal that was lost; one a few values
            // behind is a signal in flight.
            Job::Wait(fence, value) => Some(format!(
                "fence {:#x} waited for {value}, reached {}",
                fence.addr(),
                crate::fence::completed(fence.as_this())
            )),
            Job::Value(queue, wait) => {
                // (only the end-of-work values the line's lists write are seen, not a shader's store)
                let mut writer = "no end-of-work value in the line meets it (a shader's store, the title's own write, or a submission not made yet)";
                let (mut behind_present, mut unknown) = (false, false);
                for job in left {
                    match job {
                        Job::Present(..) => behind_present = true,
                        Job::Lists(..) => unknown = true,
                        Job::Run(_, lists, order) | Job::Joined(_, lists, order, ..)
                            if order.iter().any(|&i| crate::host::will_meet(lists[i].host(), wait)) =>
                        {
                            writer = if behind_present {
                                "a submission behind a present writes it: the wait reaches across the present"
                            } else {
                                "a submission in the line writes it, with no present before it"
                            };
                            unknown = false;
                            break;
                        }
                        _ => {}
                    }
                }
                if unknown {
                    writer = "a submission not translated yet may write it";
                }
                let kind = super::kind_of(*queue);
                Some(format!("{} of queue {queue:#x} (kind {kind:?}); {writer}", wait.describe()))
            }
            _ => None,
        }
    }

    fn runs(&self) -> bool {
        matches!(self, Job::Run(..) | Job::Joined(..) | Job::Lists(..))
    }

    fn take_along(&mut self, next: Job) -> Result<Accepted, Job> {
        let (most, most_lists) = crate::host::joins();
        if most < 2 {
            return Err(next);
        }
        // Nothing but waits and signals that a submission may follow.
        let (queue, count, lists, signals) = match self {
            Job::Run(queue, lists, order) => (*queue, 1, (&*lists, &*order), &[][..]),
            Job::Joined(queue, lists, order, parts, signals) => (*queue, 1 + parts.len(), (&*lists, &*order), &signals[..]),
            _ => return Err(next),
        };
        let hosts = || lists.1.iter().map(|&i| lists.0[i].host());
        let refused = |why: usize| {
            STOPPED.set(why);
            NOT_JOINED[why].fetch_add(1, Relaxed)
        };
        let mut accepted = Accepted::default();
        match &next {
            Job::Value(_, wait) => {
                let met = wait.met();
                let ahead = !met && crate::host::late_met_known(wait) == Some(true);
                if !met && !ahead && !hosts().any(|list| crate::host::will_meet(list, wait)) {
                    refused(NJ_VALUE);
                    return Err(next);
                }
                // Met by a flight in the air: on a queue of its own the
                // submission would wait for it.
                if ahead && crate::host::two_queues::on() && !hosts().any(|list| crate::host::will_meet(list, wait)) {
                    crate::host::two_queues::value_passed(queue, wait);
                }
                accepted = Accepted::value(met);
            }
            Job::Wait(fence, value) => {
                let value = *value;
                let met = crate::fence::completed(fence.as_this()) >= value;
                if !met && !signals.iter().any(|(f, v)| f.addr() == fence.addr() && *v >= value) {
                    if late_fence_ahead(fence.addr(), value) {
                        accepted = Accepted::fence(false);
                    } else {
                        refused(NJ_FENCE);
                        return Err(next);
                    }
                } else {
                    accepted = Accepted::fence(met);
                }
            }
            Job::Signal(..) => {}
            Job::Run(_, more, order) => {
                let runs: Vec<&crate::host::HostList> = order.iter().map(|&i| more[i].host()).collect();
                if count >= most {
                    refused(NJ_PARTS);
                    return Err(next);
                }
                if lists.1.len() + runs.len() > most_lists {
                    refused(NJ_LISTS);
                    return Err(next);
                }
                if let Err(why) = crate::host::joinable(hosts(), &runs) {
                    refused(if why == crate::host::NOT_JOINED_STEPS { NJ_STEPS } else { NJ_READS });
                    return Err(next);
                }
            }
            Job::Joined(..) | Job::Present(..) | Job::Lists(..) | Job::SizeBarrier(..) => {
                refused(NJ_OTHER);
                return Err(next);
            }
        }
        let taken = std::mem::replace(self, Job::Run(0, Vec::new(), Vec::new()));
        let (queue, mut lists, mut order, mut parts, mut signals) = match taken {
            Job::Run(queue, lists, order) => (queue, lists, order, Vec::new(), Vec::new()),
            Job::Joined(queue, lists, order, parts, signals) => (queue, lists, order, parts, signals),
            other => {
                *self = other;
                return Err(next);
            }
        };
        accepted.runs = matches!(next, Job::Run(..));
        match next {
            Job::Run(_, more, then) => {
                parts.push(order.len());
                // (Room for both at once: each push of a joined list grew the
                // vectors, and a list moves its whole host side with it.)
                order.reserve(then.len());
                lists.reserve(more.len());
                order.extend(then.into_iter().map(|i| i + lists.len()));
                lists.extend(more);
                STATS[JOINED].fetch_add(1, Relaxed);
            }
            Job::Signal(fence, value) => signals.push((fence, value)),
            _ => {}
        }
        *self = Job::Joined(queue, lists, order, parts, signals);
        Ok(accepted)
    }

    fn go(self, forced: bool) {
        let began = Instant::now();
        let shows = self.shows();
        let _doing = crate::timeline::span(match self {
            Job::Run(..) => "the line: a submission",
            Job::Joined(..) => "the line: submissions joined",
            Job::Present(..) => "the line: a present",
            Job::Signal(..) => "the line: a signal",
            Job::SizeBarrier(..) => "the line: BVH size boundary",
            _ => "the line: a wait that is met",
        });
        if forced {
            STATS[FORCED].fetch_add(1, Relaxed);
            SIZE_FORCED_EPOCH.fetch_add(1, Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Forced, 1);
        }
        if matches!(self, Job::Run(..) | Job::Joined(..)) && front_ahead::joint_on() && !front_ahead::on() {
            // (Only where its lists were not begun in an earlier one's.)
            let mut mine = Vec::new();
            if self.facts(&mut mine) && mine.iter().any(Facts::open) {
                front_ahead::joint(&LANE.standing(&self));
            }
        }
        match self {
            // (A folded one is unfolded, never done.)
            Job::Wait(..) | Job::Lists(..) => {}
            Job::Value(queue, wait) => {
                if !forced {
                    crate::host::two_queues::value_passed(queue, &wait);
                }
            }
            Job::Run(queue, lists, order) => {
                crate::host::prep::dispatch(queue, STOPPED.get());
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || format!("RUN submission of {} lists (its thread's)", order.len()));
                let after = crate::host::two_queues::take_after(queue);
                crate::host::two_queues::for_title(super::kind_of(queue), after, || match crate::host::host() {
                    Some(host) => host.execute_late(lists, order),
                    None => drop(lists),
                });
                QUEUED.fetch_sub(1, Relaxed);
            }
            Job::Joined(queue, lists, order, parts, signals) => {
                crate::host::prep::dispatch(queue, STOPPED.get());
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || {
                    format!("RUN {} parts of submissions in one, {} lists (its thread's)", 1 + parts.len(), order.len())
                });
                let after = crate::host::two_queues::take_after(queue);
                crate::host::two_queues::for_title(super::kind_of(queue), after, || match crate::host::host() {
                    Some(host) => host.execute_parts(lists, order, &parts),
                    None => drop(lists),
                });
                // (A part that had no list is one all the same.)
                QUEUED.fetch_sub(1 + parts.len() as u64, Relaxed);
                for (fence, value) in signals {
                    if !crate::host::late_signal(fence.addr(), value) {
                        crate::fence::set(fence.as_this(), value);
                    }
                }
            }
            Job::SizeBarrier(barrier) => {
                // The previous jobs on this title queue have finished
                // sending; all their Run/Write items are now in LINE.
                let prefix = crate::host::size_prefix_snapshot().map(|(_, end)| end);
                barrier.publish(prefix, SIZE_FORCED_EPOCH.load(Relaxed));
            }
            Job::Signal(fence, value) => {
                if !crate::host::late_signal(fence.addr(), value) {
                    crate::fence::set(fence.as_this(), value);
                }
            }
            Job::Present(texture, overlay, shown) => {
                if let Some((texture, state)) = texture {
                    // (Where its lists were not translated when the title
                    // presented: the state they left it in.)
                    let state = if state == u32::MAX { texture.state.load(Relaxed) } else { state };
                    let over = overlay.as_ref().map(|(ov, ov_state)| {
                        let st = if *ov_state == u32::MAX { ov.state.load(Relaxed) } else { *ov_state };
                        (&ov.texture, st)
                    });
                    IN_PRESENT.set(true);
                    super::show_planes(&texture.texture, state, over, shown);
                    IN_PRESENT.set(false);
                }
                crate::host::early_bound();
                QUEUED.fetch_sub(1, Relaxed);
            }
        }
        // (The mark was this submission's alone.)
        crate::port_journal::set_mark(0);
        let took = began.elapsed();
        STATS[BUSY].fetch_add(took.as_micros() as u64, Relaxed);
        if shows {
            frame_stands(took);
        }
    }
}

static LANE: Lane<Job> = Lane::new();

thread_local! {
    /// This thread is inside a present job of the line ([`hold_present`]).
    static IN_PRESENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The present job being done leaves its count up ([`hold_present`]).
    static HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `VICTORY_PRESENT_BEHIND`: called by the present job's thread when the swap
/// chain's Present was queued on the send thread. Keeps this present counted in
/// the line until [`release_present`], so the title is let go no earlier than
/// when the call returned, as before (`VICTORY_SUBMIT_FRAMES` bounds the frames
/// in flight). `false` outside a present job of the line: the caller then holds
/// nothing.
pub(super) fn hold_present() -> bool {
    let inside = IN_PRESENT.get();
    HELD.set(inside);
    inside
}

/// The queueing failed after [`hold_present`]: counted as before.
pub(super) fn unhold_present() {
    HELD.set(false);
}

/// The queued Present ran (called on the send thread, which takes no lock of
/// the host's but this brief one): the present is no longer in the line.
pub(super) fn release_present() {
    let mut state = LANE.lock();
    state.presents -= 1;
    drop(state);
    LANE.moved.notify_all();
}

/// BVH compacted-size syncs whose submission was still blocked on another
/// queue's fence when `submit` returned; drained and settled at `present`
/// after that queue's `Signal` has been enqueued.
static DEFERRED_SIZE_SYNC: Mutex<Vec<(usize, u64, Vec<(u64, u64)>)>> = Mutex::new(Vec::new());

// Unlike the interval statistics, this epoch is never reset. A forced
// wait anywhere after admission conservatively disqualifies the receipt.
static SIZE_FORCED_EPOCH: AtomicU64 = AtomicU64::new(0);

struct SizeBarrier {
    admitted_epoch: u64,
    published: OnceLock<Option<(u64, bool)>>,
}

impl SizeBarrier {
    fn new(epoch: u64) -> Self {
        Self { admitted_epoch: epoch, published: OnceLock::new() }
    }

    fn publish(&self, prefix: Option<u64>, epoch: u64) {
        let _ = self.published.set(prefix.map(|p| (p, self.admitted_epoch == epoch)));
    }

    fn result(&self) -> Option<Option<(u64, bool)>> {
        self.published.get().copied()
    }
}

type DeferredPrefix = (std::sync::Arc<SizeBarrier>, Vec<(u64, u64)>);
static DEFERRED_SIZE_PREFIX: Mutex<Vec<DeferredPrefix>> = Mutex::new(Vec::new());

enum SizeSync {
    Pending,
    Settled { ordered: bool },
    Unavailable,
}

/// Wait only for this marker. If the lane cannot reach it, the only
/// retryable progress we can force here is landing already-sent flights.
/// A title queue signal that has not yet been submitted must not block
/// the lane worker or the submitting title thread indefinitely.
fn sync_size_prefix(barrier: &SizeBarrier) -> SizeSync {
    for _ in 0..8 {
        if LANE.scan_until(|| barrier.result().is_some()) {
            return match barrier.result() {
                Some(Some((prefix, ordered))) => {
                    crate::host::wait_size_prefix(prefix);
                    SizeSync::Settled { ordered }
                }
                _ => SizeSync::Unavailable,
            };
        }
        let Some((landed, sent)) = crate::host::size_prefix_snapshot() else {
            return SizeSync::Unavailable;
        };
        if landed >= sent {
            break;
        }
        // Earlier flights may meet a wait in front of the marker.
        crate::host::wait_size_prefix(sent);
    }
    // The final retry may have completed while the caller was landing.
    match barrier.result() {
        Some(Some((prefix, ordered))) => {
            crate::host::wait_size_prefix(prefix);
            SizeSync::Settled { ordered }
        }
        Some(None) => SizeSync::Unavailable,
        None => SizeSync::Pending,
    }
}

/// Submissions and presents in the line that have not been given to the host
/// yet.
static QUEUED: AtomicU64 = AtomicU64::new(0);

/// Since the last frame-rate line: submissions put in the line, presents, the
/// times they found things in it (the sum of their numbers) and the most; what
/// threads of the title waited, in microseconds, for room in the line, at a
/// present, and for a drain, and the drains; what our thread worked; waits
/// not met at a present; parts joined; what our thread spent taking the
/// lists of submissions whose translation was done out of the line.
static STATS: [AtomicU64; 27] = [const { AtomicU64::new(0) }; 27];
const RUNS: usize = 0;
const PRESENTS: usize = 1;
const DEPTH: usize = 2;
const DEEPEST: usize = 3;
const ROOM: usize = 4;
const AT_PRESENT: usize = 5;
const DRAINING: usize = 6;
const DRAINS: usize = 7;
const BUSY: usize = 8;
const FORCED: usize = 9;
/// Parts prepared together with the one before them.
const JOINED: usize = 10;
/// Microseconds of [`Lane::unfold`] (the lists detached, new host lists
/// given to the title's lists), under the line's lock and not in [`BUSY`].
const UNFOLDING: usize = 11;
/// Microseconds our thread stood in [`Lane::serve`]'s waits: with nothing in
/// the line (the title has not given it anything), and with entries in it
/// that are not free to run (a fence, a memory value or a translation not
/// met: the 1 ms looks). Together they are most of what the submitting
/// thread's "between its submissions" is when it runs almost nothing.
const IDLE_EMPTY: usize = 12;
const IDLE_STUCK: usize = 13;
/// Microseconds of those stands spent looking again without sleeping ([`line_spin`]).
const SPUN: usize = 14;
/// Stands at a wait that ended with an entry run.
const STANDS: usize = 15;
/// Microseconds of the stands (IDLE_STUCK) by what the oldest head stood at when the last look found
/// nothing free: 0 anything else, 1 a fence, 2 a memory value, 3 a translation not done; and the
/// stands that ended with an entry run, by the same.
const STAND_US: usize = 16;
const STAND_N: usize = 20;
/// Microseconds of the stands with a head that waited for a translation, whichever head was oldest.
const STAND_LISTS_ANY: usize = 24;
/// Stands for a list translation (docs/findings-list-next-2026-12-22.md, step 1): the states of
/// [`crate::list::thin::stand_state`] when the oldest head is the one that waits, and after them
/// the stands with such a head behind an older one that waits for something else.
const LIST_STATES: usize = 5;
const LIST_BEHIND: usize = 4;
/// Microseconds of them in the frame now going; its present's job closes it.
static LIST_OF_FRAME: [AtomicU64; LIST_STATES] = [const { AtomicU64::new(0) }; LIST_STATES];
/// Since the world began, never reset: the same in the frames the present did not hold (0) and
/// held (1), and how many of each there were.
static LIST_US: [[AtomicU64; LIST_STATES]; 2] = [const { [const { AtomicU64::new(0) }; LIST_STATES] }; 2];
static LIST_FRAMES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// A present's job this long holds its frame (the card's queue, or the frame cap): the line had
/// that much time to spare. As `scripts/flight/list_waits.py` reads it.
const PRESENT_HOLDS: Duration = Duration::from_millis(10);
/// How often the line says what it has of them.
const LIST_SAY: Duration = Duration::from_secs(60);
/// The same in the flight recorder's seconds (a dump holds the last 600): microseconds by state,
/// and the frames, apart for those the present did not hold and held.
static LIST_COUNTERS: [[crate::flight::Counter; LIST_STATES]; 2] = {
    use crate::flight::Counter;
    [
        [
            Counter::new("line.list_in_ready_free_us"),
            Counter::new("line.list_translating_free_us"),
            Counter::new("line.list_parked_free_us"),
            Counter::new("line.list_unscheduled_free_us"),
            Counter::new("line.list_behind_wait_free_us"),
        ],
        [
            Counter::new("line.list_in_ready_held_us"),
            Counter::new("line.list_translating_held_us"),
            Counter::new("line.list_parked_held_us"),
            Counter::new("line.list_unscheduled_held_us"),
            Counter::new("line.list_behind_wait_held_us"),
        ],
    ]
};
static FRAME_COUNTERS: [crate::flight::Counter; 2] =
    [crate::flight::Counter::new("line.frames_free"), crate::flight::Counter::new("line.frames_held")];
/// Fence waits that went on at once behind a signal in the air (`VICTORY_LATE_FENCE`).
const FENCE_LATE: usize = 25;
/// Microseconds of the stands (IDLE_STUCK) in which no head waited for a fence or a memory value
/// ([`Work::polled`]): the ones the spin of [`line_spin`] is left out of, so what it saves is within them.
const STAND_ALONE: usize = 26;
/// What the last look that found nothing free saw: the oldest head's cause in the low 4 bits, a mask
/// of the causes of all heads above them. Written by the line's thread alone.
static BLOCKED: AtomicUsize = AtomicUsize::new(0);
/// Of that look: the oldest head stood for a translation and its first list was translated
/// ([`Work::ready_prefix`]). Written and read by the line's thread alone.
static READY_PREFIX: AtomicBool = AtomicBool::new(false);

/// Adds a stand's microseconds to [`STAND_US`] (called from the line's thread).
fn stood_by(us: u64) {
    let blocked = BLOCKED.load(Relaxed);
    STATS[STAND_US + (blocked & 15)].fetch_add(us, Relaxed);
    // In the flight record, the stands for a translation, and of them those where the oldest
    // submission's first list was translated already: what sending a submission's translated
    // lists ahead of the rest could take off the line at most.
    if blocked & 15 == 3 {
        crate::tally!("line.stand_lists_us", us);
        if READY_PREFIX.load(Relaxed) {
            crate::tally!("line.stand_lists_ready_prefix_us", us);
        }
    }
    if (blocked >> 4) & (1 << 3) != 0 {
        STATS[STAND_LISTS_ANY].fetch_add(us, Relaxed);
    }
    let Some(state) = (blocked >> 8).checked_sub(1) else { return };
    if blocked & 15 != 3 {
        LIST_OF_FRAME[LIST_BEHIND].fetch_add(us, Relaxed);
        return;
    }
    // A list thread may have taken it while the line slept.
    let taken = (state == crate::list::thin::STAND_IN_READY)
        .then(crate::list::thin::watched_taken_us_ago)
        .flatten()
        .map_or(0, |ago| ago.min(us));
    LIST_OF_FRAME[crate::list::thin::STAND_TRANSLATING].fetch_add(taken, Relaxed);
    LIST_OF_FRAME[state].fetch_add(us - taken, Relaxed);
}

/// A present's job ended after `took` (the line's thread): the stands of the frame it closes go to
/// the frames the present held or to the others, and once a minute the line says what it has.
///
/// A plain line on stdout, not through the log's filter: the player's is WARN, and this is not a
/// fault. The launcher sends stdout to the run's log.
fn frame_stands(took: Duration) {
    let of_frame: [u64; LIST_STATES] = std::array::from_fn(|i| LIST_OF_FRAME[i].swap(0, Relaxed));
    // (Loading screens are not the frames asked about.)
    if !crate::freeze::in_world() {
        return;
    }
    crate::heapfeed::frame_said();
    let held = usize::from(took >= PRESENT_HOLDS);
    LIST_FRAMES[held].fetch_add(1, Relaxed);
    FRAME_COUNTERS[held].add(0);
    for (i, us) in of_frame.into_iter().enumerate() {
        if us != 0 {
            LIST_US[held][i].fetch_add(us, Relaxed);
            LIST_COUNTERS[held][i].add(us);
        }
    }
    thread_local! {
        static SAID: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    }
    let now = Instant::now();
    match SAID.get() {
        None => SAID.set(Some(now)),
        Some(said) if now.duration_since(said) >= LIST_SAY => {
            SAID.set(Some(now));
            use std::io::Write as _;
            // (A closed stdout must not end the line's thread, as `println!` would.)
            let _ = writeln!(std::io::stdout(), "submit line:   {}", list_stands_text());
        }
        Some(_) => {}
    }
}

/// The stands for a list translation since the world began, in words.
fn list_stands_text() -> String {
    let of = |held: usize| {
        let frames = LIST_FRAMES[held].load(Relaxed);
        let ms: [f64; LIST_STATES] =
            std::array::from_fn(|i| LIST_US[held][i].load(Relaxed) as f64 / 1000.0 / frames.max(1) as f64);
        format!(
            "{frames} frames: {:.3} in the ready queue, {:.3} being translated, {:.3} parked at its close, {:.3} with no \
             translator; {:.3} more behind a wait for something else",
            ms[0], ms[1], ms[2], ms[3], ms[LIST_BEHIND]
        )
    };
    format!(
        "since the world began, ms a frame it stood for a list not translated, by where that list was. Present did not \
         hold, {}. Present held (its job took {} ms or more), {}.",
        of(0),
        PRESENT_HOLDS.as_millis(),
        of(1)
    )
}

/// `VICTORY_LINE_SPIN=1` (off by default, live with `VICTORY_AB`): the line thread, standing at a
/// wait nothing announces (a memory value the title's CPU writes: no call of ours tells the line;
/// [`Work::polled`], so not a stand at translations alone, which wake it), looks
/// at the line again every [`SPIN_EVERY`] for the first `VICTORY_LINE_SPIN_US` (default 1500) of the
/// stand, instead of a timed wait of 1 ms that comes back 1 to 2 ms later. Where the bytes are: none;
/// this changes when the line looks at what it looked at before, and what it runs is what it ran, in the
/// same order, once the same checks have passed. Who reads it: the line thread, alone; it burns that
/// core while it spins, the thread being at the highest priority. Evidence for the idea: in the street
/// save the line is busy 14.1 to 16.1 ms and stands 2.5 to 3.0 ms a frame (nn8-1203-1203-0850), and
/// its cycle is the frame. The A/B reads in the line's stats: stood ms a frame, and spun ms.
fn line_spin() -> Option<Duration> {
    static US: OnceLock<Duration> = OnceLock::new();
    let us = *US.get_or_init(|| Duration::from_micros(number("VICTORY_LINE_SPIN_US").unwrap_or(1500) as u64));
    // `VICTORY_ADAPT` (off): a third of it while the processors are nearly all busy (this thread is at the
    // highest priority and takes a core of the title's for what it spins).
    crate::toggled_off!("VICTORY_LINE_SPIN").then_some(if crate::cpus::saturated() { us / 3 } else { us })
}

/// `VICTORY_LATE_FENCE=1` (off by default, live with `VICTORY_AB`): a queue's wait for a fence that a signal
/// already put behind flights in the air will set ([`crate::host::late_fence_pending`]) counts as met, as
/// a wait for a memory value that a flight's bottom-of-pipe write meets does ([`crate::host::late_met`]):
/// the part behind it goes to the card behind those flights, on the one host queue (so the order the wait
/// asks for is the order the card runs them in), and the line no longer stands until the relay has landed
/// the flights and set the fence. Where the bytes are: none move earlier or more than before. What the
/// title is told does not change: the fence is still set at the landing, never earlier. Rule 1 and 2:
/// what the part behind the wait reads of title memory a flight's shaders may write is held by the late
/// points that apply to every submission sent behind flights ([`crate::host::late`], points 2 and 3), not by
/// this wait; what we owe the title is settled before we tell it, as before. Not with two host queues
/// (`VICTORY_ASYNC_QUEUE`: the part would have to wait for the flight on the card, as `value_passed` does
/// for values), and only with [`crate::host::late`] on. The A/B reads in the line's stats: stood ms a
/// frame at fences, and the fence waits that went on ahead.
fn late_fence() -> bool {    crate::toggled_off!("VICTORY_LATE_FENCE") && !crate::host::two_queues::on()
}

/// Whether the wait for `value` of `fence` goes on behind the signal in the air (`VICTORY_LATE_FENCE`),
/// counting it.
fn late_fence_ahead(fence: usize, value: u64) -> bool {
    let ahead = late_fence_pending(fence, value);
    if ahead {
        STATS[FENCE_LATE].fetch_add(1, Relaxed);
    }
    ahead
}

/// [`late_fence_ahead`] without the count.
fn late_fence_pending(fence: usize, value: u64) -> bool {
    late_fence() && crate::host::late_fence_pending(fence, value)
}

/// How often a spinning line looks again.
const SPIN_EVERY: Duration = Duration::from_micros(20);

/// How long the line stands at waits nothing meets before it says where its queues stand ([`Lane::stood_long`]).
const STUCK_SAY: Duration = Duration::from_secs(4);

/// Since the last frame-rate line: why the submission being prepared took
/// nothing more along ([`Lane::step`], `Job::take_along`): nothing behind it
/// in its queue yet, the next one's lists not translated yet, a memory value
/// or a fence not met, the most parts or lists, a step of the next writes
/// title memory, it reads what those before write, anything else.
static NOT_JOINED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const NJ_EMPTY: usize = 0;
const NJ_UNTRANSLATED: usize = 1;
const NJ_VALUE: usize = 2;
const NJ_FENCE: usize = 3;
const NJ_PARTS: usize = 4;
const NJ_LISTS: usize = 5;
const NJ_STEPS: usize = 6;
const NJ_READS: usize = 7;
const NJ_OTHER: usize = 8;

// `crate::host::prep` judges a group by why the join of the one before it
// stopped, by these numbers.
const _: () = assert!(
    NJ_VALUE == crate::host::prep::STOP_VALUE
        && NJ_FENCE == crate::host::prep::STOP_FENCE
        && NJ_OTHER == crate::host::prep::STOP_OTHER
);

thread_local! {
    /// Why the join of the submission this thread is about to prepare
    /// stopped (`NJ_*`; `usize::MAX`: none was refused: joins are off, the
    /// entry is not a submission, or it was forced). Told to
    /// `crate::host::prep` for its model.
    static STOPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// How many submissions may be in the line when a submit call returns
/// (`VICTORY_SUBMIT_DEPTH`; 64: about two frames of the title's).
fn runs_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| number("VICTORY_SUBMIT_DEPTH").unwrap_or(64).max(1))
}

/// How many presents may be in the line when a present call returns
/// (`VICTORY_SUBMIT_FRAMES`; 1: the frame before is sent, this one may not be;
/// 0: both are).
fn frames_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| number("VICTORY_SUBMIT_FRAMES").unwrap_or(1))
}

fn number(name: &str) -> Option<usize> {
    std::env::var(name).ok()?.trim().parse().ok()
}

thread_local! {
    /// This is the thread that does what is in the line.
    static OURS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether submissions are prepared by a thread of ours
/// (`VICTORY_ASYNC_SUBMIT=1`; needs flights with the present sent ahead, as
/// the relay has them, and lists cut at their waits).
pub(super) fn on() -> bool {
    // Diagnostics: on and off while the title runs (`crate::ab`).
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_ASYNC_SUBMIT") {
        return on && started();
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        (std::env::var_os("VICTORY_ASYNC_SUBMIT").is_some_and(|v| v == "1") || crate::list::thin::wanted()) && started()
    })
}

/// The line is about to be left for the way without it: everything in it is
/// done first. (At a present, by the title's thread that submits.)
#[cfg(feature = "ab")]
pub(super) fn leave() {
    LANE.wait_presents(0);
    LANE.drain();
}

/// Starts the thread, once: whether there is one.
fn started() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !crate::host::late_free_present() || !super::cuts() {
            tracing::warn!(id = "E-GPU-QUEUE-BEHIND-VICTORY-ASYNC-SUBMIT-1", "VICTORY_ASYNC_SUBMIT=1 needs the relay and lists cut at their waits: submissions are prepared by the thread that makes them");
            return false;
        }
        let worker = || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
            // SAFETY: this thread's own priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            crate::cores::keep_on_fast_cores("victory-submit");
            // VICTORY_SUBMIT_CORE: a core of its own, after the general asks above.
            crate::placement::place_submit("victory-submit");
            // VICTORY_CORE_SPLIT: the last core, from level 1.
            crate::cores::place_split("victory-submit", 1);
            OURS.set(true);
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| LANE.serve()));
            if ended.is_err() {
                // Nothing would ever be sent again, and the title's thread
                // would stand at its next present for good.
                crate::host::fail(format_args!("the thread that prepares and sends submissions panicked"));
            }
        };
        match std::thread::Builder::new().name("victory-submit".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!(
                    frames = frames_most(),
                    runs = runs_most(),
                    "submissions are prepared and sent by a thread of ours, not by the thread that submits (VICTORY_ASYNC_SUBMIT=1)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-QUEUE-BEHIND-THREAD-PREPARE-SUBMISSIONS-THREADS", "no thread to prepare submissions: the threads that make them do");
                false
            }
        }
    })
}

/// Submissions in the line that the host has not begun
/// (`crate::host::retire` waits for them too).
pub(super) fn queued() -> u64 {
    QUEUED.load(Relaxed)
}

/// Something a queue may stand at moved.
pub(super) fn wake() {
    LANE.wake();
}

/// This thread does work the line waits for.
pub(super) fn no_drain_here() {
    OURS.set(true);
}

/// Before something that has to see the submissions made so far sent: they
/// are, as far as they are free to run. Not on our own thread, which is
/// inside one of them.
pub(super) fn drain() {
    if OURS.get() {
        return;
    }
    let began = Instant::now();
    LANE.drain();
    STATS[DRAINING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    STATS[DRAINS].fetch_add(1, Relaxed);
}

/// Alternates draining `LANE` and settling GPU flights until `queue` has no
/// entries left with number `<= ticket`, or until an iteration makes neither
/// lane nor flight progress (e.g., waiting on a cross-queue signal not yet
/// submitted by the title). Returns `true` if `ticket` has left the lane and
/// landed.
fn sync_queue_ticket(queue: usize, ticket: u64) -> bool {
    for _ in 0..8 {
        let left_before = LANE.count_up_to(queue, ticket);
        let finished_before = crate::host::finished_flights();
        LANE.drain();
        crate::host::settle_for_present();
        let left_after = LANE.count_up_to(queue, ticket);
        let finished_after = crate::host::finished_flights();
        if left_after == 0 {
            return true;
        }
        if left_after == left_before && finished_after == finished_before {
            return false;
        }
    }
    LANE.count_up_to(queue, ticket) == 0
}

/// A submission of `lists` to queue `this`.
pub(super) fn submit(this: This, lists: &[This], origin: u64) {
    let queue = this as usize;
    front_ahead::start();
    if crate::list::thin::on() {
        let (recordings, size_queries) = crate::list::thin::submitted(lists, origin);
        if recordings.is_empty() {
            return;
        }
        let before = QUEUED.fetch_add(1, Relaxed);
        STATS[DEPTH].fetch_add(before, Relaxed);
        STATS[DEEPEST].fetch_max(before + 1, Relaxed);
        let prefix_enabled = crate::host::size_prefix_enabled();
        if !size_queries.is_empty() && prefix_enabled
            && crate::memory::needs_size_sync(&size_queries)
        {
            let barrier = std::sync::Arc::new(SizeBarrier::new(SIZE_FORCED_EPOCH.load(Relaxed)));
            let ticket = LANE.push_ticket(queue, [Job::Lists(queue, recordings), Job::SizeBarrier(barrier.clone())]);
            let _waiting = crate::timeline::span("a submission waits for BVH compacted sizes to land");
            // The exact same-queue recording prefix, not every folded job in LANE.
            LANE.translate_size_predecessors(queue, ticket);
            match sync_size_prefix(&barrier) {
                SizeSync::Settled { ordered: true } => crate::memory::record_synced_sizes(&size_queries),
                SizeSync::Pending => DEFERRED_SIZE_PREFIX.lock().unwrap_or_else(|e| e.into_inner()).push((barrier, size_queries)),
                SizeSync::Settled { ordered: false } | SizeSync::Unavailable => {
                    tracing::warn!("BVH size prefix was not qualified; no size-sync receipt");
                }
            }
            return;
        }
        let ticket = LANE.push_ticket(queue, [Job::Lists(queue, recordings)]);
        if !size_queries.is_empty() && !prefix_enabled
            && crate::memory::needs_size_sync(&size_queries)
        {
            let _waiting = crate::timeline::span("a submission waits for BVH compacted sizes to land");
            if sync_queue_ticket(queue, ticket) {
                crate::memory::record_synced_sizes(&size_queries);
            } else {
                // Blocked behind another queue's signal not yet submitted in
                // this frame; finish settling it at `present` once that signal
                // is in the lane.
                DEFERRED_SIZE_SYNC
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((queue, ticket, size_queries));
            }
            return;
        }
        room(before + 1);
        return;
    }
    let jobs = jobs_of(this, lists);
    let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
    let before = QUEUED.fetch_add(runs, Relaxed);
    STATS[RUNS].fetch_add(runs, Relaxed);
    STATS[DEPTH].fetch_add(before, Relaxed);
    STATS[DEEPEST].fetch_max(before + runs, Relaxed);
    LANE.push(queue, jobs);
    room(before + runs);
}

/// Waits for room in the line, with `queued` submissions in it.
fn room(queued: u64) {
    if queued > runs_most() as u64 {
        let began = Instant::now();
        let _waiting = crate::timeline::span("a submission waits for room in the line");
        LANE.wait_runs(runs_most());
        STATS[ROOM].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }
}

/// What a submission of `lists` is in the line.
fn jobs_of(this: This, lists: &[This]) -> Vec<Job> {
    let queue = this as usize;
    // In one piece up to the first list that waits for a memory value, as
    // `super::submit_cut` runs them; the rest part by part.
    let first = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
    #[cfg(feature = "diagnostics")]
    crate::capture::op(queue, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {} lists {named:?} to the line (the first {first} in one piece)",
            super::queue(this).kind
        )
    });
    let mut jobs: Vec<Job> = Vec::new();
    if first > 0 {
        let (taken, order) = crate::list::detach(&lists[..first]);
        jobs.push(Job::Run(queue, taken, order));
    }
    if first < lists.len() {
        for (waits, taken, order) in crate::list::detach_parts(&lists[first..]) {
            jobs.extend(waits.into_iter().map(|wait| Job::Value(queue, wait)));
            jobs.push(Job::Run(queue, taken, order));
        }
    }
    jobs
}

/// A signal of queue `this`: behind what it has in the line; if that is
/// nothing, behind the flights in the air, or now.
pub(super) fn signal(this: This, fence: This, value: u64) {
    #[cfg(feature = "ab")]
    crate::fence::promise(fence, value);
    LANE.push_behind(this as usize, false, Job::Signal(crate::fence::OwnedFence::retain(fence), value), || {
        if !crate::host::late_signal(fence as usize, value) {
            crate::fence::set(fence, value);
        }
    });
}

/// Queue `this` waits for `fence`: nothing if it has nothing in the line and
/// the fence is there already.
pub(super) fn wait(this: This, fence: This, value: u64) {
    let always = crate::fence::completed(fence) < value;
    LANE.push_behind(this as usize, always, Job::Wait(crate::fence::OwnedFence::retain(fence), value), || {});
}

/// A present on queue `this` of `texture`, in the state the lists recorded so
/// far leave it in.
pub(super) fn present(
    this: This,
    texture: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    overlay: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    shown: super::Shown,
) {
    #[cfg(feature = "ab")]
    crate::burn::spin(crate::toggled_off!("VICTORY_BURN_TITLE"), 16);
    #[cfg(feature = "ab")]
    if crate::toggled_off!("VICTORY_BURN_CARD")
        && let Some(host) = crate::host::host()
    {
        crate::host::awake::burn(host);
    }
    QUEUED.fetch_add(1, Relaxed);
    STATS[PRESENTS].fetch_add(1, Relaxed);
    LANE.push(this as usize, [Job::Present(texture, overlay, shown)]);
    let deferred: Vec<_> = {
        let mut guard = DEFERRED_SIZE_SYNC.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut *guard)
        }
    };
    let prefix_deferred = std::mem::take(&mut *DEFERRED_SIZE_PREFIX.lock().unwrap_or_else(|e| e.into_inner()));
    let began = Instant::now();
    {
        let _waiting = crate::timeline::span("a present waits for the one before it to be sent");
        if !deferred.is_empty() || !prefix_deferred.is_empty() {
            LANE.wait_presents(0);
            if !deferred.is_empty() {
                // Legacy path: do not certify a ticket that is still in the lane.
                let (ready, pending): (Vec<_>, Vec<_>) = deferred.into_iter()
                    .partition(|(q, ticket, _)| LANE.count_up_to(*q, *ticket) == 0);
                crate::host::settle_for_present();
                for (_, _, queries) in ready {
                    crate::memory::record_synced_sizes(&queries);
                }
                DEFERRED_SIZE_SYNC.lock().unwrap_or_else(|e| e.into_inner()).extend(pending);
            }
            for (barrier, queries) in prefix_deferred {
                match sync_size_prefix(&barrier) {
                    SizeSync::Settled { ordered: true } => crate::memory::record_synced_sizes(&queries),
                    SizeSync::Pending => DEFERRED_SIZE_PREFIX.lock().unwrap_or_else(|e| e.into_inner()).push((barrier, queries)),
                    SizeSync::Settled { ordered: false } | SizeSync::Unavailable => {
                        tracing::warn!("deferred BVH size prefix was not qualified; no size-sync receipt");
                    }
                }
            }
        } else {
            LANE.wait_presents(frames_most());
        }
    }
    STATS[AT_PRESENT].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    crate::title_split::at_present(began.elapsed().as_micros() as u64);
}

/// Milliseconds since the last line that took them: what
/// the thread worked, stood with nothing in the line, stood with entries not free to run, what the title
/// waited at presents and for room; then submissions and those joined.
#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
pub(crate) fn since_start() -> [u64; 7] {
    [BUSY, IDLE_EMPTY, IDLE_STUCK, AT_PRESENT, ROOM, RUNS, JOINED].map(|i| {
        let v = STATS[i].load(Relaxed);
        if i == RUNS || i == JOINED { v } else { v / 1000 }
    })
}

/// For the frame-rate line.
pub(super) fn line(frames: f64) {
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
    let ms = |i: usize| s[i] / 1000.0 / frames;
    tracing::info!(
        "submissions prepared by a thread of ours, per frame (VICTORY_ASYNC_SUBMIT): {:.1} in {:.1} presents, {:.1} in the line \
         when one was added (at most {:.0}); that thread worked {:.1} ms, and {:.2} ms more taking translated lists out of the \
         line (under its lock); threads of the title waited {:.1} ms for room in the \
         line, {:.1} ms at presents, {:.1} ms in {:.1} drains; waits not met at a present {:.2}; {:.1} of the \
         submissions were prepared together with the one before them (VICTORY_JOIN_PARTS)",
        s[RUNS] / frames,
        s[PRESENTS] / frames,
        s[DEPTH] / s[RUNS].max(1.0),
        s[DEEPEST],
        ms(BUSY),
        ms(UNFOLDING),
        ms(ROOM),
        ms(AT_PRESENT),
        ms(DRAINING),
        s[DRAINS] / frames,
        s[FORCED] / frames,
        s[JOINED] / frames
    );
    tracing::info!(
        "that thread stood {:.1} ms a frame with nothing in the line and {:.1} ms with entries in it that were not free to run \
         (a fence, memory value or translation not met), in waits of Lane::serve; its \"between submissions\" time with no \
         processor time is these (and the lane's looks); of the second, {:.2} ms were spent looking again without sleeping and \
         {:.1} stands ended with an entry run (VICTORY_LINE_SPIN); {:.2} ms of the second were at translations alone, not looked \
         at again without sleeping",
        ms(IDLE_EMPTY),
        ms(IDLE_STUCK),
        ms(SPUN),
        s[STANDS] / frames,
        ms(STAND_ALONE)
    );
    tracing::info!(
        "stands of that thread by what its oldest entry stood at, ms a frame (stands ended with an entry run a frame): \
         {:.2} ({:.1}) a fence, {:.2} ({:.1}) a memory value, {:.2} ({:.1}) a translation not done, {:.2} ({:.1}) anything else; \
         {:.2} ms with some entry waiting for a translation; {:.1} fence waits a frame went on behind a signal in the air \
         (VICTORY_LATE_FENCE)",
        ms(STAND_US + 1),
        s[STAND_N + 1] / frames,
        ms(STAND_US + 2),
        s[STAND_N + 2] / frames,
        ms(STAND_US + 3),
        s[STAND_N + 3] / frames,
        ms(STAND_US),
        s[STAND_N] / frames,
        ms(STAND_LISTS_ANY),
        s[FENCE_LATE] / frames
    );
    tracing::info!("that thread's stands for a translation: {}", list_stands_text());
    let n: Vec<f64> = NOT_JOINED.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "submissions that took nothing more along, per frame, by why: {:.1} nothing behind them yet, {:.1} the next not translated yet,          {:.1} a memory value not met, {:.1} a fence not met, {:.1} the most parts, {:.1} the most lists, {:.1} the next writes title memory,          {:.1} the next reads what they write, {:.1} anything else (VICTORY_JOIN_PARTS, VICTORY_JOIN_LISTS)",
        n[0], n[1], n[2], n[3], n[4], n[5], n[6], n[7], n[8]
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    type Log = Arc<Mutex<Vec<String>>>;

    enum Predicate {
        Fence(usize, u64),
        Value(crate::list::ValueWait, Arc<AtomicU64>),
    }

    impl Predicate {
        fn met(&self) -> bool {
            match self {
                &Self::Fence(fence, value) => crate::fence::completed(fence as This) >= value,
                Self::Value(wait, _) => wait.met(),
            }
        }

        fn write(&self, value: u64) {
            match self {
                &Self::Fence(fence, _) => crate::fence::set(fence as This, value),
                Self::Value(_, memory) => memory.store(value, Relaxed),
            }
        }

        fn accepted(&self, met: bool) -> Accepted {
            match self {
                Self::Fence(..) => Accepted::fence(met),
                Self::Value(..) => Accepted::value(met),
            }
        }

        fn signalled_by(&self, signals: &[(usize, u64)]) -> bool {
            matches!(self, Self::Fence(fence, value) if signals.iter().any(|(f, v)| f == fence && v >= value))
        }
    }

    enum Change {
        None,
        PublishOnJoin,
        ResetAfterRead,
    }

    /// Changes real label/fence bytes at a chosen boundary, without thread
    /// timing. The label's owner outlives every read through ValueWait.
    struct Probe {
        predicate: Predicate,
        change: Change,
        in_flight: bool,
        reads: AtomicU64,
    }

    impl Probe {
        fn label(wide: bool, initial: u64, change: Change, in_flight: bool) -> Arc<Self> {
            let memory = Arc::new(AtomicU64::new(initial));
            let wait = crate::list::ValueWait::test_equal(memory.as_ptr() as u64, 1, wide);
            Arc::new(Self { predicate: Predicate::Value(wait, memory), change, in_flight, reads: AtomicU64::new(0) })
        }

        fn fence(initial: u64, change: Change) -> Arc<Self> {
            let f = fence();
            crate::fence::set(f as This, initial);
            Arc::new(Self { predicate: Predicate::Fence(f, 1), change, in_flight: false, reads: AtomicU64::new(0) })
        }

        fn observe(&self, joining: bool) -> bool {
            if joining && matches!(self.change, Change::PublishOnJoin) {
                self.predicate.write(1);
            }
            self.reads.fetch_add(1, Relaxed);
            let met = self.predicate.met();
            if matches!(self.change, Change::ResetAfterRead) {
                self.predicate.write(0);
            }
            met
        }
    }

    enum Asked {
        Wait(usize, u64),
        Probe(Arc<Probe>),
    }

    /// A job of a test: what it stands at, and what it does.
    enum T {
        /// Stands until the fence has the value.
        Wait(usize, u64),
        Probe(Arc<Probe>),
        Marker(Arc<OnceLock<u64>>),
        Run(&'static str, Log),
        /// Runs once the gate is open: a submission that takes long.
        Slow(&'static str, Log, Arc<(Mutex<bool>, Condvar)>),
        Signal(usize, u64, Log),
        Present(&'static str, Log),
        /// Takes others of its kind, waits that are met, and signals along.
        Group(Vec<&'static str>, Log, Vec<(usize, u64)>),
    }

    impl Work for T {
        type Ask = Asked;
        fn ask(&self) -> Option<Asked> {
            match self {
                &T::Wait(fence, value) => Some(Asked::Wait(fence, value)),
                T::Probe(probe) => Some(Asked::Probe(probe.clone())),
                _ => None,
            }
        }
        fn ready(ask: &Asked) -> (bool, Accepted) {
            match ask {
                &Asked::Wait(fence, value) => {
                    let met = crate::fence::completed(fence as This) >= value;
                    (met, Accepted::fence(met))
                }
                Asked::Probe(probe) => {
                    let met = probe.observe(false);
                    (met || probe.in_flight, probe.predicate.accepted(met))
                }
            }
        }
        fn shows(&self) -> bool {
            matches!(self, T::Present(..))
        }
        fn runs(&self) -> bool {
            matches!(self, T::Run(..) | T::Slow(..) | T::Group(..))
        }
        fn take_along(&mut self, next: T) -> Result<Accepted, T> {
            let T::Group(names, _, signals) = self else {
                return Err(next);
            };
            match next {
                T::Group(more, ..) if names.len() < 3 => {
                    names.extend(more);
                    Ok(Accepted { runs: true, ..Accepted::default() })
                }
                T::Wait(f, v) => {
                    let met = crate::fence::completed(f as This) >= v;
                    if met || signals.iter().any(|&(fence, value)| fence == f && value >= v) {
                        Ok(Accepted::fence(met))
                    } else {
                        Err(T::Wait(f, v))
                    }
                }
                T::Probe(probe) => {
                    let met = probe.observe(true);
                    if met || probe.in_flight || probe.predicate.signalled_by(signals) {
                        Ok(probe.predicate.accepted(met))
                    } else {
                        Err(T::Probe(probe))
                    }
                }
                T::Signal(f, v, _) => {
                    signals.push((f, v));
                    Ok(Accepted::default())
                }
                other => Err(other),
            }
        }
        fn go(self, forced: bool) {
            match self {
                T::Wait(..) | T::Probe(..) => {
                    if forced {
                        FORCED_HERE.with(|f| f.set(f.get() + 1));
                    }
                }
                T::Marker(marker) => { let _ = marker.set(7); }
                T::Run(name, log) | T::Present(name, log) => log.lock().unwrap().push(name.into()),
                T::Slow(name, log, gate) => {
                    let mut open = gate.0.lock().unwrap();
                    while !*open {
                        open = gate.1.wait(open).unwrap();
                    }
                    log.lock().unwrap().push(name.into());
                }
                T::Signal(fence, value, log) => {
                    log.lock().unwrap().push(format!("signal {value}"));
                    crate::fence::set(fence as This, value);
                }
                T::Group(names, log, signals) => {
                    log.lock().unwrap().push(names.join("+"));
                    for (fence, value) in signals {
                        crate::fence::set(fence as This, value);
                    }
                }
            }
        }
        fn mark_now() -> u64 {
            NOW.get()
        }
        fn stuck_after() -> Option<Duration> {
            RELEASE_AFTER.get()
        }
        fn mark_later() -> u64 {
            LATER.get()
        }
        fn marked(&mut self, mark: u64) {
            let name = match self {
                T::Run(name, _) | T::Slow(name, ..) => name.to_string(),
                T::Group(names, ..) => names.join("+"),
                _ => "?".into(),
            };
            MARKS.with(|m| m.borrow_mut().push((name, mark)));
        }
    }

    thread_local! {
        static FORCED_HERE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        /// What [`Work::mark_now`] and [`Work::mark_later`] give in a test.
        static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static LATER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        /// What [`Work::stuck_after`] gives in a test.
        static RELEASE_AFTER: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
        /// The marks submissions were done with, by name.
        static MARKS: std::cell::RefCell<Vec<(String, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Renderer port #7: a submission is done with the mark taken when it
    /// was put in the line, or, behind a wait of its queue, at least the one
    /// taken when that wait went (what is behind a wait may be written only
    /// before it is met); one taken along with others, the highest of all.
    #[test]
    fn a_submission_needs_what_was_written_before_it_and_its_queues_waits() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        NOW.set(5);
        lane.push(1, [run("a")]);
        NOW.set(6);
        lane.push(1, [T::Wait(f, 1), run("b")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("a".to_string(), 5)], "b stands at its wait");
        // The wait is met later; what b reads may have been written just
        // before that.
        LATER.set(9);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(MARKS.take(), [("b".to_string(), 9)]);
        // Another queue went past no wait; this one did, for good.
        NOW.set(7);
        lane.push(2, [run("c")]);
        NOW.set(3);
        lane.push(1, [run("d")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("c".to_string(), 7), ("d".to_string(), 9)]);
        // Taken along: a met wait between two parts raises them both.
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        NOW.set(10);
        LATER.set(12);
        lane.push(3, [part("x"), T::Wait(f, 1), part("y")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("x+y".to_string(), 12)]);
        // A present is no submission: it is told no mark.
        lane.push(3, [T::Present("present", log.clone())]);
        look(&lane);
        assert!(MARKS.take().is_empty());
        assert_eq!(*log.lock().unwrap(), ["a", "b", "c", "d", "x+y", "present"]);
    }

    #[test]
    fn wait_acceptance_keeps_a_publication_seen_only_when_joining() {
        for probe in [
            Probe::label(false, 0, Change::PublishOnJoin, false),
            Probe::label(true, 0, Change::PublishOnJoin, false),
            Probe::fence(0, Change::PublishOnJoin),
        ] {
            let lane = Lane::new();
            let log: Log = Default::default();
            let part = |name| T::Group(vec![name], log.clone(), Vec::new());
            NOW.set(3);
            LATER.set(9);
            MARKS.with(|marks| marks.borrow_mut().clear());
            lane.push(1, [part("before"), T::Probe(probe.clone()), part("after")]);
            let cached_pass = crate::fresh::stamp();
            assert!(!probe.predicate.met(), "an earlier look cannot see the coming publication");
            look(&lane);
            let state = lane.lock();
            assert!(state.items.is_empty());
            assert_eq!(state.runs, 0, "both joined submissions were accounted for");
            assert!(state.met(1) > cached_pass, "the accepting read saw new CPU data");
            assert_eq!(state.floor(1), 9, "the descriptor round follows the same read");
            assert_eq!(probe.reads.load(Relaxed), 1);
            assert_eq!(*log.lock().unwrap(), ["before+after"]);
            assert_eq!(MARKS.take(), [("before+after".to_string(), 9)]);
        }
    }

    #[test]
    fn wait_acceptance_keeps_the_heads_observation_after_memory_changes() {
        for probe in [
            Probe::label(false, 1, Change::ResetAfterRead, false),
            Probe::label(true, 1, Change::ResetAfterRead, false),
            Probe::fence(1, Change::ResetAfterRead),
        ] {
            let lane = Lane::new();
            let log: Log = Default::default();
            NOW.set(3);
            LATER.set(9);
            MARKS.with(|marks| marks.borrow_mut().clear());
            lane.push(1, [T::Probe(probe.clone()), T::Run("after", log.clone())]);
            let cached_pass = crate::fresh::stamp();
            look(&lane);
            let state = lane.lock();
            assert!(state.items.is_empty(), "the head was accepted before its label reset");
            assert!(!probe.predicate.met(), "a second read would lose that observation");
            assert_eq!(probe.reads.load(Relaxed), 1, "selection and provenance share a read");
            assert!(state.met(1) > cached_pass);
            assert_eq!(state.floor(1), 9);
            assert_eq!(*log.lock().unwrap(), ["after"]);
            assert_eq!(MARKS.take(), [("after".to_string(), 9)]);
        }
    }

    #[test]
    fn wait_acceptance_keeps_known_gpu_dependencies_distinct() {
        for joined in [false, true] {
            for wide in [false, true] {
                let lane = Lane::new();
                let log: Log = Default::default();
                let probe = Probe::label(wide, 0, Change::None, true);
                let part = |name| T::Group(vec![name], log.clone(), Vec::new());
                NOW.set(3);
                LATER.set(9);
                MARKS.with(|marks| marks.borrow_mut().clear());
                if joined {
                    lane.push(1, [part("before"), T::Probe(probe.clone()), part("after")]);
                } else {
                    lane.push(1, [T::Probe(probe.clone()), part("after")]);
                }
                look(&lane);
                let state = lane.lock();
                assert!(state.items.is_empty());
                assert!(!probe.predicate.met(), "the known GPU writer has not landed");
                assert_eq!(probe.reads.load(Relaxed), 1);
                assert_eq!(state.met(1), 0, "GPU order alone is no CPU publication");
                assert_eq!(state.floor(1), 0);
                let name = if joined { "before+after" } else { "after" };
                assert_eq!(*log.lock().unwrap(), [name]);
                assert_eq!(MARKS.take(), [(name.to_string(), 3)]);
            }
        }

        let lane = Lane::new();
        let log: Log = Default::default();
        let probe = Probe::fence(0, Change::None);
        let Predicate::Fence(fence, value) = &probe.predicate else { unreachable!() };
        lane.push(1, [
            T::Group(vec!["before"], log.clone(), vec![(*fence, *value)]),
            T::Probe(probe.clone()),
            T::Group(vec!["after"], log.clone(), Vec::new()),
        ]);
        look(&lane);
        let state = lane.lock();
        assert!(state.items.is_empty());
        assert_eq!(probe.reads.load(Relaxed), 1);
        assert_eq!(state.met(1), 0, "the group supplied the signal, not a completed fence");
        assert_eq!(state.floor(1), 9, "fences still advance the descriptor round");
        assert_eq!(MARKS.take(), [("before+after".to_string(), 9)]);
        assert!(probe.predicate.met(), "the group signals only when it runs");
    }

    #[test]
    fn wait_acceptance_rejects_without_moving_the_wait_or_its_marks() {
        for probe in [
            Probe::label(false, 0, Change::None, false),
            Probe::label(true, 0, Change::None, false),
            Probe::fence(0, Change::None),
        ] {
            let lane = Lane::new();
            let log: Log = Default::default();
            let part = |name| T::Group(vec![name], log.clone(), Vec::new());
            NOW.set(3);
            LATER.set(9);
            MARKS.with(|marks| marks.borrow_mut().clear());
            lane.push(1, [part("before"), T::Probe(probe.clone()), part("after")]);
            let limit = lane.lock().next;
            let cached_pass = crate::fresh::stamp();
            assert!(lane.step(limit));
            {
                let state = lane.lock();
                assert_eq!((state.items.len(), state.runs), (2, 1));
                assert!(matches!(&state.items[0].what, T::Probe(p) if Arc::ptr_eq(p, &probe)));
                assert!(matches!(&state.items[1].what, T::Group(names, ..) if names == &["after"]));
                assert_eq!((state.met(1), state.floor(1)), (0, 0));
            }
            assert_eq!(probe.reads.load(Relaxed), 1);
            assert_eq!(*log.lock().unwrap(), ["before"]);
            assert_eq!(MARKS.take(), [("before".to_string(), 3)]);
            probe.predicate.write(1);
            look(&lane);
            let state = lane.lock();
            assert!(state.items.is_empty());
            assert_eq!(state.runs, 0);
            assert!(state.met(1) > cached_pass);
            assert_eq!(state.floor(1), 9);
            assert_eq!(*log.lock().unwrap(), ["before", "after"]);
            assert_eq!(MARKS.take(), [("after".to_string(), 9)]);
        }
    }

    /// A label may be reset and published again by the CPU after an EOP
    /// write. With VICTORY_MARKS=1 the old value cache misclassified that
    /// publication and let the queue reuse a pass from before it.
    #[test]
    fn marks_waits_for_a_republished_memory_value() {
        for wide in [false, true] {
            let lane = Lane::<Job>::new();
            let mut label = 0u64;
            let at = &raw mut label;
            let wait = crate::list::ValueWait::test_equal(at as u64, 1, wide);
            crate::queue::Written::Value(1).write(at.cast(), if wide { 8 } else { 4 });
            // SAFETY: our live u64; no other thread accesses it.
            unsafe { at.write_volatile(0) };
            assert!(!wait.met(), "the reset label must still hold its queue");
            lane.push(1, [Job::Value(1, wait)]);
            let cached_pass = crate::fresh::stamp();
            // SAFETY: our live u64; this models the CPU publishing after the pass.
            unsafe { at.write_volatile(1) };
            let limit = lane.lock().next;
            lane.look(limit);
            let state = lane.lock();
            assert!(state.items.is_empty(), "the equality wait was met");
            assert!(state.met(1) > cached_pass, "the cached pass predates the CPU publication");
        }
    }

    /// The CPU can reuse a value a queue signalled before; the fence's
    /// historical maximum says nothing about the current publication.
    #[test]
    fn marks_waits_for_a_republished_fence_value() {
        let lane = Lane::<Job>::new();
        let f = fence();
        Job::Signal(crate::fence::OwnedFence::retain(f as This), 1).go(false);
        crate::fence::set(f as This, 0);
        assert_eq!(crate::fence::completed(f as This), 0, "the reset fence must still hold its queue");
        lane.push(1, [Job::Wait(crate::fence::OwnedFence::retain(f as This), 1)]);
        let cached_pass = crate::fresh::stamp();
        assert_eq!(crate::fence::signal(f as This, 1), super::super::S_OK);
        let limit = lane.lock().next;
        lane.look(limit);
        let state = lane.lock();
        assert!(state.items.is_empty(), "the fence wait was met");
        assert!(state.met(1) > cached_pass, "the cached pass predates the CPU signal");
    }

    fn fence() -> usize {
        let mut f = std::ptr::null();
        assert_eq!(crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f), super::super::S_OK);
        f as usize
    }

    #[test]
    fn deferred_wait_probe_retains_fence_after_job_is_gone() {
        let f = fence() as This;
        let release = crate::object::slot::<extern "system" fn(This) -> u32>(f, 0x10);
        let job = Job::Wait(crate::fence::OwnedFence::retain(f), 1);
        let ask = job.ask().expect("a fence wait");
        assert_eq!(release(f), 2, "the title may release before the wait is processed");
        drop(job);
        assert!(!Job::ready(&ask).0);
        crate::fence::set(f, 1);
        assert!(Job::ready(&ask).0);
        // The probe owns the last reference even after the job is removed.
        assert_eq!(crate::object::add_ref(f), 2);
        assert_eq!(release(f), 1);
        drop(ask);
    }

    fn value(f: usize) -> u64 {
        crate::fence::completed(f as This)
    }

    fn look(lane: &Lane<T>) {
        let limit = lane.lock().next;
        lane.look(limit);
    }

    /// A wait nothing meets holds the signal behind it, and with no present in the line nothing passes it:
    /// a title thread that waits for that signal stands for good. `VICTORY_STUCK_WAIT_MS` lets it go.
    #[test]
    fn a_wait_nothing_meets_is_let_go_only_when_asked_if_no_present_forces_it() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let (waited, given) = (fence(), fence());
        lane.push(1, [T::Wait(waited, 1), T::Signal(given, 1, log.clone())]);
        look(&lane);
        std::thread::sleep(Duration::from_millis(60));
        look(&lane);
        assert_eq!(value(given), 0, "nothing forces it: it stands");
        RELEASE_AFTER.set(Some(Duration::from_millis(30)));
        let began = Instant::now();
        while value(given) == 0 && began.elapsed() < Duration::from_secs(5) {
            look(&lane);
            std::thread::sleep(Duration::from_millis(2));
        }
        RELEASE_AFTER.set(None);
        assert_eq!(value(given), 1, "the wait went after the asked time, and the signal behind it was given");
        assert_eq!(value(waited), 0, "the wait itself was never met");
    }

    /// A queue's order is kept, a wait for another queue's signal holds only
    /// what is behind it on its own queue, and the oldest goes first.
    #[test]
    fn queues_keep_their_order_and_wait_for_each_others_fences() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        // The compute queue waits for what the graphics queue signals later.
        lane.push(2, [T::Wait(f, 1), run("compute")]);
        lane.push(1, [run("draw 1")]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("the queue is not empty"));
        lane.push(1, [run("draw 2")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw 1", "signal 1", "compute", "draw 2"]);
        assert_eq!(value(f), 1);
        // Nothing in the line: a signal is at once.
        let mut done = false;
        lane.push_behind(1, false, T::Signal(f, 2, log.clone()), || done = true);
        assert!(done);
    }

    #[test]
    fn push_ticket_and_count_up_to_track_blocked_queue() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        let t1 = lane.push_ticket(1, [T::Wait(f, 1), run("blocked")]);
        let _t2 = lane.push_ticket(1, [run("after")]);
        assert_eq!(lane.count_up_to(1, t1), 2);
        look(&lane);
        // Still blocked on fence f < 1: count_up_to remains non-zero.
        assert_eq!(lane.count_up_to(1, t1), 2);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(lane.count_up_to(1, t1), 0);
    }

    /// A submission takes what follows it in its queue along, up to what it
    /// cannot take, which stays at its place; the counts come out even.
    #[test]
    fn submissions_take_those_behind_them_along() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        lane.push(1, [part("a"), T::Wait(f, 0), part("b")]);
        lane.push(2, [part("other queue"), T::Wait(f, 1), part("behind a's signal")]);
        lane.push(1, [T::Signal(f, 1, log.clone()), T::Wait(f, 1), part("c"), part("d")]);
        lane.push(1, [T::Wait(f, 9), part("held"), T::Present("present", log.clone()), part("next frame")]);
        // What came after the look was asked for is not touched.
        let limit = lane.lock().next;
        lane.push(1, [part("later")]);
        lane.look(limit);
        assert_eq!(
            *log.lock().unwrap(),
            ["a+b+c", "other queue+behind a's signal", "d", "held", "present", "next frame"],
            "{:?}",
            lane.lock().items.len()
        );
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "later");
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    /// A wait that nothing meets holds its queue until a present, which
    /// comes behind everything given before it and before what comes after.
    #[test]
    fn a_present_goes_behind_everything_before_it_met_or_not() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        lane.push(2, [T::Wait(f, 9), run("held")]);
        lane.push(1, [run("draw")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw"], "the wait holds its queue and no other");
        lane.push(1, [T::Present("present", log.clone())]);
        lane.push(1, [run("next frame")]);
        lane.push(2, [T::Wait(f, 10), run("held again")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw", "held", "present", "next frame"]);
        assert_eq!(FORCED_HERE.get(), 1);
        // The second wait is met by a signal of the CPU.
        crate::fence::set(f as This, 10);
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "held again");
        assert_eq!(FORCED_HERE.get(), 1);
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    #[test]
    fn size_prefix_marker_is_single_and_forced_waits_disqualify() {
        let good = SizeBarrier::new(9);
        assert_eq!(good.result(), None);
        good.publish(Some(0), 9);
        good.publish(Some(100), 9);
        assert_eq!(good.result(), Some(Some((0, true))));
        let forced = SizeBarrier::new(9);
        forced.publish(Some(23), 10);
        assert_eq!(forced.result(), Some(Some((23, false))));
        let missing = SizeBarrier::new(9);
        missing.publish(None, 9);
        assert_eq!(missing.result(), Some(None));
    }

    #[test]
    fn size_prefix_scan_returns_before_later_job() {
        let lane: &'static Lane<T> = Box::leak(Box::new(Lane::new()));
        let marker = Arc::new(OnceLock::new());
        let log: Log = Default::default();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        lane.push(1, [T::Marker(marker.clone()), T::Slow("later", log.clone(), gate.clone())]);
        std::thread::spawn(|| lane.serve());
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || tx.send(lane.scan_until(|| marker.get().is_some())).unwrap());
        let got = rx.recv_timeout(Duration::from_secs(2));
        let before_later = log.lock().unwrap().is_empty();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        waiter.join().unwrap();
        assert!(got.unwrap());
        assert!(before_later);
    }

    #[test]
    fn size_prefix_scan_defers_unmet_predecessor_then_reaches_marker() {
        let lane: &'static Lane<T> = Box::leak(Box::new(Lane::new()));
        let marker = Arc::new(OnceLock::new());
        let f = fence();
        lane.push(1, [T::Wait(f, 1), T::Marker(marker.clone())]);
        std::thread::spawn(|| lane.serve());
        assert!(!lane.scan_until(|| marker.get().is_some()));
        assert_eq!(marker.get(), None);
        crate::fence::set(f as This, 1);
        assert!(lane.scan_until(|| marker.get().is_some()));
        assert_eq!(marker.get(), Some(&7));
    }

    /// With the thread: a fence behind a submission is not reached before the
    /// submission has been done, presents hold the title back a frame later,
    /// and a drain comes back when everything was done.
    #[test]
    fn the_title_goes_on_and_is_told_in_order() {
        let lane: &'static Lane<T> = Box::leak(Box::new(Lane::new()));
        std::thread::spawn(|| lane.serve());
        let log: Log = Default::default();
        let f = fence();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        lane.push(1, [T::Slow("slow", log.clone(), gate.clone())]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("behind the submission"));
        lane.push(1, [T::Present("present 1", log.clone())]);
        // One present may be in the line: this returns with it there.
        lane.wait_presents(1);
        assert_eq!(value(f), 0);
        assert!(log.lock().unwrap().is_empty());
        // A fence behind a submission being done (no longer in the line).
        while lane.lock().running.is_empty() {
            std::thread::yield_now();
        }
        lane.push(1, [T::Run("second", log.clone())]);
        lane.push(1, [T::Present("present 2", log.clone())]);
        let opener = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                *gate.0.lock().unwrap() = true;
                gate.1.notify_all();
            })
        };
        lane.wait_presents(1);
        assert!(value(f) == 1, "the first frame was done");
        lane.drain();
        assert_eq!(*log.lock().unwrap(), ["slow", "signal 1", "present 1", "second", "present 2"]);
        opener.join().unwrap();
        // A wait the CPU meets without telling anybody; a drain does not
        // stand at it.
        lane.push(1, [T::Wait(f, 5), T::Run("after the wait", log.clone())]);
        lane.drain();
        assert_eq!(log.lock().unwrap().len(), 5);
        lane.wait_runs(0);
        crate::fence::set(f as This, 5);
        while log.lock().unwrap().len() < 6 {
            std::thread::yield_now();
        }
    }
}
