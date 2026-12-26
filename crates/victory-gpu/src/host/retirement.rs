//! The retirement queue. Only explicit resource references may overtake a
//! blocked entry. Arbitrary destructors keep their original FIFO eligibility
//! and order; neither the submission stamp nor its burial threshold changes.

use std::collections::{BTreeMap, VecDeque};

/// `VICTORY_RETIRE_FENCE_KEYED=1` (off, fixed for the process): release
/// resource-only retirements by their own completed fence, even when a
/// recording thread delivered an older batch behind a newer one. The
/// ordinary queue and its drop order are unchanged when disabled.
pub(super) enum Queue<T> {
    Fifo(VecDeque<(u64, T)>),
    Keyed(Keyed<T>),
}

pub(super) struct Keyed<T> {
    next: u64,
    resources: BTreeMap<u64, Vec<(u64, T)>>,
    // Original fence, FIFO gate, insertion order, object.
    generic: VecDeque<(u64, u64, u64, T)>,
    pending: u64,
    peak: u64,
    released: u64,
    bypassed: u64,
}

impl<T> Queue<T> {
    pub(super) fn new(keyed: bool) -> Self {
        if keyed {
            Self::Keyed(Keyed {
                next: 0,
                resources: BTreeMap::new(),
                generic: VecDeque::new(),
                pending: 0,
                peak: 0,
                released: 0,
                bypassed: 0,
            })
        } else {
            Self::Fifo(VecDeque::new())
        }
    }

    pub(super) fn push(&mut self, at: u64, object: T, resource: bool) {
        match self {
            Self::Fifo(q) => q.push_back((at, object)),
            Self::Keyed(q) => {
                let order = q.next;
                q.next += 1;
                if resource {
                    q.resources.entry(at).or_default().push((order, object));
                    q.pending += 1;
                    q.peak = q.peak.max(q.pending);
                } else {
                    // In the old queue an earlier resource with a higher
                    // fence blocked this destructor even if its own fence
                    // was done. Retain that gate as well as generic FIFO.
                    let gate = q.resources.last_key_value().map_or(at, |(&key, _)| at.max(key));
                    q.generic.push_back((at, gate, order, object));
                }
            }
        }
    }

    pub(super) fn extend_resources(&mut self, entries: impl Iterator<Item = (u64, T)>) {
        if let Self::Fifo(q) = self {
            q.extend(entries);
        } else {
            for (at, object) in entries {
                self.push(at, object, true);
            }
        }
    }

    /// `finished` is already adjusted by the caller's unchanged bury lag.
    pub(super) fn take(&mut self, finished: u64) -> Vec<(u64, T)> {
        match self {
            Self::Fifo(q) => {
                let n = q.iter().take_while(|(at, _)| *at <= finished).count();
                q.drain(..n).collect()
            }
            Self::Keyed(q) => q.take(finished),
        }
    }

    /// Objects let go and not dropped yet.
    pub(super) fn waiting(&self) -> u64 {
        match self {
            Self::Fifo(q) => q.len() as u64,
            Self::Keyed(q) => q.pending + q.generic.len() as u64,
        }
    }

    fn snapshot(&self) -> Option<(u64, u64, usize, u64, u64)> {
        let Self::Keyed(q) = self else { return None };
        Some((q.pending, q.peak, q.generic.len(), q.released, q.bypassed))
    }
}

pub(super) fn report() {
    let Some((pending, peak, generic, eligible, bypassed)) = super::RETIRED.try_lock().ok().and_then(|q| q.snapshot()) else { return };
    // Do not hold the retirement lock across a logging call.
    tracing::debug!(
        pending_resources = pending,
        peak_resources = peak,
        pending_generic = generic,
        eligible_resources = eligible,
        bypassed_resources = bypassed,
        "fence-keyed retirement: resource references dequeued, not unique resources or reclaimed bytes"
    );
}

