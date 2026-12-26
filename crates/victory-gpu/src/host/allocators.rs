//! Command allocators shared by host lists.
//!
//! Every host list and prelude had an allocator of its own, from when it was
//! made: some 1,000 of them, idle ones and the open, empty ones the title's
//! next recordings take included. The driver keeps 0.7 MB for each at the
//! least, and an allocator keeps what its largest recording took, so with
//! lists taken from a stack every one of them grew to the size of a large
//! list (run ntm2: 5.4 GB of private bytes grown while lists were made,
//! 3.3 GB of it in memory). Now a list has an allocator only from its first
//! command to the end of its run on the card, and up to [`per`] recordings
//! lie one after another in the same one, as D3D12 allows: one of them open
//! at a time, the allocator reset when the card is done with all of them.
//! A probe (1,000 lists of 20 dispatches, RTX 4070 SUPER): 1,082 MB private
//! with an allocator each, 402 with 40 lists in one, and recording them
//! took 4.7 ms in place of 12.6, as their memory is not cold.
//!
//! No bytes of the title's pass through here.
//!
//! `VICTORY_LISTS_PER_ALLOCATOR` (16, read once): 1 is an allocator for each
//! recording.

use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Result;

/// An allocator, and how many recordings were put into it since its reset.
/// The pool holds one reference, each recording that lies in it another,
/// until the card is done with it ([`Pooled::recycle`]).
struct Shared {
    allocator: ID3D12CommandAllocator,
    recordings: AtomicU64,
    last_closed: AtomicU64,
    recording_thread: AtomicU64,
}

/// Allocators no list is recording into: with room for more recordings, and
/// full, oldest first.
struct Pool {
    open: Vec<Arc<Shared>>,
    full: VecDeque<Arc<Shared>>,
}

static DIRECT: Mutex<Pool> = Mutex::new(Pool { open: Vec::new(), full: VecDeque::new() });
static COMPUTE: Mutex<Pool> = Mutex::new(Pool { open: Vec::new(), full: VecDeque::new() });

/// Allocators made, for the diagnostics' memory line.
static MADE: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicU64 = AtomicU64::new(0);
// Affinity admission counts, not memory reclaimed. Updated only with the
// experimental hint enabled, outside the pool lock.
static AFFINITY_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(super) fn affinity_counts() -> [u64; 4] {
    AFFINITY_COUNTS.each_ref().map(|count| count.load(Relaxed))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn made() -> u64 {
    MADE.load(Relaxed)
}

fn pool_of(kind: D3D12_COMMAND_LIST_TYPE) -> &'static Mutex<Pool> {
    if kind == D3D12_COMMAND_LIST_TYPE_COMPUTE { &COMPUTE } else { &DIRECT }
}

fn per() -> u64 {
    static PER: OnceLock<u64> = OnceLock::new();
    *PER.get_or_init(|| {
        std::env::var("VICTORY_LISTS_PER_ALLOCATOR").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(16).max(1)
    })
}

/// Prefer an open allocator last taken by this recording thread, without
/// changing open/full priority or the lifetime of any recording. Default off.
fn thread_affinity() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ALLOCATOR_THREAD_AFFINITY").is_some_and(|v| v == "1"))
}

fn recording_thread() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        // Never reuse a token, even after a recording thread exits. Zero
        // disables affinity if the counter is ever exhausted.
        static ID: u64 = NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).unwrap_or(0);
    }
    ID.with(|id| *id)
}

const AFFINITY_LOOKBACK: usize = 8;

fn take_open<T>(open: &mut Vec<T>, thread: u64, owner: impl Fn(&T) -> u64) -> Option<T> {
    if thread != 0
        && let Some(back) = open.iter().rev().take(AFFINITY_LOOKBACK).position(|entry| owner(entry) == thread)
    {
        // Keep the relative order of all other entries for the original
        // LIFO fallback, including if the next recording changes thread.
        return Some(open.remove(open.len() - 1 - back));
    }
    open.pop()
}

/// `VICTORY_ALLOCATOR_IDLE_TRIM` (on since 10/12; `=0` turns it off, read once):
/// give back cold allocators with no recordings held by any list. Keep 32 idle
/// per engine normally (LARP #3632), eight under host memory pressure. The
/// driver may retain their memory; count objects, not an assumed number of
/// reclaimed bytes. The RAM audit of floor-ctl2-1210 showed 52 idle of 116 made
/// at the end of a run (the floor is 32 a pool), an allocator keeping what its
/// largest recording took; one cold 30 s is not taken by a recording, and a new
/// one is made by the thread that finds the pool dry, as it always was.
fn trim_on() -> bool {
    // (Not `crate::toggled!`: this file's `Result` is the windows crate's.)
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ALLOCATOR_IDLE_TRIM").is_none_or(|v| v != "0"))
}

