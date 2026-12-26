//! What shaders wrote to a copy in the card's memory, left there until the
//! CPU touches it (`VICTORY_LAZY_LANDING=0` disables it).
//!
//! After every submission that declares shader writes to a copy in the
//! card's memory, the pieces a compare found changed are fetched and merged
//! into title memory (`crate::shadow::cards`), whether the title's CPU ever
//! reads them or not. In the world one 21 MB buffer that ten full-screen
//! passes write was fetched, merged and written back whole every frame, and
//! the next refresh copied it again (its memory is not write-watched) and
//! sent it up.
//!
//! With the switch such a piece stays on the card: its title memory is made
//! inaccessible (`PAGE_NOACCESS`), and the fault handler (`crate::watch`)
//! lands every piece of the copy left there the first time anything on the
//! CPU reads or writes one of them, before the access goes on. A copy so
//! touched is never left on the card again. Until then:
//! - a refresh leaves the pieces alone, as it leaves ranges shaders are
//!   writing (`Shadow::update`): title memory there is older than the copy;
//! - nothing of them goes up to the card (`crate::shadow::card_dirty`): the
//!   CPU's side there is older than the card's side.
//!
//! A piece is left on the card only if the CPU's side and title memory hold
//! the same bytes of it, nothing of it is still to go up, its title memory
//! is private memory, read-write, in whole 4 KiB pages (no other view shows
//! those pages, and a heap opened on them refuses the protection), and
//! copies are made by our own code (`crate::safecopy`), whose faults come to
//! the handler. Then the landing's merge is the card's bytes alone. While a
//! landing makes the pages accessible again and puts the bytes in, every
//! other thread is suspended: none can read them in between.
//!
//! The kernel's accesses do not come to the handler. The writes we are told of
//! before they are made (a file read, `crate::watch::kernel_writing`) land what
//! is left there first ([`land_for_kernel`]), and no piece is left where one is
//! under way.
//!
//! shortcut: the kernel's reads of such memory (the title writing a file
//! straight from it) fail instead of faulting, and a title's own change of
//! protection there is not seen.
//!
//! Pieces in view memory that the title shows at several addresses are the
//! business of [`aliased`] (`VICTORY_LAZY_LANDING_ALIASED`): the same rule
//! over every view of their pages, with the writes the handler cannot see
//! landed first.

use std::collections::BTreeMap;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE, VirtualProtect,
    VirtualQuery,
};

use crate::land::census::By;
use crate::shadow::Shadow;

pub(crate) mod aliased;
pub(crate) mod unread;

/// The kernel's page: the unit of protection.
const KERNEL_PAGE: usize = 4096;

/// Whether pieces are left on the card (`VICTORY_LAZY_LANDING=0` disables it;
/// read once, or live with `VICTORY_AB` in a diagnostics build).
/// Only with our own copies (`VICTORY_SAFE_COPY` on): the kernel's fail on
/// the pages left inaccessible, with no fault to land them. Switched off
/// while the title runs, nothing new is left on the card; what is there stays
/// until something touches it, or a landing's merge faults on it (which
/// lands it, as any access does).
pub(crate) fn on() -> bool {
    static NOTED: std::sync::Once = std::sync::Once::new();
    let on = crate::toggled!("VICTORY_LAZY_LANDING") && crate::safecopy::on();
    if on {
        NOTED.call_once(|| {
            tracing::info!(
                "what shaders write to copies in the card's memory stays there until the CPU touches it, a copy after {} landings (VICTORY_LAZY_LANDING)",
                learn()
            );
        });
    }
    on
}

/// How many landings of a copy go by before it is left on the card
/// (`VICTORY_LAZY_LANDING_AFTER`, default 8, read once): the copies shaders
/// write every frame come to be left, a copy written once is landed as
/// before. A copy the CPU touched is not left again.
fn learn() -> u32 {
    static AFTER: OnceLock<u32> = OnceLock::new();
    // The tests leave a copy on its first landing.
    *AFTER.get_or_init(|| if cfg!(test) { 0 } else { crate::switch::parsed("VICTORY_LAZY_LANDING_AFTER").unwrap_or(8) })
}

/// Whether a touch of a piece left on the card lands that piece alone, and
/// ends the leaving of that piece alone (`VICTORY_LAND_ONLY_READ=1`; off by
/// default, live with `VICTORY_AB`), where otherwise a touch of any piece
/// lands every piece of the copy and ends the leaving of the whole copy.
///
/// What it changes, and why the picture is the same: a piece is left on the
/// card only after it has been compared the same as the CPU's side, as
/// before, and any access of the CPU to its pages (a read as much as a write)
/// faults and lands the card's bytes before the access goes on (rule 2 of the
/// map: what we owe title memory is settled before the title looks). With the
/// switch, pieces of the copy the CPU did not touch stay on the card. The
/// pieces it touched come back every frame, as the copy's did all together.
/// The cost is a fault per piece touched, once, where one fault did all: the
/// first touch of each stalls that thread for a fetch from the card.
/// Pieces the title's CPU never reads, nor writes, are fetched never.
/// Changes nothing for copies [`private`] refuses (the title's page pool is
/// mapped memory; its pieces are fetched as before). The line of
/// `VICTORY_LAND_CENSUS` says how much of the copy-back each copy is.
pub(crate) fn only_read() -> bool {
    #[cfg(test)]
    if tests::ONLY_READ.get() {
        return true;
    }
    crate::asked_for!("VICTORY_LAND_ONLY_READ")
}

/// Whether the CPU touched a cell of `[lo, hi)` while it was left on the card
/// ([`Held::read`]).
fn read_before(held: &Held, lo: usize, hi: usize) -> bool {
    let cells = held.read.lock().unwrap_or_else(|e| e.into_inner());
    cells.range(lo >> 16..=(hi.max(lo + 1) - 1) >> 16).next().is_some()
}

/// A copy's pieces left on the card ([`Shadow::lazy`]).
#[derive(Default)]
pub(crate) struct Held {
    /// Offsets `[lo, hi)` left on the card, in order and apart.
    runs: Mutex<Vec<(usize, usize)>>,
    /// Whether `runs` holds any (looked at without the lock).
    any: AtomicBool,
    /// Something on the CPU touched them: nothing more is left on the card.
    touched: AtomicBool,
    /// With [`only_read`]: the 64 KiB cells (offset >> 16) the CPU touched
    /// while they were left on the card. They are landed and not left again;
    /// the rest of the copy stays eligible.
    read: Mutex<std::collections::BTreeSet<usize>>,
    /// Whether the copy's title memory is private, read-write and one
    /// region (asked once, before anything here changes its protection):
    /// unknown, yes, no.
    private: AtomicU8,
    /// Landings of the copy's changed pieces seen ([`learn`]).
    seen: std::sync::atomic::AtomicU32,
    /// The copy has had a piece left through aliased views
    /// ([`aliased`]): what it is refused after is counted as demoted.
    aliased: AtomicBool,
    /// Of `runs`, what lies in uncommitted pool memory and is not landing, in
    /// order and apart: [`unread`] asks it of every declared piece. Taken after
    /// `runs` where both are held.
    reserved: Mutex<Vec<(usize, usize)>>,
    /// A word per piece of the copy for [`unread`].
    unread: Mutex<Vec<u32>>,
    /// One landing of the copy at a time. Held across the fetch, which
    /// takes the card's time: `runs` is not, so that what goes up and what
    /// refreshes look at it meanwhile (the pieces stay in it, and so cut
    /// from going up, until their bytes are in).
    landing: Mutex<()>,
}

