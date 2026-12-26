//! Tracks 64 KiB pieces written by shaders for experimental learned declarations.
//!
//! Every declared span is compared after every submission, but for memory that
//! was never committed (`crate::lazy::unread`, which notes it as written). An old
//! COMPARE_HOT shortcut deferred a cold piece's second compare in a frame;
//! that allowed a queue fence to be published while title memory still held
//! the old bytes. Recent history cannot prove a shader did not write a piece.
//!
//! VICTORY_COMPARE_HOT remains a legacy opt-in for this tracking and its
//! census, which VICTORY_DECLARE_LEARNED depends on. It never narrows the
//! comparison ([`rare`] does, off). Naming it in VICTORY_AB keeps the history in both phases,
//! as before; learned declarations remain a separate experimental shortcut.
//!
//! The submitting thread initializes the pieces, and the landing threads
//! note changes with per-piece atomics.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, RwLock};

use crate::shadow::Shadow;

/// The legacy tracking switch; comparisons are integral for either value.
pub(super) fn on() -> bool {
    crate::toggled_off!("VICTORY_COMPARE_HOT")
}

/// Tracking requested at startup or named by A/B: keep history in both phases.
fn named() -> bool {
    static NAMED: OnceLock<bool> = OnceLock::new();
    *NAMED.get_or_init(|| {
        #[cfg(feature = "ab")]
        if crate::ab::bit("VICTORY_COMPARE_HOT").is_some() {
            return true;
        }
        on()
    })
}

/// Frames from 1 on, never 0.
fn frame() -> u32 {
    crate::frame::current() as u32 + 1
}

/// A copy's pieces ([`Shadow::hot_pieces`]), made when one is first declared.
#[derive(Default)]
pub(crate) struct Pieces {
    all: OnceLock<Box<[Piece]>>,
    /// The frame they were made in.
    since: AtomicU32,
    /// [`may_write`]: the frame of `runs`, 0 when they are to be made again.
    at: AtomicU32,
    runs: RwLock<Arc<Vec<(usize, usize)>>>,
    /// The copy's place in the store marks' space (`crate::marks`).
    pub(crate) marks: crate::marks::Base,
}

/// Whether what shaders may write of a copy in the card's memory is what they
/// were found to write (`VICTORY_DECLARE_LEARNED=1`; off by default, live with
/// `VICTORY_AB`; only with tracking requested through `VICTORY_COMPARE_HOT`).
///
/// The title declares views of its whole 174 MB heap as written: some thirty
/// of the frame's submissions, for skinning passes that write at places they
/// read out of job records. Of its 2,784 pieces of 64 KiB 120 to 150 were
/// found changed in four seconds (f3-1129-1744), but all of it counts as under
/// writes: every page the title's CPU writes there (its rings of constants, 30
/// MB a frame) is compared and merged under the flights, every constant read
/// from it is a step on the card, and a submission that reads any of it is not
/// joined to the one before.
///
/// With the switch the pieces a compare found changed in the last
/// [`LEARNED_FRAMES`], and their neighbours, are what shaders may write; the
/// rest of a declared range is refreshed and read as if it had not been
/// declared. The compare still covers all of it, so a write elsewhere is found
/// and put into title memory as before, and its piece counts from then on.
///
/// What can go wrong: the first time shaders write a piece, if the title's CPU
/// writes the same 64 KiB while the flight is in the air, the refresh may put
/// the page's older bytes over the shader's, and a constant read there is read
/// as before that flight. (What the title writes is safe: a refresh notes its
/// bytes as going up before they are in the CPU's side, and the landing leaves
/// out what goes up.)
pub(crate) fn learned() -> bool {
    crate::toggled_off!("VICTORY_DECLARE_LEARNED") && named()
}

/// Whether the pages of 4 KiB a landing found new bytes in, and the one at each
/// side, are what shaders may write of such a piece, not all of it and its
/// neighbours (`VICTORY_DECLARE_PAGES=1`; off by default, live with
/// `VICTORY_AB`; only with [`learned`]).
///
/// The title's rings of constants lie in the same 64 KiB as what its shaders
/// write: 290 pages a frame were compared and merged under the flights, 64,708
/// runs of 22 bytes (esd-1129), 4.4 ms of the submitting thread, and groups
/// ended because a part read a constant next to a skinned vertex. Nothing moves
/// otherwise: no copy is added, the pages of those rings go up as any refresh.
/// What can go wrong is what can with [`learned`], for a page shaders write for
/// the first time while the title writes that same page.
fn by_pages() -> bool {
    crate::toggled_off!("VICTORY_DECLARE_PAGES")
}

