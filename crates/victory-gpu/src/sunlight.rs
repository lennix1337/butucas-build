//! `VICTORY_WHITER_SUNLIGHT=<0..100>` (percent, off by default, a choice of taste): the sun's colour taken
//! towards the white of a high sun, and the colour temperature that warms the whole picture taken towards
//! neutral, by that much. The title fills an array of float variables from the weather each frame and its
//! update puts its modifiers on top; two hooks change the variables, each frame anew:
//!
//! - [`before_grade`], right before the update copies the colour temperature for the picture (zeroing it
//!   after the update is too late), takes it towards 0;
//! - [`after_update`], once the update's last pass has put every modifier on, takes the sun's colour
//!   towards white at its own brightness. The title builds its sunlight from it later in the frame.
//!
//! Where the variables are, which functions are detoured and the hashes of the variables' names are facts
//! of the title (`sunlight.*`, see [`Places::from_facts`]); with any of them missing, or the bytes at the
//! two functions not the expected ones (`victory_loader::title_detour::entry`), nothing is hooked and the
//! option does nothing. The hooks go in only when the variable is set at the start (any value, `0`
//! included, so the F1 menu can change it live); unset, the title runs untouched, at no cost. At 0 % a hooked
//! run pays two jumps and one relaxed load a frame.
//!
//! Idea and method: whiter-sunlight option of VODKA (pitxyqq, PR 4304, GPL-3.0-or-later); the name table
//! and the update were worked out by VISE (letilav0, MIT) and No Filter (keiranross, GPL-3.0).
//!
//! Threads: both hooks run on the title's own thread that updates its light; the strength is set from the
//! menu's thread and read relaxed. The variables are written a word at a time, as other threads read them.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// 0 to 1, as bits: how much whiter.
static STRENGTH: AtomicU32 = AtomicU32::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
/// The name table held something else than the variables looked for.
static UNKNOWN: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU32 = AtomicU32::new(0);
/// Addresses of the variables; 0 until the title's table has named them.
static VARIABLES: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];
/// The functions the hooks stand for, as the title ran them.
pub static ORIGINAL_LAYERS: AtomicUsize = AtomicUsize::new(0);
pub static ORIGINAL_GRADE: AtomicUsize = AtomicUsize::new(0);
static PLACES: OnceLock<(usize, Places)> = OnceLock::new();

/// More names than this is no name table.
const MOST_NAMES: u16 = 8192;
/// Frames between two log lines with the title's own colours.
const LOG_EVERY: u32 = 1800;
/// A high sun against the picture's white: barely warm.
const HIGH_SUN: [f32; 3] = [1.0, 0.96, 0.90];

/// Where the variables are, in the image (facts of the title).
#[derive(Debug, Clone, Copy)]
pub struct Places {
    /// The frame's array of variables, a float each.
    pub frame: usize,
    /// A pointer to the table of variable names: pairs of a name's hash and its place in `frame`.
    pub names: usize,
    /// The table's 16-bit count.
    pub name_count: usize,
    /// Name hashes: the sun's red, green and blue, those of the second directional light, the colour
    /// temperature and its tint.
    pub variables: [u32; 8],
}

impl Places {
    /// `sunlight.frame`, `sunlight.names`, `sunlight.name_count` (numbers) and `sunlight.variables` (eight
    /// hashes, hex strings) of the title folder.
    pub fn from_facts() -> Option<Places> {
        use victory_core::title;
        let at = |key: &str| usize::try_from(title::number(key)?).ok();
        let hashes = title::strict_list("sunlight.variables")?;
        let variables: Vec<u32> = hashes.iter().map(|h| u32::from_str_radix(h.trim_start_matches("0x"), 16).ok()).collect::<Option<_>>()?;
        Some(Places { frame: at("sunlight.frame")?, names: at("sunlight.names")?, name_count: at("sunlight.name_count")?, variables: variables.try_into().ok()? })
    }
}

/// The option's value at the start: `Some` when the variable is set (percent, 0 to 100).
pub fn asked() -> Option<f32> {
    let text = std::env::var("VICTORY_WHITER_SUNLIGHT").ok()?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(text.trim_end_matches('%').parse::<f32>().ok().filter(|p| p.is_finite()).unwrap_or(0.0).clamp(0.0, 100.0))
}

