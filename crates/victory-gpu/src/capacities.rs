//! `VICTORY_CAPACITIES=1` (off by default, read once): the title's write-combined heap and its alias pool get room past the
//! console's, so render targets that do not fit at a larger render size do not end the title. The app patches the sizes (title
//! folder, `capacities.*`). Here the heap is reserved and committed as the title allocates from it; the alias pool's pages are
//! in `victory-hle` (`alias_pool_pages`). Ported from the fork "CNF-Larp" by recklessfish (GPL-3.0-or-later).
//!
//! The heap's allocator keeps its books beside the heap and takes and frees through two entries of its class; nothing of the
//! title's needs a byte outside a live allocation, nor memory cleared. A freed range gives back the pages no live neighbour
//! shares, before the allocator hears of the free. An access outside a live allocation commits its page and runs again.
//!
//! Threads: the hooks on any title thread; the table of live allocations has its own lock.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed}};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualAlloc, VirtualFree};

const PAGE: usize = 4096;

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CAPACITIES").is_some_and(|v| v == "1"))
}

/// The allocator's two entries as they were.
pub static ALLOC: AtomicUsize = AtomicUsize::new(0);
pub static FREE: AtomicUsize = AtomicUsize::new(0);

/// The title's allocator object for the heap, 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The `XMemVirtualAlloc` kind, flags and protection of the heap's reservation (title facts).
static ARGS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicUsize = AtomicUsize::new(0);
/// Live allocations by address: their lengths.
static LIVE: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
/// Bytes committed now, at most, pages committed by the handler, commits refused.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub fn alloc_hook() -> usize {
    alloc as *const () as usize
}

pub fn free_hook() -> usize {
    free as *const () as usize
}

/// The hooks are in place: the heap's reservation is from now on not committed. Before the title runs.
pub fn arm(allocator: usize, kind: u32, flags: u64, protect: u32) {
    ARGS[0].store(u64::from(kind), Relaxed);
    ARGS[1].store(flags, Relaxed);
    ARGS[2].store(u64::from(protect), Relaxed);
    ALLOCATOR.store(allocator, Relaxed);
}

/// Whether this reservation of `XMemVirtualAlloc` is the heap's, to be made without its commit.
pub fn on_demand(kind: u32, flags: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && [u64::from(kind), flags, u64::from(protect)] == std::array::from_fn(|i| ARGS[i].load(Relaxed))
}

/// The heap was reserved at `[base, base + len)`, to be committed with the host protection `protect`.
pub fn reserved(base: usize, len: usize, protect: u32) {
    PROTECT.store(protect as usize, Relaxed);
    RANGE[1].store(base + len, Relaxed);
    RANGE[0].store(base, Relaxed);
    handler();
    println!("capacities:    write-combined heap of {} MiB reserved, committed as used", len >> 20);
}

fn in_range(at: usize) -> bool {
    let base = RANGE[0].load(Relaxed);
    base != 0 && base <= at && at < RANGE[1].load(Relaxed)
}

fn live() -> std::sync::MutexGuard<'static, BTreeMap<usize, usize>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

extern "system" fn alloc(allocator: u64, size: u64, align: u64) -> u64 {
    // SAFETY: the function as it was, with its arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(ALLOC.load(Acquire)) };
    let at = original(allocator, size, align);
    allocated(allocator as usize, at as usize, size as usize);
    at
}

extern "system" fn free(allocator: u64, at: u64) -> u64 {
    freeing(allocator as usize, at as usize);
    // SAFETY: the function as it was, with its arguments.
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(FREE.load(Acquire)) };
    original(allocator, at)
}

fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let len = len.max(1);
    let (from, to) = (at & !(PAGE - 1), (at + len).next_multiple_of(PAGE));
    let mut live = live();
    live.insert(at, len);
    // SAFETY: pages of the heap's reservation; committing a committed page leaves it as it is.
    if unsafe { VirtualAlloc(from as *const _, to - from, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null() {
        COUNTS[3].fetch_add(1, Relaxed);
        let error = std::io::Error::last_os_error();
        tracing::error!(at = format_args!("{at:#x}"), len, %error, id = "E-GPU-CAPACITIES-COMMIT", "write-combined heap: an allocation could not be committed");
        return;
    }
    let now = COUNTS[0].fetch_add((to - from) as u64, Relaxed) + (to - from) as u64;
    COUNTS[1].fetch_max(now, Relaxed);
}

fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let mut live = live();
    let Some(len) = live.remove(&at) else { return };
    let below = live.range(..at).next_back().map_or(0, |(&a, &n)| a + n);
    let above = live.range(at..).next().map_or(usize::MAX, |(&a, _)| a);
    let from = (at & !(PAGE - 1)).max(below.next_multiple_of(PAGE));
    let to = (at + len).next_multiple_of(PAGE).min(above & !(PAGE - 1));
    COUNTS[0].fetch_sub(((at + len).next_multiple_of(PAGE) - (at & !(PAGE - 1))) as u64, Relaxed);
    if from < to {
        // SAFETY: whole pages of the reservation that no live allocation reaches; the allocator has not freed the range yet.
        unsafe { VirtualFree(from as *mut _, to - from, MEM_DECOMMIT) };
    }
}

fn handler() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 || !in_range(at) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // SAFETY: a page of the heap's reservation; no lock is taken.
        if unsafe { VirtualAlloc((at & !(PAGE - 1)) as *const _, PAGE, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        COUNTS[2].fetch_add(1, Relaxed);
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits memory of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(outside));
    });
}

/// The periodic line.
pub(crate) fn log() {
    if ALLOCATOR.load(Relaxed) == 0 {
        return;
    }
    tracing::info!(
        "capacities (VICTORY_CAPACITIES): write-combined heap committed {} MB, most {} MB; accesses outside an allocation {}, commits refused {}",
        COUNTS[0].load(Relaxed) / 1_000_000,
        COUNTS[1].load(Relaxed) / 1_000_000,
        COUNTS[2].load(Relaxed),
        COUNTS[3].load(Relaxed),
    );
}
