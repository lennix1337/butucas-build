//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`victory_shader::emit::SLOT_MEMORY`: the
//! console's ray-tracing structure builder and the programs that walk its
//! structures; the structures themselves lie in plain title memory, in no
//! buffer object).
//!
//! A 64 KiB page in a title buffer that holds all of it is in that buffer's
//! copy ([`crate::shadow`]), which every other access uses. A page outside
//! buffers has a page of its own in an **arena**: memory of ours with a copy
//! on the card ([`crate::shadow::by_address`]). The streamed structures lie
//! anywhere between other data (6.6 GB of title memory in 4 MiB windows, run
//! light-1; 8 GB in windows of 256 KiB, light-2), so a page is what is kept.
//!
//! This module keeps what a shader needs to find the pages:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one for all lists, entries only ever go from empty to filled.
//!   The CPU writes it in memory of its own and shaders read a copy of that
//!   on the card, brought up to date as title memory is (over the bus, every
//!   step of every ray waited for it);
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the pages are there from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. For the structure builder that is the same as a dropped
//! stage, so before one of its dispatches the host makes ready what it can
//! see the dispatch name:
//!
//! - 256 KiB from each root view outside buffers, and where title memory has a
//!   packed ("dehydrated") structure there, all of it: the title ships its
//!   structures packed, and the builder's rehydration stages unpack each in
//!   place once it is streamed in;
//! - 4 MiB from each unordered access view outside buffers (structures built);
//! - the page of each pair of root constants that is a title address and of
//!   each root constant that is one in 256-byte units;
//! - the first page of every structure a list's upload memory names
//!   (a top-level build's instances).
//!
//! **What comes back to title memory**: what the builder stores in title
//! buffers of at most [`BACK`] bytes it names (the sizes the title reads to
//! make a structure smaller). Structures and scratch memory stay on the card
//! (the first whole run of the builder wrote garbage over the title's
//! objects). So an arena's page is the only place a structure is whole, and
//! title memory must not go over it: of a page the title wrote only the
//! dwords that changed since they were last taken go up. A packed structure
//! goes up whole when the builder comes to it, whatever is known of it: the
//! same bytes streamed in again do not differ from those last taken, and the
//! card holds them unpacked (run light-3: a quarter of the structures
//! unpacked a second time, into garbage all over their neighbours).
//!
//! **Stores are bounded**: a structure the builder misreads makes it store
//! anywhere. Pages of title buffers take its stores only once one of its
//! dispatches was given that buffer as an unordered access view (its scratch
//! memory, its results); what else a store reaches is an arena's.
//!
//! A packed structure is gone when title memory has no header of it any more
//! (looked at over [`SWEEP`] frames); the pages it alone has are given back.
//!
//! shortcut: a page held for anything else is kept for the rest of the run.
//! shortcut: pages a list does not name are looked at again in turn, over
//! [`SWEEP`] frames.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use victory_shader::emit::{MEMORY_BASE_ARENA, MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY};

/// The buffer programs with the faults slot but no title memory write their watch flags to
/// (`VICTORY_LEGACY_MUL_WATCH`): their root UAV has nothing else to be bound to, and an unbound
/// root UAV that is written removes the device. Same layout as the faults buffer, the head unused.
/// The pointer is of the mapping (it lives as long as the process).
#[cfg(feature = "diagnostics")]
struct WatchData(*mut u32);
// SAFETY: a pointer to a mapping that lives as long as the process, read and written volatile.
#[cfg(feature = "diagnostics")]
unsafe impl Send for WatchData {}
// SAFETY: as above.
#[cfg(feature = "diagnostics")]
unsafe impl Sync for WatchData {}
#[cfg(feature = "diagnostics")]
static WATCH_ONLY: std::sync::OnceLock<(u64, WatchData)> = std::sync::OnceLock::new();

/// The GPU address of the stand-in watch buffer, made on first use; None unless the watch is on.
#[cfg(not(feature = "diagnostics"))]
pub(crate) fn watch_only_buffer() -> Option<u64> {
    None
}

/// See above.
#[cfg(feature = "diagnostics")]
pub(crate) fn watch_only_buffer() -> Option<u64> {
    if watch_dwords() == 0 {
        return None;
    }
    let made = WATCH_ONLY.get_or_init(|| {
        let total = MEMORY_FAULTS as usize + watch_dwords();
        let host = crate::host::host().expect("the host device");
        let (buffer, data) = host.shared_buffer(total as u64 * 4).expect("the watch buffer");
        // SAFETY: a fresh mapping of at least that many bytes.
        unsafe { std::ptr::write_bytes(data, 0, total * 4) };
        // SAFETY: a live buffer, kept for the process.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        std::mem::forget(buffer);
        (gpu, WatchData(data.cast::<u32>()))
    });
    Some(made.0)
}

/// Dwords after the faults in their buffer for `VICTORY_LEGACY_MUL_WATCH` (diagnostics builds,
/// read once): two counters of [`MEMORY_FAULTS`] dwords, one per kind of change the guard made.
fn watch_dwords() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        if cfg!(feature = "diagnostics") && std::env::var_os("VICTORY_LEGACY_MUL_WATCH").is_some_and(|v| v != "0") {
            2 * MEMORY_FAULTS as usize
        } else {
            0
        }
    })
}
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

use crate::descriptor::host::HostHeap;
use crate::host::sets::{CopySet, Member};
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer).
const COPIES: u32 = (1 << 12) - 1;

/// `VICTORY_MEMORY_FAULT_SCRATCH=1` (off by default): reuse the bounded
/// CPU scratch list of shader fault pages across frames. Allocate only on
/// the first nonzero fault; never change the order or number of faults.
fn fault_scratch() -> bool {
    crate::asked_for!("VICTORY_MEMORY_FAULT_SCRATCH")
}

fn collect_fault_pages(pages: &mut Vec<u64>, reuse: bool, mut read: impl FnMut(usize) -> u32, mut clear: impl FnMut(usize)) {
    pages.clear();
    for i in 1..MEMORY_FAULTS as usize {
        let page = read(i);
        if page != 0 {
            if reuse && pages.capacity() == 0 {
                pages.reserve_exact(MEMORY_FAULTS as usize - 1);
            }
            pages.push(u64::from(page));
            clear(i);
        }
    }
    pages.sort_unstable();
}

/// A directory page.
const PAGE: u64 = 1 << 16;
/// An arena's bytes.
const ARENA: u64 = 64 << 20;
/// 64 MiB chunks in one unified reserved arena (1,984 MiB, strictly under 2 GiB
/// so every byte offset fits in signed/unsigned 31-bit raw UAV indexing).
const UNIFIED_CHUNKS: usize = 31;
/// Byte width of one unified reserved arena (`UNIFIED_CHUNKS * ARENA`).
const UNIFIED_SIZE: u64 = UNIFIED_CHUNKS as u64 * ARENA;
/// The bytes of the unified arena's chunks made so far, all of them in the
/// card's own memory ([`Pages::another_unified`]).
static UNIFIED_MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The bytes of the card's memory the texture queue leaves free for chunks
/// of the unified arena not made yet (`VICTORY_CARD_ROOM_FOR_ARENA=1`, with
/// `VICTORY_BVH_ONE_ARENA=1`; 0 otherwise, as before).
///
/// The chunks are made with no room test, are never let go and came to 13
/// to 20 of them (0.8 to 1.3 GB) in the runs with the structure builder on,
/// most of them after the texture queue had filled the card to its line:
/// the card then stood at 11.0 GB of a budget of 11.1 (st1-fill, 3 fps) and
/// card copies of title buffers were turned down. So the queue counts as
/// used what 20 chunks would take less what is made, and never less than
/// two chunks while the arena can still grow: a longer session than those
/// measured keeps its next 128 MiB free too.
pub(crate) fn arena_room_kept() -> u64 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| crate::switch::on("VICTORY_CARD_ROOM_FOR_ARENA") && crate::switch::on("VICTORY_BVH_ONE_ARENA")) {
        return 0;
    }
    arena_kept_for(UNIFIED_MADE.load(Ordering::Relaxed))
}

/// [`arena_room_kept`] with `made` bytes of chunks made.
fn arena_kept_for(made: u64) -> u64 {
    const SEEN: u64 = 20 * ARENA;
    SEEN.saturating_sub(made).max(2 * ARENA).min(UNIFIED_SIZE.saturating_sub(made))
}

/// 64 KiB tiles per 64 MiB arena chunk.
const ARENA_TILES: u32 = (ARENA / PAGE) as u32;
/// What is compared at a time.
const PIECE: usize = 4096;
/// Pages held, at most (3 GiB).
const MOST: usize = 3 << 14;
/// Pages of title memory with small title buffers in them, at most.
const WINDOWS: usize = 512;
/// The biggest packed structure taken for one.
const PACKED: u64 = 64 << 20;
/// For so many frames what a page holds may still be on its way.
const YOUNG: u64 = 4;
/// Free pages there are, at least, when a list is recorded.
const SPARE: usize = 1024;
/// A packed structure not named for so many frames is another one.
const AGAIN: u64 = 8;
/// From a root view; from one that is written (a structure being built).
const VIEW: u64 = 256 << 10;
const BUILT: u64 = 4 << 20;
/// The biggest title buffer whose builder results come back.
const BACK: u64 = 256 << 10;
/// Pages taken from the faults, of one frame and in all, at most: a ray in a
/// structure that is not right goes anywhere, and 2,048 a frame took all the
/// pages there are in the first seconds (run light-4).
const FAULTS: usize = 128;
const FAULTS_ALL: usize = 2048;
/// The budget of pages given a place from the faults in a run:
/// [`FAULTS_ALL`], or what `VICTORY_MEMORY_FAULT_PAGES` says (to learn
/// whether the pages shaders go on finding empty once it is spent are data
/// they need: run rt-8 had some 250 a frame of them at title addresses
/// outside every structure the builder's calls named).
fn faults_all() -> usize {
    static ALL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *ALL.get_or_init(|| {
        std::env::var("VICTORY_MEMORY_FAULT_PAGES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(FAULTS_ALL)
    })
}

/// `VICTORY_MEMORY_DIRTY=1` (off): a list's submission asks the write watch
/// about the arenas that were written since, not about all of them.
///
/// Where the bytes are: an arena is memory of ours (title address space the
/// title never touches) with a copy on the card; this module writes it, under
/// its mutex, from title memory (`bring`, `take`) and nobody else does. Every
/// list that holds by-address memory used to refresh every arena whole at its
/// submission, and the submission asks the kernel once per refreshed copy,
/// 23 arenas to a list and 16 lists to a frame: 7 to 8 ms of the submitting
/// thread a frame (the same for no written page and for 250, 42 to 45 us a
/// copy; verified over four runs, 13 arenas +4.3 ms, 25 +8). The hops are
/// the same as before (title -> arena -> staging -> card); only the asking
/// for arenas nobody wrote goes.
///
/// A list cannot know at its recording which arenas will have been written
/// by its submission: a page a later dispatch of the same list brings, a
/// page another list brings meanwhile and the packed structures `land`
/// unpacks at the submission itself all come after its `bring_up` (run
/// light-8 showed the cost of missing one). So the writers note the pages
/// they wrote ([`Dirty`]), and each list holds a step that, when the
/// submission reaches it, takes the notes and brings exactly those runs of
/// pages up to date ([`settle`]): one after every `land`, one for the rest
/// of the list. Copies that are not arenas (title buffers, windows of title
/// memory) are written by the title and are refreshed whole as before.
fn dirty_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_DIRTY").is_some_and(|v| v == "1"))
}

/// `VICTORY_MEMORY_LEAN=1` (off): [`ready`] asks the kernel less, and not
/// under the mutex. A root view's page that has a place already is not asked
/// about again (`possible` is a working-set query and a write-watch asking,
/// 130 to 430 of them a frame for pages held), and the pages a call names
/// that have none are asked about before the mutex is taken: a recording
/// thread that stands in `watch::writes` behind the submitting thread's
/// asking (about 11 ms a frame with ray tracing) no longer holds every other
/// recording thread behind it. Differs from before only for title memory
/// that was decommitted after it was given a place: it is no longer found
/// out here, its deferred landing finds out (`land` looks itself).
fn lean_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_LEAN").is_some_and(|v| v == "1"))
}

/// `VICTORY_MEMORY_BUFFER_FAULTS=1` (off): a page shaders found empty that
/// lies whole in a title buffer goes to [`Memory::map`] whatever the budgets
/// are, and comes out of neither. Mapping it numbers the buffer's copy and
/// gives every page of the buffer its entry, no arena page, so the budgets
/// that keep stray pointers from taking the arenas have nothing to guard;
/// run 5 had pages of buffers of 8 to 94 MB found empty for ever once the
/// run's 2,048 were spent.
fn buffer_faults_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_BUFFER_FAULTS").is_some_and(|v| v == "1"))
}

/// Why [`Memory::map`] refused a page, for the report: a page outside what
/// the directory covers, one turned down earlier in the frame, memory that
/// is not committed, memory that is not write-watched, a title buffer that
/// has no copy, a copy that cannot be numbered, a window of title memory
/// that could not be made, no page left to hold, no arena to be had.
const WHYS: usize = 9;
/// What each `WHY_*` says, for the "no copy" line.
const WHY_NAMES: [&str; WHYS] = [
    "outside the directory",
    "turned down earlier in the frame",
    "not committed",
    "committed but not write-watched (not the title's GPU memory)",
    "in a title buffer with no copy",
    "its copy has no number",
    "no window of title memory made",
    "no page left",
    "no arena",
];
const WHY_RANGE: usize = 0;
const WHY_AGAIN: usize = 1;
const WHY_UNCOMMITTED: usize = 2;
const WHY_UNWATCHED: usize = 3;
const WHY_NO_COPY: usize = 4;
const WHY_NO_NUMBER: usize = 5;
const WHY_NO_WINDOW: usize = 6;
const WHY_FULL: usize = 7;
const WHY_NO_ARENA: usize = 8;

/// The most runs of pages one arena is brought up in by one [`settle`]: each
/// is a kernel asking of its own (about 43 us on the submitting thread, which
/// is what 130 KB of copying takes, two pages), and joined across the smallest
/// gaps they cost the gap's pages (that were never taken, and go up as zeros)
/// instead. A streaming frame settles hundreds of times, so an arena with many
/// scattered runs must not cost many askings each time: past four the next gap
/// is cheaper to copy than to ask across.
const RUNS: usize = 4;

/// Pages a call's pre-asking looks at at most ([`ask_ahead_of_the_mutex`]).
const PRE: usize = 64;
/// Refusals one thread keeps for a frame ([`REFUSED`]); past it they are let go.
const REFUSED_MOST: usize = 4096;

/// Pages given a place in one frame for structures the builder's calls
/// named that shaders found empty (64 MiB: several top levels of 12 MB).
const NAMED: u64 = 1024;
/// Frames over which every page is looked at once.
const SWEEP: usize = 128;
/// Frames after an arena could not be had before another is asked for.
const ARENA_AGAIN: u64 = 30;

/// Whether what [`Memory::land`] stores at a submission reaches that
/// submission's sends (`VICTORY_MEMORY_LAND_SENT=1`, off by default).
///
/// Where the bytes are: title memory -> the arena (our memory, the copy's
/// "title memory") -> the copy's CPU side -> the submission's send memory
/// -> the card. With `VICTORY_JOIN_PARTS` above 1 the submission refreshes
/// every copy in front of its steps (`refresh_front` in `crate::host`),
/// and a later refresh of the same span in that submission is dropped.
/// `land` runs as a step, after that refresh: what it stores into an arena
/// (a packed structure streamed in between recording and submission, a
/// directory entry of a page placed then) is in the arena, not in the CPU
/// side the sends are taken from, so the submission sends the old bytes
/// and the right ones follow with the next refresh, after the builder's
/// dispatch read the old ones. With the switch the pages `land` stored are
/// noted here ([`landed`]) and the submission refreshes them once more
/// after its steps and before its sends, as it did before refreshes ran in
/// front. No hop is added: the refresh the next submission would have done
/// moves into this one. Only with the title's ray tracing; it is a matter
/// of order, not of frame time. If "stored at submissions" on the line
/// stays 0 over a streaming run, the case does not happen.
fn land_sent() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_LAND_SENT").is_some_and(|v| v == "1"))
}

/// With [`land_sent`]: the copies and whole pages of them stored at
/// submissions, for the submission to refresh after its steps. Apart from
/// the mutex: the submitting thread drains it without taking that.
static LANDED: Mutex<Vec<(Arc<Shadow>, usize, usize)>> = Mutex::new(Vec::new());
static LANDED_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Since the last report: bytes stored at submissions by `land`, `place`
/// and `gone`, and bytes of stale pages the submissions then read into the
/// CPU side for them (pages read, not bytes that differed).
static LANDED_BYTES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// `[from, to)` rounded out to whole pages and cut to the copy's span
/// `[first, first + len)`: a page refreshed whole is noted as taken, one
/// refreshed in part is read again by the next refresh.
fn whole_pages(from: usize, to: usize, first: usize, len: usize) -> Option<(usize, usize)> {
    let page = PAGE as usize;
    let (a, b) = ((from / page * page).max(first), to.div_ceil(page).saturating_mul(page).min(first + len));
    (from < to && a < b).then_some((a, b))
}

/// Runs by copy (`key`), those of one copy that overlap or touch as one.
fn joined<T: Clone>(mut runs: Vec<(usize, T, usize, usize)>) -> Vec<(T, usize, usize)> {
    runs.sort_by_key(|r| (r.0, r.2));
    let mut out: Vec<(usize, T, usize, usize)> = Vec::with_capacity(runs.len());
    for run in runs {
        match out.last_mut() {
            Some(last) if last.0 == run.0 && run.2 <= last.3 => last.3 = last.3.max(run.3),
            _ => out.push(run),
        }
    }
    out.into_iter().map(|(_, t, a, b)| (t, a, b)).collect()
}

/// Notes `[from, to)` of `copy` as stored at a submission ([`land_sent`]).
fn note_landed(copy: &Arc<Shadow>, from: usize, to: usize) {
    let (first, len) = copy.span();
    let Some((a, b)) = whole_pages(from, to, first as usize, len as usize) else { return };
    LANDED.lock().unwrap_or_else(|e| e.into_inner()).push((copy.clone(), a, b));
    LANDED_ANY.store(true, std::sync::atomic::Ordering::Release);
}

/// On the submitting thread, after a submission's steps: the pages of
/// copies stored at it ([`land_sent`]), whole pages, joined by copy. Empty
/// without the switch; takes no lock while nothing was noted.
pub(crate) fn landed() -> Vec<(Arc<Shadow>, usize, usize)> {
    if !land_sent() || !LANDED_ANY.swap(false, std::sync::atomic::Ordering::Acquire) {
        return Vec::new();
    }
    let noted = std::mem::take(&mut *LANDED.lock().unwrap_or_else(|e| e.into_inner()));
    joined(noted.into_iter().map(|(copy, a, b)| (Arc::as_ptr(&copy) as usize, copy, a, b)).collect())
}

/// The bytes a submission read into a CPU side for [`landed`]'s pages.
pub(crate) fn landed_read(bytes: usize) {
    LANDED_BYTES[1].fetch_add(bytes as u64, std::sync::atomic::Ordering::Relaxed);
}

/// What a builder or reading dispatch whose every key its list has used
/// already does ([`ready`]): `VICTORY_MEMORY_QUIET=1` returns it before the
/// mutex is taken; `=check` judges every call so before taking the mutex,
/// takes it all the same, and counts the calls judged quiet that did
/// something under it (that count must stay 0 over a streaming run before
/// `=1` is used); unset, every call takes the mutex as before.
///
/// Such a call only finds the heap's run under the lock. The saving is
/// thread time spent waiting, not time under the lock, and only with the
/// title's ray tracing: in the newest run with this line (224808) the
/// threads waited 55.5 ms a frame at dispatches in its first window and 2-8
/// ms after, and the time under the lock is the same either way; the
/// checking run's share of the waiting is the measure, not frame time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quiet {
    Off,
    Check,
    On,
}

fn quiet() -> Quiet {
    static ON: std::sync::OnceLock<Quiet> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_MEMORY_QUIET").as_deref() {
        Ok("1") => Quiet::On,
        Ok("check") => Quiet::Check,
        _ => Quiet::Off,
    })
}

/// Per host view heap (by address): the first slot of its run, and how many
/// copies have their view there. Written under the mutex after the views
/// are in the heap, read there and by a quiet call ([`quiet`]).
// (Sharded: every draw of each list thread reads it, and one lock's word passed between their cores.)
static HEAPS: std::sync::LazyLock<crate::sharded::RwLock<HashMap<usize, (u32, u32)>>> =
    std::sync::LazyLock::new(|| crate::sharded::RwLock::new(HashMap::new()));
/// View heap `key` (its host heap's address) was dropped: forget its run.
/// Without it a new heap at a recycled address inherits (base, made), skips
/// making its null and raw-UAV views, and the map grows by one entry per
/// heap ever made (idea from the RAZDA4A-XEN fork, its issue 2234). Takes
/// only the `HEAPS` lock: called by `Heap::drop` after `SHADER_HEAPS` is let
/// go, from whatever thread releases the heap.
pub(crate) fn release_heap(key: usize) {
    HEAPS.write().unwrap_or_else(|e| e.into_inner()).remove(&key);
}

