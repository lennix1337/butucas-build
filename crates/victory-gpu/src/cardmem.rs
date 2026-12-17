//! The card's memory as one budget: what the system allows and what the
//! layer aims to stay under. Ported from the fork CNF-Larp by recklessfish
//! (its `cardmem`), for the card-only mip levels (with `VICTORY_STREAM_PAGER`).
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory. The figures are asked once a frame and held, so that every reader
//! in a frame goes by the same ones. New texture blocks made during that
//! snapshot, and blocks being made by other callers, must be counted as
//! well, before the driver reports their use. A lower budget is named with
//! `VICTORY_CARD_BUDGET_MB` (`Host::video_memory`). The target is the budget
//! less a margin ([`Figures::target`]): the system's budget moves by
//! hundreds of MB while a title runs.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or `VICTORY_CARD_BUDGET_MB` where lower.
    pub(crate) budget: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget
            .saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (the fork's `mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame, time, figures and bytes of texture
/// blocks at that look. New blocks are accounted until the next look.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
}

impl Look {
    fn held(&self, frame: u64, now: Instant) -> bool {
        self.at
            .is_some_and(|at| self.frame == frame && now.saturating_duration_since(at) < HELD)
    }

    fn refresh(
        &mut self,
        frame: u64,
        now: Instant,
        heaps: impl FnOnce() -> u64,
        figures: impl FnOnce() -> Option<Figures>,
    ) -> (Option<Figures>, u64) {
        if !self.held(frame, now) {
            // Invalidate the publication before either callback. If a query
            // unwinds, even a recovered poisoned LOOK cannot reuse a partial
            // or previous snapshot as a fresh one.
            self.at = None;
            // The order matters: heaps made between these reads must be
            // charged, even if the driver has not updated its used figure.
            let heaps = heaps();
            let figures = figures();
            // The 50 ms hold begins after both samples complete, not before
            // a potentially slow DXGI query.
            *self = Self { frame, at: Some(Instant::now()), figures, heaps };
        }
        (self.figures, self.heaps)
    }
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    frame: 0,
    at: None,
    figures: None,
    heaps: 0,
});

/// The figures and texture block bytes of this frame's look. Both must come
/// from the same look so that new blocks do not reuse stale headroom. Take
/// the heap count *before* the DXGI query: a new heap made between those
/// reads must remain in the subsequent growth delta, even if DXGI has not
/// reported its allocation yet.
fn look() -> (Option<Figures>, u64) {
    let frame = crate::frame::current();
    let mut l = LOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    l.refresh(
        frame,
        Instant::now(),
        || crate::texheap::bytes()[0],
        || {
            crate::host::host()
                .and_then(|h| h.video_memory())
                .map(|[budget, used, ..]| Figures { budget, used })
        },
    )
}

/// The card's memory as the layer goes by it this frame. `None`: the system
/// reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The GPU-memory budget decision for a saved look, texture blocks held now,
/// and blocks still being made by other callers. A block released during
/// this window can offset a new block; only the *net* pool growth is charged.
fn grow_fits(
    figures: Option<Figures>,
    at_look: u64,
    heaps_now: u64,
    pending: u64,
    bytes: u64,
) -> bool {
    let Some(f) = figures else { return true };
    let grown = heaps_now.saturating_sub(at_look);
    f.used
        .checked_add(grown)
        .and_then(|used| used.checked_add(pending))
        .and_then(|used| used.checked_add(bytes))
        .is_some_and(|used| used <= f.target())
}

/// How many bytes of new blocks the layer has admitted but whose texture
/// allocation has not returned yet. A second caller cannot spend the same
/// headroom while the first is inside CreateHeap / CreatePlacedResource.
static GROWING: Mutex<u64> = Mutex::new(0);

/// Atomically charges a new admission to the provisional budget. Called
/// while holding `GROWING`; it is also exercised with an isolated Mutex by
/// the concurrent budget regression test.
fn claim(
    figures: Option<Figures>,
    at_look: u64,
    heaps_now: u64,
    pending: &mut u64,
    bytes: u64,
) -> bool {
    let Some(total) = pending.checked_add(bytes) else {
        return false;
    };
    if !grow_fits(figures, at_look, heaps_now, *pending, bytes) {
        return false;
    }
    *pending = total;
    true
}

/// One provisional allowance for an in-flight pool allocation. Returning
/// from the allocator (including failure) gives it back; any new real blocks
/// then appear in `texheap::bytes`. The guard never holds the mutex while
/// creating resources or waiting for the GPU.
#[must_use = "keep this allowance alive until the pool allocation returns"]
pub(crate) struct GrowthPermit<'a> {
    pending: &'a Mutex<u64>,
    bytes: u64,
}

