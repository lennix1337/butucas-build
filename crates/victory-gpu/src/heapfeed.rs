//! The title's graphics heap fed by its own statements instead of found by asking (`VICTORY_HEAP_FEED=1`, off
//! otherwise: `crate::heap_events::wanted`; `VICTORY_HEAP_FEED_PROBE=1` keeps it in the audit stage for the whole run).
//!
//! Today every submission asks the kernel's write watch (`crate::watch::kernel_written`) which pages of the
//! heap the title wrote since the last asking, a walk of the whole range and a page-table flush for every
//! 2 MiB table that holds a written page (some 7,000 pages a frame). The title itself says, at a few functions
//! of its own, which byte ranges of the heap it has just made final (a cache write-back of a range, the frame
//! heaps' flip, a transient page released or kept at a kick, a material's constants, a record, a draw record,
//! a view's instance lists). `crate::heap_events` hears those statements (hooks on the title's functions,
//! places in the title folder, `heapfeed.*`) and calls [`written`]; the ranges are kept here as one bit per
//! 4 KiB part of each 64 KiB page of a named region of the heap, and an asking over such a region is answered
//! from the bits ([`ask`]) in place of the kernel. The kernel's answer is a set of pages with the 4 KiB parts
//! written, and so is this one: everything above it (the journal, the copies' askings, the refreshes) is as it
//! was. A sibling tree of the same lineage (`clancy-*`, heapfeed.rs and heap_events.rs) replaced the discovery
//! of this heap with such statements; this module is what that design becomes beside the discovery this tree
//! has, not in place of it: a region the statements do not cover, or cover with doubt, is asked as before.
//!
//! Where the bytes are, and who moves them (AGENTS.md, "Know your copies"). This module moves no byte. The
//! title writes its heap in title memory (T); a refresh copies the pages the answer names from T into the
//! heap's host copy (C, `crate::shadow`), and from there they go to the card (G) once, as for any page the
//! kernel names. What changes is who tells the refresh which pages: a bit set by the title's own statement
//! instead of the kernel's dirty bit. The kernel's walk and its page-table flushes over the heap are what is
//! saved (`ask` is a swap of a word per page); the bytes of the copy and the card are the same set, or a
//! subset when the statement is narrower than the page.
//!
//! The three rules, for this module:
//!
//! 1. The title may write what the card reads until it submits the list. A statement is made after the title's
//!    writes and, by the choice of the functions hooked, before the title hands the list that reads them to a
//!    queue (enqueues, kicks) or before the card could (write-backs, flips). An asking at the submission of a
//!    list therefore finds the bits of every page the list reads; a page whose statement came later is found
//!    by the next asking, and a refresh takes the bytes as they are then (never older than the statement). A
//!    statement the title does not make (a write the hooks do not see) is the one way this can lose a byte, and
//!    it is what the audit looks for: every region starts in the stage `Probing`, where the kernel is still
//!    asked and its answer is the one used, and the bits are only compared with it ([`Region::audit`]). A
//!    region is fed only after [`PROBE_ROUNDS`] audit rounds in which what the kernel found written and the
//!    statements had not named stayed under [`allowed`]; in the fed stage one frame in [`audit_every`] asks the
//!    kernel too, uses the union, and a window with too many unnamed pages puts the region back to the old
//!    path for the run (`Stage::Old`, one warning with the numbers).
//! 2. The title may write it again once it is told the list has run. What the layer still owes that memory (a
//!    landing of what shaders wrote, a copy it makes, a kernel read into it) is told to this module the same
//!    way, by [`layer_wrote`], from the places that already tell the watch; a write of ours that was not told
//!    would be a missed page and shows in the audit like any other.
//! 3. A byte of the title moves to the card once, and only if it changed. Unchanged: a statement only sets
//!    bits; the refresh that follows compares nothing new and sends nothing the kernel's answer would not have
//!    sent. A statement over bytes the title rewrote with the same values sends them once more, as a write the
//!    kernel saw would.
//!
//! What is not covered, plainly: frame heap 4 (the title may place CPU-filled lists there for some entities,
//! and the title's own write-back job does not name it), anything outside the named regions, and the readbacks
//! (what shaders write into the heap and the title's CPU reads: the compare passes and landings stay as they
//! are). Each of those stays on the old path.
//!
//! Threads: [`written`] and [`layer_wrote`] run on any title or layer thread (one read lock, a binary search,
//! two `fetch_or` a page); [`ask`] runs where the kernel was asked (the submission lane, refresh workers, the
//! early asker); [`set_regions`] runs at the title's flip.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::watch::PAGE;

/// One 4 KiB part of a page, the kernel's granularity and the journal's.
const PART: usize = 4096;
/// Parts in a page of the journal.
const PARTS: usize = PAGE / PART;
const ALL: u16 = u16::MAX;

/// What a statement of the title was (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of a range.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page a context retired and still holds, at an enqueue.
    TransientRetired,
    /// A material's constants.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills.
    InstanceLists,
    /// A write of the layer's own into title memory.
    Layer,
}
const EVENTS: usize = 9;

