//! Renderer port #2: the title's writes of descriptor records into its
//! shader-visible heap say which slots they wrote, and the per-frame look at
//! every changed heap page goes (`VICTORY_PORT_DESCRIPTORS=1`, off by
//! default; read in [`on`]).
//!
//! What the title does (`victory-loader`'s
//! `descriptor_sites` has the code): its placed shader-visible view heap is
//! the memory of its frame allocator, which hands out the
//! draws' and dispatches' descriptor tables and much else (constants, list
//! nodes). The tables are filled one 32-byte record at a time by six stores
//! in two functions; views made by our calls
//! (`Create*View`, `CopyDescriptors*`) are mirrored where they are made
//! (`descriptor::mirror`). What the layer did before: the write watch's
//! changed 64 KiB pages of the heap, every slot on them read and compared
//! with the one last seen (~290 pages, ~600,000 slots, 15-16 ms a frame of
//! the heap-sync thread, 5-7 of it asking the watch, run port1-3).
//!
//! What is done here: the six stores are patched (`descriptor_sites`) to set
//! a byte per slot and per 128 slots in maps of ours ([`MARKS`]), and our own
//! mirroring marks too; `descriptor::sync_heaps` takes the marked slots
//! ([`take`]) in place of the changed pages, and compares and makes only
//! those, as before.
//!
//! Correctness first, the fallback: once a frame a few of the pages the
//! write watch says were written ([`check_budget`], every
//! [`check_every`] frames asked) are looked at whole, as before. After the
//! first unmarked view, every frame asks the watch and drains all its pages,
//! even with a configured fallback budget of zero. A slot found
//! with a new view record that no mark told of is made (so it is right from
//! then on) and counted, with the place in the title's code that last
//! faulted on its 64 KiB block when the guards saw one ([`faulted`]): a writer
//! the patches miss shows in the log. Records that are not views (the
//! allocator's other data) are made as before and counted apart.
//!
//! Assumption: a slot whose view record the title overwrote with other data
//! (not a view) and no mark told of keeps showing its old view on the host
//! until the fallback looks at its page; nothing reads such a slot as a
//! descriptor (the title wrote no descriptor there).

use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering::{AcqRel, Acquire, Relaxed, Release}};

/// Whether renderer port #2 is on.
pub fn on() -> bool {
    // Read once, here: the switch of renderer port #2.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PORT_DESCRIPTORS"))
}

/// Immutable snapshot of the adopted heap published via [`ACTIVE`] so Rust
/// callers read `(start, len, slots, chunks)` from a single atomic pointer
/// without tearing across concurrent `let_go` / `adopt_now` transitions.
struct Active {
    start: u64,
    len: u64,
    slots: &'static [AtomicU8],
    chunks: &'static [AtomicU8],
}

impl Active {
    #[inline]
    fn mark_slot(&self, slot: usize) {
        if let Some(s) = self.slots.get(slot) {
            s.store(1, Release);
            self.chunks[slot / CHUNK].store(1, Release);
        }
    }
}

/// Current adopted heap snapshot for Rust-side callers ([`mark`], [`copied`]).
/// Each published pointer is leaked for the process lifetime so lock-free
/// readers always observe valid backing slices.
static ACTIVE: AtomicPtr<Active> = AtomicPtr::new(std::ptr::null_mut());

#[inline]
fn active() -> Option<&'static Active> {
    // SAFETY: null, or an immutable `&'static Active` leaked in `adopt_now`.
    unsafe { ACTIVE.load(Acquire).as_ref() }
}

/// One immutable generation read by the patched stores. A store that was
/// interrupted while a heap was replaced must keep its original bounds and
/// both maps together; all published generations remain allocated.
#[repr(C)]
pub struct Marks {
    start: u64,
    len: u64,
    slots: *mut AtomicU8,
    chunks: *mut AtomicU8,
}

const _: () = assert!(size_of::<Marks>() == 32);

/// Native stores read this pointer once, then use only that generation.
pub static MARKS: AtomicPtr<Marks> = AtomicPtr::new(std::ptr::null_mut());

