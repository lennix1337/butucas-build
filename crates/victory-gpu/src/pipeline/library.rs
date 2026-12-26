//! Compiled host pipelines kept on disk, and the title pipelines worth
//! starting early (decision 0007, "Pipeline cache").
//!
//! 1. Every host pipeline goes into the host's pipeline library, named by
//!    a hash of all that its host description holds (the translated
//!    shaders' code, which changes when a translation does, our root
//!    signature, the graphics state). The library is saved under the cache
//!    folder; the host refuses a library of another adapter or driver, and
//!    an entry whose description differs, so neither is ever used.
//! 2. The title pipelines a run drew or dispatched with are listed by a key
//!    known when the title creates them (their shader containers and
//!    graphics state); the next run hands those to the workers at
//!    creation, during loading.
//!
//! Library calls overlap: the host documents the library as safe to use
//! from several threads ("The pipeline library is thread-safe to use, and
//! will internally synchronize as necessary", `CreatePipelineLibrary`,
//! Thread Safety), with one exception kept here: two loads of the same
//! pipeline are made one after the other ([`same_name`]). Under one lock of
//! ours for every call, the eight workers made pipelines one at a time:
//! 87 to 96 of 110 looks at each worker found it waiting for that lock
//! (run 49), and an earlier run's 2,300 pipelines, all in the library, were
//! still being loaded 46 s into the opening cutscene.
//! `VICTORY_LIBRARY_LOCK=1`: one call at a time, as before (diagnostic;
//! unlike the default it can block a pipeline worker during serialization).
//!
//! The library's file is mapped, not read into memory ([`Blob`]): the host
//! keeps pointing into the bytes it was made from for as long as it lives,
//! and read into a buffer they were 1,352 MB of the process's own memory
//! for the whole run (run 60), all of it in physical memory. Mapped, the
//! pages are the file's: only those the host reads are in memory, and the
//! system can drop them without writing them anywhere.
//! `VICTORY_LIBRARY_MAP=0`: read into buffers, as before.
//!
//! There are several files ([`Segment`]): `host-pipelines.bin` and
//! `host-pipelines-<n>.bin`. A load looks in each; a run stores into one that
//! is its own. A file is never written again once its sealed snapshot
//! has been persisted; a failed write is retried first. One file for all was written
//! whole at each save (at most every 20 s, if one pipeline was added): 3.4 GB
//! at 1 GB/s from a worker thread, with every other worker's store waiting,
//! onto the disk the title streams from, whose reads then took up to 1.8 s
//! (mf3-1130-1618: 6.7 GB written by two saves; frames of 1.3 to 8.7 s).
//!
//! A mapped file's handle stays open for as long as the mapping lives
//! ([`holds`]): were the file replaced with the handle closed, Windows would
//! give up the old file's contents: every page of the mapping that is not in
//! memory at that moment, or leaves memory later (the trim below, or Windows
//! taking pages back), reads as zeros from then on. The host's library reads
//! such pages as stored pipelines; the driver, handed a pipeline of zeros,
//! removes the device with DXGI_ERROR_DRIVER_INTERNAL_ERROR (runs 72, 73 and
//! 82). `VICTORY_LIBRARY_HANDLE=0`: closed, as before.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{HSTRING, Interface, PCWSTR};

mod persistence;
pub(super) mod critical_waits;
#[cfg(test)]
pub(super) mod memory_probe;

static DIR: OnceLock<PathBuf> = OnceLock::new();
// One writer per cache directory across game and preload processes. The
// handle, not the existence of the file, is the lease; Windows releases it
// on exit/crash. Never unlink it (another process might have opened it).
static WRITER: OnceLock<Option<std::fs::File>> = OnceLock::new();

fn take_writer(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new().read(true).write(true).create(true)
        .truncate(false).share_mode(0).open(dir.join(".host-pipeline-writer.lock"))
}

pub(super) fn writer_held() -> bool {
    let Some(dir) = DIR.get() else { return false };
    WRITER.get_or_init(|| match take_writer(dir) {
        Ok(file) => Some(file),
        Err(e) => {
            tracing::info!(error = %e, "pipeline cache writer unavailable; using immutable segments only");
            None
        }
    }).is_some()
}

/// Preload reserves the directory before inspecting or publishing readiness.
/// Runtime can still load and compile PSOs when it cannot obtain the lease.
pub(super) fn reserve_writer(dir: PathBuf) -> bool {
    use_pipeline_cache(dir.clone());
    DIR.get() == Some(&dir) && writer_held()
}

/// Keeps the pipeline library and the early list in `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder the library is kept in.
pub(super) fn folder() -> Option<PathBuf> {
    DIR.get().cloned()
}

/// Host pipelines created, loaded from the library, and title pipelines
/// started at creation, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

/// What the calls of [`pipeline`] cost, for the "saved" line: for loads from
/// the library, makes after a load that missed, and makes that bypassed the
/// library (static samplers, or no library), each the count, the sum and the
/// longest in microseconds. Written by the workers, read by the save.
static CALL_TIMES: [[AtomicU64; 3]; 3] = [const { [const { AtomicU64::new(0) }; 3] }; 3];
const LOAD_CALL: usize = 0;
const MISS_CALL: usize = 1;
const BYPASS_CALL: usize = 2;

/// Counts one call of `kind` that took `since` until now.
fn timed(kind: usize, since: std::time::Instant) {
    let us = since.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    add_timing(&CALL_TIMES[kind], us);
}

fn add_timing([count, sum, longest]: &[AtomicU64; 3], us: u64) {
    count.fetch_add(1, Ordering::Relaxed);
    sum.fetch_add(us, Ordering::Relaxed);
    longest.fetch_max(us, Ordering::Relaxed);
}

/// The calls of `kind` as "count/sum ms/longest ms".
fn call_times(kind: usize) -> String {
    format_timings(&CALL_TIMES[kind])
}

fn format_timings([count, sum, longest]: &[AtomicU64; 3]) -> String {
    format!(
        "{}/{:.0}/{:.0}",
        count.load(Ordering::Relaxed),
        sum.load(Ordering::Relaxed) as f64 / 1e3,
        longest.load(Ordering::Relaxed) as f64 / 1e3
    )
}
pub(crate) static EARLY: AtomicU64 = AtomicU64::new(0);
/// For the memory lines: the bytes of the library's files, mapped while the
/// library lives, and the bytes the last save wrote.
pub(crate) static BLOB: AtomicU64 = AtomicU64::new(0);
pub(crate) static SAVED: AtomicU64 = AtomicU64::new(0);

/// Whether the library's files are mapped ([`Blob`]). On by default;
/// `VICTORY_LIBRARY_MAP=0` uses buffers, as before.
fn mapped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_MAP").is_none_or(|v| v != "0"))
}

/// Whether the mapped library file's handle is kept open while it is
/// mapped (see the module's notes: without it a save in the same run turns
/// the mapping's pages into zeros as they leave memory). On by default;
/// `VICTORY_LIBRARY_HANDLE=0` closes it after mapping, as before.
fn holds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_HANDLE").is_none_or(|v| v != "0"))
}

/// A whole file mapped into memory to be read. Unmapped when dropped.
pub(crate) struct Mapped {
    at: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
    /// The file, for a mapping made by [`Mapped::open`] ([`holds`]): open
    /// until after the view is unmapped, so that the file a rename took
    /// the name from keeps its contents for the view.
    _file: Option<std::fs::File>,
}

// SAFETY: a view of a file, only read, until it is dropped.
unsafe impl Send for Mapped {}
// SAFETY: as above.
unsafe impl Sync for Mapped {}

