//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. It need not be
//! there before the list is submitted, though, and a translation beside the
//! title's recording can be too early: see [`verify`]. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock, TryLockError};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

#[cfg(feature = "ab")]
mod replay;
pub(crate) mod census;
/// What the title's list calls cost written down, a measurement.
#[cfg(test)]
mod put_bench;
#[cfg(all(test, windows))]
mod list_bench;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
    /// Currently bound pipeline is a BVH builder stage.
    builder: bool,
    // Diagnostic-only copies of tagged owner identities, not new leases.
    packed_owner: crate::pipeline::PackedRecordOwner,
    packed_first: crate::pipeline::PackedRecordOwner,
    packed_recording_id: u64,
    /// First three compute root constants (persist across `SetPipelineState`).
    root_c: [u32; 3],
    /// Small title-buffer UAV addresses (`<= 256 KiB`) per compute root slot
    /// (persist across `SetPipelineState`).
    uav_small: [u64; 8],
    /// `(structure, dst)` pairs from `GetBVHCompactedSize` (`mode == 1`)
    /// dispatches recorded in this list.
    size_queries: Vec<(u64, u64)>,
    /// The title list's recordings go to direct lists ([`super::pin_direct`]).
    pub(super) direct: bool,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if self.packed_recording_id != 0 {
            self.packed_first.event(self.packed_recording_id, "leave", 0, u64::from(self.submitted), 0);
            self.packed_owner = Default::default();
            self.packed_first = Default::default();
            self.packed_recording_id = 0;
        }
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
            // Words that can be run once only wait for a submission ([`verify`]):
            // run through now, for what they own.
            if recording.once.load(Acquire) && verify() {
                let mut inner = held(&recording.inner);
                inner.submitted = true;
                if !std::mem::replace(&mut inner.scheduled, true) {
                    held(&READY).push_back(recording.clone(), priority_observed());
                    WORK.notify_one();
                }
            }
        }
        self.words.clear();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        self.recording = Some(Arc::new(Recording::new(kind, self.direct)));
        self.closed = false;
        self.submitted = false;
        self.builder = crate::pipeline::is_builder(pipeline);
        self.root_c = [0; 3];
        self.uav_small = [0; 8];
        self.size_queries.clear();
        self.packed_bind(pipeline);
        self.put(RESET, &[pipeline as u64]);
    }

    fn packed_bind(&mut self, pipeline: This) {
        // Same acceptance predicate as put; a closed/absent recording does
        // not acquire a diagnostic owner even if the title calls set_pipeline.
        if self.closed || self.recording.is_none() { return; }
        self.packed_bind_owner(crate::pipeline::packed_record_owner(pipeline));
    }

    fn packed_bind_owner(&mut self, owner: crate::pipeline::PackedRecordOwner) {
        if self.closed || self.recording.is_none() { return; }
        self.packed_owner = owner;
        if self.packed_owner.request == 0 { return; }
        if self.packed_recording_id == 0 {
            self.packed_recording_id = self.packed_owner.recording_id();
            if self.packed_recording_id == 0 {
                self.packed_owner = Default::default();
                return;
            }
            self.packed_first = self.packed_owner;
        }
        self.packed_owner.event(self.packed_recording_id, "bind", 0, 0, 0);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if self.packed_owner.request != 0 {
            let draw = match op {
                n if n == Plain::DRAW as u64 => Some((0, args.first().copied(), args.get(1).copied())),
                n if n == Plain::DRAW_INDEXED as u64 => Some((1, args.first().copied(), args.get(1).copied())),
                // Signature/argument data are deliberately not read here.
                // kind 2 is unclassified indirect; count is the title max.
                n if n == Plain::EXECUTE_INDIRECT as u64 => Some((2, args.get(1).copied(), None)),
                _ => None,
            };
            if let Some((kind, count, instances)) = draw {
                self.packed_owner.event(self.packed_recording_id, "draw", kind,
                    count.unwrap_or(0), instances.unwrap_or(0));
            }
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            held(&READY).push_back(recording.clone(), priority_observed());
            // With `VICTORY_THIN_WAKE_IDLE=1` (off by default, read once, live
            // with `VICTORY_AB`): the wake is a call into Windows, made by the
            // title's thread for each recording handed over (some 300 a frame)
            // and for nothing when every translating thread is busy: each looks
            // at [`READY`] before it waits again. A thread counts itself in
            // [`IDLE`] under [`READY`]'s lock, before the wait that gives the
            // lock up, so a push that finds none idle comes after a thread
            // that found the queue empty and counted itself, or before one that
            // will find it full.
            // (`VICTORY_TABLES_FAST` takes this rule too.)
            if IDLE.load(SeqCst) > 0 || !(crate::toggled_off!("VICTORY_THIN_WAKE_IDLE") || crate::descriptor::host::tables_fast()) {
                WORK.notify_one();
            }
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// The words put next can be run once only ([`Recording::once`]).
fn run_once(front: &Front) {
    if let Some(recording) = &front.recording {
        recording.once.store(true, Release);
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate. The optional scheduler changes only
/// translator admission, never the order of entries on the submission lane.
static READY: Mutex<Ready> = Mutex::new(Ready { entries: VecDeque::new(), urgent_pops: 0 });
static SUBMIT_AGE: AtomicU64 = AtomicU64::new(1);
static PRIORITY_PICKS: AtomicU64 = AtomicU64::new(0);
static PRIORITY_YIELDS: AtomicU64 = AtomicU64::new(0);
static PRIORITY_FAIR: AtomicU64 = AtomicU64::new(0);
static PRIORITY_INVERSIONS: AtomicU64 = AtomicU64::new(0);
static PRIORITY_CONTINUATIONS: AtomicU64 = AtomicU64::new(0);
static PRIORITY_WAIT: AtomicU64 = AtomicU64::new(0);
static PRIORITY_WAIT_MAX: AtomicU64 = AtomicU64::new(0);
static PRIORITY_WAIT_COUNT: AtomicU64 = AtomicU64::new(0);
static PRIORITY_WAIT_OVER_MS: AtomicU64 = AtomicU64::new(0);
static CLOSE_PARKED: AtomicU64 = AtomicU64::new(0);
static CLOSE_WAKED: AtomicU64 = AtomicU64::new(0);
static CLOSE_PARK_US: AtomicU64 = AtomicU64::new(0);
static CLOSE_PARK_MAX: AtomicU64 = AtomicU64::new(0);
static CLOSE_PARK_RACED: AtomicU64 = AtomicU64::new(0);
const URGENT_BURST: usize = 8;

fn prioritize_submitted() -> bool {
    // Without verification there is no submitted transition in Inner.
    // Read once, not an AB switch: pending jobs must keep the same age and
    // enqueue-timestamp contract until they leave the pool.
    static ON: OnceLock<bool> = OnceLock::new();
    verify() && *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_SUBMITTED_FIRST").is_some_and(|v| v == "1"))
}

/// Observe the unchanged scheduler, for an independent baseline. This also
/// enables receipt/timestamp collection but never changes its pick or yield.
fn priority_observed() -> bool {
    static PROBE: OnceLock<bool> = OnceLock::new();
    prioritize_submitted() || (verify() && *PROBE.get_or_init(|| std::env::var_os("VICTORY_THIN_SUBMITTED_PROBE").is_some_and(|v| v == "1")))
}

/// Nanoseconds in a private monotonic clock; zero means not timestamped.
fn priority_now() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64 + 1
}

struct Ready {
    entries: VecDeque<Arc<Recording>>,
    urgent_pops: usize,
}

impl Ready {
    fn push_back(&mut self, recording: Arc<Recording>, observed: bool) {
        if observed {
            recording.ready_at.store(priority_now(), Relaxed);
        }
        self.entries.push_back(recording);
    }

    fn push_front(&mut self, recording: Arc<Recording>, observed: bool) {
        if observed {
            recording.ready_at.store(priority_now(), Relaxed);
        }
        self.entries.push_front(recording);
    }

    fn pop_next(&mut self, priority: bool, observed: bool) -> Option<Arc<Recording>> {
        if !priority && !observed {
            return self.entries.pop_front();
        }
        // The age is first submit admission, not queue execution order.
        // A recording already waiting here may become submitted in place.
        // Read each age once: zero can become nonzero concurrently, but
        // neither choice can admit a recording twice or undo verification.
        let mut oldest = None;
        let mut speculative = None;
        for (i, recording) in self.entries.iter().enumerate() {
            let age = recording.submit_age.load(Acquire);
            if age == 0 {
                speculative.get_or_insert(i);
            } else if oldest.is_none_or(|(_, before)| age < before) {
                oldest = Some((i, age));
            }
        }
        if !priority {
            // Baseline: the front is still taken even when an older
            // submitted recording is waiting behind it. Count that exact
            // scheduling decision, not an estimate of its wall effect.
            if oldest.is_some_and(|(i, _)| i != 0) {
                PRIORITY_INVERSIONS.fetch_add(1, Relaxed);
            }
            let recording = self.entries.pop_front()?;
            if recording.submit_age.load(Acquire) != 0 {
                Self::note_urgent_wait(&recording);
            }
            return Some(recording);
        }
        if let Some(i) = speculative
            && (oldest.is_none() || self.urgent_pops >= URGENT_BURST)
        {
            if oldest.is_some() {
                PRIORITY_FAIR.fetch_add(1, Relaxed);
                PRIORITY_INVERSIONS.fetch_add(1, Relaxed);
            }
            self.urgent_pops = 0;
            return self.entries.remove(i);
        }
        let (i, _) = oldest?;
        self.urgent_pops = self.urgent_pops.saturating_add(1);
        if i != 0 {
            PRIORITY_PICKS.fetch_add(1, Relaxed);
        }
        let recording = self.entries.remove(i)?;
        Self::note_urgent_wait(&recording);
        Some(recording)
    }

    fn note_urgent_wait(recording: &Recording) {
        // A speculative job may have been sitting in READY before submit.
        // Charge only the time for which it was both submitted and ready,
        // not time spent translating, blocked on other work, or unsubmitted.
        let since = recording.ready_at.load(Relaxed).max(recording.submitted_at.load(Relaxed));
        if since != 0 {
            let waited = priority_now().saturating_sub(since);
            PRIORITY_WAIT.fetch_add(waited, Relaxed);
            PRIORITY_WAIT_MAX.fetch_max(waited, Relaxed);
            PRIORITY_WAIT_COUNT.fetch_add(1, Relaxed);
            if waited >= 1_000_000 {
                PRIORITY_WAIT_OVER_MS.fetch_add(1, Relaxed);
            }
        }
    }

    fn older_waiting(&self, recording: &Recording) -> bool {
        let own = recording.submit_age.load(Acquire);
        self.entries.iter().any(|r| {
            let age = r.submit_age.load(Acquire);
            age != 0 && (own == 0 || age < own)
        })
    }

    /// Transfer the scheduled recording back to the pool at a chunk boundary
    /// only when a submitted recording with an earlier admission is waiting.
    /// Caller still holds Inner and has published all observations and words;
    /// `scheduled` stays true throughout. READY never takes an Inner lock.
    fn yield_to_older(&mut self, recording: &Arc<Recording>) -> bool {
        if !self.older_waiting(recording) {
            return false;
        }
        debug_assert!(!self.entries.iter().any(|r| Arc::ptr_eq(r, recording)));
        self.push_back(recording.clone(), true);
        PRIORITY_YIELDS.fetch_add(1, Relaxed);
        true
    }
}
static WORK: Condvar = Condvar::new();

/// Where a recording the submit line stands for is ([`stand_state`]): in [`READY`] with no thread
/// on it; being translated; parked at its close; with no translator at all (a recording that waits
/// for its submission, which one in the line has had).
pub(crate) const STAND_IN_READY: usize = 0;
pub(crate) const STAND_TRANSLATING: usize = 1;
pub(crate) const STAND_PARKED: usize = 2;
pub(crate) const STAND_UNSCHEDULED: usize = 3;

/// The recording the line last found in [`READY`] (its address; 0: none yet), and when a list
/// thread took it from there ([`priority_now`]; 0: not since that look). Costs a list thread one
/// relaxed load a recording it takes.
static WATCHED: AtomicUsize = AtomicUsize::new(0);
static WATCHED_TAKEN: AtomicU64 = AtomicU64::new(0);

/// For the line's stats of stands: where the first of `recordings` that is not translated is
/// (`None`: all are). Called by the line's thread, only when nothing is free to run, with no lock
/// of the line's held. Locks in [`Ready::yield_to_older`]'s order, `Inner` then [`READY`]; an
/// `Inner` someone holds is its translator's (verifying, or moving a chunk) and is not waited for.
pub(crate) fn stand_state(recordings: &[Arc<Recording>]) -> Option<usize> {
    let recording = recordings.iter().find(|r| !r.done())?;
    let inner = match recording.inner.try_lock() {
        Ok(inner) => inner,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return Some(STAND_TRANSLATING),
    };
    if recording.done() {
        return None;
    }
    if inner.parked_close {
        return Some(STAND_PARKED);
    }
    if !inner.scheduled {
        return Some(STAND_UNSCHEDULED);
    }
    let ready = held(&READY);
    if !ready.entries.iter().any(|r| Arc::ptr_eq(r, recording)) {
        return Some(STAND_TRANSLATING);
    }
    // Under `READY`'s lock: a thread that takes it after this sees what is watched.
    WATCHED_TAKEN.store(0, Relaxed);
    WATCHED.store(Arc::as_ptr(recording) as usize, Relaxed);
    Some(STAND_IN_READY)
}

/// A list thread took `recording` from [`READY`].
fn note_taken(recording: &Arc<Recording>) {
    if WATCHED.load(Relaxed) == Arc::as_ptr(recording) as usize {
        WATCHED_TAKEN.store(priority_now(), Relaxed);
    }
}

/// How long ago, in microseconds, the recording [`stand_state`] last found in [`READY`] was taken
/// from it (`None`: it was not). Told once: the line cuts its wait there, so that a wait of 1 to
/// 2 ms that the take fell in is not all counted as time in [`READY`].
pub(crate) fn watched_taken_us_ago() -> Option<u64> {
    let at = WATCHED_TAKEN.swap(0, Relaxed);
    (at != 0).then(|| priority_now().saturating_sub(at) / 1000)
}

/// Translating threads waiting on [`WORK`] (counted under [`READY`]'s lock).
static IDLE: AtomicUsize = AtomicUsize::new(0);
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SLOWEST_US: AtomicU64 = AtomicU64::new(0);
static SLOWEST_LIST: Mutex<Option<SlowList>> = Mutex::new(None);

struct SlowList {
    us: u64,
    calls: u64,
    kind: u32,
    pipes: Option<(usize, Vec<String>)>,
}

fn note_slow(us: u64, calls: u64, kind: u32, back: This) {
    #[cfg(windows)]
    let pipes = super::host_pipelines_summary(back, 4);
    #[cfg(not(windows))]
    let pipes: Option<(usize, Vec<String>)> = None;
    let mut slot = held(&SLOWEST_LIST);
    if slot.as_ref().is_none_or(|s| us > s.us) {
        SLOWEST_US.store(us, Relaxed);
        *slot = Some(SlowList { us, calls, kind, pipes });
    }
}

/// Slowest single list chunk translation (>= 5 ms) since the last call.
pub(crate) fn take_slowest() -> Option<String> {
    SLOWEST_US.store(0, Relaxed);
    let item = held(&SLOWEST_LIST).take()?;
    let pipe_desc = match item.pipes {
        Some((total, names)) if !names.is_empty() => format!(", {total} pipes: {}", names.join(", ")),
        Some((total, _)) if total > 0 => format!(", {total} pipes"),
        _ => String::new(),
    };
    Some(format!(
        "kind={} {:.1} ms ({} calls{pipe_desc})",
        item.kind,
        item.us as f64 / 1e3,
        item.calls
    ))
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    /// Its list of ours is a direct list whatever its type.
    direct: bool,
    inner: Mutex<Inner>,
    /// The list of ours once allocated (0: none yet); mirrors `inner.back` so
    /// `Recording::back` on the submitting thread never contends on `self.inner`.
    back: AtomicUsize,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// First actual title submit admission; zero before submission. Not a
    /// fence, verification receipt, or permission to run the recording.
    submit_age: AtomicU64,
    // Only allocated by an actual certified native SR HLE recording.
    warp_claim: std::sync::OnceLock<Arc<crate::fg_cam::WarpRecordingClaim>>,
    submitted_at: AtomicU64,
    ready_at: AtomicU64,
    /// Its stream holds words that can be run once only.
    once: AtomicBool,
    /// The title thread that closed the list (`VICTORY_NATIVE_RING` census).
    closer: std::sync::atomic::AtomicU32,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`], being translated, or has an armed close
    /// continuation. All three own the same scheduled token.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// The terminal CLOSE has been reached but not executed. Its entire
    /// original chunk is already in kept, never split or replayed here.
    pending_close: bool,
    /// Only the exact Coming publication owns the next READY admission.
    parked_close: bool,
    /// Submissions this recording is part of that were counted when sent
    /// (`VICTORY_WAKE_LAST_LIST`): the translated recording takes one off each.
    groups: Vec<Arc<AtomicUsize>>,
    /// With [`verify`]: the title submitted it; what was translated before that was looked at again.
    submitted: bool,
    verified: bool,
    /// The look found a change: the stream is translated again from its beginning.
    redone: bool,
    /// The descriptor records read by what was translated before the submission.
    looked: Vec<(u64, [u32; 3])>,
    /// `VICTORY_THIN_RING_LOOKS`: the slabs of the table ring a record was read in, and the lap each had then.
    ring: RingLooks,
    /// `VICTORY_TABLES_INPLACE`: a write of the list touched a constant buffer a draw reads in
    /// place, so it is translated anew with every table made afresh.
    no_inplace: bool,
}

impl Recording {
    fn new(kind: u32, direct: bool) -> Self {
        Recording {
            kind,
            direct,
            inner: Mutex::default(),
            back: AtomicUsize::new(0),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            submit_age: AtomicU64::new(0),
            warp_claim: std::sync::OnceLock::new(),
            submitted_at: AtomicU64::new(0),
            ready_at: AtomicU64::new(0),
            once: AtomicBool::new(false),
            closer: std::sync::atomic::AtomicU32::new(0),
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Called while the recording's Inner is held, at its first real submit.
    fn mark_submit_age(&self) {
        if self.submit_age.load(Relaxed) == 0 {
            let age = SUBMIT_AGE.fetch_add(1, Relaxed);
            assert_ne!(age, 0, "thin submit admission counter wrapped");
            self.submitted_at.store(priority_now(), Relaxed);
            self.submit_age.store(age, Release);
        }
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        self.back.load(Acquire) as This
    }

    /// Called with Inner held, after retaining the whole chunk and all of
    /// its descriptor observations. The callback is never called inline.
    /// If publication beat registration, the same owner resumes CLOSE.
    fn arm_close(
        self: &Arc<Self>, inner: &mut Inner, coming: &crate::host::aside::Coming,
        enqueue: impl FnOnce(Arc<Recording>) + Send + 'static,
    ) -> bool {
        assert!(inner.scheduled && !inner.closed && !inner.pending_close && !inner.parked_close);
        inner.pending_close = true;
        inner.parked_close = true;
        let recording = self.clone();
        let began = std::time::Instant::now();
        if coming.park_running(move || {
            // Publication is complete; do not consume the RefreshBatch.
            // The callback keeps the back list/allocator/steps alive even
            // if Front::leave has abandoned the title's reference.
            {
                let mut inner = held(&recording.inner);
                assert!(inner.scheduled && inner.pending_close && inner.parked_close && !inner.closed);
                inner.parked_close = false;
            }
            let us = began.elapsed().as_micros() as u64;
            CLOSE_WAKED.fetch_add(1, Relaxed);
            CLOSE_PARK_US.fetch_add(us, Relaxed);
            CLOSE_PARK_MAX.fetch_max(us, Relaxed);
            enqueue(recording);
        }) {
            CLOSE_PARKED.fetch_add(1, Relaxed);
            true
        } else {
            inner.parked_close = false;
            CLOSE_PARK_RACED.fetch_add(1, Relaxed);
            false
        }
    }

    /// Translates what there is.
    fn run(self: &Arc<Self>) {
        self.run_with_verify(verify());
    }

    fn run_with_verify(self: &Arc<Self>, verifying: bool) {
        // (a resource the title lets go of now keeps its record until this ends)
        let _reads = crate::resource::Reader::begin();
        loop {
            // A scheduled recording has one translator. The front and the
            // submitter can enqueue/mark submitted under inner, but neither
            // reads the speculative observations. Keep their allocation with
            // the translator while the chunk runs, not a second TLS vector.
            let mut retired_looks = None;
            let (chunk, back, veto, looks, owned_looks, resuming_close) = {
                let mut guard = held(&self.inner);
                let inner = &mut *guard;
                assert!(!inner.parked_close, "parked recording has no translator");
                // Resume the original terminal CLOSE before verification.
                // Submit may have arrived while parked. The old translator
                // would finish this chunk (including CLOSE) before seeing
                // submitted, and only then decide whether to replay it.
                let resuming_close = std::mem::take(&mut inner.pending_close);
                if !resuming_close && verifying {
                    if inner.submitted && !inner.verified {
                        inner.verified = true;
                        // (A write after a draw to a constant buffer the draw reads in place: the card
                        // reads the last bytes, the draw wanted those of its place among the steps.)
                        let hazard = inner.back != 0 && super::held_host(inner.back as This).is_some_and(|host| host.inplace_hazard());
                        let ring_moved = !inner.ring.unchanged();
                        if ring_moved && !self.abandoned.load(Acquire) {
                            RING_LOOKS[2].fetch_add(1, Relaxed);
                        }
                        if !self.abandoned.load(Acquire) && (hazard || ring_moved || !records_match(&inner.looked, record_now)) {
                            #[cfg(feature = "diagnostics")]
                            for &(at, words) in &inner.looked {
                                if record_now(at) != words {
                                    crate::announce::record_changed(at as usize);
                                }
                            }
                            VERIFIED[1].fetch_add(1, Relaxed);
                            if hazard {
                                inner.no_inplace = true;
                                crate::port_cbv::inplace_count(crate::port_cbv::count::REDONE);
                            }
                            // From its beginning: the first word of the stream resets the list of ours.
                            if inner.back != 0 && !inner.closed {
                                super::close(inner.back as This);
                            }
                            inner.closed = false;
                            inner.redone = true;
                            for words in std::mem::take(&mut inner.kept).into_iter().rev() {
                                inner.chunks.push_front(words);
                            }
                        }
                        inner.ring = RingLooks::default();
                        if looked_move() {
                            // No new speculative reads after verified. Give
                            // the allocation back outside the recording lock.
                            LOOKED_MOVE[1].fetch_add((inner.looked.capacity() * std::mem::size_of::<(u64, [u32; 3])>()) as u64, Relaxed);
                            retired_looks = Some(std::mem::take(&mut inner.looked));
                        } else {
                            inner.looked.clear();
                        }
                        VERIFIED[0].fetch_add(1, Relaxed);
                    }
                    if inner.closed && inner.chunks.is_empty() {
                        if !inner.submitted || self.done() {
                            inner.scheduled = false;
                            return;
                        }
                        let (kept, groups) = (std::mem::take(&mut inner.kept), std::mem::take(&mut inner.groups));
                        // `VICTORY_TRANSLATE_REPLAY` (`replay.rs`): the passes run before the
                        // recording is said to be done, still its one translator, its lock let go.
                        #[cfg(feature = "ab")]
                        if replay::wanted() && !self.abandoned.load(Acquire) {
                            let veto = inner.no_inplace;
                            drop(guard);
                            replay::run(self.kind, self.direct, &kept, veto);
                            guard = held(&self.inner);
                        }
                        guard.scheduled = false;
                        self.done.store(true, Release);
                        drop(guard);
                        self.finish(kept, &groups);
                        return;
                    }
                    if self.once.load(Acquire) && !inner.submitted {
                        inner.scheduled = false;
                        return;
                    }
                }
                let chunk = if resuming_close {
                    None
                } else {
                    let Some(chunk) = inner.chunks.pop_front() else {
                        inner.scheduled = false;
                        return;
                    };
                    if inner.back == 0 {
                        let back = back_list(self.kind, self.direct) as usize;
                        inner.back = back;
                        self.back.store(back, Release);
                    }
                    Some(chunk)
                };
                let looks = verifying && !inner.verified;
                let owned = (looks && looked_move()).then(|| std::mem::take(&mut inner.looked));
                (chunk, inner.back as This, inner.no_inplace, looks, owned, resuming_close)
            };
            drop(retired_looks);
            let began = std::time::Instant::now();
            let owned = owned_looks.is_some();
            let prior = owned_looks.as_ref().map_or(0, Vec::len);
            if looks {
                LOOKED.with_borrow_mut(|l| {
                    if let Some(records) = owned_looks {
                        l.begin_owned(records);
                    } else {
                        l.begin();
                    }
                });
            }
            let census = census::begin();
            // (In the flight record a long chunk says what its thread did, and one that
            // stands has its stack taken: `flight::sampler`.)
            let watched = crate::flight::sampler::watch();
            let spent = crate::timeline::span("translating a list's calls");
            victory_core::ring::translating(self.closer.load(Relaxed));
            crate::draw::set_inplace_veto(veto);
            let park = |list| {
                // The ring diagnostic and copyback capture have their own
                // close boundaries. Keep these special paths synchronous.
                if crate::host::aside::park_close_on() && !self.abandoned.load(Acquire)
                    && !victory_core::ring::active() && !crate::copyback::armed()
                {
                    super::held_host(list).and_then(|host| host.close_coming())
                } else {
                    None
                }
            };
            let (calls, closed, coming) = if resuming_close {
                // Exactly the original CLOSE, with its original host steps,
                // summary, ring bookkeeping and D3D12 allocator lifetime.
                // Another heap pass may still be running: park again without
                // consuming CLOSE or moving the wait to the submission lane.
                if let Some(coming) = park(back) {
                    (0, false, Some(coming))
                } else {
                    super::close(back);
                    (1, true, None)
                }
            } else {
                translate(back, chunk.as_deref().expect("a translating chunk"), || self.abandoned.load(Acquire), park)
            };
            crate::draw::set_inplace_veto(false);
            victory_core::ring::translating(0);
            spent.end();
            drop(watched);
            drop(census);
            let us = began.elapsed().as_micros() as u64;
            STATS[0].fetch_add(calls, Relaxed);
            STATS[1].fetch_add(us, Relaxed);
            if us >= 5_000 && us > SLOWEST_US.load(Relaxed) {
                note_slow(us, calls, self.kind, back);
            }
            let mut inner = held(&self.inner);
            if let Some(chunk) = chunk {
                inner.kept.push(chunk);
            }
            // In the flight record, the chunks that ended after the title had submitted their
            // list and their microseconds: translated on the chain, at least in part, while the
            // line may stand for them. Apart by why they were left until then: the records had
            // changed (all is translated again), the stream holds words that run once (our work,
            // upload memory), or the translating threads had not reached them.
            if inner.submitted {
                if inner.redone {
                    crate::tally!("thin.after_submit_anew_us", us);
                } else if self.once.load(Acquire) {
                    crate::tally!("thin.after_submit_once_us", us);
                } else {
                    crate::tally!("thin.after_submit_behind_us", us);
                }
            }
            if looks {
                LOOKED.with_borrow_mut(|l| {
                    if owned {
                        l.end_owned(&mut inner.looked);
                        LOOKED_MOVE[0].fetch_add(((inner.looked.len() - prior) * std::mem::size_of::<(u64, [u32; 3])>()) as u64, Relaxed);
                    } else {
                        l.end(&mut inner.looked);
                    }
                    l.finish_ring(&mut inner.ring);
                });
            }
            if let Some(coming) = coming {
                // This is the only exit for an interrupted terminal CLOSE.
                // No other chunk can run before the exact result arrives.
                if self.arm_close(&mut inner, &coming, |recording| {
                    held(&READY).push_back(recording, priority_observed());
                    WORK.notify_one();
                }) {
                    return;
                }
                // Already published: keep custody and execute CLOSE next.
                continue;
            }
            // Do not interrupt a chunk, the observation transfer above, or
            // completion/verification of a closed recording. The next
            // translator resumes the same back list, kept stream and veto.
            if !closed && !inner.chunks.is_empty() && priority_observed() {
                let mut ready = held(&READY);
                if prioritize_submitted() {
                    if ready.yield_to_older(self) {
                        drop(ready);
                        drop(inner);
                        WORK.notify_one();
                        return;
                    }
                } else if ready.older_waiting(self) {
                    // Baseline only: this active owner will continue with
                    // another chunk despite an earlier submitted waiter.
                    PRIORITY_CONTINUATIONS.fetch_add(1, Relaxed);
                }
            }
            if closed && verifying {
                inner.closed = true;
                continue;
            }
            if closed {
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                let groups = std::mem::take(&mut inner.groups);
                #[cfg(feature = "ab")]
                if replay::wanted() && !self.abandoned.load(Acquire) {
                    let veto = inner.no_inplace;
                    drop(inner);
                    replay::run(self.kind, self.direct, &kept, veto);
                    inner = held(&self.inner);
                }
                self.done.store(true, Release);
                crate::host::front_ahead::wake();
                self.moved.notify_all();
                drop(inner);
                give_back(kept);
                STATS[2].fetch_add(1, Relaxed);
                // The line looks again when a submission has its last list
                // translated, not at each of its lists: until then the look
                // finds it not met again (and takes the line's lock from the
                // submitting thread to find out). Recordings sent while the
                // switch was off carry no count and wake as before.
                // (Every count is taken off, whether the switch is on now or not.)
                let mut last = false;
                for group in &groups {
                    last |= group.fetch_sub(1, AcqRel) == 1;
                }
                if groups.is_empty() || last || !wake_last_list() {
                    crate::queue::line_moved();
                }
            }
        }
    }

    /// Translated to its end: whoever waits for it is told. Not with its lock
    /// held: the line's thread asks for the list under the line's.
    fn finish(&self, kept: Vec<Vec<u64>>, groups: &[Arc<AtomicUsize>]) {
        crate::host::front_ahead::wake();
        self.moved.notify_all();
        give_back(kept);
        STATS[2].fetch_add(1, Relaxed);
        let mut last = false;
        for group in groups {
            last |= group.fetch_sub(1, AcqRel) == 1;
        }
        if groups.is_empty() || last || !wake_last_list() {
            crate::queue::line_moved();
        }
    }
}

/// Whether a recording's descriptor records are looked at again once the title
/// submitted it, and the recording is translated anew if one of them is
/// another by then (`VICTORY_THIN_VERIFY=1`, off by default, read once).
///
/// Why: descriptors are the card's to read when the list runs, so the title may
/// write them until it submits the list, and does: 79 lists a second were
/// translated with a constant buffer or a view that was another one at the
/// submission (lk2-1201-1508), and the draws of them ran with another draw's.
/// That was the meshes, hair and plants missing for a frame. Translating
/// only what is submitted mends it too, at the cost of the time the translation
/// had beside the title's recording (25.4 ms a frame against 24.3 and, with the
/// fault, 22.9).
///
/// The records are read where the title wrote them, by the translating threads
/// (no copy of them is kept but the 24 bytes of each record read). A stream
/// with words that can be run once only waits for the submission.
fn verify() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_VERIFY"))
}

/// VICTORY_THIN_LOOKED_MOVE=1 (off by default, read once): transfer the
/// recording's exact descriptor observations to the exclusive translator
/// for each chunk and back. This eliminates the TLS-to-recording append,
/// keeps the same per-chunk deduplication/stamps and submission verification,
/// and releases the observation allocation after verification. It does not
/// extend descriptor immutability, skip reads, or change submission order.
fn looked_move() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_THIN_LOOKED_MOVE"))
}

/// Recordings looked at again, and translated anew.
static VERIFIED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
// Bytes no longer appended from a second allocation; capacity released at
// verification. The latter is turnover, not a resident-memory reduction.
static LOOKED_MOVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `VICTORY_THIN_RING_LOOKS=1` (off by default; live with `VICTORY_AB`; needs `VICTORY_THIN_VERIFY` and
/// `VICTORY_NATIVE_R2=2`): a record read inside a table the ring (`victory_core::r2gap`) handed out is not stored and read
/// again at the submission. A table is written once, whole, by the title's filler before any word names it, and the
/// ring gives its bytes out again only after the lists that could read them have run, so a record read there cannot be
/// another at the submission unless its slab was entered again meanwhile: that is the one thing looked at (a lap
/// count a slab, taken before a chunk's first read and compared at the submission; a slab entered again has the
/// recording translated anew as a changed record would). The records of the title's persistent heaps and of tables
/// that fell to the title's allocator lie outside the ring and keep the second look. Read once a chunk.
/// Stats line: `RING_LOOKS`.
fn ring_looks() -> bool {
    crate::toggled_off!("VICTORY_THIN_RING_LOOKS")
}

/// Observations not stored because they lay in a ring table, observations kept (every other one, before deduplication),
/// and recordings translated anew because a slab they read was entered again.
static RING_LOOKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The slabs of the table ring a recording read records in, and the lap (`r2gap::lap`) each had before the first read of
/// the chunk that saw it. Of a recording the first lap of a slab counts: a slab that is another lap later was entered
/// again while a list that read it was not yet submitted.
#[derive(Clone, Copy, Default)]
struct RingLooks {
    mask: u16,
    laps: [u32; victory_core::r2gap::RING_SLABS],
}

impl RingLooks {
    /// Takes `other`'s slabs that this has not seen.
    fn merge(&mut self, other: &RingLooks) {
        for s in 0..victory_core::r2gap::RING_SLABS {
            if other.mask >> s & 1 != 0 && self.mask >> s & 1 == 0 {
                self.mask |= 1 << s;
                self.laps[s] = other.laps[s];
            }
        }
    }

    /// Whether no slab read from was entered again since.
    fn unchanged(&self) -> bool {
        self.mask == 0 || (0..victory_core::r2gap::RING_SLABS).all(|s| self.mask >> s & 1 == 0 || victory_core::r2gap::lap(s) == self.laps[s])
    }
}

fn record_now(at: u64) -> [u32; 3] {
    // SAFETY: a descriptor slot of the title's, read as the translation read
    // it; the lists that read it have not run.
    unsafe { (crate::native_r2::seen(at) as *const [u32; 3]).read_unaligned() }
}

/// Whether all speculative observations match the submitted records.
fn records_match(looked: &[(u64, [u32; 3])], mut now: impl FnMut(u64) -> [u32; 3]) -> bool {
    looked.iter().all(|&(at, words)| now(at) == words)
}

/// The descriptor records the thread read since [`Looked::begin`]. Only
/// identical observations may be deduplicated: a slot can change and change
/// back before submission, and both observations must be verified.
struct Looked {
    on: bool,
    stamp: u32,
    /// With [`ring_looks`] and the ring in use: its first byte and a slab's bytes, the laps taken at [`Looked::begin`],
    /// the slabs read from since, and the counts of [`RING_LOOKS`] not yet added.
    ring: Option<(usize, usize)>,
    seen: RingLooks,
    laps: [u32; victory_core::r2gap::RING_SLABS],
    counted: [u32; 2],
    /// Handle, chunk stamp and exact index into `read`, fitting in the same
    /// 16 bytes as the former handle/stamp entry.
    known: Vec<(u64, u32, u32)>,
    read: Vec<(u64, [u32; 3])>,
}

impl Looked {
    const EMPTY: Looked = Looked {
        on: false, stamp: 0, ring: None, seen: RingLooks { mask: 0, laps: [0; victory_core::r2gap::RING_SLABS] },
        laps: [0; victory_core::r2gap::RING_SLABS], counted: [0; 2], known: Vec::new(), read: Vec::new(),
    };

    fn begin_owned(&mut self, records: Vec<(u64, [u32; 3])>) {
        debug_assert!(!self.on && self.read.is_empty());
        self.read = records;
        self.begin();
    }

    fn begin(&mut self) {
        self.on = true;
        self.ring = if ring_looks() { victory_core::r2gap::ring() } else { None };
        if self.ring.is_some() {
            // Before the chunk's first read, so a slab entered again after a read shows as another lap.
            for (s, lap) in self.laps.iter_mut().enumerate() {
                *lap = victory_core::r2gap::lap(s);
            }
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.known.is_empty() {
            self.known = vec![(0, 0, 0); 4096];
        }
        // Zero is reserved for stale entries, even after the stamp wraps.
        if self.stamp == 0 {
            self.known.fill((0, 0, 0));
            self.stamp = 1;
        }
    }

    fn look(&mut self, handle: u64, words: [u32; 3]) {
        if !self.on {
            return;
        }
        census::observe(handle, words);
        if let Some((lo, slab)) = self.ring {
            // A ring table: not stored. Which slab it is in is all the submission has to look at again.
            let slab_idx = (handle as usize)
                .checked_sub(lo)
                .map(|d| if slab.is_power_of_two() { d >> slab.trailing_zeros() } else { d / slab });
            if let Some(s) = slab_idx.filter(|&s| s < victory_core::r2gap::RING_SLABS) {
                if self.seen.mask >> s & 1 == 0 {
                    self.seen.mask |= 1 << s;
                    self.seen.laps[s] = self.laps[s];
                }
                self.counted[0] += 1;
                return;
            }
            self.counted[1] += 1;
        }
        let known = &mut self.known[(handle >> 5) as usize & 4095];
        if known.0 == handle && known.1 == self.stamp
            && self.read.get(known.2 as usize).is_some_and(|&(_, seen)| seen == words)
        {
            return;
        }
        // This is a correctness check, not a faster verification path: do not
        // discard differing words (or replace an earlier observation).
        *known = u32::try_from(self.read.len()).map_or((0, 0, 0), |i| (handle, self.stamp, i));
        self.read.push((handle, words));
        census::add(census::Metric::Retained, 1);
    }

    fn end(&mut self, to: &mut Vec<(u64, [u32; 3])>) {
        self.on = false;
        to.append(&mut self.read);
    }

    fn end_owned(&mut self, to: &mut Vec<(u64, [u32; 3])>) {
        debug_assert!(self.on && to.is_empty());
        self.on = false;
        *to = std::mem::take(&mut self.read);
    }

    /// After [`Looked::end`]: the slabs this chunk read from go to the recording, the counts to the stats line.
    fn finish_ring(&mut self, ring: &mut RingLooks) {
        if self.ring.take().is_some() {
            ring.merge(&std::mem::take(&mut self.seen));
            RING_LOOKS[0].fetch_add(u64::from(std::mem::take(&mut self.counted[0])), Relaxed);
            RING_LOOKS[1].fetch_add(u64::from(std::mem::take(&mut self.counted[1])), Relaxed);
        }
    }
}

thread_local! {
    static LOOKED: std::cell::RefCell<Looked> =
        const { std::cell::RefCell::new(Looked::EMPTY) };
}

/// Whether this chunk is collecting the exact per-record submission
/// observations. Whole-table reuse may rely on earlier observations only
/// in this mode: the recording keeps them until verification, not merely
/// a slab stamp. No change to the verifier's reads or replay decision.
pub(crate) fn observing_exact_records() -> bool {
    LOOKED.with_borrow(|looked| looked.on && looked.ring.is_none())
}

/// A draw or dispatch being translated goes by the descriptor record at
/// `handle` ([`verify`]).
#[inline]
pub(crate) fn looked_at(handle: u64, words: [u32; 3]) {
    if !verify() {
        return;
    }
    LOOKED.with_borrow_mut(|l| l.look(handle, words));
}

/// For the list benches: what `work` reads of the title's descriptor records, taken and looked at
/// again as a submitted recording's is ([`verify`]). The records kept and whether they held.
#[cfg(test)]
pub(crate) fn bench_looks(work: impl FnOnce()) -> (usize, bool) {
    LOOKED.with_borrow_mut(Looked::begin);
    work();
    let mut looked = Vec::new();
    LOOKED.with_borrow_mut(|l| l.end(&mut looked));
    (looked.len(), records_match(&looked, record_now))
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            if self.abandoned.load(Acquire) && crate::descriptor::stage_lifetime::enabled() {
                // SAFETY: the last Recording owner is dropping; no translator
                // can still access its private back list, which is not submitted.
                let back = unsafe { &*(inner.back as This).cast::<super::List>() };
                if let Some(s) = back.state.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    s.stage_abandoned();
                }
            }
            held(&BACKS).push(inner.back);
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// A list of ours, closed.
fn back_list(kind: u32, direct: bool) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        let list = unsafe { &mut *(back as *mut List) };
        list.kind = kind;
        list.direct = direct;
        // (With `VICTORY_LIST_LAZY=0` it may still hold a host list made for
        // another queue: a list runs only on a queue of its type.)
        if list.host.as_ref().is_some_and(|h| h.engine != super::engine_of(list)) {
            list.host = None;
        }
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    // SAFETY: made just now, nobody else has it.
    unsafe { (*(list as *mut List)).direct = direct };
    super::close(list);
    list
}

fn start() {
    let threads = std::env::var("VICTORY_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8usize).clamp(1, 32);
    // (`ab` builds: four more that work only while `VICTORY_LIST_MORE` is on, and all but four rest
    // while `VICTORY_LIST_FEWER` is.)
    let more = if cfg!(feature = "ab") { 4 } else { 0 };
    for i in 0..threads + more {
        let worker = move || {
            crate::cores::keep_many_on_fast_cores("victory-list");
            crate::queue::no_drain_here();
            let mut priority = crate::cores::Priority::new();
            loop {
                while i >= threads && !crate::toggled_off!("VICTORY_LIST_MORE") || i >= 4 && crate::toggled_off!("VICTORY_LIST_FEWER") {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                // `VICTORY_LIST_HIGH=1` (off by default): the list threads run at the highest priority of the
                // class and not at its normal one.
                priority.keep_at(
                    crate::toggled_off!("VICTORY_LIST_HIGH"),
                    windows_sys::Win32::System::Threading::THREAD_PRIORITY_HIGHEST,
                );
                let recording = {
                    let mut ready = held(&READY);
                    loop {
                        match ready.pop_next(prioritize_submitted(), priority_observed()) {
                            Some(r) => break r,
                            None => {
                                IDLE.fetch_add(1, SeqCst);
                                ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                                IDLE.fetch_sub(1, SeqCst);
                            }
                        }
                    }
                };
                note_taken(&recording);
                #[cfg(feature = "ab")]
                crate::burn::spin(crate::toggled_off!("VICTORY_BURN_LIST"), 1);
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, id = "E-GPU-LIST-THIN-THREAD-LESS-TRANSLATE-LISTS", "a thread less to translate lists");
        }
    }
    tracing::info!(threads, "list calls are written down and translated by threads of ours (VICTORY_THIN=1)");
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out), plus any `(structure, dst)` pairs from `GetBVHCompactedSize`
/// (`mode == 1`) dispatches recorded in those lists.
pub(crate) fn submitted(lists: &[This], origin: u64) -> (Arc<[Arc<Recording>]>, Vec<(u64, u64)>) {
    let mut size_queries = Vec::new();
    let recordings = submitted_recordings(lists, &mut size_queries, origin);
    if wake_last_list() {
        count_group(&recordings);
    }
    (recordings, size_queries)
}

/// With `VICTORY_WAKE_LAST_LIST=1` (off by default, read once, live with
/// `VICTORY_AB`): a translated recording wakes the line's thread only when it
/// was the last one of its submission still to translate. Before, each of the
/// 207 recordings a frame woke it: it took the line's lock, looked at every
/// queue's first entry, found the submission not met and went back to sleep
/// (the lock is the submitting thread's too). It is never left asleep for
/// good: the submission is put into the line after this count is made and
/// that wakes it, and a line with entries waits at most a millisecond.
fn wake_last_list() -> bool {
    crate::toggled_off!("VICTORY_WAKE_LAST_LIST")
}

/// Counts the recordings of one submission that are not translated yet, in
/// a count each of them takes one off when it is. The submitting thread
/// (the caller) is counted too until the end, so a count that falls to zero
/// there has nothing left to wake for: the submission goes into the line
/// after, which wakes it.
fn count_group(recordings: &[Arc<Recording>]) {
    let group = Arc::new(AtomicUsize::new(1));
    for recording in recordings {
        let mut inner = held(&recording.inner);
        // Completion takes the count under this lock too: a recording is
        // either seen done here (and not counted) or counts itself off.
        if !recording.done() {
            group.fetch_add(1, Relaxed);
            inner.groups.push(group.clone());
        }
    }
    group.fetch_sub(1, AcqRel);
}

fn submitted_recordings(lists: &[This], size_queries: &mut Vec<(u64, u64)>, origin: u64) -> Arc<[Arc<Recording>]> {
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            front.close();
            if let Some(claim) = front.recording.as_ref().and_then(|r| r.warp_claim.get()) {
                if front.submitted { claim.poison(); } else { crate::fg_cam::admit_warp_recording(claim, origin); }
            }
            if !front.submitted && front.packed_recording_id != 0 {
                front.packed_first.event(front.packed_recording_id, "submit-name", 0, 0, 0);
            }
            front.submitted = true;
            if verify()
                && let Some(recording) = &front.recording
            {
                let schedule = {
                    let mut inner = held(&recording.inner);
                    inner.submitted = true;
                    if priority_observed() {
                        // Repeated naming keeps the first admission age.
                        recording.mark_submit_age();
                    }
                    !recording.done() && !std::mem::replace(&mut inner.scheduled, true)
                };
                if schedule {
                    let mut ready = held(&READY);
                    if prioritize_submitted() {
                        ready.push_back(recording.clone(), true);
                    } else {
                        ready.push_front(recording.clone(), priority_observed());
                    }
                    drop(ready);
                    WORK.notify_one();
                }
            }
            if !front.size_queries.is_empty() {
                size_queries.extend_from_slice(&front.size_queries);
            }
            front.recording.clone()
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    census::line(frames);
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    if verify() {
        tracing::info!(
            "recordings whose descriptors were looked at again per frame (VICTORY_THIN_VERIFY): {:.1}, translated anew {:.2}",
            VERIFIED[0].swap(0, Relaxed) as f64 / frames,
            VERIFIED[1].swap(0, Relaxed) as f64 / frames
        );
        if ring_looks() {
            let (skipped, kept) = (RING_LOOKS[0].swap(0, Relaxed), RING_LOOKS[1].swap(0, Relaxed));
            tracing::info!(
                "descriptor observations of ring tables (VICTORY_THIN_RING_LOOKS): {:.0} a frame not stored nor read again, {:.0} kept ({:.0} % skipped), {:.2} recordings a frame translated anew for a slab entered again",
                skipped as f64 / frames,
                kept as f64 / frames,
                100.0 * skipped as f64 / (skipped + kept).max(1) as f64,
                RING_LOOKS[2].swap(0, Relaxed) as f64 / frames,
            );
        }
        if looked_move() {
            tracing::info!(
                "descriptor observation ownership (VICTORY_THIN_LOOKED_MOVE): {:.0} bytes/frame no longer appended, {:.0} bytes/frame capacity released",
                LOOKED_MOVE[0].swap(0, Relaxed) as f64 / frames,
                LOOKED_MOVE[1].swap(0, Relaxed) as f64 / frames,
            );
        }
        if priority_observed() {
            tracing::info!(
                "thin submitted-first admission (enabled={}): {:.1} non-front picks, {:.1} chunk-boundary transfers, {:.1} fairness picks, {:.1} decisions bypassing oldest urgent, {:.1} continuations beside older waiter/frame; urgent READY waits {:.1}/frame (of which {:.1} >= 1ms), {:.3} ms sum/frame (overlaps), {:.3} ms maximum single wait in window",
                prioritize_submitted(),
                PRIORITY_PICKS.swap(0, Relaxed) as f64 / frames,
                PRIORITY_YIELDS.swap(0, Relaxed) as f64 / frames,
                PRIORITY_FAIR.swap(0, Relaxed) as f64 / frames,
                PRIORITY_INVERSIONS.swap(0, Relaxed) as f64 / frames,
                PRIORITY_CONTINUATIONS.swap(0, Relaxed) as f64 / frames,
                PRIORITY_WAIT_COUNT.swap(0, Relaxed) as f64 / frames,
                PRIORITY_WAIT_OVER_MS.swap(0, Relaxed) as f64 / frames,
                PRIORITY_WAIT.swap(0, Relaxed) as f64 / 1_000_000.0 / frames,
                PRIORITY_WAIT_MAX.swap(0, Relaxed) as f64 / 1_000_000.0,
            );
        }
    }
    if crate::host::aside::park_close_on() {
        tracing::info!(
            "thin parked CLOSE: {:.1} parked, {:.1} resumed, {:.1} publication races/frame; suspended {:.3} ms sum/frame (overlaps), {:.3} ms max single suspension in window",
            CLOSE_PARKED.swap(0, Relaxed) as f64 / frames,
            CLOSE_WAKED.swap(0, Relaxed) as f64 / frames,
            CLOSE_PARK_RACED.swap(0, Relaxed) as f64 / frames,
            CLOSE_PARK_US.swap(0, Relaxed) as f64 / 1000.0 / frames,
            CLOSE_PARK_MAX.swap(0, Relaxed) as f64 / 1000.0,
        );
    }
    #[cfg(feature = "ab")]
    replay::line(frames);
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3]
    );
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant_plain = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline_plain = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch_plain = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x_plain = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
/// Work of ours (`super::external`), boxed.
const EXTERNAL: u64 = after(17);

/// Writes down work of ours at this place of a title list's stream
/// ([`super::external`]); gives it back if the list is not written down.
pub(super) fn put_external(this: This, work: super::External, claim: Option<Arc<crate::fg_cam::WarpRecordingClaim>>) -> Result<(), super::External> {
    if !wanted() || !on() {
        return Err(work);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(work);
    }
    if let (Some(recording), Some(claim)) = (&front.recording, claim)
        && let Err(claim) = recording.warp_claim.set(claim)
    {
        claim.poison();
        if let Some(old) = recording.warp_claim.get() { old.poison(); }
    }
    run_once(front);
    front.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
    Ok(())
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn list_close(this: This) -> HRESULT {
    // Stage 2 of `VICTORY_NATIVE_RING`: what this thread allocated for the list is written now.
    crate::watch::ring_close();
    let front = front(this);
    if let Some(recording) = &front.recording {
        recording.closer.store(victory_core::ring::thread_id(), Relaxed);
    }
    front.close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    // A null ends the run in the title's structure builder ("Failed to
    // allocate upload buffer"), so each reason is said once before it.
    if front.closed || front.recording.is_none() {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::error!(
                size,
                alignment,
                closed = front.closed,
                recording = front.recording.is_some(),
                id = "E-GPU-LIST-THIN-ALLOCATE-UPLOAD-LIST-RECORDING",
                "allocate_upload on a list that is not recording (VICTORY_THIN=1): answering null"
            );
        }
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        // (`Upload::new` said why)
        tracing::warn!(size, alignment, id = "E-GPU-LIST-THIN-ALLOCATE-UPLOAD-ROOM-LIST", "allocate_upload: no room for the list's upload memory (VICTORY_THIN=1), answering null");
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    run_once(front);
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    // Read now: the groups and the barriers they point to are the title's.
    // `VICTORY_BARRIER_PRECISE`: with it, the buffers a group names go with
    // the call (the words `groups_words` makes); without, as ever.
    // `VICTORY_CLAMP_GONE`: the same for the groups that make buffers visible
    // to indirect reads.
    if super::enhanced::precise() {
        front(this).put(BARRIER_GROUPS, &super::groups_words(count, groups));
        return;
    }
    if let Some(words) = super::gone_words(count, groups) {
        front(this).put(BARRIER_GROUPS, &words);
        return;
    }
    let wait = super::groups_wait(count, groups);
    let past = if super::groups_past(count, groups, wait) { super::PAST } else { 0 };
    front(this).put(BARRIER_GROUPS, &[u64::from(count), u64::from(wait) | past]);
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
    let f = front(this);
    if offset < 3 {
        f.root_c[offset as usize] = value;
    }
    compute_constant_plain(this, slot, value, offset);
}
/// `VICTORY_THIN_PIPELINE_AHEAD=1` (off unless exactly 1, read once): the
/// title's bind of a pipeline queues its host pipeline for idle workers at
/// the early priority (below every asked-for pipeline, never made on the
/// recording thread, capped under the backlog limit), without waiting. Without it the first draw
/// that a translating thread reaches asks and waits within the frame's
/// budget. In a first world frame 13,408 calls took 713 ms on those threads
/// (53 us a call against 3 us in a steady frame) with the pipelines' first
/// binds logged one after the other, and the submitting thread stood 52.8 ms
/// a frame for translations. That the waits at first binds are the cost is a
/// hypothesis from that log; not run in the game. A bound pipeline that is
/// never drawn is still made, at the lowest priority.
fn pipeline_ahead() -> bool {
    crate::asked_for!("VICTORY_THIN_PIPELINE_AHEAD")
}
extern "system" fn set_pipeline(this: This, pipeline: This) {
    let f = front(this);
    f.builder = crate::pipeline::is_builder(pipeline);
    f.packed_bind(pipeline);
    if pipeline_ahead() {
        crate::pipeline::ask_ahead(pipeline);
    }
    set_pipeline_plain(this, pipeline);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    let f = front(this);
    if (slot as usize) < f.uav_small.len() {
        f.uav_small[slot as usize] = if crate::shadow::in_buffer(address, 1).is_some_and(|b| b.1 <= (256 << 10)) {
            address
        } else {
            0
        };
    }
    compute_view(this, slot, address);
}
fn note_dispatch(this: This, x: u32, y: u32, z: u32) {
    let f = front(this);
    if f.builder
        && x == 1
        && y == 1
        && z == 1
        && (1..0x20).contains(&f.root_c[1])
        && f.root_c[2] == 1
        && let Some(&dst) = f.uav_small.iter().find(|&&a| a != 0)
    {
        let src = u64::from(f.root_c[0]) | u64::from(f.root_c[1]) << 32;
        f.size_queries.push((src, dst));
    }
}
extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    note_dispatch(this, x, y, z);
    dispatch_plain(this, x, y, z);
}
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    note_dispatch(this, x, y, z);
    dispatch_x_plain(this, x, y, z, flags);
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    let f = front(this);
    if !values.is_null() && offset < 3 && count > 0 {
        let take = (3 - offset as usize).min(count as usize);
        // SAFETY: `values` is non-null and holds at least `count` u32s.
        let src = unsafe { std::slice::from_raw_parts(values, take) };
        f.root_c[offset as usize..offset as usize + take].copy_from_slice(src);
    }
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    let stride = u64::from(crate::descriptor::rtv_stride());
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views at the render target stride.
        let handle = unsafe { if one_range != 0 { *handles + stride * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Experiments (`ab` builds, off by default, live with `VICTORY_AB`; the picture goes black): what
/// is left of a frame without our work for the title's. `VICTORY_NULL_DRAWS=1`: no draw and no
/// indirect execution reaches a host list; `VICTORY_NULL_COMPUTE=1`: no dispatch. Barriers, copies
/// and writes by the card stay, so the title's fences still move.
#[cfg(feature = "ab")]
fn null_work(op: u64) -> bool {
    const DRAWS: [u64; 5] =
        [Plain::DRAW as u64, Plain::DRAW_INDEXED as u64, Plain::DISPATCH_MESH as u64, Plain::DISPATCH_MESH_X as u64, Plain::EXECUTE_INDIRECT as u64];
    (DRAWS.contains(&op) && crate::toggled_off!("VICTORY_NULL_DRAWS"))
        || ((op == Plain::DISPATCH as u64 || op == Plain::DISPATCH_X as u64) && crate::toggled_off!("VICTORY_NULL_COMPUTE"))
}

/// Makes the calls of a stream on `list`: how many, and whether the last one
/// closed it, and the exact running pass if the terminal CLOSE was deferred.
/// Once `left` says so only what must not be lost is done. No prefix is
/// replayed on resumption: the caller keeps the original allocation whole.
fn translate(
    list: This, stream: &[u64], left: impl Fn() -> bool,
    park: impl Fn(This) -> Option<Arc<crate::host::aside::Coming>>,
) -> (u64, bool, Option<Arc<crate::host::aside::Coming>>) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        #[cfg(all(test, windows))]
        let _timed = list_bench::Timed::new(op);
        if calls % 64 == 0 {
            skip = left();
        }
        // (A pass of `replay.rs`: the recording's own translation took these already.)
        #[cfg(feature = "ab")]
        if (op == UPLOAD || op == EXTERNAL) && replay::replaying() {
            continue;
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        if op == EXTERNAL {
            // SAFETY: made by `put_external`, named once.
            let work = *unsafe { Box::from_raw(w[0] as *mut super::External) };
            // (A recording let go of drops it unrun.)
            if !skip {
                super::run_external(list, work);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        #[cfg(feature = "ab")]
        if null_work(op) {
            continue;
        }
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                if i == stream.len() && let Some(coming) = park(list) {
                    return (calls - 1, false, Some(coming));
                }
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS if matches!(w.get(1), Some(2 | 3 | 6)) => super::barrier_groups_replayed(list, w),
            BARRIER_GROUPS => super::barrier_groups_waited(list, n as u32, w[1] & 1 != 0, w[1] & super::PAST != 0),
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed, None)
}

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;

    fn ready_pool() -> Ready {
        Ready { entries: VecDeque::new(), urgent_pops: 0 }
    }

    fn admit(recording: &Recording) {
        let mut inner = held(&recording.inner);
        inner.submitted = true;
        recording.mark_submit_age();
    }

    /// A real pass runs on another thread; its result and callback are
    /// published through the same code as the production aside worker.
    #[test]
    fn parked_close_retains_once_stream_and_resource_custody() {
        use crate::host::aside::{begin_park_test, Refresh, RefreshBatch};
        use std::sync::mpsc::channel;
        use std::time::Duration;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let page: *mut u8 = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() };
        assert!(!page.is_null());
        let shadow = crate::shadow::Shadow::unbacked(0x1000_0000, page, 4096, false);
        let generation: Arc<[Refresh]> = Arc::from([(shadow.clone(), 0x1000_0000, 0x1000_0010)]);
        let work = generation.clone();
        let (started, running) = channel();
        let (release, wait) = channel();
        let coming = begin_park_test(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            RefreshBatch::Shared(work)
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(coming.running());

        let recording = Arc::new(Recording::new(0, false));
        recording.once.store(true, Release);
        // A once-only stream starts only after submission/verification.
        let dropped = Arc::new(AtomicUsize::new(0));
        struct Dropped(Arc<AtomicUsize>);
        impl Drop for Dropped {
            fn drop(&mut self) { self.0.fetch_add(1, Relaxed); }
        }
        let marker = Dropped(dropped.clone());
        let external: super::super::External = Box::new(move |_| {
            let _keep = &marker;
            panic!("hostless fixture must not execute external work")
        });
        let chunk = vec![EXTERNAL | 1 << 16, Box::into_raw(Box::new(external)) as u64, CLOSE];
        let ptr = chunk.as_ptr() as usize;
        let (calls, closed, pending) = translate(std::ptr::null(), &chunk, || false, |_| Some(coming.clone()));
        assert_eq!((calls, closed), (1, false));
        assert_eq!(dropped.load(Relaxed), 1);
        assert!(Arc::ptr_eq(pending.as_ref().unwrap(), &coming));
        let (enqueue, ready) = channel();
        let group = Arc::new(AtomicUsize::new(1));
        {
            let mut inner = held(&recording.inner);
            inner.scheduled = true;
            inner.submitted = true;
            inner.verified = true;
            inner.groups.push(group.clone());
            inner.kept.push(chunk);
            assert!(recording.arm_close(&mut inner, pending.as_ref().unwrap(), move |r| { let _ = enqueue.send(r); }));
            assert!(inner.pending_close && inner.parked_close && inner.scheduled);
            assert!(!recording.done());
            assert_eq!(group.load(Relaxed), 1);
        }
        drop(pending);
        let weak = Arc::downgrade(&recording);
        drop(recording); // callback is now the recording's only strong owner
        assert!(weak.upgrade().is_some());
        assert!(ready.try_recv().is_err());
        release.send(()).unwrap();
        let resumed = ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(Arc::ptr_eq(&resumed, &weak.upgrade().unwrap()));
        {
            let inner = held(&resumed.inner);
            assert!(inner.scheduled && inner.pending_close && !inner.parked_close);
            assert_eq!(inner.kept[0].as_ptr() as usize, ptr);
            assert!(inner.chunks.is_empty());
        }
        // The result remains owned by Coming until the normal consumer;
        // the wake did not take or reorder the resource-bearing batch.
        let found = coming.wait();
        assert!(matches!(&found, RefreshBatch::Shared(items) if Arc::ptr_eq(items, &generation)));
        drop(generation);
        let step = found.into_iter().next().unwrap();
        assert!(Arc::ptr_eq(&step.0, &shadow));
        assert_eq!((step.1, step.2), (0x1000_0000, 0x1000_0010));
        // Hostless CLOSE is still the actual interpreter's close and
        // completion path, with no chance to run the once-only prefix again.
        resumed.run_with_verify(true);
        assert!(resumed.done());
        assert_eq!(dropped.load(Relaxed), 1);
        assert_eq!(group.load(Relaxed), 0);
        assert!(ready.try_recv().is_err());
    }

    #[test]
    fn parked_close_abandonment_preserves_single_owner_until_wake() {
        use crate::host::aside::{begin_park_test, RefreshBatch};
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let (started, running) = channel();
        let (release, wait) = channel();
        let coming = begin_park_test(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            RefreshBatch::default()
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        let recording = Arc::new(Recording::new(0, false));
        let mut front = Front::default();
        front.recording = Some(recording.clone());
        let (enqueue, ready) = channel();
        {
            let mut inner = held(&recording.inner);
            inner.scheduled = true;
            inner.kept.push(vec![CLOSE]);
            assert!(recording.arm_close(&mut inner, &coming, move |r| { let _ = enqueue.send(r); }));
        }
        front.leave();
        assert!(recording.abandoned.load(Acquire));
        let weak = Arc::downgrade(&recording);
        drop(recording);
        assert!(weak.upgrade().is_some());
        release.send(()).unwrap();
        let resumed = ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(resumed.abandoned.load(Acquire));
        assert!(coming.wait().as_slice().is_empty());
        resumed.run_with_verify(true);
        {
            let inner = held(&resumed.inner);
            assert!(inner.closed && !inner.scheduled && !inner.pending_close && !inner.parked_close);
            assert!(!resumed.done()); // an abandoned unsubmitted list is not a submission
        }
        assert!(ready.try_recv().is_err());
        drop(resumed);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn parked_close_publication_race_resumes_before_verification_and_replay() {
        use crate::host::aside::{ready_park_test, RefreshBatch};
        let coming = ready_park_test(RefreshBatch::default);
        let recording = Arc::new(Recording::new(0, false));
        // A real hostless List: CLOSE changes its open state and replay
        // operates on the same allocation without requiring a GPU device.
        // Do not call boxed(): it initializes the GPU even for a thin list.
        let back = Box::new(List {
            object: Object::new(&super::LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5], reserved: [0; 64], graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128], pipeline_shadow: [0; 8], newer: [0; 256],
            uploads: Default::default(), host: None,
            state: crate::light::Light::new(None),
            earlier: Vec::new(), gate: Vec::new(), open: true, front: false,
            thin: Default::default(), direct: false,
        });
        let back = Box::into_raw(back);
        let words = [1u32, 2, 4];
        let group = Arc::new(AtomicUsize::new(1));
        {
            let mut inner = held(&recording.inner);
            inner.back = back as usize;
            recording.back.store(back as usize, Release);
            inner.scheduled = true;
            inner.kept.push(vec![CLOSE]);
            inner.looked.push((words.as_ptr() as u64, [1, 2, 3]));
            // Pass published before registration; do not enqueue a second owner.
            assert!(!recording.arm_close(&mut inner, &coming, |_| panic!("publication race enqueued twice")));
            assert!(inner.pending_close && !inner.parked_close);
            inner.submitted = true;
            inner.groups.push(group.clone());
            assert!(!inner.verified && !inner.closed && !recording.done());
        }
        assert!(coming.wait().as_slice().is_empty());
        recording.run_with_verify(true);
        {
            let mut inner = held(&recording.inner);
            assert!(inner.verified && inner.closed && !inner.pending_close && !inner.parked_close);
            assert!(inner.kept.is_empty() && inner.chunks.is_empty());
            assert_eq!(inner.back, back as usize);
            assert!(recording.done());
            assert_eq!(group.load(Relaxed), 0);
            // Do not put the hostless test fixture in the real BACKS pool.
            inner.back = 0;
            recording.back.store(0, Release);
        }
        // SAFETY: the recording relinquished the only raw pointer above.
        let back = unsafe { Box::from_raw(back) };
        assert!(!back.open);
    }

    #[test]
    fn ready_admission_promotes_already_queued_and_preserves_first_age() {
        let mut pool = ready_pool();
        let speculative = Arc::new(Recording::new(0, false));
        let older = Arc::new(Recording::new(0, false));
        let newer = Arc::new(Recording::new(0, false));
        for r in [&speculative, &newer, &older] {
            pool.push_back(r.clone(), true);
        }
        admit(&older);
        admit(&newer);
        let age = older.submit_age.load(Acquire);
        let at = older.submitted_at.load(Relaxed);
        admit(&older);
        assert_eq!(older.submit_age.load(Acquire), age);
        assert_eq!(older.submitted_at.load(Relaxed), at);
        assert!(Arc::ptr_eq(&pool.pop_next(true, true).unwrap(), &older));
        assert!(Arc::ptr_eq(&pool.pop_next(true, true).unwrap(), &newer));
        assert!(Arc::ptr_eq(&pool.pop_next(true, true).unwrap(), &speculative));
        assert!(pool.pop_next(true, true).is_none());
    }

    #[test]
    fn ready_admission_keeps_legacy_order_when_disabled() {
        let mut pool = ready_pool();
        let a = Arc::new(Recording::new(0, false));
        let b = Arc::new(Recording::new(0, false));
        let c = Arc::new(Recording::new(0, false));
        admit(&a);
        admit(&c);
        pool.push_back(a.clone(), false);
        pool.push_back(b.clone(), false);
        pool.push_front(c.clone(), false);
        for r in [&c, &a, &b] {
            assert!(Arc::ptr_eq(&pool.pop_next(false, false).unwrap(), r));
        }
        assert_eq!(pool.urgent_pops, 0);
    }

    #[test]
    fn ready_probe_observes_without_changing_legacy_order() {
        let mut pool = ready_pool();
        let older = Arc::new(Recording::new(0, false));
        let younger = Arc::new(Recording::new(0, false));
        admit(&older);
        admit(&younger);
        pool.push_back(older.clone(), true);
        pool.push_front(younger.clone(), true);
        assert!(Arc::ptr_eq(&pool.pop_next(false, true).unwrap(), &younger));
        assert!(Arc::ptr_eq(&pool.pop_next(false, true).unwrap(), &older));
        assert!(pool.pop_next(false, true).is_none());
    }

    #[test]
    fn ready_admission_bounds_speculative_starvation() {
        let mut pool = ready_pool();
        let speculative = Arc::new(Recording::new(0, false));
        pool.push_back(speculative.clone(), true);
        let urgent: Vec<_> = (0..=URGENT_BURST).map(|_| {
            let r = Arc::new(Recording::new(0, false));
            admit(&r);
            pool.push_back(r.clone(), true);
            r
        }).collect();
        for r in &urgent[..URGENT_BURST] {
            assert!(Arc::ptr_eq(&pool.pop_next(true, true).unwrap(), r));
        }
        assert!(Arc::ptr_eq(&pool.pop_next(true, true).unwrap(), &speculative));
        assert!(Arc::ptr_eq(&pool.pop_next(true, true).unwrap(), urgent.last().unwrap()));
        assert!(pool.pop_next(true, true).is_none());
    }

    #[test]
    fn ready_admission_transfers_same_recording_without_releasing_schedule() {
        let mut pool = ready_pool();
        let older = Arc::new(Recording::new(0, false));
        let younger = Arc::new(Recording::new(0, false));
        admit(&older);
        admit(&younger);
        let mut owner = held(&younger.inner);
        owner.scheduled = true;
        owner.kept.push(vec![1, 2, 3]);
        owner.chunks.push_back(vec![4, 5]);
        owner.looked.push((7, [8, 9, 10]));
        owner.no_inplace = true;
        assert!(!pool.yield_to_older(&younger));
        pool.push_back(older.clone(), true);
        assert!(pool.yield_to_older(&younger));
        assert!(owner.scheduled);
        drop(owner);
        assert!(Arc::ptr_eq(&pool.pop_next(true, true).unwrap(), &older));
        let resumed = pool.pop_next(true, true).unwrap();
        assert!(Arc::ptr_eq(&resumed, &younger));
        let owner = held(&resumed.inner);
        assert!(owner.scheduled && owner.no_inplace && owner.submitted);
        assert!(!owner.verified && !resumed.done());
        assert_eq!(owner.kept, vec![vec![1, 2, 3]]);
        assert_eq!(owner.chunks.front(), Some(&vec![4, 5]));
        assert_eq!(owner.looked, vec![(7, [8, 9, 10])]);
        assert!(pool.pop_next(true, true).is_none());
        // A younger or unsubmitted waiter cannot preempt an older owner.
        pool.push_back(younger.clone(), true);
        let speculative = Arc::new(Recording::new(0, false));
        pool.push_back(speculative, true);
        assert!(!pool.yield_to_older(&older));
    }

    #[test]
    fn moved_observations_keep_exact_order_and_recording_identity() {
        let make = || Looked { stamp: u32::MAX - 1, ..Looked::EMPTY };
        let (mut legacy, mut moved) = (make(), make());
        let mut expected = [Vec::new(), Vec::new()];
        let mut actual = [Vec::with_capacity(64), Vec::with_capacity(64)];
        let ptrs = [actual[0].as_ptr(), actual[1].as_ptr()];
        let a = [1, 2, 3];
        let b = [1, 2, 4];
        for (recording, words) in [(0, a), (1, b), (0, b), (1, a), (0, a)] {
            legacy.begin();
            moved.begin_owned(std::mem::take(&mut actual[recording]));
            // Repeats, an exact direct-map collision, and a return to the
            // prior words must produce the same observation stream.
            for (at, seen) in [(32, words), (32, words), (32 + 4096 * 32, a), (32, words), (32, b)] {
                legacy.look(at, seen);
                moved.look(at, seen);
            }
            legacy.end(&mut expected[recording]);
            moved.end_owned(&mut actual[recording]);
            assert_eq!(actual, expected);
            assert_eq!(actual[recording].as_ptr(), ptrs[recording]);
            assert!(moved.read.is_empty());
        }
        assert!(!records_match(&actual[0], |_| a));
        assert!(!records_match(&actual[0], |_| b));
        assert!(!records_match(&actual[1], |_| a));
    }

    #[test]
    fn uncached_listed_entry_aba_rejects_the_speculative_recording() {
        use crate::descriptor::{VIEW_TAG, record_at_observing};
        let mut table = [[0u32; 8]; 65];
        let handle = table[64].as_mut_ptr() as u64;
        let a = [VIEW_TAG, 1, 2];
        let b = [VIEW_TAG, 3, 4];
        for middle in [a, b, [0, 5, 6]] {
            let mut looked = Looked::EMPTY;
            looked.begin();
            table[64][..3].copy_from_slice(&a);
            // Same initial 12-byte record as the table hash.
            looked.look(handle, record_now(handle));
            // No cached words at k=64. The actual record reader used
            // by make_listed_with must publish even a negative tag.
            table[64][..3].copy_from_slice(&middle);
            let actual = record_at_observing(handle, |at, words| looked.look(at, words));
            assert_eq!(actual, (middle[0] == VIEW_TAG).then_some(middle));
            table[64][..3].copy_from_slice(&a);
            let mut observations = Vec::new();
            looked.end(&mut observations);
            assert_eq!(records_match(&observations, record_now), middle == a);
            assert_eq!(observations.len(), if middle == a { 1 } else { 2 });
            if middle != a {
                // The original, unobserved materialization path would
                // have certified precisely this ABA.
                assert!(records_match(&observations[..1], record_now));
                assert_eq!(observations[1], (handle, middle));
            }
        }
    }

    #[test]
    fn speculative_descriptor_changes_cannot_be_hidden_by_a_return_to_the_first_words() {
        let mut l = Looked::EMPTY;
        let mut observed = Vec::new();
        let (a, b) = ([1, 2, 3], [1, 2, 4]);
        let handle = 32;
        l.begin();
        l.look(handle, a);
        l.look(handle, a);
        l.look(handle, b);
        l.look(handle, b);
        l.look(handle, a);
        l.end(&mut observed);
        assert_eq!(observed, [(handle, a), (handle, b), (handle, a)]);
        assert!(!records_match(&observed, |_| a));
        assert!(!records_match(&observed, |_| b));
        l.look(handle, b); // outside a speculative chunk
        assert!(l.read.is_empty());

        // A direct-map collision only loses the deduplication, not the words.
        observed.clear();
        l.begin();
        let other = handle + 4096 * 32;
        l.look(handle, a);
        l.look(other, b);
        l.look(handle, a);
        l.end(&mut observed);
        assert_eq!(observed, [(handle, a), (other, b), (handle, a)]);
        assert!(records_match(&observed, |at| if at == handle { a } else { b }));

        // A stamp from an earlier chunk cannot name an entry in the new
        // vector, even if its numerical stamp recurs after wrap.
        observed.clear();
        l.stamp = u32::MAX;
        l.known[(handle >> 5) as usize & 4095] = (handle, 1, 0);
        l.begin();
        assert_eq!(l.stamp, 1);
        assert!(l.known.iter().all(|&(_, stamp, _)| stamp == 0));
        l.look(handle, a);
        l.end(&mut observed);
        l.begin();
        l.look(handle, b);
        l.end(&mut observed);
        assert_eq!(observed, [(handle, a), (handle, b)]);
        assert!(!records_match(&observed, |_| b));
    }

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    #[test]
    fn packed_record_trace_reset_leave_and_rebind_identity() {
        let mut f = Front::default();
        let mut a = crate::pipeline::PackedRecordOwner::default();
        a.request = 8;
        let mut b = a;
        b.request = 9;
        f.packed_bind_owner(a);
        assert_eq!(f.packed_recording_id, 0); // no recording
        f.begin(0, std::ptr::null());
        let abandoned = f.recording.as_ref().unwrap().clone();
        f.packed_bind_owner(a);
        let first = f.packed_recording_id;
        assert_ne!(first, 0);
        f.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
        let accepted_words = f.words.len();
        f.packed_bind_owner(Default::default());
        assert_eq!(f.packed_owner.request, 0);
        assert_eq!(f.packed_first.request, 8);
        f.packed_bind_owner(b);
        assert_eq!((f.packed_owner.request, f.packed_first.request, f.packed_recording_id), (9, 8, first));
        f.closed = true; // no hand_over or GPU work
        f.packed_bind_owner(a);
        f.put(Plain::DRAW as u64, &[3, 1, 0, 0]);
        assert_eq!(f.packed_owner.request, 9);
        assert_eq!(f.words.len(), accepted_words);
        f.begin(0, std::ptr::null());
        assert!(abandoned.abandoned.load(Acquire));
        assert_eq!((f.packed_owner.request, f.packed_first.request, f.packed_recording_id), (0, 0, 0));
        f.packed_bind_owner(b);
        assert_ne!(f.packed_recording_id, first);
        let submitted = f.recording.as_ref().unwrap().clone();
        f.submitted = true; // model only the title-naming bit
        f.leave();
        assert!(!submitted.abandoned.load(Acquire));
        assert_eq!((f.packed_owner.request, f.packed_first.request, f.packed_recording_id), (0, 0, 0));
        assert!(f.recording.is_none());
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0, false)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// Work of ours written down in a stream is taken out of it once: run
    /// on the list the stream is translated on, or dropped unrun when the
    /// recording was let go of (or there is no host list).
    #[test]
    fn external_work_is_taken_out_once() {
        use std::sync::atomic::AtomicUsize;
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let dropped = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(AtomicUsize::new(0));
        let make = || -> super::super::External {
            let guard = Counted(dropped.clone());
            let ran = ran.clone();
            Box::new(move |_| {
                let _kept = &guard;
                ran.fetch_add(1, Relaxed);
                true
            })
        };
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0, false)));
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        f.put(Plain::TOPOLOGY as u64, &[4]);
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        let (calls, closed, pending) = translate(std::ptr::null(), &s, || true, |_| None);
        assert_eq!((calls, closed), (3, false));
        assert!(pending.is_none());
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 2));
        // Not let go of, but without a host list behind it: dropped unrun.
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        let (calls, closed, pending) = translate(std::ptr::null(), &s, || false, |_| None);
        assert_eq!((calls, closed), (1, false));
        assert!(pending.is_none());
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 3));
        f.recording = None;
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(slot[1], 99);
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }

    /// Root constants and small-UAV slots persist across `set_pipeline` and
    /// capture `(src, dst)` only on builder `Dispatch(1,1,1)` with `mode == 1`.
    #[test]
    fn size_query_tracks_root_state_across_pipeline_switch() {
        let mut f = Front::default();
        f.root_c = [0x68cc_0200, 1, 1];
        f.uav_small[2] = 0x1_735b_0e28;
        f.builder = true;
        // Matching 1x1x1 mode-1 dispatch records (src, dst).
        let record_one = |f: &mut Front, x: u32, y: u32, z: u32| {
            if f.builder
                && x == 1
                && y == 1
                && z == 1
                && (1..0x20).contains(&f.root_c[1])
                && f.root_c[2] == 1
                && let Some(&dst) = f.uav_small.iter().find(|&&a| a != 0)
            {
                let src = u64::from(f.root_c[0]) | u64::from(f.root_c[1]) << 32;
                f.size_queries.push((src, dst));
            }
        };
        record_one(&mut f, 1, 1, 1);
        record_one(&mut f, 32, 1, 1);
        f.root_c[2] = 2;
        record_one(&mut f, 1, 1, 1);
        assert_eq!(f.size_queries, vec![(0x1_68cc_0200, 0x1_735b_0e28)]);
    }
}
