//! Sharded page-write journal (`Notes`, `Shard`, `Held`, `Ahead`) and lock-free
//! recent-write table (`RECENT`), isolated from Win32 write-watch / VEH guards
//! so the sharding and ordering invariants can be tested independently.

use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasherDefault;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{PAGE, PARTS, WHOLE, parts_on};

/// The pages of a part of the journal ([`Notes`]): pieces of
/// `1 << SHARD_SHIFT` pages (64 MiB), every [`SHARDS`]th piece in one part.
pub(super) const SHARD_SHIFT: u32 = 10;
/// The parts: a bit each in a `u64` ([`shards_of`]).
pub(super) const SHARDS: usize = 64;

pub(super) fn shard_of(page: usize) -> usize {
    (page >> SHARD_SHIFT) % SHARDS
}

/// The parts that hold pages `[first, last)`, a bit each.
pub(super) fn shards_of(first: usize, last: usize) -> u64 {
    if first >= last {
        return 0;
    }
    let (a, b) = (first >> SHARD_SHIFT, (last - 1) >> SHARD_SHIFT);
    if b - a + 1 >= SHARDS {
        return u64::MAX;
    }
    (a..=b).fold(0, |m, piece| m | 1 << (piece % SHARDS))
}

/// The parts that hold `pages`, a bit each.
pub(super) fn shards_of_pages(pages: impl IntoIterator<Item = usize>) -> u64 {
    pages.into_iter().fold(0, |m, page| m | 1 << shard_of(page))
}

/// A page's number, spread.
#[derive(Default)]
pub(super) struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// Numbers the askings; 0 is "never".
pub(super) static ASKED: AtomicU64 = AtomicU64::new(0);

/// Per page, by its number modulo the length (pages 4 GiB apart share one),
/// the highest number any note in the journal gave it ([`Shard::note`]):
/// whether a page may have been noted since some asking is told without the
/// journal's locks ([`noted_since`]). 512 KiB.
static RECENT: [AtomicU64; 1 << 16] = [const { AtomicU64::new(0) }; 1 << 16];

/// [`RECENT`] one level up: per group of `1 << GROUP_SHIFT` pages (256 KiB), by
/// the group's number modulo the length, the highest number any note gave a
/// page of the group. Never below the table of pages for any page of the
/// group (both are raised by [`Shard::note`], aliases only raise it), so a
/// group at or below a number holds no page above it. 32 KiB.
static RECENT_GROUPS: [AtomicU64; 1 << 12] = [const { AtomicU64::new(0) }; 1 << 12];
const GROUP_SHIFT: u32 = 6;

/// The number of the latest asking so far.
pub(crate) fn asked_now() -> u64 {
    ASKED.load(Ordering::SeqCst)
}

/// Whether a page of `[start, end)` may have been noted in the journal with
/// a number above `since` (`true` also when the range is too long to look).
/// No lock is taken.
pub(crate) fn noted_since(start: usize, end: usize, since: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if crate::toggled_off!("VICTORY_CLEAN_FAST") {
        // (Up to 4 GiB: more groups than the table has only come round to it
        // again, which raises the answer and never lowers it.)
        return (last - first) >> GROUP_SHIFT > 1 << 14 || noted_since_grouped(first, last, since);
    }
    if last - first > RECENT.len() {
        return true;
    }
    (first..last).any(|page| RECENT[page % RECENT.len()].load(Ordering::SeqCst) > since)
}

