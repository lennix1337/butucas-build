//! The card's memory as one budget: what the system allows and what the
//! layer aims to stay under. Ported from the fork CNF-Larp by recklessfish
//! (its `cardmem`), for the card-only mip levels (with `VICTORY_STREAM_PAGER`).
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory. The figures are asked once a frame and held, so that every reader
//! in a frame goes by the same ones. A lower budget is named with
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
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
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

/// The last look at the system: the frame and the time of it, and what it gave.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None });

/// The figures of this frame; the system is asked at the first call of a
/// frame (and after [`HELD`] where none begins). `None`: the system reports
/// none. Any thread.
pub(crate) fn figures() -> Option<Figures> {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return l.figures;
    }
    l.figures = crate::host::host().and_then(|h| h.video_memory()).map(|[budget, used, ..]| Figures { budget, used });
    (l.frame, l.at) = (frame, Some(Instant::now()));
    l.figures
}

/// Whether the streamed textures' heaps may grow by `bytes`, with `grown`
/// what they grew by since the frame's look: the use stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(grown: u64, bytes: u64) -> bool {
    figures().is_none_or(|f| f.used + grown + bytes <= f.target())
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
