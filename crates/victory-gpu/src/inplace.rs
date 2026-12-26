//! Title memory as the card's own memory: a host heap opened on memory
//! the title already has, and a buffer placed in it, so that shaders read
//! and write the title's bytes themselves and no host copy stands between
//! (the console's one memory). This file holds the two openings Direct3D
//! has, a probe that says what this PC's driver makes of them
//! (`VICTORY_INPLACE_PROBE`), and a census of which title memory could be
//! opened.
//!
//! What the Direct3D runtime and the kernel answer, measured on this PC
//! with the software adapter (the rules are theirs, not the adapter's;
//! what the card's driver adds is what the probe is for):
//!
//! - `OpenExistingHeapFromAddress` takes the base address of a whole
//!   `VirtualAlloc` allocation and nothing inside it; every page must be
//!   committed and have one protection. Opening locks every page into the
//!   PC's memory at once (256 MiB never touched: 70 ms and 256 MB of
//!   working set).
//! - `OpenExistingHeapFromAddress1` (`ID3D12Device13`) takes any committed
//!   part of an allocation, with the same rule for its pages; parts may
//!   overlap, and the whole may be opened beside them. It also takes a
//!   committed view of a section.
//! - `OpenExistingHeapFromFileMapping` takes a section made with
//!   `SEC_COMMIT` and refuses one made with `SEC_RESERVE` (how `xmem`
//!   makes the title's page pool today). The heap is the section, not a
//!   view of it: views may be unmapped, mapped elsewhere or made
//!   read-only, and the section's handle closed, with the heap alive.
//!   Opening it locks nothing (256 MiB: 0.2 ms, no working set).
//! - The heap is a custom heap in the PC's memory (write-back pages, pool
//!   L0), shared and cross-adapter shared, 64 KiB aligned. A buffer in it
//!   must have `ALLOW_CROSS_ADAPTER`; unordered access beside it is taken.
//!   A texture must be row-major with one level. Tile mappings into such
//!   a heap are refused and REMOVE THE DEVICE: never call them.
//! - While a heap opened from an address stands, the title cannot
//!   decommit, release or protect the pages in it (`VirtualFree` and
//!   `VirtualProtect` fail with error 87), nor unmap a view in it. Pages
//!   outside the opened part are free to change.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, s};
use windows_sys::Win32::System::Memory as mem;

/// The unit heaps and placed buffers are cut on, and the console's page.
const K64: usize = 64 << 10;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// `VICTORY_INPLACE_PROBE`: 0 (unset) nothing; 1 the probe on memory of
/// its own at the first sweep, and the census 30 and 150 seconds later;
/// 2 also opens one part of the title's own memory for a moment at the
/// first census.
pub(crate) fn probe_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| std::env::var("VICTORY_INPLACE_PROBE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// `VICTORY_INPLACE`: 0 (unset) off. 1: a window of title memory outside
/// buffers that lies in private memory committed whole is not copied: a
/// part of the title's allocation is opened as a host heap and the window
/// is a buffer placed over it ([`place_for`]). 2: title buffers too,
/// except the big ones in the card's memory.
///
/// What stage 1 covers is private memory (`XMemVirtualAlloc`'s). View
/// memory (the page pool) is turned down here: its section is made
/// reserved, which the host refuses, and what a view shows changes when
/// the title maps pages.
///
/// What it assumes, for 2: nothing reads title memory that a submission
/// not yet run writes through such a buffer. With every submission waited
/// for (the default) that holds; with `VICTORY_LATE_WAIT` it does not,
/// since the flights' rules know shader writes only by the ranges copies
/// declare. Do not combine 2 with late wait.
///
/// shortcut: while a window is in place the title cannot decommit, free
/// or protect its pages (the call fails with error 87; the probe shows
/// it). The title's heaps are allocated once and kept, and nothing of the
/// kind was seen; [`title_memory_freeing`] is there for the runtime to
/// call before such a call once it takes them over.
pub(crate) fn level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| std::env::var("VICTORY_INPLACE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

fn default_most_mb(limited_ram: bool) -> u64 {
    if limited_ram { 1024 } else { 4096 }
}

/// The most title memory in place at once, in bytes
/// (`VICTORY_INPLACE_MB`, default 1024 on <=32 GiB hosts else 4096):
/// opening locks the pages into the PC's memory, also those the title never touched.
fn most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_INPLACE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or_else(|| default_most_mb(crate::residency::limited_host_ram()))
            << 20
    })
}

/// In place now: windows and their bytes, title buffers and their bytes;
/// then, since the start: asks turned down because the memory is a view
/// or not private memory committed whole, because the host refused,
/// because of [`most`]; and what was let go because its memory changed.
static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// A buffer placed over title memory, and its heap.
pub(crate) struct Placed {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) heap: ID3D12Heap,
    /// The host GPU address of the title memory's first byte.
    pub(crate) gpu: u64,
    /// Bytes from the buffer's first byte to the title memory's first.
    pub(crate) bias: u64,
}

/// Opens the 64 KiB pages that hold title memory `[start, start + len)`
/// as a heap of their own and places one buffer over all of them. `Err`
/// with nothing if the memory is not private memory committed whole
/// (nothing was asked of the host), with the host's error if it refused.
pub(crate) fn place_part(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, Option<windows::core::Error>> {
    let at = start & !(K64 as u64 - 1);
    let bytes = (start + len.max(1)).next_multiple_of(K64 as u64) - at;
    if !private_whole(at as usize, bytes as usize) {
        return Err(None);
    }
    let heap = open(device, From::Part(at as usize, bytes as usize)).map_err(Some)?;
    let buffer = place(device, &heap, 0, bytes).map_err(Some)?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap, gpu, bias: start - at })
}

/// Title memory `[start, start + len)` in place, for a window outside
/// buffers or a title buffer, if [`level`] asks for it and the memory can
/// be opened; `None` leaves the caller to make a copy, as before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    if level() < if window { 1 } else { 2 } {
        return None;
    }
    // View memory: known from the runtime without asking Windows.
    if cover(start as usize, len as usize) != Cover::None {
        STATS[4].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if crate::residency::pressured()
        || STATS[1].load(Ordering::Relaxed) + STATS[3].load(Ordering::Relaxed) + len > most()
    {
        STATS[6].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let host = crate::host::host()?;
    match place_part(&host.device, start, len) {
        Ok(placed) => {
            let at = if window { 0 } else { 2 };
            STATS[at].fetch_add(1, Ordering::Relaxed);
            STATS[at + 1].fetch_add(len, Ordering::Relaxed);
            Some(placed)
        }
        Err(None) => {
            STATS[4].fetch_add(1, Ordering::Relaxed);
            None
        }
        Err(Some(e)) => {
            if STATS[5].fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(start = format_args!("{start:#x}"), len, error = %e, id = "E-GPU-INPLACE-TITLE-MEMORY-OPENED-PLACE", "title memory not opened in place: a copy instead");
            }
            None
        }
    }
}

/// Something placed elsewhere (`crate::port`) in the same form: counted as
/// [`place_for`] counts, so that [`gone`] takes it off again.
pub(crate) fn counted(window: bool, bytes: u64) {
    let at = if window { 0 } else { 2 };
    STATS[at].fetch_add(1, Ordering::Relaxed);
    STATS[at + 1].fetch_add(bytes, Ordering::Relaxed);
}

/// What [`place_for`] gave is gone.
pub(crate) fn gone(window: bool, bytes: u64) {
    let at = if window { 0 } else { 2 };
    STATS[at].fetch_sub(1, Ordering::Relaxed);
    STATS[at + 1].fetch_sub(bytes, Ordering::Relaxed);
}

/// Title memory `[at, at + len)` is about to show something else, or the
/// title is about to decommit, free or protect it: what is in place there
/// is let go (the tables forget it; its heap goes when the last list and
/// slot that hold it do). Called for memory the runtime maps anew; for
/// the runtime to call before the title's own `VirtualFree` once it takes
/// that call over.
pub fn title_memory_freeing(at: usize, len: usize) {
    // Renderer port 1's regions there: no longer what the title shows.
    crate::port::forget(at, len);
    if STATS[0].load(Ordering::Relaxed) + STATS[2].load(Ordering::Relaxed) == 0 {
        return;
    }
    let gone = crate::shadow::in_place_let_go(at as u64, len as u64);
    STATS[7].fetch_add(gone, Ordering::Relaxed);
}

/// The line of what is in place, every ten seconds while [`level`] is on.
fn say() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 10_000 || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    tracing::info!(
        "title memory in place: {} windows {} MB, {} title buffers {} MB (no copy, no refresh, no copy-back); turned down: {} view memory or not private memory committed whole, \
         {} refused by the host, {} over VICTORY_INPLACE_MB; {} let go because their memory changed",
        s[0],
        s[1] >> 20,
        s[2],
        s[3] >> 20,
        s[4],
        s[5],
        s[6],
        s[7]
    );
}

/// What a heap is opened on.
pub(crate) enum From {
    /// A whole `VirtualAlloc` allocation, by its base address.
    Region(usize),
    /// A committed part of one: address and bytes.
    Part(usize, usize),
    /// A section made with `SEC_COMMIT`, by its handle.
    Section(usize),
}

/// Opens a heap on memory the process has.
pub(crate) fn open(device: &ID3D12Device, from: From) -> windows::core::Result<ID3D12Heap> {
    let _call = crate::freeze::call("OpenExistingHeap (title memory)", if let From::Part(_, bytes) = &from { *bytes as u64 } else { 0 });
    // SAFETY: the calls take an address or a handle and check both
    // themselves; a refusal is an error code.
    unsafe {
        match from {
            From::Region(at) => device.cast::<ID3D12Device3>()?.OpenExistingHeapFromAddress(at as *const c_void),
            From::Part(at, bytes) => device.cast::<ID3D12Device13>()?.OpenExistingHeapFromAddress1(at as *const c_void, bytes),
            From::Section(handle) => device.cast::<ID3D12Device3>()?.OpenExistingHeapFromFileMapping(HANDLE(handle as *mut c_void)),
        }
    }
}

fn buffer_desc(size: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

/// A buffer of `size` bytes at `offset` (a multiple of 64 KiB) of an
/// opened heap, which shaders may read and write, in the common state.
pub(crate) fn place(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64) -> windows::core::Result<ID3D12Resource> {
    let mut placed: Option<ID3D12Resource> = None;
    // The heap is cross-adapter shared, so the buffer must say so too.
    let flags = D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    // SAFETY: plain creation in a live heap.
    unsafe { device.CreatePlacedResource(heap, offset, &buffer_desc(size, flags), D3D12_RESOURCE_STATE_COMMON, None, &mut placed)? };
    placed.ok_or_else(windows::core::Error::empty)
}

// The title's views of its physical pages, as the runtime maps them: the
// census needs them to say which view memory is one run of a section (one
// placed buffer could show it) and which is scattered pages.

/// Most physical pages have only one title address. Keep that address in
/// the map entry itself; allocate a vector only for multiple views. Preserve
/// insertion order and duplicates just as the previous Vec did.
enum PageAliases {
    One(usize),
    Many(Vec<usize>),
}

impl PageAliases {
    fn as_slice(&self) -> &[usize] {
        match self {
            Self::One(at) => std::slice::from_ref(at),
            Self::Many(pages) => pages,
        }
    }

    fn push(&mut self, at: usize) {
        match self {
            Self::One(first) => *self = Self::Many(vec![*first, at]),
            Self::Many(pages) => pages.push(at),
        }
    }

    /// Returns the remaining count. The caller removes an empty map entry.
    fn remove(&mut self, at: usize) -> usize {
        match self {
            Self::One(first) => usize::from(*first != at),
            Self::Many(pages) => {
                pages.retain(|&shown| shown != at);
                let count = pages.len();
                if count == 1 {
                    *self = Self::One(pages[0]);
                }
                count
            }
        }
    }
}

struct Views {
    /// By address: bytes, the section's handle, the offset in it.
    views: BTreeMap<usize, (usize, usize, u64)>,
    /// By section and byte offset of a 64 KiB page: the address of that
    /// page in every view that shows it. A write through one view of a
    /// page is a write of the bytes every other view shows
    /// (`crate::watch` guards them all).
    pages: BTreeMap<(usize, u64), PageAliases>,
    /// Of those, how many are shown more than once.
    pages_twice: usize,
    /// Sections by handle: bytes, and whether made committed. Keyed (a tree), not
    /// scanned: a title's 6 GiB in 2 MiB sections is 3,000 of them
    /// (`VICTORY_SECTION_MB`), looked up on every landing and fault.
    sections: BTreeMap<usize, (u64, bool)>,
    /// Observational only: alias-pool section lifetimes and creation mode.
    /// Never consulted by whole_of, beside, or the placement path.
    pool_sections: BTreeMap<usize, (u64, bool, Option<std::sync::Arc<crate::land::pool_commit::PoolCommit>>)>,
    /// Our own view of a whole section, by its handle (0: the host gave
    /// none), made when first asked for ([`beside`]) and kept.
    whole: BTreeMap<usize, usize>,
    /// Sections whose whole view has a place made for it ahead
    /// (`VICTORY_SECTION_CONTIGUOUS`): the address of the placeholder,
    /// beside the placeholders of the allocation's other sections, so that
    /// the whole views of sections that follow one another in an allocation
    /// follow one another in memory ([`title_memory_section_slot`]).
    slots: BTreeMap<usize, usize>,
}

/// Read by many threads at once (write faults, landings), changed when the
/// runtime maps or unmaps.
static VIEWS: std::sync::RwLock<Views> = std::sync::RwLock::new(Views {
    views: BTreeMap::new(),
    pages: BTreeMap::new(),
    pages_twice: 0,
    sections: BTreeMap::new(),
    pool_sections: BTreeMap::new(),
    whole: BTreeMap::new(),
    slots: BTreeMap::new(),
});

#[track_caller]
fn views() -> crate::watch::names::Noted<std::sync::RwLockReadGuard<'static, Views>> {
    use crate::watch::names::{Lock, acquire};
    acquire(Lock::Views, false, || VIEWS.try_read().ok(), || VIEWS.read().unwrap_or_else(|e| e.into_inner()))
}

