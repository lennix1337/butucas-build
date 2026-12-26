//! How full the title's own fixed pools get in a session, said in the log. Read from its code; the job contexts have
//! been seen all in use (3 of 3) in our runs, and that pool alone is made larger ([`enlarge_job_contexts`]).
//!
//! What the title does when one has no room:
//! - job contexts (one for each batch of a parallel loop still running) and a pool of 304-byte objects: the take
//!   traps (`int3`) and the run ends;
//! - 24 pools of records that shaders read: the record keeps no slot and is tried again at its next rebuild; on the
//!   path that looks again under the lock it also stores a meaningless slot number, which the next rebuild frees;
//! - record sets (a typed list of parameters): the capacity is kept in 16 bits and the step that grows a set does not
//!   look, so a set past 65535 bytes writes outside its memory.
//!
//! The 48-byte draw records are grown and given a safe end by `record_room`; their mark is printed here.
//!
//! Where the bytes are: the pools' headers, free-list links and state bytes are the title's PC memory. A thread of
//! ours copies them every two seconds through `ReadProcessMemory` (a few hundred KB; nothing goes to the card).
//! The patches: in the growth of a record set, which runs when a set is given a larger block and not at a push, and in
//! the maker of the job contexts, once at start.
//!
//! How sure a mark is:
//! - job contexts and objects: exact. The free list is a stack laid out in order and a slot keeps its first link
//!   until it is taken for the first time, so the highest slot ever taken is the most ever in use at once (a slot's
//!   link can read as the first one again after a thousand reuses or more; the mark kept from earlier samples
//!   covers that);
//! - record pools: the most a sample saw, a floor;
//! - record sets: the largest capacity a growth gave. The title's compaction writes the capacity too and does not pass
//!   the stub: a set with 0xff00 bytes in use or more can be cut to 0 there, so the line says a set near that already.
//!
//! The places are the title's facts (`title.toml`, `pool_marks.*`): for each pool an instruction that names its
//! global relative to itself (`rva`, `expect`), and the two stores of a record set's growth. Nothing is watched
//! or patched unless every one of them holds its bytes.

use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering, Ordering::Relaxed};
use std::time::{Duration, Instant};

use victory_core::title;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const SAMPLE: Duration = Duration::from_secs(2);
/// At most one line of marks in this time.
const LINE: Duration = Duration::from_secs(60);
/// The record pools made from the array, and where their count and their pointers lie from its global.
const RECORD_POOLS: usize = 24;
const MADE_AT: usize = 4;
const ARRAY_AT: usize = 8;
/// The most slots any of these pools can have: their links hold a 17-bit index.
const MOST_SLOTS: u32 = 0x1_FFFF;

/// The most bytes a record set was grown to.
static LARGEST_SET: AtomicU32 = AtomicU32::new(0);

/// Header of a pool of fixed elements (job contexts, the 304-byte objects), as its constructor fills it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Elements {
    storage: u64,
    element: u32,
    count: u32,
    in_use: u32,
    _unread: u32,
    pages: u64,
    head: u64,
    links: u64,
    mask: u32,
    _end: u32,
}
const _: () = assert!(size_of::<Elements>() == 56);

/// Header of a record pool (the title's `atMemoryPool`).
#[repr(C)]
#[derive(Clone, Copy)]
struct Records {
    /// One byte a slot; bit 0 is set while the slot is taken.
    state: u64,
    storage: u64,
    base: u64,
    head: u64,
    stride: u32,
    count: u32,
    name: u32,
    _end: u32,
}
const _: () = assert!(size_of::<Records>() == 48);

/// Copies `out.len()` values of title memory at `at`; false if they are not all there.
///
/// `T` must be a type every bit pattern is a value of (integers and `repr(C)` structs of them).
fn read<T: Copy>(at: usize, out: &mut [MaybeUninit<T>]) -> bool {
    let len = size_of_val(out);
    let mut done = 0;
    // SAFETY: the destination is our own slice of `len` bytes; the kernel checks the source.
    let ok = at != 0 && unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, out.as_mut_ptr().cast(), len, &mut done) } != 0;
    ok && done == len
}