/// A landing put bytes a shader wrote into the page of title memory at `at`
/// (a landing's thread).
pub(crate) fn wrote(shadow: &Shadow, at: usize) {
    let (start, all) = (shadow.span().0 as usize, shadow.hot_pieces.all.get());
    let Some(piece) = all.and_then(|all| all.get((at / BLOCK).checked_sub(start / BLOCK)?)) else {
        return;
    };
    let bit = 1u32 << (at % BLOCK / PAGE);
    if piece.pages.load(Relaxed) & bit == 0 {
        let was = piece.pages.fetch_or(bit, Relaxed);
        shadow.hot_pieces.at.store(0, std::sync::atomic::Ordering::SeqCst);
        if was != 0 && was & (bit << 1 | bit >> 1) == 0 && by_pages() {
            MISSED_PAGES.fetch_add(1, Relaxed);
        }
    }
}

const BLOCK: usize = 64 << 10;
const PAGE: usize = 4096;

/// Frames a piece found changed counts as written by shaders.
const LEARNED_FRAMES: u32 = 3600;
/// Frames a copy's compares are watched before anything of it is left out.
const WATCHED_FRAMES: u32 = 300;

/// Pieces found changed that counted as not written by shaders.
static MISSED: AtomicU32 = AtomicU32::new(0);
/// Pages the same, of pieces with others known ([`by_pages`]).
static MISSED_PAGES: AtomicU32 = AtomicU32::new(0);

/// The title memory of the copy shaders may write, in order and apart; `None`:
/// any of it.
fn learned_runs(shadow: &Shadow) -> Option<Arc<Vec<(usize, usize)>>> {
    if !learned() || !shadow.carded() || shadow.stores_kept() {
        return None;
    }
    let pieces = &shadow.hot_pieces;
    let all = pieces.all.get()?;
    let now = frame();
    if pieces.since.load(Relaxed) + WATCHED_FRAMES > now {
        return None;
    }
    if pieces.at.load(Relaxed) == now {
        return Some(pieces.runs.read().unwrap_or_else(|e| e.into_inner()).clone());
    }
    let mut held = pieces.runs.write().unwrap_or_else(|e| e.into_inner());
    // (Before the look: a piece found changed meanwhile clears it again.)
    pieces.at.store(now, std::sync::atomic::Ordering::SeqCst);
    let whole = shadow.card_run(0, usize::MAX);
    let start = shadow.span().0 as usize;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let end = start + shadow.span().1 as usize;
    let mut add = |mut lo: usize, mut hi: usize| {
        (lo, hi) = (lo.max(start), hi.min(end));
        while let Some(&(a, b)) = runs.last()
            && b >= lo
        {
            (lo, hi) = (lo.min(a), hi.max(b));
            runs.pop();
        }
        if lo < hi {
            runs.push((lo, hi));
        }
    };
    let by_pages = by_pages();
    for (p, piece) in all.iter().enumerate() {
        if !recently(piece, now) {
            continue;
        }
        let pages = piece.pages.load(Relaxed);
        if by_pages && pages != 0 {
            let block = (start / BLOCK + p) * BLOCK;
            let mut left = pages;
            while left != 0 {
                let page = left.trailing_zeros() as usize;
                left &= left - 1;
                add((block + page * PAGE).saturating_sub(PAGE), block + (page + 2) * PAGE);
            }
            continue;
        }
        let (first, last) = (p.saturating_sub(1).max(whole.first as usize) as u32, (p + 1).min(all.len() - 1) as u32);
        let (lo, _) = shadow.card_piece(&whole, first - whole.first);
        let (_, hi) = shadow.card_piece(&whole, last - whole.first);
        add(start + lo, start + hi);
    }
    *held = Arc::new(runs);
    Some(held.clone())
}

fn recently(piece: &Piece, now: u32) -> bool {
    let at = piece.changed.load(Relaxed);
    at != 0 && at + LEARNED_FRAMES >= now
}

/// Puts in `out` what of title memory `[from, to)`, declared as written through
/// `shadow`, shaders may write ([`learned`]).
pub(crate) fn may_write(shadow: &Shadow, from: usize, to: usize, out: &mut Vec<(usize, usize)>) {
    let Some(runs) = learned_runs(shadow) else {
        out.push((from, to));
        return;
    };
    let first = runs.partition_point(|r| r.1 <= from);
    out.extend(runs[first..].iter().take_while(|r| r.0 < to).map(|r| (r.0.max(from), r.1.min(to))));
}