/// [`noted_since`] of pages `[first, last)` with `VICTORY_CLEAN_FAST`: the
/// whole groups inside the range are read from [`RECENT_GROUPS`], one load
/// for 64 pages, and only the pages at its ends from [`RECENT`]. The answer
/// is the one the page walk gives, or `true` where it says `false`: a group
/// holds a note above `since` that is of a page outside the range. A span a
/// refresh looks at is mostly clean, so that costs a rare copy's question,
/// never a missed write (a note raises its group before the part's lock is let
/// go, as it does its page).
fn noted_since_grouped(first: usize, last: usize, since: u64) -> bool {
    let width = 1usize << GROUP_SHIFT;
    let (inner_from, inner_to) = (first.div_ceil(width), last >> GROUP_SHIFT);
    if inner_from >= inner_to {
        return (first..last).any(|page| RECENT[page % RECENT.len()].load(Ordering::SeqCst) > since);
    }
    let page = |page: usize| RECENT[page % RECENT.len()].load(Ordering::SeqCst) > since;
    (first..inner_from * width).any(page)
        || (inner_from..inner_to).any(|g| RECENT_GROUPS[g % RECENT_GROUPS.len()].load(Ordering::SeqCst) > since)
        || (inner_to * width..last).any(page)
}

pub(super) fn next_asking() -> u64 {
    ASKED.fetch_add(1, Ordering::Relaxed) + 1
}

/// A part of [`Notes`].
pub(super) struct Shard {
    /// Page number → the asking that last found it written.
    pub(super) written: BTreeMap<usize, u64>,
    /// The largest asking in `written`: a part none of whose notes is above
    /// a floor is skipped without a walk ([`Notes::all_below`]).
    max_written: u64,
    /// The same for each of a page's sixteen 4 KiB parts, where known.
    parts: HashMap<usize, [u64; PARTS], BuildHasherDefault<PageHash>>,
}

impl Shard {
    pub(super) const fn new() -> Shard {
        Shard { written: BTreeMap::new(), max_written: 0, parts: HashMap::with_hasher(BuildHasherDefault::new()) }
    }

    /// Page `page` was found written by asking `now`: the parts in `parts`
    /// (a bit each). The asking that found it written before (0: none).
    pub(super) fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        let before = match self.written.entry(page) {
            std::collections::btree_map::Entry::Occupied(mut e) => {
                let prev = *e.get();
                if now > prev {
                    e.insert(now);
                }
                prev
            }
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(now);
                0
            }
        };
        self.max_written = self.max_written.max(now);
        // Before the part's lock is let go: who reads the part after this
        // finds the number here too ([`noted_since`]). Guard with an Acquire
        // load so sorted runs in the same 4 MiB group do not hammer the same
        // cache line with redundant locked RMWs.
        let recent = &RECENT[page % RECENT.len()];
        if recent.load(Ordering::Acquire) < now {
            recent.fetch_max(now, Ordering::SeqCst);
        }
        // (The group's too, whether the switch for it is on or not: it may
        // be turned on while the title runs.)
        let group = &RECENT_GROUPS[(page >> GROUP_SHIFT) % RECENT_GROUPS.len()];
        if group.load(Ordering::Acquire) < now {
            group.fetch_max(now, Ordering::SeqCst);
        }
        if parts == WHOLE || !parts_on() {
            if now >= before {
                self.parts.remove(&page);
            } else if let Some(all) = self.parts.get_mut(&page) {
                all.iter_mut().for_each(|at| *at = (*at).max(now));
            }
            return before;
        }
        let all = self.parts.entry(page).or_insert([before; PARTS]);
        for (k, at) in all.iter_mut().enumerate() {
            if parts >> k & 1 != 0 {
                *at = (*at).max(now);
            }
        }
        before
    }

    /// Appends the notes of pages `[from, to)` of this part that are above
    /// `floor`, in page order (`VICTORY_ASK_PRUNE`). A part, and a group of
    /// `1 << GROUP_SHIFT` pages in it, whose highest note is at or below the
    /// floor holds none and is not walked: those two numbers are raised by
    /// every note ([`Shard::note`]), under the part's lock that the caller holds,
    /// and never lowered, so each is at or above any note it covers.
    fn push_above(&self, from: usize, to: usize, floor: u64, out: &mut Vec<(usize, u64)>) {
        if self.max_written <= floor {
            return;
        }
        let mut at = from;
        while at < to {
            let group = at >> GROUP_SHIFT;
            let end = to.min((group + 1) << GROUP_SHIFT);
            if RECENT_GROUPS[group % RECENT_GROUPS.len()].load(Ordering::SeqCst) > floor {
                out.extend(self.written.range(at..end).filter(|&(_, &w)| w > floor).map(|(&p, &w)| (p, w)));
            }
            at = end;
        }
    }

    /// Exact boolean query: skip groups whose published maximum is at or
    /// below the common floor, and join adjacent dirty groups into one tree
    /// walk. The shard is held throughout; group aliases may raise the
    /// maximum but cannot hide one of this shard's notes.
    fn all_below_grouped(&self, from: usize, to: usize, floor: u64, mut maximum: impl FnMut(usize) -> u64, mut pred: impl FnMut(usize, u64) -> bool) -> bool {
        if self.max_written <= floor {
            return true;
        }
        let end_of = |at: usize| to.min(((at >> GROUP_SHIFT) + 1) << GROUP_SHIFT);
        let mut at = from;
        while at < to {
            let mut end = end_of(at);
            if maximum(at >> GROUP_SHIFT) <= floor {
                at = end;
                continue;
            }
            while end < to && maximum(end >> GROUP_SHIFT) > floor {
                end = end_of(end);
            }
            if !self.written.range(at..end).all(|(&p, &w)| w <= floor || pred(p, w)) {
                return false;
            }
            at = end;
        }
        true
    }

    /// The parts of `page` written by an asking after `taken`.
    pub(super) fn parts_since(&self, page: usize, taken: u64) -> u16 {
        match self.parts.get(&page) {
            Some(all) => all.iter().enumerate().filter(|(_, at)| **at > taken).fold(0, |m, (k, _)| m | 1 << k),
            None => WHOLE,
        }
    }
}

