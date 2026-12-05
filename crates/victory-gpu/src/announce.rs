//! The writer census (`VICTORY_ANNOUNCE_CENSUS=<folder outside the repository>`, off by default, diagnostics builds
//! only): in one run, every place in the title's code that a hook would need to announce what the layer now finds by
//! watching, polling or reading again. Nothing is decided from it and nothing of the picture moves; it protects pages,
//! takes the fault, notes who it was and puts the protection back. Resolve the output with
//! `scripts/announce-resolve.py`.
//!
//! What is written, every 5 s, whole files (the run is killed, not left):
//! `writers.csv` (CPU writers of watched title memory), `descriptors.csv` (writers of the records
//! `VICTORY_THIN_VERIFY` found changed), `fences.csv` (fences and memory values waited on, signalled, stored),
//! `readers.csv` (CPU reads of memory the card wrote), `textures.csv` (texture creation, writes under
//! textures, map and free), `coverage.csv` (how much of each region was looked at) and `meta.csv`.
//! Code is written as offsets from the title's image; code outside it as `module+offset`.
//!
//! How the memory is covered. Only memory the layer watches is protected (what the write watch was asked about, plus
//! the pages named below): never a thread stack or other memory of the title's that nobody copies. Each tick (10 ms) a
//! few 64 KiB blocks are made read-only, a few the card wrote into no-access, and what the last tick made is put back;
//! the first write (or read) of each 4 KiB page of a block in a tick is noted. So a writer is seen with a chance that
//! grows with how often it writes: one that writes a page once in the run is seen only if the page was armed then.
//! Pages that hold a record THIN_VERIFY found changed or a value waited on are armed more often and re-armed after
//! each write (one instruction later), so other writers of the page do not hide the one wanted. Blocks the guards
//! protect report their faults too. `coverage.csv` says how many of the written blocks got a writer. Run it with
//! `VICTORY_NATIVE_R2=0` (the card's memory cannot be protected) and `VICTORY_LAND_ONLY_READ=0` (with it no read is
//! armed).
//!
//! Switches: `VICTORY_ANNOUNCE_BATCH` (blocks armed a tick, 64), `VICTORY_ANNOUNCE_READS=0` (no no-access arming),
//! `VICTORY_ANNOUNCE_GLOBALS=name=0xRVA,..` (title globals that hold region pointers; their values go into
//! `meta.csv`; the addresses are title facts and stay outside the tree).
//!
//! Where the bytes are: no byte is moved or copied. Hazard: a system call that writes into an armed page without the
//! runtime's notice ([`crate::watch::kernel_writing`]) fails; a diagnostics run only.
//!
//! Threads: faults are taken on whatever thread made them; the census thread arms and writes files. Lock order: the
//! guards, then the kernel writes ([`crate::watch::census_arming`]), then `ARMED`; a fault takes `ARMED` and
//! `BOOK` only, one at a time.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_POINTERS, IMAGE_NT_HEADERS64, IMAGE_RUNTIME_FUNCTION_ENTRY,
    RtlCaptureContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::{GetCurrentThreadId, GetCurrentThreadStackLimits};

const BLOCK: usize = 64 << 10;
const SMALL: usize = 4096;
const DEPTH: usize = 8;
/// Most distinct rows kept; past it new ones are counted as dropped.
const MOST_ROWS: usize = 400_000;
/// Single steps a sticky page gets in one tick.
const STEPS: u8 = 32;
const SINGLE_STEP: i32 = 0x8000_0004_u32 as i32;
const TRAP_FLAG: u32 = 0x100;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub(crate) enum Category {
    Writers,
    Descriptors,
    Fences,
    Readers,
    Textures,
}
const FILES: [(Category, &str); 5] = [
    (Category::Writers, "writers.csv"),
    (Category::Descriptors, "descriptors.csv"),
    (Category::Fences, "fences.csv"),
    (Category::Readers, "readers.csv"),
    (Category::Textures, "textures.csv"),
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    category: Category,
    what: &'static str,
    region: usize,
    rip: usize,
    stack: [usize; DEPTH],
}

#[derive(Clone, Copy)]
struct Row {
    count: u64,
    bytes: u64,
    first: usize,
    low: usize,
    high: usize,
    first_frame: u64,
    last_frame: u64,
    thread: u32,
}

#[derive(Default)]
struct Region {
    len: usize,
    kind: usize,
    write_combined: bool,
    sites: [usize; DEPTH],
}

#[derive(Default)]
struct Book {
    rows: HashMap<Key, Row>,
    dropped: u64,
    /// By base; kept after a free (the rows name them).
    regions: BTreeMap<usize, Region>,
    /// Blocks (by number) the write watch was asked about, those it found written (or a guard faulted in), those a
    /// writer was noted in, those the card wrote into, those ever armed.
    watched: BTreeSet<usize>,
    written: HashSet<usize>,
    seen: HashSet<usize>,
    card: BTreeSet<usize>,
    armed_once: HashSet<usize>,
    /// 4 KiB pages (by number) wanted: the records and values in them (address, bytes, whether a descriptor).
    wanted: BTreeMap<usize, Vec<(usize, usize, bool)>>,
}