impl Mapped {
    /// Maps `file` (`len` bytes, not zero).
    fn map(file: &std::fs::File, len: usize) -> Option<Mapped> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY};
        if len == 0 {
            return None;
        }
        // SAFETY: a file we hold open; the view keeps the file's pages
        // after the mapping object and the file are closed.
        let at = unsafe {
            let mapping = CreateFileMappingW(file.as_raw_handle(), std::ptr::null(), PAGE_READONLY, 0, 0, std::ptr::null());
            if mapping.is_null() {
                return None;
            }
            let at = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            CloseHandle(mapping);
            at
        };
        (!at.Value.is_null()).then_some(Mapped { at, len, _file: None })
    }

    /// The file at `path`, mapped for reading; `None` if it is not there,
    /// is empty or cannot be mapped.
    pub(super) fn open(path: &std::path::Path) -> Option<Mapped> {
        Mapped::open_holding(path, holds())
    }

    /// Deny writes for the entire mapping lifetime. A replacement by rename
    /// is permitted, but cannot change the file this view refers to.
    pub(crate) fn open_immutable(path: &std::path::Path) -> Option<Mapped> {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_DELETE: u32 = 1 | 4;
        let file = std::fs::OpenOptions::new().read(true).share_mode(SHARE_READ_DELETE).open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        let mut mapped = Mapped::map(&file, len)?;
        mapped._file = Some(file);
        Some(mapped)
    }

    /// As [`Mapped::open`]; `hold` says whether the file stays open with
    /// the mapping.
    fn open_holding(path: &std::path::Path, hold: bool) -> Option<Mapped> {
        // Opened as the standard library opens a file to read: others may
        // read, write, rename and delete it meanwhile.
        let file = std::fs::File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        let mut mapped = Mapped::map(&file, len)?;
        if hold {
            mapped._file = Some(file);
        }
        Some(mapped)
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: the view holds `len` readable bytes until dropped.
        unsafe { std::slice::from_raw_parts(self.at.Value.cast(), self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: our view.
        unsafe { windows_sys::Win32::System::Memory::UnmapViewOfFile(self.at) };
    }
}

/// The bytes a library is made from: the host reads them for as long as
/// the library lives, so they are kept beside it.
enum Blob {
    /// No file (an empty library).
    None,
    /// The file read into memory (`VICTORY_LIBRARY_MAP=0`, tests, the file
    /// saves write, or one that could not be mapped).
    Held(Vec<u8>),
    /// The file itself, mapped.
    Mapped(Mapped),
}

impl Blob {
    /// The library file at `path`, mapped unless it is to be written (`written`).
    /// With writable mapping the old file is pinned and denies in-place
    /// writes; persistence only replaces its name by renaming a new file.
    fn of(path: &std::path::Path, written: bool) -> Blob {
        // The small writable segment is mapped too, deny-write and share-delete, in place of a private heap copy
        // (up to half a segment, 54 MB measured in the world): clean file pages are reclaimable, heap bytes are not.
        // A save renames a new file over the name and the old view keeps the old file. On by default;
        // `VICTORY_LIBRARY_MAP_WRITABLE=0` reads it into a buffer as before.
        let writable_map = holds() && crate::toggled!("VICTORY_LIBRARY_MAP_WRITABLE");
        Self::of_with_policy(path, written, mapped(), writable_map)
    }

    fn of_with_policy(path: &std::path::Path, written: bool, map: bool, writable_map: bool) -> Blob {
        if map {
            let file = if written {
                if writable_map { Mapped::open_immutable(path) } else { None }
            } else {
                Mapped::open(path)
            };
            if let Some(file) = file {
                return Blob::Mapped(file);
            }
        }
        match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => Blob::Held(bytes),
            _ => Blob::None,
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Blob::None => &[],
            Blob::Held(bytes) => bytes,
            Blob::Mapped(file) => file.bytes(),
        }
    }
}

/// The largest mapped library file's view (address, bytes; 0: not mapped), for
/// the device removal report; the trim walks all mapped segments instead.
static VIEW: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
static LOADED_AT: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicBool = AtomicBool::new(false);
/// At most one trim worker, even if a new load rearms the trim meanwhile.
static TRIMMING: AtomicBool = AtomicBool::new(false);
/// Loads share this gate; trimming takes it alone for just one piece, never
/// waiting for a load to finish. The gate does not serialise the loaders.
static TRIM_LOAD: RwLock<()> = RwLock::new(());
/// Bytes of mapped views offered for trimming, not measured resident bytes.
pub(crate) static TRIMMED_BYTES: AtomicU64 = AtomicU64::new(0);
/// When the view's pages were last let go (`crate::host::now_ms`): for [`removal_note`].
static TRIMMED_AT: AtomicU64 = AtomicU64::new(0);

/// The library calls running now: thread, what (load, make, store,
/// serialise), the pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Whether the pipeline this thread makes has static samplers
    /// ([`with_static_samplers`]).
    static STATIC_SAMPLERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SAMPLER_INVENTORY: std::cell::Cell<Option<[u8; 32]>> = const { std::cell::Cell::new(None) };
}

/// The pipelines this thread makes while the guard lives have static
/// samplers (`samplers`): they are made, never loaded from or stored in the
/// library, unless all samplers were primed from the external startup
/// inventory, or the legacy `VICTORY_LIBRARY_STATIC_SAMPLERS=1` override
/// is used with priming disabled. With
/// `VICTORY_PIPELINE_SAMPLER_TABLE=1` (`host::sampler_table`) a stage's
/// samplers are a table in the sampler heap and only the stages that cannot
/// have one (no room, an integer border colour) come here.
///
/// Why: the card's driver (NVIDIA, 4070 SUPER) keeps static samplers in a
/// table of its own and puts their places in that table into the compiled
/// pipeline. A pipeline loaded from the library in another process keeps the
/// places of the process that stored it; where that process made other
/// static samplers first, they are other samplers. Measured
/// (`examples/lut3d_probe.rs`): a pipeline whose root signature has a point,
/// a linear and a trilinear sampler, stored, then loaded in a process that
/// made ten other static samplers before its own, sampled a 3D table
/// through the linear one unfiltered (every result a table entry); made in
/// that process instead, filtered. In the title, the colour-grading composite loaded so
/// read its colour-grading tables unfiltered: posterized light in steps of
/// 0.44 stops with green and magenta fringes (2026-11-26 runs; made in the
/// run, the image was smooth). Every loaded pipeline with static samplers
/// may read through another one's: other filters, address modes, levels
/// and comparisons.
/// shortcut: they are compiled every run (the driver's own cache on disk
/// makes that quick); a fixed order of static samplers made before any
/// pipeline would let the library keep them again.
pub(crate) fn with_static_samplers(samplers: bool, priming: bool, inventory: Option<[u8; 32]>) -> StaticSamplers {
    let tag = inventory.filter(|_| samplers && priming);
    let bypass = samplers && if priming { tag.is_none() } else { !static_samplers_kept() };
    StaticSamplers(STATIC_SAMPLERS.replace(bypass), SAMPLER_INVENTORY.replace(tag))
}

/// While it lives, the pipelines this thread makes skip the library if they
/// have static samplers ([`with_static_samplers`]); the setting before it
/// comes back when it is dropped.
pub(crate) struct StaticSamplers(bool, Option<[u8; 32]>);

impl Drop for StaticSamplers {
    fn drop(&mut self) {
        STATIC_SAMPLERS.set(self.0);
        SAMPLER_INVENTORY.set(self.1);
    }
}

/// `VICTORY_LIBRARY_STATIC_SAMPLERS=1`: pipelines with static samplers are
/// loaded from and stored in the library too, as before.
fn static_samplers_kept() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_LIBRARY_STATIC_SAMPLERS").is_some_and(|v| v == "1")
    })
}

/// Names the pipeline this thread makes next.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// A library call of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the library calls
/// running at that moment, whether this run replaced the mapped file and
/// let its pages go, and how many pages of the mapping read as zeros now.
/// A library holds no page of zeros (the 259 MB one of run 83 has no run of
/// 2,048 zero bytes): each such page is one whose contents were lost (see
/// the module's notes), and a pipeline stored there is what the driver was
/// handed.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipeline library: ");
    {
        let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if calls.is_empty() {
            text.push_str("no call running");
        }
        for (i, (thread, what, name, since)) in calls.iter().enumerate() {
            let _ = write!(
                text,
                "{}{what} of {name} running for {:.1} ms on thread {thread}",
                if i == 0 { "" } else { ", " },
                now.saturating_sub(*since) as f64 / 1000.0
            );
        }
    }
    let (at, len) = (VIEW[0].load(Ordering::Relaxed), VIEW[1].load(Ordering::Relaxed));
    if at == 0 {
        text.push_str("; its file is not mapped");
        return text;
    }
    let ago = |ms: u64| crate::host::now_ms().saturating_sub(ms) as f64 / 1000.0;
    let _ = write!(
        text,
        "; its file is mapped ({len} bytes), the handle {}",
        if holds() { "kept open" } else { "closed (VICTORY_LIBRARY_HANDLE=0)" }
    );
    if TRIMMED_BYTES.load(Ordering::Relaxed) > 0 {
        let _ = write!(text, "; its pages were last let go {:.1} s ago", ago(TRIMMED_AT.load(Ordering::Relaxed)));
    }
    // Within two seconds: pages not in memory come from the disk.
    let started = std::time::Instant::now();
    // SAFETY: the view lives as long as the library, which is never dropped.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
    let (mut zero, mut looked, mut first) = (0u64, 0u64, None);
    for (n, page) in bytes.chunks(4096).enumerate() {
        if n % 4096 == 0 && started.elapsed() > std::time::Duration::from_secs(2) {
            break;
        }
        looked += 1;
        if page.iter().all(|&b| b == 0) {
            zero += 1;
            if first.is_none() {
                first = Some(n);
            }
        }
    }
    let _ = write!(text, "; {zero} of the {looked} pages looked at read as zeros now");
    if let Some(first) = first {
        let _ = write!(text, " (the first is page {first}): the library's contents were lost there");
    }
    text
}

