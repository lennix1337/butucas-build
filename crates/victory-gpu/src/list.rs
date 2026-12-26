//! Command allocators and command lists.
//!
//! The title's inlined code writes packets into a list only while its put
//! pointer is below a limit, and calls the list's method otherwise. Our
//! lists keep the pointer and every limit at zero, so every command reaches
//! the table as a call.
//!
//! Each list records onto a host command list as its methods are called
//! (decision 0007); draw state lives in `crate::draw`. Methods not
//! written yet log once with their caller, so a run lists what to do next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

#[cfg(windows)]
pub(crate) mod enhanced;
pub(crate) mod thin;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The list interfaces up to `ID3D12GraphicsCommandList6` (the table has
/// all their slots): those whose ids are the same as on PC, the console's
/// own List5 and List6 (the title asks for List6), then the
/// device child's.
const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

/// The layout the title's inlined code reads.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    /// The put pointer, then the plain, draw, API and unbiased API limits:
    /// all zero, so every inline check fails.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the inline code keeps for building packets; unused by us.
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// Newer titles' lists are larger: the title's state flush
    /// copies a pipeline's 32 bytes to a place past 0x540 of the list and
    /// tests a word there, so its layout runs past 0x560. Its size is unknown;
    /// this keeps our fields clear of whatever the title writes there.
    newer: [u32; 256],
    /// Ours, after the console layout: memory handed out by
    /// [`allocate_upload`], kept until the list is reset; the host list the
    /// calls record into (decision 0007), and the draw state the title set.
    uploads: std::sync::Mutex<Vec<Upload>>,
    #[cfg(windows)]
    host: Option<crate::host::HostList>,
    #[cfg(windows)]
    state: crate::light::Light<Option<Box<crate::draw::State>>>,
    /// The parts of the recording before `host`, in order, each closed: the
    /// list is cut at its waits for memory values ([`cut`]).
    #[cfg(windows)]
    earlier: Vec<Part>,
    /// The waits recorded before the first work of `host`: the queue stands
    /// at them before it runs `host`.
    #[cfg(windows)]
    gate: Vec<ValueWait>,
    /// Open for recording: made or reset, and not closed since. Its host
    /// list is taken at its first command ([`host_list`]).
    #[cfg(windows)]
    open: bool,
    /// A list the title records into with `VICTORY_THIN=1`: its calls are
    /// written down and run on a list of ours, and it has no host list.
    #[cfg(windows)]
    front: bool,
    /// With `VICTORY_THIN=1`, of a list the title has: what it wrote down
    /// ([`thin`]; then there is no `host`).
    #[cfg(windows)]
    thin: thin::Front,
    /// Its host lists are direct lists whatever its type: it held something a
    /// compute list cannot (`VICTORY_ASYNC_COMPUTE`, [`pin_direct`]).
    #[cfg(windows)]
    direct: bool,
}

/// One part of a title list cut at its waits: the waits the queue stands
/// at, then the host list that runs once they are met.
#[cfg(windows)]
struct Part {
    waits: Vec<ValueWait>,
    host: crate::host::HostList,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

/// Runs `f` with the host list and draw state of a title list, if there
/// is a host GPU.
#[cfg(windows)]
fn with_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_state_on(host_list(this), this, f);
}

/// As [`with_state`], for a call that only changes what the next draw or
/// dispatch binds, which records nothing until then: not counted as a title
/// call ([`crate::host::HostList::title_call`]); an indirect execution held
/// back may still be joined if the binding stays as it was
/// ([`crate::indirect::merge`]).
#[cfg(windows)]
fn with_binding(this: This, f: impl FnOnce(&mut crate::draw::State)) {
    with_state_on(host_list_held(this), this, |_, s| f(s));
}

/// As [`with_state`], with `list`, the host list of `this` as it was taken.
#[cfg(windows)]
fn with_state_on(
    list: Option<&crate::host::HostList>,
    this: This,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State),
) {
    let Some(list) = list else { return };
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: the title passes one of our lists.
    let state = unsafe { &(*this.cast::<List>()).state };
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let draw_state = guard.get_or_insert_with(Default::default);
    f(list, draw_state);
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
}

/// Work of ours at a place in a title list (DLSS in place of the title's
/// FidelityFX upscaling, `crate::streamline`): it is given the host list
/// there and says whether it recorded into it; if it did, what the title set
/// is set again before the title's next draw or dispatch.
#[cfg(windows)]
pub(crate) type External = Box<dyn FnOnce(&crate::host::HostList) -> bool + Send>;

/// Runs `work` at this place of title list `this`: now, or, with
/// `VICTORY_THIN=1`, when the list's calls are translated (in their order).
/// False if the list records nowhere.
#[cfg(windows)]
pub(crate) fn external(this: This, work: External) -> bool {
    external_warp(this, work, None)
}

#[cfg(windows)]
pub(crate) fn external_warp(this: This, work: External, claim: Option<std::sync::Arc<crate::fg_cam::WarpRecordingClaim>>) -> bool {
    if this.is_null() {
        return false;
    }
    let work = match thin::put_external(this, work, claim.clone()) {
        Ok(()) => return true,
        Err(work) => work,
    };
    // The narrow production receipt supports the immutable thin recording.
    // Other submission routes do not carry its exact admission identity.
    if let Some(claim) = claim { claim.poison(); }
    if host_list(this).is_none() {
        return false;
    }
    run_external(this, work);
    true
}

/// [`external`]'s work on the list that records `this`'s calls.
#[cfg(windows)]
fn run_external(this: This, work: External) {
    // (In the flight record it names what a long list chunk held.)
    let _working = crate::timeline::span("work of ours in a list");
    with_state(this, |host, state| {
        if work(host) {
            state.replay(host);
        }
    });
}

/// The submission of `lists` has run: each gives its descriptor tables'
/// slots back ([`crate::draw::State::tables_done`]). A list cut at waits
/// keeps them: its state goes with its last part.
#[cfg(windows)]
pub(crate) fn tables_done(lists: &[This]) {
    for &this in lists {
        if this.is_null() {
            continue;
        }
        // SAFETY: the title passes our lists.
        let list = unsafe { &*this.cast::<List>() };
        if list.earlier.is_empty()
            && let Some(s) = list.state.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            s.tables_done();
        }
    }
}

/// The host list behind a title list, if there is a host GPU. A list open
/// for recording without one takes one here, at its first command
/// ([`take_host`]): a title resets many lists well before it records into
/// them, some it never records into.
/// The host list behind a title list, if there is a host GPU, for a call
/// that records into it: counted as a title call, which records an
/// indirect execution held back first ([`crate::host::HostList::title_call`]).
#[cfg(windows)]
pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    let list = host_list_held(this)?;
    list.title_call();
    Some(list)
}

/// As [`host_list`], not counted as a title call and recording nothing:
/// for an indirect execution, which may join the one held back
/// ([`crate::indirect::merge`]), and for calls that only change the binding
/// ([`with_binding`]).
#[cfg(windows)]
fn host_list_held<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists; an open list is recorded
    // by one thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    if list.host.is_none() && list.open {
        // Open and clean: reset when it was given back, or new.
        list.host = fresh_list(engine_of(list));
        held(i64::from(list.host.is_some()));
    }
    list.host.as_ref()
}

/// The host list a title list holds now, without taking one.
#[cfg(windows)]
fn held_host<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists.
    unsafe { (*this.cast::<List>()).host.as_ref() }
}

/// Count and up to `limit` pipeline names currently recorded into `this`'s host list.
#[cfg(windows)]
pub(crate) fn host_pipelines_summary(this: This, limit: usize) -> Option<(usize, Vec<String>)> {
    held_host(this).map(|h| h.pipelines_summary(limit))
}

/// The queue the host list behind title list `this` runs on, or would
/// ([`crate::host::async_compute`]).
#[cfg(windows)]
pub(crate) fn host_engine(this: This) -> crate::host::two_queues::Engine {
    if this.is_null() {
        return crate::host::two_queues::Engine::Direct;
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    match list.host.as_ref() {
        Some(host) => host.engine,
        None => engine_of(list),
    }
}

/// The queue the host lists of `list` are made for: the direct one if it was
/// pinned there ([`pin_direct`]), else by its type.
#[cfg(windows)]
fn engine_of(list: &List) -> crate::host::two_queues::Engine {
    if list.direct {
        crate::host::two_queues::Engine::Direct
    } else {
        crate::host::async_compute::engine_for(list.kind)
    }
}

/// Title list `this` held something a compute list cannot hold (DLSS): its
/// next host lists, after its next reset, are direct lists. With
/// `VICTORY_THIN=1` the recording after the reset is pinned too. The host list
/// it records into now stays what it is.
#[cfg(windows)]
pub(crate) fn pin_direct(this: This) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists; a flag only the recording
    // thread of the list sets, read when its host list is next made.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    list.direct = true;
    list.thin.direct = true;
}

/// The host side of a submitted list, taken from it: a queue that waits
/// for a fence runs it later, and the title may reset the list meanwhile.
/// With it go the upload memory and the dynamic descriptor slots its
/// commands name, kept until it has run.
#[cfg(windows)]
pub(crate) struct Detached {
    host: crate::host::HostList,
    _uploads: Vec<Upload>,
    _state: Option<Box<crate::draw::State>>,
    _taken: Taken,
}

/// Host lists taken from the title's lists by submissions and not yet
/// given back or let go ([`Detached`]).
#[cfg(windows)]
pub(crate) static TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Host lists the title's lists hold: the one each records into, and the
/// parts it was cut into before ([`cut`]).
#[cfg(windows)]
pub(crate) static HELD: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

#[cfg(windows)]
fn held(n: i64) {
    HELD.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(windows)]
impl Drop for List {
    fn drop(&mut self) {
        held(-(i64::from(self.host.is_some()) + self.earlier.len() as i64));
    }
}

/// One in [`TAKEN`] while it lives.
#[cfg(windows)]
struct Taken;

#[cfg(windows)]
impl Taken {
    fn new() -> Taken {
        TAKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Taken
    }
}

#[cfg(windows)]
impl Drop for Taken {
    fn drop(&mut self) {
        TAKEN.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(windows)]
impl Detached {
    pub(crate) fn host(&self) -> &crate::host::HostList {
        &self.host
    }

    pub(crate) fn stage_completed(&mut self) {
        if let Some(s) = self._state.as_mut() {
            s.stage_completed();
        }
    }

    /// Releases this list's dynamic descriptor slots once its GPU submission
    /// has completed, without waiting for the full `bury_lag` allocator delay.
    pub(crate) fn release_tables(&mut self) {
        if let Some(s) = self._state.as_mut() {
            s.tables_done();
        }
        // The detached host list cannot be submitted again. Its private
        // XeSS copies need no additional allocator burial delay once the
        // GPU fence has completed; present and SDK owners remain independent.
        if crate::streamline::snapshot_leases_enabled() {
            self.host.release_xess_snapshots();
        }
    }
}

/// A host list that has run and waits to be used again, and the bytes of
/// upload memory it keeps.
#[cfg(windows)]
struct Idle(crate::host::HostList, u64, u64);

// SAFETY: D3D12 objects are free-threaded, and an idle list is touched by
// nobody until it is taken out again.
#[cfg(windows)]
unsafe impl Send for Idle {}

/// Host lists that have run, reset and ready to record: the host side of
/// a list a queue held, or of a part of a list cut at a wait, is taken
/// from the title's list at its submission, and the title's list needs
/// another. Each was made new and thrown away after its run: a hundred a
/// frame in gameplay, each two command allocators and two lists, and for
/// four in ten a budget and an argument buffer (run 61: "104 host lists
/// made 21.2 ms" a frame, and the graphics kernel's time to free them).
#[cfg(windows)]
static IDLE: std::sync::Mutex<(std::collections::VecDeque<Idle>, u64)> = std::sync::Mutex::new((std::collections::VecDeque::new(), 0));

/// The same for host lists of the compute type (`VICTORY_ASYNC_COMPUTE`): a
/// title's compute list takes one of these, and goes back to them.
#[cfg(windows)]
static IDLE_COMPUTE: std::sync::Mutex<(std::collections::VecDeque<Idle>, u64)> = std::sync::Mutex::new((std::collections::VecDeque::new(), 0));

/// The pool of lists of the type `engine` runs.
#[cfg(windows)]
fn idle_of(engine: crate::host::two_queues::Engine) -> &'static std::sync::Mutex<(std::collections::VecDeque<Idle>, u64)> {
    match engine {
        crate::host::two_queues::Engine::Direct => &IDLE,
        crate::host::two_queues::Engine::Compute => &IDLE_COMPUTE,
    }
}

/// Idle host-list cap `(max_lists, max_scratch_bytes)` scaled by host RAM
/// size and live memory pressure. Under pressure only the upload memory
/// they keep is cut, not their number: the driver keeps the memory of an
/// allocator and list let go for the next one made (it follows the most
/// alive at once), so a list let go gave nothing back, and was made anew
/// at once with its budget and batch buffers, each waited for until mapped
/// (run churn2: 25,471 let go with the pool full at 32, some 2,000 new
/// buffers a second).
///
/// `critical_keep` (`VICTORY_POOL_CRITICAL_KEEP=1`, off by default): at
/// critical commit the pool gets the budget of pressure (128 lists, 16 MB)
/// and not the cut to 32 lists, as the paragraph above says. Without it the pool
/// is cut to 32 lists as before. Read in [`current_idle_budget`].
fn idle_list_budget(limited_ram: bool, pressured: bool, critical: bool, critical_keep: bool) -> (usize, u64) {
    if critical && !critical_keep {
        (32, 0)
    } else if critical {
        // The pressured budget, bytes included: with 0 bytes `recycle` and
        // `trim_idle` let go every list that kept any scratch, so the pool
        // drained anyway. Critical commit is at least as tight as pressure,
        // so the inner call does not depend on `limited_ram` or `pressured`.
        idle_list_budget(limited_ram, true, false, false)
    } else if pressured {
        (128, 16 << 20)
    } else if limited_ram {
        (128, 64 << 20)
    } else {
        (512, 256 << 20)
    }
}

#[cfg(windows)]
fn current_idle_budget() -> (usize, u64) {
    let critical = crate::residency::critical_commit();
    // Checked after `critical`, so the switch is read only when it matters.
    let keep = critical && crate::asked_for!("VICTORY_POOL_CRITICAL_KEEP");
    // For the counters of `let_go` and `trim_idle`: the budget's own verdict,
    // with no second commit sample per list.
    #[cfg(feature = "diagnostics")]
    CRITICAL_NOW.store(critical, std::sync::atomic::Ordering::Relaxed);
    let (lists, bytes) = idle_list_budget(
        crate::residency::limited_host_ram(),
        crate::residency::pressured(),
        critical,
        keep,
    );
    // `VICTORY_IDLE_LISTS_WIDE=1` (off by default, flips with `VICTORY_AB`):
    // 512 lists outside critical commit, the bytes as they were. On a PC
    // with 32 GB the pool was held at 128 and a frame's burst of lists
    // given back went past it: 41,000 let go with the pool full in 7
    // minutes (up1-1128-0440), each made again with a budget and batch
    // buffers, and those were 180,000 of its 214,000 waits for new memory
    // (MakeResident and the mapping, 60.5 s in all, the longest 636 ms). A
    // list let go gives the driver's memory nothing back (see above).
    if !critical && crate::asked_for!("VICTORY_IDLE_LISTS_WIDE") && !crate::residency::small_host_ram() {
        return (lists.max(512), bytes);
    }
    (lists, bytes)
}

/// Drops the oldest idle host lists (and their D3D12 command allocators)
/// until the pool fits within the active memory-pressure budget.
/// The host lists idle now, ready for a title's reset.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn idle_lists() -> usize {
    IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len()
}

