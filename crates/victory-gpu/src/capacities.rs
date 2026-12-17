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
/// A failed eager commit still leaves a live title allocation: the fault
/// handler can commit its pages later. Keep its extent for neighbour checks,
/// but do not charge an unsuccessful commit to the allocation counter.
#[derive(Clone, Copy)]
struct Allocation {
    len: usize,
    charged: u64,
}
static LIVE: Mutex<BTreeMap<usize, Allocation>> = Mutex::new(BTreeMap::new());
/// Page-rounded successful eager commits (shared pages counted per allocation),
/// their peak, pages committed by the handler, commits refused.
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

/// Diagnostic classification only, never permission to bypass a fault.
pub(crate) fn observed_heap_address(at: usize) -> bool {
    in_range(at)
}

fn live() -> std::sync::MutexGuard<'static, BTreeMap<usize, Allocation>> {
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
    // SAFETY: pages of the heap's reservation; committing a committed page leaves it as it is.
    let committed = unsafe { VirtualAlloc(from as *const _, to - from, MEM_COMMIT, PROTECT.load(Relaxed) as u32) };
    let error = committed.is_null().then(std::io::Error::last_os_error);
    track(&mut live, &COUNTS[0], &COUNTS[1], at, len, if committed.is_null() { 0 } else { (to - from) as u64 });
    drop(live);
    if !committed.is_null() {
        crate::watch::title_memory_allocated(from, to - from);
    }
    if let Some(error) = error {
        COUNTS[3].fetch_add(1, Relaxed);
        tracing::error!(at = format_args!("{at:#x}"), len, %error, id = "E-GPU-CAPACITIES-COMMIT", "write-combined heap: an allocation could not be committed");
    }
}

fn track(live: &mut BTreeMap<usize, Allocation>, count: &AtomicU64, peak: &AtomicU64, at: usize, len: usize, charged: u64) {
    if let Some(old) = live.insert(at, Allocation { len, charged }) {
        count.fetch_sub(old.charged, Relaxed);
    }
    let now = count.fetch_add(charged, Relaxed) + charged;
    peak.fetch_max(now, Relaxed);
}

fn untrack(live: &mut BTreeMap<usize, Allocation>, count: &AtomicU64, at: usize) -> Option<(usize, usize)> {
    let allocation = live.remove(&at)?;
    let below = live.range(..at).next_back().map_or(0, |(&a, n)| a + n.len);
    let above = live.range(at..).next().map_or(usize::MAX, |(&a, _)| a);
    let from = (at & !(PAGE - 1)).max(below.next_multiple_of(PAGE));
    let to = (at + allocation.len).next_multiple_of(PAGE).min(above & !(PAGE - 1));
    count.fetch_sub(allocation.charged, Relaxed);
    Some((from, to))
}

fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let mut live = live();
    let Some((from, to)) = untrack(&mut live, &COUNTS[0], at) else { return };
    if from < to {
        // SAFETY: whole pages of the reservation that no live allocation reaches; the allocator has not freed the range yet.
        unsafe { VirtualFree(from as *mut _, to - from, MEM_DECOMMIT) };
    }
}

#[test]
fn failed_eager_commit_does_not_underflow_or_expose_live_neighbor() {
    let mut live = BTreeMap::new();
    let count = AtomicU64::new(0);
    let peak = AtomicU64::new(0);
    track(&mut live, &count, &peak, PAGE, 64, PAGE as u64);
    track(&mut live, &count, &peak, PAGE + 64, 64, 0);
    let (from, to) = untrack(&mut live, &count, PAGE).unwrap();
    assert!(from >= to);
    assert_eq!(count.load(Relaxed), 0);
    assert_eq!(untrack(&mut live, &count, PAGE + 64), Some((PAGE, 2 * PAGE)));
    assert_eq!(count.load(Relaxed), 0);
    assert_eq!(peak.load(Relaxed), PAGE as u64);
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
        crate::watch::title_memory_allocated(at & !(PAGE - 1), PAGE);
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
        "capacities (VICTORY_CAPACITIES): write-combined eager allocation charges {} MB, peak {} MB; fault commits {}, commits refused {}",
        COUNTS[0].load(Relaxed) / 1_000_000,
        COUNTS[1].load(Relaxed) / 1_000_000,
        COUNTS[2].load(Relaxed),
        COUNTS[3].load(Relaxed),
    );
}
