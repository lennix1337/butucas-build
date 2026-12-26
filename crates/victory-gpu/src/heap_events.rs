//! The title's statements that a range of its graphics heap is written, heard for `crate::heapfeed`: seventeen
//! detours on the title's own functions, each turning its arguments into byte ranges of title memory and calling
//! [`crate::heapfeed::written`]. What the feed does with a range is its own.
//!
//! The roles and the structure offsets are those of a sibling tree's `heap_events.rs` (same lineage, GPL-3.0-or-later;
//! its `HeapEvents` table is for the same image hash as ours), each one confirmed again in this image with the
//! decompiler before it was written to the title folder (notes in the title notes' index, "graphics-heap announcement
//! hooks"). Nothing about the title's image is in this file: every place and every offset is a fact of the title
//! folder (`heapfeed.*`). With one of them missing, or its bytes different,
//! nothing is hooked and the heap is asked as before (`apps/victory` `heap_feed_hooks`).
//!
//! What is left out of the sibling's port: the guard against a stall in the view finish job (it changes what the title
//! draws, which is not a statement), the diagnostics-only hit-record hook and its table-slot census, and the
//! reflex-frame notice its flip hook also made.
//!
//! The hooks run on the title's threads, before or after the function as the sibling's notes say each statement
//! needs; a hook does nothing but read the title's structures (each read is of memory the function itself reads
//! next to the same call) and set bits in the feed.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use crate::heapfeed::{self, Event};

/// The hooks in the order they are placed (the enqueues and the discard first, which take what the kicks note and
/// mark; the flip before the write-back, whose marks it takes): fact key, our function, the slot of the original.
/// `None` when the facts do not all exist (`prepare`).
pub struct Hook {
    pub key: &'static str,
    pub hook: usize,
    pub original: &'static AtomicUsize,
}

/// The functions as they were, one per hook.
static ORIGINALS: [AtomicUsize; 17] = [const { AtomicUsize::new(0) }; 17];
const WRITEBACK: usize = 0;
const FLIP: usize = 1;
const ENQUEUE_LISTS: usize = 2;
const ENQUEUE_BATCH: usize = 3;
const KICK: usize = 4;
const KICK_ASYNC: usize = 5;
const END_PHASE_SUBMIT: usize = 6;
const MATERIAL_CREATE: usize = 7;
const MATERIAL_SET_PARAM: usize = 8;
const MATERIAL_SET_TEXTURE: usize = 9;
const MATERIAL_REBUILD_TEXTURES: usize = 10;
const MATERIAL_BIND: usize = 11;
const RECORD_REBUILD: usize = 12;
const DRAWPACKET_BUILD: usize = 13;
const DISCARD_BATCH: usize = 14;
const VIEW_FINISH: usize = 15;
const MATERIAL_COPY_PARAM: usize = 16;

/// The structure offsets, as the title folder gives them (`heapfeed.<group>.<field>`).
#[derive(Default)]
struct Facts {
    view_at: usize,
    lists: usize,
    list_stride: usize,
    count_at: usize,
    entries_at: usize,
    entry: usize,
    entry_entity_at: usize,
    skip_at: usize,
    skip_bit: u8,
    item_count_at: usize,
    items_at: usize,
    items_most: usize,
    item_key_at: usize,
    view_shift: u32,
    sub_shift: u32,
    sub_mask: u32,
    lod_lists_at: usize,
    lods: usize,
    list_entry: usize,
    record_count_at: usize,
    draws_at: usize,
    draw_stride: usize,
    draw_count_at: usize,
    counters_at: usize,
    counter_stride: usize,

    fh_base: usize,
    fh_state: usize,
    fh_buffers: usize,
    fh_buffer_stride: usize,
    fh_buffer_slots: usize,
    fh_sizes: usize,
    fh_counts: usize,
    fh_written_back: Vec<usize>,
    fh_fed: Vec<usize>,

    pool_base: usize,
    pool_size: usize,
    page_count: usize,
    page_size: usize,
    batch_entries_at: usize,
    entry_next_at: usize,
    entry_freed_at: usize,
    page_next_at: usize,
    page_memory_at: usize,
    entry_taken_at: usize,
    page_next_taken_at: usize,
    page_at: usize,
    cursor_at: usize,
    left_at: usize,
    trim: usize,
    context_cmdbuf_at: usize,
    submit_flag_at: usize,
    submit_flag: u8,

    handles_at: usize,
    handle: usize,
    stamp_at: usize,
    block_count_at: usize,
    block_sizes_at: usize,
    params_at: usize,
    param_stride: usize,
    param_block_at: usize,
    param_kind_at: usize,
    param_constant: u8,
    table_slots_at: usize,
    table_slot: usize,
    bind_root_at: usize,
    bind_view_at: usize,
    bind_textures_at: usize,
    no_root_constant: u8,

    rebuild_at: usize,
    index_mask: usize,
    record_pool: usize,
    records_at: usize,
    stride_at: usize,
    record: usize,

    draw_record_at: usize,
    draw_record: usize,
}

/// Reads the facts; the name of the first one missing if any is.
struct Loader(Option<String>);

impl Loader {
    fn num(&mut self, key: &str) -> usize {
        match victory_core::title::number(&format!("heapfeed.{key}")).and_then(|n| usize::try_from(n).ok()) {
            Some(n) => n,
            None => {
                self.0.get_or_insert_with(|| format!("heapfeed.{key}"));
                0
            }
        }
    }

    fn list(&mut self, key: &str) -> Vec<usize> {
        let list: Vec<usize> = victory_core::title::list(&format!("heapfeed.{key}")).iter().filter_map(|s| s.parse().ok()).collect();
        if list.is_empty() {
            self.0.get_or_insert_with(|| format!("heapfeed.{key}"));
        }
        list
    }
}

