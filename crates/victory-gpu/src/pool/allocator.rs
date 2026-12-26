//! Pure range and block allocator for pooled GPU heaps and upload buffers.
//!
//! Independent of D3D12, COM, and global state so every allocation, alignment,
//! fragmentation, ripening, and retirement policy can be tested deterministically.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Bytes of a standard block; pieces of more than half of one are not pooled
/// (with blocks made ahead: of more than one).
pub(crate) const BLOCK: u64 = 64 << 20;

/// Milliseconds until a piece given back is used again. A piece may also
/// become free sooner once every submission that could still read it has
/// finished (`after <= buried`).
pub(crate) const REST: u64 = 2500;

/// `after` value for a piece that only waits for [`REST`].
pub(crate) const ONLY_REST: u64 = u64::MAX;

/// `VICTORY_POOL_FENCE_STRICT=0` (on by default, read once; the rule of VODKA
/// ownedslab, GPL-3.0-or-later: a slot is reused only after the submissions
/// that could name it have finished): a returned placed resource's region
/// waits for its submission boundary and not for [`REST`] alone. `=0` is the
/// old rule, where 2.5 s after the give reused it even if the boundary (the
/// newest submission finished less `bury_lag`, the lag that
/// covers lists recorded and not yet sent) was not reached, which a stall of
/// the submissions, a list kept recorded for long or a slow queue made wrong.
/// Staging and failed creations (`ONLY_REST`) still wait only for time. A
/// boundary that submissions never reach is not waited for for ever: once
/// nothing has been submitted for a while and the card is idle, the pool
/// owner says so ([`set_stalled`], from `pool::fence_floor`) and the old rule,
/// with its [`REST`] after the give, holds until submissions go on. The unit
/// tests of this module keep the old default, as they assert it.
pub(super) fn fence_strict() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !cfg!(test) && std::env::var_os("VICTORY_POOL_FENCE_STRICT").is_none_or(|v| v != "0"))
}

/// Whether the submissions have stalled ([`fence_strict`]).
static STALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn set_stalled(stalled: bool) {
    STALLED.store(stalled, std::sync::atomic::Ordering::Relaxed);
}

/// The fence rule, unless the submissions have stalled.
fn strict_now() -> bool {
    fence_strict() && !STALLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// `VICTORY_POOL_READY_SCAN=1` (off by default): once per sweep, free
/// individually retired pieces even when an earlier return is not ready.
/// Uses the strict fence policy also on ordinary allocations: a returned
/// resource cannot be reused merely because its rest timer expired.
/// No GPU allocation or copy is performed by the scan.
fn ready_scan() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_READY_SCAN").is_some_and(|v| v == "1"))
}

/// `VICTORY_POOL_FENCED_SWEEP=1` (off by default): when the FIFO front is
/// still resting, release later pieces on a periodic sweep only if their GPU
/// submission has retired. Time-only pieces keep their full REST interval.
/// Unlike READY_SCAN this does not change the ordinary allocation policy.
fn fenced_sweep() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_FENCED_SWEEP").is_some_and(|v| v == "1"))
}

fn retirement_ready(at: u64, after: u64, now: u64, buried: u64, strict: bool) -> bool {
    if after == ONLY_REST {
        at <= now
    } else {
        after <= buried || (!strict && at <= now)
    }
}

/// Submissions begun and finished, and how many blocks to make ahead
/// (`0`: every block is ripe at once).
#[derive(Clone, Copy)]
pub(super) struct Ripe {
    pub(super) started: u64,
    pub(super) finished: u64,
    pub(super) ahead: usize,
}

impl Ripe {
    pub(super) const ALL: Ripe = Ripe { started: 0, finished: 0, ahead: 0 };

    /// The largest piece cut from a block: with blocks made ahead, what
    /// would be an allocation of its own lies in one of those too.
    pub(super) fn most(self, block: u64) -> u64 {
        if self.ahead > 0 { block } else { block / 2 }
    }

    pub(super) fn is<B>(self, block: &Block<B>) -> bool {
        self.ahead == 0 || block.made <= self.finished
    }
}

/// The free ranges of a block: start and length, never two that touch; and
/// the same ranges by (length, start), so that the best fit is found from
/// the smallest range that can hold the piece up, not by a pass over every
/// range (the fork CNF-Larp's allocator, D3D12 Memory Allocator, keeps its
/// free ranges by size for the same reason). Both always hold the same ranges.
pub(super) struct Ranges(pub(super) BTreeMap<u64, u64>, BTreeSet<(u64, u64)>);

impl Ranges {
    pub(super) fn new(size: u64) -> Ranges {
        Ranges(BTreeMap::from([(0, size)]), BTreeSet::from([(size, 0)]))
    }

    fn insert(&mut self, start: u64, size: u64) {
        self.0.insert(start, size);
        self.1.insert((size, start));
    }

    fn remove(&mut self, start: u64) -> Option<u64> {
        let size = self.0.remove(&start)?;
        self.1.remove(&(size, start));
        Some(size)
    }

    /// The free range `len` bytes at a multiple of `align` fit in best:
    /// the smallest, the lowest of those. Its start and size. The first
    /// range in (length, start) order from `len` on that fits aligned is
    /// that one: every range before it is shorter, or as long and lower and
    /// does not fit.
    pub(super) fn best(&self, len: u64, align: u64) -> Option<(u64, u64)> {
        self.1
            .range((len, 0)..)
            .find(|&&(size, start)| start.next_multiple_of(align) + len <= start + size)
            .map(|&(size, start)| (start, size))
    }

    /// A place for `len` bytes at a multiple of `align`, in the smallest
    /// free range it fits in ([`Ranges::best`]).
    pub(super) fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (start, size) = self.best(len, align)?;
        let at = start.next_multiple_of(align);
        self.remove(start);
        if at > start {
            self.insert(start, at - start);
        }
        if at + len < start + size {
            self.insert(at + len, start + size - at - len);
        }
        Some(at)
    }

    pub(super) fn give(&mut self, mut start: u64, mut len: u64) {
        if let Some((&before, &size)) = self.0.range(..start).next_back()
            && before + size == start
        {
            self.remove(before);
            (start, len) = (before, len + size);
        }
        if let Some(size) = self.remove(start + len) {
            len += size;
        }
        self.insert(start, len);
    }

    pub(super) fn whole(&self, size: u64) -> bool {
        self.0.get(&0) == Some(&size)
    }
}

