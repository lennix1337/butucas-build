//! Title-side orderings the console's timing hides and ours does not, closed by hooks on title
//! functions. All are off unless their switch is exactly `1` (read once, at load), and all need places
//! from the title folder (`victory_loader::title_detour`, installed by the launcher binary).
//!
//! `VICTORY_SLOT_DEFER=1`: the title gives a view slot back to its pool with a lock-free push, no fence
//! and no frame count, and the pool is last in, first out. A slot freed while lists recorded before can
//! still name it by index is handed out and written again at once; we write the host slot then, under
//! those lists. The push waits until [`FRAMES`] frames have begun since the free and every submission
//! started by then has finished. Nothing is written into the record meanwhile, so the host slot keeps
//! showing what it showed. No bytes move.
//!
//! `VICTORY_RAIN_RANGE=1`: the rain collision depth map's view is copied for the render thread when the
//! phase is prepared, but the height range that goes with it is read later by the height map's build,
//! when the next tick may have written the next frame's. The range (8 bytes) is copied at the prepare
//! and the build's two reads are pointed at the copy.
//!
//! `VICTORY_PHASE_WAIT=1`: the title builds its render phases once, creating its second batch of
//! pipelines, and waits for them; our creations return at once, so the world starts with the host
//! pipelines still being made and drops draws on a cold start (docs/bug-journal.md, "Indoor light").
//! The title's thread is held there until none is queued, [`PHASE_CAP`] at most.
//!
//! Not a switch: the title's watchdog ends the run after 30 s in which its heartbeat (a time its frame
//! tick stores) did not change. A wait of ours on a host pipeline can be part of such a stretch (a cold
//! cache, a new driver: waits of up to 10 s each, more than one in a frame). The heartbeat is changed
//! here only when both hold: a thread the title waits for stands on a pipeline ([`Held`]), and a
//! pipeline was just finished ([`pipeline_finished`]). Nothing finished, nothing fed: a deadlock, a
//! driver that hangs or workers that ended still end the run after the 30 s, and with the queue drained
//! no more can be finished. A stretch in which the title stands in no wait of ours is not covered.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Frames that must have begun since a free before its submissions are counted: the title is at most
/// two frames ahead of its submit thread, plus one.
const FRAMES: u64 = 3;
/// Slots held at most; past it the oldest go back early (counted).
const LIMIT: usize = 65_536;
/// Longest hold at the render phases.
const PHASE_CAP: Duration = Duration::from_secs(120);

pub fn slot_defer_on() -> bool {
    std::env::var_os("VICTORY_SLOT_DEFER").is_some_and(|v| v == "1")
}

pub fn rain_range_on() -> bool {
    std::env::var_os("VICTORY_RAIN_RANGE").is_some_and(|v| v == "1")
}

pub fn phase_wait_on() -> bool {
    std::env::var_os("VICTORY_PHASE_WAIT").is_some_and(|v| v == "1")
}

struct Waiting {
    slot: u64,
    frame: u64,
    /// Submissions started when [`FRAMES`] frames had begun since the free; none until then.
    stamp: Option<u64>,
}

static QUEUE: Mutex<VecDeque<Waiting>> = Mutex::new(VecDeque::new());
/// The title's push as it was; 0 until the hook is placed.
pub static SLOT_FREE: AtomicUsize = AtomicUsize::new(0);
/// Since the last line: frees held, given back, given back early.
static SLOTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Takes from `queue` the slots whose wait is over; the flag counts those taken early for `limit`.
fn ripe(queue: &mut VecDeque<Waiting>, frame: u64, (started, finished): (u64, u64), limit: usize) -> (Vec<u64>, u64) {
    // Oldest first, so frames and stamps rise along the queue.
    for w in queue.iter_mut() {
        if w.stamp.is_some() {
            continue;
        }
        if frame < w.frame + FRAMES {
            break;
        }
        w.stamp = Some(started);
    }
    let (mut ready, mut early) = (Vec::new(), 0);
    while let Some(w) = queue.front() {
        let done = w.stamp.is_some_and(|s| finished >= s);
        if !done && queue.len() <= limit {
            break;
        }
        early += u64::from(!done);
        ready.push(w.slot);
        queue.pop_front();
    }
    (ready, early)
}

/// Gives back the slots whose wait is over, on the calling thread.
fn give_back() {
    let push = SLOT_FREE.load(Relaxed);
    if push == 0 {
        return;
    }
    let frame = crate::frame::current();
    let (ready, early) = {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if queue.is_empty() {
            return;
        }
        ripe(&mut queue, frame, crate::host::submissions(), LIMIT)
    };
    SLOTS[1].fetch_add(ready.len() as u64, Relaxed);
    SLOTS[2].fetch_add(early, Relaxed);
    // SAFETY: the title's push as it was (one integer argument, a compare-and-exchange loop on the
    // pool's list, any thread), for slots it freed and nothing has taken since.
    let push: extern "system" fn(u64) = unsafe { std::mem::transmute(push) };
    for slot in ready {
        push(slot);
    }
}

