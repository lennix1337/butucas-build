//! Settling flights: waiting for the relay to land what a present, a fence
//! or a read must see, and `Host::settle` that drains the line.
//! Runs on the thread that must observe the result (title queue calls,
//! submit thread). Guards rule 2. Neighbours: `line`, `relay`,
//! `early_signals`.

use super::*;

/// Tiles were mapped on `queue`: counted for `two_queues` if it is the
/// host's direct queue.
pub(crate) fn tiles_mapped_on(queue: &ID3D12CommandQueue) {
    if two_queues::on() && host().is_some_and(|h| h.queue.as_raw() == queue.as_raw()) {
        two_queues::tiles_mapped();
    }
}

/// Settles the flights in the air, if any ([`Host::settle`]), for reason
/// `why` (one of the `WHY_` places). Not from inside a submission.
pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    // There cannot be a host flight before the host has been published.
    // A CPU-side fence wait must not initiate or block on device creation.
    // Larp #6123; all existing submission/landing waits below are unchanged.
    let Some(host) = HOST.get().and_then(Option::as_ref) else {
        return;
    };
    if relay() && settle_unlocked() {
        let want = {
            let _held = host.hold(hold_kind(why));
            let line = line();
            put_in_line(line.landed_total, line.landing_n, line.line.len())
        };
        // Not the holder of the lock: the clocks of its work and its waits
        // for the card are not ours to stop.
        relay_wait_as(why, false, |line| line.landed_total >= want);
        return;
    }
    let mut submitted = host.hold(hold_kind(why));
    host.settle(&mut submitted, why);
}

/// Exact landing-prefix sync is opt-in; the relay must publish ordered
/// writes and signals. Early signaling is not a publication receipt.
pub(crate) fn size_prefix_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_SIZE_PREFIX").is_some_and(|v| v == "1"))
        && relay_exact() && !early_signals() && host().is_some()
}

/// Snapshot the count of already enqueued landing items under the same
/// submission lock used by send_late. No wait while holding that lock.
pub(crate) fn size_prefix_snapshot() -> Option<(u64, u64)> {
    // A marker already admitted must still complete if the experimental
    // early-signal toggle is changed before it reaches the lane.
    if !relay_exact() {
        return None;
    }
    let host = host()?;
    let _held = host.hold(hold_kind(WHY_SYNC));
    let line = line();
    Some((line.landed_total, put_in_line(line.landed_total, line.landing_n, line.line.len())))
}

/// Wait for the actual relay publication boundary, not FINISHED (which
/// can advance before bottom-of-pipe writes or signals are published).
pub(crate) fn wait_size_prefix(want: u64) {
    relay_wait_as(WHY_SYNC, false, |line| line.landed_total >= want);
}

/// Number of host GPU flights that have landed so far.
pub(crate) fn finished_flights() -> u64 {
    FINISHED.load(Ordering::Acquire)
}
/// [`settle_now`] at a present, and for a fence the title blocks on.
pub(crate) fn settle_for_present() {
    settle_now(WHY_SYNC);
}
pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

#[cfg(test)]
#[test]
fn early_settle_does_not_initialize_host() {
    const CHILD: &str = "VICTORY_EARLY_SETTLE_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert!(late());
        assert!(HOST.get().is_none());
        settle_for_fence();
        assert!(HOST.get().is_none());
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "host::settle::early_settle_does_not_initialize_host", "--test-threads=1"])
        .env(CHILD, "1")
        .env("VICTORY_LATE_WAIT", "2")
        .env_remove("VICTORY_GPU_TIMING")
        .env_remove("VICTORY_GPU_TIMING_SYNC")
        .output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && said.contains("1 passed;"), "{said} {}", String::from_utf8_lossy(&output.stderr));
}

/// Resets the host lists of settled flights and keeps them for reuse, as
/// a queue does for the lists it ran (`crate::list::recycle`).
pub(super) fn land() {
    let landed: Vec<_> = {
        let mut line = line();
        let n = line.landed.len().saturating_sub(bury_lag() as usize);
        line.landed.drain(..n).collect()
    };
    for (lists, order) in landed {
        crate::list::recycle(lists, &order);
    }
}

