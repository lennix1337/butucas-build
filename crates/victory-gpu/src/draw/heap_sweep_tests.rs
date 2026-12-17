//! Synthetic slot histories; the oracle rebuilds each copy's bounding span
//! from a BTreeMap of slots and does not use the index's members or endpoints.
use super::heap_sweep::Sweep;
use super::{HEAP_ROUND, same_range};
use std::collections::BTreeMap;
use std::sync::Arc;

type Slot = (Arc<u32>, u64, u64);
type Bounds = BTreeMap<usize, (u64, u64)>;

#[derive(Default)]
struct Oracle {
    slots: BTreeMap<u32, Slot>,
    extent: usize,
}

impl Oracle {
    fn set(&mut self, slot: u32, value: Option<Slot>) {
        if let Some(value) = value {
            self.extent = self.extent.max(slot as usize + 1);
            self.slots.insert(slot, value);
        } else {
            self.slots.remove(&slot);
        }
    }

    fn forget(&mut self, part: u32) {
        self.slots.retain(|slot, _| slot % HEAP_ROUND as u32 != part);
    }

    fn bounds(&self) -> Bounds {
        let mut spans: Bounds = BTreeMap::new();
        for (owner, from, to) in self.slots.values() {
            let key = Arc::as_ptr(owner) as usize;
            match spans.get_mut(&key) {
                Some((low, high)) => {
                    *low = (*low).min(*from);
                    *high = (*high).max(*to);
                }
                None => {
                    spans.insert(key, (*from, *to));
                }
            }
        }
        spans
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.extent = 0;
    }
}

fn set(sweep: &mut Sweep<u32>, oracle: &mut Oracle, slot: u32, value: Option<Slot>) {
    oracle.set(slot, value.clone());
    sweep.set(slot, value);
}

fn forget(sweep: &mut Sweep<u32>, oracle: &mut Oracle, part: u32) {
    oracle.forget(part);
    sweep.forget_part(part, HEAP_ROUND as u32);
}

fn actual_bounds(sweep: &Sweep<u32>) -> (Bounds, usize) {
    if let Some(indexed) = sweep.indexed() {
        let mut bounds = Bounds::new();
        for (owner, from, to) in indexed.values() {
            assert!(bounds.insert(Arc::as_ptr(owner) as usize, (*from, *to)).is_none());
        }
        assert_eq!(bounds.len(), indexed.len());
        (bounds, indexed.views() as usize)
    } else {
        let mut bounds: Bounds = Bounds::new();
        let mut views = 0;
        for (owner, from, to) in sweep.legacy().expect("legacy backend").ranges() {
            views += 1;
            let entry = bounds.entry(Arc::as_ptr(owner) as usize).or_insert((*from, *to));
            entry.0 = entry.0.min(*from);
            entry.1 = entry.1.max(*to);
        }
        (bounds, views)
    }
}

fn assert_same(sweep: &mut Sweep<u32>, oracle: &Oracle) {
    sweep.finish();
    let (bounds, views) = actual_bounds(sweep);
    assert_eq!(bounds, oracle.bounds());
    assert_eq!(views, oracle.slots.len());
    assert_eq!(sweep.slot_len(), oracle.extent);
    for slot in 0..=oracle.extent {
        let actual = sweep.get(slot as u32).map(|(owner, from, to)| (Arc::as_ptr(owner) as usize, from, to));
        let expected = oracle.slots.get(&(slot as u32)).map(|(owner, from, to)| (Arc::as_ptr(owner) as usize, *from, *to));
        assert_eq!(actual, expected, "slot {slot}");
    }
}

#[test]
fn indexed_heap_spans_union_removal_and_duplicate_extrema() {
    for indexed in [false, true] {
        let mut sweep = Sweep::new(indexed);
        let mut oracle = Oracle::default();
        let owner = Arc::new(1);
        for (slot, from, to) in [(0, 10, 80), (1, 10, 80), (2, 20, 70), (3, 30, 30)] {
            set(&mut sweep, &mut oracle, slot, Some((owner.clone(), from, to)));
        }
        assert_same(&mut sweep, &oracle);
        set(&mut sweep, &mut oracle, 0, None);
        assert_same(&mut sweep, &oracle);
        set(&mut sweep, &mut oracle, 1, Some((owner.clone(), 25, 60)));
        assert_same(&mut sweep, &oracle);
        // Remove a unique endpoint, then widen it before dirty spans are rebuilt.
        set(&mut sweep, &mut oracle, 2, None);
        set(&mut sweep, &mut oracle, 1, Some((owner.clone(), 5, 100)));
        assert_same(&mut sweep, &oracle);
        set(&mut sweep, &mut oracle, 1, None);
        set(&mut sweep, &mut oracle, 3, None);
        assert_same(&mut sweep, &oracle);
        set(&mut sweep, &mut oracle, 1234, None);
        assert_same(&mut sweep, &oracle);
    }
}

