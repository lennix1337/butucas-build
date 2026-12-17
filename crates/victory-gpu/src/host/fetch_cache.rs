//! Idle retention of the two private fetch buffers. Neither is referenced
//! by a title list: only the synchronous card-back or relay fetch list uses
//! it, and the CPU merge joins before the completion stamp is published.

use super::*;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

const MIB: u64 = 1 << 20;
const NORMAL_BYTES: u64 = 64 * MIB;
const PRESSURE_BYTES: u64 = 16 * MIB;
const NORMAL_IDLE: Duration = Duration::from_secs(5);
const PRESSURE_IDLE: Duration = Duration::from_secs(2);

type Buffer = Option<(ID3D12Resource, usize, u64)>;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FETCH_IDLE_TRIM").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy)]
pub(super) enum Path {
    Card,
    Relay,
}

struct Stats {
    retained: AtomicU64,
    peak: AtomicU64,
    released: AtomicU64,
}

impl Stats {
    const fn new() -> Self {
        Self { retained: AtomicU64::new(0), peak: AtomicU64::new(0), released: AtomicU64::new(0) }
    }
}

static STATS: [Stats; 2] = [Stats::new(), Stats::new()];

impl Path {
    fn stats(self) -> &'static Stats { &STATS[self as usize] }
    fn name(self) -> &'static str {
        match self { Self::Card => "card", Self::Relay => "relay" }
    }
}

fn policy(pressure: bool) -> (u64, Duration) {
    if pressure { (PRESSURE_BYTES, PRESSURE_IDLE) } else { (NORMAL_BYTES, NORMAL_IDLE) }
}

fn fence_done(wanted: u64, completed: u64) -> bool {
    wanted != 0 && completed != u64::MAX && completed >= wanted
}

#[derive(Default)]
pub(super) struct Idle {
    completed: Option<(Instant, u64)>,
}

impl Idle {
    /// Disarm before recording or touching any fetch bytes. The owner alone
    /// calls finish, after both the fence wait and all CPU readers return.
    pub(super) fn begin(&mut self) { self.completed = None; }

    pub(super) fn finish(&mut self, path: Path, bytes: u64, fence: u64) {
        // The growth path also needs proof of the preceding fetch's fence
        // and joined CPU merge, even when idle trimming is disabled.
        self.completed = Some((Instant::now(), fence));
        if !on() { return; }
        let s = path.stats();
        let old = s.retained.swap(bytes, Ordering::Relaxed);
        s.peak.fetch_max(bytes, Ordering::Relaxed);
        if old != bytes {
            tracing::info!(path = path.name(), retained_mib = bytes / MIB,
                peak_mib = s.peak.load(Ordering::Relaxed) / MIB, "fetch buffer retained size");
        }
    }

    fn ready(&self, bytes: u64, pressure: bool, now: Instant) -> Option<u64> {
        let (min, idle) = policy(pressure);
        let (at, fence) = self.completed?;
        (bytes >= min && now.saturating_duration_since(at) >= idle).then_some(fence)
    }

    fn growth_ready(&self, capacity: u64, required: u64, completed: u64) -> bool {
        capacity < required && self.completed.is_some_and(|(_, wanted)| fence_done(wanted, completed))
    }

    /// The fetch destination is overwritten by the next copy, not preserved.
    /// Release its previous backing before growing only after the preceding
    /// CPU merge joined and its exact fence completed. Otherwise retain the
    /// existing replacement order.
    pub(super) fn prepare(&mut self, path: Path, buffer: &mut Buffer, required: u64, fence: &ID3D12Fence) {
        if let Some(capacity) = buffer.as_ref().map(|b| b.2)
            && capacity < required
            && self.completed.is_some()
            // SAFETY: plain query of the fence belonging to this fetch owner.
            && self.growth_ready(capacity, required, unsafe { fence.GetCompletedValue() })
        {
            drop(buffer.take());
            if on() { path.stats().retained.store(0, Ordering::Relaxed); }
        }
        self.begin();
    }

    fn trim(&mut self, path: Path, buffer: &mut Buffer, fence: &ID3D12Fence) -> Buffer {
        if !on() { return None; }
        let bytes = buffer.as_ref()?.2;
        let wanted = self.ready(bytes, crate::residency::pressured(), Instant::now())?;
        // SAFETY: a plain query of the exact queue fence used by this fetch.
        // Device removal (MAX) must not count as successful completion.
        if !fence_done(wanted, unsafe { fence.GetCompletedValue() }) { return None; }
        self.completed = None;
        let s = path.stats();
        s.retained.store(0, Ordering::Relaxed);
        s.released.fetch_add(bytes, Ordering::Relaxed);
        tracing::info!(path = path.name(), released_mib = bytes / MIB,
            peak_mib = s.peak.load(Ordering::Relaxed) / MIB,
            total_released_mib = s.released.load(Ordering::Relaxed) / MIB,
            "fetch buffer idle trim");
        buffer.take()
    }
}