/// What stage a region is in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Stage {
    /// The kernel is asked and answers; the statements are compared with it.
    Probing = 0,
    /// The statements answer; one frame in [`audit_every`] the kernel is asked as well.
    Fed = 1,
    /// The old path for the run (its audit failed, or it cannot be audited).
    Old = 2,
}

impl Stage {
    fn of(n: u8) -> Stage {
        match n {
            0 => Stage::Probing,
            1 => Stage::Fed,
            _ => Stage::Old,
        }
    }
}

/// Audit rounds a region must pass in `Probing` before it is fed.
const PROBE_ROUNDS: u64 = 240;
/// Rounds per evaluation of the window's counts.
const WINDOW: u64 = 16;
/// Evaluations that fail in `Probing` before the region is left to the old path.
const PROBE_FAILS: u32 = 8;
/// Pages the kernel found that no statement named, at the least tolerated in a window of [`WINDOW`] rounds;
/// above that, 2 % of the pages found (a guess, not a measurement: the bytes of a free list's link, which no
/// shader reads, are written without a statement, and the page holding one is found by the kernel). See
/// [`allowed`].
const MISS_FLOOR: u64 = 8;

/// The pages a window may leave unnamed: [`MISS_FLOOR`] or 2 % of what the kernel found, the larger
/// (`VICTORY_HEAP_FEED_MISS=<pages>` replaces the floor).
fn allowed(found: u64) -> u64 {
    static FLOOR: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let floor = *FLOOR.get_or_init(|| crate::switch::parsed::<u64>("VICTORY_HEAP_FEED_MISS").unwrap_or(MISS_FLOOR));
    floor.max(found / 50)
}

/// One frame in this many audits the fed regions (`VICTORY_HEAP_FEED_AUDIT`, 1 to 1024, default 16).
fn audit_every() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| crate::switch::parsed::<u64>("VICTORY_HEAP_FEED_AUDIT").map_or(16, |n| n.clamp(1, 1024)))
}

/// Whether this frame is one in which fed regions are audited too.
fn audit_frame(frame: u64) -> bool {
    #[cfg(test)]
    if NO_AUDIT.load(Relaxed) {
        return false;
    }
    frame.is_multiple_of(audit_every())
}

/// `VICTORY_HEAP_FEED_PROBE=1`: no region leaves `Probing`; the counts say how complete the statements are.
fn probe_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_FEED_PROBE"))
}

/// A named part of the heap whose every CPU writer the statements are meant to name.
pub(crate) struct Region {
    name: String,
    /// The whole 64 KiB pages inside the region, as page numbers `[from, to)`: a page the region holds in part
    /// is not the region's.
    from: usize,
    to: usize,
    stage: AtomicU8,
    /// Per page, the 4 KiB parts a statement named since the last asking drained them.
    dirty: Box<[AtomicU16]>,
    /// Per page, the parts named since the last audit of the page: what the kernel's answer is compared with.
    since: Box<[AtomicU16]>,
    /// Per page, the parts the last audit found written that no statement had named yet. A statement may come a
    /// little after the write it names (the title writes, then states at the enqueue), so the parts are held for
    /// one more round: named by then, they were late, not missing.
    suspect: Box<[AtomicU16]>,
    /// Per page, parts the layer is about to write (told before the bytes are in): they join `dirty` at the
    /// first asking of a later frame, when the write is long done (`Region::settle`).
    later: Box<[AtomicU16]>,
    has_later: AtomicBool,
    /// The latest frame a write was told in.
    late_noted: AtomicU64,
    /// Audit rounds, and the frame of the last one counted.
    rounds: AtomicU64,
    round_frame: AtomicU64,
    /// In the window: pages the kernel found, and those of them no statement had named.
    found: AtomicU64,
    missed: AtomicU64,
    /// Failed evaluations in `Probing`.
    fails: AtomicU64,
    /// In all: pages answered from statements.
    fed_pages: AtomicU64,
    /// In all: pages the audits found unnamed.
    missed_all: AtomicU64,
    found_all: AtomicU64,
    /// Asks the kernel refused in an audit (memory that is not write-watched cannot be audited).
    unaudited: AtomicU64,
    /// In all, for the player's line: audits' 4 KiB parts the kernel found written and the statements named (how
    /// much more the statements would have copied), and pages found before their statement that had it by the
    /// next audit.
    found_parts: AtomicU64,
    named_parts: AtomicU64,
    late_all: AtomicU64,
}