fn one<T: Copy>(at: usize) -> Option<T> {
    let mut out = [MaybeUninit::<T>::uninit()];
    // SAFETY: read in full, and every bit pattern is a `T`.
    read(at, &mut out).then(|| unsafe { out[0].assume_init() })
}

fn many<T: Copy>(at: usize, count: usize) -> Option<Vec<T>> {
    let mut out = vec![MaybeUninit::<T>::uninit(); count];
    // SAFETY: as in `one`.
    read(at, &mut out).then(|| out.into_iter().map(|v| unsafe { v.assume_init() }).collect())
}

/// Slots of a pool of elements ever taken, from its free list's links: a slot never taken still says what the
/// constructor wrote (the next index with generation one, the last the empty mark), and the list gives the slots
/// given back before it reaches those.
fn taken(links: &[u32]) -> u32 {
    let last = links.len().saturating_sub(1);
    let first = |i: usize| if i == last { 0x3_FFFE } else { (i as u32 + 1) | 0x2_0000 };
    links.iter().enumerate().rposition(|(i, &link)| link != first(i)).map_or(0, |i| i as u32 + 1)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Mark {
    most: u32,
    size: u32,
    bytes: u32,
}

impl Mark {
    fn saw(&mut self, most: u32, size: u32, bytes: u32) {
        *self = Mark { most: self.most.max(most), size, bytes };
    }

    fn nearly_full(self) -> bool {
        self.size > 0 && u64::from(self.most) * 10 >= u64::from(self.size) * 9
    }
}

/// Addresses of the globals.
#[derive(Clone, Copy)]
struct Places {
    jobs: usize,
    elements: usize,
    draws: usize,
    records: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Marks {
    jobs: Mark,
    elements: Mark,
    draws: Mark,
    records: [Mark; RECORD_POOLS],
    set: u32,
}

fn sample_elements(global: usize, mark: &mut Mark) {
    let Some(pool) = one::<u64>(global).and_then(|at| one::<Elements>(at as usize)) else {
        return;
    };
    if pool.mask != MOST_SLOTS || pool.count == 0 || pool.count > MOST_SLOTS {
        return;
    }
    if let Some(links) = many::<u32>(pool.links as usize, pool.count as usize) {
        mark.saw(taken(&links), pool.count, pool.element);
    }
}

fn sample_records(at: usize, mark: &mut Mark) {
    let Some(pool) = one::<Records>(at) else { return };
    if pool.count == 0 || pool.count > MOST_SLOTS || pool.stride == 0 || pool.stride > 0x1_0000 {
        return;
    }
    if let Some(state) = many::<u8>(pool.state as usize, pool.count as usize) {
        mark.saw(state.iter().filter(|&&s| s & 1 != 0).count() as u32, pool.count, pool.stride);
    }
}

fn sample(places: Places, marks: &mut Marks) {
    sample_elements(places.jobs, &mut marks.jobs);
    sample_elements(places.elements, &mut marks.elements);
    if let Some(at) = one::<u64>(places.draws) {
        sample_records(at as usize, &mut marks.draws);
    }
    let made = one::<u32>(places.records + MADE_AT).unwrap_or(0).min(RECORD_POOLS as u32) as usize;
    for (i, mark) in marks.records.iter_mut().take(made).enumerate() {
        if let Some(at) = one::<u64>(places.records + ARRAY_AT + i * 8) {
            sample_records(at as usize, mark);
        }
    }
    marks.set = LARGEST_SET.load(Relaxed);
}

fn line(marks: &Marks) -> String {
    let of = |m: Mark| format!("{}/{}", m.most, m.size);
    let records: Vec<String> = marks
        .records
        .iter()
        .enumerate()
        .filter(|(_, m)| m.most > 0)
        .map(|(i, m)| format!("#{i} ({} B) {}", m.bytes, of(*m)))
        .collect();
    format!(
        "title pools, most in use / size: job contexts {}, {}-byte objects {}, draw records {} (sampled), largest record set {} of 65535 bytes; record pools (sampled): {}",
        of(marks.jobs),
        marks.elements.bytes,
        of(marks.elements),
        of(marks.draws),
        marks.set,
        records.join(", "),
    )
}

fn watch(places: Places) {
    let mut marks = Marks::default();
    let mut said = Marks::default();
    let mut at: Option<Instant> = None;
    let mut full = 0u32;
    loop {
        std::thread::sleep(SAMPLE);
        sample(places, &mut marks);
        // a pool reaching nine tenths is said at once: what follows may be the run's end.
        let near = [marks.jobs, marks.elements, marks.draws]
            .into_iter()
            .chain(marks.records)
            .enumerate()
            .fold(0u32, |all, (i, m)| all | u32::from(m.nearly_full()) << i);
        if near & !full != 0 || (marks != said && at.is_none_or(|at| at.elapsed() >= LINE)) {
            let warning = if near & !full != 0 { " (a pool is nearly full)" } else { "" };
            println!("{}{warning}", line(&marks));
            (said, at, full) = (marks, Some(Instant::now()), full | near);
        }
    }
}

/// A set this large is one or two growths of 256 bytes from the overflow.
const NEAR_FULL_SET: u32 = 0xfe00;

/// Called by the stub in a record set's growth with the capacity the set was just given, on the title's thread.
extern "system" fn grown(bytes: u32) {
    let before = LARGEST_SET.fetch_max(bytes, Relaxed);
    if bytes > u32::from(u16::MAX) && before <= u32::from(u16::MAX) {
        println!("title pools: a record set was grown to {bytes} bytes and the title keeps 16 bits of that: its memory is wrong from here on");
    } else if bytes >= NEAR_FULL_SET && before < NEAR_FULL_SET {
        println!("title pools: a record set was grown to {bytes} bytes; past 65279 in use the title's 16-bit capacity overflows");
    }
}

/// The two stores as they are (`stores`, relative to a register), then [`grown`] with the new capacity (edi).
/// rcx is the one register the code after still reads that a call may change; the stack is aligned once it and the
/// call's home space are on it.
fn set_stub(stores: &[u8], grown: usize) -> Vec<u8> {
    let mut stub = stores.to_vec();
    stub.extend([0x51, 0x48, 0x83, 0xEC, 0x20, 0x89, 0xF9, 0x48, 0xB8]); // push rcx; sub rsp,20h; mov ecx,edi; mov rax, grown
    stub.extend((grown as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x20, 0x59, 0xC3]); // call rax; add rsp,20h; pop rcx; ret
    stub
}

/// The global an instruction of `len` bytes at `at` names: its last four bytes are the displacement from its end.
fn named(at: usize, instruction: &[u8]) -> Option<usize> {
    let displacement = i32::from_le_bytes(*instruction.last_chunk::<4>()?);
    (at + instruction.len()).checked_add_signed(displacement as isize)
}

/// The place `pool_marks.<name>` in the image at `base`, if it holds its bytes.
///
/// # Safety
/// `base` is the mapped image the facts are for.
unsafe fn site(base: usize, name: &str) -> Result<(usize, Vec<u8>), String> {
    let rva = title::number(&format!("pool_marks.{name}.rva")).and_then(|n| usize::try_from(n).ok());
    let expect = title::bytes(&format!("pool_marks.{name}.expect")).filter(|b| !b.is_empty());
    let (Some(rva), Some(expect)) = (rva, expect) else {
        return Err(format!("no fact pool_marks.{name}"));
    };
    let at = base + rva;
    // SAFETY: a place in the mapped image, by the facts.
    if unsafe { std::slice::from_raw_parts(at as *const u8, expect.len()) } != expect {
        return Err(format!("other code at pool_marks.{name}"));
    }
    Ok((at, expect))
}

/// # Safety
/// As [`install`].
unsafe fn places(base: usize) -> Result<(Places, (usize, Vec<u8>)), String> {
    let global = |name: &str| {
        // SAFETY: forwarded.
        let (at, code) = unsafe { site(base, name) }?;
        named(at, &code).ok_or_else(|| format!("pool_marks.{name} names no global"))
    };
    let places = Places {
        jobs: global("job_contexts")?,
        elements: global("objects")?,
        draws: global("draw_records")?,
        records: global("record_pools")?,
    };
    // SAFETY: forwarded.
    Ok((places, unsafe { site(base, "record_set") }?))
}

/// Watches the pools of the image at `base`, if the title folder describes the build.
///
/// # Safety
/// `base` is the mapped title image and none of its code runs yet.
pub unsafe fn install(base: usize) {
    // SAFETY: forwarded.
    let (places, set) = match unsafe { places(base) } {
        Ok(found) => found,
        Err(why) => {
            println!("title pools: {why}; their marks are not said");
            return;
        }
    };
    let stub = set_stub(&set.1, grown as *const () as usize);
    // SAFETY: two whole stores of this exact image (compared), relative to a register, entered by no branch but at
    // the first; the stub does them and keeps what the code after reads; no title code runs yet.
    if let Err(e) = unsafe { crate::call_stub(set.0, &set.1, &stub) } {
        println!("title pools: the record sets' growth not watched ({e})");
    }
    if let Err(e) = std::thread::Builder::new().name("victory-title-pools".into()).spawn(move || watch(places)) {
        println!("title pools: their marks are not said ({e})");
    }
}

/// The most job contexts the pool is made with, and how many times the title's count by default.
const MOST_JOB_CONTEXTS: u32 = 4096;
const JOB_CONTEXT_SCALE: u32 = 4;

static JOB_SCALE: AtomicU32 = AtomicU32::new(1);
static SIZE_LOOKUP: AtomicUsize = AtomicUsize::new(0);

/// In place of the pool maker's call of the title's size lookup, `(table, buckets, name, default) -> count`: the
/// lookup as it is, times the scale. Once, on the title's thread at its start.
extern "system" fn job_context_count(table: usize, buckets: u32, name: u32, default: u32) -> u32 {
    let lookup = SIZE_LOOKUP.load(Ordering::Acquire);
    // SAFETY: stored before the call was hooked; the function that call named, with its own arguments.
    let lookup = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, u32, u32, u32) -> u32>(lookup) };
    let count = lookup(table, buckets, name, default);
    let made = count.saturating_mul(JOB_SCALE.load(Relaxed)).min(MOST_JOB_CONTEXTS).max(count);
    println!("title pools: job contexts {made} (the title's own count is {count}; VICTORY_JOB_CONTEXTS)");
    made
}