/// Slots a byte of the map of chunks stands for (4 KiB of records).
const CHUNK: usize = 128;

/// Where the stores' single snapshot pointer is, for `descriptor_sites::apply`.
pub fn marks_address() -> usize {
    std::ptr::from_ref(&MARKS) as usize
}

/// The title's image (base, size), installed and expected store count.
static IMAGE: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

/// Told by the launcher: `patched` of the title's record stores in the image
/// at `base` (`size` bytes) mark their slots.
pub fn hooked(base: usize, size: usize, patched: usize, expected: usize) {
    IMAGE[0].store(base, Relaxed);
    IMAGE[1].store(size, Relaxed);
    IMAGE[2].store(patched, Relaxed);
    IMAGE[3].store(expected, Relaxed);
}

/// Whether [`take`] stands for the heap's changed pages: the switch is on and
/// the stores were patched.
fn working() -> bool {
    on() && hooks_complete(IMAGE[2].load(Relaxed), IMAGE[3].load(Relaxed))
}

/// The title has six descriptor record stores. Missing facts or a failed
/// patch leave the ordinary write-watch sweep responsible for every slot.
fn hooks_complete(patched: usize, expected: usize) -> bool {
    expected == 6 && patched == expected
}

/// The heap whose slots are marked: its slots, and the places in the title's
/// code that last faulted on each of its 64 KiB blocks.
struct Adopted {
    start: u64,
    count: usize,
    slots: &'static [AtomicU8],
    chunks: &'static [AtomicU8],
    writers: &'static [AtomicUsize],
}

static ADOPTED: std::sync::RwLock<Option<Adopted>> = std::sync::RwLock::new(None);

/// A placed shader-visible view heap of `count` records at `start`: the
/// first such is the one whose slots are marked. Whether it is.
pub(crate) fn adopt(start: u64, count: u32) -> bool {
    working() && adopt_now(start, count)
}

fn adopt_now(start: u64, count: u32) -> bool {
    let mut adopted = ADOPTED.write().unwrap_or_else(|e| e.into_inner());
    if adopted.is_some() {
        tracing::info!(start = format_args!("{start:#x}"), count, "renderer port 2: another placed view heap, looked at by its pages as before");
        return false;
    }
    // Verifier and mark jobs partition on page boundaries. Every record
    // must belong to a single page even when the heap starts within a page.
    if !start.is_multiple_of(32) {
        return false;
    }
    let count = count as usize;
    let leak = |n: usize| -> &'static [AtomicU8] { Box::leak((0..n).map(|_| AtomicU8::new(0)).collect()) };
    // (Never freed: a store of the title's may be marking while the heap
    // goes; a few MB at most.)
    let slots = leak(count);
    let chunks = leak(count.div_ceil(CHUNK));
    let writers: &'static [AtomicUsize] = Box::leak((0..(count * 32).div_ceil(1 << 16)).map(|_| AtomicUsize::new(0)).collect());
    let len = count as u64 * 32;
    let snapshot: &'static Active = Box::leak(Box::new(Active { start, len, slots, chunks }));
    // SAFETY: the snapshot and its maps remain valid for the process lifetime.
    let native = Box::leak(Box::new(Marks { start, len, slots: slots.as_ptr().cast_mut(), chunks: chunks.as_ptr().cast_mut() }));
    ACTIVE.store(std::ptr::from_ref(snapshot).cast_mut(), Release);
    MARKS.store(std::ptr::from_ref(native).cast_mut(), Release);
    *adopted = Some(Adopted { start, count, slots, chunks, writers });
    tracing::info!(
        start = format_args!("{start:#x}"),
        count,
        stores = IMAGE[2].load(Relaxed),
        "renderer port 2: the title's view heap's slots are told by its record stores and our calls, not looked for on its pages (VICTORY_PORT_DESCRIPTORS)"
    );
    true
}

