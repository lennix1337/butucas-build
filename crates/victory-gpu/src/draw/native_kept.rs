//! Views of `VICTORY_NATIVE_DRAW` that stay (`VICTORY_NATIVE_KEPT=0`: each list makes its own; live
//! with `VICTORY_AB`).
//!
//! A draw's tables name 92,000 views a frame, of which the title made 11,700 records of placed
//! buffers anew; what they say is mostly what some record said in the frames before (a range of
//! geometry, a window of a block that comes round again, a texture). A view is found here by the
//! two words of its record, in one table all list threads read without a lock; its descriptor is
//! made once, in a dynamic slot of the host's view heap that is its own for as long as it stays,
//! and a table's entry is that slot's index.
//!
//! What a descriptor is made from can change under it: the host copy of a buffer's bytes, the host
//! copy of a texture. Each thread asks that the first time a list uses the view after the list (or
//! the copies, [`super::ready_stamp`]) changed, with what the list needs done for the view anyway
//! (the buffer's refresh, the texture's state and upload): a buffer's copy is found again and
//! compared, a texture's copy by its serial number. Then the view is good for the list as it
//! stands ([`Ready`]).
//!
//! A view not used for [`AGE`] frames goes, and one that was made again: after [`LAG`] frames
//! and what was submitted by then has run, its slot is free. In the opt-in epoch path, all
//! recordings that could have looked it up must also have ended, and live plus retired views
//! have a bounded admission count. The old frame and host retirement conditions remain.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex, OnceLock};

use super::*;
use crate::descriptor::host::HostHeap;
use crate::shadow::Shadow;

const SETS: usize = 1 << 15;
const WAYS: usize = 4;
const AGE: u64 = 24;
/// The same for a view of the title's frame memory, which goes round in a few frames.
const AGE_FRAME: u64 = 2;
const LAG: u64 = 4;

// a recording that never ends can delay retirement. Bound the live and
// unpublished shared views together; when full, native_entry uses its
// existing per-list view path. No additional heap or title copy is created.
const STAGE_MOST: usize = 1 << 15;
static STAGE_COUNT: AtomicUsize = AtomicUsize::new(0);
static STAGE_REFUSED: AtomicU64 = AtomicU64::new(0);

struct StagePermit<'a>(&'a AtomicUsize);

impl<'a> StagePermit<'a> {
    fn new(count: &'a AtomicUsize, limit: usize) -> Option<Self> {
        count.fetch_update(Relaxed, Relaxed, |n| if n < limit { Some(n + 1) } else { None }).ok()?;
        Some(Self(count))
    }
}

impl Drop for StagePermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_NATIVE_KEPT")
}

/// A recording-lease-only lookup and readiness cache. The ordinary cache
/// remains intact when the switch is off.
fn local_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::descriptor::stage_lifetime::native_epoch()
        && std::env::var("VICTORY_NATIVE_STAGE_LOCAL").as_deref() == Ok("1"))
}

fn next_publication() -> Option<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).ok().map(|n| n + 1)
}

/// What a kept descriptor was made from.
enum Made {
    /// The host copy of a buffer's bytes; of a buffer the title placed itself (nothing of the
    /// view but its bytes is brought up to date).
    Buffer(Arc<Shadow>, bool),
    Texture(TextureStamp),
}

/// The host copy's serial number, its first level and the first one shown.
pub(crate) type TextureStamp = (usize, u64, u32, u32);

struct Kept {
    key: u64,
    /// Never recycled, even if a cell, index and allocation address are.
    /// Zero is reserved for the legacy path.
    publication: u64,
    age: u64,
    /// Title heap, host heap.
    heap: (usize, u64),
    index: u32,
    view: View,
    texture: bool,
    materialized: bool,
    made: Made,
    /// [`crate::descriptor::views_gone`] when its record was last asked.
    gone: AtomicU64,
    // Held through cache removal and the ordinary host retirement queue.
    _stage: Option<StagePermit<'static>>,
}

impl Drop for Kept {
    fn drop(&mut self) {
        give_slot(self.heap, self.index);
    }
}

/// Slots of kept views not in use, by heap: taken of the heap's dynamic ones a block at a time and
/// never given back, so that views that stay for seconds do not lie strewn among the runs the draws'
/// tables are made in.
type SlotPools = Vec<((usize, u64), Vec<u32>)>;
static SLOTS: Mutex<SlotPools> = Mutex::new(Vec::new());
const BLOCK: u32 = 256;

