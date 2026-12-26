//! Names for what a write fault on title memory waited for (`VICTORY_FLIGHT_NAMES=1`, off by default, read
//! once). A fault of the title's thread then says, in the flight record: the page and the instruction that wrote,
//! who had guarded the page and as part of which range, each of our locks it waited for, who held it then and since
//! when, and the time spent changing protections and landing card bytes. Every hold of those locks that lasted long
//! enough for the record to keep is an event of its holder's thread too, and the record is written whole
//! (`crate::flight::stream`).
//!
//! What a thread holds is in a slot of its own, two words a lock, stored by that thread alone and read only by a
//! thread that found the lock taken: no thread waits for this and none writes a word another writes, but the
//! table of who has which block claimed. With the switch off a lock costs one load and a branch more.
//!
//! Inside a fault handler: nothing here takes a lock or allocates, but a block's table of guards the first time
//! its 4 GiB are guarded (on the thread that guards, not on the one that faults).

use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::OnceLock;
use std::sync::atomic::{
    AtomicPtr, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

/// Whether faults and locks are named (`VICTORY_FLIGHT_NAMES`, read once; nothing without the recorder).
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::flight::on() && crate::switch::on("VICTORY_FLIGHT_NAMES"))
}

/// The locks a fault can stand at.
#[derive(Clone, Copy)]
pub(crate) enum Lock {
    /// The book of guards (`GUARDS`).
    Guards = 0,
    /// A block's claim (`Claims`).
    Claim = 1,
    /// Which title address shows which page (`crate::inplace`).
    Views = 2,
    /// Reads of title memory in place against changes of mapping (`MAPPING`).
    Mapping = 3,
}

pub(crate) const LOCKS: usize = 4;
pub(crate) const LOCK_NAMES: [&str; LOCKS] = ["guards", "block claim", "view table", "mapping"];

/// Threads that can be noted at once; one past them holds its locks unnamed.
const THREADS: usize = 192;
/// In a site's word: the lock is held alone.
const ALONE: u64 = 1 << 63;

/// Since when (0: not), and where from (a `&'static Location`, and [`ALONE`]).
#[derive(Default)]
struct Held {
    since: AtomicU64,
    site: AtomicU64,
}

impl Held {
    const fn new() -> Held {
        Held { since: AtomicU64::new(0), site: AtomicU64::new(0) }
    }

    fn read(&self) -> (u64, u64) {
        (self.since.load(Acquire), self.site.load(Relaxed))
    }

    fn put(&self, since: u64, site: u64) {
        self.site.store(site, Relaxed);
        self.since.store(since, Release);
    }
}

struct Slot {
    tid: AtomicU32,
    held: [Held; LOCKS],
    /// Waiting to hold the lock alone (readers that come now stand behind it).
    queued: [Held; LOCKS],
}

static SLOTS: [Slot; THREADS] = [const {
    Slot { tid: AtomicU32::new(0), held: [const { Held::new() }; LOCKS], queued: [const { Held::new() }; LOCKS] }
}; THREADS];

/// This thread's slot, given back when it ends.
struct Mine(Cell<usize>);

impl Drop for Mine {
    fn drop(&mut self) {
        if let Some(slot) = SLOTS.get(self.0.get()) {
            for held in slot.held.iter().chain(&slot.queued) {
                held.put(0, 0);
            }
            slot.tid.store(0, Release);
        }
    }
}

thread_local! {
    static MINE: Mine = const { Mine(Cell::new(usize::MAX)) };
}

/// This thread's slot (`usize::MAX`: none to be had, or the thread is ending).
fn mine() -> usize {
    MINE.try_with(|m| {
        let mut at = m.0.get();
        if at == usize::MAX {
            // SAFETY: a plain query.
            let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            at = SLOTS.iter().position(|s| s.tid.compare_exchange(0, tid, Acquire, Relaxed).is_ok()).unwrap_or(usize::MAX);
            m.0.set(at);
        }
        at
    })
    .unwrap_or(usize::MAX)
}

fn word(at: &'static Location<'static>, alone: bool) -> u64 {
    std::ptr::from_ref(at) as u64 | if alone { ALONE } else { 0 }
}

