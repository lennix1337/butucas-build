//! Slot bookkeeping of a host heap: the per-slot words (`Slots`, `Made`), the dynamic slots handed out
//! to lists in stripes, and the sweep that lets free slots go (`dynamic`, `release`, `let_go_*`).
//! Runs on the list threads (`victory-list-*`) and the submit thread; the title's threads only name slots.
//! Must not make views here, and must not take a lock other threads need every frame for long.
//! Neighbours: `kept.rs` (the kept resources of a slot), `queue.rs`, `keep.rs`.

use super::*;

/// A set of a heap's slots, a bit for each: no lock (a pass that went through
/// a set of 70,000 under its lock kept everyone who writes slots waiting for
/// 5 ms of a frame, timeline thin-6).
#[derive(Default)]
pub(super) struct Slots(Vec<std::sync::atomic::AtomicU64>);

impl Slots {
    pub(super) fn new(count: usize) -> Self {
        let mut bits = Vec::new();
        bits.resize_with(count.div_ceil(64), Default::default);
        Slots(bits)
    }

    pub(super) fn put(&self, slot: u32) {
        if let Some(bits) = self.0.get(slot as usize / 64) {
            bits.fetch_or(1 << (slot % 64), std::sync::atomic::Ordering::AcqRel);
        }
    }

    /// Whether it may be there: a slot past the set's end (a set made
    /// empty, as a queue's in tests) may.
    pub(super) fn has(&self, slot: u32) -> bool {
        self.0
            .get(slot as usize / 64)
            .is_none_or(|bits| bits.load(std::sync::atomic::Ordering::Acquire) & (1 << (slot % 64)) != 0)
    }

    /// Whether it was there.
    pub(super) fn remove(&self, slot: u32) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let bit = 1 << (slot % 64);
        self.0.get(slot as usize / 64).is_some_and(|bits| {
            bits.load(Acquire) & bit != 0 && bits.fetch_and(!bit, AcqRel) & bit != 0
        })
    }

    fn of(n: usize, mut bits: u64, out: &mut Vec<u32>, which: &impl Fn(u32) -> bool) {
        while bits != 0 {
            let slot = n as u32 * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            if which(slot) {
                out.push(slot);
            }
        }
    }

    /// Those that `which` says, in order.
    pub(super) fn all(&self, which: impl Fn(u32) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            Self::of(n, bits.load(std::sync::atomic::Ordering::Acquire), &mut out, &which);
        }
        out
    }

    /// Those with `slot % parts == part`, in order, `parts` a divisor of 64: a mask a word, so that the fifteen
    /// sixteenths that are not asked for cost nothing.
    pub(super) fn part(&self, part: u32, parts: u32) -> Vec<u32> {
        debug_assert!(parts > 0 && 64 % parts == 0 && part < parts);
        let mask = (part..64).step_by(parts as usize).fold(0u64, |mask, bit| mask | 1 << bit);
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            Self::of(n, bits.load(std::sync::atomic::Ordering::Acquire) & mask, &mut out, &|_| true);
        }
        out
    }

    /// All of them, and none is left.
    pub(super) fn take(&self) -> Vec<u32> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            if bits.load(Acquire) != 0 {
                Self::of(n, bits.swap(0, AcqRel), &mut out, &|_| true);
            }
        }
        out
    }
}

/// The record each slot of a heap was last made from, and a lock for every
/// few hundredth of the slots: whoever makes a slot holds its lock, and no
/// other.
///
/// One lock for the heap was what everything of a frame waited for once the
/// lists were translated by threads of ours: half of what those did, two
/// thirds of the heaps' records and half of the pass over the buffer views
/// (profile thin-2).
pub(super) struct Made {
    keys: SlotKeys,
    fixed_spread: Option<bool>,
    locks: [PaddedLock; Self::LOCKS],
    /// Slots whose card descriptor is still to be written from one made aside
    /// (`behind.rs`), as (slot, which making). Any publication of the slot
    /// takes its entries out: what it wrote is newer, under the same record
    /// too. A leaf lock, taken under the slot's.
    aside: Mutex<std::collections::BTreeSet<(u32, u64)>>,
    /// The entries of `aside`, so a publication looks only while there are
    /// any. Relaxed: whoever added a slot's entry held the slot's lock.
    asided: std::sync::atomic::AtomicUsize,
}

/// A lock on a cache line of its own. A mutex is 8 bytes, so eight of the
/// neighbouring slots' locks sat on one line, and every lock and unlock by
/// one thread took the line from the thread at the next slot's lock (the
/// make's lock is the top of the descriptor passes' own time in the profile
/// of 29/11, in the aside, views, heap-sync and title threads alike). Only
/// where the locks lie in memory changes (32 KiB, not 4); which lock a slot
/// takes does not.
#[repr(align(64))]
struct PaddedLock(Mutex<()>);

impl Made {
    pub(super) const LOCKS: usize = 512;

    pub(super) fn new(count: usize, compact: bool) -> Self {
        let keys = SlotKeys::new(count, compact);
        // Packed writes are read-modify-write under this lock. In an AB
        // build the spread switch can change while another writer holds the
        // old shard: freeze its mapping for this heap, not for dense heaps.
        let fixed_spread = matches!(&keys, SlotKeys::Compact { .. }).then(spread_locks);
        Made {
            keys,
            fixed_spread,
            locks: [const { PaddedLock(Mutex::new(())) }; Self::LOCKS],
            aside: Mutex::default(),
            asided: Default::default(),
        }
    }

    /// The lock slot `index` is made under. Neighbours have different ones
    /// (unless [`spread_locks`]: then the slots are spread over the locks by
    /// a hash of their index).
    fn lock(&self, index: u32) -> std::sync::MutexGuard<'_, ()> {
        self.locks[self.shard(index)].0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The number of the lock slot `index` is made under.
    pub(super) fn shard(&self, index: u32) -> usize {
        if self.fixed_spread.unwrap_or_else(spread_locks) { Self::spread(index) } else { index as usize % Self::LOCKS }
    }

    /// Acquires shard lock `shard` directly (callers taking multiple shards must lock in strictly ascending shard order).
    pub(super) fn lock_shard(&self, shard: usize) -> std::sync::MutexGuard<'_, ()> {
        self.locks[shard].0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The top nine bits of a multiple: a run of slots with any step (the
    /// pass over the buffer views looks at every sixteenth) falls on all of
    /// the locks, not on `LOCKS / step` of them.
    pub(super) fn spread(index: u32) -> usize {
        (index.wrapping_mul(0x9E37_79B1) >> (32 - Self::LOCKS.trailing_zeros())) as usize
    }

    /// [`Made::lock`], for the diagnostics line that says who held the lock
    /// a slow make waited for (`site`: where it is taken, an index of
    /// `slowmake`'s `HOLDERS`).
    pub(super) fn lock_as(&self, site: usize, index: u32) -> std::sync::MutexGuard<'_, ()> {
        #[cfg(feature = "diagnostics")]
        {
            let shard = self.shard(index);
            let before = crate::slowmake::holder(shard);
            let started = std::time::Instant::now();
            let guard = self.lock(index);
            crate::slowmake::held_by(shard, site, before, started.elapsed());
            guard
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            let _ = site;
            self.lock(index)
        }
    }

    pub(super) fn get(&self, index: u32) -> Option<u64> {
        self.keys.get(index as usize, false)
    }

    pub(super) fn quick(&self, index: u32) -> Option<u64> {
        self.keys.get(index as usize, true)
    }

