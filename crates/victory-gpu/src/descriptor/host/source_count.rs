//! How often what a descriptor is made from has changed since the same record was last seen: a
//! form in which the card reads a view by its number must then write the view's slot again while
//! lists that name it may be in the air. Told on the stats line of `frames.rs`.
//! Runs on the list threads, where a list makes a view ([`super::ListViews::build`]); one record in
//! [`SAMPLE`] is looked at, by its words, so that the same ones are seen every time. A record a
//! title slot's descriptor already stands for is not made again, and not seen here.
//! Counts only: two threads at one cell may miss or double one.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use super::*;

const SAMPLE: u64 = 16;
const CELLS: usize = 1 << 15;
/// Frames without a list making a view of a record after which it counts as new again: a form that keeps views lets go
/// of one unused that long (`crate::draw::native_kept`, its `AGE`).
const AGE: u32 = 24;

struct Cell {
    key: AtomicU64,
    /// The host copy: of a buffer its place, of a texture its serial number.
    source: AtomicU64,
    /// Of a texture: its first level and the first one shown.
    levels: [AtomicU32; 2],
    /// The frame the record was last seen in.
    frame: AtomicU32,
}

static SEEN: [Cell; CELLS] = [const {
    Cell { key: AtomicU64::new(0), source: AtomicU64::new(0), levels: [const { AtomicU32::new(0) }; 2], frame: AtomicU32::new(0) }
}; CELLS];

/// Records looked at; placed views that are not windows, once a frame each; then the changed ones:
/// buffers, textures whose copy is another (made again, streamed, let go), their first level, the
/// first level shown; last, of the placed ones, those not seen in the [`AGE`] frames before (two
/// records at one cell count as new each time they take turns: at most a few in a hundred, with
/// the sample's records 1 in 20 of the cells).
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The list made `view` from the record `words`.
pub(super) fn made(words: [u32; 3], view: &View) {
    let key = u64::from(words[1]) | u64::from(words[2]) << 32;
    let hash = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    if hash >> 32 & (SAMPLE - 1) != 0 {
        return;
    }
    let (texture, source, levels) = if super::is_texture_view(view) {
        let Some((_, serial, base, shown)) = crate::draw::native_kept::texture_stamp(view) else { return };
        (true, serial, [base, shown])
    } else {
        let Some((copy, address, _)) = super::buffer_copy(view) else { return };
        (false, std::sync::Arc::as_ptr(&copy) as u64 ^ copy.gpu(address).rotate_left(32), [0; 2])
    };
    let placed = matches!(view, View::Placed(..)) && crate::descriptor::window_record(words).is_none();
    let frame = crate::frame::current() as u32;
    let cell = &SEEN[(hash >> (64 - CELLS.trailing_zeros())) as usize];
    let count = |i: usize| COUNTS[i].fetch_add(1, Relaxed);
    count(0);
    let same = cell.key.swap(key, Relaxed) == key;
    let was = cell.source.swap(source, Relaxed);
    let were = [cell.levels[0].swap(levels[0], Relaxed), cell.levels[1].swap(levels[1], Relaxed)];
    let last = cell.frame.swap(frame, Relaxed);
    if (last != frame || !same) && placed {
        count(1);
        if !same || frame.wrapping_sub(last) > AGE {
            count(6);
        }
    }
    if !same {
        return;
    }
    if was != source {
        count(if texture { 3 } else { 2 });
    } else if texture {
        if were[0] != levels[0] {
            count(4);
        }
        if were[1] != levels[1] {
            count(5);
        }
    }
}

/// The stats line's part, a frame over the `frames` since the line before (the sample's counts
/// times [`SAMPLE`]).
pub(crate) fn line(frames: f64) {
    let [looked, placed, buffers, copies, level, shown, new] = COUNTS.each_ref().map(|n| (n.swap(0, Relaxed) * SAMPLE) as f64 / frames.max(1.0));
    tracing::info!(
        target: "victory_gpu::frames",
        "views lists made, a frame (from 1 record in {SAMPLE}): {looked:.0}, placed ones that are no window {placed:.0}, {new:.0} of them new; made from another source than the record's last: buffers {buffers:.0}, texture copies {copies:.0}, first level {level:.0}, levels shown {shown:.0}"
    );
}