/// Lets the mapped library file's pages go from the process's memory once
/// no pipeline has been loaded for ten seconds and the PC has under 3 GiB
/// free. (With 8 GiB free the list threads, the submitting thread and the one
/// that resets lists waited 3.2 s for pages of the disk as 1.8 GB were let go
/// for nothing, mf5-1130-1636: the driver still reads a pipeline's bytes there
/// when lists set it.) The host reads nearly the
/// whole file while the early pipelines load (run 65: all 1,490 MB of it
/// were in the process's memory a minute in, and 1,300 MB still at the
/// end, on a PC with 2 GB free); after that it reads the file again only
/// when a new pipeline loads. Pages let go stay in Windows' file cache
/// while nothing else wants the memory, and come back on the next read.
/// Called once a second by the sweep; does its work on a thread of its own
/// (hundreds of thousands of pages), once after each burst of loads.
/// `VICTORY_LIBRARY_TRIM=0`: the pages stay until Windows takes them.
/// `VICTORY_LIBRARY_TRIM_ALL=1`: also offer the smaller mapped segments.
/// This is a working-set experiment, not a private-commit reduction.
pub(crate) fn trim() {
    super::host::pso_cache::report();
    static ON: OnceLock<bool> = OnceLock::new();
    // Do not initialise the library (or wait for its opening) on the sweep.
    let Some(Some(library)) = LIBRARY.get() else { return };
    if !holds()
        || TRIMMING.load(Ordering::Acquire)
        || TRIMMED.load(Ordering::Relaxed)
        || !*ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_TRIM").is_none_or(|v| v != "0"))
    {
        return;
    }
    let free = crate::host::available_physical_ram();
    if free.is_none_or(|bytes| bytes >= 3 << 30) {
        return;
    }
    let quiet_ms = crate::host::ram_idle_ms(free);
    let Ok(gate) = TRIM_LOAD.try_write() else { return };
    if crate::host::now_ms() < LOADED_AT.load(Ordering::Relaxed) + quiet_ms
        || TRIMMED.load(Ordering::Relaxed)
        || TRIMMING.swap(true, Ordering::AcqRel)
    {
        return;
    }
    TRIMMED.store(true, Ordering::Relaxed);
    drop(gate);
    static ALL: OnceLock<bool> = OnceLock::new();
    let all = *ALL.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_TRIM_ALL").is_some_and(|v| v == "1"));
    let largest = VIEW[0].load(Ordering::Relaxed);
    let work = move || {
        // (In pieces: the working set's lock, which every page fault of the process wants, is held
        // throughout a call.)
        const PIECE: usize = 1 << 20;
        let mut bytes = 0u64;
        let mut complete = true;
        'segments: for segment in library.segments().iter().copied() {
            let Blob::Mapped(file) = &segment._blob else { continue };
            // A file whose handle was closed must not be trimmed: its evicted
            // pages can turn into zeros if the file has since been replaced.
            if file._file.is_none() || (!all && file.at.Value as usize != largest) {
                continue;
            }
            for from in (0..file.len).step_by(PIECE) {
                let Ok(gate) = TRIM_LOAD.try_write() else {
                    complete = false;
                    break 'segments;
                };
                // A load that came through since this trim began rearmed it.
                if !TRIMMED.load(Ordering::Relaxed) {
                    complete = false;
                    break 'segments;
                }
                let len = PIECE.min(file.len - from);
                // SAFETY: the view and its open file live as long as the
                // library, which is never dropped. Unlocking pages that are
                // not locked takes them out of the working set.
                unsafe {
                    windows_sys::Win32::System::Memory::VirtualUnlock(file.at.Value.cast::<u8>().add(from).cast(), len)
                };
                bytes += len as u64;
                drop(gate);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        if bytes != 0 {
            TRIMMED_BYTES.fetch_add(bytes, Ordering::Relaxed);
            TRIMMED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
            crate::host::trail(|| format!("pipeline library: offered {bytes} mapped bytes for trimming (complete: {complete})"));
        }
        if !complete {
            TRIMMED.store(false, Ordering::Relaxed);
        }
        TRIMMING.store(false, Ordering::Release);
    };
    if std::thread::Builder::new().name("victory-library-trim".into()).spawn(work).is_err() {
        TRIMMED.store(false, Ordering::Relaxed);
        TRIMMING.store(false, Ordering::Release);
    }
}

/// The library of one file.
struct Segment {
    library: ID3D12PipelineLibrary1,
    /// The blob the library was made from: it must outlive the library.
    _blob: Blob,
}

// SAFETY: D3D12 objects are free-threaded, and the library synchronises
// its own calls (see the module's notes); what it does not, two loads of
// one name, is serialised by `same_name`.
unsafe impl Send for Segment {}
// SAFETY: as above.
unsafe impl Sync for Segment {}

/// The size a file of the library is closed at: the next pipelines go into a new one.
const SEGMENT: usize = 128 << 20;

struct Library {
    device: ID3D12Device1,
    /// One a file, oldest first; stores go into the last. None is ever dropped.
    segments: RwLock<std::sync::Arc<Vec<&'static Segment>>>,
    /// The number of the last one's file.
    number: AtomicU64,
    /// Pipelines stored since the last save.
    added: AtomicU64,
    /// Stores share it and a save takes it alone: the size the library
    /// asks for must still be its size when it is written out.
    saving: RwLock<()>,
    /// At most one rotated segment whose durable write has not succeeded.
    /// Only the single-flight persistence owner accesses it.
    sealed: Mutex<Option<(u64, &'static Segment)>>,
    /// A failed or oversized save pauses new cache-only stores until retry.
    persist_paused: AtomicBool,
    /// A snapshot exceeded the hard allocation cap. It cannot be shrunk
    /// by retrying; keep the existing disk cache and persist metadata only.
    persist_oversized: AtomicBool,
    // Only the offline preload takes this gate. Compile/load can run in
    // parallel; admission and any resulting checkpoint are one operation.
    offline_store: Mutex<()>,
}

impl Library {
    /// Snapshot the segments without allocating a vector for each PSO load.
    /// Rotation changes the vector under its write lock, never a reader's
    /// snapshot; the driver call still runs outside that lock.
    fn segments(&self) -> std::sync::Arc<Vec<&'static Segment>> {
        self.segments.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn store(&self, name: PCWSTR, pso: &ID3D12PipelineState) -> bool {
        let Some(&last) = self.segments.read().unwrap_or_else(|e| e.into_inner()).last() else { return false };
        // SAFETY: a live pipeline; a name already stored (a description that
        // differs) is refused, which leaves the library as it was.
        let stored = unsafe { last.library.StorePipeline(name, pso) }.is_ok();
        self.added.fetch_add(u64::from(stored), Ordering::Relaxed);
        stored
    }
}

/// Held by a load of the pipeline named `name`: loads of the same name
/// wait for each other (the host's one exception to the library's thread
/// safety: such a load may change that pipeline's entry). Names share 64
/// locks, so two different names seldom wait.
pub(crate) fn same_name(name: &str) -> MutexGuard<'static, ()> {
    static LOADING: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
    let at = name.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(usize::from(b)));
    LOADING[at % LOADING.len()].lock().unwrap_or_else(|e| e.into_inner())
}

/// With `VICTORY_LIBRARY_LOCK=1`: held by every library call, as before.
fn one_call() -> Option<MutexGuard<'static, ()>> {
    static ON: OnceLock<bool> = OnceLock::new();
    static CALLING: Mutex<()> = Mutex::new(());
    ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_LOCK").is_some_and(|v| v == "1"))
        .then(|| CALLING.lock().unwrap_or_else(|e| e.into_inner()))
}