/// The pages' notes, in parts of their own, each under a lock of its own.
pub(super) struct Notes([RwLock<Shard>; SHARDS]);

impl Notes {
    pub(super) const fn new() -> Notes {
        Notes([const { RwLock::new(Shard::new()) }; SHARDS])
    }

    /// The part of `page`, with the journal held alone.
    fn shard_mut(&mut self, page: usize) -> &mut Shard {
        self.0[shard_of(page)].get_mut().unwrap_or_else(|e| e.into_inner())
    }

    /// A part to read, the journal held shared or alone.
    fn read(&self, shard: usize) -> std::sync::RwLockReadGuard<'_, Shard> {
        if let Ok(s) = self.0[shard].try_read() {
            return s;
        }
        let began = std::time::Instant::now();
        let s = self.0[shard].read().unwrap_or_else(|e| e.into_inner());
        PORT7.waited_part(began);
        s
    }

    /// See [`Shard::note`]; the journal held alone.
    pub(super) fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        self.shard_mut(page).note(page, parts, now)
    }

    /// See [`Shard::parts_since`].
    pub(super) fn parts_since(&self, page: usize, taken: u64) -> u16 {
        self.read(shard_of(page)).parts_since(page, taken)
    }

    /// The notes of pages `[first, last)` in page order, `each` of them
    /// until it says no: whether it never did. A part at a time.
    pub(super) fn each(&self, first: usize, last: usize, mut each: impl FnMut(usize, u64) -> bool) -> bool {
        match scan_pieces(first, last) {
            Some(pieces) => pieces.into_iter().all(|(from, to)| {
                let s = self.read(shard_of(from));
                s.written.range(from..to).all(|(&p, &w)| each(p, w))
            }),
            None => {
                let mut all: Vec<(usize, u64)> = Vec::new();
                for shard in 0..SHARDS {
                    all.extend(self.read(shard).written.range(first..last).map(|(&p, &w)| (p, w)));
                }
                all.sort_unstable();
                all.into_iter().all(|(p, w)| each(p, w))
            }
        }
    }

    /// [`Notes::each`] for a test that cannot fail on a note at or below
    /// `floor` (and does not depend on the order): a part whose largest note
    /// is at or below it is not walked (`VICTORY_NOTES_MAX`, ported from
    /// maren-halv/VIctory-Fast 79a92c7).
    pub(super) fn all_below(&self, first: usize, last: usize, floor: u64, mut pred: impl FnMut(usize, u64) -> bool) -> bool {
        if first >= last {
            return true;
        }
        match scan_pieces(first, last) {
            Some(pieces) => pieces.into_iter().all(|(from, to)| {
                let s = self.read(shard_of(from));
                s.max_written <= floor || s.written.range(from..to).all(|(&p, &w)| w <= floor || pred(p, w))
            }),
            None => (0..SHARDS).all(|shard| {
                let s = self.read(shard);
                s.max_written <= floor || s.written.range(first..last).all(|(&p, &w)| w <= floor || pred(p, w))
            }),
        }
    }

    /// Same predicate as all_below, using the already published group
    /// maxima for bounded ranges. Large ranges retain the old shard walk.
    pub(super) fn all_below_grouped(&self, first: usize, last: usize, floor: u64, mut pred: impl FnMut(usize, u64) -> bool) -> bool {
        let Some(pieces) = piece_iter(first, last) else {
            return self.all_below(first, last, floor, pred);
        };
        let mut pieces = pieces;
        pieces.all(|(from, to)| {
            self.read(shard_of(from)).all_below_grouped(
                from, to, floor,
                |group| RECENT_GROUPS[group % RECENT_GROUPS.len()].load(Ordering::SeqCst),
                &mut pred,
            )
        })
    }

    /// The notes of pages `[first, last)` in page order. A part at a time.
    pub(super) fn range(&self, first: usize, last: usize) -> Vec<(usize, u64)> {
        let mut out = Vec::new();
        self.range_above_into(first, last, 0, &mut out);
        out
    }

    /// [`Notes::range`] with only the notes above `floor` (all of them for 0).
    #[cfg(test)]
    pub(super) fn range_above(&self, first: usize, last: usize, floor: u64) -> Vec<(usize, u64)> {
        let mut out = Vec::new();
        self.range_above_into(first, last, floor, &mut out);
        out
    }

    /// Exact range answer into caller-owned storage. Keep the same shard
    /// acquisition order and large-range sorted fallback as `range`.
    pub(super) fn range_above_into(&self, first: usize, last: usize, floor: u64, out: &mut Vec<(usize, u64)>) {
        out.clear();
        if let Some(pieces) = scan_pieces(first, last) {
            for (from, to) in pieces {
                let s = self.read(shard_of(from));
                if floor == 0 {
                    out.extend(s.written.range(from..to).map(|(&p, &w)| (p, w)));
                } else {
                    s.push_above(from, to, floor, out);
                }
            }
        } else {
            for shard in 0..SHARDS {
                out.extend(self.read(shard).written.range(first..last).filter(|&(_, &w)| floor == 0 || w > floor).map(|(&p, &w)| (p, w)));
            }
            out.sort_unstable();
        }
    }

    /// Boolean-only observation: no temporary vector and no order-dependent
    /// predicate. The caller must not acquire any locks from the predicate.
    pub(super) fn any(&self, first: usize, last: usize, mut pred: impl FnMut(usize, u64) -> bool) -> bool {
        if let Some(pieces) = piece_iter(first, last) {
            pieces.into_iter().any(|(from, to)| self.read(shard_of(from)).written.range(from..to).any(|(&p, &w)| pred(p, w)))
        } else {
            (0..SHARDS).any(|s| self.read(s).written.range(first..last).any(|(&p, &w)| pred(p, w)))
        }
    }

    /// The parts `shards` (a bit each), held until dropped: for writing
    /// (`write`) or reading. Taken in ascending shard order to prevent deadlock.
    pub(super) fn hold(&self, shards: u64, write: bool) -> Held<'_> {
        let mut held = Held { shards, read: Vec::new(), write: Vec::new() };
        let mut m = shards;
        while m != 0 {
            let shard = m.trailing_zeros() as usize;
            m &= m - 1;
            let lock = &self.0[shard];
            if write {
                let guard = match lock.try_write() {
                    Ok(g) => g,
                    Err(_) => {
                        let began = std::time::Instant::now();
                        let g = lock.write().unwrap_or_else(|e| e.into_inner());
                        PORT7.waited_part(began);
                        g
                    }
                };
                held.write.push(guard);
            } else {
                held.read.push(self.read(shard));
            }
        }
        held
    }
}