impl Facts {
    fn load() -> Result<Facts, String> {
        let mut l = Loader(None);
        let f = Facts {
            view_at: l.num("view.view_at"),
            lists: l.num("view.lists"),
            list_stride: l.num("view.list_stride"),
            count_at: l.num("view.count_at"),
            entries_at: l.num("view.entries_at"),
            entry: l.num("view.entry"),
            entry_entity_at: l.num("view.entry_entity_at"),
            skip_at: l.num("view.skip_at"),
            skip_bit: l.num("view.skip_bit") as u8,
            item_count_at: l.num("view.item_count_at"),
            items_at: l.num("view.items_at"),
            items_most: l.num("view.items_most"),
            item_key_at: l.num("view.item_key_at"),
            view_shift: l.num("view.view_shift") as u32,
            sub_shift: l.num("view.sub_shift") as u32,
            sub_mask: l.num("view.sub_mask") as u32,
            lod_lists_at: l.num("view.lod_lists_at"),
            lods: l.num("view.lods"),
            list_entry: l.num("view.list_entry"),
            record_count_at: l.num("view.record_count_at"),
            draws_at: l.num("view.draws_at"),
            draw_stride: l.num("view.draw_stride"),
            draw_count_at: l.num("view.draw_count_at"),
            counters_at: l.num("view.counters_at"),
            counter_stride: l.num("view.counter_stride"),
            fh_base: l.num("frame.base"),
            fh_state: l.num("frame.state"),
            fh_buffers: l.num("frame.buffers"),
            fh_buffer_stride: l.num("frame.buffer_stride"),
            fh_buffer_slots: l.num("frame.buffer_slots"),
            fh_sizes: l.num("frame.sizes"),
            fh_counts: l.num("frame.counts"),
            fh_written_back: l.list("frame.written_back"),
            fh_fed: l.list("frame.fed"),
            pool_base: l.num("transient.pool_base"),
            pool_size: l.num("transient.pool_size"),
            page_count: l.num("transient.page_count"),
            page_size: l.num("transient.page_size"),
            batch_entries_at: l.num("transient.batch_entries_at"),
            entry_next_at: l.num("transient.entry_next_at"),
            entry_freed_at: l.num("transient.entry_freed_at"),
            page_next_at: l.num("transient.page_next_at"),
            page_memory_at: l.num("transient.page_memory_at"),
            entry_taken_at: l.num("transient.entry_taken_at"),
            page_next_taken_at: l.num("transient.page_next_taken_at"),
            page_at: l.num("transient.page_at"),
            cursor_at: l.num("transient.cursor_at"),
            left_at: l.num("transient.left_at"),
            trim: l.num("transient.trim"),
            context_cmdbuf_at: l.num("transient.context_cmdbuf_at"),
            submit_flag_at: l.num("transient.submit_flag_at"),
            submit_flag: l.num("transient.submit_flag") as u8,
            handles_at: l.num("material.handles_at"),
            handle: l.num("material.handle"),
            stamp_at: l.num("material.stamp_at"),
            block_count_at: l.num("material.block_count_at"),
            block_sizes_at: l.num("material.block_sizes_at"),
            params_at: l.num("material.params_at"),
            param_stride: l.num("material.param_stride"),
            param_block_at: l.num("material.param_block_at"),
            param_kind_at: l.num("material.param_kind_at"),
            param_constant: l.num("material.param_constant") as u8,
            table_slots_at: l.num("material.table_slots_at"),
            table_slot: l.num("material.table_slot"),
            bind_root_at: l.num("material.bind_root_at"),
            bind_view_at: l.num("material.bind_view_at"),
            bind_textures_at: l.num("material.bind_textures_at"),
            no_root_constant: l.num("material.no_root_constant") as u8,
            rebuild_at: l.num("record.rebuild_at"),
            index_mask: l.num("record.index_mask"),
            record_pool: l.num("record.pool"),
            records_at: l.num("record.records_at"),
            stride_at: l.num("record.stride_at"),
            record: l.num("record.record"),
            draw_record_at: l.num("draw_record_at"),
            draw_record: l.num("draw_record"),
        };
        match l.0 {
            None => Ok(f),
            Some(missing) => Err(missing),
        }
    }
}

/// The facts and the image's base, set before the first detour is placed.
static TABLE: OnceLock<(Facts, usize)> = OnceLock::new();

/// Whether the hooks go in: `VICTORY_HEAP_FEED=1`, or `VICTORY_AB` names the switch (its phases then turn the feed
/// on and off, [`crate::heapfeed`]). Read once at load; without it nothing is hooked. Off since 22/12: in 112
/// diagnostics runs with the hooks in, no region was ever asked of the kernel, so none was audited, none became fed
/// and no statement was ever read, while the title's threads made some 10,000 of them a frame.
pub fn wanted() -> bool {
    #[cfg(feature = "ab")]
    if crate::ab::bit("VICTORY_HEAP_FEED").is_some() {
        return true;
    }
    crate::asked_for!("VICTORY_HEAP_FEED")
}

/// The hooks to place for the image at `base`, if every fact is in the title folder; otherwise the name of the
/// first that is not. Nothing is hooked by this.
pub fn prepare(base: usize) -> Result<Vec<Hook>, String> {
    let facts = Facts::load()?;
    let _ = TABLE.set((facts, base));
    let h = |key: &'static str, hook: usize, row: usize| Hook { key, hook, original: &ORIGINALS[row] };
    Ok(vec![
        h("heapfeed.enqueue_lists", enqueueing_lists as *const () as usize, ENQUEUE_LISTS),
        h("heapfeed.enqueue_batch", enqueueing_batch as *const () as usize, ENQUEUE_BATCH),
        h("heapfeed.discard_batch", discarding as *const () as usize, DISCARD_BATCH),
        h("heapfeed.kick", kicking as *const () as usize, KICK),
        h("heapfeed.end_phase_submit", phase_submitting as *const () as usize, END_PHASE_SUBMIT),
        h("heapfeed.kick_async", kicking_async as *const () as usize, KICK_ASYNC),
        h("heapfeed.flip", flipping as *const () as usize, FLIP),
        h("heapfeed.writeback", written_back as *const () as usize, WRITEBACK),
        h("heapfeed.material_create", material_created as *const () as usize, MATERIAL_CREATE),
        h("heapfeed.material_set_param", material_param_set as *const () as usize, MATERIAL_SET_PARAM),
        h("heapfeed.material_copy_param", material_param_copied as *const () as usize, MATERIAL_COPY_PARAM),
        h("heapfeed.material_set_texture", material_texture_set as *const () as usize, MATERIAL_SET_TEXTURE),
        h("heapfeed.material_rebuild_textures", material_textures_rebuilt as *const () as usize, MATERIAL_REBUILD_TEXTURES),
        h("heapfeed.material_bind", material_binding as *const () as usize, MATERIAL_BIND),
        h("heapfeed.record_rebuild", record_rebuilt as *const () as usize, RECORD_REBUILD),
        h("heapfeed.drawpacket_build", drawpacket_built as *const () as usize, DRAWPACKET_BUILD),
        h("heapfeed.view_finish", view_finished as *const () as usize, VIEW_FINISH),
    ])
}

