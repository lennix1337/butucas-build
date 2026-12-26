//! More room in the title's pool of draw records, and an end that does not crash when it is full.
//! Ported from the fork VODKA (record_room.rs, @sanleesam, PR #3802; GPL-3.0-or-later), facts read from the title
//! facts (`record_room.*`), nothing of the title in the tree.
//!
//! The title keeps a 48-byte record for each set of resources a draw names, in a pool made once at its start. When
//! every record is in use its allocator looks once more under a lock, returns null and writes the record there: an
//! access violation on every thread that wants a record at that moment.
//!
//! The pool lies at the end of a memory region the title reserves and commits whole, and the rest of that region
//! stays unused. Right after the title lays the region out the pool's size is raised into that rest (no memory is
//! added). Twice the title's records is the most: those given back in a frame go into a list with that many places
//! and no check. When even that is full the allocator gives the record that stands for none (what a set is created
//! with, never given back), and the caller writes the record into a scratch block of the thread. The affected draw
//! may lack textures until the title rebuilds its record.
//!
//! `VICTORY_RECORD_POOL=<records>` (on at 40000, read once; `0` leaves the title's pool and allocator as they are).
//! The one line that says what happened is printed at the start (the pool's size, or why it was left alone) and,
//! at power-of-two counts, when the pool is full. Bytes are compared at every patched place; a build the facts
//! do not describe keeps the title's code.

use std::cell::UnsafeCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Records the pool is made for: twice the title's, and the most the title's code is safe with.
const RECORDS: usize = 40_000;

/// What the title facts say about the pool (`record_room.*`), offsets in the image.
struct Room {
    /// The call of the function that lays the frame heaps out; the pool is made from the extent after it returns.
    laid_out: (usize, [u8; 5]),
    /// The pool's address (u64) and its size in bytes (u32).
    records: usize,
    bytes: usize,
    /// The region's address and its size in bytes (u64 each).
    region: usize,
    region_size: usize,
    /// A record's size and the most records the title's code is safe with.
    record: usize,
    most: usize,
    /// In the allocator, behind its lock: the instructions that store the record's index and take its address.
    taken: (usize, [u8; 5]),
    /// The index (u32) of the record that stands for none.
    none: usize,
}

impl Room {
    fn load() -> Option<Room> {
        use victory_core::title::{array, number};
        let at = |key: &str| number(&format!("record_room.{key}")).and_then(|n| usize::try_from(n).ok());
        Some(Room {
            laid_out: (at("laid_out.rva")?, array::<5>("record_room.laid_out.bytes")?),
            records: at("records")?,
            bytes: at("bytes")?,
            region: at("region")?,
            region_size: at("region_size")?,
            record: at("record")?,
            most: at("most")?,
            taken: (at("taken.rva")?, array::<5>("record_room.taken.entry")?),
            none: at("none")?,
        })
    }
}

struct Placed {
    base: usize,
    room: Room,
    records: usize,
}

static ROOM: OnceLock<Placed> = OnceLock::new();

// The allocator releases its lock before the 48-byte write. Each worker needs its own destination until that
// write finishes. No scratch pointer enters the pool.
#[repr(align(64))]
struct Scratch {
    cell: UnsafeCell<[u8; 64]>,
}

thread_local! {
    static SCRATCH: Scratch = const { Scratch { cell: UnsafeCell::new([0; 64]) } };
}

/// Records asked for with none left.
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// The pool is full: where to write the record instead.
extern "system" fn full() -> *mut u8 {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        println!("record pool: full {n} times; affected draws may temporarily lack textures");
    }
    SCRATCH.with(|scratch| scratch.cell.get().cast())
}

/// In place of the two instructions at `taken`: the same, after a null record is turned into [`full`]'s memory and
/// the index of the record for none (read at `none`).
fn taken_stub(full: usize, none: usize) -> Vec<u8> {
    let mut stub = vec![0x48, 0x85, 0xFF, 0x75, 0]; // test rdi,rdi; jnz behind
    stub.extend([0x48, 0x83, 0xEC, 0x28, 0x48, 0xB8]); // sub rsp,28h; mov rax, full
    stub.extend((full as u64).to_le_bytes());
    stub.extend([0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x28, 0x48, 0x89, 0xC7, 0x48, 0xB9]); // call rax; add rsp,28h; mov rdi,rax; mov rcx, none
    stub.extend((none as u64).to_le_bytes());
    stub.extend([0x8B, 0x01]); // mov eax,[rcx]
    stub[4] = (stub.len() - 5) as u8;
    stub.extend([0x89, 0x06, 0x48, 0x89, 0xF8, 0xC3]); // mov [rsi],eax; mov rax,rdi; ret
    stub
}