/// The pieces of pages `[first, last)` in page order, each in one part;
/// `None` for a range of more pieces than is worth walking.
fn piece_iter(first: usize, last: usize) -> Option<impl Iterator<Item = (usize, usize)>> {
    let pieces = if first >= last {
        0..0
    } else {
        let (a, b) = (first >> SHARD_SHIFT, (last - 1) >> SHARD_SHIFT);
        if b - a >= 4 * SHARDS {
            return None;
        }
        a..b + 1
    };
    Some(pieces.map(move |piece| (first.max(piece << SHARD_SHIFT), last.min((piece + 1) << SHARD_SHIFT))))
}

pub(super) fn pieces(first: usize, last: usize) -> Option<Vec<(usize, usize)>> {
    piece_iter(first, last).map(Iterator::collect)
}

/// Keep the old allocation on the control arm. Both paths walk the same
/// monotonically ordered intervals and acquire exactly the same shards.
fn scan_pieces(first: usize, last: usize) -> Option<impl Iterator<Item = (usize, usize)>> {
    let (mut old, mut new) = if super::scan_reuse() {
        (None, Some(piece_iter(first, last)?))
    } else {
        (Some(pieces(first, last)?.into_iter()), None)
    };
    Some(std::iter::from_fn(move || match &mut old {
        Some(old) => old.next(),
        None => new.as_mut().and_then(Iterator::next),
    }))
}