/// Whether what shaders write of the copy is known ([`learned`]).
pub(crate) fn known(shadow: &Shadow) -> bool {
    learned_runs(shadow).is_some()
}

/// Whether it is any of it.
pub(crate) fn may_write_any(shadow: &Shadow, from: usize, to: usize) -> bool {
    let Some(runs) = learned_runs(shadow) else {
        return from < to;
    };
    let first = runs.partition_point(|r| r.1 <= from);
    runs.get(first).is_some_and(|r| r.0 < to)
}

/// [`may_write`] of all the ranges of `declared`.
pub(super) fn hazards<'a>(declared: impl IntoIterator<Item = &'a super::Declared>) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (shadow, ranges) in declared {
        for &(from, to) in ranges {
            may_write(shadow, from, to, &mut out);
        }
    }
    out
}

/// What the flights' shaders may have written of these is in title memory
/// ([`crate::fresh::own`]).
pub(super) fn landed(back: &[super::Declared]) {
    if !crate::fresh::armed() {
        return;
    }
    for (shadow, ranges) in back {
        let mut out = Vec::new();
        for &(from, to) in ranges {
            may_write(shadow, from, to, &mut out);
        }
        crate::fresh::own(&out, shadow.id());
    }
}

/// Whether of a long declared range ([`RARE_PIECES`]) only some pieces are compared a frame
/// (`VICTORY_COMPARE_RARE=1`; off by default, live with `VICTORY_AB`; only with tracking requested
/// through `VICTORY_COMPARE_HOT`): those found changed or sent up in the last [`RARE_FRAMES`], and
/// one in [`RARE_TURNS`] of the others by turns.
///
/// Some 8,000 pieces, 500 MB, are read by the compares of a frame and 200 of them have changed
/// (fin1v1-1130-1826): 1.2 to 1.35 ms of a card that is busy 97 % of the time.
///
/// Not sound, for measuring only. It is the shortcut the module's text above says was taken out: a
/// fence is published while title memory may hold old bytes. The first write of a shader to a piece
/// is found up to [`RARE_TURNS`] - 1 frames late; if the title's bytes of that piece go up in
/// between, its hash is made anew and the write is never found. And [`learned`] counts on the
/// compare to cover what was declared: until the write is found, a refresh of the piece may put
/// older bytes over the shader's on the card too.
pub(super) fn rare() -> bool {
    crate::toggled_off!("VICTORY_COMPARE_RARE") && named()
}

/// Pieces of a declared range from which on it is compared so (8 MB).
const RARE_PIECES: u32 = 128;
const RARE_FRAMES: u32 = 240;
const RARE_TURNS: u32 = 4;
/// Pieces that take their turn together.
const RARE_GROUP: u32 = 16;

/// The runs of pieces (first, how many) of `count` from `first` on that are compared now; `None`:
/// all of them.
pub(super) fn due(shadow: &Shadow, first: u32, count: u32) -> Option<Vec<(u32, u32)>> {
    if count < RARE_PIECES || !rare() {
        return None;
    }
    let all = pieces(shadow);
    let now = frame();
    if shadow.hot_pieces.since.load(Relaxed) + WATCHED_FRAMES > now {
        return None;
    }
    let lately = |at: u32| at != 0 && at + RARE_FRAMES >= now;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for p in first..first + count {
        let piece = all.get(p as usize)?;
        if !(p / RARE_GROUP + now).is_multiple_of(RARE_TURNS) && !lately(piece.changed.load(Relaxed)) && !lately(piece.sent.load(Relaxed)) {
            continue;
        }
        match runs.last_mut() {
            // (A dispatch costs more than two pieces.)
            Some(last) if last.0 + last.1 + 2 >= p => last.1 = p + 1 - last.0,
            _ => runs.push((p, 1)),
        }
    }
    Some(runs)
}

/// The title's bytes of these pieces go up.
pub(super) fn sent(shadow: &Shadow, first: u32, count: u32) {
    let Some(all) = shadow.hot_pieces.all.get() else { return };
    let now = frame();
    for piece in all.iter().skip(first as usize).take(count as usize) {
        if piece.sent.load(Relaxed) != now {
            piece.sent.store(now, Relaxed);
        }
    }
}