fn remove_heap_slots(all: &mut SlotPools, heap: (usize, u64)) -> Option<Vec<u32>> {
    let at = all.iter().position(|(h, _)| *h == heap)?;
    Some(all.swap_remove(at).1)
}

/// The title heap is unregistered; forget only its private free-slot numbers.
/// Late `Kept` retirement cannot recreate this entry, and its resource holds
/// still go through the usual retirement path. No title bytes move here.
pub(crate) fn forget_heap(heap: usize, id: u64) {
    let gone = remove_heap_slots(&mut SLOTS.lock().unwrap_or_else(|e| e.into_inner()), (heap, id));
    drop(gone);
}

fn take_slot(heap: (usize, u64), host: &HostHeap) -> Option<u32> {
    let mut all = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let at = all.iter().position(|(h, _)| *h == heap).unwrap_or_else(|| {
        all.push((heap, Vec::new()));
        all.len() - 1
    });
    let free = &mut all[at].1;
    if free.is_empty() {
        let (first, n) = [BLOCK, 32, 1].into_iter().find_map(|n| Some((host.dynamic(n)?, n)))?;
        free.extend((first..first + n).rev());
    }
    free.pop()
}

fn give_slot(heap: (usize, u64), index: u32) {
    crate::descriptor::let_go_dynamic(heap.0, heap.1, index);
    let mut all = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, free)) = all.iter_mut().find(|(h, _)| *h == heap) {
        free.push(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_cleanup_removes_only_the_matching_generation() {
        let mut all = vec![((42, 1), vec![1, 2]), ((42, 2), vec![3]), ((43, 1), vec![4])];
        assert_eq!(remove_heap_slots(&mut all, (42, 1)), Some(vec![1, 2]));
        assert_eq!(remove_heap_slots(&mut all, (42, 1)), None);
        assert_eq!(all.len(), 2);
        assert_eq!(remove_heap_slots(&mut all, (42, 2)), Some(vec![3]));
        assert_eq!(remove_heap_slots(&mut all, (43, 1)), Some(vec![4]));
        assert!(all.is_empty());
    }

    #[test]
    fn stage_limit_counts_unpublished_owners_until_drop() {
        let count = AtomicUsize::new(0);
        let a = StagePermit::new(&count, 2).unwrap();
        let b = StagePermit::new(&count, 2).unwrap();
        let retired = vec![a];
        assert!(StagePermit::new(&count, 2).is_none());
        assert_eq!(count.load(Relaxed), 2);
        drop(retired);
        let c = StagePermit::new(&count, 2).unwrap();
        assert_eq!(count.load(Relaxed), 2);
        drop((b, c));
        assert_eq!(count.load(Relaxed), 0);
    }

    #[test]
    fn epoch_gate_only_adds_to_the_old_retirement_delay() {
        assert!(!retirement_ready(10, Some(8), 13, 8));
        assert!(!retirement_ready(10, Some(8), 14, 7));
        assert!(retirement_ready(10, Some(8), 14, 8));
        assert!(retirement_ready(10, None, 14, 0));
        assert!(!retirement_ready(10, None, 13, 100));
    }

    fn hint(publication: u64) -> Hint {
        Hint { key: 11, heap: (12, 13), at: 14, publication }
    }

    fn local_stamp() -> LocalStamp {
        LocalStamp { list: 1, epoch: 2, lease: 3, tested: 4, sources: Sources(5, 6, 7) }
    }

    #[test]
    fn local_hint_requires_exact_publication_and_heap_generation() {
        let h = hint(15);
        assert!(h.matches(11, (12, 13), 15));
        assert!(!h.matches(11, (12, 13), 16));
        assert!(!h.matches(11, (12, 14), 15));
        assert!(!h.matches(10, (12, 13), 15));
        assert!(!hint(0).matches(11, (12, 13), 0));
    }

    #[test]
    fn local_ready_requires_exact_lease_list_depth_and_source_stamps() {
        let mut local = Local::default();
        let stamp = local_stamp();
        local.turn(stamp);
        let initial = local.now;
        let cell = local.remember(0, hint(15));
        cell.ready_at = initial;
        cell.flags = SHOWN | GOOD | DEPTH;
        local.turn(stamp);
        assert_eq!(local.now, initial);
        for changed in [LocalStamp { list: 9, ..stamp }, LocalStamp { epoch: 9, ..stamp }, LocalStamp { lease: 9, ..stamp }, LocalStamp { tested: 9, ..stamp }, LocalStamp { sources: Sources(9, 6, 7), ..stamp }, LocalStamp { sources: Sources(5, 9, 7), ..stamp }, LocalStamp { sources: Sources(5, 6, 9), ..stamp }] {
            local.turn(changed);
            assert_ne!(local.cells[0].ready_at, local.now);
        }
        local.turn(stamp);
        assert_ne!(local.cells[0].ready_at, local.now);
    }

    #[test]
    fn local_publication_change_or_collision_loses_ready_and_tell() {
        let mut local = Local::default();
        local.turn(local_stamp());
        let now = local.now;
        let cell = local.remember(0, hint(15));
        cell.ready_at = now;
        cell.flags = SHOWN | GOOD;
        cell.told_at = 3;
        cell.told = 16;
        assert_eq!(local.remember(0, hint(15)).told_at, 3);
        let replaced = local.remember(0, hint(16));
        assert_eq!((replaced.ready_at, replaced.flags, replaced.told_at), (0, 0, 0));
        let a_again = local.remember(0, hint(15));
        assert_eq!((a_again.ready_at, a_again.told_at), (0, 0));
    }

    #[test]
    fn local_stamp_wrap_cannot_resurrect_old_answers() {
        let mut local = Local::default();
        local.turn(local_stamp());
        local.remember(0, hint(15)).ready_at = 1;
        local.now = u64::MAX;
        local.turn(LocalStamp { epoch: 9, ..local_stamp() });
        assert_eq!(local.now, 1);
        assert_eq!(local.cells[0].ready_at, 0);
        assert_eq!(local.cells[0].hint.publication, 0);
    }
}

struct Cell {
    key: AtomicU64,
    kept: AtomicPtr<Kept>,
    /// The frame it was used in last, plus how long it stays.
    until: AtomicU64,
}

fn cells() -> &'static [Cell] {
    static CELLS: OnceLock<Vec<Cell>> = OnceLock::new();
    CELLS.get_or_init(|| (0..SETS * WAYS).map(|_| Cell { key: AtomicU64::new(0), kept: AtomicPtr::new(std::ptr::null_mut()), until: AtomicU64::new(0) }).collect())
}