/// Parts of [`Notes`] held ([`Notes::hold`]).
pub(super) struct Held<'a> {
    shards: u64,
    read: Vec<std::sync::RwLockReadGuard<'a, Shard>>,
    write: Vec<std::sync::RwLockWriteGuard<'a, Shard>>,
}

impl Held<'_> {
    fn place(&self, page: usize) -> usize {
        let shard = shard_of(page);
        assert!(self.shards >> shard & 1 != 0, "page {page:#x}: its part is not held");
        (self.shards & ((1u64 << shard) - 1)).count_ones() as usize
    }

    fn shard(&self, page: usize) -> &Shard {
        let at = self.place(page);
        if self.write.is_empty() { &self.read[at] } else { &self.write[at] }
    }

    /// See [`Shard::note`]; held for writing.
    pub(super) fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        let at = self.place(page);
        self.write[at].note(page, parts, now)
    }

    /// [`Notes::range_above`] of parts held.
    #[cfg(test)]
    pub(super) fn range_above(&self, first: usize, last: usize, floor: u64) -> Vec<(usize, u64)> {
        let mut out = Vec::new();
        self.range_above_into(first, last, floor, &mut out);
        out
    }

    /// The notes of pages `[first, last)` in page order; their parts held.
    #[cfg(test)]
    pub(super) fn range(&self, first: usize, last: usize) -> Vec<(usize, u64)> {
        let mut out = Vec::new();
        self.range_above_into(first, last, 0, &mut out);
        out
    }

    /// Same snapshot while all required parts remain held.
    pub(super) fn range_above_into(&self, first: usize, last: usize, floor: u64, out: &mut Vec<(usize, u64)>) {
        out.clear();
        if let Some(pieces) = scan_pieces(first, last) {
            for (from, to) in pieces {
                let s = self.shard(from);
                if floor == 0 {
                    out.extend(s.written.range(from..to).map(|(&p, &w)| (p, w)));
                } else {
                    s.push_above(from, to, floor, out);
                }
            }
        } else {
            let mut append = |s: &Shard| {
                out.extend(s.written.range(first..last).filter(|&(_, &w)| floor == 0 || w > floor).map(|(&p, &w)| (p, w)));
            };
            if self.write.is_empty() {
                self.read.iter().for_each(|s| append(s));
            } else {
                self.write.iter().for_each(|s| append(s));
            }
            out.sort_unstable();
        }
    }
}

