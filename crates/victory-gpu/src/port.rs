//! Renderer port #1: the title's 32-bit graphics heap as the card's own
//! memory (`VICTORY_PORT_CONSTANTS`, off by default).
//!
//! What the title does (the routine reached at its start): one `XMemVirtualAlloc` of the five
//! sizes it is given together (kind 0x42000: a reservation of 64 KiB
//! pages, flags 7: graphics memory below 4 GiB, 185 MB at 0x34310000 in
//! every run so far), split into five placeholders (`VirtualFree` with
//! `MEM_PRESERVE_PLACEHOLDER`), each turned into graphics memory of its own
//! protection (`XMemVirtualAlloc`, kind 0x20406000, flags 0x27); then ONE
//! `XMemAllocatePhysicalPages` for all their pages and five
//! `XMemMapPhysicalPages`, in order, each from the next page of that one
//! array. `xmem` makes one section of all the pages, so the whole
//! reservation is one stretch of one section: views that follow one
//! another in memory and in the section alike. The title's 174 MB buffer at
//! 0x34e10000 (where its ring of constants lies, and what the skinning
//! passes write through one view of all of it) is in it; it is never
//! tile-mapped (`CopyPageMappings` maps the GPU heap's pages, not these).
//!
//! What the layer did with it: a host copy in the card's memory, the title's
//! writes found and sent up (17 MB a frame in ~600 pieces), what shaders
//! wrote fetched back and merged, and every constant buffer read out of it
//! (~6,000 fills a frame) either waited for flights or done on the card
//! from the copy.
//!
//! What is done here instead: the stretch is mapped once more, at an
//! address of ours (a view of the same section: the same physical pages),
//! and opened as a host heap there (`OpenExistingHeapFromAddress1`); title
//! buffers and windows of title memory in it are buffers placed in that
//! heap ([`crate::shadow::Shadow`]'s in-place form): the card reads and
//! writes the title's bytes where the title wrote them. Nothing is tracked,
//! sent up, fetched back or compared for it, and no compare or hash pass
//! of ours ever runs over it (they are for copies in the card's memory:
//! one such pass over memory shared with the PC removed the device on
//! another tree). No tile mapping is ever made into this heap (that removes
//! the device).
//!
//! Why our own view: a heap opened from an address holds the pages it was
//! opened on: the title could not unmap, decommit or protect them while it
//! stands. Opened on our view, the title's own views stay free to change.
//! When the title maps other pages at such an address, what is in place
//! there is let go (`crate::inplace::title_memory_freeing`) and the region
//! forgotten; the view of ours stays (shortcut: it is never unmapped, a
//! few hundred MB of address space at most).
//!
//! What it assumes: the CPU steps of ours that read this memory at
//! submission (fills of constant buffers, the title's buffer copies done on
//! the CPU) read what the title's CPU wrote, not what a submission still in
//! the air writes there: in place nothing tells the flights' writes, so
//! nothing waits for them. The title's constants are its CPU's; how many
//! such steps there are is on the frame-rate line ([`log`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use crate::inplace::{Placed, cover, stretch};

const K64: u64 = 64 << 10;

/// The ported memory lies below this: the title's graphics memory for
/// 32-bit addresses, which only that heap is.
const LOW: u64 = 1 << 32;

/// The most bytes of one region: its pages are locked into the PC's memory
/// while the heap stands.
const MOST: u64 = 512 << 20;

/// `VICTORY_PORT_CONSTANTS`: `1` turns renderer port #1 on (title buffers
/// and windows of title memory in the title's 32-bit graphics memory, view
/// memory that is one stretch of a section, used in place); unset or
/// anything else: off, everything as before.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read once, here: the switch of renderer port #1.
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_CONSTANTS").is_ok_and(|v| v.trim() == "1"))
}