const LIBRARY_FILE: &str = "host-pipelines.bin";
const EARLY_FILE: &str = "early-pipelines.txt";
/// Title pipelines listed for an early start, at most.
const EARLY_MAX: usize = 100_000;

static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();

fn library() -> Option<&'static Library> {
    LIBRARY
        .get_or_init(|| {
            let device = crate::host::host()?.device.cast::<ID3D12Device1>().ok()?;
            let writable = !VERIFY_READ_ONLY.load(Ordering::Relaxed) && writer_held();
            let library = open(device, DIR.get().map(PathBuf::as_path), writable);
            if library.is_none() {
                tracing::warn!(id = "E-GPU-PIPELINE-LIBRARY-HOST-PIPELINE-LIBRARY-PIPELINES", "no host pipeline library: pipelines are not kept");
            }
            library
        })
        .as_ref()
}

/// The library's file number `n`.
fn file_of(dir: &std::path::Path, n: u64) -> PathBuf {
    if n == 0 { dir.join(LIBRARY_FILE) } else { dir.join(format!("host-pipelines-{n}.bin")) }
}

/// The library's files in `dir` by number; what a save that was cut short left is removed.
fn files(dir: &std::path::Path, writable: bool) -> Vec<(u64, PathBuf)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix("host-pipelines")) else { continue };
        if rest.contains(".tmp") {
            if writable {
                let _ = std::fs::remove_file(entry.path());
            }
            continue;
        }
        let Some(number) = rest.strip_suffix(".bin") else { continue };
        let number = if number.is_empty() { Some(0) } else { number.strip_prefix('-').and_then(|n| n.parse().ok()) };
        out.extend(number.map(|n| (n, entry.path())));
    }
    out.sort();
    out
}

/// The library in `blob`.
fn segment(device: &ID3D12Device1, blob: Blob) -> windows::core::Result<Segment> {
    // SAFETY: the bytes outlive the library (kept beside it).
    let library = unsafe { device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(blob.bytes())?.cast()? };
    if let Blob::Mapped(file) = &blob
        && file.len > VIEW[1].load(Ordering::Relaxed)
    {
        VIEW[1].store(file.len, Ordering::Relaxed);
        VIEW[0].store(file.at.Value as usize, Ordering::Relaxed);
        LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
    }
    Ok(Segment { library, _blob: blob })
}

/// The libraries of the files in `dir` the host takes (it rejects those of another adapter or
/// driver, and damaged ones), and one to store into: the last file while it is small, else empty.
fn open(device: ID3D12Device1, dir: Option<&std::path::Path>, writable: bool) -> Option<Library> {
    let files = dir.map_or_else(Vec::new, |dir| files(dir, writable));
    let read_only = !writable;
    let mut segments: Vec<&'static Segment> = Vec::new();
    let (mut number, mut stored_into, mut bytes) = (0, false, 0);
    let last = files.last().map(|f| f.0);
    for (n, path) in files {
        let len = std::fs::metadata(&path).map_or(0, |m| m.len());
        // Preload always appends to a fresh segment. The on-disk size of
        // a loaded library is not an upper bound on its next serialized
        // size, so even a small existing file is read-only in this mode.
        let small = !VERIFY_OFFLINE.load(Ordering::Relaxed)
            && Some(n) == last && len < (SEGMENT / 2) as u64;
        // A load-only verification must keep the actual persisted bytes
        // immutable, even when a segment is rejected by the driver.
        let blob = if read_only {
            Mapped::open_immutable(&path).map_or(Blob::None, Blob::Mapped)
        } else {
            Blob::of(&path, small)
        };
        number = n + 1;
        if blob.bytes().is_empty() {
            continue;
        }
        match segment(&device, blob) {
            Ok(made) => {
                segments.push(Box::leak(Box::new(made)));
                bytes += len;
                if small {
                    (number, stored_into) = (n, true);
                }
            }
            Err(e) => {
                tracing::info!(error = %e, file = %path.display(), "host pipeline library rejected");
                // (One of another adapter stays: a run on the wrong one must not cost the right one's.)
                if !read_only && e.code() != windows::Win32::Foundation::D3D12_ERROR_ADAPTER_NOT_FOUND {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
    BLOB.store(bytes, Ordering::Relaxed);
    tracing::info!(files = segments.len(), bytes, "host pipeline library");
    if read_only && segments.is_empty() {
        return None;
    }
    if !stored_into && !read_only {
        segments.push(Box::leak(Box::new(segment(&device, Blob::None).ok()?)));
    }
    Some(Library {
        device,
        segments: RwLock::new(std::sync::Arc::new(segments)),
        number: AtomicU64::new(number),
        added: AtomicU64::new(0),
        saving: RwLock::new(()),
        sealed: Mutex::new(None),
        persist_paused: AtomicBool::new(read_only),
        persist_oversized: AtomicBool::new(false),
        offline_store: Mutex::new(()),
    })
}

/// A pipeline's name in the library: the hash of what its host
/// description holds.
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    if let Some(tag) = SAMPLER_INVENTORY.get() {
        h.update(b"primed static sampler inventory");
        h.update(&tag);
    }
    h.finalize().to_hex()[..32].to_owned()
}

thread_local! {
    /// While [`name_only`] runs on this thread: the name of the pipeline it
    /// came to.
    static NAMED: std::cell::RefCell<Option<Option<String>>> = const { std::cell::RefCell::new(None) };
    // Offline preload only: certify the exact pipeline name after a
    // successful library load or StorePipeline, never mere PSO creation.
    static VERIFY: std::cell::RefCell<Option<(String, Option<super::known::CachedOutcome>)>> = const { std::cell::RefCell::new(None) };
    static LIVE_LOAD_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static STARTUP_CREATE_RESERVE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "ab")]
thread_local! {
    static WITHOUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Makes what `f` makes on this thread without the library: nothing is loaded from it and nothing
/// stored (`ab_shaders`: the second PSOs of a comparison are no pipelines of the player's).
#[cfg(feature = "ab")]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) { WITHOUT.set(self.0); }
    }
    let _restore = Restore(WITHOUT.replace(true));
    f()
}

/// Prepare a bounded set of live objects without allowing a driver compile
/// on a library miss. This does not change the runtime sampler policy, the
/// interner, or any other thread's library operations.
pub(super) fn live_load_only<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) { LIVE_LOAD_ONLY.set(self.0); }
    }
    let _restore = Restore(LIVE_LOAD_ONLY.replace(true));
    f()
}

/// Restrict only startup seed creation, after translation and the library
/// lookup have run. An exact library hit is unchanged; a miss may not start
/// a potentially long driver compile after the original RAM check went stale.
pub(super) fn startup_create_reserve<T>(min_free: u64, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) { STARTUP_CREATE_RESERVE.set(self.0); }
    }
    let prior = STARTUP_CREATE_RESERVE.get();
    let _restore = Restore(STARTUP_CREATE_RESERVE.replace(Some(prior.unwrap_or(0).max(min_free))));
    f()
}

fn reserve_allows_create(min_free: u64, free: Option<u64>, critical: bool) -> bool {
    !critical && free.is_some_and(|bytes| bytes >= min_free)
}

fn startup_create_allowed(name: &str) -> bool {
    let Some(min_free) = STARTUP_CREATE_RESERVE.get() else { return true };
    let free = crate::host::available_physical_ram();
    let critical = crate::residency::critical_commit();
    if reserve_allows_create(min_free, free, critical) { return true; }
    tracing::warn!(target: "victory_gpu::pso", host_name = name, ?free, min_free, critical,
        "startup seed driver creation deferred by host memory reserve");
    false
}

static VERIFY_OFFLINE: AtomicBool = AtomicBool::new(false);
static VERIFY_READ_ONLY: AtomicBool = AtomicBool::new(false);

pub(super) fn verify_offline() {
    VERIFY_OFFLINE.store(true, Ordering::Relaxed);
}

/// Set only in a standalone verification process, before opening the library.
/// No PSO may be compiled, stored or certified by a fallback in this mode.
pub(super) fn verify_read_only() {
    verify_offline();
    VERIFY_READ_ONLY.store(true, Ordering::Relaxed);
}

fn expected_read_only(name: &str) -> bool {
    VERIFY.with_borrow(|v| v.as_ref().is_some_and(|(expected, _)| expected == name))
}