/// Never block the planner or the landing path on the cache sweep. Release
/// the actual resource outside CARD_WORK's lock; it has no remaining reader.
pub(super) fn trim_card() {
    if !on() { return; }
    let Some(host) = host() else { return; };
    let Ok(mut held) = CARD_WORK.try_lock() else { return; };
    let Some(work) = held.as_mut() else { return; };
    let released = work.fetch_idle.trim(Path::Card, &mut work.fetched, &host.fence);
    drop(held);
    drop(released);
}

/// RelayFetch belongs to the relay thread, which is between landings here.
pub(super) fn trim_relay(fetch: &mut Option<RelayFetch>) {
    if let Some(f) = fetch.as_mut() {
        drop(f.fetch_idle.trim(Path::Relay, &mut f.buffer, &f.fence));
    }
}

/// Wake an otherwise indefinitely sleeping relay only while an eligible
/// retained buffer exists. No periodic wake for an empty cache.
pub(super) fn relay_timeout(fetch: &Option<RelayFetch>) -> Option<Duration> {
    if !on() { return None; }
    let f = fetch.as_ref()?;
    let (at, _) = f.fetch_idle.completed?;
    let (_, idle) = policy(crate::residency::pressured());
    // Pressure can rise while the relay is asleep. Recheck any buffer
    // that would qualify under pressure, even if it is below the normal cap.
    (f.buffer.as_ref()?.2 >= PRESSURE_BYTES).then(|| {
        idle.saturating_sub(at.elapsed()).max(Duration::from_secs(1)).min(PRESSURE_IDLE)
    })
}

