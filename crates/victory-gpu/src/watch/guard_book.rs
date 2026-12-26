//! The book of guards (`Guards`, `Blocks`, `Opened`) behind one lock: which
//! blocks are protected, opened or resting, with their rest times.
//! Taken by the fault handler, the submit thread and the mapping hooks, each for
//! a short time. Guards rule 1. Neighbours: `protecting`, `landed`,
//! `block_state`.

use super::*;

/// Whether a block of `[start, end)` is view memory read-only by our hand:
/// the kernel keeps no written pages of it and would refuse an asking.
pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

/// [`published`] for the write-behind pump's certificates
/// ([`crate::dirty`]): whether the guards know all of `[start, end)` clean,
/// and the journal holds every write of it.
pub(crate) fn known_clean(start: usize, end: usize) -> bool {
    start < end && published(start, end)
}

/// How long a block the title wrote must have been quiet before the
/// write-behind pump copies it ([`crate::dirty`]): what a block rests after a
/// fault ([`rest`], or [`hot_rest`] if longer), and half a millisecond more,
/// so that the pump's asking finds the block closed again and guards it.
pub(crate) fn pump_quiet() -> std::time::Duration {
    rest().max(hot_rest()) + std::time::Duration::from_micros(500)
}

/// Whether nothing of `[start, end)` can have been written since an asking
/// noted it in the journal ([`PUBLISHED`]).
pub(super) fn published(start: usize, end: usize) -> bool {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (In this order: who puts something in beside a guard sets the one bit,
    // then clears the other, which an asking that is publishing the block may
    // just be setting.)
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last)
}

/// Since the last frame line: what asking about title memory was. Kernel
/// askings and the KiB they walked; view ranges answered by their bits, by
/// the guards whole clean, and block by block; blocks made read-only; blocks
/// opened by ourselves; nanoseconds waiting for the guards' lock and
/// nanoseconds of changing protections (all threads); questions to Windows
/// about holes; kernel askings refused; nanoseconds in kernel askings; the
/// 4 KiB pages they found written; the calls that changed protections of
/// title memory (`VirtualProtect`, all kinds); the blocks the calls of
/// [`unguard`] opened (against those calls: how well [`open_runs`] joins).
#[cfg(feature = "diagnostics")]
pub(super) static ASKS: [std::sync::atomic::AtomicU64; 15] = [const { std::sync::atomic::AtomicU64::new(0) }; 15];

#[cfg(feature = "diagnostics")]
pub(super) fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 15] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The guards' lock held alone, and shared: noted for the flight record's names ([`names`]).
pub(super) type GuardsAlone = names::Noted<std::sync::RwLockWriteGuard<'static, Guards>>;
pub(super) type GuardsShared = names::Noted<std::sync::RwLockReadGuard<'static, Guards>>;