    /// Prefetch the cache line holding slot `index`'s quick-mirror key into L1.
    #[inline]
    pub(super) fn prefetch_quick(&self, index: u32) {
        #[cfg(target_arch = "x86_64")]
        {
            let ptr = match &self.keys {
                SlotKeys::Dense { quick, .. } => quick.get(index as usize).map(std::ptr::from_ref),
                SlotKeys::Compact { words, .. } => words.get(index as usize).map(std::ptr::from_ref),
            };
            if let Some(p) = ptr {
                // SAFETY: `p` points to a live `AtomicU64` in `self.keys`;
                // `_mm_prefetch` is a non-faulting hint.
                unsafe {
                    std::arch::x86_64::_mm_prefetch(p.cast(), std::arch::x86_64::_MM_HINT_T0);
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = index;
    }

    /// Under the slot's lock.
    pub(super) fn set(&self, index: u32, key: u64) {
        self.written_over(index);
        self.keys.set(index as usize, false, key);
    }

    /// Under the slot's lock.
    pub(super) fn set_quick(&self, index: u32, key: u64) {
        self.keys.set(index as usize, true, key);
    }

    /// The listed mirror has already copied the descriptor and retained its
    /// resource. Both words are ready to publish, under the slot lock.
    pub(super) fn publish(&self, index: u32, key: u64) {
        self.written_over(index);
        self.keys.publish(index as usize, key);
    }

    /// [`Made::set`] for a descriptor made aside: the card's slot is written
    /// later, by making `making`. Earlier ones still to be written stay: the
    /// lists between their point and the later one read them. Under the
    /// slot's lock.
    pub(super) fn set_aside(&self, index: u32, key: u64, making: u64) {
        let mut due: Vec<u64> = self.written_over(index);
        self.set(index, key);
        due.push(making);
        let mut aside = self.aside.lock().unwrap_or_else(|e| e.into_inner());
        aside.extend(due.into_iter().map(|m| (index, m)));
        self.asided.store(aside.len(), Ordering::Relaxed);
    }

    /// Whether making `making` is still to write slot `index`, which it then
    /// no longer is. Under the slot's lock.
    pub(super) fn aside_due(&self, index: u32, making: u64) -> bool {
        let mut aside = self.aside.lock().unwrap_or_else(|e| e.into_inner());
        let due = aside.remove(&(index, making));
        self.asided.store(aside.len(), Ordering::Relaxed);
        due
    }

    /// Takes out what was still to be written to slot `index`, and returns it.
    fn written_over(&self, index: u32) -> Vec<u64> {
        if self.asided.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }
        let mut aside = self.aside.lock().unwrap_or_else(|e| e.into_inner());
        let due: Vec<u64> = aside.range((index, 0)..=(index, u64::MAX)).map(|&(_, m)| m).collect();
        for &m in &due {
            aside.remove(&(index, m));
        }
        self.asided.store(aside.len(), Ordering::Relaxed);
        due
    }
}

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
struct KeyPair {
    made: AtomicU64,
    quick: AtomicU64,
}

impl KeyPair {
    fn field(&self, quick: bool) -> &AtomicU64 {
        if quick { &self.quick } else { &self.made }
    }
}

/// The two publication words often hold the same key. With
/// VICTORY_DESCRIPTOR_KEY_COMPACT=1 (off, fixed at heap creation), equal
/// valid keys and small made-only keys occupy one word, with kind 3 reserved
/// for the made-only representation and permanent exception indices.
/// The exceptions preserve *both* exact words, including differing nonzero
/// values during publication. Nothing is truncated to fit. The existing slot
/// lock serializes writes; readers still take no slot lock. Exceptions are
/// allocated densely by promotion order, not by descriptor index: scattered
/// exceptions no longer materialize pages of unrelated pairs.
enum SlotKeys {
    Dense { made: Vec<AtomicU64>, quick: Vec<AtomicU64> },
    Compact { words: Vec<AtomicU64>, extra: KeptSlots<KeyPair>, counts: CompactCounts },
}

/// Live compact heaps only: heaps, slots, primary+directory bytes, allocated
/// exception pages, slots backed by those pages, permanently promoted slots.
/// No counter is touched by a lookup or ordinary packed write.
static KEY_COMPACT_LIVE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

#[derive(Default)]
struct CompactCounts {
    next: std::sync::atomic::AtomicUsize,
    pages: AtomicU64,
    resident: AtomicU64,
    promoted: AtomicU64,
}

impl CompactCounts {
    fn page(&self, slots: usize) {
        self.pages.fetch_add(1, Ordering::Relaxed);
        self.resident.fetch_add(slots as u64, Ordering::Relaxed);
        KEY_COMPACT_LIVE[3].fetch_add(1, Ordering::Relaxed);
        KEY_COMPACT_LIVE[4].fetch_add(slots as u64, Ordering::Relaxed);
    }

    fn promote(&self) {
        self.promoted.fetch_add(1, Ordering::Relaxed);
        KEY_COMPACT_LIVE[5].fetch_add(1, Ordering::Relaxed);
    }
}

/// O(1) at the existing meter boundary. Concurrent heap creation, promotion
/// or retirement can straddle loads; counts are exact once quiescent. These
/// are allocation payload bytes, NOT allocator overhead or private commit.
pub(crate) fn key_compact_line() {
    let heaps = KEY_COMPACT_LIVE[0].load(Ordering::Relaxed);
    if heaps == 0 {
        return;
    }
    let [_, slots, base, pages, resident, promoted] = KEY_COMPACT_LIVE.each_ref().map(|n| n.load(Ordering::Relaxed));
    let exception_bytes = resident * std::mem::size_of::<KeyPair>() as u64;
    tracing::info!(heaps, slots, primary_and_directory_bytes = base, pages, resident, promoted,
        exception_bytes, compact_payload_bytes = base + exception_bytes,
        dense_reference_bytes = slots * 2 * std::mem::size_of::<AtomicU64>() as u64,
        "descriptor key backing: live compact heaps (noncoherent snapshot)");
}

impl Drop for SlotKeys {
    fn drop(&mut self) {
        if let Self::Compact { words, extra, counts } = self {
            // Last owner: no more readers or writers of this heap.
            let values = [1, words.len() as u64,
                (words.capacity() * std::mem::size_of::<AtomicU64>() + extra.directory_bytes()) as u64,
                counts.pages.load(Ordering::Relaxed), counts.resident.load(Ordering::Relaxed),
                counts.promoted.load(Ordering::Relaxed)];
            for (counter, value) in KEY_COMPACT_LIVE.iter().zip(values) {
                counter.fetch_sub(value, Ordering::Relaxed);
            }
        }
    }
}

impl SlotKeys {
    const EXTRA: u64 = 0xf000_0000_0000_0000;
    const LOW: u64 = (1 << 60) - 1;

    fn exception(word: u64) -> Option<usize> {
        (word & Self::EXTRA == Self::EXTRA).then_some((word & Self::LOW) as usize)
    }

    fn pack(made: u64, quick: u64) -> Option<u64> {
        let kind = made >> 62;
        if kind >= 3 {
            return None;
        }
        if made == quick {
            return Some(made);
        }
        if quick == 0 && made & (3 << 60) == 0 {
            return Some((3 << 62) | (kind << 60) | (made & Self::LOW));
        }
        None
    }

    fn unpack(word: u64) -> (u64, u64) {
        debug_assert!(Self::exception(word).is_none());
        if word >> 62 != 3 {
            (word, word)
        } else {
            ((((word >> 60) & 3) << 62) | (word & Self::LOW), 0)
        }
    }

    fn new(count: usize, compact: bool) -> Self {
        let words = || (0..count).map(|_| AtomicU64::new(0)).collect();
        // Do not compact tiny heaps where the directory alone consumes
        // the entire theoretical saving, even without an exception.
        if compact && (count as u64) <= Self::LOW + 1
            && KeptSlots::<KeyPair>::directory_bytes_for(count) < count * std::mem::size_of::<AtomicU64>() {
            let words: Vec<AtomicU64> = words();
            let extra = KeptSlots::new(count, true);
            let base = words.capacity() * std::mem::size_of::<AtomicU64>() + extra.directory_bytes();
            KEY_COMPACT_LIVE[1].fetch_add(count as u64, Ordering::Relaxed);
            KEY_COMPACT_LIVE[2].fetch_add(base as u64, Ordering::Relaxed);
            KEY_COMPACT_LIVE[0].fetch_add(1, Ordering::Relaxed);
            Self::Compact { words, extra, counts: CompactCounts::default() }
        } else {
            Self::Dense { made: words(), quick: words() }
        }
    }

    fn get(&self, index: usize, quick: bool) -> Option<u64> {
        match self {
            Self::Dense { made, quick: fast } => Some((if quick { fast } else { made }).get(index)?.load(Ordering::Acquire)),
            Self::Compact { words, extra, .. } => {
                let word = words.get(index)?.load(Ordering::Acquire);
                if let Some(pair) = Self::exception(word) {
                    Some(extra.get(pair).expect("published key pair").field(quick).load(Ordering::Acquire))
                } else {
                    let (made, fast) = Self::unpack(word);
                    Some(if quick { fast } else { made })
                }
            }
        }
    }

    /// Under the existing slot lock. Publish an initialized pair before its
    /// index; never return a promoted slot to the packed representation.
    /// A reader which saw an index therefore cannot race reuse of its pair.
    fn set(&self, index: usize, quick: bool, key: u64) {
        match self {
            Self::Dense { made, quick: fast } => {
                if let Some(word) = (if quick { fast } else { made }).get(index) {
                    word.store(key, Ordering::Release);
                }
            }
            Self::Compact { words, extra, counts } => {
                let Some(word) = words.get(index) else { return };
                let old = word.load(Ordering::Relaxed);
                if let Some(pair) = Self::exception(old) {
                    extra.get(pair).expect("published key pair").field(quick).store(key, Ordering::Release);
                    return;
                }
                let (mut made, mut fast) = Self::unpack(old);
                if quick { fast = key; } else { made = key; }
                if let Some(packed) = Self::pack(made, fast) {
                    word.store(packed, Ordering::Release);
                } else {
                    // Each slot can promote once under its existing lock. Thus
                    // the append-only index cannot exceed the descriptor count.
                    // Other slots may initialize the same page concurrently;
                    // OnceLock publishes stable default pairs before use.
                    let at = counts.next.fetch_add(1, Ordering::Relaxed);
                    let pair = extra.get_or_init_with(at, |slots| counts.page(slots)).expect("in-range key pair");
                    pair.made.store(made, Ordering::Relaxed);
                    pair.quick.store(fast, Ordering::Relaxed);
                    word.store(Self::EXTRA | at as u64, Ordering::Release);
                    counts.promote();
                }
            }
        }
    }

    /// Publish equal ready keys after the listed mirror has completed.
    /// Dense and promoted slots retain the original two-store sequence;
    /// a packed slot can publish both at the second store's boundary.
    fn publish(&self, index: usize, key: u64) {
        if let Self::Compact { words, .. } = self
            && let Some(word) = words.get(index)
            && Self::exception(word.load(Ordering::Relaxed)).is_none()
            && let Some(packed) = Self::pack(key, key)
        {
            word.store(packed, Ordering::Release);
            return;
        }
        self.set(index, false, key);
        self.set(index, true, key);
    }

    #[cfg(test)]
    fn backing_bytes(&self) -> usize {
        match self {
            Self::Dense { made, quick } => (made.capacity() + quick.capacity()) * std::mem::size_of::<AtomicU64>(),
            Self::Compact { words, extra, .. } => words.capacity() * std::mem::size_of::<AtomicU64>() + extra.backing_bytes(),
        }
    }
}

#[cfg(test)]
#[test]
fn compact_keys_preserve_each_publication_and_exception() {
    let dense = SlotKeys::new(1024, false);
    let compact = SlotKeys::new(1024, true);
    assert!(compact.backing_bytes() < dense.backing_bytes());
    let check = |index, quick, key| {
        dense.set(index, quick, key);
        compact.set(index, quick, key);
        assert_eq!(dense.get(index, false), compact.get(index, false));
        assert_eq!(dense.get(index, true), compact.get(index, true));
    };
    // Table, constant and placed kinds; made-only, ready and clear.
    for i in 0..128 {
        let key = ((i % 3) as u64) << 62 | (i as u64 + 1);
        check(i, false, key);
        check(i, true, key);
        check(i, true, 0);
        check(i, false, 0);
    }
    let packed_bytes = compact.backing_bytes();
    for i in 0..128 {
        for key in [1, 2, 1 << 60, 1 << 61, 1 << 62, 1 << 63, 0] {
            dense.publish(i, key);
            compact.publish(i, key);
            assert_eq!(dense.get(i, false), compact.get(i, false));
            assert_eq!(dense.get(i, true), compact.get(i, true));
        }
    }
    assert_eq!(compact.backing_bytes(), packed_bytes);
    // Different nonzero values, including values that cannot be compacted,
    // and all 64 bits of arbitrary keys must survive promotion.
    for key in [1, 2, 1 << 60, 1 << 61, 1 << 62, 1 << 63, u64::MAX, 0] {
        check(7, false, key);
        check(7, true, key);
        check(7, false, key.wrapping_add(1));
        check(7, true, 0);
    }
    let promoted = compact.backing_bytes();
    assert!(promoted > packed_bytes);
    check(7, false, 0);
    check(7, true, 0);
    assert_eq!(compact.backing_bytes(), promoted);
    assert!(promoted < dense.backing_bytes());
    check(1024, false, u64::MAX);
    check(1024, true, u64::MAX);
}

#[test]
fn compact_keys_concurrent_promotion_and_ready_publication() {
    let made = Made::new(1024, true);
    assert!(made.fixed_spread.is_some());
    // The two independently locked slots share the exception page.
    assert_ne!(made.shard(1), made.shard(2));
    let start = std::sync::Barrier::new(3);
    let ready = [AtomicU64::new(0), AtomicU64::new(0)];
    let keys = [1u64 << 60, (2u64 << 62) | (1u64 << 61)];
    std::thread::scope(|scope| {
        for i in 0..2 {
            let (made, start, ready) = (&made, &start, &ready);
            let key = keys[i];
            scope.spawn(move || {
                let index = i as u32 + 1;
                start.wait();
                let _guard = made.lock_as(0, index);
                made.set(index, key); // unrepresentable made-only: promote
                ready[i].store(key, Ordering::Relaxed); // producer's side effect
                made.set_quick(index, key);
            });
        }
        start.wait();
        // Do not assume separately read made/quick words form a pair.
        // A ready key must, however, acquire the producer's side effect.
        for _ in 0..10_000 {
            for i in 0..2 {
                let index = i as u32 + 1;
                let observed = made.get(index).unwrap();
                assert!(observed == 0 || observed == keys[i]);
                let quick = made.quick(index).unwrap();
                assert!(quick == 0 || quick == keys[i]);
                if quick != 0 {
                    assert_eq!(ready[i].load(Ordering::Relaxed), quick);
                }
            }
        }
    });
    for i in 0..2 {
        let index = i as u32 + 1;
        assert_eq!(made.get(index), Some(keys[i]));
        assert_eq!(made.quick(index), Some(keys[i]));
    }
    let SlotKeys::Compact { extra, counts, .. } = &made.keys else { panic!("compact") };
    assert_eq!(counts.pages.load(Ordering::Relaxed), 1);
    assert_eq!(counts.resident.load(Ordering::Relaxed), 64);
    assert_eq!(counts.promoted.load(Ordering::Relaxed), 2);
    assert_eq!(extra.backing_bytes() - extra.directory_bytes(), 64 * std::mem::size_of::<KeyPair>());
    // Permanent promotion also survives later zero and ready publications.
    let _guard = made.lock_as(0, 1);
    made.set_quick(1, 0);
    made.set(1, 0);
    made.publish(1, 123);
    assert_eq!(made.quick(1), Some(123));
    assert_eq!(counts.promoted.load(Ordering::Relaxed), 2);
}

/// A slot written again under the same record must not be overwritten by the
/// older descriptor made aside, and a second making must not cancel the first.
#[test]
fn a_descriptor_made_aside_is_due_until_the_slot_is_written_again() {
    let made = Made::new(4, false);
    made.set_aside(1, 7, 100);
    made.set_aside(2, 7, 100);
    made.set(1, 7);
    assert!(!made.aside_due(1, 100));
    assert!(made.aside_due(2, 100));
    made.set_aside(3, 7, 101);
    made.set_aside(3, 8, 102);
    assert!(made.aside_due(3, 101));
    assert!(made.aside_due(3, 102));
    assert!(!made.aside_due(3, 102));
}

#[test]
fn compact_keys_directory_and_tail_page_are_accounted_exactly() {
    assert!(matches!(SlotKeys::new(1, true), SlotKeys::Dense { .. }));
    let keys = SlotKeys::new(129, true);
    let empty = keys.backing_bytes();
    keys.set(128, false, u64::MAX);
    assert_eq!(keys.backing_bytes() - empty, 64 * std::mem::size_of::<KeyPair>());
    let SlotKeys::Compact { counts, .. } = &keys else { panic!("compact") };
    assert_eq!(counts.pages.load(Ordering::Relaxed), 1);
    assert_eq!(counts.resident.load(Ordering::Relaxed), 64);
    assert_eq!(counts.promoted.load(Ordering::Relaxed), 1);
    for i in 0..128 {
        keys.set(i, false, u64::MAX);
    }
    assert_eq!(keys.backing_bytes() - empty, 129 * std::mem::size_of::<KeyPair>());
    assert_eq!(counts.pages.load(Ordering::Relaxed), 3);
    assert_eq!(counts.resident.load(Ordering::Relaxed), 129);
    assert_eq!(counts.promoted.load(Ordering::Relaxed), 129);
}

#[test]
fn compact_keys_scattered_exceptions_share_dense_backing() {
    let made = Made::new(65_536, true);
    let base = made.keys.backing_bytes();
    // One descriptor in each of 128 distant former exception pages.
    // Interleave promotions from independently locked slots; readers acquire
    // the exact key and its side effect, including across pool page edges.
    let ready: Vec<_> = (0..128).map(|_| AtomicU64::new(0)).collect();
    let start = std::sync::Barrier::new(5);
    let key = |i: usize| u64::MAX - i as u64;
    std::thread::scope(|scope| {
        for t in 0..4 {
            let (made, ready, start) = (&made, &ready, &start);
            scope.spawn(move || {
                start.wait();
                for i in (t..128).step_by(4) {
                    let index = (i * 512) as u32;
                    let _guard = made.lock(index);
                    made.set(index, key(i));
                    ready[i].store(key(i), Ordering::Relaxed);
                    made.set_quick(index, key(i));
                }
            });
        }
        start.wait();
        for _ in 0..1000 {
            for (i, marker) in ready.iter().enumerate() {
                let seen = made.quick((i * 512) as u32).unwrap();
                if seen != 0 {
                    assert_eq!(seen, key(i));
                    assert_eq!(marker.load(Ordering::Relaxed), seen);
                }
            }
        }
    });
    for i in 0..128 {
        let index = (i * 512) as u32;
        assert_eq!(made.get(index), Some(key(i)));
        assert_eq!(made.quick(index), Some(key(i)));
        assert_eq!(made.get(index + 1), Some(0));
    }
    let SlotKeys::Compact { counts, .. } = &made.keys else { panic!("compact") };
    assert_eq!(counts.pages.load(Ordering::Relaxed), 2);
    assert_eq!(counts.resident.load(Ordering::Relaxed), 128);
    assert_eq!(counts.promoted.load(Ordering::Relaxed), 128);
    assert_eq!(made.keys.backing_bytes() - base, 128 * std::mem::size_of::<KeyPair>());
}


/// Fewer COM calls where descriptors are written (idea from the RAZDA4A-XEN
/// fork, its commit 98beb49): the CBV writes that already know the buffer's
/// address and width skip `GetGPUVirtualAddress` / `GetDesc`, a table's
/// descriptor copies go out as one `CopyDescriptors` per contiguous run
/// instead of one `CopyDescriptorsSimple` per slot, a slot that already holds
/// the resource is not cloned and released again, and the shader-visible
/// heap's start is read once. The dynamic slot allocator also keeps its
/// taken slots as a bitmask ([`Taken`]) instead of a `Vec<bool>`.
///
/// Off by default; `VICTORY_DESCRIPTOR_FAST=1` (read once; in a diagnostics
/// build a switch named in `VICTORY_AB` is read per call and can be flipped
/// while the title runs). Flipping is safe because each use stands alone:
/// `keep_ref` and `keep` end in the same `keep_swap` (same resource: nothing
/// retired; else the old one retired); the heap's GPU start is stored at
/// creation whatever the switch says; a table's batch of copies is made and
/// flushed inside one call that reads the switch once (the table builder in
/// `draw.rs` keeps it in `fast`), so a flip never splits a batch; and the allocator's layout
/// ([`Taken`]) is the one chosen when the heap was made and is matched on,
/// not re-derived from the switch. Their numbers were on an RX 9060 XT; none
/// is measured here yet.
pub(crate) fn descriptor_fast() -> bool {
    crate::asked_for!("VICTORY_DESCRIPTOR_FAST")
}

/// `VICTORY_TABLE_PREFETCH=1` (off by default; live with `VICTORY_AB` in an `ab` build): see
/// [`HostHeap::warm_run`].
pub(crate) fn table_prefetch() -> bool {
    crate::asked_for!("VICTORY_TABLE_PREFETCH")
}

/// Whether the slots' resources are held without locks ([`FreeSlot`]).
///
/// Off by default; `VICTORY_HEAP_KEEP_FREE=1`, read when a heap is made (a
/// slot's resource lives in one kind of store or the other for the heap's
/// life, so unlike the other descriptor switches it cannot be flipped while
/// the title runs; a heap made after a flip follows it). Each descriptor a
/// list thread makes took its slot's mutex (profile prof2-1128: 6.4 % of
/// the list threads' samples locking, 1.5 % waiting, 1.1 % unlocking); the
/// same resource again is now a load and a change is one swap. Pinning (a
/// heap-wide mutex) is only for the free-slot sweep and diagnostics; the
/// per-descriptor "is the slot holding something" check on the recording
/// path is a plain load (`kept_present`), so recording threads do not meet
/// on one lock. While the sweep has a free slot pinned, a writer to that
/// same slot misses its same-resource fast path and the pinner retires its
/// reference on put-back: a cost paid on free slots only, once per slot
/// per sweep. Not measured in a run yet (that needs the in-run A/B).
pub(super) fn keep_free() -> bool {
    crate::asked_for!("VICTORY_HEAP_KEEP_FREE")
}

/// The mark a [`FreeSlot`] shows while a [`KeptGuard`] has its resource out.
pub(super) const PINNED: *mut std::ffi::c_void = std::ptr::dangling_mut::<std::ffi::c_void>();

/// A slot's resource without a lock: the raw pointer of one reference the
/// slot owns (null: none), or [`PINNED`] while a guard has it out.
///
/// Threads: writers (`swap`) are the recording threads and never wait. A
/// pinner (rare: the sweep, diagnostics) takes the reference out leaving
/// [`PINNED`] and puts it back with a compare; a writer that came in between
/// took [`PINNED`] as the old value (nothing to retire: the pinner owns the
/// reference) and left its own, so the pinner's put-back fails and it
/// retires what it had instead. Only one pinner at a time per heap
/// (`HostHeap::kept_pins`), so a mark is always its own.
#[derive(Default)]
pub(super) struct FreeSlot(pub(super) std::sync::atomic::AtomicPtr<std::ffi::c_void>);

impl FreeSlot {
    /// Slot now views `resource`; what it viewed is handed back for the
    /// caller to retire (`None`: the same one, or a pinner has it).
    pub(super) fn swap(&self, want: *mut std::ffi::c_void, resource: impl FnOnce() -> Option<ID3D12Resource>) -> Option<ID3D12Resource> {
        use windows::core::Interface;
        if self.0.load(Ordering::Acquire) == want {
            return None;
        }
        let new = resource().map_or(std::ptr::null_mut(), Interface::into_raw);
        let old = self.0.swap(new, Ordering::AcqRel);
        if old.is_null() || old == PINNED {
            return None;
        }
        // SAFETY: a non-null, non-mark value was made by `into_raw` of the
        // reference the slot owned, and the swap made this thread its only
        // owner.
        Some(unsafe { ID3D12Resource::from_raw(old) })
    }

    /// Takes the slot's reference out, leaving the mark.
    pub(super) fn pin(&self) -> Option<ID3D12Resource> {
        use windows::core::Interface;
        let old = self.0.swap(PINNED, Ordering::AcqRel);
        // SAFETY: as in `swap`; only a pinner (one at a time) sets the mark,
        // so `old` is never the mark here.
        (!old.is_null() && old != PINNED).then(|| unsafe { ID3D12Resource::from_raw(old) })
    }
}

impl Drop for FreeSlot {
    fn drop(&mut self) {
        use windows::core::Interface;
        let old = *self.0.get_mut();
        if !old.is_null() && old != PINNED {
            // SAFETY: the slot owned this reference and goes away.
            drop(unsafe { ID3D12Resource::from_raw(old) });
        }
    }
}

/// A slot of [`HostHeap::kept`] held to look at or take from.
pub(super) enum KeptGuard<'a> {
    Locked {
        cur: std::sync::MutexGuard<'a, Option<ID3D12Resource>>,
        owns: Option<&'a std::sync::atomic::AtomicBool>,
    },
    Pinned { slot: &'a FreeSlot, cur: Option<ID3D12Resource>, _pins: std::sync::MutexGuard<'a, ()> },
}

impl KeptGuard<'_> {
    pub(super) fn as_ref(&self) -> Option<&ID3D12Resource> {
        match self {
            Self::Locked { cur, .. } => cur.as_ref(),
            Self::Pinned { cur, .. } => cur.as_ref(),
        }
    }

