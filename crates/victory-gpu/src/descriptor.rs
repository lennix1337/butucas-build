//! Descriptor heaps: zeroed memory, with handles that are plain addresses
//! (CPU and GPU alike, as on the console).
//!
//! Descriptor sizes: views 32 bytes and samplers 16, the size of RDNA 2's
//! image and sampler descriptors, so a title that copies descriptors itself
//! moves whole ones. Render target and depth views are ours alone; 128 bytes
//! leaves room for whatever stride a title assumes. The console's own render
//! target stride is 112 (depth 128), and that is what is used: see
//! [`rtv_stride`].
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, DESCRIPTOR_HEAP, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid};
use crate::resource::{Memory, PAGEABLE_IIDS};

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub(crate) mod stage_lifetime;
mod compact;
mod lines;
#[cfg(all(test, windows))]
mod made_bench;
mod seen;

thread_local! {
    /// Set while this thread runs the pass over textures picked by index
    /// (`crate::draw::State::heap_textures`): its waits for the locks below
    /// are counted apart from other threads' ([`LOCK_WAITS`]).
    pub(crate) static IN_TEXTURE_PASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Nanoseconds threads waited for a lock another thread held, since the
/// last 5-second line: the queue of textures picked by index's
/// (`host::TextureQueue`) by the texture pass's thread and by the others
/// (the threads that note slot writes in it), then the table of views'
/// ([`VIEWS`]) likewise. Only waits are counted: a lock taken at once costs
/// nothing here (`try_lock` first).
pub(crate) static LOCK_WAITS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A wait for lock `which` (0: the texture queue's, 1: the views table's)
/// that began at `started` is over: counted in [`LOCK_WAITS`].
pub(crate) fn waited(which: usize, started: std::time::Instant) -> u64 {
    let other = usize::from(!IN_TEXTURE_PASS.get());
    let ns = started.elapsed().as_nanos() as u64;
    LOCK_WAITS[2 * which + other].fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
    ns
}

/// The places that take the lock of the queue of textures picked by index
/// (`host::TextureQueue`), counted apart in [`QUEUE_LOCK`].
pub(crate) mod queue_site {
    /// The pass asks what is known of a slot, or tells what came of it.
    pub(crate) const TELL: usize = 0;
    /// The pass takes the slots due and the queue's counts.
    pub(crate) const DUE: usize = 1;
    /// Slots made due by memory mapped, unmapped or written, by room on
    /// the card again, by levels waiting for it.
    pub(crate) const MADE_DUE: usize = 2;
    /// A slot's record made, copied in or made by a draw or the pass: the
    /// slot queued, kept, or taken out.
    pub(crate) const WRITE: usize = 3;
    /// A draw read the slot through a table: taken out.
    pub(crate) const TABLE: usize = 4;
    /// Slots made stale by a newer view of other memory: taken out.
    pub(crate) const STALE: usize = 5;
    /// Anything else (counts for the lines, the bakes' news).
    pub(crate) const OTHER: usize = 6;
    pub(crate) const COUNT: usize = 7;
}

/// Since the last 5-second line, by [`queue_site`]: the times the texture
/// queue's lock was taken; the nanoseconds threads waited for it; the
/// nanoseconds it was held by the places that hold it for many slots at a
/// time (the slots due, slots made due, stale views); and the times it was
/// not taken because what was asked would have changed nothing
/// (`host::QueueMarks`).
pub(crate) static QUEUE_LOCK: [[std::sync::atomic::AtomicU64; queue_site::COUNT]; 4] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; queue_site::COUNT] }; 4];

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

/// Newer titles (the title) pass the description followed by
/// memory of their own for the descriptors: an address and its size in
/// bytes, or a null address to have the heap allocate (inferred from the
/// title's call sites; older titles pass the plain description).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

#[repr(C)]
pub(crate) struct Heap {
    object: Object,
    desc: HeapDesc,
    /// The first descriptor: in `memory`, or in the title's own memory.
    pub(crate) start: u64,
    memory: Option<Memory>,
    /// Shader-visible view and sampler heaps get a host heap with the same
    /// descriptor order when a draw first uses them (decision 0007, step
    /// 3); slots written before wait in `pending`.
    #[cfg(windows)]
    host: std::sync::OnceLock<Option<host::HostHeap>>,
    #[cfg(windows)]
    pending: std::sync::Mutex<Vec<u32>>,
    /// Changed pages of a placed shader-visible heap. Some titles copy
    /// descriptor records into it as bytes, without a descriptor API call.
    #[cfg(windows)]
    written: Option<crate::watch::Tracked>,
}

pub(crate) fn heap<'a>(this: This) -> &'a Heap {
    // SAFETY: called from descriptor heap methods only.
    unsafe { &*this.cast::<Heap>() }
}

impl Heap {
    /// Whether this is a sampler heap.
    pub(crate) fn samplers(&self) -> bool {
        self.desc.kind == SAMPLERS
    }

    /// The aside job owns a real title heap reference until it finishes
    /// deriving the refresh metadata. Descriptor memory cannot disappear
    /// under the job even if its initiating recording is abandoned.
    #[cfg(windows)]
    pub(crate) fn pin_for_pass(&self) -> HeapPassPin {
        let at = std::ptr::from_ref(self).cast::<Object>();
        object::add_ref(at);
        HeapPassPin(at as usize)
    }

    /// The host heap, made on first use from what the title wrote so far.
    /// Made late because a host view heap the size of the title's
    /// costs over 100 MB of commit, which its boot needs for its page pool.
    #[cfg(windows)]
    pub(crate) fn host(&self) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return h.as_ref();
        }
        if self.desc.flags & SHADER_VISIBLE == 0 || !matches!(self.desc.kind, VIEWS_KIND | SAMPLERS)
        {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // A recorder can take the fast path as soon as the OnceLock is
        // initialized. Publish only after replaying the queued writes.
        self.host
            .get_or_init(|| {
                // Initialization is terminal even on failure. Release the
                // queued writes' allocation instead of retaining it forever.
                let pending = std::mem::take(&mut *pending);
                let step = u64::from(increment(self.desc.kind)?);
                let h = host::HostHeap::new(self.samplers(), self.desc.count)?;
                for i in pending {
                    h.mirror(i, self.start + u64::from(i) * step, false);
                }
                Some(h)
            })
            .as_ref()
    }

    /// The handle of descriptor `index` of this heap.
    #[cfg(windows)]
    pub(crate) fn handle(&self, index: u32) -> Option<u64> {
        let step = u64::from(increment(self.desc.kind)?);
        (index < self.desc.count).then(|| self.start + u64::from(index) * step)
    }

    /// The descriptor index of `handle` in this heap, if it lies in it.
    pub(crate) fn index(&self, handle: u64) -> Option<u32> {
        let step = u64::from(increment(self.desc.kind)?);
        let at = handle.checked_sub(self.start)?;
        let index = at / step;
        (index < u64::from(self.desc.count)).then_some(index as u32)
    }
}

#[cfg(windows)]
pub(crate) struct HeapPassPin(usize);

#[cfg(windows)]
impl HeapPassPin {
    pub(crate) fn address(&self) -> usize { self.0 }
}

#[cfg(windows)]
impl Drop for HeapPassPin {
    fn drop(&mut self) {
        object::release_boxed::<Heap>(self.0 as This);
    }
}

const VIEWS_KIND: u32 = 0;
const SAMPLERS: u32 = 1;
const RTV_KIND: u32 = 2;
const SHADER_VISIBLE: u32 = 1;

/// Shader-visible heaps by address range, for mirroring descriptor writes:
/// start, end, heap.
#[cfg(windows)]
///
/// Held shared while a heap found here is used (by every thread that writes
/// descriptors, and by [`sync_heaps`]), alone only where heaps come and go.
/// Every view the title makes looks here (some 17,000 a frame, from several
/// threads at once), so the lock is the sharded one: a reader takes its own
/// thread's line, not one all threads pass around.
static SHADER_HEAPS: crate::sharded::RwLock<Vec<(u64, u64, usize)>> = crate::sharded::RwLock::new(Vec::new());

/// The title's descriptor heap holding `at`, if one does and the table is free: its first byte and length
/// (`crate::watch::names`, from a thread that writes the flight record out).
#[cfg(windows)]
pub(crate) fn heap_around(at: usize) -> Option<(usize, usize)> {
    let heaps = SHADER_HEAPS.try_read().ok()?;
    let &(start, end, _) = heaps.iter().find(|&&(start, end, _)| (start..end).contains(&(at as u64)))?;
    Some((start as usize, (end - start) as usize))
}

/// Makes the host slot of the structure view at `handle` again (`crate::rt`: its top level was
/// built since the slot was made), if a shader-visible heap holds it.
#[cfg(windows)]
pub(crate) fn remake_structure(publication: crate::rt::SlotPublication) {
    let handle = publication.handle;
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let Some(&(_, _, at)) = heaps.iter().find(|&&(start, end, _)| (start..end).contains(&handle)) else {
        return;
    };
    // SAFETY: registered heaps stay alive until `Heap::drop`, which takes the lock held here.
    let heap = unsafe { &*(at as *const Heap) };
    if let (Some(index), Some(Some(host))) = (heap.index(handle), heap.host.get())
        && index == publication.index && host.id() == publication.heap
    {
        host.remake_structure(publication);
    }
}

/// Makes the host descriptor for what the title wrote at `handle`, if it
/// is in a shader-visible heap. A placed view's explicit create forces its
/// slot to be made again even when the same address and shape were used by
/// an earlier resource. Keeps `SHADER_HEAPS` locked for the duration so
/// `Heap::drop` cannot free the heap concurrently.
#[cfg(windows)]
fn mirror(handle: u64, placed_created: bool) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let Some(&(_, _, at)) = heaps
        .iter()
        .find(|&&(start, end, _)| (start..end).contains(&handle))
    else {
        return;
    };
    // SAFETY: registered heaps stay alive until `Heap::drop`, which takes
    // the `SHADER_HEAPS` lock we hold here.
    let heap = unsafe { &*(at as *const Heap) };
    let Some(index) = heap.index(handle) else {
        return;
    };
    // Renderer port #2: its record is looked at again with the title's own.
    crate::port_descriptors::mark(handle);
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.push(index),
        Some(host) => {
            drop(pending);
            if let Some(host) = host {
                if placed_created {
                    host.remake(index, handle);
                } else {
                    host.mirror(index, handle, false);
                }
            }
        }
    }
}

/// `VICTORY_HEAP_WATCH=1` (off; live with `VICTORY_AB=<s>,VICTORY_HEAP_WATCH`): [`sync_heaps`] reads of a
/// changed page only the records it then looks at, and not a page that holds none of them.
///
/// Where the bytes are: title memory (the heap's records, written by the title), read once into the
/// thread's page buffer and compared with the records last seen. Before, the whole 64 KiB page was
/// copied and the compare looked only at the slots that have host counterparts
/// ([`changed_slots`]: a capped host heap has none for the title's reserved slots), so the rest of the
/// page was a copy nobody read (run memcen3-1203-0631, diagnostics: 16.3 MB read a frame at
/// `descriptor.rs` `read_into` for 146,591 slots, 4.7 MB, looked at). With the switch the read is
/// `[first slot, first slot + count)` and a page with no such slot is not read at all. The bytes that
/// are compared, and what is mirrored, are the same ones; a page that fails to read still fails only
/// for the bytes the compare needs. Nothing is written, no state of the watch changes. The stats line
/// "heap watch" counts what was not read.
#[cfg(windows)]
fn heap_watch() -> bool {
    crate::toggled_off!("VICTORY_HEAP_WATCH")
}

/// `VICTORY_HEAP_WATCH_ASK=1` (off, with `VICTORY_HEAP_WATCH`): [`sync_heaps`] asks the watch only about the
/// heap's slots that have host counterparts (to the end of the 64 KiB page that holds the last), not the
/// reserved slots the title's frame allocator writes for per-draw tables, which nothing here reads.
///
/// Rule 1 and the journal: the pages left out are asked by nobody here, and what any copy or table that
/// reads them needs is asked by its own refresh or by the submission's verify, which note writes in the
/// journal by their own askings; a write found by an asking is in the journal for every reader, and
/// `Tracked::take` keeps its own record of the pages it saw, which the narrower range leaves alone.
/// What moves: a guarded block of the left-out part is re-guarded by the next asking that names it
/// (a refresh, on the lane) and not by this thread's round; the line counts the bytes not asked and the
/// protect and fault counts of the census (`VICTORY_MEM_CENSUS`) show whether that moved work onto the lane.
#[cfg(windows)]
fn heap_watch_ask() -> bool {
    heap_watch() && crate::toggled_off!("VICTORY_HEAP_WATCH_ASK")
}

/// Per frame line of [`heap_watch`]: bytes of the changed pages not read, pages with no host slot not read,
/// bytes of the heaps not asked.
#[cfg(windows)]
static HEAP_WATCH_STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether [`sync_heaps`] is done (`VICTORY_HEAP_SYNC=0`: not).
#[cfg(windows)]
fn sync_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SYNC").is_none_or(|v| v != "0"))
}

/// Whether a submission's [`sync_heaps`] is done by a thread of its own
/// beside the rest of the preparing (`VICTORY_HEAP_SYNC_ASIDE=0`: in front of
/// it, as before).
///
/// It took 13 ms a frame of the submitting thread (session play-1125-0203:
/// 230 changed heap pages and 470,000 slots in 30 submissions). What it makes
/// are the host heap's descriptors, which the card reads: it has to be done
/// before the lists go to the queue, and nothing of the preparing looks at
/// them (what a draw reads through a table it made itself, when recorded).
#[cfg(windows)]
fn sync_aside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sync_on() && std::env::var_os("VICTORY_HEAP_SYNC_ASIDE").is_none_or(|v| v != "0"))
}

/// How long that thread waits for a submission before it makes a round of its
/// own (`VICTORY_HEAP_SYNC_EARLY=<ms>`, 4 if not given; `0`: none). The title
/// copies its records while it records, and the first submission of a frame
/// found all of them: 8 ms waited for (run cpu-2). A round made meanwhile
/// leaves it those written since.
#[cfg(windows)]
fn sync_early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = std::env::var("VICTORY_HEAP_SYNC_EARLY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4u64);
        (ms > 0).then(|| std::time::Duration::from_millis(ms))
    })
}

/// The thread's work: rounds asked for, rounds done.
#[cfg(windows)]
static SYNC_ROUNDS: (std::sync::Mutex<(u64, u64)>, std::sync::Condvar) = (std::sync::Mutex::new((0, 0)), std::sync::Condvar::new());

/// [`sync_heaps`], begun; done when it is dropped (with [`sync_aside`]), or
/// when this returns.
#[cfg(windows)]
pub(crate) struct SyncedHeaps(Option<u64>);