/// `lock`, with a span named `wait` in the flight record if another thread holds it. For the locks [`defer`] holds
/// while it leaves pieces (the copy's CPU side, its list to go up, its left pieces), where the submitting thread and
/// its helpers take them. Others hold them too (a landing's merge, a refresh): the span says which lock was waited
/// for, and what ran beside it says who had it.
pub(crate) fn waited<'a, T>(lock: &'a Mutex<T>, wait: &'static str) -> std::sync::MutexGuard<'a, T> {
    match lock.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _wait = crate::timeline::span(wait);
            lock.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

/// The names of those waits.
pub(crate) const WAIT_SIDE: &str = "waiting for a copy's CPU side";
pub(crate) const WAIT_UP: &str = "waiting for a copy's list to go up";
const WAIT_LEFT: &str = "waiting for a copy's left pieces";

/// Title memory left on the card, by piece: its first address, its end and
/// the copy. What the fault handler looks in.
static LEFT: RwLock<BTreeMap<usize, (usize, Arc<Shadow>)>> = RwLock::new(BTreeMap::new());
/// Whether [`LEFT`] may hold any.
static ANY: AtomicBool = AtomicBool::new(false);

/// A conservative index of the authoritative LEFT registry, not of the
/// operating system's pages. Updated under its write lock, before inserting
/// a range (and before protection changes), after removing one. Collisions
/// only make a fault take the existing map lookup. In particular, zero
/// does NOT certify that title memory is absent, committed or accessible.
/// One MiB per cell, folded into a fixed 32 KiB table; unusually large
/// ranges keep the fallback on globally instead of walking an unbounded
/// number of cells. No allocation or mutex on the negative fault path.
struct LeftIndex {
    cells: [AtomicU64; 4096],
    large: AtomicU64,
}

impl LeftIndex {
    const SHIFT: usize = 20;
    const CELLS: usize = 4096;

    const fn new() -> Self {
        Self { cells: [const { AtomicU64::new(0) }; Self::CELLS], large: AtomicU64::new(0) }
    }

    fn cell(block: usize) -> usize {
        (block ^ (block >> 12)) & (Self::CELLS - 1)
    }

    /// Called only with exclusive registry custody. The ranges of LEFT
    /// are disjoint and page aligned, so even all possible disjoint pages
    /// in a usize address space cannot overflow a u64 counter.
    fn change(&self, from: usize, to: usize, add: bool) {
        debug_assert!(from < to);
        let first = from >> Self::SHIFT;
        let last = (to - 1) >> Self::SHIFT;
        let update = |count: &AtomicU64| {
            if add {
                count.fetch_add(1, Ordering::SeqCst);
            } else {
                let previous = count.fetch_sub(1, Ordering::SeqCst);
                assert!(previous != 0, "unbalanced LEFT registry index");
            }
        };
        if last - first >= Self::CELLS {
            update(&self.large);
        } else {
            for block in first..=last {
                update(&self.cells[Self::cell(block)]);
            }
        }
    }

    fn possible(&self, at: usize) -> bool {
        self.large.load(Ordering::SeqCst) != 0
            || self.cells[Self::cell(at >> Self::SHIFT)].load(Ordering::SeqCst) != 0
    }
}

static LEFT_INDEX: LeftIndex = LeftIndex::new();

/// `VICTORY_LAZY_FAULT_INDEX=1` (off, fixed for the run): the handler may
/// avoid the lazy debt registry lock on an exact negative index lookup.
/// The other handlers, including soft views, guards and alias faults,
/// still execute in their existing order. No physical-page shortcut.
fn left_index_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAZY_FAULT_INDEX").is_some_and(|v| v == "1"))
}

