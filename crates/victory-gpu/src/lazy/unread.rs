//! Pieces in memory that was never committed are left on the card and not
//! compared (`VICTORY_COMPARE_UNCOMMITTED`; on, `=0` off; needs
//! `VICTORY_LAZY_POOL_RESERVED` and the aliased views).
//!
//! The title's pool of card-only resources is a reserved section: no page of
//! it is committed, so no processor code can read or write one without a
//! fault that commits it first (`crate::title_memory`). Until then the
//! compare of such a piece finds nothing anybody can see. Before, it was
//! compared every submission, and left on the card only once found changed.
//! Now it is left at its first declaration and not hashed again.
//!
//! Where the bytes are: on the card only. Title memory there does not exist,
//! and the compare's hash of the piece goes stale while it is left out. Two
//! things make that safe:
//! - a commit sets [`COMMITTED`] before the pieces there land. A flight that
//!   left a piece out looks at it when it lands ([`owed`]): committed and no
//!   longer left, it is fetched as a changed piece is;
//! - a piece once left out whose memory is committed afterwards is fetched at
//!   every declaration, never again judged by its old hash.
//!
//! A piece that lands with its memory still uncommitted (a change of mapping)
//! fetches nothing and was read by nobody ([`unbacked`]): it may be left again,
//! and its next declaration leaves it.
//!
//! A commit by a call faults nowhere, so the layer says so itself:
//! [`committed_by_call`] for the title's allocations, [`pool_committed`] for
//! our writes through a section's window. The title's own `VirtualAlloc` is
//! seen only with the pool audit (nothing of the title is known to commit a
//! view of its pool that way).
//!
//! Threads: [`parts`] on the thread that plans a submission's compare, [`owed`]
//! on the relay, [`pool_committed`] in the fault handler and in the writers of
//! a section, [`committed_by_call`] on the thread that allocates.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};

use super::aliased;
use crate::shadow::Shadow;

/// A page of the pool was committed, at some time in this run.
static COMMITTED: AtomicBool = AtomicBool::new(false);

/// Pieces left out of compares since the last diagnostics line, and their bytes.
static OUT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// In a piece's word: it was left out of a compare at least once. The other
/// bits are the frame until which it is not asked about again.
const SKIPPED: u32 = 1 << 31;

/// Frames until a piece whose memory was committed is looked at again (a
/// change of mapping may put the pool there), and one that could not be left.
const NOT_THERE: u32 = 600;
const REFUSED: u32 = 64;

/// A run of neighbouring pieces a flight left out of its compare.
pub(crate) struct Unread {
    shadow: Arc<Shadow>,
    /// Offsets in the copy.
    lo: usize,
    hi: usize,
}

impl Unread {
    /// The copy and the run's places among its pieces.
    pub(crate) fn pieces(&self) -> (&Shadow, std::ops::Range<u32>) {
        let span = self.shadow.card_run(self.lo, self.hi);
        (&self.shadow, span.first..span.first + span.pieces)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Compare,
    /// Committed since it was left out: fetched whatever its hash says.
    Fetch,
    Out,
}

pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_COMPARE_UNCOMMITTED") && super::on() && aliased::on() && aliased::pool_reserved_on()
}

/// Called before pages of the pool are committed.
pub(crate) fn pool_committed() {
    COMMITTED.store(true, Ordering::SeqCst);
}

/// Title memory `[at, at + len)` was committed by a call, which faults
/// nowhere: in a view of a section, what is left on the card there lands as
/// at a fault.
pub(crate) fn committed_by_call(at: usize, len: usize) {
    if len == 0 || !aliased::any() || !on() {
        return;
    }
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    if got != 0 && info.Type == MEM_MAPPED {
        pool_committed();
        aliased::land_range(at, at.saturating_add(len));
    }
}

/// Whether the piece at title addresses `[from, to)` was left in the pool and
/// none of it is committed: landing it fetches nothing.
pub(super) fn unbacked(from: usize, to: usize) -> bool {
    aliased::is_reserved_at(from) && aliased::reserved_view_region(from, to - from)
}

/// Whether `[lo, hi)` (offsets) lies in the pieces left on the card in
/// uncommitted memory ([`super::Held::reserved`]).
fn within(reserved: &[(usize, usize)], lo: usize, hi: usize) -> bool {
    let i = reserved.partition_point(|&(a, _)| a <= lo);
    i > 0 && reserved[i - 1].1 >= hi
}

