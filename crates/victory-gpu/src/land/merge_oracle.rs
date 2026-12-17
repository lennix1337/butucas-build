//! Sample the exact difference between the completed card fetch and the
//! current CPU-side reference, *after* dirty/sent exclusion and *before*
//! landing. These are observations, not permission to omit any bytes at
//! the producer: its reference, flight and fetch epochs may differ.
//!
//! VICTORY_LAND_MERGE_ORACLE=1 (off): one in 64 pieces per landing thread.
//! Fixed counters, no allocation, no title-memory access or new locks.
//! Never call on a PC-side copy the card may still be writing.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

const EVERY: u64 = 64;
const CELL: usize = 32;
const FIELDS: usize = 15;
static COUNTS: [AtomicU64; FIELDS] = [const { AtomicU64::new(0) }; FIELDS];
static INVALID: AtomicU64 = AtomicU64::new(0);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_MERGE_ORACLE").is_some_and(|v| v == "1"))
}

thread_local! {
    static NEXT: Cell<u64> = const { Cell::new(0x84b7_45d2_19ef_06c3) };
}

fn sampled() -> bool {
    NEXT.with(|n| {
        let mut i = n.get();
        i ^= i << 13;
        i ^= i >> 7;
        i ^= i << 17;
        n.set(i);
        i.is_multiple_of(EVERY)
    })
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    eligible: usize,
    changed: usize,
    byte_runs: usize,
    cell_bytes: usize,
    cell_runs: usize,
    /// Changed-cell runs of 1, 2..4, 5..16, 17..64, >64 cells.
    run_sizes: [usize; 5],
}

impl Counts {
    fn end_run(&mut self, cells: &mut usize) {
        if *cells != 0 {
            let bucket = match *cells {
                1 => 0,
                2..=4 => 1,
                5..=16 => 2,
                17..=64 => 3,
                _ => 4,
            };
            self.cell_runs += 1;
            self.run_sizes[bucket] += 1;
            *cells = 0;
        }
    }

    /// One eligible part. Cells follow the title address alignment, are
    /// clipped to the part, and never include a byte of an excluded gap.
    /// Runs do not cross part boundaries, even for touching parts.
    fn part(&mut self, title: usize, now: &[u8], held: &[u8]) {
        debug_assert_eq!(now.len(), held.len());
        self.eligible += now.len();
        let mut cells = 0;
        let mut in_byte_run = false;
        let mut at = 0;
        while at < now.len() {
            let n = (CELL - (title + at) % CELL).min(now.len() - at);
            let (a, b) = (&now[at..at + n], &held[at..at + n]);
            if a == b {
                self.end_run(&mut cells);
                in_byte_run = false;
            } else {
                self.cell_bytes += n;
                cells += 1;
                for (&x, &y) in a.iter().zip(b) {
                    let changed = x != y;
                    self.changed += usize::from(changed);
                    self.byte_runs += usize::from(changed && !in_byte_run);
                    in_byte_run = changed;
                }
            }
            at += n;
        }
        self.end_run(&mut cells);
    }

    /// Illustrative encoding only: one 8-byte offset/length header per
    /// contiguous changed-cell run, or raw eligible bytes if smaller.
    /// No transport framing, alignment, generation or fallback metadata.
    fn modeled_bytes(&self) -> usize {
        (self.cell_bytes + self.cell_runs * 8).min(self.eligible)
    }
}

fn valid(title: usize, len: usize, parts: &[(usize, usize)]) -> bool {
    if len == 0 || len > super::BLOCK || parts.len() > len {
        return false;
    }
    let Some(last) = title.checked_add(len - 1) else { return false };
    if title / super::BLOCK != last / super::BLOCK {
        return false;
    }
    let mut end = 0;
    for &(from, to) in parts {
        if from < end || from >= to || to > len {
            return false;
        }
        end = to;
    }
    true
}

