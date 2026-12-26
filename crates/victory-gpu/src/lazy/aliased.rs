//! Pieces left on the card whose pages the title shows at more than one
//! address (`VICTORY_LAZY_LANDING_ALIASED`, off by default).
//!
//! `crate::lazy` leaves a piece on the card by making its title memory
//! no-access: any access of the CPU faults, lands the piece and goes on. That
//! needs the piece's pages to be one view only, private memory. The title's
//! page pool and its big heaps are physical pages (sections) that the runtime
//! shows at several addresses (`crate::inplace::Views`), and a fault on one
//! view says nothing of a read through another: they stayed eager, and
//! brought back some 22 MB a frame that no CPU reader looked at.
//!
//! What is added here, and nothing else:
//!
//! - A piece (the copy's own address range, the "primary") is eligible when
//!   every 64 KiB page of it is shown by the runtime's books, in at most
//!   `crate::watch::MANY_VIEWS` views (the same enumeration that
//!   `crate::watch::cover` uses to write-protect all views of a page:
//!   `crate::inplace::pages_of`), every view is committed, read-write view
//!   memory in one region, all of its blocks in every view guarded or all open,
//!   none is a view kept in the runtime's books alone, and no kernel write is
//!   under way over any of them.
//! - A block of view memory is mostly guarded (`crate::watch`): read-only by
//!   our hand, clean, so that a title write to it is a fault we see. A piece is
//!   left on the card in either state, all its blocks in every view alike: open
//!   (read-write) or guarded (read-only, the guards' bits untouched). What the
//!   landing gives back is the state it found: the bytes go in with the pages
//!   read-write for an instant (every other thread is held), then read-only
//!   again where they were guarded, which is what a landing beside the guards
//!   leaves (`crate::land`), and the journal was told of the write when the
//!   piece was left ([`crate::watch::landed_beside`]).
//! - Then every view of those bytes is made no-access, the primary and each
//!   alias, and the alias ranges are noted here ([`Registry::views`]), each
//!   with the primary address it shows. A fault at an alias is translated to
//!   the primary ([`translate`]) and then is the same as a fault there: the
//!   piece lands (title memory and the CPU's side take the card's bytes) and
//!   all its views are readable again, in the same suspension of the other
//!   threads that the private path uses.
//! - What the CPU does not see as a fault lands the piece before it goes on
//!   ([`land_range`]): the runtime's changes of mapping over any view of the
//!   pages, a view mapped later over them, a kernel write over them
//!   (`crate::watch::kernel_writing`), DirectStorage's writes of page
//!   destinations through the section's own window ([`pages_writing`]), the
//!   landing of another piece that goes in through our own view of the
//!   section (`crate::land`), and title memory freed.
//!
//! Whatever was said for the private path holds unchanged: a copy touched is
//! not left again (or, with `VICTORY_LAND_ONLY_READ`, the 64 KiB cell
//! touched); the refresh leaves the piece alone and nothing of it goes up
//! (`crate::lazy::held_in`, `cut`); the guards keep off it (`overlaps`). With
//! the switch off nothing here runs: [`ANY`] stays false and every hook
//! returns at once.
//!
//! The shortcut `crate::lazy` names stays: a kernel-mode read of such memory
//! (a file write, a driver's copy) fails where a fault would land it. The
//! runtime's own calls that read title memory are all ours (no file write of
//! title buffers is made), and the vectored handler sees every user-mode
//! access, the driver's included; kernel-mode ones are not seen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_MAPPED, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE,
    VirtualQuery,
};

use crate::shadow::Shadow;

/// The runtime's page of view memory, and the guards' block.
const BLOCK: usize = 64 << 10;
const KERNEL_PAGE: usize = 4096;

/// Whether new pieces over aliased pages are left on the card
/// (`VICTORY_LAZY_LANDING_ALIASED`; off unless set and not `0`, read once, or
/// live with `VICTORY_AB`). Switched off while the title runs, nothing new is
/// left; what is there stays until something touches it, and every hook below
/// goes on landing it.
pub(super) fn on() -> bool {
    #[cfg(test)]
    if super::tests::ALIASED.get() {
        return true;
    }
    crate::toggled_off!("VICTORY_LAZY_LANDING_ALIASED")
}