/// A run for `key`, as `ready` makes one (tests have no card to make it).
#[cfg(test)]
pub(crate) fn insert_heap_for_test(key: usize) {
    HEAPS.write().unwrap_or_else(|e| e.into_inner()).insert(key, (5, 2));
}

/// Whether [`HEAPS`] holds a run for `key`.
#[cfg(test)]
pub(crate) fn has_heap(key: usize) -> bool {
    HEAPS.read().unwrap_or_else(|e| e.into_inner()).contains_key(&key)
}
/// The frame the first look was done in ([`Memory::frame`]), for a quiet
/// call; set where that is.
static FRAME_LOOKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
/// How many copies are numbered, set at the push ([`Memory::number`]).
static COPIES_NOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// A builder dispatch would make an arena under the mutex (or ask the
/// arenas thread for one): no builder call is quiet. Set wherever the
/// mutex is let go by a call that may have used free pages.
static TOP_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// What a quiet call returns besides the run: fixed once memory by address
/// is made.
static READY_AT: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
/// Since the last report: quiet calls returned, reading and building; with
/// `=check` the calls judged quiet, of them those that did something, and
/// their microseconds waiting for the mutex.
static QUIET_STATS: [crate::sharded::Counter; 5] = [const { crate::sharded::Counter::new() }; 5];

/// The keys [`ready`] gives its list's `first_use`; the quiet test asks
/// the same ones (the two change together).
const READ: usize = usize::MAX - 0x6d;
/// A page named by a constant (kind 1) or a root view (kind 2).
fn page_key(kind: usize, at: u64) -> usize {
    usize::MAX - (kind << 26) - (at / PAGE) as usize
}
/// A root view the builder was given.
fn view_key(at: u64) -> usize {
    usize::MAX - (3 << 33) - (at >> 8) as usize
}
/// A root view the builder writes.
fn written_key(at: u64) -> usize {
    usize::MAX - (4 << 33) - (at >> 2 & 0x7FFF_FFFF) as usize
}
/// Every copy brought up, for `n` of them.
fn copies_key(n: usize) -> usize {
    usize::MAX - (6 << 33) - n
}

/// The title addresses `constants` name, in order: in two constants (low
/// dword, then bits 32 to 39), or in one in 256-byte units (the builder's
/// alone).
fn constant_addresses(constants: &[u32], builds: bool, mut each: impl FnMut(u64)) {
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0x1F).contains(&high)
            && c >= 0x1_0000
        {
            each(u64::from(c) | u64::from(high) << 32);
        }
        if builds && (0x0100_0000..0x2000_0000).contains(&c) {
            each(u64::from(c) << 8);
        }
    }
}

/// What a call with these arguments returns if its list has used every key
/// the long way of [`ready`] would give it, in the long way's order and
/// short cuts: the view key of every root view above 4 GiB when it builds
/// (asked before anything else of it), the written key only when it builds
/// and writes it, the page key of kind 2 for each (a packed structure is
/// only found inside a view key's first use), both constant forms, the copies
/// key and READ; and nothing to do besides: the frame's first look done,
/// no arena to make, the heap's run viewing every copy. None otherwise.
fn quiet_call(
    used: impl Fn(usize) -> bool,
    heap: usize,
    addresses: &[u64],
    written: &[u64],
    constants: &[u32],
    builds: bool,
) -> Option<Ready> {
    use std::sync::atomic::Ordering::Acquire;
    if FRAME_LOOKED.load(Acquire) != crate::frame::current() || (builds && TOP_UP.load(Acquire)) {
        return None;
    }
    let copies = COPIES_NOW.load(Acquire);
    let (base, made) = *HEAPS.read().unwrap_or_else(|e| e.into_inner()).get(&heap)?;
    if made as usize != copies || !keys_used(used, addresses, written, constants, builds, copies) {
        return None;
    }
    if victory_shader::emit::fast_memory() {
        return None;
    }
    let &(directory, faults) = READY_AT.get()?;
    Some(Ready { directory, faults, arena: 0, base })
}

/// Whether `used` holds every key [`ready`]'s long way would give a call
/// with these arguments, `copies` copies numbered ([`quiet_call`]).
fn keys_used(used: impl Fn(usize) -> bool, addresses: &[u64], written: &[u64], constants: &[u32], builds: bool, copies: usize) -> bool {
    if !used(READ) || !used(copies_key(copies)) {
        return false;
    }
    let mut all = true;
    constant_addresses(constants, builds, |at| all = all && used(page_key(1, at)));
    all && addresses.iter().filter(|&&a| a >= 1 << 32).all(|&at| {
        (!builds || used(view_key(at)))
            && (!builds || !written.contains(&at) || used(written_key(at)))
            && used(page_key(2, at))
    })
}

/// Whether the arenas thread is making one now while pages are still free:
/// the pages left are used first. An arena made on a recording thread
/// meanwhile would wait for the same mapping lock with the mutex held, and
/// one of the two would be left over.
fn arena_coming(m: &Memory) -> bool {
    arenas_ahead() && AHEAD_BUSY.load(std::sync::atomic::Ordering::Relaxed) && !m.free.is_empty()
}

/// Whether a builder dispatch would make an arena (or ask for one ahead)
/// with memory as it is: [`TOP_UP`] from here.
fn note_top_up(m: &Memory) {
    if quiet() == Quiet::Off {
        return;
    }
    let frame = crate::frame::current();
    let make = !arena_coming(m) && m.free.len() < SPARE && m.pages.len() + m.free.len() < MOST && frame >= m.no_arena_before;
    let ahead = arenas_ahead()
        && m.ahead.is_none()
        && want_ahead(m.free.len(), m.pages.len(), m.copies.len())
        && frame >= AHEAD_PAUSED.load(std::sync::atomic::Ordering::Relaxed)
        && !AHEAD_BUSY.load(std::sync::atomic::Ordering::Relaxed);
    TOP_UP.store(make || ahead, std::sync::atomic::Ordering::Release);
}

/// Whether the builder's root view on a page held already is taken as the
/// title's without asking the kernel again (`VICTORY_MEMORY_ASK_RUNS=1`, off
/// by default), and the root views' time on the time line is split.
///
/// Asking is two kernel questions under the mutex (committed, and the write
/// watch for one page), each list's first naming of the view, though the
/// page has been held for minutes. Landing asks committed again at the
/// submission, and the next look at the page asks the write watch with a
/// later number, so nothing is missed; a held page the title gave back is
/// no longer counted as turned down. Expected: about 7-10 us per held root
/// view (QueryWorkingSetEx on 16 pages 5-7 us, a write watch asking about
/// 2 us, measured apart from the game), 1-2 ms a frame of the list threads'
/// time in the steady state; no measured share of the streaming frame until
/// a run with the split says otherwise. The other questions per run of
/// pages (one for the run, not one a page) are not made: through the
/// guards they could protect memory that is not the title's.
fn ask_runs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_ASK_RUNS").is_some_and(|v| v == "1"))
}

/// Whether the next arena is made ahead, by a thread of its own
/// (`VICTORY_MEMORY_ARENAS_AHEAD=1`, off by default; with it unset no
/// thread is started and [`Memory::another`] makes every arena as before).
///
/// An arena is a search of the address space for 64 MiB and two 64 MiB
/// D3D12 buffers made resident and mapped, and it is made on a recording
/// thread under the one mutex: 13 arenas at about 19.4 ms each, 252 ms
/// once in the first ten seconds of run rt-b, about 40 ms in each later 10
/// s window, and single arenas of up to about 0.6 s in the newest run;
/// nothing without the title's ray tracing (`VICTORY_RT_NATIVE`), where a
/// run holds one arena. The thread only makes the memory and the copy, with
/// no lock held, and parks the pair in [`Memory::ahead`]; `another` alone
/// numbers an arena and hands out its pages, so lists learn of it when
/// they do today, and no arena more than today is numbered (each numbered
/// copy is refreshed and asked of the write watch at every submission that
/// reads by address). It is asked for only from a builder's dispatch, while
/// fewer than twice [`SPARE`] pages are free. It removes a hitch; it is not
/// the cause of the 300-450 ms streaming frames.
fn arenas_ahead() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_ARENAS_AHEAD").is_some_and(|v| v == "1"))
}

/// The arenas thread's call: set and told when an arena is wanted.
static AHEAD: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());
/// An arena is asked of the thread or being made (or the thread could not
/// be started: then it stays set and nothing is asked again).
static AHEAD_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// After a failure the thread is not asked before this frame; the
/// recording threads keep their own pause ([`Memory::no_arena_before`]).
static AHEAD_PAUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Since the last report: arenas the thread made, its microseconds, and the
/// times it could not make one.
static AHEAD_STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether another arena is wanted ahead with `free` pages free, `held`
/// held and `copies` numbered: fewer than twice [`SPARE`] free, and room
/// for all of its pages and for its number.
fn want_ahead(free: usize, held: usize, copies: usize) -> bool {
    free < 2 * SPARE && held + free + (ARENA / PAGE) as usize <= MOST && copies < COPIES as usize
}

/// Asks the arenas thread for an arena, starting it the first time. Called
/// with the mutex held: it only sets a flag and wakes the thread.
fn wake_ahead() {
    use std::sync::atomic::Ordering::Relaxed;
    if crate::frame::current() < AHEAD_PAUSED.load(Relaxed) || AHEAD_BUSY.swap(true, Relaxed) {
        return;
    }
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let started = *STARTED.get_or_init(|| {
        let spawned = std::thread::Builder::new().name("victory-arenas".into()).spawn(make_ahead).is_ok();
        if !spawned {
            tracing::warn!(id = "E-GPU-MEMORY-TITLE-MEMORY-ADDRESS-ARENAS", "title memory by address: the arenas thread could not be started; arenas are made as before");
        }
        spawned
    });
    if !started {
        return;
    }
    *AHEAD.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    AHEAD.1.notify_one();
}

/// The arenas thread: makes an arena's memory and copy with no lock held,
/// then takes the mutex alone to park them for [`Memory::another`].
fn make_ahead() {
    use std::sync::atomic::Ordering::Relaxed;
    loop {
        {
            let mut asked = AHEAD.0.lock().unwrap_or_else(|e| e.into_inner());
            while !*asked {
                asked = AHEAD.1.wait(asked).unwrap_or_else(|e| e.into_inner());
            }
            *asked = false;
        }
        let started = std::time::Instant::now();
        // (Fresh: nothing wrote it, and it starts as zeros on both sides.)
        let made = crate::upload::reserve_out_of_reach(ARENA as usize).and_then(|at| {
            let copy = crate::shadow::by_address(at as u64, ARENA, true);
            if copy.is_none() {
                crate::upload::release(at);
            }
            copy.map(|copy| (at, copy))
        });
        match made {
            None => {
                AHEAD_STATS[2].fetch_add(1, Relaxed);
                AHEAD_PAUSED.store(crate::frame::current() + ARENA_AGAIN, Relaxed);
            }
            Some((at, copy)) => {
                AHEAD_STATS[0].fetch_add(1, Relaxed);
                AHEAD_STATS[1].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
                let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_mut() {
                    Some(m) if m.ahead.is_none() => m.ahead = Some((at, copy)),
                    // (Not wanted after all: its copy goes before its memory.)
                    _ => {
                        drop(guard);
                        drop(copy);
                        crate::upload::release(at);
                    }
                }
            }
        }
        AHEAD_BUSY.store(false, Relaxed);
    }
}

/// Whether by-address arenas share a single `CreateReservedResource` buffer
/// (eliminating the N-arena `nonUniform` descriptor waterfall) and both the
/// arena and directory use plain CPU backing memory with explicit dirty-range
/// uploads instead of `MEM_WRITE_WATCH` (`VICTORY_BVH_ONE_ARENA=1`; off by
/// default until A/B-proven). Read once when by-address memory starts.
fn one_arena_wanted(device: &ID3D12Device) -> bool {
    if !crate::switch::on("VICTORY_BVH_ONE_ARENA")
        || !crate::shadow::cards()
        || !crate::host::send_own()
    {
        return false;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its own size.
    let ok = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    }
    .is_ok();
    ok && options.TiledResourcesTier.0 >= 1
}

/// Parses `VICTORY_BVH_FAULTS_ALL` (default [`FAULTS_ALL`], capped at [`MOST`]).
fn parse_faults_all(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(FAULTS_ALL, |n| n.min(MOST))
}

/// Parses `VICTORY_MEMORY_FAULT_PER_FRAME` (default [`FAULTS`], clamped to `1..=2048`).
fn parse_faults_per_frame(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(FAULTS, |n| n.clamp(1, 2048))
}

/// Per-frame faulted pages allowed (`VICTORY_MEMORY_FAULT_PER_FRAME`; default
/// [`FAULTS`] = 128). Raising this (e.g. 512) drains streaming bursts in fewer
/// frames instead of leaving RT shaders reading zeros for 20+ frames.
fn faults_per_frame_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        parse_faults_per_frame(std::env::var("VICTORY_MEMORY_FAULT_PER_FRAME").ok().as_deref())
    })
}

/// Total faulted pages allowed over a run (`VICTORY_BVH_FAULTS_ALL`; default
/// 2048). Raising this lets legitimate pages map after streaming instead of
/// faulting every frame forever.
fn faults_all_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| parse_faults_all(std::env::var("VICTORY_BVH_FAULTS_ALL").ok().as_deref()))
}

/// Whether a submission that asks for BVH compacted sizes (`GetBVHCompactedSize`,
/// mode 1) waits on the submitting title thread for the GPU to finish and land
/// the 8-byte sizes in title memory before returning (`VICTORY_BVH_SIZES_SYNC=1`;
/// off by default). Syncs streaming compaction bursts (`>= 8` queries in a
/// submission) and any never-written zero slot, while skipping small steady-state
/// rotating per-frame dynamic BLAS updates (`<= 7` non-zero slots) so gameplay
/// incurs zero synchronous GPU stalls.
pub(crate) fn sizes_sync_on() -> bool {
    crate::toggled_off!("VICTORY_BVH_SIZES_SYNC")
}

/// Minimum queries in one submission that unconditionally trigger a synchronous
/// `VICTORY_BVH_SIZES_SYNC` wait (streaming compaction bursts). Steady-state
/// frames query 1..=7 rotating dynamic BLASes into already-populated slots.
const SIZE_SYNC_BURST: usize = 8;

/// Tracks `VICTORY_BVH_SIZES_SYNC` sync vs steady-state skip decisions.
#[derive(Default)]
struct SizeTracker {
    synced: u64,
    skipped: u64,
}

impl SizeTracker {
    /// Whether `queries` require a synchronous GPU drain+settle before `submit`
    /// returns: true for streaming bursts (`>= SIZE_SYNC_BURST`) or any slot
    /// still holding `0` (never written yet).
    fn needs_sync(&mut self, queries: &[(u64, u64)], read_dst: impl Fn(u64) -> u64) -> bool {
        if queries.is_empty() {
            return false;
        }
        if queries.len() >= SIZE_SYNC_BURST || queries.iter().any(|&(_, dst)| read_dst(dst) == 0) {
            return true;
        }
        self.skipped += 1;
        false
    }

    fn record_synced(&mut self) -> (u64, u64) {
        self.synced += 1;
        (self.synced, self.skipped)
    }
}

static SIZE_TRACKER: Mutex<Option<SizeTracker>> = Mutex::new(None);

fn read_u64_mapped(at: u64) -> u64 {
    let mut b = [0u8; 8];
    crate::host::copy_mapped(b.as_mut_ptr(), at as *const u8, 8, false);
    u64::from_le_bytes(b)
}

/// Whether `queries` require a synchronous `VICTORY_BVH_SIZES_SYNC` wait.
pub(crate) fn needs_size_sync(queries: &[(u64, u64)]) -> bool {
    if !sizes_sync_on() || queries.is_empty() {
        return false;
    }
    let mut guard = SIZE_TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(SizeTracker::default).needs_sync(queries, read_u64_mapped)
}

/// Records a completed synchronous `VICTORY_BVH_SIZES_SYNC` drain+settle and
/// refreshes `VICTORY_BVH_TRACE` immediately before later lists reuse the slots.
pub(crate) fn record_synced_sizes(queries: &[(u64, u64)]) {
    let frame = crate::frame::current();
    let (n, skipped) = {
        let mut guard = SIZE_TRACKER.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert_with(SizeTracker::default).record_synced()
    };
    #[cfg(feature = "diagnostics")]
    if let Some(m) = MEMORY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.trace.look(frame);
    }
    if n <= 16 || n.is_power_of_two() || n.is_multiple_of(100) {
        tracing::info!(
            n,
            skipped,
            queries = queries.len(),
            frame,
            "submission synced for BVH compacted sizes (VICTORY_BVH_SIZES_SYNC)"
        );
    }
}

/// One pending `UpdateTileMappings` call mapping a 64 MiB heap onto a chunk
/// of a unified reserved arena buffer.
struct PendingTileMap {
    resource: ID3D12Resource,
    start_tile: u32,
    tiles: u32,
    heap: ID3D12Heap,
}

// SAFETY: D3D12 resource and heap COM pointers are free-threaded; queued under
// mutex and consumed on the host queue before any copy or shader touches them.
unsafe impl Send for PendingTileMap {}

static PENDING_TILES: Mutex<Vec<PendingTileMap>> = Mutex::new(Vec::new());
static PENDING_TILES_ANY: AtomicBool = AtomicBool::new(false);

/// Flushes any pending unified-arena tile mappings onto `queue`. Called under
/// the host submission lock immediately before `Host::card_before`.
/// Whether tile mappings wait to be made on the host queue
/// ([`flush_tile_maps`]).
pub(crate) fn tile_maps_pending() -> bool {
    PENDING_TILES_ANY.load(Ordering::Acquire)
}

/// Queues the mapping of `tiles` tiles of reserved buffer `resource` from tile `start_tile` on to the first tiles of `heap`;
/// made on the host queue at the next submission, before any list of it runs ([`flush_tile_maps`]).
pub(crate) fn queue_tile_map(resource: ID3D12Resource, start_tile: u32, tiles: u32, heap: ID3D12Heap) {
    PENDING_TILES.lock().unwrap_or_else(|e| e.into_inner()).push(PendingTileMap { resource, start_tile, tiles, heap });
    PENDING_TILES_ANY.store(true, Ordering::Release);
}

/// Drops the tile maps of `resource` still waiting for a queue: its heaps are being given back.
pub(crate) fn forget_tile_maps(resource: &ID3D12Resource) {
    PENDING_TILES.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p.resource != *resource);
}

