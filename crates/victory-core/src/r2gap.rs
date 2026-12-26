//! `VICTORY_NATIVE_R2=2`: the title's descriptor tables kept out of the card's memory.
//!
//! The title carves the tables of its draws (32-byte records the layer reads with the CPU) and its constants out of the
//! same 128 KiB chunks of R2. With R2 in CPU-visible card memory a record read costs 0.5 to 1.6 microseconds, so the
//! tables must stay in cached PC memory, and the constants (written once by the title's CPU, read by the card) must not.
//! Three title places are hooked by the loader (`hooks::r2_tables`; the places and bytes are in the title folder):
//!
//! - the title's table allocation ([`tables`]) takes its bytes from a ring in the gap: the front of R2, which the layer
//!   leaves as PC memory when it places the card's heap after it. The ring is sixteen slabs of bump memory; a slab is written
//!   again only after the lists that could read its tables have run (three presents after it was left, and the submissions begun
//!   by then finished). A slab short of its three presents cannot become ready while the frame records, so the call goes to
//!   the title's allocator at once; a slab whose lists have not run is waited for up to 16 ms, once a frame, and then the
//!   rest of that frame goes to the title's allocator too ([`busy`] counts both, [`counts`] the wraps);
//! - before the title sizes its graphics block ([`grow`]) its configured chunk count is raised by the gap's chunks, so
//!   the gap is memory added to R2 and not taken from it;
//! - after the title built its chunk records ([`trimmed`]) the records of the gap's chunks are marked taken, so the
//!   title's chunk allocator never hands them out, and the configured count is put back. The title's bases are its own
//!   (it lays R2 out itself): the chunk indices, card addresses and offsets follow from them as always.
//!
//! The configured count is what the title splits over its recording threads before each batch (the count less a few
//! for the immediate context): a chunk kept from its allocator and left in that count is a chunk it promises and does
//! not have. Recorders take chunks in parallel and are submitted in order, so the later ones then hold all there are
//! while the first waits for one for ever (the freeze of 20/12: 88 chunks for a budget of 212). With the gap added, the
//! title budgets and gets exactly what it would with no layer.
//!
//! Until `trimmed` has run (and without the gap) [`tables`] makes the call the title made, so nothing changes. Unless
//! all three places are hooked ([`set_hooked`]) the count is not raised, the layer does not place its heap, and
//! `trimmed` keeps nothing.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

use crate::title;