/// Whether uncommitted `SEC_RESERVE` alias-pool pieces may stay on the card
/// (`VICTORY_LAZY_POOL_RESERVED=1`; off by default, read once, requires
/// `VICTORY_LAZY_LANDING_ALIASED=1`). Those views are already hardware
/// `MEM_RESERVE` (inaccessible to CPU without faulting into `xmem`'s pool
/// handler), so leaving them on the card requires no `VirtualProtect` and
/// avoids fetching and faulting on uncommitted pool pages every frame.
pub(crate) fn pool_reserved_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAZY_POOL_RESERVED").is_some_and(|v| v == "1"))
}

/// Whether a piece has ever been left through views: set before the first is,
/// and not cleared (a cheap first look for the hooks; the registry is what
/// decides).
pub(crate) static ANY: AtomicBool = AtomicBool::new(false);

/// Pieces left on the card through aliased views, by the primary's address,
/// and the alias ranges that show them.
#[derive(Default)]
struct Registry {
    /// The primary's first address to its end, whether its blocks are
    /// guarded (read-only by our hand) rather than open, and whether it is
    /// an uncommitted `SEC_RESERVE` alias-pool piece (no `VirtualProtect`).
    primaries: BTreeMap<usize, (usize, bool, bool)>,
    /// An alias range's first address to its end and the primary address of
    /// its first byte.
    views: BTreeMap<usize, (usize, usize)>,
    /// Each of `views` as (that primary address, its own first address): a
    /// landing finds a piece's views without looking at all of them, of which
    /// the card-only pool has thousands.
    by_primary: BTreeSet<(usize, usize)>,
}

static REGISTRY: RwLock<Registry> =
    RwLock::new(Registry { primaries: BTreeMap::new(), views: BTreeMap::new(), by_primary: BTreeSet::new() });

fn registry() -> std::sync::RwLockReadGuard<'static, Registry> {
    REGISTRY.read().unwrap_or_else(|e| e.into_inner())
}

impl Plan {
    /// Whether the piece's blocks are guarded.
    pub(super) fn guarded(&self) -> bool {
        self.guarded
    }

    /// Whether it lies in uncommitted pool memory.
    pub(super) fn reserved(&self) -> bool {
        self.reserved
    }
}

/// Where a piece's other views are: `(first, end, primary address of first)`,
/// in address order.
pub(super) struct Plan {
    views: Vec<(usize, usize, usize)>,
    /// All its blocks, in every view, are guarded (read-only, clean); else all are open.
    guarded: bool,
    /// Uncommitted `SEC_RESERVE` alias-pool piece: every view is `MEM_RESERVE`.
    reserved: bool,
    /// [`crate::watch::changes`] before any of it was looked at.
    since: u64,
}

/// Whether `[at, at + n)` is one region of uncommitted `SEC_RESERVE` view memory.
pub(super) fn reserved_view_region(at: usize, n: usize) -> bool {
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let got = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    got != 0
        && info.State == MEM_RESERVE
        && info.Type == MEM_MAPPED
        && (info.BaseAddress as usize).saturating_add(info.RegionSize) >= at.saturating_add(n)
}

fn apart(a: (usize, usize), b: (usize, usize)) -> bool {
    a.1 <= b.0 || b.1 <= a.0
}