    /// Empties the slot (for a pinned one, when the guard goes).
    pub(super) fn take(&mut self) -> Option<ID3D12Resource> {
        match self {
            Self::Locked { cur, owns } => {
                let old = cur.take();
                // Still under the slot lock, so a replacement cannot
                // publish a new resource before this flag is cleared.
                if let Some(owns) = owns {
                    owns.store(false, Ordering::Relaxed);
                }
                old
            }
            Self::Pinned { cur, .. } => cur.take(),
        }
    }
}

impl Drop for KeptGuard<'_> {
    fn drop(&mut self) {
        use windows::core::Interface;
        if let Self::Pinned { slot, cur, .. } = self {
            let back = cur.take().map_or(std::ptr::null_mut(), Interface::into_raw);
            if slot.0.compare_exchange(PINNED, back, Ordering::AcqRel, Ordering::Acquire).is_err() && !back.is_null() {
                // A writer replaced the slot meanwhile: this reference is
                // no longer the slot's, and a submission may still read it.
                // SAFETY: made by `into_raw` just above, owned here.
                crate::host::retire_resource(unsafe { ID3D12Resource::from_raw(back) });
            }
        }
    }
}

/// Which dynamic slots are taken (by lists not yet reset), as the allocator
/// sees them: a byte each, or (`VICTORY_DESCRIPTOR_FAST`) a bit each in
/// 64-bit words, 32 KiB for 262,144 slots, and a run of free slots is looked
/// for a word at a time under the lock every recording thread takes.
pub(super) enum Taken {
    Bytes(Vec<bool>),
    Bits(DynamicBits),
}