#[cfg(windows)]
pub(crate) fn begin_sync_heaps() -> SyncedHeaps {
    if !sync_aside() {
        sync_heaps();
        return SyncedHeaps(None);
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    static THREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    STARTED.call_once(|| {
        let made = std::thread::Builder::new().name("victory-heap-sync".into()).spawn(|| {
            crate::cores::keep_on_fast_cores("victory-heap-sync");
            // (The submitting thread waits for its rounds.)
            let mut priority = crate::cores::Priority::new();
            let rounds = || SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
            /// A round is over, however it ends.
            struct Over;
            impl Drop for Over {
                fn drop(&mut self) {
                    round_over(&SYNC_ROUNDS.0, &ROUNDS_FENCE);
                    SYNC_ROUNDS.1.notify_all();
                }
            }
            // Between the rounds asked for, while submissions come.
            let mut last = std::time::Instant::now();
            loop {
                let mut r = rounds();
                let mut asked = r.0 != r.1;
                while !asked {
                    let Some(every) = sync_early().filter(|_| last.elapsed().as_millis() < 500) else {
                        r = SYNC_ROUNDS.1.wait(r).unwrap_or_else(|e| e.into_inner());
                        asked = r.0 != r.1;
                        continue;
                    };
                    // With `VICTORY_HEAP_SYNC_EARLY_BACKOFF` (off, live): after a
                    // round that found nothing to do, the next early round waits
                    // four times as long (every round is a pass of the heap's
                    // changed pages and a wake of this thread, 250 a second while
                    // submissions come; the thread is 2.6 s of 18 s in profile
                    // f-prof-1129-1107). A round asked for by a submission is
                    // never delayed, and one that finds work puts the pace back.
                    let every = if crate::toggled_off!("VICTORY_HEAP_SYNC_EARLY_BACKOFF")
                        && LAST_ROUND_WORK.load(std::sync::atomic::Ordering::Relaxed) == 0
                    {
                        every * 4
                    } else {
                        every
                    };
                    let (back, over) = SYNC_ROUNDS.1.wait_timeout(r, every).unwrap_or_else(|e| e.into_inner());
                    r = back;
                    asked = r.0 != r.1;
                    if over.timed_out() {
                        break;
                    }
                }
                drop(r);
                priority.keep();
                let _over = asked.then(|| {
                    last = std::time::Instant::now();
                    Over
                });
                let _round =
                    crate::timeline::span(if asked { "the heaps' records, for a submission" } else { "the heaps' records, early" });
                let _ = std::panic::catch_unwind(sync_heaps);
            }
        });
        THREAD.store(made.is_ok(), std::sync::atomic::Ordering::Release);
    });
    if !THREAD.load(std::sync::atomic::Ordering::Acquire) {
        sync_heaps();
        return SyncedHeaps(None);
    }
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    rounds.0 += 1;
    let mine = rounds.0;
    drop(rounds);
    SYNC_ROUNDS.1.notify_all();
    SyncedHeaps(Some(mine))
}

/// Renderer port #7 (`crate::port_journal`, from renderer patch #4): [`begin_sync_heaps`] for a
/// submission that needs round `mark` (one that began after what it waits
/// for was written, `crate::port_journal::round_after`): asked for if it has not
/// been. 0: as [`begin_sync_heaps`].
#[cfg(windows)]
pub(crate) fn begin_sync_heaps_after(mark: u64) -> SyncedHeaps {
    if mark == 0 || !sync_aside() {
        return begin_sync_heaps();
    }
    // (The thread is started by the first `begin_sync_heaps`.)
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        drop(rounds);
        return begin_sync_heaps();
    }
    let asked = rounds.0 < mark;
    rounds.0 = rounds.0.max(mark);
    drop(rounds);
    if asked {
        SYNC_ROUNDS.1.notify_all();
        crate::port_journal::STATS.late_rounds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    } else {
        crate::port_journal::STATS.early_rounds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    SyncedHeaps(Some(mark))
}

/// Renderer port #7: the number of a round of the heaps' records that
/// begins after this call, asked for if none is waiting to begin (at the
/// title's submit: the round runs while the submission waits in the line).
/// 0 if the records are not synced by a thread of their own (or it has not
/// started yet).
#[cfg(windows)]
pub(crate) fn round_after_now() -> u64 {
    if !sync_aside() {
        return 0;
    }
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        return 0;
    }
    let (round, ask) = crate::port_journal::round_after(rounds.0, rounds.1);
    if ask {
        rounds.0 = round;
        drop(rounds);
        SYNC_ROUNDS.1.notify_all();
        crate::port_journal::STATS.rounds_asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    round
}

/// Renderer port #7: the number of the first round that begins after this
/// call, not asked for ([`begin_sync_heaps_after`] asks for it if nobody did).
#[cfg(windows)]
pub(crate) fn round_mark() -> u64 {
    if !sync_aside() {
        return 0;
    }
    let rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        return 0;
    }
    rounds.0 + 1
}

/// Whether `[at, at + len)` touches the title memory of a placed
/// shader-visible heap of descriptors.
#[cfg(windows)]
pub(crate) fn in_shader_heap(at: usize, len: usize) -> bool {
    let (from, to) = (at as u64, at as u64 + len as u64);
    SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner()).iter().any(|&(start, end, _)| from < end && start < to)
}

/// The rounds of [`sync_heaps`] done, as a fence the thread that makes them
/// signals from the CPU at each round's end ([`SyncedHeaps::on_card`]).
#[cfg(windows)]
struct RoundsFence(windows::Win32::Graphics::Direct3D12::ID3D12Fence);
// SAFETY: D3D12 fences are free-threaded.
#[cfg(windows)]
unsafe impl Send for RoundsFence {}
// SAFETY: D3D12 fences are free-threaded.
#[cfg(windows)]
unsafe impl Sync for RoundsFence {}
#[cfg(windows)]
static ROUNDS_FENCE: std::sync::OnceLock<RoundsFence> = std::sync::OnceLock::new();

/// A round is done: `rounds` (asked, done) counts it, and `fence`, if made,
/// is signalled with the rounds done, under the lock, so that its value is
/// always theirs. A signal that fails leaves the card waiting at a value
/// nothing reaches: the device is gone, so the process ends.
#[cfg(windows)]
fn round_over(rounds: &std::sync::Mutex<(u64, u64)>, fence: &std::sync::OnceLock<RoundsFence>) {
    let mut rounds = rounds.lock().unwrap_or_else(|e| e.into_inner());
    rounds.1 += 1;
    if let Some(fence) = fence.get() {
        // SAFETY: our fence, signalled from the CPU.
        if let Err(e) = unsafe { fence.0.Signal(rounds.1) } {
            tracing::error!(error = %e, id = "E-GPU-DESCRIPTOR-HEAPS-RECORDS-FENCE-COULD", "the heaps' records fence could not be signalled (VICTORY_HEAPS_ON_CARD)");
            std::process::abort();
        }
    }
}

/// For round `mine`: `None` if `rounds` (asked, done) says it is done; else
/// `fence`, made at the first call under the lock at the rounds done so far,
/// and the value the card waits for. `Err` if no fence could be made.
#[cfg(windows)]
fn round_fence<'a>(
    rounds: &std::sync::Mutex<(u64, u64)>,
    fence: &'a std::sync::OnceLock<RoundsFence>,
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    mine: u64,
) -> windows::core::Result<Option<(&'a windows::Win32::Graphics::Direct3D12::ID3D12Fence, u64)>> {
    let rounds = rounds.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 >= mine {
        return Ok(None);
    }
    let made = match fence.get() {
        Some(made) => made,
        None => {
            // SAFETY: a plain fence of our device.
            let new = unsafe {
                device.CreateFence::<windows::Win32::Graphics::Direct3D12::ID3D12Fence>(
                    rounds.1,
                    windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE,
                )
            }?;
            fence.get_or_init(|| RoundsFence(new))
        }
    };
    Ok(Some((&made.0, mine)))
}

#[cfg(windows)]
impl SyncedHeaps {
    /// With a thread of its own making the round: the card waits for it, not
    /// the caller. The fence and the round the submission's lists wait for on
    /// the queue (`ID3D12CommandQueue::Wait`), or `None` if it is done (or no
    /// fence could be made: then this waited as a drop does).
    ///
    /// What the round makes is the host heap's descriptors, which only the
    /// card reads, when the lists run (the host's root signatures declare
    /// them volatile); nothing the caller does next reads them.
    pub(crate) fn on_card(
        mut self,
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    ) -> Option<(&'static windows::Win32::Graphics::Direct3D12::ID3D12Fence, u64)> {
        let mine = self.0?;
        match round_fence(&SYNC_ROUNDS.0, &ROUNDS_FENCE, device, mine) {
            Ok(wait) => {
                self.0 = None;
                wait
            }
            Err(e) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!(error = %e, id = "E-GPU-DESCRIPTOR-FENCE-HEAPS-RECORDS-THEY", "no fence for the heaps' records: they are waited for"));
                None
            }
        }
    }
}

#[cfg(windows)]
impl Drop for SyncedHeaps {
    fn drop(&mut self) {
        if let Some(mine) = self.0 {
            wait_round(mine);
        }
    }
}