/// How much whiter, in percent. The F1 menu calls it.
pub fn set_percent(percent: f32) {
    STRENGTH.store((percent / 100.0).clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

fn strength() -> f32 {
    f32::from_bits(STRENGTH.load(Ordering::Relaxed))
}

/// Both hooks are in: with one, the option leaves the light alone.
pub fn mark_hooked(base: usize, places: Places, hooked: bool) {
    let _ = PLACES.set((base, places));
    HOOKED.store(hooked, Ordering::Relaxed);
}

/// Whether the hooks are in, so that a change of the strength shows at once.
pub fn hooked() -> bool {
    HOOKED.load(Ordering::Relaxed) && !UNKNOWN.load(Ordering::Relaxed)
}

fn luma([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// `colour` taken towards [`HIGH_SUN`] at its own brightness. Light no warmer than that (the moon,
/// overcast) stays, and the deep orange of a low sun keeps most of its colour.
fn whiter(colour: [f32; 3], strength: f32) -> [f32; 3] {
    let [r, _, b] = colour;
    let bright = luma(colour);
    if !colour.iter().all(|c| c.is_finite() && *c >= 0.0) || bright <= 0.0 || b >= r * HIGH_SUN[2] {
        return colour;
    }
    let amount = strength * ((b / r - 0.05) / 0.25).clamp(0.3, 1.0);
    let scale = bright / luma(HIGH_SUN);
    std::array::from_fn(|i| colour[i] + (HIGH_SUN[i] * scale - colour[i]) * amount)
}

/// The places in the frame's array of the variables with these name hashes, when `names` has them all and
/// they lie under `names.len()`.
fn places_of(names: &[[u32; 2]], wanted: [u32; 8]) -> Option<[usize; 8]> {
    let mut found = [0; 8];
    for (place, hash) in found.iter_mut().zip(wanted) {
        *place = names.iter().find(|n| n[0] == hash)?[1] as usize;
        if *place >= names.len() {
            return None;
        }
    }
    Some(found)
}

/// The variables, looked up once in the title's table.
///
/// # Safety
/// `base` is the mapped image `at` describes, and its light update has run at least once.
unsafe fn variables(base: usize, at: &Places) -> Option<[&'static AtomicU32; 8]> {
    if UNKNOWN.load(Ordering::Relaxed) {
        return None;
    }
    if VARIABLES[7].load(Ordering::Acquire) == 0 {
        // SAFETY: by contract these are the title's table and its count, which it fills before the update
        // first runs.
        let found = unsafe {
            let names = *((base + at.names) as *const *const [u32; 2]);
            let count = *((base + at.name_count) as *const u16);
            if names.is_null() || count == 0 {
                return None; // not registered yet
            }
            if count > MOST_NAMES { None } else { places_of(std::slice::from_raw_parts(names, usize::from(count)), at.variables) }
        };
        let Some(found) = found else {
            UNKNOWN.store(true, Ordering::Relaxed);
            tracing::warn!("sunlight: the title does not name its light colours here; left as they are");
            return None;
        };
        for (slot, index) in VARIABLES.iter().zip(found) {
            slot.store(base + at.frame + index * 4, Ordering::Release);
        }
    }
    // SAFETY: aligned floats of the title's array, which lives as long as the image and which other
    // threads read a word at a time.
    Some(VARIABLES.each_ref().map(|slot| unsafe { AtomicU32::from_ptr(slot.load(Ordering::Acquire) as *mut u32) }))
}

fn read(cell: &AtomicU32) -> f32 {
    f32::from_bits(cell.load(Ordering::Relaxed))
}

fn write(cell: &AtomicU32, value: f32) {
    cell.store(value.to_bits(), Ordering::Relaxed);
}

/// Takes the picture's colour temperature towards neutral.
///
/// # Safety
/// As [`variables`]; called before the title copies the temperature, on the thread of its update.
unsafe fn before_grade(base: usize, at: &Places) {
    let strength = strength();
    if strength == 0.0 || !HOOKED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: by contract.
    let Some(cells) = (unsafe { variables(base, at) }) else { return };
    let was = [read(cells[6]), read(cells[7])];
    for (cell, was) in cells[6..].iter().zip(was) {
        write(cell, was * (1.0 - strength));
    }
    if FRAMES.load(Ordering::Relaxed).is_multiple_of(LOG_EVERY) {
        tracing::info!(strength, temperature = was[0], tint = was[1], "sunlight: the title's colour temperature");
    }
}

/// Takes the sun's colour towards white once the update's last `pass` (1) is over: before that, the title
/// still puts modifiers on it.
///
/// # Safety
/// As [`variables`]; called after each pass, on the thread that ran it.
unsafe fn after_update(pass: u32, base: usize, at: &Places) {
    let strength = strength();
    if pass != 1 || strength == 0.0 || !HOOKED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: by contract.
    let Some(cells) = (unsafe { variables(base, at) }) else { return };
    let log = FRAMES.fetch_add(1, Ordering::Relaxed).is_multiple_of(LOG_EVERY);
    for (name, sun) in [("sun", &cells[..3]), ("second", &cells[3..6])] {
        let was = [read(sun[0]), read(sun[1]), read(sun[2])];
        let now = whiter(was, strength);
        for (cell, value) in sun.iter().zip(now) {
            write(cell, value);
        }
        if log {
            tracing::info!(light = name, ?was, ?now, "sunlight: colour");
        }
    }
}

/// In place of what puts the modifiers on the variables, the last step of the frame's update: called with
/// 0, then with 1, nothing returned.
pub extern "system" fn layers(pass: u32) {
    // SAFETY: the function as it was, stored before the hook was placed.
    let original: extern "system" fn(u32) = unsafe { std::mem::transmute(ORIGINAL_LAYERS.load(Ordering::Acquire)) };
    original(pass);
    if let Some((base, at)) = PLACES.get() {
        // SAFETY: the places are for this exact image at `base` (its hash), and this pass has just run.
        unsafe { after_update(pass, *base, at) };
    }
}

/// In place of what copies the colour temperature for the picture, inside the second call of [`layers`]:
/// no arguments, nothing returned.
pub extern "system" fn grade() {
    if let Some((base, at)) = PLACES.get() {
        // SAFETY: as above; this is part of the update, which has filled the variables.
        unsafe { before_grade(*base, at) };
    }
    // SAFETY: the function as it was, stored before the hook was placed.
    let original: extern "system" fn() = unsafe { std::mem::transmute(ORIGINAL_GRADE.load(Ordering::Acquire)) };
    original();
}