/// A block armed this tick: the pages still armed (a bit each), what they were, what they are, whether sticky.
#[derive(Clone, Copy)]
struct Armed {
    pages: u16,
    was: u32,
    now: u32,
    sticky: bool,
    steps: u8,
}

static ON: AtomicBool = AtomicBool::new(false);
static DIR: OnceLock<PathBuf> = OnceLock::new();
static IMAGE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_END: AtomicUsize = AtomicUsize::new(0);
static BOOK: Mutex<Option<Book>> = Mutex::new(None);
static ARMED: Mutex<Option<HashMap<usize, Armed>>> = Mutex::new(None);
static ARMED_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Blocks put back in the last tick: a fault already on its way there is answered by trying again.
static LATE: Mutex<Option<HashSet<usize>>> = Mutex::new(None);
/// Ticks, faults taken, blocks armed, blocks not armed (guarded, not plain read-write, not committed), single steps.
static COUNT: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

thread_local! {
    /// The page to protect again at the next single step, with its protection.
    static AGAIN: Cell<(usize, u32)> = const { Cell::new((0, 0)) };
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// Whether the census runs.
#[inline]
pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn book(f: impl FnOnce(&mut Book)) {
    f(locked(&BOOK).get_or_insert_with(Book::default));
}

/// The title's image is at `base` (the runtime's launch): the census starts if asked for.
pub(crate) fn start(base: usize) {
    let Some(dir) =
        std::env::var_os("VICTORY_ANNOUNCE_CENSUS").filter(|v| !v.is_empty() && v != "0")
    else {
        return;
    };
    if !begin(Path::new(&dir), base) {
        return;
    }
    let batch = crate::switch::parsed("VICTORY_ANNOUNCE_BATCH")
        .unwrap_or(64usize)
        .clamp(1, 4096);
    // A piece left on the card is no-access by `crate::lazy`: arming reads beside it could take that protection off.
    let reads = std::env::var_os("VICTORY_ANNOUNCE_READS").is_none_or(|v| v != "0")
        && !crate::switch::on("VICTORY_LAND_ONLY_READ");
    let spawned = std::thread::Builder::new()
        .name("victory-announce".into())
        .spawn(move || {
            let mut cursor = Cursors::default();
            let mut flushed = std::time::Instant::now();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(10));
                tick(&mut cursor, batch, reads);
                if flushed.elapsed().as_secs() >= 5 {
                    flush();
                    flushed = std::time::Instant::now();
                }
            }
        });
    match spawned {
        Ok(_) => {
            tracing::warn!(dir = %Path::new(&dir).display(), batch, reads, id = "E-GPU-ANNOUNCE-CENSUS-ON", "writer census on: pages are protected to see who touches them")
        }
        Err(_) => ON.store(false, Relaxed),
    }
}

fn begin(dir: &Path, base: usize) -> bool {
    if std::fs::create_dir_all(dir).is_err() || DIR.set(dir.to_path_buf()).is_err() {
        return false;
    }
    IMAGE.store(base, Relaxed);
    // SAFETY: the headers of an image mapped at `base`.
    let size = unsafe { nt(base).map_or(0, |h| h.OptionalHeader.SizeOfImage as usize) };
    IMAGE_END.store(base + size, Relaxed);
    book(|_| {});
    crate::watch::install();
    ON.store(true, Relaxed);
    true
}

/// # Safety
/// `base` is 0 or a mapped image's.
unsafe fn nt<'a>(base: usize) -> Option<&'a IMAGE_NT_HEADERS64> {
    if base == 0 {
        return None;
    }
    // SAFETY: by the caller; the offset of the headers is at 0x3c.
    unsafe {
        let at = base + (base as *const u8).add(0x3c).cast::<u32>().read_unaligned() as usize;
        Some(&*(at as *const IMAGE_NT_HEADERS64))
    }
}

/// The title image's unwind entry for `pc` (the loader maps it itself, so the system may not know it).
fn entry_of(pc: usize) -> Option<*const IMAGE_RUNTIME_FUNCTION_ENTRY> {
    let base = IMAGE.load(Relaxed);
    // SAFETY: the title image's headers.
    let headers = unsafe { nt(base) }?;
    let table = headers.OptionalHeader.DataDirectory[3];
    let n = table.Size as usize / size_of::<IMAGE_RUNTIME_FUNCTION_ENTRY>();
    if n == 0 {
        return None;
    }
    // SAFETY: the exception directory of the mapped image, sorted by begin.
    let all = unsafe {
        std::slice::from_raw_parts(
            (base + table.VirtualAddress as usize) as *const IMAGE_RUNTIME_FUNCTION_ENTRY,
            n,
        )
    };
    let rva = u32::try_from(pc.checked_sub(base)?).ok()?;
    let i = all
        .partition_point(|e| e.BeginAddress <= rva)
        .checked_sub(1)?;
    (rva < all[i].EndAddress).then(|| &all[i] as *const _)
}