static IMAGE: AtomicUsize = AtomicUsize::new(0);
/// The title's allocator entry, the global with the size of a view descriptor, and the offset the entry adds back.
static ORIG: AtomicUsize = AtomicUsize::new(0);
static INC_AT: AtomicUsize = AtomicUsize::new(0);
static CTX: AtomicUsize = AtomicUsize::new(0);
/// The same for the compute context's table allocation (a second entry of the title, same shape).
static ORIG2: AtomicUsize = AtomicUsize::new(0);
static CTX2: AtomicUsize = AtomicUsize::new(0);
static LO: AtomicUsize = AtomicUsize::new(0);
static HI: AtomicUsize = AtomicUsize::new(0);
/// The ring is `SLABS` slabs. The cursor bumps inside the current slab; when it is full the next slab is taken if the lists
/// that read its tables have run (see [`ready`]), else the call goes to the title's allocator.
const SLABS: usize = 16;
/// Slabs in the ring, for callers that keep a count a slab.
pub const RING_SLABS: usize = SLABS;
/// Times each slab was entered for writing (before its first table is handed out). A table's bytes cannot change before
/// its slab is entered again, so a reader that saw a table with this count and sees it unchanged later knows the table was
/// not rewritten (the title writes a table once, in the filler, before any word names it).
static LAPS: [AtomicU32; SLABS] = [const { AtomicU32::new(0) }; SLABS];
/// The longest a call waits for a slab before the title's allocator answers it.
const WAIT_MOST: std::time::Duration = std::time::Duration::from_millis(16);
static SLAB: AtomicUsize = AtomicUsize::new(0);
static CUR: AtomicUsize = AtomicUsize::new(0);
static CURSOR: AtomicUsize = AtomicUsize::new(0);
static LOCK: AtomicBool = AtomicBool::new(false);
/// The present count when each slab was left (`NEVER`: not used yet).
static CLOSED: [AtomicU64; SLABS] = [const { AtomicU64::new(NEVER) }; SLABS];
const NEVER: u64 = u64::MAX;
/// Presents the title has made, and for the last 64 of them the submissions it had made when each was called.
static FRAME: AtomicU64 = AtomicU64::new(0);
static SUB_AT: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
/// The layer's count of submissions finished (all before it too), as a function: set by the layer.
static FINISHED: AtomicUsize = AtomicUsize::new(0);
/// Calls that had to wait for the next slab, and those that went to the title's allocator (after a wait or at once, so the
/// second may pass the first).
static WAITED: AtomicU64 = AtomicU64::new(0);
static FELL: AtomicU64 = AtomicU64::new(0);
/// The frame (`FRAME`) on which a wait last hit `WAIT_MOST`; further misses in that same frame fall back immediately.
static FELL_FRAME: AtomicU64 = AtomicU64::new(NEVER);
/// Microseconds the waiting calls stood, in all.
static WAIT_US: AtomicU64 = AtomicU64::new(0);
/// The last tables the title's allocator made for calls that gave up (start, end), to tell reads of them from other reads of
/// card memory.
static FALLEN: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
static ON: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static WRAPS: AtomicU64 = AtomicU64::new(0);
/// Bytes of the blocks the layer guards title memory by (`victory-gpu`'s `watch`).
pub const OPEN_BLOCK: usize = 1 << 16;
/// The layer's word to open `[from, to)` of the ring before the title writes it, a `fn(usize, usize)` (0: none).
static OPENER: AtomicUsize = AtomicUsize::new(0);
/// The block (address over [`OPEN_BLOCK`]) the last table handed out ends in, while an opener is set (0: none).
static FILLING: AtomicUsize = AtomicUsize::new(0);
static PASSED: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicU64 = AtomicU64::new(0);
/// What `trimmed` found: 0 not run, 1 the gap's chunks are kept, 2 the title's records are not as expected, 3 a record is not
/// where it should be, 4 the chunk count was not raised for this gap.
static STATUS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Whether all three places of the title are hooked.
static HOOKED: AtomicBool = AtomicBool::new(false);
/// Whether the loader saw that the image is the build the title facts describe.
static KNOWN: AtomicBool = AtomicBool::new(false);
/// The gap the layer laid its heap out for (0: none).
static PLANNED: AtomicUsize = AtomicUsize::new(0);
/// The bytes [`grow`] added to the title's R2 (0: it has not), and the count the title was configured with before.
static GROWN: AtomicUsize = AtomicUsize::new(0);
static CONFIGURED: AtomicU32 = AtomicU32::new(0);

/// Where the title's image is mapped, and the title's places this module calls or reads. `false`: a fact is missing.
pub fn set_image(base: usize) -> bool {
    let at = |key: &str| title::number(key).map(|rva| base + rva as usize);
    let (Some(orig), Some(inc), Some(ctx)) = (at("r2.alloc.rva"), at("r2.tables.inc_global"), title::number("r2.tables.ctx_offset")) else {
        return false;
    };
    if let (Some(orig2), Some(ctx2)) = (at("r2.alloc2.rva"), title::number("r2.tables2.ctx_offset")) {
        ORIG2.store(orig2, Relaxed);
        CTX2.store(ctx2 as usize, Relaxed);
    }
    ORIG.store(orig, Relaxed);
    INC_AT.store(inc, Relaxed);
    CTX.store(ctx as usize, Relaxed);
    IMAGE.store(base, Relaxed);
    true
}

/// The loader saw the build the title facts describe: the title's R2 globals the layer reads (no bytes to compare)
/// are where they say. With or without `VICTORY_NATIVE_R2`.
pub fn confirm_build() {
    KNOWN.store(true, Release);
}

/// Whether [`confirm_build`] ran.
pub fn build_confirmed() -> bool {
    KNOWN.load(Acquire)
}

/// The loader hooked all three places: from here [`grow`] may raise the count.
pub fn set_hooked() {
    HOOKED.store(true, Release);
}