#[track_caller]
fn views_mut() -> crate::watch::names::Noted<std::sync::RwLockWriteGuard<'static, Views>> {
    use crate::watch::names::{Lock, acquire};
    acquire(Lock::Views, true, || VIEWS.try_write().ok(), || VIEWS.write().unwrap_or_else(|e| e.into_inner()))
}

/// The runtime made a section of `bytes` for physical pages; `committed`
/// if with `SEC_COMMIT` (only such a section can be opened as a heap).
pub fn title_memory_section(section: usize, bytes: u64, committed: bool) {
    let mut v = views_mut();
    // A handle's number given out again: the view was of the section that
    // had it before (it stays mapped: someone may be writing through it).
    v.whole.remove(&section);
    v.slots.remove(&section);
    v.pool_sections.remove(&section);
    v.sections.insert(section, (bytes, committed));
}

/// HLE's explicit alias-pool section creation, for observations only.
/// Kept outside `sections`: these handles must not become eligible for
/// opening a whole view or placement because of the diagnostic.
pub fn title_memory_pool_section(section: usize, bytes: u64, committed: bool) -> Option<std::sync::Arc<crate::land::pool_commit::PoolCommit>> {
    let enabled = crate::land::pool_commit::on();
    if !enabled
        && !crate::land::fault_sample::origins_on()
        && !crate::lazy::aliased::pool_reserved_on()
        && !cfg!(test)
    {
        return None;
    }
    let audit = if !committed && enabled {
        usize::try_from(bytes).ok().and_then(crate::land::pool_commit::PoolCommit::new)
    } else { None };
    views_mut().pool_sections.insert(section, (bytes, committed, audit.clone()));
    audit
}

/// The runtime made a placeholder of the section's size at `slot` for the
/// section's whole view (`VICTORY_SECTION_CONTIGUOUS`): [`beside`] and
/// [`title_memory_section_window`] map that view there, and when the section
/// goes the view becomes the placeholder again, which the runtime then
/// releases. Told right after [`title_memory_section`], before any view.
pub fn title_memory_section_slot(section: usize, slot: usize) {
    views_mut().slots.insert(section, slot);
}

/// Our own view of the whole of `section`, made when first asked for and
/// kept until the section goes; 0 if the host gives none. With a slot
/// ([`title_memory_section_slot`]) the view is in it. The runtime writes
/// DirectStorage's bytes through it (`xmem` `Section::window`), and
/// [`beside`] reads and lands through it: one view for both.
pub fn title_memory_section_window(section: usize) -> usize {
    let mut v = views_mut();
    whole_of(&mut v, section)
}

/// [`Views::whole`] of `section`, made now if it is not there yet (0: the
/// host gave none, or the section is not known).
fn whole_of(v: &mut Views, section: usize) -> usize {
    if let Some(&base) = v.whole.get(&section) {
        return base;
    }
    let Some(&(bytes, _)) = v.sections.get(&section) else {
        return 0;
    };
    let base = match v.slots.get(&section) {
        // SAFETY: the placeholder the runtime made for this section, of its
        // size, and the section's handle, which is open while the section is
        // in the census.
        Some(&slot) => unsafe {
            mem::MapViewOfFile3(
                section as _,
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                slot as *const c_void,
                0,
                bytes as usize,
                mem::MEM_REPLACE_PLACEHOLDER,
                mem::PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        }
        .Value as usize,
        // SAFETY: the whole of a section the runtime made; a view the
        // title sees is of it, so its handle is open.
        None => unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, 0, 0, bytes as usize) }.Value as usize,
    };
    if base == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), id = "E-GPU-INPLACE-VIEW-TITLE-S-PAGES", "no view of the title's pages beside its own");
    }
    v.whole.insert(section, base);
    base
}

/// The runtime lets go of a section, and of its handle: no view the title
/// sees is of it any more, and [`beside`]'s view goes.
pub fn title_memory_section_gone(section: usize) {
    let (whole, slotted) = {
        let mut v = views_mut();
        v.sections.remove(&section);
        v.pool_sections.remove(&section);
        (v.whole.remove(&section), v.slots.remove(&section).is_some())
    };
    if let Some(base) = whole.filter(|&base| base != 0) {
        // SAFETY: a view of ours. Who writes through it found the section
        // in a view the title saw and holds off its unmapping
        // (`crate::watch::title_memory_reading`), which came before this.
        unsafe {
            let at = mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void };
            if slotted {
                // Its slot stays a placeholder: the runtime releases it.
                mem::UnmapViewOfFile2(windows_sys::Win32::System::Threading::GetCurrentProcess(), at, mem::MEM_PRESERVE_PLACEHOLDER);
            } else {
                mem::UnmapViewOfFile(at);
            }
        }
    }
}

/// The runtime mapped `[at, at + len)` as a view of `section` from
/// `offset` on. Call after [`crate::title_memory_remapped`] of the range.
pub fn title_memory_view(at: usize, len: usize, section: usize, offset: u64) {
    title_memory_views(&[(at, len, section, offset)]);
}

/// Batched [`title_memory_view`]: registers each `(at, len, section, offset)`
/// view under one `VIEWS` write lock, then notifies `crate::watch` once for
/// all mapped sections. Call after [`crate::title_memory_remapped_batch`] of
/// the same batch so [`views_gone_batch`] does not remove these views.
pub fn title_memory_views(views: &[(usize, usize, usize, u64)]) {
    if views.is_empty() {
        return;
    }
    {
        let mut v = views_mut();
        for &(at, len, section, offset) in views {
            v.views.insert(at, (len, section, offset));
            for k in 0..len.div_ceil(K64) {
                let page = at + k * K64;
                let twice = match v.pages.entry((section, offset + (k * K64) as u64)) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(PageAliases::One(page));
                        false
                    }
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        let shown = entry.get_mut();
                        let twice = shown.as_slice().len() == 1;
                        shown.push(page);
                        twice
                    }
                };
                v.pages_twice += usize::from(twice);
            }
        }
    }
    // These views are writable from now on: guards over the same bytes at
    // other views must look at them again, and the pages are noted written
    // there (`crate::watch`).
    crate::watch::views_mapped_batch(views);
}

/// What `[at, at + len)` showed is gone ([`crate::title_memory_remapped`]):
/// the views that touch it are forgotten (the runtime tells again those it
/// maps anew).
#[allow(dead_code)]
pub(crate) fn views_gone(at: usize, len: usize) {
    views_gone_batch(&[(at, len)]);
}

/// Batched [`views_gone`]: acquires the `VIEWS` write lock once for all `ranges`.
pub(crate) fn views_gone_batch(ranges: &[(usize, usize)]) {
    if ranges.is_empty() {
        return;
    }
    let mut v = views_mut();
    if v.views.is_empty() {
        return;
    }
    for &(at, len) in ranges {
        if len == 0 {
            continue;
        }
        let end = at.saturating_add(len);
        let first = v.views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at).map(|(base, _)| *base);
        let gone: Vec<usize> = first.into_iter().chain(v.views.range(at.saturating_add(1)..end).map(|(base, _)| *base)).collect();
        for base in gone {
            let Some((bytes, section, offset)) = v.views.remove(&base) else {
                continue;
            };
            for k in 0..bytes.div_ceil(K64) {
                let key = (section, offset + (k * K64) as u64);
                if let Some(pages) = v.pages.get_mut(&key) {
                    let page = base + k * K64;
                    let before = pages.as_slice().len();
                    let after = pages.remove(page);
                    if after == 0 {
                        v.pages.remove(&key);
                    }
                    v.pages_twice = v.pages_twice.saturating_sub(usize::from(before >= 2 && after < 2));
                }
            }
        }
    }
}

/// The 64 KiB pages of `[start, end)` that the title shows at other
/// addresses too, in address order, each with those; not the ones it shows
/// in very many views (`crate::watch::MANY_VIEWS`).
pub(crate) fn shown_elsewhere(start: usize, end: usize) -> Vec<(usize, Vec<usize>)> {
    let v = views();
    let mut out = Vec::new();
    if start >= end || v.pages_twice == 0 {
        return out;
    }
    let first = v.views.range(..=start).next_back().filter(|(base, view)| *base + view.0 > start).map(|(base, _)| *base);
    for (&base, &(bytes, section, offset)) in v.views.range(first.unwrap_or(start)..end) {
        let from = start.max(base) & !(K64 - 1);
        for page in (from..end.min(base + bytes)).step_by(K64) {
            let Some(shown) = v.pages.get(&(section, offset + (page - base) as u64)) else {
                continue;
            };
            let shown = shown.as_slice();
            if (2..=crate::watch::MANY_VIEWS).contains(&shown.len()) {
                out.push((page, shown.iter().copied().filter(|&at| at != page).collect()));
            }
        }
    }
    out
}

/// The address of the 64 KiB page shown at `page` in every title view that
/// shows it, `page`'s own address included; empty if `page` is not a view.
pub(crate) fn pages_of(page: usize) -> Vec<usize> {
    let v = views();
    let Some((&base, &(bytes, section, offset))) = v.views.range(..=page).next_back() else {
        return Vec::new();
    };
    let within = page.wrapping_sub(base);
    if within >= bytes || !within.is_multiple_of(K64) {
        return Vec::new();
    }
    v.pages.get(&(section, offset + within as u64)).map(|pages| pages.as_slice().to_vec()).unwrap_or_default()
}

/// The title views that show any of the physical bytes `[offset, offset +
/// len)` of `section`, as `(address, bytes)` ranges in address order; not
/// those of a page shown in very many views (`MANY_VIEWS`).
#[allow(dead_code)]
pub(crate) fn views_of_section(section: usize, offset: u64, len: usize) -> Vec<(usize, usize)> {
    views_of_sections(&[(0, len, section, offset)])
}

/// Batched [`views_of_section`]: acquires the `VIEWS` read lock once for all
/// `(_, len, section, offset)` entries and returns merged `(address, bytes)`
/// runs in address order.
pub(crate) fn views_of_sections(entries: &[(usize, usize, usize, u64)]) -> Vec<(usize, usize)> {
    if !entries.iter().any(|&(_, len, _, _)| len != 0) {
        return Vec::new();
    }
    let v = views();
    let mut pages: Vec<usize> = Vec::new();
    for &(_, len, section, offset) in entries {
        if len == 0 {
            continue;
        }
        let end = offset.saturating_add(len as u64);
        let mut at = offset - offset % K64 as u64;
        while at < end {
            if let Some(shown) = v.pages.get(&(section, at))
                && shown.as_slice().len() <= crate::watch::MANY_VIEWS
            {
                pages.extend_from_slice(shown.as_slice());
            }
            match at.checked_add(K64 as u64) {
                Some(next) => at = next,
                None => break,
            }
        }
    }
    pages.sort_unstable();
    pages.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::with_capacity(pages.len());
    for page in pages {
        match runs.last_mut() {
            Some((first, bytes)) if *first + *bytes == page => *bytes += K64,
            _ => runs.push((page, K64)),
        }
    }
    runs
}

