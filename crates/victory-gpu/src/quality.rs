//! Numbers of the title's own that say how much it draws, written over at
//! every present (off without its variables): the title was tuned for a
//! console whose CPU and GPU share one memory, and a draw costs more here
//! (the title's threads that record it, ours that translate it, the bytes it
//! reads that must reach the card, and the card). Nothing else cuts all of
//! them at once.
//!
//! - `VICTORY_LOD_SCALE=<x>`: the title's own "lod distance scale" (a float
//!   of its settings, 1 as it comes; read once per frame into the
//!   views' LOD scales through a getter).
//! - `VICTORY_CASCADES_MAX=<2..4>`: the most shadow cascades (a
//!   tunable of the title's it holds to 4 itself).
//! - `VICTORY_NUMBERS1` to `VICTORY_NUMBERS8`: `<offset in the image,
//!   hex>:<f|i|b>:<value>` (float, 32-bit, byte), a list with commas: to try
//!   others. All of them flip with `VICTORY_AB` (`ab` builds), which puts back
//!   what the title had there.
//!
//! - `VICTORY_TITLE_SETTINGS=<offset, hex>:<f|i|b>:<value>,...`: fields of the
//!   title's graphics settings, written before it applies them (load time;
//!   `log` alone writes none; the object is logged either way, before).
//!
//! The offsets are those of the title's image, which the player names. The place must
//! be writable data of the image. A value the title writes there later is
//! what is put back.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

struct Number {
    at: usize,
    bytes: usize,
    value: u32,
    /// What the title had there, while ours is written.
    theirs: Option<u32>,
}

struct Slot {
    switch: &'static str,
    numbers: Vec<Number>,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);

/// Where the title's image is, before any of it runs.
pub fn title_at(base: usize, size: usize) {
    SIZE.store(size, Relaxed);
    BASE.store(base, Relaxed);
}

fn number(text: &str, size: usize) -> Option<Number> {
    let mut parts = text.trim().splitn(3, ':');
    let at = usize::from_str_radix(parts.next()?.trim_start_matches("0x"), 16).ok()?;
    let kind = parts.next()?;
    let value = parts.next()?;
    let (bytes, value) = match kind {
        "f" => (4, value.parse::<f32>().ok()?.to_bits()),
        "i" => (4, value.parse::<i32>().ok()? as u32),
        "b" => (1, u32::from(value.parse::<u8>().ok()?)),
        _ => return None,
    };
    (at.checked_add(bytes)? <= size).then_some(Number { at, bytes, value, theirs: None })
}

/// What the title's own apply function did before ours was put in front
/// (`victory_loader::title_settings`).
static APPLY: AtomicUsize = AtomicUsize::new(0);
/// The size of the settings object (the last field its copy copies lies at 0x2b8).
const SETTINGS: usize = 0x2bc;

/// `VICTORY_TITLE_SETTINGS`: where the title's apply function is to begin.
pub fn settings_entry() -> Option<usize> {
    std::env::var("VICTORY_TITLE_SETTINGS").is_ok_and(|v| !matches!(v.trim(), "" | "0")).then_some(applying as *const () as usize)
}

/// Where what the function did before is called ([`settings_entry`]).
pub fn settings_apply_at(at: usize) {
    APPLY.store(at, Relaxed);
}

/// The title applies its settings (a thread of its own).
extern "system" fn applying(settings: *mut u8, first: u8) {
    let asked = std::env::var("VICTORY_TITLE_SETTINGS").unwrap_or_default();
    let mut seen = String::new();
    for at in (0x28..SETTINGS).step_by(4) {
        // SAFETY: the title's settings object, of at least that size.
        let v = unsafe { settings.add(at).cast::<u32>().read_unaligned() };
        if v == 0 {
            continue;
        }
        let f = f32::from_bits(v);
        use std::fmt::Write;
        let _ = if v > 0x10000 && f.is_finite() && f.abs() > 1e-6 && f.abs() < 1e7 {
            write!(seen, " {at:x}={f}f")
        } else {
            write!(seen, " {at:x}={v:#x}")
        };
    }
    tracing::info!(target: "victory_gpu::frames", first, settings = seen, "the title's numbers: it applies its graphics settings");
    for n in asked.split(',').filter_map(|t| number(t, SETTINGS)) {
        // SAFETY: inside the object (checked by `number`), before the title
        // reads it.
        unsafe {
            let at = settings.add(n.at);
            let was = if n.bytes == 1 { u32::from(at.read()) } else { at.cast::<u32>().read_unaligned() };
            if n.bytes == 1 { at.write(n.value as u8) } else { at.cast::<u32>().write_unaligned(n.value) }
            tracing::info!(target: "victory_gpu::frames", at = format_args!("{:#x}", n.at), was = format_args!("{was:#x}"), now = format_args!("{:#x}", n.value), "the title's numbers: a setting written over");
        }
    }
    let apply = APPLY.load(Relaxed);
    if apply != 0 {
        // SAFETY: the moved beginning of the title's own function, which
        // takes these two arguments.
        unsafe { std::mem::transmute::<usize, extern "system" fn(*mut u8, u8)>(apply)(settings, first) }
    }
}