impl Region {
    fn new(name: String, from: usize, to: usize) -> Region {
        let pages = to - from;
        let fill = || (0..pages).map(|_| AtomicU16::new(ALL)).collect::<Box<[_]>>();
        Region {
            name,
            from,
            to,
            stage: AtomicU8::new(Stage::Probing as u8),
            dirty: fill(),
            since: fill(),
            suspect: (0..pages).map(|_| AtomicU16::new(0)).collect(),
            later: (0..pages).map(|_| AtomicU16::new(0)).collect(),
            has_later: AtomicBool::new(false),
            late_noted: AtomicU64::new(0),
            rounds: AtomicU64::new(0),
            round_frame: AtomicU64::new(u64::MAX),
            found: AtomicU64::new(0),
            missed: AtomicU64::new(0),
            fails: AtomicU64::new(0),
            fed_pages: AtomicU64::new(0),
            missed_all: AtomicU64::new(0),
            found_all: AtomicU64::new(0),
            unaudited: AtomicU64::new(0),
            found_parts: AtomicU64::new(0),
            named_parts: AtomicU64::new(0),
            late_all: AtomicU64::new(0),
        }
    }

    fn stage(&self) -> Stage {
        Stage::of(self.stage.load(Relaxed))
    }

    /// Back to the start (the title mapped, unmapped or freed memory here): everything is named, nothing audited.
    fn reset(&self) {
        for a in self.dirty.iter().chain(self.since.iter()) {
            a.store(ALL, Relaxed);
        }
        self.suspect.iter().for_each(|a| a.store(0, Relaxed));
        self.stage.store(Stage::Probing as u8, Relaxed);
        self.rounds.store(0, Relaxed);
        self.found.store(0, Relaxed);
        self.missed.store(0, Relaxed);
        self.fails.store(0, Relaxed);
    }

    /// The parts of `[address, end)` in each page of this region, named: now (`dirty`), or for the first asking
    /// of a later frame (`later`, for a write told before it is made).
    fn name_range(&self, address: usize, end: usize, late: bool) {
        let first = (address / PAGE).max(self.from);
        let last = end.div_ceil(PAGE).min(self.to);
        for page in first..last {
            let lo = address.saturating_sub(page * PAGE) / PART;
            let hi = (end - page * PAGE).min(PAGE).div_ceil(PART);
            let mask = if lo == 0 && hi >= PARTS { ALL } else { (((1u32 << (hi - lo)) - 1) << lo) as u16 };
            self.since[page - self.from].fetch_or(mask, Relaxed);
            if late {
                self.later[page - self.from].fetch_or(mask, Relaxed);
            } else {
                self.dirty[page - self.from].fetch_or(mask, Relaxed);
            }
        }
        if late {
            self.late_noted.fetch_max(crate::frame::current(), Relaxed);
            self.has_later.store(true, Relaxed);
        }
    }

    /// At an asking in `frame`: what was told before its write in an earlier frame is named now.
    fn settle(&self, frame: u64) {
        // (A write told in this frame is not named before the next one: its bytes may not be in yet.)
        if !self.has_later.load(Relaxed) || frame <= self.late_noted.load(Relaxed) || !self.has_later.swap(false, Relaxed) {
            return;
        }
        for (later, dirty) in self.later.iter().zip(self.dirty.iter()) {
            let l = later.swap(0, Relaxed);
            if l != 0 {
                dirty.fetch_or(l, Relaxed);
            }
        }
    }

    /// A window of an audit is over: the stage after it.
    fn evaluate(&self) {
        let (found, missed) = (self.found.swap(0, Relaxed), self.missed.swap(0, Relaxed));
        let fine = missed <= allowed(found);
        match self.stage() {
            Stage::Probing => {
                if fine {
                    self.fails.store(0, Relaxed);
                }
                if fine && self.rounds.load(Relaxed) >= PROBE_ROUNDS && found > 0 && !probe_only() {
                    self.stage.store(Stage::Fed as u8, Relaxed);
                    tracing::info!(
                        "heap feed: {} is fed by the title's statements from now on (probe: {found} pages found by the \
                         kernel in the last window, {missed} not named)",
                        self.name
                    );
                } else if !fine && self.fails.fetch_add(1, Relaxed) + 1 >= u64::from(PROBE_FAILS) {
                    self.stage.store(Stage::Old as u8, Relaxed);
                    tracing::warn!(
                        "heap feed: {} stays on the old path: {missed} of {found} pages the kernel found written in the last \
                         window were not named by a statement, {PROBE_FAILS} windows in a row (unnamed writers are not hooked)",
                        self.name
                    );
                }
            }
            Stage::Fed if !fine => {
                self.stage.store(Stage::Old as u8, Relaxed);
                tracing::warn!(
                    "heap feed: {} is put back to the old path for the run: {missed} of {found} pages the kernel found \
                     written in the last audit window were not named by a statement",
                    self.name
                );
            }
            _ => {}
        }
    }