// Amortize the counter across faults on the same thread, rather than
// replacing the registry lock with one shared cache-line bounce per fault.
// Report a lower bound (unflushed per-thread counts are not included).
static INDEX_OMITTED: AtomicU64 = AtomicU64::new(0);
fn index_omitted() {
    thread_local! { static LOCAL: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
    let _ = LOCAL.try_with(|local| {
        let n = local.get() + 1;
        if n == 256 {
            INDEX_OMITTED.fetch_add(u64::from(n), Ordering::Relaxed);
            local.set(0);
        } else {
            local.set(n);
        }
    });
}

pub(crate) fn index_line(frames: f64) {
    if frames > 0. && left_index_on() {
        let n = INDEX_OMITTED.swap(0, Ordering::Relaxed);
        if n != 0 {
            tracing::info!(registry_lookups_omitted = n as f64 / frames,
                "lazy debt registry negative lookups per frame (batched counter, not physical faults skipped)");
        }
    }
}

/// All LEFT mutations go through these two functions while the write lock
/// is held. A negative index read can be linearized before an insertion
/// starts or after removal; no protection is installed before publication.
fn insert_left(all: &mut BTreeMap<usize, (usize, Arc<Shadow>)>, from: usize, to: usize, shadow: &Arc<Shadow>) {
    debug_assert!(!all.contains_key(&from));
    if left_index_on() {
        LEFT_INDEX.change(from, to, true);
    }
    all.insert(from, (to, shadow.clone()));
}

fn remove_left(all: &mut BTreeMap<usize, (usize, Arc<Shadow>)>, from: usize) {
    if let Some((to, shadow)) = all.remove(&from) {
        if left_index_on() {
            LEFT_INDEX.change(from, to, false);
        }
        drop(shadow);
    }
}

/// Since the last line: bytes of changed pieces not fetched, bytes landed
/// on demand, landings, bytes left out of what went up; and bytes left on
/// the card now.
static STATS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
const DEFERRED: usize = 0;
const LANDED: usize = 1;
const FAULTS: usize = 2;
const CUT: usize = 3;
const HELD: usize = 4;
/// Bytes of changed pieces fetched because a copy placed over title memory
/// holds them.
const PLACED: usize = 5;
/// Microseconds the landings took (the fetch, the copies, the suspension).
const LANDING_US: usize = 6;
/// With [`aliased`]: pieces, of the pieces left, that lie in pages the title
/// shows at more than one address; their bytes; landings of such a piece (a
/// fault at any of its views, or a change that touches one); pieces of copies
/// that had such pieces and were refused as touched or read, so fetched as
/// before.
const ALIASED_PIECES: usize = 7;
const ALIASED_BYTES: usize = 8;
const ALIASED_FAULTS: usize = 9;
const DEMOTED: usize = 10;

/// Of `pieces` (a copy, and offsets `[lo, hi)` in it, of each), what a
/// compare found changed on the card, those left there are taken out: what
/// stays is to be fetched.
pub(crate) fn fetching<T>(pieces: &mut Vec<T>, of: impl Fn(&T) -> (Arc<Shadow>, usize, usize)) {
    if !on() || pieces.is_empty() {
        return;
    }
    // By copy, in the order the copies first come.
    let mut copies: Vec<(*const Shadow, Vec<usize>)> = Vec::new();
    for (i, piece) in pieces.iter().enumerate() {
        let copy = Arc::as_ptr(&of(piece).0);
        match copies.iter_mut().find(|c| c.0 == copy) {
            Some(c) => c.1.push(i),
            None => copies.push((copy, vec![i])),
        }
    }
    let mut left = vec![false; pieces.len()];
    for (_, each) in copies {
        let shadow = of(&pieces[each[0]]).0;
        let ranges: Vec<(usize, usize)> = each.iter().map(|&i| of(&pieces[i])).map(|(_, lo, hi)| (lo, hi)).collect();
        for (&i, here) in each.iter().zip(defer(&shadow, &ranges)) {
            left[i] = here;
        }
        if crate::land::census::on() {
            let bytes: usize = each.iter().filter(|&&i| !left[i]).map(|&i| of(&pieces[i])).map(|(_, lo, hi)| hi - lo).sum();
            crate::land::census::fetched(&shadow, bytes as u64);
        }
    }
    let mut i = 0;
    pieces.retain(|_| {
        i += 1;
        !left[i - 1]
    });
}

/// What `VirtualQuery` said of title memory during one [`defer`]. A query walks all of the region it
/// finds from the address on: about 3 us a MiB (0.4 ms in a region of 128 MiB, 9800X3D), where the rest
/// of leaving a piece takes 5 us, and many pieces of one large heap can be asked about at once. A query
/// answers from the address asked upward, so an answer serves the pieces at or above it: ask in address
/// order. Not kept past the call, nor past a change of what title memory shows
/// ([`crate::watch::changes`]): a plan through views takes that count before it looks, and its answers
/// must not be older. `VICTORY_LAZY_REGIONS=0` asks for each piece, as before.
#[derive(Default)]
pub(super) struct Regions {
    known: Vec<Region>,
    /// [`crate::watch::changes`] before any of `known` was asked.
    changes: u64,
    /// The queries made, and the time in them while the flight recorder runs.
    queries: u32,
    query_ns: u64,
}

/// A region a query reported: `[from, to)`, its state, type and protection.
#[derive(Clone, Copy)]
struct Region {
    from: usize,
    to: usize,
    state: u32,
    kind: u32,
    protect: u32,
}

impl Regions {
    /// The region `at` lies in: one known to this call, else asked.
    fn holding(&mut self, at: usize) -> Option<Region> {
        let changes = crate::watch::changes();
        if changes != self.changes || !crate::toggled!("VICTORY_LAZY_REGIONS") {
            self.known.clear();
            self.changes = changes;
        }
        if let Some(&region) = self.known.iter().find(|r| r.from <= at && at < r.to) {
            return Some(region);
        }
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let asked = crate::flight::on().then(std::time::Instant::now);
        self.queries += 1;
        // SAFETY: a valid out pointer of the right size; queries the process's own address space.
        let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if let Some(asked) = asked {
            self.query_ns += asked.elapsed().as_nanos() as u64;
        }
        if got == 0 {
            return None;
        }
        let from = info.BaseAddress as usize;
        let region = Region { from, to: from.saturating_add(info.RegionSize), state: info.State, kind: info.Type, protect: info.Protect };
        self.known.push(region);
        Some(region)
    }

    /// Whether `[at, at + n)` is one region of that state and type, and of protection `protect` if given.
    pub(super) fn whole(&mut self, at: usize, n: usize, state: u32, kind: u32, protect: Option<u32>) -> bool {
        self.holding(at).is_some_and(|r| {
            r.state == state && r.kind == kind && protect.is_none_or(|p| r.protect == p) && r.to >= at.saturating_add(n)
        })
    }
}

/// Of `pieces` (offsets `[lo, hi)`) of copy `shadow`, which a compare found
/// changed on the card, which stay there: for each, whether it does (then
/// it is not to be fetched). A piece left there before stays.
pub(crate) fn defer(shadow: &Arc<Shadow>, pieces: &[(usize, usize)]) -> Vec<bool> {
    use crate::land::census::{self, Why};
    let mut left = vec![false; pieces.len()];
    let held = &shadow.lazy;
    if pieces.is_empty() || !shadow.carded() {
        return left;
    }
    // Every byte asked about is counted under one reason (the census).
    let said = |why: Why, only: &[usize]| {
        if census::on() {
            let mut bytes = [0u64; 10];
            bytes[why as usize] = only.iter().map(|&i| (pieces[i].1 - pieces[i].0) as u64).sum();
            census::why(shadow, &bytes);
        }
    };
    let every: Vec<usize> = (0..pieces.len()).collect();
    if held.touched.load(Ordering::Acquire) {
        said(Why::Touched, &every);
        if held.aliased.load(Ordering::Relaxed) {
            STATS[DEMOTED].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        }
        return left;
    }
    if !warm(held, learn()) {
        said(Why::Cold, &every);
        return left;
    }
    // A copy of one private region keeps the private path; any other copy may
    // be left piece by piece through its views (`aliased`).
    let copy_private = private(shadow);
    let through_views = !copy_private && aliased::on();
    if !copy_private && !through_views {
        said(Why::NotPrivate, &every);
        return left;
    }
    let only = only_read();
    let mut tally = [0u64; 10];
    let start = shadow.span().0 as usize;
    let side = shadow.card_data();
    // A copy placed over title memory is the title's memory to shaders: they
    // would read there what was before. Asked before the locks below.
    let placed: Vec<bool> = {
        let (from, to) = pieces.iter().fold((usize::MAX, 0), |(a, b), &(lo, hi)| (a.min(lo), b.max(hi)));
        if crate::shadow::placed_over((start + from) as u64, (start + to) as u64) {
            pieces.iter().map(|&(lo, hi)| crate::shadow::placed_over((start + lo) as u64, (start + hi) as u64)).collect()
        } else {
            vec![false; pieces.len()]
        }
    };
    let mut newly = Vec::new();
    let mut in_pool: Vec<(usize, usize)> = Vec::new();
    // The views of the pieces to leave through them, by piece.
    let mut plans: std::collections::HashMap<usize, aliased::Plan> = std::collections::HashMap::new();
    let mut regions = Regions::default();
    // Held, in this order: the CPU's side, what is to go up, the runs.
    shadow.card_side_held(|dirty| {
        let mut runs = held.runs.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh: Vec<usize> = Vec::new();
        // How long these locks are held for leaving pieces, in the flight record: the submitting thread stands behind
        // them and behind the protection changes made under them. Written when pieces were tried or a region was
        // asked (a call whose pieces all prove unfit asks too); beside it the pieces asked about, the region queries
        // and the time in them, since the held time over the pieces tried does not say what a query cost.
        let began = crate::flight::span_begin();
        let mut tried = 0;
        // In address order, for `regions`: a query answers for what is above it alone.
        let mut order: Vec<usize> = (0..pieces.len()).collect();
        order.sort_unstable_by_key(|&i| pieces[i].0);
        for i in order {
            let (lo, hi) = pieces[i];
            let bytes = (hi - lo) as u64;
            if only && read_before(held, lo, hi) {
                tally[Why::Read as usize] += bytes;
                if held.aliased.load(Ordering::Relaxed) {
                    STATS[DEMOTED].fetch_add(1, Ordering::Relaxed);
                }
                continue;
            }
            if runs.iter().any(|&(a, b)| a <= lo && hi <= b) {
                left[i] = true;
                tally[Why::Stays as usize] += bytes;
                continue;
            }
            // A piece that overlaps a run (or a piece taken just now)
            // without lying inside it, cut at other edges, is fetched as
            // before: its merge reads the title memory there, which lands
            // the run. Its pages are not touched here: some are no-access.
            if runs.iter().any(|&(a, b)| lo < b && hi > a) || fresh.iter().any(|&j| lo < pieces[j].1 && hi > pieces[j].0) {
                tally[Why::Overlap as usize] += bytes;
                continue;
            }
            if placed[i] {
                STATS[PLACED].fetch_add((hi - lo) as u64, Ordering::Relaxed);
                tally[Why::Placed as usize] += bytes;
                continue;
            }
            let whole = (start + lo).is_multiple_of(KERNEL_PAGE) && (start + hi).is_multiple_of(KERNEL_PAGE);
            // The whole piece is one region of private, committed, read-write
            // memory now (the first page's protection alone is what a
            // protection call tells): guarded blocks, other copies' held
            // pages and decommitted ones are not.
            let fit = lo < hi && whole && !dirty.iter().any(|&(a, b)| a < hi && b > lo);
            if fit && copy_private && regions.whole(start + lo, hi - lo, MEM_COMMIT, MEM_PRIVATE, Some(PAGE_READWRITE)) {
                fresh.push(i);
            } else if fit && through_views
                && let Some(plan) = aliased::plan(start + lo, hi - lo, &mut regions)
            {
                // Every view of its pages is read-write view memory, unguarded, and none is
                // in the runtime's books alone: the same bytes the card holds are in each.
                plans.insert(i, plan);
                fresh.push(i);
            } else {
                tally[Why::Unfit as usize] += bytes;
            }
        }
        if !fresh.is_empty() {
            // Noted first: a write that faults on a page made read-only
            // below finds the copy and waits for the lock held here.
            {
                let mut all = LEFT.write().unwrap_or_else(|e| e.into_inner());
                // Not over what another copy (or this one) has noted: that
                // memory is no-access, and a key of the same address would
                // be overwritten.
                fresh.retain(|&i| {
                    let (a, b) = (start + pieces[i].0, start + pieces[i].1);
                    if all.range(..b).next_back().is_some_and(|(_, (end, _))| *end > a) {
                        return false;
                    }
                    // Its views too, before any protection changes: a fault at any of them finds the piece.
                    if let Some(plan) = plans.get(&i)
                        && !aliased::register(&all, a, b, plan)
                    {
                        return false;
                    }
                    insert_left(&mut all, a, b, shadow);
                    true
                });
            }
            tried = fresh.len() as u64;
            // (Before the look for a kernel write below: [`land_for_kernel`].)
            ANY.store(true, Ordering::SeqCst);
            crate::watch::install();
            for &i in &fresh {
                let (lo, hi) = pieces[i];
                let (at, n) = (start + lo, hi - lo);
                if let Some(plan) = plans.get(&i) {
                    crate::shadow::backing_audit::record(shadow, crate::shadow::backing_audit::Use::LazyReference, n);
                    // Through its views: no write watch on view memory to tell (`landing` below notes them).
                    // SAFETY: `n` bytes of the CPU side's mapping, held by `card_side_held`.
                    if aliased::hold(at, n, unsafe { side.add(lo) }, plan) {
                        left[i] = true;
                        newly.push((at, n, plan.guarded()));
                        runs.push((lo, hi));
                        if plan.reserved() {
                            in_pool.push((lo, hi));
                        }
                        held.aliased.store(true, Ordering::Relaxed);
                        STATS[HELD].fetch_add(n as u64, Ordering::Relaxed);
                    }
                    continue;
                }
                // A kernel write listed before the piece was noted does not
                // look for it, and must not have its pages taken away under
                // it; one listed from here on finds the piece and waits for
                // the locks held here ([`land_for_kernel`]).
                if crate::watch::kernel_busy(at, at + n) {
                    continue;
                }
                // Its pages count as written, as a copy-back's write makes
                // them count: the other copies and textures over them take
                // them at their next refresh, and that read lands them.
                touch(at, n);
                // Read-only first: the bytes compared stay as they are.
                match protect(at, n, PAGE_READONLY) {
                    Some(PAGE_READWRITE) => {}
                    Some(was) => {
                        protect(at, n, was);
                        continue;
                    }
                    None => continue,
                }
                // SAFETY: `n` readable bytes of title memory (read-only now)
                // and of the CPU side's mapping, which nothing writes while
                // its lock is held.
                let same = !unsafe { crate::safecopy::differ(at as *const u8, side.add(lo), n) };
                crate::shadow::backing_audit::record(shadow, crate::shadow::backing_audit::Use::LazyReference, n);
                if !same || protect(at, n, PAGE_NOACCESS).is_none() {
                    protect(at, n, PAGE_READWRITE);
                    continue;
                }
                left[i] = true;
                newly.push((at, n, false));
                runs.push((lo, hi));
                STATS[HELD].fetch_add(n as u64, Ordering::Relaxed);
            }
            for &i in &fresh {
                tally[if left[i] { Why::Left } else { Why::Changed } as usize] += (pieces[i].1 - pieces[i].0) as u64;
            }
            let mut all = LEFT.write().unwrap_or_else(|e| e.into_inner());
            for &i in fresh.iter().filter(|&&i| !left[i]) {
                remove_left(&mut all, start + pieces[i].0);
                if plans.contains_key(&i) {
                    aliased::forget_primaries(start + pieces[i].0, start + pieces[i].1);
                }
            }
            join_runs(&mut runs);
            if !in_pool.is_empty() {
                let mut reserved = held.reserved.lock().unwrap_or_else(|e| e.into_inner());
                reserved.append(&mut in_pool);
                join_runs(&mut reserved);
            }
        }
        held.any.store(!runs.is_empty(), Ordering::Release);
        if tried != 0 || regions.queries != 0 {
            crate::flight::value("lazy: pieces asked about", pieces.len() as u64);
            crate::flight::value("lazy: region queries", u64::from(regions.queries));
            crate::flight::value("lazy: us in region queries", regions.query_ns / 1000);
            crate::flight::span_end_with_arg("landing: pieces left for the first time", began, tried);
        }
    });
    // What a copy-back tells besides (`Shadow::card_merge`'s write): placed
    // textures there, guards, the pages shaders wrote lately.
    for (at, n, guarded) in newly {
        if guarded {
            // Its blocks are guarded and stay so (read-only, clean): the write that will come is
            // noted as a landing beside the guards notes its own, in the journal alone, and now:
            // a read of it lands it first, so no copy can read the older bytes with a later number.
            let pages: Vec<usize> = (at / KERNEL_PAGE..(at + n).div_ceil(KERNEL_PAGE)).collect();
            crate::watch::landed_beside(&pages, &[(at, n)]);
        } else {
            crate::watch::landing(at, n);
        }
    }
    let bytes: usize = pieces.iter().zip(&left).filter(|(_, l)| **l).map(|(p, _)| p.1 - p.0).sum();
    STATS[DEFERRED].fetch_add(bytes as u64, Ordering::Relaxed);
    if held.aliased.load(Ordering::Relaxed) {
        // Left through views, now or in an earlier frame (the pieces that stay are not asked again).
        let (n, b) = pieces.iter().zip(&left).filter(|(p, l)| **l && aliased::is_primary(start + p.0)).fold((0u64, 0u64), |(n, b), (p, _)| (n + 1, b + (p.1 - p.0) as u64));
        STATS[ALIASED_PIECES].fetch_add(n, Ordering::Relaxed);
        STATS[ALIASED_BYTES].fetch_add(b, Ordering::Relaxed);
    }
    if census::on() {
        // Pieces dropped from the list of those to leave because another copy holds that memory.
        let seen: u64 = tally.iter().sum();
        let asked: u64 = pieces.iter().map(|p| (p.1 - p.0) as u64).sum();
        tally[Why::Overlap as usize] += asked.saturating_sub(seen);
        census::why(shadow, &tally);
    }
    left
}

/// Puts runs `[lo, hi)` in order and joins those that touch.
fn join_runs(runs: &mut Vec<(usize, usize)>) {
    runs.sort_unstable();
    runs.dedup_by(|next, last| {
        let joins = next.0 <= last.1;
        if joins {
            last.1 = last.1.max(next.1);
        }
        joins
    });
}

/// Counts one landing of the copy's changed pieces; whether `after` of them
/// have gone by (or it has pieces left already), so that it may be left.
fn warm(held: &Held, after: u32) -> bool {
    held.seen.fetch_add(1, Ordering::Relaxed) >= after || any_left(held)
}

/// Whether the copy has pieces left on the card now.
fn any_left(held: &Held) -> bool {
    held.any.load(Ordering::Acquire)
}

/// Writes each 4 KiB page of title memory `[at, at + n)` with what it holds
/// (one atomic byte each: a write of the title's meanwhile stays), so that
/// the write watch reports the pages written.
fn touch(at: usize, n: usize) {
    for page in (at..at + n).step_by(KERNEL_PAGE) {
        // SAFETY: committed read-write title memory (`private`), the
        // address aligned for a byte.
        let byte = unsafe { &*(page as *const std::sync::atomic::AtomicU8) };
        // A locked compare-exchange writes the page whether it succeeds or not.
        // An `or` of zero does not: the optimiser knows it changes nothing and
        // makes it a fence and a load, so the watch saw no write in optimised
        // builds (the test of this passed in `dev` and failed in `quick`).
        let was = byte.load(Ordering::Relaxed);
        let _ = byte.compare_exchange(was, was, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// The parts of `[from, to)` (title addresses) of copy `shadow` left on the
/// card: title memory there is older than the copy.
pub(crate) fn held_in(shadow: &Shadow, from: usize, to: usize) -> Vec<(usize, usize)> {
    if !shadow.lazy.any.load(Ordering::Acquire) {
        return Vec::new();
    }
    let start = shadow.span().0 as usize;
    let runs = waited(&shadow.lazy.runs, WAIT_LEFT);
    runs.iter().map(|&(a, b)| (start + a, start + b)).filter(|&(a, b)| a < to && b > from).collect()
}

/// `ranges` (offsets) of copy `shadow` that are to go up to the card,
/// without what is left there: the card's side holds newer bytes.
pub(crate) fn cut(shadow: &Shadow, ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if ranges.is_empty() || !shadow.lazy.any.load(Ordering::Acquire) {
        return ranges;
    }
    // No wait to name here: the caller has the copy's list to go up, which [`defer`] holds around `runs`.
    let runs = shadow.lazy.runs.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::with_capacity(ranges.len());
    let mut cut = 0;
    for (a, b) in ranges {
        let near: Vec<(usize, usize)> = runs.iter().copied().filter(|&(x, y)| x < b && y > a).collect();
        if near.is_empty() {
            out.push((a, b));
            continue;
        }
        let kept = crate::shadow::outside(a, b, near);
        cut += (b - a) - kept.iter().map(|r| r.1 - r.0).sum::<usize>();
        out.extend(kept);
    }
    STATS[CUT].fetch_add(cut as u64, Ordering::Relaxed);
    out
}

/// The CPU touched `at` (a fault there): if it lies in title memory left on
/// the card, every piece of that copy left there is landed. Whether it did
/// lie there (then the access is to be made again).
/// With [`only_read`] only the piece the access lies in lands, and only it
/// is not left again. `write`: the access is a write; `from`: the address of
/// its instruction (both for the census).
pub(crate) fn fault(at: usize, write: bool, from: usize) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    if left_index_on() && !LEFT_INDEX.possible(at) {
        index_omitted();
        return false;
    }
    // Uncommitted `SEC_RESERVE` alias-pool pieces are committed first by
    // `xmem::touched` (with `PAGE_NOACCESS`), which then calls
    // `lazy_pool_committed` to land the GPU bytes before resuming the thread.
    if aliased::is_reserved_at(at) {
        return false;
    }
    // A fault at another view of a piece's pages is a fault at the piece (`aliased`).
    let Some(found) = found_at(at).or_else(|| aliased::translate(at).and_then(found_at)) else {
        return false;
    };
    land_found(found, write, By::Fault(from));
    true
}

/// The piece left on the card that title address `at` lies in: its first
/// address, its end and the copy.
fn found_at(at: usize) -> Option<(usize, usize, Arc<Shadow>)> {
    let all = LEFT.read().unwrap_or_else(|e| e.into_inner());
    all.range(..=at).next_back().filter(|(_, (end, _))| at < *end).map(|(&from, (end, shadow))| (from, *end, shadow.clone()))
}

/// Lands the piece left through views whose first address is `primary`, as a
/// fault at it does (`aliased::land_range`); `touch` is what the title
/// does that the handler does not see (a change of mapping, a write by the
/// kernel), counted with the faults.
fn land_primary(primary: usize, write: bool, by: By) {
    if let Some(found) = found_at(primary) {
        land_found(found, write, by);
    }
}

fn land_found(found: (usize, usize, Arc<Shadow>), write: bool, by: By) {
    let (from, end, shadow) = found;
    let start = shadow.span().0 as usize;
    // The thread that made the access stands for a fetch from the card, behind
    // all that was given to it: in the flight record, and counted a second.
    let _touched = crate::timeline::span("a touch lands what was left on the card");
    // In a fault's record this is its landing: at the hook's own landing or inside the opening of a block.
    let _landing = crate::watch::names::landing();
    crate::tally!("lazy.landed_at_a_touch");
    if aliased::is_primary(from) {
        STATS[ALIASED_FAULTS].fetch_add(1, Ordering::Relaxed);
    }
    if unread::on() && unread::unbacked(from, end) {
        // No page of it is committed: nothing is fetched and nobody can have read it. Not noted as a
        // touch, or a change of mapping would end the leaving of the piece for the life of the copy.
        crate::land::census::touch(&shadow, by, write, 0);
        land_taking(&shadow, Scope::Only(from - start, end - start));
    } else if only_read() {
        // Noted before the landing: a deferral meanwhile finds the piece read.
        let (lo, hi) = (from - start, end - start);
        let cells = (lo >> 16)..=((hi - 1) >> 16);
        shadow.lazy.read.lock().unwrap_or_else(|e| e.into_inner()).extend(cells.clone());
        crate::land::census::touch(&shadow, by, write, cells.count() as u64);
        land_taking(&shadow, Scope::Only(lo, hi));
    } else {
        crate::land::census::touch(&shadow, by, write, 0);
        land(&shadow);
    }
}

/// The kernel is about to write title memory `[from, to)` without coming to
/// the fault handler: what is left on the card there lands first, through its
/// views ([`aliased::land_range`]) or in private memory. The caller has listed
/// the write (`crate::watch::kernel_writing`), and [`defer`] looks at that
/// list after it has noted a piece: one of the two sees the other, so no
/// piece is left there again before the write ends.
#[track_caller]
pub(crate) fn land_for_kernel(from: usize, to: usize) {
    if !ANY.load(Ordering::SeqCst) {
        return;
    }
    aliased::land_range(from, to);
    // What is left there now is private memory. (Pieces do not overlap.)
    let private: Vec<usize> = {
        let all = LEFT.read().unwrap_or_else(|e| e.into_inner());
        all.range(..to).rev().take_while(|(_, (end, _))| *end > from).map(|(&at, _)| at).collect()
    };
    let by = By::Layer(Location::caller());
    for at in private {
        land_primary(at, true, by);
    }
}

/// Whether anything may be left on the card.
pub(crate) fn any() -> bool {
    ANY.load(Ordering::Acquire)
}

/// Whether title memory `[from, to)` holds a piece left on the card (the
/// write watch's guards keep off it: a guard sets a block's protection from
/// the first page's, and would make held pages readable).
pub(crate) fn overlaps(from: usize, to: usize) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let all = LEFT.read().unwrap_or_else(|e| e.into_inner());
    all.range(..to).next_back().is_some_and(|(_, (end, _))| *end > from) || aliased::overlaps(from, to)
}

/// Title memory `[at, end)` is let go: what was left on the card there is
/// nothing of the title's any more. What of a piece lies outside it is
/// landed (the title still has those pages, no-access until now).
#[track_caller]
pub(crate) fn forget(at: usize, end: usize) {
    if !ANY.load(Ordering::Acquire) {
        return;
    }
    // A piece left through views is not let go with one of them: the pages stay shown elsewhere.
    aliased::land_range(at, end);
    let mut copies: Vec<Arc<Shadow>> = Vec::new();
    {
        let all = LEFT.read().unwrap_or_else(|e| e.into_inner());
        for (_, (_, shadow)) in all.range(..end).filter(|(_, (to, _))| *to > at) {
            if !copies.iter().any(|c| Arc::ptr_eq(c, shadow)) {
                copies.push(shadow.clone());
            }
        }
    }
    for shadow in copies {
        crate::land::census::touch(&shadow, By::Layer(Location::caller()), true, 0);
        shadow.lazy.touched.store(true, Ordering::Release);
        land_taking(&shadow, Scope::Freed(at, end));
    }
}

/// Lands every piece of copy `shadow` left on the card: the card's bytes go
/// into the CPU's side and into title memory, which is accessible again.
fn land(shadow: &Arc<Shadow>) {
    shadow.lazy.touched.store(true, Ordering::Release);
    land_taking(shadow, Scope::All);
}

/// What [`land_taking`] lands.
#[derive(Clone, Copy)]
enum Scope {
    /// Every piece left.
    All,
    /// What lies outside `[from, to)` (title addresses), which is let go.
    Freed(usize, usize),
    /// What lies inside `[lo, hi)` (offsets in the copy), one piece the CPU touched.
    Only(usize, usize),
}

/// [`land`]; with `Scope::Freed` (title addresses), what lies there is let go
/// instead of landed; with `Scope::Only`, one piece alone lands. Runs on the thread that made the access (or freed the
/// memory), which may be any of the title's. One landing of a copy at a
/// time: another waits, then finds nothing left and its access goes on.
/// `runs` is not held across the fetch (which waits for the card): the
/// pieces stay in it, kept from going up, until their bytes are in.
fn land_taking(shadow: &Arc<Shadow>, scope: Scope) {
    let held = &shadow.lazy;
    let _one = held.landing.lock().unwrap_or_else(|e| e.into_inner());
    let started = std::time::Instant::now();
    let start = shadow.span().0 as usize;
    // Again, if a deferral that began before `touched` was set added more.
    loop {
        let all: Vec<(usize, usize)> = held.runs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if all.is_empty() {
            // Landed by another thread meanwhile, or not left after all.
            held.any.store(false, Ordering::Release);
            break;
        }
        let wanted: Vec<(usize, usize)> = match scope {
            Scope::All => all.clone(),
            Scope::Freed(from, to) => {
                let gone = vec![(from.saturating_sub(start), to.saturating_sub(start))];
                all.iter().flat_map(|&(a, b)| crate::shadow::outside(a, b, gone.clone())).collect()
            }
            Scope::Only(lo, hi) => all.iter().map(|&(a, b)| (a.max(lo), b.min(hi))).filter(|&(a, b)| a < b).collect(),
        };
        // What leaves the runs: all of them, but for one piece alone.
        let done = match scope {
            Scope::Only(..) => wanted.clone(),
            _ => all.clone(),
        };
        if done.is_empty() {
            // Landed by another thread meanwhile.
            break;
        }
        // From here on these are not left in memory nothing can read ([`unread`]).
        {
            let mut reserved = held.reserved.lock().unwrap_or_else(|e| e.into_inner());
            if !reserved.is_empty() {
                *reserved = reserved.iter().flat_map(|&(a, b)| crate::shadow::outside(a, b, done.clone())).collect();
            }
        }
        // Cut where a piece left through views ends (each is a region of view memory of its own,
        // which one protection call cannot span); what is not such a piece is as it was.
        let wanted: Vec<(usize, usize)> = if aliased::any() {
            let title: Vec<(usize, usize)> = wanted.iter().map(|&(lo, hi)| (start + lo, start + hi)).collect();
            aliased::split(&title).into_iter().map(|(a, b, _)| (a - start, b - start)).collect()
        } else {
            wanted
        };
        // What each lands as: pieces that were guarded go back to read-only after the bytes are in;
        // `PAGE_NOACCESS` marks uncommitted `SEC_RESERVE` alias-pool pieces (never `VirtualProtect`'d).
        let states: Vec<u32> = if aliased::any() {
            let title: Vec<(usize, usize)> = wanted.iter().map(|&(lo, hi)| (start + lo, start + hi)).collect();
            aliased::split(&title).into_iter().map(|(_, _, state)| state).collect()
        } else {
            Vec::new()
        };
        // Pre-compute committed sub-ranges for any `SEC_RESERVE` pool pieces
        // before `others_held` (which must not allocate or lock).
        let reserved_committed: Vec<Vec<(usize, usize)>> = wanted
            .iter()
            .enumerate()
            .map(|(i, &(lo, hi))| {
                if states.get(i) == Some(&PAGE_NOACCESS) {
                    committed_subranges(start + lo, hi - lo)
                } else {
                    Vec::new()
                }
            })
            .collect();
        let all_uncommitted_reserved = !wanted.is_empty()
            && states.len() == wanted.len()
            && states.iter().all(|&s| s == PAGE_NOACCESS)
            && reserved_committed.iter().all(Vec::is_empty);
        let (opened, bytes) = if all_uncommitted_reserved {
            (true, None)
        } else {
            let bytes = fetch_all(shadow, &wanted);
            let side = shadow.card_data().cast_mut();
            // The other views of what lands (none unless pieces are left through views), given back
            // their protection in the same suspension of the other threads.
            let view_ranges = aliased::views_in(&wanted.iter().map(|&(lo, hi)| (start + lo, start + hi)).collect::<Vec<_>>());
            let ok = match &bytes {
                Fetch::Owned(bytes) => {
                    // Preserve the original allocation and copy path when the
                    // switch is off (also used by the synthetic fault tests).
                    for (&(lo, hi), bytes) in wanted.iter().zip(bytes) {
                        // SAFETY: inside the CPU side's mapping, where nothing else
                        // writes what is left on the card (no refresh, no merge, no
                        // other landing: `landing` is held).
                        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), side.add(lo), hi - lo) };
                        crate::shadow::backing_audit::record(shadow, crate::shadow::backing_audit::Use::LazyWrite, hi - lo);
                    }
                    // Nothing allocates or locks while the others are held.
                    others_held(|| {
                        let mut opened = true;
                        for (i, (&(lo, hi), bytes)) in wanted.iter().zip(bytes).enumerate() {
                            let at = start + lo;
                            if states.get(i) == Some(&PAGE_NOACCESS) {
                                for &(c_at, c_len) in &reserved_committed[i] {
                                    if protect(c_at, c_len, PAGE_READWRITE).is_none() {
                                        opened = false;
                                        continue;
                                    }
                                    let off = c_at - at;
                                    // SAFETY: committed sub-range of title memory, read-write now; no other thread runs.
                                    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().add(off), c_at as *mut u8, c_len) };
                                }
                                continue;
                            }
                            if protect(at, hi - lo, PAGE_READWRITE).is_none() {
                                opened = false;
                                continue;
                            }
                            // SAFETY: title memory, read-write now; no other thread runs.
                            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, hi - lo) };
                            if let Some(&state) = states.get(i).filter(|&&state| state != PAGE_READWRITE) {
                                protect(at, hi - lo, state);
                            }
                        }
                        aliased::reopen(&view_ranges);
                        opened
                    })
                }
                Fetch::Mapped(bytes) => {
                    // Resolve all slices before either destination becomes visible.
                    // A range can cross the two buffers of the exact OOM remainder.
                    let mut offset = 0;
                    let parts: Vec<_> = wanted
                        .iter()
                        .map(|&(lo, hi)| {
                            let n = hi - lo;
                            let slices = bytes.slices(offset, n);
                            offset += n;
                            slices
                        })
                        .collect();
                    // The first copy touches every source byte with siblings
                    // running, before the same mapped bytes are used below.
                    // This is not a promise of permanent physical residency.
                    for (&(lo, hi), slices) in wanted.iter().zip(&parts) {
                        // SAFETY: same exclusive CPU-side range as above.
                        unsafe { copy_slices(side.add(lo), *slices) };
                        crate::shadow::backing_audit::record(shadow, crate::shadow::backing_audit::Use::LazyWrite, hi - lo);
                    }
                    others_held(|| {
                        let mut opened = true;
                        for (i, (&(lo, hi), slices)) in wanted.iter().zip(&parts).enumerate() {
                            let at = start + lo;
                            if states.get(i) == Some(&PAGE_NOACCESS) {
                                for &(c_at, c_len) in &reserved_committed[i] {
                                    if protect(c_at, c_len, PAGE_READWRITE).is_none() {
                                        opened = false;
                                        continue;
                                    }
                                    let off = c_at - at;
                                    // SAFETY: committed sub-range of title memory, read-write now; `side` holds the exact fetched bytes.
                                    unsafe { std::ptr::copy_nonoverlapping(side.add(lo + off), c_at as *mut u8, c_len) };
                                }
                                continue;
                            }
                            if protect(at, hi - lo, PAGE_READWRITE).is_none() {
                                opened = false;
                                continue;
                            }
                            // SAFETY: title memory, read-write now; no other thread runs.
                            unsafe { copy_slices(at as *mut u8, *slices) };
                            if let Some(&state) = states.get(i).filter(|&&state| state != PAGE_READWRITE) {
                                protect(at, hi - lo, state);
                            }
                        }
                        aliased::reopen(&view_ranges);
                        opened
                    })
                }
            };
            (ok, Some(bytes))
        };
        if !opened {
            crate::host::fail(format_args!(
                "title memory {start:#x}+{:#x} left on the card (VICTORY_LAZY_LANDING) could not be made accessible again",
                shadow.span().1
            ));
        }
        // No store of the title's told renderer port 2 of these bytes.
        for &(lo, hi) in &wanted {
            crate::port_descriptors::landed(start + lo, hi - lo);
        }
        {
            let mut left = LEFT.write().unwrap_or_else(|e| e.into_inner());
            for &(lo, hi) in &done {
                let keys: Vec<usize> = left.range(start + lo..start + hi).map(|(k, _)| *k).collect();
                for k in keys {
                    remove_left(&mut left, k);
                }
                // (After the views were made readable above, before another fault can look for them.)
                aliased::forget_primaries(start + lo, start + hi);
            }
        }
        {
            let mut runs = held.runs.lock().unwrap_or_else(|e| e.into_inner());
            let rest = runs.iter().flat_map(|&(a, b)| crate::shadow::outside(a, b, done.clone())).collect::<Vec<_>>();
            *runs = rest;
            held.any.store(!runs.is_empty(), Ordering::Release);
        }
        // Both destinations now hold the snapshot and the lazy debt has
        // been cleared. No driver call or cache lock is made while siblings
        // are suspended. Cache return must not wait on another GPU fetch.
        if let Some(bytes) = bytes
            && matches!(&bytes, Fetch::Mapped(_))
        {
            bytes.recycle();
        }
        // What went up for the compare is not touched: the next compare of
        // a landed piece finds it changed once more and fetches it, one
        // fetch a landing, as a piece the title wrote does.
        let landed: usize = wanted.iter().map(|r| r.1 - r.0).sum();
        let before: usize = done.iter().map(|r| r.1 - r.0).sum();
        STATS[LANDED].fetch_add(landed as u64, Ordering::Relaxed);
        STATS[FAULTS].fetch_add(1, Ordering::Relaxed);
        STATS[HELD].fetch_sub(before as u64, Ordering::Relaxed);
        if matches!(scope, Scope::Only(..)) {
            break;
        }
    }
    STATS[LANDING_US].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    /// For tests: what the card's side holds, for a landing on this thread.
    static CARD: std::cell::RefCell<Option<Vec<u8>>> = const { std::cell::RefCell::new(None) };
}