/// The heap at `start` goes: nothing more is marked for it.
pub(crate) fn let_go(start: u64) {
    let mut adopted = ADOPTED.write().unwrap_or_else(|e| e.into_inner());
    if adopted.as_ref().is_some_and(|a| a.start == start) {
        ACTIVE.store(std::ptr::null_mut(), Release);
        MARKS.store(std::ptr::null_mut(), Release);
        *adopted = None;
        tracing::info!(start = format_args!("{start:#x}"), "renderer port 2: the marked view heap went");
    }
}

/// Whether the heap at `start` is the one whose slots are marked.
pub(crate) fn adopted(start: u64) -> bool {
    ADOPTED.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|a| a.start == start)
}

/// Marks the slot at `handle` (a record our own calls wrote), if it is in the
/// marked heap.
#[inline]
pub(crate) fn mark(handle: u64) {
    let Some(active) = active() else {
        return;
    };
    let at = handle.wrapping_sub(active.start);
    if at >= active.len {
        return;
    }
    active.mark_slot((at / 32) as usize);
    MARKED_BY_US.fetch_add(1, Relaxed);
}

/// Whether slot `index`'s mark is set (told, not yet taken).
fn marked(a: &Adopted, index: u32) -> bool {
    a.slots.get(index as usize).is_some_and(|s| s.load(Acquire) != 0)
}

/// The marked slots of the heap at `start`, each mark cleared, as runs of
/// slots `(first, count)`; `None` if it is not the marked heap.
pub(crate) fn take(start: u64) -> Option<Vec<(u32, u32)>> {
    let began = std::time::Instant::now();
    let adopted = ADOPTED.read().unwrap_or_else(|e| e.into_inner());
    let a = adopted.as_ref().filter(|a| a.start == start)?;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut n = 0u64;
    for (c, chunk) in a.chunks.iter().enumerate() {
        if chunk.load(Relaxed) == 0 {
            continue;
        }
        // Cleared before its slots are read: a mark set meanwhile sets it again.
        chunk.swap(0, AcqRel);
        let first = c * CHUNK;
        for (i, slot) in a.slots[first..(first + CHUNK).min(a.count)].iter().enumerate() {
            if slot.load(Relaxed) == 0 || slot.swap(0, AcqRel) == 0 {
                continue;
            }
            let index = (first + i) as u32;
            n += 1;
            match runs.last_mut() {
                Some((at, len)) if *at + *len == index => *len += 1,
                _ => runs.push((index, 1)),
            }
        }
    }
    TAKEN[0].fetch_add(n, Relaxed);
    TAKEN[1].fetch_add(1, Relaxed);
    TAKEN[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    Some(runs)
}

/// Whether the current sweep drained a mark for this slot.
pub(crate) fn taken_slot(runs: &[(u32, u32)], index: u32) -> bool {
    let end = runs.partition_point(|&(first, _)| first <= index);
    end.checked_sub(1).is_some_and(|i| {
        let (first, count) = runs[i];
        index - first < count
    })
}

/// A write fault of the title's at `at` (from its instruction at `rip`),
/// if in the marked heap: who wrote its block last, for [`missed`].
pub(crate) fn faulted(at: usize, rip: usize) {
    if MARKS.load(Acquire).is_null() {
        return;
    }
    let Ok(adopted) = ADOPTED.try_read() else { return };
    if let Some(a) = adopted.as_ref() {
        let off = (at as u64).wrapping_sub(a.start);
        if let Some(w) = a.writers.get((off >> 16) as usize) {
            w.store(rip, Relaxed);
        }
    }
}

/// Frames between askings of the write watch for the fallback
/// (`VICTORY_PORT_DESCRIPTORS_EVERY=<frames>`, 8 if not given).
fn check_every() -> u64 {
    static N: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *N.get_or_init(|| crate::switch::parsed("VICTORY_PORT_DESCRIPTORS_EVERY").unwrap_or(8u64).max(1))
}

/// Pages the fallback looks at a frame (`VICTORY_PORT_DESCRIPTORS_CHECK=<pages>`,
/// 16 if not given; 0: none).
fn check_budget() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| crate::switch::parsed("VICTORY_PORT_DESCRIPTORS_CHECK").unwrap_or(16usize))
}

