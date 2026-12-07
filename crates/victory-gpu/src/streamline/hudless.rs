//! Lifetime of each of the two copies of the colour without the interface.

#[derive(Default)]
pub(super) enum Tag<F> {
    #[default]
    Available,
    Recording { id: u64, target: usize },
    Submitted { target: usize, order: usize },
    // A tag may reach Streamline until a successful Present and SDK fence
    // query give us proof of its last use. Without proof, keep the slot busy.
    Presenting,
    Reading(F, u64),
}

pub(super) struct Use<F> {
    pub(super) copy_fence: u64,
    pub(super) tag: Tag<F>,
}

impl<F> Default for Use<F> {
    fn default() -> Self {
        Self { copy_fence: 0, tag: Tag::Available }
    }
}

impl<F> Use<F> {
    pub(super) fn reusable(&self, host_completed: u64, completed: impl FnOnce(&F) -> u64) -> bool {
        host_completed != u64::MAX && host_completed >= self.copy_fence && match &self.tag {
            Tag::Available => true,
            Tag::Reading(fence, value) => {
                let done = completed(fence);
                done != u64::MAX && done >= *value
            }
            _ => false,
        }
    }

    // An untagged submission whose source was never presented must not
    // occupy a slot forever; it only holds the slot until the copy ends.
    pub(super) fn unused_copy(&self, host_completed: u64) -> Option<(u64, usize)> {
        match self.tag {
            Tag::Submitted { order, .. } if host_completed != u64::MAX && host_completed >= self.copy_fence => Some((self.copy_fence, order)),
            _ => None,
        }
    }

    pub(super) fn discard(&mut self, id: u64) {
        if matches!(self.tag, Tag::Recording { id: pending, .. } if id == pending) {
            self.tag = Tag::Available;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_fence_and_exhaustion_skip_instead_of_overwriting() {
        let mut slots = [Use::default(), Use::default()];
        slots[0].tag = Tag::Reading(7, 11);
        slots[0].copy_fence = 4;
        let pick = |slots: &[Use<u64>], completed| slots.iter().position(|s| s.reusable(4, |f| {
            assert_eq!(*f, 7);
            completed
        }));
        assert_eq!(pick(&slots, 10), Some(1));
        slots[1].tag = Tag::Recording { id: 2, target: 1 };
        assert_eq!(pick(&slots, 10), None);
        assert_eq!(pick(&slots, 11), Some(0));
    }

    #[test]
    fn a_discarded_list_releases_only_its_own_recording() {
        let mut slot = Use::<u64> { copy_fence: 0, tag: Tag::Recording { id: 3, target: 1 } };
        slot.discard(2);
        assert!(!slot.reusable(0, |_| unreachable!()));
        slot.discard(3);
        assert!(slot.reusable(0, |_| unreachable!()));
    }

    #[test]
    fn a_copy_fence_or_unproven_present_prevents_resize_or_reuse() {
        let mut slot = Use::<u64> { copy_fence: 21, tag: Tag::Available };
        assert!(!slot.reusable(20, |_| unreachable!()));
        assert!(slot.reusable(21, |_| unreachable!()));
        slot.tag = Tag::Presenting;
        assert!(!slot.reusable(22, |_| unreachable!()));
        assert_eq!(slot.unused_copy(22), None);
    }

    #[test]
    fn an_untagged_copy_can_be_reclaimed_only_after_its_write() {
        let slot = Use::<u64> { copy_fence: 21, tag: Tag::Submitted { target: 1, order: 2 } };
        assert_eq!(slot.unused_copy(20), None);
        assert_eq!(slot.unused_copy(21), Some((21, 2)));
        assert_eq!(slot.unused_copy(u64::MAX), None);
    }
}