/// A stretch of title memory opened as a heap through a view of ours.
struct Region {
    start: u64,
    end: u64,
    heap: ID3D12Heap,
    /// Opened for the pool ([`pool_on`]), not for the 32-bit heap: counted
    /// against [`pool_most`] while it stands.
    pool: bool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Region {}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

/// The lowest start and highest end of every region (both 0: none), for a
/// quick look on the paths that run thousands of times a frame.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The same for the 32-bit heap's regions alone: what [`touches`] looks at,
/// so that the pool's regions (far above) do not count every fill.
static HEAP_BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Named counters for the 32-bit heap's in-place regions.
struct HeapStats {
    regions: AtomicU64,
    region_bytes: AtomicU64,
    placed: AtomicU64,
    not_one_stretch: AtomicU64,
    not_committed: AtomicU64,
    host_refused: AtomicU64,
    no_buffer: AtomicU64,
    forgotten: AtomicU64,
    fills: AtomicU64,
    fill_bytes: AtomicU64,
    copies: AtomicU64,
    copy_bytes: AtomicU64,
}

static STATS: HeapStats = HeapStats {
    regions: AtomicU64::new(0),
    region_bytes: AtomicU64::new(0),
    placed: AtomicU64::new(0),
    not_one_stretch: AtomicU64::new(0),
    not_committed: AtomicU64::new(0),
    host_refused: AtomicU64::new(0),
    no_buffer: AtomicU64::new(0),
    forgotten: AtomicU64::new(0),
    fills: AtomicU64::new(0),
    fill_bytes: AtomicU64::new(0),
    copies: AtomicU64::new(0),
    copy_bytes: AtomicU64::new(0),
};

/// Whether `[at, at + len)` may be ported: in the title's 32-bit graphics
/// memory ([`on`]), or a window of title memory outside buffers in the
/// title's page pool above it ([`pool_on`]).
pub(crate) fn wanted(at: u64, len: u64, window: bool) -> bool {
    let Some(end) = at.checked_add(len).filter(|_| len > 0) else {
        return false;
    };
    (on() && end <= LOW) || (window && pool_on() && at >= LOW)
}

/// `VICTORY_PORT_POOL=1`: windows of title memory outside buffers that lie
/// in the title's page pool are used in place where views show one run of a
/// section (`Cover::Run`). Off unless set.
pub(crate) fn pool_on() -> bool {
    crate::toggled_off!("VICTORY_PORT_POOL")
}

/// The most bytes of the pool held by regions at once (`VICTORY_PORT_POOL_MB`, 1024).
fn pool_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| crate::switch::parsed::<u64>("VICTORY_PORT_POOL_MB").unwrap_or(1024) << 20)
}

/// The most regions of the pool made since the start.
const POOL_REGIONS: u64 = 256;

/// A region of the pool is cut to the cell of this many bytes around the
/// ask (the stretch may be gigabytes), so that the windows around share it.
const POOL_CELLS: [u64; 2] = [8 << 20, 1 << 20];

/// Named counters for the page pool's windows in place.
struct PoolStats {
    asked: AtomicU64,
    placed: AtomicU64,
    holes: AtomicU64,
    scattered: AtomicU64,
    no_view: AtomicU64,
    over_room: AtomicU64,
    refused: AtomicU64,
    regions: AtomicU64,
    live_bytes: AtomicU64,
    forgotten: AtomicU64,
}

static POOL: PoolStats = PoolStats {
    asked: AtomicU64::new(0),
    placed: AtomicU64::new(0),
    holes: AtomicU64::new(0),
    scattered: AtomicU64::new(0),
    no_view: AtomicU64::new(0),
    over_room: AtomicU64::new(0),
    refused: AtomicU64::new(0),
    regions: AtomicU64::new(0),
    live_bytes: AtomicU64::new(0),
    forgotten: AtomicU64::new(0),
};

/// Typed reason why a region or placed buffer could not be opened in place.
#[derive(Debug)]
pub(crate) enum PlaceError {
    NotOneStretch(String),
    NotCommitted(String),
    HostRefused(String),
    NoBuffer(String),
    OverRoom(String),
}

impl PlaceError {
    fn reason(&self) -> &str {
        match self {
            PlaceError::NotOneStretch(s)
            | PlaceError::NotCommitted(s)
            | PlaceError::HostRefused(s)
            | PlaceError::NoBuffer(s)
            | PlaceError::OverRoom(s) => s,
        }
    }