#[cfg(windows)]
pub(crate) fn trim_idle() {
    let (max_lists, max_bytes) = current_idle_budget();
    for pool in [&IDLE, &IDLE_COMPUTE] {
        let dropped: Vec<Idle> = {
            let mut idle = pool.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            while !idle.0.is_empty() && (idle.0.len() > max_lists || idle.1 > max_bytes) {
                // `IDLE` is used as a LIFO stack (`push_back`/`pop_back`), so front is the
                // coldest list and least likely to be hot on the next frame.
                let Some(old) = idle.0.pop_front() else { break };
                idle.1 = idle.1.saturating_sub(old.1);
                out.push(old);
            }
            out
        };
        #[cfg(feature = "diagnostics")]
        if !dropped.is_empty() && CRITICAL_NOW.load(std::sync::atomic::Ordering::Relaxed) {
            critical_gone().fetch_add(dropped.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        let _call = crate::freeze::call("release of idle host lists", 0);
        drop(dropped);
    }
}

/// Cold lists remain in the pool; only their private argument backing goes.
/// The newest eight lists per engine stay warm. Never block on this pool,
/// nor release D3D12 references under its lock.
#[cfg(windows)]
pub(crate) fn trim_idle_indirect(pressure: bool) {
    use crate::host::idle_scratch;
    if !idle_scratch::indirect_on() { return; }
    let now = crate::host::coarse_ms();
    let mut gone = Vec::new();
    let mut bytes = 0;
    for pool in [&IDLE, &IDLE_COMPUTE] {
        let Ok(mut idle) = pool.try_lock() else { continue };
        let n = idle.0.len().saturating_sub(8);
        let mut trimmed = 0;
        for entry in idle.0.iter_mut().take(n) {
            if !idle_scratch::old_enough(entry.2, now, pressure) { continue; }
            let released = entry.0.take_idle_indirect_scratch(&mut gone);
            bytes += released;
            trimmed += usize::from(released != 0);
            if trimmed == 8 { break; }
        }
    }
    if !gone.is_empty() {
        let count = gone.len();
        let _call = crate::freeze::call("release of idle indirect scratch", bytes);
        drop(gone);
        tracing::debug!(count, bytes, "cold idle-list indirect scratch released (resource capacity, not DXGI residency)");
    }
}

/// Whether the last [`current_idle_budget`] saw a critical commit.
#[cfg(all(windows, feature = "diagnostics"))]
static CRITICAL_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lists let go while the commit was critical (given back and not kept, or
/// trimmed), for the stats line of [`let_go`]: what `VICTORY_POOL_CRITICAL_KEEP`
/// is meant to cut.
#[cfg(all(windows, feature = "diagnostics"))]
fn critical_gone() -> &'static std::sync::atomic::AtomicU64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    &N
}

/// Whether host lists that have run are used again (on by default;
/// `VICTORY_LIST_POOL=0`: each is made new and thrown away, as before).
#[cfg(windows)]
fn pools() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIST_POOL").is_none_or(|v| v != "0"))
}

/// A host list open for recording: one that has run, as a title's list is
/// after its reset, or a new one.
#[cfg(windows)]
fn fresh_list(engine: crate::host::two_queues::Engine) -> Option<crate::host::HostList> {
    let (idle, left) = {
        let mut idle = idle_of(engine).lock().unwrap_or_else(|e| e.into_inner());
        let taken = idle.0.pop_back();
        if let Some(Idle(_, bytes, _)) = &taken {
            idle.1 -= bytes;
        }
        (taken, idle.0.len())
    };
    if left < SPARE_LOW >> u32::from(engine == crate::host::two_queues::Engine::Compute) {
        top_up();
    }
    match idle {
        Some(Idle(list, _, _)) => Some(list),
        None => crate::host::host().and_then(|h| h.new_list_of(engine).ok()),
    }
}

/// Idle host lists kept ready by a thread of ours ([`top_up`]): below the
/// first, it makes lists until there are the second.
#[cfg(windows)]
const SPARE_LOW: usize = 16;
#[cfg(windows)]
const SPARE_HIGH: usize = 32;

/// Wakes the thread that makes host lists ahead. Lists landed are given
/// back by another thread after their flight ([`recycle`]), so a burst of
/// submissions found the pool empty and made its lists (allocator, list
/// and prelude: some 7% of the submitting thread, run prof3) on the
/// submitting thread itself.
#[cfg(windows)]
pub(crate) fn top_up() {
    static WAKE: std::sync::OnceLock<Option<std::sync::mpsc::SyncSender<()>>> = std::sync::OnceLock::new();
    let wake = WAKE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        std::thread::Builder::new()
            .name("victory-lists-ahead".into())
            .spawn(move || {
                // Lists are made ahead of need: under the title's recorders with `VICTORY_HELPERS_LOW`.
                crate::cores::register_off_chain_thread();
                for () in rx {
                    let Some(host) = crate::host::host() else { continue };
                    loop {
                        let (most, _) = current_idle_budget();
                        let n = IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len();
                        if n >= SPARE_HIGH.min(most) {
                            break;
                        }
                        let Ok(list) = host.new_list_ready() else { break };
                        IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.push_front(Idle(list, 0, crate::host::coarse_ms()));
                    }
                    // The compute lists of `VICTORY_ASYNC_COMPUTE`, once any
                    // was asked for: a fraction of the direct ones.
                    while crate::host::async_compute::lists_wanted() {
                        let (most, _) = current_idle_budget();
                        let n = IDLE_COMPUTE.lock().unwrap_or_else(|e| e.into_inner()).0.len();
                        if n >= (SPARE_HIGH / 2).min(most) {
                            break;
                        }
                        let Ok(list) = host.new_list_ready_of(crate::host::two_queues::Engine::Compute) else { break };
                        IDLE_COMPUTE.lock().unwrap_or_else(|e| e.into_inner()).0.push_front(Idle(list, 0, crate::host::coarse_ms()));
                    }
                    host.stock_budgets();
                }
            })
            .ok()?;
        Some(tx)
    });
    if let Some(tx) = wake {
        let _ = tx.try_send(());
    }
}

/// The host sides of lists whose submission has run (submissions are
/// waited for; `ran` names the ones it ran, by their place in `lists`):
/// what they held is let go, as before, and the host lists are reset and
/// kept for [`fresh_list`].
#[cfg(windows)]
pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    if !pools() {
        return;
    }
    let (max_lists, max_bytes) = current_idle_budget();
    let mut did_run = vec![false; lists.len()];
    for &idx in ran {
        if let Some(slot) = did_run.get_mut(idx) {
            *slot = true;
        }
    }
    for (i, Detached { host, _uploads, _state, _taken }) in lists.into_iter().enumerate() {
        // The descriptor slots and the upload memory its commands named.
        drop(_state);
        drop(_uploads);
        let was_run = did_run[i];
        // Its commands' times, once the card has run it, before the reset.
        #[cfg(feature = "ab")]
        if was_run && crate::host::late() {
            #[cfg(feature = "diagnostics")]
            host.report_times();
            host.report_list_time();
        }
        let pool = idle_of(host.engine);
        if !was_run || max_lists == 0 || pool.lock().unwrap_or_else(|e| e.into_inner()).0.len() >= max_lists {
            #[cfg(feature = "diagnostics")]
            let_go(usize::from(was_run), 0);
            let _call = crate::freeze::call("release of a host list let go", 0);
            drop(host);
            continue;
        }
        // As the title's reset does: what the list kept for its commands
        // goes, its allocators stay.
        host.reset();
        let bytes = host.scratch_kept();
        let mut idle = pool.lock().unwrap_or_else(|e| e.into_inner());
        let kept = idle.0.len() < max_lists && idle.1 + bytes <= max_bytes;
        let mut host = Some(host);
        if kept && let Some(host) = host.take() {
            idle.0.push_back(Idle(host, bytes, crate::host::coarse_ms()));
            idle.1 += bytes;
        }
        drop(idle);
        if host.is_some() {
            let _call = crate::freeze::call("release of a host list let go", bytes);
            drop(host);
        }
        #[cfg(feature = "diagnostics")]
        let_go(if kept { 3 } else { 2 }, if kept { 0 } else { bytes });
    }
}

/// Host lists given back after their run, by what became of them: let go
/// as not run, let go with the pool full, let go over the pool's bytes
/// (and their bytes), kept. Said every 5,000.
#[cfg(all(windows, feature = "diagnostics"))]
fn let_go(why: usize, bytes: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static N: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    N[why].fetch_add(1, Relaxed);
    N[4].fetch_add(bytes, Relaxed);
    if why != 0 && why != 3 && CRITICAL_NOW.load(Relaxed) {
        critical_gone().fetch_add(1, Relaxed);
    }
    let all: u64 = N[..4].iter().map(|n| n.load(Relaxed)).sum();
    if all.is_multiple_of(5000) {
        let idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!(
            "host lists given back since the start: {} let go not run, {} let go with the pool full, {} let go over its bytes ({} MB), {} kept; idle now {} keeping {} MB; {} let go while critical",
            N[0].load(Relaxed), N[1].load(Relaxed), N[2].load(Relaxed), N[4].load(Relaxed) >> 20, N[3].load(Relaxed),
            idle.0.len(), idle.1 >> 20, critical_gone().load(Relaxed)
        );
    }
}

/// A wait for a memory value recorded into list `this`, with waits cut
/// into lists (`crate::queue::cuts`). On the console the queue runs the
/// list up to the wait, stands there until the value is in memory, and
/// runs on; the list's bottom-of-pipe writes before the wait are done by
/// then, and other queues may be waiting for exactly those. So the
/// recording is cut here: the host list so far is closed and kept as a
/// part of its own ([`Part`]), the title's calls record into a new host
/// list from here on, and the wait stands before that one. A submission
/// then gives the queue the parts in order ([`detach_parts`]).
///
/// A wait before any work (the first call after a reset, or a wait right
/// after another) cuts nothing: it joins the waits before the current
/// host list.
/// shortcut: a bottom-of-pipe write is done when its part has run, not at
/// its place in the part: a queue waiting for it starts later than on the
/// console, never earlier, and nothing can wait for itself that way (a
/// part has no wait after its first work).
#[cfg(windows)]
fn cut(this: This, wait: ValueWait) {
    if this.is_null() {
        return;
    }
    let _ = host_list(this);
    // SAFETY: the title passes one of our lists; a list is recorded by one thread at a time
    // and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(fresh) = fresh_list(current.engine) else {
        // shortcut: without a new host list the wait stands before the part
        // it was recorded in.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(id = "E-GPU-LIST-HOST-LIST-PART-AFTER", "no host list for the part after a wait: the wait moves to the part's start"));
        list.gate.push(wait);
        return;
    };
    current.close();
    static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::info!(parts = list.earlier.len() + 2, "a list is cut at a wait for a memory value");
    }
    if let Some(done) = list.host.replace(fresh) {
        let waits = std::mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part { waits, host: done });
        held(1);
    }
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref()
        && let Some(s) = list.state.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        s.replay(host);
    }
}

/// Whether list `this` recorded a wait for a memory value (with waits cut
/// into lists).
#[cfg(windows)]
pub(crate) fn cut_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: one of our lists, closed and submitted: nothing records
    // into it.
    let list = unsafe { &*this.cast::<List>() };
    !list.earlier.is_empty() || !list.gate.is_empty()
}

/// What a queue is given for submitted lists that were cut at their waits:
/// the waits it stands at, the host lists it runs once they are met, and
/// the order those run in.
#[cfg(windows)]
pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

#[cfg(windows)]
fn lazy() -> bool {
    crate::toggled!("VICTORY_LIST_LAZY")
}

/// The host list of a submitted title list, taken from it. A title keeps
/// many lists between their submission and the first command after their
/// next reset, and the driver's memory for a host list and its allocator
/// (some 0.7 MB made, more after recording; not given back to the system
/// when they are let go) would be held all that time: so the title's list
/// is left none, and takes one at that command ([`host_list`]); a list the
/// title makes takes one the same way; so do the lists of ours that
/// `VICTORY_THIN=1` runs the title's calls on, kept between recordings
/// (`thin::back_list`). `VICTORY_LIST_LAZY=0`: it is left a new, closed one
/// at once, and a list is made with one, as before.
#[cfg(windows)]
fn take_host(host: &mut Option<crate::host::HostList>, engine: crate::host::two_queues::Engine) -> Option<crate::host::HostList> {
    if lazy() {
        let taken = host.take();
        held(-i64::from(taken.is_some()));
        return taken;
    }
    let fresh = fresh_list(engine)?;
    // A new host list is open; the title's next call on its list is a
    // reset, which wants it closed (or finds it as it is,
    // `VICTORY_FRESH_OPEN=1`: [`crate::host::HostList::leave_open`]).
    fresh.leave_open();
    let taken = host.replace(fresh);
    held(i64::from(taken.is_none()));
    taken
}

/// Takes the host sides of the submitted `lists`, part by part ([`cut`]),
/// as [`detach`] does. What comes back is in the order the queue runs it: a
/// new entry starts at every part that has waits; host lists without
/// waits join the entry before them. The list's upload memory and draw
/// state (its dynamic descriptor slots) go with its last part, which runs
/// last.
/// shortcut: a list the submission names a second time runs again only if
/// it has one part and that part is in the entry being filled; otherwise
/// the second naming is dropped (logged once).
#[cfg(windows)]
pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    // The lists taken: where its one host list is (entry, place), or none
    // for a list of several parts.
    let mut seen: Vec<(This, Option<(usize, usize)>)> = Vec::new();
    let mut seen_map = (lists.len() > 8).then(|| std::collections::HashMap::<usize, Option<(usize, usize)>>::with_capacity(lists.len()));
    for &this in lists {
        if this.is_null() {
            continue;
        }
        let found = match &seen_map {
            Some(map) => map.get(&(this as usize)).copied(),
            None => seen.iter().find(|(t, _)| *t == this).map(|&(_, at)| at),
        };
        if let Some(at) = found {
            match at {
                Some((entry, place)) if entry + 1 == parts.len() => parts[entry].2.push(place),
                _ => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(id = "E-GPU-LIST-LIST-NAMED-TWICE-SUBMISSION", "a list named twice by a submission that waits for memory values runs once")
                    });
                }
            }
            continue;
        }
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let engine = engine_of(list);
        let Some(host) = take_host(&mut list.host, engine) else {
            continue;
        };
        // (Submitted again without a reset: it runs closed, empty.)
        host.close_if_left_open();
        let earlier = std::mem::take(&mut list.earlier);
        held(-(earlier.len() as i64));
        let gate = std::mem::take(&mut list.gate);
        // (A frame recording notes the queue the title meant and what each part waits for.)
        #[cfg(all(windows, feature = "diagnostics"))]
        {
            let compute = list.kind == crate::host::two_queues::COMPUTE;
            for part in &earlier {
                crate::replay::note_list(&part.host, compute, &part.waits);
            }
            crate::replay::note_list(&host, compute, &gate);
        }
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let state = list.state.lock().unwrap_or_else(|e| e.into_inner()).take();
        let single = earlier.is_empty() && gate.is_empty();
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|part| {
                (
                    part.waits,
                    Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: None,
                        _taken: Taken::new(),
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: state,
                _taken: Taken::new(),
            },
        ));
        let mut last = None;
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let entry = parts.len() - 1;
            let (_, taken, order) = &mut parts[entry];
            let place = taken.len();
            order.push(place);
            taken.push(detached);
            last = Some((entry, place));
        }
        let entry = if single { last } else { None };
        match &mut seen_map {
            Some(map) => {
                map.insert(this as usize, entry);
            }
            None => seen.push((this, entry)),
        }
    }
    // (The first entry is empty if the first list begins with a wait.)
    parts.retain(|(_, taken, _)| !taken.is_empty());
    parts
}

