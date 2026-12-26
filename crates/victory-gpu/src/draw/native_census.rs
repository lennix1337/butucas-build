//! A census of what the tables of `VICTORY_NATIVE_DRAW` hold (`ab` builds, `VICTORY_NATIVE_CENSUS=1`,
//! off by default): how many entries of each kind a frame, how many views are made and brought up
//! to date for them, and whether the bytes of the windows of the title's frame memory (constants,
//! small buffers) are the same when the view is made, when a list is translated and when it is
//! submitted. Nothing is changed by it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use crate::descriptor::View;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "ab") && crate::switch::on("VICTORY_NATIVE_CENSUS"))
}

/// The reservation the title's view heap lies in (its frame memory).
static FRAME: OnceLock<(u64, u64)> = OnceLock::new();

pub(crate) fn heap_at(start: u64) {
    FRAME.get_or_init(|| {
        // (The reservation is of 185 MB and the heap its beginning; its pages are views of many
        // sections, so Windows does not tell its end.)
        tracing::info!(target: "victory_gpu::frames", "native census: the heap at {start:#x}");
        (start, start + 185 * (1 << 20) + victory_core::r2gap::grown() as u64)
    });
}

fn in_frame(address: u64) -> bool {
    FRAME.get().is_some_and(|f| (f.0..f.1).contains(&address))
}

/// Kinds of [`kind`], for the lines.
#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
const NAMES: [&str; 9] = [
    "constants of frame memory",
    "constants elsewhere",
    "placed buffers of frame memory",
    "placed buffers elsewhere",
    "buffer objects",
    "texture objects",
    "placed textures",
    "unordered views",
    "nothing",
];

pub(crate) fn kind(view: Option<&View>) -> usize {
    match view {
        Some(View::Constant(address, _)) => usize::from(!in_frame(*address)),
        Some(View::Placed(false, resource, desc)) if resource[0] == 1 => {
            if in_frame(u64::from(desc[10]) | u64::from(desc[11]) << 32) { 2 } else { 3 }
        }
        Some(View::Shader(r, _)) => {
            if crate::resource::buffer_bytes(*r as crate::object::This).is_some() { 4 } else { 5 }
        }
        Some(View::Placed(false, ..)) => 6,
        Some(View::Unordered(..) | View::Placed(true, ..)) => 7,
        _ => 8,
    }
}

/// Entries written, views made, bringings up to date: by kind.
pub(crate) static ENTRIES: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
pub(crate) static MADE: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
pub(crate) static READY: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
/// Placed buffers' entries, views made and the bytes of the latter, by 64 MB of address.
type Places = Mutex<Option<HashMap<u64, [u64; 3]>>>;
static PLACES: Places = Mutex::new(None);

/// An entry of a placed buffer (`made`: a view was made for it).
pub(crate) fn placed_at(view: &View, made: bool) {
    if let View::Placed(false, ..) = view
        && let Some((address, len)) = window(view)
    {
        let mut m = PLACES.lock().unwrap_or_else(|e| e.into_inner());
        let p = m.get_or_insert_default().entry(address >> 26).or_default();
        p[usize::from(made)] += 1;
        p[2] += if made { u64::from(len) } else { 0 };
    }
}

/// Tables bound, found made in the list, made.
pub(crate) static TABLES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Views made by the title (records): constants of frame memory, elsewhere, placed likewise; bytes.
static RECORDS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RECORD_BYTES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Windows looked at again: the same bytes, others, never seen made. When translated (constants,
/// placed), when submitted (constants).
static SAME: [[AtomicU64; 3]; 3] = [const { [const { AtomicU64::new(0) }; 3] }; 3];

pub(crate) fn add(to: &[AtomicU64], at: usize) {
    to[at].fetch_add(1, Relaxed);
}

type Seen = Mutex<Option<HashMap<u64, (u64, u32)>>>;
static SEEN: [Seen; 64] = [const { Mutex::new(None) }; 64];

fn shard(address: u64) -> &'static Seen {
    &SEEN[(address >> 6 & 63) as usize]
}

fn hash(address: u64, len: u32) -> Option<u64> {
    let mut bytes = vec![0u8; (len as usize).min(4096)];
    crate::host::read_into(address as *const u8, &mut bytes).then(|| {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for c in bytes.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            h ^= h >> 29;
        }
        h
    })
}