/// Held to change a set.
static CHANGE: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
/// Views that went, and when.
static GONE: Mutex<VecDeque<(u64, Option<u64>, Removed)>> = Mutex::new(VecDeque::new());

/// The unpublished pointer owns its allocation until the retirement path
/// drops it. Do not reconstruct a unique Box while a recording may still
/// be borrowing the immutable contents of the pointer.
struct Removed(AtomicPtr<Kept>);

impl Drop for Removed {
    fn drop(&mut self) {
        // SAFETY: the pointer was removed exactly once from a cell by its
        // writer and came from Box::into_raw. Retirement has passed the
        // existing age/fence checks and, if enabled, the recording epoch.
        unsafe { drop(Box::from_raw(*self.0.get_mut())) };
    }
}
/// Made, made again for what they were made from, and not kept for want of a place.
pub(crate) static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn set_of(key: u64) -> usize {
    (key ^ key >> 32).wrapping_mul(0x9e37_79b9_7f4a_7c15) as usize >> 49 & (SETS - 1)
}

fn key_of(words: [u32; 3]) -> u64 {
    u64::from(words[1]) | u64::from(words[2]) << 32
}

const LOCAL_SLOTS: usize = 4096;

/// No borrowed pointer survives a lookup. A hint is merely the cell number
/// and the unique publication identity that must still be there.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Hint {
    key: u64,
    heap: (usize, u64),
    at: usize,
    publication: u64,
}

impl Hint {
    fn matches(self, key: u64, heap: (usize, u64), publication: u64) -> bool {
        self.publication != 0 && self.key == key && self.heap == heap && self.publication == publication
    }
}

/// The source stamps include both the registry and changes to existing host
/// texture copies (including tiled levels), not merely new texture creation.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Sources(u64, u64, u64);