/// Every hook is in: statements will come.
pub fn all_placed() {
    heapfeed::hooked();
}

/// # Safety
/// Slot `row` of [`ORIGINALS`] holds the function as it was, of type `F` (stored by the detour before the hook could
/// be reached).
unsafe fn original<F: Copy>(row: usize) -> F {
    let at = ORIGINALS[row].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// A field of a title structure.
///
/// # Safety
/// `address` is readable for a `T`.
unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_unaligned() }
}

/// A title global, which other threads may store meanwhile (a single aligned load).
///
/// # Safety
/// `address` is a global of the title's image, aligned for a `T`.
unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_volatile() }
}

/// What the detours saw that the reading of the title's code says does not happen, by the indices below: a walk of a
/// page chain longer than the pool has pages (stopped there); a page or a kept cursor outside the transient pool or
/// its page (not marked); a page's mark below its cursor, so of an earlier lifetime of the page (ignored).
static SEEN: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const WALK_STOPPED: usize = 0;
const OUTSIDE: usize = 1;
const STALE_MARK: usize = 2;

fn seen(what: usize, n: u64) {
    SEEN[what].fetch_add(n, Ordering::Relaxed);
}

/// The flips between two lines of [`SEEN`].
const FLIPS_PER_LINE: u64 = 600;
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A walk's bound where the title gives none (the entries of a batch, and the pages before the pool is known): a
/// guard against a wrong offset on a title thread, far above what a batch holds.
const WALK_GUARD: usize = 1 << 16;

/// The transient pool as `transient_pool_init` made it, and per page the cursor its holder had at its last kick (0:
/// none since its last release).
struct Pool {
    base: usize,
    page: usize,
    marks: Box<[AtomicUsize]>,
}

impl Pool {
    /// The mark of the page at `memory`, if it is a page of the pool.
    fn mark(&self, memory: usize) -> Option<&AtomicUsize> {
        let offset = memory.wrapping_sub(self.base);
        if !offset.is_multiple_of(self.page) {
            return None;
        }
        self.marks.get(offset / self.page)
    }
}

/// The detours' own state: how far each frame heap's write-back job went (per heap of `written_back`, the base it wrote
/// back from and the end of its range; (0, 0) none since the last flip), and the transient pages' marks. The job writes
/// on its thread and the flip reads on the update thread; a page's mark is set by its context's thread at a kick and
/// taken by the enqueuing or discarding thread at its release, which follows the page's retirement. The enqueues and
/// the discard are the only releases of a page to the free list.
struct Marks {
    heaps: Mutex<[(usize, usize); 3]>,
    pool: OnceLock<Pool>,
}

static MARKS: Marks = Marks { heaps: Mutex::new([(0, 0); 3]), pool: OnceLock::new() };

impl Marks {
    /// The write-back job wrote heap `i` back from its base to `end`.
    fn job_wrote(&self, i: usize, base: usize, end: usize) {
        if let Some(at) = self.heaps.lock().unwrap_or_else(PoisonError::into_inner).get_mut(i) {
            *at = (base, end);
        }
    }

    /// Where the job's range of heap `i` ended, if it was of the buffer at `base`; forgotten either way (the flip
    /// moves the heap on).
    fn job_end(&self, i: usize, base: usize) -> Option<usize> {
        let mut heaps = self.heaps.lock().unwrap_or_else(PoisonError::into_inner);
        let (of, end) = std::mem::take(heaps.get_mut(i)?);
        (of == base && base != 0).then_some(end)
    }

    /// The transient pool, once the title has made it.
    fn pool(&self, t: &Facts, image: usize) -> Option<&Pool> {
        if let Some(pool) = self.pool.get() {
            return Some(pool);
        }
        // SAFETY: the title's globals, aligned, in its mapped image; written once by the pool's init before any page
        // is handed out.
        let (base, page, count) = unsafe {
            (
                global::<usize>(image + t.pool_base),
                global::<u32>(image + t.page_size) as usize,
                global::<u32>(image + t.page_count) as usize,
            )
        };
        if base == 0 || page == 0 || count == 0 {
            return None;
        }
        let marks = (0..count).map(|_| AtomicUsize::new(0)).collect();
        let _ = self.pool.set(Pool { base, page, marks });
        self.pool.get()
    }
}

/// In place of `xmem_cache_writeback_range(address, len)`: the range is final; a range from the current base of a heap
/// the job writes back is the job's (no other writer starts there), and its end is that heap's mark. Then the function.
extern "system" fn written_back(address: usize, len: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(WRITEBACK) };
    if !heapfeed::on() {
        return original(address, len);
    }
    if let Some((t, image)) = TABLE.get() {
        if len > 0 {
            heapfeed::written(address, len, Event::WriteBack);
        }
        for (i, &heap) in t.fh_written_back.iter().enumerate() {
            // SAFETY: the title's global, eight bytes per heap.
            let base: usize = unsafe { global(image + t.fh_base + size_of::<u64>() * heap) };
            if base != 0 && base == address {
                MARKS.job_wrote(i, base, address + len);
            }
        }
    }
    original(address, len)
}

/// In place of `frameheap_flip()`: before the function, the bottom-up ranges of the written-back heaps that the job
/// did not write back (from its mark, or from the base without one, to the bottom cursor), the regions of the heap as
/// they stand, the transient pool, and the flip.
extern "system" fn flipping() -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn() -> u64 = unsafe { original(FLIP) };
    if !heapfeed::on() {
        return original();
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the facts' globals of this image; the flip runs on the update thread with the render thread idle, so
        // each heap's base and cursors are those of the ending frame.
        unsafe { flip_ranges(t, *image) };
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if flips.is_multiple_of(FLIPS_PER_LINE) {
            print_seen();
        }
    }
    original()
}