/// How many bytes of `[at, at + len)` views of physical pages show; `None`
/// if no view touches it (nothing is mapped there, or memory of another
/// kind). The runtime's own record of what it mapped: no question to the
/// host.
pub(crate) fn shown_bytes(at: usize, len: usize) -> Option<u64> {
    let end = at.saturating_add(len);
    let v = views();
    let first = v.views.range(..=at).next_back();
    let rest = v.views.range(at.saturating_add(1)..end.max(at.saturating_add(1)));
    let (mut there, mut any) = (0u64, false);
    for (&base, view) in first.into_iter().chain(rest) {
        let (from, to) = (base.max(at), base.saturating_add(view.0).min(end));
        if from < to {
            there += (to - from) as u64;
            any = true;
        }
    }
    any.then_some(there)
}

/// What of `[at, at + len)` views of physical pages show, in order, pieces
/// that touch as one: (address, bytes). Empty: nothing, or memory of another
/// kind.
pub(crate) fn shown_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    let end = at.saturating_add(len);
    let v = views();
    let first = v.views.range(..=at).next_back();
    let rest = v.views.range(at.saturating_add(1)..end.max(at.saturating_add(1)));
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (&base, view) in first.into_iter().chain(rest) {
        let (from, to) = (base.max(at), base.saturating_add(view.0).min(end));
        if from >= to {
            continue;
        }
        match runs.last_mut() {
            Some((run, bytes)) if *run + *bytes == from => *bytes += to - from,
            _ => runs.push((from, to - from)),
        }
    }
    runs
}

/// How the views cover `[at, at + len)`.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Cover {
    /// No view holds its first byte.
    None,
    /// Views hold a part of it only.
    Holes,
    /// Views hold all of it, from more than one place.
    Scattered,
    /// All of it is one run of one section: the section and the offset of
    /// `at` in it.
    Run(usize, u64),
}

fn cover_in(views: &BTreeMap<usize, (usize, usize, u64)>, at: usize, len: usize) -> Cover {
    let end = at + len.max(1);
    let Some((&base, &(bytes, section, offset))) = views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at) else {
        return Cover::None;
    };
    let first = (section, offset + (at - base) as u64);
    let (mut reached, mut one) = (base + bytes, true);
    while reached < end {
        let Some(&(bytes, s, o)) = views.get(&reached) else {
            return Cover::Holes;
        };
        one &= s == first.0 && o == first.1 + (reached - at) as u64;
        reached += bytes;
    }
    if one { Cover::Run(first.0, first.1) } else { Cover::Scattered }
}

/// [`Cover`] of `[at, at + len)` by the title's views as they are now.
pub(crate) fn cover(at: usize, len: usize) -> Cover {
    cover_in(&views().views, at, len)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SectionCreation {
    Unknown,
    RegularReserve,
    RegularCommit,
    PoolReserve,
    PoolCommit,
}

fn section_creation(v: &Views, section: usize, offset: u64, len: usize) -> SectionCreation {
    let Some(end) = offset.checked_add(len as u64) else { return SectionCreation::Unknown };
    match (v.sections.get(&section), v.pool_sections.get(&section)) {
        (Some(&(bytes, committed)), None) if end <= bytes => {
            if committed { SectionCreation::RegularCommit } else { SectionCreation::RegularReserve }
        }
        (None, Some((bytes, committed, _))) if end <= *bytes => {
            if *committed { SectionCreation::PoolCommit } else { SectionCreation::PoolReserve }
        }
        _ => SectionCreation::Unknown,
    }
}

/// Post-access observation for the landing census, never an absence proof.
/// An error means the registry could not be read immediately. For a single
/// section run, also report its explicit creation class and number of
/// recorded view entries for the first physical 64 KiB page. An unregistered
/// section is not proof that it belongs to the alias pool.
pub(crate) fn try_observe_cover(at: usize, len: usize) -> Result<(Cover, SectionCreation, Option<usize>), CoverReadError> {
    let v = VIEWS.try_read().map_err(|e| match e {
        std::sync::TryLockError::WouldBlock => CoverReadError::Contended,
        std::sync::TryLockError::Poisoned(_) => CoverReadError::Poisoned,
    })?;
    Ok(observe_cover_in(&v, at, len))
}

pub(crate) enum CoverReadError {
    Contended,
    Poisoned,
}

/// Only a post-access ledger observation. No mapping or writer lease.
pub(crate) fn try_observe_pool_commit(at: usize, len: usize) -> Option<crate::land::pool_commit::Observation> {
    let v = VIEWS.try_read().ok()?;
    let Cover::Run(section, offset) = cover_in(&v.views, at, len) else { return None };
    if section_creation(&v, section, offset, len) != SectionCreation::PoolReserve { return None; }
    let (_, _, audit) = v.pool_sections.get(&section)?;
    Some(audit.as_ref().map_or(crate::land::pool_commit::Observation::Unknown, |a| {
        usize::try_from(offset).ok().map_or(crate::land::pool_commit::Observation::Unknown, |o| a.observe(o, len))
    }))
}

/// Whether `[at, at + len)` is a contiguous run of a `SEC_RESERVE` alias-pool section.
pub(crate) fn is_pool_reserve(at: usize, len: usize) -> bool {
    let v = views();
    let Cover::Run(section, offset) = cover_in(&v.views, at, len) else {
        return false;
    };
    section_creation(&v, section, offset, len) == SectionCreation::PoolReserve
}

fn observe_cover_in(v: &Views, at: usize, len: usize) -> (Cover, SectionCreation, Option<usize>) {
    let cover = cover_in(&v.views, at, len);
    let (registered, aliases) = match cover {
        Cover::Run(section, offset) => {
            let registered = section_creation(v, section, offset, len);
            let page = offset / K64 as u64 * K64 as u64;
            let aliases = v.pages.get(&(section, page)).map(|p| p.as_slice().len());
            (registered, aliases)
        }
        _ => (SectionCreation::Unknown, None),
    };
    (cover, registered, aliases)
}

/// The whole stretch of views around `[at, at + len)` that follow one
/// another in memory and in one section alike, if the range is one run of a
/// section ([`Cover::Run`]): its first address, its bytes, the section and
/// the offset of its first byte in it.
pub(crate) fn stretch(at: usize, len: usize) -> Option<(usize, usize, usize, u64)> {
    let v = views();
    stretch_in(&v.views, at, len)
}

fn stretch_in(views: &BTreeMap<usize, (usize, usize, u64)>, at: usize, len: usize) -> Option<(usize, usize, usize, u64)> {
    let Cover::Run(section, offset) = cover_in(views, at, len) else {
        return None;
    };
    // Every view of the stretch has the same address less section offset.
    let delta = at as i128 - offset as i128;
    let follows = |a: usize, s: usize, o: u64| s == section && a as i128 - o as i128 == delta;
    let (&first, &(n, _, _)) = views.range(..=at).next_back()?;
    let mut start = first;
    for (&a, &(n, s, o)) in views.range(..first).rev() {
        if a + n != start || !follows(a, s, o) {
            break;
        }
        start = a;
    }
    let mut stop = first + n;
    for (&a, &(n, s, o)) in views.range(first + 1..) {
        if a != stop || !follows(a, s, o) {
            break;
        }
        stop = a + n;
    }
    Some((start, stop - start, section, (start as i128 - delta) as u64))
}

/// Another address of the title memory `[at, at + len)`, if it is a view of
/// the title's pages, all of it one run of a section: in a view of ours of
/// the whole section, which is never guarded (`crate::watch`) nor changed.
///
/// The section's pages are reserved and the runtime commits each before it
/// shows it, which holds for every view of the section. The caller holds
/// `crate::watch::title_memory_reading`: until it lets go the title sees
/// the same pages at `at`.
pub(crate) fn beside(at: usize, len: usize) -> Option<usize> {
    let known = {
        let v = views();
        match cover_in(&v.views, at, len) {
            Cover::Run(section, offset) => v.whole.get(&section).map(|&base| (base, offset)),
            _ => {
                if let Some(base) = beside_across(&v, at, len) {
                    return Some(base);
                }
                None
            }
        }
    };
    if let Some((base, offset)) = known {
        return (base != 0).then(|| base + offset as usize);
    }
    let mut v = views_mut();
    let Cover::Run(section, offset) = cover_in(&v.views, at, len) else {
        drop(v);
        return beside_wide(at, len);
    };
    let base = whole_of(&mut v, section);
    (base != 0).then(|| base + offset as usize)
}

/// [`beside`] for a range over sections that follow one another in memory
/// (`VICTORY_SECTION_CONTIGUOUS`): it only asks, with the lock shared; the
/// answer is there when every section's whole view is.
fn beside_across(v: &Views, at: usize, len: usize) -> Option<usize> {
    if v.slots.is_empty() {
        return None;
    }
    let (offset, sections) = cover_wide(&v.views, &v.slots, at, len)?;
    let mut base = None;
    for section in sections {
        let &whole = v.whole.get(&section)?;
        if whole == 0 {
            return None;
        }
        base.get_or_insert(whole);
    }
    base.map(|base| base + offset as usize)
}

/// [`beside_across`] with every whole view made now.
fn beside_wide(at: usize, len: usize) -> Option<usize> {
    let mut v = views_mut();
    if v.slots.is_empty() {
        return None;
    }
    let (offset, sections) = cover_wide(&v.views, &v.slots, at, len)?;
    let mut base = None;
    for section in sections {
        let whole = whole_of(&mut v, section);
        if whole == 0 {
            return None;
        }
        base.get_or_insert(whole);
    }
    base.map(|base| base + offset as usize)
}

/// Whether the views over `[at, at + len)` show pages that are one run in
/// memory when the whole views of the sections lie in their slots
/// (`VICTORY_SECTION_CONTIGUOUS`; every section there has one): the first
/// offset of `at` in the first section, and the sections the range touches in
/// order. `None` if a hole, a section without a slot or pages out of order
/// come in the way (a range inside one section is [`cover_in`]'s).
fn cover_wide(
    views: &BTreeMap<usize, (usize, usize, u64)>,
    slots: &BTreeMap<usize, usize>,
    at: usize,
    len: usize,
) -> Option<(u64, Vec<usize>)> {
    let end = at + len.max(1);
    let (&base, &(bytes, section, offset)) = views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at)?;
    // Where the first byte is in memory if every whole view is in its slot,
    // and what each following view must show for the run to be one.
    let line = |s: usize, o: u64| slots.get(&s).map(|&slot| slot as i128 + o as i128);
    let first = line(section, offset + (at - base) as u64)?;
    let mut sections = vec![section];
    let mut reached = base + bytes;
    while reached < end {
        let &(bytes, s, o) = views.get(&reached)?;
        if line(s, o)? != first + (reached - at) as i128 {
            return None;
        }
        if sections.last() != Some(&s) {
            sections.push(s);
        }
        reached += bytes;
    }
    Some((offset + (at - base) as u64, sections))
}

/// Our own address of the 64 KiB page the title sees at `page` ([`beside`]),
/// and every address the title sees it at (0: no more); `None` if the page is
/// in no view of a section, or in very many. While the caller holds
/// `crate::watch::title_memory_reading`.
pub(crate) fn beside_page(page: usize) -> Option<(usize, [usize; 8])> {
    for asked in [false, true] {
        {
            let v = views();
            let (&base, &(bytes, section, offset)) = v.views.range(..=page).next_back()?;
            let within = page.wrapping_sub(base);
            if within >= bytes || !within.is_multiple_of(K64) {
                return None;
            }
            let offset = offset + within as u64;
            if let Some(&whole) = v.whole.get(&section) {
                let mut shown = [0; 8];
                let all = v.pages.get(&(section, offset))?.as_slice();
                shown.get_mut(..all.len())?.copy_from_slice(all);
                return (whole != 0).then(|| (whole + offset as usize, shown));
            }
        }
        if asked || beside(page, K64).is_none() {
            return None;
        }
    }
    None
}

/// Whether `[at, at + len)` is private memory, all committed and
/// read-write: what [`From::Part`] takes. One question to Windows (it
/// walks the page tables to the end of the pages that share the first
/// one's state: a millisecond in the title's big blocks, so ask when a
/// copy is made, not when it is used).
pub(crate) fn private_whole(at: usize, len: usize) -> bool {
    // SAFETY: plain data filled in by the query.
    let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { mem::VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == mem::MEM_COMMIT
        && info.Type == mem::MEM_PRIVATE
        && info.Protect == mem::PAGE_READWRITE
        && (info.BaseAddress as usize).saturating_add(info.RegionSize) >= at.saturating_add(len)
}

fn hr<T>(result: &windows::core::Result<T>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(e) => format!("REFUSED {:#010x} ({})", e.code().0, e.message().trim()),
    }
}

