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
//! shortcut: the kernel's own accesses (a file read into such memory) fail
//! instead of faulting, and a title's own change of protection there is not
//! seen.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE, VirtualProtect};

use crate::shadow::Shadow;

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
    /// One landing of the copy at a time. Held across the fetch, which
    /// takes the card's time: `runs` is not, so that what goes up and what
    /// refreshes look at it meanwhile (the pieces stay in it, and so cut
    /// from going up, until their bytes are in).
    landing: Mutex<()>,
}

/// Title memory left on the card, by piece: its first address, its end and
/// the copy. What the fault handler looks in.
static LEFT: RwLock<BTreeMap<usize, (usize, Arc<Shadow>)>> = RwLock::new(BTreeMap::new());
/// Whether [`LEFT`] may hold any.
static ANY: AtomicBool = AtomicBool::new(false);

/// Since the last line: bytes of changed pieces not fetched, bytes landed
/// on demand, landings, bytes left out of what went up; and bytes left on
/// the card now.
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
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
        return left;
    }
    if !warm(held, learn()) {
        said(Why::Cold, &every);
        return left;
    }
    if !private(shadow) {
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
    // Held, in this order: the CPU's side, what is to go up, the runs.
    shadow.card_side_held(|dirty| {
        let mut runs = held.runs.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh: Vec<usize> = Vec::new();
        for (i, &(lo, hi)) in pieces.iter().enumerate() {
            let bytes = (hi - lo) as u64;
            if only && read_before(held, lo, hi) {
                tally[Why::Read as usize] += bytes;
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
            if lo < hi && whole && !dirty.iter().any(|&(a, b)| a < hi && b > lo) && crate::inplace::private_whole(start + lo, hi - lo) {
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
                    all.insert(a, (b, shadow.clone()));
                    true
                });
            }
            ANY.store(true, Ordering::Release);
            crate::watch::install();
            for &i in &fresh {
                let (lo, hi) = pieces[i];
                let (at, n) = (start + lo, hi - lo);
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
                if !same || protect(at, n, PAGE_NOACCESS).is_none() {
                    protect(at, n, PAGE_READWRITE);
                    continue;
                }
                left[i] = true;
                newly.push((at, n));
                runs.push((lo, hi));
                STATS[HELD].fetch_add(n as u64, Ordering::Relaxed);
            }
            for &i in &fresh {
                tally[if left[i] { Why::Left } else { Why::Changed } as usize] += (pieces[i].1 - pieces[i].0) as u64;
            }
            let mut all = LEFT.write().unwrap_or_else(|e| e.into_inner());
            for &i in fresh.iter().filter(|&&i| !left[i]) {
                all.remove(&(start + pieces[i].0));
            }
            runs.sort_unstable();
            let joined = runs.iter().fold(Vec::<(usize, usize)>::with_capacity(runs.len()), |mut out, &(a, b)| {
                match out.last_mut() {
                    Some(last) if a <= last.1 => last.1 = last.1.max(b),
                    _ => out.push((a, b)),
                }
                out
            });
            *runs = joined;
        }
        held.any.store(!runs.is_empty(), Ordering::Release);
    });
    // What a copy-back tells besides (`Shadow::card_merge`'s write): placed
    // textures there, guards, the pages shaders wrote lately.
    for (at, n) in newly {
        crate::watch::landing(at, n);
    }
    let bytes: usize = pieces.iter().zip(&left).filter(|(_, l)| **l).map(|(p, _)| p.1 - p.0).sum();
    STATS[DEFERRED].fetch_add(bytes as u64, Ordering::Relaxed);
    if census::on() {
        // Pieces dropped from the list of those to leave because another copy holds that memory.
        let seen: u64 = tally.iter().sum();
        let asked: u64 = pieces.iter().map(|p| (p.1 - p.0) as u64).sum();
        tally[Why::Overlap as usize] += asked.saturating_sub(seen);
        census::why(shadow, &tally);
    }
    left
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
        unsafe { (*(page as *const std::sync::atomic::AtomicU8)).fetch_or(0, Ordering::Relaxed) };
    }
}