/// Whether piece `[at, at + n)` can be left on the card through all its views,
/// and where they are. Reads the runtime's books and Windows' state of each
/// view; changes nothing.
pub(super) fn plan(at: usize, n: usize, regions: &mut super::Regions) -> Option<Plan> {
    let end = at.checked_add(n)?;
    if n == 0 || !at.is_multiple_of(KERNEL_PAGE) || !end.is_multiple_of(KERNEL_PAGE) {
        return None;
    }
    let since = crate::watch::changes();
    // All blocks of the piece in every view are guarded, or none is.
    let guarded = crate::watch::guard_state(at, end)?;
    let state = if guarded { PAGE_READONLY } else { PAGE_READWRITE };
    // Committed view memory: a section's view, not private memory.
    let reserved = if regions.whole(at, n, MEM_COMMIT, MEM_MAPPED, Some(state)) {
        false
    } else if pool_reserved_on() && !guarded && reserved_view_region(at, n) && crate::inplace::is_pool_reserve(at, n) {
        true
    } else {
        return None;
    };
    let mut views: Vec<(usize, usize, usize)> = Vec::new();
    let mut block = at & !(BLOCK - 1);
    while block < end {
        // The same enumeration the guards cover a page's views with.
        let shown = crate::inplace::pages_of(block);
        if shown.is_empty() || shown.len() > crate::watch::MANY_VIEWS || !shown.contains(&block) {
            return None;
        }
        let (lo, hi) = (at.max(block), end.min(block + BLOCK));
        for &other in shown.iter().filter(|&&other| other != block) {
            let (from, to) = (other + (lo - block), other + (hi - block));
            let ok_region = if reserved {
                reserved_view_region(from, to - from)
            } else {
                regions.whole(from, to - from, MEM_COMMIT, MEM_MAPPED, Some(state))
            };
            // A view that is part of the piece itself, or of another view of it: not one range each.
            if !apart((from, to), (at, end))
                || views.iter().any(|&(a, b, _)| !apart((from, to), (a, b)))
                || crate::watch::guard_state(from, to) != Some(guarded)
                || !ok_region
            {
                return None;
            }
            views.push((from, to, lo));
        }
        block += BLOCK;
    }
    views.sort_unstable();
    // Views the runtime keeps in its books alone have no mapping to protect, and are read from the pages.
    let soft = |from: usize, to: usize| !crate::watch::soft_runs(from, to - from).is_empty();
    if soft(at, end) || views.iter().any(|&(a, b, _)| soft(a, b)) {
        return None;
    }
    Some(Plan { views, guarded, reserved, since })
}

/// Notes piece `[from, to)` and its views, under the registry of pieces
/// (`all`, held for write by the caller: always taken before this lock).
/// False if any of it lies where another piece, or one of its views, is: that
/// memory is no-access already.
pub(super) fn register(all: &BTreeMap<usize, (usize, Arc<Shadow>)>, from: usize, to: usize, plan: &Plan) -> bool {
    let in_pieces = |a: usize, b: usize| all.range(..b).next_back().is_some_and(|(_, (end, _))| *end > a);
    let mut reg = REGISTRY.write().unwrap_or_else(|e| e.into_inner());
    let taken = |reg: &Registry, a: usize, b: usize| {
        in_pieces(a, b)
            || reg.primaries.range(..b).next_back().is_some_and(|(_, (end, _, _))| *end > a)
            || reg.views.range(..b).next_back().is_some_and(|(_, (end, _))| *end > a)
    };
    if taken(&reg, from, to) {
        return false;
    }
    if plan.views.iter().any(|&(a, b, _)| taken(&reg, a, b)) {
        return false;
    }
    reg.primaries.insert(from, (to, plan.guarded, plan.reserved));
    for &(a, b, primary) in &plan.views {
        reg.views.insert(a, (b, primary));
        reg.by_primary.insert((primary, a));
        if super::left_index_on() {
            super::LEFT_INDEX.change(a, b, true);
        }
    }
    // Before any protection changes.
    ANY.store(true, Ordering::SeqCst);
    true
}

/// Primaries in `[from, to)` leave the registry, with their views.
pub(super) fn forget_primaries(from: usize, to: usize) {
    let mut reg = REGISTRY.write().unwrap_or_else(|e| e.into_inner());
    let gone: Vec<(usize, usize)> = reg.primaries.range(from..to).map(|(&a, &(b, _, _))| (a, b)).collect();
    for (a, b) in gone {
        reg.primaries.remove(&a);
        let views: Vec<(usize, usize)> = reg.by_primary.range((a, 0)..(b, 0)).copied().collect();
        for key @ (_, v) in views {
            reg.by_primary.remove(&key);
            if let Some((end, _)) = reg.views.remove(&v)
                && super::left_index_on()
            {
                super::LEFT_INDEX.change(v, end, false);
            }
        }
    }
}

/// Whether `at` is the first address of a piece left through views.
pub(super) fn is_primary(at: usize) -> bool {
    ANY.load(Ordering::Acquire) && registry().primaries.contains_key(&at)
}

/// The primary address that alias address `at` shows, if `at` lies in a view
/// of a piece left on the card.
pub(super) fn translate(at: usize) -> Option<usize> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    let reg = registry();
    reg.views.range(..=at).next_back().filter(|(_, (end, _))| at < *end).map(|(&from, (_, primary))| primary + (at - from))
}