/// A part of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    pub(super) block: usize,
    pub(super) start: u64,
    pub(super) len: u64,
}

pub(super) struct Block<B> {
    pub(super) memory: B,
    pub(super) free: Ranges,
    /// Bytes of the pieces taken from it and not given back.
    pub(super) held: u64,
    /// The end of the highest piece ever taken: above it the memory is as
    /// it was made (zeros).
    pub(super) used_to: u64,
    /// The newest submission begun when it was made ([`Ripe`]).
    pub(super) made: u64,
    /// When that was (ms).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(super) since: u64,
}

pub(super) struct Pool<B> {
    /// `None`: a block let go, its place to be used again.
    pub(super) blocks: Vec<Option<Block<B>>>,
    /// Pieces given back: when each may be used again, or once
    /// submissions up to `after` are done with it.
    pub(super) resting: VecDeque<(u64, u64, Piece)>,
    /// The bytes of the pieces in `resting`.
    resting_bytes: u64,
    /// The empty blocks it was last told to keep, and the most it keeps.
    spare: usize,
    most: usize,
    retry_growth_at: u64,
    /// Bytes of each of its blocks.
    size: u64,
    /// Blocks holding fewer bytes than this are cut from only when no fuller
    /// block has a range that fits (0: no preference, as before); the pool
    /// of textures sets it with `VICTORY_POOL_RELOCATE`, so that the sparse
    /// blocks it moves textures out of are not filled again.
    pub(super) avoid_below: u64,
    /// Whether the blocks kept empty ahead are made by a worker of the
    /// pool's owner and not inside [`Pool::take_ripe`]
    /// (`VICTORY_WAIT_RESIDENT=2`), including when pressure suspends them.
    pub(super) ahead_apart: bool,
}

/// Outcome of a [`Pool::take_ripe`] call.
pub(super) struct Taken<B> {
    pub(super) piece: Piece,
    pub(super) memory: B,
    /// Whether this byte range was ever taken before.
    pub(super) again: bool,
    /// Whether the piece had to come from an unripe block.
    pub(super) unripe: bool,
}

impl<B: Clone> Pool<B> {
    pub(super) const fn new(most: usize) -> Pool<B> {
        Pool::sized(most, BLOCK)
    }

    pub(super) const fn sized(most: usize, size: u64) -> Pool<B> {
        Pool { blocks: Vec::new(), resting: VecDeque::new(), resting_bytes: 0, spare: 0, most, retry_growth_at: 0, size, avoid_below: 0, ahead_apart: false }
    }


    pub(super) fn size(&self) -> u64 {
        self.size
    }

    pub(super) fn most(&self) -> usize {
        self.most
    }

    /// A piece of `len` bytes and the memory it lies in, and whether that
    /// part was ever used before; `make` makes a block when none has room.
    pub(super) fn take(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        buried: u64,
        spare_limit: usize,
        make: impl FnMut() -> Option<B>,
    ) -> Option<Taken<B>> {
        self.take_ripe(len, align, now, buried, spare_limit, Ripe::ALL, true, make)
    }

