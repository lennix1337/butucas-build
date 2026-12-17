//! The late helper threads and the waiting primitives of the line: landing
//! a flight from a helper, and `relay_wait` for a condition on the line.
//! Runs on `victory-late-wait` and starts `victory-relay` (`late_threads`);
//! `relay_wait` runs on any thread that waits for the line.
//! Guards rule 2. Neighbours: `line`, `relay`, `settle`.

use super::*;

/// The thread that settles the flights once the card has run them all
/// ([`late`]): without it a bottom-of-pipe write would reach the title only
/// at the next call that settles, and a title thread that polls such a
/// value while the submitting thread waits for that thread would never
/// see it.
pub(super) fn late_helper() {
    crate::cores::keep_on_fast_cores("victory-late-wait");
    // VICTORY_CORE_SPLIT=2: the last core.
    crate::cores::place_split("victory-late-wait", 2);
    let Some(host) = host() else {
        return;
    };
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        tracing::warn!(id = "E-GPU-HOST-EVENT-THREAD-SETTLES-SUBMISSIONS", "no event for the thread that settles submissions sent ahead");
        return;
    };
    loop {
        let target = {
            let mut line = line();
            loop {
                if line.poke {
                    line.poke = false;
                    break None;
                }
                // (With the relay the flights are another thread's.)
                if !relay() && !line.line.is_empty() && !line.settling {
                    break Some(line.target);
                }
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(target) = target else {
            let mut helping = crate::timeline::span("helper: landed lists reset and given back");
            land();
            helping.next("helper: looking at what queues hold");
            crate::queue::release_held(false);
            continue;
        };
        // The card first, without the submission lock: the submitting
        // thread prepares and sends meanwhile.
        // SAFETY: our fence and event.
        unsafe {
            if host.fence.SetEventOnCompletion(target, event).is_ok() {
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(Some(target));
                let _phase = crate::freeze::enter("waiting for the card: the relay's wait for a submission");
                let _wait = crate::freeze::fence_wait("host", host.fence.as_raw() as usize, target);
                WaitForSingleObject(event, INFINITE);
            }
        }
        {
            let mut submitted = host.hold(HOLD_CARD_DONE);
            // Something newer went up meanwhile: the card is waited for
            // again, the submitting thread is not held up for it.
            if line().target != target {
                continue;
            }
            host.settle(&mut submitted, WHY_CARD_DONE);
        }
        land();
        crate::queue::release_held(false);
    }
}

/// Starts the threads of [`late`], once: the one that settles flights when
/// the card has run them and looks at what queues hold, and with [`relay`]
/// the one that lands flights.
pub(super) fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("victory-late-wait".into()).spawn(late_helper) {
            tracing::warn!(error = %e, id = "E-GPU-HOST-THREAD-SETTLE-SUBMISSIONS-SENT", "no thread to settle submissions sent ahead: they are settled by the calls that follow");
        }
        tracing::info!(
            most = late_most(),
            writes = late_writes(),
            "submissions are sent to the card without a wait for each (VICTORY_LATE_WAIT=1)"
        );
        if relay() {
            // Without it nothing would ever land.
            if let Err(e) = std::thread::Builder::new().name("victory-relay".into()).spawn(relay_worker) {
                fail(format_args!("no thread to land submissions sent ahead (VICTORY_RELAY=1): {e}"));
            }
            tracing::info!(
                exact = relay_exact(),
                "what shaders wrote is copied back by a thread of its own, beside the submitting thread (VICTORY_RELAY=1)"
            );
        }
    });
}

/// With [`relay`]: waits until `done` says so of the line, looked at each
/// time flights have landed. Counted as a settle for `why`, and its time
/// as waiting for the card. The caller may hold the submission lock: the
/// thread that lands flights never takes it.
pub(super) fn relay_wait(why: usize, done: impl Fn(&Line) -> bool) {
    relay_wait_as(why, true, done);
}

/// [`relay_wait`] by a thread that does (`holder`) or does not hold the
/// submission lock: only the holder's work and card-wait clocks
/// ([`WORKING`], [`CARD_CLOCK_US`]) are about that thread.
pub(super) fn relay_wait_as(why: usize, holder: bool, done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
    LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
    // only for the two reasons the split is about, and only when asked for:
    // looked at while the line is still held, so the flights counted and the
    // fence read are the ones this wait is about.
    let split = (why == WHY_READ || why == WHY_STALE) && wait_split();
    let (flights, ran) = if split {
        let flights = line.line.iter().filter(|l| matches!(l, Late::Run(_))).count() as u64;
        // SAFETY: a plain query of our own fence.
        let ran = host().is_some_and(|h| unsafe { h.fence.GetCompletedValue() } >= line.target);
        (flights, ran)
    } else {
        (0, false)
    };
    let was_working = holder && working(false);
    let waiting = std::time::Instant::now();
    let _waiting = crate::timeline::span(match why {
        WHY_SYNC => "waiting for landings: everything (a present, the sweep)",
        WHY_VALUE => "waiting for landings: a memory value",
        WHY_STALE => "waiting for landings: title memory changed under shader writes",
        WHY_READ => "waiting for landings: title memory read",
        WHY_MOST => "waiting for landings: lists in the air",
        WHY_FENCE => "waiting for landings: a blocking fence wait",
        _ => "waiting for landings: another reason",
    });
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    // Told by a landing that is not over (`VICTORY_LAND_EARLY`).
    if LAND_EARLY_OUT.load(Ordering::Relaxed) {
        LAND_EARLY[1].fetch_add(1, Ordering::Relaxed);
        LAND_EARLY[3].fetch_add(1, Ordering::Relaxed);
    }
    drop(line);
    if holder {
        stood(waiting);
        working(was_working);
    }
    let us = waiting.elapsed().as_micros() as u64;
    if holder {
        HELD_WAITING.with(|w| w.set(w.get() + us));
    }
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    if split {
        let at = if ran { 0 } else { 2 };
        WAIT_SPLIT[at].fetch_add(1, Ordering::Relaxed);
        WAIT_SPLIT[at + 1].fetch_add(us, Ordering::Relaxed);
        WAIT_SPLIT[4].fetch_add(flights, Ordering::Relaxed);
    }
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
    #[cfg(feature = "ab")]
    {
        blamed(why, us);
        #[cfg(not(feature = "diagnostics"))]
        {
            // (an `ab` build without the diagnostics' lines: every 5 s, per 5 s)
            static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if last.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 5 {
                *last = None;
                drop(last);
                log_blame(1.0);
            }
        }
    }
}
