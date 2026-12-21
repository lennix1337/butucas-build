//! A read-write lock many threads read at once and few write.
//!
//! Taking the standard one to read writes its one word, so the list threads
//! (six of them, the same five locks for every descriptor and buffer of every
//! draw) passed that cache line from core to core: 7 % of their CPU was the
//! lock of the view table alone (profile p2-1129-1404). Here a reader takes
//! the lock of its own thread's shard, and a writer takes all of them, in
//! order. With `VICTORY_LOCK_SHARDS` off (the default; live with
//! `VICTORY_AB`) every reader takes the first shard, as with one lock.
//!
//! A drop-in for `std::sync::RwLock` as it is used here; never poisoned (a
//! panicking holder leaves the value as it was, as callers took it anyway).

use std::cell::{Cell, UnsafeCell};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LockResult, RwLockReadGuard, RwLockWriteGuard, TryLockError, TryLockResult};

const SHARDS: usize = 16;

/// On lines of its own (two: the card's prefetcher takes pairs).
#[repr(align(128))]
struct Shard(std::sync::RwLock<()>);

pub(crate) struct RwLock<T> {
    shards: [Shard; SHARDS],
    value: UnsafeCell<T>,
}

// SAFETY: the value is reached through a guard only: shared while a shard is
// held to read, alone while all are held to write.
unsafe impl<T: Send + Sync> Sync for RwLock<T> {}

pub(crate) struct ReadGuard<'a, T> {
    _held: RwLockReadGuard<'a, ()>,
    value: &'a T,
}

pub(crate) struct WriteGuard<'a, T> {
    _held: [RwLockWriteGuard<'a, ()>; SHARDS],
    value: &'a mut T,
}

fn shard() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static SHARD: Cell<usize> = const { Cell::new(usize::MAX) };
    }
    if !crate::toggled_off!("VICTORY_LOCK_SHARDS") {
        return 0;
    }
    SHARD
        .try_with(|s| {
            if s.get() == usize::MAX {
                s.set(NEXT.fetch_add(1, Ordering::Relaxed) % SHARDS);
            }
            s.get()
        })
        .unwrap_or(0)
}

impl<T> RwLock<T> {
    pub(crate) const fn new(value: T) -> Self {
        RwLock { shards: [const { Shard(std::sync::RwLock::new(())) }; SHARDS], value: UnsafeCell::new(value) }
    }

    pub(crate) fn read(&self) -> LockResult<ReadGuard<'_, T>> {
        let held = self.shards[shard()].0.read().unwrap_or_else(|e| e.into_inner());
        // SAFETY: no writer holds this shard.
        Ok(ReadGuard { _held: held, value: unsafe { &*self.value.get() } })
    }

    pub(crate) fn try_read(&self) -> TryLockResult<ReadGuard<'_, T>> {
        let held = match self.shards[shard()].0.try_read() {
            Ok(held) => held,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(TryLockError::WouldBlock),
        };
        // SAFETY: as in `read`.
        Ok(ReadGuard { _held: held, value: unsafe { &*self.value.get() } })
    }

    // Keep the RwLock-compatible result without boxing the aggregate guard.
    #[allow(clippy::result_large_err)]
    pub(crate) fn write(&self) -> LockResult<WriteGuard<'_, T>> {
        let held = std::array::from_fn(|i| self.shards[i].0.write().unwrap_or_else(|e| e.into_inner()));
        // SAFETY: all shards are held to write.
        Ok(WriteGuard { _held: held, value: unsafe { &mut *self.value.get() } })
    }
}

impl<T> Deref for ReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value
    }
}

impl<T> Deref for WriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value
    }
}

impl<T> DerefMut for WriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value
    }
}

/// A count that six list threads add to on every draw: one 128-byte line a thread (a shard taken
/// by the thread's first count, round robin) in place of one shared line passed from core to
/// core. From VODKA 45c0aaf (sharded draw counters), GPL-3.0-or-later. The sum is read at the
/// frame line only, so a read racing an add is as stale as it was with one atomic. There is no
/// switch: the total is the same number.
pub(crate) struct Counter {
    shards: [CounterShard; SHARDS],
}

#[repr(align(128))]
struct CounterShard(std::sync::atomic::AtomicU64);

impl Counter {
    pub(crate) const fn new() -> Counter {
        Counter { shards: [const { CounterShard(std::sync::atomic::AtomicU64::new(0)) }; SHARDS] }
    }

    /// Adds `by`; the ordering is relaxed, as the counts it replaces were.
    #[inline]
    pub(crate) fn fetch_add(&self, by: u64, _order: Ordering) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        thread_local! {
            static SHARD: Cell<usize> = const { Cell::new(usize::MAX) };
        }
        let at = SHARD.with(|c| {
            if c.get() == usize::MAX {
                c.set(NEXT.fetch_add(1, Ordering::Relaxed) % SHARDS);
            }
            c.get()
        });
        self.shards[at].0.fetch_add(by, Ordering::Relaxed);
    }

    /// The sum of the shards.
    pub(crate) fn load(&self, _order: Ordering) -> u64 {
        self.shards.iter().map(|s| s.0.load(Ordering::Relaxed)).sum()
    }
}
