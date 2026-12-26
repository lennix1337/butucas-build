//! A census of the copy-back by copy (`VICTORY_LAND_CENSUS=1`; off without it,
//! and only in diagnostics builds does the periodic line come out).
//!
//! For every copy in the card's memory whose changed pieces the relay
//! fetches: how many bytes it fetched a frame, how many of them were new
//! bytes put into title memory, how many pieces `crate::lazy` left on the
//! card and why it did not leave the rest, and the faults that landed a
//! piece for a CPU that touched it (read or write, from the fault's own
//! record). The landings the layer asks for itself (a change of mapping, a
//! kernel write, a merge through our view) are counted apart: they end the
//! leaving of a piece as a touch does. Each instruction or line of ours that
//! landed one is written once. Nothing here moves or changes a byte: it adds to counters
//! under one lock and asks Windows once per copy what kind of memory it is.
//!
//! What it is for: the copy-back brings 14.8 MB a frame and puts 3.3 MB of it
//! into title memory; which copies those bytes belong to, and whether the
//! title's CPU ever touches them, is what decides what can stay on the card.
//! A copy that is not left on the card because its title memory is a mapped
//! view (the title's page pool) shows as `not private`: that is the part
//! `VICTORY_LAND_ONLY_READ` cannot reach.

use std::collections::{BTreeSet, HashMap};
use std::panic::Location;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use crate::shadow::Shadow;

/// Whether the census is on, read once.
pub(crate) fn on() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var_os("VICTORY_LAND_CENSUS").is_some_and(|v| v == "1");
            STATE.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

/// What became of the bytes of changed pieces `crate::lazy::defer` was asked about.
#[derive(Clone, Copy)]
pub(crate) enum Why {
    /// Left on the card now.
    Left,
    /// Left there before and still.
    Stays,
    /// The copy has been touched by the CPU (or let go): nothing more is left.
    Touched,
    /// A piece the CPU read or wrote before, in `VICTORY_LAND_ONLY_READ`.
    Read,
    /// Fewer landings of the copy than `VICTORY_LAZY_LANDING_AFTER`.
    Cold,
    /// The copy's title memory is not one private, committed, read-write region.
    NotPrivate,
    /// Cut at other edges than a piece left before, or than one taken just now.
    Overlap,
    /// A copy placed over title memory holds the bytes.
    Placed,
    /// Not whole pages, bytes of it still to go up, or a region not private after all.
    Unfit,
    /// The title's bytes differ from the CPU's side, or the protection could not be set.
    Changed,
}

const WHY: [&str; 10] =
    ["left now", "stays", "touched", "read before", "cold", "not private", "overlap", "placed", "unfit", "changed"];

#[derive(Default)]
struct Row {
    label: String,
    fetched: u64,
    put: u64,
    by_why: [u64; 10],
    faults: [u64; 2],
    ours: u64,
    cells: u64,
}

static ROWS: Mutex<Option<HashMap<u64, Row>>> = Mutex::new(None);

/// Who had a piece left on the card landed.
#[derive(Clone, Copy)]
pub(crate) enum By {
    /// An access that faulted: the address of its instruction.
    Fault(usize),
    /// A call of the layer's, with no fault: the line that made it.
    Layer(&'static Location<'static>),
}

/// Distinct landers kept and written.
const ORIGINS: usize = 64;

/// The landers seen, and those not yet written.
static SEEN: Mutex<(BTreeSet<(usize, bool)>, Vec<String>)> = Mutex::new((BTreeSet::new(), Vec::new()));

/// What a copy's title memory is, asked once per copy: its address, size,
/// the kind of memory (private, mapped, image) and whether it is
/// write-combined.
fn label(shadow: &Shadow) -> String {
    use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery};
    let (start, len) = shadow.span();
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(start as *const _, &mut info, size_of_val(&info)) };
    let kind = match (n != 0).then_some(info.Type) {
        Some(MEM_PRIVATE) => "private",
        Some(MEM_MAPPED) => "mapped",
        Some(MEM_IMAGE) => "image",
        _ => "other",
    };
    let wc = if n != 0 && info.Protect & PAGE_WRITECOMBINE != 0 { ", write-combined" } else { "" };
    format!("{start:#x}+{len:#x} {kind}{wc}")
}

