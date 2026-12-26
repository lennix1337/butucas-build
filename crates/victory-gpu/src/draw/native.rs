//! `VICTORY_NATIVE_DRAW=1` (off by default, read once: the translated shaders differ): the tables
//! a draw binds are runs of *indices*, not runs of descriptors.
//!
//! Without it a table of `n` slots takes `n` dynamic slots of the host's view heap and each slot's
//! descriptor is copied there (with its raw twin, its stride and what it keeps alive): 8,200
//! tables of 8.6 slots a frame, 55 of the 88 ms of CPU the list threads take. With it a list makes
//! a view once, in a slot of the view heap that is the list's, and a table is `n` words in one
//! buffer, the index buffer: word `k` is the heap index of slot `k`'s view. A table's root value is
//! `32 * its first word`, as the byte offset of a descriptor was, and the shader loads the index
//! from the buffer (`victory_shader::emit::index_tables`) through the raw view of it every host
//! view heap has at one and the same slot ([`slot`]).
//!
//! Where the bytes are: the index buffer lies in the card's memory and is mapped (a resizable BAR;
//! else an upload heap); the CPU writes it and never reads it. A block of it is one list's until
//! the list has run ([`State::tables_done`]), like the dynamic slots.

use std::sync::atomic::AtomicU32;
use std::sync::{Mutex, OnceLock};

use super::*;

mod prior;

/// Entries of a block, and the blocks of the index buffer (64 MB).
const BLOCK: u32 = 4096;
const BLOCKS: u32 = 4096;
/// Dynamic slots a list takes at once.
const SLOTS: u32 = 32;

/// `VICTORY_NATIVE_DRAW=1`, or `VICTORY_TITLE_TABLES=1` (the same tables, made of what the title
/// describes).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_NATIVE_DRAW").as_deref() == Ok("1") || victory_core::table_fill::described_on())
}

/// The slot of every host view heap that shows the index buffer: the one before the null slot.
/// 0: off.
pub(crate) fn slot() -> u32 {
    if !on() || indices().is_none() {
        return 0;
    }
    victory_shader::emit::view_heap_limit().saturating_sub(1)
}

struct Indices {
    buffer: ID3D12Resource,
    /// Its mapping.
    data: usize,
    /// Blocks no list has. (Block 0 holds the null slot's index throughout: tables that cannot be
    /// made read it.)
    free: Mutex<Vec<u32>>,
}

fn indices() -> Option<&'static Indices> {
    static INDICES: OnceLock<Option<Indices>> = OnceLock::new();
    INDICES
        .get_or_init(|| {
            let host = crate::host::host()?;
            let bytes = u64::from(BLOCK) * u64::from(BLOCKS) * 4;
            let (buffer, data) = host.mapped_card_buffer(bytes, false).or_else(|| host.upload_buffer(bytes))?;
            crate::host::name(&buffer, || "indices of the tables' views".to_owned());
            let null = victory_shader::emit::view_heap_limit();
            for k in 0..BLOCK {
                // SAFETY: block 0 of the mapping just made.
                unsafe { data.cast::<u32>().add(k as usize).write(null) };
            }
            tracing::info!(slot = null.saturating_sub(1), "native draw: the tables' index buffer");
            Some(Indices { buffer, data: data as usize, free: Mutex::new((1..BLOCKS).rev().collect()) })
        })
        .as_ref()
}

/// The index buffer and its bytes, for a host view heap's raw view of it ([`slot`]).
pub(crate) fn index_buffer() -> Option<(&'static ID3D12Resource, u64)> {
    indices().map(|i| (&i.buffer, u64::from(BLOCK) * u64::from(BLOCKS) * 4))
}

/// A view a list has made, in a slot of its own.
struct NativeView {
    index: u32,
    view: View,
    kind: Option<ResourceType>,
    texture: bool,
    /// As `descriptor::host::Listed::ready`.
    ready: (u64, usize, bool),
    /// As `descriptor::host::Listed::tabled`.
    tabled: Option<(u32, bool)>,
}