/// `VICTORY_RECORD_POOL`: how many records to make room for; `None` leaves the title's pool as it is.
fn asked(value: Option<&str>) -> Option<usize> {
    let Some(text) = value.map(str::trim).filter(|text| !text.is_empty()) else {
        return Some(RECORDS);
    };
    match text.parse() {
        Ok(0) => None,
        Ok(records) => Some(records),
        Err(_) => {
            println!("record pool: VICTORY_RECORD_POOL={text} is not a number; using {RECORDS}");
            Some(RECORDS)
        }
    }
}

/// The pool's size in bytes for `records`, from its extent as the title laid it out (address, bytes) and the region
/// it lies in (address, bytes): as much of the region's rest as that takes, and none where the extent is not what
/// the title's code makes of it. Never under what the title gave it.
fn bytes(room: &Room, records: usize, pool: (usize, usize), region: (usize, usize)) -> Option<usize> {
    let end = region.0.checked_add(region.1)?;
    if pool.0 < region.0 || pool.1 == 0 || !pool.1.is_multiple_of(room.record) || pool.0.checked_add(pool.1)? > end {
        return None;
    }
    let wanted = records.min(room.most).checked_mul(room.record)?.min(end - pool.0);
    let wanted = wanted - wanted % room.record;
    (wanted > pool.1).then_some(wanted)
}

/// Right after the title's frame heaps are laid out.
fn laid_out(_: usize, _: usize) {
    let Some(Placed { base, room, records }) = ROOM.get() else {
        return;
    };
    // SAFETY: globals of the image the facts are for, on the thread that has just written them; the pool is made
    // from them later on this thread.
    unsafe {
        let long = |at: usize| ((base + at) as *const usize).read_volatile();
        let size = (base + room.bytes) as *mut u32;
        let was = size.read_volatile() as usize;
        match bytes(room, *records, (long(room.records), was), (long(room.region), long(room.region_size))) {
            Some(now) => {
                size.write_volatile(now as u32);
                println!("record pool: room for {} records, the title's {}", now / room.record, was / room.record);
            }
            None => println!("record pool: the title's {} records", was / room.record),
        }
    }
}

/// Whether every place the facts name lies inside an image of `size` bytes, and the record has a size.
fn inside(room: &Room, size: usize) -> bool {
    let places = [
        (room.laid_out.0, room.laid_out.1.len()),
        (room.taken.0, room.taken.1.len()),
        (room.records, 8),
        (room.bytes, 4),
        (room.region, 8),
        (room.region_size, 8),
        (room.none, 4),
    ];
    room.record != 0 && places.into_iter().all(|(at, len)| at.checked_add(len).is_some_and(|end| end <= size))
}

/// Raises the pool of the image of `size` bytes at `base` and catches its end, for the build the title facts
/// describe (`hash`: the file's): only five bytes are compared at each of the two places, and the globals have
/// nothing to compare. Call before the title runs.
///
/// The two places stand each on their own: the end's stub only turns a null record into one that can be written,
/// whatever the pool's size, so it goes in also where the size was left as it was.
pub fn install(base: usize, size: usize, hash: &blake3::Hash) {
    let Some(records) = asked(std::env::var("VICTORY_RECORD_POOL").ok().as_deref()) else {
        return;
    };
    if !victory_loader::prepare::known_build(hash) {
        println!("record pool: not the build the title facts describe; the title's pool is kept");
        return;
    }
    let Some(room) = Room::load() else {
        println!("record pool: no facts of it in the title facts; the title's pool is kept");
        return;
    };
    if !inside(&room, size) {
        println!("record pool: the title facts name places outside the image; the title's pool is kept");
        return;
    }
    let (laid, taken, none) = (room.laid_out, room.taken, base + room.none);
    if ROOM.set(Placed { base, room, records }).is_err() {
        return;
    }
    // SAFETY: the facts name a call in this exact image, whose bytes are compared; the function it names returns;
    // no title code runs yet.
    if let Err(e) = unsafe { victory_loader::call_after(base + laid.0, &laid.1, laid_out, 0) } {
        println!("record pool: the title's size kept ({e})");
    }
    let stub = taken_stub(full as *const () as usize, none);
    // SAFETY: two whole instructions of this exact image, whose bytes are compared, entered by no branch but at the
    // first; the stub does the same and leaves what the allocator's last lines need (rsi and rdi are its own, and it
    // sets rcx, rdx and xmm0 again or not at all); the stack is aligned there; no title code runs yet.
    if let Err(e) = unsafe { victory_loader::call_stub(base + taken.0, &taken.1, &stub) } {
        println!("record pool: its end not caught ({e})");
    }
}
