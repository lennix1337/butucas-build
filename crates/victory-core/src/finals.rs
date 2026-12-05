//! Title memory the title announced final: a streamed resource's physical chunks, from their placement to
//! their release (`VICTORY_STREAMED_FINAL=1`, off without it).
//!
//! The loader's hooks (`victory-loader`, facts in the title folder) put ranges here; the host copies
//! (`victory-gpu`) take such a range from title memory once for each generation and then pass over it.
//! A write of ours to title memory, or a change of its mapping, ends the ranges it meets. That nothing else
//! writes a placed chunk is not proven from the code: `VICTORY_FINAL_CHECK=1` detects a write that did.
//!
//! Threads: made and ended on the title's streaming threads and ours; read on every refresh.

use std::collections::BTreeMap;
use std::sync::{RwLock, RwLockReadGuard};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Copy)]
struct Range {
    end: usize,
    generation: u64,
    /// The start of the same bytes' range at their other address (the pager's second window), or 0.
    twin: usize,
}

/// Final ranges by start; they never overlap.
static RANGES: RwLock<BTreeMap<usize, Range>> = RwLock::new(BTreeMap::new());
/// How many there are, to keep every caller out of the lock while there are none.
static LIVE: AtomicUsize = AtomicUsize::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Since the start: ranges made, ranges ended.
static MADE: AtomicU64 = AtomicU64::new(0);
static ENDED: AtomicU64 = AtomicU64::new(0);

/// Whether any range is final.
pub fn any() -> bool {
    LIVE.load(Relaxed) != 0
}

/// Ranges made and ended since the start, and how many are final now.
pub fn counts() -> (u64, u64, usize) {
    (MADE.load(Relaxed), ENDED.load(Relaxed), LIVE.load(Relaxed))
}

/// Takes out what meets `[from, to)`, and the twins of those.
fn remove(map: &mut BTreeMap<usize, Range>, from: usize, to: usize) {
    let mut found: Vec<usize> = map.range(..to).rev().take_while(|(_, r)| r.end > from).map(|(&s, _)| s).collect();
    while let Some(start) = found.pop() {
        if let Some(r) = map.remove(&start) {
            ENDED.fetch_add(1, Relaxed);
            if r.twin != 0 {
                found.push(r.twin);
            }
        }
    }
}

/// `len` bytes at `start` (and the same bytes at `other`, if not 0) are final from now on, with a new
/// generation, in place of what was final there.
pub fn make(start: usize, other: usize, len: usize) {
    let (Some(end), Some(other_end)) = (start.checked_add(len), other.checked_add(len)) else {
        return;
    };
    if start == 0 || len == 0 {
        return;
    }
    let generation = GENERATION.fetch_add(1, Relaxed) + 1;
    let other = if other == start { 0 } else { other };
    let mut map = RANGES.write().unwrap_or_else(|e| e.into_inner());
    remove(&mut map, start, end);
    if other != 0 {
        remove(&mut map, other, other_end);
        map.insert(other, Range { end: other_end, generation, twin: start });
    }
    map.insert(start, Range { end, generation, twin: other });
    MADE.fetch_add(1 + u64::from(other != 0), Relaxed);
    LIVE.store(map.len(), Relaxed);
}

/// `[start, start + len)` stops being final: released, or about to be written by us.
pub fn end(start: usize, len: usize) {
    if !any() || len == 0 {
        return;
    }
    let to = start.saturating_add(len);
    {
        let map = RANGES.read().unwrap_or_else(|e| e.into_inner());
        if !map.range(..to).next_back().is_some_and(|(_, r)| r.end > start) {
            return;
        }
    }
    let mut map = RANGES.write().unwrap_or_else(|e| e.into_inner());
    remove(&mut map, start, to);
    LIVE.store(map.len(), Relaxed);
}

/// Ends one generation only. A check against an old placement must not end a newer one.
pub fn end_generation(start: usize, generation: u64) {
    let mut map = RANGES.write().unwrap_or_else(|e| e.into_inner());
    let Some(range) = map.get(&start).copied().filter(|r| r.generation == generation) else {
        return;
    };
    remove(&mut map, start, range.end);
    LIVE.store(map.len(), Relaxed);
}

/// A read lease for the final ranges. Release/remap/write notices take the write lock,
/// so none can invalidate a skipped part before its refresh has finished.
pub struct Read(RwLockReadGuard<'static, BTreeMap<usize, Range>>);

pub fn read() -> Read {
    Read(RANGES.read().unwrap_or_else(|e| e.into_inner()))
}

impl Read {
    pub fn count(&self) -> usize {
        self.0.len()
    }

    pub fn current(&self, start: usize, generation: u64) -> bool {
        self.0.get(&start).is_some_and(|r| r.generation == generation)
    }

    /// Final ranges meeting `[from, to)`, in order: (start, end, generation).
    pub fn within(&self, from: usize, to: usize) -> Vec<(usize, usize, u64)> {
        let mut found: Vec<_> = self.0.range(..to).rev().take_while(|(_, r)| r.end > from).map(|(&s, r)| (s, r.end, r.generation)).collect();
        found.reverse();
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    fn address() -> usize {
        static NEXT: AtomicUsize = AtomicUsize::new(0x100_0000);
        NEXT.fetch_add(0x20_000, Ordering::Relaxed)
    }

    #[test]
    fn ending_part_of_a_twin_removes_both_windows() {
        let first = address();
        let twin = first + 0x10_000;
        make(first, twin, 1024);
        {
            let r = read();
            assert_eq!(r.within(first, first + 1024).len(), 1);
            assert_eq!(r.within(twin, twin + 1024).len(), 1);
        }
        end(first + 32, 16);
        let r = read();
        assert!(r.within(first, first + 1024).is_empty());
        assert!(r.within(twin, twin + 1024).is_empty());
    }

    #[test]
    fn a_missed_old_generation_cannot_end_the_replacement() {
        let first = address();
        make(first, 0, 1024);
        let old = read().within(first, first + 1024)[0].2;
        make(first, 0, 1024);
        let newer = read().within(first, first + 1024)[0].2;
        assert_ne!(old, newer);
        end_generation(first, old);
        assert!(read().current(first, newer));
        end_generation(first, newer);
        assert!(!read().current(first, newer));
    }

    #[test]
    fn release_waits_for_a_refresh_read_lease() {
        let first = address();
        make(first, 0, 1024);
        let lease = read();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            entered_tx.send(()).unwrap();
            end(first, 1024);
            done_tx.send(()).unwrap();
        });
        entered_rx.recv().unwrap();
        assert!(matches!(done_rx.recv_timeout(Duration::from_millis(20)), Err(mpsc::RecvTimeoutError::Timeout)));
        assert_eq!(lease.within(first, first + 1024).len(), 1);
        drop(lease);
        done_rx.recv_timeout(Duration::from_secs(2)).expect("release resumes after the lease");
        worker.join().unwrap();
        assert!(read().within(first, first + 1024).is_empty());
    }
}
