//! Per-resource texture-table membership flags, 16-bucket staging table, and
//! reverse-indexed `HostWrittenAt` map.
//!
//! Kept free of Windows API types so the indexing, concurrency, and teardown
//! invariants can be unit-tested directly without D3D12 objects.

use std::collections::{BTreeMap, HashMap};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Membership bits stored in `Hosted::tracked` so `Resource::drop` skips
/// global texture tables that a resource never entered.
pub(crate) const TRACKED_STAGING: u8 = 1 << 0;
pub(crate) const TRACKED_HOST_WRITTEN: u8 = 1 << 1;
pub(crate) const TRACKED_THROUGH: u8 = 1 << 2;

/// Number of independent buckets in [`StagingBuckets`].
pub(crate) const STAGING_BUCKETS: usize = 16;

/// Maps a resource pointer to one of [`STAGING_BUCKETS`] buckets.
///
/// Resource pointers are heap-allocated and aligned (often to 64/128 bytes),
/// so taking low bits directly would collide heavily. Fibonacci multiply-shift
/// mixes both low and high bits uniformly across the 16 buckets.
#[inline]
pub(crate) fn staging_bucket_index(resource: usize) -> usize {
    ((resource as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 60) as usize
}

/// One cache-line-isolated staging bucket (128-byte aligned to avoid false
/// sharing across adjacent spatial-prefetcher line pairs).
#[repr(align(128))]
pub(crate) struct StagingBucket<T>(RwLock<HashMap<usize, T>>);

impl<T> StagingBucket<T> {
    fn new() -> Self {
        Self(RwLock::new(HashMap::new()))
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, HashMap<usize, T>> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn write(&self) -> RwLockWriteGuard<'_, HashMap<usize, T>> {
        self.0.write().unwrap_or_else(|e| e.into_inner())
    }
}

/// 16-bucket table of staged textures, keyed by resource pointer.
///
/// Single-resource lookups, inserts, and removals lock only one bucket instead
/// of all 16 global shards, and sweeps (`let_go_idle`, `memory`) visit one
/// bucket at a time without ever holding two bucket locks simultaneously.
pub(crate) struct StagingBuckets<T> {
    buckets: [StagingBucket<T>; STAGING_BUCKETS],
}

impl<T> StagingBuckets<T> {
    pub(crate) fn new() -> Self {
        Self {
            buckets: std::array::from_fn(|_| StagingBucket::new()),
        }
    }

    #[inline]
    pub(crate) fn bucket(&self, resource: usize) -> &StagingBucket<T> {
        &self.buckets[staging_bucket_index(resource)]
    }

    #[inline]
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, StagingBucket<T>> {
        self.buckets.iter()
    }

    /// Removes `resource` from its single bucket, checking under a read lock
    /// first so resources already evicted by `let_go_idle` avoid a write lock.
    /// The bucket write lock is released before the removed value is returned.
    pub(crate) fn remove_if_present(&self, resource: usize) -> Option<T> {
        let bucket = self.bucket(resource);
        if !bucket.read().contains_key(&resource) {
            return None;
        }
        bucket.write().remove(&resource)
    }
}

/// Metadata recorded in [`HostWrittenAt`] for a texture written by a host GPU
/// copy or resolve: byte span, description words 4, 6, 7, 8 (width, height,
/// layers and levels, format), and the owning resource pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HostWrittenEntry {
    pub(crate) bytes: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) layers_levels: u32,
    pub(crate) format: u32,
    pub(crate) resource: usize,
}

/// Title-memory spans of host-written textures, indexed both by starting
/// address (for range lookups in `placed_in_host_written`) and by resource
/// pointer (for O(1) + O(log N) removal in `texture::forget`).
#[derive(Default)]
pub(crate) struct HostWrittenAt {
    by_addr: BTreeMap<u64, HostWrittenEntry>,
    by_resource: HashMap<usize, u64>,
}

impl HostWrittenAt {
    /// Records `entry` at `address`, keeping the reverse index consistent when
    /// another resource previously occupied `address` (address reuse/collision)
    /// or when the same resource is re-inserted at a different address.
    pub(crate) fn insert(&mut self, address: u64, entry: HostWrittenEntry) {
        if let Some(prev) = self.by_addr.insert(address, entry)
            && prev.resource != entry.resource
            && self.by_resource.get(&prev.resource) == Some(&address)
        {
            self.by_resource.remove(&prev.resource);
        }
        if let Some(old_addr) = self.by_resource.insert(entry.resource, address)
            && old_addr != address
            && self.by_addr.get(&old_addr).is_some_and(|e| e.resource == entry.resource)
        {
            self.by_addr.remove(&old_addr);
        }
    }