impl Taken {
    pub(super) fn new(len: usize, bits: bool) -> Taken {
        if bits { Taken::Bits(DynamicBits::new(len)) } else { Taken::Bytes(vec![false; len]) }
    }

    pub(super) fn get(&self, at: usize) -> Option<bool> {
        match self {
            Taken::Bytes(v) => v.get(at).copied(),
            Taken::Bits(b) => (at < b.len).then(|| b.words[at >> 6] & (1 << (at & 63)) != 0),
        }
    }

    /// The first run of `n` free slots, searched from `cursor` to the end
    /// and then from the start (to `n - 1` past the cursor, so a run that
    /// lies across it is not missed; a run does not wrap past the end).
    pub(super) fn find_run(&self, cursor: usize, n: usize) -> Option<usize> {
        match self {
            Taken::Bits(b) => b.find_run(cursor, n),
            Taken::Bytes(taken) => {
                let end = taken.len();
                let second_end = cursor.saturating_add(n.saturating_sub(1)).min(end);
                let (mut run, mut last) = (0, usize::MAX);
                for at in (cursor..end).chain(0..second_end) {
                    if at != last.wrapping_add(1) {
                        run = 0;
                    }
                    last = at;
                    run = if taken[at] { 0 } else { run + 1 };
                    if run == n {
                        return Some(at + 1 - n);
                    }
                }
                None
            }
        }
    }

