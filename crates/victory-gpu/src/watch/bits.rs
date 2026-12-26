//! Lock-free sparse atomic bitset over 64 KiB address-space blocks (`Bits`),
//! per-block shared-lock claims (`Claims`), and renderer port #6 counters.

use super::names;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

/// A bit per block of the address space, in pieces made when first needed
/// and never let go.
pub(super) struct Bits([AtomicPtr<BitsPiece>; Bits::PIECES]);

/// The bits of 4 GiB.
type BitsPiece = [AtomicU64; Bits::WORDS];

impl Bits {
    pub(super) const WORDS: usize = 1 << 10;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 15;

    pub(super) const fn new() -> Bits {
        Bits([const { AtomicPtr::new(std::ptr::null_mut()) }; Bits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Bits::WORDS)?.load(Ordering::Acquire);
        // SAFETY: null, or a piece made by `set_was`, which is never freed.
        unsafe { piece.as_ref() }
    }

    pub(super) fn set(&self, block: usize) {
        let _ = self.set_was(block);
    }

    /// Sets it if it was not set: whether it was not.
    pub(super) fn try_set(&self, block: usize) -> bool {
        self.set_was(block) == Some(false)
    }

    /// Sets it; whether it was set before (`None`: out of the address space).
    pub(super) fn set_was(&self, block: usize) -> Option<bool> {
        let word = block / 64;
        let place = self.0.get(word / Bits::WORDS)?;
        if place.load(Ordering::Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, Ordering::AcqRel, Ordering::Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        let bit = 1 << (block % 64);
        self.piece(word).map(|piece| piece[word % Bits::WORDS].fetch_or(bit, Ordering::SeqCst) & bit != 0)
    }

    /// The word holding the bit of `block`, if its piece exists.
    fn cell(&self, block: usize) -> Option<&AtomicU64> {
        let word = block / 64;
        self.piece(word).map(|piece| &piece[word % Bits::WORDS])
    }

    /// Whether it was set; it is not now.
    pub(super) fn clear_was(&self, block: usize) -> bool {
        let word = block / 64;
        let bit = 1 << (block % 64);
        self.piece(word).is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, Ordering::SeqCst) & bit != 0)
    }

