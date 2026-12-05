//! `VICTORY_TABLE_FILL=1` (off by default): what the title says each descriptor table holds.
//!
//! The title fills a table whole, once, in one call that takes a layout record and the table's
//! address (its graphics and async compute fillers; the places and bytes are in the title
//! folder, `table_fill.0` and `table_fill.1`). Their entries are detoured
//! (`victory_gpu::title_tables`) and each fill is noted here by the table's address. The census
//! (`victory_gpu::table_fill`) and the described index tables (`VICTORY_TITLE_TABLES`) read the
//! notes.
//!
//! Filled on the title's recording threads, read later on the list threads.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

/// One note a possible table address of an 8 MiB span (the ring of `r2gap`): the table and
/// its layout record. 4 MiB of zeroed pages, touched only with the switch on.
const NOTES: usize = 1 << 18;
static TABLES: [[AtomicU64; 2]; NOTES] = [const { [AtomicU64::new(0), AtomicU64::new(0)] }; NOTES];

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TABLE_FILL").is_some_and(|v| v == "1"))
}

/// `VICTORY_TITLE_TABLES=1` (off by default, read once; turns `VICTORY_NATIVE_DRAW` on): the
/// index tables of a draw are made of the slots the title's description names, for transient
/// tables (the fill's layout) and persistent ones (the title's table objects).
pub fn described_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TITLE_TABLES").is_some_and(|v| v == "1"))
}

/// Slots a layout can name.
pub const SLOTS: usize = 1024;
/// A bit per slot of a table.
pub type Slots = [u64; SLOTS / 64];

/// Where the title keeps its persistent tables: the array of pointers to table objects, their
/// count, the byte set when they are made, and in an object the offsets of the layout pointer
/// (its low two bits the root index) and of the table's address.
static OBJECTS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];
/// The persistent tables, by address, with their layouts; read once the title has made them.
static PERSISTENT: OnceLock<Vec<(u64, u64)>> = OnceLock::new();

/// Called before the title runs, with the places of the title folder.
pub fn persistent_tables(array: usize, count: usize, made: usize, layout_at: usize, table_at: usize) {
    for (slot, value) in OBJECTS.iter().zip([array, count, made, layout_at, table_at]) {
        slot.store(value, Relaxed);
    }
}

fn persistent() -> Option<&'static [(u64, u64)]> {
    if let Some(p) = PERSISTENT.get() {
        return Some(p);
    }
    let [array, count, made, layout_at, table_at] = OBJECTS.each_ref().map(|a| a.load(Relaxed));
    // SAFETY: a byte of the title's image, placed by the launcher from the title's facts.
    if array == 0 || count == 0 || made == 0 || unsafe { (made as *const u8).read_volatile() } == 0 {
        return None;
    }
    let mut tables = Vec::with_capacity(count);
    for i in 0..count {
        // SAFETY: the title's array of `count` pointers, in its image.
        let object = unsafe { ((array + 8 * i) as *const usize).read_volatile() };
        if object == 0 {
            continue;
        }
        // SAFETY: a table object the title made at its init, which lives until its shutdown.
        let (layout, table) = unsafe {
            (((object + layout_at) as *const u64).read_unaligned() & !3, ((object + table_at) as *const u64).read_unaligned())
        };
        if layout != 0 && table != 0 {
            tables.push((table, layout));
        }
    }
    tables.sort_unstable();
    Some(PERSISTENT.get_or_init(|| tables))
}

/// What a layout names, as the title's code that writes such a table reads it: runs of shader
/// resource views, unordered views and constant views (their counts at bytes 11, 13 and 15; a
/// persistent table's writer adds bytes 10 and 12 to the first two), one `u32` each from byte 24,
/// the slot in bits 16..26.
///
/// # Safety
/// `layout` is a layout record the title's fill or table object names.
unsafe fn slots(layout: u64, persistent: bool) -> Slots {
    let mut out: Slots = [0; SLOTS / 64];
    // SAFETY: the record's counts, title data.
    let byte = |at: u64| usize::from(unsafe { ((layout + at) as *const u8).read() });
    let mut total = byte(11) + byte(13) + byte(15);
    if persistent {
        total += byte(10) + byte(12);
    }
    for i in 0..total {
        // SAFETY: as above, the record's entries.
        let word = unsafe { ((layout + 24 + 4 * i as u64) as *const u32).read_unaligned() };
        let slot = (word >> 16) as usize % SLOTS;
        out[slot / 64] |= 1 << (slot % 64);
    }
    out
}

/// The slots the title's description names for the table at `table`, and whether it is a
/// persistent table; none: nothing describes it.
pub fn described(table: u64) -> Option<(Slots, bool)> {
    if let Some(p) = persistent()
        && let Ok(i) = p.binary_search_by_key(&table, |t| t.0)
    {
        // SAFETY: the layout of a live table object.
        return Some((unsafe { slots(p[i].1, true) }, true));
    }
    // SAFETY: the layout a fill of this table was given; layouts are the title's lasting data.
    layout(table).map(|l| (unsafe { slots(l, false) }, false))
}

fn note(table: u64) -> &'static [AtomicU64; 2] {
    &TABLES[(table >> 5) as usize % NOTES]
}

/// Called when a filler has filled: `layout` is the record it filled by, `table` the address
/// it filled.
pub extern "system" fn filled(layout: u64, table: u64) {
    let n = note(table);
    n[0].store(0, Relaxed);
    n[1].store(layout, Release);
    n[0].store(table, Release);
}

/// The layout record of the last fill noted at `table`. A note another table took since, or
/// one being written, answers none.
pub fn layout(table: u64) -> Option<u64> {
    let n = note(table);
    if n[0].load(Acquire) != table {
        return None;
    }
    let layout = n[1].load(Acquire);
    (layout != 0 && n[0].load(Relaxed) == table).then_some(layout)
}