    pub(super) fn set_range(&mut self, first: usize, n: usize) {
        match self {
            Taken::Bytes(v) => v[first..first + n].fill(true),
            Taken::Bits(b) => b.set_range(first, n),
        }
    }

    /// Gives back `first..end` (cut to the slots there are): how many of
    /// them were taken.
    pub(super) fn clear_range(&mut self, first: usize, end: usize) -> u32 {
        match self {
            Taken::Bytes(v) => {
                let Some(slots) = v.get_mut(first..end) else { return 0 };
                let given = slots.iter().filter(|taken| **taken).count() as u32;
                slots.fill(false);
                given
            }
            Taken::Bits(b) => {
                if first > end || end > b.len {
                    return 0;
                }
                b.clear_range(first, end)
            }
        }
    }

    /// How many slots are taken (tests).
    #[cfg(test)]
    pub(super) fn taken_count(&self) -> usize {
        (0..match self { Taken::Bytes(v) => v.len(), Taken::Bits(b) => b.len }).filter(|&i| self.get(i) == Some(true)).count()
    }
}

/// [`Taken`] as bits: 64 slots to a word.
pub(super) struct DynamicBits {
    words: Vec<u64>,
    len: usize,
}

impl DynamicBits {
    fn new(len: usize) -> Self {
        Self { words: vec![0; len.div_ceil(64)], len }
    }

    /// The mask of the bits of word `w` that lie in `[lo, hi)`.
    fn mask(w: usize, lo: usize, hi: usize) -> u64 {
        let from = lo.saturating_sub(w << 6).min(64);
        let to = hi.saturating_sub(w << 6).min(64);
        if to <= from {
            return 0;
        }
        let upper = if to == 64 { u64::MAX } else { (1u64 << to) - 1 };
        upper & !((1u64 << from) - 1)
    }

    /// The first run of `n` free slots lying wholly in `[lo, hi)`.
    fn find_in(&self, lo: usize, hi: usize, n: usize) -> Option<usize> {
        if hi <= lo || hi - lo < n {
            return None;
        }
        let mut run = 0usize;
        let mut i = lo;
        while i < hi {
            let w = i >> 6;
            let span = Self::mask(w, lo, hi);
            // Taken slots outside `[lo, hi)` count as taken, so a run never
            // leaves it.
            let taken = self.words[w] | !span;
            let next = (w + 1) << 6;
            if taken == 0 {
                run += 64;
                if run >= n {
                    return Some(next - run);
                }
            } else if taken == u64::MAX {
                run = 0;
            } else {
                // A mixed word: a bit at a time from the first bit of
                // interest (the bits below `lo` read as taken).
                for b in (i & 63)..64 {
                    if taken & (1 << b) != 0 {
                        run = 0;
                    } else {
                        run += 1;
                        if run == n {
                            return Some((w << 6) + b + 1 - n);
                        }
                    }
                }
            }
            i = next;
        }
        None
    }

    fn find_run(&self, cursor: usize, n: usize) -> Option<usize> {
        if n == 0 || n > self.len {
            return None;
        }
        if let Some(at) = self.find_in(cursor.min(self.len), self.len, n) {
            return Some(at);
        }
        let second_end = cursor.saturating_add(n.saturating_sub(1)).min(self.len);
        self.find_in(0, second_end, n)
    }

    fn set_range(&mut self, first: usize, n: usize) {
        let end = (first + n).min(self.len);
        for w in (first >> 6)..end.div_ceil(64) {
            self.words[w] |= Self::mask(w, first, end);
        }
    }

    /// Clears `first..end` and returns how many slots were taken before.
    fn clear_range(&mut self, first: usize, end: usize) -> u32 {
        let mut given = 0;
        for w in (first >> 6)..end.div_ceil(64) {
            let mask = Self::mask(w, first, end);
            given += (self.words[w] & mask).count_ones();
            self.words[w] &= !mask;
        }
        given
    }
}

/// Longest [`HostHeap::dynamic_waiting`] waits for slots to come back, and
/// the time after a wait that found none during which others do not wait.
const DYNAMIC_WAIT_MS: u64 = 4;
const DYNAMIC_WAIT_COOLDOWN_MS: u64 = 50;

/// Dynamic slots, since the start or the last [`dynamic_line`]: [0] most
/// taken at once (not reset), [1] tables found after settling flights,
/// [2] found after the wait, [3] refused for good (their draws dropped),
/// [4] microseconds waited, [5] until when waits are skipped (ms from the
/// first wait; not a counter).
static DYNAMIC_STATS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The periodic line on dynamic descriptor slots: only when a table was
/// refused or had to wait since the last one, so a run that never runs out
/// prints nothing. The drops themselves are the warning (draw.rs).
pub(crate) fn dynamic_line() {
    use std::sync::atomic::Ordering::Relaxed;
    let found = DYNAMIC_STATS[1].swap(0, Relaxed);
    let waited = DYNAMIC_STATS[2].swap(0, Relaxed);
    let dropped = DYNAMIC_STATS[3].swap(0, Relaxed);
    let us = DYNAMIC_STATS[4].swap(0, Relaxed);
    if found + waited + dropped == 0 {
        return;
    }
    let (total, taken) = super::super::with_view_heap(|h| (h.dynamic, h.dynamic - h.free.load(Relaxed))).unwrap_or_default();
    tracing::info!(
        most_taken = DYNAMIC_STATS[0].load(Relaxed),
        taken,
        total,
        found_after_settling = found,
        found_after_waiting = waited,
        refused = dropped,
        waited_ms = us / 1000,
        "dynamic descriptor slots since the last line: tables that had to settle flights or wait for slots"
    );
}