    /// Those set of `[first, last)`, in order (`last` at most the address
    /// space's end).
    pub(super) fn set_in(&self, first: usize, last: usize) -> impl Iterator<Item = usize> + '_ {
        let last = last.min(Bits::PIECES * Bits::WORDS * 64).max(first);
        let mut word = first / 64;
        let end = last.div_ceil(64);
        let mut bits = 0u64;
        std::iter::from_fn(move || {
            loop {
                if bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    return Some((word - 1) * 64 + bit);
                }
                if word >= end {
                    return None;
                }
                match self.piece(word) {
                    Some(piece) => {
                        bits = piece[word % Bits::WORDS].load(Ordering::SeqCst) & in_word(word * 64, first, last);
                        word += 1;
                    }
                    None => word = (word / Bits::WORDS + 1) * Bits::WORDS,
                }
            }
        })
    }

    /// How many are set.
    pub(super) fn count(&self) -> usize {
        self.0
            .iter()
            .filter_map(|p| {
                // SAFETY: null, or a piece made by `set_was`, which is never freed.
                unsafe { p.load(Ordering::Acquire).as_ref() }
            })
            .map(|piece| piece.iter().map(|w| w.load(Ordering::SeqCst).count_ones() as usize).sum::<usize>())
            .sum()
    }

    /// Sixty-four of them.
    pub(super) fn word(&self, word: usize) -> u64 {
        self.piece(word).map_or(0, |piece| piece[word % Bits::WORDS].load(Ordering::SeqCst))
    }

    /// Whether it was set, and is no more.
    pub(super) fn take(&self, block: usize) -> bool {
        self.any(block, block + 1) && {
            let (word, bit) = (block / 64, 1 << (block % 64));
            self.piece(word).is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, Ordering::SeqCst) & bit != 0)
        }
    }

    pub(super) fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            piece[word % Bits::WORDS].fetch_and(!(1 << (block % 64)), Ordering::SeqCst);
        }
    }

    /// Whether a bit of `[first, last)` is set.
    pub(super) fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Bits::WORDS].load(Ordering::SeqCst) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        false
    }

    /// Whether the bits of all of `[first, last)` are set (not so of none).
    pub(super) fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Bits::WORDS].load(Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

/// Of the 64 blocks from `at` on, those in `[from, to)`, a bit each.
pub(super) fn in_word(at: usize, from: usize, to: usize) -> u64 {
    let low = from.saturating_sub(at).min(64);
    let high = to.saturating_sub(at).min(64);
    if low >= high { 0 } else { (u64::MAX >> (64 - (high - low))) << low }
}

/// The blocks a thread holding `GUARDS` shared is changing the state of.
static BUSY: Bits = Bits::new();

/// How many threads are parked on [`BUSY`] words in [`Claims::park_for`]
/// (nonzero only with `VICTORY_CLAIM_PARK`): a claim let go wakes the
/// address only if this is not 0, so with the switch off it costs one load.
static PARKED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether a claim not got after a short spin is waited for by parking on
/// the claim's word instead of `SwitchToThread` in a loop
/// (`VICTORY_CLAIM_PARK=1`, off by default, read once; A/B-able with
/// `VICTORY_AB=<s>,VICTORY_CLAIM_PARK`).
///
/// Why: the title's own threads waiting for a claim (a fault opening a block
/// while a refresh or `publish` holds it over a `VirtualProtect`, 17 us to
/// 6 ms) spun in `yield_now`, which is a kernel call (`ZwDelayExecution`, 1.0 %
/// of the title threads' samples and 1.8 % of `victory-heap-sync`'s, profile
/// prof2-1128-0019) answered at once when no other thread wants the core, and
/// that hands the core away without a wake when one does: the waiter is back
/// in the queue for a core while the holder, often itself ready and waiting
/// for one, is not helped. Parked, the waiter takes no core until the holder
/// lets go; the wake is one `WakeByAddressAll` by the holder, only when
/// somebody is parked ([`PARKED`]).
fn claim_park() -> bool {
    #[cfg(test)]
    if CLAIM_PARK_IN_TEST.get() {
        return true;
    }
    crate::toggled_off!("VICTORY_CLAIM_PARK")
}

#[cfg(test)]
thread_local! {
    /// [`claim_park`], for what this thread does.
    pub(super) static CLAIM_PARK_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// One-shot rendezvous after observing a held bit and before WaitOnAddress.
    /// Exists only in tests; no callback or channel on the production path.
    static PARK_BEFORE_WAIT_IN_TEST: std::cell::RefCell<Option<std::sync::mpsc::SyncSender<()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Claims of blocks ([`BUSY`]), let go when dropped.
pub(super) struct Claims(Vec<usize>, Option<names::Hold>);

impl Claims {
    /// The claims of `blocks` (in order, each once), waited for one after
    /// the other: who waits holds only claims of lower blocks.
    #[track_caller]
    pub(super) fn wait_for(blocks: &[usize]) -> Claims {
        debug_assert!(blocks.windows(2).all(|w| w[0] < w[1]));
        let mut spun = 0u64;
        let mut claims = Claims::none();
        for &block in blocks {
            let mut tries = 0u32;
            let mut waiting = None;
            while !BUSY.try_set(block) {
                if tries == 0 {
                    waiting = names::waiting_block(block);
                }
                tries += 1;
                spun += 1;
                if tries < 64 {
                    std::hint::spin_loop();
                } else if claim_park() {
                    Claims::park_for(block);
                } else {
                    std::thread::yield_now();
                }
            }
            drop(waiting);
            claims.got(block);
        }
        if spun != 0 {
            PORT6.claim_spins.fetch_add(spun, Ordering::Relaxed);
        }
        claims
    }

    /// `block`'s claim is this one's now.
    #[track_caller]
    fn got(&mut self, block: usize) {
        self.0.push(block);
        if self.1.is_none() {
            self.1 = names::held(names::Lock::Claim, true, std::panic::Location::caller());
        }
        if let Some(hold) = &self.1 {
            names::claimed(hold, block);
        }
    }

    /// Sleeps until `block`'s claim is let go (or 2 ms, or its word changed:
    /// the caller tries for the claim again either way). Takes no claim.
    ///
    /// Lost wake-ups: `PARKED` is raised (SeqCst) before the word is read, and
    /// a releaser clears the bit (SeqCst) before it reads `PARKED`; so either
    /// the releaser sees us and wakes the word, or we see the bit cleared and
    /// do not wait. A change between our read and the wait is caught by the
    /// wait itself, which compares the word to what we read.
    fn park_for(block: usize) {
        use windows_sys::Win32::System::Threading::WaitOnAddress;
        PARKED.fetch_add(1, Ordering::SeqCst);
        if let Some(cell) = BUSY.cell(block) {
            let seen = cell.load(Ordering::SeqCst);
            if seen & (1 << (block % 64)) != 0 {
                #[cfg(test)]
                PARK_BEFORE_WAIT_IN_TEST.with(|hook| {
                    if let Some(ready) = hook.borrow_mut().take() {
                        ready.send(()).unwrap();
                    }
                });
                // SAFETY: `cell` is a word of a piece that is never freed, `seen`
                // a local of the same size, which the call only reads.
                unsafe {
                    WaitOnAddress((&raw const *cell).cast(), (&raw const seen).cast(), size_of::<u64>(), 2);
                }
                PORT6.claim_parks.fetch_add(1, Ordering::Relaxed);
            }
        }
        PARKED.fetch_sub(1, Ordering::SeqCst);
    }

    /// The claim of `block` if it is free; nothing waited for.
    #[track_caller]
    pub(super) fn try_one(&mut self, block: usize) -> bool {
        let got = BUSY.try_set(block);
        if got {
            self.got(block);
        } else {
            PORT6.claims_missed.fetch_add(1, Ordering::Relaxed);
        }
        got
    }

    pub(super) fn none() -> Claims {
        Claims(Vec::new(), None)
    }

    pub(super) fn holds(&self, block: usize) -> bool {
        self.0.contains(&block)
    }
}

impl Drop for Claims {
    fn drop(&mut self) {
        for &block in &self.0 {
            BUSY.clear(block);
            if PARKED.load(Ordering::SeqCst) != 0
                && let Some(cell) = BUSY.cell(block)
            {
                // SAFETY: the address of a word that is never freed; nothing is read.
                unsafe { windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const *cell).cast()) };
            }
        }
    }
}