fn in_title(pc: usize) -> bool {
    pc >= IMAGE.load(Relaxed) && pc < IMAGE_END.load(Relaxed)
}

#[repr(align(16))]
struct Aligned(CONTEXT);

/// The title's return addresses above `context` (its own `Rip` left out). If unwinding finds none, the stack is
/// searched for addresses in the image (a guess, but better than nothing).
fn stack_of(context: &CONTEXT) -> [usize; DEPTH] {
    let mut out = [0usize; DEPTH];
    let mut n = 0;
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: two out pointers for our own thread.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    // SAFETY: plain data, copied to be walked.
    let mut c = Aligned(unsafe { std::ptr::read(context) });
    let mut first = true;
    for _ in 0..64 {
        let (pc, rsp) = (c.0.Rip as usize, c.0.Rsp as usize);
        if pc == 0 || rsp < low || rsp + 8 > high || n == DEPTH {
            break;
        }
        if !first && in_title(pc) {
            out[n] = pc;
            n += 1;
        }
        first = false;
        let mut image = 0u64;
        let entry = if in_title(pc) {
            image = IMAGE.load(Relaxed) as u64;
            entry_of(pc).unwrap_or(std::ptr::null())
        } else {
            // SAFETY: a lookup by address.
            unsafe { RtlLookupFunctionEntry(pc as u64, &mut image, std::ptr::null_mut()) }
                .cast_const()
        };
        if entry.is_null() {
            // A leaf: its return address is on top of the stack.
            // SAFETY: inside this thread's stack.
            c.0.Rip = unsafe { (rsp as *const u64).read() };
            c.0.Rsp += 8;
        } else {
            let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
            // SAFETY: `entry` belongs to `image` and covers `pc`; the context is our copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    pc as u64,
                    entry,
                    &mut c.0,
                    &mut data,
                    &mut frame,
                    std::ptr::null_mut(),
                )
            };
        }
    }
    if n == 0 {
        let mut at = context.Rsp as usize & !7;
        while at >= low && at + 8 <= high && at < context.Rsp as usize + 2048 && n < DEPTH {
            // SAFETY: inside this thread's stack.
            let v = unsafe { (at as *const usize).read() };
            if in_title(v) {
                out[n] = v;
                n += 1;
            }
            at += 8;
        }
    }
    out
}

fn here() -> [usize; DEPTH] {
    // SAFETY: plain data filled in by the call.
    let mut c: Aligned = Aligned(unsafe { std::mem::zeroed() });
    // SAFETY: our own context.
    unsafe { RtlCaptureContext(&mut c.0) };
    stack_of(&c.0)
}

fn region_of(book: &Book, at: usize) -> usize {
    book.regions
        .range(..=at)
        .next_back()
        .filter(|&(&base, r)| at < base + r.len)
        .map_or(0, |(&base, _)| base)
}

fn add(
    category: Category,
    what: &'static str,
    rip: usize,
    stack: [usize; DEPTH],
    at: usize,
    bytes: usize,
) {
    let frame = crate::frame::current();
    // SAFETY: no arguments.
    let thread = unsafe { GetCurrentThreadId() };
    book(|b| {
        let key = Key {
            category,
            what,
            region: region_of(b, at),
            rip,
            stack,
        };
        if b.rows.len() >= MOST_ROWS && !b.rows.contains_key(&key) {
            b.dropped += 1;
            return;
        }
        let row = b.rows.entry(key).or_insert(Row {
            count: 0,
            bytes: 0,
            first: at,
            low: at,
            high: at,
            first_frame: frame,
            last_frame: frame,
            thread,
        });
        row.count += 1;
        row.bytes += bytes as u64;
        row.low = row.low.min(at);
        row.high = row.high.max(at);
        row.last_frame = frame;
    });
}

/// An event of the title's calls (not a fault), with who called. `at`: the address or object it is about.
pub(crate) fn event(category: Category, what: &'static str, at: usize, bytes: usize) {
    if on() {
        add(category, what, 0, here(), at, bytes);
    }
}

/// [`event`] for calls made many thousand times a frame: one in 64 is noted.
pub(crate) fn sampled(category: Category, what: &'static str, at: usize, bytes: usize) {
    thread_local! { static N: Cell<u32> = const { Cell::new(0) }; }
    if on()
        && N.with(|n| {
            n.set(n.get().wrapping_add(1));
            n.get() % 64 == 0
        })
    {
        add(category, what, 0, here(), at, bytes);
    }
}

