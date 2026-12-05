//! The memory account of the heaps of `crate::heaps`: the bytes of their pieces by pool, and of the heaps. A cut of the
//! fork CNF-Larp's account (by recklessfish), which also counts every committed resource: here only what is cut from
//! those heaps. Read by the counter line of `crate::pieces`. Atomics, no lock.

use std::sync::atomic::{AtomicU64, Ordering};

/// What memory is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Pool {
    /// The buffers streamed geometry is cut from (`crate::pieces`).
    Geometry = 0,
    /// Ray tracing's structure memory and positions' pool.
    RayTracing = 1,
}

/// Where memory lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// The card's own memory.
    Card,
}

static BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static HEAPS: AtomicU64 = AtomicU64::new(0);

/// A heap of `bytes` was made; [`heap_of_pieces_gone`] when it is released.
pub(crate) fn heap_of_pieces(_place: Place, bytes: u64) {
    HEAPS.fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn heap_of_pieces_gone(_place: Place, bytes: u64) {
    HEAPS.fetch_sub(bytes, Ordering::Relaxed);
}

/// A piece of `bytes` was taken for `pool`; [`piece_back`] when it is given back.
pub(crate) fn piece(pool: Pool, _place: Place, bytes: u64) {
    BYTES[pool as usize].fetch_add(bytes, Ordering::Relaxed);
}

pub(crate) fn piece_back(pool: Pool, _place: Place, bytes: u64) {
    BYTES[pool as usize].fetch_sub(bytes, Ordering::Relaxed);
}

/// Bytes now: the heaps, and the pieces taken of them for `pool`.
pub(crate) fn now(pool: Pool) -> (u64, u64) {
    (HEAPS.load(Ordering::Relaxed), BYTES[pool as usize].load(Ordering::Relaxed))
}
