//! A failed budget allocation belongs to one recording, not the list's lifetime.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct RetryBudget<T> {
    value: OnceLock<T>,
    failed: AtomicBool,
}

impl<T> Default for RetryBudget<T> {
    fn default() -> Self {
        Self { value: OnceLock::new(), failed: AtomicBool::new(false) }
    }
}

impl<T> RetryBudget<T> {
    pub(super) fn get(&self) -> Option<&T> {
        self.value.get()
    }

    /// Only the list's recording thread allocates its budget. Once a recording
    /// fails, don't repeat the driver call at every indirect execution.
    pub(super) fn get_or_make(&self, make: impl FnOnce() -> Option<T>) -> Option<&T> {
        if let Some(value) = self.get() {
            return Some(value);
        }
        if self.failed.load(Ordering::Relaxed) {
            return None;
        }
        match make() {
            Some(value) => Some(self.value.get_or_init(|| value)),
            None => {
                self.failed.store(true, Ordering::Relaxed);
                None
            }
        }
    }

    /// The value, taken out of a list that ends.
    pub(super) fn take(&mut self) -> Option<T> {
        self.value.take()
    }

    /// The old recording has finished or never ran; a new one may try again.
    /// A successful allocation stays with the list, as before.
    pub(super) fn reset(&self) {
        self.failed.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_recording_retries_only_after_reset() {
        let budget = RetryBudget::<u64>::default();
        assert_eq!(budget.get_or_make(|| None), None);
        for _ in 0..8 {
            assert_eq!(budget.get_or_make(|| panic!("repeated failed allocation")), None);
        }
        budget.reset();
        assert_eq!(budget.get_or_make(|| Some(42)), Some(&42));
        budget.reset();
        assert_eq!(budget.get_or_make(|| panic!("discarded successful allocation")), Some(&42));
    }

    #[test]
    fn host_list_recovers_a_failed_budget_after_reset() {
        let Some(host) = super::super::host() else { return };
        let list = host.new_list().unwrap();
        assert!(list.budget.get_or_make(|| None).is_none());
        assert!(list.budget().is_none());
        list.reset();
        let address = list.budget().expect("budget allocation after reset");
        assert_ne!(address, 0);
        assert_eq!(list.budget(), Some(address));
        list.reset();
        assert_eq!(list.budget(), Some(address));
    }
}