/// Title memory was given by the runtime (`kind`: 0 virtual, 1 alloc, 2 mapped pages).
pub(crate) fn region(kind: usize, at: usize, len: usize) {
    if !on() || at == 0 || len == 0 {
        return;
    }
    let sites = here();
    book(|b| {
        // A commit or a page map inside memory already known is that memory's, not a region of its own (the title
        // maps tens of thousands of single pages).
        let outer = region_of(b, at);
        if outer != 0 && outer != at {
            return;
        }
        let r = b.regions.entry(at).or_default();
        r.len = r.len.max(len);
        r.kind = kind;
        r.sites = sites;
    });
    if crate::descriptor::host::spanned(at, len) {
        add(Category::Textures, "map under textures", 0, sites, at, len);
    }
}

pub(crate) fn write_combined(at: usize, len: usize) {
    if on() {
        book(|b| {
            let outer = region_of(b, at);
            let r = b
                .regions
                .entry(if outer == 0 { at } else { outer })
                .or_default();
            r.len = r.len.max(len);
            r.write_combined = true;
        });
    }
}

/// Title memory is about to be mapped anew, unmapped or freed: nothing of ours stays armed there.
pub(crate) fn gone(at: usize, len: usize) {
    if !on() {
        return;
    }
    let len = len.max(1);
    disarm(at, len);
    if crate::descriptor::host::spanned(at, len) {
        add(
            Category::Textures,
            "unmap or free under textures",
            0,
            here(),
            at,
            len,
        );
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len) / BLOCK);
    book(|b| {
        for set in [&mut b.watched, &mut b.card] {
            let hit: Vec<usize> = set.range(first..last).copied().collect();
            for block in hit {
                set.remove(&block);
            }
        }
        let hit: Vec<usize> = b
            .wanted
            .range(at / SMALL..at.saturating_add(len) / SMALL)
            .map(|(&p, _)| p)
            .collect();
        for page in hit {
            b.wanted.remove(&page);
        }
    });
}

/// The write watch was asked about blocks `[first, last)` and found `written`.
pub(crate) fn asked(first: usize, last: usize, written: &[(usize, u16)]) {
    if on() {
        book(|b| {
            for block in first..last {
                b.watched.insert(block);
            }
            b.written.extend(written.iter().map(|&(block, _)| block));
        });
    }
}

/// What shaders wrote (or a bottom-of-pipe value write) goes into `[at, at + len)`.
pub(crate) fn card_wrote(at: usize, len: usize) {
    if on() && len != 0 {
        disarm(at, len);
        book(|b| {
            for block in at / BLOCK..=(at + len - 1) / BLOCK {
                b.card.insert(block);
            }
        });
    }
}

/// The runtime is about to write title memory, or have the kernel write it.
pub(crate) fn told(what: &'static str, at: usize, len: usize) {
    if on() && len != 0 {
        disarm(at, len);
        let stack = here();
        add(Category::Writers, what, 0, stack, at, len);
        if crate::descriptor::host::spanned(at, len) {
            add(Category::Textures, what, 0, stack, at, len);
        }
    }
}

fn want(at: usize, len: usize, descriptor: bool) {
    book(|b| {
        let list = b.wanted.entry(at / SMALL).or_default();
        if list.len() < 256 && !list.iter().any(|w| w.0 == at) {
            list.push((at, len, descriptor));
        }
    });
}

/// THIN_VERIFY found the descriptor record at `at` changed: its next writers are wanted.
pub(crate) fn record_changed(at: usize) {
    if on() {
        want(at, 32, true);
        add(
            Category::Descriptors,
            "record found changed",
            0,
            [0; DEPTH],
            at,
            32,
        );
    }
}

/// A list or queue waits for the memory value at `at`.
pub(crate) fn value_waited(at: usize, len: usize) {
    if on() && at != 0 {
        want(at, len, false);
        add(
            Category::Fences,
            "list waits for a memory value",
            0,
            here(),
            at,
            len,
        );
    }
}

/// A list stores a value at `at` at the bottom of the pipe.
pub(crate) fn value_stored(at: usize, len: usize) {
    if on() && at != 0 {
        add(Category::Fences, "list stores a value", 0, here(), at, len);
        card_wrote(at, len);
    }
}

/// The bytes a faulting instruction writes, where it can be told (0: not known).
fn width(context: &CONTEXT) -> (usize, bool) {
    let mut code = [0u8; 15];
    let rip = context.Rip as usize;
    let n = code.len().min(SMALL - rip % SMALL).max(1);
    let all = crate::host::read_into(rip as *const u8, &mut code);
    if !all && !crate::host::read_into(rip as *const u8, &mut code[..n]) {
        return (0, false);
    }
    // rep movs / stos: what is left in rcx.
    let mut i = 0;
    let (mut rep, mut wide, mut half) = (false, false, false);
    while i < 4 {
        match code[i] {
            0xf3 | 0xf2 => rep = true,
            0x66 => half = true,
            b if b & 0xf0 == 0x40 => wide = b & 8 != 0,
            _ => break,
        }
        i += 1;
    }
    if rep && matches!(code[i], 0xa4 | 0xa5 | 0xaa | 0xab) {
        let unit = if code[i] & 1 == 0 {
            1
        } else if wide {
            8
        } else if half {
            2
        } else {
            4
        };
        return ((context.Rcx as usize).saturating_mul(unit), true);
    }
    (crate::titlewrite::store_size(&code, context), false)
}