impl Sources {
    fn now() -> Self {
        Self(crate::descriptor::views_gone(), crate::shadow::copies_mark(), crate::resource::host_textures_changed())
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct LocalStamp {
    list: usize,
    epoch: u64,
    lease: u64,
    tested: usize,
    sources: Sources,
}

impl LocalStamp {
    fn now(list: &HostList, tested: usize, lease: u64) -> Self {
        Self { list: std::ptr::from_ref(list) as usize, epoch: list.epoch(), lease, tested, sources: Sources::now() }
    }
}

#[derive(Clone, Copy, Default)]
struct LocalCell {
    hint: Hint,
    ready_at: u64,
    flags: u32,
    told_at: u64,
    told: u32,
}

#[derive(Default)]
struct Local {
    cells: Vec<LocalCell>,
    stamp: LocalStamp,
    now: u64,
    // attempts, exact published-cell hints, ready hits, source rechecks
    stats: [u64; 4],
}

impl Local {
    fn place(key: u64, heap: (usize, u64)) -> usize {
        let hash = (key ^ (heap.0 as u64).rotate_left(19) ^ heap.1.rotate_left(37)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (hash >> (64 - 12)) as usize
    }

    fn turn(&mut self, stamp: LocalStamp) {
        if self.cells.is_empty() {
            self.cells.resize(LOCAL_SLOTS, LocalCell::default());
        }
        if self.now == 0 || self.stamp != stamp {
            self.stamp = stamp;
            if let Some(now) = self.now.checked_add(1) {
                self.now = now;
            } else {
                self.cells.fill(LocalCell::default());
                self.now = 1;
            }
        }
    }

    /// A collision, recycled publication or evicted hint loses both answers.
    /// It may redo a tell, but can never suppress one for another view.
    fn remember(&mut self, place: usize, hint: Hint) -> &mut LocalCell {
        let cell = &mut self.cells[place];
        if cell.hint != hint {
            *cell = LocalCell { hint, ..Default::default() };
        }
        cell
    }

    fn flush(&mut self) {
        for (total, n) in LOCAL_COUNTS.iter().zip(std::mem::take(&mut self.stats)) {
            if n != 0 {
                total.fetch_add(n, Relaxed);
            }
        }
    }
}

static LOCAL_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

thread_local! {
    static LOCAL: std::cell::RefCell<Local> = std::cell::RefCell::new(Local::default());
}

/// What the last list this thread worked on found brought up to date.
#[derive(Default)]
pub(super) struct Ready {
    stamp: ReadyStamp,
    tested: usize,
    now: u32,
    /// By cell: when (`now`), [`SHOWN`] and [`DEPTH`]; the recording and the title's slot told.
    cells: Vec<(u32, u32, u32, u32)>,
}

/// The view was brought up to date for a shader that reads it.
const SHOWN: u32 = 1;
/// Doing so read the depth target the draw tests.
const DEPTH: u32 = 2;
/// Its descriptor is good, whoever reads it.
const GOOD: u32 = 4;
/// Where the index begins beside them.
const INDEX: u32 = 3;

thread_local! {
    static READY: std::cell::RefCell<Ready> = std::cell::RefCell::new(Ready::default());
}

impl Ready {
    fn turn(&mut self, list: &HostList, tested: usize) {
        if self.cells.is_empty() {
            self.cells.resize(SETS * WAYS, (0, 0, 0, 0));
        }
        let stamp = ready_stamp(list);
        if self.stamp != stamp || self.tested != tested || self.now == 0 {
            self.stamp = stamp;
            self.tested = tested;
            self.now = self.now.wrapping_add(1).max(1);
        }
    }
}

pub(crate) fn texture_stamp(view: &View) -> Option<TextureStamp> {
    let placed = crate::descriptor::host::placed_texture(view);
    let View::Shader(resource, _) = placed.as_ref().unwrap_or(view) else {
        return None;
    };
    let copy = crate::resource::made_copy(*resource as This)?;
    let shown = if crate::tiles::wanted() { copy.tiled.as_ref().and_then(|t| t.first_shown()).map_or(u32::MAX, |l| l + 1) } else { 0 };
    Some((*resource, copy.serial, copy.base, shown))
}

/// What the descriptor of `view` is made from now.
fn source(view: &View) -> Option<Made> {
    let buffer = match view {
        View::Shader(r, Some(_)) => crate::resource::buffer_bytes(*r as This).is_some().then_some(false),
        View::Placed(false, resource, _) if resource[0] == 1 => Some(true),
        View::Placed(false, ..) => None,
        _ => return None,
    };
    match buffer {
        Some(placed) => Some(Made::Buffer(crate::descriptor::host::buffer_copy(view)?.0, placed)),
        None => texture_stamp(view).map(Made::Texture),
    }
}

fn same(a: &Made, b: &Made) -> bool {
    match (a, b) {
        (Made::Buffer(a, _), Made::Buffer(b, _)) => Arc::ptr_eq(a, b),
        (Made::Texture(a), Made::Texture(b)) => a == b,
        _ => false,
    }
}

/// The kept view of the record `words`, made if there is none; `old`: not that one, which is no
/// longer good. `None`: not a view that is kept.
fn get(words: [u32; 3], heap: (usize, u64), host: &HostHeap, old: *const Kept) -> Option<(usize, &'static Kept)> {
    let key = key_of(words);
    let set = set_of(key) * WAYS;
    let cells = cells();
    let find = || {
        (set..set + WAYS).find_map(|at| {
            if cells[at].key.load(Acquire) != key {
                return None;
            }
            let p = cells[at].kept.load(Acquire);
            // SAFETY: in epoch mode the caller has a live recording lease and
            // the cell's old object stays until that lease ends, in addition
            // to the legacy LAG delay. Without it, the existing bounded-time
            // table-entry access protocol applies.
            let kept = (!p.is_null()).then(|| unsafe { &*p })?;
            (kept.key == key && kept.heap == heap && !std::ptr::eq(p, old)).then_some((at, kept))
        })
    };
    let frame = crate::frame::current();
    if let Some((at, kept)) = find() {
        let until = frame + kept.age;
        if cells[at].until.load(Relaxed) < until {
            cells[at].until.store(until, Relaxed);
        }
        return Some((at, kept));
    }
    // (Told apart before any work: constants are copied, unordered views are the list's own.)
    let local = local_on();
    let view = crate::descriptor::view_at(words[1], words[2])?;
    if !matches!(view, View::Shader(_, Some(_)) | View::Placed(false, ..)) {
        return None;
    }
    let _held = CHANGE[set / WAYS % CHANGE.len()].lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, kept)) = find() {
        return Some((at, kept));
    }
    // Its own place, an empty one, or that of a view not used for long.
    let at = (set..set + WAYS)
        .find(|&at| cells[at].key.load(Relaxed) == key)
        .or_else(|| (set..set + WAYS).find(|&at| cells[at].kept.load(Relaxed).is_null()))
        .or_else(|| {
            let at = (set..set + WAYS).min_by_key(|&at| cells[at].until.load(Relaxed))?;
            (cells[at].until.load(Relaxed) < frame).then_some(at)
        });
    let Some(at) = at else {
        COUNTS[2].fetch_add(1, Relaxed);
        return None;
    };
    let stage = if crate::descriptor::stage_lifetime::native_epoch() {
        let Some(permit) = StagePermit::new(&STAGE_COUNT, STAGE_MOST) else {
            STAGE_REFUSED.fetch_add(1, Relaxed);
            return None;
        };
        Some(permit)
    } else {
        None
    };
    let publication = if local { next_publication()? } else { 0 };
    let index = take_slot(heap, host)?;
    let gone = crate::descriptor::views_gone();
    let mut made = source(&view);
    // Made until what it was made from is the same before and after.
    let mut good = false;
    let mut materialized = false;
    for _ in 0..4 {
        materialized = host.make_at(index, &view);
        let after = source(&view);
        good = matches!((&made, &after), (Some(a), Some(b)) if same(a, b));
        if stage.is_some() && !materialized {
            good = false;
        }
        made = after;
        if good {
            break;
        }
    }
    let Some(made) = made.filter(|_| good) else {
        give_slot(heap, index);
        return None;
    };
    // A generation can disappear while its host descriptor is being made.
    // In local mode never publish it under a newer registry stamp unless its
    // exact view is still the one we resolved.
    if local && crate::descriptor::view_at(words[1], words[2]).as_ref() != Some(&view) {
        give_slot(heap, index);
        return None;
    }
    let age = match &view {
        View::Placed(false, resource, desc) if resource[0] == 1 && native::frame_window(u64::from(desc[10]) | u64::from(desc[11]) << 32) => AGE_FRAME,
        _ => AGE,
    };
    let kept = Box::into_raw(Box::new(Kept {
        key,
        publication,
        age,
        heap,
        index,
        texture: crate::descriptor::host::is_texture_view(&view),
        materialized,
        view,
        made,
        gone: AtomicU64::new(gone),
        _stage: stage,
    }));
    let was = cells[at].kept.swap(std::ptr::null_mut(), Release);
    cells[at].key.store(key, Release);
    cells[at].until.store(frame + age, Relaxed);
    cells[at].kept.store(kept, Release);
    if !was.is_null() {
        went(frame, Removed(AtomicPtr::new(was)));
    }
    COUNTS[usize::from(!old.is_null())].fetch_add(1, Relaxed);
    // SAFETY: as in `find`.
    Some((at, unsafe { &*kept }))
}

/// A hit avoids scanning the four-way table. It still reads the currently
/// published pointer with Acquire and checks the complete identity; the
/// caller holds the recording lease before any pointer may be dereferenced.
fn hinted(words: [u32; 3], heap: (usize, u64), hint: Hint) -> Option<(usize, &'static Kept)> {
    let key = key_of(words);
    if hint.publication == 0 || hint.key != key || hint.heap != heap {
        return None;
    }
    let cell = cells().get(hint.at)?;
    if cell.key.load(Acquire) != key {
        return None;
    }
    let p = cell.kept.load(Acquire);
    // SAFETY: local entry is only called with an active recording lease in
    // epoch mode. Removal cannot retire a pointer observed by that lease.
    let kept = (!p.is_null()).then(|| unsafe { &*p })?;
    if !hint.matches(kept.key, kept.heap, kept.publication) || cell.kept.load(Acquire) != p {
        return None;
    }
    let until = crate::frame::current() + kept.age;
    if cell.until.load(Relaxed) < until {
        cell.until.fetch_max(until, Relaxed);
    }
    Some((hint.at, kept))
}

fn went(frame: u64, kept: Removed) {
    // The caller removed this pointer from its cell before stamping it.
    let stamp = crate::descriptor::stage_lifetime::native_epoch().then(crate::descriptor::stage_lifetime::unpublished_stamp);
    GONE.lock().unwrap_or_else(|e| e.into_inner()).push_back((frame, stamp, kept));
}

fn retirement_ready(at: u64, stamp: Option<u64>, frame: u64, prefix: u64) -> bool {
    at.saturating_add(LAG) <= frame && stamp.is_none_or(|serial| serial <= prefix)
}

/// Once a frame, on whichever thread comes first: views not used for long go (a part of the table
/// a frame), and those that went a while ago are let go of.
pub(super) fn turn() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static FROM: AtomicU64 = AtomicU64::new(0);
    const PART: usize = SETS * WAYS / 8;
    let frame = crate::frame::current();
    if local_on() {
        LOCAL.with(|local| local.borrow_mut().flush());
    }
    let last = LAST.load(Relaxed);
    if frame == last || LAST.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    native::ring_turned(0, Default::default());
    let cells = cells();
    let from = FROM.fetch_add(PART as u64, Relaxed) as usize % cells.len();
    for at in from..(from + PART).min(cells.len()) {
        if cells[at].until.load(Relaxed) >= frame || cells[at].kept.load(Relaxed).is_null() {
            continue;
        }
        let _held = CHANGE[at / WAYS % CHANGE.len()].lock().unwrap_or_else(|e| e.into_inner());
        if cells[at].until.load(Relaxed) >= frame {
            continue;
        }
        cells[at].key.store(0, Release);
        let was = cells[at].kept.swap(std::ptr::null_mut(), Release);
        if !was.is_null() {
            went(frame, Removed(AtomicPtr::new(was)));
        }
    }
    let mut old = Vec::new();
    let epoch = crate::descriptor::stage_lifetime::native_epoch();
    let prefix = if epoch { crate::descriptor::stage_lifetime::ended_prefix() } else { 0 };
    {
        let mut gone = GONE.lock().unwrap_or_else(|e| e.into_inner());
        while gone.front().is_some_and(|(at, stamp, _)| retirement_ready(*at, *stamp, frame, prefix)) {
            old.extend(gone.pop_front().map(|(_, _, kept)| kept));
        }
    }
    if !old.is_empty() {
        crate::host::retire(old);
    }
    if epoch && frame.is_multiple_of(120) {
        tracing::info!(live_and_retired = STAGE_COUNT.load(Relaxed), limit = STAGE_MOST,
            refused = STAGE_REFUSED.swap(0, Relaxed), prefix,
            "native descriptor stage retention (refusals use list-owned views)");
    }
    if local_on() && frame.is_multiple_of(120) {
        let [attempts, hints, ready, rechecked] = LOCAL_COUNTS.each_ref().map(|n| n.load(Relaxed));
        tracing::info!(attempts, hints, ready, rechecked, bytes_per_thread = LOCAL_SLOTS * std::mem::size_of::<LocalCell>(), "native descriptor local lookup (cumulative)");
    }
}

