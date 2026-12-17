//! Work for a list that a thread of ours does while the title records on:
//! the pass over the heap's buffer views (`crate::draw`), which took 12 to 17
//! ms of one recording thread at the frame's first list that needs it, with
//! the submission of that list, and of those behind it, waiting.
//! `VICTORY_HEAP_PASS_ASIDE=0`: done where it is needed, as before.
//!
//! What it finds are refreshes of host copies, which are steps of the list
//! for its submission, and what it makes are descriptors, which the card
//! reads when the list runs: both are there when the list is closed
//! (`HostList::close` waits), and the refreshes stand at the place in the
//! list's steps where the pass was begun.

use super::*;

/// A host copy, and the title memory of it (from, to).
pub(crate) type Refresh = (std::sync::Arc<crate::shadow::Shadow>, u64, u64);

/// The old owned result or immutable published metadata. The consuming list
/// still takes one Shadow reference per original Refresh step, in order.
pub(crate) enum RefreshBatch {
    Owned(Vec<Refresh>),
    Shared(std::sync::Arc<[Refresh]>),
}

impl Default for RefreshBatch {
    fn default() -> Self { Self::Owned(Vec::new()) }
}

impl RefreshBatch {
    pub(crate) fn as_slice(&self) -> &[Refresh] {
        match self {
            Self::Owned(items) => items,
            Self::Shared(items) => items,
        }
    }
}

pub(crate) enum RefreshIter {
    Owned(std::vec::IntoIter<Refresh>),
    Shared(std::sync::Arc<[Refresh]>, usize),
}

impl Iterator for RefreshIter {
    type Item = Refresh;

    fn next(&mut self) -> Option<Refresh> {
        match self {
            Self::Owned(items) => items.next(),
            Self::Shared(items, at) => {
                let next = items.get(*at)?.clone();
                *at += 1;
                Some(next)
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = match self {
            Self::Owned(items) => items.len(),
            Self::Shared(items, at) => items.len() - *at,
        };
        (n, Some(n))
    }
}

impl ExactSizeIterator for RefreshIter {}

impl IntoIterator for RefreshBatch {
    type Item = Refresh;
    type IntoIter = RefreshIter;

    fn into_iter(self) -> RefreshIter {
        match self {
            Self::Owned(items) => RefreshIter::Owned(items.into_iter()),
            Self::Shared(items) => RefreshIter::Shared(items, 0),
        }
    }
}

/// What is being found, until it is.
pub(crate) struct Coming(
    Mutex<Publication>,
    std::sync::Condvar,
    /// When it was handed to the thread, and the microseconds until the thread began it
    /// and the microseconds it ran: what a long wait at the close was made of (the
    /// thread busy or not scheduled, or the pass itself).
    std::time::Instant,
    std::sync::atomic::AtomicU64,
    std::sync::atomic::AtomicU64,
    /// The work, until the thread for it or a list that waits for it takes it
    /// ([`claims`]).
    Mutex<Option<Work>>,
    /// Shared heap pass: every consumer receives the same immutable set.
    bool,
);

type Work = Box<dyn FnOnce() -> RefreshBatch + Send>;

/// One weak publication per live frame of this host heap. Lists (not the
/// heap cache) retain generations, even when recording completes out of order.
#[derive(Default)]
pub(crate) struct FramePass(Mutex<std::collections::BTreeMap<u64, std::sync::Weak<Coming>>>);

impl FramePass {
    pub(crate) fn acquire<W: FnOnce() -> RefreshBatch + Send + 'static>(&self, frame: u64, make: impl FnOnce() -> W) -> std::sync::Arc<Coming> {
        let (coming, job) = {
            let mut live = self.0.lock().unwrap_or_else(|e| e.into_inner());
            live.retain(|_, pass| pass.strong_count() != 0);
            if let Some(previous) = live.get(&frame).and_then(std::sync::Weak::upgrade) {
                return previous;
            }
            let (coming, job) = make_coming_kind(make(), park_close_on(), true);
            live.insert(frame, std::sync::Arc::downgrade(&coming));
            (coming, job)
        };
        // Never hold the generation gate across the queue's inline fallback.
        queue(job);
        coming
    }
}

/// Experimental ownership architecture, read once. Only replaces the aside
/// buffer pass; the separately ordered texture upload pass is unchanged.
pub(crate) fn shared_pass_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_REFRESH_SHARED").is_some_and(|v| v == "1") && on())
}