/// The layer made its heap for a gap of `bytes` in front of it (at launch, before the title has a thread).
pub fn plan(bytes: usize) {
    PLANNED.store(bytes, Release);
}

/// The bytes added to the title's R2 for the gap (0: none, and the layer must not place its heap).
pub fn grown() -> usize {
    GROWN.load(Acquire)
}

/// The chunk count that keeps the title its `count` chunks of `chunk` bytes beside a gap of `gap` bytes; `None` when
/// the gap is not a whole number of chunks, or a number is missing.
fn grown_count(count: u32, chunk: u32, gap: usize) -> Option<u32> {
    if count == 0 || chunk == 0 || gap == 0 || !gap.is_multiple_of(chunk as usize) {
        return None;
    }
    count.checked_add(u32::try_from(gap / chunk as usize).ok()?)
}

/// Where the title keeps its configured chunk count and chunk size (both set before its graphics block is made).
fn config() -> Option<(usize, usize)> {
    let image = IMAGE.load(Relaxed);
    let at = |key: &str| title::number(key).map(|rva| image + rva as usize);
    (image != 0).then_some(())?;
    Some((at("r2.config.count_global")?, at("r2.config.chunk_global")?))
}

/// Called right before the title sizes its graphics block (its start-up thread, before any recorder exists): the
/// configured chunk count is raised by the gap's chunks. Does nothing without the hooks, the layer's heap or the
/// title's numbers.
pub extern "win64" fn grow() {
    let gap = PLANNED.load(Acquire);
    if !HOOKED.load(Acquire) || gap == 0 {
        return;
    }
    let Some((count_at, chunk_at)) = config() else { return };
    // SAFETY: the title's own globals at places its facts name, set before this call; no thread of the title reads them
    // until its block builder, which runs after this returns.
    unsafe {
        let count = (count_at as *const u32).read_unaligned();
        let chunk = (chunk_at as *const u32).read_unaligned();
        if let Some(more) = grown_count(count, chunk, gap) {
            (count_at as *mut u32).write_unaligned(more);
            CONFIGURED.store(count, Relaxed);
            GROWN.store(gap, Release);
        }
    }
}

/// Puts the configured count back, so that the title budgets its recorders with the chunks it can get. The records
/// built from the raised count stay: without [`trimmed`] keeping the gap's, the title only has chunks it never counts.
fn restore() {
    let count = CONFIGURED.load(Relaxed);
    if count != 0
        && let Some((count_at, _)) = config()
    {
        // SAFETY: as in [`grow`]; the block and the records are built, and no recorder runs yet.
        unsafe { (count_at as *mut u32).write_unaligned(count) };
    }
}

/// The title's image base, as the loader gave it (0 before it did).
pub fn image() -> usize {
    IMAGE.load(Relaxed)
}

/// The gap: `[lo, hi)`, the front of R2 that stays PC memory (set when the layer placed the card's heap after it).
pub fn set_gap(lo: usize, hi: usize) {
    SLAB.store(((hi - lo) / SLABS) & !31, Relaxed);
    CUR.store(0, Relaxed);
    CURSOR.store(lo, Relaxed);
    FILLING.store(0, Relaxed);
    HI.store(hi, Relaxed);
    LO.store(lo, Relaxed);
}

/// What [`trimmed`] found (0 not run, 1 done, 2 records not as expected, 3 a record not in place).
pub fn status() -> u8 {
    STATUS.load(Relaxed)
}

/// The tables come from the gap now.
pub fn active() -> bool {
    ON.load(Relaxed)
}

/// The ring as `(first byte, bytes a slab)` while the tables come from it, else none.
pub fn ring() -> Option<(usize, usize)> {
    let slab = SLAB.load(Relaxed);
    (ON.load(Acquire) && slab != 0).then(|| (LO.load(Relaxed), slab))
}

/// The slab `at` lies in, if it lies in a slab of the ring that the title's tables are handed out of. The chunks of the gap are
/// marked taken, so nothing but the ring's tables is written there.
pub fn slab_of(at: usize) -> Option<usize> {
    let (lo, slab) = ring()?;
    let s = at.checked_sub(lo)? / slab;
    (s < SLABS).then_some(s)
}