/// `VICTORY_ALLOCATOR_NEWEST_FIRST` (on since 10/12; `=0` is the old order, read
/// once): of the full allocators whose recordings have all run, take the one
/// that filled last, not the one that filled first. The oldest first order
/// cycles through every allocator that exists, so each stays warm, grows to
/// the size of the largest recording it ever took and is never cold for the
/// 30 s [`trim_idle`] waits (the RAM audit of floor-ctl2-1210: 52 idle of 116
/// made, 0 trimmed). Newest first keeps the demand on the allocators the peak
/// number of recordings in flight needs and leaves the rest at the front of
/// the queue, where they go cold and the trim finds them. Same reset, same
/// rule for which may be reused (strong count 1); the scan is over the
/// allocators still on the card, a few dozen, under the pool lock as before.
fn newest_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ALLOCATOR_NEWEST_FIRST").is_none_or(|v| v != "0"))
}

/// The index in `full` (oldest first) of the allocator to reuse: the first
/// (or with `newest`, the last) that `idle` calls free.
fn full_pick<T>(full: &VecDeque<T>, idle: impl Fn(&T) -> bool, newest: bool) -> Option<usize> {
    if newest { full.iter().rposition(idle) } else { full.iter().position(idle) }
}

fn cold_idle<T>(entry: &Arc<T>, now: u64, closed: impl FnOnce(&T) -> u64) -> bool {
    Arc::strong_count(entry) == 1 && now.saturating_sub(closed(entry)) >= 30_000
}

/// The pool lock excludes a new recording taking these entries. The only
/// other owners are closed recordings, released by recycle after their
/// last use. Drop the exclusively held entries outside the lock.
pub(super) fn trim_idle(pressured: bool) {
    if !trim_on() {
        return;
    }
    let now = super::coarse_ms();
    let keep = if pressured { 8 } else { 32 };
    for pool in [&DIRECT, &COMPUTE] {
        let gone = {
            let mut p = super::lock(pool);
            let mut idle = p.open.iter().chain(p.full.iter()).filter(|s| Arc::strong_count(s) == 1).count();
            let mut gone = Vec::new();
            let cold = |s: &Arc<Shared>| cold_idle(s, now, |s| s.last_closed.load(Relaxed));
            for i in (0..p.full.len()).rev() {
                if idle <= keep { break; }
                if cold(&p.full[i]) && let Some(s) = p.full.remove(i) {
                    gone.push(s);
                    idle -= 1;
                }
            }
            for i in (0..p.open.len()).rev() {
                if idle <= keep { break; }
                if cold(&p.open[i]) {
                    gone.push(p.open.remove(i));
                    idle -= 1;
                }
            }
            gone
        };
        TRIMMED.fetch_add(gone.len() as u64, Relaxed);
        let _call = crate::freeze::call("release of idle command allocators", 0);
        drop(gone);
    }
}

/// Pool counts, not driver memory. A pooled entry with another owner is
/// still referenced by a recorded list; recordings currently open are
/// outside the pool and are not included in these two counts.
pub(super) fn memory_counts() -> [u64; 4] {
    let mut counts = [MADE.load(Relaxed), TRIMMED.load(Relaxed), 0, 0];
    for pool in [&DIRECT, &COMPUTE] {
        let p = super::lock(pool);
        for s in p.open.iter().chain(p.full.iter()) {
            counts[if Arc::strong_count(s) == 1 { 2 } else { 3 }] += 1;
        }
    }
    counts
}