/// Waits until round `mine` of [`sync_heaps`] is done.
#[cfg(windows)]
pub(crate) fn wait_round(mine: u64) {
    let began = std::time::Instant::now();
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    while rounds.1 < mine {
        rounds = SYNC_ROUNDS.1.wait(rounds).unwrap_or_else(|e| e.into_inner());
    }
    drop(rounds);
    SYNCED[6].fetch_add(began.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Mirrors records copied directly into placed shader-visible heaps. Calls
/// to `Create*View` are already mirrored by [`mirror`]; raw CPU copies leave
/// only write-watch pages to reveal which slots changed.
///
/// Upstream VIctory 86a5ed6 does the same and counts 1,300 to 14,400 such
/// slots a frame in the world of the title this fork works on, against a
/// few hundred views made by calls; without it those host slots stayed
/// null, or went on showing what they showed before.
/// `VICTORY_HEAP_SYNC=0`: not done, as before. [`SYNCED`] counts.
#[cfg(windows)]
pub(crate) fn sync_heaps() {
    use std::sync::atomic::Ordering::Relaxed;
    if !sync_on() {
        return;
    }
    let started = std::time::Instant::now();
    let (mut pages, mut looked, mut mirrored, mut tabled, mut later) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut views, mut bytes) = (0u64, 0u64);
    let mut spent = [0u64; 3];
    let since = |at: std::time::Instant| at.elapsed().as_nanos() as u64;
    let mut kinds = [0u64; 5];
    let mut short = 0u64;
    let (mut unread, mut skipped, mut unasked) = (0u64, 0u64, 0u64);
    let narrow = heap_watch();
    let narrow_ask = heap_watch_ask();
    let mut wait: Vec<u32> = Vec::new();
    let frame = crate::frame::current();
    let (pages_a_job, records_a_job) = sync_jobs();
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for &(start, end, at) in heaps.iter() {
        // SAFETY: registered heaps are live (removed when dropped).
        let heap = unsafe { &*(at as *const Heap) };
        let (Some(Some(host)), Some(written), Some(step)) =
            (heap.host.get(), &heap.written, increment(heap.desc.kind))
        else {
            continue;
        };
        let step = u64::from(step);
        // Capped host heaps have no counterparts for the title slots reserved
        // for per-draw tables; raw writes there must not be mirrored.
        let mirrored_count = heap.desc.count.min(host.count());
        // Where the watch is asked to (`heap_watch_ask`): the end of the page that holds the last slot
        // with a host counterpart, so that a page the take looks at is whole (a partial page stays
        // changed and would be read at every round).
        let ask_end = if narrow_ask {
            let used = (start as usize).saturating_add(mirrored_count as usize * step as usize);
            used.next_multiple_of(crate::watch::PAGE).min(end as usize)
        } else {
            end as usize
        };
        unasked += (end as usize - ask_end) as u64;
        // The records of some frames ago that no draw read through a table
        // since: a shader may pick them by index.
        let before = host.copied_before(frame);
        let of_tables = std::sync::atomic::AtomicU64::new(0);
        crate::land::each_view(true, before.len().div_ceil(records_a_job), &|n| {
            for &index in before.chunks(records_a_job).nth(n).unwrap_or_default() {
                if host.copied_tabled(index, frame) {
                    of_tables.fetch_add(1, Relaxed);
                } else {
                    host.mirror(index, start + u64::from(index) * step, false);
                }
            }
        });
        let of_tables = of_tables.into_inner();
        tabled += of_tables;
        mirrored += before.len() as u64 - of_tables;
        kinds[4] += before.len() as u64 - of_tables;
        // Those of the changed pages, made together at the end.
        let mut make: Vec<u32> = Vec::new();
        // Ranges of the heap to look at, and whether a range is one the
        // fallback of renderer port #2 looks at whole.
        let mut parts: Vec<(usize, usize, bool)> = Vec::new();
        let port = crate::port_descriptors::adopted(start);
        let mut marks = Vec::new();
        if port {
            // Renderer port #2: the slots the title's patched stores and our
            // calls marked, in place of the changed pages; and a few of the
            // pages the watch says were written, looked at whole.
            let phase = crate::timeline::span("the heaps' records: the marks taken (renderer port 2)");
            marks = crate::port_descriptors::take(start).unwrap_or_default();
            phase.end();
            if crate::port_descriptors::ask_due(frame) {
                let began = std::time::Instant::now();
                let phase = crate::timeline::span("the heaps' records: asking (renderer port 2's fallback)");
                let taken = written.take(start as usize, ask_end);
                phase.end();
                spent[0] += since(began);
                crate::port_descriptors::asked(&taken);
            }
            let mut checked = crate::port_descriptors::to_check(frame);
            checked.retain(|&page| page < end as usize && page + crate::watch::PAGE > start as usize);
            checked.sort_unstable();
            for &page in &checked {
                parts.push((page.max(start as usize), (page + crate::watch::PAGE).min(end as usize), true));
            }
            // Only one worker may update a slot's last-seen record. A
            // verifier page owns every slot in it, including marked ones.
            for &(first, count) in &marks {
                let from = start as usize + first as usize * step as usize;
                let to = from + count as usize * step as usize;
                let mut at = from;
                while at < to {
                    let page = at & !(crate::watch::PAGE - 1);
                    let end = to.min(page + crate::watch::PAGE);
                    if checked.binary_search(&page).is_err() {
                        parts.push((at, end, false));
                    }
                    at = end;
                }
            }
        } else {
            let began = std::time::Instant::now();
            let taken = written.take(start as usize, ask_end);
            spent[0] += since(began);
            for (range_from, range_end) in taken {
                let mut page = range_from & !(crate::watch::PAGE - 1);
                while page < range_end {
                    parts.push((page.max(range_from), (page + crate::watch::PAGE).min(range_end), false));
                    page += crate::watch::PAGE;
                }
            }
        }
        // The marks' runs are short: more of them a job.
        let pages_a_job = if port { pages_a_job.max(parts.len() / 48) } else { pages_a_job };
        // A few pages a thread at a time: read, compared with what was last
        // seen there and sorted out, beside one another (14 ms a frame of one
        // thread at 160 pages, run faults-6).
        let began = std::time::Instant::now();
        let copied = host.copied_begin(step as usize);
        let samplers = heap.samplers();
        let in_place = sync_in_place() && step == 32 && crate::safecopy::on();
        let found: Vec<std::sync::Mutex<SyncPart>> = parts.chunks(pages_a_job).map(|_| Default::default()).collect();
        crate::land::each_view(true, found.len(), &|n| {
            let mut out = SyncPart::default();
            let mut page_bytes: Vec<u8> = Vec::new();
            let mut changed: Vec<u32> = Vec::new();
            let mut bits: Vec<u64> = Vec::new();
            for &(from, to, check) in parts.chunks(pages_a_job).nth(n).unwrap_or_default() {
                let checking = check.then(std::time::Instant::now);
                let slots = changed_slots(from, to, start as usize, step, mirrored_count);
                // A record that straddles the range's ends is left
                // to the range that holds its first byte.
                let first = ((from - start as usize) as u64).div_ceil(step).max(slots.start);
                let lead = (start + first * step) as usize;
                let records: &[u8] = if in_place {
                    // Read where they are, each record once, and compared
                    // as it is read (`host::Copied::changes_in_place`).
                    let count = (to.saturating_sub(lead) as u64 / step).min(slots.end.saturating_sub(first));
                    changed.clear();
                    // SAFETY: as below; title memory is read by a copy that
                    // fails where a page is not there.
                    let whole = unsafe { copied.changes_in_place(first as u32, lead as *const u8, count as usize, &mut bits, &mut changed) };
                    // (A run of marked slots is no page; nor does it ask the guards.)
                    if !port || check {
                        out.pages += 1;
                        #[cfg(feature = "diagnostics")]
                        {
                            out.views += u64::from(crate::watch::guarded(from, to));
                        }
                    }
                    out.bytes += (to - from) as u64;
                    out.looked += count;
                    out.short += u64::from(!whole);
                    // What was read of the changed records is in the records
                    // last seen now.
                    // SAFETY: this part's records alone, which nothing else
                    // writes meanwhile.
                    unsafe { copied.seen(first as u32, count as usize) }
                } else {
                    // The page's records are read through the kernel, into a
                    // copy: a page the title unmaps meanwhile fails the read
                    // where 2,048 reads in place would fault.
                    let (from, whole) = if narrow {
                        // Only the records the compare looks at (`heap_watch`).
                        let count = (to.saturating_sub(lead) as u64 / step).min(slots.end.saturating_sub(first));
                        let want = (count * step) as usize;
                        out.unread += ((to - from) - want) as u64;
                        if want == 0 {
                            out.pages += 1;
                            out.skipped += 1;
                            continue;
                        }
                        (lead, want)
                    } else {
                        (from, to - from)
                    };
                    page_bytes.resize(whole, 0);
                    if !crate::host::read_into(from as *const u8, &mut page_bytes) {
                        continue;
                    }
                    out.pages += 1;
                    #[cfg(feature = "diagnostics")]
                    {
                        out.views += u64::from(crate::watch::guarded(from, from + whole));
                    }
                    out.bytes += whole as u64;
                    let Some(records) = page_bytes.get(lead.wrapping_sub(from)..) else {
                        continue;
                    };
                    let count = (records.len() as u64 / step).min(slots.end.saturating_sub(first));
                    out.looked += count;
                    // Only the records that are not the ones last seen
                    // there (`host::Copied::changes`).
                    changed.clear();
                    // SAFETY: the parts are ranges of the heap apart from one
                    // another, and only records that lie whole in one are its.
                    unsafe { copied.changes(first as u32, &records[..(count * step) as usize], &mut changed) };
                    records
                };
                for &index in &changed {
                    let at = (u64::from(index) - first) as usize * step as usize;
                    let word = |n: usize| {
                        records
                            .get(at + 4 * n..at + 4 * n + 4)
                            .and_then(|b| b.try_into().ok())
                            .map_or(0, u32::from_le_bytes)
                    };
                    if check && !crate::port_descriptors::taken_slot(&marks, index) {
                        // Exclude marks already taken at the start of this
                        // sweep. missed also checks marks published since.
                        crate::port_descriptors::missed(index, !samplers && word(0) == VIEW_TAG, host.copied_tabled(index, frame));
                    }
                    if !samplers && word(0) == VIEW_TAG {
                        // A draw's own table: the draw makes what it
                        // reads of it (`draw.rs` `tables`).
                        if host.copied_tabled(index, frame) {
                            out.tabled += 1;
                            continue;
                        }
                        // Buffer views and placed textures get no host
                        // slot from this anyway, they wait for a draw
                        // or a pass: noted some frames on, unless a
                        // draw's table turns out to hold them.
                        if matches!(word(2) >> KIND_SHIFT, CONSTANT | PLACED) && host.copied_waits() {
                            out.wait.push(index);
                            continue;
                        }
                    }
                    // No view, in a slot that shows none: nothing to make or
                    // unmake (32,000 of 41,000 a frame on the water, run
                    // b2-water).
                    if word(0) != VIEW_TAG && host.shows_none(index) {
                        out.nothing += 1;
                        continue;
                    }
                    out.make.push(index);
                    out.kinds[if samplers {
                        3
                    } else if word(0) != VIEW_TAG {
                        0
                    } else if word(2) >> KIND_SHIFT == 0 {
                        1
                    } else {
                        2
                    }] += 1;
                }
                if let Some(began) = checking {
                    crate::port_descriptors::CHECKED[4].fetch_add(since(began), Relaxed);
                }
            }
            *found[n].lock().unwrap_or_else(|e| e.into_inner()) = out;
        });
        drop(copied);
        for part in found {
            let mut part = part.into_inner().unwrap_or_else(|e| e.into_inner());
            pages += part.pages;
            views += part.views;
            bytes += part.bytes;
            looked += part.looked;
            short += part.short;
            unread += part.unread;
            skipped += part.skipped;
            tabled += part.tabled;
            kinds[0] += part.nothing;
            later += part.wait.len() as u64;
            mirrored += part.make.len() as u64;
            wait.append(&mut part.wait);
            make.append(&mut part.make);
            for (kind, n) in kinds.iter_mut().zip(part.kinds) {
                *kind += n;
            }
        }
        spent[1] += since(began);
        let began = std::time::Instant::now();
        crate::land::each_view(true, make.len().div_ceil(records_a_job), &|n| {
            for &index in make.chunks(records_a_job).nth(n).unwrap_or_default() {
                host.mirror(index, start + u64::from(index) * step, false);
            }
        });
        spent[2] += since(began);
        if !wait.is_empty() {
            host.copied_wait(frame, std::mem::take(&mut wait));
        }
    }
    drop(heaps);
    LAST_ROUND_WORK.store(pages + mirrored + tabled, Relaxed);
    let micros = started.elapsed().as_micros() as u64;
    for (count, n) in SYNCED.iter().zip([pages, looked, mirrored, micros, tabled, later]) {
        count.fetch_add(n, Relaxed);
    }
    let [taking, reading, making] = spent;
    for (count, n) in SYNC_SPLIT.iter().zip([views, bytes, taking, reading, making]) {
        count.fetch_add(n, Relaxed);
    }
    for (count, n) in SYNCED_KINDS.iter().zip(kinds) {
        count.fetch_add(n, Relaxed);
    }
    SYNC_SHORT.fetch_add(short, Relaxed);
    for (count, n) in HEAP_WATCH_STATS.iter().zip([unread, skipped, unasked]) {
        count.fetch_add(n, Relaxed);
    }
}

/// Pages [`sync_heaps`] read in place of which a part could not be read
/// ([`sync_in_place`]), since the last frame line.
#[cfg(windows)]
static SYNC_SHORT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether [`sync_heaps`] reads a changed page's records where they are, each
/// once, and compares each with the one last seen as it reads it, 32 bytes at
/// a time (`VICTORY_SYNC_IN_PLACE=1`; otherwise into a copy of the page first,
/// then compared, as before).
///
/// The copy and the compare were each a pass over all of the page: 7.4 and
/// 5.3 ms a frame of the six threads for 35 MB (run heapsync-ab1, in the
/// street). A page the title unmaps meanwhile fails where the copy failed;
/// the records before the place are taken as they were read.
#[cfg(windows)]
fn sync_in_place() -> bool {
    crate::toggled_off!("VICTORY_SYNC_IN_PLACE")
}

/// Of those mirrored, since the last frame line: no view, a view of an object,
/// another, a sampler; waited and no draw came.
#[cfg(windows)]
static SYNCED_KINDS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What the last round of [`sync_heaps`] found to do (changed pages, records
/// mirrored, records of tables), for `VICTORY_HEAP_SYNC_EARLY_BACKOFF`.
#[cfg(windows)]
static LAST_ROUND_WORK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What a thread found on its pages of a heap, for [`sync_heaps`].
#[cfg(windows)]
#[derive(Default)]
struct SyncPart {
    pages: u64,
    views: u64,
    bytes: u64,
    looked: u64,
    tabled: u64,
    nothing: u64,
    make: Vec<u32>,
    wait: Vec<u32>,
    kinds: [u64; 5],
    /// Pages read in place not all there ([`SYNC_SHORT`]).
    short: u64,
    /// [`heap_watch`]: bytes of the page not read, pages with no host slot not read.
    unread: u64,
    skipped: u64,
}

/// Pages [`sync_heaps`] gives a thread at a time.
#[cfg(windows)]
const SYNC_PAGES: usize = 8;

/// Records [`sync_heaps`] gives a thread at a time.
#[cfg(windows)]
const SYNC_AT_A_TIME: usize = 256;

/// With `VICTORY_SYNC_FINE=1`: pages and records [`sync_heaps`] gives a thread
/// at a time.
#[cfg(windows)]
const SYNC_PAGES_FINE: usize = 2;
#[cfg(windows)]
const SYNC_AT_A_TIME_FINE: usize = 64;

/// Pages and records [`sync_heaps`] gives a thread at a time
/// (`VICTORY_SYNC_FINE=1`: [`SYNC_PAGES_FINE`] and [`SYNC_AT_A_TIME_FINE`];
/// off by default: [`SYNC_PAGES`] and [`SYNC_AT_A_TIME`], as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD a284ca7: a round for a submission
/// finds a dozen pages or so; by eight a job that was two jobs, on two of the
/// six threads, while the submission waited for the round (2 to 3.4 ms at a
/// time, their run city4).
#[cfg(windows)]
fn sync_jobs() -> (usize, usize) {
    #[cfg(feature = "ab")]
    if let Some(fine) = crate::ab::pick("VICTORY_SYNC_FINE") {
        return if fine { (SYNC_PAGES_FINE, SYNC_AT_A_TIME_FINE) } else { (SYNC_PAGES, SYNC_AT_A_TIME) };
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("VICTORY_SYNC_FINE").is_some_and(|v| v != "0")) {
        (SYNC_PAGES_FINE, SYNC_AT_A_TIME_FINE)
    } else {
        (SYNC_PAGES, SYNC_AT_A_TIME)
    }
}

/// Since the last frame line, of [`sync_heaps`]: changed pages of placed
/// shader-visible heaps looked at, slots on them, slots whose record was
/// not the one last seen and was mirrored, the microseconds it took; then
/// new records left to the draws that read them through a table, and new
/// records that waited for one ([`host::HostHeap::copied_wait`]); and the
/// microseconds submissions waited for it ([`sync_aside`]).
#[cfg(windows)]
pub(crate) static SYNCED: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// The same, of [`SYNCED`]'s pages: those in view memory that was guarded;
/// bytes read; nanoseconds asking what was written, reading it and comparing
/// it with what was last seen, making views.
#[cfg(windows)]
static SYNC_SPLIT: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// With the frame line: what [`sync_heaps`] did per frame over `frames`.
/// Nothing while no heap page changed.
#[cfg(windows)]
pub(crate) fn sync_line(frames: f64) {
    crate::port_descriptors::line(frames);
    host::view_line(frames);
    host::source_line(frames);
    #[cfg(windows)]
    if crate::mips::on() {
        crate::mips::line(frames);
    }
    crate::shadow::find_line(frames);
    let [twins, moved, lost, copied] = [0, 1, 2, 3].map(|i| host::TWINS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    if twins > 0 {
        tracing::info!(
            "raw twins of buffer views made per frame (VICTORY_RAW_VIEWS=0: none): {:.0}, of them {:.1} that do not begin on 16 bytes ({:.1} null); \
             {:.0} copied from the raw view they repeat instead of made again (VICTORY_TWIN_COPY)",
            twins as f64 / frames,
            moved as f64 / frames,
            lost as f64 / frames,
            copied as f64 / frames
        );
    }
    let [pages, looked, mirrored, micros, tabled, later, waited] = [0, 1, 2, 3, 4, 5, 6].map(|i| SYNCED[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    let split = [0, 1, 2, 3, 4].map(|i| SYNC_SPLIT[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64);
    let kinds = [0, 1, 2, 3, 4].map(|i| SYNCED_KINDS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    let short = SYNC_SHORT.swap(0, std::sync::atomic::Ordering::Relaxed);
    // (With renderer port 2 the marked slots are looked at with no page.)
    if pages == 0 && looked == 0 {
        return;
    }
    let [unread, no_slot, unasked] = [0, 1, 2].map(|i| HEAP_WATCH_STATS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    if heap_watch() {
        tracing::info!(
            "heap watch (VICTORY_HEAP_WATCH=1, VICTORY_HEAP_WATCH_ASK={}) per frame: {:.2} MB of the {:.2} MB the changed pages held not read, \
             {:.1} pages with no host slot not read; {:.2} MB of the heaps not asked",
            u8::from(heap_watch_ask()),
            unread as f64 / (1 << 20) as f64 / frames,
            split[1] / (1 << 20) as f64 / frames + unread as f64 / (1 << 20) as f64 / frames,
            no_slot as f64 / frames,
            unasked as f64 / (1 << 20) as f64 / frames
        );
    }
    if sync_in_place() {
        tracing::info!(
            "the heaps' records read where they are (VICTORY_SYNC_IN_PLACE=1): {:.1} pages per frame, {short} of them not all \
             there since the last line",
            pages as f64 / frames
        );
    }
    tracing::info!(
        "descriptor records the title copied into its heap as bytes (VICTORY_HEAP_SYNC=0: not looked for): per frame \
         {:.1} changed heap pages, {:.0} slots looked at, {:.1} whose record was new and was mirrored, {:.1} new ones of \
         draws' tables left to the draws, {:.1} that waited for a draw first, {:.2} ms ({:.2} ms waited for); of the mirrored \
         {:.0} no views (with those of slots that show none), {:.0} of objects, {:.0} others, {:.0} samplers, {:.0} that waited and no draw came; \
         {:.1} of the pages guarded views, {:.1} MB read; {:.2} ms asking, {:.2} reading and comparing, {:.2} making; \
         VICTORY_SYNC_IN_PLACE={}: {} pages read in place not all there",
        pages as f64 / frames,
        looked as f64 / frames,
        mirrored as f64 / frames,
        tabled as f64 / frames,
        later as f64 / frames,
        micros as f64 / 1000.0 / frames,
        waited as f64 / 1000.0 / frames,
        kinds[0],
        kinds[1],
        kinds[2],
        kinds[3],
        kinds[4],
        split[0] / frames,
        split[1] / (1 << 20) as f64 / frames,
        split[2] / 1e6 / frames,
        split[3] / 1e6 / frames,
        split[4] / 1e6 / frames,
        u8::from(sync_in_place()),
        short
    );
}

/// Title descriptor slots in a changed byte range that have host counterparts.
/// `range_end` is exclusive.
#[cfg(windows)]
fn changed_slots(
    range_from: usize,
    range_end: usize,
    heap_start: usize,
    step: u64,
    mirrored_count: u32,
) -> std::ops::Range<u64> {
    let from = (range_from - heap_start) as u64;
    let to = (range_end - heap_start) as u64;
    let first = from / step;
    let last = to.div_ceil(step).min(u64::from(mirrored_count));
    first.min(last)..last
}

/// The title's view heap that shaders of a list without one get their views
/// from (`draw.rs`, `bind`): the title's structure builder binds root views
/// only, and the host shows those, and memory by address, through heap slots.
/// The biggest there is. `VICTORY_LENT_HEAP=0`: none, such a dispatch is
/// dropped, as before.
#[cfg(windows)]
pub(crate) fn lent_heap() -> Option<usize> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_LENT_HEAP").is_none_or(|v| v != "0")) {
        return None;
    }
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .map(|&(_, _, h)| (h, unsafe { &*(h as *const Heap) }))
        .filter(|(_, heap)| !heap.samplers() && matches!(heap.host.get(), Some(Some(_))))
        .max_by_key(|(_, heap)| heap.desc.count)
        .map(|(h, _)| h)
}

/// `f` of the title heap at `heap`, if that heap still exists; it stays
/// until `f` is done.
#[cfg(windows)]
pub(crate) fn with_heap<T>(heap: usize, f: impl FnOnce(&Heap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    // SAFETY: registered heaps are live (removed when dropped).
    heaps.iter().any(|&(_, _, h)| h == heap).then(|| f(unsafe { &*(heap as *const Heap) }))
}

/// Calls `f` with each registered view heap (not the sampler ones). The
/// registry stays locked shared meanwhile, as in [`with_heap`], so `f` must
/// be short (`VICTORY_HEAP_PASS_WARM` calls it with a deadline of 3 ms).
#[cfg(windows)]
pub(crate) fn each_view_heap(mut f: impl FnMut(&Heap)) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for &(_, _, at) in heaps.iter() {
        // SAFETY: registered heaps are live (removed when dropped, which
        // takes the write lock this read lock holds off).
        let heap = unsafe { &*(at as *const Heap) };
        // Only heaps whose host heap is made already: making one is the
        // title's own first use of it (over 100 MB of commit its boot needs).
        if !heap.samplers() && matches!(heap.host.get(), Some(Some(_))) {
            f(heap);
        }
    }
}

/// Gives back dynamic slots of the host heap behind the title heap at
/// `heap`, if that host heap instance (`id`) still exists.
#[cfg(windows)]
pub(crate) fn release_dynamic(heap: usize, id: u64, first: u32, n: u32) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.release(id, first, n);
    }
}

/// Dynamic slot `index` of the host heap `id` behind the title heap at `heap` shows nothing any
/// more (it is still taken).
#[cfg(windows)]
pub(crate) fn let_go_dynamic(heap: usize, id: u64, index: u32) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
        && host.id() == id
    {
        host.let_go_slot(index);
    }
}

/// Runs `f` with the host heap at address `at`, if its title heap still
/// exists.
#[cfg(windows)]
pub(crate) fn with_host_heap<T>(at: usize, f: impl FnOnce(&host::HostHeap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let host = heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .filter_map(|&(_, _, heap)| unsafe { &*(heap as *const Heap) }.host.get()?.as_ref())
        .find(|host| std::ptr::from_ref(*host) as usize == at)?;
    Some(f(host))
}

/// Runs `f` with the host heap of the title's largest view heap, if there is
/// one (nothing is waited for).
#[cfg(windows)]
pub(crate) fn with_view_heap<T>(f: impl FnOnce(&host::HostHeap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.try_read().ok()?;
    let host = heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .map(|&(_, _, at)| unsafe { &*(at as *const Heap) })
        .filter(|heap| !heap.samplers())
        .filter_map(|heap| heap.host.get()?.as_ref())
        .max_by_key(|host| host.count())?;
    Some(f(host))
}

/// [`with_view_heap`], with the title heap's address.
#[cfg(windows)]
pub(crate) fn with_view_heap_at<T>(f: impl FnOnce(usize, &host::HostHeap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.try_read().ok()?;
    let (at, host) = heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .map(|&(_, _, at)| (at, unsafe { &*(at as *const Heap) }))
        .filter(|(_, heap)| !heap.samplers())
        .filter_map(|(at, heap)| Some((at, heap.host.get()?.as_ref()?)))
        .max_by_key(|(_, host)| host.count())?;
    Some(f(at, host))
}

/// Whether a record's third word says it names constants whole ([`constant_words`]).
pub(crate) fn is_constant(generation: u32) -> bool {
    generation >> KIND_SHIFT == CONSTANT
}

/// Makes dynamic slot `index` of the host heap behind the title heap at
/// `heap`, if that heap still exists, the constant buffer view of `size`
/// bytes of `buffer` at `gpu`.
#[cfg(windows)]
pub(crate) fn constant_slot(
    heap: usize,
    index: u32,
    buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    gpu: u64,
    size: u32,
) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.constant_at(index, buffer, gpu, size);
    }
}

/// [`constant_slot`] for many slots at once (heap, index, address, bytes),
/// all showing `buffer`: the heaps are looked up once, and a buffer the
/// slots showed before is retired once however many of them showed it
/// (2,800 slots a frame all showed the previous frame's list's buffer: the
/// same retirement, and its lock, taken that many times by eight threads).
pub(crate) fn constant_slots(buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, slots: &[(usize, u32, u64, u32)]) {
    use windows::core::Interface;
    let mut olds: Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource> = Vec::new();
    {
        let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
        // The heap the last slot was in: slots of a list sit in a few.
        let mut last: Option<(usize, bool)> = None;
        // The buffer's address once for all slots (`VICTORY_DESCRIPTOR_FAST`),
        // not for each slot that has a raw twin.
        // SAFETY: a live buffer.
        let base = host::descriptor_fast().then(|| unsafe { buffer.GetGPUVirtualAddress() });
        for &(heap, index, gpu, size) in slots {
            let live = match last {
                Some((h, live)) if h == heap => live,
                _ => {
                    let live = heaps.iter().any(|&(_, _, h)| h == heap);
                    last = Some((heap, live));
                    live
                }
            };
            if live
                // SAFETY: `SHADER_HEAPS` read lock is held, keeping registered heaps live until drop.
                && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
                && let Some(old) = host.constant_made_from(index, buffer, gpu, size, base)
                && !olds.iter().any(|o| o.as_raw() == old.as_raw())
            {
                olds.push(old);
            }
        }
    }
    for old in olds {
        crate::host::retire_resource(old);
    }
}

#[cfg(windows)]
impl Drop for Heap {
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        if self.memory.is_none() {
            crate::origin::heap_gone(self.start as usize);
        }
        let at = std::ptr::from_ref::<Heap>(self) as usize;
        let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
        heaps.retain(|&(_, _, h)| h != at);
        // The host heap's address is the key of its run in `memory::HEAPS`
        // (idea from the RAZDA4A-XEN fork, its issue 2234).
        let host_key = self
            .host
            .get()
            .and_then(|h| h.as_ref())
            .map(|h| (std::ptr::from_ref(h) as usize, h.id()));
        // Let go before the next lock: `release_heap` takes only `HEAPS`,
        // and nobody holds that while waiting for `SHADER_HEAPS`.
        drop(heaps);
        if let Some((key, id)) = host_key {
            crate::memory::release_heap(key);
            crate::draw::native_kept::forget_heap(at, id);
        }
        crate::port_descriptors::let_go(self.start);
    }
}

/// Bytes per descriptor, by heap type (views, samplers, render targets,
/// depth).
fn increment(kind: u32) -> Option<u32> {
    [32, 16, rtv_stride(), 128].get(kind as usize).copied()
}

/// Bytes per render target view. The console's header gives 7 owords (112
/// bytes) for it, and the title's own inline descriptor copy moves
/// `count * owords * 16` contiguous bytes, so a copy of several render
/// target views only lands each one at its slot with a 112-byte stride. We
/// used 128, which only a one-descriptor copy survives. The stride is 112;
/// `VICTORY_RTV_STRIDE_128=1` (read once; off by default) puts the old 128
/// back. Our [`RtvRecord`] must fit in it.
/// Every place that steps through render target views takes the stride from
/// here ([`rtv_stride`]).
pub(crate) fn rtv_stride() -> u32 {
    if crate::asked_for!("VICTORY_RTV_STRIDE_128") { 128 } else { 112 }
}

/// Copies of render target views of more than one descriptor through
/// `copy_simple` since the last stats line (a direct call, or a piece of a
/// ranged copy), and the descriptors they moved. They show whether the
/// title does multi-descriptor render target copies at all.
pub(crate) static RTV_MULTI_COPIES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Device method. The console also answers the unbounded sampler heap
/// type (4) with 16 bytes, a sampler's size, where we answered 0. Only the answer:
/// a heap of that type is still refused (`create_heap`), as before.
pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    const SAMPLERS_UNBOUNDED: u32 = 4;
    if kind == SAMPLERS_UNBOUNDED {
        return 16;
    }
    increment(kind).unwrap_or(0)
}

/// What our render target views hold: the resource and the view
/// description, turned into a host view when a command uses them.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RtvRecord {
    tag: u32,
    described: u32,
    pub(crate) resource: This,
    desc: [u32; 6],
}
const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const _: () = assert!(size_of::<RtvRecord>() <= 112); // the console stride, see rtv_stride

impl RtvRecord {
    /// All the view it records is made from: records with equal keys have
    /// equal views (of the same host texture).
    #[cfg(windows)]
    pub(crate) fn key(&self) -> (usize, [u32; 7]) {
        let mut words = [self.described; 7];
        words[1..].copy_from_slice(&self.desc);
        (self.resource as usize, words)
    }

    /// The view description in the host's type (the same layout).
    #[cfg(windows)]
    pub(crate) fn desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC> {
        const TEXTURE_2D: u32 = 4;
        self.host_desc(TEXTURE_2D)
    }

    /// The depth view description in the host's type (the same layout).
    #[cfg(windows)]
    pub(crate) fn depth_desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
        const TEXTURE_2D: u32 = 3;
        self.host_desc(TEXTURE_2D)
    }

    /// The description words as a host type, the format as the host has it.
    /// Without one, a typeless host copy gets a 2D view (`dimension`) in
    /// the title's format, which the host needs spelled out.
    #[cfg(windows)]
    fn host_desc<T>(&self, dimension: u32) -> Option<T> {
        assert!(size_of::<T>() <= size_of::<[u32; 6]>());
        let mut words = if self.described != 0 {
            self.desc
        } else {
            [
                crate::resource::view_format(self.resource)?,
                dimension,
                0,
                0,
                0,
                0,
            ]
        };
        // A target or depth view: of a target, in its stand-in format.
        crate::resource::note_console_format(words[0], crate::resource::SEEN_TARGET_VIEW);
        words[0] = crate::resource::target_texel_format(words[0]);
        // SAFETY: both host view descriptions are 24 bytes in this layout.
        Some(unsafe { (&raw const words).cast::<T>().read_unaligned() })
    }
}