fn note_verified(name: &str, outcome: super::known::CachedOutcome) {
    if VERIFY_OFFLINE.load(Ordering::Relaxed) {
        record_verified(name, outcome);
    }
}

fn record_verified(name: &str, outcome: super::known::CachedOutcome) {
    VERIFY.with_borrow_mut(|v| {
        if let Some((expected, success)) = v {
            *success = (expected.as_str() == name).then_some(outcome);
        }
    });
}

pub(super) fn verify_cached(name: &str, make: impl FnOnce() -> bool) -> Option<super::known::CachedOutcome> {
    VERIFY.set(Some((name.to_owned(), None)));
    let made = make();
    let verified = VERIFY.take().and_then(|(_, success)| success);
    if made { verified } else { None }
}

/// Runs `make` (the making of a host pipeline) up to the point where the
/// pipeline is named, and gives that name: nothing is loaded or made, and the
/// makers see a pipeline that is not there ([`naming`]). `None`: it came to no
/// pipeline.
pub(super) fn name_only(make: impl FnOnce()) -> Option<String> {
    NAMED.set(Some(None));
    make();
    NAMED.take().flatten()
}

/// Whether [`name_only`] runs on this thread: a pipeline that is not there is
/// not one that failed.
pub(super) fn naming() -> bool {
    NAMED.with_borrow(Option::is_some)
}

/// Set by [`unkept`].
static UNKEPT: AtomicBool = AtomicBool::new(false);

/// Name-only enumeration and intentional driver-cache warming must still
/// visit their original paths, even when exact process-local sharing is on.
pub(super) fn intern_allowed() -> bool {
    !naming() && !UNKEPT.load(Ordering::Relaxed) && !VERIFY_OFFLINE.load(Ordering::Relaxed)
}

/// With `on`, no library from now on: every pipeline is made and none is stored
/// (a worker of `victory warm`, whose pipelines are the driver's to keep).
pub(super) fn unkept(on: bool) {
    UNKEPT.store(on, Ordering::Relaxed);
}

/// The pipeline named `name`: loaded from the library by `load` if it is
/// there with the same description, else made by `create` and stored.
/// Keep provenance on the returned object, not a global load counter or the
/// title's early list. A fast compile is not a verified reload.
pub(super) struct Pso {
    pub pso: ID3D12PipelineState,
    pub loaded: bool,
    /// Assigned at the successful exact description call, then retained with
    /// the shared object (not reconstructed from a truncated library name).
    pub workload_identity: Option<std::sync::Arc<super::host::WorkloadIdentity>>,
}

pub(super) fn pipeline(
    name: &str,
    load: impl Fn(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
    create: impl FnOnce() -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<Pso> {
    if naming() {
        // (The first one: a pipeline the host refuses is asked for again in a simpler form.)
        NAMED.with_borrow_mut(|n| {
            if let Some(n @ None) = n {
                *n = Some(name.to_owned());
            }
        });
        return Err(windows::core::Error::empty());
    }
    #[cfg(feature = "ab")]
    if WITHOUT.get() {
        return create().map(|pso| Pso { pso, loaded: false, workload_identity: None });
    }
    // An isolated real-driver test may use only immutable, explicitly named
    // library segments. A miss must not compile or modify the player's cache.
    #[cfg(test)]
    if let Some(result) = memory_probe::load_only(name, &load) {
        return result.map(|pso| Pso { pso, loaded: true, workload_identity: None });
    }
    let read_only = VERIFY_READ_ONLY.load(Ordering::Relaxed);
    let load_only = read_only || LIVE_LOAD_ONLY.get();
    if read_only && !expected_read_only(name) {
        return Err(windows::core::Error::empty());
    }
    let wide = HSTRING::from(name);
    let unkept = UNKEPT.load(Ordering::Relaxed);
    let static_samplers = STATIC_SAMPLERS.get();
    let Some(library) = (!unkept && !static_samplers).then(library).flatten() else {
        if load_only || !startup_create_allowed(name) {
            return Err(windows::core::Error::empty());
        }
        tracing::debug!(target: "victory_gpu::pso", host_name = name, unkept, static_samplers, "pipeline library bypass");
        MADE.fetch_add(1, Ordering::Relaxed);
        let began = std::time::Instant::now();
        let made = create();
        timed(BYPASS_CALL, began);
        return made.map(|pso| Pso { pso, loaded: false, workload_identity: None });
    };
    let began = std::time::Instant::now();
    let loaded = {
        let _all = one_call();
        let _one = same_name(name);
        let _trim = TRIM_LOAD.read().unwrap_or_else(|e| e.into_inner());
        let _call = call("load", name);
        let mut loaded = Err(windows::core::Error::empty());
        for segment in library.segments().iter().copied() {
            loaded = load(&segment.library, PCWSTR(wide.as_ptr()));
            if loaded.is_ok() {
                break;
            }
        }
        // Rearm before releasing the shared gate: the trim cannot start a
        // piece between the end of this load and its idle timestamp.
        LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
        TRIMMED.store(false, Ordering::Relaxed);
        loaded
    };
    let refused = match loaded {
        Ok(pso) => {
            LOADED.fetch_add(1, Ordering::Relaxed);
            timed(LOAD_CALL, began);
            tracing::debug!(target: "victory_gpu::pso", host_name = name, load_ms = began.elapsed().as_millis() as u64, "pipeline library hit");
            crate::host::trail(|| {
                let label = LABEL.with(|l| l.borrow().clone());
                format!("pipeline library: loaded {label} in {:.1} ms", began.elapsed().as_secs_f64() * 1e3)
            });
            note_verified(name, super::known::CachedOutcome::Loaded);
            return Ok(Pso { pso, loaded: true, workload_identity: None });
        }
        Err(e) => e,
    };
    if load_only || !startup_create_allowed(name) {
        return Err(refused);
    }
    tracing::debug!(target: "victory_gpu::pso", host_name = name, error = %refused, load_ms = began.elapsed().as_millis() as u64, "pipeline library miss");
    // Compiled outside any lock: compiles take up to seconds.
    let pso = {
        let _call = call("make", name);
        let made_at = std::time::Instant::now();
        let pso = create()?;
        timed(MISS_CALL, made_at);
        pso
    };
    MADE.fetch_add(1, Ordering::Relaxed);
    crate::host::trail(|| {
        let label = LABEL.with(|l| l.borrow().clone());
        format!(
            "pipeline library: made {label} in {:.1} ms (the library did not load it: {refused})",
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    if VERIFY_OFFLINE.load(Ordering::Relaxed) {
        if let Some(dir) = DIR.get()
            && persistence::store_offline(dir, library, name, PCWSTR(wide.as_ptr()), &pso)
        {
            note_verified(name, super::known::CachedOutcome::Stored);
        }
        return Ok(Pso { pso, loaded: false, workload_identity: None });
    }
    if persistence::force_active() || library.persist_paused.load(Ordering::Acquire) {
        return Ok(Pso { pso, loaded: false, workload_identity: None });
    }
    let _all = one_call();
    // A save holds `saving` while it copies the open file's library out;
    // never hold a finished PSO back from the draw that asked for it.
    let _stores = match library.saving.try_read() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            if store_later() {
                persistence::defer(wide, &pso);
            }
            return Ok(Pso { pso, loaded: false, workload_identity: None });
        }
    };
    if persistence::force_active() || library.persist_paused.load(Ordering::Acquire) {
        return Ok(Pso { pso, loaded: false, workload_identity: None });
    }
    let _call = call("store", name);
    if library.store(PCWSTR(wide.as_ptr()), &pso) {
        note_verified(name, super::known::CachedOutcome::Stored);
    }
    Ok(Pso { pso, loaded: false, workload_identity: None })
}

/// `VICTORY_LIBRARY_STORE_LATER` (on unless `0`, read once; idea from the
/// RAZDA4A-XEN fork): a store that finds a save under way does not wait for
/// it: the pipeline goes back to its caller at once and into [`LATER`]. The pipelines left for later
/// may be omitted from the cache when the bounded queue is full. With
/// deferral disabled, a contended store is omitted rather than blocked.
fn store_later() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_STORE_LATER").is_none_or(|v| v != "0"))
}

/// A pipeline made while a save was under way, with its name.
struct Later(HSTRING, ID3D12PipelineState);
// SAFETY: D3D12 pipeline states are free-threaded, as the module's notes say
// of the library; the name is an owned string.
unsafe impl Send for Later {}

/// Pipelines waiting for [`store_pending`] ([`store_later`]).
static LATER: Mutex<Vec<Later>> = Mutex::new(Vec::new());

/// Stores what [`LATER`] holds, under the shared side of `saving`, so no
/// save is under way. Called by the persistence owner before it takes the lock alone and
/// after it lets it go, so a pipeline waits for at most one save.
fn store_pending(library: &Library) {
    let pending = std::mem::take(&mut *LATER.lock().unwrap_or_else(|e| e.into_inner()));
    if pending.is_empty() {
        return;
    }
    let _all = one_call();
    let _stores = library.saving.read().unwrap_or_else(|e| e.into_inner());
    let mut stored = 0u64;
    for Later(name, pso) in &pending {
        let _call = call("store", &name.to_string());
        stored += u64::from(library.store(PCWSTR(name.as_ptr()), pso));
    }
    tracing::info!(held = pending.len(), stored, "host pipelines stored after a save");
}

/// Seconds between saves of the library: 20, or `VICTORY_LIBRARY_SAVE_S=<s>`
/// (read once; 1 at least; idea from the RAZDA4A-XEN fork). Each save with new
/// pipelines writes the open file whole (bounded by the persistence budget).
fn save_every() -> std::time::Duration {
    static EVERY: OnceLock<std::time::Duration> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let secs = std::env::var("VICTORY_LIBRARY_SAVE_S")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(20, |s| s.max(1));
        std::time::Duration::from_secs(secs)
    })
}