/// The fallback's pages: those the watch said were written, not looked at yet;
/// the frame it last asked in, and the frame it last looked in.
struct Fallback {
    pages: std::collections::BTreeSet<usize>,
    asked: u64,
    looked: u64,
    /// The page it goes on from (round the heap).
    next: usize,
    /// A verified unmarked view makes the write-watch fallback exhaustive.
    escalated: bool,
}

static FALLBACK: std::sync::Mutex<Fallback> = std::sync::Mutex::new(Fallback { pages: std::collections::BTreeSet::new(), asked: 0, looked: 0, next: 0, escalated: false });

/// Once a real miss occurs, configured throttles cannot suppress correctness.
fn fallback_policy(escalated: bool, every: u64, budget: usize) -> (u64, usize) {
    if escalated { (1, usize::MAX) } else { (every.max(1), budget) }
}

impl Fallback {
    fn missed_view(&mut self) {
        self.escalated = true;
    }

    fn ask_due(&mut self, frame: u64, every: u64, budget: usize) -> bool {
        let (every, budget) = fallback_policy(self.escalated, every, budget);
        if budget == 0 || self.asked != 0 && frame < self.asked.saturating_add(every) {
            return false;
        }
        self.asked = frame.max(1);
        true
    }

    fn drain(&mut self, frame: u64, budget: usize) -> Vec<usize> {
        if self.looked == frame {
            return Vec::new();
        }
        self.looked = frame;
        let (_, budget) = fallback_policy(self.escalated, 1, budget);
        let mut out = Vec::new();
        while out.len() < budget {
            let Some(&page) = self.pages.range(self.next..).next().or_else(|| self.pages.iter().next()) else {
                break;
            };
            self.pages.remove(&page);
            self.next = page.saturating_add(crate::watch::PAGE);
            out.push(page);
        }
        out
    }
}

/// Whether to ask the write watch of the marked heap this frame.
pub(crate) fn ask_due(frame: u64) -> bool {
    let mut f = FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    f.ask_due(frame, check_every(), check_budget())
}

/// What the watch said was written (byte ranges), for later.
pub(crate) fn asked(ranges: &[(usize, usize)]) {
    let mut f = FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    for &(from, to) in ranges {
        let mut page = from & !(crate::watch::PAGE - 1);
        while page < to {
            f.pages.insert(page);
            page += crate::watch::PAGE;
        }
    }
}

/// The pages to look at whole this frame (once a frame; none after).
pub(crate) fn to_check(frame: u64) -> Vec<usize> {
    let mut f = FALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    let out = f.drain(frame, check_budget());
    CHECKED[0].fetch_add(out.len() as u64, Relaxed);
    out
}

/// The fallback found slot `index` (at `handle`) with a new record: a view
/// record that no mark told of is counted and said.
pub(crate) fn missed(index: u32, handle: u64, view: bool, tabled: bool) {
    if !view {
        CHECKED[2].fetch_add(1, Relaxed);
        return;
    }
    if tabled {
        // A draw read it through a table lately: the draw makes it anyway.
        CHECKED[5].fetch_add(1, Relaxed);
    }
    let adopted = ADOPTED.read().unwrap_or_else(|e| e.into_inner());
    let Some(a) = adopted.as_ref() else { return };
    if marked(a, index) {
        // Told, not taken yet.
        CHECKED[3].fetch_add(1, Relaxed);
        return;
    }
    let n = CHECKED[1].fetch_add(1, Relaxed);
    MISSED_ALL.fetch_add(1, Relaxed);
    FALLBACK.lock().unwrap_or_else(|e| e.into_inner()).missed_view();
    let rip = a.writers.get(((handle - a.start) >> 16) as usize).map_or(0, |w| w.load(Relaxed));
    let (base, size) = (IMAGE[0].load(Relaxed), IMAGE[1].load(Relaxed));
    let writer = if rip >= base && rip < base + size { format!("title+{:#x}", rip - base) } else if rip != 0 { format!("{rip:#x} (not the title's)") } else { "not known (no fault on its block)".into() };
    {
        let mut by = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        *by.entry(writer.clone()).or_default() += 1;
    }
    if n < 20 || n.is_power_of_two() {
        tracing::warn!(
            slot = index,
            handle = format_args!("{handle:#x}"),
            %writer,
            id = "E-GPU-PORT-DESCRIPTORS-RENDERER-PORT-2-VIEW",
            "renderer port 2: a view record in the title's heap that no store told of (found by the fallback; made now)"
        );
    }
}