/// What a list holds of it.
#[derive(Default)]
pub(super) struct Native {
    blocks: Vec<u32>,
    next: u32,
    end: u32,
    /// The dynamic slots taken and not given out: title heap, host heap, next, end.
    slots: (usize, u64, u32, u32),
    /// The host heap `views` are in.
    heap: u64,
    views: std::collections::HashMap<[u32; 3], NativeView, std::hash::BuildHasherDefault<crate::descriptor::host::WordsHash>>,
    /// The recording, for what is told once in it.
    serial: u32,
    /// Keep in `made` what the tables made next hold.
    pub(super) note: bool,
    /// Root slot, slot of the table, heap index.
    pub(super) made: Vec<(u8, u32, u32)>,
    prior_fills: Option<Box<prior::Fills>>,
}

impl Native {
    /// The list has run, or goes.
    pub(super) fn done(&mut self) {
        if let Some(indices) = (!self.blocks.is_empty()).then(indices).flatten() {
            indices.free.lock().unwrap_or_else(|e| e.into_inner()).append(&mut self.blocks);
        }
        self.next = 0;
        self.end = 0;
        self.slots = (0, 0, 0, 0);
        self.heap = 0;
        self.serial = 0;
        self.views.clear();
        self.made.clear();
        if let Some(mut fills) = self.prior_fills.take() {
            fills.clear();
        }
    }

    /// `n` entries: the first, and where the CPU writes it.
    fn entries(&mut self, n: u32) -> Option<(u32, *mut u32)> {
        let indices = indices()?;
        if n > BLOCK {
            return None;
        }
        if self.end - self.next < n {
            let block = indices.free.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
            self.blocks.push(block);
            self.next = block * BLOCK;
            self.end = self.next + BLOCK;
        }
        let first = self.next;
        self.next += n;
        // SAFETY: inside the mapping.
        Some((first, unsafe { (indices.data as *mut u32).add(first as usize) }))
    }
}

// ------------------------------------------------ constants of frame memory
//
// The title fills a draw's constants into a window of its frame memory (the graphics memory its
// shader visible view heap lies in) and then makes the view of it, on the same thread: 5,400 windows,
// 1.3 MB a frame. The bytes do not change after the view is made (nc2-1130-1645: 14,377 looked at
// a frame when a list was translated and 14,290 when it was submitted, none different). So they
// are copied once, where the view is made and they are still in the thread's cache, into memory of
// the card the CPU maps (one hop, title memory to the card); the view's descriptor is made there
// too, and its heap index goes into the record behind the three words that name the view: the
// title copies whole records into its tables, so every table that shows the window has it.

/// The placed shader-visible view heap the title made.
static PLACED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn heap_placed(start: u64) {
    let _ = PLACED.compare_exchange(0, start, Ordering::Relaxed, Ordering::Relaxed);
}

/// The frame memory: the 185 MB of graphics memory under 4 GiB the title reserves together, the
/// heap first (`crate::port` says how it is laid out; what is said above of the bytes was looked at
/// for this range).
fn frame_memory() -> Option<(u64, u64)> {
    let start = PLACED.load(Ordering::Relaxed);
    // (With `VICTORY_NATIVE_R2=2` the block is longer by the table ring.)
    (start != 0 && start >> 32 == 0).then_some((start, start + (185 << 20) + victory_core::r2gap::grown() as u64))
}

/// Whether `address` is in it.
pub(super) fn frame_window(address: u64) -> bool {
    frame_memory().is_some_and(|f| (f.0..f.1).contains(&address))
}

/// Whether constants are taken where their view is made (`VICTORY_NATIVE_CONSTANTS=0`: not; live
/// with `VICTORY_AB`).
fn constants_on() -> bool {
    crate::toggled!("VICTORY_NATIVE_CONSTANTS")
}

/// The longest window taken so.
const WINDOW: u32 = 16 << 10;
const RING_CHUNK: u64 = 64 << 10;
/// All the memory the windows are taken into.
const RING_BYTES: u64 = 64 << 20;
const RING_SLOTS: u32 = 64;
/// How many frames after it was made what a frame's windows took is let go (the title has two
/// frames in the air; then the submissions begun by then are waited for).
const RING_FRAMES: u64 = 6;
/// For how many frames a record's window is taken from the ring: one the title keeps longer is
/// taken by the lists, as without.
const RING_GOOD: u32 = 3;