pub(crate) fn flush_tile_maps(queue: &ID3D12CommandQueue) {
    if !PENDING_TILES_ANY.load(Ordering::Acquire) {
        return;
    }
    let pending = {
        let mut guard = PENDING_TILES.lock().unwrap_or_else(|e| e.into_inner());
        let taken = std::mem::take(&mut *guard);
        PENDING_TILES_ANY.store(false, Ordering::Release);
        taken
    };
    for entry in pending {
        let at = D3D12_TILED_RESOURCE_COORDINATE {
            X: entry.start_tile,
            Y: 0,
            Z: 0,
            Subresource: 0,
        };
        let size = D3D12_TILE_REGION_SIZE {
            NumTiles: entry.tiles,
            ..Default::default()
        };
        let flag = D3D12_TILE_RANGE_FLAG_NONE;
        let heap_start = 0u32;
        let count = entry.tiles;
        // With `VICTORY_CARD_STALL_TIME`: the call's time, on the drawing
        // queue the frame uses (`host::stall`).
        let timed = crate::host::stall::on().then(std::time::Instant::now);
        // SAFETY: live reserved buffer and 64 MiB default heap; called on the
        // host queue under the submission lock ahead of copies and dispatches.
        unsafe {
            queue.UpdateTileMappings(
                &entry.resource,
                1,
                Some(&raw const at),
                Some(&raw const size),
                &entry.heap,
                1,
                Some(&raw const flag),
                Some(&raw const heap_start),
                Some(&raw const count),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
        if let Some(timed) = timed {
            crate::host::stall::tile_mapped(timed.elapsed().as_micros() as u64);
        }
    }
}

/// One unified reserved buffer backing up to [`UNIFIED_CHUNKS`] 64 MiB arena
/// chunks behind a single descriptor slot (`copy = 0`).
struct Unified {
    copy: usize,
    cpu_base: usize,
    resource: ID3D12Resource,
    heaps: Vec<ID3D12Heap>,
    chunks: usize,
}

/// What a draw or dispatch does with title memory by address.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Use {
    Reads,
    /// Stores by address, as the structure builder; `back`: its results in
    /// small title buffers come back.
    Builds { back: bool },
}

/// A page of title memory in an arena.
struct Held {
    /// Where in the arena's memory, and the arena's place in `copies`.
    at: usize,
    copy: usize,
    /// The write-watch asking after which it was last taken (0: never).
    taken: u64,
    /// The frame it was last looked at in, and the one it came in.
    looked: u64,
    born: u64,
    /// Packed structures that have bytes in it, and whether it is held for
    /// them alone.
    owners: u32,
    theirs: bool,
}

/// A packed structure the builder came to.
struct Packed {
    /// The frame it last did.
    frame: u64,
    len: u64,
    /// Its first two dwords in title memory.
    header: u64,
}

/// The pages of arenas this module wrote since [`settle`] last took them up
/// (with `VICTORY_MEMORY_DIRTY`): per copy's number, the page numbers inside
/// the arena. Written and taken under the mutex.
#[derive(Default)]
struct Dirty {
    on: bool,
    pages: HashMap<usize, std::collections::BTreeSet<u32>>,
}

impl Dirty {
    /// `len` bytes at `offset` of copy `copy` were written (after the write).
    fn mark(&mut self, copy: usize, offset: u64, len: u64) {
        if !self.on || len == 0 {
            return;
        }
        let pages = self.pages.entry(copy).or_default();
        for page in offset / PAGE..=(offset + len - 1) / PAGE {
            pages.insert(page as u32);
        }
    }

    /// Everything noted, as runs of pages per copy; nothing is noted after.
    fn take(&mut self) -> Vec<(usize, Vec<(u32, u32)>)> {
        let mut all: Vec<_> = self.pages.drain().filter(|(_, pages)| !pages.is_empty()).map(|(copy, pages)| (copy, runs_of(&pages, RUNS))).collect();
        // (The copies in the order they were made: the same order each time.)
        all.sort_unstable_by_key(|run| run.0);
        all
    }
}

/// The pages as runs `[first, end)`, at most `most` of them: the smallest
/// gaps are closed first (ties close earlier gaps first, keeping later ones).
fn runs_of(pages: &std::collections::BTreeSet<u32>, most: usize) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some(run) if run.1 == page => run.1 += 1,
            _ => runs.push((page, page + 1)),
        }
    }
    let most = most.max(1);
    if runs.len() <= most {
        return runs;
    }
    if most == 1 {
        return vec![(runs[0].0, runs[runs.len() - 1].1)];
    }
    // Merging adjacent runs never changes any other gap size, so keeping the
    // `most - 1` largest gaps (breaking ties toward larger index) matches the
    // iterative smallest-earliest-gap removal in O(K) time.
    let keep = most - 1;
    let mut gaps: Vec<(u32, usize)> = (1..runs.len())
        .map(|i| (runs[i].0 - runs[i - 1].1, i))
        .collect();
    gaps.select_nth_unstable_by(keep, |a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut splits: Vec<usize> = gaps[..keep].iter().map(|&(_, i)| i).collect();
    splits.sort_unstable();
    let mut out = Vec::with_capacity(most);
    let mut start = 0;
    for split in splits {
        out.push((runs[start].0, runs[split - 1].1));
        start = split;
    }
    out.push((runs[start].0, runs[runs.len() - 1].1));
    out
}