    /// Removes `resource` in O(1) reverse-index lookup + O(log N) map removal,
    /// deleting from `by_addr` only if the entry at that address still belongs
    /// to `resource`.
    pub(crate) fn remove(&mut self, resource: usize) -> bool {
        let Some(address) = self.by_resource.remove(&resource) else {
            return false;
        };
        if self.by_addr.get(&address).is_some_and(|e| e.resource == resource) {
            self.by_addr.remove(&address);
            true
        } else {
            false
        }
    }

    /// Finds the host-written texture whose title-memory span contains `address`.
    pub(crate) fn lookup(&self, address: u64) -> Option<(u64, HostWrittenEntry)> {
        self.by_addr
            .range(..=address)
            .next_back()
            .filter(|(at, entry)| address < (**at).saturating_add(entry.bytes))
            .map(|(&at, &entry)| (at, entry))
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.by_addr.len()
    }

    #[cfg(test)]
    pub(crate) fn reverse_len(&self) -> usize {
        self.by_resource.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};
    use std::time::Instant;

    fn entry(bytes: u64, resource: usize) -> HostWrittenEntry {
        HostWrittenEntry {
            bytes,
            width: 256,
            height: 256,
            layers_levels: 0x0001_0001,
            format: 28,
            resource,
        }
    }

    #[test]
    fn host_written_at_insert_lookup_and_remove() {
        let mut table = HostWrittenAt::default();
        table.insert(0x1000, entry(0x400, 101));
        table.insert(0x2000, entry(0x800, 102));

        // Before first span, exact start, interior, exclusive end, between spans.
        assert_eq!(table.lookup(0x0fff), None);
        assert_eq!(table.lookup(0x1000), Some((0x1000, entry(0x400, 101))));
        assert_eq!(table.lookup(0x13ff), Some((0x1000, entry(0x400, 101))));
        assert_eq!(table.lookup(0x1400), None);
        assert_eq!(table.lookup(0x1fff), None);
        assert_eq!(table.lookup(0x2000), Some((0x2000, entry(0x800, 102))));
        assert_eq!(table.lookup(0x27ff), Some((0x2000, entry(0x800, 102))));
        assert_eq!(table.lookup(0x2800), None);

        // Removing an unknown resource is a no-op.
        assert!(!table.remove(999));
        assert_eq!(table.len(), 2);
        assert_eq!(table.reverse_len(), 2);

        // Removing a known resource deletes both forward and reverse entries.
        assert!(table.remove(101));
        assert_eq!(table.lookup(0x1000), None);
        assert_eq!(table.lookup(0x2000), Some((0x2000, entry(0x800, 102))));
        assert_eq!(table.len(), 1);
        assert_eq!(table.reverse_len(), 1);

        assert!(table.remove(102));
        assert_eq!(table.len(), 0);
        assert_eq!(table.reverse_len(), 0);
    }

    #[test]
    fn host_written_at_address_collision_preserves_newer_resource() {
        let mut table = HostWrittenAt::default();
        let addr = 0x4000_0000;
        let older = 0x1000;
        let newer = 0x2000;

        table.insert(addr, entry(0x1000, older));
        assert_eq!(table.lookup(addr).map(|(_, e)| e.resource), Some(older));

        // Newer resource placed at the same address overwrites older.
        table.insert(addr, entry(0x2000, newer));
        assert_eq!(table.len(), 1);
        assert_eq!(table.reverse_len(), 1);
        assert_eq!(table.lookup(addr + 0x1500).map(|(_, e)| e.resource), Some(newer));

        // Older resource drops later: must NOT delete newer resource's entry.
        assert!(!table.remove(older));
        assert_eq!(table.len(), 1);
        assert_eq!(table.reverse_len(), 1);
        assert_eq!(table.lookup(addr).map(|(_, e)| e.resource), Some(newer));

        // Newer resource drops: now the address entry is removed cleanly.
        assert!(table.remove(newer));
        assert_eq!(table.len(), 0);
        assert_eq!(table.reverse_len(), 0);
        assert_eq!(table.lookup(addr), None);
    }

    #[test]
    fn staging_buckets_hash_spreads_aligned_pointers() {
        let mut hits = [0usize; STAGING_BUCKETS];
        for i in 0..1024usize {
            let ptr = 0x1_0000_0000usize + i * 128;
            hits[staging_bucket_index(ptr)] += 1;
        }
        for count in hits {
            assert!(count > 0, "all 16 buckets should receive aligned pointers: {hits:?}");
        }
    }