type PendingRefresh = (usize, std::sync::Arc<Coming>);

/// Keep the single-pass path allocation-free. Positions refer to the original
/// step stream, and equal positions retain attachment order.
#[derive(Default)]
pub(super) struct PendingRefreshes {
    first: Option<PendingRefresh>,
    rest: Vec<PendingRefresh>,
}

impl PendingRefreshes {
    fn push(&mut self, item: PendingRefresh) {
        if self.first.is_none() {
            self.first = Some(item);
        } else {
            self.rest.push(item);
        }
    }

    fn iter(&self) -> impl Iterator<Item = &PendingRefresh> {
        self.first.iter().chain(self.rest.iter())
    }
}

impl super::HostList {
    /// `work` finds, on a thread of ours, refreshes that belong at this
    /// place among the list's steps; they are there when the list is closed.
    pub(crate) fn refreshes_coming(&self, work: impl FnOnce() -> RefreshBatch + Send + 'static) {
        self.take_coming();
        let at = self.refresh_position();
        let pass = begin(work);
        self.coming.lock().unwrap_or_else(|e| e.into_inner()).push((at, pass));
    }

    /// Each consuming list owns its own step position, even when another
    /// list initiated the pass and is not submitted (or is abandoned).
    pub(crate) fn attach_refreshes(&self, coming: std::sync::Arc<Coming>) {
        debug_assert!(coming.6);
        let at = self.refresh_position();
        self.coming.lock().unwrap_or_else(|e| e.into_inner()).push((at, coming));
    }

    fn refresh_position(&self) -> usize {
        let mut deferred = self.deferred();
        let at = deferred.copies.len();
        deferred.copies.merge_floor = at;
        at
    }

    /// Whether the heap pass's refreshes are still to come for this list.
    pub(super) fn has_coming(&self) -> bool {
        self.coming.lock().unwrap_or_else(|e| e.into_inner()).first.is_some()
    }

    /// A private thin recording about to execute its terminal CLOSE may
    /// return its translator to the pool while this already-running pass
    /// finishes. Keep the original result and splice position in the list;
    /// only the normal close consumes them. Never move a wait to submission.
    pub(crate) fn close_coming(&self) -> Option<std::sync::Arc<Coming>> {
        self.coming.lock().unwrap_or_else(|e| e.into_inner()).iter()
            .find(|(_, c)| (!super::coming_late() || c.6) && c.running())
            .map(|(_, c)| c.clone())
    }

    pub(super) fn shared_coming(&self) -> bool {
        self.coming.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(_, c)| c.6)
    }

    /// The refreshes that were still to come are put among the steps.
    pub(super) fn take_coming(&self) {
        let pending = std::mem::take(&mut *self.coming.lock().unwrap_or_else(|e| e.into_inner()));
        let mut inserted = 0;
        for (at, coming) in pending.first.into_iter().chain(pending.rest) {
            inserted += self.splice_coming(at + inserted, coming);
        }
    }

    fn splice_coming(&self, at: usize, coming: std::sync::Arc<Coming>) -> usize {
        let found = coming.wait_ready();
        let mut deferred = self.deferred();
        // The splice changes step indices; decline those copy witnesses.
        let inserted = match &found {
            Ready::Exclusive(batch) => batch.as_slice().len(),
            Ready::Shared(set) => usize::from(!set.members().is_empty()),
            Ready::Failed => unreachable!("failed publication cannot be consumed"),
        };
        if inserted != 0 {
            for (_, observation) in deferred.rt_copy_observations.drain(..) {
                observation.refuse();
            }
        }
        let at = at.min(deferred.copies.len());
        match found {
            Ready::Exclusive(batch) => deferred.copies.splice(at, batch.into_iter().map(|(shadow, from, to)| super::Step::Refresh(shadow, from as usize, (to - from) as usize))),
            Ready::Shared(set) => {
                if inserted != 0 {
                    deferred.copies.splice(at, std::iter::once(super::Step::RefreshSet(set)));
                }
                // Keep the weak cache usable until the consuming list is
                // reset, including its fence-gated detached lifetime.
                deferred.held.push(Box::new(coming));
            }
            Ready::Failed => unreachable!("failed publication cannot be consumed"),
        }
        inserted
    }
}