/// Takes the host sides of submitted lists (each once, however often the
/// submission names it; [`take_host`]): what was taken, and which of them
/// run in what order.
#[cfg(windows)]
pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    let mut seen: Vec<This> = Vec::with_capacity(lists.len());
    let mut taken: Vec<Detached> = Vec::with_capacity(lists.len());
    let mut seen_map = (lists.len() > 8).then(|| std::collections::HashMap::<usize, usize>::with_capacity(lists.len()));
    let mut order = Vec::with_capacity(lists.len());
    for &this in lists {
        if this.is_null() {
            continue;
        }
        let found = match &seen_map {
            Some(map) => map.get(&(this as usize)).copied(),
            None => seen.iter().position(|t| *t == this),
        };
        if let Some(i) = found {
            order.push(i);
            continue;
        }
        let list = this.cast_mut().cast::<List>();
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let (host, uploads, state) = unsafe {
            let Some(host) = take_host(&mut (*list).host, engine_of(&*list)) else {
                continue;
            };
            // (Submitted again without a reset: it runs closed, empty.)
            host.close_if_left_open();
            #[cfg(all(windows, feature = "diagnostics"))]
            crate::replay::note_list(&host, (*list).kind == crate::host::two_queues::COMPUTE, &[]);
            let uploads =
                std::mem::take(&mut *(*list).uploads.lock().unwrap_or_else(|e| e.into_inner()));
            let state = (*list).state.lock().unwrap_or_else(|e| e.into_inner()).take();
            (host, uploads, state)
        };
        let place = taken.len();
        order.push(place);
        if let Some(map) = &mut seen_map {
            map.insert(this as usize, place);
        } else {
            seen.push(this);
        }
        taken.push(Detached {
            host,
            _uploads: uploads,
            _state: state,
            _taken: Taken::new(),
        });
    }
    (taken, order)
}

pub(crate) extern "system" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
    });
    object::hand_out(ALLOCATOR, allocator, iid, &ALLOCATOR_IIDS, out)
}

/// Lists start open, as in D3D12.
pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    new_list(kind, allocator, pipeline, iid, out)
}

/// The console's list creation: type, flags, node mask and barrier batch
/// size in a description.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "console command list");
    new_list(desc.kind, allocator, pipeline, iid, out)
}

/// `pipeline` is the list's initial pipeline (null: none), bound until the
/// title sets another, as after a reset.
fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command list");
    #[cfg(windows)]
    if thin::on() {
        let mut list = boxed(kind, pipeline, true);
        list.thin.begin(kind, pipeline);
        return object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    }
    object::hand_out(LIST, boxed(kind, pipeline, false), iid, &LIST_IIDS, out)
}

/// A list; with `thin` one whose calls are written down (it has no host list).
fn boxed(kind: u32, pipeline: This, thin: bool) -> Box<List> {
    #[cfg(not(windows))]
    let _ = thin;
    let list = Box::new(List {
        object: match (crate::device::newer(), thin) {
            (true, false) => Object::new(&NEWER_LIST_FUNCTIONS),
            (false, false) => Object::new(&LIST_FUNCTIONS),
            #[cfg(windows)]
            (true, true) => Object::new(&NEWER_THIN_FUNCTIONS),
            #[cfg(windows)]
            (false, true) => Object::new(&THIN_FUNCTIONS),
            #[cfg(not(windows))]
            _ => Object::new(&LIST_FUNCTIONS),
        },
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        #[cfg(windows)]
        host: crate::host::host().filter(|_| !thin && !lazy()).and_then(|h| match h.new_list_of(crate::host::async_compute::engine_for(kind)) {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-LIST-HOST-COMMAND-LIST", "no host command list");
                None
            }
        }),
        #[cfg(windows)]
        state: {
            let mut state = crate::draw::State::default();
            state.set_pipeline(pipeline);
            crate::light::Light::new(Some(Box::new(state)))
        },
        #[cfg(windows)]
        earlier: Vec::new(),
        #[cfg(windows)]
        gate: Vec::new(),
        #[cfg(windows)]
        open: !thin,
        #[cfg(windows)]
        front: thin,
        #[cfg(windows)]
        thin: Default::default(),
        #[cfg(windows)]
        direct: false,
    });
    #[cfg(windows)]
    held(i64::from(list.host.is_some()));
    #[cfg(not(windows))]
    let _ = pipeline;
    list
}

extern "system" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ALLOCATOR_IIDS).then_some(this);
    object::answer(ALLOCATOR, iid, found, out)
}
extern "system" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}
/// Nothing is recorded, so there is nothing to free.
extern "system" fn allocator_reset(_: This) -> HRESULT {
    S_OK
}

extern "system" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}
extern "system" fn list_release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}
extern "system" fn list_type(this: This) -> u32 {
    // SAFETY: `this` is one of our lists.
    unsafe { (*this.cast::<List>()).kind }
}
extern "system" fn close(this: This) -> HRESULT {
    let _called = crate::timeline::span("the title's Close");
    #[cfg(windows)]
    if !this.is_null() {
        // Stage 2 of `VICTORY_NATIVE_RING`: what this thread allocated for the list is written now.
        crate::watch::ring_close();
        if let Some(host) = held_host(this) {
            host.close();
        }
        // SAFETY: the title passes one of our lists.
        unsafe { (*this.cast_mut().cast::<List>()).open = false };
    }
    S_OK
}
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's list Reset");
    // A wait recorded and never submitted goes with the recording.
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&(list, _)| list != this as usize);
    // Every submission of the list has run (submissions are waited for).
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).clear();
    // The parts of a recording that was cut and never submitted go with it
    // (a submission takes the parts it runs).
    #[cfg(windows)]
    {
        // SAFETY: the title passes one of our lists, and neither records
        // into it nor submits it during its reset.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        held(-(list.earlier.len() as i64));
        list.earlier.clear();
        list.gate.clear();
        // A host list it kept (it ran at once, not taken): reset. One that
        // went with its last submission ([`take_host`]) is not replaced
        // until the list records.
        if let Some(host) = list.host.as_ref() {
            host.reset();
        }
        list.open = !list.front;
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .reset(pipeline);
    }
    crate::pipeline::bound(pipeline);
    #[cfg(not(windows))]
    let _ = this;
    S_OK
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

/// Resolve both sides before publishing any ownership to the list. A failed
/// aliasing barrier must not retain its successfully resolved first side.
#[cfg(windows)]
fn legacy_barrier<T>(
    b: &Barrier,
    mut resolve: impl FnMut(This, bool) -> Option<(This, T)>,
    mut hold: impl FnMut(T),
) -> Option<Barrier> {
    if !matches!(b.kind, 1 | 2) {
        return None;
    }
    let first = if b.first.is_null() { None } else { Some(resolve(b.first, b.kind == 2)?) };
    let second = if b.kind == 1 && b.second != 0 { Some(resolve(b.second as This, false)?) } else { None };
    let mut out = *b;
    if let Some((ptr, owner)) = first {
        out.first = ptr;
        hold(owner);
    }
    if let Some((ptr, owner)) = second {
        out.second = ptr as u64;
        hold(owner);
    }
    Some(out)
}

#[cfg(all(test, windows))]
mod legacy_barrier_tests {
    use super::{Barrier, This, legacy_barrier};
    use std::sync::Arc;

    #[test]
    fn aliasing_requires_both_owners_before_publishing() {
        let (a_value, b_value) = (1u64, 2u64);
        let a: This = std::ptr::from_ref(&a_value).cast();
        let b: This = std::ptr::from_ref(&b_value).cast();
        let owner = Arc::new(());
        let barrier = Barrier { kind: 1, flags: 0, first: a, second: b as u64, last: 0 };
        let mut held = Vec::new();
        assert!(legacy_barrier(&barrier, |r, twin| {
            assert!(!twin);
            (r == a).then(|| (r, owner.clone()))
        }, |o| held.push(o)).is_none());
        assert!(held.is_empty());
        assert_eq!(Arc::strong_count(&owner), 1);
        let translated = legacy_barrier(&barrier, |r, _| Some((r, owner.clone())), |o| held.push(o)).unwrap();
        assert_eq!(translated.first, a);
        assert_eq!(translated.second, b as u64);
        assert_eq!(Arc::strong_count(&owner), 3);
        drop(held);
        assert_eq!(Arc::strong_count(&owner), 1);
    }

    #[test]
    fn null_uav_stays_global_and_nonnull_prefers_twin() {
        let null = std::ptr::null();
        let mut barrier = Barrier { kind: 2, flags: 0, first: null, second: 0, last: 0 };
        assert!(legacy_barrier::<()>(&barrier, |_, _| panic!("null must not resolve"), |_| panic!("null has no owner")).unwrap().first.is_null());
        let (title_value, host_value) = (1u64, 2u64);
        barrier.first = std::ptr::from_ref(&title_value).cast();
        let host: This = std::ptr::from_ref(&host_value).cast();
        let owner = Arc::new(());
        let mut held = None;
        let translated = legacy_barrier(&barrier, |r, twin| {
            assert_eq!(r, barrier.first);
            assert!(twin);
            Some((host, owner.clone()))
        }, |o| held = Some(o)).unwrap();
        assert_eq!(translated.first, host);
        assert_eq!(Arc::strong_count(&owner), 2);
        drop(held);
        assert_eq!(Arc::strong_count(&owner), 1);
    }
}

/// The barrier on host resources, or `None` if it names a resource the host
/// GPU does not have (buffers so far).
#[cfg(windows)]
fn host_barrier(list: &crate::host::HostList, b: &Barrier) -> Option<Barrier> {
    use windows::core::Interface;
    match b.kind {
        0 => {
            // A split barrier's first half: its second half transitions.
            const BEGIN_ONLY: u32 = 1;
            if b.flags & BEGIN_ONLY != 0 {
                return None;
            }
            // shortcut: whole resources, from the state the list tracked
            // (`HostList::transition`); subresources are not told apart.
            let wanted = crate::host::texture_state(b.last as u32);
            let (texture, before, after) = list.transition(b.first, wanted)?;
            Some(Barrier {
                kind: 0,
                flags: 0,
                first: texture.as_raw().cast_const().cast(),
                second: 0xffff_ffff | (u64::from(before) << 32),
                last: u64::from(after),
            })
        }
        1 | 2 => legacy_barrier(b, |r, prefer_twin| {
            // Keep the owner of the raw pointer, not just its address. A
            // title release or idle sweep must not invalidate the recorded
            // resource while the list is waiting to run or can run again.
            if prefer_twin && let Some(twin) = crate::resource::twin(r) {
                let ptr = twin.colour.texture.as_raw().cast_const().cast();
                return Some((ptr, Box::new(twin) as Box<dyn std::any::Any + Send>));
            }
            let copy = crate::resource::host_copy(r)?;
            let ptr = copy.texture.as_raw().cast_const().cast();
            Some((ptr, Box::new(copy) as Box<dyn std::any::Any + Send>))
        }, |owner| list.hold(owner)),
        _ => None,
    }
}

/// An unordered access barrier on every resource: earlier shader writes
/// finish before later work reads or writes.
const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

/// Returns the console's barrier "actions" (none).
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && !barriers.is_null()
    {
        if count > 0 {
            with_state(this, |_, state| state.synced());
        }
        // SAFETY: the title passes `count` barriers.
        let barriers = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        let mut host: Vec<Barrier> = barriers
            .iter()
            .filter_map(|b| host_barrier(list, b))
            .collect();
        // Buffers have host copies, not resources the barrier can name:
        // a barrier on one waits for every shader write before it.
        let mut waits = false;
        if barriers.iter().any(|b| {
            b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
        }) {
            if crate::indirect::straight::proved() {
                with_state(this, |list, state| {
                    for b in barriers {
                        if b.kind != 1
                            && !b.first.is_null()
                            && let Some((data, size)) = crate::resource::buffer_bytes(b.first)
                        {
                            state.proved_barrier(list, data as u64, (data as u64).saturating_add(size), None);
                        }
                    }
                });
            }
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
            if shader_wait_due(list) {
                host.push(UAV_BARRIER);
                waits = true;
            }
        }
        if !host.is_empty() {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            // SAFETY: the same layout; borrowed resource pointers, never
            // released through this slice.
            let host = unsafe {
                std::slice::from_raw_parts(
                    host.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    host.len(),
                )
            };
            // SAFETY: an open list and live resources.
            unsafe { list.list.barriers(host) };
            if waits {
                list.list.waited();
            }
        }
        if count > 0 {
            title_ordered(list);
        }
    }
    0
}

/// `VICTORY_MESH_COMPUTE`: a barrier or pipeline sync of the title's has passed, with what the list records for it
/// already recorded. The open run of converted draws ends behind it, also where that is nothing
/// ([`crate::host::rec::Rec::title_ordered`]). Thread: the one that records the host list.
#[cfg(windows)]
fn title_ordered(list: &crate::host::HostList) {
    if crate::host::mesh_compute::on() {
        list.list.title_ordered();
    }
}

/// [`title_ordered`] for a call of `count` barrier groups.
fn groups_ordered(this: This, count: u32) {
    #[cfg(windows)]
    if count > 0
        && crate::host::mesh_compute::on()
        && let Some(list) = host_list(this)
    {
        list.list.title_ordered();
    }
    #[cfg(not(windows))]
    let _ = (this, count);
}

/// Whether a wait for every earlier shader write is to be recorded in
/// `list` now: not if the list's last wait is the last thing recorded but
/// barriers (`Rec::quiet`), which would be a wait for nothing. The caller
/// records it with [`UAV_BARRIER`] and tells the list (`Rec::waited`).
#[cfg(windows)]
fn shader_wait_due(list: &crate::host::HostList) -> bool {
    if list.list.quiet() {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WaitsSkippedQuiet, 1);
        return false;
    }
    true
}

/// [`shader_wait_due`], and the wait recorded.
#[cfg(windows)]
fn record_shader_wait(list: &crate::host::HostList) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
    if shader_wait_due(list) {
        // SAFETY: the same layout; no resource named.
        let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
        // SAFETY: an open list.
        unsafe { list.list.barriers(&[barrier]) };
        list.list.waited();
    }
}

/// Moves a title texture's host copy to `state` in the list, if needed.
#[cfg(windows)]
pub(crate) fn ensure_state(list: &crate::host::HostList, resource: This, state: u32) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
    if let Some((texture, before, after)) = list.transition(resource, state) {
        let barrier = crate::host::transition(texture, State(before as i32), State(after as i32));
        // SAFETY: an open list and a live texture (the list's states hold
        // it).
        unsafe { list.list.barriers(&[barrier]) };
    }
}

/// Like [`ensure_state`] when the caller already holds `copy`.
#[cfg(windows)]
pub(crate) fn ensure_state_copy(
    list: &crate::host::HostList,
    copy: std::sync::Arc<crate::resource::HostTexture>,
    state: u32,
) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
    if let Some((texture, before, after)) = list.transition_copy(copy, state) {
        let barrier = crate::host::transition(texture, State(before as i32), State(after as i32));
        // SAFETY: an open list and a live texture (the list's states hold
        // it).
        unsafe { list.list.barriers(&[barrier]) };
    }
}

#[cfg(windows)]
const COPY_DEST: u32 = 0x400;
#[cfg(windows)]
const COPY_SOURCE: u32 = 0x800;

/// `len` bytes at `offset` of a title buffer, if they are inside it.
#[cfg(windows)]
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, id = "E-GPU-LIST-COPY-OUTSIDE-BUFFER", "copy outside its buffer");
        return None;
    }
    // SAFETY: inside the buffer, checked above.
    Some(unsafe { data.add(offset as usize) })
}

/// A copy of title memory that `list` records: on the card at its place in
/// the list ([`crate::host::HostList::place_copy`]), or at submission.
#[cfg(windows)]
fn buffer_copy(this: This, list: &crate::host::HostList, to: *mut u8, from: *const u8, len: usize, observation: Option<crate::rt::CopyObservation>) {
    if len == 0 {
        return;
    }
    if list.pieces_copy(to as usize, from as usize, len) || list.place_copy(to as usize, from as usize, len) {
        with_state(this, |_, state| state.copied_into(to as u64, len as u64));
    } else if let Some(observation) = observation {
        list.defer_copy_observed(to, from, len, Some(observation));
    } else {
        list.defer_copy(to, from, len);
    }
}

/// Buffer to buffer: both are host memory, copied at submission.
extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
    {
        let observation = crate::rt::observe_copy(dst as usize, to as usize, src as usize, from as usize, len as usize);
        buffer_copy(this, list, to, from, len as usize, observation);
    }
    #[cfg(not(windows))]
    let _ = (this, dst, dst_offset, src, src_offset, len);
}