/// `VICTORY_LAZY_MAPPED_FETCH=1` (off, read once): keep the completed GPU
/// readback mapped until both destination copies are done, eliminating the
/// full-size private payload. The deferral and fence rules are unchanged.
fn mapped_fetch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAZY_MAPPED_FETCH").is_some_and(|v| v == "1"))
}

enum Fetch {
    Owned(Vec<Vec<u8>>),
    Mapped(crate::inplace::MappedFetch),
}

impl Fetch {
    fn recycle(self) {
        if let Self::Mapped(bytes) = self
            && let Some(cached) = bytes.recycle()
        {
            // Another fault may be fetching from the GPU now. Never wait
            // for its fence merely to return an optional idle buffer.
            let mut rig = match RIG.try_lock() {
                Ok(rig) => rig,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return,
            };
            if let Some(Own(rig)) = rig.as_mut() {
                rig.recycle_fetch(cached);
            }
        }
    }
}

/// Copy already validated slices with no locks or allocations.
/// # Safety
/// `into` is writable for the sum of both lengths and does not overlap them.
unsafe fn copy_slices(into: *mut u8, slices: [&[u8]; 2]) {
    let mut at = 0;
    for bytes in slices {
        if !bytes.is_empty() {
            // SAFETY: the caller's; each part is inside the destination.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), into.add(at), bytes.len()) };
            at += bytes.len();
        }
    }
}

