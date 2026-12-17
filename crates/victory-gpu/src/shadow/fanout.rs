//! A bounded census of repeated physical source reads into different shadows.
//! The mapping epoch is not a content epoch: these are opportunities to
//! investigate, never authority to reuse a read or to omit a copy.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const PAGE: usize = 4096;
const BLOCK: usize = 65536;
const SLOTS: usize = 8192;
const MOST: usize = 64;
const PROBES: usize = 8;

#[derive(Clone, Copy, Default)]
struct Entry {
    epoch: u64,
    section: usize,
    offset: u64,
    // A shadow's monotonic id, never a memory address. Zero is unused.
    destinations: [u64; 4],
    checked: u8,
}

#[derive(Default)]
struct Counts {
    mapped: u64,
    distinct: u64,
    checked_distinct: u64,
    repeated: u64,
    excluded: u64,
    saturated: u64,
}

struct Census {
    slots: Box<[Entry]>,
    counts: Counts,
}

impl Census {
    fn new() -> Self {
        Self {
            slots: vec![Entry::default(); SLOTS].into_boxed_slice(),
            counts: Counts::default(),
        }
    }

    fn note(&mut self, epoch: u64, section: usize, offset: u64, dest: u64, checked: bool) {
        self.counts.mapped += PAGE as u64;
        let hash = (offset / PAGE as u64).wrapping_mul(0x9e3779b97f4a7c15)
            ^ (section as u64).rotate_left(23);
        let first = (hash ^ (hash >> 32)) as usize & (SLOTS - 1);
        for step in 0..PROBES {
            let entry = &mut self.slots[(first + step) & (SLOTS - 1)];
            if entry.destinations[0] == 0 || entry.epoch != epoch {
                *entry = Entry {
                    epoch,
                    section,
                    offset,
                    destinations: [dest, 0, 0, 0],
                    checked: u8::from(checked),
                };
                return;
            }
            if entry.section != section || entry.offset != offset {
                continue;
            }
            if let Some(i) = entry.destinations.iter().position(|&id| id == dest) {
                self.counts.repeated += PAGE as u64;
                if checked && entry.checked & (1 << i) == 0 {
                    if entry.checked != 0 {
                        self.counts.checked_distinct += PAGE as u64;
                    }
                    entry.checked |= 1 << i;
                }
                return;
            }
            if let Some(i) = entry.destinations.iter().position(|&id| id == 0) {
                self.counts.distinct += PAGE as u64;
                if checked {
                    if entry.checked != 0 {
                        self.counts.checked_distinct += PAGE as u64;
                    }
                    entry.checked |= 1 << i;
                }
                entry.destinations[i] = dest;
                return;
            }
            break;
        }
        self.counts.saturated += PAGE as u64;
    }
}

static CENSUS: OnceLock<Mutex<Census>> = OnceLock::new();
// attempted bytes, checked-success bytes, failed bytes, unmapped or changing,
// unsampled tail or partial page, busy diagnostic table.
static TOTAL: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// VICTORY_SOURCE_FANOUT=1 (off): samples the actual forward read calls.
/// No new mapping lease, content read, or address survives the call.
#[inline]
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SOURCE_FANOUT").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy)]
pub(super) enum Read {
    /// copy_mapped can fall back to sparse reads and zeros; no success result.
    Opaque,
    /// read_into returned success (or failure).
    Checked(bool),
}

#[inline]
pub(super) fn begin() -> Option<u64> {
    on().then(crate::watch::changes)
}

#[inline]
pub(super) fn end(epoch: Option<u64>, dest: u64, at: usize, len: usize, read: Read) {
    if let Some(epoch) = epoch {
        record(epoch, dest, at, len, read);
    }
}

