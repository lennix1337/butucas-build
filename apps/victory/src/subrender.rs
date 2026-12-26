//! More recording threads than the title's build has (`VICTORY_SUBRENDER_WORKERS=6|7|8`, off unless
//! set; 5 or 0 leaves the title as it is). Ported from the fork CNF-Larp (NOTICE.md); the title's
//! tables are the embedded `subrender.toml`.
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`victory_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (``subrender.toml`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`victory_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`victory_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Async compute is turned off by the title's own switch: each recording
//! thread would have a second context for it, and the title has twelve
//! track slots for all its contexts (the render thread's and five threads'
//! two each are eleven).
//!
//! After the arrays are moved, a step that fails leaves the title's count
//! at five: the moved arrays alone change nothing it does.

use std::cell::Cell;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{OnceLock, RwLock};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use facts::{Act, By, Fill, Site, Subrender, Table};

/// The tables and places of one build, from `subrender.toml` (`victory_core::title`, embedded from
/// `compat/`). For another build nothing is done.
mod facts {
    use serde::Deserialize;

    /// What a table is addressed by: the TLS index byte plus the flag byte (six elements in the
    /// build), the index byte (five), the thread's number among the recording threads, or the
    /// number of tasks under way when a task is made.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    pub enum By {
        Slot,
        Worker,
        Thread,
        Rank,
    }

    /// What an added thread's element of a table starts as: zero, every byte 0xFF, or the bytes
    /// of the build's last element when the recording threads are first started.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    pub enum Fill {
        Zero,
        Ones,
        Copy,
    }

    /// A static table of the title's with an element per recording thread: where it is and its
    /// length, an element's size, where each row's first element lies, how it is addressed, how
    /// many instructions address it, instructions and 32-bit fields that reach it from outside,
    /// and the offsets in an element of pointers into the element itself.
    #[derive(Deserialize)]
    pub struct Table {
        pub rva: usize,
        pub len: usize,
        pub stride: usize,
        pub rows: Vec<usize>,
        pub by: By,
        pub fill: Fill,
        pub sites: u32,
        pub extra: Vec<u32>,
        pub fields: Vec<(u32, i32)>,
        pub fix: Vec<usize>,
    }

    /// Title code rewritten in place: where, and the bytes there.
    #[derive(Deserialize)]
    pub struct Site {
        pub rva: usize,
        #[serde(deserialize_with = "hex")]
        pub old: Vec<u8>,
    }

    #[derive(Deserialize)]
    pub struct CallSite {
        pub rva: usize,
        #[serde(deserialize_with = "call_bytes")]
        pub bytes: [u8; 5],
    }

    fn hex<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        victory_core::title::hex(&text).ok_or_else(|| serde::de::Error::custom("not hex"))
    }

    fn call_bytes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<[u8; 5], D::Error> {
        hex(d)?.try_into().map_err(|_| serde::de::Error::custom("not five bytes"))
    }

    /// After a call that finishes the build's last element of an array: the same call for each
    /// added element, or a copy of the last element's bytes.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    pub enum Act {
        Call,
        Copy,
    }

    /// The call on the last element of arrays by worker or slot built element by element.
    #[derive(Deserialize)]
    pub struct Built {
        pub call: CallSite,
        pub stride: usize,
        pub by: By,
        pub act: Act,
        pub rows: Vec<isize>,
        /// The table the added elements are in, where the call's rcx is a temporary.
        pub into: Option<usize>,
    }

    #[derive(Deserialize)]
    pub struct SlotViewports {
        pub table: usize,
        pub create: usize,
        pub refresh: usize,
        pub allocate: usize,
        pub size: usize,
    }

    #[derive(Deserialize)]
    pub struct AsyncQueue {
        pub alloc: Site,
        pub free: Site,
        pub construct: CallSite,
        pub events_at: usize,
        pub event_create: usize,
    }

    #[derive(Deserialize)]
    pub struct Particles {
        pub alloc: Site,
        pub free: Site,
        pub size: usize,
        pub constructor: usize,
        pub arrays: [(usize, usize, u8); 3],
        pub uses: Vec<(usize, usize)>,
    }

    #[derive(Deserialize)]
    pub struct Grown {
        pub site: Site,
        pub size: u32,
    }

    #[derive(Deserialize)]
    pub struct Subrender {
        pub blake3: String,
        pub tables: Vec<Table>,
        pub wait_semaphores: usize,
        pub semaphore_create: usize,
        pub replay: Vec<(usize, u32)>,
        pub dirty_words: usize,
        pub run_phases: usize,
        pub count: Site,
        pub index_store: Site,
        pub tag_index: Site,
        pub rank_bounds: [Site; 3],
        pub async_compute: Site,
        pub async_queue: AsyncQueue,
        pub context_slots: Site,
        pub track_slots: [Site; 6],
        pub shadow_views: [Site; 2],
        pub track_made: CallSite,
        pub built: Vec<Built>,
        pub slot_viewports: SlotViewports,
        pub grown: Vec<Grown>,
        pub reset: (usize, usize),
        pub particles: Particles,
        pub flag_at: usize,
        pub index_at: usize,
        pub added: Vec<u8>,
    }

    /// The facts, kept for the life of the process, if they are of this build.
    pub fn load(blake3_hex: &str) -> Result<&'static Subrender, String> {
        let bytes = victory_core::title::file("subrender.toml").ok_or("there is no subrender.toml")?;
        let text = String::from_utf8(bytes).map_err(|e| format!("subrender.toml: {e}"))?;
        let s: Subrender = toml::from_str(&text).map_err(|e| format!("subrender.toml: {e}"))?;
        if !s.blake3.eq_ignore_ascii_case(blake3_hex) {
            return Err("subrender.toml is of another build".into());
        }
        Ok(Box::leak(Box::new(s)))
    }
}

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in &t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