/// Observe a piece before its first merge. Neither results nor validity
/// affect landing. Invalid input is counted and never inspected.
///
/// # Safety
/// Only for `Shadow::land_card`, with its existing merging lock held and
/// completed, stable fetch. Both pointers are readable and stable for the
/// eligible ranges for this call, as required by `land::piece`; the fetch
/// and CPU-side reference must not be concurrently written. `title` is an
/// integer used only for alignment, never dereferenced.
pub(crate) unsafe fn observe(title: usize, now: *const u8, held: *const u8, len: usize, parts: &[(usize, usize)]) {
    if !on() || !sampled() {
        return;
    }
    let start = Instant::now();
    if !valid(title, len, parts) {
        INVALID.fetch_add(1, Relaxed);
        return;
    }
    let mut c = Counts::default();
    for &(from, to) in parts {
        // SAFETY: the caller's stable eligible ranges, bounded above.
        let (now, held) = unsafe {
            (std::slice::from_raw_parts(now.add(from), to - from), std::slice::from_raw_parts(held.add(from), to - from))
        };
        c.part(title + from, now, held);
    }
    let values = [
        1,
        len as u64,
        c.eligible as u64,
        (len - c.eligible) as u64,
        c.changed as u64,
        c.byte_runs as u64,
        c.cell_bytes as u64,
        c.cell_runs as u64,
        c.modeled_bytes() as u64,
        c.run_sizes[0] as u64,
        c.run_sizes[1] as u64,
        c.run_sizes[2] as u64,
        c.run_sizes[3] as u64,
        c.run_sizes[4] as u64,
        start.elapsed().as_nanos() as u64,
    ];
    for (counter, value) in COUNTS.iter().zip(values) {
        counter.fetch_add(value, Relaxed);
    }
}

pub(super) fn log() {
    if !on() {
        return;
    }
    let c = COUNTS.each_ref().map(|v| v.swap(0, Relaxed));
    let invalid = INVALID.swap(0, Relaxed);
    if c[0] == 0 && invalid == 0 {
        return;
    }
    // Raw sample totals, not an extrapolation to all fetched bytes. Relaxed
    // snapshots can straddle a logging interval, like other landing meters.
    tracing::info!(
        "landing merge oracle 1/{EVERY}: samples={} invalid={} piece_bytes={} eligible={} excluded={} changed_bytes={} byte_runs={} cell_payload_bytes={} cell_runs={} modeled_bytes={} run_cells[1,2-4,5-16,17-64,65+]={:?} scan_ns={}",
        c[0], invalid, c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], &c[9..14], c[14]
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_bytes_and_cells_respect_alignment_and_excluded_parts() {
        let old = [0u8; 100];
        let mut new = old;
        new[0..2].fill(1);
        new[28..31].fill(1);
        new[32..34].fill(1); // excluded
        new[60] = 1;
        new[99] = 1;
        let mut c = Counts::default();
        c.part(3, &new[..31], &old[..31]);
        c.part(3 + 60, &new[60..], &old[60..]);
        assert_eq!(c.eligible, 71);
        assert_eq!(c.changed, 7);
        assert_eq!(c.byte_runs, 4);
        assert_eq!(c.cell_bytes, 39); // 29+2, then 1+7
        assert_eq!(c.cell_runs, 3);
        assert_eq!(c.run_sizes, [2, 1, 0, 0, 0]);
        assert_eq!(c.modeled_bytes(), 63);
    }

    #[test]
    fn dense_equal_and_contiguous_runs() {
        let old = [0u8; 256];
        let mut c = Counts::default();
        c.part(0, &old, &old);
        assert_eq!(c, Counts { eligible: 256, ..Counts::default() });
        c = Counts::default();
        c.part(0, &[1u8; 256], &old);
        assert_eq!(c.changed, 256);
        assert_eq!(c.byte_runs, 1);
        assert_eq!(c.cell_bytes, 256);
        assert_eq!(c.cell_runs, 1);
        assert_eq!(c.run_sizes, [0, 0, 1, 0, 0]);
        assert_eq!(c.modeled_bytes(), 256);
    }

    #[test]
    fn separate_parts_never_bridge_gaps_or_touching_boundaries() {
        let mut c = Counts::default();
        c.part(0, &[1; 32], &[0; 32]);
        c.part(32, &[1; 32], &[0; 32]);
        c.part(96, &[1; 32], &[0; 32]);
        assert_eq!(c.changed, 96);
        assert_eq!(c.byte_runs, 3);
        assert_eq!(c.cell_runs, 3);
        assert_eq!(c.run_sizes, [3, 0, 0, 0, 0]);
    }

    #[test]
    fn bounds_and_invalid_parts() {
        assert!(valid(0, super::super::BLOCK, &[(0, 1), (2, 32)]));
        assert!(valid(usize::MAX - 31, 32, &[(0, 32)]));
        assert!(valid(0, 10, &[]));
        assert!(!valid(0, 10, &[(1, 1)]));
        assert!(!valid(0, 10, &[(1, 5), (4, 6)]));
        assert!(!valid(0, 10, &[(0, 11)]));
        assert!(!valid(usize::MAX, 2, &[(0, 2)]));
        assert!(!valid(super::super::BLOCK - 1, 2, &[(0, 2)]));
    }
}