enum Ready {
    Exclusive(RefreshBatch),
    Shared(std::sync::Arc<sets::CopySet>),
    Failed,
}

/// Publication and close continuations share one lock. Shared consumers can
/// park independently; exclusive passes retain the original single owner.
#[derive(Default)]
struct Publication {
    running: bool,
    found: Option<Ready>,
    wake: Vec<Box<dyn FnOnce() + Send>>,
}

/// `VICTORY_HEAP_PASS_CLAIM=1` (off unless exactly 1, read once; joins the
/// in-run A/B in diagnostics builds): a list that closes while its heap pass
/// has not begun runs the pass itself, on its own thread, instead of waiting
/// for the aside thread to reach it. That thread takes one job after another
/// (the warm pass's slices of [`crate::draw::warm_tick`] and the other
/// lists' passes), so a pass queued behind a slice left the list's thread,
/// the submission and the title's present waiting for a thread that had not
/// started (the freezes of 29/11 of 245 to 303 ms in "a list's close waits
/// for the heap's views", with `victory-aside` busy elsewhere). A pass the
/// thread has begun is waited for, as before: only one thread runs it. The
/// pass works on the heap of one frame and takes no state from the passes
/// before it, so running it early does not change what it finds. Compiled,
/// not run in the game.
fn claims() -> bool {
    crate::asked_for!("VICTORY_HEAP_PASS_CLAIM")
}

/// A lifetime switch, not live A/B: an armed continuation must survive
/// until its publication. Off by default; queued/unclaimed work is unchanged.
pub(crate) fn park_close_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_PARK_CLOSE").is_some_and(|v| v == "1"))
}