impl Drop for GrowthPermit<'_> {
    fn drop(&mut self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pending = pending
            .checked_sub(self.bytes)
            .expect("texture growth reservation accounted");
    }
}

/// Reserve `bytes` of potential streamed texture heap growth through the
/// whole pool call. Checks real blocks plus provisional allowances under one
/// mutex, preventing two simultaneous callers from spending the same room.
/// With no system figures the allocation may proceed, but remains reserved
/// until it completes in case figures become available meanwhile.
pub(crate) fn may_grow(bytes: u64) -> Option<GrowthPermit<'static>> {
    let (figures, at_look) = look();
    let mut pending = GROWING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Lock order: GROWING -> TEXTURES. Neither pool::texture nor the pool
    // reclaimer acquires GROWING, and the permit drops after they return.
    let heaps_now = crate::texheap::bytes()[0];
    claim(figures, at_look, heaps_now, &mut pending, bytes).then(|| GrowthPermit {
        pending: &GROWING,
        bytes,
    })
}

// What was given up and what went past the target, since the last line.
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 0;
pub(crate) const KEPT_DROPPED_BYTES: usize = 1;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 2;
pub(crate) const OWN_HEAP: usize = 3;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (the fork's `texheap`, not ported).
pub(crate) const PLACED: usize = 4;
pub(crate) const PLACED_SMALL: usize = 5;
pub(crate) const PLACED_SMALL_SAVED: usize = 6;
const COUNTS: usize = 7;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_texture_blocks_consume_the_same_fifty_ms_budget() {
        const GIB: u64 = 1 << 30;
        const BLOCK: u64 = 64 << 20;
        // A 12 GiB card: its target leaves the ordinary 1/16 margin.
        let budget = 12 * GIB;
        let target = Figures { budget, used: 0 }.target();
        let figures = Some(Figures {
            budget,
            used: target - 2 * BLOCK,
        });
        let at_look = 2 * GIB;

        // Without subtracting actual block growth each call would see the
        // same 128 MiB headroom and admit any number of 64 MiB blocks.
        assert!(grow_fits(figures, at_look, at_look, 0, BLOCK));
        assert!(grow_fits(figures, at_look, at_look + BLOCK, 0, BLOCK));
        assert!(!grow_fits(figures, at_look, at_look + 2 * BLOCK, 0, BLOCK));
        assert!(!grow_fits(figures, at_look, at_look + 3 * BLOCK, 0, BLOCK));

        // Once a new frame/50 ms refresh sees the increased usage it must
        // not count the growth twice. Releasing unrelated card memory lets
        // the new snapshot accept exactly one more block.
        let refreshed = Some(Figures {
            budget,
            used: target - BLOCK,
        });
        let next_look = at_look + 2 * BLOCK;
        assert!(grow_fits(refreshed, next_look, next_look, 0, BLOCK));
        assert!(!grow_fits(
            refreshed,
            next_look,
            next_look + BLOCK,
            0,
            BLOCK
        ));
    }

    #[test]
    fn a_frame_reuses_its_look_until_the_fifty_ms_window_ends() {
        let now = Instant::now();
        let look = Look {
            frame: 7,
            at: Some(now),
            figures: None,
            heaps: 64 << 20,
        };
        assert!(look.held(7, now));
        assert!(look.held(7, now + HELD - Duration::from_nanos(1)));
        assert!(!look.held(7, now + HELD));
        assert!(!look.held(8, now + Duration::from_millis(1)));
    }

    #[test]
    fn snapshot_counts_growth_between_heap_and_dxgi_queries() {
        use std::cell::Cell;

        const BLOCK: u64 = 64 << 20;
        let budget = 12 << 30;
        let target = Figures { budget, used: 0 }.target();
        let heaps = Cell::new(2 << 30);
        let mut look = Look {
            frame: 0,
            at: None,
            figures: None,
            heaps: 0,
        };
        let (figures, counted) = look.refresh(
            1,
            Instant::now(),
            || heaps.get(),
            || {
                // Simulates a concurrent heap becoming visible in the pool
                // before the DXGI usage catches up to its allocation.
                heaps.set(heaps.get() + BLOCK);
                Some(Figures {
                    budget,
                    used: target - BLOCK,
                })
            },
        );
        assert_eq!(counted, 2 << 30);
        assert!(!grow_fits(figures, counted, heaps.get(), 0, BLOCK));
    }

    #[test]
    fn failed_refresh_never_publishes_a_mixed_or_fresh_snapshot() {
        let now = Instant::now();
        let mut look = Look {
            frame: 7,
            at: Some(now),
            figures: Some(Figures { budget: 100, used: 50 }),
            heaps: 30,
        };
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            look.refresh(8, now, || 40, || panic!("DXGI query failed"));
        }));
        assert!(failed.is_err());
        assert_eq!(look.heaps, 30);
        assert_eq!(look.figures.unwrap().used, 50);
        assert!(!look.held(7, now));
        assert!(!look.held(8, now));
        let (figures, heaps) = look.refresh(8, now, || 45, || Some(Figures { budget: 100, used: 60 }));
        assert_eq!((figures.unwrap().used, heaps), (60, 45));
        assert!(look.held(8, Instant::now()));
    }

    #[test]
    fn texture_budget_counts_net_blocks_and_never_wraps() {
        const BLOCK: u64 = 64 << 20;
        let f = Some(Figures {
            budget: 12 << 30,
            used: 10 << 30,
        });
        let blocks = 3 << 30;
        // An emptied pool block is not outstanding growth from the look.
        assert!(grow_fits(f, blocks, blocks - BLOCK, 0, BLOCK));
        assert!(grow_fits(f, blocks, blocks, 0, BLOCK));
        assert!(!grow_fits(
            Some(Figures {
                budget: u64::MAX,
                used: u64::MAX - 3
            }),
            blocks,
            blocks,
            0,
            BLOCK
        ));
        assert!(grow_fits(None, blocks, blocks + 100 * BLOCK, 0, BLOCK));
    }

    #[test]
    fn concurrent_callers_cannot_spend_the_same_snapshot_margin() {
        use std::sync::Barrier;

        const BLOCK: u64 = 64 << 20;
        const TWO_BLOCKS: u64 = 2 * BLOCK;
        let budget = 12 << 30;
        let target = Figures { budget, used: 0 }.target();
        let figures = Some(Figures {
            budget,
            used: target - TWO_BLOCKS,
        });
        let at_look = 3 << 30;
        let pending = Mutex::new(0);
        let begin = Barrier::new(4);
        let all_claimed = Barrier::new(4);

        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..3)
                .map(|_| {
                    scope.spawn(|| {
                        begin.wait();
                        // Every caller sees the same stale pool byte count,
                        // as when the first D3D12 CreateHeap is still running.
                        let allowance = {
                            let mut held = pending.lock().unwrap();
                            claim(figures, at_look, at_look, &mut held, TWO_BLOCKS).then(|| {
                                GrowthPermit {
                                    pending: &pending,
                                    bytes: TWO_BLOCKS,
                                }
                            })
                        };
                        all_claimed.wait();
                        let admitted = allowance.is_some();
                        drop(allowance);
                        admitted
                    })
                })
                .collect();
            begin.wait();
            all_claimed.wait();
            assert_eq!(
                workers
                    .into_iter()
                    .map(|w| w.join().unwrap())
                    .filter(|&admitted| admitted)
                    .count(),
                1
            );
        });
        assert_eq!(*pending.lock().unwrap(), 0);
        // Once the successful call is reflected by the pool's block count,
        // its released allowance cannot admit another call on stale DXGI.
        assert!(!grow_fits(
            figures,
            at_look,
            at_look + TWO_BLOCKS,
            0,
            TWO_BLOCKS
        ));
    }

    #[test]
    fn provisional_claims_are_refunded_after_failed_pool_allocations() {
        const BLOCK: u64 = 64 << 20;
        let budget = 12 << 30;
        let target = Figures { budget, used: 0 }.target();
        let f = Some(Figures {
            budget,
            used: target - BLOCK,
        });
        let pending = Mutex::new(0u64);
        let first = {
            let mut held = pending.lock().unwrap();
            assert!(claim(f, 0, 0, &mut held, BLOCK));
            GrowthPermit {
                pending: &pending,
                bytes: BLOCK,
            }
        };
        assert!(!claim(f, 0, 0, &mut pending.lock().unwrap(), BLOCK));
        // Model a failed CreateHeap: the pool did not add a real block.
        // Dropping the allowance must release all provisional bytes.
        drop(first);
        assert_eq!(*pending.lock().unwrap(), 0);
        let second = {
            let mut held = pending.lock().unwrap();
            assert!(claim(f, 0, 0, &mut held, BLOCK));
            GrowthPermit {
                pending: &pending,
                bytes: BLOCK,
            }
        };
        drop(second);
        assert_eq!(*pending.lock().unwrap(), 0);
    }
}
