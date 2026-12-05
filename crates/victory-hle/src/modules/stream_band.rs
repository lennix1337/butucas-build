//! The title's choice of a streamed texture's band (`VICTORY_TEXTURE_DROP=1` or `2`, off without it, read once at the
//! start): the same choice, less that many levels. Ported from the fork CNF-Larp by recklessfish. It makes textures
//! coarser: a player's option, never a default.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

static DROP: AtomicU32 = AtomicU32::new(0);
static CHOSEN: AtomicU64 = AtomicU64::new(0);

/// The levels asked for, 0 (off) to 2: the bands are four and the coarsest stays.
pub fn asked() -> u32 {
    let n = std::env::var("VICTORY_TEXTURE_DROP").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0).min(2);
    DROP.store(n, Relaxed);
    n
}

/// In place of `tex_stream_band_from_thresholds(d2, thresholds, n, scale) -> band`: the first `i` below `n` with
/// `thresholds[i] > d2 * scale` (else `n`), band `3 - i` (3 is the finest), less the levels asked for.
///
/// # Safety
/// Called by the title only: `thresholds` holds `n` values.
pub unsafe extern "system" fn stream_band(d2: f32, thresholds: *const f32, n: u32, scale: f32) -> u32 {
    let x = d2 * scale;
    // With none the title reads nothing (the pointer need not be one).
    let i = if n == 0 {
        0
    } else {
        // SAFETY: the title's `n` thresholds, as the function it replaces reads them.
        let thresholds = unsafe { std::slice::from_raw_parts(thresholds, n as usize) };
        thresholds.iter().position(|&t| t > x).unwrap_or(n as usize)
    };
    let chosen = CHOSEN.fetch_add(1, Relaxed) + 1;
    let drop = DROP.load(Relaxed);
    if chosen.is_multiple_of(1 << 22) {
        println!("texture drop:  {chosen} band choices, {drop} levels below the title's");
    }
    3u32.saturating_sub(u32::try_from(i).unwrap_or(u32::MAX)).saturating_sub(drop)
}