    /// The kernel's answer for pages `[first, last)` of this region (`found`, as (page, parts)) against what the
    /// statements named since the pages were last audited; the pages' audit marks start over. Parts the last audit
    /// found and nobody had named count as missed only if they are still unnamed now (a statement may follow its
    /// write by a little). Counts a round once a frame.
    fn audit(&self, first: usize, last: usize, found: &[(usize, u16)], frame: u64) {
        let (mut seen, mut missed, mut late) = (0u64, 0u64, 0u64);
        let (mut found_parts, mut named_parts) = (0u64, 0u64);
        for page in first..last {
            let at = page - self.from;
            let held = self.suspect[at].swap(0, Relaxed);
            let since = self.since[at].load(Relaxed);
            named_parts += u64::from(since.count_ones());
            if held & !since != 0 {
                missed += 1;
            } else if held != 0 {
                late += 1;
            }
        }
        for &(page, parts) in found.iter().filter(|(p, _)| (first..last).contains(p)) {
            seen += 1;
            found_parts += u64::from(parts.count_ones());
            let unnamed = parts & !self.since[page - self.from].load(Relaxed);
            if unnamed != 0 {
                self.suspect[page - self.from].fetch_or(unnamed, Relaxed);
            }
        }
        for page in first..last {
            self.since[page - self.from].store(0, Relaxed);
        }
        self.found.fetch_add(seen, Relaxed);
        self.missed.fetch_add(missed, Relaxed);
        self.found_all.fetch_add(seen, Relaxed);
        self.missed_all.fetch_add(missed, Relaxed);
        self.late_all.fetch_add(late, Relaxed);
        self.found_parts.fetch_add(found_parts, Relaxed);
        self.named_parts.fetch_add(named_parts, Relaxed);
        if missed != 0 {
            MISSED.add_many(missed, 0);
        }
        if self.round_frame.swap(frame, Relaxed) != frame {
            let rounds = self.rounds.fetch_add(1, Relaxed) + 1;
            if rounds.is_multiple_of(WINDOW) {
                self.evaluate();
            }
        }
    }
}

/// The regions, sorted by page and apart.
#[derive(Default)]
struct Table {
    regions: Vec<Arc<Region>>,
}

impl Table {
    /// The regions that overlap pages `[first, last)`.
    fn overlapping(&self, first: usize, last: usize) -> impl Iterator<Item = &Arc<Region>> {
        let i = self.regions.partition_point(|r| r.to <= first);
        self.regions[i..].iter().take_while(move |r| r.from < last)
    }
}

static TABLE: RwLock<Table> = RwLock::new(Table { regions: Vec::new() });

/// Whether every hook is in (`crate::heap_events`).
static HOOKED: AtomicBool = AtomicBool::new(false);
/// Tests only: the feed is off.
static STOPPED: AtomicBool = AtomicBool::new(false);

/// Per [`Event`]: statements and bytes counted inside a region; then statements outside every region.
static COUNTS: [AtomicU64; 2 * EVENTS + 2] = [const { AtomicU64::new(0) }; 2 * EVENTS + 2];
const OUTSIDE: usize = 2 * EVENTS;
/// Asks answered without the kernel (pages), asks audited, pages the kernel found in audits, pages of those
/// not named.
static ASKS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Since the start, askings of the kernel that came through [`ask`]: `[calls, ns, pages asked]` for those that
/// touch a region, then for those that touch none. A touching asking counts whole, pages outside the region too.
static KERNEL: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// The same as flight-recorder counters (the sum is microseconds), and what the audits found unnamed.
static KERNEL_US: [crate::flight::Counter; 2] =
    [crate::flight::Counter::new("heapfeed.kernel_us_regions"), crate::flight::Counter::new("heapfeed.kernel_us_elsewhere")];
static SPARED: crate::flight::Counter = crate::flight::Counter::new("heapfeed.pages_from_statements");
static MISSED: crate::flight::Counter = crate::flight::Counter::new("heapfeed.audit_pages_missed");

/// The kernel's asking of `[first, last)`, counted and timed (`elsewhere`: the asking touches no region).
fn timed(
    raw: &mut impl FnMut(usize, usize) -> Option<Vec<(usize, u16)>>,
    elsewhere: bool,
    first: usize,
    last: usize,
) -> Option<Vec<(usize, u16)>> {
    let began = Instant::now();
    let found = raw(first, last);
    let ns = began.elapsed().as_nanos() as u64;
    let at = 3 * usize::from(elsewhere);
    KERNEL[at].fetch_add(1, Relaxed);
    KERNEL[at + 1].fetch_add(ns, Relaxed);
    KERNEL[at + 2].fetch_add((last - first) as u64, Relaxed);
    KERNEL_US[usize::from(elsewhere)].add(ns / 1000);
    found
}

/// Frames of the world since the start.
static WORLD_FRAMES: AtomicU64 = AtomicU64::new(0);
/// How often the player's line is printed.
const SAY: Duration = Duration::from_secs(60);