/// How many times slab `s` was entered for writing. Acquire: what the title wrote into the slab afterwards is not seen
/// by a reader that took this count first and found it unchanged later.
pub fn lap(s: usize) -> u32 {
    LAPS[s].load(Acquire)
}

/// Since the start: table allocations in the ring, their bytes, wraps of the ring, calls passed to the title's allocator,
/// chunks kept from the title's allocator.
pub fn counts() -> (u64, u64, u64, u64, u64) {
    (ALLOCS.load(Relaxed), BYTES.load(Relaxed), WRAPS.load(Relaxed), PASSED.load(Relaxed), TRIMMED.load(Relaxed))
}

/// The layer's count of finished submissions, asked when a slab is to be reused.
pub fn set_finished(f: fn() -> u64) {
    FINISHED.store(f as usize, Relaxed);
}

/// The layer's word to open memory of the ring: called on the title's recording thread, with no lock of this module
/// held, when the ring comes into a block, with the bytes from the table just handed out to the end of the next block.
pub fn set_opener(f: fn(usize, usize)) {
    OPENER.store(f as usize, Relaxed);
}

/// The block (address over [`OPEN_BLOCK`]) the ring hands tables out of now; none without an opener. A hint of where
/// the title is writing: any answer is safe for the write watch, which tells a block left open as written.
pub fn filling() -> Option<usize> {
    let block = FILLING.load(Relaxed);
    (block != 0).then_some(block)
}

/// The layer's check of the ring (`victory-gpu`'s `watch`): tables of records of `*inc` bytes out of `[lo, hi)`, as
/// after [`trimmed`], with no title. A call the ring cannot answer gets `spare`'s memory.
#[doc(hidden)]
pub fn arm_for_check(lo: usize, hi: usize, inc: &'static u32, spare: extern "win64" fn(usize, u32, u32) -> usize) {
    INC_AT.store(std::ptr::from_ref(inc) as usize, Relaxed);
    ORIG.store(spare as *const () as usize, Relaxed);
    CTX.store(0, Relaxed);
    set_gap(lo, hi);
    ON.store(true, Release);
}

/// Ends [`arm_for_check`]: no ring, no opener.
#[doc(hidden)]
pub fn disarm_after_check() {
    ON.store(false, Release);
    OPENER.store(0, Relaxed);
    set_gap(0, 0);
}

/// Called at each present of the title (its thread) with the number of submissions the host has begun so far. A slab left at
/// present F holds tables of lists recorded before it; the title submits a frame's lists before its present, and the line
/// returns present F+3 only after present F+2 was shown, which comes behind everything submitted before present F+1: so every
/// list that could read the slab has begun by present F+3 and is among the submissions counted then. (The count of submissions
/// the line holds but has not begun is not used: it carries presents and joined parts, and a leak in it would hold every slab.)
pub fn tick(submitted: u64) {
    let frame = FRAME.load(Relaxed) + 1;
    SUB_AT[(frame % 64) as usize].store(submitted, Relaxed);
    FRAME.store(frame, Release);
}

/// Calls that waited for the next slab (its lists had not run), and those of them that gave up and went to the title's
/// allocator, which puts the table in card memory.
pub fn busy() -> (u64, u64) {
    (WAITED.load(Relaxed), FELL.load(Relaxed))
}

/// Milliseconds the calls stood waiting for a slab, in all.
pub fn waited_ms() -> f64 {
    WAIT_US.load(Relaxed) as f64 / 1000.0
}

/// Whether `at` lies in a table that the title's allocator made for a call that gave up.
pub fn fallen(at: usize) -> bool {
    FALLEN.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(from, to)| at >= from && at < to)
}

enum SlabReady {
    Ready,
    WaitFrames,
    WaitGpu,
}

