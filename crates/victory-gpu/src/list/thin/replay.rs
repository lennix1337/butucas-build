//! A recording translated again, twice, on the thread that just translated it: what a
//! switch costs or saves in the translation, from one run of the title, by pairs of the
//! very same list (`VICTORY_TRANSLATE_REPLAY`, `ab` builds only, off by default, read once).
//!
//! Why: the list threads are the largest part of our CPU (91 to 95 ms a frame in Series X,
//! floor-null-1210-1210-1806), and a change of that code could only be judged by the frame
//! time of a whole run, whose p99 moves by 15 ms between two runs of one executable. Here
//! the input is the same to the word: the stream the title wrote, the descriptor heaps,
//! pipelines and buffers as they are while the title waits for this list.
//!
//! `VICTORY_TRANSLATE_REPLAY=1` replays every finished recording, `=<n>` one in n. The
//! switches are those `VICTORY_AB` names (`toggled!`, `toggled_off!` and `asked_for!` ones
//! alone: a switch read through a plain `OnceLock` does not change). Give `VICTORY_AB` a
//! phase longer than the run (`VICTORY_AB=100000,VICTORY_X,VICTORY_Y`): every thread then
//! reads them off, and only the replaying thread, for one pass, reads one of them on
//! (`crate::ab::here`). Each recording takes one switch, in turn, and runs off then on or
//! on then off, in turn too. With no `VICTORY_AB` both passes are alike and the line gives
//! the second less the first: the noise and the order's own effect.
//!
//! Where the bytes are: nothing is copied. The kept streams are read where they lie, a
//! second list of ours is recorded from them and never sent, and its reset lets go of
//! what it took. This is the path a recording whose descriptors changed takes already
//! (`Recording::run_with_verify`, translated anew): a list of ours closed and reset
//! without a submission.
//!
//! Thread: the list thread that finished the recording, before it says so. The title's
//! submission waits for the passes, so the frame of such a run is longer and is not read;
//! draws a frame and the other counters of the translation count the passes too.
//!
//! What it does not see: the other threads' pressure on the caches and the locks while
//! the title records (the passes run while the title waits), the first touch of a view
//! or a table (the recording's own translation has just warmed what the passes read), and
//! everything behind the translation (the submission, the card). Words that can be run
//! once only (an upload block, external work) are left out of the passes.

use super::*;
use std::sync::atomic::AtomicI64;

/// Switches told apart (the first of `VICTORY_AB`'s).
const MOST: usize = 8;

/// One in how many finished recordings is replayed (0: none).
fn every() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| crate::switch::parsed("VICTORY_TRANSLATE_REPLAY").unwrap_or(0))
}

pub(super) fn wanted() -> bool {
    every() != 0
}

thread_local! {
    /// This thread is in a pass: once-only words are left out.
    static REPLAYING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn replaying() -> bool {
    REPLAYING.get()
}

/// Finished recordings met, replayed or not.
static SEEN: AtomicU64 = AtomicU64::new(0);
/// Frames of the lines so far, in thousandths.
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// By switch: pairs, microseconds of the passes with it off, the sum of on less off and
/// of its square.
static PAIRS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];
static OFF_US: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];
static DIFF_US: [AtomicI64; MOST] = [const { AtomicI64::new(0) }; MOST];
static DIFF_SQ: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

/// The streams of a recording translated to its end, run twice more on a list of ours
/// that is never sent. `veto`: as the recording's own translation had it
/// (`crate::draw::set_inplace_veto`). Called with no lock held.
pub(super) fn run(kind: u32, direct: bool, kept: &[Vec<u64>], veto: bool) {
    let seen = SEEN.fetch_add(1, Relaxed);
    if !seen.is_multiple_of(every()) || kept.is_empty() {
        return;
    }
    let turn = seen / every();
    let switches = crate::ab::names().len().min(MOST);
    // (No switch: two passes alike, in slot 0.)
    let slot = if switches == 0 { 0 } else { (turn / 2) as usize % switches };
    let mask = (1u32 << switches) - 1;
    let on = if switches == 0 { 0 } else { 1u32 << slot };
    let off_first = turn.is_multiple_of(2);
    let order = if off_first { [0, on] } else { [on, 0] };
    let scratch = back_list(kind, direct);
    let mut us = [0i64; 2];
    REPLAYING.set(true);
    crate::draw::set_inplace_veto(veto);
    for (pass, value) in order.into_iter().enumerate() {
        crate::ab::here(mask, value);
        let began = std::time::Instant::now();
        let mut closed = false;
        for stream in kept {
            // (The first word of the first stream resets the list, the last closes it.)
            closed = translate(scratch, stream, || false, |_| None).1;
        }
        us[pass] = began.elapsed().as_micros() as i64;
        if !closed {
            super::super::close(scratch);
        }
    }
    crate::ab::here(0, 0);
    crate::draw::set_inplace_veto(false);
    REPLAYING.set(false);
    // What the last pass took (descriptor slots, kept objects, a host list) goes back now
    // and not when the list is next used.
    let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
    super::super::reset(scratch, allocator, std::ptr::null());
    super::super::close(scratch);
    held(&BACKS).push(scratch as usize);
    let (off, with) = if off_first { (us[0], us[1]) } else { (us[1], us[0]) };
    let diff = with - off;
    PAIRS[slot].fetch_add(1, Relaxed);
    OFF_US[slot].fetch_add(off as u64, Relaxed);
    DIFF_US[slot].fetch_add(diff, Relaxed);
    DIFF_SQ[slot].fetch_add((diff * diff) as u64, Relaxed);
}

/// For the frame-rate line: the pairs since the start (they add up, a window alone has
/// too few).
pub(super) fn line(frames: f64) {
    if !wanted() {
        return;
    }
    let frames = (FRAMES.fetch_add((frames * 1000.0) as u64, Relaxed) as f64 / 1000.0 + frames).max(1.0);
    let lists = SEEN.load(Relaxed) as f64 / frames;
    let names = crate::ab::names();
    for slot in 0..MOST {
        let pairs = PAIRS[slot].load(Relaxed) as f64;
        if pairs == 0.0 {
            continue;
        }
        let off = OFF_US[slot].load(Relaxed) as f64 / pairs;
        let mean = DIFF_US[slot].load(Relaxed) as f64 / pairs;
        let spread = ((DIFF_SQ[slot].load(Relaxed) as f64 / pairs - mean * mean).max(0.0) / pairs).sqrt();
        let name = names.get(slot).map_or("no switch, the second pass less the first", String::as_str);
        tracing::info!(
            "translation replay since the start (VICTORY_TRANSLATE_REPLAY), {name}: {pairs:.0} lists run twice, off {off:.1} us a list, on less off {mean:+.2} +-{spread:.2} us ({:+.2} %), {:+.3} ms of the list threads a frame at {lists:.1} lists a frame",
            mean / off.max(1.0) * 100.0,
            mean * lists / 1000.0,
        );
    }
}