/// Called by the submitting thread at each present in the world: once a minute, on stdout past the log's filter
/// (the player's is WARN, and this is not a fault), the kernel's askings a frame of that minute, what stage each
/// part of the heap is in and what its audits have found since the start. The stage changes are otherwise only in info lines no player's log holds.
pub(crate) fn frame_said() {
    if !HOOKED.load(Relaxed) {
        return;
    }
    let frames = WORLD_FRAMES.fetch_add(1, Relaxed) + 1;
    // When the last line was printed, and the frames and askings counted by then (the first: by the first frame of
    // the world, so that boot, menu and loading are in no line).
    static SAID: Mutex<Option<(Instant, u64, [u64; 6])>> = Mutex::new(None);
    let now = Instant::now();
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.is_some_and(|(at, ..)| now.duration_since(at) < SAY) {
        return;
    }
    let kernel: [u64; 6] = std::array::from_fn(|i| KERNEL[i].load(Relaxed));
    let last = said.replace((now, frames, kernel));
    drop(said);
    if let Some((_, frames_then, then)) = last {
        use std::io::Write as _;
        let since: [u64; 6] = std::array::from_fn(|i| kernel[i] - then[i]);
        // (A closed stdout must not end the line's thread, as `println!` would.)
        let _ = writeln!(std::io::stdout(), "heap feed:     {}", text(frames - frames_then, since));
    }
}

/// The line in words: the kernel's askings a frame (`kernel`, as [`KERNEL`], over `frames`), then per part of
/// the heap (its buffers together) the stages and what the audits found since the start.
fn text(frames: u64, kernel: [u64; 6]) -> String {
    use std::fmt::Write as _;
    let n = |i: usize| kernel[i] as f64 / frames.max(1) as f64;
    let mb = |i: usize| n(i) * PAGE as f64 / 1e6;
    let mut out = format!(
        "{frames} frames of the world; kernel askings a frame: {:.1} touching the heap's regions ({:.3} ms, {:.0} MB), {:.1} elsewhere \
         ({:.3} ms, {:.0} MB); audits since the start",
        n(0),
        n(1) / 1e6,
        mb(2),
        n(3),
        n(4) / 1e6,
        mb(5),
    );
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    // Regions of one name less its buffer's number are one part.
    let mut parts: BTreeMap<&str, ([u32; 3], [u64; 7])> = BTreeMap::new();
    for r in &table.regions {
        let name = r.name.split_once(" buffer ").map_or(r.name.as_str(), |(part, _)| part);
        let (stages, counts) = parts.entry(name).or_default();
        stages[r.stage() as usize] += 1;
        let of = [&r.rounds, &r.found_all, &r.missed_all, &r.late_all, &r.found_parts, &r.named_parts, &r.fed_pages];
        for (sum, a) in counts.iter_mut().zip(of) {
            *sum += a.load(Relaxed);
        }
    }
    if parts.is_empty() {
        out.push_str("; no region yet (the title's flip has not been heard)");
    }
    for (name, ([probing, fed, old], [rounds, found, missed, late, found_parts, named_parts, fed_pages])) in parts {
        let _ = write!(
            out,
            "; {name}: {fed} fed, {probing} probing, {old} old, {rounds} audit rounds, {found} pages found written, \
             {missed} never named, {late} named late, {found_parts} parts found against {named_parts} named, \
             {fed_pages} pages from statements"
        );
    }
    out
}

/// All the title's hooks are in: statements will come.
pub fn hooked() {
    HOOKED.store(true, Relaxed);
}

/// Whether the feed is in use now: hooks in, switch on, not stopped.
pub(crate) fn on() -> bool {
    HOOKED.load(Relaxed) && !STOPPED.load(Relaxed) && crate::toggled!("VICTORY_HEAP_FEED")
}

/// The title's regions of the heap are now `named` (name, address, end): called at each flip. Regions that
/// stay keep their stage and bits; one that is new starts in `Probing`; a region overlapping an earlier one
/// (after sorting) is left out.
pub fn set_regions(named: &[(String, usize, usize)]) {
    let mut wanted: Vec<(&String, usize, usize)> = named
        .iter()
        // Whole 64 KiB pages only: a page held in part is the old path's.
        .map(|(name, from, to)| (name, from.div_ceil(PAGE), to / PAGE))
        .filter(|&(_, from, to)| from < to)
        .collect();
    wanted.sort_by_key(|&(_, from, _)| from);
    let mut apart: Vec<(&String, usize, usize)> = Vec::with_capacity(wanted.len());
    for w in wanted {
        if apart.last().is_none_or(|last| last.2 <= w.1) {
            apart.push(w);
        }
    }
    {
        let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
        if table.regions.len() == apart.len()
            && table.regions.iter().zip(&apart).all(|(r, w)| (r.from, r.to) == (w.1, w.2))
        {
            return;
        }
    }
    let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
    let old = std::mem::take(&mut table.regions);
    table.regions = apart
        .into_iter()
        .map(|(name, from, to)| {
            old.iter()
                .find(|r| (r.from, r.to) == (from, to))
                .cloned()
                .unwrap_or_else(|| Arc::new(Region::new(name.clone(), from, to)))
        })
        .collect();
}

/// Title memory `[address, address + len)` is final now (`event`). Called from any title thread, after the
/// title's writes. Outside every region it is only counted: the old path finds those pages.
pub fn written(address: usize, len: usize, event: Event) {
    name(address, len, event, false);
}