/// Whether slab `s` can be written again: never used, or left at least three presents ago and every submission counted at the
/// third present has finished (so each list that could read its tables has run).
fn ready(s: usize) -> SlabReady {
    let left = CLOSED[s].load(Relaxed);
    if left == NEVER {
        return SlabReady::Ready;
    }
    let now = FRAME.load(Acquire);
    let f = FINISHED.load(Relaxed);
    if now < left + 3 || f == 0 {
        return SlabReady::WaitFrames;
    }
    // (Its stamp is kept for 64 presents; after that the newest one is asked, which is later and so stricter.)
    let left = if now >= left + 64 { now - 3 } else { left };
    // SAFETY: `set_finished` stored a `fn() -> u64`.
    let finished = unsafe { std::mem::transmute::<usize, fn() -> u64>(f) }();
    if finished >= SUB_AT[((left + 3) % 64) as usize].load(Relaxed) {
        SlabReady::Ready
    } else {
        SlabReady::WaitGpu
    }
}

enum Take {
    /// The table's address, and the bytes to open before it is written (the ring came into another block).
    Hit(usize, Option<(usize, usize)>),
    WaitFrames,
    WaitGpu,
}

/// Takes `size` bytes from the current slab, or from the next one if it is ready (the cursor moves on, the slab left is stamped).
fn take(size: usize, lo: usize, slab: usize) -> Take {
    while LOCK.compare_exchange_weak(false, true, Acquire, Relaxed).is_err() {
        std::hint::spin_loop();
    }
    let mut cur = CUR.load(Relaxed);
    let mut pos = CURSOR.load(Relaxed);
    let res = if pos + size <= lo + (cur + 1) * slab {
        CURSOR.store(pos + size, Relaxed);
        Take::Hit(pos, entered(pos, size))
    } else {
        let next = (cur + 1) % SLABS;
        match ready(next) {
            SlabReady::Ready => {
                CLOSED[cur].store(FRAME.load(Relaxed), Relaxed);
                if next == 0 {
                    WRAPS.fetch_add(1, Relaxed);
                }
                // (Counted before a byte of the slab is handed out: a reader that sees the old count read the old tables.)
                LAPS[next].fetch_add(1, Release);
                cur = next;
                pos = lo + cur * slab;
                CUR.store(cur, Relaxed);
                CURSOR.store(pos + size, Relaxed);
                Take::Hit(pos, entered(pos, size))
            }
            SlabReady::WaitFrames => Take::WaitFrames,
            SlabReady::WaitGpu => Take::WaitGpu,
        }
    };
    LOCK.store(false, Release);
    res
}

/// Under the ring's lock: whether the table at `[at, at + size)` brings the ring into another block, and if so the
/// bytes to open: from the table's block to the end of the block after its last one.
fn entered(at: usize, size: usize) -> Option<(usize, usize)> {
    if OPENER.load(Relaxed) == 0 {
        return None;
    }
    let last = (at + size - 1) / OPEN_BLOCK;
    if FILLING.load(Relaxed) == last {
        return None;
    }
    FILLING.store(last, Relaxed);
    Some((at & !(OPEN_BLOCK - 1), ((last + 2) * OPEN_BLOCK).min(HI.load(Relaxed))))
}

/// The title's table allocation, replaced: `*out = alloc(count * descriptor size)`, any thread of the title.
///
/// # Safety
/// Called only by the title's code through the loader's hook: `out` is the title's own out pointer, 8 bytes.
pub unsafe extern "win64" fn tables(allocator: usize, out: *mut u64, count: u32) {
    // SAFETY: as this function's contract.
    unsafe { put(allocator, out, count, ORIG.load(Relaxed), CTX.load(Relaxed)) }
}

/// The second table allocation of the title (the compute context's), replaced the same way.
///
/// # Safety
/// As [`tables`].
pub unsafe extern "win64" fn tables2(allocator: usize, out: *mut u64, count: u32) {
    // SAFETY: as this function's contract.
    unsafe { put(allocator, out, count, ORIG2.load(Relaxed), CTX2.load(Relaxed)) }
}