    fn count_heap(&self) -> u64 {
        let slot = match self {
            PlaceError::NotOneStretch(_) | PlaceError::OverRoom(_) => &STATS.not_one_stretch,
            PlaceError::NotCommitted(_) => &STATS.not_committed,
            PlaceError::HostRefused(_) => &STATS.host_refused,
            PlaceError::NoBuffer(_) => &STATS.no_buffer,
        };
        slot.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn count_pool(&self) -> u64 {
        let slot = match self {
            PlaceError::OverRoom(_) => &POOL.over_room,
            _ => &POOL.refused,
        };
        slot.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// Title memory `[start, start + len)` in place, if [`wanted`] and the
/// memory is one stretch of a section: a buffer placed in the region's
/// heap. `None` leaves the caller to do what it did before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    if !wanted(start, len, window) {
        return None;
    }
    let pool = start >= LOW;
    if pool && !pool_asks(start, len) {
        return None;
    }
    let host = crate::host::host()?;
    match place_with(&host.device, start, len, pool) {
        Ok(placed) => {
            crate::inplace::counted(window, len);
            if pool {
                let n = POOL.placed.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 8 || n.is_power_of_two() {
                    tracing::info!(start = format_args!("{start:#x}"), len, "renderer port: a window of the pool in place (VICTORY_PORT_POOL=1)");
                }
                return Some(placed);
            }
            let n = STATS.placed.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    "renderer port 1: title memory in place, read and written by the card where the title has it"
                );
            }
            Some(placed)
        }
        Err(err) => {
            let why = err.reason();
            if pool {
                let n = err.count_pool();
                if n <= 4 || n.is_power_of_two() {
                    tracing::warn!(start = format_args!("{start:#x}"), len, why, id = "E-GPU-PORT-WINDOW-POOL-PLACE-COPY", "a window of the pool not in place, a copy as before (VICTORY_PORT_POOL=1)");
                }
                return None;
            }
            let n = err.count_heap();
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(start = format_args!("{start:#x}"), len, window, why, id = "E-GPU-PORT-RENDERER-PORT-1-TITLE", "renderer port 1: title memory not in place, a copy as before");
            }
            None
        }
    }
}

/// Counts an ask for a window of the pool, and says whether a region may be
/// tried for it: only if the views show it as one run of a section.
fn pool_asks(start: u64, len: u64) -> bool {
    use crate::inplace::{Cover, cover};
    POOL.asked.fetch_add(1, Ordering::Relaxed);
    let slot = match cover(start as usize, len as usize) {
        Cover::Run(..) => return true,
        Cover::Holes => &POOL.holes,
        Cover::Scattered => &POOL.scattered,
        Cover::None => &POOL.no_view,
    };
    slot.fetch_add(1, Ordering::Relaxed);
    false
}

/// Whether a region of `bytes` may be opened when `regions` were made since
/// the start and hold `live` bytes now: [`POOL_REGIONS`] and `most`.
fn pool_room(regions: u64, live: u64, bytes: u64, most: u64) -> bool {
    regions < POOL_REGIONS && live.saturating_add(bytes) <= most
}

/// The stretch `[first, first + bytes)`, whose first byte is at `offset` in
/// its section, cut to the cell of `cell` bytes (a power of two) around
/// `[at, end)`: its first address, bytes and section offset. `None` if the
/// cell, cut to the stretch, does not hold `[at, end)`.
fn cut_to_cell(first: u64, bytes: u64, offset: u64, at: u64, end: u64, cell: u64) -> Option<(u64, u64, u64)> {
    let low = (at & !(cell - 1)).max(first);
    let high = end.next_multiple_of(cell).min(first + bytes);
    (low <= at && end <= high).then_some((low, high - low, offset + (low - first)))
}

/// [`place_for`]'s work for the 32-bit heap: [`place_with`], not the pool.
#[cfg(test)]
pub(crate) fn place_in(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, PlaceError> {
    place_with(device, start, len, false)
}

/// The region holding the pages of `[start, start + len)`, opened if none
/// does, and a buffer placed in it.
fn place_with(device: &ID3D12Device, start: u64, len: u64, pool: bool) -> Result<Placed, PlaceError> {
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64);
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let i = match regions.iter().position(|r| r.start <= at && end <= r.end) {
        Some(i) => i,
        None => {
            let region = open_region(device, at, end, pool)?;
            if region.pool {
                POOL.regions.fetch_add(1, Ordering::Relaxed);
                POOL.live_bytes.fetch_add(region.end - region.start, Ordering::Relaxed);
            } else {
                STATS.regions.fetch_add(1, Ordering::Relaxed);
                STATS.region_bytes.fetch_add(region.end - region.start, Ordering::Relaxed);
            }
            regions.push(region);
            bounds(&regions);
            regions.len() - 1
        }
    };
    let region = &regions[i];
    let buffer = crate::inplace::place(device, &region.heap, at - region.start, end - at)
        .map_err(|e| PlaceError::NoBuffer(format!("no buffer placed in the region: {e}")))?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap: region.heap.clone(), gpu, bias: start - at })
}