fn name(address: usize, len: usize, event: Event, late: bool) {
    if len == 0 || !on() {
        return;
    }
    let end = address.saturating_add(len);
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    let (first, last) = (address / PAGE, end.div_ceil(PAGE));
    let mut inside = 0usize;
    for region in table.overlapping(first, last) {
        let (from, to) = (address.max(region.from * PAGE), end.min(region.to * PAGE));
        if from < to {
            region.name_range(from, to, late);
            inside += to - from;
        }
    }
    drop(table);
    if cfg!(feature = "diagnostics") {
        if inside > 0 {
            COUNTS[2 * event as usize].fetch_add(1, Relaxed);
            COUNTS[2 * event as usize + 1].fetch_add(inside as u64, Relaxed);
        } else {
            COUNTS[OUTSIDE].fetch_add(1, Relaxed);
            COUNTS[OUTSIDE + 1].fetch_add(len as u64, Relaxed);
        }
    }
}

/// The layer wrote title memory `[at, at + len)` itself (a landing of what shaders wrote, a copy it made, a
/// kernel read into it): the same as a statement of the title, since title memory is the truth of every byte
/// the CPU writes there. Called by `crate::watch` from the places that tell it of such writes.
pub(crate) fn layer_wrote(at: usize, len: usize) {
    written(at, len, Event::Layer);
}

/// The layer is about to write title memory `[at, at + len)` (what shaders wrote goes back in): the pages are
/// named for the first asking of a later frame, since the bytes are not in when this is told and an asking
/// that came between would spend the bits before them.
pub(crate) fn layer_will_write(at: usize, len: usize) {
    name(at, len, Event::Layer, true);
}

/// The title mapped, unmapped, remapped or freed memory `[at, at + len)`: the regions it touches start over.
pub(crate) fn memory_changed(at: usize, len: usize) {
    memory_changed_batch(&[(at, len)]);
}

/// Batched [`memory_changed`]: takes the region table read lock once for all `ranges`.
pub(crate) fn memory_changed_batch(ranges: &[(usize, usize)]) {
    if ranges.is_empty() || !HOOKED.load(Relaxed) {
        return;
    }
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    for &(at, len) in ranges {
        let (first, last) = (at / PAGE, at.saturating_add(len).div_ceil(PAGE));
        for region in table.overlapping(first, last) {
            region.reset();
        }
    }
}

/// The answer to an asking of pages `[first, last)`, with `raw` for the kernel's own: `Some(pages)` as the
/// kernel's answer is, or `None` when the kernel refused a part it was asked about (the caller goes on as it
/// does for memory that is not write-watched, and nothing here was consumed).
///
/// Pages in a fed region are not asked of the kernel (except in an audit frame); their parts are those the
/// statements named since the last asking. Pages in a region still in `Probing` (and fed ones in an audit
/// frame) are asked of the kernel, and its answer is compared with the statements.
pub(crate) fn ask(
    first: usize,
    last: usize,
    mut raw: impl FnMut(usize, usize) -> Option<Vec<(usize, u16)>>,
) -> Option<Vec<(usize, u16)>> {
    if !on() {
        return raw(first, last);
    }
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    let elsewhere = table.overlapping(first, last).next().is_none();
    let frame = crate::frame::current();
    let auditing = audit_frame(frame);
    // The regions of this asking that the kernel is spared, and the ranges it is asked about.
    let mut spared: Vec<&Arc<Region>> = Vec::new();
    let mut audited: Vec<&Arc<Region>> = Vec::new();
    for region in table.overlapping(first, last) {
        match region.stage() {
            Stage::Fed if !auditing => spared.push(region),
            Stage::Fed | Stage::Probing => audited.push(region),
            Stage::Old => {}
        }
    }
    if spared.is_empty() && audited.is_empty() {
        return timed(&mut raw, elsewhere, first, last);
    }
    for region in spared.iter().chain(audited.iter()) {
        region.settle(frame);
    }
    let mut pages: Vec<(usize, u16)> = Vec::new();
    let mut at = first;
    let mut asked = |from: usize, to: usize, pages: &mut Vec<(usize, u16)>| -> bool {
        if from >= to {
            return true;
        }
        match timed(&mut raw, elsewhere, from, to) {
            Some(found) => {
                pages.extend(found);
                true
            }
            None => false,
        }
    };
    for region in &spared {
        if !asked(at, region.from.max(first), &mut pages) {
            refused(&audited, first, last);
            return None;
        }
        at = region.to.min(last);
    }
    if !asked(at, last, &mut pages) {
        refused(&audited, first, last);
        return None;
    }
    // The kernel's answer is in, so nothing below can fail the asking: what the statements held is consumed.
    for region in &audited {
        let (a, b) = (region.from.max(first), region.to.min(last));
        region.audit(a, b, &pages, frame);
        ASKS[1].fetch_add(1, Relaxed);
        // What the statements named is in the kernel's answer or is a part of it that the answer lacks (the
        // statement is the later word): the union goes up, the bits are spent.
        for page in a..b {
            let named = region.dirty[page - region.from].swap(0, Relaxed);
            if region.stage() == Stage::Fed && named != 0 {
                pages.push((page, named));
            }
        }
    }
    for region in &spared {
        let (a, b) = (region.from.max(first), region.to.min(last));
        for page in a..b {
            let named = region.dirty[page - region.from].swap(0, Relaxed);
            if named != 0 {
                pages.push((page, named));
                region.fed_pages.fetch_add(1, Relaxed);
                ASKS[0].fetch_add(1, Relaxed);
                SPARED.add(0);
            }
        }
    }
    pages.sort_unstable_by_key(|p| p.0);
    pages.dedup_by(|next, kept| {
        let same = next.0 == kept.0;
        if same {
            kept.1 |= next.1;
        }
        same
    });
    Some(pages)
}