/// Both entries: `orig` and `ctx` are the title's allocator that entry called and the offset it takes off its first argument.
unsafe fn put(allocator: usize, out: *mut u64, count: u32, orig: usize, ctx: usize) {
    // SAFETY: the title's own global, set by `set_image`.
    let inc = unsafe { (INC_AT.load(Relaxed) as *const u32).read_unaligned() };
    let size = count.wrapping_mul(inc) as usize;
    let lo = LO.load(Relaxed);
    let slab = SLAB.load(Relaxed);
    let mut waited_fell = false;
    if ON.load(Acquire) && size != 0 && size <= slab {
        let mut began: Option<std::time::Instant> = None;
        loop {
            match take(size, lo, slab) {
                Take::Hit(at, open) => {
                    let opener = OPENER.load(Relaxed);
                    if let Some((from, to)) = open
                        && opener != 0
                    {
                        // SAFETY: `set_opener` stored a `fn(usize, usize)`.
                        unsafe { std::mem::transmute::<usize, fn(usize, usize)>(opener)(from, to) };
                    }
                    if let Some(began) = began {
                        WAIT_US.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                    }
                    ALLOCS.fetch_add(1, Relaxed);
                    BYTES.fetch_add(size as u64, Relaxed);
                    // SAFETY: the title's out pointer.
                    unsafe { out.write_unaligned(at as u64) };
                    return;
                }
                Take::WaitFrames => {
                    // Three presents cannot pass while the current frame is still recording; fall back immediately.
                    FELL.fetch_add(1, Relaxed);
                    waited_fell = true;
                    break;
                }
                Take::WaitGpu => {
                    let frame = FRAME.load(Acquire);
                    if began.is_none() && FELL_FRAME.load(Relaxed) == frame {
                        FELL.fetch_add(1, Relaxed);
                        waited_fell = true;
                        break;
                    }
                    // The next slab is still read by lists not run. A table in the title's allocator would be card memory (the
                    // layer's CPU reads each record at 0.5 to 1.6 microseconds), so the thread waits a little first: the lists
                    // run on other threads and the wait ends with them. A bound keeps a thread that the lists wait for from a
                    // deadlock; past it the call goes to the title's allocator and is counted.
                    let began = *began.get_or_insert_with(|| {
                        WAITED.fetch_add(1, Relaxed);
                        std::time::Instant::now()
                    });
                    if began.elapsed() > WAIT_MOST {
                        FELL_FRAME.store(frame, Relaxed);
                        FELL.fetch_add(1, Relaxed);
                        WAIT_US.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                        waited_fell = true;
                        break;
                    }
                    std::thread::yield_now();
                }
            }
        }
    } else {
        PASSED.fetch_add(1, Relaxed);
    }
    // SAFETY: the title's own allocator, entered as its table allocation entered it (the context is the allocator less `CTX`).
    let made = unsafe {
        let call: extern "win64" fn(usize, u32, u32) -> usize = std::mem::transmute(orig);
        call(allocator.wrapping_sub(ctx), size as u32, inc)
    };
    if waited_fell {
        let mut fallen = FALLEN.lock().unwrap_or_else(|e| e.into_inner());
        if fallen.len() >= 1024 {
            fallen.remove(0);
        }
        fallen.push((made, made + size));
    }
    // SAFETY: the title's out pointer.
    unsafe { out.write_unaligned(made as u64) };
}