// From VODKA (354bac4): the maps never remove their entries, so a thread
// can cache an exact key and its stable allocation without caching the data.
const RECORD_SHARDS: usize = 64;
const TRACK_CACHE_LEN: usize = 256;
const VIEW_CACHE_LEN: usize = 64;
type TrackCells = [AtomicU64; 6];
type ViewKey = (usize, usize, usize);

#[repr(align(64))]
struct RecordShard<K, V>(RwLock<Option<HashMap<K, V>>>);

impl<K: Copy + Eq + Hash, V: Copy> RecordShard<K, V> {
    const fn empty() -> Self { Self(RwLock::new(None)) }

    fn get(&self, key: K) -> Option<V> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&key).copied()
    }

    fn get_or_make(&self, key: K, make: impl FnOnce() -> V) -> V {
        if let Some(value) = self.get(key) {
            return value;
        }
        let mut map = self.0.write().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(Default::default).entry(key).or_insert_with(make)
    }
}

fn cache_slot(key: usize, len: usize) -> usize {
    ((key as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - len.ilog2())) as usize
}

fn track_shard(entry: usize) -> &'static RecordShard<usize, &'static TrackCells> {
    &TRACK[cache_slot(entry >> 4, RECORD_SHARDS)]
}

thread_local! {
    static TRACK_CACHE: [Cell<(usize, Option<&'static TrackCells>)>; TRACK_CACHE_LEN] =
        const { [const { Cell::new((0, None)) }; TRACK_CACHE_LEN] };
    static VIEW_CACHE: [Cell<(ViewKey, usize)>; VIEW_CACHE_LEN] =
        const { [const { Cell::new(((0, 0, 0), 0)) }; VIEW_CACHE_LEN] };
}

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
static TRACK: [RecordShard<usize, &'static TrackCells>; RECORD_SHARDS] = [const { RecordShard::empty() }; RECORD_SHARDS];

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const AtomicU64 {
    RECORDS.fetch_add(1, Ordering::Relaxed);
    let at = ((slot - BUILT) * 2 + kind).min(5);
    let cells = TRACK_CACHE.with(|cache| {
        let slot = &cache[cache_slot(entry >> 4, TRACK_CACHE_LEN)];
        let (known, cells) = slot.get();
        if known == entry && let Some(cells) = cells {
            return cells;
        }
        let cells = track_shard(entry).get_or_make(entry, || Box::leak(Box::new([const { AtomicU64::new(0) }; 6])));
        slot.set((entry, Some(cells)));
        cells
    });
    &cells[at]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    if let Some(cells) = track_shard(entry).get(entry) {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it: the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// An added thread's views of the shadow maps' depth targets, by the row,
/// the thread and the target.
static SHADOW_VIEWS: [RecordShard<ViewKey, usize>; RECORD_SHARDS] = [const { RecordShard::empty() }; RECORD_SHARDS];

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    VIEWS.fetch_add(1, Ordering::Relaxed);
    let key = (row, scaled >> 4, index);
    let hash = (row >> 3).rotate_left(13) ^ key.1.rotate_left(7) ^ index;
    let view = VIEW_CACHE.with(|cache| {
        let slot = &cache[cache_slot(hash, VIEW_CACHE_LEN)];
        let (known, view) = slot.get();
        if known == key && view != 0 {
            return view;
        }
        let view = SHADOW_VIEWS[cache_slot(hash, RECORD_SHARDS)]
            .get_or_make(key, || Box::into_raw(Box::new(View([0; 32]))) as usize);
        slot.set((key, view));
        view
    });
    // SAFETY: `row` holds the title's target-table pointer whose `index` entry
    // points to the first thread's 32-byte view; `view` is a distinct heap
    // `View` allocated for this `(row, thread, index)`.
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

#[cfg(test)]
mod embedded_facts_tests {
    /// The embedded `subrender.toml` through the reader the run uses, for the build it names itself.
    #[test]
    fn the_embedded_tables_read_whole() {
        let text = String::from_utf8(victory_core::title::file("subrender.toml").unwrap()).unwrap();
        let top: toml::Table = text.parse().unwrap();
        let t = super::facts::load(top["blake3"].as_str().unwrap()).unwrap();
        assert_eq!((t.tables.len(), t.built.len(), t.replay.len(), t.added.len()), (52, 18, 100, 5));
    }
}

#[cfg(test)]
mod record_cache_tests {
    use super::*;

    #[test]
    fn reused_record_clears_the_same_cached_cells_on_another_thread() {
        let entry = 0x1234_5680;
        let cells: [&AtomicU64; 6] = std::array::from_fn(|n| {
            // SAFETY: track_cell returns a cell in its permanent record allocation.
            unsafe { &*track_cell(entry, BUILT + n / 2, n % 2) }
        });
        for cell in cells {
            cell.store(17, Ordering::Relaxed);
        }
        std::thread::spawn(move || track_made(entry, 0)).join().unwrap();
        for (n, cell) in cells.into_iter().enumerate() {
            assert_eq!(cell.load(Ordering::Relaxed), 0);
            assert_eq!(std::ptr::from_ref(cell), track_cell(entry, BUILT + n / 2, n % 2));
        }
    }

    #[test]
    fn cached_view_refreshes_contents_and_distinguishes_threads() {
        let original = [1u8; 32];
        let replacement = [2u8; 32];
        let mut targets = [original.as_ptr() as usize];
        let row = targets.as_mut_ptr() as usize;
        let row = std::ptr::from_ref(&row) as usize;
        let view = shadow_view(row, BUILT * 16, 0);
        // SAFETY: shadow_view returns a live 32-byte view owned by this thread.
        assert_eq!(unsafe { (view as *const [u8; 32]).read() }, original);
        targets[0] = replacement.as_ptr() as usize;
        assert_eq!(shadow_view(row, BUILT * 16, 0), view);
        // SAFETY: the same live view was refreshed above.
        assert_eq!(unsafe { (view as *const [u8; 32]).read() }, replacement);
        assert_ne!(shadow_view(row, (BUILT + 1) * 16, 0), view);
        assert_eq!(targets[0], replacement.as_ptr() as usize);
    }
}

unsafe extern "C" {
    fn victory_shadow_view_r12();
    fn victory_shadow_view_r15();
    fn victory_track_load_first();
    fn victory_track_store_first();
    fn victory_track_clear_second();
    fn victory_track_load_second();
    fn victory_track_store_second();
    fn victory_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `victory_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl victory_track_cell
victory_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl victory_shadow_view
victory_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl victory_shadow_view_r12
victory_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call victory_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl victory_shadow_view_r15
victory_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call victory_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl victory_track_load_first
victory_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl victory_track_store_first
victory_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl victory_track_clear_second
victory_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl victory_track_load_second
victory_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl victory_track_store_second
victory_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl victory_track_clear_first
victory_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// The phase runner as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of the phase runner (its argument the list), whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in &t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| {
            // SAFETY: `element` is an added `usize` handle slot in our moved
            // wait-semaphore table, initialized before recording threads start.
            unsafe { (element as *mut usize).write(create(0)) }
        });
        victory_loader::replay_for(live.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    original(list, b, c, d)
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in &built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            // A thread's slot, and the one after it.
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// `VICTORY_SUBRENDER_WORKERS=6|7|8` (off unless set, read once, before any title code): the
/// recording threads to run in place of the build's five.
fn asked(most: usize) -> Option<usize> {
    let text = std::env::var("VICTORY_SUBRENDER_WORKERS").ok()?;
    match text.trim().parse::<usize>() {
        Ok(n) if (BUILT + 1..=most).contains(&n) => Some(n),
        Ok(0 | BUILT) => None,
        _ => {
            println!("recording threads: VICTORY_SUBRENDER_WORKERS={text} is not {} to {most}; the title keeps its {BUILT}", BUILT + 1);
            None
        }
    }
}

/// Checks every byte [`place`] and the move of the arrays depend on, before anything is written:
/// the hooks go in all or none.
fn check(s: &Subrender, base: usize) -> Result<(), String> {
    // SAFETY (every read below): offsets of the facts for this exact image (its hash), mapped at `base`.
    let same = |rva: usize, old: &[u8]| {
        // SAFETY: `rva` comes from the hash-matched facts table for the image mapped at `base`.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, old.len()) } == old {
            Ok(())
        } else {
            Err(format!("title+{rva:#x} does not hold the bytes expected"))
        }
    };
    let sites = [&s.count, &s.index_store, &s.tag_index, &s.async_compute, &s.context_slots, &s.async_queue.alloc, &s.async_queue.free, &s.particles.alloc, &s.particles.free];
    let sites = sites.into_iter().chain(&s.rank_bounds).chain(&s.track_slots).chain(&s.shadow_views).chain(s.grown.iter().map(|g| &g.site));
    for site in sites {
        same(site.rva, &site.old)?;
    }
    for call in s.built.iter().map(|b| &b.call).chain([&s.track_made, &s.async_queue.construct]) {
        same(call.rva, &call.bytes)?;
    }
    for &(rva, array) in &s.particles.uses {
        same(rva, &(s.particles.arrays[array].0 as u32).to_le_bytes())?;
    }
    let starts: Vec<u32> = s
        .replay
        .iter()
        .map(|r| r.0)
        .chain([s.particles.constructor, s.slot_viewports.create, s.slot_viewports.refresh, s.reset.0, s.run_phases])
        .map(|f| f as u32)
        .collect();
    // SAFETY: as above.
    let ends = unsafe { victory_loader::function_ends(base, &starts) };
    for (&start, end) in starts.iter().zip(ends) {
        let end = end.ok_or(format!("title+{start:#x} is no function of the image"))?;
        // SAFETY: a whole function of mapped code, by the image's function table.
        if !unsafe { victory_loader::detourable(base + start as usize, base + end as usize) } {
            return Err(format!("title+{start:#x} cannot be detoured"));
        }
    }
    Ok(())
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs.
pub fn recording_threads(blake3_hex: &str, base: usize) {
    if std::env::var_os("VICTORY_SUBRENDER_WORKERS").is_none() {
        return;
    }
    let s = match facts::load(blake3_hex) {
        Ok(s) => s,
        Err(why) => {
            println!("recording threads: {why}; the title keeps its {BUILT}");
            return;
        }
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let Some(threads) = asked((BUILT + s.added.len().min(victory_loader::MAX_ADDED)).min(8)) else { return };
    let added = &s.added[..threads - BUILT];
    let Some(tls) = victory_loader::title_tls_index() else {
        println!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return;
    };
    if let Err(why) = check(s, base) {
        println!("recording threads: {why}; nothing changed, the title keeps its {BUILT}");
        return;
    }
    let highest = *s.added.iter().max().unwrap_or(&0);

    // 1. The arrays.
    let moved: Vec<victory_loader::Moved> = s
        .tables
        .iter()
        .map(|t| victory_loader::Moved {
            rva: t.rva as u32,
            len: t.len as u32,
            room: room(t, highest) as u32,
            sites: t.sites,
            extra: t.extra.clone().leak(),
            fields: t.fields.clone().leak(),
        })
        .collect();
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed.
    let homes = match unsafe { victory_loader::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            println!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return;
        }
    };
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    match place(s, base, tls, threads) {
        Ok(replayed) => {
            let hooks = replayed + s.built.len() + s.grown.len() + s.track_slots.len() + s.shadow_views.len();
            println!(
                "recording threads: installed {hooks} hooks, {} arrays moved: {threads} threads (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute off (VICTORY_SUBRENDER_WORKERS)",
                s.tables.len()
            );
            counter();
        }
        Err(e) => {
            // Every byte was checked before the first write: what fails here (an allocation,
            // a protection) leaves the title half patched, which must not run.
            println!("recording threads: {e}; the title is half patched and is not started. Unset VICTORY_SUBRENDER_WORKERS.");
            std::process::exit(1);
        }
    }
}

/// Calls of the added threads' own paths since the start.
static RECORDS: AtomicUsize = AtomicUsize::new(0);
static VIEWS: AtomicUsize = AtomicUsize::new(0);

/// The counter line, once a minute while the numbers move.
fn counter() {
    let spawned = std::thread::Builder::new().name("victory-subrender-count".into()).spawn(|| {
        let mut said = [0; 3];
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
            let now = [victory_loader::replayed(), RECORDS.load(Ordering::Relaxed), VIEWS.load(Ordering::Relaxed)];
            if now != said {
                said = now;
                println!(
                    "recording threads: {} setter calls run again for the added threads, {} state record cells and {} shadow views asked by them, since the start",
                    now[0], now[1], now[2]
                );
            }
        }
    });
    drop(spawned);
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| {
        // SAFETY: hash-matched facts offset in the mapped image at `base`, verified against `old` before any title code runs.
        unsafe {
            victory_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
        }
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        // SAFETY: `rvas` are function starts from the hash-matched facts table for the mapped image at `base`.
        unsafe { victory_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        // SAFETY: `start..end` is a valid function range from `ends`, `hook` matches its ABI, and no title code runs yet.
        unsafe { victory_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    // 3. The setters.
    victory_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    victory_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(&s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    // SAFETY: `functions` holds valid `(start, end, dirty)` ranges from `ends` for this image, before any title code runs.
    let failed = unsafe { victory_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, &p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, &p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in &p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, &q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, &q.free.old, &with_last(&q.free, &size))?;
    // SAFETY: `q.construct` is a checked call site in the mapped image; `async_queue` matches its ABI and no title code runs yet.
    unsafe { victory_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        // SAFETY: `b.call` is a checked call site in the mapped image, patched before any title code runs.
        unsafe { victory_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for g in &s.grown {
        let (site, size) = (&g.site, g.size);
        patch("an object's size", site.rva, &site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    // SAFETY: `s.tag_index` is a checked site in the mapped image; `tag_stub` matches its register contract before title code runs.
    unsafe { victory_loader::call_stub(base + s.tag_index.rva, &s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    // SAFETY: `s.index_store` is a checked site in the mapped image; `index_store_stub` matches its register contract before title code runs.
    unsafe { victory_loader::call_stub(base + s.index_store.rva, &s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, &bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        victory_track_load_first,
        victory_track_store_first,
        victory_track_clear_second,
        victory_track_load_second,
        victory_track_store_second,
        victory_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        // SAFETY: `site` is a checked state-record slot site in the mapped image; `stub` jumps to `routine` before title code runs.
        unsafe { victory_loader::call_stub(base + site.rva, &site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [victory_shadow_view_r12, victory_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        // SAFETY: `site` is a checked shadow-view site in the mapped image; `stub` jumps to `routine` before title code runs.
        unsafe { victory_loader::call_stub(base + site.rva, &site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    // SAFETY: `s.track_made` is a checked call site in the mapped image, patched before any title code runs.
    unsafe { victory_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, &s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    patch("async compute's switch", s.async_compute.rva, &s.async_compute.old, &with_last(&s.async_compute, &[0]))?;
    patch("the count", s.count.rva, &s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(s.replay.len())
}