#[test]
fn indexed_heap_spans_preserve_aliases_and_copy_identity() {
    for indexed in [false, true] {
        let mut sweep = Sweep::new(indexed);
        let mut oracle = Oracle::default();
        // Equal contents and overlapping title addresses do not make these one copy.
        let first = Arc::new(7);
        let second = Arc::new(7);
        set(&mut sweep, &mut oracle, 7, Some((first.clone(), 100, 140)));
        set(&mut sweep, &mut oracle, 23, Some((first.clone(), 1000, 1064)));
        set(&mut sweep, &mut oracle, 39, Some((second.clone(), 100, 140)));
        assert_same(&mut sweep, &oracle);
        assert_eq!(oracle.bounds().len(), 2);
        assert_eq!(oracle.bounds()[&(Arc::as_ptr(&first) as usize)], (100, 1064));
        let unchanged = Some((first.clone(), 100, 140));
        assert!(same_range(sweep.get(7), &unchanged));
        let replaced = Some((second.clone(), 100, 140));
        assert!(!same_range(sweep.get(7), &replaced));
        set(&mut sweep, &mut oracle, 7, replaced);
        set(&mut sweep, &mut oracle, 23, None);
        assert_same(&mut sweep, &oracle);
        assert_eq!(oracle.bounds().len(), 1);
    }
}

#[test]
fn indexed_heap_spans_rotate_parts_without_resurrecting_unseen_slots() {
    for indexed in [false, true] {
        let mut sweep = Sweep::new(indexed);
        let mut oracle = Oracle::default();
        let owner = Arc::new(2);
        for slot in 0..83 {
            set(&mut sweep, &mut oracle, slot, Some((owner.clone(), u64::from(slot), u64::from(slot) + 8)));
        }
        for part in 0..HEAP_ROUND as u32 {
            forget(&mut sweep, &mut oracle, part);
            assert!(sweep.get(part).is_none(), "forgotten slot visible before finish");
            for slot in (part..83).step_by(HEAP_ROUND as usize).filter(|slot| !slot.is_multiple_of(3)) {
                set(&mut sweep, &mut oracle, slot, Some((owner.clone(), 100 + u64::from(slot), 116 + u64::from(slot))));
            }
            assert_same(&mut sweep, &oracle);
        }
        // Starting the same part again invalidates even its previously reread members.
        forget(&mut sweep, &mut oracle, 1);
        set(&mut sweep, &mut oracle, 1, Some((owner.clone(), 500, 520)));
        forget(&mut sweep, &mut oracle, 1);
        set(&mut sweep, &mut oracle, 17, Some((owner, 700, 730)));
        assert_same(&mut sweep, &oracle);
        assert!(sweep.get(1).is_none());
    }
}

#[test]
fn unchanged_observed_slot_survives_rotation_but_missing_slot_does_not() {
    for indexed in [false, true] {
        let mut sweep = Sweep::new(indexed);
        let mut oracle = Oracle::default();
        let owner = Arc::new(7);
        let other = Arc::new(7);
        let step = HEAP_ROUND as u32;
        set(&mut sweep, &mut oracle, 1, Some((owner.clone(), 10, 20)));
        set(&mut sweep, &mut oracle, 1 + step, Some((owner.clone(), 0, 30)));
        set(&mut sweep, &mut oracle, 1 + 2 * step, Some((other.clone(), 40, 50)));
        assert_same(&mut sweep, &oracle);

        for _ in 0..2 {
            forget(&mut sweep, &mut oracle, 1);
            // A full descriptor look finds exactly the previous copy and range.
            set(&mut sweep, &mut oracle, 1, Some((owner.clone(), 10, 20)));
            set(&mut sweep, &mut oracle, 1 + 2 * step, Some((other.clone(), 40, 50)));
            assert_same(&mut sweep, &oracle);
            assert!(sweep.get(1 + step).is_none());
            assert_eq!(actual_bounds(&sweep).0[&(Arc::as_ptr(&owner) as usize)], (10, 20));
        }
    }
}