/// The parts of `[from, to)` (title addresses) of copy `shadow` left on the
/// card: title memory there is older than the copy.
pub(crate) fn held_in(shadow: &Shadow, from: usize, to: usize) -> Vec<(usize, usize)> {
    if !shadow.lazy.any.load(Ordering::Acquire) {
        return Vec::new();
    }
    let start = shadow.span().0 as usize;
    let runs = shadow.lazy.runs.lock().unwrap_or_else(|e| e.into_inner());
    runs.iter().map(|&(a, b)| (start + a, start + b)).filter(|&(a, b)| a < to && b > from).collect()
}

/// `ranges` (offsets) of copy `shadow` that are to go up to the card,
/// without what is left there: the card's side holds newer bytes.
pub(crate) fn cut(shadow: &Shadow, ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if ranges.is_empty() || !shadow.lazy.any.load(Ordering::Acquire) {
        return ranges;
    }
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
/// is not left again. `write`: the access is a write (for the census).
pub(crate) fn fault(at: usize, write: bool) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let found = {
        let all = LEFT.read().unwrap_or_else(|e| e.into_inner());
        all.range(..=at).next_back().filter(|(_, (end, _))| at < *end).map(|(&from, (end, shadow))| (from, *end, shadow.clone()))
    };
    let Some((from, end, shadow)) = found else {
        return false;
    };
    let start = shadow.span().0 as usize;
    if only_read() {
        // Noted before the landing: a deferral meanwhile finds the piece read.
        let (lo, hi) = (from - start, end - start);
        let cells = (lo >> 16)..=((hi - 1) >> 16);
        shadow.lazy.read.lock().unwrap_or_else(|e| e.into_inner()).extend(cells.clone());
        crate::land::census::fault(&shadow, write, cells.count() as u64);
        land_taking(&shadow, Scope::Only(lo, hi));
    } else {
        crate::land::census::fault(&shadow, write, 0);
        land(&shadow);
    }
    true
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
    all.range(..to).next_back().is_some_and(|(_, (end, _))| *end > from)
}