/// The queue's objects, used by one fetch at a time. A mapped snapshot owns
/// its completed buffers independently; no rig lock spans the suspension.
struct Own(crate::inplace::Rig);
// SAFETY: the rig's event handle and interfaces are used under the lock
// alone, by whichever thread holds it.
unsafe impl Send for Own {}
static RIG: Mutex<Option<Own>> = Mutex::new(None);

/// What the card's side of `shadow` holds at each of `ranges` (offsets
/// `[lo, hi)`), in one list and one wait, with a queue of our own (the host's
/// may be waiting for the title). The queue waits on the GPU for the host
/// queue's last signal, so what the flights submitted so far wrote is in it;
/// what the title recorded and not yet submitted is not. No barrier of ours:
/// the buffer is read in the state the host queue left it in.
fn fetch_all(shadow: &Shadow, ranges: &[(usize, usize)]) -> Fetch {
    if ranges.is_empty() {
        return Fetch::Owned(Vec::new());
    }
    #[cfg(test)]
    if CARD.with_borrow(|c| c.is_some()) {
        return Fetch::Owned(ranges.iter().map(|&(lo, hi)| CARD.with_borrow(|c| c.as_ref().map(|c| c[lo..hi].to_vec()).unwrap_or_default())).collect());
    }
    let mut rig = RIG.lock().unwrap_or_else(|e| e.into_inner());
    if rig.is_none() {
        let Some(host) = crate::host::host() else {
            crate::host::fail(format_args!("no host device to land what was left on the card (VICTORY_LAZY_LANDING)"));
        };
        match crate::inplace::Rig::new(&host.device) {
            Ok(made) => *rig = Some(Own(made)),
            Err(e) => crate::host::fail(format_args!("no queue to land what was left on the card ({e}, VICTORY_LAZY_LANDING)")),
        }
    }
    let Some(Own(rig)) = rig.as_mut() else {
        unreachable!("made above");
    };
    let after = crate::host::signalled();
    let asked: Vec<(u64, usize)> = ranges.iter().map(|&(lo, hi)| (lo as u64, hi - lo)).collect();
    let after = after.as_ref().map(|(f, v)| (f, *v));
    let fetched = if mapped_fetch() {
        rig.fetch_many_mapped(&shadow.buffer, &asked, after).map(Fetch::Mapped)
    } else {
        rig.fetch_many(&shadow.buffer, &asked, after).map(Fetch::Owned)
    };
    match fetched {
        Ok(bytes) => bytes,
        Err(e) => crate::host::fail(format_args!(
            "what was left on the card at {:#x} could not be fetched ({e}, VICTORY_LAZY_LANDING); {} ranges, {} bytes requested",
            shadow.span().0 as usize,
            asked.len(),
            asked.iter().fold(0usize, |total, &(_, size)| total.saturating_add(size))
        )),
    }
}