/// The page ranges of `Journal::ahead`, by their starts, and for each the
/// furthest end of it and those before it. The ordinary single-range lookup
/// is O(log n). The optional continuous-cover lookup stays within this asking.
pub(super) struct Ahead {
    ranges: Vec<(usize, usize)>,
    most: Vec<usize>,
}

impl Ahead {
    pub(super) const fn new() -> Ahead {
        Ahead { ranges: Vec::new(), most: Vec::new() }
    }

    pub(super) fn set(&mut self, mut ranges: Vec<(usize, usize)>) {
        ranges.sort_unstable();
        self.most.clear();
        let mut most = 0;
        self.most.extend(ranges.iter().map(|r| {
            most = most.max(r.1);
            most
        }));
        self.ranges = ranges;
    }

    pub(super) fn clear(&mut self) {
        self.ranges.clear();
        self.most.clear();
    }

    pub(super) fn take(&mut self) -> Vec<(usize, usize)> {
        self.most.clear();
        std::mem::take(&mut self.ranges)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// The ranges, by their starts.
    pub(super) fn ranges(&self) -> &[(usize, usize)] {
        &self.ranges
    }

    /// Whether this asking holds pages `[first, last)`. `VICTORY_ASK_AHEAD_COVER=1`
    /// (off, read once, A/B-able) also accepts continuous coverage by several
    /// successful intervals of this one asking. They have the same journal
    /// number; no intervals from another standing asking are combined.
    pub(super) fn holds(&self, first: usize, last: usize) -> bool {
        self.holds_with_cover(first, last, || crate::asked_for!("VICTORY_ASK_AHEAD_COVER"))
    }

    pub(super) fn holds_with_cover(&self, first: usize, last: usize, cover: impl FnOnce() -> bool) -> bool {
        let n = self.ranges.partition_point(|r| r.0 <= first);
        if n == 0 {
            return false;
        }
        let mut end = self.most[n - 1];
        if end >= last {
            return true;
        }
        if end < first || !cover() {
            return false;
        }
        // Only successful asks are in ranges; crossing an uncovered page
        // would invent an answer. Stop at the first gap. No query, journal
        // stamp, mapping invalidation or fence policy is changed here.
        for &(a, b) in &self.ranges[n..] {
            if a > end {
                break;
            }
            end = end.max(b);
            if end >= last {
                #[cfg(feature = "diagnostics")]
                AHEAD_COVER_HITS.fetch_add(1, Ordering::Relaxed);
                return true;
            }
        }
        false
    }
}

/// Continuous-cover lookups that would have missed the single-interval
/// predicate. This counts lookups, not proven avoided kernel calls.
#[cfg(feature = "diagnostics")]
pub(super) static AHEAD_COVER_HITS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Whether this thread is the submitting lane ("victory-submit").
    static ON_LANE: bool = std::thread::current().name() == Some("victory-submit");
}

/// Named counters for renderer port #7's sharded journal.
pub(super) struct Port7Stats {
    pub(super) alone: AtomicU64,
    pub(super) alone_waits: AtomicU64,
    pub(super) alone_wait_ns: AtomicU64,
    pub(super) read_waits: AtomicU64,
    pub(super) read_wait_ns: AtomicU64,
    pub(super) lane_waits: AtomicU64,
    pub(super) lane_wait_ns: AtomicU64,
    pub(super) skipped: AtomicU64,
    pub(super) shared_notes: AtomicU64,
    pub(super) part_waits: AtomicU64,
    pub(super) part_wait_ns: AtomicU64,
}