/// Device method: records the view at `handle` (descriptor memory).
pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    if handle == 0 {
        return;
    }
    // SAFETY: the title passes a description or null.
    let described = unsafe { desc.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    // SAFETY: the handle is a descriptor slot, at least 112 bytes.
    unsafe { (handle as *mut RtvRecord).write_unaligned(record) };
}

/// Device method: a depth view, recorded as render target views are.
pub(crate) extern "system" fn create_dsv(
    this: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    create_rtv(this, resource, desc, handle);
    if handle != 0 {
        // SAFETY: just written by `create_rtv`.
        unsafe { (handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

/// A shader view or sampler as the title described it (descriptions in the
/// host's layout, kept as words), for the host to build its own from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum View {
    /// Constant buffer: GPU address and size.
    Constant(u64, u32),
    /// Shader resource: resource, description (none: the resource's own).
    Shader(usize, Option<[u32; 10]>),
    /// Unordered access: resource, counter resource, description.
    Unordered(usize, usize, Option<[u32; 10]>),
    Sampler([u32; 13]),
    /// The console's own sampler description: flags, filters per axis,
    /// addressing, LOD and anisotropy settings, border color, then
    /// console-only tuning words.
    ConsoleSampler([u32; 27]),
    /// A view of memory without a resource object: whether it is unordered
    /// access, the resource description, then the view's (the plain one
    /// followed by the memory address and console fields).
    Placed(bool, [u32; 14], [u32; 16]),
}

impl View {
    /// Whether the view reads buffer memory (constant buffers, buffer views
    /// of resources or of memory) or memory the title placed a texture in:
    /// such views get host slots only for draws.
    #[cfg(windows)]
    fn is_buffer(&self) -> bool {
        match self {
            // A mip handle's view is made at once, from its host texture.
            View::Placed(..) if crate::texevents::takes(self) => false,
            View::Constant(..) | View::Placed(..) => true,
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                crate::resource::buffer_bytes(*r as This).is_some()
            }
            View::Sampler(_) | View::ConsoleSampler(_) => false,
        }
    }
}

/// Every distinct view in use; a descriptor holds a tag, an index into it
/// and the entry's generation, which survive titles copying descriptors as
/// bytes. A view of a resource lives as long as the resource: when the
/// title releases it, its entries are freed for reuse under a new
/// generation, so descriptors (and host slots made from them) naming the
/// old one go stale instead of naming whatever is made at the same address
/// next.
///
/// Views without a resource object have nothing that releases them, and a
/// title copies descriptors as bytes, so nothing says when the last
/// descriptor naming an entry is gone: such entries were kept for the run.
/// The title writes some 14,000 constant buffer views a frame,
/// each at the address its constants have that frame: 2,450,139 entries
/// after four minutes of play, 1,047 MB with the index, and 11,000 more
/// every second (run 65). So the two kinds that carry an address are not
/// entries any more: their records name them whole ([`constant_words`],
/// [`placed_words`]), and the table holds only what is bounded: views of
/// resource objects (freed with the resource), samplers (as many as there
/// are sampler states), and the shapes of placed views (their descriptions
/// without the address: as many as the title has kinds of textures and
/// buffers, however often it moves them).
/// `VICTORY_VIEW_INLINE=0`: every view is an entry, as before.
struct Views {
    /// Each entry's view and generation.
    list: Vec<(View, u32)>,
    index: compact::Index<View>,
    /// Entries naming each resource.
    by_resource: std::collections::BTreeMap<usize, Vec<u32>>,
    free: Vec<u32>,
    /// The shapes of views of placed memory, and where each is.
    shapes: compact::Shapes,
    shape_index: compact::Index<Shape>,
    /// Entries of views that no resource releases (constant buffer views
    /// and views of placed memory that did not fit a record), oldest first,
    /// with the generation each was made at: past [`ownerless_cap`] the
    /// oldest is freed, so they cannot grow for the whole run.
    ownerless: std::collections::VecDeque<(u32, u32)>,
    /// The entries again, flat and read without the lock ([`lines`]).
    lines: &'static lines::Lines,
}

/// Read far more often than written: every slot a draw reads through a
/// table is looked up here, on several recording threads at once in the
/// world. Readers share it; only a view not seen before (a new table entry
/// or shape) and a released resource take it alone.
static VIEWS: std::sync::LazyLock<crate::sharded::RwLock<Views>> = std::sync::LazyLock::new(|| {
    // VICTORY_VIEW_HASH_INDEX and VICTORY_VIEW_SHAPE_COMPACT (off):
    // fixed at registry creation; the IDs already published in descriptor
    // records must retain their meaning throughout the run.
    let views = Views::new(
        std::env::var_os("VICTORY_VIEW_HASH_INDEX").is_some_and(|v| v == "1"),
        std::env::var_os("VICTORY_VIEW_SHAPE_COMPACT").is_some_and(|v| v == "1"),
    );
    // (Set before the registry is handed out: a reader that finds the lines finds a registry.)
    let _ = REGISTRY_LINES.set(views.lines);
    crate::sharded::RwLock::new(views)
});

/// The registry's [`lines`], once it exists.
static REGISTRY_LINES: std::sync::OnceLock<&'static lines::Lines> = std::sync::OnceLock::new();

/// The registry's flat lines, if they are to be read (`VICTORY_VIEW_LINES`, [`lines::on`]).
fn registry_lines() -> Option<&'static lines::Lines> {
    if lines::on() { REGISTRY_LINES.get().copied() } else { None }
}

/// The view of table entry `i` at `generation`: from its line if that answers, else under the
/// registry's lock. The same answer either way ([`lines`]).
fn entry_lookup(i: u32, generation: u32) -> Option<View> {
    if let Some(lines) = registry_lines() {
        match lines.entry(i, generation) {
            lines::Read::Found(view) => return Some(view),
            lines::Read::Gone => return None,
            lines::Read::Ask => {}
        }
    }
    views_read().lookup(i, generation)
}

/// The view of placed memory the record words name: the shape from the cache of shapes if it
/// has it, else under the lock (and then kept in the cache), and the address from the words.
fn placed_lookup(i: u32, generation: u32) -> Option<View> {
    let Some(lines) = registry_lines() else {
        return views_read().placed_of(i, generation);
    };
    let payload = payload(i, generation);
    let number = (payload >> PLACED_ADDRESS_BITS) as u32;
    let low = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
    if let Some(shape) = lines.shape(number) {
        return Some(placed_view(&shape, low));
    }
    // (Shapes are never changed or taken back once numbered, so what the lock gives now is
    // what the cache keeps.)
    let shape = views_read().shapes.get(number as usize)?;
    lines.remember_shape(number, &shape);
    Some(placed_view(&shape, low))
}

/// How many table entries of views without a resource are kept
/// ([`Views::ownerless`]). Once the shapes of placed views are full (the
/// title makes far more of them than it has kinds of textures: 4,194,304
/// after half an hour of play), every placed view it writes becomes such an
/// entry, some 15,000 a second: kept for the run they took 16.7 GB after 70
/// minutes and the frame rate fell by half. A descriptor names the view it
/// was written with for a frame or a few, so the oldest of a million are
/// long out of use; one naming a freed entry reads as stale (no view).
/// `VICTORY_OWNERLESS_VIEWS=<n>` keeps `n` (0: all, as before).
fn ownerless_cap() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("VICTORY_OWNERLESS_VIEWS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(1 << 20)
    })
}

/// Registry counts published only by insertion and overflow paths; the
/// periodic report never needs to acquire the registry's write lock.
static VIEW_FILL: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(windows)]
pub(crate) fn fill_line() {
    use std::sync::atomic::Ordering::Relaxed;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = crate::host::now_ms();
    let next = NEXT.load(Relaxed);
    if now < next || NEXT.compare_exchange(next, now.saturating_add(300_000), Relaxed, Relaxed).is_err() {
        return;
    }
    let shapes = VIEW_FILL[0].load(Relaxed);
    let ownerless = VIEW_FILL[1].load(Relaxed);
    let full = VIEW_FILL[2].swap(0, Relaxed);
    tracing::info!(shapes, shape_limit = SHAPES, ownerless, ownerless_cap = ownerless_cap(), full, "views' table: placed shape and ownerless entry fill (full since last report)");
}
pub(crate) const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

/// A record is the tag and two words, `i` and `generation` (the host keeps
/// them as one 64-bit key per slot). The top two bits of `generation` say
/// what the other 62 bits are: 0, entry `i` of the table at that
/// generation; [`CONSTANT`], a constant buffer view, whole; [`PLACED`], a
/// view of placed memory: its address and the number of its shape.
const KIND_SHIFT: u32 = 30;
/// Table generations stay below the kind bits (and above 0).
const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
const CONSTANT: u32 = 1;
const PLACED: u32 = 2;
/// Bits of a constant buffer view's address in its record: any address a
/// program can have. The 15 bits above them are its size.
const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record: placed memory is title
/// memory, which lies below 1 TiB. The 22 bits above them number its shape.
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

/// A view of placed memory without its address: whether it is unordered
/// access, whether its address is a mip handle (`crate::mips::HANDLE`), the
/// resource description, and the view's words but the two that hold the
/// address (10 and 11).
type Shape = (bool, bool, [u32; 14], [u32; 14]);

/// Whether constant buffer views and views of placed memory are named whole
/// in their records ([`Views`]). On by default; `VICTORY_VIEW_INLINE=0`
/// makes every view a table entry, as before.
fn inline() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_INLINE").is_none_or(|v| v != "0"))
}