/// The heap index of the record `words`, its view brought up to date in `list` for a shader that
/// reads it if `shown`; whether the title's slot `title` is to be told of it (`recording`: once
/// for each). `None`: not a kept view.
pub(super) fn entry(
    list: &HostList,
    words: [u32; 3],
    heap: (usize, u64),
    host: &HostHeap,
    shown: bool,
    recording: (u32, Option<u64>),
    title: Option<u32>,
) -> Option<(u32, bool, bool, bool)> {
    let (recording, lease) = recording;
    if local_on() && let Some(lease) = lease {
        return local_entry(list, words, heap, host, shown, lease, title);
    }
    READY.with(|ready| {
        let mut ready = ready.borrow_mut();
        let mut old = std::ptr::null();
        for _ in 0..3 {
            let (at, kept) = get(words, heap, host, old)?;
            let tested = TESTED_DEPTH.get();
            ready.turn(list, tested.0);
            let now = ready.now;
            let cell = &mut ready.cells[at];
            if cell.0 != now {
                (cell.0, cell.1) = (now, 0);
            }
            // (A cell taken by another view since: its answers were the other's.)
            if cell.1 >> INDEX != kept.index {
                cell.1 = kept.index << INDEX;
            }
            let has = cell.1;
            if has & SHOWN != 0 || !shown && has & GOOD != 0 {
                if has & DEPTH != 0 {
                    TESTED_DEPTH.set((tested.0, true));
                }
            } else {
                match up_to_date(list, kept, words, shown, false) {
                    None => {
                        old = std::ptr::from_ref(kept);
                        continue;
                    }
                    Some((settled, depth)) => {
                        // (What this changed itself it need not do again.)
                        ready.turn(list, tested.0);
                        let now = ready.now;
                        let cell = &mut ready.cells[at];
                        if settled {
                            let what = if shown { SHOWN } else { 0 } | if depth { DEPTH } else { 0 } | GOOD;
                            (cell.0, cell.1) = (now, kept.index << INDEX | what);
                        }
                    }
                }
            }
            let mut tell = false;
            if let Some(title) = title
                && kept.texture
            {
                let cell = &mut ready.cells[at];
                let told = title << 1 | u32::from(shown);
                tell = (cell.2, cell.3) != (recording, told);
                (cell.2, cell.3) = (recording, told);
            }
            return Some((kept.index, kept.texture, tell, kept.materialized));
        }
        None
    })
}

