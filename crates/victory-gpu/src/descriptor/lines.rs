//! A flat copy of the view registry that every thread reads without a lock (`VICTORY_VIEW_LINES`).
//!
//! `Views` ([`super::Views`]) keeps each table entry's view and generation in a `Vec` behind a
//! lock that has to be taken for every record a list thread names: the lock's own line, the
//! `Vec`'s header, its buffer and the entry are four dependent loads before the view is in hand
//! (some 90,000 records a frame on six threads). Here each entry has a line of its own, at its
//! index in a paged array that never moves: the generation and the view's words, under a
//! sequence number (a seqlock), written only by the registry's writers, who hold its write lock,
//! and read by anyone. A record read is then the page pointer and the line.
//!
//! Where the bytes are: PC memory only, a copy of what `Views::list` holds (192 bytes an entry
//! made, pages of 4,096 entries allocated when the first of them is made; the first
//! [`ENTRY_CAP`] entries only, the rest are read through the lock as before). No byte of the
//! title moves, and nothing here is read by the card.
//!
//! What a reader can see, and why it is what the lock gave it:
//! - A line is written whole between two even sequence numbers; a reader that saw an odd number,
//!   or two different ones around its reads, discards what it read and takes the lock (the
//!   writer holds all shards of it for the whole of its write, so that wait ends).
//! - A reader that read a line steadily saw the entry as it stood at some instant between its
//!   two sequence reads, which is what the lock gave it (the entry as it stood after the last
//!   writer that finished before it took the lock). An entry freed after the read is freed after
//!   the answer, as with the lock (`view_cached` says the same of its own race).
//! - Generations only grow for an entry, and a record carries the one the entry had when the
//!   title wrote it, so a line whose generation is not the record's is a view that is gone,
//!   exactly as `Views::lookup` answers. A line never written, or past the cap, is not an answer
//!   at all and goes to the lock.
//! - The shapes of placed views are immutable once numbered, so the small cache of them
//!   ([`Lines::shape`]) is never stale; it is filled by readers that found one under the lock.
//!
//! Neighbours: `descriptor.rs` (`Views`, `view_at`, `views_at_direct`), `compact.rs` (shapes).

use super::{Shape, View};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering, fence};

/// Entries mirrored: the first this many indices of `Views::list`. Entries are the views of
/// resources, samplers and the few views that did not fit a record; real runs have tens of
/// thousands. The 192 bytes each, in pages, are made when first needed: 24 MiB at the most (a long
/// session fills the registry with a million ownerless views, which stay behind the lock).
pub(super) const ENTRY_CAP: u32 = 1 << 17;
const PAGE_BITS: u32 = 12;
const PAGE: usize = 1 << PAGE_BITS;
const PAGES: usize = (ENTRY_CAP as usize) >> PAGE_BITS;

/// The cache of shapes of placed views: a power of two, indexed by the shape's number. The title
/// numbers some 2,300 new shapes a second, and a miss writes the slot all list threads read, so it
/// holds far more than a frame names: 128 bytes each, 4 MiB.
const SHAPE_SLOTS: usize = 1 << 15;

/// `VICTORY_VIEW_LINES=0` (on by default, read once): every record is read through the registry's
/// lock, as before.
pub(super) fn on() -> bool {
    crate::toggled!("VICTORY_VIEW_LINES")
}

/// One entry: sequence (even: steady, odd: being written, 0: never written), the entry's
/// generation, and the view's words ([`encode`]). 8 + 128 bytes, on three lines.
#[repr(C, align(64))]
struct Line {
    seq: AtomicU32,
    generation: AtomicU32,
    body: [AtomicU64; 16],
}

/// One cached shape: sequence as in [`Line`], the shape's number and its words.
#[repr(C, align(64))]
struct ShapeSlot {
    seq: AtomicU32,
    number: AtomicU32,
    body: [AtomicU32; 30],
}

/// What a read of an entry came to.
pub(super) enum Read {
    /// The view the record names.
    Found(View),
    /// The entry has another generation now: no view, as `Views::lookup` says.
    Gone,
    /// Not answered here (never written, past the cap, or caught being written): ask the lock.
    Ask,
}

pub(super) struct Lines {
    pages: [AtomicPtr<Line>; PAGES],
    shapes: Box<[ShapeSlot]>,
}

impl Lines {
    pub(super) fn new() -> Self {
        Self {
            pages: [const { AtomicPtr::new(std::ptr::null_mut()) }; PAGES],
            shapes: (0..SHAPE_SLOTS)
                .map(|_| ShapeSlot { seq: AtomicU32::new(0), number: AtomicU32::new(0), body: [const { AtomicU32::new(0) }; 30] })
                .collect(),
        }
    }