/// Views named whole in their records since the start: constant buffer
/// views, views of placed memory (for the memory line). Counted in diagnostics
/// builds only, which alone have that line: one count all the title's threads
/// add to is a cache line passed between them at every view.
#[cfg(feature = "diagnostics")]
static NAMED_WHOLE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The two record words of the 62 bits `payload` of kind `kind`.
fn kind_words(kind: u32, payload: u64) -> [u32; 2] {
    [payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32]
}

/// The 62 bits two record words carry beside their kind.
fn payload(i: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(i)
}

/// The record words that name the constant buffer view of `size` bytes at
/// `address` whole; `None` if they cannot: an address past 47 bits, or a
/// size of 16 KiB or more that is no multiple of 256 or reaches 4 MiB (the
/// size has 15 bits: bytes below 16 KiB, else units of 256 bytes). Such a
/// view is a table entry.
fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(CONSTANT, code << CONSTANT_ADDRESS_BITS | address))
}

/// The constant buffer view [`constant_words`] named.
fn constant_of(i: u32, generation: u32) -> View {
    let payload = payload(i, generation);
    let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
    let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
    View::Constant(payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

/// A placed view's shape and its address (with `mips::HANDLE` stripped when
/// `is_handle` is set so mip handles inline alongside title addresses).
fn shape_of(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    let mut rest = [0u32; 14];
    rest[..10].copy_from_slice(&desc[..10]);
    rest[10..].copy_from_slice(&desc[12..]);
    let raw = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let is_handle = crate::mips::is_handle(raw);
    let address = if is_handle { raw & !crate::mips::HANDLE } else { raw };
    ((unordered, is_handle, *resource, rest), address)
}

/// The dwords of the view a placed `shape` is, if it is a raw shader view of a buffer from the
/// address on (format R32 typeless, first element 0), else 0.
fn window_dwords(&(unordered, is_handle, resource, rest): &Shape) -> u32 {
    const BUFFER: u32 = 1;
    const R32_TYPELESS: u32 = 39;
    const RAW: u32 = 1;
    // (`rest[..10]` are the view's first ten words: format, dimension, mapping, a pad, the first
    // element's two, the count, the stride and the flags.)
    let raw = !unordered
        && !is_handle
        && resource[0] == BUFFER
        && rest[0] == R32_TYPELESS
        && rest[1] == BUFFER
        && rest[4] == 0
        && rest[5] == 0
        && rest[7] == 0
        && rest[8] == RAW;
    if raw { rest[6] } else { 0 }
}

/// The title address and the dwords of the raw shader view of placed memory that the record words
/// name whole, `None` for every other record. A shape's answer is kept by the thread: shapes are
/// never changed or taken back once numbered.
pub(crate) fn window_record([tag, i, generation]: [u32; 3]) -> Option<(u64, u32)> {
    if tag != VIEW_TAG || generation >> KIND_SHIFT != PLACED {
        return None;
    }
    const KEPT: usize = 64;
    thread_local! {
        /// `(number + 1) << 32 | dwords` of the shapes met, by number.
        static DWORDS: [std::cell::Cell<u64>; KEPT] = const { [const { std::cell::Cell::new(0) }; KEPT] };
    }
    let payload = payload(i, generation);
    let number = (payload >> PLACED_ADDRESS_BITS) as u32;
    let dwords = DWORDS.with(|kept| {
        let kept = &kept[number as usize % KEPT];
        let held = kept.get();
        if held >> 32 == u64::from(number) + 1 {
            return Some(held as u32);
        }
        let shape = registry_lines().and_then(|lines| lines.shape(number)).or_else(|| views_read().shapes.get(number as usize))?;
        let dwords = window_dwords(&shape);
        kept.set((u64::from(number) + 1) << 32 | u64::from(dwords));
        Some(dwords)
    })?;
    (dwords != 0).then_some((payload & ((1 << PLACED_ADDRESS_BITS) - 1), dwords))
}

/// The record words that name the view of placed memory at `address` with
/// shape number `shape`.
fn placed_words(shape: u32, address: u64) -> [u32; 2] {
    kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address)
}

/// The view of placed memory of `shape` at the address whose low bits are `low`.
fn placed_view(&(unordered, is_handle, resource, rest): &Shape, low: u64) -> View {
    let address = if is_handle { low | crate::mips::HANDLE } else { low };
    let mut desc = [0u32; 16];
    desc[..10].copy_from_slice(&rest[..10]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    desc[12..].copy_from_slice(&rest[10..]);
    View::Placed(unordered, resource, desc)
}

impl Views {
    fn new(hash_index: bool, compact_shapes: bool) -> Self {
        Self {
            list: Vec::new(),
            index: compact::Index::new(hash_index),
            by_resource: std::collections::BTreeMap::new(),
            free: Vec::new(),
            shapes: compact::Shapes::new(compact_shapes),
            shape_index: compact::Index::new(compact_shapes),
            ownerless: std::collections::VecDeque::new(),
            lines: Box::leak(Box::new(lines::Lines::new())),
        }
    }

    fn shape_number(&self, shape: &Shape) -> Option<u32> {
        self.shape_index.get(shape, |i| self.shapes.get(i as usize).as_ref() == Some(shape))
    }

    /// The number of `shape`, a new one if it is not there yet; `None` when
    /// the shapes are full (the view is then a table entry).
    fn shape(&mut self, shape: Shape) -> Option<u32> {
        if let Some(at) = self.shape_number(&shape) {
            return Some(at);
        }
        if self.shapes.len() >= SHAPES {
            VIEW_FILL[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return None;
        }
        let at = self.shapes.len() as u32;
        self.shapes.push(shape);
        self.shape_index.insert(shape, at);
        self.lines.remember_shape(at, &shape);
        VIEW_FILL[0].store(self.shapes.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Some(at)
    }

    /// The view of placed memory [`placed_words`] named.
    fn placed_of(&self, i: u32, generation: u32) -> Option<View> {
        let payload = payload(i, generation);
        let low = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
        let shape = self.shapes.get((payload >> PLACED_ADDRESS_BITS) as usize)?;
        Some(placed_view(&shape, low))
    }

    /// The record words of `view` as a table entry, if it has one.
    fn entry_of(&self, view: &View) -> Option<[u32; 2]> {
        let i = self.index_of(view)?;
        Some([i, self.list[i as usize].1])
    }

    fn index_of(&self, view: &View) -> Option<u32> {
        self.index.get(view, |i| self.list.get(i as usize).is_some_and(|(v, _)| v == view))
    }

    /// The record words of `view` as a table entry: its entry (a new or a
    /// freed one if the view is not there yet) and that entry's generation.
    fn entry(&mut self, view: View) -> [u32; 2] {
        self.entry_kept(view, ownerless_cap())
    }

    /// [`entry`](Self::entry), keeping at most `cap` entries of views
    /// without a resource (0: all).
    fn entry_kept(&mut self, view: View, cap: usize) -> [u32; 2] {
        let ownerless = view.resources() == [0, 0] && matches!(view, View::Constant(..) | View::Placed(..));
        let existing = self.index_of(&view);
        let fresh = existing.is_none();
        let words = self.entry_made(view, existing);
        if ownerless && fresh {
            self.ownerless.push_back((words[0], words[1]));
            while cap != 0 && self.ownerless.len() > cap {
                let (i, generation) = self.ownerless.pop_front().expect("longer than cap");
                self.free_ownerless(i, generation);
            }
            VIEW_FILL[1].store(self.ownerless.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        words
    }

    /// Frees entry `i` if it still holds the view it had at `generation`
    /// (it may have been freed and made again for another view since).
    fn free_ownerless(&mut self, i: u32, generation: u32) {
        let Some((view, current)) = self.list.get(i as usize).cloned() else {
            return;
        };
        if current != generation || self.index_of(&view) != Some(i) {
            return;
        }
        self.index.remove(&view, i);
        self.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
        self.lines.publish(i, self.list[i as usize].1, &view);
        VIEWS_GONE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.free.push(i);
    }

    fn entry_made(&mut self, view: View, existing: Option<u32>) -> [u32; 2] {
        let i = match existing {
            Some(i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = view.clone();
                        self.lines.publish(i, self.list[i as usize].1, &view);
                        i
                    }
                    None => {
                        self.list.push((view.clone(), 1));
                        let i = self.list.len() as u32 - 1;
                        self.lines.publish(i, 1, &view);
                        i
                    }
                };
                for r in view.resources().into_iter().filter(|&r| r != 0) {
                    self.by_resource.entry(r).or_default().push(i);
                }
                self.index.insert(view, i);
                i
            }
        };
        [i, self.list[i as usize].1]
    }

    fn lookup(&self, i: u32, generation: u32) -> Option<View> {
        let (view, current) = self.list.get(i as usize)?;
        (*current == generation).then(|| view.clone())
    }

    /// Whether [`Registry::lookup`] finds a view.
    fn holds(&self, i: u32, generation: u32) -> bool {
        self.list.get(i as usize).is_some_and(|(_, current)| *current == generation)
    }

    fn forget_resource(&mut self, resource: usize) {
        let Some(entries) = self.by_resource.remove(&resource) else {
            return;
        };
        for i in entries {
            let (view, generation) = self.list[i as usize].clone();
            // Entries freed through a view's other resource may hold another
            // view by now.
            if self.index_of(&view) != Some(i) || !view.resources().contains(&resource) {
                continue;
            }
            self.index.remove(&view, i);
            self.list[i as usize].1 = ((generation + 1) & GENERATIONS).max(1);
            self.lines.publish(i, self.list[i as usize].1, &view);
            VIEWS_GONE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.free.push(i);
        }
    }
}

/// The two words that name `view` in a record: the view itself where its
/// kind allows ([`Views`]), else its table entry.
fn words_for(view: View) -> [u32; 2] {
    if inline() {
        match &view {
            View::Constant(address, size) => {
                if let Some(words) = constant_words(*address, *size) {
                    #[cfg(feature = "diagnostics")]
                    NAMED_WHOLE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return words;
                }
            }
            View::Placed(unordered, resource, desc) => {
                let (shape, address) = shape_of(*unordered, resource, desc);
                if address >> PLACED_ADDRESS_BITS == 0 {
                    // Nearly every placed view has a shape this thread made before.
                    let number = seen::number(&shape, || {
                        let known = views_read().shape_number(&shape);
                        known.or_else(|| views_write().shape(shape))
                    });
                    if let Some(shape) = number {
                        #[cfg(feature = "diagnostics")]
                        NAMED_WHOLE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return placed_words(shape, address);
                    }
                }
            }
            _ => {}
        }
    }
    // A view written before keeps its entry and generation.
    if let Some(words) = views_read().entry_of(&view) {
        return words;
    }
    views_write().entry(view)
}

fn views_read() -> crate::sharded::ReadGuard<'static, Views> {
    match VIEWS.try_read() {
        Ok(views) => views,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let views = VIEWS.read().unwrap_or_else(|e| e.into_inner());
            waited(1, started);
            views
        }
    }
}

fn views_write() -> crate::sharded::WriteGuard<'static, Views> {
    VIEWS.write().unwrap_or_else(|e| e.into_inner())
}

/// For the memory line: the distinct views kept ([`Views`]), those of them
/// free for reuse, and the bytes the table and its index hold for them (an
/// estimate: an entry of the table, and one of the index with its share of
/// a tree node; the shapes likewise); then the entries that are constant
/// buffer views and views of placed memory (those that did not fit a
/// record, or all of them with `VICTORY_VIEW_INLINE=0`), the shapes of
/// placed views kept, and the views named whole in their records since the
/// start: constant buffer views, views of placed memory.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn views_kept() -> [u64; 8] {
    use std::sync::atomic::Ordering::Relaxed;
    let views = views_read();
    let each = size_of::<(View, u32)>() as u64;
    if let Some((records, wide, records_bytes, wide_bytes)) = views.shapes.compact_backing() {
        tracing::info!(records, wide, records_bytes, wide_bytes, "compact placed shapes: inline records and full-shape fallback backing");
    }
    let (mut constants, mut placed) = (0, 0);
    for (view, _) in &views.list {
        match view {
            View::Constant(..) => constants += 1,
            View::Placed(..) => placed += 1,
            _ => {}
        }
    }
    [
        views.list.len() as u64,
        views.free.len() as u64,
        views.list.capacity() as u64 * each
            + views.index.bytes()
            + views.shapes.bytes()
            + views.shape_index.bytes(),
        constants,
        placed,
        views.shapes.len() as u64,
        NAMED_WHOLE[0].load(Relaxed),
        NAMED_WHOLE[1].load(Relaxed),
    ]
}

impl View {
    /// The resource objects the view names.
    fn resources(&self) -> [usize; 2] {
        match *self {
            View::Shader(r, _) => [r, 0],
            View::Unordered(r, counter, _) => [r, counter],
            _ => [0, 0],
        }
    }

    /// The texture object the view is of, if that texture has no host copy
    /// yet (`crate::resource::host_waits`): a slot written with such a
    /// view is left null until the texture is first used.
    #[cfg(windows)]
    fn waiting_texture(&self) -> Option<usize> {
        match *self {
            View::Shader(r, _) | View::Unordered(r, _, _)
                if crate::resource::host_waits(r as This) =>
            {
                Some(r)
            }
            _ => None,
        }
    }
}

/// Title slots (their handles) written with a view of a texture object
/// that had no host copy then, by texture. A title texture gets its host
/// copy on first use (`resource.rs` `Hosted`), and the title
/// writes each texture's views into its view heap when it creates the
/// texture: making those host slots would make every host copy at once.
/// They are made when the texture is: translated shaders index the heap
/// directly, so a slot is not always made again by the draw that reads it.
#[cfg(windows)]
static WAITING: std::sync::Mutex<std::collections::BTreeMap<usize, Vec<u64>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Textures given their host copy since [`make_waiting`] last ran.
#[cfg(windows)]
static MADE_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Title texture `resource` was given its host copy (called under that
/// texture's own lock: nothing else is locked here).
#[cfg(windows)]
pub(crate) fn texture_made(resource: usize) {
    MADE_LATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(resource);
}

/// The slot at `handle` was written with a view of texture `resource`,
/// which has no host copy: it waits for one.
#[cfg(windows)]
fn remember_waiting(waiting: &mut std::collections::BTreeMap<usize, Vec<u64>>, resource: usize, handle: u64) -> usize {
    let slots = waiting.entry(resource).or_default();
    if !slots.contains(&handle) {
        slots.push(handle);
    }
    slots.len()
}

#[cfg(all(test, windows))]
mod lazy_waiting_recovery_tests {
    use super::remember_waiting;

    #[test]
    fn failed_draw_registration_remembers_each_slot_once_for_later_creation() {
        let mut waiting = std::collections::BTreeMap::new();
        let texture = 0x100_001usize;
        assert_eq!(remember_waiting(&mut waiting, texture, 0x200_000), 1);
        assert_eq!(remember_waiting(&mut waiting, texture, 0x200_000), 1);
        assert_eq!(remember_waiting(&mut waiting, texture, 0x200_020), 2);
        assert_eq!(remember_waiting(&mut waiting, texture + 1, 0x200_000), 1);
        assert_eq!(waiting.remove(&texture), Some(vec![0x200_000, 0x200_020]));
        assert_eq!(waiting.get(&(texture + 1)), Some(&vec![0x200_000]));
    }
}

#[cfg(windows)]
fn wait_for_inner(resource: usize, handle: u64, eager: bool) {
    // Ordinary waiting slots retain the existing eager threshold. A draw
    // whose host allocation just failed must NOT try that allocation again
    // from this registration: it waits for a separate successful creation.
    const MOST: usize = 64;
    let many = {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        remember_waiting(&mut waiting, resource, handle) > MOST
    };
    if eager && many {
        // Makes it, and notes it made.
        let _ = crate::resource::host_copy(resource as This);
    } else if !crate::resource::host_waits(resource as This) {
        // Made by another thread since the slot was looked at: that making
        // may have been taken by `make_waiting` before this slot was noted.
        texture_made(resource);
    }
}

#[cfg(windows)]
fn wait_for(resource: usize, handle: u64) {
    wait_for_inner(resource, handle, true);
}

/// A draw tried a host view before the host could allocate its texture.
/// Remember the slot, but never force another allocation on this path.
/// `texture_made` will announce the next successful creation.
#[cfg(windows)]
fn wait_after_failed_draw(resource: usize, handle: u64) {
    wait_for_inner(resource, handle, false);
}

/// Makes the host slots that waited for a texture's host copy, for the
/// textures made since the last call. Called before a submission runs, by
/// the thread that submits: a slot is read when a list runs.
#[cfg(windows)]
pub(crate) fn make_waiting() {
    let made = std::mem::take(&mut *MADE_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in made {
        let handles = WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&resource);
        for handle in handles.into_iter().flatten() {
            // Only if the slot still holds a view of that texture: the
            // title may have written it since (and a view of another
            // texture without a host copy must go on waiting).
            // (Looked up first: the handle is read only while its heap is
            // there.)
            // (The heap stays while the lock is held: `mirror`.)
            let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
            let Some(&(_, _, at)) = heaps.iter().find(|&&(start, end, _)| (start..end).contains(&handle)) else {
                continue;
            };
            // SAFETY: a registered heap, live while the lock is held.
            let heap = unsafe { &*(at as *const Heap) };
            let Some(index) = heap.index(handle) else {
                continue;
            };
            let same = match view(handle) {
                Some(View::Shader(r, _) | View::Unordered(r, _, _)) => r == resource,
                _ => false,
            };
            if same && let Some(Some(host)) = heap.host.get() {
                host.mirror_texture_created(index, handle);
            }
        }
    }
}

fn record(handle: u64, view: View) {
    if handle == 0 {
        return;
    }
    #[cfg(windows)]
    if crate::draw::native_census::on() {
        crate::draw::native_census::made(&view);
    }
    #[cfg(windows)]
    let constant = match view {
        View::Constant(address, size) if crate::draw::native::on() => Some((address, size)),
        _ => None,
    };
    // Placed views have no resource identity in their record: when the
    // title explicitly creates another at the same address and shape, the
    // identical key may otherwise leave the previous host resource bound.
    #[cfg(windows)]
    let placed_created = matches!(view, View::Placed(..));
    let [i, generation] = words_for(view);
    // SAFETY: the handle is a descriptor slot, at least 16 bytes.
    unsafe { (handle as *mut [u32; 3]).write_unaligned([VIEW_TAG, i, generation]) };
    #[cfg(windows)]
    if let Some((address, size)) = constant {
        let words = crate::draw::native::constant_made(address, size, [i, generation]);
        // SAFETY: a record of a buffer view is 32 bytes; the title copies them all.
        unsafe { ((handle + 12) as *mut [u32; 5]).write_unaligned(words) };
    }
    #[cfg(windows)]
    mirror(handle, placed_created);
}

/// The title released `resource`: the views naming it go stale.
pub(crate) fn forget(resource: usize) {
    #[cfg(windows)]
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&resource);
    views_write().forget_resource(resource);
}