impl Host {
    /// After a submission ran, for copies in the card's memory: the pieces
    /// of the declared ranges that the compare found differing (all of a
    /// range it did not compare) are fetched, with one more wait for the
    /// card, and what shaders wrote in them goes into title memory.
    /// `submitted` is the last value signalled on the fence. `seen` holds
    /// the pieces fetched already since the card was last waited for
    /// (several submissions settled together name the same ones).
    pub(super) fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut u64,
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        if plan.ranges.is_empty() {
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        // SAFETY: the mapping of the results, which the compare (it has
        // run) wrote.
        let differs = unsafe { std::slice::from_raw_parts(work.differs.1 as *const u32, (work.differs.2 / 4) as usize) };
        // The pieces to fetch: the range, the offsets in its copy, and
        // where the bytes come down.
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        plan.picked_found(differs);
        plan.marks_found(differs);
        for (i, r) in plan.ranges.iter().enumerate().filter(|(_, r)| !r.picked) {
            for p in 0..r.span.pieces {
                if r.compared && !torn::flagged(differs[(r.at + p) as usize]) {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    r.shadow.census_fetched(lo, hi);
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
        }
        // What the CPU has not touched may stay on the card (`crate::lazy`).
        if crate::lazy::on() {
            crate::lazy::fetching(&mut pieces, |p| (plan.ranges[p.0].shadow.clone(), p.1, p.2));
            total = 0;
            for piece in &mut pieces {
                piece.3 = total;
                total += (piece.2 - piece.1) as u64;
            }
        }
        let mut written = vec![0usize; plan.ranges.len()];
        if !pieces.is_empty() {
            work.fetch_idle.prepare(Path::Card, &mut work.fetched, total, &self.fence);
            if work.fetched.as_ref().is_none_or(|f| f.2 < total) {
                let size = total.next_multiple_of(16 << 20);
                work.fetched = self.shared_buffer(size).map(|(buffer, data)| (buffer, data as usize, size));
            }
            let Some((fetched, data, _)) = &work.fetched else {
                fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes)"));
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            // SAFETY: the list's last run was waited for; live buffers; the
            // fence and event are ours, under the submission lock.
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    for &(i, lo, hi, at) in &pieces {
                        list.CopyBufferRegion(fetched, at, &plan.ranges[i].shadow.buffer, lo as u64, (hi - lo) as u64);
                    }
                    list.Close()?;
                    stamps::fetch(&self.queue, &[Some(list.cast()?)]);
                    self.card_sent();
                    *submitted += 1;
                    self.queue.Signal(&self.fence, *submitted)?;
                    LAST_SIGNALLED.fetch_max(*submitted, Ordering::Release);
                    self.fence.SetEventOnCompletion(*submitted, self.event)?;
                    let was_working = working(false);
                    let _phase = crate::freeze::enter("waiting for the card: what shaders wrote, fetched");
                    {
                        let _wait = crate::freeze::fence_wait("host", self.fence.as_raw() as usize, *submitted);
                        WaitForSingleObject(self.event, INFINITE);
                    }
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e})"));
            }
            {
                use crate::shadow::CARD_STATS;
                CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
                CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
                CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
                CARD_STATS[6].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            if wide_merge() && pieces.len() >= 8 {
                // The pieces are apart from one another (each its own bytes
                // of its copy and of title memory): several at a time.
                let fetched = *data;
                let counts: std::sync::Arc<Vec<std::sync::atomic::AtomicUsize>> =
                    std::sync::Arc::new((0..plan.ranges.len()).map(|_| std::sync::atomic::AtomicUsize::new(0)).collect());
                let each = pieces.len().div_ceil(8);
                let jobs: Vec<Box<dyn FnOnce() + Send>> = pieces
                    .chunks(each)
                    .map(|chunk| {
                        let chunk: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, usize, u64)> =
                            chunk.iter().map(|&(i, lo, hi, at)| (plan.ranges[i].shadow.clone(), i, lo, hi, at)).collect();
                        let counts = counts.clone();
                        Box::new(move || {
                            let mut title = Vec::new();
                            for (shadow, i, lo, hi, at) in chunk {
                                // SAFETY: the mapping of the fetched bytes;
                                // the copy into it has run, and the caller
                                // waits for this job.
                                let gpu = unsafe { std::slice::from_raw_parts((fetched + at as usize) as *const u8, hi - lo) };
                                let merged = shadow.card_merge(lo, gpu, &mut title);
                                shadow.walls_merged(gpu.len(), merged);
                                counts[i].fetch_add(merged, Ordering::Relaxed);
                            }
                        }) as Box<dyn FnOnce() + Send>
                    })
                    .collect();
                crate::shadow::wide_run(jobs);
                for (written, count) in written.iter_mut().zip(counts.iter()) {
                    *written += count.load(Ordering::Relaxed);
                }
            } else {
                let mut title = Vec::new();
                for &(i, lo, hi, at) in &pieces {
                    // SAFETY: the mapping of the fetched bytes, `total` of
                    // them; the copy into it has run.
                    let gpu = unsafe { std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo) };
                    let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                    plan.ranges[i].shadow.walls_merged(gpu.len(), merged);
                    written[i] += merged;
                }
            }
            let bytes = work.fetched.as_ref().map_or(0, |f| f.2);
            work.fetch_idle.finish(Path::Card, bytes, *submitted);
        }
        for (r, written) in plan.ranges.iter().zip(written) {
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            let (from, to) = r.declared;
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
            let _ = (from, to);
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_trim_requires_size_time_and_completed_exact_fence() {
        let at = Instant::now();
        let mut state = Idle { completed: Some((at, 9)) };
        assert_eq!(state.ready(NORMAL_BYTES, false, at + NORMAL_IDLE - Duration::from_nanos(1)), None);
        assert_eq!(state.ready(NORMAL_BYTES - 1, false, at + NORMAL_IDLE), None);
        assert_eq!(state.ready(NORMAL_BYTES, false, at + NORMAL_IDLE), Some(9));
        assert_eq!(state.ready(PRESSURE_BYTES, true, at + PRESSURE_IDLE), Some(9));
        assert_eq!(state.ready(PRESSURE_BYTES - 1, true, at + NORMAL_IDLE), None);
        assert!(!fence_done(9, 8));
        assert!(!fence_done(9, u64::MAX));
        assert!(!fence_done(0, 9));
        assert!(fence_done(9, 9));
        state.begin();
        assert_eq!(state.ready(u64::MAX, true, at + NORMAL_IDLE), None);
    }

    #[test]
    fn growth_releases_old_backing_only_after_completed_fetch_and_merge() {
        let mut state = Idle::default();
        assert!(!state.growth_ready(16 * MIB, 32 * MIB, 9));
        state.completed = Some((Instant::now(), 9));
        assert!(!state.growth_ready(16 * MIB, 32 * MIB, 8));
        assert!(!state.growth_ready(16 * MIB, 32 * MIB, u64::MAX));
        assert!(!state.growth_ready(32 * MIB, 32 * MIB, 9));
        assert!(state.growth_ready(16 * MIB, 32 * MIB, 9));
        state.begin();
        assert!(!state.growth_ready(16 * MIB, 32 * MIB, 10));
    }
}