/// A queue, a list and a fence of the probe's own on `device`: nothing of
/// the host's submissions is touched.
pub(crate) struct Rig {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    done: u64,
    event: HANDLE,
    /// A completed small demand readback, kept for later landings only.
    readback: Option<(ID3D12Resource, usize)>,
}

/// At most one MiB of completed readback storage per rig; larger fetches
/// are never retained.
const FETCH_KEEP: usize = 1 << 20;

/// A completed, read-only mapping owned independently of the fetching rig.
/// It cannot be returned to the rig's reuse cache while a landing reads it.
struct MappedFetchPart {
    back: ID3D12Resource,
    data: std::ptr::NonNull<u8>,
    len: usize,
}

impl MappedFetchPart {
    fn map(back: ID3D12Resource, len: usize) -> windows::core::Result<Self> {
        let mut data = std::ptr::null_mut();
        // SAFETY: the readback's GPU copy has completed; the resource is
        // owned here and is not available to any later GPU copy.
        unsafe { back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: len }), Some(&mut data))? };
        let Some(data) = std::ptr::NonNull::new(data.cast::<u8>()) else {
            // SAFETY: the Map succeeded, but did not supply a usable pointer.
            unsafe { back.Unmap(0, Some(&D3D12_RANGE::default())) };
            return Err(windows::core::Error::empty());
        };
        Ok(Self { back, data, len })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping stays live until Drop and is not written.
        unsafe { std::slice::from_raw_parts(self.data.as_ptr(), self.len) }
    }
}

impl Drop for MappedFetchPart {
    fn drop(&mut self) {
        // SAFETY: paired with the successful Map; no slice outlives self.
        unsafe { self.back.Unmap(0, Some(&D3D12_RANGE::default())) };
    }
}

/// All parts come from one submitted and completed snapshot, including the
/// optional OOM remainder. Hold this through both CPU destination copies.
pub(crate) struct MappedFetch {
    parts: [Option<MappedFetchPart>; 2],
    keep: Option<usize>,
}

impl MappedFetch {
    pub(crate) fn slices(&self, offset: usize, len: usize) -> [&[u8]; 2] {
        packed_slices(self.parts.each_ref().map(|p| p.as_ref().map_or(&[][..], MappedFetchPart::bytes)), offset, len)
    }

    /// Unmap every part before making a completed small buffer reusable.
    pub(crate) fn recycle(self) -> Option<(ID3D12Resource, usize)> {
        let cached = self.keep.zip(self.parts[0].as_ref()).map(|(cap, p)| (p.back.clone(), cap));
        drop(self);
        cached
    }
}

fn packed_slices(parts: [&[u8]; 2], offset: usize, len: usize) -> [&[u8]; 2] {
    let split = parts[0].len();
    let end = offset.checked_add(len).expect("checked packed range");
    assert!(end <= split + parts[1].len());
    [
        &parts[0][offset.min(split)..end.min(split)],
        &parts[1][offset.saturating_sub(split)..end.saturating_sub(split)],
    ]
}

type FetchParts = [Option<(ID3D12Resource, usize)>; 2];

impl Drop for Rig {
    fn drop(&mut self) {
        // SAFETY: our event.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.event);
        }
    }
}

impl Rig {
    pub(crate) fn new(device: &ID3D12Device) -> windows::core::Result<Rig> {
        // SAFETY: plain creation of objects of our own.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Rig { device: device.clone(), queue, allocator, list, fence, done: 0, event, readback: None })
        }
    }

    /// Records with `record`, runs it and waits (ten seconds at most).
    fn run(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> windows::core::Result<()> {
        // SAFETY: our own list and queue, one run at a time.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            record(&self.list);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.done += 1;
            self.queue.Signal(&self.fence, self.done)?;
            self.fence.SetEventOnCompletion(self.done, self.event)?;
            if WaitForSingleObject(self.event, 10_000).0 != 0 {
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
            }
            self.device.GetDeviceRemovedReason()
        }
    }

    fn committed(&self, kind: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(size, D3D12_RESOURCE_FLAG_NONE), state, None, &mut buffer)?
        };
        buffer.ok_or_else(windows::core::Error::empty)
    }

    /// What the GPU reads of `size` bytes of `resource` from `offset`.
    pub(crate) fn fetch(&mut self, resource: &ID3D12Resource, offset: u64, size: usize) -> windows::core::Result<Vec<u8>> {
        let back = self.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)?;
        // SAFETY: two live buffers, the range inside both.
        self.run(|list| unsafe { list.CopyBufferRegion(&back, 0, resource, offset, size as u64) })?;
        let mut data = std::ptr::null_mut();
        // SAFETY: the mapping holds `size` bytes until unmapped.
        unsafe {
            back.Map(0, None, Some(&mut data))?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec();
            back.Unmap(0, None);
            Ok(bytes)
        }
    }

    /// What the GPU reads of each of `ranges` (offset, size) of `resource`,
    /// in one list and one wait: after `after` (a fence
    /// of another queue and a value on it) has reached its value, so that
    /// what that queue ran before is in what is read.
    pub(crate) fn fetch_many(
        &mut self,
        resource: &ID3D12Resource,
        ranges: &[(u64, usize)],
        after: Option<(&ID3D12Fence, u64)>,
    ) -> windows::core::Result<Vec<Vec<u8>>> {
        self.fetch_many_with(resource, ranges, after, |rig, size| {
            rig.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)
        })
    }

    fn fetch_many_with(
        &mut self,
        resource: &ID3D12Resource,
        ranges: &[(u64, usize)],
        after: Option<(&ID3D12Fence, u64)>,
        make: impl FnMut(&Self, usize) -> windows::core::Result<ID3D12Resource>,
    ) -> windows::core::Result<Vec<Vec<u8>>> {
        use windows::Win32::Foundation::E_OUTOFMEMORY;
        let oom = |_| windows::core::Error::from_hresult(E_OUTOFMEMORY);
        let total = Self::fetch_size(resource, ranges)?;
        let mut out = Vec::new();
        out.try_reserve_exact(ranges.len()).map_err(oom)?;
        for &(_, size) in ranges {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size).map_err(oom)?;
            out.push(bytes);
        }
        if total == 0 {
            return Ok(out);
        }
        let (parts, keep) = self.fetch_packed_with(resource, ranges, total, after, make)?;
        let mut start = 0;
        for (back, len) in parts.iter().flatten() {
            let mut data = std::ptr::null_mut();
            // SAFETY: the completed list wrote the mapping's bytes; output
            // capacity was reserved above, and each segment is in bounds.
            unsafe {
                back.Map(0, None, Some(&mut data))?;
                let all = std::slice::from_raw_parts(data.cast::<u8>(), *len);
                for (i, _, at, size) in fetch_spans(ranges, start, *len) {
                    out[i].extend_from_slice(&all[at..at + size]);
                }
                back.Unmap(0, None);
            }
            start += len;
        }
        // Only a successful, waited and unmapped fetch may be cached.
        if let Some(cap) = keep {
            self.readback = parts.into_iter().next().flatten().map(|(back, _)| (back, cap));
        }
        Ok(out)
    }

    /// Transfer the completed readback to its CPU consumer rather than
    /// allocating another payload of the same size in private memory.
    pub(crate) fn fetch_many_mapped(
        &mut self, resource: &ID3D12Resource, ranges: &[(u64, usize)], after: Option<(&ID3D12Fence, u64)>,
    ) -> windows::core::Result<MappedFetch> {
        self.fetch_many_mapped_with(resource, ranges, after, |rig, size| {
            rig.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)
        })
    }

    fn fetch_many_mapped_with(
        &mut self, resource: &ID3D12Resource, ranges: &[(u64, usize)], after: Option<(&ID3D12Fence, u64)>,
        make: impl FnMut(&Self, usize) -> windows::core::Result<ID3D12Resource>,
    ) -> windows::core::Result<MappedFetch> {
        let total = Self::fetch_size(resource, ranges)?;
        if total == 0 {
            return Ok(MappedFetch { parts: [None, None], keep: None });
        }
        let (parts, keep) = self.fetch_packed_with(resource, ranges, total, after, make)?;
        let mut mapped = [None, None];
        for (out, part) in mapped.iter_mut().zip(parts) {
            if let Some((back, len)) = part {
                // On failure, previously mapped parts are unmapped by Drop;
                // no caller has been given any bytes yet.
                *out = Some(MappedFetchPart::map(back, len)?);
            }
        }
        Ok(MappedFetch { parts: mapped, keep })
    }

    /// A concurrent demand may have populated the cache while the previous
    /// snapshot was in CPU use. Keep at most one completed buffer as before.
    pub(crate) fn recycle_fetch(&mut self, cached: (ID3D12Resource, usize)) {
        if self.readback.is_none() {
            self.readback = Some(cached);
        }
    }

    fn fetch_size(resource: &ID3D12Resource, ranges: &[(u64, usize)]) -> windows::core::Result<usize> {
        use windows::Win32::Foundation::E_INVALIDARG;
        // SAFETY: a live resource; its description is immutable.
        let width = unsafe { resource.GetDesc() }.Width;
        ranges.iter().try_fold(0usize, |at, &(offset, size)| {
            if offset.checked_add(size as u64).is_none_or(|end| end > width) {
                return None;
            }
            at.checked_add(size).filter(|&end| end <= isize::MAX as usize)
        }).ok_or_else(|| windows::core::Error::from_hresult(E_INVALIDARG))
    }

    /// Shared submission/lifetime path. Both CPU consumers get the same
    /// snapshot; no readback is mapped or consumed before the one fence.
    fn fetch_packed_with(
        &mut self, resource: &ID3D12Resource, ranges: &[(u64, usize)], total: usize,
        after: Option<(&ID3D12Fence, u64)>, mut make: impl FnMut(&Self, usize) -> windows::core::Result<ID3D12Resource>,
    ) -> windows::core::Result<(FetchParts, Option<usize>)> {
        use windows::Win32::Foundation::E_OUTOFMEMORY;
        // Reuse a completed small readback; after OOM on a larger request,
        // that buffer reduces the new allocation to the exact remainder.
        // Its capacity is 64 KiB aligned, so splitting adds no minimum heap
        // alignment cost. All buffers exist before even the queue wait is
        // enqueued: separate submissions could see different source bytes.
        let size = if total <= FETCH_KEEP { total.next_multiple_of(K64) } else { total };
        let (first, second, keep) = match self.readback.take() {
            Some((back, cap)) if cap >= total => ((back, total), None, Some(cap)),
            cached => match make(self, size) {
                Ok(back) if size <= FETCH_KEEP => ((back, total), None, Some(size)),
                Ok(back) => {
                    self.readback = cached;
                    ((back, total), None, None)
                }
                Err(e) if e.code() == E_OUTOFMEMORY => {
                    let Some((back, cap)) = cached else { return Err(e) };
                    tracing::warn!(error = %e, size = total, id = "E-GPU-HOST-READ-BACK-BUFFER", "no read-back buffer; using the completed buffer and trying its remainder");
                    let rest = match make(self, total - cap) {
                        Ok(rest) => rest,
                        Err(e) => {
                            self.readback = Some((back, cap));
                            return Err(e);
                        }
                    };
                    ((back, cap), Some((rest, total - cap)), Some(cap))
                }
                Err(e) => {
                    self.readback = cached;
                    return Err(e);
                }
            },
        };
        let parts = [Some(first), second];
        if let Some((fence, value)) = after {
            // SAFETY: two live objects; the queue's later work waits on the GPU.
            unsafe { self.queue.Wait(fence, value)? };
        }
        let ran = self.run(|list| {
            let mut start = 0;
            for (back, len) in parts.iter().flatten() {
                for (_, offset, at, size) in fetch_spans(ranges, start, *len) {
                    // SAFETY: two live buffers, each checked range inside both.
                    unsafe { list.CopyBufferRegion(back, at as u64, resource, offset, size as u64) };
                }
                start += len;
            }
        });
        if let Err(e) = ran {
            // The list may already be executing (Signal/event/timeout).
            // The demand landing's only production caller ends the process
            // on failure; do that here with both readbacks still live rather
            // than releasing an in-flight resource before that fatal path.
            crate::host::fail(format_args!("demand readback of {total} bytes could not finish ({e}, VICTORY_LAZY_LANDING)"));
        }
        Ok((parts, keep))
    }

    /// The GPU writes `bytes` at `offset` of `resource` (a copy).
    pub(crate) fn store(&mut self, resource: &ID3D12Resource, offset: u64, bytes: &[u8]) -> windows::core::Result<()> {
        let up = self.committed(D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: the mapping holds the buffer's bytes until unmapped.
        unsafe {
            up.Map(0, None, Some(&mut data))?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
            up.Unmap(0, None);
        }
        // SAFETY: two live buffers, the range inside both.
        self.run(|list| unsafe { list.CopyBufferRegion(resource, offset, &up, 0, bytes.len() as u64) })
    }

    /// A compute shader stores, through a root unordered-access view at
    /// `gpu`, the sum of the buffer's first two words in its third.
    fn shade(&mut self, gpu: u64) -> windows::core::Result<()> {
        const SOURCE: &str = "#define RS \"UAV(u0)\"\nRWByteAddressBuffer b : register(u0);\n[RootSignature(RS)]\n[numthreads(1, 1, 1)]\nvoid main() { b.Store(8, b.Load(0) + b.Load(4)); }\n";
        let mut code: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call; then the
        // blob's own bytes, which hold the root signature too.
        let (root, pso): (ID3D12RootSignature, ID3D12PipelineState) = unsafe {
            D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), s!("inplace"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, None)?;
            let code = code.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes)?;
            let pso = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                ..Default::default()
            })?;
            (root, pso)
        };
        // SAFETY: an open list of ours; the view names a live buffer.
        self.run(|list| unsafe {
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRootUnorderedAccessView(0, gpu);
            list.Dispatch(1, 1, 1);
        })
    }

    /// Milliseconds the card takes to copy `bytes` of `from` into its own
    /// memory, the best of three.
    fn copy_ms(&mut self, from: &ID3D12Resource, bytes: u64) -> windows::core::Result<f64> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut to: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe {
            self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut to)?
        };
        let to = to.ok_or_else(windows::core::Error::empty)?;
        let mut best = f64::MAX;
        for _ in 0..3 {
            let started = std::time::Instant::now();
            // SAFETY: two live buffers of `bytes` bytes or more.
            self.run(|list| unsafe { list.CopyBufferRegion(&to, 0, from, 0, bytes) })?;
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        Ok(best)
    }
}

