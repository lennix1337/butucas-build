//! The card buffers one record call writes for its own builds to read (decoded indices and
//! positions, instance descriptions, build scratch): the list's until it is reset, then spare for
//! a later call. Runs on the list threads (`victory-list-*`) at the record, on whoever resets the
//! list, and on the sweep ([`trim`]).
//!
//! Where the bytes are: on the card alone. A pass of ours writes every byte a build reads before
//! the build reads it (the decode writes every pair, the positions every vertex, the instances
//! every description), and a build's scratch is only the build's, so what an earlier call left in a
//! buffer is never read. A buffer's state decays to common when the lists that used it have run, so
//! a spare one is as a new one.
//!
//! **Kept by use** (`VICTORY_RT_SPARES_KEEP`, on by default; `0`: as before). The pools kept a
//! number set by hand (the 4 largest scratches; 16 input buffers, 32 MiB), below what the frames
//! in flight hold, so what did not fit went at a landing and was made again. The release was on the
//! thread that lands flights, which the title's fence waits behind: in the first 20 s of play of
//! set1224-1224-1110 twelve resets let go for 8 to 45 ms, and 12 of the 14 stacks sampled in them
//! stood in the release of a scratch or an input buffer. The makings stood list threads up to
//! 42 ms. It is a stutter of those first seconds: in 20 to 35 s no reset reached 8 ms and the
//! buffers made again were a few a second, so no gain of p95 is expected. Now a spare one stays
//! while it is asked for again within [`IDLE_MS`], up to [`MOST_BYTES`] a pool, and what goes is
//! let go by the thread that buries (`victory-bury`), not by the one that reset the list.
//!
//! **Short memory.** Where the PC's is short ([`crate::residency::pressured`]) all of them go.
//! Where the card is near its budget (the sweep's measure, from 80 %) each pool keeps at most the
//! numbers it had before: with none kept, every call would make its buffers anew.
//!
//! Before that, each was a committed resource made at the record and let go at the reset: 0.15 to
//! 0.23 ms to make and 0.09 to 0.13 ms to let go (300 calls each, probe outside the tree), some
//! five instance outputs a frame by the title's top level builds (game log of 19/12) and the
//! decoded inputs beside them. The flight record counts `rt.buffers_made` (every ray tracing buffer,
//! whoever asked) and `rt.buffers_again`; of these calls alone, `rt.spares_new` (no input spare
//! fitted) and `rt.spares_over` (a spare let go by the bounds here, without the PC's memory short).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_STATE_UNORDERED_ACCESS, ID3D12Resource};

use super::buffer;
use crate::host::HostList;

/// A spare nobody asked for this long is more than the frames use.
const IDLE_MS: u64 = 10_000;
/// Kept idle at most in one pool: the card's memory is short.
const MOST_BYTES: u64 = 128 << 20;

/// What a pool keeps idle at most: buffers, bytes, and for how long.
#[derive(Clone, Copy)]
struct Bounds {
    count: usize,
    bytes: u64,
    idle_ms: u64,
}

fn kept_by_use() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_SPARES_KEEP").is_none_or(|v| v != "0"))
}

/// Set by the sweep ([`trim`]): the card is near its budget, or the PC's memory is short.
static SHORT: AtomicBool = AtomicBool::new(false);

/// The bounds of a pool: by use where memory is ample, else the numbers it had before.
fn bounds(count_before: usize, bytes_before: u64) -> Bounds {
    let idle_ms = if kept_by_use() { IDLE_MS } else { u64::MAX };
    if kept_by_use() && !SHORT.load(Ordering::Relaxed) {
        Bounds { count: usize::MAX, bytes: MOST_BYTES, idle_ms }
    } else {
        Bounds { count: count_before, bytes: bytes_before, idle_ms }
    }
}

/// A buffer nothing holds: itself, its bytes, and since when ([`crate::host::coarse_ms`]).
struct Idle(ID3D12Resource, u64, u64);

/// The spare ones of one pool, the one longest idle first.
struct Pool(Vec<Idle>);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pool {}

/// The builds' inputs, and their scratch.
static INPUTS: Mutex<Pool> = Mutex::new(Pool(Vec::new()));
static SCRATCH: Mutex<Pool> = Mutex::new(Pool(Vec::new()));

/// What each pool keeps at most.
fn input_bounds() -> Bounds {
    bounds(16, 32 << 20)
}
fn scratch_bounds() -> Bounds {
    bounds(4, u64::MAX)
}

impl Pool {
    /// The smallest of `want` to `most` bytes. Of equal ones, kept by use, the one idle for the
    /// shortest, so that what the frames no longer need ages out; else the one idle longest.
    fn take(&mut self, want: u64, most: u64) -> Option<(ID3D12Resource, u64)> {
        let fits = self.0.iter().enumerate().filter(|(_, s)| s.1 >= want && s.1 <= most);
        // (`min_by_key` gives the first of equals.)
        let at = if kept_by_use() {
            fits.rev().min_by_key(|(_, s)| s.1)
        } else {
            fits.min_by_key(|(_, s)| s.1)
        };
        let at = at.map(|(i, _)| i)?;
        let Idle(buffer, bytes, _) = self.0.remove(at);
        Some((buffer, bytes))
    }

