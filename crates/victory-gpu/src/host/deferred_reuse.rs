//! Recycle only empty, bounded, non-owning bookkeeping storage at list reset.
//! All commands and resource owners follow the original Deferred destructor.
use super::Deferred;

const MAX_MAP: usize = 112;
const MAX_VEC: usize = 128;

pub(super) fn enabled() -> bool {
    crate::toggled_off!("VICTORY_DEFERRED_REUSE")
}

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
#[cfg(feature = "diagnostics")]
static RESETS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static BUFFERS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static SLOTS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(super) fn report() {
    let resets = RESETS.swap(0, Relaxed);
    let buffers = BUFFERS.swap(0, Relaxed);
    let slots = SLOTS.swap(0, Relaxed);
    if resets != 0 || buffers != 0 {
        tracing::debug!(resets, buffers, slots,
            "deferred reset: retained empty bookkeeping capacities (not measured allocations saved or committed bytes)");
    }
}

impl Deferred {
    /// Called at exactly the former whole-Deferred reset site, under the same
    /// lock, after the recording's last use. Only numeric keys/ranges survive
    /// as *empty storage*. Do not transfer any owner-bearing field, a step,
    /// a summary, a generation, or a flag. The old Deferred is still dropped
    /// as before, including its ordered upload/COM release policy.
    pub(super) fn reset_with_storage(&mut self, reuse: bool) {
        if !reuse {
            *self = Self::default();
            return;
        }

        let mut next = Self::default();
        #[cfg(feature = "diagnostics")]
        let mut retained = (0u64, 0u64);
        macro_rules! empty_storage {
            ($field:ident, $cap:expr) => {
                if self.$field.capacity() != 0 && self.$field.capacity() <= $cap {
                    self.$field.clear();
                    // Hash tables may recover capacity after clearing deleted
                    // buckets. Check again before moving their allocation.
                    if self.$field.capacity() <= $cap {
                        #[cfg(feature = "diagnostics")]
                        {
                            retained.0 += 1;
                            retained.1 += self.$field.capacity() as u64;
                        }
                        next.$field = std::mem::take(&mut self.$field);
                    }
                }
            };
        }
        empty_storage!(kept_ids, MAX_MAP);
        empty_storage!(bound, MAX_MAP);
        empty_storage!(refreshed, MAX_MAP);
        empty_storage!(gpu_written, MAX_MAP);
        empty_storage!(filled, MAX_MAP);
        empty_storage!(textures, MAX_MAP);
        empty_storage!(written, MAX_VEC);
        empty_storage!(inplace, MAX_VEC);
        empty_storage!(forward, MAX_VEC);

        *self = next;
        #[cfg(feature = "diagnostics")]
        {
            RESETS.fetch_add(1, Relaxed);
            BUFFERS.fetch_add(retained.0, Relaxed);
            SLOTS.fetch_add(retained.1, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use crate::host::Step;

    struct Dropped(Arc<AtomicUsize>);
    impl Drop for Dropped {
        fn drop(&mut self) { self.0.fetch_add(1, Ordering::Relaxed); }
    }

    #[test]
    fn reset_reuses_only_empty_storage_and_releases_old_owners() {
        let mut d = Deferred::default();
        let key = (1, 0x1000, 16);
        d.kept_ids.insert(1);
        d.bound.insert(2);
        d.refreshed.insert(key);
        d.gpu_written.insert(key);
        d.filled.insert((key.1, key.2), 0x5000);
        d.textures.insert(3);
        d.written.push((key.1, key.1 + key.2));
        d.inplace.push((key.1, key.1 + key.2));
        d.forward.push((key.1, key.1 + key.2, 0x2000));
        d.inplace_hazard = true;
        d.rt_read = true;
        d.rt_write = true;
        d.copies.push(Step::Copy(0x1000, 0x2000, 16));
        d.copies.merge_floor = 1;
        let dropped = Arc::new(AtomicUsize::new(0));
        d.held.push(Box::new(Dropped(dropped.clone())));

        let caps = [d.kept_ids.capacity(), d.bound.capacity(), d.refreshed.capacity(),
            d.gpu_written.capacity(), d.filled.capacity(), d.textures.capacity(),
            d.written.capacity(), d.inplace.capacity(), d.forward.capacity()];
        let written_ptr = d.written.as_ptr();
        d.reset_with_storage(true);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        assert!(d.held.is_empty() && d.copies.is_empty() && d.summary.is_none());
        assert_eq!((d.copies.epoch, d.copies.merge_floor), (0, 0));
        assert!(!d.inplace_hazard && !d.rt_read && !d.rt_write);
        assert!(d.kept_ids.is_empty() && d.bound.is_empty() && d.refreshed.is_empty());
        assert!(d.gpu_written.is_empty() && d.filled.is_empty() && d.textures.is_empty());
        assert!(d.written.is_empty() && d.inplace.is_empty() && d.forward.is_empty());
        assert_eq!([d.kept_ids.capacity(), d.bound.capacity(), d.refreshed.capacity(),
            d.gpu_written.capacity(), d.filled.capacity(), d.textures.capacity(),
            d.written.capacity(), d.inplace.capacity(), d.forward.capacity()], caps);
        assert_eq!(d.written.as_ptr(), written_ptr);

        // Even exact repeated numeric IDs/ranges in the next recording are
        // first occurrences, including after a title-memory write.
        assert!(d.kept_ids.insert(1));
        assert!(d.bound.insert(2));
        assert!(d.refreshed.insert(key));
        assert!(d.gpu_written.insert(key));
        assert_eq!(d.filled.insert((key.1, key.2), 0x6000), None);
        assert!(d.textures.insert(3));
        d.title_written(key.1, key.1 + key.2);
        assert!(d.refreshed.insert(key));
        assert!(d.gpu_written.insert(key));
        assert!(d.filled.is_empty());
        d.reset_with_storage(true);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn reset_never_carries_rt_upload_addresses_into_another_recording() {
        let mut d = Deferred::default();
        for reuse in [true, false] {
            d.rt_live_upload = Some((std::sync::Weak::new(), (256, 512)));
            d.reset_with_storage(reuse);
            assert!(d.rt_live_upload.is_none());
        }
    }

    #[test]
    fn reset_discards_large_storage_and_disabled_or_pressured_storage() {
        let mut d = Deferred::default();
        d.refreshed.reserve(MAX_MAP + 1);
        d.written.reserve(MAX_VEC + 1);
        d.bound.insert(9);
        assert!(d.refreshed.capacity() > MAX_MAP);
        assert!(d.written.capacity() > MAX_VEC);
        d.reset_with_storage(true);
        assert_eq!(d.refreshed.capacity(), 0);
        assert_eq!(d.written.capacity(), 0);
        assert!(d.bound.capacity() > 0 && d.bound.is_empty());
        d.reset_with_storage(false);
        assert_eq!(d.bound.capacity(), 0);
    }
}