    /// The same from a block that is ripe, if one has room; `make` makes one
    /// ahead too, when few are empty. Without `grow` no block is made: the
    /// piece is cut from the free ranges there are, or not at all.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn take_ripe(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        buried: u64,
        spare_limit: usize,
        ripe: Ripe,
        grow: bool,
        mut make: impl FnMut() -> Option<B>,
    ) -> Option<Taken<B>> {
        if len == 0 || len > ripe.most(self.size) {
            return None;
        }
        // At a zero spare budget, retire before choosing a range but trim
        // after the cut: a live request can use an already committed block
        // instead of dropping it and asking the driver for another one.
        if spare_limit == 0 {
            self.retire_with_policy(now, buried, false, strict_now(), ready_scan(), false);
        } else {
            self.reclaim(now, buried, spare_limit, false);
        }
        // The ripe block whose smallest range that fits is smallest, the
        // fullest of those: textures fill the holes and the fullest blocks,
        // and the emptiest ones may empty and go.
        let pick = |sparse_too: bool| {
            self.blocks
                .iter()
                .enumerate()
                .filter_map(|(i, b)| {
                    let b = b.as_ref().filter(|b| ripe.is(b) && (sparse_too || b.held >= self.avoid_below))?;
                    Some(((b.free.best(len, align)?.1, std::cmp::Reverse(b.held)), i))
                })
                .min()
                .map(|(_, i)| i)
        };
        // With `avoid_below` the blocks it names come last of the ripe ones.
        let best = pick(self.avoid_below == 0).or_else(|| if self.avoid_below > 0 { pick(true) } else { None });
        let mut found = best.and_then(|i| Some((i, self.blocks[i].as_mut()?.free.take(len, align)?)));
        if found.is_none() && ripe.ahead > 0 {
            // The one that has been there the longest.
            let mut unripe: Vec<(u64, usize)> =
                self.blocks.iter().enumerate().filter_map(|(i, b)| Some((b.as_ref()?.made, i))).collect();
            unripe.sort_unstable();
            found = unripe.into_iter().find_map(|(_, i)| Some((i, self.blocks[i].as_mut()?.free.take(len, align)?)));
        }
        if spare_limit == 0 {
            self.trim_empty(0, true);
        }
        // A failed 64 MiB block must not trigger another driver call for each
        // small texture. Existing free ranges remain usable during backoff.
        let (i, start) = match found {
            Some(found) => found,
            None if !grow => return None,
            None => {
                let memory = self.grow(now, &mut make)?;
                let i = self.add(memory, ripe.started, now);
                (i, self.blocks[i].as_mut()?.free.take(len, align)?)
            }
        };
        let mut unripe = false;
        if ripe.ahead > 0 {
            if !ripe.is(self.blocks[i].as_ref()?) {
                unripe = true;
            }
            let empty = self.empty_blocks();
            if grow
                && spare_limit != 0
                && !self.ahead_apart
                && empty < ripe.ahead.min(spare_limit).min(self.most)
                && let Some(memory) = self.grow(now, &mut make)
            {
                self.add(memory, ripe.started, now);
            }
        }
        let block = self.blocks[i].as_mut()?;
        block.held += len;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        Some(Taken { piece: Piece { block: i, start, len }, memory: block.memory.clone(), again, unripe })
    }

    /// A relocation may only fill a strictly fuller, already ripe block.
    /// Never grows the pool or changes its retirement policy.
    pub(super) fn take_fuller(&mut self, from: usize, len: u64, align: u64, ripe: Ripe) -> Option<Taken<B>> {
        let held = self.blocks.get(from)?.as_ref()?.held;
        if len == 0 || held == 0 || held > self.size / 2 || len > held {
            return None;
        }
        let i = self.blocks.iter().enumerate().filter_map(|(i, b)| {
            let b = b.as_ref()?;
            if i == from || b.held <= held || !ripe.is(b) { return None; }
            Some((std::cmp::Reverse(b.held), b.free.best(len, align)?.1, i))
        }).min()?.2;
        let block = self.blocks[i].as_mut()?;
        let start = block.free.take(len, align)?;
        block.held += len;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        Some(Taken { piece: Piece { block: i, start, len }, memory: block.memory.clone(), again, unripe: false })
    }

    fn grow(&mut self, now: u64, make: &mut impl FnMut() -> Option<B>) -> Option<B> {
        if !self.growth_allowed(now) {
            return None;
        }
        let block = make();
        if block.is_none() {
            self.growth_failed(now);
        }
        block
    }

    /// Used by the externally serialized growth path as well as inline growth.
    pub(super) fn growth_allowed(&self, now: u64) -> bool {
        now >= self.retry_growth_at
    }

    pub(super) fn growth_failed(&mut self, now: u64) {
        self.retry_growth_at = now.saturating_add(500);
    }

    pub(super) fn add(&mut self, memory: B, made: u64, since: u64) -> usize {
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        self.blocks[i] = Some(Block { memory, free: Ranges::new(self.size), held: 0, used_to: 0, made, since });
        i
    }

    /// A speculative block was made outside the pool lock. Recheck the
    /// current target before publishing it: pressure or another allocator
    /// may have satisfied the target meanwhile. Return unused memory so the
    /// caller can release it outside the lock.
    pub(super) fn add_ahead(&mut self, memory: B, made: u64, since: u64, target: usize) -> Option<B> {
        if self.empty_blocks() >= target {
            return Some(memory);
        }
        self.add(memory, made, since);
        None
    }

    pub(super) fn give(&mut self, piece: Piece, now: u64, after: u64) {
        if let Some(block) = self.blocks.get_mut(piece.block).and_then(Option::as_mut) {
            block.held = block.held.saturating_sub(piece.len);
        }
        self.resting.push_back((now + REST, after, piece));
        self.resting_bytes += piece.len;
    }

    /// Bytes of the pieces given back and not free yet.
    pub(super) fn resting_bytes(&self) -> u64 {
        self.resting_bytes
    }

    /// Bytes held in block `i`; 0 for one let go.
    pub(super) fn held(&self, i: usize) -> u64 {
        self.blocks.get(i).and_then(Option::as_ref).map_or(0, |b| b.held)
    }

    pub(super) fn empty_blocks(&self) -> usize {
        self.blocks.iter().flatten().filter(|b| b.free.whole(self.size)).count()
    }

    /// A never-cut block has never supplied a title resource or a GPU VA.
    /// Distinguish it from an empty block that may still be read through a
    /// stale title descriptor. The latter retains the existing keep policy.
    pub(super) fn virgin_blocks(&self) -> usize {
        self.blocks.iter().flatten().filter(|b| b.used_to == 0 && b.held == 0 && b.free.whole(self.size)).count()
    }

    /// Shed only never-cut, cold reserve above the current ahead target.
    /// The caller releases the returned driver objects outside the pool lock.
    pub(super) fn take_cold_virgin(&mut self, now: u64, age: u64, keep: usize, max: usize) -> Vec<B> {
        let mut excess = self.empty_blocks().saturating_sub(keep).min(max);
        let mut gone = Vec::new();
        for slot in &mut self.blocks {
            if excess == 0 { break; }
            if slot.as_ref().is_some_and(|b| b.used_to == 0 && b.held == 0 && b.free.whole(self.size) && now.saturating_sub(b.since) >= age) {
                let block = slot.take().expect("checked occupied block");
                gone.push(block.memory);
                excess -= 1;
            }
        }
        gone
    }

    /// Makes the pieces that rested long enough (or whose submissions are
    /// buried) free, and lets go of empty blocks past `limit`.
    pub(super) fn reclaim(&mut self, now: u64, buried: u64, limit: usize, sweep: bool) {
        self.reclaim_with_policy(now, buried, limit, sweep, strict_now(), ready_scan(), sweep && fenced_sweep());
    }

    /// Counts only pieces blocked behind a non-ready FIFO front that could
    /// already retire by their GPU fence (or their time-only REST). This is a
    /// bound on reclaimable pieces, not necessarily on whole OS heap blocks.
    pub(super) fn fenced_behind_front(&self, now: u64, buried: u64) -> (u64, u64) {
        self.fenced_behind_front_with_mode(now, buried, strict_now() || ready_scan())
    }

    fn fenced_behind_front_with_mode(&self, now: u64, buried: u64, strict: bool) -> (u64, u64) {
        // The sweep first drains the ready prefix. Count fence-ready pieces
        // behind the first actual blocker, including an expired strict fence.
        self.resting.iter()
            .skip_while(|&&(at, after, _)| retirement_ready(at, after, now, buried, strict))
            .skip(1)
            .filter(|&&(at, after, _)| retirement_ready(at, after, now, buried, true))
            .fold((0, 0), |(count, bytes), &(_, _, piece)| (count + 1, bytes + piece.len))
    }

    #[cfg(test)]
    fn reclaim_with_mode(&mut self, now: u64, buried: u64, limit: usize, sweep: bool, strict: bool, scan: bool) {
        self.reclaim_with_policy(now, buried, limit, sweep, strict, scan, false);
    }

    #[allow(clippy::too_many_arguments)]
    fn reclaim_with_policy(&mut self, now: u64, buried: u64, limit: usize, sweep: bool, strict: bool, scan: bool, fenced: bool) {
        let any = self.retire_with_policy(now, buried, sweep, strict, scan, fenced);
        self.trim_empty(limit, sweep || any);
    }

    fn retire_with_policy(&mut self, now: u64, buried: u64, sweep: bool, strict: bool, scan: bool, fenced: bool) -> bool {
        // Out-of-order reclamation never uses the old time-only fallback for
        // placed resources. `ONLY_REST` staging pieces still use their timer.
        let strict = strict || scan;
        let is_ready = |at: u64, after: u64| retirement_ready(at, after, now, buried, strict);
        let mut any = false;
        while let Some(&(at, after, piece)) = self.resting.front()
            && is_ready(at, after)
        {
            self.resting.pop_front();
            self.resting_bytes -= piece.len;
            if let Some(block) = self.blocks[piece.block].as_mut() {
                block.free.give(piece.start, piece.len);
                any |= block.free.whole(self.size);
            }
        }
        if (scan || fenced) && sweep && !self.resting.is_empty() {
            // A front piece may be waiting on an older GPU submission while
            // later pieces are already buried. The sweep runs once a second,
            // not at each allocation, and releases no unburied GPU piece.
            let blocks = &mut self.blocks;
            let resting_bytes = &mut self.resting_bytes;
            self.resting.retain(|&(at, after, piece)| {
                // A bypass may never reuse a GPU piece on the old REST-only
                // fallback: its actual submission must have retired.
                let eligible = retirement_ready(at, after, now, buried, true);
                if !eligible {
                    return true;
                }
                *resting_bytes -= piece.len;
                if let Some(block) = blocks[piece.block].as_mut() {
                    block.free.give(piece.start, piece.len);
                    any |= block.free.whole(self.size);
                }
                false
            });
        }
        any
    }

    fn trim_empty(&mut self, limit: usize, trim: bool) {
        // (Without a piece given back too, once there is less room.)
        let most = limit.min(self.most);
        let previous = std::mem::replace(&mut self.spare, most);
        if trim || most < previous {
            let mut spare = 0;
            for block in &mut self.blocks {
                if block.as_ref().is_some_and(|b| b.free.whole(self.size)) {
                    spare += 1;
                    if spare > most {
                        *block = None;
                    }
                }
            }
        }
    }

    pub(super) fn blocks(&self) -> usize {
        self.blocks.iter().flatten().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_virgin_trim_preserves_used_and_recent_blocks() {
        let mut pool = Pool::sized(64, 1024);
        let used = pool.take(512, 1, 1, 0, 64, || Some(1)).unwrap();
        pool.give(used.piece, 2, ONLY_REST);
        pool.reclaim(REST + 2, 0, 64, true);
        pool.add(2, 0, 1);
        pool.add(3, 0, 2);
        pool.add(4, 0, REST + 20);
        assert_eq!(pool.empty_blocks(), 4);
        assert_eq!(pool.virgin_blocks(), 3);
        assert_eq!(pool.take_cold_virgin(REST + 25, 10, 2, 1), [2]);
        assert_eq!(pool.take_cold_virgin(REST + 25, 10, 2, 8), [3]);
        assert_eq!(pool.take_cold_virgin(REST + 25, 10, 0, 8), []);
        assert_eq!(pool.empty_blocks(), 2);
        assert_eq!(pool.virgin_blocks(), 1);
        let reused = pool.take(512, 1, REST + 25, 0, 64, || None).unwrap();
        assert_eq!(reused.memory, 1);
        assert!(reused.again);
    }

    const SPARE: usize = 2;
    const SPARE_KEPT: usize = 64;
    const STAGING_KEPT: usize = SPARE;

    #[test]
    fn ranges_are_cut_aligned_and_join_again() {
        let mut r = Ranges::new(1024);
        assert_eq!(r.take(100, 64), Some(0));
        assert_eq!(r.take(100, 64), Some(128));
        assert_eq!(r.take(28, 4), Some(100));
        assert_eq!(r.take(2000, 4), None);
        r.give(128, 100);
        r.give(0, 100);
        assert!(!r.whole(1024));
        r.give(100, 28);
        assert!(r.whole(1024));
    }

    #[test]
    fn a_piece_goes_in_the_smallest_range_it_fits() {
        const K: u64 = 1 << 10;
        let mut free = Ranges::new(1 << 20);
        assert_eq!(free.take(512 * K, 65536), Some(0));
        assert_eq!(free.take(64 * K, 65536), Some(512 * K));
        assert_eq!(free.take(64 * K, 65536), Some(576 * K));
        assert_eq!(free.take(64 * K, 65536), Some(640 * K));
        free.give(576 * K, 64 * K);
        free.give(0, 512 * K);
        assert_eq!(free.take(64 * K, 65536), Some(576 * K));
    }

    #[test]
    fn lasting_staging_pieces_apart_keep_few_blocks() {
        let held = |size: u64, apart: bool| {
            let mut passing: Pool<u64> = Pool::sized(STAGING_KEPT, size);
            let mut lasting: Pool<u64> = Pool::sized(STAGING_KEPT, size);
            let (mut now, mut made) = (0, 0);
            let (mut coming, mut kept) = (VecDeque::new(), 0u64);
            for i in 0..4000u64 {
                let len = (128 << 10) * (1 + i % 7);
                let lasts = i % 40 == 0;
                let pool = if lasts && apart { &mut lasting } else { &mut passing };
                let make = || {
                    made += 1;
                    Some(made)
                };
                let t = pool.take(len, 512, now, 0, SPARE, make).unwrap();
                if lasts {
                    kept += t.piece.len;
                } else {
                    coming.push_back(t.piece);
                }
                if coming.len() > 400 {
                    passing.give(coming.pop_front().unwrap(), now, ONLY_REST);
                }
                now += 10;
            }
            for p in coming {
                passing.give(p, now, ONLY_REST);
            }
            passing.reclaim(now + REST, 0, SPARE, false);
            ((passing.blocks() + lasting.blocks()) as u64 * size, kept)
        };
        let (together, kept) = held(BLOCK, false);
        assert!(together > 3 * kept, "one pool: {} MB for {} MB kept", together >> 20, kept >> 20);
        let (apart, _) = held(8 << 20, true);
        assert!(apart <= kept + (8 << 20) * (1 + STAGING_KEPT as u64), "apart: {} MB for {} MB kept", apart >> 20, kept >> 20);
    }

    #[test]
    fn a_piece_goes_in_the_block_with_the_smallest_fitting_hole() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let a = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        let b = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(2)).unwrap().piece;
        let c = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(3)).unwrap().piece;
        let e = pool.take(BLOCK / 2 - (1 << 20), 65536, 0, 0, SPARE, || None).unwrap().piece;
        assert_eq!((a.block, b.block, c.block, e.block), (0, 0, 1, 1));
        pool.give(a, 0, ONLY_REST);
        pool.reclaim(REST, 0, SPARE, false);
        let d = pool.take(1 << 20, 65536, REST, 0, SPARE, || None).unwrap().piece;
        assert_eq!(d.block, 1);
    }

    #[test]
    fn a_sparse_block_is_cut_from_last() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let mb = 1u64 << 20;
        let a = pool.take(30 * mb, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        let b = pool.take(30 * mb, 65536, 0, 0, SPARE, || Some(2)).unwrap().piece;
        let c = pool.take(mb, 65536, 0, 0, SPARE, || Some(3)).unwrap().piece;
        let d = pool.take(30 * mb, 65536, 0, 0, SPARE, || Some(4)).unwrap().piece;
        let d2 = pool.take(30 * mb, 65536, 0, 0, SPARE, || None).unwrap().piece;
        assert_eq!((a.block, b.block, c.block, d.block, d2.block), (0, 0, 0, 1, 1));
        pool.give(a, 0, ONLY_REST);
        pool.give(b, 0, ONLY_REST);
        pool.reclaim(REST, 0, SPARE, false);
        // Block 0 holds 1 MiB, with 3 MiB free at its end: the smallest
        // range that fits 2 MiB, as before.
        let e = pool.take(2 * mb, 65536, REST, 0, SPARE, || None).unwrap().piece;
        assert_eq!(e.block, 0);
        pool.give(e, REST, ONLY_REST);
        pool.reclaim(2 * REST, 0, SPARE, false);
        // With the line above what it holds, block 1 (60 MiB, 4 MiB free) has its turn
        // though its range is larger; with nothing else fitting, block 0 again.
        pool.avoid_below = 16 * mb;
        let f = pool.take(2 * mb, 65536, 2 * REST, 0, SPARE, || None).unwrap().piece;
        assert_eq!(f.block, 1);
        let g = pool.take(30 * mb, 65536, 2 * REST, 0, SPARE, || None).unwrap().piece;
        assert_eq!(g.block, 0);
    }

    #[test]
    fn a_piece_no_submission_still_reads_is_free_before_it_rested() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let a = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        let b = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(2)).unwrap().piece;
        pool.give(a, 0, 0);
        pool.give(b, 0, ONLY_REST);
        let c = pool.take(BLOCK / 2, 65536, 1, 0, SPARE, || Some(3)).unwrap().piece;
        assert_eq!((c.block, c.start), (a.block, a.start));
        let d = pool.take(BLOCK / 2, 65536, 1, 0, SPARE, || Some(4)).unwrap().piece;
        assert_ne!(d.block, b.block);
    }

    #[test]
    fn a_piece_with_an_unburied_submission_must_not_be_freed_by_time_alone() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let piece = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        pool.give(piece, 0, 100);
        pool.reclaim_with_mode(REST, 99, SPARE, false, true, false);
        assert_eq!(pool.resting.len(), 1, "the piece's submission boundary is not yet buried");
        pool.reclaim_with_mode(REST + 1, 100, SPARE, false, true, false);
        assert!(pool.resting.is_empty(), "burial releases the piece");
    }

    #[test]
    fn default_pool_rest_policy_is_unchanged() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let piece = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        pool.give(piece, 0, 100);
        pool.reclaim_with_mode(REST, 99, SPARE, false, false, false);
        assert!(pool.resting.is_empty(), "the default retains the original timed fallback");
    }

    #[test]
    fn strictly_fenced_pool_still_reuses_only_rest_and_buried_pieces() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let piece = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        pool.give(piece, 0, ONLY_REST);
        pool.reclaim_with_mode(REST - 1, 0, SPARE, false, true, false);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim_with_mode(REST, 0, SPARE, false, true, false);
        assert!(pool.resting.is_empty(), "time releases unfenced pieces");

        let piece = pool.take(BLOCK / 2, 65536, REST, 0, SPARE, || None).unwrap().piece;
        pool.give(piece, REST, 100);
        pool.reclaim_with_mode(REST + 1, 100, SPARE, false, true, false);
        assert!(pool.resting.is_empty(), "burial does not wait for the rest timer");
    }

    /// Deterministic 1 GiB scenario at the real two-spare-block pressure cap:
    /// a failed placement's time-only piece at the front must not prevent
    /// buried resources in other blocks from releasing their complete heaps.
    #[test]
    fn compaction_only_uses_a_fuller_ripe_existing_block() {
        let mut pool = Pool::sized(0, 64);
        let source = pool.add(1u32, 0, 0);
        let target = pool.add(2u32, 0, 0);
        let unripe = pool.add(3u32, 10, 0);
        for (i, used) in [(source, 16), (target, 32), (unripe, 40)] {
            let b = pool.blocks[i].as_mut().unwrap();
            assert_eq!(b.free.take(used, 1), Some(0));
            b.held = used;
            b.used_to = used;
        }
        let ripe = Ripe { started: 10, finished: 5, ahead: 1 };
        assert!(pool.take_fuller(source, 17, 1, ripe).is_none());
        let moved = pool.take_fuller(source, 16, 1, ripe).unwrap();
        assert_eq!((moved.piece.block, moved.piece.start, moved.memory), (target, 32, 2));
        assert_eq!(pool.held(source), 16);
        assert_eq!(pool.blocks(), 3);
        assert!(pool.take_fuller(target, 16, 1, ripe).is_none());
    }

    #[test]
    fn ready_scan_frees_buried_blocks_behind_a_resting_failed_creation() {
        let fill = || {
            let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
            let mut next = 0u32;
            let mut pieces = Vec::new();
            for _ in 0..38 {
                let taken = pool
                    .take(BLOCK / 2, 65536, 0, 0, SPARE, || {
                        next += 1;
                        Some(next)
                    })
                    .expect("all pieces fit");
                pieces.push(taken.piece);
            }
            assert_eq!(pool.blocks(), 19);
            pool.give(pieces[0], 0, ONLY_REST);
            for piece in &pieces[1..] {
                pool.give(*piece, 0, 1);
            }
            pool
        };
        let mut old = fill();
        let mut scanning = fill();
        // Before REST, the failed creation blocks FIFO even though later
        // resources are buried. The failed piece itself is not reusable yet.
        old.reclaim_with_mode(REST - 1, 1, SPARE, true, true, false);
        scanning.reclaim_with_mode(REST - 1, 1, SPARE, true, false, true);
        assert_eq!(old.blocks(), 19);
        assert_eq!(scanning.blocks(), SPARE + 1);
        assert_eq!((old.blocks() - scanning.blocks()) as u64 * BLOCK, 1024 << 20);
        assert_eq!(scanning.resting.len(), 1);
        assert_eq!(scanning.resting_bytes(), BLOCK / 2);
        // It stays while its timer is pending, regardless of the GPU fence.
        scanning.reclaim_with_mode(REST - 1, 100, SPARE, true, false, true);
        assert_eq!(scanning.blocks(), SPARE + 1);
        scanning.reclaim_with_mode(REST, 100, SPARE, true, false, true);
        assert_eq!(scanning.blocks(), SPARE);
    }

    #[test]
    fn fenced_sweep_reclaims_buried_tail_without_time_only_reuse_of_gpu_pieces() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let a = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        let b = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(2)).unwrap().piece;
        let c = pool.take(BLOCK / 2, 65536, 0, 0, SPARE, || Some(3)).unwrap().piece;
        pool.give(a, REST, ONLY_REST);
        pool.give(b, 0, 1);
        pool.give(c, 0, 10);
        assert_eq!(pool.fenced_behind_front(REST + 1, 1), (1, BLOCK / 2));
        pool.reclaim_with_policy(REST + 1, 1, SPARE, false, false, false, true);
        assert_eq!(pool.resting.len(), 3, "only sweeps look behind the head");
        pool.reclaim_with_policy(REST + 1, 1, SPARE, true, false, false, true);
        assert_eq!(pool.resting.len(), 2);
        assert_eq!(pool.resting_bytes(), BLOCK);
        assert_eq!(pool.fenced_behind_front(REST + 1, 1), (0, 0));
        // c has already rested longer than REST, but its GPU fence has not
        // retired. A bypass must not treat that timer as permission to reuse.
        pool.reclaim_with_policy(REST + 2, 1, SPARE, true, false, false, true);
        assert_eq!(pool.resting.len(), 2);
        pool.reclaim_with_policy(REST + 2, 10, SPARE, true, false, false, true);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim_with_policy(2 * REST, 10, SPARE, true, false, false, true);
        assert!(pool.resting.is_empty());
    }

    #[test]
    fn retire_audit_skips_ready_prefix_and_respects_strict_fences() {
        let mut pool: Pool<u32> = Pool::new(0);
        let mut pieces = Vec::new();
        for n in 0..4 {
            pieces.push(pool.take(BLOCK / 2, 65536, 0, 0, 0, || Some(n)).unwrap().piece);
        }
        pool.give(pieces[0], 0, 1);
        pool.give(pieces[1], 0, 10);
        pool.give(pieces[2], 0, 1);
        pool.give(pieces[3], REST, ONLY_REST);
        assert_eq!(pool.fenced_behind_front_with_mode(REST + 1, 1, false), (0, 0));
        assert_eq!(pool.fenced_behind_front_with_mode(REST + 1, 1, true), (1, BLOCK / 2));
        pool.reclaim_with_policy(REST + 1, 1, 0, true, true, false, true);
        assert_eq!(pool.resting.len(), 2);
        assert_eq!(pool.fenced_behind_front_with_mode(REST + 1, 1, true), (0, 0));
        assert_eq!(pool.fenced_behind_front_with_mode(2 * REST, 1, true), (1, BLOCK / 2));
    }

    #[test]
    fn ready_scan_preserves_unsubmitted_staging_rest_and_is_sweep_only() {
        let mut pool: Pool<u32> = Pool::new(0);
        let a = pool.take(BLOCK / 2, 65536, 0, 0, 0, || Some(1)).unwrap().piece;
        let b = pool.take(BLOCK / 2, 65536, 0, 0, 0, || None).unwrap().piece;
        pool.give(a, 0, 100);
        pool.give(b, 0, ONLY_REST);
        pool.reclaim_with_mode(REST + 1, 1, 0, false, false, true);
        assert_eq!(pool.resting.len(), 2, "no O(n) scan on the allocation path");
        pool.reclaim_with_mode(REST - 1, 1, 0, true, false, true);
        assert_eq!(pool.resting.len(), 2, "rest-only piece was not eligible");
        pool.reclaim_with_mode(REST + 1, 1, 0, true, false, true);
        assert_eq!(pool.resting.len(), 1, "staging may retire by time alone");
        assert_eq!(pool.resting_bytes(), BLOCK / 2);
        assert_eq!(pool.blocks(), 1, "the unburied placed piece keeps its heap");
    }

    #[test]
    fn a_block_counts_the_bytes_its_pieces_hold() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let a = pool.take(BLOCK / 4, 65536, 0, 0, SPARE, || Some(1)).unwrap().piece;
        let b = pool.take(BLOCK / 8, 65536, 0, 0, SPARE, || Some(2)).unwrap().piece;
        assert_eq!(a.block, b.block);
        assert_eq!(pool.held(a.block), BLOCK / 4 + BLOCK / 8);
        pool.give(a, 0, ONLY_REST);
        assert_eq!(pool.held(b.block), BLOCK / 8);
        pool.give(b, 0, ONLY_REST);
        assert_eq!(pool.held(b.block), 0);
        assert_eq!(pool.held(99), 0);
    }

    #[test]
    fn without_room_for_a_block_a_piece_is_cut_from_the_holes_or_not_at_all() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let taken: Vec<Piece> = (0..64).map(|_| pool.take(2 << 20, 65536, 0, 0, SPARE, make).unwrap().piece).collect();
        assert_eq!(pool.blocks(), 2);
        for p in taken.iter().filter(|p| p.block == 0 && (4 << 20..8 << 20).contains(&p.start)) {
            pool.give(*p, 0, ONLY_REST);
        }
        pool.give(*taken.iter().find(|p| p.block == 1 && p.start == 4 << 20).unwrap(), 0, ONLY_REST);
        pool.reclaim(REST, 0, SPARE, false);
        let before = made.get();
        let p = pool.take_ripe(4 << 20, 65536, REST, 0, SPARE, Ripe::ALL, false, make).unwrap().piece;
        assert_eq!((p.block, p.start), (0, 4 << 20));
        let p = pool.take_ripe(2 << 20, 65536, REST, 0, SPARE, Ripe::ALL, false, make).unwrap().piece;
        assert_eq!((p.block, p.start), (1, 4 << 20));
        assert!(pool.take_ripe(2 << 20, 65536, REST, 0, SPARE, Ripe::ALL, false, make).is_none());
        assert_eq!((made.get(), pool.blocks()), (before, 2));
        let p = pool.take_ripe(2 << 20, 65536, REST, 0, SPARE, Ripe::ALL, true, make).unwrap().piece;
        assert_eq!(p.block, 2);
    }

    #[test]
    fn a_failed_block_is_not_retried_for_each_small_upload() {
        let mut pool: Pool<u32> = Pool::new(2);
        let calls = std::cell::Cell::new(0);
        let refuse = || {
            calls.set(calls.get() + 1);
            None
        };
        for size in [704008, 179720, 179720, 24080, 48648, 524288, 89616, 351760] {
            assert!(pool.take(size, 512, 12, 0, SPARE, refuse).is_none());
        }
        assert_eq!(calls.get(), 1);
        assert!(pool.take(24080, 512, 1012, 0, SPARE, || Some(1)).is_some());
    }

    #[test]
    fn zero_spare_budget_reuses_retired_block_before_trimming() {
        let mut pool = Pool::new(STAGING_KEPT);
        let a = pool.take(BLOCK / 2, 512, 0, 0, SPARE, || Some(1)).unwrap();
        let b = pool.take(BLOCK / 2, 512, 0, 0, SPARE, || None).unwrap();
        pool.give(a.piece, 0, ONLY_REST);
        pool.give(b.piece, 0, ONLY_REST);
        let never_grow = || panic!("a free range must not require a new block");
        assert!(pool.take_ripe(BLOCK / 2, 512, REST - 1, 0, 0, Ripe::ALL, false, never_grow).is_none());
        assert_eq!(pool.blocks(), 1, "resting block must remain alive");
        pool.add(2, 0, 0);
        let reused = pool.take(BLOCK / 2, 512, REST, 0, 0, never_grow).unwrap();
        assert_eq!(reused.memory, 1);
        assert!(reused.again);
        assert_eq!(pool.blocks(), 1, "other empty blocks must still be trimmed");
        pool.give(reused.piece, REST, ONLY_REST);
        pool.reclaim(2 * REST, 0, 0, true);
        assert_eq!(pool.blocks(), 0, "the idle sweep still keeps zero spares");
    }

    #[test]
    fn zero_spares_preserves_ripe_large_allocations_without_prefetch() {
        let mut pool = Pool::new(SPARE);
        let ripe = Ripe { started: 1, finished: 0, ahead: 2 };
        let calls = std::cell::Cell::new(0);
        let make = || {
            calls.set(calls.get() + 1);
            Some(calls.get())
        };
        // A required allocation larger than half a block still succeeds,
        // but its normal ahead allocation must not run under pressure.
        let live = pool.take_ripe(BLOCK, 1, 0, 0, 0, ripe, true, make).unwrap();
        assert_eq!((live.piece.len, calls.get(), pool.blocks()), (BLOCK, 1, 1));
        assert!(live.unripe);
        // Once budget returns, the same production path replenishes spares.
        let _ = pool.take_ripe(BLOCK, 1, 1, 1, SPARE, ripe, true, make).unwrap();
        assert_eq!((calls.get(), pool.blocks()), (3, 3));
    }

    #[test]
    fn pressure_suspends_inline_ahead_without_restricting_demand() {
        let mut pool = Pool::new(SPARE);
        let ripe = Ripe { started: 1, finished: 0, ahead: 2 };
        let calls = std::cell::Cell::new(0);
        let make = || {
            calls.set(calls.get() + 1);
            Some(calls.get())
        };
        // The host's pressure policy delegates ahead growth to the worker,
        // whose target is zero. The existing spare limit need not be zero.
        pool.ahead_apart = true;
        let a = pool.take_ripe(BLOCK, 1, 0, 0, SPARE, ripe, true, make).unwrap();
        let b = pool.take_ripe(BLOCK, 1, 0, 0, SPARE, ripe, true, make).unwrap();
        assert_eq!((calls.get(), pool.empty_blocks()), (2, 0));
        assert_ne!(a.piece.block, b.piece.block);
        assert!(a.unripe && b.unripe);
        pool.ahead_apart = false;
        let _ = pool.take_ripe(BLOCK, 1, 1, 1, SPARE, ripe, true, make).unwrap();
        assert_eq!((calls.get(), pool.empty_blocks()), (4, 1));
    }

    #[test]
    fn inline_ahead_respects_a_lower_spare_limit() {
        let mut pool = Pool::new(SPARE);
        let ripe = Ripe { started: 0, finished: 0, ahead: 4 };
        let calls = std::cell::Cell::new(0);
        let make = || {
            calls.set(calls.get() + 1);
            Some(calls.get())
        };
        let _ = pool.take_ripe(BLOCK / 2, 1, 0, 0, 1, ripe, true, make).unwrap();
        let _ = pool.take_ripe(BLOCK / 2, 1, 0, 0, 1, ripe, true, make).unwrap();
        assert_eq!((calls.get(), pool.empty_blocks()), (2, 1));
    }

    #[test]
    fn completed_ahead_creation_obeys_current_target_without_touching_live_blocks() {
        let mut pool = Pool::new(SPARE);
        let live = pool.take(BLOCK / 2, 1, 0, 0, SPARE, || Some(1)).unwrap();
        assert_eq!(pool.add_ahead(2, 1, 1, 0), Some(2));
        assert_eq!(pool.blocks(), 1);
        assert_eq!(pool.held(live.piece.block), BLOCK / 2);
        assert_eq!(pool.add_ahead(3, 1, 2, 1), None);
        assert_eq!(pool.add_ahead(4, 1, 3, 1), Some(4));
        assert_eq!(pool.empty_blocks(), 1);
        assert_eq!(pool.blocks(), 2);
    }

    #[test]
    fn zero_spare_budget_keeps_unburied_ranges_out_of_the_cut() {
        let mut pool = Pool::new(SPARE);
        let a = pool.take(BLOCK / 2, 512, 0, 0, SPARE, || Some(1)).unwrap();
        let b = pool.take(BLOCK / 2, 512, 0, 0, SPARE, || None).unwrap();
        pool.give(a.piece, 0, 10);
        pool.give(b.piece, 0, 10);
        let never_grow = || panic!("unexpected block creation");
        assert!(pool.take_ripe(BLOCK / 2, 512, 1, 9, 0, Ripe::ALL, false, never_grow).is_none());
        assert_eq!(pool.blocks(), 1);
        let reused = pool.take(BLOCK / 2, 512, 1, 10, 0, never_grow).unwrap();
        assert_eq!(reused.memory, 1);
        assert!(reused.again);
    }

    #[test]
    fn budget_tick_reclaims_idle_blocks_without_reusing_live_or_resting_pieces() {
        let mut pool = Pool::new(STAGING_KEPT);
        let held = pool.take(BLOCK / 2, 1, 0, 0, SPARE, || Some(1)).unwrap().piece;
        let resting = pool.take(BLOCK / 2, 1, 0, 0, SPARE, || Some(2)).unwrap().piece;
        pool.give(resting, 0, ONLY_REST);
        for i in 0..12 {
            pool.add(i, 0, 0);
        }
        pool.reclaim(0, 0, SPARE_KEPT, true);
        assert_eq!(pool.blocks(), STAGING_KEPT + 1);
        pool.reclaim(REST - 1, 0, SPARE, true);
        assert_eq!(pool.blocks(), SPARE + 1);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim(REST, 0, 0, true);
        assert_eq!(pool.blocks(), 1);
        assert!(pool.resting.is_empty());
        pool.give(held, REST, ONLY_REST);
        pool.reclaim(2 * REST, 0, 0, true);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn pieces_never_overlap_and_rest_before_they_are_used_again() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut taken: Vec<Piece> = Vec::new();
        for i in 0..500u64 {
            let t = pool.take(65536 * (1 + i % 7), 65536, 0, 0, SPARE, make).unwrap();
            assert!(!t.again);
            assert!(taken.iter().all(|q| q.block != t.piece.block || t.piece.start + t.piece.len <= q.start || q.start + q.len <= t.piece.start));
            taken.push(t.piece);
        }
        let blocks = pool.blocks();
        assert!(blocks >= 2);
        let first = taken[0];
        pool.give(first, 10, ONLY_REST);
        let p = pool.take(first.len, 65536, 10 + REST - 1, 0, SPARE, make).unwrap().piece;
        assert_ne!((p.block, p.start), (first.block, first.start));
        let q = pool.take(first.len, 65536, 10 + REST, 0, SPARE, make).unwrap();
        assert_eq!((q.piece.block, q.piece.start, q.again), (first.block, first.start, true));
        for p in taken.drain(1..).chain([p, q.piece]) {
            pool.give(p, 20, ONLY_REST);
        }
        pool.reclaim(20 + REST, 0, SPARE, false);
        assert_eq!(pool.blocks(), blocks.min(SPARE));
        assert!(pool.take(BLOCK, 65536, 30, 0, SPARE, make).is_none());
        let mut none: Pool<u32> = Pool::new(SPARE);
        assert!(none.take(65536, 65536, 0, 0, SPARE, || None).is_none());
    }

    #[test]
    fn pieces_come_from_blocks_older_than_the_lists_that_run() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2 };
        let take = |pool: &mut Pool<u64>, ripe| pool.take_ripe(BLOCK / 2, 65536, 0, 0, SPARE, ripe, true, make).unwrap().memory;
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 2);
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 3);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(made.get(), 4);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(7, 4)), 4);
        assert_eq!(take(&mut pool, at(7, 5)), 4);
        assert_eq!(pool.take_ripe(BLOCK, 65536, 0, 0, SPARE, at(8, 7), true, make).unwrap().memory, 5);
        let n = made.get();
        assert_eq!(pool.take(BLOCK / 2, 65536, 0, 0, SPARE, make).unwrap().memory, 6);
        assert_eq!(made.get(), n);
        assert!(pool.take(BLOCK, 65536, 0, 0, SPARE, make).is_none());
    }
}