/// In place of the title's push of a freed view slot (its record's address). The title's thread.
pub extern "system" fn slot_freed(slot: u64) {
    SLOTS[0].fetch_add(1, Relaxed);
    let frame = crate::frame::current();
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push_back(Waiting { slot, frame, stamp: None });
    give_back();
}

/// The rain phase's prepare as it was.
pub static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);
/// Where in the phase object the top of the range lies (the bottom follows).
static RANGE_AT: AtomicUsize = AtomicUsize::new(0);
/// The range at the last prepare, the two floats' bits as the phase lays them out.
static RANGE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static PHASE: AtomicUsize = AtomicUsize::new(0);
/// Since the last line: reads by the build, and those at which the phase's own range had moved on.
static RAIN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Before the rain hooks are placed.
pub fn rain_range_at(offset: usize) {
    RANGE_AT.store(offset, Relaxed);
}

/// The phase's two floats.
///
/// # Safety
/// `phase` is the live rain phase object and [`RANGE_AT`] its range.
unsafe fn live_range(phase: usize) -> [u32; 2] {
    // SAFETY: the caller's; the tick may be writing them, and either value is a range it had.
    unsafe { ((phase + RANGE_AT.load(Relaxed)) as *const [u32; 2]).read_unaligned() }
}

/// In place of the rain phase's prepare: the function, then the range that goes with the view it copied.
pub extern "system" fn rain_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, one pointer argument; set before the hook was placed.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(RAIN_PREPARE.load(Relaxed)) };
    let result = original(phase);
    // SAFETY: the phase whose prepare just ran.
    let pair = unsafe { live_range(phase) };
    RANGE[0].store(pair[0], Relaxed);
    RANGE[1].store(pair[1], Relaxed);
    PHASE.store(phase, Relaxed);
    result
}

/// In place of the build's two calls of the phase's getter: an address whose range is the copy. Only the
/// two loads the title makes through it, top and bottom, may follow (the render thread).
pub extern "system" fn rain_range_read() -> usize {
    RAIN[0].fetch_add(1, Relaxed);
    let phase = PHASE.load(Relaxed);
    if phase != 0 {
        // SAFETY: the phase object lives as long as the title's render phases.
        let live = unsafe { live_range(phase) };
        let moved = live != [RANGE[0].load(Relaxed), RANGE[1].load(Relaxed)];
        RAIN[1].fetch_add(u64::from(moved), Relaxed);
    }
    (RANGE.as_ptr() as usize).wrapping_sub(RANGE_AT.load(Relaxed))
}

/// The render phase builder as it was.
pub static PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);
/// The title's watchdog heartbeat (an 8-byte value it compares for change); 0: not known.
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);
/// Threads that stand on a host pipeline now, of those the title waits for.
static HELD: AtomicU32 = AtomicU32::new(0);
/// Since the last line: heartbeats of ours.
static FED: AtomicU64 = AtomicU64::new(0);

/// Before the title runs: `address` is its heartbeat in the described build.
pub fn heartbeat_at(address: usize) {
    HEARTBEAT.store(address, Relaxed);
}

/// While it lives, the thread that made it stands on a host pipeline and the title waits for it (a list
/// thread at a draw, the title's thread at the structure builder or at its render phases).
pub(crate) struct Held(());

impl Held {
    pub(crate) fn new() -> Self {
        HELD.fetch_add(1, Relaxed);
        Self(())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Relaxed);
    }
}

/// A host pipeline was finished (made or refused), on whichever thread made it: while the title is held
/// ([`Held`]) that is progress its watchdog cannot see, and its heartbeat is changed.
pub(crate) fn pipeline_finished() {
    let heartbeat = HEARTBEAT.load(Relaxed);
    if heartbeat == 0 || HELD.load(Relaxed) == 0 {
        return;
    }
    // SAFETY: the title's heartbeat, aligned, in its mapped data (the build is checked at install); the
    // title only stores times there and its watchdog compares them for change.
    unsafe { (*(heartbeat as *const AtomicU64)).fetch_add(1, Relaxed) };
    FED.fetch_add(1, Relaxed);
}