/// Called right after the title built its chunk records (single thread, nothing popped yet): the configured count is
/// put back and the records of the gap's chunks are marked taken. Keeps nothing, and leaves [`tables`] passing, if the
/// title's records are not as expected.
pub extern "win64" fn trimmed() {
    restore();
    let (lo, hi, image) = (LO.load(Relaxed), HI.load(Relaxed), IMAGE.load(Relaxed));
    if lo == 0 || image == 0 {
        return;
    }
    // A chunk is kept only when one was added for it.
    if grown() != hi - lo {
        STATUS.store(4, Relaxed);
        return;
    }
    let at = |key: &str| title::number(key).map(|rva| image + rva as usize);
    let (Some(area_at), Some(records_at), Some(count_at), Some(chunk_at)) =
        (at("r2.area_global"), at("r2.records_global"), at("r2.count_global"), at("r2.chunk_global"))
    else {
        return;
    };
    // SAFETY: the title's own globals, written by the call that just returned.
    let (area, records, count, chunk) = unsafe {
        ((area_at as *const usize).read_unaligned(), (records_at as *const usize).read_unaligned(), (count_at as *const u32).read_unaligned() as usize, (chunk_at as *const u32).read_unaligned() as usize)
    };
    let gap = hi - lo;
    if area != lo || records == 0 || chunk == 0 || !gap.is_multiple_of(chunk) || gap / chunk >= count {
        STATUS.store(2, Relaxed);
        return;
    }
    let n = gap / chunk;
    for i in 0..n {
        let record = records + i * 88;
        // SAFETY: record `i` of the array the title just made (88 bytes each): +0x10 its chunk's base, +0x18 what the pool
        // looks at (-1 free, -2 taken: a taken record is skipped by the pool's scan).
        unsafe {
            if ((record + 0x10) as *const usize).read_unaligned() != area + i * chunk {
                STATUS.store(3, Relaxed);
                // (The records marked so far stay taken: unused address space, as the gap would have been.)
                return;
            }
            ((record + 0x18) as *mut u64).write_unaligned(u64::MAX - 1);
        }
    }
    TRIMMED.store(n as u64, Relaxed);
    ON.store(true, Release);
    STATUS.store(1, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The count is raised by whole chunks of the gap, so that what the title budgets with is what is left to it.
    #[test]
    fn the_gap_is_added_to_the_chunk_count() {
        assert_eq!(grown_count(216, 0x2_0000, 16 << 20), Some(344));
        assert_eq!(grown_count(216, 0x2_0000, 8 << 20), Some(280));
        assert_eq!(grown_count(216, 0x3_0000, 1 << 20), None);
        assert_eq!(grown_count(0, 0x2_0000, 1 << 20), None);
        assert_eq!(grown_count(216, 0, 1 << 20), None);
        assert_eq!(grown_count(216, 0x2_0000, 0), None);
    }

    extern "win64" fn title_allocator(_: usize, _: u32, _: u32) -> usize {
        0x5555
    }

    /// The ring hands out table memory in order, aligned, inside the gap, wraps only over slabs whose lists have run, and
    /// sends the call to the title's allocator while the next slab is in use.
    #[test]
    fn the_ring_stays_inside_the_gap_and_waits_for_the_lists() {
        static INC: u32 = 32;
        static DONE: AtomicU64 = AtomicU64::new(u64::MAX);
        INC_AT.store(&raw const INC as usize, Relaxed);
        ORIG.store(title_allocator as *const () as usize, Relaxed);
        set_gap(0x10_0000, 0x10_0000 + 1000 * 32);
        set_finished(|| DONE.load(Relaxed));
        ON.store(true, Release);
        let mut last = 0u64;
        for i in 0..2500u32 {
            tick(u64::from(i));
            let mut at = 0u64;
            // SAFETY: a local out pointer.
            unsafe { tables(0, &raw mut at, 1 + i % 7) };
            assert!(at >= 0x10_0000 && at + u64::from((1 + i % 7) * 32) <= 0x10_0000 + 1000 * 32, "outside the gap: {at:#x}");
            assert_eq!(at % 32, 0);
            assert!(at != last || i == 0);
            last = at;
        }
        assert!(WRAPS.load(Relaxed) > 0);
        assert_eq!(busy(), (0, 0));
        // Every slab was entered at least once, a table is in the slab its address says, and an address outside the gap is in none.
        assert!((0..RING_SLABS).all(|s| lap(s) > 0));
        assert_eq!(slab_of(0x10_0000), Some(0));
        assert_eq!(slab_of(0x10_0000 - 1), None);
        assert_eq!(slab_of(0x10_0000 + 1000 * 32), None);
        let before = lap(3);
        assert_eq!(slab_of(0x10_0000 + 3 * SLAB.load(Relaxed)), Some(3));
        assert_eq!(lap(3), before);
        // The lists have not run: no slab is written again, the title's allocator answers.
        DONE.store(0, Relaxed);
        let mut at = 0u64;
        for _ in 0..50 {
            tick(1_000_000);
            // SAFETY: a local out pointer.
            unsafe { tables(0, &raw mut at, 4) };
        }
        assert_eq!(at, 0x5555);
        assert!(busy().1 > 0);
        ON.store(false, Release);
    }
}