/// How many views of the registry were freed, or went stale with their
/// resource, since the start: a record's view named before is the same while
/// this stands (`VICTORY_HEAP_INCREMENTAL`).
static VIEWS_GONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`VIEWS_GONE`].
pub(crate) fn views_gone() -> u64 {
    VIEWS_GONE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `VICTORY_LT_VIEW_CACHE=1` (off by default; live with `VICTORY_AB` in `ab`
/// builds): the view a record of a table entry names, remembered by the
/// thread (256 places, by the record's two words) so that the shared table of
/// views is read (a shard of its lock, and the walk to the entry) once, not at
/// every slot of every table of every draw. Valid because an entry's
/// `generation` is bumped when the entry is freed (`forget`: `list[i].1`
/// moves on, and the view of a reused entry is another one under the new
/// number), so `(i, generation)` names one view for as long as no entry has
/// been freed; the cache is also dropped whenever [`views_gone`] moved (any
/// entry freed anywhere), which covers the wrap of the generation count and
/// an entry freed through its view's other resource. A look that finds the
/// generation no longer current is not kept. The race that is left is the
/// locked path's own: the entry may be freed just after the answer.
fn view_cached(i: u32, generation: u32) -> Option<View> {
    type Cache = (u64, Vec<Option<(u32, u32, View)>>);
    thread_local! {
        static CACHE: std::cell::RefCell<Cache> = const { std::cell::RefCell::new((0, Vec::new())) };
    }
    const PLACES: usize = 256;
    let gone = views_gone();
    let place = (i.wrapping_mul(0x9E37_79B1) ^ generation.wrapping_mul(0x85EB_CA6B)) as usize >> 8 & (PLACES - 1);
    let hit = CACHE.try_with(|c| {
        let mut c = c.borrow_mut();
        if c.0 != gone || c.1.len() != PLACES {
            c.0 = gone;
            c.1.clear();
            c.1.resize(PLACES, None);
        }
        match &c.1[place] {
            Some((ci, cg, view)) if (*ci, *cg) == (i, generation) => Some(view.clone()),
            _ => None,
        }
    });
    if let Ok(Some(view)) = hit {
        return Some(view);
    }
    let found = entry_lookup(i, generation)?;
    let _ = CACHE.try_with(|c| {
        let mut c = c.borrow_mut();
        if c.0 == gone && c.1.len() == PLACES {
            c.1[place] = Some((i, generation, found.clone()));
        }
    });
    Some(found)
}

/// The view the record words `i` and `generation` name: the one they hold
/// whole, or the view of entry `i` if `generation` is still its own.
pub(crate) fn view_at(i: u32, generation: u32) -> Option<View> {
    match generation >> KIND_SHIFT {
        0 if crate::asked_for!("VICTORY_LT_VIEW_CACHE") => view_cached(i, generation),
        0 => entry_lookup(i, generation),
        CONSTANT => Some(constant_of(i, generation)),
        PLACED => placed_lookup(i, generation),
        _ => None,
    }
}

/// Whether [`view_at`] of the record key `key` ([`host::HostHeap::record_key`]) would name a view, without the view
/// being built: one held whole in the record (placed memory, a constant buffer) always does, a table entry's while the
/// generation is the entry's own.
pub(crate) fn view_lives(key: u64) -> bool {
    let (i, generation) = (key as u32, (key >> 32) as u32);
    match generation >> KIND_SHIFT {
        0 => registry_lines().and_then(|lines| lines.holds(i, generation)).unwrap_or_else(|| views_read().holds(i, generation)),
        CONSTANT | PLACED => true,
        _ => false,
    }
}

/// Resolve the exact producer records of a direct batch. Equal consecutive
/// producer identities (including generation) share the already resolved
/// result, without a new map or a retained registry reference.
#[cfg(any(windows, test))]
fn resolve_direct_records(
    records: &[Option<[u32; 3]>],
    output: &mut [Option<View>],
    mut registry: impl FnMut(u32, u32) -> Option<View>,
) {
    debug_assert_eq!(records.len(), output.len());
    let mut previous: Option<usize> = None;
    for (at, record) in records.iter().copied().enumerate() {
        let Some(words @ [tag, i, generation]) = record else {
            output[at] = None;
            continue;
        };
        if let Some(prior) = previous.filter(|&prior| records[prior] == Some(words)) {
            output[at] = output[prior].clone();
        } else {
            output[at] = match (tag, generation >> KIND_SHIFT) {
                (VIEW_TAG, CONSTANT) => Some(constant_of(i, generation)),
                (VIEW_TAG, 0 | PLACED) => registry(i, generation),
                _ => None,
            };
        }
        previous = Some(at);
    }
}

/// Resolve already-published direct slot identities under at most one
/// registry read guard. No resource creation, readiness work or driver
/// calls occur while it is held. Only cloned Views escape.
#[cfg(windows)]
pub(crate) fn views_at_direct(records: &[Option<[u32; 3]>], output: &mut [Option<View>]) {
    if crate::asked_for!("VICTORY_LT_VIEW_CACHE") {
        resolve_direct_records(records, output, view_at);
    } else if registry_lines().is_some() {
        // Each record from its line, no lock for the chunk: the lock is taken only by one a
        // line did not answer.
        resolve_direct_records(records, output, |i, generation| match generation >> KIND_SHIFT {
            0 => entry_lookup(i, generation),
            PLACED => placed_lookup(i, generation),
            _ => None,
        });
    } else {
        let mut views = None;
        resolve_direct_records(records, output, |i, generation| {
            let views = views.get_or_insert_with(views_read);
            match generation >> KIND_SHIFT {
                0 => views.lookup(i, generation),
                PLACED => views.placed_of(i, generation),
                _ => None,
            }
        });
    }
}

/// Whether `words` starts with `VIEW_TAG`.
#[inline]
pub(crate) fn is_view_tag(words: [u32; 3]) -> bool {
    words[0] == VIEW_TAG
}

/// If `words` is an inline constant-buffer record, returns `(address, size)` without touching
/// the views table or title memory again.
#[inline]
pub(crate) fn inline_constant(words: [u32; 3]) -> Option<(u64, u32)> {
    (words[0] == VIEW_TAG && words[2] >> KIND_SHIFT == CONSTANT).then(|| match constant_of(words[1], words[2]) {
        View::Constant(address, size) => (address, size),
        _ => unreachable!(),
    })
}

/// The words of the record at `handle`, if they are a view's.
/// The exact words consumed by materialization must be observed too: a
/// fresh table's first (key) read can see A, its uncached listed-entry read
/// can see B, and the slot can return to A before THIN_VERIFY runs. This
/// includes a missing view, which is still an observation of the slot.
pub(crate) fn record_at(handle: u64) -> Option<[u32; 3]> {
    record_at_observing(handle, crate::list::thin::looked_at)
}

pub(crate) fn record_at_observing(handle: u64, observe: impl FnOnce(u64, [u32; 3])) -> Option<[u32; 3]> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let words = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
    observe(handle, words);
    (words[0] == VIEW_TAG).then_some(words)
}

/// The view recorded at `handle`, if one is (and its resource is alive).
pub(crate) fn view(handle: u64) -> Option<View> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let [tag, i, generation] = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
    crate::list::thin::looked_at(handle, [tag, i, generation]);
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

/// A description of `N` words, if the title passes one.
fn words<const N: usize>(desc: *const [u32; N]) -> Option<[u32; N]> {
    // SAFETY: the title passes a description or null.
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

/// Device method.
pub(crate) extern "system" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    if let Some([lo, hi, size, _]) = words(desc) {
        let address = u64::from(lo) | u64::from(hi) << 32;
        crate::port_cbv::cbv_made(address, size);
        record(handle, View::Constant(address, size));
    } else {
        // A null description makes a null view: the slot keeps no record of
        // an older constant buffer view, which a later copy of the slot or
        // a draw would otherwise still read (idea from the RAZDA4A-XEN
        // fork, its issue 2449).
        clear_record(handle);
    }
}

/// Clears the record at `handle`, a descriptor slot of the title's heap
/// (the same 12 bytes [`record`] writes), and lets the host heap, if the
/// slot is in a shader-visible one, drop its view. Not called with a slot
/// that is not one: zero is no slot. [`mirror`] makes no view of a cleared
/// record; it only makes a view that was made before null.
fn clear_record(handle: u64) {
    if handle == 0 {
        return;
    }
    // SAFETY: the handle is a descriptor slot, at least 16 bytes (as in
    // `record`).
    unsafe { (handle as *mut [u32; 3]).write_unaligned([0; 3]) };
    #[cfg(windows)]
    mirror(handle, false);
}

/// A title record naming `view` at `handle`, for the test on the card.
#[cfg(all(test, windows))]
pub(crate) fn record_for_test(handle: u64, view: View) {
    record(handle, view);
}

/// Device method.
pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    record(handle, View::Shader(resource as usize, words(desc)));
}

/// Device method.
pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let view = View::Unordered(resource as usize, counter as usize, words(desc));
    record(handle, view);
}

/// Copy only the fields of a placed resource description. Padding can differ
/// between two views of the same texture and the caller may leave it unwritten.
fn placed_resource_words(desc: *const [u32; 14]) -> Option<[u32; 14]> {
    if desc.is_null() {
        return None;
    }
    let src = desc.cast::<u32>();
    let mut fields = [0; 14];
    // SAFETY: the caller supplies a 56-byte ResourceDesc, possibly unaligned.
    // Dimension occupies word 0. Alignment through Flags occupy words 2..13.
    unsafe {
        fields[0] = src.read_unaligned();
        fields[2..13].copy_from_slice(&src.add(2).cast::<[u32; 11]>().read_unaligned());
    }
    Some(fields)
}

/// The words of a placed view's description with those its kind does not
/// use set to zero. The first ten words are the PC's view description: for a
/// shader resource view, the format, the dimension, the component mapping,
/// a word of padding (the union that follows starts on 8 bytes) and the
/// union's six words; for an unordered access view, the format, the
/// dimension and the union's eight words. Each dimension uses only the head
/// of the union, and the title leaves the rest unwritten: run vt-shapes saw
/// 131,392 values in word 3 and 36,413 in word 9 of a million shapes, each
/// a new shape for the same view. Words 10 and on (the address and the
/// console's own fields) are kept; an unknown dimension keeps all.
fn placed_view_words(desc: *const [u32; 16], unordered: bool) -> Option<[u32; 16]> {
    let mut d = words(desc)?;
    // Words of the union each dimension uses (D3D12_BUFFER_SRV and the like).
    let (start, used) = if unordered {
        // D3D12_UAV_DIMENSION: buffer, 1D, 1D array, 2D, 2D array, 2D MS,
        // 2D MS array, 3D.
        const USED: [usize; 9] = [0, 7, 1, 3, 2, 4, 0, 2, 3];
        (2, USED.get(d[1] as usize).copied())
    } else {
        // D3D12_SRV_DIMENSION: buffer, 1D, 1D array, 2D, 2D array, 2D MS,
        // 2D MS array, 3D, cube, cube array, acceleration structure.
        const USED: [usize; 12] = [0, 5, 3, 5, 4, 6, 0, 2, 3, 3, 5, 2];
        (4, USED.get(d[1] as usize).copied())
    };
    if let Some(used) = used.filter(|_| d[1] != 0) {
        if !unordered {
            d[3] = 0;
        }
        d[start + used..10].fill(0);
    }
    Some(d)
}

/// Device methods 0x230 and 0x238: shader resource and unordered access
/// views of memory the title placed itself, `(resource desc, view desc,
/// handle)`.
pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::sampled(crate::announce::Category::Textures, "make a placed shader view", handle as usize, 0);
    if let (Some(resource), Some(desc)) = (placed_resource_words(resource), placed_view_words(desc, false)) {
        // A view writer that names a mip handle where the address was
        // (`crate::mips`, `VICTORY_STREAM_PAGER`): counted as such.
        #[cfg(windows)]
        if crate::mips::is_handle(u64::from(desc[10]) | u64::from(desc[11]) << 32) && crate::mips::on() {
            crate::mips::view_of(&resource, &desc, handle, true);
            return;
        }
        // A view in a resource's chunk of the streaming arena is counted
        // (`crate::mips::arena_texture`, must be none: loaded textures are at
        // their handles).
        #[cfg(windows)]
        if crate::mips::on() {
            let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            if crate::pieces::in_arena(at as usize, 1) {
                crate::mips::arena_texture(at, true, &resource);
            }
        }
        record(handle, View::Placed(false, resource, desc));
    }
}

/// The title slot `handle` holds `view`, a view of a mip handle
/// (`crate::mips::view_of`): recorded as any view, and its host slots made
/// from the handle's texture (`crate::texevents`).
#[cfg(windows)]
pub(crate) fn write_mip_view(handle: u64, view: View) {
    record(handle, view);
}

/// Makes again the host slot behind the title slot `handle` from the record
/// there, if a shader-visible heap holds it: a slot of a mip handle whose
/// texture changed (`crate::texevents::due`).
#[cfg(windows)]
pub(crate) fn remake(handle: u64) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let Some(&(_, _, at)) = heaps.iter().find(|&&(start, end, _)| (start..end).contains(&handle)) else {
        return;
    };
    // SAFETY: a registered heap, live while the lock is held.
    let heap = unsafe { &*(at as *const Heap) };
    if let (Some(index), Some(Some(host))) = (heap.index(handle), heap.host.get()) {
        host.remake(index, handle);
    }
}

pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::announce::sampled(crate::announce::Category::Textures, "make a placed unordered view", handle as usize, 0);
    if let (Some(resource), Some(desc)) = (placed_resource_words(resource), placed_view_words(desc, true)) {
        record(handle, View::Placed(true, resource, desc));
    }
}

/// Device method.
pub(crate) extern "system" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::Sampler(desc));
    }
}

/// Device method 0x1e8.
pub(crate) extern "system" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::ConsoleSampler(desc));
    }
}