/// In place of the title's builder of its render phases: the function, then the wait for the host
/// pipelines. The title's thread.
pub extern "system" fn phases_created() -> u64 {
    // SAFETY: the function as it was, no argument; set before the hook was placed.
    let original: extern "system" fn() -> u64 = unsafe { std::mem::transmute(PHASES_CREATE.load(Relaxed)) };
    let result = original();
    let began = Instant::now();
    let queued = crate::pipeline::queued();
    // The watchdog is fed by each pipeline the workers finish meanwhile, not by the time spent here:
    // workers that make nothing for 30 s end the run.
    let held = Held::new();
    while crate::pipeline::queued() > 0 && began.elapsed() < PHASE_CAP {
        crate::pipeline::hurry();
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(held);
    tracing::info!(
        queued,
        left = crate::pipeline::queued(),
        ms = began.elapsed().as_millis() as u64,
        "title races: the render phases waited for the host pipelines (VICTORY_PHASE_WAIT)"
    );
    result
}

/// `VICTORY_RANGE_LOCK` (on; `=0` turns it off): the title's range allocator (the one `VICTORY_POOL_CHECK`
/// watches) keeps its free blocks as two doubly linked lists of 16-bit node indices, and every one of its
/// own entry points takes its recursive lock. The function that makes a slot's two ranges big enough
/// (`slot_ensure(owner, size, slot)`) reads each range's size with no lock held, then frees and allocates
/// the range through those entry points, each of which takes the lock for itself. Two workers that
/// ensure the same slot at once both find it too small and both allocate its node; a live node is then
/// linked twice and the lists hold a cycle (a worker walks it forever and the watchdog ends the run) or a
/// link of all ones (the crash `pool_check` was written for: a free block with no previous one). Found
/// first by the VIctory project (its pull request 466) and carried by a sibling tree; checked here by
/// decompiling the build: the function has one caller, takes no lock itself, and its callees take only
/// this one, which counts its owner's entries, so holding it across the whole function nests as the
/// callees already nest.
///
/// The hook runs the function as it was between the lock's enter and leave (the title's own functions,
/// the lock's address in the first argument). Nothing else changes: no byte is moved, and what other
/// threads see of the lists is what they would have seen had the two workers come one after the other.
/// The cost is the time the lock is held a little longer (the function is some 60 instructions around its
/// callees). Places are title facts (`races.range_ensure.*`, `races.range_lock*`).
pub fn range_lock_on() -> bool {
    crate::toggled!("VICTORY_RANGE_LOCK")
}

/// `slot_ensure` as it was; 0 until the hook is placed.
pub static RANGE_ENSURE: AtomicUsize = AtomicUsize::new(0);
/// The title's lock functions and the allocator's lock, as addresses: enter, leave, token.
static RANGE_LOCK: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
/// Since the last line: calls of the hook.
static RANGE_ENSURED: AtomicU64 = AtomicU64::new(0);

/// Before the range allocator's hook is placed: the addresses of the lock's enter and leave functions
/// and of the lock itself.
pub fn range_lock_at(enter: usize, leave: usize, lock: usize) {
    RANGE_LOCK[0].store(enter, Relaxed);
    RANGE_LOCK[1].store(leave, Relaxed);
    RANGE_LOCK[2].store(lock, Relaxed);
}

/// In place of the title's `slot_ensure`: the function, with the range allocator's lock held from its
/// unlocked size check to its last allocation. A title worker's thread; the lock is the title's own and
/// recursive, so the frees and allocations inside take it again as they did.
pub extern "system" fn range_slot_ensuring(owner: u64, size: u64, slot: u64) -> u64 {
    let [enter, leave, lock] = std::array::from_fn(|i| RANGE_LOCK[i].load(Relaxed));
    RANGE_ENSURED.fetch_add(1, Relaxed);
    // SAFETY: the title's lock functions on its lock (one pointer argument, as its pager calls them) and
    // the function as it was (the three registers as its caller set them); all stored before the hook
    // was placed, so the hook cannot run without them.
    unsafe {
        let original: extern "system" fn(u64, u64, u64) -> u64 = std::mem::transmute(RANGE_ENSURE.load(Relaxed));
        let enter: extern "system" fn(usize) = std::mem::transmute(enter);
        let leave: extern "system" fn(usize) = std::mem::transmute(leave);
        enter(lock);
        let result = original(owner, size, slot);
        leave(lock);
        result
    }
}

/// Once a frame (the frame wait's thread): the slots that can go back do, and every 600 frames a line.
pub(crate) fn frame(frame: u64) {
    give_back();
    if !frame.is_multiple_of(600) {
        return;
    }
    let slots: [u64; 3] = std::array::from_fn(|i| SLOTS[i].swap(0, Relaxed));
    let rain: [u64; 2] = std::array::from_fn(|i| RAIN[i].swap(0, Relaxed));
    if slots != [0; 3] {
        tracing::info!(
            held = slots[0],
            given_back = slots[1],
            early = slots[2],
            waiting = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).len(),
            "title races: freed view slots in the last 600 frames (VICTORY_SLOT_DEFER; early expected 0)"
        );
    }
    let fed = FED.swap(0, Relaxed);
    if fed > 0 {
        tracing::info!(
            fed,
            "title races: the title's watchdog fed by pipelines finished under a wait of ours, in the last 600 frames"
        );
    }
    let ensured = RANGE_ENSURED.swap(0, Relaxed);
    if ensured > 0 {
        tracing::info!(
            calls = ensured,
            "title races: range allocator slot_ensure calls under its lock in the last 600 frames (VICTORY_RANGE_LOCK)"
        );
    }
    if rain[0] > 0 {
        tracing::info!(
            reads = rain[0],
            moved = rain[1],
            "title races: rain height range reads in the last 600 frames, and those the title's own range had moved on (VICTORY_RAIN_RANGE)"
        );
    }
}