/// The kernel refused an asking of `[first, last)`: if it lies wholly in one region that is being audited, the
/// region's memory is not write-watched and cannot be audited ([`unauditable`]); a run across two reservations
/// is refused too and says nothing of either.
fn refused(audited: &[&Arc<Region>], first: usize, last: usize) {
    if let [only] = audited
        && only.from <= first
        && last <= only.to
    {
        unauditable(first, last);
    }
}

/// Whether the hooks are in (callers that would otherwise work out an argument for [`memory_changed`] ask first).
pub(crate) fn active() -> bool {
    HOOKED.load(Relaxed)
}

/// Whether any region of pages `[first, last)` is fed (a cheap test for callers that would rather not split).
#[allow(dead_code)]
pub(crate) fn fed_in(first: usize, last: usize) -> bool {
    on() && TABLE.read().unwrap_or_else(|e| e.into_inner()).overlapping(first, last).any(|r| r.stage() == Stage::Fed)
}

/// The audit found the kernel could not be asked about a fed region's pages (memory that is not write-watched):
/// it cannot be verified, so it is not fed.
pub(crate) fn unauditable(first: usize, last: usize) {
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    for region in table.overlapping(first, last) {
        if region.unaudited.fetch_add(1, Relaxed) + 1 >= 8 && region.stage() != Stage::Old {
            region.stage.store(Stage::Old as u8, Relaxed);
            tracing::warn!("heap feed: {} stays on the old path: the kernel does not watch its memory, so it cannot be audited", region.name);
        }
    }
}

/// The frame line (diagnostics builds): per frame, what the statements carried and what the audits found.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    if !HOOKED.load(Relaxed) {
        return;
    }
    let n = |a: &AtomicU64| a.swap(0, Relaxed) as f64;
    let (mut ranges, mut bytes) = (0.0, 0.0);
    for e in 0..EVENTS {
        ranges += n(&COUNTS[2 * e]);
        bytes += n(&COUNTS[2 * e + 1]);
    }
    let (outside, outside_bytes) = (n(&COUNTS[OUTSIDE]), n(&COUNTS[OUTSIDE + 1]));
    let [fed, audits] = [n(&ASKS[0]), n(&ASKS[1])];
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    let count = |s: Stage| table.regions.iter().filter(|r| r.stage() == s).count();
    let (found, missed) = table.regions.iter().fold((0u64, 0u64), |(f, m), r| (f + r.found_all.load(Relaxed), m + r.missed_all.load(Relaxed)));
    tracing::info!(
        "heap feed per frame: {:.0} statements ({:.2} MB) inside regions, {:.0} ({:.2} MB) outside them, {:.0} pages answered without the \
         kernel, {:.0} region audits; since the start the audits found {found} pages written, {missed} not named; regions fed {}, probing {}, old {}",
        ranges / frames,
        bytes / 1e6 / frames,
        outside / frames,
        outside_bytes / 1e6 / frames,
        fed / frames,
        audits / frames,
        count(Stage::Fed),
        count(Stage::Probing),
        count(Stage::Old),
    );
}

/// The state, for tests and the log: each region's name and stage.
#[allow(dead_code)]
pub(crate) fn stages() -> Vec<(String, u8)> {
    TABLE.read().unwrap_or_else(|e| e.into_inner()).regions.iter().map(|r| (r.name.clone(), r.stage.load(Relaxed))).collect()
}

/// Serializes tests that use the global table.
#[cfg(test)]
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Tests: no frame is an audit frame.
#[cfg(test)]
static NO_AUDIT: AtomicBool = AtomicBool::new(false);

