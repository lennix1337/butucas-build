//! An immutable, list-owned index vector from a previous table fill. This is
//! only a comparison of resolved answers; it never retains or resolves a view.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// `VICTORY_NATIVE_PRIOR_FILL=1` (off by default, read once): reuse an index
/// vector after every admitted shared stage entry has been resolved again and
/// both the exact title records and the resulting indices match. Requires
/// the native stage epoch lease. No BAR reads or readiness shortcuts.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_NATIVE_PRIOR_FILL").as_deref() == Ok("1"))
}

pub(super) const MAX_WORDS: u32 = 64;
const MAX_PRIOR: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Shape {
    pub plan: u64,
    pub compute: bool,
    pub slot: u8,
    pub heap: usize,
    pub host: u64,
    pub list: usize,
    pub recording: u32,
    pub epoch: u64,
    pub count: u32,
    pub mask: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Entry {
    record: [u32; 3],
    index: u32,
}

pub(super) struct Build {
    pub shape: Shape,
    entries: [Entry; MAX_WORDS as usize],
    valid: bool,
    observed: u64,
    resolved: u64,
    null: u32,
}

impl Build {
    pub(super) fn new(shape: Shape, null: u32) -> Self {
        assert!((1..=MAX_WORDS).contains(&shape.count));
        Self { shape, entries: [Entry { record: [0; 3], index: null }; MAX_WORDS as usize], valid: true, observed: 0, resolved: 0, null }
    }

    pub(super) fn observe(&mut self, k: u32, record: [u32; 3], constant: bool) {
        if k >= self.shape.count {
            self.valid = false;
            return;
        }
        let bit = 1u64 << k;
        self.valid &= self.observed & bit == 0 && self.shape.mask & bit != 0;
        self.observed |= bit;
        self.entries[k as usize].record = record;
        self.valid &= !constant;
    }

    pub(super) fn resolved(&mut self, k: u32, result: Result<u32, bool>, record: Option<[u32; 3]>) {
        if k >= self.shape.count {
            self.valid = false;
            return;
        }
        let bit = 1u64 << k;
        self.valid &= self.resolved & bit == 0;
        self.resolved |= bit;
        let e = &mut self.entries[k as usize];
        e.index = result.unwrap_or(self.null);
        if self.shape.mask & bit != 0 {
            // a changed, missing or refused record cannot carry a vector,
            // even when its resulting index happens to equal the old one.
            self.valid &= result.is_ok() && record == Some(e.record);
        }
    }

    fn complete(&self) -> bool {
        self.valid && self.observed == self.shape.mask && self.resolved == u64::MAX >> (64 - self.shape.count)
    }

    fn entries(&self) -> &[Entry] {
        &self.entries[..self.shape.count as usize]
    }

    pub(super) fn indices(&self) -> impl Iterator<Item = u32> + '_ {
        self.entries().iter().map(|e| e.index)
    }
}

pub(super) struct Previous {
    shape: Shape,
    first: u32,
    entries: Vec<Entry>,
}

impl Previous {
    fn matches(&self, build: &Build) -> bool {
        build.complete() && self.shape == build.shape && self.entries.as_slice() == build.entries()
    }
}

#[derive(Default)]
pub(super) struct Fills {
    // bounded by both the number of recent root slots and words in each.
    // no descriptor resources are owned here; Native owns the backing blocks.
    previous: Vec<Previous>,
    stats: [u64; 4],
}

impl Fills {
    /// Consume the previous fill at this root even when the new fill fails or
    /// takes the ordinary cache path; it must not bridge an intervening fill.
    pub(super) fn take(&mut self, compute: bool, slot: u8) -> Option<Previous> {
        let at = self.previous.iter().position(|p| (p.shape.compute, p.shape.slot) == (compute, slot))?;
        Some(self.previous.remove(at))
    }

    /// Return the immutable vector's first word. The new run has already been
    /// reserved by the caller and may be rewound if this returns the old one.
    pub(super) fn finish(&mut self, build: &Build, previous: Option<Previous>, first: u32) -> u32 {
        self.stats[0] += 1;
        if !build.complete() {
            return first;
        }
        self.stats[1] += 1;
        let reuse = previous.as_ref().is_some_and(|p| p.matches(build));
        let mut previous = previous.unwrap_or_else(|| Previous { shape: build.shape, first, entries: Vec::new() });
        if reuse {
            self.stats[2] += 1;
            self.stats[3] += u64::from(build.shape.count);
        } else {
            previous.shape = build.shape;
            previous.first = first;
            previous.entries.clear();
            previous.entries.extend_from_slice(build.entries());
        }
        let first = previous.first;
        if self.previous.len() == MAX_PRIOR {
            self.previous.remove(0);
        }
        self.previous.push(previous);
        first
    }

