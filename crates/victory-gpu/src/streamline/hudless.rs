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
    // The closed list can execute again until its recording retires. A
    // finished copy or consumed SDK tag does not retire that writer.
    pub(super) recording: Option<(u64, usize)>,
    // Preserve a repeated recording's rejection across later submissions
    // until the same ordered present consumes it.
    pub(super) repeated: Option<usize>,
}

impl<F> Default for Use<F> {
    fn default() -> Self {
        Self { copy_fence: 0, tag: Tag::Available, recording: None, repeated: None }
    }
}

impl<F> Use<F> {
    pub(super) fn reusable(&self, host_completed: u64, completed: impl FnOnce(&F) -> u64) -> bool {
        self.recording.is_none() && self.repeated.is_none() && host_completed != u64::MAX && host_completed >= self.copy_fence && match &self.tag {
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
            Tag::Submitted { order, .. } if self.recording.is_none() && self.repeated.is_none() && host_completed != u64::MAX && host_completed >= self.copy_fence => Some((self.copy_fence, order)),
            _ => None,
        }
    }

    pub(super) fn begin(&mut self, id: u64, target: usize) {
        self.recording = Some((id, target));
        self.tag = Tag::Recording { id, target };
    }

    /// Every execution extends the write fence. A second execution is
    /// ambiguous even if the previous tag was already consumed. Preserve
    /// any SDK read receipt, and tell the caller to discard candidate tags
    /// of the same target for this present.
    pub(super) fn submitted(&mut self, id: u64, fence: u64, order: usize) -> Option<usize> {
        let (recording, target) = self.recording?;
        if recording != id { return None; }
        self.copy_fence = self.copy_fence.max(fence);
        if matches!(self.tag, Tag::Recording { id: pending, target: t } if pending == id && t == target) {
            self.tag = Tag::Submitted { target, order };
            return None;
        }
        if matches!(self.tag, Tag::Submitted { .. }) {
            self.tag = Tag::Available;
        }
        self.repeated = Some(target);
        Some(target)
    }

    pub(super) fn discard(&mut self, id: u64) {
        if self.recording.is_some_and(|(pending, _)| id == pending) {
            self.recording = None;
            if matches!(self.tag, Tag::Recording { .. }) {
                self.tag = Tag::Available;
            }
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
        slots[1].begin(2, 1);
        assert_eq!(pick(&slots, 10), None);
        assert_eq!(pick(&slots, 11), Some(0));
    }

    #[test]
    fn a_discarded_list_releases_only_its_own_recording() {
        let mut slot = Use::<u64>::default();
        slot.begin(3, 1);
        slot.discard(2);
        assert!(!slot.reusable(0, |_| unreachable!()));
        slot.discard(3);
        assert!(slot.reusable(0, |_| unreachable!()));
    }

    #[test]
    fn a_copy_fence_or_unproven_present_prevents_resize_or_reuse() {
        let mut slot = Use::<u64> { copy_fence: 21, ..Default::default() };
        assert!(!slot.reusable(20, |_| unreachable!()));
        assert!(slot.reusable(21, |_| unreachable!()));
        slot.tag = Tag::Presenting;
        assert!(!slot.reusable(22, |_| unreachable!()));
        assert_eq!(slot.unused_copy(22), None);
    }

    #[test]
    fn an_untagged_copy_can_be_reclaimed_only_after_its_write() {
        let slot = Use::<u64> { copy_fence: 21, tag: Tag::Submitted { target: 1, order: 2 }, ..Default::default() };
        assert_eq!(slot.unused_copy(20), None);
        assert_eq!(slot.unused_copy(21), Some((21, 2)));
        assert_eq!(slot.unused_copy(u64::MAX), None);
    }

    #[test]
    fn an_executable_recording_pins_the_slot_after_its_first_write_and_tag() {
        let mut slot = Use::<u64>::default();
        slot.begin(3, 10);
        assert_eq!(slot.submitted(3, 5, 0), None);
        assert_eq!(slot.unused_copy(5), None);
        slot.tag = Tag::Reading(7, 9);
        assert!(!slot.reusable(5, |_| 9));
        assert_eq!(slot.submitted(3, 8, 0), Some(10));
        assert!(matches!(slot.tag, Tag::Reading(7, 9)));
        slot.discard(3);
        assert!(!slot.reusable(8, |_| 9));
        assert_eq!(slot.repeated.take(), Some(10));
        assert!(!slot.reusable(7, |_| 9));
        assert!(!slot.reusable(8, |_| 8));
        assert!(slot.reusable(8, |_| 9));
    }

    #[test]
    fn repeated_before_present_invalidates_the_candidate_without_releasing_the_writer() {
        let mut slot = Use::<u64>::default();
        slot.begin(3, 10);
        assert_eq!(slot.submitted(3, 5, 0), None);
        assert_eq!(slot.submitted(3, 5, 1), Some(10));
        assert!(matches!(slot.tag, Tag::Available));
        assert!(!slot.reusable(5, |_| unreachable!()));
        slot.discard(3);
        assert!(!slot.reusable(5, |_| unreachable!()));
        assert_eq!(slot.repeated.take(), Some(10));
        assert!(slot.reusable(5, |_| unreachable!()));
    }
}