/// When a piece changed ([`frame`]; 0: never), and its changed pages.
#[derive(Default)]
struct Piece {
    changed: AtomicU32,
    /// When the title's bytes of it last went up.
    sent: AtomicU32,
    /// Its pages of 4 KiB a landing found new bytes in since it was last new
    /// ([`wrote`]).
    pages: AtomicU32,
}

fn pieces(shadow: &Shadow) -> &[Piece] {
    shadow.hot_pieces.all.get_or_init(|| {
        shadow.hot_pieces.since.store(frame(), Relaxed);
        let n = shadow.card_run(0, usize::MAX);
        (0..n.first + n.pieces).map(|_| Piece::default()).collect()
    })
}

/// Keep write history for a span the submission compares in full.
pub(super) fn declared(shadow: &Shadow, count: u32) {
    if !named() {
        return;
    }
    let all = pieces(shadow);
    #[cfg(feature = "ab")]
    census::declared(shadow, all, frame(), count);
    #[cfg(not(feature = "ab"))]
    let _ = (all, count);
}

/// Pieces left out of the compare ([`crate::lazy::unread`]): nothing will say
/// whether shaders write them, so they count as written. It is what keeps a
/// constant buffer over one filled on the card, not read in the host copy,
/// which is older ([`super::card_steps::views`]).
pub(super) fn assumed(shadow: &Shadow, run: std::ops::Range<u32>) {
    if !named() {
        return;
    }
    let all = pieces(shadow);
    let now = frame();
    for piece in run.filter_map(|p| all.get(p as usize)) {
        stamp(shadow, piece, now);
    }
}

/// Notes `piece` as written by shaders in frame `now`; whether it did not count so before.
fn stamp(shadow: &Shadow, piece: &Piece, now: u32) -> bool {
    let new = !recently(piece, now);
    piece.changed.store(now, Relaxed);
    if new {
        piece.pages.store(0, Relaxed);
        shadow.hot_pieces.at.store(0, std::sync::atomic::Ordering::SeqCst);
    }
    new
}

/// A compare found the piece changed.
pub(super) fn changed(shadow: &Shadow, piece: u32) {
    if let Some(piece) = shadow.hot_pieces.all.get().and_then(|all| all.get(piece as usize)) {
        let now = frame();
        if stamp(shadow, piece, now) && shadow.hot_pieces.since.load(Relaxed) + WATCHED_FRAMES <= now && learned() {
            MISSED.fetch_add(1, Relaxed);
        }
        #[cfg(feature = "ab")]
        census::FOUND.fetch_add(1, Relaxed);
    }
}

/// Counts of the above, a line per large copy every 300 frames (`ab` builds).
#[cfg(feature = "ab")]
mod census {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    pub(super) static FOUND: AtomicU32 = AtomicU32::new(0);
    static COPIES: Mutex<Option<HashMap<u64, [u64; 2]>>> = Mutex::new(None);

    pub(super) fn declared(shadow: &Shadow, all: &[Piece], frame: u32, declared: u32) {
        let mut copies = COPIES.lock().unwrap_or_else(|e| e.into_inner());
        let e = copies.get_or_insert_default().entry(shadow.id()).or_default();
        if e[0] == 0 {
            e[0] = u64::from(frame);
        }
        e[1] += u64::from(declared);
        let frames = u64::from(frame).saturating_sub(e[0]);
        if frames < 300 {
            return;
        }
        let [_, declared] = std::mem::take(e);
        if declared < frames * 100 {
            return;
        }
        let of = |at: fn(&Piece) -> &AtomicU32, n: u32| {
            all.iter().filter(|p| at(p).load(Relaxed) != 0 && at(p).load(Relaxed) + n >= frame).count()
        };
        tracing::info!(
            target: "victory_gpu::frames",
            "compare hot: copy {} of {} pieces, a frame: {} declared, {} compared; pieces changed in 240 frames {}, in 8 {}; found by all copies {} a frame; pieces shaders wrote lately {}, and {} new of all copies (VICTORY_DECLARE_LEARNED); pages of them {}, {} new of all copies (VICTORY_DECLARE_PAGES)",
            shadow.id(), all.len(), declared / frames, declared / frames,
            of(|p| &p.changed, 240), of(|p| &p.changed, 8),
            u64::from(FOUND.swap(0, Relaxed)) / frames,
            all.iter().filter(|p| recently(p, frame)).count(),
            MISSED.swap(0, Relaxed),
            all.iter().filter(|p| recently(p, frame)).map(|p| p.pages.load(Relaxed).count_ones()).sum::<u32>(),
            MISSED_PAGES.swap(0, Relaxed),
        );
    }
}