/// An allocator nothing is being recorded into, for one list to record into.
fn take(device: &ID3D12Device, kind: D3D12_COMMAND_LIST_TYPE) -> Result<Arc<Shared>> {
    let affinity = thread_affinity();
    let thread = if affinity { recording_thread() } else { 0 };
    let (found, hint) = {
        let mut pool = super::lock(pool_of(kind));
        // The one last recorded into, its memory is warm. Else one of the
        // full ones whose recordings have all run (they run in the order
        // they were filled, but for lists the title keeps).
        let top = if affinity { pool.open.last().map(Arc::as_ptr) } else { None };
        match take_open(&mut pool.open, thread, |s| s.recording_thread.load(Relaxed)) {
            Some(shared) => {
                let same = affinity && thread != 0 && shared.recording_thread.load(Relaxed) == thread;
                let displaced = same && top.is_some_and(|p| p != Arc::as_ptr(&shared));
                (Some(shared), [1, u64::from(same), u64::from(displaced), 0])
            }
            None => {
                let at = full_pick(&pool.full, |s| Arc::strong_count(s) == 1, newest_first());
                let full = at.and_then(|at| pool.full.remove(at));
                let reused = u64::from(full.is_some());
                (full, [0, 0, 0, reused])
            }
        }
    };
    if affinity {
        for (counter, n) in AFFINITY_COUNTS.iter().zip(hint) {
            if n != 0 { counter.fetch_add(n, Relaxed); }
        }
    }
    if let Some(mut shared) = found {
        // Nothing else holds a place in it (`get_mut` sees what the last
        // holder did before it let go): what was recorded into it has run.
        if let Some(own) = Arc::get_mut(&mut shared)
            && *own.recordings.get_mut() > 0
        {
            let _call = crate::freeze::call("reset of a command allocator", 0);
            // SAFETY: no list that has commands in it is open or on the card.
            unsafe { own.allocator.Reset()? };
            *own.recordings.get_mut() = 0;
        }
        if affinity {
            // Stamp the thread taking the recording, not the potentially
            // different thread that closes or recycles its list.
            shared.recording_thread.store(thread, Relaxed);
        }
        return Ok(shared);
    }
    let _call = crate::freeze::call("CreateCommandAllocator", 0);
    // SAFETY: plain object creation.
    let allocator = unsafe { device.CreateCommandAllocator(kind)? };
    MADE.fetch_add(1, Relaxed);
    Ok(Arc::new(Shared {
        allocator,
        recordings: AtomicU64::new(0),
        last_closed: AtomicU64::new(0),
        recording_thread: AtomicU64::new(thread),
    }))
}

/// The list that recorded into it is closed: the next may.
fn give_back(kind: D3D12_COMMAND_LIST_TYPE, shared: Arc<Shared>) {
    let recordings = shared.recordings.fetch_add(1, Relaxed) + 1;
    if trim_on() {
        shared.last_closed.store(super::coarse_ms(), Relaxed);
    }
    let mut pool = super::lock(pool_of(kind));
    if recordings >= per() {
        pool.full.push_back(shared);
    } else {
        pool.open.push(shared);
    }
}

/// A D3D12 list that takes an allocator at its first command. Recorded by
/// one thread at a time (which one may change).
pub(crate) struct Pooled {
    list: ID3D12GraphicsCommandList,
    kind: D3D12_COMMAND_LIST_TYPE,
    /// Whether the list was begun since its last [`Pooled::recycle`], read on
    /// every use.
    begun: AtomicBool,
    /// The allocator of the recording, and whether the list is open (and the
    /// allocator with it out of the pool).
    held: Mutex<(Option<Arc<Shared>>, bool)>,
}

// SAFETY: free-threaded D3D12 objects; what changes is behind the mutex.
unsafe impl Send for Pooled {}
// SAFETY: as above.
unsafe impl Sync for Pooled {}

impl Pooled {
    pub(crate) fn new(device: &ID3D12Device, kind: D3D12_COMMAND_LIST_TYPE) -> Result<Self> {
        let shared = take(device, kind)?;
        let _call = crate::freeze::call("CreateCommandList", 0);
        // SAFETY: plain object creation, with an allocator no list records into.
        let made = unsafe {
            device
                .CreateCommandList(0, kind, &shared.allocator, None)
                .and_then(|list: ID3D12GraphicsCommandList| list.Close().map(|()| list))
        };
        // (Counted as a recording: the list lay open in it.)
        give_back(kind, shared);
        Ok(Self {
            list: made?,
            kind,
            begun: AtomicBool::new(false),
            held: Mutex::new((None, false)),
        })
    }

    /// The D3D12 list: open only after [`Pooled::begin`].
    pub(crate) fn list(&self) -> &ID3D12GraphicsCommandList {
        &self.list
    }

    /// The list, open if it was not begun since its last recycling.
    pub(crate) fn begin(&self) -> &ID3D12GraphicsCommandList {
        if !self.begun.load(Acquire) {
            self.begin_now();
        }
        &self.list
    }