/// Whether one of two resources is a target in a stand-in format and the
/// other is not ([`crate::resource::target_format`]): their texels differ
/// in size, so the host cannot copy between them (logged once).
#[cfg(windows)]
fn unlike(dst: This, src: This) -> bool {
    let unlike = crate::resource::stands_in(dst) != crate::resource::stands_in(src);
    if unlike {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, id = "E-GPU-LIST-COPY-BETWEEN-STAND-TARGET", "copy between a stand-in target and title-format texels skipped")
        });
    }
    unlike
}

/// Copies left out because both sides were one host texture
/// ([`copy_resource`], [`copy_texture_region`]), since the start.
#[cfg(windows)]
pub(crate) static SELF_COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    #[cfg(windows)]
    {
        let Some(list) = host_list(this) else {
            return;
        };
        if let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        ) {
            if unlike(dst, src) {
                return;
            }
            // Two title textures over the same memory have one host
            // texture between them: the copy would be of that texture onto
            // itself, which the host does not allow, and it would change
            // nothing. It was recorded all the same, with the texture left
            // in the source state as the copy's destination (run 205's
            // debug layer: "CopyResource with its destination in the
            // COPY_SOURCE state", 37 times, a 2560x1440 depth texture).
            // Only the two state changes and the copy are left out: what
            // is noted of the textures stays as it was. After
            // triippywhale 6e502b3b.
            let same = windows::core::Interface::as_raw(to) == windows::core::Interface::as_raw(from);
            // A source the title fills itself is uploaded first (upstream
            // PR #671): a copy read whatever the host texture held.
            if crate::texture::title_written(from) {
                crate::texture::upload(list, src, from);
            }
            // Depth textures shaders also write: what they wrote, first.
            list.twin_use(dst, false, true);
            list.twin_use(src, false, false);
            // A destination made level by level gets its levels' memory
            // ahead of this list (`crate::tiles`).
            crate::texture::card_writes(list, dst, to, None);
            crate::texture::host_written(dst);
            if same {
                SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::info!(
                        ?dst,
                        ?src,
                        "a copy between two title textures that share one host texture is left out: the first one"
                    );
                });
                return;
            }
            ensure_state(list, dst, COPY_DEST);
            ensure_state(list, src, COPY_SOURCE);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
            // SAFETY: an open list and live textures.
            unsafe { list.list.CopyResource(to, from) };
            list.workload_op(crate::host::workload_receipt::TEXTURE, None, &[0], None);
        } else if let (Some((to, a)), Some((from, b))) = (
            crate::resource::buffer_bytes(dst),
            crate::resource::buffer_bytes(src),
        ) {
            buffer_copy(this, list, to, from, a.min(b) as usize, None);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, src);
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: crate::resource::PlacedFootprint,
}

/// Texture to texture on the GPU; buffer to texture through an upload
/// buffer filled at submission. Texture to buffer (read back) is not done
/// yet.
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
        use windows::core::Interface;
        const FOOTPRINT: u32 = 1;
        // SAFETY: the title passes both locations (null is tolerated).
        let (Some(list), Some(&dst), Some(&src)) =
            (host_list(this), unsafe { dst.as_ref() }, unsafe {
                src.as_ref()
            })
        else {
            return;
        };
        let Some(to) = crate::resource::host_resource(dst.resource) else {
            // Texture to buffer: a read back. The list copies the texels
            // into a host buffer of ours; once it has run they go to the
            // title's buffer (`HostList::defer_read_back`).
            // The title reads two tiny float targets back every frame (5x1
            // and 1x1 RGBA32F, 80 and 16 bytes: run 90), and read a buffer
            // nobody wrote. `VICTORY_READ_BACK=0` leaves them unmade, as
            // before.
            static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let made = read_back(list, dst, x, y, z, src, source_box);
            if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
                static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if made.is_err() && REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                    return;
                }
                let source = crate::resource::host_resource(src.resource).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{}x{} f{} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels)
                });
                tracing::info!(
                    copies = n,
                    made = ?made,
                    source = ?source,
                    source_kind = src.kind,
                    destination_kind = dst.kind,
                    destination_offset = dst.footprint.offset,
                    destination_bytes = ?dst.footprint.bytes(),
                    "a texture to buffer copy (a read back)"
                );
            }
            return;
        };
        if unlike(dst.resource, src.resource) {
            return;
        }
        let mut from = src;
        // Both sides are the same subresource of one host texture (set below).
        let mut same = false;
        let _upload; // keeps the source alive while this call records it
        #[cfg(feature = "diagnostics")]
        let mut read = None;
        if src.kind == FOOTPRINT {
            let (Some(host), Some(bytes)) = (crate::host::host(), src.footprint.bytes()) else {
                return;
            };
            let Some(data) = buffer_range(src.resource, src.footprint.offset, bytes) else {
                return;
            };
            let buffer = match list.place_source(data as usize, bytes as usize) {
                // What shaders wrote to it, at this place of the list.
                Some(buffer) => buffer,
                None => {
                    let Some((buffer, staging)) = list.upload(host, bytes) else {
                        return;
                    };
                    // The list owns this mapped D3D12 upload buffer. Wine can
                    // report its address as MEM_FREE, so use the host-upload
                    // path.
                    list.defer_fill_buffer(&buffer, staging, data, bytes as usize);
                    buffer
                }
            };
            from.resource = buffer.as_raw().cast_const().cast();
            from.footprint.offset = 0;
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: a live buffer.
                read = Some((unsafe { buffer.GetGPUVirtualAddress() }, bytes));
            }
            _upload = buffer;
        } else {
            let Some(texture) = crate::resource::host_resource(src.resource) else {
                return;
            };
            // The same subresource of one host texture on both sides (two
            // title textures over one memory): not a copy the host allows.
            // The states and the copy are left out below; the rest is
            // noted as before.
            same = texture.as_raw() == to.as_raw()
                && src.kind != FOOTPRINT
                && dst.kind != FOOTPRINT
                && src.footprint.offset as u32 == dst.footprint.offset as u32;
            list.twin_use(src.resource, false, false);
            if crate::texture::title_written(texture) {
                crate::texture::upload(list, src.resource, texture);
            }
            if !same {
                ensure_state(list, src.resource, COPY_SOURCE);
            }
            from.resource = texture.as_raw().cast_const().cast();
        }
        // A depth texture shaders also write: what they wrote, first (the
        // source above too).
        list.twin_use(dst.resource, false, true);
        // The first copy into a texture of the title's: what it does not
        // write is zeros, as in a texture that was an allocation of its own
        // (`VICTORY_COPY_OVER_TITLE=title`: what title memory holds, which
        // may be another texture's: specks on the waitress's forehead were
        // left in run n04). (The host
        // copy is cut from a block and held whatever lay there, and no
        // upload is made once a copy wrote it: the atlas the title copies
        // its baked decorations into, a 2048x2048 BC3 texture of which a
        // bake writes 256x256 at most, was drawn over a character's face
        // with other textures' bytes wherever nothing was baked, runs n01 and
        // textures-1.)
        static OVER: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        let over = *OVER.get_or_init(|| match std::env::var("VICTORY_COPY_OVER_TITLE").as_deref() {
            Ok("0") => 0,
            Ok("title") => 1,
            _ => 2,
        });
        if over != 0 && crate::texture::title_written(to) && !crate::texture::host_wrote(dst.resource as usize) {
            // One a list uploaded, or a draw sampled, holds the title's.
            if over == 2 && !list.used(dst.resource as usize) && !crate::texture::is_staged(dst.resource) {
                if let Some(host) = crate::host::host() {
                    ensure_state(list, dst.resource, COPY_DEST);
                    let _ = list.first_use(dst.resource as usize);
                    crate::texture::zeros(list, host, to);
                }
            } else {
                crate::texture::upload(list, dst.resource, to);
            }
            // (Done before the title's copy writes over it.)
            if list.used(dst.resource as usize) {
                ensure_state(list, dst.resource, COPY_SOURCE);
            }
        }
        // A destination made level by level gets the level's memory ahead
        // of this list (`crate::tiles`): the title's bake copies each level
        // of its result into a block-compressed texture of that kind, and
        // a copy into a level without memory is dropped.
        crate::texture::card_writes(list, dst.resource, to, Some(dst.footprint.offset as u32));
        crate::texture::host_written(dst.resource);
        if same {
            SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        ensure_state(list, dst.resource, COPY_DEST);
        let mut to_location = dst;
        to_location.resource = to.as_raw().cast_const().cast();
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        #[cfg(feature = "diagnostics")]
        {
            let text = || {
                // SAFETY: a live texture; the box is the title's or null.
                let (d, b) = unsafe { (to.GetDesc(), host_box.map(|b| *b)) };
                format!(
                    "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                    dst.resource,
                    d.Width,
                    d.Height,
                    d.Format.0,
                    dst.kind,
                    src.resource,
                    src.kind,
                    (src.kind == FOOTPRINT).then_some(src.footprint)
                )
            };
            match read {
                Some(range) => list.note_read(text, range),
                None => list.note_op(text),
            }
        }
        const _: () =
            assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
        // SAFETY: an open list; both locations in the host's layout, naming
        // live resources; the box is the title's (same layout).
        unsafe {
            list.list.CopyTextureRegion(
                (&raw const to_location).cast(),
                x,
                y,
                z,
                (&raw const from).cast(),
                host_box,
            )
        };
        if crate::host::workload_receipt::enabled() {
            // Only geometry, never title/host resource addresses or contents.
            // SAFETY: `host_box` is either `None` or points to a valid `D3D12_BOX` from the title.
            let b = unsafe { host_box.map(|p| *p) };
            let [l,t,f,r,bt,bk] = b.map_or([0;6], |b| [b.left,b.top,b.front,b.right,b.bottom,b.back]);
            list.workload_op(crate::host::workload_receipt::TEXTURE, None,
                &[1, x as u64,y as u64,z as u64, dst.kind as u64, src.kind as u64, u64::from(b.is_some()),
                    l as u64,t as u64,f as u64,r as u64,bt as u64,bk as u64], None);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, x, y, z, src, source_box);
}

/// Records a texture to buffer copy (a read back) of [`copy_texture_region`]
/// into `list`, or says why not.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)] // the method's own arguments
fn read_back(
    list: &crate::host::HostList,
    dst: CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_PLACED_SUBRESOURCE_FOOTPRINT};
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_READ_BACK").is_none_or(|v| v != "0")) {
        return Err("switched off");
    }
    if dst.kind != FOOTPRINT || src.kind != 0 {
        return Err("not a texture subresource into a placed footprint");
    }
    // Its host texels are wider than the title's (`VICTORY_CONSOLE_FORMATS`).
    if crate::resource::console_stands_in(src.resource) {
        return Err("a texture in a console format's stand-in");
    }
    let host = crate::host::host().ok_or("no host")?;
    // The title's destination is the whole footprint; the copy may write a
    // part of it, at (x, y, z).
    let bytes = dst.footprint.bytes().ok_or("an unknown format")?;
    let data = buffer_range(dst.resource, dst.footprint.offset, bytes).ok_or("a destination outside its buffer")?;
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    let sub = src.footprint.offset as u32;
    if !readback_subresource_exists(host, texture, sub) {
        return Err("a source subresource outside its texture");
    }
    // What is copied: the title's box, or with none the whole subresource,
    // which a smaller mip makes less than the footprint. Only those rows go to
    // the title: the rest of its memory there is its own.
    let mut whole = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    // SAFETY: a live texture and a subresource it has (checked above).
    unsafe { host.device.GetCopyableFootprints(&texture.GetDesc(), sub, 1, 0, Some(&raw mut whole), None, None, None) };
    let whole = whole.Footprint;
    // SAFETY: the title's box, or null; read unaligned, as every title pointer.
    let region = (!source_box.is_null()).then(|| unsafe { source_box.read_unaligned() });
    let block = crate::resource::element(whole.Format.0 as u32).map_or(1, |(_, block)| block as u32);
    let Some(blocks) = copied_blocks(region, [whole.Width, whole.Height, whole.Depth], block)? else {
        return Ok(());
    };
    let (footprint, size, rows) = dst.footprint.host_rows([x, y, z], blocks).ok_or("a region outside its footprint")?;
    // In a class and kept between lists with `VICTORY_READBACK_POOL=1`: what
    // an older copy left there is never landed, only the rows of this one.
    let buffer = if crate::host::readback_pool() { host.read_back_kept(size) } else { host.read_back_buffer(size) }
        .ok_or("no read-back buffer")?;
    // As a texture source of any copy: what shaders wrote to a depth twin
    // and what the title wrote itself first, then the state.
    list.twin_use(src.resource, false, false);
    if crate::texture::title_written(texture) {
        crate::texture::upload(list, src.resource, texture);
    }
    ensure_state(list, src.resource, COPY_SOURCE);
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x} at {x},{y},{z}: {} rows of {} bytes, {} slices",
            src.resource, src.footprint.offset as u32, dst.resource, dst.footprint.offset, rows.rows, rows.row, rows.slices
        )
    });
    // SAFETY: an open list; both locations in the host's layout (asserted
    // in `copy_texture_region`), naming a live texture and our buffer, which
    // the list keeps until it is reset; the box is the title's.
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    list.workload_op(crate::host::workload_receipt::TEXTURE, None,
        &[2, sub as u64, rows.row as u64, rows.rows as u64, rows.slices as u64, x.into(), y.into(), z.into()], None);
    list.defer_read_back(buffer, data, rows);
    Ok(())
}

/// A flattened subresource covers mip levels, array slices (one for 3D) and planes.
/// Query the format only when the index is outside the first plane. A failed
/// query cannot authorize a copy of a subresource beyond that plane.
#[cfg(windows)]
fn readback_subresource_exists(
    host: &crate::host::Host,
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    sub: u32,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    // SAFETY: the live host resource is also the source of the copy.
    let desc = unsafe { texture.GetDesc() };
    let slices = match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => 1,
        D3D12_RESOURCE_DIMENSION_TEXTURE1D | D3D12_RESOURCE_DIMENSION_TEXTURE2D => u32::from(desc.DepthOrArraySize),
        _ => return false,
    };
    subresource_exists(sub, u32::from(desc.MipLevels.max(1)), slices, || {
        let mut info = D3D12_FEATURE_DATA_FORMAT_INFO { Format: desc.Format, ..Default::default() };
        // SAFETY: the feature query's exact input/output layout.
        unsafe { host.device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_INFO, (&raw mut info).cast(), size_of::<D3D12_FEATURE_DATA_FORMAT_INFO>() as u32) }
            .ok().map(|()| u32::from(info.PlaneCount))
    })
}

#[cfg(any(windows, test))]
fn subresource_exists(sub: u32, mips: u32, slices: u32, planes: impl FnOnce() -> Option<u32>) -> bool {
    let Some(per_plane) = mips.checked_mul(slices).filter(|&n| n != 0) else { return false };
    if sub < per_plane { return true; }
    planes().is_some_and(|n| sub / per_plane < n)
}

/// The blocks (width, height, depth) a copy takes from a subresource of
/// `whole` texels with blocks of `block` texels a side: those of the title's
/// box, or all of it with none. `None`: an empty box, nothing is copied. A box
/// outside the subresource is no valid copy.
#[cfg(windows)]
fn copied_blocks(region: Option<[u32; 6]>, whole: [u32; 3], block: u32) -> Result<Option<[u32; 3]>, &'static str> {
    let [left, top, front, right, bottom, back] = region.unwrap_or([0, 0, 0, whole[0], whole[1], whole[2]]);
    if left >= right || top >= bottom || front >= back {
        return Ok(None);
    }
    if right > whole[0] || bottom > whole[1] || back > whole[2] {
        return Err("a box outside its subresource");
    }
    Ok(Some([(right - left).div_ceil(block), (bottom - top).div_ceil(block), back - front]))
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