/// # Safety
/// `t` is the facts of the image at `image`, whose frame heaps and pool are laid out.
unsafe fn flip_ranges(t: &Facts, image: usize) {
    for (i, &heap) in t.fh_written_back.iter().enumerate() {
        // SAFETY: by the contract, eight bytes per heap each; the state's low dword is the bottom cursor.
        let (base, state) = unsafe {
            (
                global::<usize>(image + t.fh_base + size_of::<u64>() * heap),
                global::<u64>(image + t.fh_state + size_of::<u64>() * heap),
            )
        };
        let start = MARKS.job_end(i, base).unwrap_or(base);
        let end = base + (state as u32) as usize;
        if base != 0 && end > start {
            heapfeed::written(start, end - start, Event::Flip);
        }
    }
    // The regions the feed may answer for: every buffer of the heaps the facts name and the transient pool. Frame
    // heap 4 (the card's own in the sibling) is not among them unless the facts name it. Nor is the gpupool region:
    // the title's write-back job states it whole every frame, so an answer from statements would copy all of it once
    // a frame where the kernel names the few pages written.
    // What of these lies in the card's mapped memory (`VICTORY_NATIVE_R2`) is never asked about, so it is no region:
    // it would stay in probing with no audit round for good.
    let mut regions: Vec<(String, usize, usize)> = Vec::with_capacity(t.fh_fed.len() * t.fh_buffer_slots + 2);
    let mut region = |name: String, at: usize, bytes: usize| {
        if crate::native_r2::owns_range(at, bytes) {
            let parts = crate::native_r2::outside(at, bytes).into_iter().filter(|&(_, len)| len != 0);
            regions.extend(parts.map(|(from, len)| (name.clone(), from, from + len)));
        } else {
            regions.push((name, at, at + bytes));
        }
    };
    for &heap in &t.fh_fed {
        // SAFETY: by the contract, a u32 per heap each and the heap's buffer slots.
        unsafe {
            let count = (global::<u32>(image + t.fh_counts + size_of::<u32>() * heap) as usize).min(t.fh_buffer_slots);
            let size = global::<u32>(image + t.fh_sizes + size_of::<u32>() * heap) as usize;
            for slot in 0..count {
                let buffer: usize = global(image + t.fh_buffers + t.fh_buffer_stride * heap + size_of::<u64>() * slot);
                if buffer != 0 && size != 0 {
                    region(format!("frame heap {heap} buffer {slot}"), buffer, size);
                }
            }
        }
    }
    // SAFETY: by the contract: the transient pool's address and size.
    let (transient, transient_bytes) =
        unsafe { (global::<usize>(image + t.pool_base), global::<u64>(image + t.pool_size) as usize) };
    if transient != 0 && transient_bytes != 0 {
        region("the transient pool".to_owned(), transient, transient_bytes);
    }
    heapfeed::set_regions(&regions);
}

/// The line of what the detours saw ([`SEEN`]).
fn print_seen() {
    let n = |i: usize| SEEN[i].load(Ordering::Relaxed);
    tracing::debug!(
        "heap events: since the start: page walks stopped at the pool's length {}, pages or cursors outside the pool {}, marks of a page's earlier lifetime {}",
        n(WALK_STOPPED),
        n(OUTSIDE),
        n(STALE_MARK),
    );
}

/// Each page on the freed chains of a batch's entries, the pages the title releases with the batch: `each(pool,
/// memory, page size)`.
///
/// # Safety
/// `batch` is a submit batch the title passed to an enqueue or a discard, alive for the call, laid out as the facts
/// say; `t` is the facts of the image at `image`.
unsafe fn walk_freed(t: &Facts, image: usize, batch: usize, each: impl FnMut(Option<&Pool>, usize, usize)) {
    // SAFETY: by the contract.
    unsafe { walk_pages(t, image, batch, t.entry_freed_at, t.page_next_at, each) };
}

/// Each page on one chain of a batch's entries: the chain whose head is at `head_at` of an entry and whose link is at
/// `next_at` of a page record.
///
/// # Safety
/// As [`walk_freed`]; the two offsets are those of one of an entry's page chains.
unsafe fn walk_pages(
    t: &Facts,
    image: usize,
    batch: usize,
    head_at: usize,
    next_at: usize,
    mut each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let pool = MARKS.pool(t, image);
    // SAFETY: by the contract, the title's global.
    let page = pool.map_or_else(|| unsafe { global::<u32>(image + t.page_size) } as usize, |p| p.page);
    if batch == 0 || page == 0 {
        return;
    }
    // A page is on one chain at a time.
    let most = pool.map_or(WALK_GUARD, |p| p.marks.len());
    let (mut entries, mut pages) = (0, 0);
    // SAFETY: by the contract: the batch's entries and their page chains, each ending at 0, every link read only when
    // not 0.
    unsafe {
        let mut entry: usize = load(batch + t.batch_entries_at);
        while entry != 0 {
            entries += 1;
            if entries > WALK_GUARD {
                seen(WALK_STOPPED, 1);
                return;
            }
            let mut record: usize = load(entry + head_at);
            while record != 0 {
                pages += 1;
                if pages > most {
                    seen(WALK_STOPPED, 1);
                    return;
                }
                each(pool, load(record + t.page_memory_at), page);
                record = load(record + next_at);
            }
            entry = load(entry + t.entry_next_at);
        }
    }
}

/// The pages on the freed chains of a batch's entries are final: each goes up whole, or below its mark if it was kicked
/// (the bytes above went up at the kicks), and its mark is forgotten.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn release_freed(t: &Facts, image: usize, batch: usize) {
    // SAFETY: by the contract.
    unsafe { walk_freed(t, image, batch, release_page) };
}

/// What a keep-enqueue's context holds at its nested enqueue: its kept page's memory (0: none), and the page it kept at
/// its keep-enqueue before with the cursor it had there, if it has left that page since.
#[derive(Clone, Copy, Default)]
struct Held {
    kept: usize,
    left: Option<(usize, usize)>,
}

/// Per context (its page state's address): the page it kept at its last keep-enqueue of the graphics queue and its
/// cursor there, which is that page's mark until the page is released.
static LAST_KEPT: Mutex<BTreeMap<usize, (usize, usize)>> = Mutex::new(BTreeMap::new());

