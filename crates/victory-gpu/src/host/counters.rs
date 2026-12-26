//! Process-wide counters of lists made, alive and prepared, and the single
//! way the layer ends the process on an unrecoverable fault (`fail`).
//! Written by every thread with relaxed atomics; read by the stats lines.
//! Neighbours: `lists` (counts), `retire_queue`.

use super::*;

/// Of the preparing: title memory copies (microseconds, bytes) and texture
/// refreshes (microseconds, bytes hashed), since the last frame-rate line.
pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 4] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// Host buffers made since the start, as (count, bytes): in the upload heap
/// (staging, list scratch), shared with the processor (host copies of title
/// memory) and the graphics card's own (indirect arguments, twins' copies).
/// For the memory line: against what is alive, they show what was let go.
pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// What of that is alive now, for the memory line (`MADE` counts what was
/// ever made: 42,607 upload buffers, 77.9 GB, in five minutes of run 60,
/// and nothing said how many were alive): host lists; the lists' scratch
/// chunks and their bytes; of those, the chunks no list holds (kept for the
/// next list, [`Spare`]) and their bytes; chunks taken from those kept
/// instead of made, since the start; and the lists' other upload buffers
/// (texture data copied from buffers, scratch too big for a chunk) and
/// their bytes.
pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// The most host lists alive at once since the start: the driver keeps the
/// memory of a list and its allocator after they are let go (some 0.7 MB
/// each made, more as commands are recorded), for lists made later.
pub(crate) static ALIVE_PEAK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// About host lists, for the memory line: lists made by the host since the
/// start; preludes made (a list's second allocator and list, made when it
/// first needs one, [`lazy_prelude`]); and, in diagnostics builds, the
/// bytes the process's private memory grew by while lists were being made
/// (what a list costs: host objects with the driver's command memory; 631
/// lists were alive in run 65, each with a prelude it may never use).
/// Then the lists alive that were never reset since they were made: the
/// host sides of title lists the title made and has not used (a host list
/// cost 0.68 MB of private memory in run 69: 431 MB for the 632 the title
/// makes at its start).
pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the runtime does when the host GPU fails for good: report it like a
/// crash and end the run. The console has no such state, and carrying on
/// draws nothing at seconds per frame.
pub(super) static ON_FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();

/// Sets what a host GPU failure does (the runtime's crash report).
pub fn on_failure(report: fn(&str) -> !) {
    let _ = ON_FAILURE.set(report);
}

/// What the runtime does right before the layer ends the process on the
/// player's word (the F1 menu's restart).
pub(super) static ON_QUIT: OnceLock<fn()> = OnceLock::new();

/// Sets what is done before such an end.
pub fn on_quit(last: fn()) {
    let _ = ON_QUIT.set(last);
}

/// Ends the run on a host GPU failure: what failed, the removal reason and
/// the debug layer's first error, if any (`VICTORY_D3D12_DEBUG=1` in a
/// diagnostics build names the command).
pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    // One reporter at a time. The report ends the process, so a second thread
    // that fails while the first is still walking the removal data (DRED) must
    // not get to it first: it waits here for the process to end, and its
    // failure is only logged. The same thread failing again inside its own
    // report (a query that fails while reporting) goes on without the walk.
    // `VICTORY_FAIL_ONCE=0` gives every thread its own report as before.
    static REPORTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    thread_local!(static MINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    static ONCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let once = *ONCE.get_or_init(|| !std::env::var("VICTORY_FAIL_ONCE").is_ok_and(|v| v.trim() == "0"));
    let reentered = once && MINE.get();
    if once && !reentered {
        if REPORTING.swap(true, std::sync::atomic::Ordering::AcqRel) {
            tracing::error!(id = "E-GPU-HOST-EVENT", "another host GPU failure, reported by the thread that failed first: {what}");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        MINE.set(true);
    }
    let mut text = what.to_string();
    if let Some(host) = host() {
        // SAFETY: a plain query.
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            text.push_str(&format!("; device removed: {e}"));
            if !reentered {
                log_removal_context();
                text.push_str(&host.removal_data(&[]));
            }
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => text.push_str(
                "; a diagnostics build with VICTORY_D3D12_DEBUG=1 names the command",
            ),
            None => {}
        }
    }
    tracing::error!(id = "E-GPU-HOST-EVENT", "{text}");
    // The driver's own dump, written by a thread of its that the end of the process would cut off.
    #[cfg(feature = "aftermath")]
    if text.contains("; device removed") {
        crate::aftermath::wait_dump();
    }
    // Tests have no log: the reason goes to their output.
    #[cfg(test)]
    eprintln!("host GPU failure: {text}");
    match ON_FAILURE.get() {
        Some(report) => report(&text),
        None => std::process::abort(),
    }
}
