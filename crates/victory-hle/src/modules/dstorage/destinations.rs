//! An index of address destinations whose storage reads may still write.
//! The pager queries it while holding its own allocator lock, so walking
//! every queued read under the storage scheduler lock scales poorly.

use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Destinations {
    // Request destination lengths are u32. Within one power-of-two size
    // class, only starts at most that class's largest length away can meet
    // the queried range. Store lengths, not saturated ends: saturation would
    // hide an overlap with the final address in a usize-sized address space.
    // Repeated destinations retain their own count.
    ranges: [BTreeMap<(usize, usize), usize>; 32],
    nonempty: u32,
}

impl Destinations {
    fn key((at, len): (usize, usize)) -> Option<(usize, (usize, usize))> {
        if len == 0 {
            return None;
        }
        let class = len.ilog2() as usize;
        // All callers pass the u32 length from a storage request.
        (class < 32).then_some((class, (at, len)))
    }

    pub(super) fn add(&mut self, dest: Option<(usize, usize)>) {
        let Some((class, key)) = dest.and_then(Self::key) else {
            return;
        };
        *self.ranges[class].entry(key).or_default() += 1;
        self.nonempty |= 1 << class;
    }

    pub(super) fn remove(&mut self, dest: Option<(usize, usize)>) {
        let Some((class, key)) = dest.and_then(Self::key) else {
            return;
        };
        let range = &mut self.ranges[class];
        if let std::collections::btree_map::Entry::Occupied(mut entry) = range.entry(key) {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
                entry.remove();
            }
        }
        if range.is_empty() {
            self.nonempty &= !(1 << class);
        }
    }

    pub(super) fn meets(&self, at: usize, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        // Include the last address correctly even when at + len would wrap.
        // The query is almost always within the address space, so the normal
        // BTreeMap search still has its usual bounded upper key.
        let end = at as u128 + len as u128;
        let mut active = self.nonempty;
        while active != 0 {
            let class = active.trailing_zeros() as usize;
            active &= active - 1;
            let max_len = (1usize << (class + 1)) - 1;
            let first = at.saturating_sub(max_len - 1);
            let found = if end <= usize::MAX as u128 {
                self.ranges[class]
                    .range((first, 0)..(end as usize, 0))
                    .rev()
                    .any(|(&(start, size), _)| (at as u128) < start as u128 + size as u128)
            } else {
                self.ranges[class]
                    .range((first, 0)..)
                    .rev()
                    .any(|(&(start, size), _)| {
                        (start as u128) < end && (at as u128) < start as u128 + size as u128
                    })
            };
            if found {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(live: &[(usize, usize)], at: usize, len: usize) -> bool {
        // A zero-byte request or probe cannot overlap memory: neither has
        // a byte the worker could write.
        len != 0 && live.iter().any(|&(start, size)| size != 0 && {
            (start as u128) < at as u128 + len as u128
                && (at as u128) < start as u128 + size as u128
        })
    }

    #[test]
    fn queued_running_and_duplicate_destinations_match_a_full_scan() {
        let mut index = Destinations::default();
        let mut live = vec![
            (0x18000, 0x24000),
            (0x20000, 0x200),
            (0x20000, 0x200),
            (0x40000, 0),
            (usize::MAX - 5, u32::MAX as usize),
        ];
        for &dest in &live {
            index.add(Some(dest));
        }
        for _ in 0..=live.len() {
            for at in [
                0, 0x17fff, 0x18000, 0x20000, 0x201ff, 0x20200, 0x3bfff,
                0x3c000, 0x40000, 0x40001, usize::MAX - 5, usize::MAX - 1,
            ] {
                for len in [0, 1, 0x10000] {
                    assert_eq!(index.meets(at, len), scan(&live, at, len), "{at:#x} {len}");
                }
            }
            if !live.is_empty() {
                index.remove(Some(live.remove(0)));
            }
        }
        assert_eq!(index.nonempty, 0);
    }

    #[test]
    fn indexed_queries_equal_linear_queries_during_randomized_completions() {
        let mut state = 0x1254_ed99u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize
        };
        let mut index = Destinations::default();
        let mut live: Vec<_> = (0..500)
            .map(|_| (next() % (192 << 20), 4096 << (next() % 7)))
            .collect();
        for &dest in &live {
            index.add(Some(dest));
        }
        for i in 0usize..2048 {
            if i.is_multiple_of(4) && !live.is_empty() {
                index.remove(Some(live.remove(i % live.len())));
            }
            let at = (next() % 8192) << 16;
            let len = 65536 << (next() % 3);
            assert_eq!(index.meets(at, len), scan(&live, at, len));
        }
    }

    #[test]
    fn exact_intersections_at_the_last_possible_address() {
        let mut index = Destinations::default();
        let live = [
            (usize::MAX - 5, 6), // ends just beyond the maximum address
            (usize::MAX, 1),     // the last address itself
            (usize::MAX - 12, 2), // disjoint
        ];
        for &dest in &live { index.add(Some(dest)); }
        for at in [usize::MAX - 20, usize::MAX - 12, usize::MAX - 11, usize::MAX - 10,
                   usize::MAX - 6, usize::MAX - 5, usize::MAX - 1, usize::MAX] {
            for len in [0, 1, 2, 10, u32::MAX as usize] {
                assert_eq!(index.meets(at, len), scan(&live, at, len), "{at:#x} {len}");
            }
        }
        index.remove(Some(live[1]));
        assert!(index.meets(usize::MAX, 1), "the other read still writes the last byte");
        index.remove(Some(live[0]));
        assert!(!index.meets(usize::MAX, 1), "all reads of the last byte landed");
    }
}