/// Writes the library and the early list if pipelines were added since the
/// last save and `SAVE_EVERY` has passed (or `now`).
pub(crate) fn save(now: bool) {
    // Offline admission checkpoints own their cadence. A periodic writer
    // must not close admissions or race the measured segment threshold.
    if VERIFY_READ_ONLY.load(Ordering::Relaxed) || (!now && VERIFY_OFFLINE.load(Ordering::Relaxed)) { return; }
    if DIR.get().is_none() || !writer_held() { return; }
    let (Some(dir), Some(library)) = (DIR.get(), library()) else { return };
    persistence::save(dir, library, now);
}

/// Offline preload receipt: a forced write must actually finish, and an
/// oversized or still-dirty library must not certify its new names.
pub(super) fn save_verified() -> bool {
    if VERIFY_READ_ONLY.load(Ordering::Relaxed) || DIR.get().is_none() || !writer_held() { return false; }
    let (Some(dir), Some(library)) = (DIR.get(), library()) else { return false };
    persistence::save_verified(dir, library)
}

/// Writes the lists for the completed save, with its persisted byte count.
fn write_out(dir: &std::path::Path, bytes: usize) -> std::io::Result<()> {
    // Through `used`: a process that asked for none yet (`victory shaders`)
    // must not write the earlier runs' list over with nothing.
    // The title's requests and pipeline completion notes need these locks.
    // Copy their data under lock, then sort/format without either guard.
    let used = used().as_ref().cloned().unwrap_or_default();
    let (listed, text) = (used.len(), format_early(&used));
    let slow = slow_ones().as_ref().cloned().unwrap_or_default();
    let slow: Vec<String> = slow.iter().map(|(key, ms)| format!("{key} {ms}")).collect();
    let written = write_atomically(&dir.join(SLOW_FILE), slow.join("\n").as_bytes(), false)
        .and_then(|()| write_atomically(&dir.join(EARLY_FILE), text.as_bytes(), false));
    match &written {
        Ok(()) => tracing::info!(
            bytes,
            early = listed,
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            // count/sum ms/longest ms of the calls that load from the
            // library, make after a miss, and make without the library
            // (static samplers); with `VICTORY_PIPELINE_SAMPLER_TABLE=1`
            // the last should be nearly empty and the first grow by them.
            loads = %call_times(LOAD_CALL),
            misses = %call_times(MISS_CALL),
            bypass = %call_times(BYPASS_CALL),
            // the sampler tables: blocks, slots, stages with a table, stages
            // left static, draws dropped for want of room in the heap.
            sampler_tables = ?crate::pipeline::host::sampler_stats(),
            "host pipeline library saved"
        ),
        Err(e) => tracing::warn!(error = %e, id = "E-GPU-PIPELINE-LIBRARY-HOST-PIPELINE-LIBRARY-SAVED-2", "host pipeline library not saved"),
    }
    written
}

/// Writes `bytes` to a temporary file beside `path`, then renames it over
/// `path`: a reader never sees a part. Serialised so concurrent worker and
/// shutdown saves do not race on the same staging file or target rename.
/// `slowly`: past the system's cache and 60 MB a second at most.
pub(crate) fn write_atomically(path: &std::path::Path, bytes: &[u8], slowly: bool) -> std::io::Result<()> {
    use std::sync::atomic::AtomicU64;
    static WRITING: Mutex<()> = Mutex::new(());
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp-{}-{n}", std::process::id()));
    let tmp = path.with_file_name(name);
    let write = || {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        if !slowly {
            return std::fs::write(&tmp, bytes);
        }
        const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
        let mut file =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).custom_flags(FILE_FLAG_WRITE_THROUGH).open(&tmp)?;
        for part in bytes.chunks(1 << 20) {
            file.write_all(part)?;
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        Ok(())
    };
    let res = write().and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// How long each title pipeline that took long to make took, in ms (beside
/// the early list; a key may be there more than once).
const SLOW_FILE: &str = "slow-pipelines.txt";
/// A pipeline that takes this long is one ([`slow`]).
pub(crate) const SLOW_MS: u64 = 1000;
static SLOW: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

fn slow_ones() -> std::sync::MutexGuard<'static, Option<std::collections::HashMap<String, u64>>> {
    let mut slow = SLOW.lock().unwrap_or_else(|e| e.into_inner());
    if slow.is_none() {
        let listed = DIR.get().and_then(|d| std::fs::read_to_string(d.join(SLOW_FILE)).ok()).unwrap_or_default();
        *slow = Some(
            listed
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter_map(|(key, ms)| Some((key.to_owned(), ms.parse().ok()?)))
                .collect(),
        );
    }
    slow
}

/// Whether making the title pipeline with `key` took [`SLOW_MS`] in this or
/// an earlier run.
pub(crate) fn slow(key: &str) -> bool {
    slow_ones().as_ref().is_some_and(|s| s.contains_key(key))
}

/// How long the slow mark of the title pipeline with `key` says it took, in ms.
pub(crate) fn slow_ms(key: &str) -> Option<u64> {
    slow_ones().as_ref().and_then(|s| s.get(key).copied())
}

/// The title pipeline with `key` took `ms` to make, this time: the last time
/// counts. A pipeline that was compiled (slowly, and beside a dozen others)
/// once and is a load from the library since is not slow any more; kept as
/// slow for good, it waited in the throttled slow queue of the early list and
/// was taken for a compile by `cheap_known`, with 4,093 of the 7,157 early
/// pipelines so marked in the play session of 3/12.
pub(crate) fn note_time(key: &str, ms: u64) {
    let mut slow = slow_ones();
    let slow = slow.get_or_insert_default();
    let changed = if ms < SLOW_MS {
        slow.remove(key).is_some()
    } else {
        slow.insert(key.to_owned(), ms) != Some(ms)
    };
    if changed {
        // With the next save of the early list.
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

/// When a title pipeline was first requested by a draw or dispatch: the
/// title's frame (frames begun, [`crate::frame::current`]) and the
/// milliseconds since the start (`host::now_ms`), each saturated to 32 bits.
type At = (u32, u32);

/// A title pipeline listed for an early start.
#[derive(Clone, Copy, Default)]
struct Seen {
    /// When the last run that requested it did so; none for a list written
    /// before the times were kept.
    at: Option<At>,
    /// Requested in this run already: the time is this run's.
    now: bool,
    /// Listed by an earlier run (the file had its key): the library very
    /// probably holds it, which a request of this run does not change.
    before: bool,
}

/// Title pipeline keys requested by draws or dispatches (this run and the
/// last), and when each was first requested.
static USED: Mutex<Option<HashMap<String, Seen>>> = Mutex::new(None);
static USED_CHANGED: AtomicBool = AtomicBool::new(false);

/// The early list's file: a line a pipeline, "key frame milliseconds", in the
/// order they were first requested (a line of the key alone: no time known).
fn parse_early(text: &str) -> HashMap<String, Seen> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let key = words.next()?;
            let at = words.next().zip(words.next()).and_then(|(f, ms)| Some((f.parse().ok()?, ms.parse().ok()?)));
            Some((key.to_owned(), Seen { at, now: false, before: true }))
        })
        .collect()
}