#[cold]
fn record(epoch: u64, dest: u64, at: usize, len: usize, read: Read) {
    let bytes = len as u64;
    TOTAL[0].fetch_add(bytes, Relaxed);
    let checked = match read {
        Read::Opaque => false,
        Read::Checked(true) => {
            TOTAL[1].fetch_add(bytes, Relaxed);
            true
        }
        Read::Checked(false) => {
            TOTAL[2].fetch_add(bytes, Relaxed);
            return;
        }
    };
    // A remap changes the epoch before and after its work. Never take the
    // mapping lock here: the copy may already be inside a read lease.
    if dest == 0
        || !epoch.is_multiple_of(2)
        || crate::watch::changes() != epoch
        || crate::pieces::holds(at as u64, bytes)
    {
        TOTAL[3].fetch_add(bytes, Relaxed);
        return;
    }
    let Some(end) = at.checked_add(len) else {
        return;
    };
    let first = at.saturating_add(PAGE - 1) & !(PAGE - 1);
    let stop = (end & !(PAGE - 1)).min(first.saturating_add(MOST * PAGE));
    let sampled = stop.saturating_sub(first);
    TOTAL[4].fetch_add(bytes.saturating_sub(sampled as u64), Relaxed);
    if sampled == 0 {
        return;
    }
    // At most five 64 KiB metadata lookups per read. Store only section and
    // offset identities in the local array, not the title address or pointer.
    let mut keys = [(0usize, 0u64); MOST];
    let mut used = 0;
    let mut from = first;
    while from < stop {
        let to = (from | (BLOCK - 1)).saturating_add(1).min(stop);
        if let crate::inplace::Cover::Run(section, offset) = crate::inplace::cover(from, to - from)
            && offset.is_multiple_of(PAGE as u64)
        {
            for n in (0..to - from).step_by(PAGE) {
                keys[used] = (section, offset + n as u64);
                used += 1;
            }
        }
        from = to;
    }
    if crate::watch::changes() != epoch {
        TOTAL[3].fetch_add(sampled as u64, Relaxed);
        return;
    }
    let census = CENSUS.get_or_init(|| Mutex::new(Census::new()));
    let Ok(mut census) = census.try_lock() else {
        TOTAL[5].fetch_add(sampled as u64, Relaxed);
        return;
    };
    if crate::watch::changes() != epoch {
        TOTAL[3].fetch_add(sampled as u64, Relaxed);
        return;
    }
    census.counts.excluded += sampled as u64 - (used * PAGE) as u64;
    for (section, offset) in keys.into_iter().take(used) {
        census.note(epoch, section, offset, dest, checked);
    }
}

pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let c = if let Some(census) = CENSUS.get() {
        let Ok(mut census) = census.try_lock() else {
            return;
        };
        let c = std::mem::take(&mut census.counts);
        // Bound the observation window to the periodic stats interval.
        census.slots.fill(Entry::default());
        c
    } else {
        Counts::default()
    };
    let t: [u64; 6] = std::array::from_fn(|i| TOTAL[i].swap(0, Relaxed));
    if t[0] == 0 && c.mapped == 0 {
        return;
    }
    let mib = |n: u64| n as f64 / (1024.0 * 1024.0 * frames.max(1.0));
    tracing::info!(
        "source fanout per frame (VICTORY_SOURCE_FANOUT): attempted {:.3} MiB, checked success {:.3}, failed {:.3}; sampled mapped {:.3}, distinct destinations {:.3} (both reads checked {:.3}), same destination repeat {:.3}; excluded mapping/redirect {:.3}, partial/capped {:.3}, unknown backing {:.3}, diagnostic busy {:.3}, table/destination cap {:.3}; mapping identity only, not immutable content",
        mib(t[0]),
        mib(t[1]),
        mib(t[2]),
        mib(c.mapped),
        mib(c.distinct),
        mib(c.checked_distinct),
        mib(c.repeated),
        mib(t[3]),
        mib(t[4]),
        mib(c.excluded),
        mib(t[5]),
        mib(c.saturated),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_distinct_destinations_with_same_physical_identity_and_epoch_count() {
        let mut c = Census::new();
        c.note(2, 5, 0, 1, true);
        c.note(2, 5, 0, 1, true);
        c.note(2, 5, 0, 2, false);
        c.note(2, 5, 0, 2, true);
        c.note(2, 5, PAGE as u64, 3, true);
        c.note(2, 6, 0, 3, true);
        c.note(4, 5, 0, 3, true);
        assert_eq!(c.counts.distinct, PAGE as u64);
        assert_eq!(c.counts.checked_distinct, PAGE as u64);
        assert_eq!(c.counts.repeated, 2 * PAGE as u64);
    }

    #[test]
    fn destination_capacity_does_not_recount_unknown_ids() {
        let mut c = Census::new();
        for id in 1..=6 {
            c.note(2, 5, 0, id, true);
        }
        assert_eq!(c.counts.distinct, 3 * PAGE as u64);
        assert_eq!(c.counts.checked_distinct, 3 * PAGE as u64);
        assert_eq!(c.counts.saturated, 2 * PAGE as u64);
    }
}