/// Slots past the title's in a view heap, for tables a draw needs made
/// afresh (constant buffers copied per draw). A list holds the slots it
/// took until it is reset (its submissions have run) or released.
/// 2^16 ran out in the world ("no free dynamic descriptor slots", run 11;
/// upstream PR #336 takes 2^18). On a host heap capped at 1,000,000 views
/// (NVIDIA) these come out of the title's slots, whose highest seen is
/// about 720,000: 2^17 left 868,000 of them, and ran out in the opening
/// cutscene (a frame asks for up to 16,000 tables while the frame before
/// still holds its own; a draw refused its table read slots never made
/// for it, and the card stopped within frames). 2^18 leaves 737,000; a
/// table past them is made afresh in these slots like any other.
pub(crate) const DYNAMIC: u32 = 1 << 18;

/// [`DYNAMIC`] for a heap of `count` title slots whose null slot is `null`
/// (0: none): up to four times as many where the host heap has the room (a
/// host that takes more than [`PORTABLE_VIEWS`]; `VICTORY_DYNAMIC_SLOTS`
/// sets the most). 2^18 ran out in the title's bigger places (session
/// play-1125-0127: 27,000 to 35,000 tables a frame, up to 3,285 of them
/// refused, with 2,639 indirect draws and dispatches).
/// `VICTORY_LT_DYNAMIC_STRIPES=<n>` (off by default, read once at load: 2 to
/// 8 stripes, `1` or unset one): how many locks the dynamic slots of a view
/// heap are shared between. A heap too small to give each stripe 16,384 slots
/// keeps one.
pub(super) fn stripes_of(extra: u32) -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let n = *N.get_or_init(|| {
        std::env::var("VICTORY_LT_DYNAMIC_STRIPES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1).clamp(1, 8)
    });
    if extra / (n as u32) < 16_384 { 1 } else { n }
}

/// The dynamic slots `[from, to)` of stripe `s` of `k` over `extra`.
pub(super) fn stripe_range(extra: u32, k: usize, s: usize) -> (u32, u32) {
    let size = extra / k as u32;
    let from = s as u32 * size;
    (from, if s + 1 == k { extra } else { from + size })
}

pub(super) fn dynamic_slots(count: u32, null: u32) -> u32 {
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        std::env::var("VICTORY_DYNAMIC_SLOTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(DYNAMIC << 2)
    });
    if null < PORTABLE_VIEWS {
        // A capped host (NVIDIA, one million views) shares them between the
        // title's slots and these: 2^18 of these run out in the first world
        // frame and the draws of the tables refused are dropped. With
        // `VICTORY_DYNAMIC_SLOTS` said by hand they may take up to half of
        // the heap; the title's slots past what is left then read the null
        // slot (the mirror warns of one a draw reaches,
        // E-GPU-DESCRIPTOR-HOST-TITLE-SLOT-PAST-HOST). Unset: as before.
        // Compiled, not run in the game.
        return if std::env::var_os("VICTORY_DYNAMIC_SLOTS").is_some() { most.clamp(DYNAMIC, null / 2) } else { DYNAMIC };
    }
    null.saturating_sub(count).min(most).max(DYNAMIC)
}

/// `VICTORY_SWEEP_SLOT_SHOWN=1` (off by default, read once): the sweep also
/// lets go of what free dynamic slots still show ([`HostHeap::let_go_free_slots`]).
///
/// What was established about "shown by a descriptor slot" (census line of
/// the sweep): a shader picks textures from the heap by a computed index, and
/// nothing on the CPU sees that read, so a title slot that shows a host copy
/// says nothing about whether the copy is in use. `used` is only stamped by
/// the pass over written slots and by table reads (`host_resource`). Such a
/// copy is therefore not released here: its slot would read as null with a
/// texture in view. What can be released is what no shader can pick: a dynamic
/// slot is made by the list that takes it and given back once that list's
/// submission has run ([`HostHeap::release`]), and the host resource it showed
/// stayed held by [`HostHeap::kept`] until some later list took the slot
/// again, in a ring of up to 2^20 slots.
fn sweep_free_slots_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SWEEP_SLOT_SHOWN").is_some_and(|v| v == "1"))
}

/// `VICTORY_SWEEP_SLOT_BUFFERS=1` (off by default, read once): extend
/// [`HostHeap::let_go_free_slots`] to also release buffer COM references
/// (BAR windows and shadow copies) held by free dynamic slots, so
/// [`crate::shadow::let_go_idle`] can evict idle copies once no title slot
/// or list holds them.
fn sweep_free_slot_buffers_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SWEEP_SLOT_BUFFERS").is_some_and(|v| v == "1"))
}

/// Whether the sweep lets go of free dynamic slots (see [`sweep_free_slots_on`]
/// and [`sweep_free_slot_buffers_on`]).
pub(crate) fn sweep_free_slots() -> bool {
    sweep_free_slots_on() || sweep_free_slot_buffers_on()
}

/// `VICTORY_SWEEP_SLOT_CLAIM` (on; `0`: a look holds the lock that dynamic slots are taken under over
/// a whole part of [`FREE_SLOTS_A_HOLD`] slots, as before), read once: [`HostHeap::let_go_free_slots`]
/// holds that lock only to read which slots of a part are free, to mark the ones it lets go as taken,
/// and to give them back. With the lock held over the whole part, every list thread that asked for a
/// table waited, and the relay that gave one back, and the next part took the lock again at once: of
/// 57 looks of the sampler at list threads standing 8 ms or more inside the once-a-second sweep, 48
/// waited at this lock, and 3 of 637 outside it (31 openings of 24/12). Not run in the game.
fn sweep_slot_claim() -> bool {
    crate::toggled!("VICTORY_SWEEP_SLOT_CLAIM")
}

/// Since the start, for the memory line: looks of
/// [`HostHeap::let_go_free_slots`], free slots they looked at, free slots
/// seen holding a texture, slots let go, microseconds they took, the longest
/// look's microseconds.
pub(crate) static FREE_SLOTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// What the last looks at free dynamic slots saw: the heap, where the next
/// look starts, and for each slot seen free holding a texture, which one
/// (its address, only compared).
pub(super) struct FreeLook {
    pub(super) heap: u64,
    pub(super) cursor: u32,
    pub(super) seen: std::collections::HashMap<u32, usize, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
}

static FREE_LOOK: Mutex<Option<FreeLook>> = Mutex::new(None);

/// Slots of the ring looked at in one look, and the most that are looked at
/// under one hold of the lock that dynamic slots are taken under.
pub(super) const FREE_SLOTS_A_LOOK: u32 = 1 << 17;
const FREE_SLOTS_A_HOLD: u32 = 2048;

/// The slots `from..to` a look covers in a ring of `total`, from `cursor`
/// (it does not wrap inside one look: the next one starts at the second
/// value, which is 0 at the end).
pub(super) fn ring_window(cursor: u32, most: u32, total: u32) -> (u32, u32, u32) {
    let from = if cursor >= total { 0 } else { cursor };
    let to = from.saturating_add(most).min(total);
    (from, to, if to >= total { 0 } else { to })
}

/// A slot seen free holding `ptr` at look time: true if the look before saw
/// it free holding the same one (it was free for a whole round of the ring,
/// seconds, and no list took it since), false (and noted) if this is the
/// first sighting.
pub(super) fn seen_twice<S: std::hash::BuildHasher>(
    seen: &mut std::collections::HashMap<u32, usize, S>,
    slot: u32,
    ptr: usize,
) -> bool {
    if seen.get(&slot) == Some(&ptr) {
        seen.remove(&slot);
        true
    } else {
        seen.insert(slot, ptr);
        false
    }
}

impl HostHeap {
    /// The stripe of dynamic slot `at` and its first slot.
    pub(super) fn stripe_of(&self, at: u32) -> (usize, u32) {
        let s = ((at / self.stripe.max(1)) as usize).min(self.next.len() - 1);
        (s, s as u32 * self.stripe)
    }