/// Title memory `[at, end)` is let go: what was left on the card there is
/// nothing of the title's any more. What of a piece lies outside it is
/// landed (the title still has those pages, no-access until now).
pub(crate) fn forget(at: usize, end: usize) {
    if !ANY.load(Ordering::Acquire) {
        return;
    }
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
        let bytes = fetch_all(shadow, &wanted);
        let side = shadow.card_data().cast_mut();
        for (&(lo, hi), bytes) in wanted.iter().zip(&bytes) {
            // SAFETY: inside the CPU side's mapping, where nothing else
            // writes what is left on the card (no refresh, no merge, no
            // other landing: `landing` is held).
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), side.add(lo), hi - lo) };
        }
        // Nothing allocates or locks while the others are held.
        let opened = others_held(|| {
            let mut opened = true;
            for (&(lo, hi), bytes) in wanted.iter().zip(&bytes) {
                let at = start + lo;
                if protect(at, hi - lo, PAGE_READWRITE).is_none() {
                    opened = false;
                    continue;
                }
                // SAFETY: title memory, read-write now; no other thread runs.
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, hi - lo) };
            }
            opened
        });
        if !opened {
            crate::host::fail(format_args!(
                "title memory {start:#x}+{:#x} left on the card (VICTORY_LAZY_LANDING) could not be made accessible again",
                shadow.span().1
            ));
        }
        {
            let mut left = LEFT.write().unwrap_or_else(|e| e.into_inner());
            for &(lo, hi) in &done {
                let keys: Vec<usize> = left.range(start + lo..start + hi).map(|(k, _)| *k).collect();
                for k in keys {
                    left.remove(&k);
                }
            }
        }
        {
            let mut runs = held.runs.lock().unwrap_or_else(|e| e.into_inner());
            let rest = runs.iter().flat_map(|&(a, b)| crate::shadow::outside(a, b, done.clone())).collect::<Vec<_>>();
            *runs = rest;
            held.any.store(!runs.is_empty(), Ordering::Release);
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

/// What the card's side of `shadow` holds at each of `ranges` (offsets
/// `[lo, hi)`), in one list and one wait, with a queue of our own (the host's
/// may be waiting for the title). The queue waits on the GPU for the host
/// queue's last signal, so what the flights submitted so far wrote is in it;
/// what the title recorded and not yet submitted is not. No barrier of ours:
/// the buffer is read in the state the host queue left it in.
fn fetch_all(shadow: &Shadow, ranges: &[(usize, usize)]) -> Vec<Vec<u8>> {
    if ranges.is_empty() {
        return Vec::new();
    }
    #[cfg(test)]
    if CARD.with_borrow(|c| c.is_some()) {
        return ranges.iter().map(|&(lo, hi)| CARD.with_borrow(|c| c.as_ref().map(|c| c[lo..hi].to_vec()).unwrap_or_default())).collect();
    }
    /// The queue's objects, used by one landing at a time.
    struct Own(crate::inplace::Rig);
    // SAFETY: the rig's event handle and interfaces are used under the lock
    // alone, by whichever thread holds it.
    unsafe impl Send for Own {}
    static RIG: Mutex<Option<Own>> = Mutex::new(None);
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
    match rig.fetch_many(&shadow.buffer, &asked, after.as_ref().map(|(f, v)| (f, *v))) {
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

/// Sets the protection of the pages of `[at, at + n)`; what the first had
/// before, if it could.
fn protect(at: usize, n: usize, to: PAGE_PROTECTION_FLAGS) -> Option<PAGE_PROTECTION_FLAGS> {
    let mut was = 0;
    // SAFETY: pages of title memory; the caller says which.
    (unsafe { VirtualProtect(at as *const _, n, to, &mut was) } != 0).then_some(was)
}

/// Runs `f` with every other thread of the process suspended, one such run
/// at a time (two that suspended each other would never resume). `f` must
/// not allocate or take a lock: a suspended thread may hold it.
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
        fn NtQueryInformationThread(thread: Handle, class: i32, info: *mut core::ffi::c_void, len: u32, returned: *mut u32) -> i32;
    }
    /// `GetThreadContext` wants a 16-byte aligned context.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    /// Whether the thread is on a processor (`ThreadSystemThreadInformation`: 80 bytes as in
    /// `SystemProcessInformation`, the state at byte 68; 2: running), or cannot be asked.
    fn runs(thread: Handle) -> bool {
        let mut info = [0u32; 20];
        // SAFETY: a buffer of the 80 bytes of that answer.
        let status = unsafe { NtQueryInformationThread(thread, 40, info.as_mut_ptr().cast(), 80, std::ptr::null_mut()) };
        status < 0 || info[17] == 2
    }
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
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
    let per = |i: usize| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames;
    let (deferred, landed, faults, cut, placed, landing) = (per(DEFERRED), per(LANDED), per(FAULTS), per(CUT), per(PLACED), per(LANDING_US));
    tracing::info!(
        "left on the card per frame (VICTORY_LAZY_LANDING): {:.2} MB not fetched, {:.2} MB landed on demand in {faults:.2} faults, {:.3} MB kept from going up, {:.2} MB fetched for copies placed over them; {:.3} ms landing; {:.1} MB left there now",
        deferred / 1e6,
        landed / 1e6,
        cut / 1e6,
        placed / 1e6,
        landing / 1e3,
        STATS[HELD].load(Ordering::Relaxed) as f64 / 1e6
    );
}

#[cfg(test)]
mod tests;