/// Intersections of packed output ranges with one readback buffer, in order:
/// output index, source offset, buffer offset and length. Total and source
/// ranges have already been checked by `fetch_many_with`.
fn fetch_spans(ranges: &[(u64, usize)], start: usize, len: usize) -> impl Iterator<Item = (usize, u64, usize, usize)> + '_ {
    ranges
        .iter()
        .enumerate()
        .scan(0usize, move |at, (i, &(offset, size))| {
            let lo = *at;
            *at += size;
            let from = lo.max(start);
            let to = (*at).min(start + len);
            Some((from < to).then(|| (i, offset + (from - lo) as u64, from - start, to - from)))
        })
        .flatten()
}

fn fill(at: *mut u8, len: usize, seed: u8) {
    for i in 0..len {
        // SAFETY: the caller's own committed memory of `len` bytes.
        unsafe { at.add(i).write((i as u8).wrapping_mul(31).wrapping_add(seed)) };
    }
}

fn same(at: *const u8, bytes: &[u8]) -> bool {
    // SAFETY: the caller's own committed memory of that length.
    unsafe { std::slice::from_raw_parts(at, bytes.len()) == bytes }
}

/// The process's working set in MB.
fn working_set_mb() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut counters = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut counters, counters.cb) };
    counters.WorkingSetSize as u64 >> 20
}

/// What the probe found. The lines are the whole account; the flags are
/// what the stages build on.
#[derive(Default)]
pub(crate) struct Probe {
    pub(crate) lines: Vec<String>,
    /// A part of private, write-watched memory opens, a buffer in it shows
    /// the memory's bytes to the GPU, also those the CPU wrote afterwards.
    pub(crate) part_reads: bool,
    /// What the GPU writes there (a copy, and a shader through unordered
    /// access) the CPU reads at the memory's address.
    pub(crate) part_writes: bool,
    /// The same two for a committed section, through a view of it.
    pub(crate) section_reads: bool,
    pub(crate) section_writes: bool,
    /// The section's heap outlives the view: the GPU's write with no view
    /// mapped shows in a view mapped afterwards.
    pub(crate) section_outlives_views: bool,
    /// A section made with `SEC_RESERVE` (as `xmem` makes the page pool)
    /// was refused.
    pub(crate) reserved_section_refused: bool,
}

/// Tries the openings on memory of the probe's own, made the way `xmem`
/// makes title memory, with a queue of its own on `device`; `memory`
/// gives the card's memory account (`Host::video_memory`) where there is
/// one. Nothing of the title's is touched. `mb` is the size of the cost
/// measurement (0 leaves it out).
pub(crate) fn probe(device: &ID3D12Device, memory: &dyn Fn() -> Option<[u64; 4]>, mb: usize) -> Probe {
    let mut p = Probe::default();
    let mut rig = match Rig::new(device) {
        Ok(rig) => rig,
        Err(e) => {
            p.lines.push(format!("no queue of its own: {e}"));
            return p;
        }
    };
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query that fills our structure.
    let _ = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32) };
    p.lines.push(format!(
        "the device: ID3D12Device3 {}, ID3D12Device13 {} (parts of an allocation); cross-adapter row-major textures {}; heap tier {}",
        device.cast::<ID3D12Device3>().is_ok(),
        device.cast::<ID3D12Device13>().is_ok(),
        options.CrossAdapterRowMajorTextureSupported.as_bool(),
        options.ResourceHeapTier.0
    ));
    // SAFETY: memory of the probe's own, made and released here; every
    // address used lies inside it.
    unsafe {
        private(&mut p, &mut rig);
        section(&mut p, &mut rig);
        if mb > 0 {
            cost(&mut p, &mut rig, memory, mb);
        }
    }
    p.lines.push(format!(
        "VERDICT: private memory in place: reads {}, writes {}; the page pool's section in place: reads {}, writes {}, whatever the views do {}; \
         a reserved section is refused {} (the pool must be made committed to be opened)",
        p.part_reads, p.part_writes, p.section_reads, p.section_writes, p.section_outlives_views, p.reserved_section_refused
    ));
    p
}

fn describe(heap: &ID3D12Heap) -> String {
    // SAFETY: a plain query.
    let d = unsafe { heap.GetDesc() };
    format!(
        "heap of {} KiB: type {} (4 = custom), CPU pages {} (3 = write-back), pool {} (1 = the PC's memory), alignment {}, flags {:#x} (0x1 shared, 0x20 cross-adapter, 0x200 write watch, 0x400 shader atomics)",
        d.SizeInBytes >> 10,
        d.Properties.Type.0,
        d.Properties.CPUPageProperty.0,
        d.Properties.MemoryPoolPreference.0,
        d.Alignment,
        d.Flags.0
    )
}

/// Private memory, reserved as `xmem` reserves the title's heaps
/// (committed, read-write, write-watched): a part of it opened.
unsafe fn private(p: &mut Probe, rig: &mut Rig) {
    const SIZE: usize = 64 * K64;
    // SAFETY: probe-only allocation of `SIZE` bytes, checked non-null before use and released after dropping dependent objects.
    unsafe {
        let base = mem::VirtualAlloc(std::ptr::null(), SIZE, mem::MEM_RESERVE | mem::MEM_COMMIT | MEM_WRITE_WATCH, mem::PAGE_READWRITE).cast::<u8>();
        if base.is_null() {
            p.lines.push("private memory: none to try with".to_owned());
            return;
        }
        // The part: 16 pages from the 16th on.
        let (at, bytes) = (base.add(16 * K64), 16 * K64);
        let whole = open(&rig.device, From::Region(base as usize));
        p.lines.push(format!("private memory, the whole allocation (OpenExistingHeapFromAddress): {}", hr(&whole)));
        drop(whole);
        let opened = open(&rig.device, From::Part(at as usize, bytes));
        p.lines.push(format!("private memory, a part of it (OpenExistingHeapFromAddress1): {}", hr(&opened)));
        if let Ok(heap) = &opened {
            p.lines.push(format!("  {}", describe(heap)));
            let placed = place(&rig.device, heap, K64 as u64, 4 * K64 as u64);
            p.lines.push(format!("  a buffer placed in it (cross-adapter, unordered access): {}", hr(&placed)));
            if let Ok(buffer) = &placed {
                let memory = at.add(K64);
                fill(memory, 4 * K64, 1);
                let first = rig.fetch(buffer, 0, 4 * K64).is_ok_and(|got| same(memory, &got));
                fill(memory, 4 * K64, 77);
                let second = rig.fetch(buffer, 0, 4 * K64).is_ok_and(|got| same(memory, &got));
                p.part_reads = first && second;
                p.lines.push(format!("  the GPU reads the memory's bytes: {first}; and those the CPU wrote afterwards, with no call in between: {second}"));
                mem::ResetWriteWatch(base.cast(), SIZE);
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x5a).collect();
                let copied = rig.store(buffer, 4096, &new).is_ok() && same(memory.add(4096), &new);
                let (mut found, mut count, mut granularity) = ([0usize; 64], 64usize, 0u32);
                let watched = mem::GetWriteWatch(0, base.cast(), SIZE, found.as_mut_ptr().cast(), &mut count, &mut granularity) == 0;
                memory.cast::<[u32; 3]>().write([40, 2, 0]);
                let shaded = rig.shade(buffer.GetGPUVirtualAddress());
                let shader = shaded.is_ok() && memory.cast::<[u32; 3]>().read()[2] == 42;
                p.part_writes = copied && shader;
                p.lines.push(format!(
                    "  the CPU reads at the memory's address what the GPU wrote: by a copy {copied}; by a shader through unordered access {shader} ({}); \
                     write watching saw {} of the copy's 16 pages{}",
                    hr(&shaded),
                    if watched { count } else { 0 },
                    if watched { "" } else { " (the asking failed)" }
                ));
            }
            // What the title can still do with the pages while the heap stands.
            let mut old = 0;
            let protect_in = mem::VirtualProtect(at.add(8 * K64).cast(), K64, mem::PAGE_READONLY, &mut old) != 0;
            if protect_in {
                mem::VirtualProtect(at.add(8 * K64).cast(), K64, mem::PAGE_READWRITE, &mut old);
            }
            let decommit_in = mem::VirtualFree(at.add(9 * K64).cast(), K64, mem::MEM_DECOMMIT) != 0;
            let decommit_out = mem::VirtualFree(base.add(40 * K64).cast(), K64, mem::MEM_DECOMMIT) != 0;
            p.lines.push(format!(
                "  with the heap standing, the title's own calls: read-only inside the part {protect_in}, decommit inside {decommit_in}, decommit outside {decommit_out} \
                 (false inside means the heap must go before the title frees or guards those pages)"
            ));
            drop(placed);
        }
        drop(opened);
        let freed = mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE) != 0;
        p.lines.push(format!("  released after the heap went: {freed}"));
    }
}