/// Since the last frame line: microseconds lists waited at their close.
pub(crate) static WAITED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Passes a list ran itself ([`claims`]), since the start.
pub(crate) static CLAIMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Coming {
    /// Only the aside worker can set running, after it has taken Work. A
    /// queued, locally claimed, or already published pass uses the old wait.
    pub(crate) fn running(&self) -> bool {
        let p = self.0.lock().unwrap_or_else(|e| e.into_inner());
        p.running && p.found.is_none() && p.wake.len() < if self.6 { 256 } else { 1 }
    }

    /// Register a continuation without consuming its result. False means
    /// the original close must continue normally (including the race where
    /// publication won). Never invokes wake synchronously. The caller owns
    /// the private recording and must publish its parked state before this.
    pub(crate) fn park_running(&self, wake: impl FnOnce() + Send + 'static) -> bool {
        let mut p = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !p.running || p.found.is_some() || p.wake.len() >= if self.6 { 256 } else { 1 } {
            return false;
        }
        p.wake.push(Box::new(wake));
        true
    }

    fn started(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).running = true;
    }

    /// The original exclusive interface used by the existing fixtures.
    #[cfg(test)]
    pub(crate) fn wait(&self) -> RefreshBatch {
        match self.wait_ready() {
            Ready::Exclusive(batch) => batch,
            _ => panic!("exclusive test received shared publication"),
        }
    }

    /// Shared results are never taken out of the publication; all consumers
    /// get the identical Arc and therefore the same CopySet identity.
    fn wait_ready(&self) -> Ready {
        self.wait_ready_with_claim(claims())
    }

    fn wait_ready_with_claim(&self, claim: bool) -> Ready {
        let began = std::time::Instant::now();
        let _waiting = crate::timeline::span("a list's close waits for the heap's views");
        let work = if claim { self.5.lock().unwrap_or_else(|e| e.into_inner()).take() } else { None };
        if let Some(work) = work {
            // (No thread has begun it: this one does, and the thread for it
            // finds the work gone and goes on to the next job.)
            let _here = crate::timeline::span("the heap's views, made by the list that waited for them");
            let found = self.run_work(work);
            CLAIMED.fetch_add(1, Ordering::Relaxed);
            if self.6 {
                self.found(found);
            } else {
                WAITED.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                return found;
            }
        }
        let mut found = self.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let ready = match found.found.as_ref() {
                Some(Ready::Shared(set)) => Some(Ready::Shared(set.clone())),
                Some(Ready::Failed) => {
                    drop(found);
                    super::fail(format_args!("shared heap refresh failed; refusing to submit stale descriptors"));
                }
                Some(Ready::Exclusive(_)) => found.found.take(),
                None => None,
            };
            if let Some(ready) = ready {
                let waited = began.elapsed();
                WAITED.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
                if waited.as_millis() >= 50 {
                    // Info: a pass that runs long at the world's first frames is streaming,
                    // not a fault; this says whether it was the pass or the wait for the thread.
                    tracing::info!(
                        waited_ms = waited.as_millis() as u64,
                        queued_ms = self.2.elapsed().as_millis() as u64,
                        began_after_ms = self.3.load(Ordering::Relaxed) / 1000,
                        ran_ms = self.4.load(Ordering::Relaxed) / 1000,
                        "a list's close waited long for the heap's views"
                    );
                }
                return ready;
            }
            found = self.1.wait(found).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn run_work(&self, work: Work) -> Ready {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let batch = work();
            if self.6 {
                let members = batch.into_iter().map(|(shadow, from, to)| sets::Member {
                    shadow, at: from as usize, len: to.checked_sub(from).expect("refresh bounds") as usize,
                }).collect();
                Ready::Shared(std::sync::Arc::new(sets::CopySet::new(0, members)))
            } else {
                Ready::Exclusive(batch)
            }
        })) {
            Ok(ready) => ready,
            Err(_) if self.6 => Ready::Failed,
            Err(_) => Ready::Exclusive(RefreshBatch::default()),
        }
    }

    fn found(&self, what: Ready) {
        let wakes = {
            let mut p = self.0.lock().unwrap_or_else(|e| e.into_inner());
            p.running = false;
            p.found = Some(what);
            std::mem::take(&mut p.wake)
        };
        self.1.notify_all();
        // Never hold the publication lock while taking a recording's Inner
        // or READY. Work panics publish a default result through here too.
        for wake in wakes {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(wake)).is_err() {
                super::fail(format_args!("a parked list's heap-pass continuation panicked"));
            }
        }
    }
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_PASS_ASIDE").is_none_or(|v| v != "0"))
}

type Job = Box<dyn FnOnce() + Send>;

