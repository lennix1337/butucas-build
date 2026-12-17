//! The trail of what was submitted and swept, kept for the log of a lost
//! device, and the submitting counters the watchdog reads.
//! Written by the submit and send threads (one short lock per note).
//! Debug aid only: it moves no bytes. Neighbours: `removal_log`,
//! `retire_queue`, `submit`.

use super::*;

/// What the layer did to the host's objects lately, newest last (sweeps
/// that let host copies go, pipeline library calls, saves and trims): said
/// once when the host device is removed ([`log_removal_context`]), with
/// what the submitting thread and the pipeline workers were doing at that
/// moment. A device the driver removes "internally" names no command, and
/// the pass that happens to notice first names only the view it was at:
/// the three such losses of runs 72, 73 and 82 each came within 5 ms of a
/// pipeline library call that no line of the log tied to them.
/// `VICTORY_TRAIL=0`: nothing is kept and nothing is said.
pub(super) static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
/// The entries kept.
pub(super) const TRAIL_MOST: usize = 96;
/// Periodic idle sweep lines kept apart from [`TRAIL`] so once-per-second
/// sweeps do not push out structural events and slow submissions before a crash.
pub(super) static SWEEP_TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> = Mutex::new(std::collections::VecDeque::new());
pub(super) const SWEEP_TRAIL_MOST: usize = 12;

pub(super) fn trail_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TRAIL").is_none_or(|v| v != "0"))
}

pub(super) fn push_trail(
    ring: &Mutex<std::collections::VecDeque<(u64, u32, String)>>,
    limit: usize,
    what: impl FnOnce() -> String,
) {
    if !trail_on() {
        return;
    }
    let entry = (now_us(), thread_id(), what());
    let mut trail = ring.lock().unwrap_or_else(|e| e.into_inner());
    if trail.len() >= limit {
        trail.pop_front();
    }
    trail.push_back(entry);
}

/// Notes something done to the host's objects ([`TRAIL`]); `what` is only
/// run when the trail is kept.
pub(crate) fn trail(what: impl FnOnce() -> String) {
    push_trail(&TRAIL, TRAIL_MOST, what);
}

/// Notes an idle sweep pass ([`SWEEP_TRAIL`]) without displacing structural events in [`TRAIL`].
pub(crate) fn trail_sweep(what: impl FnOnce() -> String) {
    push_trail(&SWEEP_TRAIL, SWEEP_TRAIL_MOST, what);
}

/// What the submitting thread is doing (0 nothing: between submissions,
/// 1 preparing one, 2 waiting for the card to run it, 3 copying back what
/// it wrote), the lists of that submission, and since when ([`now_us`]).
pub(super) static SUBMITTING: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub(super) fn submitting(phase: u64, lists: usize) {
    SUBMITTING[1].store(lists as u64, Ordering::Relaxed);
    SUBMITTING[2].store(now_us(), Ordering::Relaxed);
    SUBMITTING[0].store(phase, Ordering::Relaxed);
}