struct Memory {
    /// Unified reserved-buffer arena + direct-dirty directory mode
    /// (`VICTORY_BVH_ONE_ARENA=1`).
    one_arena: bool,
    /// Unified reserved arenas (normally 1, holding up to 1,984 MiB behind
    /// descriptor slot `base + 1`).
    unified: Vec<Unified>,
    /// The CPU's entries (number, offset), and the copy shaders read.
    directory: (*mut u32, Arc<Shadow>),
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]`.
    copies: Vec<Arc<Shadow>>,
    /// The set of copies a list brings up to date, made for the number of
    /// copies it holds. Copies only ever grow in number, and a copy's span and
    /// whether it is an arena do not change after it is numbered, so a set
    /// stays right while the count is the same.
    set: Option<Arc<CopySet>>,
    /// Places of title buffers' copies among `copies`.
    numbers: HashMap<usize, usize>,
    /// Arenas: place in `copies`, address.
    arenas: Vec<(usize, usize)>,
    /// By title page.
    pages: HashMap<u64, Held>,
    /// Their numbers in the order they came, and where the sweep is.
    order: Vec<u64>,
    sweep: usize,
    /// Windows of title memory itself ([`Memory::map`]).
    windows: usize,
    /// Packed structures the builder came to: the frame it last did.
    packed: HashMap<u64, Packed>,
    /// Their addresses in the order they came, and where the sweep is.
    packed_order: Vec<u64>,
    packed_sweep: usize,
    /// Places of pages that are free: the copy, the address in the arena.
    free: Vec<(usize, usize)>,
    /// Copies of title buffers the builder may store in.
    open: std::collections::HashSet<usize>,
    /// Pages taken from faults.
    faulted: usize,
    /// The frame the faults were last read in.
    frame: u64,
    /// Bounded scratch for the frame's fault snapshot (opt-in).
    fault_pages: Vec<u64>,
    /// Pages asked for this frame that are not the title's memory.
    refused: std::collections::HashSet<u64>,
    /// Pages the "no copy" line has named, for the run: a page a shader finds
    /// empty every frame (one pointer gone astray, not the title's memory) is
    /// said once, not once a frame ([`Memory::take_faults`]).
    told: std::collections::HashSet<u64>,
    /// No arena is asked for before this frame ([`Memory::another`]).
    no_arena_before: u64,
    /// With [`arenas_ahead`]: an arena the thread made, its memory and its
    /// copy, not numbered yet; [`Memory::another`] takes it.
    ahead: Option<(usize, Arc<Shadow>)>,
    /// Per copy's number: whether it is an arena (memory only this module
    /// writes).
    arena_flags: Vec<bool>,
    /// Arena pages written and not yet brought up ([`settle`]).
    dirty: Dirty,
    /// Why [`Memory::map`] last said no (one of the `WHY_` numbers).
    why: usize,
    stats: Stats,
    #[cfg(feature = "diagnostics")]
    dump: dump::Dump,
    #[cfg(feature = "diagnostics")]
    trace: trace::Trace,
}

/// Since the last report.
#[derive(Default)]
struct Stats {
    from: Option<(std::time::Instant, u64)>,
    uses: [u64; 2],
    faults: u64,
    unknown: u64,
    back: u64,
    /// Pages looked at, bytes that changed, packed structures sent.
    looked: u64,
    changed: u64,
    packed: u64,
    packed_bytes: u64,
    gone: u64,
    /// Pages that came for an address in constants, a written view, another
    /// view, a structure named in upload memory.
    came: [u64; 4],
    micros: u64,
    /// Where the recording threads' time goes around the one mutex, in
    /// microseconds over all threads: waiting for it at a dispatch; holding
    /// it for the frame's first look (faults, the sweep), for new arenas,
    /// for what the constants and the root views name, for the views and
    /// the bringing up; and at a submission, waiting for it and landing.
    /// (Run rt-2: 36 s of the recording threads a frame once 19 arenas were
    /// held, against 95 ms without the builder, and no number said where.)
    waited: u64,
    held: [u64; 5],
    landing: [u64; 2],
    /// Times every copy was asked to be brought up to date by a list.
    brought_up: u64,
    /// Root views outside buffers made ready with a length the builder's
    /// call gave ([`structure_extent`]), and with a guessed one.
    sized: [u64; 2],
    /// Times an arena could not be had.
    no_arena: u64,
    /// With [`arenas_ahead`]: arenas taken from the thread's slot, and
    /// arenas made on a recording thread under the mutex.
    arenas_made: [u64; 2],
    /// With [`ask_runs`]: microseconds in `possible` and its calls, of them
    /// the microseconds in the root views' section; microseconds there in
    /// `named_in_upload` and in bringing up; root views whose page was held
    /// and not asked about.
    asks: [u64; 6],
    /// Of the pages shaders found empty: those below 4 GiB (not memory of
    /// the title's the directory covers: an offset on a base that read 0),
    /// those inside a structure the builder's calls named, and those of the
    /// rest that were given a place from the budgets; then those left
    /// without one because the budget for the run was spent, because the
    /// frame's was, and because the memory is not the title's.
    fault_kinds: [u64; 6],
    /// Pages shaders found empty that [`Memory::map`] refused, by the
    /// reason (the `WHY_` numbers).
    refusals: [u64; WHYS],
    /// Pages whole in a title buffer that went to `map` outside the budgets
    /// (`VICTORY_MEMORY_BUFFER_FAULTS`): given a place, refused.
    buffered: [u64; 2],
}

// SAFETY: the mappings are of memory the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// GPU virtual address of the primary unified reserved arena (`copy == 1`)
    /// when `VICTORY_BVH_ONE_ARENA=1` is active; 0 otherwise.
    pub(crate) arena: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    /// Bit 31 (`MEMORY_BASE_ARENA`) is set when `arena != 0`.
    pub(crate) base: u32,
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let bytes = u64::from(MEMORY_PAGES) * 8;
        let one_arena = one_arena_wanted(&host.device) && host.card_ready();
        let (entries, directory) = if one_arena {
            // Plain zeroed CPU memory (no MEM_WRITE_WATCH) + card buffer,
            // uploaded via explicit dirty ranges on entry writes.
            // SAFETY: reserving and committing `bytes` of zeroed RW memory.
            let raw = unsafe { VirtualAlloc(std::ptr::null(), bytes as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            if raw.is_null() {
                return None;
            }
            let (buffer, used) = host.card_buffer(bytes)?;
            crate::host::name(&buffer, || "title memory by address: directory (direct)".into());
            let dir = crate::shadow::by_address_direct(buffer, raw.cast::<u8>(), raw as u64, bytes, bytes);
            if used {
                dir.resend(0, bytes as usize);
            }
            (raw as usize, dir)
        } else {
            // Zeroed, and watched for writes as the title's memory is.
            // The CPU and the card's shadow copy read it, never a title address,
            // so a wide output (little room below 2^37) keeps it out of reach.
            let entries = if crate::upload::keep_below_37_free() {
                crate::upload::reserve_out_of_reach(bytes as usize)?
            } else {
                crate::upload::reserve(bytes as usize)?
            };
            // (Fresh: nothing wrote it, and it starts as zeros on both sides.)
            let directory = crate::shadow::by_address(entries as u64, bytes, true)?;
            crate::host::name(&directory.buffer, || "title memory by address: directory".into());
            (entries, directory)
        };
        let total = MEMORY_FAULTS as usize + watch_dwords();
        let (faults, data) = host.shared_buffer(total as u64 * 4)?;
        crate::host::name(&faults, || "title memory by address: faults".into());
        // SAFETY: a fresh mapping of at least that many bytes.
        unsafe { std::ptr::write_bytes(data, 0, total * 4) };
        // SAFETY: a live buffer.
        let gpu = unsafe { faults.GetGPUVirtualAddress() };
        tracing::info!(
            one_arena,
            faults_all = faults_all_limit(),
            "title memory by address: a shader reads or writes through raw addresses"
        );
        DIRECTORY.store(entries, std::sync::atomic::Ordering::Release);
        let mut mem = Memory {
            one_arena,
            unified: Vec::new(),
            directory: (entries as *mut u32, directory),
            faults: (faults, data.cast::<u32>(), gpu),
            copies: Vec::new(),
            set: None,
            numbers: HashMap::new(),
            arenas: Vec::new(),
            pages: HashMap::new(),
            order: Vec::new(),
            sweep: 0,
            windows: 0,
            packed: HashMap::new(),
            packed_order: Vec::new(),
            packed_sweep: 0,
            free: Vec::new(),
            open: Default::default(),
            faulted: 0,
            frame: u64::MAX,
            fault_pages: Vec::new(),
            refused: Default::default(),
            told: Default::default(),
            no_arena_before: 0,
            ahead: None,
            arena_flags: Vec::new(),
            dirty: Dirty { on: dirty_on(), ..Default::default() },
            why: 0,
            stats: Stats::default(),
            #[cfg(feature = "diagnostics")]
            dump: Default::default(),
            #[cfg(feature = "diagnostics")]
            trace: Default::default(),
        };
        if victory_shader::emit::fast_memory() {
            // Pre-mark impossible title GPU pages (`< 0x1_0000` and the clamp
            // sentinel `MEMORY_PAGES - 1`) with `MEMORY_READ_ONLY` (`copy == 0`)
            // so shaders read zeros without hammering `SLOT_FAULTS` over PCIe.
            for page in 0..0x1_0000u64 {
                // SAFETY: inside the directory.
                unsafe { mem.entry(page).write_volatile(MEMORY_READ_ONLY) };
            }
            let last = u64::from(MEMORY_PAGES) - 1;
            // SAFETY: inside the directory.
            unsafe { mem.entry(last).write_volatile(MEMORY_READ_ONLY) };
            if one_arena {
                mem.directory.1.resend(0, 0x1_0000 * 8);
                mem.directory.1.resend(last as usize * 8, last as usize * 8 + 8);
            } else {
                crate::watch::wrote(mem.directory.0 as usize, 0x1_0000 * 8);
                crate::watch::wrote(mem.entry(last) as usize, 8);
            }
        }
        if one_arena {
            // Reserve `copy = 0` (directory entry 1) for the primary unified
            // arena before any title buffer is numbered, so `SLOT_ARENA`
            // always matches `copy == 1` (`0` bytes of VRAM/RAM committed until
            // the first `another_unified` chunk).
            mem.init_unified();
        }
        Some(mem)
    }

    /// The directory's entry of `page`.
    fn entry(&self, page: u64) -> *mut u32 {
        debug_assert!(page < u64::from(MEMORY_PAGES));
        // SAFETY: inside the directory.
        unsafe { self.directory.0.add(page as usize * 2) }
    }

    /// Writes `page`'s directory entry and, in `one_arena` mode, marks the
    /// 8-byte entry dirty for direct GPU upload without `MEM_WRITE_WATCH`.
    fn set_entry(&self, page: u64, n: usize, offset: u64, read_only: bool) {
        let entry = self.entry(page);
        if read_only {
            close(entry, n, offset);
        } else {
            fill(entry, n, offset);
        }
        if self.one_arena {
            let at = page as usize * 8;
            self.directory.1.resend(at, at + 8);
        }
    }

    /// Clears `page`'s directory entry and marks it dirty in `one_arena` mode.
    fn clear_entry(&self, page: u64) {
        // SAFETY: an entry of the directory, under the mutex.
        unsafe { self.entry(page).write_volatile(0) };
        if self.one_arena {
            let at = page as usize * 8;
            self.directory.1.resend(at, at + 8);
        }
    }

    /// The place in `copies` of the copy that holds `page`, if one does.
    fn copy_of(&self, page: u64) -> Option<usize> {
        if page >= u64::from(MEMORY_PAGES) {
            return None;
        }
        // SAFETY: an entry of the directory.
        ((unsafe { self.entry(page).read() } & !MEMORY_READ_ONLY) as usize).checked_sub(1)
    }

    /// Whether `page` can be given a place: in the directory, not turned down
    /// this frame, and the title's GPU memory. (A shader's pointer, or a
    /// constant taken for an address, may be anything.)
    fn possible(&mut self, page: u64) -> bool {
        if !ask_runs() {
            return self.possible_now(page);
        }
        let started = std::time::Instant::now();
        let ours = self.possible_now(page);
        self.stats.asks[0] += started.elapsed().as_micros() as u64;
        self.stats.asks[1] += 1;
        ours
    }

    fn possible_now(&mut self, page: u64) -> bool {
        // Not the last entry: addresses past the directory read it, and it
        // stays empty.
        if page < 0x1_0000 || page >= u64::from(MEMORY_PAGES) - 1 {
            self.why = WHY_RANGE;
            return false;
        }
        // A piece's address (`crate::pieces`) is no memory of the process's: there if a buffer of pieces is.
        if crate::pieces::holds(page * PAGE, PAGE) {
            return crate::pieces::answer(page * PAGE).is_some();
        }
        if self.refused.contains(&page) {
            self.why = WHY_AGAIN;
            return false;
        }
        // With `VICTORY_MEMORY_LEAN` the call may have asked already, before
        // it took the mutex ([`ask_ahead_of_the_mutex`]).
        let refusal = match asked_before(page) {
            Some(answer) => {
                LEAN[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                answer
            }
            None => not_ours(page),
        };
        let ours = refusal.is_none();
        if let Some(why) = refusal {
            self.why = why;
        }
        if !ours {
            self.refused.insert(page);
            self.stats.unknown += 1;
        }
        ours
    }

    /// Gives a copy a number, if one is left.
    fn number(&mut self, shadow: Arc<Shadow>) -> Option<usize> {
        let key = Arc::as_ptr(&shadow) as usize;
        if let Some(&n) = self.numbers.get(&key) {
            return Some(n);
        }
        if self.copies.len() >= COPIES as usize {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(COPIES, id = "E-GPU-MEMORY-TITLE-MEMORY-ADDRESS-NUMBER", "title memory by address: no number left for another copy; its pages read zeros"));
            return None;
        }
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        self.copies.push(shadow);
        // (At the push: a quiet call never sees more copies than there are.)
        COPIES_NOW.store(self.copies.len(), std::sync::atomic::Ordering::Release);
        let n = self.copies.len() - 1;
        self.numbers.insert(key, n);
        Some(n)
    }

    /// Gives `page` a place, if it has none and the memory is the title's;
    /// whether it has one then.
    fn map(&mut self, page: u64) -> bool {
        // A buffer of pieces: the pages name its host copy. (A buffer of a piece's own may be gone and another in its
        // slots: a page that names another copy is given the one there now.)
        let piece_buffer = crate::pieces::holds(page * PAGE, PAGE).then(|| crate::pieces::answer(page * PAGE)).flatten();
        if let Some(n) = self.copy_of(page)
            && piece_buffer.as_ref().is_none_or(|b| self.copies.get(n).is_some_and(|c| Arc::ptr_eq(c, b)))
        {
            return true;
        }
        if !self.possible(page) {
            return false;
        }
        let start = page * PAGE;
        if let Some(shadow) = piece_buffer {
            let Some(n) = self.number(shadow.clone()) else {
                return self.refuse(WHY_NO_NUMBER);
            };
            let (first, len) = shadow.span();
            let mut at = first;
            while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                self.set_entry(at / PAGE, n, at - first, true);
                at += PAGE;
            }
            return self.copy_of(page).is_some() || self.refuse(WHY_NO_COPY);
        }
        // The card's own memory (`crate::native_r2`) is the card's already, in place: this walk takes copies of the
        // title's memory by reading it on the CPU, which across the bus is 0.1 GB/s.
        if crate::native_r2::owns(start, PAGE) {
            return false;
        }
        if crate::shadow::in_buffer(start, PAGE).is_some() {
            let Some(shadow) = crate::shadow::find(start, PAGE) else {
                return self.refuse(WHY_NO_COPY);
            };
            let fresh = !self.numbers.contains_key(&(Arc::as_ptr(&shadow) as usize));
            let Some(n) = self.number(shadow.clone()) else {
                return self.refuse(WHY_NO_NUMBER);
            };
            // Every page the copy holds whole, not only the one asked for.
            // shortcut: a page of a title buffer inside this one that has a
            // copy of its own is given this copy too.
            if fresh {
                let (first, len) = shadow.span();
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    let p = at / PAGE;
                    if self.copy_of(p).is_none() {
                        self.set_entry(p, n, at - first, true);
                    }
                    at += PAGE;
                }
            }
            if self.copy_of(page).is_none() {
                self.set_entry(page, n, start - shadow.span().0, true);
            }
            return true;
        }
        // Small title buffers in it: what the builder stores in them comes
        // back, so title memory itself.
        if self.windows < WINDOWS && crate::shadow::small_buffer_in(start, PAGE, BACK) {
            // (Title memory: its bytes are the title's, never fresh.)
            if let Some(shadow) = crate::shadow::by_address(start, PAGE, false)
                && let Some(n) = self.number(shadow)
            {
                self.windows += 1;
                self.set_entry(page, n, 0, false);
                return true;
            }
            return self.refuse(WHY_NO_WINDOW);
        }
        if self.pages.len() >= MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(MOST, id = "E-GPU-MEMORY-TITLE-MEMORY-ADDRESS-MORE", "title memory by address: no more pages are taken; others read zeros"));
            return self.refuse(WHY_FULL);
        }
        if let Some((copy, at)) = self.free.pop() {
            self.hold(page, at, copy);
            return true;
        }
        if !self.another() {
            return self.refuse(WHY_NO_ARENA);
        }
        let Some((copy, at)) = self.free.pop() else {
            return self.refuse(WHY_NO_ARENA);
        };
        self.hold(page, at, copy);
        true
    }

    /// `false`, with the reason [`Memory::map`] gave it (for the report).
    fn refuse(&mut self, why: usize) -> bool {
        self.why = why;
        false
    }

    /// Whether copy `n` is an arena: memory only this module writes.
    fn is_arena(&self, n: usize) -> bool {
        self.arena_flags.get(n).copied().unwrap_or(false)
    }

    /// Another arena's pages.
    fn another(&mut self) -> bool {
        if self.one_arena && self.another_unified() {
            return true;
        }
        // One that could not be had is not asked for again at once: every
        // builder dispatch comes through here, a thousand and more a frame,
        // and a search of the title's whole address space that finds no
        // room takes milliseconds (runs rt-2 and rt-4: 5 to 18 s of every
        // frame went here, under the mutex, and the title's watchdog ended
        // both runs).
        if self.frame < self.no_arena_before {
            return false;
        }
        let failed = |m: &mut Memory, what: &'static str, error: u32| {
            m.no_arena_before = m.frame + ARENA_AGAIN;
            m.stats.no_arena += 1;
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                tracing::warn!(
                    what,
                    error,
                    arenas = m.arenas.len(),
                    pages = m.pages.len(),
                    id = "E-GPU-MEMORY-TITLE-MEMORY-ADDRESS-ANOTHER",
                    "title memory by address: another arena could not be had; pages without a place read zeros until one can"
                );
            }
            false
        };
        // One the thread made ahead ([`arenas_ahead`]) is numbered here, as
        // one made now would be: every list learns of it at the same moment.
        let (at, copy) = match self.ahead.take() {
            Some((at, copy)) => {
                self.stats.arenas_made[0] += 1;
                (at, Some(copy))
            }
            None => {
                // (Where shaders do not look for it: they get its copy's number.)
                let Some(at) = crate::upload::reserve_out_of_reach(ARENA as usize) else {
                    return failed(self, "no address space for it", crate::upload::last_error());
                };
                if arenas_ahead() {
                    self.stats.arenas_made[1] += 1;
                }
                // (Fresh: nothing wrote it, and it starts as zeros on both sides.)
                (at, crate::shadow::by_address(at as u64, ARENA, true))
            }
        };
        let Some(n) = copy.and_then(|s| self.number(s)) else {
            // (Its memory is of no use without its copy.)
            crate::upload::release(at);
            return failed(self, "no copy of it on the host", 0);
        };
        self.arenas.push((n, at));
        if self.arena_flags.len() <= n {
            self.arena_flags.resize(n + 1, false);
        }
        self.arena_flags[n] = true;
        // The lowest first.
        self.free.extend((0..(ARENA / PAGE) as usize).rev().map(|i| (n, at + i * PAGE as usize)));
        true
    }

    /// Creates a new unified reserved arena (`UNIFIED_SIZE` virtual bytes, 0
    /// VRAM/RAM committed until chunks are added) and numbers it in `copies`.
    fn init_unified(&mut self) -> bool {
        let Some(host) = host() else {
            return false;
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: UNIFIED_SIZE,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: valid reserved buffer description; out pointer is ours.
        let made = unsafe {
            host.device.CreateReservedResource(
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
        };
        let Ok(()) = made else {
            tracing::warn!(error = ?made.err(), id = "E-GPU-MEMORY-UNIFIED-RESERVED-ARENA-CREATION", "unified reserved arena creation failed; falling back to per-arena buffers");
            return false;
        };
        let Some(resource) = resource else {
            return false;
        };
        let idx = self.unified.len();
        crate::host::name(&resource, || format!("title memory by address: unified arena {idx}"));
        // Reserve contiguous CPU virtual address space with 0 committed RAM.
        // SAFETY: reserving address space only; chunks commit on demand.
        let raw = unsafe { VirtualAlloc(std::ptr::null(), UNIFIED_SIZE as usize, MEM_RESERVE, PAGE_READWRITE) };
        if raw.is_null() {
            return false;
        }
        let cpu_base = raw as usize;
        let shadow = crate::shadow::by_address_direct(
            resource.clone(),
            raw.cast::<u8>(),
            cpu_base as u64,
            UNIFIED_SIZE,
            0,
        );
        let Some(copy) = self.number(shadow) else {
            return false;
        };
        self.unified.push(Unified {
            copy,
            cpu_base,
            resource,
            heaps: Vec::new(),
            chunks: 0,
        });
        true
    }

    /// Commits another 64 MiB chunk inside the unified reserved buffer arena
    /// (`VICTORY_BVH_ONE_ARENA=1`), sharing one GPU descriptor slot (`copy = 0`)
    /// for up to 1,984 MiB (31 chunks) with zero `MEM_WRITE_WATCH` overhead.
    fn another_unified(&mut self) -> bool {
        let Some(host) = host() else {
            return false;
        };
        if self.unified.last().is_none_or(|u| u.chunks >= UNIFIED_CHUNKS) && !self.init_unified() {
            return false;
        }
        let u = self.unified.last_mut().expect("unified arena just created");
        let chunk = u.chunks;
        let chunk_cpu = u.cpu_base + chunk * ARENA as usize;
        // SAFETY: committing one 64 MiB chunk inside our reserved VA range.
        let committed = unsafe {
            VirtualAlloc(chunk_cpu as *const _, ARENA as usize, MEM_COMMIT, PAGE_READWRITE)
        };
        if committed.is_null() {
            tracing::warn!(chunk, id = "E-GPU-MEMORY-UNIFIED-ARENA-CPU-CHUNK", "unified arena CPU chunk commit failed");
            return false;
        }
        let heap_desc = D3D12_HEAP_DESC {
            SizeInBytes: ARENA,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        let _call = crate::freeze::call("CreateHeap (an arena's chunk)", heap_desc.SizeInBytes);
        // SAFETY: valid 64 MiB default buffer heap description.
        if let Err(e) = unsafe { host.device.CreateHeap::<ID3D12Heap>(&raw const heap_desc, &raw mut heap) } {
            tracing::warn!(chunk, error = %e, id = "E-GPU-MEMORY-UNIFIED-ARENA-GPU-HEAP", "unified arena GPU heap creation failed; falling back");
            return false;
        }
        let Some(heap) = heap else {
            return false;
        };
        // Keep unified BVH arena heaps resident in VRAM while there is headroom;
        // under VRAM pressure (>= 85% budget) leave new chunks at NORMAL so WDDM
        // does not evict render targets or DLSS buffers.
        let vram_headroom = host
            .video_memory()
            .is_none_or(|[budget, used, ..]| budget == 0 || used.saturating_add(ARENA) < budget / 100 * 85);
        if vram_headroom
            && let Ok(dev1) = host.device.cast::<ID3D12Device1>()
            && let Ok(pageable) = heap.cast::<ID3D12Pageable>()
        {
            let obj = Some(pageable);
            let prio = D3D12_RESIDENCY_PRIORITY_HIGH;
            // SAFETY: live device1 and pageable heap, one entry in both pointers.
            let _ = unsafe { dev1.SetResidencyPriority(1, &raw const obj, &raw const prio) };
        }
        let copy = u.copy;
        {
            let mut pending = PENDING_TILES.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(PendingTileMap {
                resource: u.resource.clone(),
                start_tile: (chunk as u32) * ARENA_TILES,
                tiles: ARENA_TILES,
                heap: heap.clone(),
            });
            PENDING_TILES_ANY.store(true, Ordering::Release);
        }
        u.heaps.push(heap);
        u.chunks += 1;
        crate::shadow::add_window_card_bytes(ARENA);
        UNIFIED_MADE.fetch_add(ARENA, Ordering::Relaxed);
        self.arenas.push((copy, chunk_cpu));
        self.free.extend((0..(ARENA / PAGE) as usize).rev().map(|i| (copy, chunk_cpu + i * PAGE as usize)));
        true
    }

    /// `page` is held at `at` in the arena that is `copy`.
    fn hold(&mut self, page: u64, at: usize, copy: usize) {
        self.pages.insert(page, Held { at, copy, taken: 0, looked: u64::MAX, born: self.frame, owners: 0, theirs: false });
        self.order.push(page);
        let offset = at as u64 - self.copies[copy].span().0;
        self.set_entry(page, copy, offset, false);
    }

    /// The packed structure at `address` is gone: the pages it alone had are
    /// given back.
    fn gone(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in address / PAGE..=(address + packed.len - 1) / PAGE {
            let Some(held) = self.pages.get_mut(&page) else { continue };
            held.owners = held.owners.saturating_sub(1);
            if held.owners == 0 && held.theirs {
                self.free.push((held.copy, held.at));
                self.pages.remove(&page);
                if self.one_arena {
                    self.clear_entry(page);
                } else {
                    // SAFETY: an entry of the directory, under the mutex.
                    unsafe { self.entry(page).write_volatile(0) };
                    // At a submission the place may be given again by `place`
                    // in the same `land`: the card's directory learns of the
                    // zero with this submission ([`land_sent`]). (Gone between
                    // submissions, the note costs the next one a page's look.)
                    if land_sent() {
                        let entry = self.entry(page) as usize;
                        crate::watch::wrote(entry, 8);
                        note_landed(&self.directory.1, entry, entry + 8);
                    }
                }
            }
        }
        self.stats.gone += 1;
    }

    /// Whether the packed structure at `address` is still in title memory.
    fn there(&self, address: u64) -> bool {
        let mut header = [0u8; 8];
        crate::texture::committed(address as *const u8, 8) && {
            crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
            self.packed.get(&address).is_some_and(|p| p.header == u64::from_le_bytes(header))
        }
    }

    /// Looks at some of the pages and packed structures again.
    fn look_again(&mut self) {
        for _ in 0..self.order.len().div_ceil(SWEEP) {
            self.sweep = (self.sweep + 1) % self.order.len();
            let page = self.order[self.sweep];
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            } else {
                self.order.swap_remove(self.sweep);
                if self.order.is_empty() {
                    break;
                }
            }
        }
        for _ in 0..self.packed_order.len().div_ceil(SWEEP) {
            self.packed_sweep = (self.packed_sweep + 1) % self.packed_order.len();
            let address = self.packed_order[self.packed_sweep];
            if !self.packed.contains_key(&address) {
                self.packed_order.swap_remove(self.packed_sweep);
                if self.packed_order.is_empty() {
                    break;
                }
            } else if !self.there(address) {
                self.gone(address);
            }
        }
    }

    /// A dispatch of the builder was given `address` to write: if it is in a
    /// title buffer's copy, stores by address reach that from here on.
    fn opens(&mut self, address: u64) {
        let Some(n) = self.map(address / PAGE).then(|| self.copy_of(address / PAGE)).flatten() else {
            return;
        };
        if self.pages.contains_key(&(address / PAGE)) || !self.open.insert(n) {
            return;
        }
        // (Its pages hold what the CPU writes beside the builder's scratch.)
        self.copies[n].keep_stores();
        let (first, len) = self.copies[n].span();
        tracing::info!(
            start = format_args!("{first:#x}"),
            len,
            "title memory by address: the structure builder may store in a title buffer"
        );
        for page in first.div_ceil(PAGE)..(first + len) / PAGE {
            if self.copy_of(page) == Some(n) {
                self.set_entry(page, n, page * PAGE - first, false);
            }
        }
    }

    /// [`Memory::map`] of the pages of `[address, address + len)`, up to the
    /// first that is not the title's, and what the title wrote there since
    /// they were taken goes into the arenas.
    fn ready(&mut self, address: u64, len: u64) {
        let first = address / PAGE;
        let mut end = first;
        while end * PAGE < address + len && self.map(end) {
            end += 1;
        }
        self.bring(first, end);
    }

    /// Takes the pages `[first, end)` that are in arenas from title memory
    /// where it wrote them.
    fn bring(&mut self, first: u64, end: u64) {
        // Once a frame: the builder names the same pages list after list.
        let frame = self.frame;
        if !(first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame)) {
            return;
        }
        let started = std::time::Instant::now();
        let answer = crate::watch::writes((first * PAGE) as usize, (end * PAGE) as usize, true);
        for page in first..end {
            let Some(held) = self.pages.get_mut(&page) else {
                continue;
            };
            if held.looked == frame {
                continue;
            }
            held.looked = frame;
            self.stats.looked += 1;
            let wrote = answer
                .as_ref()
                .map(|(_, w)| w.binary_search_by_key(&(page as usize), |w| w.0).map_or(0, |i| w[i].1));
            let now = answer.as_ref().map_or(1, |a| a.0);
            let stale = held.taken == 0 || wrote.is_none_or(|w| w > held.taken);
            if !stale {
                continue;
            }
            let never = std::mem::replace(&mut held.taken, now.max(1)) == 0;
            let shadow = &self.copies[held.copy];
            let direct = shadow.unwatched();
            let base = held.at - shadow.span().0 as usize;
            let was = self.stats.changed;
            let mut title = [0u8; PIECE];
            let mut dirty = Vec::new();
            for piece in (0..PAGE as usize).step_by(PIECE) {
                let from = (page * PAGE) as usize + piece;
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, PIECE, false);
                // SAFETY: a page of an arena of ours, under the mutex.
                let ours = unsafe { std::slice::from_raw_parts_mut((held.at + piece) as *mut u8, PIECE) };
                if direct && !never {
                    self.stats.changed += merge_runs(&title, ours, base + piece, &mut dirty) as u64 * 4;
                } else {
                    self.stats.changed += merge(&title, ours, never) as u64 * 4;
                }
            }
            // Written now (a page taken for the first time whole, or one that
            // had dwords differ): the submission brings it up
            // ([`settle`]), after the bytes are in.
            if never || self.stats.changed != was {
                self.dirty.mark(held.copy, base as u64, PAGE);
            }
            if never {
                shadow.resend(base, base + PAGE as usize);
            } else if direct {
                for (from, to) in dirty {
                    shadow.resend(from, to);
                }
            }
        }
        self.stats.micros += started.elapsed().as_micros() as u64;
    }

    /// The bytes of a packed structure title memory has at `address` by now,
    /// and its first two dwords.
    fn packed_at(&self, address: u64) -> Option<(u64, u64)> {
        if address & 0xFF != 0 {
            return None;
        }
        let mut header = [0u8; 8];
        crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
        let header = u64::from_le_bytes(header);
        Some((packed_len(header)?, header))
    }

    /// At the submission of a list whose builder dispatch was given `address`
    /// outside buffers, in the order of its copies: what title memory has
    /// there now goes up. When the dispatch is recorded it may not be there
    /// yet: the title's queue waits for its streaming. (Nothing is asked of
    /// the write watch here: the submission's asking stands.)
    fn land(&mut self, address: u64) {
        let page = address / PAGE;
        if !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize) {
            return;
        }
        let Some((len, header)) = self.packed_at(address) else {
            // Anything else: what came since its page was first taken.
            for page in page..=(address + VIEW - 1) / PAGE {
                if self.pages.get(&page).is_some_and(|h| h.born + YOUNG >= self.frame) {
                    self.take(page, 0, PAGE as usize, false);
                }
            }
            return;
        };
        if let Some(known) = self.packed.get_mut(&address) {
            let soon = known.frame + AGAIN >= self.frame;
            known.frame = self.frame;
            if known.header == header && soon {
                return;
            }
            if known.header != header {
                self.gone(address);
            }
        }
        let last = (address + len - 1) / PAGE;
        if !self.packed.contains_key(&address) {
            self.packed.insert(address, Packed { frame: self.frame, len, header });
            self.packed_order.push(address);
            for page in page..=last {
                let new = self.copy_of(page).is_none();
                if new && !self.place(page) {
                    continue;
                }
                if let Some(held) = self.pages.get_mut(&page) {
                    held.owners += 1;
                    held.theirs |= new;
                }
            }
            self.stats.packed_bytes += len;
        }
        for page in page..=last {
            let from = address.max(page * PAGE) - page * PAGE;
            let to = (address + len).min((page + 1) * PAGE) - page * PAGE;
            self.take(page, from as usize, to as usize, true);
        }
        self.stats.packed += 1;
    }

    /// A place in an arena for a page of committed title memory, at a
    /// submission: only one there is already (the list brings up the arenas
    /// it knew when it was recorded).
    fn place(&mut self, page: u64) -> bool {
        if page < 0x1_0000
            || page >= u64::from(MEMORY_PAGES) - 1
            || !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize)
            || crate::shadow::in_buffer(page * PAGE, PAGE).is_some()
        {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        if !self.one_arena {
            crate::watch::wrote(self.entry(page) as usize, 8);
            // The entry goes up with this submission, with the page's bytes
            // ([`land_sent`]).
            if land_sent() {
                let entry = self.entry(page) as usize;
                note_landed(&self.directory.1, entry, entry + 8);
                LANDED_BYTES[0].fetch_add(8, std::sync::atomic::Ordering::Relaxed);
            }
        }
        self.take(page, 0, PAGE as usize, true);
        true
    }

    /// Bytes `from..to` of `page` from title memory into its arena's page, at
    /// a submission; `whole`: sent whether they differ from those last taken
    /// or not.
    fn take(&mut self, page: u64, from: usize, to: usize, whole: bool) {
        let Some(held) = self.pages.get(&page) else { return };
        let shadow = &self.copies[held.copy];
        let direct = shadow.unwatched();
        let base = held.at - shadow.span().0 as usize;
        let mut title = [0u8; PIECE];
        let mut dirty = Vec::new();
        let mut at = from;
        while at < to {
            let n = (PIECE - at % PIECE).min(to - at);
            crate::host::copy_mapped(title.as_mut_ptr(), (page as usize * PAGE as usize + at) as *const u8, n, false);
            // SAFETY: a page of an arena of ours, under the mutex.
            let ours = unsafe { std::slice::from_raw_parts_mut((held.at + at) as *mut u8, n) };
            if direct {
                if whole {
                    ours.copy_from_slice(&title[..n]);
                } else {
                    merge_bytes(&title[..n], ours, base + at, &mut dirty);
                }
            } else if *ours != title[..n] {
                ours.copy_from_slice(&title[..n]);
                crate::watch::wrote(held.at + at, n);
                if land_sent() {
                    note_landed(shadow, held.at + at, held.at + at + n);
                    LANDED_BYTES[0].fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                }
                // (After the write, under the mutex: [`settle`] takes the
                // notes under it too.)
                self.dirty.mark(held.copy, (base + at) as u64, n as u64);
            }
            at += n;
        }
        if whole {
            // Told and noted whether the bytes differed or not: a list
            // thread's `bring` may have stored them after the refresh in
            // front of the steps, and then nothing above tells of them while
            // the CPU side still holds the old ones ([`land_sent`]).
            // Only where the CPU side lacks what the arena holds: that is
            // the bring-after-refresh case. Bytes the refresh in front took
            // already are not read a second time.
            if land_sent() && from < to && {
                let side = shadow.card_data();
                if !side.is_null() && crate::shadow::backing_audit::on() {
                    use crate::shadow::backing_audit::{Use, record};
                    let same = side.wrapping_add(base + from) as usize == held.at + from;
                    record(shadow, if same { Use::ArenaSameAddressCompare } else { Use::ArenaOtherCompare }, to - from);
                }
                // SAFETY: the arena page holds `[from, to)` of the page and the
                // CPU side holds the same offsets of the copy; nothing
                // refreshes this copy while the submission is landing.
                side.is_null()
                    || unsafe {
                        std::slice::from_raw_parts((held.at + from) as *const u8, to - from)
                            != std::slice::from_raw_parts(side.add(base + from), to - from)
                    }
            } {
                crate::watch::wrote(held.at + from, to - from);
                note_landed(shadow, held.at + from, held.at + to);
            }
            shadow.resend(base + from, base + to);
        } else if direct {
            for (r_from, r_to) in dirty {
                shadow.resend(r_from, r_to);
            }
        }
    }

    /// `VICTORY_LEGACY_MUL_WATCH` (diagnostics builds): every 10 s, the flags the translated
    /// programs keep in the tail of the faults buffer (and of the stand-in buffer
    /// [`watch_only_buffer`] that programs without title memory write to), one line a flag set
    /// since the last look, with the hashes of the programs that share the counter; the flags are
    /// cleared. Kind 0 is a NaN the guard turned into 0, kind 1 a -0 turned into +0.
    /// With a list (`VICTORY_LEGACY_MUL_PROGRAMS`, `VICTORY_LEGACY_MUL_TRUST`) the listed programs
    /// alone are noted, hundreds of them: a line at every look, quiet or not, with the looks so far,
    /// how many programs are listed, how many of them `ran` (a `VICTORY_LEGACY_MUL_PROGRAMS` one
    /// reached its first legacy multiply, a trusted one its first test that rests on the trust) and
    /// how many had a NaN the guard made 0 where the list's form would not (`nan`); a line with the
    /// hashes that ran for the first time, and one a program the first time its NaN flag is found. A
    /// quiet program says nothing of what it did not run. What a flag got after the last look is not
    /// read.
    #[cfg(feature = "diagnostics")]
    fn watch_line(&mut self) {
        static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        if watch_dwords() == 0 {
            return;
        }
        {
            let mut last = LAST.lock().unwrap();
            if last.is_some_and(|t| t.elapsed().as_secs() < 10) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        let mut sources = vec![self.faults.1];
        if let Some((_, data)) = WATCH_ONLY.get() {
            sources.push(data.0);
        }
        // Whether flag `i` of the tail was set since the last look, in either buffer; cleared.
        let take = |i: usize| {
            let mut hit = false;
            for &base in &sources {
                // SAFETY: inside the buffer's mapping (the tail follows the faults); the GPU may
                // be writing, a flag missed now is set again by the next hit.
                let at = unsafe { base.add(MEMORY_FAULTS as usize + i) };
                // SAFETY: as above.
                if unsafe { at.read_volatile() } != 0 {
                    hit = true;
                    // SAFETY: as above.
                    unsafe { at.write_volatile(0) };
                }
            }
            hit
        };
        // Looks, and by listed program whether it ran and whether a NaN was made 0.
        static SEEN: std::sync::Mutex<(u32, Vec<[bool; 2]>)> = std::sync::Mutex::new((0, Vec::new()));
        static LIST: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
        let listed = LIST.get_or_init(victory_shader::emit::legacy_mul_watched);
        // (also with a list that names nothing, which would else print no line at all)
        if victory_shader::emit::watch_listed() {
            let mut seen = SEEN.lock().unwrap();
            seen.0 += 1;
            seen.1.resize(listed.len(), [false; 2]);
            let looks = seen.0;
            let mut first = Vec::new();
            for (i, (hash, [ran, nan])) in listed.iter().zip(&mut seen.1).enumerate() {
                if take(MEMORY_FAULTS as usize + i) && !*ran {
                    *ran = true;
                    first.push(format!("{hash:016x}"));
                }
                if take(i) && !*nan {
                    *nan = true;
                    tracing::info!(program = format!("{hash:016x}"), looks, "legacy multiply watch: a NaN made 0 in a listed program");
                }
            }
            let count = |k: usize| seen.1.iter().filter(|p| p[k]).count();
            tracing::info!(looks, listed = seen.1.len(), ran = count(0), nan = count(1), "legacy multiply watch: the listed programs");
            for part in first.chunks(24) {
                tracing::info!(programs = %part.join(" "), "legacy multiply watch: listed programs that ran for the first time");
            }
            return;
        }
        for i in 0..watch_dwords() {
            if take(i) {
                let (kind, index) = (i / MEMORY_FAULTS as usize, (i % MEMORY_FAULTS as usize) as u32);
                tracing::info!(
                    kind,
                    index = format!("{index:03x}"),
                    programs = %crate::shader_cache::watch_programs(index),
                    "legacy multiply watch: the guard changed a result"
                );
            }
        }
    }

    #[cfg(not(feature = "diagnostics"))]
    fn watch_line(&mut self) {}

    /// The pages shaders found empty since the last frame.
    fn take_faults(&mut self) {
        self.watch_line();
        let reuse = fault_scratch();
        let mut pages = std::mem::take(&mut self.fault_pages);
        if !reuse {
            pages = Vec::new();
        }
        let faults = self.faults.1;
        collect_fault_pages(&mut pages, reuse, |i| {
            // SAFETY: inside the faults' mapping; the GPU may be writing,
            // a number missed now is written again next frame.
            let at = unsafe { faults.add(i) };
            // SAFETY: as above.
            unsafe { at.read_volatile() }
        }, |i| {
            // SAFETY: the same mapped slot just read, known nonzero.
            unsafe { faults.add(i).write_volatile(0) };
        });
        self.process_fault_pages(&pages);
        if reuse {
            pages.clear();
            self.fault_pages = pages;
        }
    }

    fn process_fault_pages(&mut self, pages: &[u64]) {
        if pages.is_empty() {
            return;
        }
        let kinds_before = self.stats.fault_kinds;
        let mut again = 0u64;
        let mut turned: Vec<String> = Vec::new();
        let mut made = 0;
        // Pages given a place this frame because a structure the builder's
        // calls named lies on them, and the end of the last such structure
        // (the pages come sorted: a structure's other pages need no second
        // look).
        let (mut named, mut named_until) = (0u64, 0u64);
        for &page in pages {
            if page < 0x1_0000 {
                self.stats.fault_kinds[0] += 1;
                continue;
            }
            if self.copy_of(page).is_some() {
                continue;
            }
            // A page turned down before (not the title's memory) that a
            // shader reads again: one pointer gone astray read every frame.
            // Counted by the stats line; not said again below.
            again += u64::from(self.refused.contains(&page));
            // A structure the builder was told to build or copy there: the
            // title's own word that the memory is a structure's, so it is
            // not a pointer gone astray and comes out of neither budget.
            // (Run rt-7: the budget for the run, 2,048 pages, was spent in
            // the first minute of the world and no page was given a place
            // after it, `made=0` in every line, while shaders went on
            // finding 300 to 1,400 pages a frame empty.) All of it, so that
            // its other pages do not each cost a frame of zeros.
            if page * PAGE < named_until {
                continue;
            }
            if named < NAMED
                && let Some((start, len)) = structure_extent_over(page)
            {
                let before = self.pages.len();
                self.ready(start, len);
                named += (self.pages.len() - before) as u64;
                named_until = start + len;
                self.stats.fault_kinds[1] += 1;
                continue;
            }
            // Whole in a title buffer or pieces buffer (`VICTORY_MEMORY_BUFFER_FAULTS`):
            // it takes no arena page, so neither budget has anything to guard.
            // One page numbers the buffer's copy and gives all its pages
            // their entries.
            if buffer_faults_on()
                && (crate::shadow::in_buffer(page * PAGE, PAGE).is_some()
                    || crate::pieces::holds(page * PAGE, PAGE))
            {
                if self.map(page) {
                    self.stats.buffered[0] += 1;
                } else {
                    self.stats.buffered[1] += 1;
                    self.stats.refusals[self.why.min(WHYS - 1)] += 1;
                }
                continue;
            }
            if self.faulted >= faults_all().max(faults_all_limit()) {
                self.stats.fault_kinds[3] += 1;
            } else if made >= faults_per_frame_limit() {
                self.stats.fault_kinds[4] += 1;
            } else if self.map(page) {
                made += 1;
                self.faulted += 1;
                self.stats.fault_kinds[2] += 1;
                self.bring(page, page + 1);
            } else {
                self.stats.fault_kinds[5] += 1;
                self.stats.refusals[self.why.min(WHYS - 1)] += 1;
                if turned.len() < 6 {
                    turned.push(format!("{:#x}: {}", page * PAGE, WHY_NAMES[self.why.min(WHYS - 1)]));
                }
            }
        }
        self.stats.faults += pages.len() as u64;
        // Each is an access that read 0 or was dropped.
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        // Only when some page is new to it: the same turned-down page
        // asked for in every frame (one run: one page, 40 frames in 100) is
        // one fact, said when it first happened.
        // (`again` only knows the frame's turned-down pages; `told` the run's.)
        let fresh = if self.told.len() < 4096 { pages.iter().filter(|&&p| self.told.insert(p)).count() as u64 } else { 0 };
        let said = if fresh > 0 && pages.len() as u64 > again { SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) } else { u32::MAX };
        if said < 40 || (said != u32::MAX && said.is_multiple_of(100)) {
            let some: Vec<String> = pages
                .iter()
                .step_by(pages.len().div_ceil(12))
                .map(|&p| format!("{:#x}", p * PAGE))
                .collect();
            // Which way each page of this call went, in the order of the
            // stats line's "of the pages that had no copy": below 4 GiB,
            // named structures, given a place, run budget spent, frame
            // budget spent, not the title's memory (the last is the only
            // kind that is no fault of ours or the title's).
            let mut by_kind = self.stats.fault_kinds;
            for (k, before) in by_kind.iter_mut().zip(kinds_before) {
                *k -= before;
            }
            macro_rules! say {
                ($level:ident) => {
                    tracing::$level!(
                        frame = self.frame,
                        pages = pages.len(),
                        ?by_kind,
                        ?turned,
                        made,
                        held = self.pages.len(),
                        ?some,
                        id = "E-MEM-NO-COPY-PAGES",
                        "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); those that are the title's are there now"
                    )
                };
            }
            // Every page of the call was outside the title's memory (the last
            // kind): a wild address of a shader, which no one can give a copy
            // and which reads 0. Information, not a fault
            // to act on; any other kind is still a warning.
            if by_kind[..5].iter().all(|&n| n == 0) {
                say!(info);
            } else {
                say!(warn);
            }
        }
    }

    /// The structures named in a list's upload memory around `address`
    /// (instances of a top-level build: a structure's address is their last
    /// 8 bytes): the first page of each.
    fn named_in_upload(&mut self, address: u64) {
        let Some((from, len)) = crate::upload::block(address as usize) else {
            return;
        };
        // SAFETY: the block is handed out and stays mapped; the title wrote
        // it before it recorded the dispatch.
        let words = unsafe { std::slice::from_raw_parts(from as *const u64, len / 8) };
        let mut seen = std::collections::HashSet::new();
        for &word in words {
            if word & 0xFF == 0 && (1 << 32..1 << 37).contains(&word) && seen.insert(word / PAGE) && self.map(word / PAGE) {
                let page = word / PAGE;
                self.bring(page, page + 1);
                // Where the builder's calls said how long the structure is:
                // its other pages that have no place yet (those that have
                // one are kept up to date where they are named, and are not
                // looked at again here: a top level names thousands).
                if let Some(len) = structure_extent_from(word) {
                    for other in page + 1..(word + len).div_ceil(PAGE) {
                        if self.copy_of(other).is_none() && self.map(other) {
                            self.bring(other, other + 1);
                        }
                    }
                }
            }
        }
    }

    /// A small title buffer whose results come back, if its pages are
    /// windows of title memory itself (or a copy of the buffer's own).
    fn small(&mut self, list: &HostList, start: u64, len: u64) {
        let mut at = start;
        while at < start + len {
            let page = at / PAGE;
            let n = ((page + 1) * PAGE).min(start + len) - at;
            self.map(page);
            if let Some(k) = self.copy_of(page)
                && !self.pages.contains_key(&page)
            {
                self.copies[k].refresh(list, at, n);
                self.copies[k].gpu_writes(list, at, n);
                self.stats.back += 1;
            }
            at += n;
        }
    }

    /// The members `bring_up` refreshes, in copy-number order: every copy
    /// except an arena when the dirty journal brings those up itself.
    fn set_members(&self) -> Vec<Member> {
        let tracked = self.dirty.on;
        let mut members = Vec::with_capacity(self.copies.len());
        for (n, shadow) in self.copies.iter().enumerate() {
            if (tracked && self.is_arena(n)) || (self.one_arena && shadow.unwatched()) {
                continue;
            }
            // refresh clamps the length to the span and the address is its
            // start, so the span's length is the member's length
            let (start, len) = shadow.span();
            members.push(Member { shadow: shadow.clone(), at: start as usize, len: len as usize });
        }
        members
    }

    /// The set of copies a list brings up, kept while the number of copies
    /// stays the same. Its contract is checked at runtime by
    /// `VICTORY_REFRESH_SET_CHECK=1` and the walks are tested in host/sets.rs;
    /// a test here would need a `Shadow`, which needs a buffer.
    fn copy_set(&mut self) -> Arc<CopySet> {
        if let Some(set) = &self.set
            && set.copies() == self.copies.len()
        {
            if !crate::host::sets::check() {
                return set.clone();
            }
            // check mode: rebuild and compare, same copies, spans and order
            let fresh = self.set_members();
            let old = set.members();
            let same = fresh.len() == old.len()
                && fresh.iter().zip(old).all(|(a, b)| Arc::ptr_eq(&a.shadow, &b.shadow) && a.at == b.at && a.len == b.len);
            if same {
                return set.clone();
            }
            crate::host::sets::mismatch("a refresh set was out of date for the copies it was made for");
        }
        let set = Arc::new(CopySet::new(self.copies.len(), self.set_members()));
        self.set = Some(set.clone());
        set
    }

    /// Every copy is brought up to date when `list` is submitted, after what
    /// it deferred so far (once until a copy of the title's intervenes).
    /// `landed`: a landing was just deferred, whose writes come at the
    /// submission, after the recording.
    ///
    /// With `VICTORY_MEMORY_DIRTY` the arenas are not refreshed whole: a step
    /// brings up the pages written by then ([`settle`]), after every landing
    /// and once for the rest of the list. The directory and the copies of the
    /// title's memory (buffers, windows) are the title's to write, and stay
    /// as they were.
    ///
    /// With `VICTORY_BVH_ONE_ARENA` direct-dirty copies (directory and unified
    /// arena) push their changed ranges explicitly and skip `GetWriteWatch`
    /// refreshes.
    ///
    /// With `VICTORY_REFRESH_SET` every copy is one step, `Step::RefreshSet`,
    /// which stands for the same refreshes in the same order.
    fn bring_up(&mut self, list: &HostList, landed: bool) {
        if !self.one_arena {
            let (start, len) = self.directory.1.span();
            self.directory.1.refresh(list, start, len);
        }
        let tracked = self.dirty.on;
        if crate::host::sets::on() {
            // one step for all the copies, which the walks expand to the
            // same refreshes the loop below would have pushed
            let set = self.copy_set();
            list.defer_refresh_set(&set);
        } else {
            for (n, shadow) in self.copies.iter().enumerate() {
                if (tracked && self.is_arena(n)) || (self.one_arena && shadow.unwatched()) {
                    continue;
                }
                let (start, len) = shadow.span();
                shadow.refresh(list, start, len);
            }
        }
        if tracked && !self.one_arena && !self.arenas.is_empty() && (landed || list.first_use(usize::MAX - (7 << 33))) {
            list.defer_host(settle);
        }
    }

    /// Every ten seconds or so, what was used: the lines to write, which the
    /// caller does once it has let go of the mutex (none until it is time).
    fn report(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        let now = std::time::Instant::now();
        let (since, frame) = *self.stats.from.get_or_insert((now, self.frame));
        if now.duration_since(since).as_secs_f64() < 10.0 {
            return lines;
        }
        let frames = self.frame.wrapping_sub(frame).max(1) as f64;
        let s = std::mem::take(&mut self.stats);
        lines.push(format!(
            "title memory by address: {} pages ({} MB) in {} arenas, {} copies in all; per frame {:.0} dispatches that read, {:.0} that build, \
             {:.1} pages that had no copy, {:.1} pages turned down, {:.1} results brought back; {:.0} pages looked at, {:.1} KB changed, \
             {:.1} packed structures ({} there), {:.2} ms; {} windows; since the last line {} KB of packed structures came and {} of them went, \
             and pages for constants {}, views written {}, others {}, upload memory {}, faults in all {}; of the pages that had no copy, \
             per frame: {:.1} below 4 GiB (an offset on a base that read 0), {:.1} in structures the builder's calls named (given a place, all of each), \
             {:.1} others given a place from the budgets, {:.1} left without one with the run's budget spent (VICTORY_MEMORY_FAULT_PAGES), \
             {:.1} with the frame's spent, {:.1} that are not the title's memory",
            self.pages.len(),
            (self.pages.len() as u64 * PAGE) >> 20,
            self.arenas.len(),
            self.copies.len(),
            s.uses[0] as f64 / frames,
            s.uses[1] as f64 / frames,
            s.faults as f64 / frames,
            s.unknown as f64 / frames,
            s.back as f64 / frames,
            s.looked as f64 / frames,
            s.changed as f64 / 1024.0 / frames,
            s.packed as f64 / frames,
            self.packed.len(),
            s.micros as f64 / 1000.0 / frames,
            self.windows,
            s.packed_bytes >> 10,
            s.gone,
            s.came[0],
            s.came[1],
            s.came[2],
            s.came[3],
            self.faulted,
            s.fault_kinds[0] as f64 / frames,
            s.fault_kinds[1] as f64 / frames,
            s.fault_kinds[2] as f64 / frames,
            s.fault_kinds[3] as f64 / frames,
            s.fault_kinds[4] as f64 / frames,
            s.fault_kinds[5] as f64 / frames,
        ));
        // Where the threads' time went (all threads' together, a frame).
        let ms = |micros: u64| micros as f64 / 1000.0 / frames;
        lines.push(format!(
            "title memory by address, time per frame over all threads: {:.1} ms waiting for the mutex at dispatches; under it {:.1} ms the frame's first look, \
             {:.1} ms new arenas, {:.1} ms constants, {:.1} ms root views, {:.1} ms views and bringing up ({:.1} times every copy was brought up); \
             at submissions {:.1} ms waiting for it and {:.1} ms landing; a builder dispatch's recording in all: {:.1} ms the all-or-none check, \
             {:.1} ms binding, {:.1} ms the dispatch and what it writes; root views outside buffers sized by the builder's calls {:.1}, by a guess {:.1}; \
             arenas that could not be had since the last line: {}",
            ms(s.waited),
            ms(s.held[0]),
            ms(s.held[1]),
            ms(s.held[2]),
            ms(s.held[3]),
            ms(s.held[4]),
            s.brought_up as f64 / frames,
            ms(s.landing[0]),
            ms(s.landing[1]),
            ms(BUILDER_TIME[0].swap(0, std::sync::atomic::Ordering::Relaxed)),
            ms(BUILDER_TIME[1].swap(0, std::sync::atomic::Ordering::Relaxed)),
            ms(BUILDER_TIME[2].swap(0, std::sync::atomic::Ordering::Relaxed)),
            s.sized[0] as f64 / frames,
            s.sized[1] as f64 / frames,
            s.no_arena,
        ));
        if ask_runs() {
            let [all, calls, views, upload, up, held] = s.asks;
            lines.push(format!(
                "title memory by address, root views split per frame (VICTORY_MEMORY_ASK_RUNS=1): {:.2} ms asking whether pages are \
                 the title's ({:.1} askings), {:.2} ms of it in the root views; there {:.2} ms naming memory in upload buffers, \
                 {:.2} ms bringing up, {:.2} ms the rest; {:.1} held pages of the builder's views not asked about",
                ms(all),
                calls as f64 / frames,
                ms(views),
                ms(upload),
                ms(up),
                ms(s.held[3].saturating_sub(views + upload + up)),
                held as f64 / frames
            ));
        }
        if quiet() != Quiet::Off {
            let [reads, builds, judged, did, waited] = [0, 1, 2, 3, 4].map(|i| QUIET_STATS[i].take());
            lines.push(format!(
                "title memory by address, quiet calls (VICTORY_MEMORY_QUIET): per frame {:.1} reading and {:.1} building returned \
                 without the mutex (not in the counts above); checked: {:.1} a frame judged quiet, {:.1} ms a frame of the waiting \
                 for the mutex at dispatches theirs ({:.0}%), and {} judged quiet that did something since the last line",
                reads as f64 / frames,
                builds as f64 / frames,
                judged as f64 / frames,
                ms(waited),
                100.0 * waited as f64 / s.waited.max(1) as f64,
                did
            ));
        }
        if land_sent() {
            use std::sync::atomic::Ordering::Relaxed;
            let [stored, read] = [0, 1].map(|i| LANDED_BYTES[i].swap(0, Relaxed) as f64 / 1e6 / frames);
            lines.push(format!(
                "title memory by address, per frame (VICTORY_MEMORY_LAND_SENT=1): {stored:.2} MB stored at submissions by \
                 landing, {read:.2} MB of stale pages read into the CPU side behind it for the same submission's sends"
            ));
        }
        if arenas_ahead() {
            use std::sync::atomic::Ordering::Relaxed;
            let [made, micros, failed] = [0, 1, 2].map(|i| AHEAD_STATS[i].swap(0, Relaxed));
            lines.push(format!(
                "title memory by address, arenas since the last line (VICTORY_MEMORY_ARENAS_AHEAD=1): {made} made ahead in \
                 {:.1} ms on their thread ({failed} could not be had there), {} taken from its slot, {} made on a recording \
                 thread under the mutex; one {} parked",
                micros as f64 / 1000.0,
                s.arenas_made[0],
                s.arenas_made[1],
                if self.ahead.is_some() { "is" } else { "is not" }
            ));
        }
        // Why `map` refused the pages shaders found empty, and what the
        // three switches did (all counts over the frames since the last
        // line; a switch that is off counts nothing).
        use std::sync::atomic::Ordering::Relaxed;
        let per = |n: u64| n as f64 / frames;
        let lean = [0, 1, 2, 3].map(|i| LEAN[i].swap(0, Relaxed));
        let settled = [0, 1, 2, 3, 4, 5, 6].map(|i| SETTLED[i].swap(0, Relaxed));
        lines.push(format!(
            "title memory by address, per frame: pages that shaders found empty and `map` refused: {:.1} outside the directory, {:.1} turned down earlier              in the frame, {:.1} not committed, {:.1} not write-watched, {:.1} in a title buffer with no copy, {:.1} whose copy has no number,              {:.1} windows of title memory not made, {:.1} with no page left, {:.1} with no arena;              VICTORY_MEMORY_BUFFER_FAULTS ({}): {:.1} pages whole in title buffers given a place outside the budgets, {:.1} refused;              VICTORY_MEMORY_LEAN ({}): {:.1} pages asked about before the mutex, {:.1} answers used under it, {:.1} root views held and not asked about,              {:.1} named pages already placed; VICTORY_MEMORY_DIRTY ({}): {:.1} settling steps, {:.1} of them with nothing written, {:.1} arenas brought up,              {:.1} runs of pages, {:.1} KB copied, {:.2} ms on the submitting thread, {:.1} arena askings spared",
            per(s.refusals[WHY_RANGE]),
            per(s.refusals[WHY_AGAIN]),
            per(s.refusals[WHY_UNCOMMITTED]),
            per(s.refusals[WHY_UNWATCHED]),
            per(s.refusals[WHY_NO_COPY]),
            per(s.refusals[WHY_NO_NUMBER]),
            per(s.refusals[WHY_NO_WINDOW]),
            per(s.refusals[WHY_FULL]),
            per(s.refusals[WHY_NO_ARENA]),
            if buffer_faults_on() { "on" } else { "off" },
            per(s.buffered[0]),
            per(s.buffered[1]),
            if lean_on() { "on" } else { "off" },
            per(lean[0]),
            per(lean[1]),
            per(lean[2]),
            per(lean[3]),
            if dirty_on() { "on" } else { "off" },
            per(settled[0]),
            per(settled[1]),
            per(settled[2]),
            per(settled[3]),
            settled[4] as f64 / 1024.0 / frames,
            settled[5] as f64 / 1000.0 / frames,
            per(settled[6]),
        ));
        self.stats.from = Some((now, self.frame));
        lines
    }
}

/// The directory's entries, for reading without the mutex
/// ([`placed_in`]); 0 until it is made, and it is never made again.
static DIRECTORY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What `VICTORY_MEMORY_LEAN` did since the last report: pages asked about
/// before the mutex was taken, answers that spared a kernel asking under
/// it, root views whose page has a place and were not asked about, pages
/// that had one already and were not asked about before the mutex.
static LEAN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What `VICTORY_MEMORY_DIRTY` did since the last report, over all
/// submissions: steps run, steps that found nothing written, arenas brought
/// up (one asking each at least), runs of pages, bytes they copied,
/// microseconds they took, and arenas not asked about that the whole
/// refreshes would have asked.
static SETTLED: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// Whether `page` has a copy in the directory's entries `entries`, read
/// without the mutex: an aligned dword that is written whole under it, and
/// an answer that is a moment old is as good as one a moment earlier (it
/// only decides that a question is not asked).
fn placed_in(entries: usize, page: u64) -> bool {
    if entries == 0 || page >= u64::from(MEMORY_PAGES) {
        return false;
    }
    // SAFETY: an entry of the directory, which lives as long as the process;
    // a volatile read of a dword the writers store whole.
    unsafe { ((entries as *const u32).add(page as usize * 2).read_volatile() & !MEMORY_READ_ONLY) != 0 }
}

/// Why the kernel says `page` is not title memory we can give a place:
/// `None` if it is.
fn not_ours(page: u64) -> Option<usize> {
    let at = (page * PAGE) as usize;
    if !crate::texture::committed(at as *const u8, PAGE as usize) {
        return Some(WHY_UNCOMMITTED);
    }
    crate::watch::writes(at, at + PAGE as usize, true).is_none().then_some(WHY_UNWATCHED)
}

thread_local! {
    /// Pages this thread's pre-asking was told are not the title's memory, with
    /// the reason, for the frame in the first field. The mutex's `refused`
    /// keeps a refused page from being asked about twice in a frame; a builder
    /// frame has a thousand dispatches naming the same constants that only look
    /// like addresses, so the pre-asking, which runs before that set can be
    /// read, keeps its own and asks the kernel once a page a frame, not once a
    /// dispatch.
    static REFUSED: std::cell::RefCell<(u64, HashMap<u64, usize>)> = std::cell::RefCell::new((0, HashMap::new()));
}

thread_local! {
    /// The kernel's answers for the pages the call on this thread names
    /// (page, [`not_ours`]), made before it took the mutex.
    static ASKED: std::cell::RefCell<Vec<(u64, Option<usize>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What [`ask_ahead_of_the_mutex`] found out of `page`: `None` if it did not
/// ask about it.
fn asked_before(page: u64) -> Option<Option<usize>> {
    ASKED.with(|asked| asked.borrow().iter().find(|a| a.0 == page).map(|a| a.1))
}

/// Drops the answers when the call is through.
struct Answers;

impl Drop for Answers {
    fn drop(&mut self) {
        ASKED.with(|asked| asked.borrow_mut().clear());
    }
}

/// The pages a call of [`ready`] may ask [`Memory::possible`] about, the
/// first [`PRE`] of them: the pages of each root view's address as far as
/// the builder's calls gave it length (else as far as the call will make
/// ready), and the page of each address the constants hold. `extent`: the
/// bytes from an address to the end of the structure the builder's calls
/// named there.
fn pages_named(addresses: &[u64], constants: &[u32], builds: bool, extent: impl Fn(u64) -> Option<u64>) -> Vec<u64> {
    let mut pages: Vec<u64> = Vec::new();
    let mut add = |page: u64| {
        if pages.len() < PRE && !pages.contains(&page) {
            pages.push(page);
        }
    };
    for &at in addresses.iter().filter(|&&a| a >= 1 << 32) {
        let len = extent(at).unwrap_or(if builds { VIEW } else { PAGE }).max(1);
        // (At most [`PRE`] are kept, whatever the length.)
        for page in (at / PAGE..=at.saturating_add(len - 1) / PAGE).take(PRE) {
            add(page);
        }
    }
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0x1F).contains(&high)
            && c >= 0x1_0000
        {
            add((u64::from(c) | u64::from(high) << 32) / PAGE);
        }
        if builds && (0x0100_0000..0x2000_0000).contains(&c) {
            add((u64::from(c) << 8) / PAGE);
        }
    }
    pages
}

/// With `VICTORY_MEMORY_LEAN`, before [`ready`] takes the mutex: asks the
/// kernel (committed, write-watched: a working-set query and a watch asking,
/// ms of waiting behind the submitting thread's own asking) about the pages
/// the call names that have no place yet, so that [`Memory::possible`] finds
/// the answers made. A page that is not asked about here is asked about
/// under the mutex, as before. The answers are those of a moment ago; the
/// memory may change in between, as it may between the asking and the use
/// under the mutex.
fn ask_ahead_of_the_mutex(addresses: &[u64], constants: &[u32], builds: bool) -> Answers {
    let entries = DIRECTORY.load(std::sync::atomic::Ordering::Acquire);
    let frame = crate::frame::current();
    let mut found = Vec::new();
    for page in pages_named(addresses, constants, builds, structure_extent_from) {
        if !(0x1_0000..u64::from(MEMORY_PAGES) - 1).contains(&page) {
            continue;
        }
        if placed_in(entries, page) {
            LEAN[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        // A page this thread was told is not the title's earlier in the frame
        // is answered the same without the kernel, as the mutex's own set does.
        let again = REFUSED.with(|refused| {
            let mut refused = refused.borrow_mut();
            if refused.0 != frame {
                *refused = (frame, HashMap::new());
            }
            refused.1.get(&page).copied()
        });
        if let Some(why) = again {
            found.push((page, Some(why)));
            continue;
        }
        let answer = not_ours(page);
        if let Some(why) = answer {
            REFUSED.with(|refused| {
                let mut refused = refused.borrow_mut();
                if refused.1.len() >= REFUSED_MOST {
                    refused.1.clear();
                }
                refused.1.insert(page, why);
            });
        }
        found.push((page, answer));
        LEAN[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    ASKED.with(|asked| *asked.borrow_mut() = found);
    Answers
}

/// A step of a list that holds by-address memory (`VICTORY_MEMORY_DIRTY`),
/// run when the list is submitted, on the submitting thread: the pages of
/// arenas written since the last one are brought up to date, each arena once
/// over the runs of its pages that were written, and an arena nobody wrote
/// is not asked about. The notes are taken under the mutex and the asking is
/// done outside it.
fn settle() {
    use std::sync::atomic::Ordering::Relaxed;
    let started = std::time::Instant::now();
    let (work, arenas) = {
        let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        let Some(m) = guard.as_mut() else { return };
        let work: Vec<(Arc<Shadow>, Vec<(u32, u32)>)> = m
            .dirty
            .take()
            .into_iter()
            .filter_map(|(copy, runs)| Some((m.copies.get(copy)?.clone(), runs)))
            .collect();
        (work, m.arenas.len())
    };
    SETTLED[0].fetch_add(1, Relaxed);
    SETTLED[6].fetch_add(arenas.saturating_sub(work.len()) as u64, Relaxed);
    if work.is_empty() {
        SETTLED[1].fetch_add(1, Relaxed);
        return;
    }
    let mut bytes = 0;
    for (shadow, runs) in &work {
        let (start, len) = shadow.span();
        for &(first, end) in runs {
            let from = start as usize + first as usize * PAGE as usize;
            let to = (start as usize + end as usize * PAGE as usize).min((start + len) as usize);
            if from < to {
                bytes += shadow.update(from, to - from) as u64;
            }
        }
        SETTLED[3].fetch_add(runs.len() as u64, Relaxed);
    }
    SETTLED[2].fetch_add(work.len() as u64, Relaxed);
    SETTLED[4].fetch_add(bytes, Relaxed);
    SETTLED[5].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
}

/// What the recording threads spend in the structure builder's dispatches
/// since the last report, in microseconds over all threads: the
/// all-or-none check, the binding (which makes the memory ready, above),
/// and the dispatch itself with the noting of what it writes.
static BUILDER_TIME: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Adds the time since `began` to part `part` of [`BUILDER_TIME`]; the
/// moment the next part begins.
pub(crate) fn builder_time(part: usize, began: std::time::Instant) -> std::time::Instant {
    let now = std::time::Instant::now();
    if let Some(sum) = BUILDER_TIME.get(part) {
        sum.fetch_add(now.duration_since(began).as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    now
}

/// What the title's calls of its structure builder say lies where
/// (`victory_hle::modules::bvh_builder`, with `VICTORY_RT_NATIVE=1`): the
/// start of a structure being built or copied to, or of scratch memory, and
/// its length in bytes as the builder's own size calculation gives it.
/// Without that switch nothing is ever put in, and every dispatch is sized
/// by the guesses ([`VIEW`], [`BUILT`]) as before.
///
/// A dispatch names its memory by root views, which have a start and no
/// length. The guesses hold copies of 4 MiB of title memory for a structure
/// of a few KiB, and stop short of one that is longer: a top level of
/// 32,768 instances is 12 MB, and in run rt-3 some 800 pages a frame were
/// still found without a copy, in one stretch of addresses, long after the
/// faults' budget for the run was spent.
static EXTENTS: std::sync::RwLock<std::collections::BTreeMap<u64, u64>> = std::sync::RwLock::new(std::collections::BTreeMap::new());

/// Extents kept at most; past it all are let go (the builder's calls name
/// the live ones again as they come) and it is said once.
const EXTENTS_MOST: usize = 1 << 16;
/// The longest extent taken at its word (a size past it is a misread call).
const EXTENT_MOST: u64 = 4 * ARENA;

/// The builder was told to use `len` bytes of title memory from `start`
/// (see [`EXTENTS`]). An extent that begins inside it is replaced, and one
/// that reaches into it from below is cut short: memory is reused for
/// structures of other sizes.
pub fn structure_extent(start: u64, len: u64) {
    // Title memory the directory covers, and a length worth believing.
    if start < 1 << 32 || len == 0 || len > EXTENT_MOST || start + len > u64::from(MEMORY_PAGES) * PAGE {
        return;
    }
    let end = start + len;
    let mut extents = EXTENTS.write().unwrap_or_else(|e| e.into_inner());
    // (The same structure named again, frame after frame: nothing to do.)
    if extents.get(&start) == Some(&len) {
        return;
    }
    let inside: Vec<u64> = extents.range(start..end).map(|(&at, _)| at).collect();
    for at in inside {
        extents.remove(&at);
    }
    if let Some((&before, held)) = extents.range_mut(..start).next_back()
        && before + *held > start
    {
        *held = start - before;
    }
    if extents.len() >= EXTENTS_MOST {
        extents.clear();
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(EXTENTS_MOST, id = "E-GPU-MEMORY-TITLE-MEMORY-ADDRESS-MORE-2", "title memory by address: more extents named by the builder's calls than are kept; all were let go"));
    }
    extents.insert(start, len);
}

/// The bytes from `at` to the end of the extent that holds it
/// ([`structure_extent`]), if one does.
pub fn structure_extent_from(at: u64) -> Option<u64> {
    let extents = EXTENTS.read().unwrap_or_else(|e| e.into_inner());
    let (&start, &len) = extents.range(..=at).next_back()?;
    (at < start + len).then(|| start + len - at)
}

/// The extent that has bytes on `page` ([`structure_extent`]), as its start
/// and length, if one does. (Extents do not overlap; one that begins on the
/// page is taken before one that reaches into it from below.)
fn structure_extent_over(page: u64) -> Option<(u64, u64)> {
    let (from, end) = (page * PAGE, (page + 1) * PAGE);
    let extents = EXTENTS.read().unwrap_or_else(|e| e.into_inner());
    let (&start, &len) = extents.range(..end).next_back()?;
    (start + len > from).then_some((start, len))
}

/// The builder was told to copy the structure at `source` to `dest`
/// (compacting it). The title took the memory at `dest` by the compacted
/// size it read at `size_at`, the title address the build was told to
/// store that size at (0: not known): the copy's extent is that size, if
/// what is there now reads as one (a multiple of 64 bytes, no longer than
/// the structure it is a copy of). Otherwise nothing is noted, and the
/// copy's dispatches are sized by the guess as before; the source's own
/// length would reach over whatever lies behind the shorter copy.
///
/// Whether the size was plausible: said for the first calls
/// (`VICTORY_RT_TRACE` logs them), since a size that is not is the title
/// having read its slot before our submission landed there
/// ([`sizes_wait`]).
pub fn structure_copied(dest: u64, source: u64, size_at: u64) -> Option<u64> {
    let whole = structure_extent_from(source)?;
    if size_at < 1 << 32 {
        return None;
    }
    let mut bytes = [0u8; 8];
    // (Through the kernel: the slot is the title's, and may be gone.)
    if !crate::host::read_into(size_at as *const u8, &mut bytes) {
        return None;
    }
    let size = u64::from_le_bytes(bytes);
    if size == 0 || size > whole || size % 64 != 0 {
        return None;
    }
    structure_extent(dest, size);
    Some(size)
}

/// A list with this key ([`HostList::used`]) asks the builder for sizes.
const SIZES: usize = usize::MAX - (9 << 33);

/// Whether a submission that asks for the sizes of structures is waited for,
/// and landed, before the title goes on (`VICTORY_BVH_SIZES_WAIT=1`; off).
///
/// Off: it does not help. In run light-15, with it, 33 of 154 copies had the
/// slot's old size still (all of them recorded one frame after the size was
/// asked for) against 53 of 230 in light-11, 48 of 275 dynamic structures
/// were good, and the title asks in every frame, so every frame waits (109 ms
/// against 90). The title reads the slot before our submission of the asking
/// list is through, or reads it for another purpose; not known.
///
/// The title asks for a new structure's compacted size (a program of one
/// thread stores it into a small buffer), reads it a frame or two later
/// without looking whether it is there, takes memory of that size and copies
/// the structure into it. With submissions that land up to two frames late it
/// read what the slot held before, some other structure's size, and the copy
/// wrote over its neighbours: of 230 such copies of run light-11, 99 were
/// asked for two frames earlier and landed in that frame, none of those with
/// the right size.
fn sizes_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_SIZES_WAIT").is_some_and(|v| v == "1"))
}

/// Whether a dispatch of the builder is its program of a structure's size:
/// one thread, the structure's address and what to store (1: the compacted
/// size) as constants, a small title buffer to store into.
fn asks_size(written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) -> bool {
    threads == Some([1, 1, 1])
        && matches!(*constants, [_, hi, 1, ..] if (1..0x20).contains(&hi))
        && written.first().is_some_and(|&at| crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK))
}

/// Whether one of `lists` asks for sizes.
pub(crate) fn asked_sizes<'a>(lists: impl Iterator<Item = &'a HostList>) -> bool {
    let mut lists = lists;
    let asked = sizes_wait() && lists.any(|l| l.used(SIZES));
    if asked {
        static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() || n.is_multiple_of(100) {
            tracing::info!(n, frame = crate::frame::current(), "submissions that ask for structures' sizes, waited for");
        }
    }
    asked
}

/// [`fill`] of a page stores by address do not reach.
fn close(entry: *mut u32, n: usize, offset: u64) {
    fill(entry, n | MEMORY_READ_ONLY as usize, offset);
}

/// The offset first: a shader that sees the number sees it too.
fn fill(entry: *mut u32, n: usize, offset: u64) {
    // SAFETY: an entry of the directory, under the mutex.
    unsafe {
        entry.add(1).write_volatile(offset as u32);
        entry.write_volatile(n as u32 + 1);
    }
}

/// The bytes of a packed structure whose first two dwords these are: the
/// version (6) with the marks of a bottom level and of one that is packed,
/// and its size unpacked in 64-byte nodes.
fn packed_len(header: u64) -> Option<u64> {
    let (version, nodes) = (header as u32, header >> 32);
    let marks = version >> 16;
    // The header counts its nodes of 64 bytes without the last one: the
    // builder's own program of a structure's size stores one more.
    let len = (nodes + 1) * 64;
    (version & 0xFFFF == 6 && marks & 0x8100 == 0x8100 && nodes > 0 && len <= PACKED).then_some(len)
}

/// Puts what `title` holds into `ours` (what was last taken): the dwords that
/// differ. How many.
fn merge(title: &[u8; PIECE], ours: &mut [u8], never: bool) -> usize {
    if never {
        ours.copy_from_slice(title);
        return PIECE / 4;
    }
    if ours == title {
        return 0;
    }
    let mut changed = 0;
    for (t, o) in title.as_chunks::<4>().0.iter().zip(ours.as_chunks_mut::<4>().0) {
        if t != o {
            *o = *t;
            changed += 1;
        }
    }
    changed
}

/// The lines of [`Memory::report`], written when this goes out of scope.
struct Said(Vec<String>);

impl Drop for Said {
    fn drop(&mut self) {
        for line in &self.0 {
            tracing::info!("{line}");
        }
    }
}

/// Like [`merge`] for `!never`, also appending each contiguous changed dword
/// range `(base + from, base + to)` to `runs` for direct-dirty GPU uploads.
fn merge_runs(title: &[u8], ours: &mut [u8], base: usize, runs: &mut Vec<(usize, usize)>) -> usize {
    if ours == title {
        return 0;
    }
    let mut changed = 0;
    for (i, (t, o)) in title.as_chunks::<4>().0.iter().zip(ours.as_chunks_mut::<4>().0).enumerate() {
        if t != o {
            *o = *t;
            changed += 1;
            let from = base + i * 4;
            let to = from + 4;
            match runs.last_mut() {
                Some(last) if last.1 == from => last.1 = to,
                _ => runs.push((from, to)),
            }
        }
    }
    changed
}

/// Like [`merge_runs`] for slices whose length may not be a multiple of 4.
fn merge_bytes(title: &[u8], ours: &mut [u8], base: usize, runs: &mut Vec<(usize, usize)>) {
    let aligned = title.len() & !3;
    if aligned > 0 {
        merge_runs(&title[..aligned], &mut ours[..aligned], base, runs);
    }
    if aligned < title.len() && title[aligned..] != ours[aligned..] {
        ours[aligned..].copy_from_slice(&title[aligned..]);
        let from = base + aligned;
        let to = base + title.len();
        match runs.last_mut() {
            Some(last) if last.1 == from => last.1 = to,
            _ => runs.push((from, to)),
        }
    }
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name is made ready (`addresses`: its root views, of them
/// `written` those it writes; `constants`: its root constants, see the
/// module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted. None if the host cannot hold it; the draw is then dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    written: &[u64],
    constants: &[u32],
    use_: Use,
    threads: Option<[u32; 3]>,
) -> Option<Ready> {
    let builds = use_ != Use::Reads;
    // A call that names nothing new needs nothing under the lock
    // ([`quiet`]). The size key is given first: it is the list's alone.
    // (Not while the diagnostics trace or dump look at every call.)
    #[cfg(feature = "diagnostics")]
    let looked_at = trace::on() || dump::folder().is_some();
    #[cfg(not(feature = "diagnostics"))]
    let looked_at = false;
    let mut judged_quiet = false;
    if quiet() != Quiet::Off && !looked_at {
        if builds && sizes_wait() && asks_size(written, constants, threads) {
            list.first_use(SIZES);
        }
        let heap_key = std::ptr::from_ref(heap) as usize;
        if let Some(ready) = list.used_among(|used| quiet_call(used, heap_key, addresses, written, constants, builds)) {
            if quiet() == Quiet::On {
                QUIET_STATS[usize::from(builds)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Some(ready);
            }
            judged_quiet = true;
        }
    }
    // With `VICTORY_MEMORY_QUIET=check`: whether this call did anything
    // under the lock (a key's first use, the frame's first look, an arena,
    // a heap's run or a view).
    let did = std::cell::Cell::new(false);
    let first_use = |key: usize| {
        let first = list.first_use(key);
        did.set(did.get() | first);
        first
    };
    // With `VICTORY_MEMORY_LEAN`: what the kernel is asked about the pages
    // this call names, it is asked before the mutex is taken, and the
    // answers are dropped when the call is through. (After the quiet
    // return above: a call that needs nothing under the lock asks nothing.)
    let lean = lean_on();
    let _answers = lean.then(|| ask_ahead_of_the_mutex(addresses, constants, builds));
    // (Timed in sections for the report's line: see `Stats::held`.)
    let asked = std::time::Instant::now();
    // (Declared before the guard, so it is dropped after it: the report's
    // lines are written with the mutex let go, whichever way this returns.)
    let mut said = Said(Vec::new());
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let mut mark = std::time::Instant::now();
    m.stats.waited += mark.duration_since(asked).as_micros() as u64;
    if quiet() != Quiet::Off {
        let directory = &m.directory.1;
        READY_AT.get_or_init(|| (directory.gpu(directory.span().0), m.faults.2));
        if judged_quiet {
            QUIET_STATS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            QUIET_STATS[4].fetch_add(mark.duration_since(asked).as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    // The time since the last mark goes to section `i`.
    let mut section = |m: &mut Memory, i: usize| {
        let now = std::time::Instant::now();
        m.stats.held[i] += now.duration_since(mark).as_micros() as u64;
        mark = now;
    };
    let frame = crate::frame::current();
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        m.take_faults();
        m.look_again();
        said.0 = m.report();
        #[cfg(feature = "diagnostics")]
        m.trace.look(frame);
        // (After the look: a quiet call finds it done.)
        FRAME_LOOKED.store(frame, std::sync::atomic::Ordering::Release);
        did.set(true);
    }
    section(m, 0);
    #[cfg(feature = "diagnostics")]
    if use_ != Use::Reads {
        m.trace.dispatch(frame, list, addresses, written, constants, threads);
    }
    // (Given before the lock with a quiet switch, unless the trace or the
    // dump sent every call the long way.)
    if (quiet() == Quiet::Off || looked_at) && builds && sizes_wait() && asks_size(written, constants, threads) {
        list.first_use(SIZES);
    }
    let coming = arena_coming(m);
    while builds && !coming && m.free.len() < SPARE && m.pages.len() + m.free.len() < MOST && m.another() {
        did.set(true);
    }
    // The next arena made ahead while there is still room ([`arenas_ahead`]).
    if builds && arenas_ahead() && m.ahead.is_none() && want_ahead(m.free.len(), m.pages.len(), m.copies.len()) {
        wake_ahead();
    }
    section(m, 1);
    m.stats.uses[usize::from(builds)] += 1;
    // Once per list and page named: the builder dispatches hundreds of times
    // a frame with the same arguments. (The keys change together with
    // `quiet_call`'s.)
    let named = |kind: usize, at: u64| first_use(page_key(kind, at));
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units (the builder's alone). A constant that only
    // looks like one names memory nothing reads; one that is not the title's
    // memory is refused.
    let held = |m: &Memory| m.pages.len() as u64;
    let before = held(m);
    constant_addresses(constants, builds, |at| {
        if named(1, at) {
            m.ready(at, 1);
        }
    });
    let mut came = [held(m) - before, 0, 0, 0];
    section(m, 2);
    // (`possible`'s time in this section, for [`ask_runs`]'s line.)
    let asked_before = m.stats.asks[0];
    // With [`ask_runs`] a page held already is not asked about again.
    let held_page = |m: &mut Memory, page: u64| {
        let held = ask_runs() && m.pages.contains_key(&page);
        m.stats.asks[5] += u64::from(held);
        held
    };
    for &at in addresses.iter().filter(|&&a| a >= 1 << 32) {
        // (Several structures to a page.)
        let mut packed = false;
        if builds
            && first_use(view_key(at))
            && crate::shadow::in_buffer(at, 1).is_none()
            && (held_page(m, at / PAGE)
                || if lean && m.copy_of(at / PAGE).is_some() {
                    // It has a place: the kernel need not be asked again.
                    LEAN[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    true
                } else {
                    m.possible(at / PAGE)
                })
        {
            // What it needs, as far as it is known now; the rest when the
            // list is submitted ([`Memory::land`]).
            if let Some((len, _)) = m.packed_at(at) {
                packed = true;
                for page in at / PAGE..=(at + len - 1) / PAGE {
                    let new = m.copy_of(page).is_none();
                    if m.map(page)
                        && new
                        && let Some(held) = m.pages.get_mut(&page)
                    {
                        held.theirs = true;
                    }
                }
                m.bring(at / PAGE, (at + len - 1) / PAGE + 1);
            }
            list.defer_host(move || {
                let asked = std::time::Instant::now();
                if let Some(m) = MEMORY.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    let got = std::time::Instant::now();
                    m.land(at);
                    m.stats.landing[0] += got.duration_since(asked).as_micros() as u64;
                    m.stats.landing[1] += got.elapsed().as_micros() as u64;
                    // (Landing may have placed pages from the free ones.)
                    note_top_up(m);
                }
            });
            let started = ask_runs().then(std::time::Instant::now);
            m.bring_up(list, true);
            if let Some(started) = started {
                m.stats.asks[4] += started.elapsed().as_micros() as u64;
            }
            m.stats.brought_up += 1;
        }
        if builds && written.contains(&at) && first_use(written_key(at)) {
            if let Some((start, len)) = crate::shadow::in_buffer(at, 1)
                && len <= BACK
                && use_ == (Use::Builds { back: true })
                && first_use(usize::MAX - (5 << 33) - (start >> 2 & 0x7FFF_FFFF) as usize)
            {
                m.small(list, start, len);
            }
            m.opens(at);
            if !packed && crate::shadow::in_buffer(at, 1).is_none() {
                #[cfg(feature = "diagnostics")]
                {
                    let built = m.dump.built.entry(at).or_insert((frame, frame, 0));
                    (built.1, built.2) = (frame, built.2 + 1);
                }
                let before = held(m);
                // As long as the builder's call said it is, where it did.
                let known = structure_extent_from(at);
                m.stats.sized[usize::from(known.is_none())] += 1;
                m.ready(at, known.unwrap_or(BUILT));
                came[1] += held(m).saturating_sub(before);
            }
        }
        if packed || !named(2, at) {
            continue;
        }
        let before = held(m);
        match crate::shadow::in_buffer(at, 1) {
            Some(_) => {
                m.ready(at, 1);
                let started = ask_runs().then(std::time::Instant::now);
                let asked_in = m.stats.asks[0];
                m.named_in_upload(at);
                if let Some(started) = started {
                    // (Less its own askings, which the views' share counts.)
                    let own = m.stats.asks[0] - asked_in;
                    m.stats.asks[3] += (started.elapsed().as_micros() as u64).saturating_sub(own);
                }
                came[3] += held(m).saturating_sub(before);
            }
            None => {
                // A structure a program walks, or memory a stage reads: all
                // of it where the builder's call gave its length.
                let known = structure_extent_from(at);
                m.stats.sized[usize::from(known.is_none())] += 1;
                m.ready(at, known.unwrap_or(if builds { VIEW } else { PAGE }));
                came[2] += held(m).saturating_sub(before);
            }
        }
    }
    for (sum, n) in m.stats.came.iter_mut().zip(came) {
        *sum += n;
    }
    m.stats.asks[2] += m.stats.asks[0] - asked_before;
    section(m, 3);
    let key = std::ptr::from_ref(heap) as usize;
    let fast_mem = victory_shader::emit::fast_memory();
    let run = HEAPS.read().unwrap_or_else(|e| e.into_inner()).get(&key).copied();
    let (base, made) = match run {
        Some(run) => run,
        None => {
            // Held for the heap's life: not given back with a list's slots.
            let Some(base) = heap.dynamic(COPIES + 1) else {
                note_top_up(m);
                return None;
            };
            // Every slot of the run: a number shows no view of another kind.
            for n in 0..=COPIES {
                heap.null_raw_uav_at(base + n);
            }
            did.set(true);
            (base, 0)
        }
    };
    for (n, shadow) in m.copies.iter().enumerate().skip(made as usize) {
        let (_, len) = shadow.span();
        heap.raw_uav_at(base + 1 + n as u32, &shadow.buffer, 0, len);
        did.set(true);
    }
    // (After the views are in the heap: a quiet call may use them.)
    // (Written only when it changes: quiet calls read it without the mutex.)
    let now = (base, m.copies.len() as u32);
    if run != Some(now) {
        HEAPS.write().unwrap_or_else(|e| e.into_inner()).insert(key, now);
    }
    // Every copy by every list that has come to by-address memory, whoever
    // numbered it: an arena another list made while this one was being
    // recorded was brought up to date by that list's submission alone, which
    // may run after this one's (structures unpacked from zeros, and then
    // written over by the arena's first upload: in frames that stream much in
    // half of them, run light-8).
    let first_read = first_use(READ);
    if first_use(copies_key(m.copies.len())) {
        m.bring_up(list, false);
    }
    if first_read {
        list.keep(&m.faults.0);
        #[cfg(feature = "diagnostics")]
        m.dump(list, addresses);
    }
    #[cfg(feature = "diagnostics")]
    if use_ == Use::Reads {
        m.dump.walked(addresses);
    }
    section(m, 4);
    note_top_up(m);
    if judged_quiet && did.get() {
        QUIET_STATS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let directory = &m.directory.1;
    let arena = if fast_mem
        && let Some(u) = m.unified.first()
        && u.copy == 0
    {
        if builds {
            list.arena_use(&u.resource, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            // Keep `SLOT_ARENA` disabled on `builds` dispatches so any non-spilled
            // shader that stores by address stays on the coherent UAV heap while
            // the unified arena is in `UNORDERED_ACCESS`.
            0
        } else {
            let read_state = if list.engine == crate::host::two_queues::Engine::Direct {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                    | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
            } else {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            };
            list.arena_use(&u.resource, read_state);
            // SAFETY: live unified reserved buffer.
            unsafe { u.resource.GetGPUVirtualAddress() }
        }
    } else {
        0
    };
    let encoded_base = if arena != 0 { base | MEMORY_BASE_ARENA } else { base };
    Some(Ready {
        directory: directory.gpu(directory.span().0),
        faults: m.faults.2,
        arena,
        base: encoded_base,
    })
}

/// `VICTORY_BVH_TRACE=1`: the sizes the builder is asked for (its program of
/// one thread that stores a structure's compacted size) and when title memory
/// has them, and the copies to a place of that size.
#[cfg(feature = "diagnostics")]
mod trace {
    use super::*;

    #[derive(Default)]
    pub(super) struct Trace {
        /// Frame, where the size goes, the structure, what title memory had.
        asked: Vec<(u64, u64, u64, u64)>,
        /// By structure, what its size was when last seen to change.
        sizes: HashMap<u64, (u64, u64)>,
        said: u32,
    }

    pub(super) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_TRACE").is_some_and(|v| v == "1"))
    }

    fn value(at: u64) -> u64 {
        let mut b = [0u8; 8];
        crate::host::copy_mapped(b.as_mut_ptr(), at as *const u8, 8, false);
        u64::from_le_bytes(b)
    }

    impl Trace {
        fn say(&mut self, text: String) {
            self.said += 1;
            if self.said < 6000 {
                tracing::info!("bvh trace: {text}");
            }
        }

        pub(super) fn look(&mut self, frame: u64) {
            if !on() {
                return;
            }
            let mut gone = Vec::new();
            for i in 0..self.asked.len() {
                let (then, at, structure, was) = self.asked[i];
                let now = value(at);
                if now != was {
                    self.sizes.insert(structure, (now, frame));
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: {was:#x} -> {now:#x}"));
                } else if frame > then + 60 {
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: still {was:#x}"));
                }
            }
            for i in gone.into_iter().rev() {
                self.asked.swap_remove(i);
            }
        }

        pub(super) fn dispatch(
            &mut self,
            frame: u64,
            list: &HostList,
            addresses: &[u64],
            written: &[u64],
            constants: &[u32],
            threads: Option<[u32; 3]>,
        ) {
            if !on() {
                return;
            }
            let _ = addresses;
            let list = std::ptr::from_ref(list) as usize & 0xFFFF_FFFF;
            if threads == Some([1, 1, 1])
                && let [lo, hi, mode, ..] = *constants
                && (1..=3).contains(&mode)
                && hi < 0x20
                && let Some(&at) = written.first()
                && crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK)
            {
                let structure = u64::from(lo) | u64::from(hi) << 32;
                let was = value(at);
                self.say(format!("frame {frame} list {list:x}: asks mode {mode} of {structure:#x} to {at:#x}, there {was:#x}"));
                if mode == 1 {
                    self.asked.push((frame, at, structure, was));
                }
            } else if threads == Some([32, 1, 1])
                && let [from, to] = *written
                && [from, to].iter().all(|&a| a >= 1 << 32 && crate::shadow::in_buffer(a, 1).is_none())
            {
                let known = self.sizes.get(&from).copied();
                if constants.first() == Some(&0x4000) || known.is_some() {
                    self.say(format!("frame {frame} list {list:x}: copies {from:#x} to {to:#x} constants {:x?}, its size was {known:x?}", &constants[..constants.len().min(4)]));
                }
            }
        }
    }
}

/// `VICTORY_MEMORY_DUMP=<folder>`: when a file `go` appears there, the arenas
/// as the card holds them are copied out and written (`arena-<n>.bin`), with
/// `pages.txt` (title page, arena, offset) and the structures the walking
/// programs were given: to look at the structures offline.
#[cfg(feature = "diagnostics")]
mod dump {
    use super::*;

    #[derive(Default)]
    pub(super) struct Dump {
        walked: std::collections::BTreeSet<u64>,
        /// Views the builder was given to write outside buffers: the first
        /// and the last frame, how often.
        pub(super) built: std::collections::BTreeMap<u64, (u64, u64, u64)>,
        /// The frame it is written at, and the copies.
        due: Option<(u64, Vec<(ID3D12Resource, usize)>)>,
        done: bool,
    }

    impl Dump {
        pub(super) fn walked(&mut self, addresses: &[u64]) {
            if !self.done && self.walked.len() < 64 {
                self.walked.extend(addresses);
            }
        }
    }

    pub(super) fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("VICTORY_MEMORY_DUMP").map(Into::into)).as_ref()
    }

    fn turn(buffer: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: the same pointer, not counted; the barrier is
                    // used while the buffer lives.
                    pResource: unsafe { std::mem::transmute_copy(buffer) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    impl Memory {
        /// At a list's first use: the copies are recorded into it.
        pub(super) fn dump(&mut self, list: &HostList, _: &[u64]) {
            let Some(folder) = folder() else { return };
            if let Some((due, _)) = &self.dump.due {
                if self.frame < *due {
                    return;
                }
                let copies = self.dump.due.take().map(|d| d.1).unwrap_or_default();
                let mut text = String::new();
                for a in &self.dump.walked {
                    text += &format!("walked {a:#x}\n");
                }
                for (a, (first, last, n)) in &self.dump.built {
                    text += &format!("built {a:#x} {first} {last} {n}\n");
                }
                for (a, p) in &self.packed {
                    text += &format!("packed {a:#x} {} {}\n", p.len, p.frame);
                }
                text += &format!("frame {}\n", self.frame);
                for (page, held) in &self.pages {
                    let arena = self.arenas.iter().position(|a| a.0 == held.copy).unwrap_or(usize::MAX);
                    let at = held.at - self.arenas[arena].1;
                    text += &format!("{:#x} {arena} {at:#x}\n", page * PAGE);
                }
                let _ = std::fs::write(folder.join("pages.txt"), text);
                for (n, (_, data)) in copies.iter().enumerate() {
                    // SAFETY: a mapping of an arena's bytes; the copies ran
                    // frames ago.
                    let bytes = unsafe { std::slice::from_raw_parts(*data as *const u8, ARENA as usize) };
                    let _ = std::fs::write(folder.join(format!("arena-{n}.bin")), bytes);
                }
                tracing::info!(arenas = copies.len(), "title memory by address: the arenas are written out");
                return;
            }
            if self.dump.done || !folder.join("go").exists() {
                return;
            }
            self.dump.done = true;
            let Some(host) = host() else { return };
            let mut copies = Vec::new();
            for &(n, at) in &self.arenas {
                let buffer = &self.copies[n].buffer;
                let offset = (at as u64).saturating_sub(self.copies[n].span().0);
                let Some((to, data)) = host.shared_buffer(ARENA) else { break };
                // SAFETY: an open list; live buffers of those sizes. The list
                // has not used the arena yet.
                unsafe {
                    list.list.ResourceBarrier(&[turn(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&to, 0, buffer, offset, ARENA);
                    list.list.ResourceBarrier(&[turn(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
                list.keep(&to);
                copies.push((to, data as usize));
            }
            self.dump.due = Some((self.frame + 12, copies));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_scratch_preserves_sorted_snapshot_and_reuses_bounded_capacity() {
        use std::cell::Cell;
        let mut pages = Vec::new();
        collect_fault_pages(&mut pages, true, |_| 0, |_| panic!("zero is not cleared"));
        assert_eq!(pages.capacity(), 0);
        let slots: Vec<_> = (0..MEMORY_FAULTS).map(|_| Cell::new(0u32)).collect();
        slots[0].set(99); // slot zero is never read or cleared
        for frame in 0..3 {
            for (i, slot) in slots.iter().enumerate().skip(1) {
                slot.set(if frame == 1 { 0 } else { MEMORY_FAULTS - i as u32 });
            }
            if frame != 1 {
                slots[2].set(slots[1].get()); // duplicates remain distinct faults
            }
            let mut expected: Vec<_> = slots[1..].iter().map(Cell::get).filter(|&p| p != 0).map(u64::from).collect();
            expected.sort_unstable();
            let mut baseline = Vec::new();
            collect_fault_pages(&mut baseline, false, |i| slots[i].get(), |_| {});
            assert_eq!(baseline, expected);
            let before = pages.capacity();
            collect_fault_pages(&mut pages, true, |i| slots[i].get(), |i| slots[i].set(0));
            assert_eq!(pages, expected);
            assert_eq!(slots[0].get(), 99);
            assert!(slots[1..].iter().all(|p| p.get() == 0));
            assert_eq!(pages.capacity(), MEMORY_FAULTS as usize - 1);
            if frame != 0 {
                assert_eq!(pages.capacity(), before);
            }
        }
    }

    #[test]
    fn a_released_heap_leaves_the_runs_map() {
        // A key no real heap has (not a valid address).
        let key = 0x7e57_0003usize;
        HEAPS.write().unwrap().insert(key, (5, 2));
        assert!(has_heap(key));
        release_heap(key);
        assert!(!has_heap(key));
        // Releasing what is not there is harmless.
        release_heap(key);
    }

    /// Room for the 20 chunks seen less those made, then two chunks ahead,
    /// and nothing past the arena's last chunk.
    #[test]
    fn arena_room_follows_the_chunks_made() {
        assert_eq!(arena_kept_for(0), 20 * ARENA);
        assert_eq!(arena_kept_for(13 * ARENA), 7 * ARENA);
        assert_eq!(arena_kept_for(19 * ARENA), 2 * ARENA);
        assert_eq!(arena_kept_for(25 * ARENA), 2 * ARENA);
        assert_eq!(arena_kept_for(30 * ARENA), ARENA);
        assert_eq!(arena_kept_for(UNIFIED_SIZE), 0);
    }

    /// A call is quiet only when its list used every key the long way gives
    /// it: both constant forms (the second only when it builds), the view,
    /// written and page keys of root views above 4 GiB, the copies key for
    /// the present count and READ.
    #[test]
    fn a_call_is_quiet_only_with_every_key_used() {
        let (low, high, units) = (0x2234_0000u32, 0x3u32, 0x0200_0000u32);
        let constants = [low, high, units];
        let (view, other, small) = (0x5_0000_0100u64, 0x6_0000_0000u64, 0x8000u64);
        let mut seen = Vec::new();
        constant_addresses(&constants, true, |at| seen.push(at));
        assert_eq!(seen, vec![0x3_2234_0000, u64::from(units) << 8]);
        seen.clear();
        constant_addresses(&constants, false, |at| seen.push(at));
        assert_eq!(seen, vec![0x3_2234_0000]);
        let every = |builds: bool| {
            let mut keys = std::collections::HashSet::from([READ, copies_key(2), page_key(1, 0x3_2234_0000)]);
            if builds {
                keys.extend([page_key(1, u64::from(units) << 8), view_key(view), written_key(view), view_key(other)]);
            }
            keys.extend([page_key(2, view), page_key(2, other)]);
            keys
        };
        let (addresses, written) = ([view, other, small], [view]);
        for builds in [false, true] {
            let keys = every(builds);
            assert!(keys_used(|k| keys.contains(&k), &addresses, &written, &constants, builds, 2));
            // A new copy numbered since: the long way brings every copy up.
            assert!(!keys_used(|k| keys.contains(&k), &addresses, &written, &constants, builds, 3));
            // Any key missing sends the call the long way.
            for missing in &keys {
                assert!(!keys_used(|k| k != *missing && keys.contains(&k), &addresses, &written, &constants, builds, 2));
            }
        }
        // A reading call is not asked the builder's keys.
        let reads = every(false);
        assert!(!reads.contains(&view_key(view)));
    }

    /// What is noted for a submission is whole pages of the copy, cut to its
    /// span, and runs of one copy that meet are joined.
    #[test]
    fn landed_pages_are_whole_and_joined_by_copy() {
        let page = PAGE as usize;
        let first = 16 * page;
        assert_eq!(whole_pages(first + 10, first + 20, first, 4 * page), Some((first, first + page)));
        assert_eq!(whole_pages(first - 10, first + page + 1, first, 4 * page), Some((first, first + 2 * page)));
        assert_eq!(whole_pages(first + 3 * page + 1, first + 9 * page, first, 4 * page), Some((first + 3 * page, first + 4 * page)));
        assert_eq!(whole_pages(first + 8, first + 8, first, 4 * page), None);
        assert_eq!(whole_pages(first + 5 * page, first + 6 * page, first, 4 * page), None);
        let runs = vec![(2, 'b', 0, 10), (1, 'a', 20, 30), (1, 'a', 0, 10), (1, 'a', 10, 15), (2, 'b', 5, 40)];
        assert_eq!(joined(runs), vec![('a', 0, 15), ('a', 20, 30), ('b', 0, 40)]);
    }

    /// An arena is wanted ahead while fewer than twice the spare pages are
    /// free, and only with room for all of its pages and for its number.
    #[test]
    fn an_arena_is_wanted_ahead_only_with_room_for_it() {
        let arena = (ARENA / PAGE) as usize;
        assert!(want_ahead(SPARE, 0, 1));
        assert!(!want_ahead(2 * SPARE, 0, 1));
        assert!(want_ahead(0, MOST - arena, 1));
        assert!(!want_ahead(0, MOST - arena + 1, 1));
        assert!(!want_ahead(0, 0, COPIES as usize));
    }

    #[test]
    fn a_piece_takes_what_changed() {
        let mut title = [7u8; PIECE];
        let mut ours = vec![0u8; PIECE];
        assert_eq!(merge(&title, &mut ours, true), PIECE / 4);
        assert_eq!(ours, title);
        assert_eq!(merge(&title, &mut ours, false), 0);
        // A dword of it.
        title[41] = 8;
        assert_eq!(merge(&title, &mut ours, false), 1);
        assert_eq!(ours, title);
    }

    fn pages(of: &[u32]) -> std::collections::BTreeSet<u32> {
        of.iter().copied().collect()
    }

    #[test]
    fn pages_written_come_out_as_runs() {
        assert_eq!(runs_of(&pages(&[]), 4), vec![]);
        assert_eq!(runs_of(&pages(&[7]), 4), vec![(7, 8)]);
        // Pages that touch are one run; a gap of any size is two.
        assert_eq!(runs_of(&pages(&[3, 4, 5, 9, 1023]), 4), vec![(3, 6), (9, 10), (1023, 1024)]);
    }

    #[test]
    fn runs_past_the_most_are_joined_across_the_smallest_gaps() {
        // Gaps of 1, 5 and 90 pages: with two runs left, the first two join.
        let wide = pages(&[0, 2, 8, 99]);
        assert_eq!(runs_of(&wide, 4), vec![(0, 1), (2, 3), (8, 9), (99, 100)]);
        assert_eq!(runs_of(&wide, 3), vec![(0, 3), (8, 9), (99, 100)]);
        assert_eq!(runs_of(&wide, 2), vec![(0, 9), (99, 100)]);
        assert_eq!(runs_of(&wide, 1), vec![(0, 100)]);
        // A most of nothing is one run, not a loop that cannot end.
        assert_eq!(runs_of(&wide, 0), vec![(0, 100)]);
    }

    #[test]
    fn runs_of_matches_iterative_merge_on_ties_and_large_sets() {
        fn brute(pages: &std::collections::BTreeSet<u32>, most: usize) -> Vec<(u32, u32)> {
            let mut runs: Vec<(u32, u32)> = Vec::new();
            for &page in pages {
                match runs.last_mut() {
                    Some(run) if run.1 == page => run.1 += 1,
                    _ => runs.push((page, page + 1)),
                }
            }
            let most = most.max(1);
            while runs.len() > most {
                let Some(at) = (1..runs.len()).min_by_key(|&i| runs[i].0 - runs[i - 1].1) else { break };
                runs[at - 1].1 = runs[at].1;
                runs.remove(at);
            }
            runs
        }
        // Equal gaps of 2: earlier gaps merge first, later gaps survive.
        let tied = pages(&[0, 3, 6, 9, 12, 15]);
        for most in 0..=8 {
            assert_eq!(runs_of(&tied, most), brute(&tied, most), "tied most={most}");
        }
        let scattered: std::collections::BTreeSet<u32> = (0..2000u32)
            .map(|i| i * 3 + (i % 7 == 0) as u32 * 5 + (i == 900) as u32 * 100)
            .collect();
        for most in [1, 2, 4, 8] {
            assert_eq!(runs_of(&scattered, most), brute(&scattered, most), "scattered most={most}");
        }
    }

    #[test]
    fn a_dirty_note_covers_every_page_a_write_touches() {
        let mut dirty = Dirty { on: true, ..Default::default() };
        // 16 bytes that straddle two pages, and a write of nothing.
        dirty.mark(3, PAGE - 8, 16);
        dirty.mark(3, 5 * PAGE, 0);
        // A whole page of another copy.
        dirty.mark(1, 2 * PAGE, PAGE);
        // The copies come in the order of their numbers; notes are taken once.
        assert_eq!(dirty.take(), vec![(1, vec![(2, 3)]), (3, vec![(0, 2)])]);
        assert!(dirty.take().is_empty());
        // A write after a take is noted again.
        dirty.mark(3, 0, 1);
        assert_eq!(dirty.take(), vec![(3, vec![(0, 1)])]);
    }

    #[test]
    fn nothing_is_noted_with_the_switch_off() {
        let mut dirty = Dirty::default();
        dirty.mark(0, 0, PAGE);
        assert!(dirty.take().is_empty());
        assert!(dirty.pages.is_empty());
    }

    #[test]
    fn the_directory_is_read_without_the_mutex() {
        // Entries of (number, offset); a closed page (read only) is placed too.
        let mut entries = [0u32; 8];
        entries[2] = 5;
        entries[4] = 2 | MEMORY_READ_ONLY;
        let at = entries.as_ptr() as usize;
        assert!(!placed_in(at, 0));
        assert!(placed_in(at, 1));
        assert!(placed_in(at, 2));
        assert!(!placed_in(at, 3));
        // No directory yet, and a page past it.
        assert!(!placed_in(0, 1));
        assert!(!placed_in(at, u64::from(MEMORY_PAGES)));
    }

    #[test]
    fn the_pages_a_call_names_are_those_of_its_views_and_constants() {
        let high = 3u64 << 32;
        let none = |_: u64| None;
        // Below 4 GiB is no title memory; a view reads a page, a builder's
        // view the guess, and a known length reaches as far as it says.
        assert_eq!(pages_named(&[0x1000], &[], false, none), Vec::<u64>::new());
        assert_eq!(pages_named(&[high], &[], false, none), vec![high / PAGE]);
        assert_eq!(pages_named(&[high], &[], true, none).len() as u64, VIEW / PAGE);
        let known = |at: u64| (at == high).then_some(3 * PAGE + 1);
        assert_eq!(pages_named(&[high], &[], false, known), (0..4).map(|i| high / PAGE + i).collect::<Vec<_>>());
        // An address in two constants, and one in 256-byte units (builder only).
        let constants = [0x0002_0000, 1, 0x0100_0000];
        assert_eq!(pages_named(&[], &constants, false, none), vec![(0x0002_0000 | 1 << 32) / PAGE]);
        assert_eq!(pages_named(&[], &constants, true, none), vec![(0x0002_0000 | 1 << 32) / PAGE, (0x0100_0000u64 << 8) / PAGE]);
        // A page named twice is asked once, and no call asks about more than PRE.
        assert_eq!(pages_named(&[high, high], &[], false, none).len(), 1);
        assert_eq!(pages_named(&[high], &[], false, |_| Some(1 << 40)).len(), PRE);
    }

    #[test]
    fn answers_made_before_the_mutex_are_found_and_then_dropped() {
        assert_eq!(asked_before(0x1_0007), None);
        ASKED.with(|asked| *asked.borrow_mut() = vec![(0x1_0007, None), (0x1_0008, Some(WHY_UNCOMMITTED))]);
        let answers = Answers;
        assert_eq!(asked_before(0x1_0007), Some(None));
        assert_eq!(asked_before(0x1_0008), Some(Some(WHY_UNCOMMITTED)));
        assert_eq!(asked_before(0x1_0009), None);
        drop(answers);
        assert_eq!(asked_before(0x1_0007), None);
    }

    #[test]
    fn a_packed_structure_is_known_by_its_header() {
        let header = |version: u32, nodes: u32| u64::from(version) | u64::from(nodes) << 32;
        assert_eq!(packed_len(header(0x8102_0006, 0x9a1a)), Some(0x9a1b * 64));
        // Unpacked, a top level, another version, no size, too big.
        assert_eq!(packed_len(header(0x8002_0006, 0x9a1a)), None);
        assert_eq!(packed_len(header(0x0000_0006, 5)), None);
        assert_eq!(packed_len(header(0x8102_0007, 5)), None);
        assert_eq!(packed_len(header(0x8102_0006, 0)), None);
        assert_eq!(packed_len(header(0x8102_0006, 1 << 21)), None);
    }

    #[test]
    fn merge_runs_emits_only_changed_dword_spans() {
        let mut title = [0u8; 32];
        let mut ours = [0u8; 32];
        // Change dwords 1, 2 (contiguous -> merged) and 5 (separate).
        title[4..8].copy_from_slice(&1u32.to_le_bytes());
        title[8..12].copy_from_slice(&2u32.to_le_bytes());
        title[20..24].copy_from_slice(&5u32.to_le_bytes());
        let mut runs = Vec::new();
        assert_eq!(merge_runs(&title, &mut ours, 1000, &mut runs), 3);
        assert_eq!(runs, vec![(1004, 1012), (1020, 1024)]);
        assert_eq!(ours, title);
        // Second pass finds nothing changed.
        runs.clear();
        assert_eq!(merge_runs(&title, &mut ours, 1000, &mut runs), 0);
        assert!(runs.is_empty());
    }

    #[test]
    fn faults_all_limit_parses_and_clamps() {
        assert_eq!(parse_faults_all(None), FAULTS_ALL);
        assert_eq!(parse_faults_all(Some("bad")), FAULTS_ALL);
        assert_eq!(parse_faults_all(Some("16384")), 16384);
        assert_eq!(parse_faults_all(Some("99999999")), MOST);
    }

    #[test]
    fn asks_size_only_matches_compacted_mode_1() {
        assert!(!asks_size(&[], &[0x1000, 1, 1], Some([1, 1, 1])));
        assert!(!asks_size(&[0x1_0000_0000], &[0x1000, 1, 2], Some([1, 1, 1])));
        assert!(!asks_size(&[0x1_0000_0000], &[0x1000, 1, 1], Some([32, 1, 1])));
    }

    #[test]
    fn size_tracker_syncs_bursts_and_zero_slots_and_skips_steady_state() {
        let mut t = SizeTracker::default();
        let q = |n: usize| -> Vec<(u64, u64)> {
            (0..n).map(|i| (0x1_6000_0000 + (i as u64) * 0x1000, 0x1_735b_0e00 + (i as u64) * 8)).collect()
        };

        // Empty list never syncs.
        assert!(!t.needs_sync(&[], |_| 0));
        // Any zero slot (never populated yet) always syncs, even for 1 query.
        assert!(t.needs_sync(&q(1), |_| 0));
        assert!(t.needs_sync(&q(4), |a| if a == 0x1_735b_0e18 { 0 } else { 0x14000 }));
        // Streaming bursts (>= SIZE_SYNC_BURST) always sync even when slots are non-zero.
        assert!(t.needs_sync(&q(SIZE_SYNC_BURST), |_| 0x14000));
        assert_eq!(t.record_synced(), (1, 0));
        // Small steady-state batches (1..SIZE_SYNC_BURST) with populated slots skip the stall.
        assert!(!t.needs_sync(&q(1), |_| 0x14000));
        assert!(!t.needs_sync(&q(7), |_| 0x14000));
        assert_eq!(t.skipped, 2);
    }

    /// Real D3D12 verification of the unified reserved buffer arena:
    /// `CreateReservedResource(UNIFIED_SIZE)` + `CreateHeap(ARENA, ALLOW_ONLY_BUFFERS)`
    /// + `UpdateTileMappings` + `CopyBufferRegion` + Root UAV compute store
    /// + Descriptor Table Raw UAV compute load on two distinct chunks.
    ///
    /// Runs on WARP by default, or on the hardware GPU with
    /// `VICTORY_UNIFIED_TEST_CARD=1` (with D3D12 debug layer enabled).
    #[test]
    fn unified_reserved_arena_on_gpu() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::{Interface, s};

        const SCATTER_TEST: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), UAV(u0)"
cbuffer Params : register(b0) { uint off_b; };
RWByteAddressBuffer root_arena : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    root_arena.Store(off_b, 0xCAFEBABEu);
}
"#;
        const READ_UAV_TEST: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), DescriptorTable(UAV(u0, numDescriptors=1)), UAV(u1)"
cbuffer Params : register(b0) { uint off_a; uint off_b; };
RWByteAddressBuffer table_uav : register(u0);
RWByteAddressBuffer out_words : register(u1);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    out_words.Store(0, table_uav.Load(off_a));
    out_words.Store(4, table_uav.Load(off_b));
}
"#;
        const READ_SRV_TEST: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), DescriptorTable(SRV(t0, numDescriptors=1)), SRV(t1), UAV(u0)"
cbuffer Params : register(b0) { uint off_a; uint off_b; };
ByteAddressBuffer table_srv : register(t0);
ByteAddressBuffer root_srv : register(t1);
RWByteAddressBuffer out_words : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    out_words.Store(8, table_srv.Load(off_a));
    out_words.Store(12, table_srv.Load(off_b));
    out_words.Store(16, root_srv.Load(off_a));
    out_words.Store(20, root_srv.Load(off_b));
}
"#;

        // SAFETY: self-contained D3D12 test device and resources.
        unsafe {
            // Only enable the process-wide debug layer when explicitly requested:
            // `EnableDebugLayer` removes any already-created D3D12 devices in
            // parallel test threads.
            if std::env::var_os("VICTORY_D3D12_DEBUG").is_some_and(|v| v == "1") {
                let mut layer: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut layer).is_ok()
                    && let Some(l) = &layer
                {
                    l.EnableDebugLayer();
                }
            }
            let card = std::env::var_os("VICTORY_UNIFIED_TEST_CARD").is_some_and(|v| v == "1");
            let mut device: Option<ID3D12Device> = None;
            let made = if card {
                D3D12CreateDevice(crate::host::test_adapter().as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device)
            } else {
                match crate::host::warp_adapter() {
                    Ok(adapter) => D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device),
                    Err(_) => return,
                }
            };
            if made.is_err() {
                return;
            }
            let device = device.unwrap();
            let info: Option<ID3D12InfoQueue> = device.cast().ok();
            let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
            device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut opts).cast(), size_of_val(&opts) as u32)
                .unwrap();
            assert!(opts.TiledResourcesTier.0 >= 1, "adapter lacks tiled buffer support");

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();

            // 1. Create the full UNIFIED_SIZE (1,984 MiB) reserved buffer.
            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: UNIFIED_SIZE,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            };
            let mut reserved: Option<ID3D12Resource> = None;
            device
                .CreateReservedResource(&buf_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut reserved)
                .unwrap();
            let reserved = reserved.unwrap();

            // 2. Map two small 64 KiB heaps at chunk 0 (tile 0) and chunk 1 (tile ARENA_TILES).
            let make_heap = || -> ID3D12Heap {
                let hdesc = D3D12_HEAP_DESC {
                    SizeInBytes: PAGE,
                    Properties: D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    Alignment: 0,
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                };
                let mut h: Option<ID3D12Heap> = None;
                device.CreateHeap::<ID3D12Heap>(&raw const hdesc, &raw mut h).unwrap();
                h.unwrap()
            };
            let h0 = make_heap();
            let h1 = make_heap();
            for (tile, heap) in [(0u32, &h0), (ARENA_TILES, &h1)] {
                let at = D3D12_TILED_RESOURCE_COORDINATE { X: tile, Y: 0, Z: 0, Subresource: 0 };
                let size = D3D12_TILE_REGION_SIZE { NumTiles: 1, ..Default::default() };
                let flag = D3D12_TILE_RANGE_FLAG_NONE;
                let hstart = 0u32;
                let count = 1u32;
                queue.UpdateTileMappings(
                    &reserved,
                    1,
                    Some(&raw const at),
                    Some(&raw const size),
                    heap,
                    1,
                    Some(&raw const flag),
                    Some(&raw const hstart),
                    Some(&raw const count),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }

            // 3. Upload buffer (for CopyBufferRegion into chunk 0) and readback buffer.
            let make_buf = |heap_type: D3D12_HEAP_TYPE, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES| {
                let hp = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
                let d = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: 256,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: flags,
                    ..Default::default()
                };
                let mut b: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &d, state, None, &mut b).unwrap();
                b.unwrap()
            };
            let upload = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
            let out_uav = make_buf(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
            let readback = make_buf(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let mut up_ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut up_ptr)).unwrap();
            up_ptr.cast::<u32>().write(0xDEADBEEF);
            upload.Unmap(0, None);

            // 4. Create descriptor heap with raw UAV + raw SRV covering the full UNIFIED_SIZE.
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let inc = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: (UNIFIED_SIZE / 4) as u32,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            };
            let cpu0 = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(&reserved, None::<&ID3D12Resource>, Some(&uav_desc), cpu0);
            let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: (UNIFIED_SIZE / 4) as u32,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            let cpu1 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu0.ptr + inc as usize };
            device.CreateShaderResourceView(&reserved, Some(&srv_desc), cpu1);

            // 5. Compile and dispatch: (a) CopyBufferRegion into chunk 0,
            //    (b) Root UAV store into chunk 1 (as send::Own SCATTER does),
            //    (c) UAV barrier, (d) Descriptor Table raw UAV load of both chunks.
            let make_pso = |src: &str| -> (ID3D12RootSignature, ID3D12PipelineState) {
                let code = crate::host::compile(src, s!("main"), s!("cs_5_1")).unwrap();
                let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
                let pso: ID3D12PipelineState = device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })
                    .unwrap();
                (root, pso)
            };
            let (scatter_root, scatter_pso) = make_pso(SCATTER_TEST);
            let (read_uav_root, read_uav_pso) = make_pso(READ_UAV_TEST);
            let (read_srv_root, read_srv_pso) = make_pso(READ_SRV_TEST);

            let off_a = 16u32;
            let off_b = ARENA as u32 + 32u32;
            list.CopyBufferRegion(&reserved, u64::from(off_a), &upload, 0, 4);
            list.ResourceBarrier(&[crate::host::transition(
                &reserved,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            list.SetComputeRootSignature(&scatter_root);
            list.SetPipelineState(&scatter_pso);
            list.SetComputeRoot32BitConstants(0, 1, (&raw const off_b).cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, reserved.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(None),
                    }),
                },
            }]);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            let params = [off_a, off_b];
            let gpu0 = heap.GetGPUDescriptorHandleForHeapStart();
            let gpu1 = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu0.ptr + u64::from(inc) };
            list.SetComputeRootSignature(&read_uav_root);
            list.SetPipelineState(&read_uav_pso);
            list.SetComputeRoot32BitConstants(0, 2, params.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu0);
            list.SetComputeRootUnorderedAccessView(2, out_uav.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[crate::host::transition(
                &reserved,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            list.SetComputeRootSignature(&read_srv_root);
            list.SetPipelineState(&read_srv_pso);
            list.SetComputeRoot32BitConstants(0, 2, params.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu1);
            list.SetComputeRootShaderResourceView(2, reserved.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, out_uav.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[crate::host::transition(
                &out_uav,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyBufferRegion(&readback, 0, &out_uav, 0, 24);
            list.Close().unwrap();

            let cl: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cl)]);
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            WaitForSingleObject(event, 5000);

            if let Some(info) = &info {
                let count = info.GetNumStoredMessages();
                let mut errors = Vec::new();
                for i in 0..count {
                    let mut len = 0usize;
                    let _ = info.GetMessage(i, None, &mut len);
                    let mut buf = vec![0u8; len];
                    if info.GetMessage(i, Some(buf.as_mut_ptr().cast()), &mut len).is_ok() {
                        let msg = &*buf.as_ptr().cast::<D3D12_MESSAGE>();
                        if msg.Severity == D3D12_MESSAGE_SEVERITY_ERROR || msg.Severity == D3D12_MESSAGE_SEVERITY_CORRUPTION {
                            let text = std::ffi::CStr::from_ptr(msg.pDescription.cast()).to_string_lossy();
                            errors.push(text.into_owned());
                        }
                    }
                }
                assert!(errors.is_empty(), "D3D12 debug errors: {errors:#?}");
            }

            let mut rb_ptr = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut rb_ptr)).unwrap();
            let got: [u32; 6] = std::array::from_fn(|k| rb_ptr.cast::<u32>().add(k).read());
            readback.Unmap(0, None);
            assert_eq!(got, [0xDEADBEEF, 0xCAFEBABE, 0xDEADBEEF, 0xCAFEBABE, 0xDEADBEEF, 0xCAFEBABE]);
        }
    }
}