impl Port7Stats {
    const fn new() -> Self {
        Self {
            alone: AtomicU64::new(0),
            alone_waits: AtomicU64::new(0),
            alone_wait_ns: AtomicU64::new(0),
            read_waits: AtomicU64::new(0),
            read_wait_ns: AtomicU64::new(0),
            lane_waits: AtomicU64::new(0),
            lane_wait_ns: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            shared_notes: AtomicU64::new(0),
            part_waits: AtomicU64::new(0),
            part_wait_ns: AtomicU64::new(0),
        }
    }

    pub(super) fn waited_alone(&self, began: std::time::Instant) {
        let ns = began.elapsed().as_nanos() as u64;
        self.alone_waits.fetch_add(1, Ordering::Relaxed);
        self.alone_wait_ns.fetch_add(ns, Ordering::Relaxed);
        self.maybe_lane(ns);
    }

    pub(super) fn waited_read(&self, began: std::time::Instant) {
        let ns = began.elapsed().as_nanos() as u64;
        self.read_waits.fetch_add(1, Ordering::Relaxed);
        self.read_wait_ns.fetch_add(ns, Ordering::Relaxed);
        self.maybe_lane(ns);
    }

    pub(super) fn waited_part(&self, began: std::time::Instant) {
        let ns = began.elapsed().as_nanos() as u64;
        self.part_waits.fetch_add(1, Ordering::Relaxed);
        self.part_wait_ns.fetch_add(ns, Ordering::Relaxed);
    }

    fn maybe_lane(&self, ns: u64) {
        if ON_LANE.with(|l| *l) {
            self.lane_waits.fetch_add(1, Ordering::Relaxed);
            self.lane_wait_ns.fetch_add(ns, Ordering::Relaxed);
        }
    }

    pub(super) fn take(&self) -> Port7Counts {
        let swap = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
        Port7Counts {
            alone: swap(&self.alone),
            alone_waits: swap(&self.alone_waits),
            alone_wait_ns: swap(&self.alone_wait_ns),
            read_waits: swap(&self.read_waits),
            read_wait_ns: swap(&self.read_wait_ns),
            lane_waits: swap(&self.lane_waits),
            lane_wait_ns: swap(&self.lane_wait_ns),
            skipped: swap(&self.skipped),
            shared_notes: swap(&self.shared_notes),
            part_waits: swap(&self.part_waits),
            part_wait_ns: swap(&self.part_wait_ns),
        }
    }
}

pub(super) static PORT7: Port7Stats = Port7Stats::new();

/// Renderer port #7's journal counts, taken ([`crate::port_journal::line`]).
pub(crate) struct Port7Counts {
    alone: u64,
    alone_waits: u64,
    alone_wait_ns: u64,
    read_waits: u64,
    read_wait_ns: u64,
    lane_waits: u64,
    lane_wait_ns: u64,
    skipped: u64,
    shared_notes: u64,
    part_waits: u64,
    part_wait_ns: u64,
}

pub(crate) fn port_journal_counts() -> Port7Counts {
    PORT7.take()
}

