//! What a long span's thread did while it was not working, from Windows' thread profiling
//! (`EnableThreadProfiling`, its dispatch data: no administrator rights), and the large
//! allocations it made.
//!
//! A read is a user-mode copy of counters the kernel keeps for the thread (8 to 11 ns in the
//! probe of 22/12, against 230 to 450 for `QueryThreadCycleTime`, whose count its cycle time
//! equals), so every span reads at its beginning, and only a long one at its end. The kernel
//! hands out the wait reasons since the last read and clears them: each read notes, for each
//! reason it got, the thread's count of context switches then, and a span's reasons are those
//! noted at a count past the one it began with. That holds for spans inside spans with no
//! state kept in them.
//!
//! The dispatch data does not tell a page read from disk from a system call that waits (both
//! are `Executive`); the stack the sampler takes does (`sampler.rs`).
//! docs/findings-stall-names-2026-12-22.md has the probe's table.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::MaybeUninit;

use windows_sys::Win32::System::Performance::HardwareCounterProfiling::{
    DisableThreadProfiling, EnableThreadProfiling, PERFORMANCE_DATA, ReadThreadProfilingData,
};

/// `KWAIT_REASON` has fewer values than this.
const REASONS: usize = 48;

/// Allocations and frees of this many bytes or more are counted a thread.
pub(crate) const LARGE: usize = 64 << 10;

struct Thread {
    /// The thread's profiling handle (null: not yet asked for, or refused).
    profile: Cell<*mut c_void>,
    refused: Cell<bool>,
    /// For each wait reason, the count of context switches at the last read that had it.
    noted: [Cell<u32>; REASONS],
}

impl Drop for Thread {
    fn drop(&mut self) {
        let profile = self.profile.replace(std::ptr::null_mut());
        if !profile.is_null() {
            // SAFETY: the handle this thread enabled and has not given back.
            unsafe { DisableThreadProfiling(profile) };
        }
    }
}

thread_local! {
    static THREAD: Thread = const {
        Thread {
            profile: Cell::new(std::ptr::null_mut()),
            refused: Cell::new(false),
            noted: [const { Cell::new(0) }; REASONS],
        }
    };
    /// KiB and count of large allocations, then of large frees. No destructor: the allocator
    /// reads it to the thread's end.
    static HEAP: Cell<[u32; 4]> = const { Cell::new([0; 4]) };
}

/// The thread's counters since its profiling began.
#[derive(Clone, Copy, Default)]
pub(crate) struct Reading {
    pub(crate) switches: u32,
    /// Time on a processor, in ticks of the time-stamp counter.
    pub(crate) cycles: u64,
}

/// Enables the calling thread's profiling (1 us, once in its life; it must be the thread
/// itself that asks).
#[cold]
fn enable(thread: &Thread) -> *mut c_void {
    if thread.refused.get() {
        return std::ptr::null_mut();
    }
    let mut profile = std::ptr::null_mut();
    // SAFETY: the pseudo handle of this thread and a valid out pointer; flag 1 is
    // THREAD_PROFILING_FLAG_DISPATCH, with no hardware counters.
    let error = unsafe {
        EnableThreadProfiling(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            1,
            0,
            &mut profile,
        )
    };
    if error != 0 {
        thread.refused.set(true);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                id = "E-GPU-FLIGHT-NO-DISPATCH",
                "thread profiling refused (error {error}): long spans in the flight record will not say what they waited for"
            );
        });
        return std::ptr::null_mut();
    }
    thread.profile.set(profile);
    profile
}

/// Reads the calling thread's counters and notes the wait reasons since its last read;
/// `None` when the system gives no profiling.
#[inline]
pub(crate) fn read() -> Option<Reading> {
    THREAD
        .try_with(|thread| {
            let mut profile = thread.profile.get();
            if profile.is_null() {
                profile = enable(thread);
                if profile.is_null() {
                    return None;
                }
            }
            let mut data = MaybeUninit::<PERFORMANCE_DATA>::uninit();
            let at = data.as_mut_ptr();
            // SAFETY: the two fields the call asks to be set, in a buffer of the structure's
            // size, which the call then fills; the handle is this thread's.
            let data = unsafe {
                (&raw mut (*at).Size).write(size_of::<PERFORMANCE_DATA>() as u16);
                (&raw mut (*at).Version).write(1);
                // (1: READ_THREAD_PROFILING_FLAG_DISPATCHING.)
                if ReadThreadProfilingData(profile, 1, at) != 0 {
                    return None;
                }
                (
                    (&raw const (*at).ContextSwitchCount).read(),
                    (&raw const (*at).WaitReasonBitMap).read(),
                    (&raw const (*at).CycleTime).read(),
                )
            };
            let (switches, mut reasons, cycles) = data;
            while reasons != 0 {
                let reason = reasons.trailing_zeros() as usize;
                reasons &= reasons - 1;
                if let Some(noted) = thread.noted.get(reason) {
                    noted.set(switches);
                }
            }
            Some(Reading { switches, cycles })
        })
        .ok()
        .flatten()
}

/// The wait reasons of the calling thread's switches past its `switches`th, as a bit each.
pub(crate) fn reasons_since(switches: u32) -> u64 {
    THREAD
        .try_with(|thread| {
            thread
                .noted
                .iter()
                .enumerate()
                .fold(0u64, |map, (reason, noted)| {
                    map | u64::from(noted.get() > switches) << reason
                })
        })
        .unwrap_or(0)
}

/// The allocator wrapper: the calling thread made `bytes` of [`LARGE`] or more. No
/// allocation and no lock here.
#[inline]
pub(crate) fn made(bytes: usize) {
    heap_add(0, bytes);
}

/// The allocator wrapper: the calling thread freed `bytes` of [`LARGE`] or more.
#[inline]
pub(crate) fn freed(bytes: usize) {
    heap_add(2, bytes);
}

fn heap_add(at: usize, bytes: usize) {
    let _ = HEAP.try_with(|heap| {
        let mut v = heap.get();
        v[at] = v[at].wrapping_add((bytes >> 10) as u32);
        v[at + 1] = v[at + 1].wrapping_add(1);
        heap.set(v);
    });
}

/// KiB and count of the calling thread's large allocations, then of its large frees, since
/// it began.
#[inline]
pub(crate) fn heap() -> [u32; 4] {
    HEAP.try_with(Cell::get).unwrap_or_default()
}