/// Named counters for renderer port #6's shared guard locking.
pub(super) struct Port6Stats {
    pub(super) faults: AtomicU64,
    pub(super) fault_wait_ns: AtomicU64,
    pub(super) guards: AtomicU64,
    pub(super) claims_missed: AtomicU64,
    pub(super) claim_spins: AtomicU64,
    pub(super) claim_parks: AtomicU64,
    pub(super) rested_hot: AtomicU64,
    pub(super) not_asked: AtomicU64,
    pub(super) hot: AtomicU64,
    pub(super) ring_opened: AtomicU64,
    pub(super) ring_open_ns: AtomicU64,
}

impl Port6Stats {
    const fn new() -> Self {
        Self {
            faults: AtomicU64::new(0),
            fault_wait_ns: AtomicU64::new(0),
            guards: AtomicU64::new(0),
            claims_missed: AtomicU64::new(0),
            claim_spins: AtomicU64::new(0),
            claim_parks: AtomicU64::new(0),
            rested_hot: AtomicU64::new(0),
            not_asked: AtomicU64::new(0),
            hot: AtomicU64::new(0),
            ring_opened: AtomicU64::new(0),
            ring_open_ns: AtomicU64::new(0),
        }
    }
}

pub(super) static PORT6: Port6Stats = Port6Stats::new();