fn with(shadow: &Shadow, f: impl FnOnce(&mut Row)) {
    let known = ROWS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&shadow.id()));
    // Asked outside the lock.
    let text = (!known).then(|| label(shadow));
    let mut rows = ROWS.lock().unwrap_or_else(|e| e.into_inner());
    let row = rows.get_or_insert_with(HashMap::new).entry(shadow.id()).or_default();
    if let Some(text) = text {
        row.label = text;
    }
    f(row);
}

/// `bytes` of the copy's changed pieces went down from the card.
pub(crate) fn fetched(shadow: &Shadow, bytes: u64) {
    if on() && bytes > 0 {
        with(shadow, |r| r.fetched += bytes);
    }
}

/// `bytes` of what came down were new bytes, put into title memory.
pub(crate) fn put(shadow: &Shadow, bytes: u64) {
    if on() && bytes > 0 {
        with(shadow, |r| r.put += bytes);
    }
}

/// What `crate::lazy::defer` did with `bytes` of the copy's changed pieces.
pub(crate) fn why(shadow: &Shadow, bytes: &[u64; 10]) {
    if on() && bytes.iter().any(|&b| b > 0) {
        with(shadow, |r| r.by_why.iter_mut().zip(bytes).for_each(|(a, b)| *a += b));
    }
}

/// A piece left on the card is landed for `by` (`write`: a write; else a read),
/// and `cells` 64 KiB cells of it are not left again. May run in the fault
/// handler: it adds to counters and writes no line.
pub(crate) fn touch(shadow: &Shadow, by: By, write: bool, cells: u64) {
    if !on() {
        return;
    }
    let mut copy = String::new();
    with(shadow, |r| {
        match by {
            By::Fault(_) => r.faults[usize::from(write)] += 1,
            By::Layer(_) => r.ours += 1,
        }
        r.cells += cells;
        copy.clone_from(&r.label);
    });
    let key = match by {
        By::Fault(at) => (at, write),
        By::Layer(line) => (std::ptr::from_ref(line) as usize, write),
    };
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.0.len() < ORIGINS && seen.0.insert(key) {
        let who = match by {
            By::Fault(at) => format!("the instruction at {at:#x} ({})", if write { "a write" } else { "a read" }),
            By::Layer(line) => format!("the layer at {}:{}", line.file(), line.line()),
        };
        seen.1.push(format!("copy-back census: first landing by {who}, of copy {copy}"));
    }
}

/// The per-frame line: the copies that fetched most since the last one.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let new = std::mem::take(&mut SEEN.lock().unwrap_or_else(|e| e.into_inner()).1);
    for line in new {
        tracing::info!("{line}");
    }
    let Some(rows) = ROWS.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let mut rows: Vec<Row> = rows.into_values().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.fetched + r.by_why[0] + r.by_why[1]));
    let total = |f: fn(&Row) -> u64| rows.iter().map(f).sum::<u64>() as f64 / frames / 1e6;
    tracing::info!(
        "copy-back census per frame (VICTORY_LAND_CENSUS): {} copies; {:.2} MB fetched, {:.2} MB of it new bytes put into title memory, {:.2} MB left on the card (lazy), {:.2} MB of them already left, faults that landed a piece {:.2} reads {:.2} writes",
        rows.len(),
        total(|r| r.fetched),
        total(|r| r.put),
        total(|r| r.by_why[0]),
        total(|r| r.by_why[1]),
        rows.iter().map(|r| r.faults[0]).sum::<u64>() as f64 / frames,
        rows.iter().map(|r| r.faults[1]).sum::<u64>() as f64 / frames,
    );
    for r in rows.iter().take(12) {
        let reasons: Vec<String> = r
            .by_why
            .iter()
            .enumerate()
            .filter(|(_, b)| **b > 0)
            .map(|(i, b)| format!("{} {:.3}", WHY[i], *b as f64 / frames / 1e6))
            .collect();
        tracing::info!(
            "  copy {}: fetched {:.3} MB, put {:.3} MB; changed pieces by what lazy did, MB: {}; touch faults {:.2} reads {:.2} writes, {:.2} landings by the layer itself, {:.2} cells landed for good",
            r.label,
            r.fetched as f64 / frames / 1e6,
            r.put as f64 / frames / 1e6,
            if reasons.is_empty() { "none asked".to_owned() } else { reasons.join(", ") },
            r.faults[0] as f64 / frames,
            r.faults[1] as f64 / frames,
            r.ours as f64 / frames,
            r.cells as f64 / frames,
        );
    }
}