    #[cold]
    fn begin_now(&self) {
        let mut held = super::lock(&self.held);
        if self.begun.load(Relaxed) {
            return;
        }
        // SAFETY: a live list of ours; the device it was made by.
        let begun = unsafe {
            let mut device: Option<ID3D12Device> = None;
            self.list.GetDevice(&mut device).and_then(|()| {
                let device = device.expect("a list's device");
                let shared = take(&device, self.kind)?;
                // A closed list whose last run is over (`recycle`), and an
                // allocator no list records into.
                let _call = crate::freeze::call("reset of a command list", 0);
                self.list.Reset(&shared.allocator, None)?;
                Ok(shared)
            })
        };
        match begun {
            Ok(shared) => *held = (Some(shared), true),
            Err(e) => super::fail(format_args!("a host command list did not reset ({e})")),
        }
        self.begun.store(true, Release);
    }

    /// Closes the list; its allocator goes on to the next.
    pub(crate) fn close(&self) -> Result<()> {
        self.begin();
        let mut held = super::lock(&self.held);
        // SAFETY: an open list of ours.
        let closed = unsafe { self.list.Close() };
        if std::mem::take(&mut held.1)
            && let Some(shared) = held.0.clone()
        {
            give_back(self.kind, shared);
        }
        closed
    }

    /// Only when the card is done with the list: its place in the allocator
    /// is let go, and the next use begins it anew. One still open (never
    /// submitted) is closed first.
    pub(crate) fn recycle(&self) {
        if !self.begun.load(Acquire) {
            return;
        }
        let mut held = super::lock(&self.held);
        if std::mem::take(&mut held.1) {
            // SAFETY: an open list of ours; what went into it goes with it.
            let _ = unsafe { self.list.Close() };
            if let Some(shared) = held.0.clone() {
                give_back(self.kind, shared);
            }
        }
        held.0 = None;
        self.begun.store(false, Release);
    }
}

impl Drop for Pooled {
    /// As [`Pooled::recycle`]: an allocator out of the pool with an open list
    /// goes back.
    fn drop(&mut self) {
        self.recycle();
    }
}

#[cfg(test)]
#[test]
fn cold_allocator_requires_exclusive_pool_ownership_and_idle_age() {
    let s = Arc::new(1000u64);
    assert!(!cold_idle(&s, 30_999, |s| *s));
    let recorded = s.clone();
    assert!(!cold_idle(&s, 100_000, |s| *s));
    drop(recorded);
    assert!(cold_idle(&s, 31_000, |s| *s));
}

#[cfg(test)]
#[test]
fn full_allocators_are_taken_oldest_or_newest_among_the_idle_ones() {
    // oldest first; 1 is still on the card (not idle)
    let full: VecDeque<(u8, bool)> = [(0, true), (1, false), (2, true), (3, false)].into();
    assert_eq!(full_pick(&full, |e| e.1, false), Some(0));
    assert_eq!(full_pick(&full, |e| e.1, true), Some(2));
    let none: VecDeque<(u8, bool)> = [(0, false)].into();
    assert_eq!(full_pick(&none, |e| e.1, true), None);
    assert_eq!(full_pick(&none, |e| e.1, false), None);
}

#[cfg(test)]
#[test]
fn allocator_affinity_prefers_newest_match_and_preserves_other_order() {
    let mut open = vec![(1, 7), (2, 9), (3, 7), (4, 9)];
    assert_eq!(take_open(&mut open, 7, |e| e.1), Some((3, 7)));
    assert_eq!(open, [(1, 7), (2, 9), (4, 9)]);
    assert_eq!(take_open(&mut open, 0, |_| panic!("disabled affinity must not inspect owners")), Some((4, 9)));
    assert_eq!(take_open(&mut open, 42, |e| e.1), Some((2, 9)));
    assert_eq!(take_open(&mut open, 7, |e| e.1), Some((1, 7)));
    assert_eq!(take_open(&mut open, 7, |e| e.1), None);
}