/// The site a word of [`word`] names.
fn site(word: u64) -> Option<&'static Location<'static>> {
    // SAFETY: 0, or a `&'static Location` put there by `word`.
    unsafe { ((word & !ALONE) as *const Location<'static>).as_ref() }
}

/// A lock of this thread's, noted until dropped.
pub(crate) struct Hold {
    lock: usize,
    slot: usize,
    since: u64,
    site: u64,
    /// What was noted before (a hold inside a hold of the same kind).
    before: (u64, u64),
}

/// The calling thread has just got `lock`, asked for at `at`.
pub(crate) fn held(lock: Lock, alone: bool, at: &'static Location<'static>) -> Option<Hold> {
    if !on() {
        return None;
    }
    let slot = mine();
    let held = &SLOTS.get(slot)?.held[lock as usize];
    let before = (held.since.load(Relaxed), held.site.load(Relaxed));
    let (since, site) = (crate::flight::now(), word(at, alone));
    held.put(since, site);
    Some(Hold { lock: lock as usize, slot, since, site, before })
}

impl Drop for Hold {
    fn drop(&mut self) {
        SLOTS[self.slot].held[self.lock].put(self.before.0, self.before.1);
        if let Some(at) = site(self.site) {
            crate::flight::held(self.lock as u8, self.site & ALONE != 0, at, self.since);
        }
    }
}

/// A lock's guard with its note: the note goes after the lock is let go.
pub(crate) struct Noted<G> {
    guard: G,
    _hold: Option<Hold>,
}

impl<G: Deref> Deref for Noted<G> {
    type Target = G::Target;
    fn deref(&self) -> &G::Target {
        &self.guard
    }
}

impl<G: DerefMut> DerefMut for Noted<G> {
    fn deref_mut(&mut self) -> &mut G::Target {
        &mut self.guard
    }
}

/// The lock got by `try_it` if it is free and by `block` if not, noted: while it blocks, a fault of this thread's
/// says who held it, and a thread that waits to have it alone is noted as waiting.
#[track_caller]
pub(crate) fn acquire<G>(lock: Lock, alone: bool, try_it: impl FnOnce() -> Option<G>, block: impl FnOnce() -> G) -> Noted<G> {
    let at = Location::caller();
    if let Some(guard) = try_it() {
        return Noted { guard, _hold: held(lock, alone, at) };
    }
    let guard = if on() {
        let _waiting = waiting(lock);
        let queued = alone.then(mine).and_then(|slot| SLOTS.get(slot)).map(|s| &s.queued[lock as usize]);
        if let Some(q) = queued {
            q.put(crate::flight::now(), word(at, true));
        }
        let guard = block();
        if let Some(q) = queued {
            q.put(0, 0);
        }
        guard
    } else {
        block()
    };
    Noted { guard, _hold: held(lock, alone, at) }
}

// --- block claims ------------------------------------------------------------------------------------

/// Who has claimed which block, by the block's number's low bits: `block << 16 | slot + 1`. Not taken out when
/// let go: the slot's own note says whether it still holds any.
static OWNERS: [AtomicU64; 1 << 13] = [const { AtomicU64::new(0) }; 1 << 13];

/// `block`'s claim was just got by this thread, whose hold `hold` is.
pub(crate) fn claimed(hold: &Hold, block: usize) {
    OWNERS[block % OWNERS.len()].store((block as u64) << 16 | (hold.slot as u64 + 1), Relaxed);
}

// --- the fault being handled -------------------------------------------------------------------------

/// What a fault waited for at one lock: all the ticks, and who held it when the longest of the waits began.
#[derive(Clone, Copy, Default)]
pub(crate) struct Waited {
    pub(crate) ticks: u64,
    longest: u64,
    pub(crate) holder: u32,
    pub(crate) holder_at: Option<&'static Location<'static>>,
    /// How long it had held it when the wait began.
    pub(crate) held_before: u64,
    /// A thread that waited to have it alone, ahead of this one.
    pub(crate) writer: u32,
    pub(crate) writer_at: Option<&'static Location<'static>>,
}

#[derive(Clone, Copy)]
struct Context {
    live: bool,
    outcome: &'static str,
    protect: u64,
    land: u64,
    waits: [Waited; LOCKS],
}

const NO_WAIT: Waited =
    Waited { ticks: 0, longest: 0, holder: 0, holder_at: None, held_before: 0, writer: 0, writer_at: None };
const NO_FAULT: Context = Context { live: false, outcome: "not ours", protect: 0, land: 0, waits: [NO_WAIT; LOCKS] };

thread_local! {
    static NOW: Cell<Context> = const { Cell::new(NO_FAULT) };
}

/// Changes the fault being handled on this thread, if one is.
fn note(change: impl FnOnce(&mut Context)) {
    let _ = NOW.try_with(|now| {
        let mut context = now.get();
        if context.live {
            change(&mut context);
            now.set(context);
        }
    });
}

fn in_fault() -> bool {
    on() && NOW.try_with(|now| now.get().live).unwrap_or(false)
}

/// A wait of the fault's for a lock, until dropped.
pub(crate) struct Waiting {
    lock: usize,
    since: u64,
    seen: Waited,
}

/// Who holds `lock`: the one that has it alone, else the one that has had it longest; and the one that has waited
/// longest to have it alone.
fn holders(lock: usize, now: u64) -> Waited {
    let me = mine();
    let mut seen = NO_WAIT;
    let (mut holder, mut writer): (Option<(bool, u64)>, u64) = (None, u64::MAX);
    for (at, slot) in SLOTS.iter().enumerate() {
        let tid = slot.tid.load(Relaxed);
        if tid == 0 || at == me {
            continue;
        }
        let (since, word) = slot.held[lock].read();
        let rank = (word & ALONE == 0, since);
        if since != 0 && holder.is_none_or(|h| rank < h) {
            holder = Some(rank);
            (seen.holder, seen.holder_at, seen.held_before) = (tid, site(word), now.saturating_sub(since));
        }
        let (since, word) = slot.queued[lock].read();
        if since != 0 && since < writer {
            writer = since;
            (seen.writer, seen.writer_at) = (tid, site(word));
        }
    }
    seen
}

/// The fault being handled found `lock` taken.
pub(crate) fn waiting(lock: Lock) -> Option<Waiting> {
    in_fault().then(|| {
        let since = crate::flight::now();
        Waiting { lock: lock as usize, since, seen: holders(lock as usize, since) }
    })
}

/// The fault being handled found `block`'s claim taken.
pub(crate) fn waiting_block(block: usize) -> Option<Waiting> {
    in_fault().then(|| {
        let since = crate::flight::now();
        let mut seen = NO_WAIT;
        let owner = OWNERS[block % OWNERS.len()].load(Relaxed);
        if owner >> 16 == block as u64
            && let Some(slot) = SLOTS.get((owner as usize & 0xffff).wrapping_sub(1))
        {
            let (held, word) = slot.held[Lock::Claim as usize].read();
            if held != 0 {
                (seen.holder, seen.holder_at, seen.held_before) =
                    (slot.tid.load(Relaxed), site(word), since.saturating_sub(held));
            }
        }
        Waiting { lock: Lock::Claim as usize, since, seen }
    })
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let ticks = crate::flight::now().saturating_sub(self.since);
        note(|c| {
            let w = &mut c.waits[self.lock];
            let all = w.ticks + ticks;
            if ticks >= w.longest {
                *w = Waited { longest: ticks, ..self.seen };
            }
            w.ticks = all;
        });
    }
}

/// Time of the fault's in one of its parts, until dropped. Its waits for the named locks are left out: they
/// are counted as waits.
pub(crate) struct Part {
    since: u64,
    waited: u64,
    land: bool,
}

/// All the fault being handled has waited for the named locks so far.
fn waited() -> u64 {
    NOW.try_with(|now| now.get().waits.iter().map(|w| w.ticks).sum()).unwrap_or(0)
}

fn part(land: bool) -> Option<Part> {
    in_fault().then(|| Part { since: crate::flight::now(), waited: waited(), land })
}

/// Protections of title memory are being changed.
pub(crate) fn protecting() -> Option<Part> {
    part(false)
}

/// Bytes the card holds are being landed (`crate::lazy`, where a piece lands: never inside [`protecting`]).
pub(crate) fn landing() -> Option<Part> {
    part(true)
}

impl Drop for Part {
    fn drop(&mut self) {
        let ticks = crate::flight::now().saturating_sub(self.since).saturating_sub(waited().saturating_sub(self.waited));
        note(|c| *(if self.land { &mut c.land } else { &mut c.protect }) += ticks);
    }
}

/// How the fault being handled came out.
pub(crate) fn outcome(what: &'static str) {
    if on() {
        note(|c| c.outcome = what);
    }
}

/// The fault of the calling thread at `at`, made by the instruction at `code`, until dropped; then it is written
/// into the flight record. (A fault inside a fault is one of its own.)
pub(crate) struct Fault {
    before: Context,
    at: usize,
    code: usize,
    began: u64,
    guard: Option<Guarded>,
}

pub(crate) fn fault(at: usize, code: usize) -> Option<Fault> {
    if !on() {
        return None;
    }
    let before = NOW.try_with(|now| now.replace(Context { live: true, ..NO_FAULT })).ok()?;
    // (Who guarded it, now: another may guard it again while this one is handled.)
    Some(Fault { before, at, code, began: crate::flight::now(), guard: guarded_for(at / super::PAGE) })
}

impl Drop for Fault {
    fn drop(&mut self) {
        let Ok(c) = NOW.try_with(|now| now.replace(self.before)) else { return };
        crate::flight::faulted(&crate::flight::Faulted {
            began: self.began,
            at: self.at,
            code: self.code,
            outcome: c.outcome,
            protect: c.protect,
            land: c.land,
            guard: self.guard,
            waits: &c.waits,
        });
    }
}

// --- what a page was guarded for ---------------------------------------------------------------------

/// Who last made a block read-only: the asking's caller, and the blocks of the range it asked about.
#[derive(Clone, Copy)]
pub(crate) struct Guarded {
    pub(crate) by: &'static Location<'static>,
    pub(crate) first: u32,
    pub(crate) blocks: u32,
}

/// A block's two words: the caller, and `first | blocks << 32`. Pieces of 4 GiB, made when first guarded.
type Piece = [[AtomicU64; 2]; 1 << 16];
static PIECES: [AtomicPtr<Piece>; 1 << 15] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 1 << 15];