    pub(super) fn clear(&mut self) {
        self.previous.clear();
        let stats = std::mem::take(&mut self.stats);
        if stats[0] == 0 {
            return;
        }
        static TOTAL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        static LAST: AtomicU64 = AtomicU64::new(0);
        for (total, count) in TOTAL.iter().zip(stats) {
            total.fetch_add(count, Relaxed);
        }
        let frame = crate::frame::current();
        let last = LAST.load(Relaxed);
        if frame.saturating_sub(last) >= 120 && LAST.compare_exchange(last, frame, Relaxed, Relaxed).is_ok() {
            tracing::info!(attempted = TOTAL[0].load(Relaxed), valid = TOTAL[1].load(Relaxed), reused = TOTAL[2].load(Relaxed), words = TOTAL[3].load(Relaxed), "native prior fills (cumulative, immutable index words reused)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape() -> Shape {
        Shape { plan: 1, compute: false, slot: 2, heap: 3, host: 4, list: 5, recording: 6, epoch: 7, count: 3, mask: 5 }
    }

    fn build(shape: Shape, middle: [u32; 3], index: u32) -> Build {
        let mut b = Build::new(shape, 99);
        b.observe(0, [1, 2, 3], false);
        b.observe(2, middle, false);
        b.resolved(0, Ok(20), Some([1, 2, 3]));
        b.resolved(1, Err(false), None);
        b.resolved(2, Ok(index), Some(middle));
        b
    }

    #[test]
    fn equal_resolved_vectors_reuse_only_the_previous_immutable_run() {
        let mut fills = Fills::default();
        let a = build(shape(), [4, 5, 6], 21);
        assert_eq!(a.indices().collect::<Vec<_>>(), [20, 99, 21]);
        assert_eq!(fills.finish(&a, None, 100), 100);
        let previous = fills.take(false, 2);
        assert_eq!(fills.finish(&a, previous, 103), 100);
        let previous = fills.take(false, 2);
        let changed = build(shape(), [4, 5, 7], 21);
        assert_eq!(fills.finish(&changed, previous, 106), 106);
        let previous = fills.take(false, 2);
        let moved = build(shape(), [4, 5, 7], 22);
        assert_eq!(fills.finish(&moved, previous, 109), 109);
        assert_eq!(fills.stats, [4, 4, 1, 3]);
    }

    #[test]
    fn exact_shape_and_recording_boundaries_are_required() {
        let mut fills = Fills::default();
        let a = build(shape(), [4, 5, 6], 21);
        fills.finish(&a, None, 100);
        let previous = fills.take(false, 2).unwrap();
        for changed in [Shape { count: 4, ..shape() }, Shape { mask: 7, ..shape() }, Shape { plan: 9, ..shape() }, Shape { heap: 9, ..shape() }, Shape { host: 9, ..shape() }, Shape { list: 9, ..shape() }, Shape { recording: 9, ..shape() }, Shape { epoch: 9, ..shape() }, Shape { compute: true, ..shape() }, Shape { slot: 9, ..shape() }] {
            assert!(!previous.matches(&build(changed, [4, 5, 6], 21)));
        }
        assert!(fills.take(false, 2).is_none());
    }

    #[test]
    fn refused_changed_and_constant_entries_never_carry() {
        let mut fills = Fills::default();
        let a = build(shape(), [4, 5, 6], 21);
        fills.finish(&a, None, 100);
        let previous = fills.take(false, 2).unwrap();
        let mut b = build(shape(), [4, 5, 6], 21);
        b.resolved(2, Err(false), Some([4, 5, 6]));
        assert!(!previous.matches(&b));
        let mut b = build(shape(), [4, 5, 6], 21);
        b.resolved(2, Ok(21), Some([4, 5, 7]));
        assert!(!previous.matches(&b));
        let mut b = build(shape(), [4, 5, 6], 21);
        b.observe(2, [4, 5, 6], true);
        assert!(!previous.matches(&b));
        assert_eq!(fills.finish(&b, Some(previous), 103), 103);
        assert!(fills.take(false, 2).is_none());
    }

    #[test]
    fn incomplete_or_out_of_range_fills_do_not_publish_a_plan() {
        let mut fills = Fills::default();
        let mut b = Build::new(shape(), 99);
        b.observe(0, [1, 2, 3], false);
        b.resolved(0, Ok(20), Some([1, 2, 3]));
        assert_eq!(fills.finish(&b, None, 100), 100);
        assert!(fills.take(false, 2).is_none());
        let mut b = build(shape(), [4, 5, 6], 21);
        b.observe(64, [0; 3], false);
        assert_eq!(fills.finish(&b, None, 103), 103);
        assert!(fills.take(false, 2).is_none());
    }

    #[test]
    fn bounded_previous_fills_do_not_cross_a_consumed_root() {
        let mut fills = Fills::default();
        for slot in 0..=MAX_PRIOR as u8 {
            let a = build(Shape { slot, ..shape() }, [4, 5, 6], 21);
            fills.finish(&a, None, 100 + u32::from(slot) * 3);
        }
        assert_eq!(fills.previous.len(), MAX_PRIOR);
        assert!(fills.take(false, 0).is_none());
        assert!(fills.take(false, 1).is_some());
        assert!(fills.take(false, 1).is_none());
    }
}