/// Device method: `count` descriptors of `kind` from `src` to `dst`.
pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let Some(step) = increment(kind).map(u64::from) else {
        return;
    };
    if kind == RTV_KIND && count > 1 {
        RTV_MULTI_COPIES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        RTV_MULTI_COPIES[1].fetch_add(u64::from(count), std::sync::atomic::Ordering::Relaxed);
    }
    if dst != 0 && src != 0 {
        // SAFETY: both ranges are descriptor slots the title owns.
        unsafe { copy_slots(count, dst, src, step) };
        #[cfg(windows)]
        for i in 0..u64::from(count) {
            mirror(dst + i * step, false);
        }
    }
}

/// The bytes of `count` descriptors of `step` bytes each, contiguous, as
/// the title's own inline copy moves them.
///
/// # Safety
/// Both ranges hold `count * step` bytes.
unsafe fn copy_slots(count: u32, dst: u64, src: u64, step: u64) {
    let len = (u64::from(count) * step) as usize;
    // SAFETY: the caller's.
    #[cfg(windows)]
    unsafe {
        crate::titlewrite::put(dst as *mut u8, src as *const u8, len)
    };
    // SAFETY: the caller's.
    #[cfg(not(windows))]
    unsafe {
        std::ptr::copy(src as *const u8, dst as *mut u8, len)
    };
}

/// Device method: ranges of descriptors (start and count each) gathered
/// from the sources and scattered to the destinations, in order.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let Some(step) = increment(kind) else {
        return;
    };
    // Each range as (start, count); a null size array means one descriptor
    // per range.
    let ranges = |n: u32, starts: *const u64, sizes: *const u32| -> Vec<(u64, u32)> {
        (0..n as usize)
            .map(|i| {
                // SAFETY: the title passes `n` starts and sizes (or null sizes).
                unsafe {
                    (
                        *starts.add(i),
                        if sizes.is_null() { 1 } else { *sizes.add(i) },
                    )
                }
            })
            .collect()
    };
    if dst_starts.is_null() || src_starts.is_null() {
        return;
    }
    let src = ranges(src_ranges, src_starts, src_sizes);
    let mut dst = ranges(dst_ranges, dst_starts, dst_sizes).into_iter();
    let (mut to, mut room) = dst.next().unwrap_or((0, 0));
    for (mut from, mut left) in src {
        while left > 0 {
            while room == 0 {
                let Some(next) = dst.next() else { return };
                (to, room) = next;
            }
            let n = left.min(room);
            copy_simple(std::ptr::null(), n, to, from, kind);
            let bytes = u64::from(n) * u64::from(step);
            (to, from, room, left) = (to + bytes, from + bytes, room - n, left - n);
        }
    }
}

/// The view recorded at `handle`, if one is.
pub(crate) fn rtv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, RTV_TAG)
}

/// The depth view recorded at `handle`, if one is.
pub(crate) fn dsv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, DSV_TAG)
}

fn tagged_record(handle: u64, tag: u32) -> Option<RtvRecord> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let record = unsafe { (crate::native_r2::seen(handle) as *const RtvRecord).read_unaligned() };
    (record.tag == tag).then_some(record)
}

/// Device method.
pub(crate) extern "system" fn create_heap(
    _: This,
    desc_ptr: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) = increment(desc.kind).map(|i| u64::from(i) * u64::from(desc.count.max(1)))
    else {
        return E_INVALIDARG;
    };
    // SAFETY: read only as a hint: a title that passes the plain
    // description has its own stack or data after it.
    let placement = unsafe { desc_ptr.add(1).cast::<Placement>().read_unaligned() };
    // shortcut: a placement is recognised by its size matching the count,
    // since the plain and extended descriptions share the slot and the
    // interface version; find the flag that tells them apart if a title
    // trips over this.
    let placed = placement.address != 0 && placement.size == size;
    tracing::debug!(?desc, placed, "descriptor heap");
    let (start, memory) = if placed {
        if placement.address.checked_add(size).is_none() {
            return E_INVALIDARG;
        }
        (placement.address, None)
    } else {
        match Memory::zeroed(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(hr) => return hr,
        }
    };
    let visible = desc.flags & SHADER_VISIBLE != 0 && matches!(desc.kind, VIEWS_KIND | SAMPLERS);
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start,
        memory,
        #[cfg(windows)]
        host: std::sync::OnceLock::new(),
        #[cfg(windows)]
        pending: Default::default(),
        #[cfg(windows)]
        written: (placed && visible)
            .then(|| crate::watch::track(start as usize, size as usize, true))
            .flatten(),
    });
    #[cfg(all(windows, feature = "diagnostics"))]
    if placed {
        crate::origin::heap(start as usize, size as usize, visible);
    }
    // Renderer port #2: the title's own stores tell this heap's slots.
    #[cfg(windows)]
    if placed && visible && desc.kind == VIEWS_KIND {
        crate::port_descriptors::adopt(start, desc.count);
        crate::draw::native::heap_placed(start);
    }
    #[cfg(windows)]
    if visible {
        let at = std::ptr::from_ref::<Heap>(&heap) as usize;
        let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
        heaps.push((start, start + size, at));
    }
    #[cfg(not(windows))]
    let _ = visible;
    object::hand_out(DESCRIPTOR_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &HEAP_IIDS).then_some(this);
    object::answer(DESCRIPTOR_HEAP, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "system" fn desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(heap(this).desc) };
    }
}
/// The same address for the CPU and the GPU start.
extern "system" fn start(this: This) -> u64 {
    heap(this).start
}

/// IUnknown 3, object 4, device child 1, heap 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = desc as *const (); // 0x40
    f[9] = start as *const (); // 0x48 CPU
    f[10] = start as *const (); // 0x50 GPU
    Table(f)
};