/// The pages a batch of the graphics queue names, at its enqueue. Its freed pages are final ([`release_freed`]). So are
/// the pages its context retired and still holds: a context changes page when the current one is full and drops only
/// its own reference to the old one, while every constants block bound from it keeps one until its slot is bound again
/// or the context closes, and the lists a kick enqueues read it. The title names those pages at the enqueue: every
/// page first taken since the context's enqueue before is on a chain of the batch's entries, and the one other page
/// written since then is the page kept there, which the layer knows by its mark. Each that is neither freed nor kept
/// goes up, whole, or below its mark: nothing but the CPU writes a page of the pool, and below a retired page's last
/// cursor lie bytes no list of this lifetime reads. Its release later sends it again.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn enqueue_pages(t: &Facts, image: usize, batch: usize, held: Held) {
    let mut freed = Vec::new();
    // SAFETY: by the contract.
    unsafe {
        walk_freed(t, image, batch, |pool, memory, page| {
            freed.push(memory);
            release_page(pool, memory, page);
        });
        walk_pages(t, image, batch, t.entry_taken_at, t.page_next_taken_at, |_, memory, page| {
            if memory != 0 && memory != held.kept && !freed.contains(&memory) {
                heapfeed::written(memory, page, Event::TransientRetired);
            }
        });
    }
    // The page kept at the keep-enqueue before, left since and not released with this batch (its mark is still that
    // cursor).
    if let Some((memory, cursor)) = held.left
        && cursor > memory
        && let Some(mark) = MARKS.pool(t, image).and_then(|p| p.mark(memory))
        && mark.load(Ordering::Acquire) == cursor
    {
        heapfeed::written(memory, cursor - memory, Event::TransientRetired);
    }
}

/// One released page at `memory`, `page` bytes.
fn release_page(pool: Option<&Pool>, memory: usize, page: usize) {
    if memory == 0 {
        seen(OUTSIDE, 1);
        return;
    }
    let end = memory + page;
    let mark = match pool.and_then(|p| p.mark(memory)) {
        Some(mark) => mark.swap(0, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match mark {
        0 => end,
        m if (memory..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top > memory {
        heapfeed::written(memory, top - memory, Event::TransientRelease);
    }
}

/// A context's page state as it stands.
#[derive(Clone, Copy)]
struct PageState {
    /// The page record (0: no page), the page's memory and the cursor.
    record: usize,
    memory: usize,
    cursor: usize,
    /// The bytes left below the cursor.
    left: usize,
}

/// # Safety
/// `cmdbuf` is a context's page state, laid out as `t` says.
unsafe fn page_state(t: &Facts, cmdbuf: usize) -> PageState {
    // SAFETY: by the contract; the record's memory read only when there is a record.
    unsafe {
        let record: usize = load(cmdbuf + t.page_at);
        PageState {
            record,
            memory: if record == 0 { 0 } else { load(record + t.page_memory_at) },
            cursor: load(cmdbuf + t.cursor_at),
            left: load::<u32>(cmdbuf + t.left_at) as usize,
        }
    }
}

/// Where a cursor stands after the trim before a keep-enqueue.
fn trimmed(t: &Facts, state: PageState) -> usize {
    // A trim of zero in the facts is no trim (a remainder by zero would abort the title inside its hook).
    state.cursor - state.cursor.checked_rem(t.trim).unwrap_or(0).min(state.left)
}

/// The kept page of `cmdbuf` as it stands: from its cursor up to its mark, or to its end without one, is final, and the
/// mark moves to the cursor. The state read, if the context has a page in the pool.
///
/// # Safety
/// As [`page_state`]; `t` is the facts of the image at `image`.
unsafe fn kept(t: &Facts, image: usize, cmdbuf: usize) -> Option<PageState> {
    // SAFETY: by the contract.
    let state = unsafe { page_state(t, cmdbuf) };
    if state.record == 0 {
        return None;
    }
    let pool = MARKS.pool(t, image)?;
    let end = state.memory + pool.page;
    if state.memory == 0 || !(state.memory..=end).contains(&state.cursor) {
        seen(OUTSIDE, 1);
        return None;
    }
    // A page outside the pool has no mark: its kicks and its release each tell it whole.
    let previous = match pool.mark(state.memory) {
        Some(mark) => mark.swap(state.cursor, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match previous {
        0 => end,
        m if (state.cursor..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top > state.cursor {
        heapfeed::written(state.cursor, top - state.cursor, Event::TransientKick);
    }
    Some(state)
}

/// A keep-enqueue of the graphics queue running on this thread: its context's page state.
#[derive(Clone, Copy)]
struct Keeping {
    cmdbuf: usize,
}

thread_local! {
    /// The keep-enqueue this thread is in, until the nested enqueue takes it or the outer function returns.
    static KEEPING: Cell<Option<Keeping>> = const { Cell::new(None) };
}

/// The note of a keep-enqueue, cleared when the outer function returns.
struct KeepNote(Option<Keeping>);

impl KeepNote {
    fn new(keeping: Keeping) -> Self {
        KeepNote(KEEPING.replace(Some(keeping)))
    }
}

impl Drop for KeepNote {
    fn drop(&mut self) {
        KEEPING.set(self.0);
    }
}

/// The note for a keep-enqueue of `cmdbuf` at the outer function's entry.
fn keep_note(cmdbuf: usize) -> KeepNote {
    KeepNote::new(Keeping { cmdbuf })
}

/// At the nested enqueue of a keep-enqueue on this thread (after the list close and the trim, before anything is
/// posted): the kept page from the cursor as it stands now. What the context holds, for [`enqueue_pages`].
///
/// # Safety
/// As [`kept`]; the note's page state is the title's, alive while the outer function runs.
unsafe fn kept_at_enqueue(t: &Facts, image: usize, keeping: Keeping) -> Held {
    // SAFETY: by the contract.
    let now = unsafe { kept(t, image, keeping.cmdbuf) };
    let mut last = LAST_KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(now) = now else {
        last.remove(&keeping.cmdbuf);
        return Held::default();
    };
    let before = last.insert(keeping.cmdbuf, (now.memory, now.cursor));
    drop(last);
    Held { kept: now.memory, left: before.filter(|b| b.0 != now.memory) }
}

/// In place of `frame_gpuqueue_enqueue_lists(batch, ...)`: a keep-enqueue this thread is in reports its context's kept
/// page; the batch's freed pages are final, and the pages its context retired and still holds ([`enqueue_pages`]); then
/// the function.
extern "system" fn enqueueing_lists(batch: usize, b: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_LISTS) };
    if !heapfeed::on() {
        return original(batch, b, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the context of the keep-enqueue this call is nested in, on this thread.
        let held = KEEPING.take().map_or_else(Held::default, |keeping| unsafe { kept_at_enqueue(t, *image, keeping) });
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { enqueue_pages(t, *image, batch, held) };
    }
    original(batch, b, c)
}

/// In place of `frame_gpuqueue_enqueue_batch(queue, batch, ...)`: the batch's freed pages are final; then the function.
extern "system" fn enqueueing_batch(queue: usize, batch: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { release_freed(t, *image, batch) };
    }
    original(queue, batch, c)
}

/// In place of `frame_gpuqueue_discard_batch_items_q(queue, batch)`: the pages on the batch's freed chains go back to
/// the free list unexecuted; nothing goes up (no list reads them), and their marks are forgotten so that none outlives
/// the release. Then the function.
extern "system" fn discarding(queue: usize, batch: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(DISCARD_BATCH) };
    if !heapfeed::on() {
        return original(queue, batch);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe {
            walk_freed(t, *image, batch, |pool, memory, _| {
                if let Some(mark) = pool.and_then(|p| p.mark(memory)) {
                    mark.store(0, Ordering::Release);
                }
            })
        };
    }
    original(queue, batch)
}

/// In place of `gctx_kick_q(cmdbuf, &token, ctx)`: the kick is noted on this thread for the nested
/// `frame_gpuqueue_enqueue_lists`, which reports the kept page after the close and the trim; then the function.
extern "system" fn kicking(cmdbuf: usize, token: usize, ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK) };
    if !heapfeed::on() {
        return original(cmdbuf, token, ctx);
    }
    let _note = keep_note(cmdbuf);
    original(cmdbuf, token, ctx)
}

/// In place of `gctx_end_phase_submit(ctx)`: when the context's flag says it enqueues, as [`kicking`] for its page
/// state; then the function.
extern "system" fn phase_submitting(ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(END_PHASE_SUBMIT) };
    if !heapfeed::on() {
        return original(ctx);
    }
    let _note = TABLE.get().and_then(|(t, _)| {
        // SAFETY: the context the title passed, alive for this call: its flag byte.
        unsafe { (load::<u8>(ctx + t.submit_flag_at) == t.submit_flag).then(|| keep_note(ctx + t.context_cmdbuf_at)) }
    });
    original(ctx)
}

/// In place of `cctx_kick_async_q(cmdbuf, &token, cctx)`: the kept page from its cursor at entry is final (the batch may
/// be enqueued on another thread before the function returns); then the function, and if the cursor fell beyond the
/// trim meanwhile on the same page, those bytes too, with the mark lowered to the cursor.
extern "system" fn kicking_async(cmdbuf: usize, token: usize, cctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK_ASYNC) };
    if !heapfeed::on() {
        return original(cmdbuf, token, cctx);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(cmdbuf, token, cctx);
    };
    // SAFETY: the context's page state the title passed, alive for this call and after it (its context's).
    let entry = unsafe { kept(t, *image, cmdbuf) };
    let result = original(cmdbuf, token, cctx);
    if let Some(entry) = entry {
        // SAFETY: as above.
        let now = unsafe { page_state(t, cmdbuf) };
        let expected = trimmed(t, entry);
        if now.record == entry.record && now.cursor < expected {
            heapfeed::written(now.cursor, entry.cursor - now.cursor, Event::TransientKick);
            if let Some(mark) = MARKS.pool(t, *image).and_then(|p| p.mark(entry.memory)) {
                mark.store(now.cursor, Ordering::Release);
            }
        }
    }
    result
}

