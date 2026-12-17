//! The pool of snapshot buffers (copies of title bytes taken before a
//! refresh) with its cap under memory pressure and the sweep that trims it.
//! Called from the submit thread and the wide workers; one lock on the pool.
//! Guards the memory budget more than the rules. Neighbours: `snapshots`,
//! `wide`, `host::keep_policy`.

use super::*;

/// Snapshot memory kept for reuse (already touched, so no page faults).
pub(super) static POOL: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

pub(super) const SNAPSHOT_PRESSURE_BYTES: usize = 64 << 20;
// Capacity actually removed from the idle pool by the periodic pressure sweep
// (not OS commit/resident bytes, nor the trims on checkout/return).
pub(super) static SNAPSHOT_SWEEP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(super) fn snapshot_pressure_cap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SNAPSHOT_PRESSURE_CAP").is_some_and(|v| v == "1"))
        && crate::residency::pressured()
}

/// An empty buffer with room for `n` bytes, from the pool if it has one
/// of about that size: a small copy's snapshot took the 174 MB buffer kept
/// for the big heap's, which then got another, until eight of them were
/// reserved (1.4 GB in run 24).
pub(super) fn pooled(n: usize) -> Vec<u8> {
    let pressure = snapshot_pressure_cap();
    pooled_from(&POOL, n, if pressure { Some(snapshots_kept()) } else { None })
}

pub(super) fn pooled_from(pool: &Mutex<Vec<Vec<u8>>>, n: usize, pressure_limit: Option<usize>) -> Vec<u8> {
    let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
    let most = n.saturating_mul(4).max(1 << 20);
    let fit = pool
        .iter()
        .enumerate()
        .filter(|(_, v)| v.capacity() >= n && v.capacity() <= most)
        .min_by_key(|(_, v)| v.capacity())
        .map(|(i, _)| i);
    let mut v = match pressure_limit {
        Some(most) => {
            let reused = fit.map(|i| pool.swap_remove(i));
            let gone = trim_snapshot_pool(&mut pool, most, true);
            drop(pool);
            drop(gone);
            reused.unwrap_or_else(|| Vec::with_capacity(n))
        }
        None => match fit {
            Some(i) => pool.swap_remove(i),
            None => Vec::with_capacity(n),
        },
    };
    v.clear();
    v
}

/// How many snapshot buffers are kept (`VICTORY_SNAPSHOT_POOL`; `8`: as
/// before).
///
/// A frame gives some 330 ranges of copies in the PC's memory to shaders, and
/// most are of copies of their own; with two or three frames in the air eight
/// buffers were the eight largest, and every other snapshot was memory fresh
/// from the kernel and given back to it: 11 % of the submitting thread in the
/// opening (profile cpu-1: `NtAllocateVirtualMemory` under
/// [`Shadow::writing`]), and the page faults of filling it.
pub(super) fn snapshots_kept() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| std::env::var("VICTORY_SNAPSHOT_POOL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024))
}

/// Returns a snapshot buffer to the pool: at most [`snapshots_kept`] kept,
/// the largest, and of those the largest one and the next ones up to `KEPT`
/// bytes in all.
pub(super) fn give_back(v: Vec<u8>) {
    give_back_to(&POOL, v, snapshots_kept(), snapshot_pressure_cap());
}

pub(super) fn give_back_to(pool: &Mutex<Vec<Vec<u8>>>, v: Vec<u8>, most: usize, pressure: bool) {
    let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
    pool.push(v);
    let gone = trim_snapshot_pool(&mut pool, most, pressure);
    // (Given back to the kernel without the lock: milliseconds.)
    drop(pool);
    drop(gone);
}

/// Selects idle buffers only; the caller drops the returned allocations
/// after releasing the pool mutex. Normal operation keeps its old rule,
/// including the largest buffer even if it alone exceeds 512 MiB.
pub(super) fn trim_snapshot_pool(pool: &mut Vec<Vec<u8>>, most: usize, pressure: bool) -> Vec<Vec<u8>> {
    const KEPT: usize = 512 << 20;
    pool.sort_by_key(|v| std::cmp::Reverse(v.capacity()));
    if pressure {
        let mut gone = Vec::new();
        let (mut i, mut total) = (0, 0usize);
        while i < pool.len() {
            let bytes = pool[i].capacity();
            if i < most && bytes != 0 && bytes <= SNAPSHOT_PRESSURE_BYTES - total {
                total += bytes;
                i += 1;
            } else {
                gone.push(pool.remove(i));
            }
        }
        return gone;
    }
    let (mut kept, mut total) = (0, 0usize);
    for v in pool.iter().take(most) {
        total = total.saturating_add(v.capacity());
        if kept > 0 && total > KEPT {
            break;
        }
        kept += 1;
    }
    pool.split_off(kept)
}