/// The runtime's own `memcpy` and `memmove` ([`import`]).
static REAL: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// Since the last line: the title's copies into the marked heap, records they marked.
static COPIES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What the title's import of `name` (bound to `address`) is bound to: with
/// the switch, its `memcpy` and `memmove` mark every touched slot, including
/// partial copies and overwritten views (the fallback found ~250 view records a
/// frame on 16 pages that the six stores had not told of, the last writers
/// of their blocks the runtime's `memcpy` among them).
pub fn import(name: &str, address: usize) -> usize {
    let (which, ours) = match name {
        "memcpy" => (0, copy as *const () as usize),
        "memmove" => (1, shift as *const () as usize),
        _ => return address,
    };
    if !on() {
        return address;
    }
    REAL[which].store(address, Relaxed);
    ours
}

type Copy = unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8;

unsafe extern "system-unwind" fn copy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    // SAFETY: the title's copy, by the function it asked for.
    unsafe { copied(to, from, n, REAL[0].load(Relaxed)) }
}

unsafe extern "system-unwind" fn shift(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
    // SAFETY: as above.
    unsafe { copied(to, from, n, REAL[1].load(Relaxed)) }
}

/// # Safety
/// `real` copies as `memcpy` does; the rest are the title's.
#[inline]
unsafe fn copied(to: *mut u8, from: *const u8, n: usize, real: usize) -> *mut u8 {
    // SAFETY: the host's function, noted by `import` before the title ran.
    let real: Copy = unsafe { std::mem::transmute(real) };
    // SAFETY: by the caller.
    let out = unsafe { real(to, from, n) };
    if n != 0 && let Some(active) = active() {
        let start = active.start;
        let lo = (to as u64).max(start);
        let hi = (to as u64).saturating_add(n as u64).min(start.saturating_add(active.len));
        if lo < hi {
            COPIES[0].fetch_add(1, Relaxed);
            // A partial copy or an overwrite with non-view bytes can invalidate
            // a host descriptor too. Mark every intersecting slot.
            let first = ((lo - start) / 32) as usize;
            let last = (hi - start).div_ceil(32) as usize;
            for slot in first..last {
                active.mark_slot(slot);
            }
            COPIES[1].fetch_add((last - first) as u64, Relaxed);
        }
    }
    out
}