impl Port7Counts {
    /// For the line, per frame.
    pub(crate) fn per_frame(&self, frames: f64) -> String {
        let n = |v: u64| v as f64 / frames;
        let ms = |v: u64| v as f64 / 1e6 / frames;
        format!(
            "the lane waited for its lock {:.1} times, {:.2} ms; all threads waited to take it alone {:.1} times ({:.2} ms) of {:.1} \
             takings alone, shared {:.1} times ({:.2} ms); {:.1} takings alone found needless, {:.1} notings done shared, {:.1} waits \
             for a part ({:.2} ms)",
            n(self.lane_waits),
            ms(self.lane_wait_ns),
            n(self.alone_waits),
            ms(self.alone_wait_ns),
            n(self.alone),
            n(self.read_waits),
            ms(self.read_wait_ns),
            n(self.skipped),
            n(self.shared_notes),
            n(self.part_waits),
            ms(self.part_wait_ns),
        )
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;

    #[test]
    fn group_query_matches_tree_with_ragged_ranges_and_alias_overestimates() {
        // Local state: no interference with the global RECENT tables.
        let mut shard = Shard::new();
        for p in 0..(8 << GROUP_SHIFT) {
            let w = if p / 64 == 2 || p / 64 == 3 || p / 64 == 6 { 20 + p as u64 % 5 } else { 4 };
            shard.written.insert(p, w);
            shard.max_written = shard.max_written.max(w);
        }
        for (from, to) in [(0, 512), (7, 509), (127, 130), (128, 256), (0, 64), (380, 450), (66, 66)] {
            for floor in [0, 4, 12, 20, 24, 30] {
                for alias in [false, true] {
                    let maximum = |g: usize| {
                        let high = shard.written.range(g * 64..(g + 1) * 64).map(|(_, &w)| w).max().unwrap_or(0);
                        if alias && g % 2 == 1 { high.max(100) } else { high }
                    };
                    let mut visits = Vec::new();
                    let actual = shard.all_below_grouped(from, to, floor, maximum, |p, w| {
                        visits.push((p, w));
                        true
                    });
                    assert!(actual);
                    let expected: Vec<_> = shard.written.range(from..to).filter(|&(_, &w)| w > floor).map(|(&p, &w)| (p, w)).collect();
                    assert_eq!(visits, expected);
                    for fail in [from, from + (to - from) / 2, to] {
                        let expected = shard.written.range(from..to).all(|(&p, &w)| w <= floor || p != fail);
                        assert_eq!(shard.all_below_grouped(from, to, floor, maximum, |p, _| p != fail), expected);
                    }
                }
            }
        }
    }

    /// Puts back the slots of both tables a test raised.
    fn put_back(raised: &mut Vec<(usize, usize)>) {
        for (a, g) in raised.drain(..) {
            RECENT[a].store(0, Ordering::SeqCst);
            RECENT_GROUPS[g].store(0, Ordering::SeqCst);
        }
    }

    /// The grouped look answers `true` wherever the page walk does, and
    /// `false` for a clean range. (The numbers are far above any asking's and
    /// the slots are put back to 0, so no other test hears of them.)
    #[test]
    fn grouped_noted_since_never_says_false_where_the_walk_says_true() {
        const HIGH: u64 = u64::MAX / 2;
        let base = 0x3_1234_5000usize;
        let mut raised = Vec::new();
        let note = |raised: &mut Vec<(usize, usize)>, page: usize| {
            let (a, g) = (page % RECENT.len(), (page >> GROUP_SHIFT) % RECENT_GROUPS.len());
            RECENT[a].fetch_max(HIGH + 1, Ordering::SeqCst);
            RECENT_GROUPS[g].fetch_max(HIGH + 1, Ordering::SeqCst);
            raised.push((a, g));
        };
        let walk = |first: usize, last: usize| (first..last).any(|p| RECENT[p % RECENT.len()].load(Ordering::SeqCst) > HIGH);
        // 40 whole groups with ragged ends, clean.
        let (first, last) = (base + 5, base + 5 + 40 * 64 + 17);
        assert!(!walk(first, last) && !noted_since_grouped(first, last, HIGH));
        // A note in the first partial page, in an inner group, in the last page.
        for page in [first, base + 64 * 7 + 3, last - 1] {
            note(&mut raised, page);
            assert!(walk(first, last) && noted_since_grouped(first, last, HIGH), "page {page:#x}");
            put_back(&mut raised);
        }
        // A note in a group the range holds only part of, outside the range:
        // the ends are walked by page, so neither look sees it.
        note(&mut raised, last + 3);
        assert!(!walk(first, last) && !noted_since_grouped(first, last, HIGH));
        put_back(&mut raised);
        // A range too short to hold a whole group is walked.
        assert!(!noted_since_grouped(base + 3, base + 9, HIGH));
    }
}