#[cfg(test)]
#[test]
fn allocator_affinity_only_searches_bounded_open_suffix() {
    let mut open: Vec<_> = (0..=AFFINITY_LOOKBACK).collect();
    let looked = std::cell::Cell::new(0);
    assert_eq!(take_open(&mut open, 1, |&entry| {
        looked.set(looked.get() + 1);
        if entry == 0 { 1 } else { 2 }
    }), Some(AFFINITY_LOOKBACK));
    assert_eq!(looked.get(), AFFINITY_LOOKBACK);
    assert_eq!(take_open(&mut open, 1, |&entry| if entry == 0 { 1 } else { 2 }), Some(0));
    assert_eq!(open, (1..AFFINITY_LOOKBACK).collect::<Vec<_>>());
}

#[cfg(test)]
#[test]
fn recording_thread_tokens_are_stable_and_not_reused() {
    let here = recording_thread();
    assert_ne!(here, 0);
    assert_eq!(recording_thread(), here);
    let first = std::thread::spawn(recording_thread).join().unwrap();
    let next = std::thread::spawn(recording_thread).join().unwrap();
    assert_ne!(first, 0);
    assert_ne!(next, 0);
    assert_ne!(here, first);
    assert_ne!(here, next);
    assert_ne!(first, next);
}

/// Qualify the actual allocator/list across exclusive thread handoffs, not
/// just a scheduler model. The child is isolated because these pools are
/// device-global, and a failed GPU wait must not hang the workspace suite.
#[cfg(test)]
#[test]
#[ignore = "isolated D3D12 hardware qualification"]
fn pooled_cross_thread_recording_exact_readback() {
    const CHILD: &str = "VICTORY_TEST_POOLED_MIGRATION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "host::allocators::pooled_cross_thread_recording_exact_readback", "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::piped())
            .spawn().unwrap();
        let start = std::time::Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                use std::io::Read;
                let mut output = String::new();
                child.stdout.take().unwrap().read_to_string(&mut output).unwrap();
                print!("{output}");
                assert!(status.success());
                assert!(output.contains("pooled cross-thread hardware gate: 8 rounds"), "child did not execute fixture");
                return;
            }
            if start.elapsed() > std::time::Duration::from_secs(45) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("pooled recording GPU child timed out");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    use windows::core::Interface;
    let host = super::host().expect("D3D12 host required for the hardware gate");
    const N: usize = 64 * 1024;
    let (upload, input) = host.upload_buffer(N as u64).expect("upload");
    let readback = host.read_back_buffer(N as u64).expect("readback");
    let pooled = Pooled::new(&host.device, D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
    // SAFETY: a test-owned queue, fence and live buffers. GPU completion
    // precedes every reuse of the allocator or the mapped bytes.
    let (queue, fence, data) = unsafe {
        let queue: ID3D12CommandQueue = host.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default()
        }).unwrap();
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let mut data = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut data)).unwrap();
        assert!(!data.is_null());
        (queue, fence, data.cast::<u8>())
    };
    for round in 1..=8u64 {
        // SAFETY: mapped upload of N bytes; previous round's fence completed.
        unsafe { for i in 0..N { input.add(i).write((i * 19 + i / 251 + round as usize * 37) as u8); } }
        let identities = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                let list = pooled.begin();
                // SAFETY: sole recording thread; source GENERIC_READ, destination COPY_DEST.
                unsafe { list.CopyBufferRegion(&readback, 0, &upload, 0, (N / 2) as u64) };
                recording_thread()
            }).join().unwrap();
            let second = scope.spawn(|| {
                // SAFETY: the first recording thread joined; same exclusive open list.
                unsafe { pooled.begin().CopyBufferRegion(&readback, (N / 2) as u64, &upload, (N / 2) as u64, (N / 2) as u64) };
                recording_thread()
            }).join().unwrap();
            let closer = scope.spawn(|| { pooled.close().unwrap(); recording_thread() }).join().unwrap();
            [first, second, closer]
        });
        assert_ne!(identities[0], identities[1]);
        assert_ne!(identities[1], identities[2]);
        // SAFETY: closed list and live resources; wait before reading or recycling.
        unsafe {
            queue.ExecuteCommandLists(&[Some(pooled.list().cast().unwrap())]);
            queue.Signal(&fence, round).unwrap();
            fence.SetEventOnCompletion(round, windows::Win32::Foundation::HANDLE::default()).unwrap();
            assert_ne!(fence.GetCompletedValue(), u64::MAX);
            assert!(fence.GetCompletedValue() >= round);
            assert_eq!(std::slice::from_raw_parts(data, N), std::slice::from_raw_parts(input, N));
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
        pooled.recycle();
    }
    println!("pooled cross-thread hardware gate: 8 rounds, exact {} bytes/round", N);
}