/// Hands `job` to the thread for it, in order with the others; here and now
/// if there is no such thread.
fn queue(job: Job) {
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("victory-aside".into())
            .spawn(move || {
                crate::cores::keep_on_fast_cores("victory-aside");
                // (The submitting thread waits for its pass at the lists' close.)
                let mut priority = crate::cores::Priority::new();
                jobs.into_iter().for_each(|job| {
                    priority.keep();
                    job()
                })
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
}

/// `job` runs on the thread for it, after what is queued there (no list
/// waits for it: `VICTORY_HEAP_PASS_WARM`).
pub(crate) fn beside(job: impl FnOnce() + Send + 'static) {
    queue(Box::new(job));
}

/// `work` begins on the thread for it, one after another; here and now if
/// there is no such thread.
pub(crate) fn begin(work: impl FnOnce() -> RefreshBatch + Send + 'static) -> std::sync::Arc<Coming> {
    begin_with_park(work, park_close_on())
}

fn begin_with_park(work: impl FnOnce() -> RefreshBatch + Send + 'static, park: bool) -> std::sync::Arc<Coming> {
    let (coming, job) = make_coming(work, park);
    queue(job);
    coming
}

fn make_coming(work: impl FnOnce() -> RefreshBatch + Send + 'static, park: bool) -> (std::sync::Arc<Coming>, Job) {
    make_coming_kind(work, park, false)
}

fn make_coming_kind(work: impl FnOnce() -> RefreshBatch + Send + 'static, park: bool, shared: bool) -> (std::sync::Arc<Coming>, Job) {
    let coming = std::sync::Arc::new(Coming(
        Mutex::new(Publication::default()),
        std::sync::Condvar::new(),
        std::time::Instant::now(),
        Default::default(),
        Default::default(),
        Mutex::new(Some(Box::new(work))),
        shared,
    ));
    let told = coming.clone();
    let job: Job = Box::new(move || {
        // A list that waited took the work already ([`claims`]): nothing to do.
        let Some(work) = told.5.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        if park {
            told.started();
        }
        // (However it ends, the list that waits goes on.)
        let _aside = crate::timeline::span("beside: the heap's views");
        told.3.store(told.2.elapsed().as_micros() as u64, Ordering::Relaxed);
        let began = std::time::Instant::now();
        let found = told.run_work(work);
        told.4.store(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        told.found(found);
    });
    (coming, job)
}

#[cfg(test)]
pub(crate) fn begin_park_test(work: impl FnOnce() -> RefreshBatch + Send + 'static) -> std::sync::Arc<Coming> {
    // Same work-taking and publication code, isolated from other tests'
    // blocking work on the shared aside thread.
    let (coming, job) = make_coming(work, true);
    std::thread::spawn(job);
    coming
}

#[cfg(test)]
pub(crate) fn ready_park_test(work: impl FnOnce() -> RefreshBatch + Send + 'static) -> std::sync::Arc<Coming> {
    let (coming, job) = make_coming(work, true);
    job();
    coming
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_pass_survives_initiator_abandonment_and_wakes_every_close() {
        use std::sync::{Arc, mpsc::channel};
        use std::time::Duration;
        let (started, running) = channel();
        let (release, blocked) = channel();
        let (pass, job) = make_coming_kind(move || {
            started.send(()).unwrap();
            blocked.recv().unwrap();
            RefreshBatch::default()
        }, true, true);
        let second = pass.clone();
        let third = pass.clone();
        let producer = std::thread::spawn(job);
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        let (wake, resumed) = channel();
        let w2 = wake.clone();
        assert!(second.park_running(move || w2.send(2).unwrap()));
        assert!(third.park_running(move || wake.send(3).unwrap()));
        drop(pass);
        assert!(resumed.try_recv().is_err());
        release.send(()).unwrap();
        assert_eq!(resumed.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
        assert_eq!(resumed.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
        producer.join().unwrap();
        let Ready::Shared(b) = third.wait_ready() else { panic!("shared result") };
        let Ready::Shared(a) = second.wait_ready() else { panic!("shared result") };
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!second.park_running(|| panic!("already published")));
    }

    #[test]
    fn shared_local_claim_publishes_once_for_later_consumers() {
        use std::sync::Arc;
        let (pass, queued) = make_coming_kind(RefreshBatch::default, true, true);
        let Ready::Shared(first) = pass.wait_ready_with_claim(true) else { panic!("claimed result") };
        queued(); // a job already claimed by a closer must do nothing
        let Ready::Shared(second) = pass.wait_ready_with_claim(false) else { panic!("published result") };
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn frame_pass_uses_exact_generation_and_never_pins_idle_heap_cache() {
        use std::sync::Arc;
        let gate = FramePass::default();
        let a = gate.acquire(11, || RefreshBatch::default);
        let b = gate.acquire(11, || -> fn() -> RefreshBatch { panic!("same frame must not schedule twice") });
        assert!(Arc::ptr_eq(&a, &b));
        let older = gate.acquire(10, || RefreshBatch::default);
        let c = gate.acquire(11, || -> fn() -> RefreshBatch { panic!("older frame must not replace latest") });
        assert!(!Arc::ptr_eq(&a, &older));
        assert!(Arc::ptr_eq(&a, &c));
        let newer = gate.acquire(12, || RefreshBatch::default);
        assert!(!Arc::ptr_eq(&a, &newer));
        let late_older = gate.acquire(10, || -> fn() -> RefreshBatch { panic!("live older frame must not schedule twice") });
        assert!(Arc::ptr_eq(&older, &late_older));
        let late = gate.acquire(11, || -> fn() -> RefreshBatch { panic!("live previous frame must not schedule twice") });
        assert!(Arc::ptr_eq(&a, &late));
        // Ensure workers have published; the weak cache is not a resource owner.
        for p in [&a, &older, &newer] { assert!(matches!(p.wait_ready(), Ready::Shared(_))); }
        drop((a, b, c, older, newer, late_older, late));
        // Drain the queued jobs before checking expiry of their weak entries.
        let (done, wait) = std::sync::mpsc::channel();
        queue(Box::new(move || done.send(()).unwrap()));
        wait.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let next = gate.acquire(13, || RefreshBatch::default);
        assert_eq!(gate.0.lock().unwrap().keys().copied().collect::<Vec<_>>(), vec![13]);
        assert!(matches!(next.wait_ready(), Ready::Shared(_)));
    }

    #[test]
    fn parked_close_publication_wakes_once_even_if_work_panics() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let (started, running) = channel();
        let (release, wait) = channel();
        let coming = begin_park_test(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            panic!("fixture panic in running heap pass")
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(coming.running());
        let (wake, resumed) = channel();
        assert!(coming.park_running(move || wake.send(()).unwrap()));
        assert!(!coming.park_running(|| panic!("second owner")));
        assert!(resumed.try_recv().is_err());
        release.send(()).unwrap();
        resumed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!coming.running());
        assert!(!coming.park_running(|| panic!("late owner")));
        assert!(coming.wait().as_slice().is_empty());
        assert!(resumed.try_recv().is_err());
    }

    #[test]
    fn parked_close_never_takes_queued_or_already_published_work() {
        let (coming, job) = make_coming(RefreshBatch::default, true);
        assert!(!coming.running());
        assert!(!coming.park_running(|| panic!("queued work must not park")));
        job();
        assert!(!coming.park_running(|| panic!("published work must not park")));
        assert!(coming.wait().as_slice().is_empty());
    }

    #[test]
    fn what_is_found_is_waited_for_and_a_panic_lets_the_list_go_on() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let coming = begin(move || {
            let _ = wait.recv();
            RefreshBatch::default()
        });
        assert!(coming.0.lock().unwrap().found.is_none());
        go.send(()).unwrap();
        assert!(coming.wait().as_slice().is_empty());
        assert!(begin(|| panic!("a panic of the work")).wait().as_slice().is_empty());
        assert!(begin(RefreshBatch::default).wait().as_slice().is_empty());
    }

    #[test]
    fn shared_result_preserves_generation_order_and_step_pins() {
        use std::sync::Arc;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // SAFETY: test-owned page; same unbacked fixture as the summary tests.
        let data = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() };
        let shadow = crate::shadow::Shadow::unbacked(0x1000_0000, data, 4096, false);
        let source: Arc<[Refresh]> = Arc::from([
            (shadow.clone(), 0x1000_0020, 0x1000_0040),
            (shadow.clone(), 0x1000_0000, 0x1000_0010),
        ]);
        let work = source.clone();
        let found = begin(move || RefreshBatch::Shared(work)).wait();
        assert!(matches!(&found, RefreshBatch::Shared(items) if Arc::ptr_eq(items, &source)));
        let mut iter = found.into_iter();
        assert_eq!(iter.len(), 2);
        drop(source); // publisher no longer owns this generation
        let first = iter.next().unwrap();
        let second = iter.next().unwrap();
        assert_eq!(iter.len(), 0);
        assert!(iter.next().is_none());
        drop(iter); // the list's steps retain their own references
        assert!(Arc::ptr_eq(&first.0, &shadow) && Arc::ptr_eq(&second.0, &shadow));
        assert_eq!((first.1, first.2, second.1, second.2), (0x1000_0020, 0x1000_0040, 0x1000_0000, 0x1000_0010));
    }

    #[test]
    fn actual_lists_consume_one_refresh_set_even_when_initiator_is_dropped() {
        use std::sync::Arc;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(host) = super::super::host() else { return };
        // SAFETY: an owned test page, freed by the unbacked shadow.
        let data = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() };
        let shadow = crate::shadow::Shadow::unbacked(0x1000_0000, data, 4096, false);
        let work = shadow.clone();
        let (pass, job) = make_coming_kind(move || RefreshBatch::Owned(vec![(work, 0x1000_0000, 0x1000_0040)]), false, true);
        let weak = Arc::downgrade(&pass);
        let first = host.new_list().unwrap();
        let second = host.new_list().unwrap();
        let third = host.new_list().unwrap();
        first.attach_refreshes(pass.clone());
        second.attach_refreshes(pass.clone());
        third.attach_refreshes(pass.clone());
        drop(first);
        drop(pass);
        job();
        third.take_coming();
        second.take_coming();
        {
            let b = second.deferred();
            let c = third.deferred();
            let [super::super::Step::RefreshSet(b)] = b.copies.as_slice() else { panic!("second list did not consume its dependency") };
            let [super::super::Step::RefreshSet(c)] = c.copies.as_slice() else { panic!("third list did not consume its dependency") };
            assert!(Arc::ptr_eq(b, c));
            assert_eq!(b.members().len(), 1);
            assert!(Arc::ptr_eq(&b.members()[0].shadow, &shadow));
        }
        drop(second);
        assert!(weak.upgrade().is_some());
        drop(third);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn multiple_pending_heaps_keep_copy_order_and_do_not_wait_at_attachment() {
        use std::sync::Arc;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let host = super::super::host().expect("a host GPU is required");
        // SAFETY: owned test page; released by the unbacked shadow.
        let data = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() };
        let shadow = crate::shadow::Shadow::unbacked(0x1000_0000, data, 4096, false);
        let make = |at| {
            let work = shadow.clone();
            make_coming_kind(move || RefreshBatch::Owned(vec![(work, at, at + 16)]), false, true)
        };
        let (a, job_a) = make(0x1000_0000);
        let (b, job_b) = make(0x1000_0020);
        let (c, job_c) = make(0x1000_0040);
        let list = host.new_list().unwrap();
        assert!(!list.deferred().record_copy(0x1000, 0x2000, 16, true));
        list.attach_refreshes(a.clone());
        // Even adjacent copies cannot merge across a pending refresh.
        assert!(!list.deferred().record_copy(0x1010, 0x2010, 16, true));
        list.attach_refreshes(b.clone());
        list.attach_refreshes(c.clone());
        assert!(a.0.lock().unwrap().found.is_none());
        assert!(b.0.lock().unwrap().found.is_none());
        assert!(c.0.lock().unwrap().found.is_none());
        // Publish out of order, but splice in recording order.
        job_c(); job_b(); job_a();
        list.take_coming();
        assert!(!list.has_coming());
        let d = list.deferred();
        let [super::super::Step::Copy(0x1000, 0x2000, 16), super::super::Step::RefreshSet(first),
            super::super::Step::Copy(0x1010, 0x2010, 16), super::super::Step::RefreshSet(second),
            super::super::Step::RefreshSet(third)] = d.copies.as_slice() else { panic!("incorrect refresh order") };
        for (set, pass) in [(first, a), (second, b), (third, c)] {
            let Ready::Shared(expected) = pass.wait_ready() else { panic!("shared set") };
            assert!(Arc::ptr_eq(set, &expected));
        }
    }
}