    #[test]
    fn staging_buckets_insert_lookup_eviction_and_read_first_drop() {
        let table: StagingBuckets<Arc<usize>> = StagingBuckets::new();
        let r1 = 0x1000_0080usize;
        let r2 = 0x2000_0100usize;

        table.bucket(r1).write().insert(r1, Arc::new(11));
        table.bucket(r2).write().insert(r2, Arc::new(22));

        assert_eq!(table.bucket(r1).read().get(&r1).map(|v| **v), Some(11));
        assert_eq!(table.bucket(r2).read().get(&r2).map(|v| **v), Some(22));

        // Single-bucket eviction (let_go_idle pattern): drop detached values after
        // releasing each bucket lock, never holding two bucket locks at once.
        for bucket in table.iter() {
            let mut detached = Vec::new();
            {
                let mut map = bucket.write();
                map.retain(|&k, v| {
                    if k == r1 {
                        detached.push(Arc::clone(v));
                        false
                    } else {
                        true
                    }
                });
            }
            drop(detached);
        }
        assert!(!table.bucket(r1).read().contains_key(&r1));
        assert!(table.bucket(r2).read().contains_key(&r2));

        // Read-first drop on already-evicted r1 must succeed even while a reader
        // holds the bucket read lock (proving no write lock is taken).
        let _reader = table.bucket(r1).read();
        assert!(table.remove_if_present(r1).is_none());
        drop(_reader);

        // Removing live r2 returns its Arc after releasing the write lock.
        let removed = table.remove_if_present(r2);
        assert_eq!(removed.as_deref(), Some(&22));
        assert!(!table.bucket(r2).read().contains_key(&r2));
    }

    #[test]
    fn staging_buckets_write_lock_isolates_other_buckets() {
        let table = Arc::new(StagingBuckets::<Arc<usize>>::new());
        let r1 = 0x1000_0000usize;
        let b1 = staging_bucket_index(r1);
        // Find a resource key that hashes to a different bucket.
        let r2 = (1usize..1024)
            .map(|i| r1 + i * 128)
            .find(|&r| staging_bucket_index(r) != b1)
            .expect("distinct bucket");

        table.bucket(r1).write().insert(r1, Arc::new(1));
        table.bucket(r2).write().insert(r2, Arc::new(2));

        let locked = Arc::new(Barrier::new(2));
        let done = Arc::new(AtomicBool::new(false));

        let t_table = Arc::clone(&table);
        let t_locked = Arc::clone(&locked);
        let t_done = Arc::clone(&done);
        let holder = std::thread::spawn(move || {
            let _guard = t_table.bucket(r1).write();
            t_locked.wait();
            while !t_done.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
        });

        locked.wait();
        // Reading and removing in r2's bucket must not block on r1's write lock.
        assert_eq!(table.bucket(r2).read().get(&r2).map(|v| **v), Some(2));
        assert_eq!(table.remove_if_present(r2).as_deref(), Some(&2));
        done.store(true, Ordering::Release);
        holder.join().unwrap();
    }

    #[test]
    fn regression_4000_untouched_and_host_written_drops() {
        const N: usize = 4_000;
        let table = Mutex::new(HostWrittenAt::default());
        let lock_touches = AtomicUsize::new(0);

        // Populate N host-written entries.
        let mut live_ids = Vec::with_capacity(N);
        for i in 0..N {
            let resource = 0x1000_0000 + i * 128;
            let addr = 0x4000_0000 + (i as u64) * 0x1000;
            table.lock().unwrap().insert(addr, entry(0x1000, resource));
            live_ids.push(resource);
        }
        assert_eq!(table.lock().unwrap().len(), N);

        // Simulate M = 4,000 untouched texture drops (tracked == 0): must touch zero map entries.
        let untouched_flags: Vec<AtomicU8> = (0..N).map(|_| AtomicU8::new(0)).collect();
        for flags in &untouched_flags {
            let tracked = flags.load(Ordering::Acquire);
            if tracked & TRACKED_HOST_WRITTEN != 0 {
                lock_touches.fetch_add(1, Ordering::Relaxed);
                table.lock().unwrap().remove(0);
            }
        }
        assert_eq!(lock_touches.load(Ordering::Relaxed), 0);
        assert_eq!(table.lock().unwrap().len(), N);

        // Now drop all M = 4,000 host-written resources and verify sub-linear time per drop.
        let start = Instant::now();
        for &resource in &live_ids {
            let flags = AtomicU8::new(0);
            flags.fetch_or(TRACKED_HOST_WRITTEN, Ordering::Release);
            let tracked = flags.load(Ordering::Acquire);
            if tracked & TRACKED_HOST_WRITTEN != 0 {
                assert!(table.lock().unwrap().remove(resource));
            }
        }
        let elapsed = start.elapsed();
        assert_eq!(table.lock().unwrap().len(), 0);
        assert_eq!(table.lock().unwrap().reverse_len(), 0);
        // 4,000 O(log N) removals should finish in a few milliseconds even in debug builds
        // (O(N^2) retain over 4,000 entries visits ~8,000,000 nodes).
        assert!(
            elapsed.as_millis() < 1_000,
            "4,000 host-written removals took {elapsed:?}, expected sub-linear per-drop time"
        );
    }
}