/// The window of memory a view shows: its address and bytes.
fn window(view: &View) -> Option<(u64, u32)> {
    match view {
        View::Constant(address, size) => Some((*address, *size)),
        View::Placed(false, resource, _) if resource[0] == 1 => {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            Some((address, u32::try_from(len).ok()?))
        }
        _ => None,
    }
}

/// The title made a view.
pub(crate) fn made(view: &View) {
    let k = match kind(Some(view)) {
        k @ 0..=3 => k,
        _ => return,
    };
    let Some((address, len)) = window(view) else { return };
    RECORDS[k].fetch_add(1, Relaxed);
    RECORD_BYTES[k].fetch_add(u64::from(len), Relaxed);
    if k % 2 == 0 && len <= 4096 && let Some(h) = hash(address, len) {
        let mut m = shard(address).lock().unwrap_or_else(|e| e.into_inner());
        m.get_or_insert_default().insert(address, (h, len));
    }
}

/// A window is looked at again (`when`: 0 a constant buffer translated, 1 a placed buffer
/// translated, 2 a constant buffer submitted).
pub(crate) fn again(when: usize, address: u64, len: u32) {
    if !in_frame(address) || len > 4096 {
        return;
    }
    let known = shard(address).lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&address).copied());
    let at = match known {
        Some((h, l)) if l == len => usize::from(hash(address, len) != Some(h)),
        _ => 2,
    };
    SAME[when][at].fetch_add(1, Relaxed);
}

/// [`again`] for a placed buffer.
pub(crate) fn again_placed(view: &View) {
    if let Some((address, len)) = window(view) {
        again(1, address, len);
    }
}

#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
pub(crate) fn line() {
    if !on() {
        return;
    }
    static FROM: AtomicU64 = AtomicU64::new(0);
    let now = crate::frames::presents();
    let frames = now.saturating_sub(FROM.swap(now, Relaxed)).max(1) as f64;
    let per = |a: &[AtomicU64]| a.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect::<Vec<_>>();
    let (e, m, r, t) = (per(&ENTRIES), per(&MADE), per(&READY), per(&TABLES));
    let kinds: Vec<String> = (0..9).map(|k| format!("{} {:.0} entries {:.0} made {:.0} brought up to date", NAMES[k], e[k], m[k], r[k])).collect();
    tracing::info!(target: "victory_gpu::frames", "native census, a frame: tables bound {:.0}, found {:.0}, made {:.0}; {}", t[0], t[1], t[2], kinds.join("; "));
    let places = PLACES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let mut places: Vec<_> = places.into_iter().collect();
    places.sort_by_key(|p| std::cmp::Reverse(p.1[1]));
    let n = places.len();
    let top: Vec<String> = places.iter().take(24).map(|(at, v)| format!("{:#x} {:.0}/{:.0}/{:.0}KB", at << 26, v[0] as f64 / frames, v[1] as f64 / frames, v[2] as f64 / frames / 1024.0)).collect();
    tracing::info!(target: "victory_gpu::frames", "native census, placed buffers by 64 MB of address (entries/made/bytes made a frame), {n} of them: {}", top.join(" "));
    let (c, b) = (per(&RECORDS), per(&RECORD_BYTES));
    let s: Vec<Vec<f64>> = SAME.iter().map(|s| per(s)).collect();
    tracing::info!(
        target: "victory_gpu::frames",
        "native census, views the title made a frame: constants of frame memory {:.0} ({:.0} KB), elsewhere {:.0} ({:.0}), placed of frame memory {:.0} ({:.0}), elsewhere {:.0} ({:.0}); \
         looked at again, same / other bytes / not seen made: constants translated {:.0} / {:.1} / {:.0}, placed translated {:.0} / {:.1} / {:.0}, constants submitted {:.0} / {:.1} / {:.0}",
        c[0], b[0] / 1024.0, c[1], b[1] / 1024.0, c[2], b[2] / 1024.0, c[3], b[3] / 1024.0,
        s[0][0], s[0][1], s[0][2], s[1][0], s[1][1], s[1][2], s[2][0], s[2][1], s[2][2]
    );
}