/// Our own calls' marks since the last line.
static MARKED_BY_US: AtomicU64 = AtomicU64::new(0);
/// Since the last line: slots taken, takings, nanoseconds taking.
static TAKEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Since the last line, of the fallback: pages looked at whole, view records
/// no mark told of, other records changed (not views), view records told and
/// not taken yet; nanoseconds.
/// and of the view records no mark told of, those of draws' tables.
pub(crate) static CHECKED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// Since the start: view records the fallback found that no mark told of.
static MISSED_ALL: AtomicU64 = AtomicU64::new(0);
/// Since the start: the missed records by the place that last faulted on their block.
static WRITERS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
/// Since the start: slots taken, of them marked by our calls; pages checked.
static ALL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// With the frame line: what port #2 did per frame over `frames`.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [taken, takings, ns] = [0, 1, 2].map(|i| TAKEN[i].swap(0, Relaxed));
    let ours = MARKED_BY_US.swap(0, Relaxed);
    let [pages, missed, other, pending, check_ns, tabled] = [0, 1, 2, 3, 4, 5].map(|i| CHECKED[i].swap(0, Relaxed));
    let copies = [0, 1].map(|i| COPIES[i].swap(0, Relaxed));
    ALL[0].fetch_add(taken, Relaxed);
    ALL[1].fetch_add(ours, Relaxed);
    ALL[2].fetch_add(pages, Relaxed);
    if !working() {
        tracing::info!(patched = IMAGE[2].load(Relaxed), expected = IMAGE[3].load(Relaxed), "renderer port 2 (VICTORY_PORT_DESCRIPTORS=1): incomplete descriptor store hooks; keeping write-watch sweep");
        return;
    }
    let writers = {
        let by = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<(&String, &u64)> = by.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        v.iter().take(6).map(|(w, n)| format!("{w} {n}")).collect::<Vec<_>>().join(", ")
    };
    tracing::info!(
        "renderer port 2 (VICTORY_PORT_DESCRIPTORS=1) per frame: {:.0} slots told (of them {:.0} marked by our calls, the rest by the title's {} patched stores) in {:.1} takings, {:.3} ms taking; \
         of the title's memcpy/memmove calls into the heap {:.0}, {:.0} records they marked; fallback: {:.1} pages looked at whole, {:.2} unmarked changed view records, {:.2} changed tabled view records (including marked ones), {:.0} other records changed, {:.1} told and not taken yet, {:.2} ms; \
         since the start: {} slots told ({} by our calls), {} pages looked at, {} view records missed; their writers: {}",
        taken as f64 / frames,
        ours as f64 / frames,
        IMAGE[2].load(Relaxed),
        takings as f64 / frames,
        ns as f64 / 1e6 / frames,
        copies[0] as f64 / frames,
        copies[1] as f64 / frames,
        pages as f64 / frames,
        missed as f64 / frames,
        tabled as f64 / frames,
        other as f64 / frames,
        pending as f64 / frames,
        check_ns as f64 / 1e6 / frames,
        ALL[0].load(Relaxed),
        ALL[1].load(Relaxed),
        ALL[2].load(Relaxed),
        MISSED_ALL.load(Relaxed),
        if writers.is_empty() { "none".into() } else { writers }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fallback_for_test() -> Fallback {
        Fallback { pages: std::collections::BTreeSet::new(), asked: 0, looked: 0, next: 0, escalated: false }
    }

    #[test]
    fn verified_miss_promotes_fallback_to_every_frame() {
        let mut f = fallback_for_test();
        assert!(f.ask_due(1, 8, 16));
        assert!(!f.ask_due(2, 8, 16));
        f.missed_view();
        assert_eq!(fallback_policy(f.escalated, 8, 16), (1, usize::MAX));
        assert!(f.ask_due(2, 8, 16));
        assert!(!f.ask_due(2, 8, 16));
        assert!(f.ask_due(3, 8, 16));
    }

    #[test]
    fn fallback_budget_expands_and_drains_backlog_after_miss() {
        let mut f = fallback_for_test();
        let page = crate::watch::PAGE;
        f.pages.extend((0..7).map(|i| i * page));
        assert_eq!(f.drain(1, 2), [0, page]);
        assert_eq!(f.pages.len(), 5);
        assert!(f.drain(1, 2).is_empty());
        f.missed_view();
        assert_eq!(f.drain(2, 2), [2 * page, 3 * page, 4 * page, 5 * page, 6 * page]);
        assert!(f.pages.is_empty());
    }

    #[test]
    fn zero_configured_budget_still_checks_after_miss() {
        let mut f = fallback_for_test();
        let page = crate::watch::PAGE;
        f.pages.extend([page, 2 * page]);
        assert!(!f.ask_due(1, 8, 0));
        assert!(f.drain(1, 0).is_empty());
        f.missed_view();
        assert!(f.ask_due(2, 8, 0));
        assert_eq!(f.drain(2, 0), [page, 2 * page]);
        assert!(f.ask_due(3, 8, 0));
    }

    #[test]
    fn marks_layout_is_what_the_stores_read() {
        assert_eq!(size_of::<AtomicPtr<Marks>>(), victory_loader_marks_len());
        assert_eq!(size_of::<Marks>(), 32);
        assert_eq!(std::mem::offset_of!(Marks, start), 0);
        assert_eq!(std::mem::offset_of!(Marks, len), 8);
        assert_eq!(std::mem::offset_of!(Marks, slots), 16);
        assert_eq!(std::mem::offset_of!(Marks, chunks), 24);
    }

    /// `victory_loader::descriptor_sites::MARKS_LEN` (no dependency on the loader).
    fn victory_loader_marks_len() -> usize {
        8
    }

    #[test]
    fn partial_or_missing_hooks_cannot_replace_write_watch() {
        for expected in 0..=7 {
            for patched in 0..=7 {
                assert_eq!(hooks_complete(patched, expected), expected == 6 && patched == 6);
            }
        }
    }

    #[test]
    fn copies_mark_non_view_overwrites_and_partial_slots() {
        unsafe extern "system-unwind" fn raw_copy(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            // SAFETY: the test supplies allocated, non-overlapping buffers.
            unsafe { std::ptr::copy_nonoverlapping(from, to, n) };
            to
        }
        let _guard = ADOPT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut memory = vec![0u8; 32 * 8 + 32];
        let start = (memory.as_mut_ptr() as usize + 31) & !31;
        let source = [0x33u8; 32]; // No VIEW_TAG.
        assert!(adopt_now(start as u64, 8));
        // A whole record changes to non-view bytes, invalidating any old view.
        unsafe { copied(start as *mut u8, source.as_ptr(), source.len(), raw_copy as *const () as usize) };
        assert_eq!(take(start as u64).unwrap(), [(0, 1)]);
        // Two bytes straddling a slot boundary invalidate both slots.
        unsafe { copied((start + 31) as *mut u8, source.as_ptr(), 2, raw_copy as *const () as usize) };
        assert_eq!(take(start as u64).unwrap(), [(0, 2)]);
        // No destination bytes means no marks.
        unsafe { copied((start + 31) as *mut u8, source.as_ptr(), 0, raw_copy as *const () as usize) };
        assert!(take(start as u64).unwrap().is_empty());
        let_go(start as u64);
    }

    /// Serializes tests that mutate the global `ADOPTED` / `ACTIVE` singleton.
    static ADOPT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Slots marked as the stores mark them, and by our calls, come out once
    /// each, as runs; outside the heap nothing is marked.
    #[test]
    fn marked_slots_are_taken_once_as_runs() {
        let _guard = ADOPT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let start = 0x1000_0000u64;
        assert!(adopt_now(start, 1000));
        assert!(adopted(start) && !adopted(start + 32));
        let store = |slot: usize| {
            let a = ADOPTED.read().unwrap();
            let a = a.as_ref().unwrap();
            a.slots[slot].store(1, Release);
            a.chunks[slot / CHUNK].store(1, Release);
        };
        store(5);
        mark(start + 6 * 32 + 7);
        mark(start + 300 * 32);
        store(999);
        mark(start - 32);
        mark(start + 1000 * 32);
        let runs = take(start).unwrap();
        assert_eq!(runs, [(5, 2), (300, 1), (999, 1)]);
        for index in 0..1001 {
            assert_eq!(taken_slot(&runs, index), matches!(index, 5 | 6 | 300 | 999));
        }
        assert_eq!(take(start).unwrap(), []);
        assert!(take(start + 32).is_none());
        let_go(start);
        mark(start + 5 * 32);
        assert!(take(start).is_none());
        assert!(MARKS.load(Relaxed).is_null());
        assert!(active().is_none());
    }

    /// Concurrent `mark()` calls observe one atomic `(start, len, slots, chunks)`
    /// snapshot even while a heap is released and re-adopted with a smaller
    /// slot count.
    #[test]
    fn mark_never_races_across_heap_readoption() {
        let _guard = ADOPT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let start = 0x2000_0000u64;
        let stop_reader = stop.clone();
        let reader = std::thread::spawn(move || {
            while !stop_reader.load(Relaxed) {
                for slot in [0u64, 15, 255, 4095] {
                    mark(start + slot * 32);
                }
            }
        });
        for _ in 0..100 {
            adopt_now(start, 4096);
            let_go(start);
            adopt_now(start, 16);
            let_go(start);
        }
        stop.store(true, Relaxed);
        reader.join().unwrap();
        assert!(active().is_none());
    }
}