/// A section and a view of it in a placeholder, as `xmem` maps physical
/// pages: reserved (as it is made today) and committed.
unsafe fn section(p: &mut Probe, rig: &mut Rig) {
    const SIZE: usize = 32 * K64;
    // SAFETY: probe-only sections, placeholder, and mapped view created below and cleaned up in order.
    unsafe {
        let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
        let invalid = windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        let reserved = mem::CreateFileMappingW(invalid, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_RESERVE, 0, SIZE as u32, std::ptr::null());
        if !reserved.is_null() {
            let opened = open(&rig.device, From::Section(reserved as usize));
            p.reserved_section_refused = opened.is_err();
            p.lines.push(format!("a section made reserved, as the page pool is today (OpenExistingHeapFromFileMapping): {}", hr(&opened)));
            drop(opened);
            windows_sys::Win32::Foundation::CloseHandle(reserved);
        }
        let handle = mem::CreateFileMappingW(invalid, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_COMMIT, 0, SIZE as u32, std::ptr::null());
        let hole = mem::VirtualAlloc2(process, std::ptr::null(), SIZE, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0).cast::<u8>();
        if handle.is_null() || hole.is_null() {
            p.lines.push("a committed section: none to try with".to_owned());
            return;
        }
        // Pages 4..12 of the section at the placeholder's start.
        mem::VirtualFree(hole.cast(), 8 * K64, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
        let view = mem::MapViewOfFile3(handle, process, hole.cast(), (4 * K64) as u64, 8 * K64, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
        let opened = open(&rig.device, From::Section(handle as usize));
        p.lines.push(format!("a section made committed (OpenExistingHeapFromFileMapping): {}", hr(&opened)));
        let mut unmapped = false;
        if let (Ok(heap), false) = (&opened, view.Value.is_null()) {
            p.lines.push(format!("  {}", describe(heap)));
            // The section's page 5 is the view's second page.
            let placed = place(&rig.device, heap, 5 * K64 as u64, 2 * K64 as u64);
            p.lines.push(format!("  a buffer placed at the section's offset of a view's pages: {}", hr(&placed)));
            if let Ok(buffer) = &placed {
                let memory = hole.add(K64);
                fill(memory, 2 * K64, 3);
                p.section_reads = rig.fetch(buffer, 0, 2 * K64).is_ok_and(|got| same(memory, &got));
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x33).collect();
                p.section_writes = rig.store(buffer, 0, &new).is_ok() && same(memory, &new);
                // The guard of `watch.rs`: the view read-only.
                let mut old = 0;
                let guarded = mem::VirtualProtect(memory.cast(), K64, mem::PAGE_READONLY, &mut old) != 0;
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x44).collect();
                let through = rig.store(buffer, 0, &new).is_ok() && same(memory, &new);
                // The view goes; the GPU writes; another view shows it.
                unmapped = mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0;
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x55).collect();
                let stored = rig.store(buffer, 0, &new).is_ok();
                let other = mem::MapViewOfFile(handle, mem::FILE_MAP_WRITE, 0, (5 * K64) as u32, K64);
                p.section_outlives_views = unmapped && stored && !other.Value.is_null() && same(other.Value.cast(), &new);
                p.lines.push(format!(
                    "  the GPU reads the view's bytes {}; the CPU reads through the view what the GPU wrote {}; the view made read-only under the heap {guarded}, \
                     and the GPU writes it all the same {through}; the view unmapped under the heap {unmapped}, the GPU's write then shows in a view mapped afterwards {}",
                    p.section_reads, p.section_writes, p.section_outlives_views
                ));
                if !other.Value.is_null() {
                    mem::UnmapViewOfFile(other);
                }
            }
        }
        drop(opened);
        if !unmapped && !view.Value.is_null() {
            mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER);
        }
        windows_sys::Win32::Foundation::CloseHandle(handle);
        // The placeholder was split in two: each half is released.
        mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
        mem::VirtualFree(hole.add(8 * K64).cast(), 0, mem::MEM_RELEASE);
    }
}

/// What opening costs, on `mb` MB each of private memory never touched
/// and of a committed section never touched: the time, the working set,
/// the card's account of the PC's memory shared with it; and how fast the
/// card copies out of such a heap against a shared buffer of today's kind.
unsafe fn cost(p: &mut Probe, rig: &mut Rig, memory: &dyn Fn() -> Option<[u64; 4]>, mb: usize) {
    let bytes = mb << 20;
    let shared = || memory().map_or(0, |m| m[3] >> 20);
    let ms = |speed: Option<f64>| speed.map_or("?".to_owned(), |ms| format!("{ms:.1}"));
    // SAFETY: probe-only allocation and section created below, checked non-null before use, and released after dropping views.
    unsafe {
        let base = mem::VirtualAlloc(std::ptr::null(), bytes, mem::MEM_RESERVE | mem::MEM_COMMIT | MEM_WRITE_WATCH, mem::PAGE_READWRITE).cast::<u8>();
        if !base.is_null() {
            let (set, account, started) = (working_set_mb(), shared(), std::time::Instant::now());
            let opened = open(&rig.device, From::Part(base as usize, bytes));
            let took = started.elapsed().as_secs_f64() * 1000.0;
            let placed = opened.as_ref().ok().and_then(|heap| place(&rig.device, heap, 0, bytes as u64).ok());
            let speed = placed.as_ref().and_then(|buffer| rig.copy_ms(buffer, bytes as u64).ok());
            p.lines.push(format!(
                "cost, {mb} MB of private memory never touched: {}; opened in {took:.1} ms; working set {set} -> {} MB; shared with the card {account} -> {} MB; \
                 the card copies it out in {} ms",
                hr(&opened),
                working_set_mb(),
                shared(),
                ms(speed)
            ));
            drop((placed, opened));
            mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE);
        }
        let invalid = windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        let handle = mem::CreateFileMappingW(invalid, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_COMMIT, (bytes as u64 >> 32) as u32, bytes as u32, std::ptr::null());
        if !handle.is_null() {
            let (set, account, started) = (working_set_mb(), shared(), std::time::Instant::now());
            let opened = open(&rig.device, From::Section(handle as usize));
            let took = started.elapsed().as_secs_f64() * 1000.0;
            let (set_opened, account_opened) = (working_set_mb(), shared());
            let placed = opened.as_ref().ok().and_then(|heap| place(&rig.device, heap, 0, bytes as u64).ok());
            let speed = placed.as_ref().and_then(|buffer| rig.copy_ms(buffer, bytes as u64).ok());
            p.lines.push(format!(
                "cost, {mb} MB of a committed section never touched: {}; opened in {took:.1} ms; working set {set} -> {set_opened} -> after the card read all of it {} MB; \
                 shared with the card {account} -> {account_opened} -> {} MB; the card copies it out in {} ms",
                hr(&opened),
                working_set_mb(),
                shared(),
                ms(speed)
            ));
            drop((placed, opened));
            windows_sys::Win32::Foundation::CloseHandle(handle);
        }
        // Today's kind of host copy, for the comparison.
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let made = rig.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &buffer_desc(bytes as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buffer,
        );
        if let (Ok(()), Some(buffer)) = (made, buffer) {
            let speed = rig.copy_ms(&buffer, bytes as u64).ok();
            p.lines.push(format!("cost, for comparison: the card copies {mb} MB out of a shared buffer of today's kind in {} ms", ms(speed)));
        }
    }
}

// The census: which of the title memory that has host copies today could
// be opened, and by which opening.

/// Counts and bytes by kind, in the order of [`KINDS`].
#[derive(Default, Clone, Copy)]
struct Tally([(u64, u64); 6]);

const KINDS: [&str; 6] = [
    "private, committed whole (a part can be opened)",
    "view memory, one run of a section (one placed buffer)",
    "view memory, scattered pages",
    "view memory with unmapped pages",
    "private but not committed whole, or guarded",
    "other",
];