impl<T> Keyed<T> {
    fn take(&mut self, finished: u64) -> Vec<(u64, T)> {
        let mut ready = Vec::new();
        while self.resources.first_key_value().is_some_and(|(&at, _)| at <= finished) {
            let (at, entries) = self.resources.pop_first().expect("first key exists");
            self.pending -= entries.len() as u64;
            self.released += entries.len() as u64;
            ready.extend(entries.into_iter().map(|(order, object)| (order, at, object)));
        }
        // Earliest entry that the old FIFO could not have passed. All
        // ready resources inserted later than it actually overtake a gate.
        if !ready.is_empty() {
            let blocked = self.resources.values().filter_map(|v| v.first().map(|e| e.0)).min()
                .into_iter().chain(self.generic.iter().find(|e| e.1 > finished).map(|e| e.2)).min();
            if let Some(blocked) = blocked {
                self.bypassed += ready.iter().filter(|e| e.0 > blocked).count() as u64;
            }
        }
        let n = self.generic.iter().take_while(|e| e.1 <= finished).count();
        if n != 0 {
            ready.extend(self.generic.drain(..n).map(|(at, _, order, object)| (order, at, object)));
            // Keep the old relative drop order for every eligible generic
            // destructor and the ready resources alongside it. Resources
            // alone need no insertion-order sort.
            ready.sort_unstable_by_key(|e| e.0);
        }
        ready.into_iter().map(|(_, at, object)| (at, object)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Queue;

    #[test]
    fn older_resource_batch_can_pass_newer_fence_but_generic_cannot() {
        let mut queue = Queue::new(true);
        queue.push(40, "resource-new", true);
        queue.push(10, "generic-first", false);
        queue.push(12, "resource-old", true);
        queue.push(11, "generic-second", false);
        queue.push(13, "resource-old-2", true);
        assert!(queue.take(11).is_empty());
        assert_eq!(queue.take(12), vec![(12, "resource-old")]);
        assert_eq!(queue.take(39), vec![(13, "resource-old-2")]);
        assert_eq!(queue.take(40), vec![(40, "resource-new"), (10, "generic-first"), (11, "generic-second")]);
        assert!(queue.take(u64::MAX).is_empty());
        let Queue::Keyed(q) = queue else { panic!("keyed queue") };
        assert_eq!((q.pending, q.peak, q.released, q.bypassed), (0, 3, 3, 2));
    }

    #[test]
    fn generic_order_and_eligibility_match_original_fifo() {
        let mut fifo = Queue::new(false);
        let mut keyed = Queue::new(true);
        for (at, id, resource) in [(30, 0, false), (5, 1, true), (7, 2, false), (40, 3, true), (9, 4, false), (11, 5, true)] {
            fifo.push(at, id, resource);
            keyed.push(at, id, resource);
        }
        for finished in [0, 5, 7, 11, 29, 30, 39, 40, u64::MAX] {
            let old: Vec<_> = fifo.take(finished).into_iter().filter(|e| [0, 2, 4].contains(&e.1)).collect();
            let new: Vec<_> = keyed.take(finished).into_iter().filter(|e| [0, 2, 4].contains(&e.1)).collect();
            assert_eq!(old, new, "threshold {finished}");
        }
    }

    #[test]
    fn late_enqueues_do_not_inherit_already_consumed_resource_gate() {
        let mut queue = Queue::new(true);
        queue.push(100, 1, true);
        assert_eq!(queue.take(100), vec![(100, 1)]);
        queue.push(20, 2, false);
        queue.push(20, 3, true);
        assert!(queue.take(19).is_empty());
        assert_eq!(queue.take(20), vec![(20, 2), (20, 3)]);
    }

    #[test]
    fn randomized_arrivals_preserve_generic_fifo_and_resource_boundary() {
        for seed in 1u64..=32 {
            let mut rng = seed;
            let mut random = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng
            };
            let mut old = Queue::new(false);
            let mut new = Queue::new(true);
            let mut seen = std::collections::HashSet::new();
            let mut next = 0;
            for finished in (0..=256).chain(std::iter::once(u64::MAX)) {
                if finished != u64::MAX {
                    for _ in 0..random() % 8 {
                        let at = finished.saturating_sub(30) + random() % 80;
                        let resource = random() % 4 != 0;
                        let item = (next, resource);
                        next += 1;
                        old.push(at, item, resource);
                        new.push(at, item, resource);
                    }
                }
                let legacy: Vec<_> = old.take(finished).into_iter().filter(|e| !e.1.1).collect();
                let ready = new.take(finished);
                for &(at, (id, _)) in &ready {
                    assert!(at <= finished);
                    assert!(seen.insert(id));
                }
                let generic: Vec<_> = ready.into_iter().filter(|e| !e.1.1).collect();
                assert_eq!(legacy, generic, "seed {seed}, boundary {finished}");
            }
            assert_eq!(seen.len(), next);
        }
    }
}