thread_local! {
    /// The asking this thread is in: its caller's word and range.
    static ASKING_FOR: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// The calling thread asks about title memory `[start, end)`; the caller of the asking is what the blocks it guards
/// were guarded for.
#[track_caller]
pub(crate) fn asking(start: usize, end: usize) {
    if on() {
        let first = start / super::PAGE;
        let blocks = end.div_ceil(super::PAGE).saturating_sub(first);
        let range = first as u64 & u64::from(u32::MAX) | (blocks as u64) << 32;
        ASKING_FOR.set((word(Location::caller(), false), range));
    }
}

/// The blocks `[from, to)` are read-only now, by the calling thread's asking.
pub(crate) fn guarded(from: usize, to: usize) {
    if !on() {
        return;
    }
    let (by, range) = ASKING_FOR.get();
    if by == 0 {
        return;
    }
    for block in from..to {
        let Some(place) = PIECES.get(block >> 16) else { return };
        if place.load(Acquire).is_null() {
            let layout = std::alloc::Layout::new::<Piece>();
            // SAFETY: not of no size; zeroed words are valid atomics.
            let piece = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<Piece>();
            if piece.is_null() {
                return;
            }
            if place.compare_exchange(std::ptr::null_mut(), piece, Release, Acquire).is_err() {
                // SAFETY: allocated just now with this layout, and another thread's is there.
                unsafe { std::alloc::dealloc(piece.cast(), layout) };
            }
        }
        // SAFETY: just seen made; pieces are never freed.
        let piece = unsafe { &*place.load(Acquire) };
        piece[block & 0xffff][1].store(range, Relaxed);
        piece[block & 0xffff][0].store(by, Release);
    }
}

fn guarded_for(block: usize) -> Option<Guarded> {
    // SAFETY: null, or a piece made by `guarded`, which is never freed.
    let piece = unsafe { PIECES.get(block >> 16)?.load(Acquire).as_ref() }?;
    let by = site(piece[block & 0xffff][0].load(Acquire))?;
    let range = piece[block & 0xffff][1].load(Relaxed);
    Some(Guarded { by, first: range as u32, blocks: (range >> 32) as u32 })
}

// --- what memory an address is -----------------------------------------------------------------------

/// What of the title's lies at `at`, by the layer's own books: its kind, first address and length. For the threads
/// that write the record out, not for a title thread: it reads the registries (and gives up where one is held, as
/// a crash's dump must).
pub(crate) fn class_of(at: usize) -> (&'static str, usize, usize) {
    if let Some((from, to)) = victory_core::ring::area()
        && (from..to).contains(&at)
    {
        return ("command chunks", from, to - from);
    }
    if crate::native_r2::owns_range(at, 1) {
        return ("graphics heap in the card", 0, 0);
    }
    if let Some((from, len)) = crate::descriptor::heap_around(at) {
        return ("descriptor heap", from, len);
    }
    crate::shadow::title_around(at as u64).map_or(("no copy of ours", 0, 0), |(from, len, window)| {
        (if window { "window outside buffers" } else { "buffer" }, from as usize, len as usize)
    })
}