fn slots(size: usize) -> Vec<Slot> {
    let mut slots = Vec::new();
    let mut add = |switch: &'static str, text: String| {
        let numbers: Vec<Number> = text.split(',').filter_map(|t| number(t, size)).collect();
        if numbers.is_empty() {
            tracing::info!(target: "victory_gpu::frames", switch, text, "the title's numbers: nothing to write is named");
        } else {
            slots.push(Slot { switch, numbers });
        }
    };
    let asked = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty() && v != "0");
    if let Some(x) = asked("VICTORY_LOD_SCALE") {
        add("VICTORY_LOD_SCALE", format!("a15e200:f:{x}"));
    }
    if let Some(n) = asked("VICTORY_CASCADES_MAX") {
        add("VICTORY_CASCADES_MAX", format!("84ddbe0:i:{n}"));
    }
    const NUMBERS: [&str; 8] = [
        "VICTORY_NUMBERS1",
        "VICTORY_NUMBERS2",
        "VICTORY_NUMBERS3",
        "VICTORY_NUMBERS4",
        "VICTORY_NUMBERS5",
        "VICTORY_NUMBERS6",
        "VICTORY_NUMBERS7",
        "VICTORY_NUMBERS8",
    ];
    for name in NUMBERS {
        if let Some(text) = asked(name) {
            add(name, text);
        }
    }
    slots
}

// `VICTORY_TITLE_SETTINGS_LIVE=<offset, hex>:<f|i|b>:<value>,...` (off without it): fields of the
// title's settings block changed while it runs, through its own settings manager, as its menu
// pages change one (ported from the fork CNF-Larp, NOTICE.md). The offsets are in the manager's
// block, not in the object `VICTORY_TITLE_SETTINGS` writes. With `VICTORY_AB` naming this switch
// (`ab` builds) the title's values go back while it is off. The manager decides when a field takes
// effect: one it can only take at a restart waits for the next start.
//
// The manager's "needs update" is the condition of its update's node, asked every frame before
// that update can be queued: a block given there races with no update, and the update commits it
// in the same frame.

const LIVE: &str = "VICTORY_TITLE_SETTINGS_LIVE";
/// The manager's condition as it was.
pub static NEEDS_UPDATE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

struct LiveFacts {
    current_at: usize,
    pending_at: usize,
    restart_at: usize,
    set_slot: usize,
    block: usize,
}

struct Live {
    facts: LiveFacts,
    fields: Vec<Number>,
    /// Which state was last given, and how many times in it: a field the title will not hold
    /// is not given again every frame.
    on: bool,
    tries: u32,
}

static GIVEN: Mutex<Option<Live>> = Mutex::new(None);
static SETS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
const TRIES: u32 = 4;

pub fn live_wanted() -> bool {
    std::env::var(LIVE).is_ok_and(|v| !matches!(v.trim(), "" | "0"))
}

/// Reads the fields asked for and the title facts (`settings.live.*`); whether the hook may be
/// placed. Before the title runs.
pub fn live_ready() -> bool {
    let fact = |name: &str| usize::try_from(victory_core::title::number(&format!("settings.live.{name}"))?).ok();
    let facts = || {
        Some(LiveFacts {
            current_at: fact("current_at")?,
            pending_at: fact("pending_at")?,
            restart_at: fact("restart_at")?,
            set_slot: fact("set_slot")?,
            block: fact("block")?,
        })
    };
    let Some(facts) = facts() else { return false };
    let asked = std::env::var(LIVE).unwrap_or_default();
    let texts: Vec<&str> = asked.split(',').filter(|t| !t.trim().is_empty()).collect();
    let fields: Vec<Number> = texts.iter().filter_map(|t| number(t, facts.block)).collect();
    if fields.is_empty() || fields.len() != texts.len() {
        println!("title settings live: {LIVE} holds a field that cannot be read or lies outside the block");
        return false;
    }
    *GIVEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Live { facts, fields, on: true, tries: 0 });
    true
}

/// The hook was placed.
pub fn live_hooked() {
    println!("title settings live: installed 1 hooks; the fields of {LIVE} go to the title's settings manager");
    drop(std::thread::Builder::new().name("victory-settings-count".into()).spawn(|| {
        let mut said = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
            let (sets, taken) = (SETS[0].load(Relaxed), SETS[1].load(Relaxed));
            if sets != said {
                said = sets;
                println!("title settings live: since the start {sets} blocks given to the manager, {taken} it took as a change");
            }
        }
    }));
}