/// Idle allocations only. Capacity is exact for the Vecs, not their OS
/// commit or working set; snapshots owned by a Shadow are not in this pool.
pub(super) fn snapshot_pool_stats(pool: &[Vec<u8>]) -> (usize, usize, usize) {
    (pool.len(), pool.iter().map(Vec::capacity).sum(), pool.iter().map(Vec::capacity).max().unwrap_or(0))
}

/// Idle Vec count, capacity, largest capacity and cumulative swept capacity.
pub(crate) fn idle_snapshot_audit() -> Option<(usize, usize, usize, u64)> {
    let pool = POOL.try_lock().ok()?;
    let (count, capacity, largest) = snapshot_pool_stats(&pool);
    Some((count, capacity, largest, SNAPSHOT_SWEEP[1].load(Ordering::Relaxed)))
}

/// Pressure may start after the last checkout or return. Trim idle buffers
/// even then, without waiting on a recording thread or touching its snapshot.
pub(super) fn sweep_snapshot_pool_from(pool: &Mutex<Vec<Vec<u8>>>, most: usize, pressure: bool) -> (usize, usize) {
    if !pressure {
        return (0, 0);
    }
    let mut idle = match pool.try_lock() {
        Ok(idle) => idle,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return (0, 0),
    };
    let (count, bytes, _) = snapshot_pool_stats(&idle);
    if count <= most && bytes <= SNAPSHOT_PRESSURE_BYTES {
        return (0, 0);
    }
    let gone = trim_snapshot_pool(&mut idle, most, true);
    let (count, bytes, _) = snapshot_pool_stats(&gone);
    // Never free a buffer under the shared pool lock.
    drop(idle);
    drop(gone);
    (count, bytes)
}

pub(super) fn sweep_snapshot_pool() {
    let (count, bytes) = sweep_snapshot_pool_from(&POOL, snapshots_kept(), snapshot_pressure_cap());
    if count != 0 {
        SNAPSHOT_SWEEP[0].fetch_add(count as u64, Ordering::Relaxed);
        SNAPSHOT_SWEEP[1].fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[test]
pub(super) fn snapshot_idle_pool_is_bounded_only_under_pressure() {
    let pool = Mutex::new(Vec::new());
    give_back_to(&pool, Vec::with_capacity(80 << 20), 8, false);
    for _ in 0..3 {
        give_back_to(&pool, Vec::with_capacity(30 << 20), 8, false);
    }
    assert_eq!(pool.lock().unwrap().len(), 4);
    // Taking a matching buffer after pressure starts trims the remaining
    // idle allocations, but never refuses a required live snapshot.
    let live = pooled_from(&pool, 30 << 20, Some(8));
    assert!(live.capacity() >= 30 << 20);
    assert_eq!(pool.lock().unwrap().iter().map(Vec::capacity).sum::<usize>(), 60 << 20);
    give_back_to(&pool, Vec::with_capacity(SNAPSHOT_PRESSURE_BYTES + 4096), 8, true);
    give_back_to(&pool, live, 8, true);
    assert_eq!(pool.lock().unwrap().iter().map(Vec::capacity).sum::<usize>(), 60 << 20);
    let oversized = pooled_from(&pool, 80 << 20, Some(8));
    assert!(oversized.capacity() >= 80 << 20);
    give_back_to(&pool, oversized, 8, false);
    assert_eq!(pool.lock().unwrap().len(), 3);
}

#[cfg(test)]
#[test]
pub(super) fn proactive_snapshot_sweep_only_reclaims_idle_capacity() {
    let pool = Mutex::new(Vec::new());
    for _ in 0..3 {
        give_back_to(&pool, Vec::with_capacity(33 << 20), 8, false);
    }
    give_back_to(&pool, Vec::with_capacity(80 << 20), 8, false);
    let mut live = pooled_from(&pool, 33 << 20, None);
    live.extend_from_slice(b"live snapshot");
    let ptr = live.as_ptr();
    let before = snapshot_pool_stats(&pool.lock().unwrap());
    assert_eq!(before, (3, 146 << 20, 80 << 20));
    assert_eq!(sweep_snapshot_pool_from(&pool, 8, false), (0, 0));
    {
        let held = pool.lock().unwrap();
        assert_eq!(sweep_snapshot_pool_from(&pool, 8, true), (0, 0));
        assert_eq!(snapshot_pool_stats(&held), before);
    }
    assert_eq!(sweep_snapshot_pool_from(&pool, 8, true), (2, 113 << 20));
    assert_eq!(snapshot_pool_stats(&pool.lock().unwrap()), (1, 33 << 20, 33 << 20));
    assert_eq!(sweep_snapshot_pool_from(&pool, 8, true), (0, 0));
    assert_eq!(live.as_ptr(), ptr);
    assert_eq!(live.as_slice(), b"live snapshot");
    assert_eq!(sweep_snapshot_pool_from(&pool, 0, true), (1, 33 << 20));
    assert_eq!(snapshot_pool_stats(&pool.lock().unwrap()), (0, 0, 0));
}