    /// Takes out the smallest ones past `count`: what the scratch pool did before it was kept by
    /// use.
    fn keep_largest(&mut self, count: usize) -> Vec<Idle> {
        let mut out = Vec::new();
        while self.0.len() > count {
            let Some((at, _)) = self.0.iter().enumerate().min_by_key(|(_, s)| s.1) else { break };
            out.push(self.0.remove(at));
        }
        out
    }

    /// Takes out what passes `bounds`, the longest idle first: the caller lets it go past the lock.
    fn trim(&mut self, bounds: Bounds, now: u64) -> Vec<Idle> {
        let mut bytes: u64 = self.0.iter().map(|s| s.1).sum();
        let mut out = 0;
        while out < self.0.len()
            && (self.0.len() - out > bounds.count || bytes > bounds.bytes || now.saturating_sub(self.0[out].2) > bounds.idle_ms)
        {
            bytes -= self.0[out].1;
            out += 1;
        }
        self.0.drain(..out).collect()
    }
}

/// Lets `buffer` go: where the pools are kept by use, on the thread that buries, never here on a
/// frame's thread.
fn let_go(buffer: ID3D12Resource) {
    if kept_by_use() {
        crate::host::retire_resource(buffer);
    } else {
        drop(buffer);
    }
}

/// `buffer` is nothing's any more: spare in `pool`, unless the PC's memory is short or it alone is
/// over what the pool keeps.
fn give(pool: &Mutex<Pool>, bounds: Bounds, buffer: ID3D12Resource, bytes: u64) {
    let pressed = crate::residency::pressured();
    let now = crate::host::coarse_ms();
    // (Let go past the lock: each release is a call into the driver.)
    let gone = {
        let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
        if pressed {
            let mut gone = std::mem::take(&mut pool.0);
            gone.push(Idle(buffer, bytes, now));
            gone
        } else if bytes > bounds.bytes {
            // (Larger than all that is kept: it would only push every other one out before it went itself.)
            vec![Idle(buffer, bytes, now)]
        } else {
            pool.0.push(Idle(buffer, bytes, now));
            pool.trim(bounds, now)
        }
    };
    for Idle(buffer, bytes, _) in gone {
        if !pressed {
            crate::tally!("rt.spares_over", bytes);
        }
        let_go(buffer);
    }
}

/// The sweep's look, once a second: `short` says that the card is near its budget or the PC's
/// memory is short. What has been idle too long, or is over what is kept then, goes although
/// nothing was given back since.
pub(crate) fn trim(short: bool) {
    if !kept_by_use() {
        return;
    }
    SHORT.store(short, Ordering::Relaxed);
    let pressed = crate::residency::pressured();
    let now = crate::host::coarse_ms();
    for (pool, bounds) in [(&INPUTS, input_bounds()), (&SCRATCH, scratch_bounds())] {
        let gone = {
            let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
            if pressed { std::mem::take(&mut pool.0) } else { pool.trim(bounds, now) }
        };
        for Idle(buffer, ..) in gone {
            let_go(buffer);
        }
    }
}

/// A build scratch of at least `len` bytes that lies spare: the smallest, with its bytes.
pub(super) fn take_scratch(len: u64) -> Option<(ID3D12Resource, u64)> {
    SCRATCH.lock().unwrap_or_else(|e| e.into_inner()).take(len, u64::MAX)
}

/// A build scratch of `bytes` whose list was reset: spare where `keep`, else let go.
pub(super) fn give_scratch(buffer: ID3D12Resource, bytes: u64, keep: bool) {
    if !keep {
        let_go(buffer);
    } else if kept_by_use() {
        give(&SCRATCH, scratch_bounds(), buffer, bytes);
    } else {
        // As before: the largest are kept, whatever the memory.
        let gone = {
            let mut pool = SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
            pool.0.push(Idle(buffer, bytes, 0));
            pool.keep_largest(scratch_bounds().count)
        };
        for Idle(buffer, bytes, _) in gone {
            crate::tally!("rt.spares_over", bytes);
            let_go(buffer);
        }
    }
}

/// An input buffer and its bytes; dropped by its list's reset, which makes it spare.
struct Spare(Option<ID3D12Resource>, u64);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Spare {}

impl Drop for Spare {
    fn drop(&mut self) {
        if let Some(buffer) = self.0.take() {
            give(&INPUTS, input_bounds(), buffer, self.1);
        }
    }
}

/// The bytes a buffer for `len` is made with, so that calls of near sizes share spares: a power
/// of two from 64 KiB, whole mebibytes above one.
fn rounded(len: u64) -> Option<u64> {
    if len <= 1 << 20 {
        Some(len.max(64 << 10).next_power_of_two())
    } else {
        len.checked_next_multiple_of(1 << 20)
    }
}

/// A buffer of at least `len` bytes that shaders write, the list's until `l` is reset: the
/// smallest spare of up to twice the size wanted, else a new one.
pub(super) fn of_list(l: &HostList, len: u64) -> Option<ID3D12Resource> {
    let want = rounded(len)?;
    let spare = INPUTS.lock().unwrap_or_else(|e| e.into_inner()).take(want, want.saturating_mul(2));
    let spare = match spare {
        Some((buffer, bytes)) => {
            crate::tally!("rt.buffers_again", bytes);
            Spare(Some(buffer), bytes)
        }
        None => {
            crate::tally!("rt.spares_new", want);
            Spare(Some(buffer(want, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing inputs")?), want)
        }
    };
    let resource = spare.0.clone();
    l.hold(Box::new(spare));
    resource
}