    /// [`HostHeap::dynamic`] with the slots in stripes
    /// (`VICTORY_LT_DYNAMIC_STRIPES`): the six list threads took one mutex
    /// for every table they made and gave back (`dynamic` and `release` were
    /// 2 % of their CPU and a good part of their waits, p5-1129-1709). A
    /// thread starts at the stripe its id names and takes the first that is
    /// not locked and has a run of `n`; a stripe found locked is looked at
    /// last, waiting. A table lies inside one stripe, so one larger than a
    /// stripe (never seen; a stripe is 1/4 of 2^18 or more) is refused as a
    /// full heap is. `too_long` is not kept: it is per heap.
    fn dynamic_striped(&self, n: u32) -> Option<u32> {
        use std::sync::atomic::Ordering::Relaxed;
        let k = self.next.len();
        let first = {
            thread_local! { static ME: usize = { static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0); NEXT.fetch_add(1, Relaxed) }; }
            ME.try_with(|m| *m).unwrap_or(0)
        };
        let mut busy = [false; 16];
        for pass in 0..2 {
            for i in 0..k {
                let s = (first + i) % k;
                if pass == 0 && busy[s] || pass == 1 && !busy[s] {
                    continue;
                }
                let mut guard = if pass == 0 {
                    match self.next[s].try_lock() {
                        Ok(g) => g,
                        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                        Err(std::sync::TryLockError::WouldBlock) => {
                            busy[s] = true;
                            continue;
                        }
                    }
                } else {
                    self.next[s].lock().unwrap_or_else(|e| e.into_inner())
                };
                if self.free.load(Relaxed) < n {
                    break;
                }
                let (next, taken) = &mut *guard;
                let (from, to) = stripe_range(self.dynamic, k, s);
                let len = (to - from) as usize;
                if let Some(at) = taken.find_run(*next as usize, n as usize) {
                    taken.set_range(at, n as usize);
                    let left = self.free.fetch_sub(n, Relaxed) - n;
                    DYNAMIC_STATS[0].fetch_max(u64::from(self.dynamic - left), Relaxed);
                    *next = ((at + n as usize) % len) as u32;
                    return Some(self.count + from + at as u32);
                }
            }
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(n, id = "E-GPU-DESCRIPTOR-HOST-FREE-DYNAMIC-DESCRIPTOR-SLOTS", "no free dynamic descriptor slots: a table is not made"));
        None
    }

    /// `n` consecutive free dynamic slots (view heaps only), taken until
    /// [`HostHeap::release`]: the first's index.
    pub(crate) fn dynamic(&self, n: u32) -> Option<u32> {
        if self.sampler || n == 0 || n > self.dynamic {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicAsked, 1);
        if self.next.len() > 1 {
            return self.dynamic_striped(n);
        }
        let mut guard = self.next[0].lock().unwrap_or_else(|e| e.into_inner());
        let (next, taken) = &mut *guard;
        let enough = self.free.load(std::sync::atomic::Ordering::Relaxed) >= n
            && n < self.too_long.load(std::sync::atomic::Ordering::Relaxed);
        let n = n as usize;
        let cursor = *next as usize;
        let end = self.dynamic as usize;
        let found = if enough { taken.find_run(cursor, n) } else { None };
        let Some(first) = found else {
            if enough {
                self.too_long.fetch_min(n as u32, std::sync::atomic::Ordering::Relaxed);
            }
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(n, id = "E-GPU-DESCRIPTOR-HOST-FREE-DYNAMIC-DESCRIPTOR-SLOTS", "no free dynamic descriptor slots: a table is not made"));
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::DynamicRefused, 1);
                add(C::DynamicNs, started.elapsed().as_nanos() as u64);
            }
            return None;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicNs, started.elapsed().as_nanos() as u64);
        taken.set_range(first, n);
        let left = self.free.fetch_sub(n as u32, std::sync::atomic::Ordering::Relaxed) - n as u32;
        DYNAMIC_STATS[0].fetch_max(u64::from(self.dynamic - left), std::sync::atomic::Ordering::Relaxed);
        *next = ((first + n) % end) as u32;
        Some(self.count + first as u32)
    }

    /// [`HostHeap::dynamic`] for a table a draw needs, on a thread that
    /// records. A refusal first settles the flights that have run, whose
    /// lists give their slots back as they land, and asks again. Past that,
    /// with `VICTORY_DYNAMIC_WAIT=1` (off by default, read once; flips live
    /// in a diagnostics build), it waits up to [`DYNAMIC_WAIT_MS`] more for
    /// slots to come back before the draw is dropped: a frame that records
    /// ahead (the first world frame) holds slots in lists not yet run, and
    /// the flights before it land within milliseconds. Slots held by lists
    /// the title has not submitted yet never come back by waiting, so the
    /// wait is short, and after one that found nothing the next ones
    /// within [`DYNAMIC_WAIT_COOLDOWN_MS`] are skipped: a frame that
    /// refuses thousands tables pays the wait once, not each time.
    /// Counters: [`dynamic_line`].
    pub(crate) fn dynamic_waiting(&self, n: u32) -> Option<u32> {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(first) = self.dynamic(n) {
            return Some(first);
        }
        if self.sampler || n == 0 || n > self.dynamic {
            return None;
        }
        crate::host::settle_for_fence();
        if let Some(first) = self.dynamic(n) {
            DYNAMIC_STATS[1].fetch_add(1, Relaxed);
            return Some(first);
        }
        if crate::toggled!("VICTORY_DYNAMIC_WAIT") {
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let start = *START.get_or_init(std::time::Instant::now);
            let now_ms = start.elapsed().as_millis() as u64 + 1;
            if now_ms >= DYNAMIC_STATS[5].load(Relaxed) {
                let _held = crate::freeze::enter("waiting for dynamic descriptor slots");
                let began = std::time::Instant::now();
                let mut found = None;
                while found.is_none() && began.elapsed().as_millis() < u128::from(DYNAMIC_WAIT_MS) {
                    std::thread::sleep(std::time::Duration::from_micros(250));
                    found = self.dynamic(n);
                }
                DYNAMIC_STATS[4].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                if found.is_some() {
                    DYNAMIC_STATS[2].fetch_add(1, Relaxed);
                    return found;
                }
                DYNAMIC_STATS[5].store(now_ms + DYNAMIC_WAIT_COOLDOWN_MS, Relaxed);
            }
        }
        DYNAMIC_STATS[3].fetch_add(1, Relaxed);
        None
    }

    /// Gives back `n` dynamic slots from `first` (an index [`dynamic`]
    /// returned), only if `id` matches this host heap.
    ///
    /// [`dynamic`]: HostHeap::dynamic
    pub(crate) fn release(&self, id: u64, first: u32, n: u32) {
        if id != self.id {
            return;
        }
        let Some(at) = first.checked_sub(self.count) else {
            return;
        };
        let (s, base) = self.stripe_of(at.min(self.dynamic.saturating_sub(1)));
        let mut guard = self.next[s].lock().unwrap_or_else(|e| e.into_inner());
        let end = (at + n).min(self.dynamic) as usize;
        if (at as usize) <= end && end <= self.dynamic as usize && at >= base {
            // (a table lies inside its stripe: the range is cut to it)
            let (_, to) = stripe_range(self.dynamic, self.next.len(), s);
            let end = end.min(to as usize);
            let given = guard.1.clear_range((at - base) as usize, end - base as usize);
            self.free.fetch_add(given, std::sync::atomic::Ordering::Relaxed);
            self.too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Lets go of the textures free dynamic slots still show, for the sweep
    /// (`VICTORY_SWEEP_SLOT_SHOWN=1`, [`sweep_free_slots_on`]). A slot given
    /// back ([`HostHeap::release`]) is read by no list until one takes it
    /// and makes it again, so what it shows is only held by [`HostHeap::kept`]
    /// and keeps the host copy from the sweep. A slot is let go when two
    /// looks a ring's round apart saw it free and showing the same texture:
    /// its descriptor becomes null (a list that ran again after its tables
    /// were given back, `State::tables_gone`, reads nothing instead of a
    /// freed texture) and the host resource goes through
    /// [`crate::host::retire_resource`], which waits for the submissions that
    /// may still read it. A window of the ring a look, in parts of
    /// [`FREE_SLOTS_A_HOLD`] slots ([`sweep_slot_claim`] says what of a part
    /// is done under the lock slots are taken under). Title slots are not
    /// touched: nothing says whether a shader picks them. Runs on the thread
    /// that runs the sweep. Returns the slots let go.
    pub(crate) fn let_go_free_slots(&self) -> u64 {
        if self.sampler || self.dynamic == 0 {
            return 0;
        }
        let began = std::time::Instant::now();
        let mut state = FREE_LOOK.lock().unwrap_or_else(|e| e.into_inner());
        let look = state.get_or_insert_with(|| FreeLook { heap: self.id, cursor: 0, seen: Default::default() });
        if look.heap != self.id {
            *look = FreeLook { heap: self.id, cursor: 0, seen: Default::default() };
        }
        self.let_go_free_slots_in(look, began)
    }

    pub(super) fn let_go_free_slots_in(&self, look: &mut FreeLook, began: std::time::Instant) -> u64 {
        use std::sync::atomic::Ordering::Relaxed;
        let (from, to, next) = ring_window(look.cursor, FREE_SLOTS_A_LOOK, self.dynamic);
        look.cursor = next;
        let (mut free_seen, mut gone) = (0u64, 0u64);
        let claim = sweep_slot_claim();
        let mut at = from;
        while at < to {
            let (stripe, base) = self.stripe_of(at);
            let (_, stripe_end) = stripe_range(self.dynamic, self.next.len(), stripe);
            let end = (at + FREE_SLOTS_A_HOLD).min(to).min(stripe_end);
            if claim {
                gone += self.look_claiming(look, stripe, base, at..end, &mut free_seen);
            } else {
                // Held while the slots of this part are looked at: a slot is taken
                // under it, so a free one stays free until it is let go here.
                let guard = self.next[stripe].lock().unwrap_or_else(|e| e.into_inner());
                for k in at..end {
                    if guard.1.get((k - base) as usize).unwrap_or(true) {
                        look.seen.remove(&k);
                        continue;
                    }
                    if let Some(ptr) = self.free_slot_due(look, k, &mut free_seen) {
                        gone += u64::from(self.let_go_shown(k, ptr));
                    }
                }
                drop(guard);
            }
            at = end;
        }
        let us = began.elapsed().as_micros() as u64;
        FREE_SLOTS[0].fetch_add(1, Relaxed);
        FREE_SLOTS[1].fetch_add(u64::from(to - from), Relaxed);
        FREE_SLOTS[2].fetch_add(free_seen, Relaxed);
        FREE_SLOTS[3].fetch_add(gone, Relaxed);
        FREE_SLOTS[4].fetch_add(us, Relaxed);
        FREE_SLOTS[5].fetch_max(us, Relaxed);
        gone
    }

    /// One part of a look ([`sweep_slot_claim`]). The lock that dynamic slots are taken under is held
    /// three times, each for the part's bits or for the slots let go alone, and no descriptor is made
    /// under it. The slots of `part` (at most [`FREE_SLOTS_A_HOLD`]) lie in stripe `stripe`, whose
    /// first is `base`. Returns the slots let go.
    fn look_claiming(
        &self,
        look: &mut FreeLook,
        stripe: usize,
        base: u32,
        part: std::ops::Range<u32>,
        free_seen: &mut u64,
    ) -> u64 {
        use std::sync::atomic::Ordering::Relaxed;
        let mut free = [0u64; (FREE_SLOTS_A_HOLD / 64) as usize];
        {
            let guard = self.next[stripe].lock().unwrap_or_else(|e| e.into_inner());
            for k in part.clone() {
                if !guard.1.get((k - base) as usize).unwrap_or(true) {
                    let bit = (k - part.start) as usize;
                    free[bit / 64] |= 1 << (bit % 64);
                }
            }
        }
        // A slot free just now may be a list's already. What it shows is read under the slot's own
        // lock, and whether it is still nobody's is asked again before anything is done to it.
        let mut due: Vec<(u32, usize)> = Vec::new();
        for k in part.clone() {
            let bit = (k - part.start) as usize;
            if free[bit / 64] & (1 << (bit % 64)) == 0 {
                look.seen.remove(&k);
            } else if let Some(ptr) = self.free_slot_due(look, k, free_seen) {
                due.push((k, ptr));
            }
        }
        if due.is_empty() {
            return 0;
        }
        {
            // Marked as taken: no list is given one of these until it is given back below, so
            // nobody else writes it while it is let go.
            let mut guard = self.next[stripe].lock().unwrap_or_else(|e| e.into_inner());
            due.retain(|&(k, _)| {
                let i = (k - base) as usize;
                let free = guard.1.get(i) == Some(false);
                if free {
                    guard.1.set_range(i, 1);
                }
                free
            });
            self.free.fetch_sub(due.len() as u32, Relaxed);
        }
        let mut gone = 0;
        for &(k, ptr) in &due {
            gone += u64::from(self.let_go_shown(k, ptr));
        }
        let mut guard = self.next[stripe].lock().unwrap_or_else(|e| e.into_inner());
        let mut given = 0;
        for &(k, _) in &due {
            let i = (k - base) as usize;
            given += guard.1.clear_range(i, i + 1);
        }
        self.free.fetch_add(given, Relaxed);
        // A table refused while these were marked has to be searched for again.
        self.too_long.store(u32::MAX, Relaxed);
        gone
    }

    /// Whether free dynamic slot `k` (counted among the dynamic ones) is due to be let go, and then
    /// what it shows (its address, only compared). `free_seen` counts the slots that show something
    /// the sweep lets go.
    fn free_slot_due(&self, look: &mut FreeLook, k: u32, free_seen: &mut u64) -> Option<usize> {
        use windows::core::Interface;
        let index = self.count + k;
        // An unallocated page cannot own a resource. Do not allocate
        // pages merely by sweeping free dynamic slots.
        if self.kept.get(index as usize).is_none() && self.kept_free.get(index as usize).is_none() {
            look.seen.remove(&k);
            return None;
        }
        let slot = self.kept_guard(index)?;
        let Some(shown) = slot.as_ref() else {
            look.seen.remove(&k);
            return None;
        };
        let ptr = shown.as_raw() as usize;
        // Unless `VICTORY_SWEEP_SLOT_BUFFERS=1`, only textures are
        // released here; a known one is not asked again.
        if !sweep_free_slot_buffers_on() {
            // SAFETY: a plain query on a resource the slot holds.
            let texture = look.seen.get(&k) == Some(&ptr)
                || unsafe { shown.GetDesc().Dimension } != D3D12_RESOURCE_DIMENSION_BUFFER;
            if !texture {
                look.seen.remove(&k);
                return None;
            }
        }
        *free_seen += 1;
        seen_twice(&mut look.seen, k, ptr).then_some(ptr)
    }

    /// Lets go of what free dynamic slot `k` shows, if that is still `ptr`: its descriptor becomes
    /// null and the resource is retired. The caller sees to it that no list is given the slot
    /// meanwhile: it holds the lock slots are taken under, or has marked the slot as taken.
    fn let_go_shown(&self, k: u32, ptr: usize) -> bool {
        use windows::core::Interface;
        let index = self.count + k;
        let Some(mut slot) = self.kept_guard(index) else {
            return false;
        };
        if slot.as_ref().map(|shown| shown.as_raw() as usize) != Some(ptr) {
            return false;
        }
        let old = slot.take();
        drop(slot);
        null_view(self.at(index));
        self.put(index);
        self.clear_twin(index);
        self.write_stride(index, victory_shader::emit::VIEW_NOT_CONSTANT, 0);
        if let Some(old) = old {
            crate::host::retire_resource(old);
        }
        true
    }

    /// The dynamic slots free, and all of them.
    #[cfg(all(feature = "ab", not(feature = "diagnostics")))]
    pub(crate) fn dynamic_free(&self) -> (u32, u32) {
        (self.free.load(std::sync::atomic::Ordering::Relaxed), self.dynamic)
    }

    /// Slot `index` owns nothing any more.
    pub(crate) fn let_go_slot(&self, index: u32) {
        self.keep_ref(index, None);
    }

    /// Whether dynamic slot `index` may own a resource: a load, no lock
    /// (see [`Self::owns`]; a pinned free slot counts as owning).
    pub(super) fn dynamic_owns(&self, index: u32) -> bool {
        if (index as usize) < self.kept_free.len() {
            return self.kept_free.get(index as usize).is_some_and(|slot| !slot.0.load(Ordering::Acquire).is_null());
        }
        index.checked_sub(self.count).and_then(|k| self.owns.get(k as usize)).is_none_or(|o| o.load(Ordering::Relaxed))
    }
}