/// Renderer port #6's line of the frame lines, per frame.
pub(crate) fn port_guard_line(frames: f64) {
    let take = |a: &AtomicU64| a.swap(0, Ordering::Relaxed) as f64 / frames;
    let faults = take(&PORT6.faults);
    let fault_wait_ns = take(&PORT6.fault_wait_ns);
    let guards = take(&PORT6.guards);
    let claims_missed = take(&PORT6.claims_missed);
    let claim_spins = take(&PORT6.claim_spins);
    let claim_parks = take(&PORT6.claim_parks);
    let rested_hot = take(&PORT6.rested_hot);
    let not_asked = take(&PORT6.not_asked);
    let hot = take(&PORT6.hot);
    let ring_opened = take(&PORT6.ring_opened);
    let ring_open_ns = take(&PORT6.ring_open_ns);
    if !super::port_guard()
        && [faults, fault_wait_ns, guards, claims_missed, claim_spins, claim_parks, rested_hot, not_asked, hot, ring_opened, ring_open_ns]
            .iter()
            .all(|&v| v == 0.0)
    {
        return;
    }
    tracing::info!(
        "renderer port 6 (VICTORY_PORT_GUARD=1) per frame: faults opened under the shared lock {:.1} ({:.2} ms waiting for it), \
         refreshes' guards done shared {:.1}, blocks left written for want of their claim {:.1}, spins for claims {:.0} (parks {:.1}, VICTORY_CLAIM_PARK); \
         blocks found hot {:.1}, rests longer for it {:.1} (VICTORY_GUARD_HOT); kernel askings left out for view memory {:.1}; \
         blocks of the table ring opened ahead {:.1}, {:.2} ms of the recording threads in those openings (VICTORY_TABLE_RING_OPEN)",
        faults,
        fault_wait_ns / 1e6,
        guards,
        claims_missed,
        claim_spins,
        claim_parks,
        hot,
        rested_hot,
        not_asked,
        ring_opened,
        ring_open_ns / 1e6,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The waiter reaches the actual parking path, having observed the bit
    /// held, before its owner releases it. The rendezvous tests the race
    /// between reading the word and entering WaitOnAddress (which must not
    /// lose the release). It cannot prove the kernel slept/woke the thread;
    /// that requires an external wait-state trace, not a timing assertion.
    #[test]
    fn parked_waiters_get_the_claim_after_release() {
        // A block of its own, away from what other tests use.
        let block = 0x7f00_0001usize;
        let rounds = 40u32;
        for _ in 0..rounds {
            let held = Claims::wait_for(&[block]);
            let (parking_tx, parking_rx) = std::sync::mpsc::sync_channel::<()>(0);
            let (got_tx, got_rx) = std::sync::mpsc::sync_channel::<()>(0);
            let waiter = std::thread::spawn(move || {
                CLAIM_PARK_IN_TEST.set(true);
                PARK_BEFORE_WAIT_IN_TEST.with(|hook| *hook.borrow_mut() = Some(parking_tx));
                let _got = Claims::wait_for(&[block]);
                got_tx.send(()).unwrap();
            });
            // The waiter read BUSY as set inside park_for; it is about to
            // call WaitOnAddress with that observed word. No sleep involved.
            parking_rx.recv().unwrap();
            assert!(BUSY.any(block, block + 1));
            assert!(got_rx.try_recv().is_err(), "waiter acquired the held claim");
            drop(held);
            got_rx.recv().unwrap();
            waiter.join().unwrap();
            assert!(!BUSY.any(block, block + 1));
        }
    }

    /// Mutual exclusion under parking: the unsynchronised read-modify-write
    /// of the counter loses a count if two threads ever hold the claim at
    /// once. (Lost wake-ups are covered by the test above.)
    #[test]
    fn contended_claims_with_parking_stay_mutually_exclusive() {
        let block = 0x7f00_0002usize;
        let n = std::sync::Arc::new(AtomicU64::new(0));
        let threads: Vec<_> = (0..6)
            .map(|_| {
                let n = n.clone();
                std::thread::spawn(move || {
                    CLAIM_PARK_IN_TEST.set(true);
                    for _ in 0..2000 {
                        let _c = Claims::wait_for(&[block]);
                        let v = n.load(Ordering::Relaxed);
                        std::hint::spin_loop();
                        n.store(v + 1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(n.load(Ordering::Relaxed), 12000);
    }
}