/// Card memory the CPU maps (a resizable BAR; without it none is taken so: a shader reads a window
/// many times, and each would cross the bus). The CPU writes it and never reads it.
struct RingMemory {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    /// Chunks of [`RING_CHUNK`] bytes nobody has.
    free: Mutex<Vec<u32>>,
    /// By slot of the host view heap: the run ([`Ring::run`]) whose window's descriptor is in it.
    /// The title's threads only copy; who first puts the window into a table makes its descriptor
    /// (two lists may both do: the same one).
    shown: Vec<AtomicU32>,
}

fn ring_memory() -> Option<&'static RingMemory> {
    static MEMORY: OnceLock<Option<RingMemory>> = OnceLock::new();
    MEMORY
        .get_or_init(|| {
            let (buffer, data) = crate::host::host()?.mapped_card_buffer(RING_BYTES, false)?;
            crate::host::name(&buffer, || "constants taken where their view is made".to_owned());
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let free = Mutex::new((0..(RING_BYTES / RING_CHUNK) as u32).rev().collect());
            let shown = (0..=victory_shader::emit::view_heap_limit()).map(|_| AtomicU32::new(0)).collect();
            Some(RingMemory { buffer, data: data as usize, gpu, free, shown })
        })
        .as_ref()
}

/// What a thread's windows of a frame took.
#[derive(Default)]
pub(super) struct Took {
    chunks: Vec<u32>,
    /// Title heap, host heap, first, how many.
    slots: Vec<(usize, u64, u32, u32)>,
}

impl Drop for Took {
    fn drop(&mut self) {
        if let Some(memory) = (!self.chunks.is_empty()).then(ring_memory).flatten() {
            memory.free.lock().unwrap_or_else(|e| e.into_inner()).append(&mut self.chunks);
        }
        for (heap, id, first, n) in self.slots.drain(..) {
            crate::descriptor::release_dynamic(heap, id, first, n);
        }
    }
}

/// A title thread's windows.
#[derive(Default)]
struct Ring {
    frame: u64,
    heap: u64,
    /// The slots taken and not used: a number of their own, next, end.
    run: u32,
    next: u32,
    end: u32,
    /// The chunk being filled: where the next window goes, its end.
    at: u64,
    to: u64,
    took: Took,
}

/// A thread that ends: what its last frame's windows took goes the way of the others.
impl Drop for Ring {
    fn drop(&mut self) {
        let took = std::mem::take(&mut self.took);
        if !took.chunks.is_empty() || !took.slots.is_empty() {
            TOOK.lock().unwrap_or_else(|e| e.into_inner()).push_back((self.frame, took));
        }
    }
}

thread_local! {
    static RING: std::cell::RefCell<Ring> = std::cell::RefCell::new(Ring::default());
}

static TOOK: Mutex<std::collections::VecDeque<(u64, Took)>> = Mutex::new(std::collections::VecDeque::new());
/// Windows taken where their view was made, and those that were not.
pub(crate) static WINDOWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A frame's rings are old: let go when what was submitted has run.
pub(super) fn ring_turned(frame: u64, took: Took) {
    let mut old = Vec::new();
    {
        let mut queue = TOOK.lock().unwrap_or_else(|e| e.into_inner());
        if !took.chunks.is_empty() || !took.slots.is_empty() {
            queue.push_back((frame, took));
        }
        let now = crate::frame::current();
        while queue.front().is_some_and(|(at, _)| at + RING_FRAMES <= now) {
            old.extend(queue.pop_front());
        }
    }
    for (_, took) in old {
        crate::host::retire(took);
    }
}

/// The fifth word of a record whose fourth is the heap index of its constants.
fn constant_mark(heap: u64, words: [u32; 2], index: u32) -> u32 {
    (heap as u32 ^ 0x5a5a_a5a5).rotate_left(9) ^ words[0].rotate_left(3) ^ words[1].rotate_left(17) ^ index.wrapping_mul(0x9e37_79b1) | 1
}