/// A source may die without moving the copy mark (`VICTORY_FOUND_KEEP`).
/// Texture replacements/level changes are covered by `Sources`.
fn source_live(kept: &Kept) -> bool {
    match &kept.made {
        Made::Buffer(copy, _) => !copy.is_dead(),
        Made::Texture(_) => true,
    }
}

fn local_entry(
    list: &HostList,
    words: [u32; 3],
    heap: (usize, u64),
    host: &HostHeap,
    shown: bool,
    lease: u64,
    title: Option<u32>,
) -> Option<(u32, bool, bool, bool)> {
    LOCAL.with(|local| {
        let mut local = local.borrow_mut();
        local.stats[0] += 1;
        let key = key_of(words);
        let place = Local::place(key, heap);
        if local.cells.is_empty() {
            local.cells.resize(LOCAL_SLOTS, LocalCell::default());
        }
        let mut old = std::ptr::null();
        for attempt in 0..3 {
            let hint = local.cells[place].hint;
            let found = if attempt == 0 { hinted(words, heap, hint) } else { None };
            if found.is_some() {
                local.stats[1] += 1;
            }
            let (at, kept) = found.or_else(|| get(words, heap, host, old))?;
            if kept.publication == 0 || !kept.materialized {
                return None;
            }
            // A fallback lookup may have made or changed host resources;
            // take the readiness stamp only after resolving publication.
            let tested = TESTED_DEPTH.get();
            let before = LocalStamp::now(list, tested.0, lease);
            local.turn(before);
            let hint = Hint { key, heap, at, publication: kept.publication };
            let now = local.now;
            let cell = *local.remember(place, hint);
            let has = cell.flags;
            let ready = cell.ready_at == now && (has & SHOWN != 0 || !shown && has & GOOD != 0)
                && kept.gone.load(Relaxed) == before.sources.0 && source_live(kept);
            if ready {
                local.stats[2] += 1;
                if has & DEPTH != 0 {
                    TESTED_DEPTH.set((tested.0, true));
                }
            } else {
                local.stats[3] += 1;
                // Do not let an earlier answer survive a failed or unsettled
                // source/readability check of this publication.
                local.cells[place].ready_at = 0;
                let Some((settled, depth)) = up_to_date(list, kept, words, shown, true) else {
                    old = std::ptr::from_ref(kept);
                    continue;
                };
                let after = LocalStamp::now(list, tested.0, lease);
                local.turn(after);
                // Readability may advance the list epoch itself; source
                // mutation during validation must never be certified by the
                // *new* stamp. A later call must recheck instead.
                if settled && before.sources == after.sources
                    && kept.gone.load(Relaxed) == after.sources.0 && source_live(kept)
                {
                    let now = local.now;
                    let cell = local.remember(place, hint);
                    cell.ready_at = now;
                    cell.flags = (if shown { SHOWN } else { 0 }) | (if depth { DEPTH } else { 0 }) | GOOD;
                }
            }
            let mut tell = false;
            if let Some(title) = title && kept.texture {
                let cell = local.remember(place, hint);
                let told = title << 1 | u32::from(shown);
                tell = (cell.told_at, cell.told) != (lease, told);
                (cell.told_at, cell.told) = (lease, told);
            }
            return Some((kept.index, kept.texture, tell, kept.materialized));
        }
        None
    })
}