/// Whether `[from, to)` overlaps a view of a piece left on the card (the
/// primaries are in `crate::lazy::LEFT`).
pub(super) fn overlaps(from: usize, to: usize) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    registry().views.range(..to).next_back().is_some_and(|(_, (end, _))| *end > from)
}

/// Whether `at` lies inside a `reserved` (`SEC_RESERVE` alias-pool) piece,
/// either as primary or as an alias view.
pub fn is_reserved_at(at: usize) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let reg = registry();
    if let Some((_, &(end, _, reserved))) = reg.primaries.range(..=at).next_back()
        && at < end
    {
        return reserved;
    }
    if let Some((&from, &(end, primary))) = reg.views.range(..=at).next_back()
        && at < end
    {
        let p = primary + (at - from);
        return reg.primaries.range(..=p).next_back().is_some_and(|(_, &(pend, _, reserved))| p < pend && reserved);
    }
    false
}

/// The protection a piece's pages go back to when it lands: `PAGE_NOACCESS`
/// sentinel for uncommitted `SEC_RESERVE` pool pieces (never `VirtualProtect`'d),
/// `PAGE_READONLY` where they were guarded, else `PAGE_READWRITE`.
fn state_of(reg: &Registry, primary: usize) -> PAGE_PROTECTION_FLAGS {
    match reg.primaries.range(..=primary).next_back() {
        Some((_, &(end, _, true))) if primary < end => PAGE_NOACCESS,
        Some((_, &(end, true, false))) if primary < end => PAGE_READONLY,
        _ => PAGE_READWRITE,
    }
}

/// `ranges` (title addresses of what lands, runs of pieces) cut where one
/// piece through views ends and the next begins, each with the protection it
/// goes back to: the pieces are separate regions of view memory, which one
/// protection call cannot span.
pub(super) fn split(ranges: &[(usize, usize)]) -> Vec<(usize, usize, PAGE_PROTECTION_FLAGS)> {
    if !ANY.load(Ordering::Acquire) {
        return ranges.iter().map(|&(a, b)| (a, b, PAGE_READWRITE)).collect();
    }
    let reg = registry();
    let mut out = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges {
        let mut at = from;
        while at < to {
            // The piece `at` lies in, or the next one's start.
            let piece = reg.primaries.range(..=at).next_back().filter(|(_, (end, _, _))| *end > at).map(|(&a, &(b, g, r))| (a, b, g, r));
            let (end, state) = match piece {
                Some((_, b, _, true)) => (b.min(to), PAGE_NOACCESS),
                Some((_, b, g, false)) => (b.min(to), if g { PAGE_READONLY } else { PAGE_READWRITE }),
                None => (reg.primaries.range(at + 1..to).next().map_or(to, |(&a, _)| a), PAGE_READWRITE),
            };
            out.push((at, end, state));
            at = end;
        }
    }
    out
}

/// The views of the pieces that lie in `ranges` (title addresses), as
/// `(address, bytes, protection it goes back to)`.
pub(super) fn views_in(ranges: &[(usize, usize)]) -> Vec<(usize, usize, PAGE_PROTECTION_FLAGS)> {
    if !ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let reg = registry();
    let mut out = Vec::new();
    for &(from, to) in ranges {
        out.extend(
            reg.by_primary
                .range((from, 0)..(to, 0))
                .filter_map(|&(primary, a)| reg.views.get(&a).map(|&(b, _)| (a, b - a, state_of(&reg, primary)))),
        );
    }
    out
}

