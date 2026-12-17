//! Optional intermediate pooled list-scratch chunk (CNF-Larp #4914).
//! The caller has already aligned the request and handled dedicated buffers.

use super::{ALIVE, Chunk, Host, SCRATCH_CHUNK, SCRATCH_FIRST, SPARE, name, scratch_on_card, scratch_pool};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MIDDLE: u64 = 1 << 20;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCRATCH_MIDDLE").is_some_and(|v| v == "1"))
}

// Independent opt-in audit allows matched measurements of either policy.
// Enabling the intermediate tier alone does not need shared atomic counters
// or periodic log writes on every list-scratch acquisition.
fn audit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCRATCH_TIER_AUDIT").is_some_and(|v| v == "1"))
}

fn size_for(pooled: bool, middle: bool, previous: Option<u64>, len: u64) -> u64 {
    debug_assert!(len > 0 && len <= SCRATCH_CHUNK && len.is_multiple_of(256));
    if pooled && previous.is_none() && len <= SCRATCH_FIRST {
        SCRATCH_FIRST
    } else if pooled && middle && previous.unwrap_or(0) < MIDDLE && len <= MIDDLE {
        MIDDLE
    } else {
        SCRATCH_CHUNK
    }
}

#[derive(Clone, Copy)]
pub(super) struct Selection {
    pub(super) size: u64,
    eligible: bool,
    len: u64,
    audit: bool,
}

pub(super) fn select(pooled: bool, previous: Option<u64>, len: u64) -> Selection {
    let middle = pooled && enabled();
    let audit = pooled && audit();
    let size = size_for(pooled, middle, previous, len);
    // Count actual new-chunk requests eligible for the intermediate tier,
    // even on the old policy. Not every scratch allocation grows a chunk.
    let eligible = audit && size_for(pooled, true, previous, len) == MIDDLE;
    Selection { size, eligible, len, audit }
}

#[derive(Clone, Copy)]
enum Outcome { Reused, Made, Failed }

#[derive(Default)]
struct Counters {
    attempts: AtomicU64,
    eligible: AtomicU64,
    eligible_requested: AtomicU64,
    eligible_acquired: AtomicU64,
    eligible_capacity: AtomicU64,
    made: AtomicU64,
    made_bytes: AtomicU64,
    reused: AtomicU64,
    reused_bytes: AtomicU64,
    middle_made: AtomicU64,
    middle_reused: AtomicU64,
    failed: AtomicU64,
}

impl Counters {
    fn record(&self, s: Selection, outcome: Outcome) -> u64 {
        if s.eligible {
            self.eligible.fetch_add(1, Relaxed);
            self.eligible_requested.fetch_add(s.len, Relaxed);
            if !matches!(outcome, Outcome::Failed) {
                self.eligible_acquired.fetch_add(1, Relaxed);
                self.eligible_capacity.fetch_add(s.size, Relaxed);
            }
        }
        match outcome {
            Outcome::Made => {
                self.made.fetch_add(1, Relaxed);
                self.made_bytes.fetch_add(s.size, Relaxed);
                if s.size == MIDDLE { self.middle_made.fetch_add(1, Relaxed); }
            }
            Outcome::Reused => {
                self.reused.fetch_add(1, Relaxed);
                self.reused_bytes.fetch_add(s.size, Relaxed);
                if s.size == MIDDLE { self.middle_reused.fetch_add(1, Relaxed); }
            }
            Outcome::Failed => { self.failed.fetch_add(1, Relaxed); }
        }
        self.attempts.fetch_add(1, Relaxed) + 1
    }
}

static COUNTS: OnceLock<Counters> = OnceLock::new();
// Release counts concern the whole shared scratch pool, including plane
// uploads, not exclusively list-scratch selections. No added ownership.
static FREED: AtomicU64 = AtomicU64::new(0);
static FREED_BYTES: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicU64 = AtomicU64::new(0);
static TRIMMED_BYTES: AtomicU64 = AtomicU64::new(0);

pub(super) fn released(count: u64, bytes: u64) {
    if count != 0 && scratch_pool() && audit() {
        FREED.fetch_add(count, Relaxed);
        FREED_BYTES.fetch_add(bytes, Relaxed);
    }
}

pub(super) fn trimmed(count: u64, bytes: u64) {
    if count != 0 && scratch_pool() && audit() {
        TRIMMED.fetch_add(count, Relaxed);
        TRIMMED_BYTES.fetch_add(bytes, Relaxed);
    }
}