/// Whether the copy's title memory is private memory, read-write and one
/// region; asked once.
fn private(shadow: &Shadow) -> bool {
    const YES: u8 = 1;
    const NO: u8 = 2;
    match shadow.lazy.private.load(Ordering::Acquire) {
        YES => true,
        NO => false,
        _ => {
            let (start, len) = shadow.span();
            let yes = crate::inplace::private_whole(start as usize, len as usize);
            shadow.lazy.private.store(if yes { YES } else { NO }, Ordering::Release);
            yes
        }
    }
}

/// Committed sub-ranges `(addr, len)` inside `[at, at + len)` via `VirtualQuery`.
fn committed_subranges(at: usize, len: usize) -> Vec<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let end = at.saturating_add(len);
    let mut out = Vec::new();
    let mut cur = at;
    while cur < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: queries the process's own address space.
        if unsafe { VirtualQuery(cur as *const _, &mut info, size_of_val(&info)) } == 0 || info.RegionSize == 0 {
            break;
        }
        let reg_end = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if reg_end <= cur {
            break;
        }
        if info.State == MEM_COMMIT {
            out.push((cur, reg_end - cur));
        }
        cur = reg_end;
    }
    out
}

/// Sets the protection of the pages of `[at, at + n)`; what the first had
/// before, if it could.
fn protect(at: usize, n: usize, to: PAGE_PROTECTION_FLAGS) -> Option<PAGE_PROTECTION_FLAGS> {
    let mut was = 0;
    // SAFETY: pages of title memory; the caller says which.
    (unsafe { VirtualProtect(at as *const _, n, to, &mut was) } != 0).then_some(was)
}