/// Brings what `kept` shows up to date in `list` (`shown`: a shader reads it) and says whether the
/// list need not do it again and whether the depth target the draw tests is read; `None`: the
/// descriptor is no longer what would be made now.
fn up_to_date(list: &HostList, kept: &Kept, words: [u32; 3], shown: bool, exact: bool) -> Option<(bool, bool)> {
    let gone = crate::descriptor::views_gone();
    if kept.gone.load(Relaxed) != gone {
        let view = crate::descriptor::view_at(words[1], words[2])?;
        if exact && view != kept.view {
            return None;
        }
        kept.gone.store(gone, Relaxed);
    }
    match &kept.made {
        Made::Buffer(copy, true) => {
            let (now, address, len) = crate::descriptor::host::buffer_copy(&kept.view)?;
            if !Arc::ptr_eq(&now, copy) {
                return None;
            }
            if shown {
                now.refresh(list, address, len);
            }
            Some((true, false))
        }
        Made::Buffer(copy, false) => {
            if shown {
                if exact {
                    // An invalidated publication must not inherit a hash-only READY_VIEWS hit.
                    readable_now(list, ResourceType::Srv, &kept.view);
                } else {
                    readable(list, ResourceType::Srv, &kept.view);
                }
            }
            let (now, ..) = crate::descriptor::host::buffer_copy(&kept.view)?;
            Arc::ptr_eq(&now, copy).then_some((true, false))
        }
        Made::Texture(stamp) => {
            let mut answer = (true, false);
            if shown {
                let tested = TESTED_DEPTH.get();
                let _ = crate::residency::take_staging_deferred();
                TESTED_DEPTH.set((tested.0, false));
                if exact {
                    readable_now(list, ResourceType::Srv, &kept.view);
                } else {
                    readable(list, ResourceType::Srv, &kept.view);
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((tested.0, tested.1 || depth));
                answer = (!crate::residency::take_staging_deferred(), depth);
            }
            (texture_stamp(&kept.view)? == *stamp).then_some(answer)
        }
    }
}