impl Host {
    /// Waits for the card to run every flight in the air ([`late`]) and
    /// does what they left to do, as [`Host::execute`] does for one
    /// submission after its wait: the pieces their shaders wrote in copies
    /// in the card's memory are fetched and merged (each once), the ranges
    /// they declared in the other copies are compared and copied back
    /// (each byte once, whichever flights declared it), and then, in the
    /// order they were given: their bottom-of-pipe writes and the fence
    /// signals behind them. `submitted` is the submission lock's value;
    /// `why` one of the `WHY_` places. Nothing happens if nothing flies.
    ///
    /// Everything in the air is settled, never the first flights alone:
    /// the merge writes the copies' CPU side, which a flight still on the
    /// card may be writing too.
    pub(super) fn settle(&self, submitted: &mut u64, why: usize) {
        if !late() {
            return;
        }
        if relay() {
            // Nothing is settled here: the thread that lands flights does
            // it, in order, and this waits until nothing is in the air and
            // nothing is being landed. Every point that settled before
            // comes here, so each still sees title memory, fences and
            // bottom-of-pipe values as after a settle.
            relay_wait(why, |line| line.line.is_empty() && !line.settling);
            return;
        }
        let was_working = working(true);
        let _settling = crate::timeline::span("settling flights");
        let mut counted = false;
        loop {
            let items = {
                let mut line = line();
                if line.line.is_empty() {
                    line.settling = false;
                    break;
                }
                line.settling = true;
                line.written.clear();
                line.lists = 0;
                std::mem::take(&mut line.line)
            };
            let flights = items.iter().filter(|i| matches!(i, Late::Run(_))).count();
            if !counted {
                counted = true;
                LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
                LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
            }
            LATE_STATS[11].fetch_add(flights as u64, Ordering::Relaxed);
            if flights > 0 {
                submitting(2, flights);
                let waiting = std::time::Instant::now();
                // SAFETY: the fence and event are ours, under the
                // submission lock; `submitted` is the last value signalled.
                unsafe {
                    match self.fence.SetEventOnCompletion(*submitted, self.event) {
                        Ok(()) => {
                            working(false);
                            #[cfg(feature = "diagnostics")]
                            let _card = crate::timeline::card_wait(Some(*submitted));
                            let _phase = crate::freeze::enter("waiting for the card: flights sent ahead, settled");
                            {
                                let _wait = crate::freeze::fence_wait("host", self.fence.as_raw() as usize, *submitted);
                                if let Err(e) = relay::wait_registered_fence(&self.device, &self.fence, self.event, *submitted, "settle flights") {
                                    fail(format_args!("submissions sent ahead could not be waited for: {e}"));
                                }
                            }
                            stood(waiting);
                            working(true);
                        }
                        // Going on would reuse and free what the card may still be reading.
                        Err(e) => {
                            tracing::error!(error = %e, id = "E-GPU-HOST-SUBMISSIONS-SENT-AHEAD-WAITED", "submissions sent ahead not waited for");
                            fail(format_args!("submissions sent ahead could not be waited for: {e}"));
                        }
                    }
                }
                let gpu = waiting.elapsed();
                HELD_WAITING.with(|w| w.set(w.get() + gpu.as_micros() as u64));
                LATE_STATS[12].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                LATE_WAITED[why.min(10)].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                crate::copystat::card_waited(gpu.as_micros() as u64, || {
                    format!("{flights} submissions sent ahead, settled together")
                });
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = items
                        .iter()
                        .filter_map(|i| match i {
                            Late::Run(f) => Some(f),
                            _ => None,
                        })
                        .flat_map(|f| f.order.iter().map(|&i| f.lists[i].host()))
                        .collect();
                    fail(format_args!(
                        "host GPU device removed after {flights} submissions sent ahead (VICTORY_LATE_WAIT=1) of {} lists{}{}",
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                submitting(3, flights);
                let copying = std::time::Instant::now();
                let mut seen = std::collections::HashSet::new();
                let mut back: Vec<Declared> = Vec::new();
                for item in &items {
                    let Late::Run(flight) = item else {
                        continue;
                    };
                    workload_receipt::observed(self, flight.fence, "settle");
                    if let Some(card) = &flight.card {
                        self.card_back(card, submitted, &mut seen);
                    }
                    for (shadow, ranges) in &flight.back {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => {
                                for range in ranges {
                                    if !all.contains(range) {
                                        all.push(*range);
                                    }
                                }
                            }
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                hand_back(&back);
                COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            // In the order given: what tells the title the card is done.
            let mut last = 0;
            let mut landed = Vec::new();
            for item in items {
                match item {
                    Late::Run(mut flight) => {
                        last = flight.number;
                        for &i in &flight.order {
                            let list = flight.lists[i].host();
                            read_backs(list);
                            if packed_draw_proof::enabled() { list.packed_draw_landed(flight.fence, &self.fence, &self.device); }
                        }
                        if let Some(card) = flight.card {
                            self.card_done(card);
                        }
                        for detached in &mut flight.lists {
                            detached.release_tables();
                        }
                        landed.push((flight.lists, flight.order));
                    }
                    Late::Write(at, what, bytes) => what.write(at as *mut u8, bytes),
                    Late::Signal(fence, value) => crate::fence::set(fence.as_this(), value),
                }
            }
            if last > 0 {
                FINISHED.fetch_max(last, Ordering::AcqRel);
                bury(last);
            }
            line().landed.extend(landed);
        }
        if counted {
            self.log_messages();
            submitting(0, 0);
            // What was settled may be what a queue stands at, and the
            // caller may not be one that looks (a read-back, a present).
            if why != WHY_CARD_DONE {
                line().poke = true;
                LINE_MOVED.notify_one();
            }
        }
        working(was_working);
    }

    /// For a submission of `runs` that refreshes the ranges `stale` of host
    /// copies, which flights may be writing and the title wrote too
    /// ([`stale_under_flights`]): the flights land first. `ranges` are
    /// those of the submission's one asking, which is made again.
    ///
    /// With [`card_steps`] only the flights that declared them: a range of
    /// a copy nobody declared any more is refreshed like any other. What
    /// they landed is title memory written, so everything is asked and
    /// looked at again; what is left after three times waits as before.
    pub(super) fn settle_stale(
        &self,
        submitted: &mut u64,
        runs: &[&HostList],
        mut stale: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
        batch: &Batch,
    ) {
        // What the flights landed is asked about anew, not read from an older asking.
        ask_line::end();
        if relay_exact() && card_steps::stage() > 0 {
            for _ in 0..3 {
                #[cfg(feature = "diagnostics")]
                blame_stale(&stale);
                relay_wait(WHY_STALE, |_| stale.iter().all(|(shadow, from, to)| !shadow.writes_pending_in(*from, *to)));
                {
                    #[cfg(feature = "diagnostics")]
                    let _ask = crate::timeline::span("stale retry: fresh write watch");
                    crate::watch::ask_once(&batch.ranges);
                }
                stale = batch.retry_stale(runs);
                if stale.is_empty() {
                    return;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        blame_stale(&stale);
        self.settle(submitted, WHY_STALE);
        crate::watch::ask_once(&batch.ranges);
    }
}