/// # Safety
/// `manager` is the title's settings manager, at the entry of its update's condition.
unsafe fn give(manager: *mut u8) {
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(live) = given.as_mut() else { return };
    #[cfg(feature = "ab")]
    let on = crate::ab::pick(LIVE).unwrap_or(true);
    #[cfg(not(feature = "ab"))]
    let on = true;
    if on != live.on {
        (live.on, live.tries) = (on, 0);
    }
    let f = &live.facts;
    // SAFETY: the manager's flag bytes and current block (the title's facts).
    unsafe {
        // A block of the title's own waits: ours goes at a later frame.
        if manager.add(f.pending_at).read() != 0 || manager.add(f.restart_at).read() != 0 {
            return;
        }
        // A copy, aligned as the title's own blocks.
        let mut copy = vec![0u128; f.block.div_ceil(16)];
        let block = copy.as_mut_ptr().cast::<u8>();
        std::ptr::copy_nonoverlapping(manager.add(f.current_at), block, f.block);
        let mut changed = false;
        for n in &mut live.fields {
            let at = block.add(n.at);
            let there = if n.bytes == 1 { u32::from(at.read()) } else { at.cast::<u32>().read_unaligned() };
            // Off: back to what the title had, if we ever wrote over it.
            let Some(wanted) = (if on { Some(n.value) } else { n.theirs }) else { continue };
            if there == wanted {
                continue;
            }
            if on && there != n.value {
                n.theirs = Some(there);
            }
            if n.bytes == 1 { at.write(wanted as u8) } else { at.cast::<u32>().write_unaligned(wanted) }
            changed = true;
        }
        if !changed {
            live.tries = 0;
            return;
        }
        if live.tries >= TRIES {
            return;
        }
        live.tries += 1;
        let vtable = manager.cast::<*const u8>().read();
        let set: extern "system" fn(*mut u8, *const u8) -> u8 = std::mem::transmute(vtable.add(f.set_slot).cast::<usize>().read());
        SETS[0].fetch_add(1, Relaxed);
        // (It reads the copy and does not keep it.)
        if set(manager, block) & 1 != 0 {
            SETS[1].fetch_add(1, Relaxed);
        }
    }
}

/// In place of the manager's "needs update": what is asked for goes to the manager first, then
/// the condition answers with what that left pending.
///
/// # Safety
/// Called by the title alone, with its settings manager.
pub unsafe extern "system" fn needs_update(manager: *mut u8) -> u64 {
    // SAFETY: the title's call, with its manager.
    unsafe { give(manager) };
    // SAFETY: the function as it was, set before the hook was placed; `al` returned.
    let original: extern "system" fn(*mut u8) -> u64 = unsafe { std::mem::transmute(NEEDS_UPDATE_ORIGINAL.load(std::sync::atomic::Ordering::Acquire)) };
    original(manager)
}

/// Whether `[at, at + bytes)` may be written, as Windows has it now.
fn writable(at: usize, bytes: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    // SAFETY: plain integers and a null pointer, all valid as zeros.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of any address, into a structure of ours.
    let said = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
    said != 0
        && info.State == MEM_COMMIT
        && info.Protect & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0
        && at + bytes <= info.BaseAddress as usize + info.RegionSize
}

/// A present of the title's is over (the title's presenting thread).
pub(crate) fn frame() {
    static SLOTS: OnceLock<Mutex<Vec<Slot>>> = OnceLock::new();
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    let slots = SLOTS.get_or_init(|| {
        let mut slots = slots(SIZE.load(Relaxed));
        for slot in &mut slots {
            let switch = slot.switch;
            slot.numbers.retain(|n| {
                let good = writable(base + n.at, n.bytes);
                if !good {
                    tracing::info!(target: "victory_gpu::frames", switch, at = format_args!("{:#x}", n.at), "the title's numbers: not writable data");
                }
                good
            });
        }
        Mutex::new(slots)
    });
    let mut slots = slots.lock().unwrap_or_else(|e| e.into_inner());
    for slot in slots.iter_mut() {
        #[cfg(feature = "ab")]
        let on = crate::ab::pick(slot.switch).unwrap_or(true);
        #[cfg(not(feature = "ab"))]
        let on = true;
        let switch = slot.switch;
        for n in &mut slot.numbers {
            // SAFETY: writable data of the title's image (checked when the
            // slots were made), which stays mapped; a number of one or four
            // bytes that the title's threads read whole.
            unsafe {
                let at = (base + n.at) as *mut u8;
                let read = || if n.bytes == 1 { u32::from(at.read_volatile()) } else { at.cast::<u32>().read_unaligned() };
                let write = |v: u32| if n.bytes == 1 { at.write_volatile(v as u8) } else { at.cast::<u32>().write_unaligned(v) };
                let there = read();
                if on && there != n.value {
                    if n.theirs.is_none() {
                        tracing::info!(
                            target: "victory_gpu::frames",
                            switch,
                            at = format_args!("{:#x}", n.at),
                            was = format_args!("{there:#x} ({})", f32::from_bits(there)),
                            now = format_args!("{:#x} ({})", n.value, f32::from_bits(n.value)),
                            "the title's numbers: written over"
                        );
                    }
                    n.theirs = Some(there);
                    write(n.value);
                } else if !on && there == n.value && n.theirs.is_some_and(|t| t != there) {
                    write(n.theirs.unwrap_or(there));
                }
            }
        }
    }
}