/// The guards' lock, the wait for it counted.
#[track_caller]
pub(super) fn guards_timed() -> GuardsAlone {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// [`guards_shared`], the wait for it counted.
#[track_caller]
pub(super) fn guards_timed_shared() -> GuardsShared {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards_shared();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// A set of blocks, a bit each: a fault, or a look at a range of thousands of
/// blocks, is a few words of it and no walk through a tree of every guarded
/// block there is. Of atomic words (renderer port #6): a thread holding
/// [`GUARDS`] shared changes the bits of the blocks it holds the claims of
/// ([`BUSY`]), while others read and change other blocks' bits of the same
/// words. Who holds the lock alone sees and changes them as before.
pub(super) struct Blocks(pub(super) Bits);

impl Blocks {
    /// The blocks of 4 GiB (a piece of [`Bits`]).
    #[cfg(test)]
    pub(super) const IN_PIECE: usize = Bits::WORDS * 64;

    pub(super) const fn new() -> Blocks {
        Blocks(Bits::new())
    }

    pub(super) fn word(&self, word: usize) -> u64 {
        self.0.word(word)
    }

    pub(super) fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    /// Whether it was not there.
    pub(super) fn insert(&self, block: usize) -> bool {
        self.0.set_was(block) == Some(false)
    }

    /// Whether it was there.
    pub(super) fn remove(&self, block: usize) -> bool {
        self.0.clear_was(block)
    }

    pub(super) fn insert_all(&self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    /// Those of `range`, in order.
    pub(super) fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        // (Exclusive. No block's number is near the top.)
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .max(first);
        self.0.set_in(first, last)
    }

    pub(super) fn len(&self) -> usize {
        self.0.count()
    }
}

/// The bits of a word that are set, by number.
pub(super) struct BitsOf(pub(super) u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// Whether a write fault opens the view that was written and leaves the
/// page's other views read-only, not clean any more
/// (`VICTORY_OPEN_ONE_VIEW=0`: opens them all, as before).
///
/// The others were opened (a change of protection each, under the guards'
/// lock, with other faults waiting) and made read-only again when the page
/// was next taken, though the title writes through one of them: 586 faults a
/// frame opened 880 blocks (run faults-1). A write through one left as it was
/// faults, and opens it.
pub(super) fn open_one_view() -> bool {
    crate::toggled!("VICTORY_OPEN_ONE_VIEW")
}

/// How long a block the title has just opened by a write is left open by
/// those that take it (`VICTORY_GUARD_REST=<microseconds>`, 3,000 unless
/// given; `0`: not at all, as before).
///
/// 220 of a frame's 586 faults came within 3 ms after a refresh had taken the
/// block and made it read-only, while the title was still writing it, and
/// what a refresh takes is asked about again by the next within a millisecond
/// (run faults-1): made read-only, written, opened, up to a dozen times a
/// frame. A block that rests counts as written at each asking, so nothing is
/// missed; it is read-only at the first asking after its rest, which the
/// title's later writes are seen by.
pub(super) fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("VICTORY_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            std::env::var("VICTORY_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    /// [`rest`], for what this thread asks.
    pub(super) static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

pub(super) struct Guards {
    /// Blocks we made read-only.
    pub(super) protected: Blocks,
    /// Of those, the ones not written since a copy took them.
    pub(super) clean: Blocks,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    pub(super) absent: Blocks,
    /// Of those, the ones in placeholders ([`known_holes`]).
    pub(super) held: Blocks,
    /// Blocks that were absent and turned out to be other memory than views
    /// when something was there again: never guarded, copied every time.
    pub(super) foreign: BTreeSet<usize>,
    /// Blocks the runtime has unmapped in a change not yet done
    /// ([`title_memory_unmapping`]). Not in the sets above, and left as they
    /// are by [`guard`], which reports them written. Active kernel writes
    /// ([`kernel_writing`]) live in [`KERNEL_WRITES`] so streaming readers do
    /// not take `GUARDS` exclusively on every request.
    pub(super) changing: Vec<(usize, usize)>,
    /// Blocks whose page is shown at other addresses too and that were made
    /// read-only together with those (which are in it as well): what opens
    /// one opens them all. (A write's range can be huge, `fread`'s, so only
    /// these are looked up.)
    pub(super) aliased: Blocks,
    /// Blocks opened by a write fault, and when ([`rest`]); and how hot each
    /// is ([`hot_rest`]). Behind a lock of its own: faults note in it holding
    /// [`GUARDS`] shared.
    pub(super) opened: Mutex<std::collections::HashMap<usize, Opened, std::hash::BuildHasherDefault<PageHash>>>,
}

/// When a write fault opened a block, and how often it had been written again
/// soon after it was taken ([`hot_rest`]).
#[derive(Clone, Copy)]
pub(super) struct Opened {
    pub(super) at: std::time::Instant,
    pub(super) hot: u8,
}

/// How long a block the title writes again soon after each time it is taken
/// rests at most (renderer port #6, `VICTORY_GUARD_HOT=<ms>`; unset or 0:
/// off, [`rest`] for all). A block opened by a fault within its rest and
/// 50 ms more after it last was rests twice as long the next time, up to
/// this; one that stayed clean longer rests [`rest`] again. Such a block is
/// told as written at every asking while it rests (as a resting block always
/// was), so what is missed is nothing; what it costs is a look at its bytes
/// at every refresh of a copy over it instead of a protection change and a
/// fault each time.
pub(super) fn hot_rest() -> std::time::Duration {
    #[cfg(test)]
    if HOT_IN_TEST.get() != 0 {
        return std::time::Duration::from_millis(HOT_IN_TEST.get());
    }
    #[cfg(feature = "ab")]
    if crate::ab::pick("VICTORY_GUARD_HOT") == Some(false) {
        return std::time::Duration::ZERO;
    }
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *MS.get_or_init(|| {
        std::env::var("VICTORY_GUARD_HOT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0).min(1000)
    });
    if ms == 0 || !port_guard() {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::from_millis(ms)
}

impl Opened {
    /// How long a block opened so rests.
    pub(super) fn rest(&self, rest: std::time::Duration) -> std::time::Duration {
        if self.hot == 0 || rest.is_zero() {
            return rest;
        }
        let most = hot_rest();
        if most.is_zero() {
            return rest;
        }
        rest.saturating_mul(1 << self.hot.min(16)).min(most.max(rest))
    }
}

/// Blocks `(first, past_last)` currently being written by the kernel
/// ([`kernel_writing`]). Kept outside `GUARDS` so `kernel_writing` and its
/// `Drop` do not contend for an exclusive `GUARDS.write()` lock against list
/// threads, submit, and title write faults.
pub(super) static KERNEL_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(super) static KERNEL_WRITES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Whether a kernel write ([`kernel_writing`]) or a write through the
/// section's own window (`crate::lazy::aliased::pages_writing`) is under way
/// over any block of title memory `[from, to)`.
pub(crate) fn kernel_busy(from: usize, to: usize) -> bool {
    if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        return false;
    }
    let (first, last) = (from / BLOCK, to.div_ceil(BLOCK));
    KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(a, b)| a < last && b > first)
}

/// Lists blocks `[first, last)` as being written by the kernel, as
/// [`kernel_writing`] does, without opening the guards (the caller's writes
/// are through a view of its own that no guard covers).
pub(crate) fn kernel_list(first: usize, last: usize) {
    if first >= last {
        return;
    }
    KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner()).push((first, last));
    KERNEL_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Ends [`kernel_list`].
pub(crate) fn kernel_unlist(first: usize, last: usize) {
    if first >= last {
        return;
    }
    let mut kw = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = kw.iter().position(|&r| r == (first, last)) {
        kw.swap_remove(i);
    }
    KERNEL_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::Release);
}

/// Whether the blocks of title memory `[from, to)` are all guarded (read-only
/// by our hand, or noted to be, ahead of the protection: `Some(true)`), none
/// is (`Some(false)`), or some are (`None`).
pub(crate) fn guard_state(from: usize, to: usize) -> Option<bool> {
    let (first, last) = (from / BLOCK, to.div_ceil(BLOCK));
    let set = (first..last).filter(|&block| PROTECTED.any(block, block + 1)).count();
    match set {
        0 => Some(false),
        n if n == last - first => Some(true),
        _ => None,
    }
}

impl Guards {
    pub(super) fn left_alone(&self, block: usize) -> bool {
        if self.changing.iter().any(|&(first, last)| (first..last).contains(&block)) {
            return true;
        }
        if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return false;
        }
        let kw = KERNEL_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        kw.iter().any(|&(first, last)| (first..last).contains(&block))
    }

    /// Whether `block` is left open for now: the title has just written it.
    pub(super) fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        // The block the ring of descriptor tables hands out of is being written, and the one opened ahead of it is
        // next: a guard on that one between its opening and the ring's arrival would fault every thread there
        // ([`open_table_ring`]).
        if victory_core::r2gap::filling().is_some_and(|f| block == f || block == f + 1)
            && crate::toggled!("VICTORY_TABLE_RING_OPEN")
        {
            return true;
        }
        if rest.is_zero() {
            return false;
        }
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        opened.get(&block).is_some_and(|o| {
            let elapsed = o.at.elapsed();
            let longer = o.rest(rest);
            if elapsed >= rest && elapsed < longer {
                PORT6.rested_hot.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            elapsed < longer
        })
    }

    /// A write fault opened `block`.
    pub(super) fn opened(&self, block: usize) {
        const MANY: usize = 1 << 13;
        let rest = rest();
        let mut opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        if opened.len() >= MANY {
            let keep = std::time::Duration::from_millis(50).max(hot_rest() + std::time::Duration::from_millis(50));
            opened.retain(|_, o| o.at.elapsed() < keep);
            if opened.len() >= MANY {
                opened.clear();
            }
        }
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        let now = std::time::Instant::now();
        let hot = match opened.get(&block) {
            // Written again within its rest and a little more: hotter.
            Some(o) if !hot_rest().is_zero() && now.duration_since(o.at) < o.rest(rest) + std::time::Duration::from_millis(50) => {
                PORT6.hot.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                o.hot.saturating_add(1).min(16)
            }
            _ => 0,
        };
        opened.insert(block, Opened { at: now, hot });
    }
}

/// Read by many threads at once with renderer port #6 ([`port_guard`]), held
/// alone otherwise and by what changes more than single blocks' states.
pub(super) static GUARDS: RwLock<Guards> = RwLock::new(Guards {
    protected: Blocks::new(),
    clean: Blocks::new(),
    absent: Blocks::new(),
    held: Blocks::new(),
    foreign: BTreeSet::new(),
    changing: Vec::new(),
    aliased: Blocks::new(),
    opened: Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())),
});

/// The guards, alone.
#[track_caller]
pub(super) fn guards() -> GuardsAlone {
    names::acquire(names::Lock::Guards, true, || GUARDS.try_write().ok(), || {
        waited(3, || GUARDS.write().unwrap_or_else(|e| e.into_inner()))
    })
}

/// The guards, shared (renderer port #6): what changes a block's state holds
/// its claim ([`Claims`]).
#[track_caller]
pub(super) fn guards_shared() -> GuardsShared {
    names::acquire(names::Lock::Guards, false, || GUARDS.try_read().ok(), || {
        waited(3, || GUARDS.read().unwrap_or_else(|e| e.into_inner()))
    })
}