fn record(s: Selection, outcome: Outcome) {
    if !s.audit { return; }
    let c = COUNTS.get_or_init(Counters::default);
    let n = c.record(s, outcome);
    // Fixed-size cumulative counters; log the first cut and every 1024
    // thereafter. Concurrent relaxed snapshots are not transactional.
    if n != 1 && !n.is_multiple_of(1024) { return; }
    tracing::info!(
        middle = enabled(),
        attempts = n,
        eligible_chunks = c.eligible.load(Relaxed),
        eligible_requested_bytes = c.eligible_requested.load(Relaxed),
        eligible_acquired = c.eligible_acquired.load(Relaxed),
        eligible_capacity_bytes = c.eligible_capacity.load(Relaxed),
        made = c.made.load(Relaxed),
        made_bytes = c.made_bytes.load(Relaxed),
        reused = c.reused.load(Relaxed),
        reused_bytes = c.reused_bytes.load(Relaxed),
        middle_made = c.middle_made.load(Relaxed),
        middle_reused = c.middle_reused.load(Relaxed),
        failed = c.failed.load(Relaxed),
        shared_pool_freed = FREED.load(Relaxed),
        shared_pool_freed_bytes = FREED_BYTES.load(Relaxed),
        shared_pool_trimmed = TRIMMED.load(Relaxed),
        shared_pool_trimmed_bytes = TRIMMED_BYTES.load(Relaxed),
        "scratch tier: cumulative actual chunk acquisitions and shared pool releases; capacity is not resident bytes"
    );
}

/// Original exact-size pool/BAR/CPU upload path. Report only list-scratch
/// growth requests, never movie plane uploads or already-fitting slices.
pub(super) fn take_chunk(host: &Host, size: u64, selection: Option<Selection>) -> Option<Chunk> {
    let result = take_inner(host, size);
    if let Some(s) = selection {
        record(s, result.as_ref().map_or(Outcome::Failed, |(_, outcome)| *outcome));
    }
    result.map(|(chunk, _)| chunk)
}

fn take_inner(host: &Host, size: u64) -> Option<(Chunk, Outcome)> {
    if scratch_pool()
        && let Some(chunk) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        ALIVE[3].fetch_sub(1, Relaxed);
        ALIVE[4].fetch_sub(size, Relaxed);
        ALIVE[5].fetch_add(1, Relaxed);
        return Some((chunk, Outcome::Reused));
    }
    let (buffer, data, card) = match scratch_on_card(host, size) {
        Some((buffer, data, card)) => (buffer, data, Some(card)),
        None => {
            let (buffer, data) = host.upload_buffer(size)?;
            (buffer, data, None)
        }
    };
    name(&buffer, || "list scratch".into());
    ALIVE[1].fetch_add(1, Relaxed);
    ALIVE[2].fetch_add(size, Relaxed);
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    Some((Chunk { buffer, data: data as usize, gpu, _card: card }, Outcome::Made))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_tiers_grow_without_undersizing_and_preserve_old_policy() {
        for previous in [None, Some(SCRATCH_FIRST), Some(MIDDLE), Some(SCRATCH_CHUNK)] {
            for len in [256, SCRATCH_FIRST, SCRATCH_FIRST + 256, MIDDLE, MIDDLE + 256, SCRATCH_CHUNK] {
                assert_eq!(size_for(false, true, previous, len), SCRATCH_CHUNK);
                let old = if previous.is_none() && len <= SCRATCH_FIRST { SCRATCH_FIRST } else { SCRATCH_CHUNK };
                assert_eq!(size_for(true, false, previous, len), old);
                assert!(size_for(true, true, previous, len) >= len);
            }
        }
        assert_eq!(size_for(true, true, None, SCRATCH_FIRST), SCRATCH_FIRST);
        assert_eq!(size_for(true, true, None, SCRATCH_FIRST + 256), MIDDLE);
        assert_eq!(size_for(true, true, Some(SCRATCH_FIRST), MIDDLE), MIDDLE);
        assert_eq!(size_for(true, true, Some(MIDDLE), 256), SCRATCH_CHUNK);
        assert_eq!(size_for(true, true, None, MIDDLE + 256), SCRATCH_CHUNK);
        assert_eq!(size_for(true, true, Some(SCRATCH_CHUNK), 256), SCRATCH_CHUNK);
    }

    #[test]
    fn actual_growth_reuse_and_failure_counts_are_distinct() {
        let c = Counters::default();
        let s = Selection { size: MIDDLE, eligible: true, len: 512, audit: true };
        c.record(s, Outcome::Made);
        c.record(s, Outcome::Reused);
        c.record(s, Outcome::Failed);
        c.record(Selection { size: SCRATCH_CHUNK, ..s }, Outcome::Made);
        assert_eq!(c.attempts.load(Relaxed), 4);
        assert_eq!(c.eligible.load(Relaxed), 4);
        assert_eq!(c.eligible_requested.load(Relaxed), 2048);
        assert_eq!(c.eligible_acquired.load(Relaxed), 3);
        assert_eq!(c.eligible_capacity.load(Relaxed), 2 * MIDDLE + SCRATCH_CHUNK);
        assert_eq!(c.made.load(Relaxed), 2);
        assert_eq!(c.made_bytes.load(Relaxed), MIDDLE + SCRATCH_CHUNK);
        assert_eq!(c.reused.load(Relaxed), 1);
        assert_eq!(c.reused_bytes.load(Relaxed), MIDDLE);
        assert_eq!(c.middle_made.load(Relaxed), 1);
        assert_eq!(c.middle_reused.load(Relaxed), 1);
        assert_eq!(c.failed.load(Relaxed), 1);
    }
}