/// Width and height of one subresource of a 2D texture, from the texture's
/// first-mip size and mip count. Every array slice and plane repeats the same
/// mip chain, so the mip is the index modulo the count. `None` for a texture
/// with no mips or an extent that does not fit a rectangle.
fn resolve_extent(width: u64, height: u32, mips: u16, sub: u32) -> Option<[i32; 2]> {
    let mip = sub.checked_rem(u32::from(mips))?;
    let width = width.checked_shr(mip).unwrap_or(0).max(1);
    let height = (height.checked_shr(mip).unwrap_or(0)).max(1);
    Some([i32::try_from(width).ok()?, i32::try_from(height).ok()?])
}

extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        )
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOLVE_MODE_AVERAGE, ID3D12GraphicsCommandList1,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::Interface;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(dst, src) {
            return;
        }
        // Depth textures shaders also write: what they wrote, first.
        list.twin_use(dst, false, true);
        list.twin_use(src, false, false);
        // As for a copy (`crate::tiles`).
        crate::texture::card_writes(list, dst, to, Some(dst_sub));
        ensure_state(list, dst, RESOLVE_DEST);
        ensure_state(list, src, RESOLVE_SOURCE);
        crate::texture::host_written(dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        // SAFETY: an open list and live textures; the region is inside both.
        unsafe {
            let (a, b) = (to.GetDesc(), from.GetDesc());
            let format = if crate::resource::stands_in(dst) { a.Format } else { DXGI_FORMAT(format as i32) };
            // The size of the two subresources, not of their first mip: a
            // destination mip below the first is smaller than its texture.
            let (Some(dst_extent), Some(src_extent)) = (
                resolve_extent(a.Width, a.Height, a.MipLevels, dst_sub),
                resolve_extent(b.Width, b.Height, b.MipLevels, src_sub),
            ) else {
                // A destination or source with no mip levels or an extent past i32: said once.
                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    tracing::warn!(dst_sub, src_sub, "ResolveSubresource dropped: a subresource has no extent");
                }
                return;
            };
            if dst_extent == src_extent {
                list.list
                    .ResolveSubresource(to, dst_sub, from, src_sub, format);
            } else if let Ok(list1) = list.list.cast::<ID3D12GraphicsCommandList1>() {
                // The console clips a larger source to the destination.
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: dst_extent[0].min(src_extent[0]),
                    bottom: dst_extent[1].min(src_extent[1]),
                };
                list1.ResolveSubresourceRegion(
                    to,
                    dst_sub,
                    0,
                    0,
                    from,
                    src_sub,
                    Some(&rect),
                    format,
                    D3D12_RESOLVE_MODE_AVERAGE,
                );
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, dst_sub, src, src_sub, format);
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        let (Some(list), Some(record)) = (host_list(this), crate::descriptor::rtv_record(handle))
        else {
            return;
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return;
        };
        // SAFETY: the title passes four floats (null is tolerated).
        let Some(color) = (unsafe { color.as_ref() }) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const RENDER_TARGET: u32 = 0x4;
        let rtv = host.rtv(Some(texture), record.desc().as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            if let Some((_, before, _)) = list.transition(record.resource, RENDER_TARGET) {
                use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
                list.list.ResourceBarrier(&[crate::host::transition(
                    texture,
                    State(before as i32),
                    State(RENDER_TARGET as i32),
                )]);
            }
            list.list.ClearRenderTargetView(rtv, color, rects);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, handle, color, count, rects);
}

/// The depth (1) and stencil (2) bits `ClearDepthStencilView` accepts. With
/// neither set no plane is cleared: the call is invalid and does nothing.
fn dsv_clear_flags(flags: u32) -> Option<i32> {
    let clear = (flags & 3) as i32;
    (clear != 0).then_some(clear)
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil.
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
        let Some(clear_flags) = dsv_clear_flags(flags) else {
            return;
        };
        let (Some(list), Some(record)) = (host_list(this), crate::descriptor::dsv_record(handle))
        else {
            return;
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const DEPTH_WRITE: u32 = 0x10;
        // A depth texture shaders also write: what they wrote, first (the
        // clear may be of one slice or of some rectangles).
        list.twin_use(record.resource, false, true);
        ensure_state(list, record.resource, DEPTH_WRITE);
        if crate::resource::depth_and_unordered(record.resource) {
            crate::resource::DEPTH_UNORDERED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let dsv = host.dsv(texture, record.depth_desc().as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            list.list
                .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(clear_flags), depth, stencil, rects)
        };
    }
    #[cfg(not(windows))]
    let _ = (this, handle, flags, depth, stencil, count, rects);
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title memory, copied at submission like buffer copies (if mapped).
extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && dst != 0
        && src != 0
    {
        let len = len as usize;
        if list.pieces_copy(dst as usize, src as usize, len) || list.place_copy(dst as usize, src as usize, len) {
            with_state(this, |_, state| state.copied_into(dst, len as u64));
            return;
        }
        list.defer(dst as usize, len, Some(src as usize), move || {
            if crate::texture::committed(src as *const u8, len)
                && crate::texture::committed(dst as *const u8, len)
            {
                // SAFETY: both ranges are committed title memory.
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (this, dst, src, len);
}

/// `DriverHintX(feature, value)`: no hints for the host.
extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

/// `DispatchX(x, y, z, flags)`: a dispatch with console flags, of which the
/// host follows one: the counts are threads, not groups (`draw.rs`
/// `THREAD_DIMENSIONS`; the ray-tracing structure builder dispatches this way).
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    count_dispatch();
    #[cfg(windows)]
    with_state(this, |list, s| s.dispatch(list, x, y, z, flags));
    #[cfg(not(windows))]
    let _ = (this, x, y, z, flags);
}

/// `BeginQuery`/`EndQuery(heap, type, index)`: queries are answered when
/// resolved.
extern "system" fn query_mark(_: This, _heap: This, _kind: u32, _index: u32) {}

/// Where `count` query results of `bytes` each end when written at `offset` of a buffer of
/// `size` bytes; `None` if the destination offset is not 8-aligned (a rule of
/// `ResolveQueryData`), the sum overflows, or the end is past the buffer.
fn resolve_queries_end(offset: u64, count: u32, bytes: u64, size: u64) -> Option<u64> {
    offset
        .checked_add(u64::from(count).checked_mul(bytes)?)
        .filter(|end| offset.is_multiple_of(8) && *end <= size)
}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: writes
/// each query's result into the buffer once the list has run. Timestamps
/// (type 2) are the GPU clock then; occlusion counts (0) say a million
/// samples passed and binary occlusion (1) visible, so nothing is culled
/// by a query.
/// shortcut: no query runs on the host GPU; results are plausible values,
/// not measured ones (time spans come out as the submission's length).
extern "system" fn resolve_queries(
    this: This,
    _heap: This,
    kind: u32,
    _first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    const OCCLUSION: u32 = 0;
    const BINARY: u32 = 1;
    const TIMESTAMP: u32 = 2;
    const PIPELINE_STATISTICS: u32 = 3;
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    if resolve_queries_end(offset, count, bytes, size).is_none() {
        // The title's call is wrong (a misaligned or out of range destination): said once.
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(offset, count, kind, size, "ResolveQueryData dropped: the destination is misaligned or out of range");
        }
        return;
    }
    for i in 0..u64::from(count) {
        // Wider results are written as 8-byte pieces.
        for piece in 0..bytes / 8 {
            // SAFETY: inside the buffer, checked above.
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
            defer_write(this, at as u64, what, 8);
        }
    }
}

/// IUnknown 3, object 4, device child 1, allocator 2.
static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = allocator_reset as *const (); // 0x40
    f[9] = object::ignore as *const (); // 0x48 allocation callback
    Table(f)
};

extern "system" fn set_pipeline(this: This, pipeline: This) {
    crate::pipeline::bound(pipeline);
    #[cfg(windows)]
    with_binding(this, |state| state.set_pipeline(pipeline));
    #[cfg(not(windows))]
    let _ = this;
}

/// Pipeline syncs: waits for earlier work and cache flushes, at the top or
/// bottom of the pipe `(flags, control, address, size)`. The host orders
/// nothing between dispatches by itself: what shaders wrote is waited for
/// here as at the title's barriers (the ray-tracing structure builder has
/// no other wait between its stages).
/// (Arguments may be what earlier shaders wrote from here on:
/// `State::synced`.)
extern "system" fn sync(this: This, flags: u32, control: u32, address: u64, size: u64) {
    #[cfg(windows)]
    {
        with_state(this, |_, state| state.synced());
        if let Some(list) = host_list(this) {
            #[cfg(feature = "diagnostics")]
            {
                // The shapes of the title's calls, each once.
                static SEEN: std::sync::Mutex<Vec<(u32, u32, bool)>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                let shape = (flags, control, address == 0);
                if seen.len() < 64 && !seen.contains(&shape) {
                    seen.push(shape);
                    tracing::info!(
                        flags = format_args!("{flags:#x}"),
                        control = format_args!("{control:#x}"),
                        address = format_args!("{address:#x}"),
                        size = format_args!("{size:#x}"),
                        "a pipeline sync"
                    );
                }
                crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
            }
            record_shader_wait(list);
            title_ordered(list);
        }
    }
    let _ = (this, flags, control, address, size);
}

/// Reset with console flags `(allocator, pipeline, flags)`; the flags only
/// tune the console's command memory.
extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

#[cfg(windows)]
use crate::upload::Upload;

/// The memory of [`allocate_upload`] where no host GPU reads it by address.
#[cfg(not(windows))]
struct Upload(Vec<u8>);

#[cfg(not(windows))]
impl Upload {
    fn new(len: usize) -> Option<Upload> {
        Some(Upload(vec![0; len]))
    }
    fn start(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

/// Newer lists' 0x4a0 `(size, alignment) -> pointer`: memory the list
/// owns until it is reset, which the CPU writes and the GPU reads at the
/// same address; null on failure. The title's BVH builder puts
/// its instance descriptions there (and wrote through our old
/// `E_NOTIMPL` as a pointer).
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        // The title takes null as a failed call and the structure builder
        // ends the run on it; say so here instead of as a crash later.
        tracing::warn!(size, alignment, id = "E-GPU-LIST-ALLOCATE-UPLOAD-ROOM-LIST", "allocate_upload: no room for the list's upload memory, answering null");
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let at = unsafe { start.add(start.align_offset(align)) };
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
    at
}

/// Draw state the host has no use for (root signatures: ours come with
/// the pipeline; depth order hints): any arguments, nothing returned.
extern "system" fn ignored_state(_: This) {}

/// `RSSetShadingRate(rate, combiners)`: not set on the host, so every draw shades every pixel. The title has a coarse
/// rate for some kinds of draw, gated by a setting of its own, and recordings do not hold the call: the first one that
/// asks for other than the full rate says what it asked. Called on the title's recording threads.
extern "system" fn shading_rate(_: This, rate: u32, combiners: *const [u32; 2]) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let combiners = if combiners.is_null() {
        [0; 2]
    } else {
        // SAFETY: the title passes two combiners, or null (checked).
        unsafe { combiners.read_unaligned() }
    };
    // (0 is one sample a pixel, and the combiner that passes it through.)
    if (rate != 0 || combiners != [0; 2]) && !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            rate,
            ?combiners,
            id = "E-GPU-SHADING-RATE-IGNORED",
            "the title asked for a coarse shading rate, which is not set: draws shade every pixel"
        );
    }
}

/// The title's draw state (decision 0007, step 3), kept for its draws or
/// set on the host list at once. Without a host GPU these do nothing.
#[cfg(windows)]
mod state {
    use super::{This, with_binding, with_state};
    use crate::draw::{IndexView, VertexView};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    /// `count` items at `items`, or none.
    fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) extern "system" fn topology(this: This, topology: u32) {
        with_state(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        // (Through the draw state, which keeps them for the host list
        // that continues this one after a cut: `State::replay`.)
        with_state(this, |list, s| s.set_viewports(list, items(viewports, count)));
    }
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
        with_state(this, |list, s| s.set_scissors(list, items(rects, count)));
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        with_state(this, |list, s| {
            // SAFETY: the title passes four floats or null.
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        with_state(this, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "system" fn depth_bounds(this: This, min: f32, max: f32) {
        with_state(this, |list, s| s.set_depth_bounds(list, min, max));
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        with_binding(this, |s| s.set_heaps(items(heaps, count)));
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        with_binding(this, |s| s.set_table(true, slot, handle));
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        with_binding(this, |s| s.set_table(false, slot, handle));
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_binding(this, |s| s.set_constants(true, slot, &[value], offset));
    }
    pub(super) extern "system" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(false, slot, &[value], offset));
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(true, slot, items(values, count), offset));
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(false, slot, items(values, count), offset));
    }
    /// Root constant buffer, shader resource and unordered access views.
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        with_binding(this, |s| s.set_view(true, slot, address));
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        with_binding(this, |s| s.set_view(false, slot, address));
    }
    pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
        // SAFETY: the title passes a view or null.
        with_binding(this, |s| s.set_index_buffer(unsafe { view.as_ref() }));
    }
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        with_binding(this, |s| {
            if views.is_null() {
                s.clear_vertex_buffers(start, count);
            } else {
                s.set_vertex_buffers(start, items(views, count));
            }
        });
    }
    /// `(count, handles, one range, depth)`: with one range, the handles
    /// follow the first at the render target view size
    /// ([`crate::descriptor::rtv_stride`]).
    pub(super) extern "system" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let handles: Vec<u64> = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            let stride = u64::from(crate::descriptor::rtv_stride());
            (0..u64::from(count)).map(|i| first + stride * i).collect()
        } else {
            items(handles, count).to_vec()
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_state(this, |list, s| s.set_targets(list, &handles, depth));
    }
    pub(super) extern "system" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        super::count_dispatch();
        with_state(this, |list, s| s.dispatch(list, x, y, z, 0));
    }
    /// `DispatchMesh(x, y, z)` (the PC method of List6); the title's mesh
    /// programs take `x` groups only.
    pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        super::count_draw();
        if y * z != 1 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(x, y, z, id = "E-GPU-LIST-MESH-DISPATCH-Y-Z", "a mesh dispatch with y or z groups"));
        }
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    /// `DispatchMeshX(x, flags, indirect arguments, payload)`.
    /// shortcut: dispatches whose group count is in GPU memory (indirect)
    /// are dropped; make them ExecuteIndirect when the title uses them.
    pub(super) extern "system" fn dispatch_mesh_x(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        super::count_draw();
        if indirect != 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(id = "E-GPU-LIST-INDIRECT-MESH-DISPATCHES-DROPPED", "indirect mesh dispatches dropped"));
            return;
        }
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

/// Without a host GPU every draw state call is ignored.
#[cfg(not(windows))]
mod state {
    pub(super) use super::dispatch;
    pub(super) use super::draw;
    pub(super) use super::draw as draw_indexed;
    pub(super) use super::draw as dispatch_mesh;
    pub(super) use super::draw as dispatch_mesh_x;
    pub(super) use super::ignored_state as blend_factor;
    pub(super) use super::ignored_state as compute_constant;
    pub(super) use super::ignored_state as compute_constants;
    pub(super) use super::ignored_state as compute_table;
    pub(super) use super::ignored_state as compute_view;
    pub(super) use super::ignored_state as graphics_constant;
    pub(super) use super::ignored_state as graphics_constants;
    pub(super) use super::ignored_state as graphics_table;
    pub(super) use super::ignored_state as graphics_view;
    pub(super) use super::ignored_state as heaps;
    pub(super) use super::ignored_state as index_buffer;
    pub(super) use super::ignored_state as scissors;
    pub(super) use super::ignored_state as stencil_ref;
    pub(super) use super::ignored_state as depth_bounds;
    pub(super) use super::ignored_state as targets;
    pub(super) use super::ignored_state as topology;
    pub(super) use super::ignored_state as vertex_buffers;
    pub(super) use super::ignored_state as viewports;
}

