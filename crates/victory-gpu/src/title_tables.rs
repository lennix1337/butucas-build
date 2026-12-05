//! Hooks of the title's descriptor tables (`victory_loader::title_detour`, installed by the
//! launcher binary, all or none; places in the title folder).
//!
//! `VICTORY_TITLE_TABLES=1` (and the census `VICTORY_TABLE_FILL=1`; off by default): the two
//! fillers of a transient table are run as they were, then the table and its layout are noted
//! (`victory_core::table_fill`); the persistent tables are read from the title's table objects.
//! `crate::draw::native` makes the index tables of what is described. No bytes move.
//!
//! `VICTORY_GLOBAL_TABLES=1` (off by default): the first bind in a frame of a global block runs
//! the block's setter, which rewrites its shared table; the title takes no lock, so two threads
//! that record may both rewrite it while one has already read it. One thread at a time is let into
//! the two bind functions until the block's byte says the table is written.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed}};

use victory_core::table_fill;

pub fn global_tables_on() -> bool {
    std::env::var_os("VICTORY_GLOBAL_TABLES").is_some_and(|v| v == "1")
}

/// The fillers as they were (graphics, async compute).
pub static FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// In place of a filler `(binding block, layout, table)`: the filler, then the note. The title's
/// recording threads.
fn filled<const N: usize>(block: u64, layout: u64, table: u64) -> u64 {
    // SAFETY: the filler as it was, three integer arguments; `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(FILLS[N].load(Acquire)) };
    let result = original(block, layout, table);
    table_fill::filled(layout, table);
    result
}

pub extern "system" fn filled_gfx(block: u64, layout: u64, table: u64) -> u64 {
    filled::<0>(block, layout, table)
}

pub extern "system" fn filled_compute(block: u64, layout: u64, table: u64) -> u64 {
    filled::<1>(block, layout, table)
}

/// The two binds as they were (graphics, compute).
pub static BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// The title's byte per global block (bit 0: written this frame), and the number of blocks.
static WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static LOCK: Mutex<()> = Mutex::new(());
thread_local! {
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}
/// Since the last line: first binds, and those that waited for another thread.
static FIRST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Before the binds are detoured.
pub fn global_tables_at(written: usize, blocks: usize) {
    WRITTEN[0].store(written, Relaxed);
    WRITTEN[1].store(blocks, Relaxed);
}

/// In place of a global block's bind `(context, block)`. A bind that finds the byte set takes no
/// lock: the title sets it after the last entry is written. The title's recording threads.
fn bound<const N: usize>(context: u64, block: u64) -> u64 {
    // SAFETY: the bind as it was, two integer arguments.
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(BINDS[N].load(Acquire)) };
    let index = block as u32 as usize;
    // SAFETY: the title's array of a byte per block, in its image; the index is bounded.
    let written = index < WRITTEN[1].load(Relaxed)
        && unsafe { ((WRITTEN[0].load(Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
    if written || INSIDE.get() {
        return original(context, block);
    }
    let held = match LOCK.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            FIRST[1].fetch_add(1, Relaxed);
            LOCK.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    FIRST[0].fetch_add(1, Relaxed);
    INSIDE.set(true);
    let result = original(context, block);
    INSIDE.set(false);
    drop(held);
    result
}

pub extern "system" fn bound_gfx(context: u64, block: u64) -> u64 {
    bound::<0>(context, block)
}

pub extern "system" fn bound_compute(context: u64, block: u64) -> u64 {
    bound::<1>(context, block)
}

/// Index tables made since the last line: of transient described tables, of persistent ones, of
/// tables nothing described; and the entries left null for the description not naming them.
static TABLES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// One index table about to be looked up (list threads).
pub(crate) fn count(described: Option<bool>) {
    let at = match described {
        Some(false) => 0,
        Some(true) => 1,
        None => 2,
    };
    TABLES[at].fetch_add(1, Relaxed);
}

/// Entries a table's description leaves out.
pub(crate) fn left_out(entries: u64) {
    TABLES[3].fetch_add(entries, Relaxed);
}

/// The stats lines, only with their switch on.
pub(crate) fn log(frames: f64) {
    let per = |n: &AtomicU64| n.swap(0, Relaxed) as f64 / frames.max(1.0);
    if table_fill::described_on() {
        let [transient, persistent, none, skipped] = TABLES.each_ref().map(per);
        tracing::info!(
            target: "victory_gpu::frames",
            "title tables per frame (VICTORY_TITLE_TABLES): {transient:.0} index tables described by a fill, \
             {persistent:.0} persistent, {none:.0} not described; {skipped:.0} entries left null"
        );
    }
    if global_tables_on() {
        let [first, waited] = FIRST.each_ref().map(per);
        tracing::info!(
            target: "victory_gpu::frames",
            "global tables per frame (VICTORY_GLOBAL_TABLES): {first:.1} first binds, {waited:.2} waited for another thread"
        );
    }
}
