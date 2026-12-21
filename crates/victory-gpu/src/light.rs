//! [`Light`], the lock of the state a list thread meets once per call.
//!
//! The list threads took and let go of a `std` mutex about once per
//! translated call, almost never meeting another thread: lock and unlock
//! were 12.8 % of their samples (p7-1129-1823), each a locked instruction.
//! With `VICTORY_LIGHT_LOCKS=1` (off by default, read once at the first
//! lock and never flipped: a lock taken one way and let go the other would
//! break the exclusion, so it is not part of `VICTORY_AB`) a [`Light`] is a
//! spin lock: taking it is one compare-exchange, letting it go is a plain
//! store with release order, no locked instruction. A thread that finds it
//! held spins a little, then yields, then sleeps in short steps, so a holder
//! that was descheduled does not keep a core of the machine burning
//! (the machine is CPU bound: 16 logical processors, 8 cores).
//!
//! With the switch off a [`Light`] is a `std` mutex around `()` that guards
//! the data, as before. Poison is ignored in both modes, as the call sites
//! always did (`unwrap_or_else(|e| e.into_inner())`).

use std::cell::UnsafeCell;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Whether every [`Light`] of the process is a spin lock. Read once.
fn spinning() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIGHT_LOCKS").is_some_and(|v| v == "1"))
}

/// A mutex that is a spin lock with `VICTORY_LIGHT_LOCKS=1`; see the module
/// documentation. Not re-entrant, as the `std` one is not.
pub(crate) struct Light<T> {
    /// 0 free, 1 held. Used in spin mode only.
    spin: AtomicU32,
    /// The lock in the other mode. Never taken in spin mode.
    gate: Mutex<()>,
    data: UnsafeCell<T>,
}

// SAFETY: `data` is only reached through a `LightGuard`, which exists only
// while `spin` is held (spin mode) or `gate` is (the other mode). The mode
// is one value for the whole process life (`spinning` is read once), so no
// two threads can hold the data by different locks. This is the bound
// `std::sync::Mutex` has.
unsafe impl<T: Send> Send for Light<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Light<T> {}

impl<T: Default> Default for Light<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

/// What `lock` returns in its error: never made, it only keeps the
/// `lock().unwrap_or_else(|e| e.into_inner())` of a `std` mutex compiling.
pub(crate) struct Unpoisoned<G>(G);

impl<G> Unpoisoned<G> {
    pub(crate) fn into_inner(self) -> G {
        self.0
    }
}

impl<T> Light<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self { spin: AtomicU32::new(0), gate: Mutex::new(()), data: UnsafeCell::new(value) }
    }

    /// Takes the lock. Always `Ok`: there is no poison.
    pub(crate) fn lock(&self) -> Result<LightGuard<'_, T>, Unpoisoned<LightGuard<'_, T>>> {
        Ok(self.guard())
    }

    pub(crate) fn guard(&self) -> LightGuard<'_, T> {
        if spinning() {
            if self.spin.compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
                self.spin_slow();
            }
            LightGuard { lock: self, gate: None }
        } else {
            LightGuard { lock: self, gate: Some(self.gate.lock().unwrap_or_else(|e| e.into_inner())) }
        }
    }

    #[cold]
    fn spin_slow(&self) {
        let mut waited = 0u32;
        loop {
            while self.spin.load(Ordering::Relaxed) != 0 {
                waited += 1;
                if waited < 64 {
                    std::hint::spin_loop();
                } else if waited < 256 {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(std::time::Duration::from_micros(50));
                }
            }
            if self.spin.compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                return;
            }
        }
    }
}

/// The lock held; the data through `Deref`.
pub(crate) struct LightGuard<'a, T> {
    lock: &'a Light<T>,
    /// The `std` mutex's guard when not spinning.
    gate: Option<MutexGuard<'a, ()>>,
}

impl<T> Deref for LightGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock (see `Light`'s `Sync`).
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for LightGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard holds the lock, and `&mut self` is the only
        // reference this guard hands out.
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for LightGuard<'_, T> {
    fn drop(&mut self) {
        if self.gate.is_none() {
            // The release pairs with the acquire of the next compare-exchange.
            self.lock.spin.store(0, Ordering::Release);
        }
    }
}