/// The title made a view of constants, named `words`: what goes behind them (the heap index of the
/// descriptor, that it is one, the run it is of, where its bytes are and the frame; zeros: none).
pub(crate) fn constant_made(address: u64, size: u32, words: [u32; 2]) -> [u32; 5] {
    let none = [0; 5];
    if size == 0 || size > WINDOW || !constants_on() {
        return none;
    }
    let Some((from, to)) = frame_memory() else { return none };
    if address < from || address + u64::from(size) > to {
        return none;
    }
    let made = RING
        .try_with(|r| {
            let mut r = r.try_borrow_mut().ok()?;
            let r = &mut *r;
            let memory = ring_memory()?;
            let frame = crate::frame::current();
            if r.frame != frame {
                let (was, took) = (r.frame, std::mem::take(&mut r.took));
                *r = Ring::default();
                r.frame = frame;
                ring_turned(was, took);
            }
            if r.next == r.end {
                static RUN: AtomicU32 = AtomicU32::new(1);
                let (at, id, first) = crate::descriptor::with_view_heap_at(|at, heap| Some((at, heap.id(), heap.dynamic(RING_SLOTS)?))).flatten()?;
                r.heap = id;
                r.run = RUN.fetch_add(1, Ordering::Relaxed).max(1);
                (r.next, r.end) = (first, first + RING_SLOTS);
                r.took.slots.push((at, id, first, RING_SLOTS));
            }
            let len = u64::from(size).next_multiple_of(256);
            if r.at + len > r.to {
                let chunk = memory.free.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
                r.took.chunks.push(chunk);
                r.at = u64::from(chunk) * RING_CHUNK;
                r.to = r.at + RING_CHUNK;
            }
            let data = (memory.data as u64 + r.at) as *mut u8;
            // (Through the cache and then by whole lines: the mapping is write combined, where the
            // failing copy's byte stores are slow.)
            let mut bytes = std::mem::MaybeUninit::<[u8; WINDOW as usize]>::uninit();
            let held = bytes.as_mut_ptr().cast::<u8>();
            // SAFETY: `size` bytes fit; a source page that is not there fails the copy.
            if !(crate::safecopy::on() && unsafe { crate::safecopy::copy(held, address as *const u8, size as usize) }) {
                // SAFETY: as above.
                unsafe { held.write_bytes(0, size as usize) };
                crate::host::copy_mapped(held, address as *const u8, size as usize, false);
            }
            let whole = (size as usize).next_multiple_of(64);
            // SAFETY: inside the buffer of 16 KB, and the mapping's own bytes, this thread's.
            unsafe {
                held.add(size as usize).write_bytes(0, whole - size as usize);
                std::ptr::copy_nonoverlapping(held, data, whole);
            }
            let out = [r.next, constant_mark(r.heap, words, r.next), r.run, r.at as u32, frame as u32];
            r.at += len;
            r.next += 1;
            Some(out)
        })
        .ok()
        .flatten();
    WINDOWS[usize::from(made.is_none())].fetch_add(1, Ordering::Relaxed);
    made.unwrap_or(none)
}

/// The heap index of the window of constants the record at `handle`, named `words`, shows, if it
/// was taken when its view was made.
fn constant_index(handle: u64, host: &crate::descriptor::host::HostHeap, words: [u32; 2]) -> Option<u32> {
    // SAFETY: the record of a buffer view, 32 bytes of title memory.
    let [index, mark, run, at, frame] = unsafe { (crate::native_r2::seen(handle + 12) as *const [u32; 5]).read_unaligned() };
    if mark == 0 || mark != constant_mark(host.id(), words, index) || (crate::frame::current() as u32).wrapping_sub(frame) > RING_GOOD {
        return None;
    }
    let memory = ring_memory()?;
    let shown = memory.shown.get(index as usize)?;
    if shown.load(Ordering::Acquire) != run {
        let Some(View::Constant(_, size)) = crate::descriptor::view_at(words[0], words[1]) else { return None };
        if u64::from(at) + u64::from(size) > RING_BYTES {
            return None;
        }
        host.constant_made_held(index, &memory.buffer, memory.gpu + u64::from(at), size, memory.gpu);
        shown.store(run, Ordering::Release);
    }
    Some(index)
}

/// Since the last line: windows of constants taken where their view was made and not; kept views
/// made, made again and not kept for want of a place.
#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
pub(crate) fn line() {
    if on() {
        let [taken, not] = WINDOWS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        let [made, again, full] = native_kept::COUNTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        let free = crate::descriptor::with_view_heap_at(|_, h| h.dynamic_free()).unwrap_or((0, 0));
        tracing::info!(
            target: "victory_gpu::frames",
            "native draw: constants taken where made {taken}, not {not}; kept views made {made}, again {again}, no place {full}; dynamic slots free {} of {}",
            free.0,
            free.1
        );
    }
}