    /// The line of entry `i`, if its page is there.
    fn line(&self, i: u32) -> Option<&Line> {
        if i >= ENTRY_CAP {
            return None;
        }
        let page = self.pages[(i >> PAGE_BITS) as usize].load(Ordering::Acquire);
        if page.is_null() {
            return None;
        }
        // SAFETY: a page is allocated once, zeroed and as long as `PAGE` lines, published with a
        // release store after that, and never freed or moved, so it lives as long as `self` (the
        // registry's, which is never dropped); `i & (PAGE - 1)` is inside it.
        Some(unsafe { &*page.add(i as usize & (PAGE - 1)) })
    }

    /// The line of entry `i`, its page made if need be.
    fn line_or_page(&self, i: u32) -> Option<&Line> {
        if i >= ENTRY_CAP {
            return None;
        }
        let slot = &self.pages[(i >> PAGE_BITS) as usize];
        if slot.load(Ordering::Acquire).is_null() {
            let layout = std::alloc::Layout::array::<Line>(PAGE).ok()?;
            // SAFETY: a non-zero size; all-zero bytes are a valid `Line` (atomics of zero:
            // sequence 0, never written).
            let fresh = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<Line>();
            if fresh.is_null() {
                return None;
            }
            if slot.compare_exchange(std::ptr::null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire).is_err() {
                // SAFETY: allocated just above with this layout and published nowhere.
                unsafe { std::alloc::dealloc(fresh.cast(), layout) };
            }
        }
        self.line(i)
    }

    /// Entry `i` now holds `view` at `generation` (a new entry, a freed one made again, or one
    /// freed: its generation moved on and its words stay).
    ///
    /// The caller holds the registry's write lock, so there is one writer of any line at a time;
    /// a reader that overlaps the write sees an odd or changed sequence and takes the lock.
    pub(super) fn publish(&self, i: u32, generation: u32, view: &View) {
        if !on() {
            return;
        }
        let Some(line) = self.line_or_page(i) else { return };
        let words = encode(view);
        let steady = line.seq.load(Ordering::Relaxed);
        line.seq.store(steady.wrapping_add(1), Ordering::Relaxed);
        // Orders the odd number before the words a reader might catch half-written.
        fence(Ordering::Release);
        line.generation.store(generation, Ordering::Relaxed);
        for (to, word) in line.body.iter().zip(words) {
            to.store(word, Ordering::Relaxed);
        }
        // `max(2)`: a wrapped sequence is never the 0 of a line not written.
        line.seq.store(steady.wrapping_add(2).max(2), Ordering::Release);
    }

    /// The view entry `i` holds at `generation`, if the line answers.
    pub(super) fn entry(&self, i: u32, generation: u32) -> Read {
        let Some(line) = self.line(i) else { return Read::Ask };
        let first = line.seq.load(Ordering::Acquire);
        if first == 0 || first & 1 != 0 {
            return Read::Ask;
        }
        let held = line.generation.load(Ordering::Relaxed);
        let mut words = [0u64; 16];
        for (to, from) in words.iter_mut().zip(&line.body) {
            *to = from.load(Ordering::Relaxed);
        }
        fence(Ordering::Acquire);
        if line.seq.load(Ordering::Relaxed) != first {
            return Read::Ask;
        }
        if held != generation {
            return Read::Gone;
        }
        match decode(&words) {
            Some(view) => Read::Found(view),
            None => Read::Ask,
        }
    }

    /// Whether entry `i` is still at `generation`, if the line answers: [`Lines::entry`] without the view.
    pub(super) fn holds(&self, i: u32, generation: u32) -> Option<bool> {
        let line = self.line(i)?;
        let first = line.seq.load(Ordering::Acquire);
        if first == 0 || first & 1 != 0 {
            return None;
        }
        let held = line.generation.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        (line.seq.load(Ordering::Relaxed) == first).then_some(held == generation)
    }

    /// The shape numbered `number`, if the cache has it (shapes never change once numbered).
    pub(super) fn shape(&self, number: u32) -> Option<Shape> {
        let slot = &self.shapes[number as usize & (SHAPE_SLOTS - 1)];
        let first = slot.seq.load(Ordering::Acquire);
        if first == 0 || first & 1 != 0 {
            return None;
        }
        let held = slot.number.load(Ordering::Relaxed);
        let mut w = [0u32; 30];
        for (to, from) in w.iter_mut().zip(&slot.body) {
            *to = from.load(Ordering::Relaxed);
        }
        fence(Ordering::Acquire);
        if slot.seq.load(Ordering::Relaxed) != first || held != number {
            return None;
        }
        let mut resource = [0u32; 14];
        let mut rest = [0u32; 14];
        resource.copy_from_slice(&w[1..15]);
        rest.copy_from_slice(&w[15..29]);
        Some((w[0] & 1 != 0, w[0] & 2 != 0, resource, rest))
    }