#[cfg(all(test, windows))]
mod sync_bench;

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;
    use crate::object::{S_OK, slot};

    /// What newer titles pass; tests use it throughout, so that reading the
    /// placement stays inside the value.
    #[repr(C)]
    struct Extended(HeapDesc, Placement);

    fn create(desc: HeapDesc, placement: Placement, out: &mut This) -> HRESULT {
        let extended = Extended(desc, placement);
        create_heap(std::ptr::null(), &extended.0, &HEAP_IIDS[0], out)
    }

    /// A copy of three render target views at the console's stride puts
    /// each record at its slot (constructed bytes, stride passed in).
    #[test]
    fn three_rtv_copy_lands_each_record_at_its_slot() {
        const STEP: usize = 112;
        let mut src = vec![0u8; 3 * STEP + 16];
        let mut dst = vec![0u8; 3 * STEP + 16];
        for i in 0..3 {
            src[i * STEP..i * STEP + 8].copy_from_slice(&[i as u8 + 1; 8]);
            src[(i + 1) * STEP - 1] = 0xa0 + i as u8;
        }
        // SAFETY: both buffers hold the 3 * 112 bytes the copy moves.
        unsafe { copy_slots(3, dst.as_mut_ptr() as u64, src.as_ptr() as u64, STEP as u64) };
        for i in 0..3 {
            assert_eq!(dst[i * STEP..i * STEP + 8], [i as u8 + 1; 8]);
            assert_eq!(dst[(i + 1) * STEP - 1], 0xa0 + i as u8);
        }
        assert_eq!(dst[3 * STEP..], [0u8; 16]);
        assert_eq!(increment(RTV_KIND), Some(rtv_stride()));
    }

    #[cfg(windows)]
    #[test]
    fn raw_heap_sync_stops_before_dynamic_host_slots() {
        let start = 0x1000usize;
        let step = 32;
        let capped = 5;
        assert_eq!(
            changed_slots(
                start + 3 * step + 4,
                start + 4 * step + 8,
                start,
                step as u64,
                capped
            ),
            3..5
        );
        assert_eq!(
            changed_slots(
                start + 6 * step,
                start + 9 * step,
                start,
                step as u64,
                capped
            ),
            5..5
        );
    }

    #[test]
    fn uncached_record_materialization_reports_exact_positive_and_negative_words() {
        let mut slot = [0u32; 8];
        let handle = slot.as_mut_ptr() as u64;
        let a = [VIEW_TAG, 1, 2];
        let b = [VIEW_TAG, 3, 4];
        let missing = [0, 5, 6];
        for intermediate in [b, missing] {
            let mut observed = Vec::new();
            // The fresh-table key already observed A. An uncached listed
            // entry (e.g. k >= 64) now consumes a second observation.
            slot[..3].copy_from_slice(&a);
            observed.push((handle, a));
            slot[..3].copy_from_slice(&intermediate);
            let actual = record_at_observing(handle, |at, words| observed.push((at, words)));
            assert_eq!(actual, (intermediate[0] == VIEW_TAG).then_some(intermediate));
            slot[..3].copy_from_slice(&a);
            let submitted = record_at_observing(handle, |_, _| {});
            assert_eq!(submitted, Some(a));
            assert_eq!(observed, [(handle, a), (handle, intermediate)]);
            assert!(!observed.iter().all(|&(at, words)| at == handle && words == submitted.unwrap()));
        }
        assert_eq!(record_at_observing(0, |_, _| panic!("no slot at zero")), None);
    }

    /// A constant buffer view written with a null description empties the
    /// slot it was written to, and a null at handle 0 does nothing.
    #[test]
    fn a_null_constant_buffer_view_clears_the_slot() {
        let desc = HeapDesc { kind: VIEWS_KIND, count: 8, flags: 0, nodes: 0 };
        let none = Placement { address: 0, size: 0 };
        let mut h = std::ptr::null();
        assert_eq!(create(desc, none, &mut h), S_OK);
        let slot_at = slot::<extern "system" fn(This) -> u64>(h, 0x48)(h) + 32;
        create_cbv(std::ptr::null(), &[0x1000, 0, 256, 0], slot_at);
        assert_eq!(view(slot_at), Some(View::Constant(0x1000, 256)));
        create_cbv(std::ptr::null(), std::ptr::null(), slot_at);
        assert_eq!(view(slot_at), None);
        assert_eq!(record_at(slot_at), None);
        // SAFETY: the slot is inside the heap made above, which is alive.
        assert_eq!(unsafe { (slot_at as *const [u32; 3]).read_unaligned() }, [0; 3]);
        create_cbv(std::ptr::null(), std::ptr::null(), 0);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(h, 0x10)(h), 0);
    }

    /// Releasing a view heap that has a host heap drops its run in
    /// `memory::HEAPS`. Skipped when there is no card to make a host heap.
    #[cfg(windows)]
    #[test]
    fn a_released_view_heap_leaves_the_runs_map() {
        let desc = HeapDesc { kind: VIEWS_KIND, count: 1000, flags: SHADER_VISIBLE, nodes: 0 };
        let none = Placement { address: 0, size: 0 };
        let mut h = std::ptr::null();
        assert_eq!(create(desc, none, &mut h), S_OK);
        let Some(host_heap) = heap(h).host() else {
            let _ = slot::<extern "system" fn(This) -> u32>(h, 0x10)(h);
            return;
        };
        let key = std::ptr::from_ref(host_heap) as usize;
        crate::memory::insert_heap_for_test(key);
        assert!(crate::memory::has_heap(key));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(h, 0x10)(h), 0);
        assert!(!crate::memory::has_heap(key), "released with its heap");
    }

    #[test]
    fn heaps_hold_count_descriptors_from_their_start() {
        let null = std::ptr::null();
        let desc = HeapDesc {
            kind: 0,
            count: 1000,
            flags: 1,
            nodes: 0,
        };
        let none = Placement {
            address: 0,
            size: 0,
        };
        let mut h = null;
        assert_eq!(create(desc, none, &mut h), S_OK);
        let cpu = slot::<extern "system" fn(This) -> u64>(h, 0x48)(h);
        assert_eq!(cpu % 64, 0);
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x50)(h), cpu);
        assert_eq!(increment_size(null, 0), 32);
        // SAFETY: the heap holds 1000 descriptors of 32 bytes.
        unsafe { (cpu as *mut u8).add(999 * 32 + 31).write(1) };
        assert_eq!(increment_size(null, 9), 0);
        let bad = HeapDesc { kind: 9, ..desc };
        assert_eq!(create(bad, none, &mut h), E_INVALIDARG);
    }

    /// A descriptor copied into a placed heap as bytes is mirrored before
    /// the next submission, even though no descriptor method saw the copy.
    #[cfg(windows)]
    #[test]
    fn records_copied_as_bytes_are_made_at_the_next_sync() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let memory = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                crate::watch::PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        };
        assert!(!memory.is_null());
        let desc = HeapDesc {
            kind: SAMPLERS,
            count: 64,
            flags: SHADER_VISIBLE,
            nodes: 1,
        };
        let placement = Placement {
            address: memory as u64,
            size: 64 * 16,
        };
        let mut h: This = std::ptr::null();
        assert_eq!(create(desc, placement, &mut h), S_OK);
        if let Some(host) = heap(h).host() {
            let mut elsewhere = [0u64; 2];
            let source = elsewhere.as_mut_ptr() as u64;
            let sampler = [21, 3, 3, 3, 0, 1, 0, 0, 0, 0, 0, 0x7f7f_ffff, 0];
            create_sampler(std::ptr::null(), &sampler, source);
            // SAFETY: the heap slot and source both hold 16 descriptor bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    source as *const u8,
                    memory.cast::<u8>().add(5 * 16),
                    16,
                )
            };
            assert!(!host.made(5));
            sync_heaps();
            assert!(host.made(5));
        }
        slot::<extern "system" fn(This) -> u32>(h, 0x10)(h);
        // SAFETY: this allocation belongs to the test.
        unsafe { VirtualFree(memory, 0, MEM_RELEASE) };
    }

    /// Two placed views alike but for the words their kind does not use
    /// (the padding after the component mapping, the union's unused tail)
    /// are one record; a used word still tells them apart.
    #[test]
    fn placed_views_ignore_unused_view_words() {
        let mut slot = [0u32; 8];
        let handle = slot.as_mut_ptr() as u64;
        let null = std::ptr::null();
        let resource = [1, 0, 0, 0, 0x4000, 0, 1, 0x10001, 0, 1, 0, 1, 0, 0];
        // A structured buffer view: words 4-5 first element, 6 count, 7
        // stride, 8 flags; 3 and 9 are not used.
        let srv = [0, 1, 0x1688, 0, 16, 0, 64, 16, 0, 0, 0x1000, 0x6, 0, 0, 0, 0];
        // An unordered buffer view: words 2-3 first element, 4 count, 5
        // stride, 6-7 counter offset, 8 flags; 9 is not used.
        let uav = [0, 1, 16, 0, 64, 16, 0, 0, 0, 0, 0x1000, 0x6, 0, 0, 0, 0];
        for (unordered, create, desc, unused, used) in [
            (false, create_placed_srv as extern "system" fn(_, _, _, _), srv, [3usize, 9], 6usize),
            (true, create_placed_uav, uav, [9, 9], 4),
        ] {
            create(null, &resource, &desc, handle);
            let first = slot;
            assert_eq!(view(handle), Some(View::Placed(unordered, resource, desc)));
            let mut noisy = desc;
            for w in unused {
                noisy[w] = 0xdead_beef;
            }
            create(null, &resource, &noisy, handle);
            assert_eq!(slot, first, "unused words left out");
            let mut other = desc;
            other[used] += 1;
            create(null, &resource, &other, handle);
            assert_ne!(slot, first, "a used word counts");
        }
        // A 2D texture view uses four words of the union (4-7): 8 and 9 go.
        let mut tex = [28, 4, 0x1688, 0x77, 0, 1, 0, 0, 0x55, 0x66, 0x2000, 0x6, 0, 0, 0, 0];
        create_placed_srv(null, &resource, &tex, handle);
        tex[3] = 0;
        (tex[8], tex[9]) = (0, 0);
        assert_eq!(view(handle), Some(View::Placed(false, resource, tex)));
    }

    #[test]
    fn placed_views_share_resources_across_description_padding() {
        let mut slot = [0u32; 8];
        let handle = slot.as_mut_ptr() as u64;
        let view_desc = [0u32; 16];
        let null = std::ptr::null();
        let mut resource = [3, 0, 0, 0, 8, 0, 8, 0x10001, 28, 1, 0, 0, 0, 0];
        let expected = resource;
        for (unordered, create) in [
            (false, create_placed_srv as extern "system" fn(_, _, _, _)),
            (true, create_placed_uav),
        ] {
            create(null, &expected, &view_desc, handle);
            let first = slot;
            resource[1] = 0xaaaa_aaaa;
            resource[13] = 0xbbbb_bbbb;
            create(null, &resource, &view_desc, handle);
            assert_eq!(slot, first);
            assert_eq!(
                view(handle),
                Some(View::Placed(unordered, expected, view_desc))
            );
            let mut other = resource;
            other[12] = 4;
            create(null, &other, &view_desc, handle);
            assert_ne!(slot, first);
        }
    }

    #[test]
    fn views_survive_copies() {
        let null = std::ptr::null();
        let mut heap = vec![0u64; 4 * 8]; // four 32-byte slots
        let at = |i: usize| heap.as_ptr() as u64 + 32 * i as u64;
        let (s0, s1, s2, s3) = (at(0), at(1), at(2), at(3));
        create_cbv(null, &[0x1000, 1, 256, 0], s0);
        assert_eq!(view(s0), Some(View::Constant(0x1_0000_1000, 256)));
        create_srv(null, null, std::ptr::null(), s1);
        assert_eq!(view(s1), Some(View::Shader(0, None)));
        // The same view twice is one entry.
        create_srv(null, null, std::ptr::null(), s2);
        // SAFETY: both slots are in `heap`.
        assert_eq!(unsafe { *(s1 as *const [u32; 3]) }, unsafe {
            *(s2 as *const [u32; 3])
        });
        // Two ranges of one into one range of two.
        let (dst, dst_n, src, src_n) = ([s2], [2u32], [s0, s1], [1u32, 1]);
        copy(
            null,
            1,
            dst.as_ptr(),
            dst_n.as_ptr(),
            2,
            src.as_ptr(),
            src_n.as_ptr(),
            0,
        );
        assert_eq!(view(s2), view(s0));
        assert_eq!(view(s3), view(s1));
        assert_eq!(view(at(0) + 8), None);
        heap[0] = 0;
    }

    /// Constant buffer views are named whole in their records: any address
    /// a program can have, any size below 16 KiB, multiples of 256 bytes
    /// up to 4 MiB; what does not fit says so.
    #[test]
    fn constant_views_fit_their_records() {
        let top = (1u64 << CONSTANT_ADDRESS_BITS) - 1;
        for address in [0u64, 0x100, 0x2602_0000, 0xd_6b60_0000, 0x7ffd_a34f_0000, top] {
            for size in [0u32, 1, 255, 256, 4000, (1 << 14) - 1, 1 << 14, 65536, (1 << 22) - 256] {
                let [i, generation] = constant_words(address, size).expect("fits");
                assert_eq!(generation >> KIND_SHIFT, CONSTANT);
                assert_eq!(view_at(i, generation), Some(View::Constant(address, size)), "{address:#x} {size}");
            }
        }
        assert_eq!(constant_words(top + 1, 256), None, "an address past 47 bits");
        assert_eq!(constant_words(0x1000, (1 << 14) + 1), None, "16 KiB or more, no multiple of 256");
        assert_eq!(constant_words(0x1000, 1 << 22), None, "4 MiB");
        // Different views never share their words.
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1000, 512));
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1100, 256));
        assert_ne!(constant_words(0x1000, 1 << 14), constant_words(0x1000, 64));
    }

    /// Entries of views no resource releases stay under their cap: the
    /// oldest go stale, the newest still name their views, entries are
    /// reused rather than added, and views of resources are never dropped.
    #[test]
    fn ownerless_entries_are_capped() {
        let mut views = Views::new(false, false);
        let placed = |n: u32| View::Placed(false, [n; 14], [n; 16]);
        let named = |views: &Views, words: [u32; 2], view: &View| {
            views.list.get(words[0] as usize).is_some_and(|(v, g)| *g == words[1] && v == view)
        };
        let words: Vec<[u32; 2]> = (0..10).map(|n| views.entry_kept(placed(n), 4)).collect();
        assert_eq!(views.index.len(), 4, "four kept");
        assert!(views.list.len() <= 5, "entries reused, not added: {}", views.list.len());
        for n in 0..6 {
            assert!(!named(&views, words[n], &placed(n as u32)), "entry {n} stale");
        }
        for n in 6..10 {
            assert!(named(&views, words[n], &placed(n as u32)), "entry {n} kept");
        }
        // The same view written again keeps its words.
        assert_eq!(views.entry_kept(placed(9), 4), words[9]);
        // A view of a resource is freed with the resource only.
        let shader = View::Shader(0x1234, None);
        let kept = views.entry_kept(shader.clone(), 4);
        for n in 10..40 {
            views.entry_kept(placed(n), 4);
        }
        assert!(named(&views, kept, &shader));
        assert!(views.list.len() <= 6);
        // 0 keeps them all.
        for n in 40..60 {
            views.entry_kept(placed(n), 0);
        }
        assert_eq!(views.index.len(), 1 + 4 + 20);
    }

    #[test]
    fn direct_records_resolve_exact_identity_without_repeated_registry_reads() {
        let mut views = Views::new(false, false);
        let first = views.entry_kept(View::Shader(101, None), 2);
        views.forget_resource(101);
        let current = View::Shader(102, None);
        let live = views.entry_kept(current.clone(), 2);
        assert_eq!(first[0], live[0]);
        assert_ne!(first[1], live[1]);
        let constant = constant_words(0x10000, 64).unwrap();
        let word = |[i, generation]: [u32; 2]| Some([VIEW_TAG, i, generation]);
        let records = [
            word(first), word(first), None, word(live), word(live),
            Some([0, live[0], live[1]]), word(constant), word(constant),
            word(live),
        ];
        let mut output = [const { None }; 9];
        let mut reads = 0;
        resolve_direct_records(&records, &mut output, |i, generation| {
            reads += 1;
            views.lookup(i, generation)
        });
        assert_eq!(reads, 3);
        assert_eq!(output, [
            None, None, None, Some(current.clone()), Some(current.clone()),
            None, Some(View::Constant(0x10000, 64)),
            Some(View::Constant(0x10000, 64)), Some(current),
        ]);
    }

    #[test]
    fn compact_registry_publishes_exact_views_and_reuses_generations() {
        for hash_index in [false, true] {
            for compact_shapes in [false, true] {
                let mut views = Views::new(hash_index, compact_shapes);
                let first = View::Unordered(101, 102, Some([7; 10]));
                let words = views.entry_kept(first.clone(), 2);
                assert_eq!(views.entry_of(&first), Some(words));
                assert_eq!(views.lookup(words[0], words[1]), Some(first.clone()));
                views.forget_resource(101);
                assert_eq!(views.lookup(words[0], words[1]), None);
                let next = View::Shader(103, None);
                let reused = views.entry_kept(next.clone(), 2);
                assert_eq!(reused[0], words[0]);
                assert_ne!(reused[1], words[1]);
                views.forget_resource(102); // stale counter-resource entry
                assert_eq!(views.lookup(reused[0], reused[1]), Some(next.clone()));
                assert_eq!(views.entry_of(&first), None);
                let stale = views.entry_kept(View::Constant(1 << 48, 1), 2);
                for n in 1..=2 {
                    views.entry_kept(View::Constant((1 << 48) + n, 1), 2);
                }
                assert_eq!(views.lookup(stale[0], stale[1]), None);
                assert_eq!(views.lookup(reused[0], reused[1]), Some(next));
                assert_eq!(views.index.len(), 3);
            }
        }
    }

    #[test]
    fn compact_shapes_keep_inline_identity_after_dictionary_saturation() {
        let mut views = Views::new(true, true);
        // Resource word 2 is dictionary-coded. Distinct arbitrary u32
        // values fill all 256 codes; the 257th keeps a full inline shape.
        let mut all = Vec::new();
        for n in 0..260u32 {
            let mut resource = [0; 14];
            resource[2] = 0xf000_0000 | n;
            let mut desc = [0; 16];
            let address = crate::mips::HANDLE | 0x1234_0000 | u64::from(n);
            desc[10] = address as u32;
            desc[11] = (address >> 32) as u32;
            for unordered in [false, true] {
                let (shape, low) = shape_of(unordered, &resource, &desc);
                let number = views.shape(shape).unwrap();
                assert_eq!(views.shape_number(&shape), Some(number));
                assert_eq!(views.shape(shape), Some(number));
                let words = placed_words(number, low);
                let expected = View::Placed(unordered, resource, desc);
                assert_eq!(views.placed_of(words[0], words[1]), Some(expected.clone()));
                all.push((words, expected));
                // Same low address without mip flag must be distinct.
                let mut plain = shape;
                plain.1 = false;
                assert_ne!(views.shape(plain), Some(number));
            }
        }
        for (words, expected) in all {
            assert_eq!(views.placed_of(words[0], words[1]), Some(expected));
        }
        assert!(views.ownerless.is_empty());
        assert!(views.list.is_empty());
        assert_eq!(views.shapes.len(), 260 * 4);
        let (records, wide, records_bytes, wide_bytes) = views.shapes.compact_backing().unwrap();
        assert_eq!((records, wide), (260 * 4, 4 * 4));
        assert!(records_bytes >= records * 52);
        assert!(wide_bytes >= wide * size_of::<Shape>());
    }

    /// The leak of run 65: a title that writes constant buffer views and
    /// views of placed memory at ever new addresses adds nothing to the
    /// table; one shape stands for all the placed views alike.
    #[test]
    fn views_at_new_addresses_add_no_entries() {
        if !inline() {
            return;
        }
        let null = std::ptr::null();
        let slots = [0u64; 4];
        let at = slots.as_ptr() as u64;
        // A resource description and a view no other test uses; words 1 and
        // 13 are the description's padding, which placed views keep as zero.
        let resource: [u32; 14] = std::array::from_fn(|k| if k == 1 || k == 13 { 0 } else { 0x5ee0_0000 + k as u32 });
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a70_0000 + k as u32);
        let mine = |v: &View| match v {
            View::Constant(address, _) => (0x6_0000_0000..0x6_1000_0000).contains(address),
            View::Placed(_, r, _) => *r == resource,
            _ => false,
        };
        let entries = || VIEWS.read().unwrap().list.iter().filter(|(v, _)| mine(v)).count();
        let shapes = || {
            let views = VIEWS.read().unwrap();
            (0..views.shapes.len()).filter(|&i| views.shapes.get(i).is_some_and(|s| s.2 == resource)).count()
        };
        for n in 0..20_000u64 {
            let address = 0x6_0000_0000 + n * 0x100;
            create_cbv(null, &[address as u32, (address >> 32) as u32, 512, 0], at);
            assert_eq!(view(at), Some(View::Constant(address, 512)));
            let placed = 0xd_4940_0000 + n * 0x1_0000;
            (desc[10], desc[11]) = (placed as u32, (placed >> 32) as u32);
            create_placed_srv(null, &resource, &desc, at);
            assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        }
        assert_eq!(entries(), 0, "no table entries");
        assert_eq!(shapes(), 1, "one shape for 20,000 placed views");
        // The same shape, unordered: another shape.
        create_placed_uav(null, &resource, &desc, at);
        assert_eq!(view(at), Some(View::Placed(true, resource, desc)));
        assert_eq!(shapes(), 2);
        // Placed memory past 1 TiB (not title memory) is a table entry.
        (desc[10], desc[11]) = (0, 0x100);
        create_placed_srv(null, &resource, &desc, at);
        assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        assert_eq!(entries(), 1);
        // A record's words are the same for the same view (the host knows
        // a slot's view by them), and differ with the address.
        // SAFETY: both handles are slots of 32 bytes above.
        let words = |handle: u64| unsafe { *(handle as *const [u32; 3]) };
        let other = [0u64; 4];
        create_cbv(null, &[0x40, 6, 512, 0], at);
        create_cbv(null, &[0x40, 6, 512, 0], other.as_ptr() as u64);
        assert_eq!(words(at), words(other.as_ptr() as u64));
        create_cbv(null, &[0x140, 6, 512, 0], other.as_ptr() as u64);
        assert_ne!(words(at), words(other.as_ptr() as u64));
    }

    /// Mip-handle views (`mips::HANDLE`, bit 62) must inline as `PLACED`
    /// records rather than entering `Views::ownerless`, where FIFO eviction
    /// after ~1M views would make persistent texture/resolve slots go stale.
    #[test]
    fn mip_handle_views_inline_without_ownerless_eviction() {
        if !inline() {
            return;
        }
        let slots = [0u64; 4];
        let at = slots.as_ptr() as u64;
        let resource: [u32; 14] = std::array::from_fn(|k| if k == 1 || k == 13 { 0 } else { 0x61a0_0000 + k as u32 });
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x82b0_0000 + k as u32);
        let mine = |v: &View| matches!(v, View::Placed(_, r, _) if *r == resource);
        let entries = || VIEWS.read().unwrap().list.iter().filter(|(v, _)| mine(v)).count();
        for n in 0..1_000u64 {
            let handle = crate::mips::HANDLE | (1u64 << 24) | (0x10_0000 + n);
            (desc[10], desc[11]) = (handle as u32, (handle >> 32) as u32);
            write_mip_view(at, View::Placed(false, resource, desc));
            assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        }
        assert_eq!(entries(), 0, "mip-handle views must inline, not enter ownerless table");
    }

    /// A released resource's views go stale; the same view of a new
    /// resource at the same address is a new record.
    #[test]
    fn views_die_with_their_resource() {
        let null = std::ptr::null();
        let slots = [0u64; 2 * 4];
        let (a, b) = (slots.as_ptr() as u64, slots.as_ptr() as u64 + 32);
        let resource = 0x7777_0000usize as This;
        create_srv(null, resource, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Shader(0x7777_0000, None)));
        forget(0x7777_0000);
        assert_eq!(view(a), None, "stale after release");
        create_srv(null, resource, std::ptr::null(), b);
        assert_eq!(view(b), Some(View::Shader(0x7777_0000, None)));
        // SAFETY: both slots are in `slots`.
        let (old, new) = unsafe { (*(a as *const [u32; 3]), *(b as *const [u32; 3])) };
        assert_ne!(old, new, "a new generation");
    }

    /// The title places its shader-visible heap in its own memory
    /// and checks that the heap starts there.
    #[test]
    fn placed_heaps_start_at_the_title_memory() {
        let mut memory = vec![0u8; 64 * 32];
        let address = memory.as_mut_ptr() as u64;
        let desc = HeapDesc {
            kind: 0,
            count: 64,
            flags: 1,
            nodes: 1,
        };
        let mut h = std::ptr::null();
        assert_eq!(
            create(
                desc,
                Placement {
                    address,
                    size: 64 * 32
                },
                &mut h
            ),
            S_OK
        );
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x48)(h), address);
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x50)(h), address);
        // A size that does not match the count is not a placement.
        assert_eq!(create(desc, Placement { address, size: 7 }, &mut h), S_OK);
        assert_ne!(slot::<extern "system" fn(This) -> u64>(h, 0x48)(h), address);
    }

    /// `VICTORY_HEAPS_ON_CARD`: lists sent behind the wait for a round of the
    /// heaps' records do not run on the card before the round is over, and
    /// do once it is; a round already done asks for no wait.
    #[cfg(windows)]
    #[test]
    fn the_card_waits_for_the_heaps_records_round() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        let Ok(adapter) = crate::host::warp_adapter() else {
            return;
        };
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain object creation on a device of our own.
        let made = unsafe { D3D12CreateDevice(&adapter, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0, &mut device) };
        let (Ok(()), Some(device)) = (made, device) else {
            return;
        };
        // SAFETY: as above.
        let (queue, probe): (ID3D12CommandQueue, ID3D12Fence) = unsafe {
            (
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).expect("a queue"),
                device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence"),
            )
        };
        // Five rounds done; the submission asked for the sixth.
        let rounds = std::sync::Mutex::new((6u64, 5u64));
        let fence = std::sync::OnceLock::new();
        assert!(round_fence(&rounds, &fence, &device, 5).expect("no error").is_none(), "a round done needs no wait");
        let (waited, round) = round_fence(&rounds, &fence, &device, 6).expect("no error").expect("a wait");
        assert_eq!(round, 6);
        // SAFETY: our fence and queue.
        unsafe {
            assert_eq!(waited.GetCompletedValue(), 5, "made at the rounds done");
            queue.Wait(waited, round).expect("the queue waits");
            // What the lists would do: the probe is signalled behind them.
            queue.Signal(&probe, 1).expect("a signal");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        // SAFETY: as above.
        assert_eq!(unsafe { probe.GetCompletedValue() }, 0, "the card ran ahead of the round");
        round_over(&rounds, &fence);
        assert_eq!(rounds.lock().unwrap().1, 6);
        // SAFETY: our fence and an event of our own.
        unsafe {
            let event = CreateEventW(None, false, false, None).expect("an event");
            probe.SetEventOnCompletion(1, event).expect("an event on completion");
            assert_eq!(WaitForSingleObject(event, 5_000).0, 0, "the card did not go on once the round was over");
            let _ = windows::Win32::Foundation::CloseHandle(event);
        }
    }
}