#[test]
fn indexed_heap_spans_backend_transfers_keep_observed_slots() {
    let mut sweep = Sweep::new(false);
    let mut oracle = Oracle::default();
    let first = Arc::new(3);
    let second = Arc::new(4);
    for (slot, owner, from, to) in [(5, &first, 10, 20), (21, &first, 50, 80), (100003, &second, 2, 9)] {
        set(&mut sweep, &mut oracle, slot, Some((owner.clone(), from, to)));
    }
    set(&mut sweep, &mut oracle, 100003, None);
    for indexed in [true, false, true, true, false] {
        sweep.select(indexed);
        assert_eq!(sweep.is_indexed(), indexed);
        assert_same(&mut sweep, &oracle);
    }
    sweep.select(true);
    forget(&mut sweep, &mut oracle, 5);
    set(&mut sweep, &mut oracle, 21, Some((second, 90, 120)));
    // Transfer while the old index still holds an unseen slot internally.
    sweep.select(false);
    assert_same(&mut sweep, &oracle);
    assert!(sweep.get(5).is_none());
    sweep.select(true);
    assert_same(&mut sweep, &oracle);
}

#[test]
fn indexed_heap_spans_keep_warm_work_and_incremental_skips() {
    let mut sweep = Sweep::new(true);
    let mut oracle = Oracle::default();
    let owner = Arc::new(5);
    // Warm slices return before deriving spans. Their ranges must survive a toggle.
    for slice in 0..4 {
        for slot in (slice * 5)..((slice + 1) * 5) {
            set(&mut sweep, &mut oracle, slot, Some((owner.clone(), u64::from(slot) * 4, u64::from(slot) * 4 + 16)));
        }
        if slice == 1 {
            sweep.select(false);
        } else if slice == 2 {
            sweep.select(true);
        }
    }
    assert_same(&mut sweep, &oracle);
    let before = actual_bounds(&sweep);
    // The caller's Looked::Same retains a range. Removing only absent slots is
    // the incremental rotation; it must not forget its other members.
    for slot in [1, 7, 13] {
        let held = oracle.slots.get(&slot).cloned();
        assert!(same_range(sweep.get(slot), &held));
    }
    assert_eq!(actual_bounds(&sweep), before);
    set(&mut sweep, &mut oracle, 1, None);
    set(&mut sweep, &mut oracle, 17, None);
    assert_same(&mut sweep, &oracle);
    sweep.clear();
    oracle.clear();
    assert_same(&mut sweep, &oracle);
    set(&mut sweep, &mut oracle, 33, Some((owner, 0, 4)));
    assert_same(&mut sweep, &oracle);
}

#[test]
fn indexed_heap_spans_mixed_histories_match_full_recomputation() {
    let owners: Vec<_> = (0..19).map(|n| Arc::new(n % 4)).collect();
    let mut sweep = Sweep::default();
    assert!(!sweep.is_indexed());
    let mut oracle = Oracle::default();
    let mut state = 0x98b7_ae23_651d_0741u64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        state
    };
    for pass in 0..192u32 {
        if pass.is_multiple_of(7) {
            sweep.select(pass.is_multiple_of(14));
        }
        if pass.is_multiple_of(47) {
            sweep.clear();
            oracle.clear();
        }
        let part = pass % HEAP_ROUND as u32;
        if pass.is_multiple_of(3) {
            forget(&mut sweep, &mut oracle, part);
        } else {
            for slot in (part..1024).step_by(HEAP_ROUND as usize) {
                if next() & 7 == 0 {
                    set(&mut sweep, &mut oracle, slot, None);
                }
            }
        }
        for _ in 0..97 {
            let slot = (next() % 1024) as u32;
            let value = if next() & 7 == 0 {
                None
            } else {
                let owner = owners[(next() as usize) % owners.len()].clone();
                let from = (next() % 128) * 16;
                let to = from + (next() % 17) * 16;
                Some((owner, from, to))
            };
            set(&mut sweep, &mut oracle, slot, value);
        }
        // Pending removals also cross a backend switch.
        if pass.is_multiple_of(11) {
            sweep.select(!sweep.is_indexed());
        }
        assert_same(&mut sweep, &oracle);
    }
}

#[test]
fn indexed_heap_spans_release_copies_after_last_observation() {
    let mut sweep = Sweep::new(true);
    let first = Arc::new(8);
    let weak = Arc::downgrade(&first);
    for slot in [3, 19, 35] {
        sweep.set(slot, Some((first.clone(), 0, 16)));
    }
    drop(first);
    sweep.set(3, None);
    sweep.set(19, None);
    assert!(weak.upgrade().is_some());
    sweep.forget_part(3, HEAP_ROUND as u32);
    assert!(sweep.get(35).is_none());
    sweep.finish();
    assert!(weak.upgrade().is_none());
    let second = Arc::new(8);
    let next_weak = Arc::downgrade(&second);
    sweep.set(51, Some((second, 40, 56)));
    sweep.select(false);
    sweep.select(true);
    assert!(next_weak.upgrade().is_some());
    sweep.clear();
    assert!(next_weak.upgrade().is_none());
}