/// The early list as its file has it: the first requested first, those with
/// no time last (by key).
fn format_early(used: &HashMap<String, Seen>) -> String {
    let mut lines: Vec<(&String, Option<At>)> = used.iter().map(|(key, seen)| (key, seen.at)).collect();
    lines.sort_by_key(|&(key, at)| (at.is_none(), at, key));
    let mut text = String::new();
    for (key, at) in lines {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(key);
        if let Some((frame, ms)) = at {
            text.push_str(&format!(" {frame} {ms}"));
        }
    }
    text
}

fn used() -> std::sync::MutexGuard<'static, Option<HashMap<String, Seen>>> {
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    if used.is_none() {
        let listed = DIR
            .get()
            .and_then(|d| std::fs::read_to_string(d.join(EARLY_FILE)).ok())
            .unwrap_or_default();
        let set = parse_early(&listed);
        tracing::info!(
            pipelines = set.len(),
            timed = set.values().filter(|s| s.at.is_some()).count(),
            "title pipelines to start early"
        );
        *used = Some(set);
    }
    used
}

/// Whether the title pipeline with `key` was requested in this or an earlier run.
///
/// `VICTORY_EARLY_ALL=1`: every title pipeline is started at creation,
/// requested before or not, so that the driver's own cache holds it for
/// later runs.
pub(crate) fn wanted_early(key: &str) -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    if *ALL.get_or_init(|| std::env::var_os("VICTORY_EARLY_ALL").is_some_and(|v| v == "1")) {
        return true;
    }
    used().as_ref().is_some_and(|s| s.contains_key(key))
}

/// Whether an earlier run drew with the title pipeline with `key` and did not
/// find it slow ([`slow`]): making it is a load from the library, a matter of
/// milliseconds ([`crate::pipeline::make`]'s `VICTORY_PIPELINE_WAIT_SELF`).
pub(crate) fn cheap_known(key: &str) -> bool {
    known_before(key) && !slow(key)
}

/// Whether the title key was already listed before this process used it.
pub(crate) fn known_before(key: &str) -> bool {
    used().as_ref().is_some_and(|s| s.get(key).is_some_and(|seen| seen.before))
}

/// When the title pipeline with `key` was first requested in the last run
/// that did (frame, then milliseconds), packed so that the numbers compare
/// in that order; `u64::MAX` if no run noted it.
pub(crate) fn first_use(key: &str) -> u64 {
    let at = used().as_ref().and_then(|s| s.get(key)?.at);
    at.map_or(u64::MAX, |(frame, ms)| u64::from(frame) << 32 | u64::from(ms))
}

/// A draw or dispatch requested the title pipeline with `key`.
pub(crate) fn note_used(key: &str) {
    let narrow = |n: u64| n.min(u64::from(u32::MAX)) as u32;
    note_used_at(key, (narrow(crate::frame::current()), narrow(crate::host::now_ms())));
}