fn kind_of(at: usize, len: usize, known: &mut Vec<(usize, usize)>) -> usize {
    match cover(at, len) {
        Cover::Run(..) => return 1,
        Cover::Scattered => return 2,
        Cover::Holes => return 3,
        Cover::None => {}
    }
    let end = at + len;
    if known.iter().any(|&(from, to)| from <= at && end <= to) {
        return 0;
    }
    // SAFETY: plain data filled in by the query.
    let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { mem::VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
    if n == 0 {
        return 5;
    }
    let reach = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    if info.Type == mem::MEM_PRIVATE && info.State == mem::MEM_COMMIT && info.Protect == mem::PAGE_READWRITE {
        known.push((info.BaseAddress as usize, reach));
        return if reach >= end { 0 } else { 4 };
    }
    match info.Type {
        mem::MEM_PRIVATE => 4,
        mem::MEM_MAPPED => 3,
        _ => 5,
    }
}

/// The census lines for `spans` (start, bytes, whether a window outside
/// buffers).
fn census_of(spans: &[(u64, u64, bool)]) -> Vec<String> {
    let mut known = Vec::new();
    let (mut buffers, mut windows) = (Tally::default(), Tally::default());
    for &(start, len, window) in spans {
        let kind = kind_of(start as usize, len as usize, &mut known);
        let tally = if window { &mut windows } else { &mut buffers };
        tally.0[kind].0 += 1;
        tally.0[kind].1 += len;
    }
    let mut lines = Vec::new();
    for (name, tally) in [("title buffers", buffers), ("windows outside buffers", windows)] {
        let all = tally.0.iter().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        lines.push(format!("census, {name}: {} of {} MB", all.0, all.1 >> 20));
        for (kind, &(n, bytes)) in KINDS.iter().zip(&tally.0) {
            if n > 0 {
                lines.push(format!("census,   {kind}: {n} of {} MB", bytes >> 20));
            }
        }
    }
    let v = views();
    let (count, bytes) = (v.views.len(), v.views.values().map(|view| view.0 as u64).sum::<u64>());
    let pages = v.views.values().filter(|view| view.0 == K64).count();
    let big = v.views.values().map(|view| view.0).max().unwrap_or(0);
    lines.push(format!(
        "census, the title's views of physical pages: {count} of {} MB; {pages} of them one 64 KiB page; the longest {} MB",
        bytes >> 20,
        big >> 20
    ));
    // One line per size and kind, not per section: many small sections
    // (`VICTORY_SECTION_MB`) would fill the log.
    let mut by_kind: BTreeMap<(u64, bool), usize> = BTreeMap::new();
    for &(bytes, committed) in v.sections.values() {
        *by_kind.entry((bytes >> 20, committed)).or_default() += 1;
    }
    for ((mb, committed), n) in by_kind {
        lines.push(format!(
            "census, {n} section(s) of {mb} MB, {}",
            if committed { "committed: it can be opened as one heap" } else { "reserved: refused as a heap until it is made with SEC_COMMIT" }
        ));
    }
    lines
}

/// With [`probe_level`] 2: one part of the title's own private memory
/// (the start of the biggest such title buffer, 4 MiB at most) is opened
/// for a moment, a buffer placed, 64 KiB read by the GPU and compared
/// with what the CPU reads there (the title may be writing it meanwhile:
/// the count of equal bytes is given), and all of it released. While the
/// heap stands (milliseconds) a `VirtualFree` of the title's on those
/// pages would fail.
fn real_part(spans: &[(u64, u64, bool)]) -> Vec<String> {
    let Some(host) = crate::host::host() else {
        return Vec::new();
    };
    let mut known = Vec::new();
    let found = spans
        .iter()
        .filter(|s| !s.2 && s.1 >= 2 * K64 as u64)
        .filter(|s| kind_of(s.0 as usize, s.1 as usize, &mut known) == 0)
        .max_by_key(|s| s.1);
    let Some(&(start, len, _)) = found else {
        return vec!["the title's memory: no title buffer in private, committed memory to try".to_owned()];
    };
    let at = (start as usize).next_multiple_of(K64);
    let bytes = ((start + len) as usize).saturating_sub(at).min(4 << 20) & !(K64 - 1);
    if bytes == 0 || !private_whole(at, bytes) {
        return vec!["the title's memory: the buffer found holds no whole 64 KiB page that is still committed".to_owned()];
    }
    let mut lines = Vec::new();
    let (set, started) = (working_set_mb(), std::time::Instant::now());
    let opened = open(&host.device, From::Part(at, bytes));
    lines.push(format!(
        "the title's memory, {} KiB at {at:#x} (of the title buffer {start:#x}+{len:#x}): {}; in {:.1} ms; working set {set} -> {} MB",
        bytes >> 10,
        hr(&opened),
        started.elapsed().as_secs_f64() * 1000.0,
        working_set_mb()
    ));
    if let Ok(heap) = &opened {
        let placed = place(&host.device, heap, 0, bytes as u64);
        lines.push(format!("  a buffer placed over it: {}", hr(&placed)));
        if let (Ok(buffer), Ok(mut rig)) = (&placed, Rig::new(&host.device)) {
            let mut before = vec![0u8; K64];
            crate::host::copy_mapped(before.as_mut_ptr(), at as *const u8, K64, false);
            let got = rig.fetch(buffer, 0, K64);
            let mut after = vec![0u8; K64];
            crate::host::copy_mapped(after.as_mut_ptr(), at as *const u8, K64, false);
            match got {
                Ok(got) => {
                    let equal = (0..K64).filter(|&i| got[i] == before[i] || got[i] == after[i]).count();
                    let zeros = got.iter().filter(|&&b| b == 0).count();
                    lines.push(format!(
                        "  the GPU read 64 KiB of the title's own bytes: {equal} of {K64} equal to what the CPU read just before or just after ({zeros} of them zero)"
                    ));
                }
                Err(e) => lines.push(format!("  the GPU's read failed: {e}")),
            }
        }
    }
    lines
}

/// Called once a second by the thread that submits, before a submission
/// (`host::sweep`): with [`probe_level`], the probe at the first call, the
/// census (on a thread of its own: it asks Windows about every copy) 30
/// and 150 seconds later.
pub(crate) fn tick() {
    if level() > 0 {
        say();
    }
    if probe_level() == 0 {
        return;
    }
    static STARTED: AtomicU64 = AtomicU64::new(0);
    static DONE: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms().max(1);
    let started = match STARTED.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => {
            let Some(host) = crate::host::host() else {
                return;
            };
            let mb = std::env::var("VICTORY_INPLACE_PROBE_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64usize);
            let took = std::time::Instant::now();
            let probe = probe(&host.device, &|| host.video_memory(), mb.min(1024));
            for line in &probe.lines {
                tracing::info!("in place probe: {line}");
            }
            tracing::info!("in place probe: took {:.0} ms", took.elapsed().as_secs_f64() * 1000.0);
            now
        }
        Err(started) => started,
    };
    let due = match DONE.load(Ordering::Relaxed) {
        0 => now >= started + 30_000,
        1 => now >= started + 150_000,
        _ => false,
    };
    if due {
        let which = DONE.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            let spans = crate::shadow::spans();
            for line in census_of(&spans) {
                tracing::info!("in place {line}");
            }
            if which == 0 && probe_level() >= 2 {
                for line in real_part(&spans) {
                    tracing::info!("in place probe: {line}");
                }
            }
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn page_aliases_preserve_vec_order_duplicates_and_removal() {
        assert!(std::mem::size_of::<PageAliases>() <= std::mem::size_of::<Vec<usize>>());
        let mut aliases = PageAliases::One(0);
        let mut old = vec![0];
        for at in [7, 0, 19, 7, 31] {
            aliases.push(at);
            old.push(at);
            assert_eq!(aliases.as_slice(), old);
        }
        for at in [100, 7, 0, 19] {
            old.retain(|&shown| shown != at);
            assert_eq!(aliases.remove(at), old.len());
            assert_eq!(aliases.as_slice(), old);
        }
        assert!(matches!(aliases, PageAliases::One(31)));
        assert_eq!(aliases.remove(31), 0);
    }

    #[test]
    fn readback_spans_preserve_packed_order_across_a_split() {
        let ranges = [(80, 3), (7, 0), (20, 8), (1, 2)];
        assert_eq!(fetch_spans(&ranges, 0, 6).collect::<Vec<_>>(), vec![(0, 80, 0, 3), (2, 20, 3, 3)]);
        assert_eq!(fetch_spans(&ranges, 6, 7).collect::<Vec<_>>(), vec![(2, 23, 0, 5), (3, 1, 5, 2)]);
    }

    #[test]
    fn mapped_snapshot_slices_match_owned_payload_at_every_boundary() {
        let bytes: Vec<u8> = (0..97).map(|i| (i * 31) as u8).collect();
        for split in 0..=bytes.len() {
            let (a, b) = bytes.split_at(split);
            for from in 0..=bytes.len() {
                for to in from..=bytes.len() {
                    let [first, second] = packed_slices([a, b], from, to - from);
                    assert_eq!(first.len() + second.len(), to - from);
                    assert!(first.iter().chain(second).copied().eq(bytes[from..to].iter().copied()));
                }
            }
        }
    }

    #[test]
    fn hardware_fetch_many_recovers_pre_submit_oom_with_completed_readback() {
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1};
        let Some(adapter) = crate::host::test_adapter() else { return };
        let Ok(dxgi) = adapter.cast::<IDXGIAdapter1>() else { return };
        // SAFETY: plain adapter queries and device creation.
        let Some(device) = (unsafe {
            let Ok(desc) = dxgi.GetDesc1() else { return };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                return;
            }
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                return;
            }
            device
        }) else { return };
        let mut rig = Rig::new(&device).unwrap();
        let mut writer = Rig::new(&device).unwrap();
        let bytes: Vec<u8> = (0..6 * K64).map(|i| (i * 31 + i / 251) as u8).collect();
        let source = writer.committed(D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_STATE_COMMON).unwrap();
        writer.store(&source, 0, &bytes).unwrap();
        let prime = [(0, 2 * K64)];
        assert_eq!(rig.fetch_many(&source, &prime, None).unwrap(), vec![bytes[..2 * K64].to_vec()]);
        assert_eq!(rig.readback.as_ref().map(|(_, cap)| *cap), Some(2 * K64));
        assert_eq!(rig.fetch_many_with(&source, &prime, None, |_, _| panic!("completed buffer must be reused")).unwrap(), vec![bytes[..2 * K64].to_vec()]);

        // A successful normal fetch above the cache cap keeps the completed
        // small allocation, without retaining the new large buffer.
        let cached = rig.readback.as_ref().unwrap().0.as_raw();
        let large = [(0, bytes.len()); 3];
        let mut attempts = 0;
        assert_eq!(rig.fetch_many_with(&source, &large, None, |rig, size| {
            attempts += 1;
            assert_eq!(size, 3 * bytes.len());
            rig.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)
        }).unwrap(), vec![bytes.clone(); 3]);
        assert_eq!(attempts, 1);
        assert_eq!(rig.readback.as_ref().unwrap().0.as_raw(), cached);
        assert_eq!(rig.readback.as_ref().unwrap().1, 2 * K64);

        // A later GPU copy from another queue is the authoritative source.
        // The ranges cross the cached/new buffer boundary and are neither
        // sorted nor disjoint; each output must keep its original ordering.
        let changed: Vec<u8> = bytes.iter().map(|b| b ^ 0xa5).collect();
        let upload = writer.committed(D3D12_HEAP_TYPE_UPLOAD, changed.len() as u64, D3D12_RESOURCE_STATE_GENERIC_READ).unwrap();
        let gate: ID3D12Fence;
        // SAFETY: our completed writer's allocator, live source/upload and
        // a gate released by the scoped thread before the objects are dropped.
        unsafe {
            let mut data = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut data)).unwrap();
            std::ptr::copy_nonoverlapping(changed.as_ptr(), data.cast::<u8>(), changed.len());
            upload.Unmap(0, None);
            gate = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            writer.allocator.Reset().unwrap();
            writer.list.Reset(&writer.allocator, None).unwrap();
            writer.list.CopyBufferRegion(&source, 0, &upload, 0, changed.len() as u64);
            writer.list.Close().unwrap();
            writer.queue.Wait(&gate, 1).unwrap();
            writer.queue.ExecuteCommandLists(&[Some(writer.list.cast().unwrap())]);
            writer.done += 1;
            writer.queue.Signal(&writer.fence, writer.done).unwrap();
        }
        let ranges = [(3 * K64 as u64, K64 + 7), (17, 0), (19, 2 * K64 + 19), (4, 11)];
        let total: usize = ranges.iter().map(|r| r.1).sum();
        let mut attempts = Vec::new();
        let before = rig.done;
        let got = std::thread::scope(|scope| {
            let release = scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(30));
                // SAFETY: test-owned gate, signalled once by this thread.
                unsafe { gate.Signal(1) }.unwrap();
            });
            let got = rig.fetch_many_with(&source, &ranges, Some((&writer.fence, writer.done)), |rig, size| {
                attempts.push(size);
                if attempts.len() == 1 {
                    return Err(windows::core::Error::from_hresult(E_OUTOFMEMORY));
                }
                rig.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)
            });
            release.join().unwrap();
            got
        });
        // SAFETY: the writer's gate is released and its fence/event are
        // live; keep the source and upload until even a failed test lands it.
        unsafe {
            writer.fence.SetEventOnCompletion(writer.done, writer.event).unwrap();
            assert_eq!(WaitForSingleObject(writer.event, 10_000).0, 0);
        }
        let got = got.unwrap();
        assert_eq!(attempts, vec![total.next_multiple_of(K64), total - 2 * K64]);
        assert_eq!(rig.done, before + 1, "one submission for both readbacks");
        // SAFETY: completed writer and reader fences, plain queries.
        assert!(unsafe { writer.fence.GetCompletedValue() } >= writer.done);
        for ((offset, size), actual) in ranges.into_iter().zip(got) {
            assert_eq!(actual, changed[offset as usize..offset as usize + size]);
        }

        let before = rig.done;
        let invalid = rig.fetch_many_with(&source, &[(u64::MAX, 2)], None, |_, _| panic!("invalid source range allocated"));
        assert_eq!(invalid.unwrap_err().code(), E_INVALIDARG);
        assert_eq!(rig.done, before);
        let mut tries = 0;
        let bad = rig.fetch_many_with(&source, &ranges, None, |_, _| {
            tries += 1;
            Err(windows::core::Error::from_hresult(E_INVALIDARG))
        });
        assert_eq!(bad.unwrap_err().code(), E_INVALIDARG);
        assert_eq!(tries, 1, "non-OOM never retries");
        assert_eq!(rig.done, before);
        // A second OOM must return before even enqueuing an unsignalled
        // dependency. The same rig can then fetch independently.
        // SAFETY: test-owned unsignalled fence.
        let pending: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        let mut tries = 0;
        let failed = rig.fetch_many_with(&source, &ranges, Some((&pending, 1)), |_, _| {
            tries += 1;
            Err(windows::core::Error::from_hresult(E_OUTOFMEMORY))
        });
        assert_eq!(failed.unwrap_err().code(), E_OUTOFMEMORY);
        assert_eq!(tries, 2);
        assert_eq!(rig.done, before);
        let recovered = rig.fetch_many_with(&source, &prime, None, |_, _| panic!("pre-submit failure discarded a completed buffer"));
        // SAFETY: release even a wrongly enqueued wait before assertions.
        unsafe { pending.Signal(1) }.unwrap();
        assert_eq!(recovered.unwrap(), vec![changed[..2 * K64].to_vec()]);

        // The mapped consumer gets the very same exact OOM-split snapshot.
        // A second fetch must not recycle either live mapped part, even if
        // the source is overwritten and the rig's fence advances.
        let before = rig.done;
        let mut attempts = Vec::new();
        let mapped = rig.fetch_many_mapped_with(&source, &ranges, None, |rig, size| {
            attempts.push(size);
            if attempts.len() == 1 {
                return Err(windows::core::Error::from_hresult(E_OUTOFMEMORY));
            }
            rig.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)
        }).unwrap();
        assert_eq!(attempts, vec![total.next_multiple_of(K64), total - 2 * K64]);
        assert_eq!(rig.done, before + 1);
        assert!(rig.readback.is_none(), "live mapping must not enter reuse cache");
        writer.store(&source, 0, &bytes).unwrap();
        let next = rig.fetch_many_mapped(&source, &prime, None).unwrap();
        assert_eq!(next.slices(0, 2 * K64), [&bytes[..2 * K64], &[]]);
        let mut packed = 0;
        for &(offset, size) in &ranges {
            let [a, b] = mapped.slices(packed, size);
            assert!(a.iter().chain(b).copied().eq(changed[offset as usize..offset as usize + size].iter().copied()));
            packed += size;
        }
        rig.recycle_fetch(next.recycle().unwrap());
        let cached = rig.readback.as_ref().unwrap().0.as_raw();
        rig.recycle_fetch(mapped.recycle().unwrap());
        assert_eq!(rig.readback.as_ref().unwrap().0.as_raw(), cached, "at most one idle readback");
        assert_eq!(rig.readback.as_ref().unwrap().1, 2 * K64);
        let before = rig.done;
        let invalid = rig.fetch_many_mapped_with(&source, &[(u64::MAX, 2)], None, |_, _| panic!("invalid mapped range allocated"));
        assert_eq!(invalid.err().unwrap().code(), E_INVALIDARG);
        let empty = rig.fetch_many_mapped_with(&source, &[(0, 0)], None, |_, _| panic!("empty mapped range allocated")).unwrap();
        assert_eq!(empty.slices(0, 0), [&[][..], &[][..]]);
        assert!(empty.recycle().is_none());
        let mut tries = 0;
        let failure = rig.fetch_many_mapped_with(&source, &ranges, None, |_, _| {
            tries += 1;
            Err(windows::core::Error::from_hresult(E_OUTOFMEMORY))
        });
        assert_eq!(failure.err().unwrap().code(), E_OUTOFMEMORY);
        assert_eq!(tries, 2);
        assert_eq!(rig.done, before);
        assert_eq!(rig.readback.as_ref().unwrap().0.as_raw(), cached);
    }

    /// Views as the runtime tells them: a range inside one view, or over
    /// views that continue each other in one section, is one run; over
    /// views from elsewhere it is scattered; over a gap it has holes.
    #[test]
    fn the_views_say_how_much_of_a_range_is_there() {
        const K64: usize = 64 << 10;
        // Addresses nothing has: only the record is asked.
        let at = 0x7ff1_0000_0000_usize;
        for (block, blocks) in [(0, 1), (1, 1), (4, 2)] {
            super::title_memory_view(at + block * K64, blocks * K64, 7, 0);
        }
        let shown = |from: usize, len: usize| super::shown_bytes(at + from, len);
        assert_eq!(shown(0, 8 * K64), Some(4 * K64 as u64));
        assert_eq!(shown(100, K64), Some(K64 as u64));
        assert_eq!(shown(K64 + 100, 2 * K64), Some(K64 as u64 - 100));
        assert_eq!(shown(5 * K64 + 1, 10), Some(10));
        assert_eq!(shown(2 * K64, 2 * K64), None);
        assert_eq!(shown(6 * K64, 2 * K64), None);
        // The same as runs: views that touch are one, cut to the range.
        let runs = |from: usize, len: usize| super::shown_runs(at + from, len);
        assert_eq!(runs(0, 8 * K64), vec![(at, 2 * K64), (at + 4 * K64, 2 * K64)]);
        assert_eq!(runs(100, K64), vec![(at + 100, K64)]);
        assert_eq!(runs(5 * K64 + 1, 10), vec![(at + 5 * K64 + 1, 10)]);
        assert_eq!(runs(2 * K64, 2 * K64), vec![]);
        super::views_gone(at + K64, K64);
        assert_eq!(shown(0, 2 * K64), Some(K64 as u64));
        assert_eq!(runs(0, 2 * K64), vec![(at, K64)]);
        super::views_gone(at, 8 * K64);
        assert_eq!(shown(0, 8 * K64), None);
    }

    #[test]
    fn views_say_what_one_placed_buffer_could_show() {
        let mut views = BTreeMap::new();
        let at = 0x7_0000_0000usize;
        views.insert(at, (4 * K64, 9, 16 * K64 as u64));
        // Continues the first in the section.
        views.insert(at + 4 * K64, (2 * K64, 9, 20 * K64 as u64));
        // Follows in address, from elsewhere in the section.
        views.insert(at + 6 * K64, (K64, 9, 3 * K64 as u64));
        // After a gap of one page.
        views.insert(at + 8 * K64, (K64, 9, 4 * K64 as u64));
        assert_eq!(cover_in(&views, at + K64, 2 * K64), Cover::Run(9, 17 * K64 as u64));
        assert_eq!(cover_in(&views, at + K64, 5 * K64), Cover::Run(9, 17 * K64 as u64));
        assert_eq!(cover_in(&views, at, 7 * K64), Cover::Scattered);
        assert_eq!(cover_in(&views, at + 6 * K64, 3 * K64), Cover::Holes);
        assert_eq!(cover_in(&views, at + 7 * K64, K64), Cover::None);
        assert_eq!(cover_in(&views, at - K64, 2 * K64), Cover::None);
    }

    /// The stretch around a run: views on both sides that follow in memory
    /// and in the section, up to a view from elsewhere or a gap.
    #[test]
    fn a_stretch_is_the_views_around_a_run_that_follow_in_the_section() {
        let mut views = BTreeMap::new();
        let at = 0x7_2000_0000usize;
        // From elsewhere in the section, just below.
        views.insert(at - K64, (K64, 9, 40 * K64 as u64));
        for (k, n) in [(0usize, 2usize), (2, 3), (5, 1)] {
            views.insert(at + k * K64, (n * K64, 9, ((10 + k) * K64) as u64));
        }
        // Next in memory, of another section; then a gap.
        views.insert(at + 6 * K64, (K64, 8, 16 * K64 as u64));
        views.insert(at + 8 * K64, (K64, 9, 18 * K64 as u64));
        let whole = Some((at, 6 * K64, 9, 10 * K64 as u64));
        assert_eq!(stretch_in(&views, at + 3 * K64 + 5, 10), whole);
        assert_eq!(stretch_in(&views, at, 6 * K64), whole);
        assert_eq!(stretch_in(&views, at + 5 * K64, 2 * K64), None, "into the other section");
        assert_eq!(stretch_in(&views, at + 6 * K64, K64), Some((at + 6 * K64, K64, 8, 16 * K64 as u64)));
        assert_eq!(stretch_in(&views, at + 7 * K64, K64), None, "the gap");
    }

    #[test]
    fn pool_section_observation_is_separate_and_handle_reuse_is_clean() {
        let section = 0x7ff1_0042_1234usize;
        let at = 0x7ff2_0040_0000usize;
        let observe = || observe_cover_in(&views(), at + 4096, 4096);
        let _ = title_memory_pool_section(section, K64 as u64, false);
        {
            let mut v = views_mut();
            assert!(!v.sections.contains_key(&section));
            assert!(!v.whole.contains_key(&section));
            v.views.insert(at, (K64, section, 0));
            v.pages.insert((section, 0), PageAliases::One(at));
            assert!(matches!(try_observe_cover(at, 4096), Err(CoverReadError::Contended)));
        }
        assert_eq!(observe(), (Cover::Run(section, 4096), SectionCreation::PoolReserve, Some(1)));
        {
            let mut v = views_mut();
            v.views.remove(&at);
            v.pages.remove(&(section, 0));
        }
        title_memory_section_gone(section);
        assert!(!views().pool_sections.contains_key(&section));
        let _ = title_memory_pool_section(section, K64 as u64, true);
        assert_eq!(section_creation(&views(), section, 0, 4096), SectionCreation::PoolCommit);
        assert_eq!(section_creation(&views(), section, K64 as u64, 1), SectionCreation::Unknown);
        title_memory_section_gone(section);
        title_memory_section(section, K64 as u64, false);
        assert_eq!(section_creation(&views(), section, 0, 4096), SectionCreation::RegularReserve);
        title_memory_section_gone(section);
        assert_eq!(section_creation(&views(), section, 0, 4096), SectionCreation::Unknown);
    }

    /// What the runtime forgets when memory is mapped anew.
    #[test]
    fn remapped_memory_forgets_its_views() {
        let at = 0x7_4000_0000usize;
        title_memory_view(at, 4 * K64, 77, 0);
        title_memory_view(at + 4 * K64, K64, 77, 4 * K64 as u64);
        assert_eq!(cover(at, 5 * K64), Cover::Run(77, 0));
        // One page inside the first view goes: the whole view is forgotten
        // (the runtime maps and tells again what stays of it).
        views_gone(at + K64, K64);
        assert_eq!(cover(at, K64), Cover::None);
        assert_eq!(cover(at + 4 * K64, K64), Cover::Run(77, 4 * K64 as u64));
        views_gone(at + 4 * K64, K64);
        assert_eq!(cover(at + 4 * K64, K64), Cover::None);
    }

    /// Only private memory committed whole, read-write, is taken for a part.
    #[test]
    fn only_private_memory_committed_whole_is_a_part() {
        // SAFETY: an allocation of the test's own.
        unsafe {
            let base = mem::VirtualAlloc(std::ptr::null(), 8 * K64, mem::MEM_RESERVE, mem::PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            assert!(!private_whole(base as usize, K64), "reserved only");
            mem::VirtualAlloc(base.cast(), 4 * K64, mem::MEM_COMMIT, mem::PAGE_READWRITE);
            assert!(private_whole(base as usize, 4 * K64));
            assert!(private_whole(base as usize + K64, 2 * K64));
            assert!(!private_whole(base as usize, 5 * K64), "reaches into the reserved half");
            let mut old = 0;
            mem::VirtualProtect(base.cast(), K64, mem::PAGE_READONLY, &mut old);
            assert!(!private_whole(base as usize, 2 * K64), "a guarded page");
            mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE);
        }
    }

    pub(crate) fn warp() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::*;
        // SAFETY: plain DXGI queries and device creation on the software
        // adapter; a card is never opened.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().ok()?;
            let desc = adapter.cast::<IDXGIAdapter1>().ok()?.GetDesc1().ok()?;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                return None;
            }
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
            device
        }
    }

    /// The probe, whole, on the software adapter: the same calls the card
    /// gets. The runtime's and the kernel's rules hold there; the card's
    /// driver is what a run with `VICTORY_INPLACE_PROBE=1` adds.
    #[test]
    fn warp_probe_opens_title_like_memory_and_the_gpu_sees_its_bytes() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = warp() else { return };
        if device.cast::<ID3D12Device13>().is_err() {
            eprintln!("no ID3D12Device13 here: parts of an allocation cannot be opened");
            return;
        }
        let probe = probe(&device, &|| None, 4);
        for line in &probe.lines {
            eprintln!("in place probe: {line}");
        }
        assert!(probe.part_reads, "the GPU reads private memory in place");
        assert!(probe.part_writes, "GPU writes land in private memory");
        assert!(probe.section_reads && probe.section_writes, "a committed section in place");
        assert!(probe.section_outlives_views, "the section's heap does not depend on views");
        assert!(probe.reserved_section_refused, "a reserved section is refused");
    }

    /// Stage 1's own call on the software adapter: a title buffer that
    /// begins and ends off the 64 KiB lines is placed over its pages, the
    /// GPU reads the buffer's bytes at the offset the views use, and its
    /// write lands at the title's address. Memory that is not committed
    /// whole is turned down without asking the host.
    #[test]
    fn warp_a_title_buffer_in_place_shows_its_bytes_at_its_offset() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = warp() else { return };
        if device.cast::<ID3D12Device13>().is_err() {
            return;
        }
        // SAFETY: an allocation of the test's own.
        unsafe {
            let base = mem::VirtualAlloc(std::ptr::null(), 8 * K64, mem::MEM_RESERVE | mem::MEM_COMMIT | MEM_WRITE_WATCH, mem::PAGE_READWRITE).cast::<u8>();
            let (start, len) = (base as u64 + K64 as u64 + 0x1230, 2 * K64 as u64 + 5);
            let placed = place_part(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x1230);
            assert_eq!(placed.gpu, placed.buffer.GetGPUVirtualAddress() + 0x1230);
            assert_eq!(placed.buffer.GetDesc().Width, 3 * K64 as u64, "the pages that hold the buffer");
            let mut rig = Rig::new(&device).unwrap();
            fill(start as *mut u8, len as usize, 7);
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(same(start as *const u8, &got), "the GPU reads the title buffer's bytes");
            rig.store(&placed.buffer, placed.bias + 16, &[0xa5; 64]).unwrap();
            assert!(same((start + 16) as *const u8, &[0xa5; 64]), "the GPU's write is at the title's address");
            drop(placed);
            // Half of it decommitted: turned down, the host not asked.
            // The heap lets go of the pages a moment after its last
            // reference, if the adapter is busy with other tests' work.
            let gone = (0..500).any(|_| {
                let done = mem::VirtualFree(base.add(2 * K64).cast(), K64, mem::MEM_DECOMMIT) != 0;
                if !done {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                done
            });
            assert!(gone, "the heap keeps the pages");
            assert!(matches!(place_part(&device, start, len), Err(None)));
            mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE);
        }
    }

    /// The census names each kind of memory.
    #[test]
    fn census_tells_private_memory_from_views() {
        // SAFETY: an allocation of the test's own.
        unsafe {
            let base = mem::VirtualAlloc(std::ptr::null(), 8 * K64, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) as u64;
            let view = 0x7_8000_0000u64;
            title_memory_view(view as usize, 2 * K64, 5, 0);
            title_memory_view(view as usize + 2 * K64, K64, 5, 9 * K64 as u64);
            let lines = census_of(&[(base, 2 * K64 as u64, false), (base + 4 * K64 as u64, K64 as u64, true), (view, K64 as u64, true), (view, 3 * K64 as u64, false)]);
            let text = lines.join("\n");
            assert!(text.contains("census, title buffers: 2 of"), "{text}");
            assert!(text.contains("census,   private, committed whole (a part can be opened): 1 of"), "{text}");
            assert!(text.contains("census,   view memory, scattered pages: 1 of"), "{text}");
            assert!(text.contains("census,   view memory, one run of a section (one placed buffer): 1 of"), "{text}");
            views_gone(view as usize, 3 * K64);
            mem::VirtualFree(base as *mut c_void, 0, mem::MEM_RELEASE);
        }
    }

    #[test]
    fn default_inplace_cap_scales_with_host_ram() {
        assert_eq!(default_most_mb(true), 1024);
        assert_eq!(default_most_mb(false), 4096);
    }
}