fn note_access(context: &CONTEXT, at: usize, write: bool) {
    let rip = context.Rip as usize;
    let stack = stack_of(context);
    let (bytes, _) = if write { width(context) } else { (0, false) };
    let page = at / SMALL;
    let mut record = false;
    let mut value = false;
    let mut card = false;
    book(|b| {
        let block = at / BLOCK;
        card = b.card.contains(&block);
        if write {
            b.written.insert(block);
            b.seen.insert(block);
        }
        // A store that begins below a wanted record can still cover it.
        for &(w, len, descriptor) in b.wanted.get(&page).map_or(&[][..], Vec::as_slice) {
            if write && at < w + len && at + bytes.max(1) > w {
                record |= descriptor;
                value |= !descriptor;
            }
        }
    });
    if !write {
        add(
            Category::Readers,
            if card {
                "read of card-written memory"
            } else {
                "read"
            },
            rip,
            stack,
            at,
            0,
        );
        return;
    }
    add(Category::Writers, "write", rip, stack, at, bytes);
    if record {
        add(
            Category::Descriptors,
            "rewrites a changed record",
            rip,
            stack,
            at,
            bytes,
        );
    }
    if value {
        add(
            Category::Fences,
            "CPU stores a value waited on",
            rip,
            stack,
            at,
            bytes,
        );
    }
    if crate::descriptor::host::spanned(at, bytes.max(1)) {
        add(
            Category::Textures,
            "write under textures",
            rip,
            stack,
            at,
            bytes,
        );
    }
}

fn protection(at: usize) -> Option<(u32, usize)> {
    // SAFETY: plain data filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer; any address may be asked.
    let ok = unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } != 0;
    (ok && m.State == MEM_COMMIT).then(|| (m.Protect, m.BaseAddress as usize + m.RegionSize - at))
}

fn protect(at: usize, len: usize, to: u32) -> bool {
    let mut was = 0;
    // SAFETY: a change of protection of memory that was queried; failure is answered.
    unsafe { VirtualProtect(at as *const _, len, to, &mut was) != 0 }
}

/// Puts back the pages of `a` still armed, but only where the protection is still what we set (a guard or anybody else
/// who changed it since keeps theirs).
fn put_back(block: usize, a: &Armed) {
    if crate::watch::census_guarded(block) {
        return;
    }
    for i in 0..BLOCK / SMALL {
        let at = block * BLOCK + i * SMALL;
        if a.pages & 1 << i != 0 && protection(at).is_some_and(|(p, _)| p == a.now) {
            protect(at, SMALL, a.was);
        }
    }
}