/// Runs `f` with every other thread of the process suspended, one such run
/// at a time and none while another thread of ours holds one suspended
/// ([`crate::freeze::SUSPENDING`]). `f` must not allocate or take a lock: a
/// suspended thread may hold it.
///
/// A suspension is a request: one that is running on a processor is waited
/// for until it has taken hold (its context is asked for). A thread that
/// waits, or is ready and has no processor, is not: the kernel stops it
/// before it runs an instruction of its own again. Waited for like the
/// others, a thread that stood in a read of the disk (or a long kernel call)
/// held the whole process for as long: frames of 1.1 to 8.7 s, several in
/// the minute after a load, with nothing running and nothing read
/// (hf2-1130-1731, hf3-1130-1736).
fn others_held<R>(f: impl FnOnce() -> R) -> R {
    // A test runs beside others in one process: suspending them would
    // disturb their timing and what they hold. A test's own threads are not
    // reading what it lands.
    #[cfg(test)]
    if true {
        return f();
    }
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThreadId, GetThreadId, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION,
        THREAD_SUSPEND_RESUME,
    };
    type Handle = *mut core::ffi::c_void;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtGetNextThread(process: Handle, after: Handle, access: u32, attributes: u32, flags: u32, next: *mut Handle) -> i32;
    }
    /// `GetThreadContext` wants a 16-byte aligned context.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    /// Whether the thread is on a processor, or cannot be asked.
    fn runs(thread: Handle) -> bool {
        crate::freeze::scheduled(thread).is_none_or(|(state, _)| state == 2)
    }
    let _one = crate::freeze::SUSPENDING.lock().unwrap_or_else(|e| e.into_inner());
    let _phase = crate::freeze::enter("a landing on demand: every other thread held");
    let mut threads: Vec<Handle> = Vec::with_capacity(512);
    // SAFETY: handles of threads of this process, each closed below; the one before is open while
    // the next is asked for.
    unsafe {
        let me = GetCurrentThreadId();
        let mut own = std::ptr::null_mut();
        let mut at: Handle = std::ptr::null_mut();
        loop {
            let mut next: Handle = std::ptr::null_mut();
            let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
            if NtGetNextThread(GetCurrentProcess(), at, access, 0, 0, &mut next) < 0 {
                break;
            }
            at = next;
            if GetThreadId(next) == me {
                own = next;
            } else {
                threads.push(next);
            }
        }
        if !own.is_null() {
            CloseHandle(own);
        }
    }
    // SAFETY: threads of this process; each suspended one is resumed.
    unsafe {
        let mut held = 0;
        for i in 0..threads.len() {
            if SuspendThread(threads[i]) == u32::MAX {
                continue;
            }
            threads.swap(held, i);
            held += 1;
        }
        for &thread in &threads[..held] {
            if runs(thread) {
                let mut context = Aligned(std::mem::zeroed());
                context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                GetThreadContext(thread, &mut context.0);
            }
        }
        let out = f();
        for &thread in &threads[..held] {
            ResumeThread(thread);
        }
        for &thread in &threads {
            CloseHandle(thread);
        }
        out
    }
}