/// The first addresses of the pieces left through views that `[from, to)`
/// touches, as a primary or in one of its views.
fn touched(from: usize, to: usize) -> Vec<usize> {
    if !ANY.load(Ordering::Acquire) || from >= to {
        return Vec::new();
    }
    let reg = registry();
    let mut out: Vec<usize> = Vec::new();
    let first = reg.primaries.range(..=from).next_back().filter(|(_, (end, _, _))| *end > from).map(|(&a, _)| a);
    out.extend(first.into_iter().chain(reg.primaries.range(from.saturating_add(1)..to).map(|(&a, _)| a)));
    let first = reg.views.range(..=from).next_back().filter(|(_, (end, _))| *end > from).map(|(&a, _)| a);
    let views = first.into_iter().chain(reg.views.range(from.saturating_add(1)..to).map(|(&a, _)| a));
    for a in views {
        let (end, primary) = reg.views[&a];
        // The piece whose primary range holds the alias's first byte.
        let at = primary + (from.max(a) - a).min(end - a - 1);
        if let Some((&p, _)) = reg.primaries.range(..=at).next_back().filter(|(_, (e, _, _))| *e > at) {
            out.push(p);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Lands, before anything else goes on, every piece left through views that
/// `[from, to)` touches, as a primary or in one of its views. For what the
/// handler cannot see: a change of mapping, a view mapped, a kernel or
/// section-window write, a merge that goes in through our own view. Does the
/// work of a fault at the piece (a copy touched is not left again).
#[track_caller]
pub fn land_range(from: usize, to: usize) {
    let by = crate::land::census::By::Layer(std::panic::Location::caller());
    for primary in touched(from, to) {
        super::land_primary(primary, true, by);
    }
}

/// Whether any piece is left through views.
pub(crate) fn any() -> bool {
    ANY.load(Ordering::Acquire)
}

/// Protection of `[at, at + n)` to `to`; what the first page had.
pub(super) fn protect(at: usize, n: usize, to: PAGE_PROTECTION_FLAGS) -> Option<PAGE_PROTECTION_FLAGS> {
    super::protect(at, n, to)
}

/// Makes piece `[at, at + n)` and its views no-access, if the bytes at `at`
/// are still those of the CPU's side `side` and nothing writes them. Called
/// with the copy's locks held and the piece noted in the registries
/// (`crate::lazy::defer`). Every view is made read-only first, then compared,
/// then no-access; any failure puts all back as they were.
pub(super) fn hold(at: usize, n: usize, side: *const u8, plan: &Plan) -> bool {
    let mut all: Vec<(usize, usize)> = Vec::with_capacity(1 + plan.views.len());
    all.push((at, n));
    all.extend(plan.views.iter().map(|&(a, b, _)| (a, b - a)));
    // The piece is noted: what opens a guard, arms one or changes a mapping from here on finds it
    // and lands it first (or keeps off). What did so since `plan` looked, or does now, is seen
    // here, and the piece is not left: its pages would go back, when it lands, to a protection
    // the guards' book no longer says. A page put back read-only with no guard is an access
    // violation at the title's next write (run am-6); one put back read-write under a guard is a
    // write no copy hears of.
    std::sync::atomic::fence(Ordering::SeqCst);
    // (A kernel write listed before the piece was noted does not look for it, and taking a view's
    // write access away under it would make it fail: `crate::lazy::land_for_kernel`.)
    if !plan.since.is_multiple_of(2)
        || all.iter().any(|&(a, len)| crate::watch::kernel_busy(a, a + len))
        || crate::watch::changes() != plan.since
        || all.iter().any(|&(a, len)| crate::watch::opening(a, a + len) || crate::watch::guard_state(a, a + len) != Some(plan.guarded))
    {
        return false;
    }
    if plan.reserved {
        // Every view is already uncommitted `MEM_RESERVE` (hardware-inaccessible
        // to the CPU until `xmem::touched` commits it and calls
        // `lazy_pool_committed`). Re-verify after registration so a concurrent
        // commit or kernel write falls back cleanly without any `VirtualProtect`.
        let busy = all.iter().any(|&(a, len)| crate::watch::kernel_busy(a, a + len));
        return !busy && all.iter().all(|&(a, len)| reserved_view_region(a, len));
    }
    let restore = if plan.guarded { PAGE_READONLY } else { PAGE_READWRITE };
    // Only views whose protection we actually changed from PAGE_READWRITE -> PAGE_READONLY.
    // When `plan.guarded`, the views were already PAGE_READONLY: restoring PAGE_READONLY on
    // abort would clobber a concurrent `watch::unguard` that already removed the block from
    // `g.protected` and set PAGE_READWRITE, leaving the page permanently read-only.
    let mut changed_ro: Vec<(usize, usize)> = Vec::with_capacity(all.len());
    let undo_ro = |changed: &[(usize, usize)]| {
        for &(a, len) in changed {
            protect(a, len, PAGE_READWRITE);
        }
    };
    for &(a, len) in &all {
        match protect(a, len, PAGE_READONLY) {
            Some(was) if was == restore => {
                if !plan.guarded {
                    changed_ro.push((a, len));
                }
            }
            Some(was) => {
                // Not ours to change (guarded or unguarded meanwhile): as it was.
                protect(a, len, was);
                undo_ro(&changed_ro);
                return false;
            }
            None => {
                undo_ro(&changed_ro);
                return false;
            }
        }
    }
    // SAFETY: `n` readable bytes of title memory (read-only now, in every
    // view) and of the CPU side's mapping, which nothing writes while its
    // lock is held.
    let same = !unsafe { crate::safecopy::differ(at as *const u8, side, n) };
    // A kernel or section-window write listed before this look would be in
    // bytes already compared; one listed after it lands the piece first (it
    // waits for the copy's runs, which the caller holds): Dekker with
    // `crate::watch::kernel_writing` and [`pages_writing`].
    let busy = |ranges: &[(usize, usize)]| ranges.iter().any(|&(a, len)| crate::watch::kernel_busy(a, a + len));
    if !same || busy(&all) {
        undo_ro(&changed_ro);
        return false;
    }
    let mut noaccess: Vec<(usize, usize)> = Vec::with_capacity(all.len());
    let undo_na = |noaccess: &[(usize, usize)], changed_ro: &[(usize, usize)]| {
        for &(a, len) in noaccess {
            let state = if plan.guarded && crate::watch::guard_state(a, a + len) == Some(true) {
                PAGE_READONLY
            } else {
                PAGE_READWRITE
            };
            protect(a, len, state);
        }
        // Any remaining views that were made PAGE_READONLY (when !plan.guarded) but not yet PAGE_NOACCESS.
        for &(a, len) in changed_ro {
            if !noaccess.contains(&(a, len)) {
                protect(a, len, PAGE_READWRITE);
            }
        }
    };
    for &(a, len) in &all {
        match protect(a, len, PAGE_NOACCESS) {
            Some(was) if was == PAGE_READONLY => noaccess.push((a, len)),
            Some(was) => {
                // A concurrent unguard opened this view between the two loops: restore it and abort.
                protect(a, len, was);
                undo_na(&noaccess, &changed_ro);
                return false;
            }
            None => {
                undo_na(&noaccess, &changed_ro);
                return false;
            }
        }
    }
    if busy(&all) {
        undo_na(&noaccess, &changed_ro);
        return false;
    }
    true
}

/// Gives the views `views` the protection they had (inside the landing's
/// suspension of the other threads: nothing allocates or locks here). A view
/// that is gone is nothing to open.
pub(super) fn reopen(views: &[(usize, usize, PAGE_PROTECTION_FLAGS)]) {
    for &(a, n, state) in views {
        if state != PAGE_NOACCESS {
            protect(a, n, state);
        }
    }
}

/// A write into the pages of title memory `[at, at + len)` through the
/// section's own window (DirectStorage's page destinations: no title address
/// is written, so nothing faults) is under way until this is dropped. Pieces
/// left on the card there were landed before it, and none is left meanwhile
/// (`crate::watch::kernel_busy`).
pub struct PagesWriting(Vec<(usize, usize)>);

/// [`PagesWriting`] for the addresses `shown` (address, bytes) that the title
/// has the destination pages at, or `None` if no piece can be left through
/// views (the switch is off and none is). Lands what is left there first.
pub fn pages_writing(shown: &[(usize, usize)]) -> Option<PagesWriting> {
    if shown.is_empty() || !wanted() {
        return None;
    }
    let blocks: Vec<(usize, usize)> = shown.iter().map(|&(at, len)| (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK))).collect();
    for &(first, last) in &blocks {
        crate::watch::kernel_list(first, last);
    }
    // After they are listed: no piece is made over them from here to the end.
    for &(at, len) in shown {
        land_range(at, at.saturating_add(len));
    }
    Some(PagesWriting(blocks))
}

/// Whether [`pages_writing`] has anything to do: pieces may be left through
/// views now.
pub fn wanted() -> bool {
    on() || ANY.load(Ordering::Acquire)
}

impl Drop for PagesWriting {
    fn drop(&mut self) {
        for &(first, last) in &self.0 {
            crate::watch::kernel_unlist(first, last);
        }
    }
}