/// A material's instances as its structures hold them now.
struct Instances {
    /// S, the handles H (0: none), the blocks n and the table's slots t.
    shader: usize,
    handles: usize,
    blocks: usize,
    slots: usize,
}

/// # Safety
/// `material` is 0 or a material the title passed, alive for the call, laid out as `t` says.
unsafe fn instances(t: &Facts, material: usize) -> Option<Instances> {
    if material == 0 {
        return None;
    }
    // SAFETY: by the contract: P at +0, S at P+0, each read only when not 0.
    unsafe {
        let p: usize = load(material);
        if p == 0 {
            return None;
        }
        let shader: usize = load(p);
        if shader == 0 {
            return None;
        }
        Some(Instances {
            shader,
            handles: load(material + t.handles_at),
            blocks: usize::from(load::<u8>(shader + t.block_count_at)),
            slots: usize::from(load::<u8>(p + t.table_slots_at)),
        })
    }
}

/// Handle `i` of the instances (its pointer at +0).
fn handle(t: &Facts, of: &Instances, i: usize) -> usize {
    of.handles + t.handle * i
}

/// # Safety
/// `of` was read by [`instances`] with handles; handle `i` exists.
unsafe fn stamp(t: &Facts, of: &Instances, i: usize) -> u64 {
    // SAFETY: by the contract.
    unsafe { load(handle(t, of, i) + t.stamp_at) }
}

/// Block `k`'s instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn block_written(t: &Facts, of: &Instances, k: usize) {
    if k >= of.blocks {
        return;
    }
    // SAFETY: by the contract: handle k of n, and the shader's sizes (u16 each), read only when not 0.
    unsafe {
        let sizes: usize = load(of.shader + t.block_sizes_at);
        if sizes == 0 {
            return;
        }
        let size = usize::from(load::<u16>(sizes + size_of::<u16>() * k));
        let ptr: usize = load(handle(t, of, k));
        if ptr != 0 && size != 0 {
            heapfeed::written(ptr, size, Event::Material);
        }
    }
}

/// The texture-index table's instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn table_written(t: &Facts, of: &Instances) {
    if of.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots, the handles are n + 1 and the table's is H[n].
    let ptr: usize = unsafe { load(handle(t, of, of.blocks)) };
    if ptr != 0 {
        heapfeed::written(ptr, t.table_slot * of.slots, Event::Material);
    }
}

/// The setters of a material's instances in flight, which can be inside their function while another thread binds that
/// material, by the material each was passed, one entry per setter. A setter that replaces a stamped instance stores the
/// new handle before it fills the new instance, and one that finds the instance unstamped writes it in place; neither
/// holds anything against a bind. A bind in between binds and stamps the handle as it then stands, and the bytes the
/// bind's detour took are of an instance still being written. The card reads them when the list that bound them
/// executes, which can come before the setter's own announcement at its return. So a bind whose material has a setter
/// in flight ends only when that setter's statement is made ([`setters_done`]). The setters take only the pool's
/// free-list lock and the current thread's allocator, and their detours only the feed's atomics: none of them waits for
/// a recording thread, and none calls a bind, so a waiting bind cannot hold up what it waits for.
struct Setters {
    materials: Mutex<Vec<usize>>,
    done: Condvar,
}