/// The diagnostics line: per frame what stayed on the card, what was landed
/// on demand and in how many faults; bytes left out of what went up (none
/// expected: what is left there is never put into the CPU's side); bytes on
/// the card now.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    crate::land::census::line(frames);
    if !on() || frames <= 0.0 {
        return;
    }
    unread::line(frames);
    let per = |i: usize| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames;
    let (deferred, landed, faults, cut, placed, landing) = (per(DEFERRED), per(LANDED), per(FAULTS), per(CUT), per(PLACED), per(LANDING_US));
    let (a_pieces, a_bytes, a_faults, demoted) = (per(ALIASED_PIECES), per(ALIASED_BYTES), per(ALIASED_FAULTS), per(DEMOTED));
    tracing::info!(
        "left on the card per frame (VICTORY_LAZY_LANDING): {:.2} MB not fetched, {:.2} MB landed on demand in {faults:.2} faults, {:.3} MB kept from going up, {:.2} MB fetched for copies placed over them; {:.3} ms landing; {:.1} MB left there now",
        deferred / 1e6,
        landed / 1e6,
        cut / 1e6,
        placed / 1e6,
        landing / 1e3,
        STATS[HELD].load(Ordering::Relaxed) as f64 / 1e6
    );
    if a_pieces + a_bytes + a_faults + demoted > 0.0 || aliased::any() {
        tracing::info!(
            "left on the card through aliased views per frame (VICTORY_LAZY_LANDING_ALIASED): {a_pieces:.1} pieces, {:.2} MB, {a_faults:.3} landings by a fault or a change of mapping, {demoted:.2} pieces fetched as before after a touch",
            a_bytes / 1e6
        );
    }
}

#[cfg(test)]
mod tests;