impl State {
    /// A dynamic slot of this list's.
    fn native_slot(&mut self, heap: &crate::descriptor::Heap, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        let key = std::ptr::from_ref(heap) as usize;
        let s = &mut self.native.slots;
        if s.0 != key || s.1 != host.id() || s.2 == s.3 {
            let first = host.dynamic_waiting(SLOTS)?;
            self.dynamic.push((key, host.id(), first, SLOTS));
            *s = (key, host.id(), first, first + SLOTS);
        }
        s.2 += 1;
        Some(s.2 - 1)
    }

    /// [`State::tables`] with `VICTORY_NATIVE_DRAW`: every table of the plan, by indices.
    pub(super) fn tables_native(&mut self, list: &HostList, plan: &TablePlan, compute: bool) -> Few<(u8, u32), 16> {
        let mut made = Few::default();
        let null = victory_shader::emit::view_heap_limit();
        let note = self.native.note;
        let census = native_census::on();
        let prior_on = prior::on() && crate::descriptor::stage_lifetime::native_epoch() && self.stage_live.active();
        if self.native.serial == 0 {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            self.native.serial = NEXT.fetch_add(1, Ordering::Relaxed).wrapping_add(1).max(1);
            native_kept::turn();
        }
        self.native.made.clear();
        for group in &plan.groups {
            let slot = group.slot;
            let previous = if prior_on {
                self.native.prior_fills.as_mut().and_then(|fills| fills.take(compute, slot))
            } else {
                None
            };
            // (Anything that cannot be made: block 0, null views.)
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                made.push((slot, 0));
                continue;
            };
            let Some(heap) = self.heap_of(table) else {
                made.push((slot, 0));
                continue;
            };
            if heap.samplers() {
                continue;
            }
            if census {
                native_census::heap_at(heap.start);
                native_census::add(&native_census::TABLES, 0);
            }
            let Some(host) = heap.host().filter(|_| (table - heap.start) % 32 == 0) else {
                made.push((slot, 0));
                continue;
            };
            let entries = &group.entries;
            let mut selected: Vec<u32> = group
                .indexed
                .iter()
                .map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                })
                .collect();
            selected.sort_unstable();
            selected.dedup();
            let n = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > BLOCK || last.and_then(|handle| heap.index(handle)).is_none() {
                once!(slot, n, id = "E-GPU-DRAW-NATIVE-TABLE-TOO-LONG", "a table past what the native draws take reads null views");
                made.push((slot, 0));
                continue;
            }
            let mut wanted = match group.named {
                Some(bits) if n <= 64 => selected.iter().fold(bits, |bits, &k| bits | 1 << k),
                _ => u64::MAX,
            };
            // `VICTORY_TITLE_TABLES`: a slot the title's description does not name was not written
            // for this table (it holds earlier bytes): it is not read and its entry is null.
            let described = victory_core::table_fill::described_on().then(|| victory_core::table_fill::described(table));
            if let Some(d) = &described {
                crate::title_tables::count(d.map(|(_, persistent)| persistent));
            }
            let described = described.flatten().map(|(slots, _)| slots);
            let named_slot = |k: u32| {
                described.as_ref().is_none_or(|d| d.get(k as usize / 64).is_some_and(|w| w >> (k % 64) & 1 != 0))
                    || selected.binary_search(&k).is_ok()
            };
            if described.is_some() {
                if n <= 64 {
                    let named = (0..n).filter(|&k| named_slot(k)).fold(0u64, |bits, k| bits | 1 << k);
                    crate::title_tables::left_out(u64::from((wanted & (u64::MAX >> (64 - n)) & !named).count_ones()));
                    wanted &= named;
                } else {
                    crate::title_tables::left_out((0..n).filter(|&k| !named_slot(k)).count() as u64);
                }
            }
            let read = |k: u32| if n <= 64 { wanted >> k & 1 != 0 } else { named_slot(k) };
            // Only fully declared SRV tables are eligible. In particular a
            // constant's recorded window, an indexed read or a refused view
            // must not be carried by this first migration.
            let mut prior = (prior_on && !note && !group.has_cbv && !group.has_uav
                && selected.is_empty() && n <= prior::MAX_WORDS && group.named.is_some()
                && (0..n).filter(|&k| read(k)).all(|k| group.entry(k).is_some_and(|u| u.kind == ResourceType::Srv)))
                .then(|| prior::Build::new(prior::Shape {
                    plan: plan.identity, compute, slot, heap: std::ptr::from_ref(heap) as usize,
                    host: host.id(), list: std::ptr::from_ref(list) as usize, recording: self.native.serial,
                    epoch: list.epoch(), count: n, mask: wanted & (u64::MAX >> (64 - n)),
                }, null));
            let key = {
                let mut h = RecordHash::default();
                if wanted != u64::MAX {
                    h.add([wanted as u32, (wanted >> 32) as u32, 0]);
                }
                for k in (0..n).filter(|&k| read(k)) {
                    // SAFETY: a descriptor slot in title memory.
                    let w = unsafe { (crate::native_r2::seen(table + u64::from(k) * 32) as *const [u32; 4]).read_unaligned() };
                    if described.is_some() || prior.is_some() {
                        crate::list::thin::looked_at(table + u64::from(k) * 32, [w[0], w[1], w[2]]);
                    }
                    if let Some(build) = prior.as_mut() {
                        build.observe(k, [w[0], w[1], w[2]], crate::descriptor::is_constant(w[2]));
                    }
                    // (Of constants, which window: [`constant_made`].)
                    let window = if crate::descriptor::is_constant(w[2]) { w[3].wrapping_mul(0x9e37_79b1) } else { 0 };
                    h.add([w[0], w[1], w[2] ^ window]);
                }
                (table, n, h.0)
            };
            let reader = table_reader(plan, group, STORES.get(), TESTED_DEPTH.get().0);
            let written = if cbv_snapshots() { list.writes_recorded() } else { 0 };
            if let Some(known) = self.fresh_tables.get_mut(&key)
                && known.written != written
            {
                let constants = (0..n).filter(|&k| k >= 64 || wanted >> k & 1 != 0).filter_map(|k| {
                    match crate::descriptor::view(table + u64::from(k) * 32) {
                        Some(View::Constant(address, size)) => Some((address as usize, size as usize)),
                        _ => None,
                    }
                });
                if list.written_over(known.written, constants) {
                    CBV_SNAPSHOTS[0].fetch_add(1, Ordering::Relaxed);
                    self.fresh_tables.remove(&key);
                } else {
                    known.written = written;
                }
            }
            if !note && let Some(known) = self.fresh_tables.get_mut(&key) {
                let first = known.first;
                if census {
                    native_census::add(&native_census::TABLES, 1);
                }
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once
                    && known.stamp == ready_stamp(list)
                    && let Some(depth) = known.ready.get(reader)
                {
                    if depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    made.push((slot, first * 32));
                    continue;
                }
                let depth_before = TESTED_DEPTH.get();
                let deferred_before = once && crate::residency::take_staging_deferred();
                TESTED_DEPTH.set((depth_before.0, false));
                for u in entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(view) = crate::descriptor::view(handle) {
                        readable(list, u.kind, &view);
                    }
                }
                for &k in &selected {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32)
                        && let Some(kind) = view_kind(&view)
                    {
                        readable(list, kind, &view);
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once {
                    let deferred = crate::residency::take_staging_deferred();
                    if deferred_before || deferred {
                        crate::residency::note_staging_deferred();
                    } else if let Some(known) = self.fresh_tables.get_mut(&key) {
                        known.remember_ready(ready_stamp(list), reader, depth);
                    }
                }
                made.push((slot, first * 32));
                continue;
            }
            let Some((first, at)) = self.native.entries(n) else {
                once!(id = "E-GPU-DRAW-NATIVE-ENTRIES-GONE", "no entries of the tables' index buffer are free");
                made.push((slot, u32::MAX));
                continue;
            };
            if census {
                native_census::add(&native_census::TABLES, 2);
            }
            self.fresh_tables.insert(key, FreshTable { first, made: wanted, stamp: (0, 0, 0, 0), ready: Default::default(), written });
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            if self.native.heap != host.id() {
                self.native.heap = host.id();
                self.native.views.clear();
            }
            let mut scratch_cache: Option<(ID3D12Resource, u64)> = None;
            let mut out_of_slots = false;
            for k in 0..n {
                let mut observed = None;
                let index = if !read(k) {
                    Err(false)
                } else {
                    let handle = table + u64::from(k) * 32;
                    self.native_entry(list, heap, host, group, &selected, k, handle, title_first, &mut scratch_cache, prior.as_ref().map(|_| &mut observed))
                };
                out_of_slots |= index == Err(true);
                #[cfg(feature = "diagnostics")]
                if let Some(probe) = super::interface::ui_probe_event() {
                    tracing::info!(probe, slot, entry = k, heap = host.id(), result = ?index,
                        "Frame Warp UI probe: native index-table entry (Err(false) uses null)");
                }
                if note && let Ok(index) = index {
                    self.native.made.push((slot, k, index));
                }
                if let Some(build) = prior.as_mut() {
                    build.resolved(k, index, observed);
                } else {
                    // SAFETY: entry `k < n` of the run, this list's.
                    unsafe { at.add(k as usize).write(index.unwrap_or(null)) };
                }
            }
            if out_of_slots {
                // As a table that found no dynamic slots: the draw is dropped.
                self.fresh_tables.remove(&key);
                made.push((slot, u32::MAX));
                continue;
            }
            let first = if let Some(mut build) = prior {
                build.shape.epoch = list.epoch();
                let chosen = self.native.prior_fills.get_or_insert_with(Default::default).finish(&build, previous, first);
                if chosen == first {
                    for (k, index) in build.indices().enumerate() {
                        // SAFETY: the reserved run has exactly these n words.
                        unsafe { at.add(k).write(index) };
                    }
                } else {
                    // No entry resolution reserves index words. This last
                    // reservation was never written or exposed to a draw.
                    // The old run is immutable in this state's retained blocks.
                    debug_assert_eq!(self.native.next, first + n);
                    if self.native.next == first + n {
                        self.native.next = first;
                    }
                    if let Some(known) = self.fresh_tables.get_mut(&key) {
                        known.first = chosen;
                    }
                }
                chosen
            } else {
                first
            };
            made.push((slot, first * 32));
        }
        made
    }

    /// The heap index of slot `k` of a table, its view made and brought up to date; an error:
    /// nothing to show (`false`), or no slot for it (`true`).
    #[allow(clippy::too_many_arguments)]
    fn native_entry(
        &mut self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        group: &TableGroup,
        selected: &[u32],
        k: u32,
        handle: u64,
        title_first: Option<u32>,
        scratch_cache: &mut Option<(ID3D12Resource, u64)>,
        observed: Option<&mut Option<[u32; 3]>>,
    ) -> Result<u32, bool> {
        let record = if observed.is_some() && handle != 0 {
            // SAFETY: a descriptor slot in the validated title table. Keep
            // even a negative tag observation: a later restore of the first
            // read's words must not certify a null descriptor made here.
            let words = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
            crate::list::thin::looked_at(handle, words);
            crate::descriptor::is_view_tag(words).then_some(words)
        } else {
            crate::descriptor::record_at(handle)
        };
        let Some(words) = record else {
            if group.entry(k).is_some() {
                once!(id = "E-GPU-DRAW-NATIVE-ENTRY-WITHOUT-VIEW", "a table entry without a view (native)");
            }
            return Err(false);
        };
        #[cfg(feature = "diagnostics")]
        if let Some(probe) = super::interface::ui_probe_event() {
            tracing::info!(probe, slot = group.slot, entry = k, ?words,
                view = ?crate::descriptor::view_at(words[1], words[2]),
                "Frame Warp UI probe: native entry source record (generation, not physical content proof)");
        }
        if crate::descriptor::is_constant(words[2])
            && let Some(index) = constant_index(handle, host, [words[1], words[2]])
        {
            return Ok(index);
        }
        let named = group.entry(k).map(|u| u.kind);
        let shown = named.is_some() || selected.binary_search(&k).is_ok();
        if matches!(named, None | Some(ResourceType::Srv)) && native_kept::on()
            && (!crate::descriptor::stage_lifetime::native_epoch() || self.stage_live.active())
        {
            let at = (std::ptr::from_ref(heap) as usize, host.id());
            if let Some((index, texture, tell, materialized)) = native_kept::entry(list, words, at, host, shown, (self.native.serial, self.stage_live.serial()), title_first.map(|t| t + k)) {
                // Only an admitted shared stage entry may carry a vector.
                // The fallback creates a list-owned descriptor but cannot
                // distinguish a refused view from a successfully made one.
                if materialized && let Some(observed) = observed {
                    *observed = Some(words);
                }
                if texture
                    && let Some(title) = title_first
                    && (tell || crate::descriptor::host::tabled_reread() && shown && host.texture_slot_queued(title + k))
                {
                    host.texture_slot_tabled(title + k, shown);
                    if shown {
                        host.mirror_after(list, title + k, handle);
                    }
                }
                return Ok(index);
            }
        }
        let census = native_census::on();
        if census {
            let view = crate::descriptor::view_at(words[1], words[2]);
            native_census::add(&native_census::ENTRIES, native_census::kind(view.as_ref()));
            if let Some(view) = &view {
                native_census::placed_at(view, false);
            }
        }
        if !self.native.views.contains_key(&words) {
            let view = crate::descriptor::view_at(words[1], words[2]).ok_or(false)?;
            if census {
                native_census::add(&native_census::MADE, native_census::kind(Some(&view)));
                native_census::again_placed(&view);
                native_census::placed_at(&view, true);
            }
            if let View::Constant(address, size) = view {
                return self.native_constant(list, heap, host, address, size, scratch_cache);
            }
            let index = self.native_slot(heap, host).ok_or(true)?;
            host.make_at(index, &view);
            let made = NativeView {
                index,
                kind: view_kind(&view),
                texture: crate::descriptor::host::is_texture_view(&view),
                view,
                ready: (0, 0, false),
                tabled: None,
            };
            self.native.views.insert(words, made);
        }
        let Some(made) = self.native.views.get_mut(&words) else { return Err(false) };
        let kind = group.entry(k).map(|u| u.kind).or_else(|| selected.binary_search(&k).ok().and(made.kind));
        if let Some(kind) = kind {
            let tested = TESTED_DEPTH.get();
            if kind == ResourceType::Srv && made.ready.0 == list.epoch() && made.ready.1 == tested.0 {
                if made.ready.2 {
                    TESTED_DEPTH.set((tested.0, true));
                }
            } else {
                if census {
                    native_census::add(&native_census::READY, native_census::kind(Some(&made.view)));
                }
                let _ = crate::residency::take_staging_deferred();
                TESTED_DEPTH.set((tested.0, false));
                readable(list, kind, &made.view);
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((tested.0, tested.1 || depth));
                if kind == ResourceType::Srv && !crate::residency::take_staging_deferred() {
                    made.ready = (list.epoch(), tested.0, depth);
                }
            }
        }
        if let Some(title) = title_first
            && made.texture
            && (made.tabled != Some((title + k, kind.is_some()))
                || (crate::descriptor::host::tabled_reread() && kind.is_some() && host.texture_slot_queued(title + k)))
        {
            made.tabled = Some((title + k, kind.is_some()));
            host.texture_slot_tabled(title + k, kind.is_some());
            if kind.is_some() {
                host.mirror_after(list, title + k, handle);
            }
        }
        Ok(made.index)
    }

    /// A constant buffer's window: its bytes taken when the list is submitted, a view of them in a
    /// slot of the list's.
    fn native_constant(
        &mut self,
        list: &HostList,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        address: u64,
        size: u32,
        scratch_cache: &mut Option<(ID3D12Resource, u64)>,
    ) -> Result<u32, bool> {
        if native_census::on() {
            native_census::again(0, address, size);
        }
        let index = self.native_slot(heap, host).ok_or(true)?;
        let Some((gpu, to, base)) = list.scratch_cached(u64::from(size), scratch_cache) else {
            return Err(false);
        };
        let Some((buffer, _)) = scratch_cache.as_ref() else { return Err(false) };
        let slot = (std::ptr::from_ref(heap) as usize, index);
        // (Inside a title buffer whose host copy is in the card's memory: read there.)
        if crate::port_cbv::card_on()
            && let Some(shadow) = crate::shadow::peek(address, u64::from(size)).filter(|s| s.carded())
            && host.constant_raw_at_known(index, &shadow.buffer, shadow.gpu(address), size, None)
        {
            crate::declare::constants_read(address as usize);
            shadow.refresh(list, address, u64::from(size));
            list.defer_constants_viewed(to, address as *const u8, slot, shadow, (buffer.clone(), gpu, size));
            return Ok(index);
        }
        list.defer_constants(to, address as *const u8, size as usize, slot);
        host.constant_made_held(index, buffer, gpu, size, base);
        Ok(index)
    }
}