/// Nothing stays armed in `[at, at + len)`.
fn disarm(at: usize, len: usize) {
    if ARMED_COUNT.load(Relaxed) == 0 {
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let mut armed = locked(&ARMED);
    let Some(armed) = armed.as_mut() else { return };
    let hit: Vec<usize> = armed
        .keys()
        .copied()
        .filter(|b| (first..last).contains(b))
        .collect();
    for block in hit {
        if let Some(a) = armed.remove(&block) {
            put_back(block, &a);
            locked(&LATE).get_or_insert_with(HashSet::new).insert(block);
        }
    }
    ARMED_COUNT.store(armed.len(), Relaxed);
}

/// The access violation in `info`, if it is on a page we armed: noted, the page put back, and true (try again).
/// Called by the write watch's handler before anything else looks. A fault of a guarded block is left to it.
pub(crate) fn fault(info: *mut EXCEPTION_POINTERS) -> bool {
    if !on() || INSIDE.get() {
        return false;
    }
    // SAFETY: the system's records of the exception being dispatched.
    let (r, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    let (write, at) = (r.ExceptionInformation[0] == 1, r.ExceptionInformation[1]);
    let (block, bit) = (at / BLOCK, 1u16 << (at % BLOCK / SMALL));
    let taken = {
        let mut armed = locked(&ARMED);
        let Some(armed) = armed.as_mut() else {
            return false;
        };
        match armed.get_mut(&block) {
            Some(a) if a.pages & bit != 0 => {
                if crate::watch::census_guarded(block) {
                    a.pages &= !bit;
                    return false;
                }
                // A read of a read-only page, or a write where it could not be written before, is not ours.
                if (!write && a.now != PAGE_NOACCESS) || (write && a.was & 0xff != PAGE_READWRITE) {
                    return false;
                }
                let page = at & !(SMALL - 1);
                if !protect(page, SMALL, a.was) {
                    return false;
                }
                let again = a.sticky && write && a.steps < STEPS && !width(context).1;
                if again {
                    a.steps += 1;
                } else {
                    a.pages &= !bit;
                }
                Some(again.then_some((page, a.now)))
            }
            _ => None,
        }
    };
    let Some(again) = taken else {
        // Put back between the access and now: try again if it can be done.
        let late = locked(&LATE).as_ref().is_some_and(|l| l.contains(&block));
        return late
            && protection(at).is_some_and(|(p, _)| {
                if write {
                    p & 0xff == PAGE_READWRITE
                } else {
                    p & 0xff != PAGE_NOACCESS
                }
            });
    };
    COUNT[1].fetch_add(1, Relaxed);
    INSIDE.set(true);
    note_access(context, at, write);
    INSIDE.set(false);
    if let Some(again) = again {
        AGAIN.set(again);
        context.EFlags |= TRAP_FLAG;
    }
    true
}

/// A single step after a write to a sticky page: protected again. True if it was ours.
pub(crate) fn stepped(info: *mut EXCEPTION_POINTERS) -> bool {
    // SAFETY: the system's records of the exception being dispatched.
    let (r, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if r.ExceptionCode != SINGLE_STEP {
        return false;
    }
    let (page, now) = AGAIN.replace((0, 0));
    if page == 0 {
        return false;
    }
    // Only while the block is still armed: after a tick it was put back for good.
    if locked(&ARMED)
        .as_ref()
        .is_some_and(|a| a.contains_key(&(page / BLOCK)))
    {
        protect(page, SMALL, now);
        COUNT[4].fetch_add(1, Relaxed);
    }
    context.EFlags &= !TRAP_FLAG;
    true
}

/// A write the guards took (the block is theirs; they put it back): noted.
pub(crate) fn guard_fault(context: &CONTEXT, at: usize) {
    if on() && !INSIDE.get() {
        INSIDE.set(true);
        note_access(context, at, true);
        // A view block the write watch is never asked about is swept too, while the guards leave it open.
        book(|b| {
            b.watched.insert(at / BLOCK);
        });
        INSIDE.set(false);
    }
}

#[derive(Default)]
struct Cursors {
    watched: usize,
    card: usize,
    wanted: usize,
    odd: bool,
}

fn next(set: &BTreeSet<usize>, cursor: &mut usize, n: usize, out: &mut Vec<usize>) {
    let n = n.min(set.len());
    let mut took: Vec<usize> = set.range(*cursor..).take(n).copied().collect();
    let left = n - took.len();
    took.extend(set.iter().take(left).copied());
    if let Some(&last) = took.last() {
        *cursor = last + 1;
    }
    out.extend(took);
}

/// Puts the last tick's pages back and arms the next.
fn tick(cursor: &mut Cursors, batch: usize, reads: bool) {
    COUNT[0].fetch_add(1, Relaxed);
    {
        // (`ARMED` before `LATE`, as in [`disarm`].)
        let mut armed = locked(&ARMED);
        let mut late = locked(&LATE);
        let late = late.get_or_insert_with(HashSet::new);
        late.clear();
        for (block, a) in armed.get_or_insert_with(HashMap::new).drain() {
            put_back(block, &a);
            late.insert(block);
        }
        ARMED_COUNT.store(0, Relaxed);
    }
    cursor.odd = !cursor.odd;
    // (block, pages, no-access, sticky)
    let mut plan: Vec<(usize, u16, bool, bool)> = Vec::new();
    book(|b| {
        // Wanted pages every other tick, so the plain sweep also reaches their blocks.
        if cursor.odd {
            let pages: Vec<usize> = b
                .wanted
                .range(cursor.wanted..)
                .map(|(&p, _)| p)
                .take(batch)
                .collect();
            if pages.len() < batch {
                cursor.wanted = 0;
            } else {
                cursor.wanted = pages[pages.len() - 1] + 1;
            }
            let mut by: BTreeMap<usize, u16> = BTreeMap::new();
            for p in pages {
                *by.entry(p * SMALL / BLOCK).or_default() |= 1 << (p % (BLOCK / SMALL));
            }
            plan.extend(
                by.into_iter()
                    .map(|(block, pages)| (block, pages, false, true)),
            );
        }
        let mut blocks = Vec::new();
        if reads {
            next(&b.card, &mut cursor.card, (batch / 4).max(1), &mut blocks);
            plan.extend(blocks.drain(..).map(|block| (block, u16::MAX, true, false)));
        }
        next(&b.watched, &mut cursor.watched, batch, &mut blocks);
        plan.extend(
            blocks
                .into_iter()
                .map(|block| (block, u16::MAX, false, false)),
        );
    });
    let mut done = Vec::new();
    crate::watch::census_arming(|free| {
        let mut armed = locked(&ARMED);
        let armed = armed.get_or_insert_with(HashMap::new);
        for &(block, pages, no_access, sticky) in &plan {
            if armed.contains_key(&block) {
                continue;
            }
            let at = block * BLOCK;
            let found = protection(at);
            // Only plain read-write memory, all of the block alike: never a guard's, a lazy piece or code.
            let Some((was, _)) = found
                .filter(|&(p, len)| p & 0xff == PAGE_READWRITE && p & 0x100 == 0 && len >= BLOCK)
            else {
                COUNT[3].fetch_add(1, Relaxed);
                continue;
            };
            if !free(block) {
                COUNT[3].fetch_add(1, Relaxed);
                continue;
            }
            let now = if no_access {
                PAGE_NOACCESS
            } else {
                PAGE_READONLY | was & 0x600
            };
            // No-access takes no caching bits.
            let ok = if pages == u16::MAX {
                protect(at, BLOCK, now)
            } else {
                (0..BLOCK / SMALL)
                    .filter(|i| pages & 1 << i != 0)
                    .all(|i| protect(at + i * SMALL, SMALL, now))
            };
            if ok {
                armed.insert(
                    block,
                    Armed {
                        pages,
                        was,
                        now,
                        sticky,
                        steps: 0,
                    },
                );
                done.push(block);
                ARMED_COUNT.store(armed.len(), Relaxed);
            }
        }
    });
    COUNT[2].fetch_add(done.len() as u64, Relaxed);
    book(|b| b.armed_once.extend(done));
}

fn code_name(pc: usize, names: &mut HashMap<usize, String>) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    if pc == 0 {
        return String::new();
    }
    if in_title(pc) {
        return format!("{:#x}", pc - IMAGE.load(Relaxed));
    }
    let mut module = std::ptr::null_mut();
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    // SAFETY: a lookup by address, no reference taken.
    if unsafe { GetModuleHandleExW(flags, pc as *const u16, &mut module) } == 0 {
        // The runtime's stubs and thunks.
        return format!("stub+{pc:#x}");
    }
    let name = names.entry(module as usize).or_insert_with(|| {
        let mut path = [0u16; 512];
        // SAFETY: a buffer of that length.
        let n =
            unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
        let path = String::from_utf16_lossy(&path[..n]);
        path.rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_owned()
    });
    format!("{name}+{:#x}", pc - module as usize)
}

fn save(dir: &Path, name: &str, text: &str) {
    let part = dir.join(format!("{name}.part"));
    if std::fs::write(&part, text)
        .and_then(|()| std::fs::rename(&part, dir.join(name)))
        .is_err()
    {
        tracing::debug!(name, "writer census: not written");
    }
}

/// Writes all the files anew.
fn flush() {
    let Some(dir) = DIR.get() else { return };
    let base = IMAGE.load(Relaxed);
    // Taken out under the lock, formatted outside it: a fault must not wait for the file.
    let (rows, regions, coverage, dropped, sets) = {
        let guard = locked(&BOOK);
        let Some(b) = guard.as_ref() else { return };
        let rows: Vec<(Key, Row)> = b.rows.iter().map(|(&k, &r)| (k, r)).collect();
        let regions: Vec<(usize, usize, usize, bool, [usize; DEPTH])> = b
            .regions
            .iter()
            .map(|(&at, r)| (at, r.len, r.kind, r.write_combined, r.sites))
            .collect();
        // By region of the block's first byte: watched, written, written and with a writer, ever armed, card-written.
        let mut coverage: BTreeMap<usize, [u64; 5]> = BTreeMap::new();
        for block in b
            .watched
            .iter()
            .chain(b.written.iter().filter(|b2| !b.watched.contains(b2)))
        {
            let c = coverage.entry(region_of(b, block * BLOCK)).or_default();
            c[0] += u64::from(b.watched.contains(block));
            c[1] += u64::from(b.written.contains(block));
            c[2] += u64::from(b.written.contains(block) && b.seen.contains(block));
            c[3] += u64::from(b.armed_once.contains(block));
            c[4] += u64::from(b.card.contains(block));
        }
        (
            rows,
            regions,
            coverage,
            b.dropped,
            [b.watched.len(), b.card.len(), b.wanted.len()],
        )
    };
    let mut names = HashMap::new();
    for (category, file) in FILES {
        let mut out = String::from(
            "what,region,rip,stack,count,bytes,first,low,high,first_frame,last_frame,thread\n",
        );
        let mut mine: Vec<&(Key, Row)> = rows
            .iter()
            .filter(|(k, _)| k.category == category)
            .collect();
        mine.sort_by_key(|(_, r)| std::cmp::Reverse(r.count));
        for (k, r) in mine {
            let stack: Vec<String> = k
                .stack
                .iter()
                .filter(|&&p| p != 0)
                .map(|&p| code_name(p, &mut names))
                .collect();
            let _ = writeln!(
                out,
                "{},{:#x},{},{},{},{},{:#x},{:#x},{:#x},{},{},{}",
                k.what,
                k.region,
                code_name(k.rip, &mut names),
                stack.join(";"),
                r.count,
                r.bytes,
                r.first,
                r.low,
                r.high,
                r.first_frame,
                r.last_frame,
                r.thread
            );
        }
        save(dir, file, &out);
    }
    let mut out = String::from(
        "region,bytes,kind,write_combined,allocated_by,watched_blocks,written_blocks,written_with_writer,armed_blocks,card_blocks\n",
    );
    for (at, len, kind, wc, sites) in regions {
        let c = coverage.get(&at).copied().unwrap_or_default();
        let stack: Vec<String> = sites
            .iter()
            .filter(|&&p| p != 0)
            .map(|&p| code_name(p, &mut names))
            .collect();
        let kind = ["virtual", "alloc", "pages"]
            .get(kind)
            .copied()
            .unwrap_or("?");
        let _ = writeln!(
            out,
            "{at:#x},{len},{kind},{},{},{},{},{},{},{}",
            u8::from(wc),
            stack.join(";"),
            c[0],
            c[1],
            c[2],
            c[3],
            c[4]
        );
    }
    if let Some(c) = coverage.get(&0) {
        let _ = writeln!(
            out,
            "0x0,0,none,0,,{},{},{},{},{}",
            c[0], c[1], c[2], c[3], c[4]
        );
    }
    save(dir, "coverage.csv", &out);
    let mut out = format!(
        "key,value\nimage_base,{base:#x}\nframe,{}\nrows_dropped,{dropped}\n",
        crate::frame::current()
    );
    for (name, v) in [
        "ticks",
        "faults",
        "blocks_armed",
        "blocks_not_armed",
        "single_steps",
    ]
    .iter()
    .zip(&COUNT)
    {
        let _ = writeln!(out, "{name},{}", v.load(Relaxed));
    }
    let _ = writeln!(
        out,
        "watched_blocks,{}\ncard_blocks,{}\nwanted_pages,{}",
        sets[0], sets[1], sets[2]
    );
    if let Some(area) = crate::native_r2::area() {
        let _ = writeln!(out, "chunk_area,{:#x}..{:#x}", area.start, area.end);
    }
    for one in std::env::var("VICTORY_ANNOUNCE_GLOBALS")
        .unwrap_or_default()
        .split(',')
    {
        if let Some((name, rva)) = one.split_once('=')
            && let Ok(rva) = usize::from_str_radix(rva.trim().trim_start_matches("0x"), 16)
        {
            let mut raw = [0u8; 8];
            if crate::host::read_into((base + rva) as *const u8, &mut raw) {
                let _ = writeln!(out, "global_{},{:#x}", name.trim(), u64::from_le_bytes(raw));
            }
        }
    }
    save(dir, "meta.csv", &out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree};

    /// On memory of our own, with the test binary standing for the title's image: two writes to a wanted page and a
    /// write and a read elsewhere are each noted with their code, the bytes arrive, and nothing stays protected.
    #[test]
    fn writers_and_readers_of_our_own_memory_are_noted() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        // SAFETY: our own module.
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let dir = tempfile::tempdir().unwrap();
        assert!(begin(dir.path(), base));
        // SAFETY: four blocks of our own.
        let at = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4 * BLOCK,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as usize;
        assert!(at != 0);
        region(0, at, 4 * BLOCK);
        asked(at / BLOCK, at / BLOCK + 1, &[]);
        card_wrote(at + BLOCK, SMALL);
        record_changed(at + 2 * BLOCK + 64);
        let mut cursor = Cursors::default();
        tick(&mut cursor, 8, true);
        assert_eq!(protection(at).unwrap().0, PAGE_READONLY);
        // SAFETY: our memory; the handler gives the access back.
        unsafe {
            (at as *mut u32).write_volatile(1);
            ((at + BLOCK) as *const u32).read_volatile();
            ((at + 2 * BLOCK) as *mut u64).write_volatile(2);
            ((at + 2 * BLOCK + 64) as *mut u64).write_volatile(3);
            assert_eq!((at as *const u32).read_volatile(), 1);
            assert_eq!(((at + 2 * BLOCK + 64) as *const u64).read_volatile(), 3);
        }
        flush();
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        let (writers, readers, descriptors) = (
            read("writers.csv"),
            read("readers.csv"),
            read("descriptors.csv"),
        );
        assert!(writers.lines().count() >= 3, "{writers}");
        assert!(readers.contains("read of card-written memory"), "{readers}");
        assert!(
            descriptors.contains("rewrites a changed record"),
            "{descriptors}"
        );
        let row = writers.lines().nth(1).unwrap();
        assert!(
            row.split(',').nth(2).unwrap().starts_with("0x"),
            "no code for {row}"
        );
        assert!(
            !row.split(',').nth(3).unwrap().is_empty(),
            "no stack for {row}"
        );
        disarm(at, 4 * BLOCK);
        for block in 0..3 {
            assert_eq!(protection(at + block * BLOCK).unwrap().0, PAGE_READWRITE);
        }
        ON.store(false, Relaxed);
        // SAFETY: ours, released once.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}