/// Opens the stretch around `[at, end)` (64 KiB aligned) as a heap through
/// a view of ours of the same pages.
fn open_region(device: &ID3D12Device, at: u64, end: u64, pool: bool) -> Result<Region, PlaceError> {
    let Some((first, bytes, section, offset)) = stretch(at as usize, (end - at) as usize) else {
        return Err(PlaceError::NotOneStretch(format!(
            "not one stretch of a section: {:?}",
            cover(at as usize, (end - at) as usize)
        )));
    };
    let (mut first, mut bytes, mut offset) = (first as u64, bytes as u64, offset);
    if pool {
        let cells = POOL_CELLS.iter().filter_map(|&cell| cut_to_cell(first, bytes, offset, at, end, cell));
        let asked = std::iter::once((at, end - at, offset + (at - first)));
        let mut last = PlaceError::OverRoom("no room for a region of the pool".to_owned());
        for (first, bytes, offset) in cells.chain(asked) {
            let (regions, live) = (POOL.regions.load(Ordering::Relaxed), POOL.live_bytes.load(Ordering::Relaxed));
            if !pool_room(regions, live, bytes, pool_most()) {
                last = PlaceError::OverRoom(format!(
                    "{bytes:#x} bytes: {regions} regions of the pool hold {live:#x} of {:#x}",
                    pool_most()
                ));
                continue;
            }
            match open_view(device, first, bytes, section, offset, true) {
                Ok(region) => return Ok(region),
                Err(err @ PlaceError::NotCommitted(_)) => last = err,
                Err(other) => return Err(other),
            }
        }
        return Err(last);
    }
    if first < LOW && first + bytes > LOW {
        bytes = LOW.saturating_sub(first);
    }
    if bytes > MOST {
        offset += at - first;
        (first, bytes) = (at, end - at);
    }
    if bytes > MOST {
        return Err(PlaceError::NotOneStretch(format!("{bytes:#x} bytes, over the most of a region")));
    }
    if first > at || first + bytes < end || offset % K64 != 0 {
        return Err(PlaceError::NotOneStretch(format!("the stretch {first:#x}+{bytes:#x} does not hold it")));
    }
    open_view(device, first, bytes, section, offset, false)
}

