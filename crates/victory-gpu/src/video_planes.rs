//! `VICTORY_VIDEO_PLANES=1` (off by default, read once): the video player's statement that a decoded frame's planes are
//! complete (the hook the app places, `video_planes.writeback`), so a movie plane goes to the card once a decoded frame and not
//! once a list that samples it (`crate::texture`). Ported from the fork "CNF-Larp" by recklessfish (GPL-3.0-or-later).
//!
//! Where the bytes are: the decoder writes title memory through window A; the texture lies at the same bytes in window B. The
//! hop removed: title memory -> upload buffer -> card, again, of a plane the card's copy already holds.
//!
//! Threads: `written_back` on the title's decode thread; `stated` on the list threads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed}};
use std::sync::{Mutex, OnceLock, RwLock};

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIDEO_PLANES").is_some_and(|v| v == "1"))
}

/// The writeback as it was.
pub static WRITEBACK: AtomicUsize = AtomicUsize::new(0);
/// The title's window globals: window A's base, the windows' size, window B's base.
static WINDOWS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static ANY: AtomicBool = AtomicBool::new(false);
/// The statement's number, by a plane's address in window B.
static PLANES: RwLock<Option<HashMap<usize, u64>>> = RwLock::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Writebacks heard, planes stated, plane uploads made after one, uploads left out.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The window globals' addresses. Before the title runs.
pub fn set_windows(globals: [usize; 3]) {
    for (slot, at) in WINDOWS.iter().zip(globals) {
        slot.store(at, Relaxed);
    }
}

/// The address of the hook.
pub fn hook() -> usize {
    written_back as *const () as usize
}

/// The player's layout, worked out by the fork from the title's writeback: +408 a byte that is 0 when the player has plane
/// textures of its own, +452 the state (9: playing), +108 the set just decoded, +112 the sets (80 bytes apart, three at most),
/// each of five planes 16 bytes apart: the pointer at +0, present when the dword at +8 is not 0.
extern "system" fn written_back(player: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was, with its registers.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(WRITEBACK.load(Acquire)) };
    let result = original(player, b, c, d);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    // SAFETY: the player the title passed, alive through its own call.
    let (no_textures, state, set) = unsafe { (p.add(408).read(), p.add(452).read(), p.add(108).cast::<u32>().read_unaligned()) };
    if no_textures != 0 || state != 9 || set >= 3 {
        return result;
    }
    COUNTS[0].fetch_add(1, Relaxed);
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let [cpu, size, gpu] = std::array::from_fn(|i| unsafe { (WINDOWS[i].load(Relaxed) as *const usize).read_volatile() });
    let number = NEXT.fetch_add(1, Relaxed);
    let mut planes = PLANES.write().unwrap_or_else(|e| e.into_inner());
    for plane in 0..5 {
        // SAFETY: as above.
        let (at, present) = unsafe {
            let at = p.add(112 + 80 * set as usize + 16 * plane);
            (at.cast::<u64>().read_unaligned() as usize, at.add(8).cast::<u32>().read_unaligned())
        };
        if present == 0 || at == 0 {
            continue;
        }
        let bound = if at >= cpu && at - cpu < size { at - cpu + gpu } else { at };
        planes.get_or_insert_with(HashMap::new).insert(bound, number);
        COUNTS[1].fetch_add(1, Relaxed);
    }
    ANY.store(true, Relaxed);
    result
}

/// The number of the last statement of the plane at `at`, if there was one.
pub(crate) fn stated(at: usize) -> Option<u64> {
    if !ANY.load(Relaxed) {
        return None;
    }
    PLANES.read().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&at).copied()
}

/// A stated plane was uploaded (`false`) or left out (`true`).
pub(crate) fn counted(left_out: bool) {
    COUNTS[2 + usize::from(left_out)].fetch_add(1, Relaxed);
}

/// The periodic line.
pub(crate) fn log(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    static LAST: Mutex<[u64; 4]> = Mutex::new([0; 4]);
    let ever: [u64; 4] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let per = |i: usize| (ever[i] - last[i]) as f64 / frames;
    tracing::info!(
        "video planes (VICTORY_VIDEO_PLANES): per frame writebacks {:.2}, planes stated {:.2}, uploads {:.2}, left out {:.2}",
        per(0),
        per(1),
        per(2),
        per(3),
    );
    *last = ever;
}