static SETTERS: Setters = Setters { materials: Mutex::new(Vec::new()), done: Condvar::new() };

/// How many entries [`SETTERS`] holds: read by every bind with no lock, so that binds take the lock only while some
/// setter is in flight.
static SETTING: AtomicUsize = AtomicUsize::new(0);

/// A setter of the material's instances in flight on this thread, from before its function to after its statement.
struct Setting(usize);

impl Setting {
    /// Entered before the title's function: the count's increment is a locked instruction, so it is visible before any
    /// store or load of the function (the handle's store, the stamp's test).
    fn new(material: usize) -> Self {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        materials.push(material);
        SETTING.fetch_add(1, Ordering::SeqCst);
        Setting(material)
    }
}

impl Drop for Setting {
    /// Left after the setter's statement is made.
    fn drop(&mut self) {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = materials.iter().position(|&m| m == self.0) {
            materials.swap_remove(i);
        }
        SETTING.fetch_sub(1, Ordering::SeqCst);
        drop(materials);
        SETTERS.done.notify_all();
    }
}

/// At the end of a bind of `material`, with a setter in flight somewhere: waits until no setter of `material` is (its
/// statement is made).
fn setters_done(material: usize) {
    let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
    while materials.contains(&material) {
        materials = SETTERS.done.wait(materials).unwrap_or_else(PoisonError::into_inner);
    }
}

/// The instances of the material at `material`, as its writer left them.
fn material_written(material: usize, blocks: bool, table: bool) {
    let Some((t, _)) = TABLE.get() else {
        return;
    };
    // SAFETY: the material the title passed to the writer, alive at its return; the handles read only when not 0.
    unsafe {
        let Some(of) = instances(t, material).filter(|of| of.handles != 0) else {
            return;
        };
        if blocks {
            for k in 0..of.blocks {
                block_written(t, &of, k);
            }
        }
        if table {
            table_written(t, &of);
        }
    }
}

/// In place of `gbuf_material_cb_instances_create_q(material)`: the function, then every block and the table.
extern "system" fn material_created(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_CREATE) };
    if !heapfeed::on() {
        return original(material);
    }
    let result = original(material);
    material_written(material, true, true);
    result
}

/// In place of `gbuf_material_set_cb_param_q(material, param, source, size)`: the function, then the parameter's block
/// (its handle read after the function, which may have replaced it); parameter 0 writes nothing. A setter in flight
/// ([`Setting`]) from before the function to after the block.
extern "system" fn material_param_set(material: usize, param: usize, source: usize, size: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_SET_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, size);
    }
    let _setting = Setting::new(material);
    let result = original(material, param, source, size);
    // A byte, in the low byte of its register.
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        // SAFETY: the material the title passed, alive at the return: its shader's parameter table (read only when not
        // 0) and the block it names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + t.params_at);
                if params != 0 {
                    let k = load::<u16>(params + t.param_stride * (param - 1) + t.param_block_at);
                    block_written(t, &of, usize::from(k));
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_copy_param_q(material, param, source, source param)`: the function, then, for a constant
/// parameter, its block, which the function wrote whole in place whatever the instance's stamp.
extern "system" fn material_param_copied(material: usize, param: usize, source: usize, source_param: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { original(MATERIAL_COPY_PARAM) };
    if !heapfeed::on() {
        return original(material, param, source, source_param);
    }
    let result = original(material, param, source, source_param);
    // A byte, in the low byte of its register.
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        // SAFETY: the material the title passed, alive at the return: its shader's parameter table (read only when not
        // 0), the parameter's kind and the block it names.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + t.params_at);
                if params != 0 {
                    let record = params + t.param_stride * (param - 1);
                    if load::<u8>(record + t.param_kind_at) == t.param_constant {
                        block_written(t, &of, usize::from(load::<u16>(record + t.param_block_at)));
                    }
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_set_texture_index_q(material, slot)`: the function, then the table; its value passed back.
/// A setter in flight ([`Setting`]) from before the function to after the table.
extern "system" fn material_texture_set(material: usize, slot: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(MATERIAL_SET_TEXTURE) };
    if !heapfeed::on() {
        return original(material, slot);
    }
    let setting = Setting::new(material);
    let result = original(material, slot);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_rebuild_texture_indices_q(material)`: the function, then the table. A setter in flight
/// ([`Setting`]) from before the function to after the table.
extern "system" fn material_textures_rebuilt(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_REBUILD_TEXTURES) };
    if !heapfeed::on() {
        return original(material);
    }
    let setting = Setting::new(material);
    let result = original(material);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_bind_instances_q(material, ctx, descriptor)`: each handle the descriptor names whose stamp
/// is 0 (bound for the first time since it was written; a later writer of a stamped handle replaces it) is final; then
/// the function, which reads the handles again, binds and stamps them all; then, while a setter of the material is in
/// flight, the wait for its statement ([`setters_done`]). The function's stamps and the load of [`SETTING`] are kept in
/// order by a full fence: a setter that the load does not see had not entered when the stamps were stored, so its stamp
/// test finds them and it writes a new instance this bind did not name. Once per draw: a load per named handle when
/// there is nothing to copy, the fence, and a load of the count.
extern "system" fn material_binding(material: usize, ctx: usize, descriptor: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(MATERIAL_BIND) };
    if !heapfeed::on() || descriptor == 0 {
        return original(material, ctx, descriptor);
    }
    if let Some((t, _)) = TABLE.get() {
        // SAFETY: the material and the descriptor the title passed, alive for this call: the descriptor's bytes as the
        // facts lay them out, the handles it names (which the function stamps).
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let root: u8 = load(descriptor + t.bind_root_at);
                let view: u8 = load(descriptor + t.bind_view_at);
                if (root != t.no_root_constant || view != 0) && of.slots != 0 && stamp(t, &of, of.blocks) == 0 {
                    table_written(t, &of);
                }
                let textures = usize::from(load::<u8>(descriptor + t.bind_textures_at));
                let blocks_at = descriptor + t.bind_textures_at + 1 + textures;
                let named = usize::from(load::<u8>(blocks_at));
                for j in 0..named {
                    let k = usize::from(load::<u8>(blocks_at + 1 + j));
                    if k < of.blocks && stamp(t, &of, k) == 0 {
                        block_written(t, &of, k);
                    }
                }
            }
        }
    }
    let result = original(material, ctx, descriptor);
    fence(Ordering::SeqCst);
    if SETTING.load(Ordering::Relaxed) != 0 {
        setters_done(material);
    }
    result
}