/// Tests of other modules: one fed region over title memory `[from, to)` (64 KiB aligned), no audits, until dropped.
#[cfg(test)]
pub(crate) struct TestFed(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl TestFed {
    pub(crate) fn new(from: usize, to: usize) -> TestFed {
        let guard = TestFed(TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
        HOOKED.store(true, Relaxed);
        NO_AUDIT.store(true, Relaxed);
        TABLE.write().unwrap_or_else(|e| e.into_inner()).regions.clear();
        set_regions(&[("test".to_owned(), from, to)]);
        TABLE.read().unwrap_or_else(|e| e.into_inner()).regions[0].stage.store(Stage::Fed as u8, Relaxed);
        guard
    }
}

#[cfg(test)]
impl Drop for TestFed {
    fn drop(&mut self) {
        HOOKED.store(false, Relaxed);
        NO_AUDIT.store(false, Relaxed);
        TABLE.write().unwrap_or_else(|e| e.into_inner()).regions.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a test leaves behind is cleared when it ends.
    #[allow(dead_code)]
    struct Setup(std::sync::MutexGuard<'static, ()>);

    impl Drop for Setup {
        fn drop(&mut self) {
            HOOKED.store(false, Relaxed);
            NO_AUDIT.store(false, Relaxed);
            TABLE.write().unwrap_or_else(|e| e.into_inner()).regions.clear();
        }
    }

    fn setup(from: usize, to: usize) -> Setup {
        let guard = Setup(TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
        HOOKED.store(true, Relaxed);
        STOPPED.store(false, Relaxed);
        NO_AUDIT.store(true, Relaxed);
        TABLE.write().unwrap_or_else(|e| e.into_inner()).regions.clear();
        set_regions(&[("test".to_owned(), from * PAGE, to * PAGE)]);
        guard
    }

    /// A kernel that finds nothing.
    fn quiet(_: usize, _: usize) -> Option<Vec<(usize, u16)>> {
        Some(Vec::new())
    }

    #[test]
    fn a_probing_region_answers_with_the_kernel_alone() {
        let _g = setup(100, 110);
        written(101 * PAGE + PART, 8, Event::Material);
        let got = ask(100, 110, |_, _| Some(vec![(103, 0b11)])).unwrap();
        assert_eq!(got, vec![(103, 0b11)]);
    }

    #[test]
    fn a_fed_region_answers_from_the_statements_and_asks_the_kernel_for_the_rest() {
        let _g = setup(100, 110);
        TABLE.read().unwrap().regions[0].stage.store(Stage::Fed as u8, Relaxed);
        // Drain the start-up bits.
        ask(100, 110, quiet);
        written(102 * PAGE + 2 * PART, PART + 1, Event::WriteBack);
        let mut asked = Vec::new();
        let got = ask(90, 120, |a, b| {
            asked.push((a, b));
            Some(Vec::new())
        });
        assert_eq!(got.unwrap(), vec![(102, 0b1100)]);
        assert_eq!(asked, vec![(90, 100), (110, 120)]);
        // Spent.
        assert!(ask(100, 110, quiet).unwrap().is_empty());
    }

    #[test]
    fn a_refused_part_leaves_the_statements_unspent() {
        let _g = setup(100, 110);
        TABLE.read().unwrap().regions[0].stage.store(Stage::Fed as u8, Relaxed);
        ask(100, 110, quiet);
        written(105 * PAGE, 16, Event::Flip);
        assert!(ask(90, 120, |_, _| None).is_none());
        assert_eq!(ask(100, 110, quiet).unwrap(), vec![(105, 1)]);
    }

    #[test]
    fn probing_ends_in_fed_when_the_statements_cover_what_the_kernel_finds() {
        let _g = setup(100, 110);
        for frame in 0..(PROBE_ROUNDS + WINDOW) {
            written(104 * PAGE, 64, Event::Material);
            let r = TABLE.read().unwrap().regions[0].clone();
            r.audit(100, 110, &[(104, 1)], frame);
        }
        assert_eq!(TABLE.read().unwrap().regions[0].stage(), Stage::Fed);
    }

    #[test]
    fn a_fed_region_with_unnamed_pages_goes_back() {
        let _g = setup(100, 110);
        let r = TABLE.read().unwrap().regions[0].clone();
        r.stage.store(Stage::Fed as u8, Relaxed);
        for frame in 0..WINDOW {
            r.audit(100, 110, &[(104, 1), (105, 1), (106, 1)], frame);
            r.since[104 - 100].store(0, Relaxed);
        }
        assert_eq!(r.stage(), Stage::Old);
    }

    #[test]
    fn a_statement_that_follows_its_write_by_a_round_is_late_not_missing() {
        let _g = setup(100, 110);
        let r = TABLE.read().unwrap().regions[0].clone();
        r.since.iter().for_each(|a| a.store(0, Relaxed));
        // Round 1: the kernel finds a write no statement has named yet.
        r.audit(100, 110, &[(104, 1)], 1);
        // The statement comes before round 2.
        written(104 * PAGE, 16, Event::Material);
        r.audit(100, 110, &[], 2);
        assert_eq!(r.missed_all.load(Relaxed), 0);
        // One never stated is missed at the round after.
        r.audit(100, 110, &[(105, 1)], 3);
        r.audit(100, 110, &[], 4);
        assert_eq!(r.missed_all.load(Relaxed), 1);
    }

    #[test]
    fn a_statement_is_named_by_part() {
        let _g = setup(100, 110);
        let r = TABLE.read().unwrap().regions[0].clone();
        r.dirty.iter().for_each(|d| d.store(0, Relaxed));
        written(100 * PAGE + PAGE - 1, 2, Event::Layer);
        assert_eq!(r.dirty[0].load(Relaxed), 1 << 15);
        assert_eq!(r.dirty[1].load(Relaxed), 1);
    }
}