/// `VICTORY_JOB_CONTEXTS=<n>` (unset: [`JOB_CONTEXT_SCALE`]; `0` or `1`: the title's own count): the pool of job
/// contexts is made with n times the title's count. A batch of a parallel loop holds one until its last job ends,
/// and with none free the title traps and the run ends; the title gives it 3, all seen in use here, and more are
/// wanted the longer job threads stand without a processor. 38.5 KB a context, made once. The larger pool and the hook
/// are larp-more-better v0.6.3's, ported into tequila by nerofrizzy (NOTICE.md); the wait tequila added inside the
/// trap's handler (`12b3d9d`) is not taken.
///
/// # Safety
/// `base` is the mapped image of `size` bytes whose original BLAKE3 is `hash`, and none of its code runs yet.
pub unsafe fn enlarge_job_contexts(base: usize, size: usize, hash: &blake3::Hash) {
    const KEY: &str = "pool_marks.job_size";
    let scale = std::env::var("VICTORY_JOB_CONTEXTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(JOB_CONTEXT_SCALE);
    if scale <= 1 {
        return;
    }
    JOB_SCALE.store(scale.min(64), Relaxed);
    let Some(lookup) = crate::title_detour::called(base, KEY) else {
        println!("title pools: no fact {KEY}; the job contexts stay as the title has them");
        return;
    };
    SIZE_LOOKUP.store(lookup, Ordering::Release);
    // SAFETY: the caller's; the hook takes what the lookup takes.
    if !unsafe { crate::title_detour::call(base, size, hash, KEY, job_context_count as *const () as usize) } {
        println!("title pools: other code at {KEY}; the job contexts stay as the title has them");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taken_and_named() {
        let mut links = [0x2_0001, 0x2_0002, 0x2_0003, 0x3_FFFE];
        assert_eq!(taken(&links), 0);
        // slot 0 taken, slot 1 taken and given back: two were in use at once.
        (links[0], links[1]) = (0x3_FFFF, 0x4_0002);
        assert_eq!(taken(&links), 2);
        links[3] = 0x3_FFFF;
        assert_eq!(taken(&links), 4);
        assert_eq!(named(0x1000, &[0x48, 0x8B, 0x0D, 0xF9, 0xFF, 0xFF, 0xFF]), Some(0x1000));
    }
}