fn note_used_at(key: &str, at: At) {
    let mut used = used();
    let set = used.get_or_insert_with(HashMap::new);
    // The first request of this run: its time, in place of the last run's.
    let first = Seen { at: Some(at), now: true, before: false };
    if let Some(seen) = set.get_mut(key) {
        if !seen.now {
            *seen = Seen { before: seen.before, ..first };
            USED_CHANGED.store(true, Ordering::Relaxed);
        }
    } else if set.len() < EARLY_MAX {
        set.insert(key.to_owned(), first);
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_load_only_is_scoped_and_restored_after_unwind() {
        assert!(!super::LIVE_LOAD_ONLY.get());
        super::live_load_only(|| {
            assert!(super::LIVE_LOAD_ONLY.get());
            super::live_load_only(|| assert!(super::LIVE_LOAD_ONLY.get()));
            assert!(super::LIVE_LOAD_ONLY.get());
            assert!(!std::thread::spawn(|| super::LIVE_LOAD_ONLY.get()).join().unwrap());
        });
        assert!(!super::LIVE_LOAD_ONLY.get());
        let result = std::panic::catch_unwind(|| super::live_load_only(|| panic!("probe")));
        assert!(result.is_err());
        assert!(!super::LIVE_LOAD_ONLY.get());
    }

    #[test]
    fn startup_create_reserve_is_scoped_and_fail_closed() {
        use super::{STARTUP_CREATE_RESERVE, reserve_allows_create, startup_create_reserve};
        let gib = 1u64 << 30;
        let min = 4 * gib;
        assert!(!reserve_allows_create(min, None, false));
        assert!(!reserve_allows_create(min, Some(min - 1), false));
        assert!(!reserve_allows_create(min, Some(8 * gib), true));
        assert!(reserve_allows_create(min, Some(min), false));
        assert_eq!(STARTUP_CREATE_RESERVE.get(), None);
        startup_create_reserve(min, || {
            assert_eq!(STARTUP_CREATE_RESERVE.get(), Some(min));
            startup_create_reserve(gib, || assert_eq!(STARTUP_CREATE_RESERVE.get(), Some(min)));
            startup_create_reserve(8 * gib, || assert_eq!(STARTUP_CREATE_RESERVE.get(), Some(8 * gib)));
            assert_eq!(STARTUP_CREATE_RESERVE.get(), Some(min));
            assert_eq!(std::thread::spawn(|| STARTUP_CREATE_RESERVE.get()).join().unwrap(), None);
        });
        assert_eq!(STARTUP_CREATE_RESERVE.get(), None);
        let result = std::panic::catch_unwind(|| startup_create_reserve(min, || panic!("probe")));
        assert!(result.is_err());
        assert_eq!(STARTUP_CREATE_RESERVE.get(), None);
    }

    #[test]
    fn cache_writer_lease_is_exclusive_and_reopens_after_release() {
        let dir = tempfile::tempdir().unwrap();
        let first = super::take_writer(dir.path()).unwrap();
        assert!(super::take_writer(dir.path()).is_err());
        // The permanent lock name is not the lease itself.
        drop(first);
        assert!(dir.path().join(".host-pipeline-writer.lock").exists());
        assert!(super::take_writer(dir.path()).is_ok());
    }
    #[test]
    fn preload_receipt_requires_exact_successful_library_operation() {
        use crate::pipeline::known::CachedOutcome::{Loaded, Stored};
        assert_eq!(super::verify_cached("expected", || true), None);
        assert!(!super::expected_read_only("expected"));
        assert_eq!(super::verify_cached("expected", || {
            assert!(super::expected_read_only("expected"));
            assert!(!super::expected_read_only("fallback"));
            super::record_verified("expected", Loaded);
            true
        }), Some(Loaded));
        assert_eq!(super::verify_cached("expected", || {
            super::record_verified("fallback", Stored);
            true
        }), None);
        assert_eq!(super::verify_cached("expected", || {
            super::record_verified("expected", Loaded);
            false
        }), None);
        assert_eq!(super::verify_cached("expected", || {
            super::record_verified("expected", Stored);
            true
        }), Some(Stored));
        assert_eq!(super::verify_cached("expected", || true), None);
    }
    use super::*;

    #[test]
    fn names_change_with_what_goes_into_the_pipeline() {
        let a = name("graphics", b"root", &[b"vs", b"ps"], "state");
        assert_eq!(a, name("graphics", b"root", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps2"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps"], "state2"));
        assert_ne!(a, name("graphics", b"root2", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("mesh", b"root", &[b"vs", b"ps"], "state"));
        // Parts do not run into each other.
        assert_ne!(a, name("graphics", b"root", &[b"vsp", b"s"], "state"));
    }

    /// A timed call adds to its own kind's count, sum and longest only.
    #[test]
    fn call_times_count_sum_and_longest() {
        // Other tests exercise the real library concurrently; use the
        // same counting/formatting logic with isolated counters.
        let local = [[const { AtomicU64::new(0) }; 3], [const { AtomicU64::new(0) }; 3], [const { AtomicU64::new(0) }; 3]];
        add_timing(&local[BYPASS_CALL], 30_000);
        add_timing(&local[BYPASS_CALL], 20_000);
        assert_eq!(local[BYPASS_CALL].each_ref().map(|a| a.load(Ordering::Relaxed)), [2, 50_000, 30_000]);
        assert_eq!(local[LOAD_CALL].each_ref().map(|a| a.load(Ordering::Relaxed)), [0; 3]);
        assert_eq!(format_timings(&local[BYPASS_CALL]), "2/50/30");
    }

    /// A pipeline with static samplers is made, not looked up in the library
    /// (with or without a host); the guard gives the setting back.
    #[test]
    fn pipelines_with_static_samplers_skip_the_library() {
        let looked = std::cell::Cell::new(false);
        {
            let _guard = with_static_samplers(true, false, None);
            let made = pipeline(
                "with static samplers",
                |_, _| {
                    looked.set(true);
                    Err(windows::core::Error::empty())
                },
                || Err(windows::core::Error::empty()),
            );
            assert!(made.is_err());
            assert!(!looked.get(), "the library was asked");
            {
                let _inner = with_static_samplers(false, false, None);
                assert!(!STATIC_SAMPLERS.get());
            }
            assert!(STATIC_SAMPLERS.get());
        }
        assert!(!STATIC_SAMPLERS.get());
    }

    #[test]
    fn primed_sampler_names_are_separate_and_guard_restores_the_policy() {
        let plain = name("compute", b"root", &[b"code"], "");
        let first = {
            let _guard = with_static_samplers(true, true, Some([1; 32]));
            assert!(!STATIC_SAMPLERS.get());
            let first = name("compute", b"root", &[b"code"], "");
            {
                let _inner = with_static_samplers(true, true, None);
                assert!(STATIC_SAMPLERS.get());
                assert_eq!(name("compute", b"root", &[b"code"], ""), plain);
            }
            assert_eq!(name("compute", b"root", &[b"code"], ""), first);
            first
        };
        assert_ne!(first, plain);
        {
            let _guard = with_static_samplers(true, true, Some([2; 32]));
            assert_ne!(name("compute", b"root", &[b"code"], ""), first);
        }
        assert_eq!(name("compute", b"root", &[b"code"], ""), plain);
    }

    #[test]
    fn the_early_list_keeps_when_each_pipeline_was_first_drawn() {
        // A list from before the times: keys alone, in no order.
        let old = parse_early("bb\n\naa\n");
        assert_eq!(old.len(), 2);
        assert!(old.values().all(|s| s.at.is_none() && !s.now));
        // Written first drawn first, those with no time last.
        let mut used = old;
        used.insert("cc".into(), Seen { at: Some((7, 100)), now: true, before: false });
        used.insert("dd".into(), Seen { at: Some((2, 5_000)), now: false, before: false });
        let text = format_early(&used);
        assert_eq!(text, "dd 2 5000\ncc 7 100\naa\nbb");
        let back = parse_early(&text);
        assert_eq!(back["dd"].at, Some((2, 5_000)));
        assert_eq!(back["aa"].at, None);
        assert!(back.values().all(|s| !s.now));
        assert_eq!(format_early(&back), text);
    }

    #[test]
    fn a_run_replaces_the_last_runs_time_with_its_first_request() {
        let key = "first-use-test-key";
        assert_eq!(first_use(key), u64::MAX);
        note_used_at(key, (40, 7));
        assert_eq!(first_use(key), 40 << 32 | 7);
        // Later requests of the run do not move it.
        note_used_at(key, (90, 1));
        assert_eq!(first_use(key), 40 << 32 | 7);
        // A pipeline an earlier run listed: this run's time wins on its first.
        used().get_or_insert_default().insert("listed-before".into(), Seen { at: Some((500, 0)), now: false, before: false });
        assert_eq!(first_use("listed-before"), 500 << 32);
        note_used_at("listed-before", (12, 3));
        assert_eq!(first_use("listed-before"), 12 << 32 | 3);
    }

    #[test]
    fn a_rejected_blob_gives_an_empty_library() {
        let Some(device) = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device1>().ok()) else {
            return; // no host GPU here
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LIBRARY_FILE), b"not a pipeline library".repeat(16)).unwrap();
        std::fs::write(dir.path().join("host-pipelines-7.bin.tmp-1-1"), b"cut short").unwrap();
        assert!(open(device.clone(), Some(dir.path()), false).is_none());
        assert_eq!(std::fs::read(dir.path().join(LIBRARY_FILE)).unwrap(), b"not a pipeline library".repeat(16));
        assert_eq!(std::fs::read(dir.path().join("host-pipelines-7.bin.tmp-1-1")).unwrap(), b"cut short");
        let library = open(device, Some(dir.path()), true).expect("an empty library");
        let segments = library.segments();
        assert_eq!((segments.len(), library.number.load(Ordering::Relaxed)), (1, 1));
        // SAFETY: a plain query on a live library.
        assert!(unsafe { segments[0].library.GetSerializedSize() } > 0);
        assert!(files(dir.path(), true).is_empty(), "the damaged file and the one cut short are gone");
    }

    /// The bytes at `at` of the pattern the test below writes.
    fn pattern(at: usize, out: &mut [u8]) {
        for (i, word) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = ((at / 4 + i) as u32).wrapping_mul(2_654_435_761).wrapping_add(1);
            *word = v.to_le_bytes();
        }
    }

    /// A file of `len` bytes (whole MiB) of [`pattern`], written past the
    /// system's cache: none of its pages is in memory afterwards. False
    /// where the folder's file system does not take such writes.
    fn write_uncached(path: &std::path::Path, len: usize) -> bool {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH
        const UNCACHED: u32 = 0x2000_0000 | 0x8000_0000;
        const CHUNK: usize = 1 << 20;
        let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(UNCACHED)
            .open(path)
        else {
            return false;
        };
        // Such writes want a buffer on a sector boundary.
        let mut store = vec![0u8; CHUNK + 4096];
        let start = store.as_ptr().align_offset(4096);
        for at in (0..len).step_by(CHUNK) {
            let chunk = &mut store[start..start + CHUNK];
            pattern(at, chunk);
            if file.write_all(chunk).is_err() {
                return false;
            }
        }
        true
    }

    /// The device loss of runs 72, 73 and 82: the library's file is
    /// replaced while it is mapped, and pages of the mapping that were not
    /// in memory then are read afterwards (in the runs: pages the trim let
    /// go and Windows gave to something else). With the file's handle kept
    /// open they still read as the old file. (With it closed, as before,
    /// all but the first few read as zeros on the PC this was found on.)
    #[test]
    fn a_replaced_library_file_still_reads_from_the_disk() {
        const LEN: usize = 8 << 20;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        if !write_uncached(&path, LEN) {
            return; // no uncached writes here: nothing to show
        }
        let mapped = Mapped::open_holding(&path, true).expect("the file, mapped");
        // A save: the new library, renamed over the mapped one.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, vec![0xEEu8; LEN]).unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        // Every page of the old mapping, read for the first time now.
        let mut expected = vec![0u8; 4096];
        for (page, bytes) in mapped.bytes().chunks(4096).enumerate() {
            pattern(page * 4096, &mut expected);
            assert!(bytes == &expected[..], "page {page} of the replaced library no longer reads as the old file");
        }
    }

    #[test]
    fn writable_blob_keeps_old_file_immutable_across_successive_saves() {
        const LEN: usize = 8 << 20;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        if !write_uncached(&path, LEN) {
            return;
        }
        assert!(matches!(Blob::of_with_policy(&path, true, true, false), Blob::Held(_)));
        assert!(matches!(Blob::of_with_policy(&path, true, false, true), Blob::Held(_)));
        let blob = Blob::of_with_policy(&path, true, true, true);
        assert!(matches!(&blob, Blob::Mapped(_)));
        assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
        // Read the old view only after two replacements, including pages
        // that had never been touched by this view.
        for value in [0xE1, 0xE2] {
            write_atomically(&path, &vec![value; LEN], false).unwrap();
            assert!(std::fs::read(&path).unwrap().iter().all(|&b| b == value));
        }
        let mut expected = vec![0u8; 4096];
        for (page, bytes) in blob.bytes().chunks(4096).enumerate() {
            pattern(page * 4096, &mut expected);
            assert_eq!(bytes, &expected[..], "page {page}");
        }
    }

    #[test]
    fn concurrent_write_atomically_never_fails_or_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("host-pipelines.bin");
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let target = target.clone();
                std::thread::spawn(move || {
                    let payload = vec![b'a' + t as u8; 4096];
                    for _ in 0..30 {
                        write_atomically(&target, &payload, false).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let final_bytes = std::fs::read(&target).unwrap();
        assert_eq!(final_bytes.len(), 4096);
        assert!(final_bytes.iter().all(|&b| b == final_bytes[0]));
    }
}