fn count_draw() {
    DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Draws of the kinds the host does not run yet (indirect, mesh), and
/// dispatches, counted per frame for the log.
/// shortcut: dropped until their shaders translate (decision 0007).
#[cfg(not(windows))]
extern "system" fn draw(_: This) {
    count_draw();
}

/// The bytes of the arguments buffer the supported one-argument signatures
/// read for `max` records: padded records are allowed, each must hold its
/// argument, and the stride is a multiple of 4. The last record needs only
/// its argument, not its padding. `None` for any other signature or a stride
/// that is too small, unaligned, or makes the size overflow.
fn indirect_record_bytes(args: &[[u32; 4]], stride: u32, max: u32) -> Option<u64> {
    let [[kind, ..]] = args else {
        return None;
    };
    let minimum = match *kind {
        0 => 16,            // draw
        1 => 20,            // indexed draw
        2 | 10 | 105 => 12, // dispatch, mesh dispatch, single-pass dispatch
        _ => return None,
    };
    if max == 0 || stride < minimum || !stride.is_multiple_of(4) {
        return None;
    }
    u64::from(stride)
        .checked_mul(u64::from(max) - 1)?
        .checked_add(u64::from(minimum))
}

/// The address of `bytes` bytes at `offset` in a buffer of `width` bytes at
/// `base`: `None` when the offset is not 4-aligned, the range leaves the
/// buffer, or the sum overflows. The title's offsets are not trusted.
fn indirect_buffer_address(base: u64, width: u64, offset: u64, bytes: u64) -> Option<u64> {
    if bytes == 0 || !offset.is_multiple_of(4) || offset.checked_add(bytes)? > width {
        return None;
    }
    let address = base.checked_add(offset)?;
    address.checked_add(bytes)?;
    Some(address)
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`. The title's signatures (as of 2026-11-24)
/// hold one argument each: draw (stride 16), indexed draw (20), dispatch
/// (12), mesh dispatch (12), and the console's single-pass dispatch, type
/// 105 (stride 12: the three group counts; its flags live in the
/// signature, the title passes none), run as a plain dispatch. They run
/// through the host's indirect execution (`State::execute_indirect`).
/// shortcut: signatures that change root arguments are dropped (logged
/// once per signature).
extern "system" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    if max == 0 {
        return;
    }
    count_draw();
    let Some((stride, args)) = crate::signature::layout(signature) else {
        return;
    };
    // Both ranges are checked against their buffers: the host reads them on
    // the card with the title's offsets.
    let address = indirect_record_bytes(args, stride, max).and_then(|bytes| {
        crate::resource::buffer_bytes(arguments)
            .and_then(|(p, width)| indirect_buffer_address(p as u64, width, offset, bytes))
    });
    let counter = crate::resource::buffer_bytes(count)
        .and_then(|(p, width)| indirect_buffer_address(p as u64, width, count_offset, 4));
    let mut ran = false;
    #[cfg(windows)]
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
        crate::draw::indirect_why_clear();
        with_state_on(host_list_held(this), this, |list, s| {
            ran = s.execute_indirect(list, (kind, stride, max), address, counter);
        });
    } else {
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if ran {
        return;
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::info!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            why = if cfg!(windows) { crate::draw::indirect_why() } else { "" },
            id = "E-GPU-LIST-INDIRECT-EXECUTION-DROPPED-FIRST",
            "indirect execution dropped (first time for this signature)"
        );
    }
}

/// Indirect executions dropped since the last call.
pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn count_dispatch() {
    DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}
#[cfg(not(windows))]
extern "system" fn dispatch(_: This) {
    count_dispatch();
}
// (Per-thread shards: each draw of each list thread adds to one of them.)
static DRAWS: crate::sharded::Counter = crate::sharded::Counter::new();
static DISPATCHES: crate::sharded::Counter = crate::sharded::Counter::new();

/// Draws (any kind, mesh and indirect included) and compute dispatches
/// recorded since the last call.
pub(crate) fn take_counts() -> (u64, u64) {
    (DRAWS.take(), DISPATCHES.take())
}

/// A GPU wait for a memory value: the list's commands after it run when
/// the word at `address` compares as asked with `reference`. The title's
/// 32-bit interface masks the observed word, but the 64-bit one does not.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueWait {
    address: u64,
    comparison: u32,
    reference: u64,
    mask: Option<u32>,
}

impl ValueWait {
    /// An equality wait over constructed bytes for the queue's tests.
    #[cfg(all(test, windows))]
    pub(crate) fn test_equal(address: u64, reference: u64, wide: bool) -> Self {
        Self { address, comparison: 3, reference, mask: (!wide).then_some(u32::MAX) }
    }

    /// Whether the memory holds what is waited for now.
    /// shortcut: the comparison codes are taken to be the comparison
    /// functions' (1 never .. 8 always, value against reference); one not
    /// known counts as met, and so does memory that is not mapped.
    ///
    /// The value is read through the kernel, which reports memory that is
    /// not there instead of faulting (as the copies of title memory are
    /// read, `crate::host::copy_mapped`). Asking Windows first whether the
    /// memory is committed (`VirtualQuery`) walks the page tables to the
    /// end of the region: the title keeps these values in a 1.1 GB
    /// allocation (0xd00000000), where one question took about 8 ms, and a
    /// queue asks at every submission and every signal, for each queue that
    /// stands at a wait (the title has five queues). That was
    /// 1.0-2.2 s of every cutscene frame on the thread that submits (runs
    /// 36-49: "between its submissions ... kernel"; 47 of 110 looks at
    /// that thread in run 49 found it in this question).
    /// `VICTORY_WAIT_ASK=1` asks first, as before.
    pub(crate) fn met(&self) -> bool {
        #[cfg(all(windows, feature = "diagnostics"))]
        let started = std::time::Instant::now();
        let met = self.holds();
        #[cfg(all(windows, feature = "diagnostics"))]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let (_, bytes) = self.place();
        if self.address == 0 {
            return true;
        }
        static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ASK.get_or_init(|| std::env::var_os("VICTORY_WAIT_ASK").is_some_and(|v| v == "1"))
            && !crate::texture::committed(self.address as *const u8, bytes)
        {
            return true;
        }
        // The low `bytes` bytes; the rest stays zero.
        let mut raw = [0u8; 8];
        if !crate::host::read_into(self.address as *const u8, &mut raw[..bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw))
    }

    /// What it waits for and what memory holds now, for the line that says where a queue stands.
    pub(crate) fn describe(&self) -> String {
        let (_, bytes) = self.place();
        let mut raw = [0u8; 8];
        let now = if self.address != 0 && crate::host::read_into(self.address as *const u8, &mut raw[..bytes]) {
            format!("{:#x}", u64::from_le_bytes(raw))
        } else {
            "unreadable".into()
        };
        format!(
            "a memory value at {:#x} (comparison {}, reference {:#x}, mask {:?}, {bytes} bytes, holds {now})",
            self.address, self.comparison, self.reference, self.mask
        )
    }

    /// Where the value waited for is: address and bytes.
    pub(crate) fn place(&self) -> (usize, usize) {
        (self.address as usize, if self.mask.is_some() { 4 } else { 8 })
    }

    /// Whether the wait is met with `value` at its address. A 32-bit
    /// wait applies its guest mask to the observed value before comparing.
    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let value = self.mask.map_or(value, |mask| u64::from(value as u32 & mask));
        let reference = self.reference;
        match self.comparison {
            1 => false,
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            7 => value >= reference,
            _ => true,
        }
    }
}

/// The waits lists recorded since their last reset, by list.
static VALUE_WAITS: std::sync::Mutex<Vec<(usize, ValueWait)>> = std::sync::Mutex::new(Vec::new());

/// The waits of the submitted `lists` that are not met yet (taken from
/// them): what the console's GPU would stop at. The title orders work
/// between its queues this way (the title: the compute queue's
/// lighting passes wait for a value the graphics queue's depth pass writes
/// at the bottom of the pipe; run at once, they read a cleared depth
/// buffer and nothing was lit).
/// shortcut: a wait holds its whole list (and submission) back, not only
/// the commands after it.
pub(crate) fn unmet_waits(lists: &[This]) -> Vec<ValueWait> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut unmet = Vec::new();
    waits.retain(|&(list, wait)| {
        if !lists.iter().any(|&l| l as usize == list) {
            return true;
        }
        if !wait.met() {
            unmet.push(wait);
        }
        false
    });
    unmet
}

/// The waits each of the submitted `lists` recorded (taken from them),
/// met or not, at the list's first place in the submission.
#[cfg(windows)]
pub(crate) fn waits_by_list(lists: &[This]) -> Vec<Vec<ValueWait>> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut by = vec![Vec::new(); lists.len()];
    waits.retain(|&(list, wait)| {
        match lists.iter().position(|&l| l as usize == list) {
            Some(i) => {
                by[i].push(wait);
                false
            }
            None => true,
        }
    });
    by
}

fn wait_for(this: This, address: u64, comparison: u32, reference: u64, mask: Option<u32>) {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::value_waited(address as usize, if mask.is_some() { 4 } else { 8 });
    let wait = ValueWait {
        address,
        comparison,
        reference,
        mask,
    };
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
        tracing::info!(
            address = format_args!("{address:#x}"),
            comparison,
            reference,
            ?mask,
            met = wait.met(),
            "a list waits for a memory value"
        );
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(host) = host_list(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} mask {mask:#x?} met {}",
                wait.met()
            )
        });
    }
    // The list is cut here, and the wait stands before what follows.
    #[cfg(windows)]
    if crate::queue::cuts() {
        cut(this, wait);
        return;
    }
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((this as usize, wait));
}
extern "system" fn wait_value(this: This, address: u64, comparison: u32, reference: u32, mask: u32, _flags: u32) {
    wait_for(this, address, comparison, u64::from(reference), Some(mask));
}
extern "system" fn wait_value64(this: This, address: u64, comparison: u32, reference: u64, _flags: u32) {
    wait_for(this, address, comparison, reference, None);
}

#[cfg(all(test, windows))]
mod value_wait_mask_tests {
    use super::*;

    #[test]
    fn the_32_bit_guest_wait_applies_its_mask_before_comparing() {
        let wait = ValueWait { address: 1, comparison: 3, reference: 0x34, mask: Some(0xFF) };
        assert_eq!(wait.place().1, 4);
        assert!(wait.holds_for(0x1234));
        assert!(wait.holds_for(0xFFFF_FF34));
        assert!(!wait.holds_for(0x1335));
        // The reference is an unmasked guest argument; mask only the
        // observed value, as the console comparison does.
        let not_masked_reference = ValueWait { reference: 0x1234, ..wait };
        assert!(!not_masked_reference.holds_for(0x1234));
        let less = ValueWait { comparison: 2, reference: 0x20, ..wait };
        assert!(less.holds_for(0x1111));
        assert!(!less.holds_for(0x1144));
    }

    #[test]
    fn the_64_bit_wait_is_not_masked_and_both_entry_points_match_guest_abi() {
        let wait = ValueWait { address: 1, comparison: 3, reference: 0x1_0000_0001, mask: None };
        assert_eq!(wait.place().1, 8);
        assert!(wait.holds_for(0x1_0000_0001));
        assert!(!wait.holds_for(1));
        let _: extern "system" fn(This, u64, u32, u32, u32, u32) = wait_value;
        let _: extern "system" fn(This, u64, u32, u64, u32) = wait_value64;
    }
}

/// The enhanced barriers `(group count, groups)`: buffer, texture and
/// global barriers with layouts instead of states. Every host use of a
/// title texture (clears, copies) moves its host copy to the state it needs
/// first, so only their ordering matters: one barrier on every shader
/// write, if the groups ask for one ([`enhanced`]; `VICTORY_BARRIERS=full`:
/// always), and not if the list just waited with nothing recorded since
/// (the title's buffer barriers order compute passes).
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    if enhanced::precise() {
        match groups_plan(count, groups) {
            enhanced::Plan::Quiet => barrier_groups_waited(this, count, false, false),
            enhanced::Plan::Global => barrier_groups_waited(this, count, true, false),
            enhanced::Plan::Buffers(scoped) => barrier_groups_scoped(this, count, &scoped),
        }
        return;
    }
    // `VICTORY_CLAMP_GONE`: the groups that make buffers visible to indirect
    // reads become the buffer barriers the title asked for ([`gone_words`]).
    if let Some(words) = gone_words(count, groups) {
        barrier_groups_replayed(this, &words);
        return;
    }
    let wait = groups_wait(count, groups);
    barrier_groups_waited(this, count, wait, groups_past(count, groups, wait));
}

/// With `VICTORY_CLAMP_GONE`: the words of a call (as [`groups_words`]) if a
/// buffer barrier in it makes its buffer visible to indirect reads; else none
/// (the call is as it was without the switch). A call whose waiting barriers
/// are all buffer barriers is made precise, as [`groups_words`] does; in any
/// other (textures or globals wait too) the global wait stays, and the
/// buffer barriers that name indirect reads are made beside it
/// (`[count, 3, a global group names indirect reads, three words each]`).
pub(crate) fn gone_words(count: u32, groups: *const u8) -> Option<Vec<u64>> {
    if !crate::indirect::straight::gone() {
        return None;
    }
    if crate::indirect::straight::proved() {
        return proved_words(count, groups);
    }
    // SAFETY: the title passes `count` groups with their barriers.
    let (naming, global) = unsafe { (enhanced::naming(count, groups), enhanced::naming_global(count, groups)) };
    if naming.is_empty() && !global {
        return None;
    }
    if !global && matches!(groups_plan(count, groups), enhanced::Plan::Buffers(_)) {
        return Some(groups_words(count, groups));
    }
    let mut words = vec![u64::from(count), 3, u64::from(global)];
    words.extend(naming.iter().flat_map(|s| s.to_words()));
    Some(words)
}

/// With `VICTORY_CLAMP_PROVED`: the words of a call that has any buffer barrier, or a global one that publishes
/// to the front end; else none (the call is as it was without the switch). `[count, 6, legacy word, flags, three
/// words for each buffer barrier]`: the legacy word is what the call kept without the switch (the wait and
/// [`PAST`]), the flags are 1 for a global group that publishes and 2 for a call whose buffer barriers could not all
/// be read (every note is forgotten). Every buffer barrier goes, not only those that publish: leaving a state is how
/// the title opens a write ([`crate::draw::State::proved_barrier`]).
pub(crate) fn proved_words(count: u32, groups: *const u8) -> Option<Vec<u64>> {
    // SAFETY: the title passes `count` groups with their barriers.
    let (all, global) = unsafe { (enhanced::all_buffers(count, groups), enhanced::naming_global(count, groups)) };
    if !global && all.as_ref().is_some_and(Vec::is_empty) {
        return None;
    }
    let wait = groups_wait(count, groups);
    let legacy = u64::from(wait) | if groups_past(count, groups, wait) { PAST } else { 0 };
    let unreadable = if all.is_none() { 2 } else { 0 };
    let mut words = vec![u64::from(count), 6, legacy, u64::from(global) | unreadable];
    words.extend(all.iter().flatten().flat_map(|s| s.to_words()));
    Some(words)
}

/// The groups `(count, groups)` as [`enhanced::plan`] reads them, with
/// `VICTORY_BARRIERS=full` and the diagnostics of [`groups_wait`].
pub(crate) fn groups_plan(count: u32, groups: *const u8) -> enhanced::Plan {
    static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let full = *FULL.get_or_init(|| std::env::var("VICTORY_BARRIERS").is_ok_and(|v| v == "full"));
    // SAFETY: the title passes `count` groups with their barriers.
    #[cfg(feature = "diagnostics")]
    unsafe {
        enhanced::note_shapes(count, groups)
    };
    // SAFETY: as above.
    let plan = if full { enhanced::Plan::Global } else { unsafe { enhanced::plan(count, groups) } };
    #[cfg(feature = "diagnostics")]
    if count > 0 && plan == enhanced::Plan::Quiet {
        crate::copystat::add(crate::copystat::C::WaitsSkippedAccess, 1);
    }
    #[cfg(windows)]
    // (A call of buffers is counted where they are looked for.)
    if count > 0 && plan == enhanced::Plan::Global {
        crate::host::rec::PRECISE[crate::host::rec::KEPT_GLOBAL].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    plan
}

/// The words the thin recorder keeps of a call's groups, read now (the
/// groups are the title's): `[count, 2, then three words a buffer barrier
/// ([`enhanced::Scoped::to_words`])]` for a plan of buffers, else `[count,
/// wait]` as without the switch.
pub(crate) fn groups_words(count: u32, groups: *const u8) -> Vec<u64> {
    match groups_plan(count, groups) {
        enhanced::Plan::Quiet => vec![u64::from(count), 0],
        enhanced::Plan::Global => vec![u64::from(count), 1],
        enhanced::Plan::Buffers(scoped) => {
            let mut words = vec![u64::from(count), 2];
            words.extend(scoped.iter().flat_map(|s| s.to_words()));
            words
        }
    }
}

/// [`barrier_groups_waited`] for what [`groups_words`] kept.
pub(crate) fn barrier_groups_replayed(this: This, words: &[u64]) {
    let count = words.first().map_or(0, |&n| n as u32);
    match words.get(1) {
        Some(6) => {
            let legacy = words.get(2).copied().unwrap_or(0);
            groups_waited(this, count, legacy & 1 != 0, legacy & PAST != 0);
            let flags = words.get(3).copied().unwrap_or(2);
            let scoped = words.get(4..).and_then(|w| w.chunks(3).map(enhanced::Scoped::from_words).collect::<Option<Vec<_>>>());
            proved_notes(this, flags, scoped.as_deref());
            groups_ordered(this, count);
        }
        Some(3) => {
            groups_waited(this, count, true, false);
            let global = words.get(2).is_some_and(|&g| g != 0);
            let named = words.get(3..).and_then(|w| w.chunks(3).map(enhanced::Scoped::from_words).collect::<Option<Vec<_>>>());
            let resolved = named.as_deref().is_some_and(|named| name_buffers(this, named));
            // A global group names no buffer, and a buffer not told is as good: one global barrier carries it.
            if global {
                with_state(this, |list, state| state.name_global(list));
            }
            if global || !resolved {
                global_indirect(this);
                if !resolved && crate::indirect::straight::range_on() {
                    name_ranges(this, named.as_deref().unwrap_or_default());
                }
            }
            groups_ordered(this, count);
        }
        Some(2) => {
            let scoped: Option<Vec<enhanced::Scoped>> =
                words[2..].chunks(3).map(enhanced::Scoped::from_words).collect();
            match scoped {
                Some(scoped) => barrier_groups_scoped(this, count, &scoped),
                None => barrier_groups_waited(this, count, true, false),
            }
        }
        wait => {
            let word = wait.copied().unwrap_or(0);
            barrier_groups_waited(this, count, word & 1 != 0, word & PAST != 0)
        }
    }
}

/// The call's groups made precise ([`enhanced::precise`]): `scoped` are the
/// buffer barriers that wait, all of them. Each names a title buffer, which
/// is looked for among our host buffers ([`crate::shadow::cover`]): the
/// copy shaders see gets a buffer barrier with the title's scopes, a buffer
/// no host buffer lies over (nothing wrote it) gets none, and if any one of
/// them cannot be told, the whole call is the global barrier it was. The
/// host copies are kept alive by the list until it is reset.
pub(crate) fn barrier_groups_scoped(this: This, count: u32, scoped: &[enhanced::Scoped]) {
    // Diagnostics: counted, and left out under `VICTORY_BARRIER_TEST=groups`.
    #[cfg(all(windows, feature = "diagnostics"))]
    if count > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
        if crate::copystat::barrier_test() & 1 != 0 {
            return;
        }
    }
    #[cfg(windows)]
    if count > 0
        && let Some(list) = host_list(this)
    {
        with_state(this, |_, state| state.synced());
        let mut copies = Vec::with_capacity(scoped.len());
        let mut known = true;
        for s in scoped {
            let resource = s.resource as usize as This;
            let Some((data, size)) = crate::resource::buffer_bytes(resource) else {
                if s.names_indirect() {
                    crate::indirect::straight::unresolved(0);
                }
                known = false;
                break;
            };
            match crate::shadow::title_cover(s.resource as usize, data as u64, size) {
                crate::shadow::Cover::Copy(shadow) => copies.push((shadow, s)),
                crate::shadow::Cover::Untouched => {
                    if s.names_indirect() {
                        crate::indirect::straight::unresolved(2);
                    }
                }
                crate::shadow::Cover::Unknown => {
                    if s.names_indirect() {
                        crate::indirect::straight::unresolved(1);
                    }
                    known = false;
                    break;
                }
            }
        }
        if known {
            crate::host::rec::PRECISE[crate::host::rec::MADE_PRECISE].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let barriers: Vec<_> = copies
                .iter()
                .map(|(shadow, s)| {
                    (&shadow.buffer, [s.sync_before, s.sync_after, s.access_before, s.access_after])
                })
                .collect();
            for (shadow, _) in &copies {
                list.keep_resource(&shadow.buffer);
            }
            // SAFETY: an open list; the copies are alive (held above).
            unsafe { list.list.buffer_barriers(&barriers) };
            if crate::indirect::straight::gone() {
                let mut named = false;
                with_state(this, |list, state| {
                    for (shadow, s) in &copies {
                        named |= s.names_indirect();
                        state.name_indirect(list, shadow.id(), s.names_indirect());
                    }
                });
                if named {
                    crate::indirect::straight::named_group();
                }
            }
        } else {
            crate::host::rec::PRECISE[crate::host::rec::KEPT_GLOBAL].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            record_shader_wait(list);
            if crate::indirect::straight::gone() && scoped.iter().any(enhanced::Scoped::names_indirect) {
                global_indirect(this);
            }
            // (A barrier that names no indirect read ends a note by range, as one by copy.)
            if crate::indirect::straight::range_on() {
                name_ranges(this, scoped);
            }
        }
    }
    groups_ordered(this, count);
    #[cfg(not(windows))]
    let _ = scoped;
}

/// `VICTORY_CLAMP_PROVED`: what the buffer barriers of a call do to the notes of this list ([`proved_words`]).
/// A barrier that publishes ([`enhanced::Scoped::publishes`]) is made a buffer barrier on the host copy with the title's
/// own scopes, or, where no single host copy covers the buffer, one global barrier for the front end, and notes the
/// buffer's address range as readable (and, if the state it leaves is also writable, as readable until a shader
/// writes). Any barrier ends the notes it overlaps. A buffer whose bytes are not known may be anywhere, so it ends
/// them all, as does a call that could not be read (`scoped` none).
#[cfg(windows)]
fn proved_notes(this: This, flags: u64, scoped: Option<&[enhanced::Scoped]>) {
    let Some(list) = host_list(this) else { return };
    let mut forget_all = flags & 2 != 0 || scoped.is_none();
    let mut global = flags & 1 != 0;
    let mut publish = Vec::new();
    let mut notes = Vec::new();
    for s in scoped.unwrap_or_default() {
        // Some(false): readable only; Some(true): readable and writable; None: no publication.
        let how = s.publishes().then(|| s.writable());
        let resource = s.resource as usize as This;
        let Some((data, size)) = crate::resource::buffer_bytes(resource) else {
            // Anywhere: it may open a write over any note, and a publication cannot be told where.
            forget_all |= how != Some(false);
            if how.is_some() {
                crate::indirect::straight::unresolved(0);
                global = true;
            }
            continue;
        };
        let (from, to) = (data as u64, (data as u64).saturating_add(size));
        match crate::shadow::title_cover(s.resource as usize, data as u64, size) {
            crate::shadow::Cover::Copy(shadow) => {
                if how.is_some() {
                    publish.push((shadow, s));
                }
            }
            crate::shadow::Cover::Untouched => {
                if how.is_some() {
                    crate::indirect::straight::unresolved(2);
                }
            }
            crate::shadow::Cover::Unknown => {
                if how.is_some() {
                    crate::indirect::straight::unresolved(1);
                    global = true;
                }
            }
        }
        notes.push((from, to, how));
    }
    if !publish.is_empty() {
        let barriers: Vec<_> = publish
            .iter()
            .map(|(shadow, s)| (&shadow.buffer, [s.sync_before, s.sync_after, s.access_before, s.access_after]))
            .collect();
        for (shadow, _) in &publish {
            list.keep_resource(&shadow.buffer);
        }
        // SAFETY: an open list; the copies are alive (held above).
        unsafe { list.list.buffer_barriers(&barriers) };
        crate::indirect::straight::named_group();
    }
    if global {
        global_indirect(this);
    }
    with_state(this, |list, state| {
        if forget_all {
            state.proved_forget_all(list);
        }
        for (from, to, how) in notes {
            state.proved_barrier(list, from, to, how);
        }
    });
}
#[cfg(not(windows))]
fn proved_notes(_: This, _: u64, _: Option<&[enhanced::Scoped]>) {}

/// `VICTORY_CLAMP_GONE`, a call that also waits for textures or globals (the
/// global wait was recorded): the buffer barriers `named` make their buffers
/// visible to indirect reads, as the title asked, and the list notes them
/// ([`crate::draw::State::name_indirect`]). If one of the buffers cannot be
/// told, none is noted and the executions that read them are clamped.
#[cfg(windows)]
fn name_buffers(this: This, named: &[enhanced::Scoped]) -> bool {
    let Some(list) = host_list(this) else { return false };
    let mut copies = Vec::with_capacity(named.len());
    for s in named {
        let resource = s.resource as usize as This;
        let Some((data, size)) = crate::resource::buffer_bytes(resource) else {
            crate::indirect::straight::unresolved(0);
            return false;
        };
        match crate::shadow::title_cover(s.resource as usize, data as u64, size) {
            crate::shadow::Cover::Copy(shadow) => copies.push((shadow, s)),
            crate::shadow::Cover::Untouched => crate::indirect::straight::unresolved(2),
            crate::shadow::Cover::Unknown => {
                crate::indirect::straight::unresolved(1);
                return false;
            }
        }
    }
    if copies.is_empty() {
        return true;
    }
    let barriers: Vec<_> = copies
        .iter()
        .map(|(shadow, s)| (&shadow.buffer, [s.sync_before, s.sync_after, s.access_before, s.access_after]))
        .collect();
    for (shadow, _) in &copies {
        list.keep_resource(&shadow.buffer);
    }
    // SAFETY: an open list; the copies are alive (held above).
    unsafe { list.list.buffer_barriers(&barriers) };
    with_state(this, |list, state| {
        for (shadow, _) in &copies {
            state.name_indirect(list, shadow.id(), true);
        }
    });
    crate::indirect::straight::named_group();
    true
}
#[cfg(not(windows))]
fn name_buffers(_: This, _: &[enhanced::Scoped]) -> bool {
    true
}

/// `VICTORY_CLAMP_RANGE`: the title buffers `scoped` names, which no single host copy covers,
/// are noted by address range as made visible (or no longer visible, for a barrier that names no
/// indirect read) to the executions that read records in them; the global barrier made beside
/// publishes the writes ([`global_indirect`]).
#[cfg(windows)]
fn name_ranges(this: This, scoped: &[enhanced::Scoped]) {
    with_state(this, |list, state| {
        for s in scoped {
            let resource = s.resource as usize as This;
            if let Some((data, size)) = crate::resource::buffer_bytes(resource) {
                let from = data as u64;
                state.name_range(list, from, from.saturating_add(size), s.names_indirect());
            }
        }
    });
}
#[cfg(not(windows))]
fn name_ranges(_: This, _: &[enhanced::Scoped]) {}

/// `VICTORY_CLAMP_GONE`: a title barrier that names indirect reads and is no
/// buffer barrier we could make (a global group, or a buffer not told) is made
/// one global barrier that publishes earlier writes to the front end, which
/// the global unordered-access barrier does not. The reads of any copy the
/// title ever named for them go on that word ([`crate::draw::State`]).
#[cfg(windows)]
fn global_indirect(this: This) {
    if let Some(list) = host_list(this) {
        // SAFETY: an open list.
        unsafe { list.list.global_indirect_barrier() };
        crate::indirect::straight::global_extra();
    }
}
#[cfg(not(windows))]
fn global_indirect(_: This) {}

/// Whether the groups `(count, groups)` need the wait for every earlier
/// shader write: read where the title calls (the barriers they point to are
/// the title's to change afterwards).
pub(crate) fn groups_wait(count: u32, groups: *const u8) -> bool {
    static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let full = *FULL.get_or_init(|| std::env::var("VICTORY_BARRIERS").is_ok_and(|v| v == "full"));
    // SAFETY: the title passes `count` groups with their barriers.
    #[cfg(feature = "diagnostics")]
    unsafe {
        enhanced::note_shapes(count, groups)
    };
    // SAFETY: as above.
    let wait = full || unsafe { enhanced::wait_needed(count, groups) };
    #[cfg(feature = "diagnostics")]
    if count > 0 && !wait {
        crate::copystat::add(crate::copystat::C::WaitsSkippedAccess, 1);
    }
    // Which shapes the call waits for alone (counted with the switch on or
    // off: with it on they are the calls it just left out).
    #[cfg(feature = "diagnostics")]
    if count > 0
        // SAFETY: as above.
        && let Some(class) = unsafe { enhanced::shape_waiting(count, groups) }
    {
        use crate::copystat::C;
        crate::copystat::add(
            match class {
                0 => C::WaitsShapeRtRt,
                1 => C::WaitsShapeRtUav,
                _ => C::WaitsShapeManyTextures,
            },
            1,
        );
    }
    wait
}

/// The bit of the word a call's groups are kept in ([`groups_past`]) that
/// says the open batch of clamps may live past them.
pub(crate) const PAST: u64 = 4;

/// Whether the call's groups leave an open batch of argument clamps alone
/// ([`State::synced`] is not called for them): read where the title calls.
/// Two switches, off by default, live with `VICTORY_AB` (safe to flip while
/// the title runs: each call decides for itself, and what was recorded
/// stays valid):
///
/// - `VICTORY_BATCH_PAST_WAITS`: groups that need no wait for shader writes
///   (`wait` false). Dispatches that wrote arguments are made visible by a
///   wait, so a group with none publishes no buffer write. Fewer clamp
///   passes (a pass is a wait, a state change and a dispatch on the card).
/// - `VICTORY_BATCH_PAST_TEXTURES`: groups of textures only, which wait.
///   They name no buffer, so they do not publish one; if the title orders
///   dispatch writes to arguments by such a group alone, a batch from
///   before them is read stale.
///
/// Measured before (2026-11-27, clampab2, 30 pairs, all three classes
/// together): 130 to 94.5 clamp passes a frame, -0.15 ms median.
pub(crate) fn groups_past(count: u32, groups: *const u8, wait: bool) -> bool {
    if count == 0 {
        return false;
    }
    if !wait && crate::toggled_off!("VICTORY_BATCH_PAST_WAITS") {
        return true;
    }
    // SAFETY: the title passes `count` groups.
    crate::toggled_off!("VICTORY_BATCH_PAST_TEXTURES") && unsafe { enhanced::textures_only(count, groups) }
}

/// The enhanced barriers of a title list, once read: `wait`, whether they
/// need the wait for every earlier shader write, and `past`, whether an
/// open batch of argument clamps survives them ([`groups_past`]).
pub(crate) fn barrier_groups_waited(this: This, count: u32, wait: bool, past: bool) {
    groups_waited(this, count, wait, past);
    groups_ordered(this, count);
}

/// What [`barrier_groups_waited`] records, for a caller that records more for the same call.
fn groups_waited(this: This, count: u32, wait: bool, past: bool) {
    // Diagnostics: counted, and left out under `VICTORY_BARRIER_TEST=groups`.
    #[cfg(all(windows, feature = "diagnostics"))]
    if count > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
        if crate::copystat::barrier_test() & 1 != 0 {
            return;
        }
    }
    #[cfg(windows)]
    if count > 0
        && let Some(list) = host_list(this)
    {
        // As before the groups were read: the batch of clamps ends where
        // the title waits (unless `past`).
        if !past {
            with_state(this, |_, state| state.synced());
        }
        if wait {
            record_shader_wait(list);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, count, wait);
}

/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and
/// 64 bits: done when the list has run, as the GPU would. Flag 1 writes the
/// GPU timestamp instead (64-bit form), flag 2 the system timestamp.
extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    defer_write(this, address, Written::Value(u64::from(value)), 4);
    value_written(this, address, u64::from(value));
}
extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    defer_write(this, address, what, 8);
    if let Written::Value(value) = what {
        value_written(this, address, value);
    }
}

/// The title wrote a value at the bottom of the pipe (not a timestamp, not
/// a query result): listed (diagnostics), and with `VICTORY_CUT_WRITES=1`
/// the host list is cut right behind it, so that the value is stored when
/// the card has run the list up to there, as on the console, and not when
/// the whole list has run. Lists of other queues wait for these values
/// (the title: the compute list that builds the depth pyramid
/// waits for one, and the meshlet culling of the same frame reads that
/// pyramid). Off by default: every such write then ends a host list, and
/// each part is a submission of its own.
fn value_written(this: This, address: u64, value: u64) {
    #[cfg(windows)]
    {
        if address == 0 || this.is_null() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        crate::announce::value_stored(address as usize, 8);
        #[cfg(not(feature = "diagnostics"))]
        let _ = value;
        #[cfg(feature = "diagnostics")]
        if let Some(host) = host_list(this) {
            crate::capture::op(std::ptr::from_ref(host) as usize, || {
                format!("WRITE VALUE at {address:#x} value {value:#x}")
            });
        }
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CUT_WRITES").is_some_and(|v| v == "1"))
            || !crate::queue::cuts()
        {
            return;
        }
        let _ = host_list(this);
        // SAFETY: the title passes one of our lists; a list is recorded by one thread at a time
        // and is not submitted while it records.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(current) = list.host.as_ref() else {
            return;
        };
        let Some(fresh) = fresh_list(current.engine) else {
            return;
        };
        current.close();
        if let Some(done) = list.host.replace(fresh) {
            // The part so far keeps its waits; nothing stands before the
            // next one but this part itself.
            let waits = std::mem::take(&mut list.gate);
            list.earlier.push(Part { waits, host: done });
            held(1);
        }
        if let Some(host) = list.host.as_ref()
            && let Some(s) = list.state.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            s.replay(host);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, address, value);
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    #[cfg(windows)]
    if let Some(list) = host_list(this) {
        list.defer_write(address as *mut u8, what, bytes);
        return;
    }
    let _ = this;
    // Without a host GPU nothing runs later: write now.
    what.write(address as *mut u8, bytes);
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96
/// (59 as on PC, then console ones), then versions 1-6 (6 + 1 + 1 + 11 + 3
/// + 13): 140 slots.
const METHODS: [(usize, *const ()); 52] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),      // 0x38
    (8, list_type as *const ()),                  // 0x40
    (9, close as *const ()),                      // 0x48
    (10, reset as *const ()),                     // 0x50
    (12, state::draw as *const ()),               // 0x60 instanced
    (13, state::draw_indexed as *const ()),       // 0x68 indexed
    (14, state::dispatch as *const ()),           // 0x70
    (15, copy_buffer_region as *const ()),        // 0x78
    (16, copy_texture_region as *const ()),       // 0x80
    (17, copy_resource as *const ()),             // 0x88
    (19, resolve as *const ()),                   // 0x98
    (20, state::topology as *const ()),           // 0xa0
    (21, state::viewports as *const ()),          // 0xa8
    (22, state::scissors as *const ()),           // 0xb0
    (23, state::blend_factor as *const ()),       // 0xb8
    (24, state::stencil_ref as *const ()),        // 0xc0
    (25, set_pipeline as *const ()),              // 0xc8
    (26, barrier as *const ()),                   // 0xd0
    (32, state::heaps as *const ()),              // 0x100
    (33, ignored_state as *const ()),             // 0x108 compute root signature
    (34, ignored_state as *const ()),             // 0x110 graphics root signature
    (35, state::compute_table as *const ()),      // 0x118
    (36, state::graphics_table as *const ()),     // 0x120
    (37, state::compute_constant as *const ()),   // 0x128
    (38, state::graphics_constant as *const ()),  // 0x130
    (39, state::compute_constants as *const ()),  // 0x138
    (40, state::graphics_constants as *const ()), // 0x140
    (41, state::compute_view as *const ()),       // 0x148 CBV
    (42, state::graphics_view as *const ()),      // 0x150 CBV
    (43, state::compute_view as *const ()),       // 0x158 SRV
    (44, state::graphics_view as *const ()),      // 0x160 SRV
    (45, state::compute_view as *const ()),       // 0x168 UAV
    (46, state::graphics_view as *const ()),      // 0x170 UAV
    (47, state::index_buffer as *const ()),       // 0x178
    (48, state::vertex_buffers as *const ()),     // 0x180
    (50, state::targets as *const ()),            // 0x190
    (51, clear_dsv as *const ()),                 // 0x198
    (52, clear_rtv as *const ()),                 // 0x1a0
    (59, execute_indirect as *const ()),          // 0x1d8 indirect
    (60, copy_memory as *const ()),               // 0x1e0
    (68, state::depth_bounds as *const ()),       // 0x220 depth bounds
    (69, write32 as *const ()),                   // 0x228
    (70, write64 as *const ()),                   // 0x230
    (71, wait_value as *const ()),                // 0x238, 32 bits
    (72, wait_value64 as *const ()),              // 0x240, 64 bits
    (73, ignored_state as *const ()),             // 0x248 pixel shader depth order
    (83, copy_texture_region_x as *const ()),     // 0x298
    (84, copy_resource_x as *const ()),           // 0x2a0
    (124, shading_rate as *const ()),             // 0x3e0 shading rate
    (127, state::dispatch_mesh as *const ()),     // 0x3f8 mesh dispatch
];
/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, query_mark as *const ()),             // 0xe0 BeginQuery
    (29, query_mark as *const ()),             // 0xe8 EndQuery
    (30, resolve_queries as *const ()),        // 0xf0
    (78, dispatch_x as *const ()),             // 0x270
    (98, state::dispatch_mesh_x as *const ()), // 0x310
    (99, driver_hint as *const ()),            // 0x318
    // Pipeline syncs at the top and bottom of the pipe, 0x408 and 0x410.
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, reset_x as *const ()), // 0x448
];