/// In place of `gpupool_record48_rebuild_q(set)`: whether it writes a record is read at entry; then the function, and the
/// record it wrote, by the index it returns (passed back).
extern "system" fn record_rebuilt(set: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(RECORD_REBUILD) };
    if !heapfeed::on() {
        return original(set);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(set);
    };
    // SAFETY: the set the title passed, alive for this call.
    let writes = set != 0 && unsafe { load::<i64>(set + t.rebuild_at) } < 0;
    let result = original(set);
    if writes {
        // SAFETY: the title's global, the pool's descriptor (read only when not 0): its records' base and stride.
        unsafe {
            let pool: usize = global(image + t.record_pool);
            if pool != 0 {
                let records: usize = load(pool + t.records_at);
                let stride = load::<u32>(pool + t.stride_at) as usize;
                let index = (result as usize) & t.index_mask;
                if records != 0 {
                    heapfeed::written(records + index * stride, t.record, Event::RecordPool);
                }
            }
        }
    }
    result
}

/// The item's two arrays in the frame heap that the view's finish job counts instances into: its draws' argument
/// records and their counters. The build writes both back itself (heard by [`written_back`]); the finish's counting
/// on the CPU path comes after that and is written back by nobody.
///
/// # Safety
/// `item` is a drawpacket item alive for the call, laid out as `t` says.
unsafe fn draw_blocks_written(t: &Facts, item: usize) {
    // SAFETY: by the contract. Only the two addresses and the count are read; a stale address only names pages.
    let (draws, counters, count) = unsafe {
        (load::<usize>(item + t.draws_at), load::<usize>(item + t.counters_at), load::<u32>(item + t.draw_count_at) as usize)
    };
    // (A wrong offset must not name the whole heap.)
    if count == 0 || count > WALK_GUARD {
        return;
    }
    for (at, stride) in [(draws, t.draw_stride), (counters, t.counter_stride)] {
        if at != 0 {
            heapfeed::written(at, count * stride, Event::InstanceLists);
        }
    }
}

/// In place of `drawpacket_build(item, model, a, b, e)` (the fifth on the stack, passed on there): the function, then the
/// item's draw record, which it writes on every path after its write-backs.
extern "system" fn drawpacket_built(item: usize, model: usize, a: u64, b: u64, e: u64) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, u64, u64, u64) -> u64 = unsafe { original(DRAWPACKET_BUILD) };
    if !heapfeed::on() {
        return original(item, model, a, b, e);
    }
    let result = original(item, model, a, b, e);
    if item != 0
        && let Some((t, _)) = TABLE.get()
    {
        // SAFETY: the item the title passed; its caller uses it after the call, so it is alive at the return.
        let record: usize = unsafe { load(item + t.draw_record_at) };
        if record != 0 {
            heapfeed::written(record, t.draw_record, Event::WriteBack);
        }
    }
    result
}

/// The drawpacket item of `entity` for `view` with sub-item 0, as the title's `pass_entity_view_item_find(entity, view,
/// 0)` finds it; 0 if it has none.
///
/// # Safety
/// `entity` is an entity the title's list for the view names, alive while the view's finish job runs, laid out as `t`
/// says.
unsafe fn view_item(t: &Facts, entity: usize, view: u32) -> usize {
    // SAFETY: by the contract: the entity's count of items and their addresses, each item's key read only when the
    // address is not 0.
    unsafe {
        let count = (load::<u32>(entity + t.item_count_at) as usize).min(t.items_most);
        for i in 0..count {
            let item: usize = load(entity + t.items_at + size_of::<u64>() * i);
            if item == 0 {
                continue;
            }
            let key: u32 = load(item + t.item_key_at);
            if key >> t.view_shift == view && (key >> t.sub_shift) & t.sub_mask == 0 {
                return item;
            }
        }
    }
    0
}

/// In place of `frameheap_view_finish_fill_items(vis)`: the function, then the per-LOD instance lists of the items it
/// filled, final now: the items of the view's CPU-path entities, each list whole (as many entries as the item's draw
/// record says; the function fills a part).
extern "system" fn view_finished(vis: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(VIEW_FINISH) };
    let result = original(vis);
    if !heapfeed::on() {
        return result;
    }
    let Some((t, image)) = TABLE.get() else {
        return result;
    };
    if vis == 0 {
        return result;
    }
    // SAFETY: the view the title passed, alive at the return (its finish job goes on with it); the view's list of
    // CPU-path instances, which the function has just walked and no other thread changes while the view's job runs;
    // each entity and item as the function read them.
    unsafe {
        let view = load::<i32>(vis + t.view_at);
        if view < 0 {
            return result;
        }
        let list = image + t.lists + t.list_stride * view as usize;
        let count = global::<u32>(list + t.count_at) as usize;
        let entries: usize = global(list + t.entries_at);
        if entries == 0 {
            return result;
        }
        // Consecutive entries of one entity are the rule: its item is told once.
        let (mut last, mut told) = (0, 0);
        for i in 0..count.min(WALK_GUARD) {
            let entity: usize = load(entries + t.entry * i + t.entry_entity_at);
            if entity == 0 || entity == last || load::<u8>(entity + t.skip_at) & t.skip_bit != 0 {
                continue;
            }
            last = entity;
            let item = view_item(t, entity, view as u32);
            if item == 0 || item == told {
                continue;
            }
            told = item;
            draw_blocks_written(t, item);
            let record: usize = load(item + t.draw_record_at);
            if record == 0 {
                continue;
            }
            let bytes = load::<u32>(record + t.record_count_at) as usize * t.list_entry;
            for lod in 0..t.lods {
                let lod_list: usize = load(item + t.lod_lists_at + size_of::<u64>() * lod);
                if lod_list != 0 && bytes != 0 {
                    heapfeed::written(lod_list, bytes, Event::InstanceLists);
                }
            }
        }
        if count > WALK_GUARD {
            seen(WALK_STOPPED, 1);
        }
    }
    result
}