    /// Keeps `shape`, numbered `number`, for [`Lines::shape`]. Many readers may offer at once:
    /// the one that takes the slot's sequence writes, the others leave it (the cache is a
    /// hint; a miss costs the lock).
    pub(super) fn remember_shape(&self, number: u32, shape: &Shape) {
        let slot = &self.shapes[number as usize & (SHAPE_SLOTS - 1)];
        let steady = slot.seq.load(Ordering::Relaxed);
        if steady & 1 != 0
            || slot.seq.compare_exchange(steady, steady.wrapping_add(1), Ordering::Acquire, Ordering::Relaxed).is_err()
        {
            return;
        }
        // Orders the odd number before the words, as in `publish`.
        fence(Ordering::Release);
        let (unordered, handle, resource, rest) = shape;
        let mut w = [0u32; 30];
        w[0] = u32::from(*unordered) | u32::from(*handle) << 1;
        w[1..15].copy_from_slice(resource);
        w[15..29].copy_from_slice(rest);
        slot.number.store(number, Ordering::Relaxed);
        for (to, word) in slot.body.iter().zip(w) {
            to.store(word, Ordering::Relaxed);
        }
        slot.seq.store(steady.wrapping_add(2).max(2), Ordering::Release);
    }
}

/// The words of a view: a code in the first, then its fields, 32 words at most (the largest, a
/// placed view, has 31).
fn encode(view: &View) -> [u64; 16] {
    let mut w = [0u32; 32];
    let split = |r: usize| [r as u32, (r as u64 >> 32) as u32];
    match view {
        View::Constant(address, size) => {
            w[0] = 0;
            w[1] = *address as u32;
            w[2] = (*address >> 32) as u32;
            w[3] = *size;
        }
        View::Shader(resource, desc) => {
            w[0] = 1;
            w[1..3].copy_from_slice(&split(*resource));
            if let Some(desc) = desc {
                w[3] = 1;
                w[4..14].copy_from_slice(desc);
            }
        }
        View::Unordered(resource, counter, desc) => {
            w[0] = 2;
            w[1..3].copy_from_slice(&split(*resource));
            w[3..5].copy_from_slice(&split(*counter));
            if let Some(desc) = desc {
                w[5] = 1;
                w[6..16].copy_from_slice(desc);
            }
        }
        View::Sampler(desc) => {
            w[0] = 3;
            w[1..14].copy_from_slice(desc);
        }
        View::ConsoleSampler(desc) => {
            w[0] = 4;
            w[1..28].copy_from_slice(desc);
        }
        View::Placed(unordered, resource, desc) => {
            w[0] = 5 | u32::from(*unordered) << 8;
            w[1..15].copy_from_slice(resource);
            w[15..31].copy_from_slice(desc);
        }
    }
    std::array::from_fn(|k| u64::from(w[2 * k]) | u64::from(w[2 * k + 1]) << 32)
}

/// The view [`encode`] wrote; `None` for a code it does not write.
fn decode(words: &[u64; 16]) -> Option<View> {
    let w: [u32; 32] = std::array::from_fn(|k| (words[k / 2] >> (32 * (k % 2))) as u32);
    let join = |lo: u32, hi: u32| (u64::from(lo) | u64::from(hi) << 32) as usize;
    let array = |from: usize| -> [u32; 10] { std::array::from_fn(|k| w[from + k]) };
    Some(match w[0] & 0xff {
        0 => View::Constant(u64::from(w[1]) | u64::from(w[2]) << 32, w[3]),
        1 => View::Shader(join(w[1], w[2]), (w[3] != 0).then(|| array(4))),
        2 => View::Unordered(join(w[1], w[2]), join(w[3], w[4]), (w[5] != 0).then(|| array(6))),
        3 => View::Sampler(std::array::from_fn(|k| w[1 + k])),
        4 => View::ConsoleSampler(std::array::from_fn(|k| w[1 + k])),
        5 => View::Placed(w[0] >> 8 & 1 != 0, std::array::from_fn(|k| w[1 + k]), std::array::from_fn(|k| w[15 + k])),
        _ => return None,
    })
}