/// A view of ours of `bytes` of `section` from `offset` on, opened as a
/// heap: the region for the title memory at `first`.
fn open_view(device: &ID3D12Device, first: u64, bytes: u64, section: usize, offset: u64, pool: bool) -> Result<Region, PlaceError> {
    if !offset.is_multiple_of(K64) {
        return Err(PlaceError::NotOneStretch(format!("offset {offset:#x} is not on a 64 KiB line")));
    }
    // SAFETY: the section of a view the title has; the runtime keeps its
    // handle open while a view of it is there, and the range is inside it.
    let view = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes as usize) }.Value as usize;
    if view == 0 {
        return Err(PlaceError::HostRefused(format!("no view of the stretch: {}", std::io::Error::last_os_error())));
    }
    let unmap = || {
        // SAFETY: our own view, nothing opened on it.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
    };
    if !committed(view, bytes as usize) {
        unmap();
        return Err(PlaceError::NotCommitted("pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view, bytes as usize)) {
        Ok(heap) => {
            if !pool || POOL.regions.load(Ordering::Relaxed) < 8 {
                tracing::info!(
                    start = format_args!("{first:#x}"),
                    bytes,
                    section = format_args!("{section:#x}"),
                    offset = format_args!("{offset:#x}"),
                    view = format_args!("{view:#x}"),
                    pool,
                    "renderer port: a stretch of the title's graphics memory opened as a host heap through a view of ours"
                );
            }
            Ok(Region { start: first, end: first + bytes, heap, pool })
        }
        Err(e) => {
            unmap();
            Err(PlaceError::HostRefused(format!("refused by the host: {e}")))
        }
    }
}

/// Whether every page of `[at, at + len)` is committed.
fn committed(at: usize, len: usize) -> bool {
    let mut here = at;
    while here < at + len {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != mem::MEM_COMMIT {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

fn bounds(regions: &[Region]) {
    let lo = regions.iter().map(|r| r.start).min().unwrap_or(0);
    let hi = regions.iter().map(|r| r.end).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
    let heap = || regions.iter().filter(|r| !r.pool);
    HEAP_BOUNDS[0].store(heap().map(|r| r.start).min().unwrap_or(0), Ordering::Relaxed);
    HEAP_BOUNDS[1].store(heap().map(|r| r.end).max().unwrap_or(0), Ordering::Relaxed);
}

/// The title maps other pages at `[at, at + len)`: the regions over it are
/// forgotten (what is placed in them is let go by the caller).
pub(crate) fn forget(at: usize, len: usize) {
    let (at, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if BOUNDS[1].load(Ordering::Relaxed) <= at || BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = regions.len();
    regions.retain(|r| {
        let kept = r.end <= at || r.start >= end;
        if !kept && r.pool {
            POOL.live_bytes.fetch_sub(r.end - r.start, Ordering::Relaxed);
            POOL.forgotten.fetch_add(1, Ordering::Relaxed);
        }
        kept
    });
    STATS.forgotten.fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}

/// Whether `[at, at + len)` touches ported memory (a quick look).
fn touches(at: usize, len: usize) -> bool {
    let hi = HEAP_BOUNDS[1].load(Ordering::Relaxed);
    hi != 0 && (at as u64) < hi && (at as u64).saturating_add(len as u64) > HEAP_BOUNDS[0].load(Ordering::Relaxed)
}

/// A fill of upload memory read `len` bytes at `src` on the CPU.
pub(crate) fn filled(src: usize, len: usize) {
    if touches(src, len) {
        STATS.fills.fetch_add(1, Ordering::Relaxed);
        STATS.fill_bytes.fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// A title buffer copy was done on the CPU.
pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if touches(dst, len) || touches(src, len) {
        STATS.copies.fetch_add(1, Ordering::Relaxed);
        STATS.copy_bytes.fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// For the frame-rate line: what is in place, and what of ours read or
/// wrote it on the CPU per frame.
pub(crate) fn log(frames: f64) {
    if pool_on() {
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        tracing::info!(
            "the pool's windows in place (VICTORY_PORT_POOL=1): {} asked for since the start, {} placed in {} regions ({} MB held now of {} MB, {} forgotten \
             because the title mapped other pages there); not placed: {} views hold a part, {} views of more than one place, {} no view (private memory), \
             {} over the room (at most {} regions, the MB above), {} stretch not committed or refused by the host",
            load(&POOL.asked),
            load(&POOL.placed),
            load(&POOL.regions),
            load(&POOL.live_bytes) >> 20,
            pool_most() >> 20,
            load(&POOL.forgotten),
            load(&POOL.holes),
            load(&POOL.scattered),
            load(&POOL.no_view),
            load(&POOL.over_room),
            POOL_REGIONS,
            load(&POOL.refused),
        );
    }
    if !on() {
        return;
    }
    let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let per = |a: &AtomicU64| a.swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::info!(
        "renderer port 1 (VICTORY_PORT_CONSTANTS=1): {} regions of the title's graphics memory in place ({} MB), {} title buffers and windows placed in them \
         (no host copy, nothing sent up or fetched back for them); per frame on the CPU: {:.0} fills read out of them ({:.1} KB), {:.1} buffer copies \
         touching them ({:.1} KB); since the start refused: {} not one stretch of a section, {} not committed, {} by the host, {} no buffer; {} regions \
         forgotten (other pages mapped there)",
        load(&STATS.regions),
        load(&STATS.region_bytes) >> 20,
        load(&STATS.placed),
        per(&STATS.fills),
        per(&STATS.fill_bytes) / 1024.0,
        per(&STATS.copies),
        per(&STATS.copy_bytes) / 1024.0,
        load(&STATS.not_one_stretch),
        load(&STATS.not_committed),
        load(&STATS.host_refused),
        load(&STATS.no_buffer),
        load(&STATS.forgotten),
    );
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;

    /// Only the title's 32-bit memory is asked for.
    #[test]
    fn only_memory_below_4_gib_is_wanted_with_the_switch() {
        // The switch is read once from the environment; tests do not set
        // it, so nothing is wanted.
        if !on() {
            assert!(!wanted(0x3431_0000, 0x1000, false));
        }
        // Nor the pool's, nor a title buffer of it, without its switch.
        if !pool_on() {
            assert!(!wanted(0x9_b600_0000, 0x1000, true));
        }
        let low = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= LOW && len > 0);
        assert!(low(0x34e1_0000, 0xae0_0000));
        assert!(!low(0xffff_0000, 0x2_0000));
        assert!(!low(0x000e_1c80_0000, 0x1000));
        assert!(!low(u64::MAX, 2));
    }

    /// A region of the pool is the cell around the ask, cut to the stretch;
    /// an ask that lies outside the stretch makes none.
    #[test]
    fn a_region_of_the_pool_is_the_cell_around_the_ask_cut_to_the_stretch() {
        const MIB: u64 = 1 << 20;
        let (first, bytes, offset) = (0x9_b600_0000u64, 64 * MIB, 0x20_0000u64);
        // An ask in the middle of a cell: the cell, with its offset in the section.
        let (at, end) = (first + 9 * MIB + 0x4_0000, first + 9 * MIB + 0x8_0000);
        assert_eq!(cut_to_cell(first, bytes, offset, at, end, 8 * MIB), Some((first + 8 * MIB, 8 * MIB, offset + 8 * MIB)));
        assert_eq!(cut_to_cell(first, bytes, offset, at, end, MIB), Some((first + 9 * MIB, MIB, offset + 9 * MIB)));
        // A stretch that starts inside the cell: from its first byte.
        let (first, bytes) = (first + 3 * MIB, 20 * MIB);
        let (at, end) = (first + MIB, first + 2 * MIB);
        assert_eq!(cut_to_cell(first, bytes, 0, at, end, 8 * MIB), Some((first, 5 * MIB, 0)));
        // One that ends inside it: to its last byte.
        let (at, end) = (first + 18 * MIB, first + 19 * MIB);
        assert_eq!(cut_to_cell(first, bytes, 0, at, end, 8 * MIB), Some((first + 13 * MIB, 7 * MIB, 13 * MIB)));
        // An ask longer than a cell: the cells it touches, together.
        assert_eq!(cut_to_cell(first, bytes, 0, first + MIB, first + 3 * MIB, MIB), Some((first + MIB, 2 * MIB, MIB)));
        // An ask past the stretch's end is not held either.
        assert_eq!(cut_to_cell(first, bytes, 0, first + 19 * MIB, first + 21 * MIB, 8 * MIB), None);
    }

    /// The pool's regions are held to a number made and to the bytes they
    /// hold now.
    #[test]
    fn the_pools_regions_are_held_to_their_number_and_their_bytes() {
        const MIB: u64 = 1 << 20;
        assert!(pool_room(0, 0, 8 * MIB, 1024 * MIB));
        assert!(pool_room(POOL_REGIONS - 1, 1016 * MIB, 8 * MIB, 1024 * MIB), "up to the last byte");
        assert!(!pool_room(POOL_REGIONS - 1, 1017 * MIB, 8 * MIB, 1024 * MIB), "a byte over");
        assert!(!pool_room(POOL_REGIONS, 0, MIB, 1024 * MIB), "the number made");
        assert!(!pool_room(0, u64::MAX, MIB, 1024 * MIB), "no overflow");
        assert!(!pool_room(0, 0, 1, 0), "no room at all");
    }

    /// A stretch of a reserved section, mapped as `xmem` maps physical
    /// pages (views of consecutive pages in turn, committed), is opened
    /// through a view of ours: the card reads the bytes the title's views
    /// show, at the buffer's offset, and its writes show in them; a second
    /// buffer in the stretch is placed in the same region.
    #[test]
    fn warp_a_stretch_of_a_reserved_section_is_used_in_place_through_a_view_of_ours() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            return;
        }
        const K: usize = 64 << 10;
        // SAFETY (the whole test): the section, placeholder and views made
        // here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            // Two views, pages 0..3 and 3..8 of the section, in turn.
            mem::VirtualFree(hole.cast(), 3 * K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let mut views = Vec::new();
            for (page, n) in [(0usize, 3usize), (3, 5)] {
                let view = mem::MapViewOfFile3(section, process, hole.add(page * K).cast(), (page * K) as u64, n * K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, n * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, n * K, section as usize, (page * K) as u64);
                views.push(view);
            }
            let base = hole as u64;
            let (start, len) = (base + K as u64 + 0x40, 5 * K as u64);
            let placed = place_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x40);
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 7 + 3) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the title's bytes, across both views");
            rig.store(&placed.buffer, placed.bias + 3 * K as u64, &[0x5a; 256]).unwrap();
            assert!(std::slice::from_raw_parts((start + 3 * K as u64) as *const u8, 256).iter().all(|&b| b == 0x5a), "the card's write shows in the title's view");
            // Another buffer in the same stretch: the same region.
            let regions = REGIONS.lock().unwrap().len();
            let second = place_in(&device, base + 6 * K as u64, 100).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(REGIONS.lock().unwrap().len(), regions, "one region for the stretch");
            assert_eq!(second.bias, 0);
            // The title's views may change under the heap.
            drop((placed, second));
            forget(base as usize, 8 * K);
            for view in views {
                assert!(mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0, "the title's own view can be unmapped");
            }
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(3 * K).cast(), 0, mem::MEM_RELEASE);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// A window of the pool, in a view of a reserved section: one region of
    /// the pool is made and counted, a second window beside it shares it,
    /// the card reads what the title wrote, and when the title maps other
    /// pages there the region is forgotten and its bytes counted down.
    #[test]
    fn warp_a_window_of_the_pool_is_placed_in_a_region_that_is_counted_and_forgotten() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            return;
        }
        const K: usize = 64 << 10;
        // SAFETY (the whole test): the section and view made here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            // A view that crosses an edge of the pool's cells is cut there
            // ([`cut_to_cell`]) and its region holds less than all of it: it
            // depends on where Windows puts the view. One that does not cross
            // is taken; the ones that do are let go after.
            let mut crossing = Vec::new();
            let view = loop {
                let view = mem::MapViewOfFile3(section, process, std::ptr::null(), 0, 8 * K, 0, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                let (first, last) = (view.Value as u64, view.Value as u64 + 8 * K as u64 - 1);
                if POOL_CELLS.iter().all(|&cell| first / cell == last / cell) {
                    break view;
                }
                assert!(crossing.len() < 64, "no view that stays in one cell");
                crossing.push(view);
            };
            for other in crossing {
                assert!(mem::UnmapViewOfFile2(process, other, 0) != 0);
            }
            assert!(!mem::VirtualAlloc(view.Value, 8 * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
            crate::inplace::title_memory_view(view.Value as usize, 8 * K, section as usize, 0);
            let base = view.Value as u64;
            let (regions, held, made) = (
                REGIONS.lock().unwrap().len(),
                POOL.live_bytes.load(Ordering::Relaxed),
                POOL.regions.load(Ordering::Relaxed),
            );
            let (start, len) = (base + K as u64 + 0x40, 2 * K as u64);
            let placed = place_with(&device, start, len, true).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x40);
            assert_eq!(REGIONS.lock().unwrap().len(), regions + 1);
            assert_eq!(POOL.regions.load(Ordering::Relaxed), made + 1, "a region of the pool made");
            assert_eq!(POOL.live_bytes.load(Ordering::Relaxed), held + 8 * K as u64, "the stretch, cut to the cell, is what it holds");
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 5 + 1) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the bytes the title wrote");
            // The window beside it takes the same region.
            let second = place_with(&device, base + 5 * K as u64, 100, true).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(POOL.regions.load(Ordering::Relaxed), made + 1, "no second region");
            // The title maps other pages there.
            drop((placed, second));
            forget(base as usize, 8 * K);
            assert_eq!(REGIONS.lock().unwrap().len(), regions);
            assert_eq!(POOL.live_bytes.load(Ordering::Relaxed), held, "its bytes are counted down");
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::UnmapViewOfFile2(process, view, 0);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
}