/// The parts of declared range `[from, to)` (title addresses) of `shadow`
/// that the submission's card work is for, each with whether it is fetched
/// without a compare. What is left out goes into `out`. With `take` false
/// nothing new is left out.
pub(crate) fn parts(shadow: &Arc<Shadow>, from: usize, to: usize, take: bool, out: &mut Vec<Unread>) -> Vec<(usize, usize, bool)> {
    let whole = vec![(from, to, false)];
    if !take || !on() || !shadow.carded() || super::private(shadow) {
        return whole;
    }
    let Some(span) = shadow.card_span(from, to) else { return whole };
    let held = &shadow.lazy;
    let start = shadow.span().0 as usize;
    let committed = COMMITTED.load(Ordering::SeqCst);
    let frame = crate::frame::current() as u32 & !SKIPPED;
    let mut kinds = vec![Kind::Compare; span.pieces as usize];
    // (Pieces to leave now, by their place in the span.)
    let mut ask: Vec<(u32, (usize, usize))> = Vec::new();
    let mut words = held.unread.lock().unwrap_or_else(|e| e.into_inner());
    let end = (span.first + span.pieces) as usize;
    if words.len() < end {
        words.resize(end, 0);
    }
    {
        let reserved = super::waited(&held.reserved, super::WAIT_LEFT);
        for i in 0..span.pieces {
            let (lo, hi) = shadow.card_piece(&span, i);
            if lo >= hi {
                continue;
            }
            let word = &mut words[(span.first + i) as usize];
            if within(&reserved, lo, hi) {
                kinds[i as usize] = Kind::Out;
                continue;
            }
            // A piece once left out, in a run where the pool was touched: by
            // what its memory is now.
            let stale = *word & SKIPPED != 0 && committed;
            if !stale && *word & !SKIPPED > frame {
                continue;
            }
            if aliased::reserved_view_region(start + lo, hi - lo) {
                if *word & !SKIPPED <= frame {
                    ask.push((i, (lo, hi)));
                }
            } else {
                *word = (*word & SKIPPED) | again(frame, NOT_THERE, span.first + i);
                if stale {
                    kinds[i as usize] = Kind::Fetch;
                }
            }
        }
    }
    if !ask.is_empty() {
        let pieces: Vec<(usize, usize)> = ask.iter().map(|a| a.1).collect();
        // The landings a copy goes by first are there to spare protections
        // and faults on memory the title does use: none of this exists, and
        // a copy shaders never change would not get them.
        held.seen.fetch_max(super::learn(), Ordering::Relaxed);
        let left = super::defer(shadow, &pieces);
        let reserved = super::waited(&held.reserved, super::WAIT_LEFT);
        for (&(i, (lo, hi)), left) in ask.iter().zip(left) {
            if left && within(&reserved, lo, hi) {
                kinds[i as usize] = Kind::Out;
            } else {
                let word = &mut words[(span.first + i) as usize];
                *word = (*word & SKIPPED) | again(frame, REFUSED, span.first + i);
            }
        }
    }
    if kinds.iter().all(|&k| k == Kind::Compare) {
        return whole;
    }
    let (mut i, mut bytes) = (0, 0);
    for run in kinds.chunk_by(|a, b| (*a == Kind::Out) == (*b == Kind::Out)) {
        let n = run.len() as u32;
        if run[0] == Kind::Out {
            let (lo, hi) = (shadow.card_piece(&span, i).0, shadow.card_piece(&span, i + n - 1).1);
            for word in &mut words[(span.first + i) as usize..][..run.len()] {
                *word |= SKIPPED;
            }
            bytes += (hi - lo) as u64;
            OUT[0].fetch_add(u64::from(n), Ordering::Relaxed);
            out.push(Unread { shadow: shadow.clone(), lo, hi });
        }
        i += n;
    }
    OUT[1].fetch_add(bytes, Ordering::Relaxed);
    joined(&kinds, |i| {
        let (lo, hi) = shadow.card_piece(&span, i as u32);
        (start + lo, start + hi)
    })
}

/// The frame from which a piece is asked about again: `wait` frames on, spread
/// by its place, or a copy's pieces (asked together the first time, a query
/// each) would all be asked again in one frame.
fn again(frame: u32, wait: u32, piece: u32) -> u32 {
    (frame + wait + piece % wait) & !SKIPPED
}

/// The pieces that are not [`Kind::Out`], neighbours of one kind joined.
fn joined(kinds: &[Kind], piece: impl Fn(usize) -> (usize, usize)) -> Vec<(usize, usize, bool)> {
    let mut out: Vec<(usize, usize, bool)> = Vec::new();
    for (i, &kind) in kinds.iter().enumerate() {
        if kind == Kind::Out {
            continue;
        }
        let (from, to) = piece(i);
        if from >= to {
            continue;
        }
        let fetch = kind == Kind::Fetch;
        match out.last_mut() {
            Some(last) if last.1 == from && last.2 == fetch => last.1 = to,
            _ => out.push((from, to, fetch)),
        }
    }
    out
}

/// Of what a flight that has run left out of its compare: what is to be
/// fetched now, its memory having been committed since. Nothing unless the
/// pool was touched.
pub(crate) fn owed(unread: &[Unread]) -> Vec<(Arc<Shadow>, usize, usize)> {
    if unread.is_empty() || !COMMITTED.load(Ordering::SeqCst) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for u in unread {
        let start = u.shadow.span().0 as usize;
        let span = u.shadow.card_run(u.lo, u.hi);
        let reserved = super::waited(&u.shadow.lazy.reserved, super::WAIT_LEFT);
        for i in 0..span.pieces {
            let (lo, hi) = u.shadow.card_piece(&span, i);
            if lo < hi && !within(&reserved, lo, hi) && !aliased::reserved_view_region(start + lo, hi - lo) {
                out.push((u.shadow.clone(), lo, hi));
            }
        }
    }
    out
}

/// The diagnostics line.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [pieces, bytes] = [0, 1].map(|i| OUT[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if pieces > 0. {
        tracing::info!(
            "compares left out per frame, memory never committed (VICTORY_COMPARE_UNCOMMITTED): {pieces:.0} pieces, {:.2} MB; the pool touched in this run: {}",
            bytes / 1e6,
            COMMITTED.load(Ordering::Relaxed)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_left_out_is_cut_from_the_range_and_nothing_else() {
        use Kind::{Compare, Fetch, Out};
        // A range that starts and ends inside a piece.
        let piece = |i: usize| (if i == 0 { 16 } else { i * 64 }, if i == 5 { 5 * 64 + 8 } else { (i + 1) * 64 });
        assert_eq!(joined(&[Out, Compare, Compare, Out, Fetch, Compare], piece), [(64, 192, false), (256, 320, true), (320, 328, false)]);
        assert_eq!(joined(&[Compare, Out], piece), [(16, 64, false)]);
        assert!(joined(&[Out, Out], piece).is_empty());
    }
}