/// Newer titles' lists have two more methods in the console part of the
/// base list, after the clears (0x198/0x1a0 as before) and before
/// ExecuteIndirect, which moved from 0x1d8 to 0x1e8: every slot from 0x1d8
/// on is two later (taken here as starting exactly at 0x1d8). Inferred from
/// The title's call shapes: ExecuteIndirect 0x1e8, bottom-of-pipe
/// writes 0x238/0x240, waits 0x248/0x250, depth bounds 0x230, shading rate
/// 0x3f0/0x400, syncs 0x418/0x420, ResetX 0x458 (asserts on failure).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

/// Methods only newer titles' lists have. 0x490: the enhanced barrier
/// `(group count, groups)`, with 16-byte groups `(type, count, barriers)`
/// and 40-byte buffer barriers (the title builds them). 0x470 `(u64)`,
/// called from the title's state flush with its result unused.
/// shortcut: 0x470's purpose is unknown; ignored until a title shows it
/// matters.
const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, ignored_state as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

/// Every slot up to the limit exists and logs, for the methods newer
/// titles add.
static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));
/// Of lists whose calls are written down.
#[cfg(windows)]
static THIN_FUNCTIONS: Table<160> = Table(thin::table(false));
#[cfg(windows)]
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin::table(true));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    #[test]
    fn readback_subresources_respect_plane_and_array_extent() {
        // The first plane is valid without a feature query; additional
        // planes need the actual host format's plane count.
        assert!(subresource_exists(5, 2, 3, || panic!("first plane")));
        assert!(subresource_exists(11, 2, 3, || Some(2)));
        assert!(!subresource_exists(12, 2, 3, || Some(2)));
        assert!(!subresource_exists(6, 2, 3, || None));
        assert!(!subresource_exists(u32::MAX, 2, 3, || Some(2)));
        assert!(!subresource_exists(0, 3, 0, || panic!("no slices")));
    }

    #[test]
    fn every_inline_command_falls_back_to_the_table() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        let hr = create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list);
        assert_eq!(hr, S_OK);
        // What the title's inline draw checks: put < draw limit.
        // SAFETY: the list is 0x560 bytes.
        let (put, draw_limit, api_limit) = unsafe {
            let at = |o: usize| list.cast::<u8>().add(o).cast::<u64>().read();
            (at(0x18), at(0x28), at(0x30))
        };
        assert!(put >= draw_limit && put >= api_limit);
        // The console's ID3D12GraphicsCommandList6, as the title asks.
        let mut same = null;
        assert_eq!(list_query(list, &LIST_IIDS[7], &mut same), S_OK);
        assert_eq!(same, list);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x10)(list), 1);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x40)(list), 0);
        assert_eq!(
            slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list),
            S_OK
        );
        // List-owned upload memory: aligned, writable, gone at reset.
        let p = allocate_upload(list, 40, 0x100);
        assert!(!p.is_null() && (p as usize).is_multiple_of(0x100));
        // SAFETY: 40 bytes were handed out.
        unsafe { p.write_bytes(0xab, 40) };
        assert!(allocate_upload(list, 8, 0x30).is_null(), "not a power of two");
        assert_eq!(reset(list, allocator, null), S_OK);
        // SAFETY: the list is ours.
        assert!(unsafe { &(*list.cast::<List>()).uploads }.lock().unwrap().is_empty());
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    /// A title list holds a host list only from its first command to its
    /// submission: not while it is made, closed and submitted, or reset.
    #[cfg(windows)]
    #[test]
    fn a_title_list_takes_a_host_list_at_its_first_command() {
        if crate::host::host().is_none() || !lazy() {
            return;
        }
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        let mut list = null;
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list), S_OK);
        let holds = |l: This| held_host(l).is_some();
        assert!(!holds(list), "made without one");
        assert!(host_list(list).is_some(), "its first command takes one");
        assert_eq!(close(list), S_OK);
        let (taken, order) = detach(&[list]);
        assert_eq!((taken.len(), order), (1, vec![0]));
        assert!(!holds(list), "the submission took it");
        assert!(host_list(list).is_none(), "a closed list takes none");
        assert_eq!(reset(list, allocator, null), S_OK);
        assert!(!holds(list), "its reset takes none");
        assert!(host_list(list).is_some(), "its next first command takes one");
        drop(taken);
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    /// An offset near `u64::MAX` must not overflow and write outside the
    /// query destination buffer.
    #[test]
    fn a_resolve_of_queries_needs_an_aligned_offset_that_fits() {
        assert_eq!(resolve_queries_end(16, 2, 8, 32), Some(32));
        assert_eq!(resolve_queries_end(8, 2, 8, 32), Some(24));
        assert_eq!(resolve_queries_end(4, 1, 8, 64), None, "misaligned");
        assert_eq!(resolve_queries_end(0, 5, 8, 32), None, "past the end");
        assert_eq!(resolve_queries_end(u64::MAX - 7, 2, 8, u64::MAX), None, "overflow");
        assert_eq!(resolve_queries_end(0, u32::MAX, u64::MAX, u64::MAX), None, "product overflow");
    }

    #[test]
    fn resolve_queries_rejects_overflowing_offset() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        assert_eq!(
            create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list),
            S_OK
        );
        let buffer = crate::resource::test_buffer(64);
        // Used to overflow `offset + count * 8` (panic in debug, wrap in release).
        resolve_queries(list, null, 0, 0, 2, buffer, u64::MAX - 8);
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        for object in [buffer, list, allocator] {
            assert_eq!(release(object), 0);
        }
    }

    #[test]
    fn a_clear_of_neither_plane_is_dropped() {
        assert_eq!(dsv_clear_flags(0), None);
        assert_eq!(dsv_clear_flags(4), None);
        assert_eq!(dsv_clear_flags(1), Some(1));
        assert_eq!(dsv_clear_flags(2), Some(2));
        assert_eq!(dsv_clear_flags(3 | 4), Some(3));
    }

    #[test]
    fn indirect_buffer_address_checks_alignment_width_and_overflow() {
        assert_eq!(indirect_buffer_address(0x1000, 64, 16, 32), Some(0x1010));
        assert_eq!(indirect_buffer_address(0x1000, 64, 32, 32), Some(0x1020));
        assert_eq!(indirect_buffer_address(0x1000, 64, 0, 0), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, 2, 16), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, 48, 32), None);
        assert_eq!(indirect_buffer_address(u64::MAX - 8, 64, 16, 16), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, u64::MAX, 4), None);
    }

    #[test]
    fn indirect_records_hold_their_argument_and_the_last_needs_no_padding() {
        let draw = [[0, 0, 0, 0]];
        assert_eq!(indirect_record_bytes(&draw, 16, 4), Some(64));
        assert_eq!(indirect_record_bytes(&draw, 32, 4), Some(3 * 32 + 16));
        assert_eq!(indirect_record_bytes(&draw, 12, 4), None, "stride under the argument");
        assert_eq!(indirect_record_bytes(&draw, 18, 4), None, "stride not a multiple of 4");
        assert_eq!(indirect_record_bytes(&draw, 16, 0), None);
        assert_eq!(indirect_record_bytes(&[[2, 0, 0, 0]], 12, 3), Some(36));
        assert_eq!(indirect_record_bytes(&[[9, 0, 0, 0]], 16, 3), None, "unsupported argument");
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0], [2, 0, 0, 0]], 16, 3), None, "two arguments");
        assert_eq!(indirect_record_bytes(&draw, u32::MAX - 3, u32::MAX), Some(u64::from(u32::MAX - 3) * u64::from(u32::MAX - 1) + 16));
    }

    #[test]
    fn a_resolve_extent_is_the_size_of_the_mip_the_subresource_names() {
        // 1920x1080 with 4 mips: subresources 0..4 are one slice, 4..8 the next.
        assert_eq!(resolve_extent(1920, 1080, 4, 0), Some([1920, 1080]));
        assert_eq!(resolve_extent(1920, 1080, 4, 2), Some([480, 270]));
        assert_eq!(resolve_extent(1920, 1080, 4, 6), Some([480, 270]));
        assert_eq!(resolve_extent(1920, 1080, 1, 5), Some([1920, 1080]));
        // A second plane (stencil) of 4 mips and 2 slices starts at 8: the index is still mip + n * mips.
        assert_eq!(resolve_extent(1920, 1080, 4, 8 + 2), Some([480, 270]));
        assert_eq!(resolve_extent(1920, 1080, 4, 8 + 4 + 3), Some([240, 135]));
        // A mip chain that reaches 1 stays at 1.
        assert_eq!(resolve_extent(4, 2, 3, 2), Some([1, 1]));
        assert_eq!(resolve_extent(1920, 1080, 0, 0), None);
        assert_eq!(resolve_extent(u64::MAX, 1080, 1, 0), None);
    }

    #[test]
    fn idle_list_budget_scales_with_ram_and_pressure() {
        assert_eq!(idle_list_budget(false, false, false, false), (512, 256 << 20));
        assert_eq!(idle_list_budget(true, false, false, false), (128, 64 << 20));
        assert_eq!(idle_list_budget(false, true, false, false), (128, 16 << 20));
        assert_eq!(idle_list_budget(true, true, false, false), (128, 16 << 20));
        assert_eq!(idle_list_budget(false, false, true, false), (32, 0));
        assert_eq!(idle_list_budget(true, true, true, false), (32, 0));
        // with VICTORY_POOL_CRITICAL_KEEP the pressure budget replaces the cut to 32
        assert_eq!(idle_list_budget(false, false, true, true), (128, 16 << 20));
        assert_eq!(idle_list_budget(true, false, true, true), (128, 16 << 20));
        assert_eq!(idle_list_budget(false, true, true, true), (128, 16 << 20));
        assert_eq!(idle_list_budget(true, true, true, true), (128, 16 << 20));
    }
}
