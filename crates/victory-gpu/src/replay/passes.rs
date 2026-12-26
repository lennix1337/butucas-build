//! The card's time by command in the running game, a burst of frames at a time (`VICTORY_CARD_PASSES=<folder>`, `ab`
//! and diagnostics builds; off unless set, and not beside the frame recorder). What `victory replay` says of a recorded
//! frame, said of live ones: the same kinds and the same pipeline names, so one reader reads both.
//!
//! The list methods that do work are hooked (`super::hook`): a timestamp goes before a list's first command and after each
//! draw, dispatch, indirect execution, copy (immediate writes among them), clear, resolve, barrier and ray tracing build.
//! What DLSS's library records, between [`dlss`] and its drop, is one command. Only in the first
//! `VICTORY_CARD_PASSES_FRAMES` (4) of every `VICTORY_CARD_PASSES_EVERY` (150) title frames; a list recorded before a burst
//! has none and is counted.
//!
//! Where the bytes are: the card writes 8 bytes a command into a query heap, the list's close resolves them into a
//! read-back buffer of ours, a thread of ours reads them once the queue's fence says the lists ran and writes text to
//! `<folder>\passes-<pid>.tsv`. Nothing goes back to the card. Threads: the hooks run on whichever records or submits.
//!
//! The file, tab separated: `S unix_ms frame queue lists unstamped` a submission, then per stamped list `L start_us` and
//! per command `C end_us kind pipeline`. Times are microseconds of the PC's counter, both queues on one axis.
//! `frame` is the title's count of frames begun when the submission was made, not the card's frame: the card runs behind,
//! so by it one number holds two frames' work and the next next to none. A reader cuts at the DLSS command instead.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::{GUID, HRESULT, Interface};

use super::hook::{self, borrow, method, orig};

type Ptr = *mut c_void;
type Out = *mut *mut c_void;

/// Stamps a block holds and blocks of the heap: a list takes blocks as it records and gives them back when it has been
/// read. A burst of four frames of the title's size takes some 2,000.
const BLOCK: u32 = 64;
const BLOCKS: u32 = 8192;

const KINDS: [&str; 13] =
    ["dispatch", "indirect", "draw", "mesh", "copy", "clear", "resolve", "barrier", "build", "update", "top", "rtcopy", "dlss"];
const DISPATCH: u8 = 0;
const INDIRECT: u8 = 1;
const DRAW: u8 = 2;
const MESH: u8 = 3;
const COPY: u8 = 4;
const CLEAR: u8 = 5;
const RESOLVE: u8 = 6;
const BARRIER: u8 = 7;
const BUILD: u8 = 8;
const UPDATE: u8 = 9;
const TOP: u8 = 10;
const RTCOPY: u8 = 11;
const DLSS: u8 = 12;

/// The blocks a recording of a list holds; they go back when it is dropped: read, or the list reset unsent.
#[derive(Default)]
struct Blocks(Vec<u32>);

impl Drop for Blocks {
    fn drop(&mut self) {
        if let Some(s) = STATE.get() {
            lock(&s.free).append(&mut self.0);
        }
    }
}

#[derive(Default)]
struct Recorded {
    blocks: Blocks,
    /// Stamps written into the last block.
    used: u32,
    /// Slot of the first stamp, then per command (slot, kind, pipeline).
    start: u32,
    commands: Vec<(u32, u8, usize)>,
}

#[derive(Default)]
struct List {
    pso: usize,
    /// The recording so far; taken at the list's close, and by the queue it is sent to.
    open: Recorded,
    closed: Option<Recorded>,
    /// Some command does work, stamped or not.
    worked: bool,
    /// This recording is not stamped: outside a burst at its first command, or no block left.
    skip: bool,
    /// Inside [`dlss`]: what is recorded is one command.
    dlss: bool,
}

struct Sent {
    queue: usize,
    value: u64,
    unix_ms: u128,
    frame: u64,
    lists: Vec<Recorded>,
    unstamped: u32,
}

struct Queue {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// `d` the drawing queue, `c` compute.
    name: char,
    value: AtomicU64,
}

struct State {
    every: u64,
    burst: u64,
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// The read-back buffer's mapping, 8 bytes a slot, for the process's life.
    mapped: usize,
    free: Mutex<Vec<u32>>,
    lists: RwLock<HashMap<usize, Arc<Mutex<List>>>>,
    /// Our shim tables by the table an object had.
    tables: Mutex<HashMap<usize, usize>>,
    names: Mutex<HashMap<usize, String>>,
    queues: RwLock<Vec<Arc<Queue>>>,
    sent: Sender<Sent>,
    pending: AtomicUsize,
}

// SAFETY: free-threaded D3D12 objects, a mapping only read, and locked or atomic state.
unsafe impl Send for State {}
// SAFETY: as above.
unsafe impl Sync for State {}

static STATE: OnceLock<State> = OnceLock::new();

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the stamps are on.
pub(crate) fn on() -> bool {
    STATE.get().is_some()
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(default)
}

/// Turns the stamps on if `VICTORY_CARD_PASSES` asks, and hooks `device`, which must have made no list yet.
pub(crate) fn from_env(device: &ID3D12Device) {
    let Some(folder) = std::env::var_os("VICTORY_CARD_PASSES").filter(|v| !v.is_empty()) else { return };
    if STATE.get().is_some() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    if super::record::on() {
        tracing::warn!(id = "E-GPU-REPLAY-CARD-PASSES", "card passes: not beside the frame recorder");
        return;
    }
    match start(std::path::Path::new(&folder), device) {
        Ok(file) => tracing::info!(file = %file.display(), "card passes on"),
        Err(e) => tracing::warn!(error = %e, id = "E-GPU-REPLAY-CARD-PASSES", "card passes not started"),
    }
}

fn start(folder: &std::path::Path, device: &ID3D12Device) -> std::io::Result<std::path::PathBuf> {
    victory_core::ensure_outside_repo(folder).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(folder)?;
    let path = folder.join(format!("passes-{}.tsv", std::process::id()));
    let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
    let slots = BLOCK * BLOCKS;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(slots) * 8,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut mapped = std::ptr::null_mut();
    // SAFETY: plain object creation on a live device; the buffer stays mapped for the process.
    unsafe {
        device
            .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: slots, NodeMask: 0 }, &mut heap)
            .map_err(std::io::Error::other)?;
        device
            .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .map_err(std::io::Error::other)?;
    }
    let (Some(heap), Some(back)) = (heap, back) else { return Err(std::io::Error::other("no query heap")) };
    // SAFETY: a read-back buffer of ours.
    unsafe { back.Map(0, None, Some(&mut mapped)) }.map_err(std::io::Error::other)?;
    let (sent, got) = channel();
    let state = State {
        every: number("VICTORY_CARD_PASSES_EVERY", 150),
        burst: number("VICTORY_CARD_PASSES_FRAMES", 4),
        heap,
        back,
        mapped: mapped as usize,
        free: Mutex::new((0..BLOCKS).rev().collect()),
        lists: RwLock::default(),
        tables: Mutex::default(),
        names: Mutex::default(),
        queues: RwLock::default(),
        sent,
        pending: AtomicUsize::new(0),
    };
    if STATE.set(state).is_err() {
        return Err(std::io::Error::other("already on"));
    }
    std::thread::Builder::new().name("victory-card-passes".into()).spawn(move || write(got, file))?;
    let mut all = vec![device.as_raw()];
    if let Ok(four) = device.cast::<ID3D12Device4>()
        && four.as_raw() != device.as_raw()
    {
        all.push(four.as_raw());
    }
    for p in all {
        // SAFETY: a live device; the entries are of their methods' types (the compiler checks them).
        unsafe { shim(p, device_table) };
    }
    Ok(path)
}

/// Stamps what `queue` is sent from now on; `name` is its letter in the file.
pub(crate) fn queue(queue: &ID3D12CommandQueue, name: char) {
    let Some(s) = STATE.get() else { return };
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a live queue.
    if unsafe { queue.GetDevice(&mut device) }.is_err() {
        return;
    }
    // SAFETY: plain object creation.
    let Some(Ok(fence)) = device.map(|d| unsafe { d.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }) else { return };
    let made = Arc::new(Queue { queue: queue.clone(), fence, name, value: AtomicU64::new(0) });
    s.queues.write().unwrap_or_else(|e| e.into_inner()).push(made);
    // SAFETY: a live queue; the entry is of its method's type.
    unsafe { shim(queue.as_raw(), queue_table) };
}

/// An object's name, for the commands of its pipeline (only pipelines' are ever looked up).
pub(crate) fn named(object: Ptr, text: &str) {
    if let Some(s) = STATE.get() {
        lock(&s.names).insert(object as usize, text.to_owned());
    }
}

/// Until the guard drops, what is recorded into `list` is one command, DLSS's.
pub(crate) fn dlss(list: &ID3D12GraphicsCommandList) -> Option<Dlss> {
    STATE.get()?;
    let this = list.as_raw();
    let entry = found(this)?;
    before(this);
    lock(&entry).dlss = true;
    Some(Dlss(this as usize))
}

pub(crate) struct Dlss(usize);

impl Drop for Dlss {
    fn drop(&mut self) {
        let this = self.0 as Ptr;
        if let Some(entry) = found(this) {
            lock(&entry).dlss = false;
        }
        after(this, DLSS);
    }
}

/// Gives the object our shim of the table it has (one shim a table, shared: lists come and go by the thousand).
///
/// # Safety
/// `this` is a live COM object; `patch` puts functions of the methods' types.
unsafe fn shim(this: Ptr, patch: fn(&mut [usize; hook::SLOTS])) {
    let Some(s) = STATE.get() else { return };
    // SAFETY: the caller's object.
    let had = unsafe { hook::table(this) };
    let mut tables = lock(&s.tables);
    if let Some(&ours) = tables.get(&had) {
        // SAFETY: the shim made for this very table.
        unsafe { this.cast::<usize>().write(ours) };
        return;
    }
    if tables.values().any(|&ours| ours == had) {
        return;
    }
    // SAFETY: the caller's.
    if unsafe { hook::install(this, std::ptr::null(), patch) } {
        // SAFETY: as above.
        tables.insert(had, unsafe { hook::table(this) });
    }
}

fn found(this: Ptr) -> Option<Arc<Mutex<List>>> {
    STATE.get()?.lists.read().unwrap_or_else(|e| e.into_inner()).get(&(this as usize)).cloned()
}

fn end_query(this: Ptr, slot: u32) {
    if let Some(s) = STATE.get() {
        // SAFETY: an open list of the hooked class, our heap, a slot of a block this recording holds.
        unsafe { borrow::<ID3D12GraphicsCommandList>(this).EndQuery(&s.heap, D3D12_QUERY_TYPE_TIMESTAMP, slot) };
    }
}

/// The next slot of the recording, taking a block when the last is full. `None`: none left.
fn slot(s: &State, r: &mut Recorded) -> Option<u32> {
    if r.blocks.0.is_empty() || r.used == BLOCK {
        r.blocks.0.push(lock(&s.free).pop()?);
        r.used = 0;
    }
    let at = r.blocks.0.last().copied()? * BLOCK + r.used;
    r.used += 1;
    Some(at)
}

/// Before a command that does work: the list's first stamp.
fn before(this: Ptr) {
    let (Some(s), Some(entry)) = (STATE.get(), found(this)) else { return };
    let mut list = lock(&entry);
    if list.dlss {
        return;
    }
    list.worked = true;
    if list.skip || !list.open.blocks.0.is_empty() {
        return;
    }
    if crate::frame::current() % s.every >= s.burst {
        list.skip = true;
        return;
    }
    let Some(at) = slot(s, &mut list.open) else {
        list.skip = true;
        return;
    };
    list.open.start = at;
    end_query(this, at);
}

/// After it: its end.
fn after(this: Ptr, kind: u8) {
    let (Some(s), Some(entry)) = (STATE.get(), found(this)) else { return };
    let mut list = lock(&entry);
    if list.dlss || list.skip || list.open.blocks.0.is_empty() {
        return;
    }
    let pso = if matches!(kind, DISPATCH | INDIRECT | DRAW | MESH) { list.pso } else { 0 };
    let Some(at) = slot(s, &mut list.open) else {
        // A recording with a command left out would give its time to the next one.
        list.skip = true;
        list.open = Recorded::default();
        return;
    };
    list.open.commands.push((at, kind, pso));
    end_query(this, at);
}

fn write(got: Receiver<Sent>, mut file: std::io::BufWriter<std::fs::File>) {
    let Some(s) = STATE.get() else { return };
    let mut frequency = 0i64;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency) };
    let qpc_us = 1e6 / frequency.max(1) as f64;
    while let Ok(sent) = got.recv() {
        let queue = s.queues.read().unwrap_or_else(|e| e.into_inner()).get(sent.queue).cloned();
        let Some(queue) = queue else { continue };
        if sent.lists.is_empty() {
            let line = format!("S\t{}\t{}\t{}\t0\t{}\n", sent.unix_ms, sent.frame, queue.name, sent.unstamped);
            if let Err(error) = file.write_all(line.as_bytes()) {
                tracing::warn!(%error, id = "E-GPU-REPLAY-CARD-PASSES", "card passes: not written");
            }
            s.pending.fetch_sub(1, Ordering::Release);
            continue;
        }
        let began = std::time::Instant::now();
        // SAFETY: a live fence.
        while unsafe { queue.fence.GetCompletedValue() } < sent.value && began.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let (mut gpu, mut pc) = (0u64, 0u64);
        // SAFETY: plain queries on a live queue.
        let rate = unsafe {
            if queue.queue.GetClockCalibration(&mut gpu, &mut pc).is_err() {
                continue;
            }
            queue.queue.GetTimestampFrequency().unwrap_or(0)
        };
        // SAFETY: a plain read of the fence.
        if rate == 0 || unsafe { queue.fence.GetCompletedValue() } < sent.value {
            continue;
        }
        let at_us = |slot: u32| {
            // SAFETY: inside the mapping (a slot of a block), written by lists the fence says have run.
            let tick = unsafe { (s.mapped as *const u64).add(slot as usize).read_volatile() };
            pc as f64 * qpc_us + (tick as f64 - gpu as f64) * 1e6 / rate as f64
        };
        let mut out = format!("S\t{}\t{}\t{}\t{}\t{}\n", sent.unix_ms, sent.frame, queue.name, sent.lists.len(), sent.unstamped);
        {
            let names = lock(&s.names);
            for list in &sent.lists {
                out += &format!("L\t{:.2}\n", at_us(list.start));
                for &(slot, kind, pso) in &list.commands {
                    let name = names.get(&pso).map_or("-", String::as_str);
                    out += &format!("C\t{:.2}\t{}\t{}\n", at_us(slot), KINDS[kind as usize], name);
                }
            }
        }
        if let Err(error) = file.write_all(out.as_bytes()).and_then(|()| file.flush()) {
            tracing::warn!(%error, id = "E-GPU-REPLAY-CARD-PASSES", "card passes: not written");
        }
        drop(sent);
        s.pending.fetch_sub(1, Ordering::Release);
    }
}

/// Waits until what was sent is in the file (a run that ends by itself: the replay).
#[cfg(feature = "diagnostics")]
pub(crate) fn settle() {
    let Some(s) = STATE.get() else { return };
    let began = std::time::Instant::now();
    while s.pending.load(Ordering::Acquire) > 0 && began.elapsed().as_secs() < 10 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

macro_rules! set {
    ($t:ident, $vtbl:ident . $name:ident = $f:expr) => {{
        // The compiler checks the function's type here.
        let _ = |v: &mut $vtbl| v.$name = $f;
        $t[method!($vtbl.$name)] = $f as *const () as usize;
    }};
}

macro_rules! own {
    ($this:ident, $vtbl:ident . $name:ident) => {
        orig::<$vtbl>($this).$name
    };
}

/// A method that does work: stamped before (if first) and after.
macro_rules! timed {
    ($f:ident, $vtbl:ident . $name:ident, $kind:expr, ($($a:ident: $t:ty),*)) => {
        unsafe extern "system" fn $f(this: Ptr, $($a: $t),*) {
            before(this);
            // SAFETY: the hooked call's own arguments, to the object's own method.
            unsafe { own!(this, $vtbl.$name)(this, $($a),*) };
            after(this, $kind);
        }
    };
}

timed!(draw, ID3D12GraphicsCommandList_Vtbl.DrawInstanced, DRAW, (a: u32, b: u32, c: u32, d: u32));
timed!(draw_indexed, ID3D12GraphicsCommandList_Vtbl.DrawIndexedInstanced, DRAW, (a: u32, b: u32, c: u32, d: i32, e: u32));
timed!(dispatch, ID3D12GraphicsCommandList_Vtbl.Dispatch, DISPATCH, (x: u32, y: u32, z: u32));
timed!(dispatch_mesh, ID3D12GraphicsCommandList6_Vtbl.DispatchMesh, MESH, (x: u32, y: u32, z: u32));
timed!(indirect, ID3D12GraphicsCommandList_Vtbl.ExecuteIndirect, INDIRECT, (sig: Ptr, max: u32, args: Ptr, at: u64, count: Ptr, count_at: u64));
timed!(copy_buffer, ID3D12GraphicsCommandList_Vtbl.CopyBufferRegion, COPY, (dst: Ptr, dst_at: u64, src: Ptr, src_at: u64, len: u64));
timed!(copy_texture, ID3D12GraphicsCommandList_Vtbl.CopyTextureRegion, COPY, (dst: *const D3D12_TEXTURE_COPY_LOCATION, x: u32, y: u32, z: u32, src: *const D3D12_TEXTURE_COPY_LOCATION, part: *const D3D12_BOX));
timed!(copy_resource, ID3D12GraphicsCommandList_Vtbl.CopyResource, COPY, (dst: Ptr, src: Ptr));
timed!(write_immediate, ID3D12GraphicsCommandList2_Vtbl.WriteBufferImmediate, COPY, (n: u32, all: *const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER, modes: *const D3D12_WRITEBUFFERIMMEDIATE_MODE));
timed!(resolve, ID3D12GraphicsCommandList_Vtbl.ResolveSubresource, RESOLVE, (dst: Ptr, dst_sub: u32, src: Ptr, src_sub: u32, format: DXGI_FORMAT));
timed!(resolve_region, ID3D12GraphicsCommandList1_Vtbl.ResolveSubresourceRegion, RESOLVE, (dst: Ptr, dst_sub: u32, x: u32, y: u32, src: Ptr, src_sub: u32, part: *const windows::Win32::Foundation::RECT, format: DXGI_FORMAT, mode: D3D12_RESOLVE_MODE));
timed!(clear_depth, ID3D12GraphicsCommandList_Vtbl.ClearDepthStencilView, CLEAR, (view: D3D12_CPU_DESCRIPTOR_HANDLE, flags: D3D12_CLEAR_FLAGS, depth: f32, stencil: u8, n: u32, rects: *const windows::Win32::Foundation::RECT));
timed!(clear_target, ID3D12GraphicsCommandList_Vtbl.ClearRenderTargetView, CLEAR, (view: D3D12_CPU_DESCRIPTOR_HANDLE, color: *const f32, n: u32, rects: *const windows::Win32::Foundation::RECT));
timed!(clear_uav_uint, ID3D12GraphicsCommandList_Vtbl.ClearUnorderedAccessViewUint, CLEAR, (gpu: D3D12_GPU_DESCRIPTOR_HANDLE, cpu: D3D12_CPU_DESCRIPTOR_HANDLE, res: Ptr, values: *const u32, n: u32, rects: *const windows::Win32::Foundation::RECT));
timed!(clear_uav_float, ID3D12GraphicsCommandList_Vtbl.ClearUnorderedAccessViewFloat, CLEAR, (gpu: D3D12_GPU_DESCRIPTOR_HANDLE, cpu: D3D12_CPU_DESCRIPTOR_HANDLE, res: Ptr, values: *const f32, n: u32, rects: *const windows::Win32::Foundation::RECT));
timed!(discard, ID3D12GraphicsCommandList_Vtbl.DiscardResource, CLEAR, (res: Ptr, region: *const D3D12_DISCARD_REGION));
timed!(barrier, ID3D12GraphicsCommandList_Vtbl.ResourceBarrier, BARRIER, (n: u32, all: *const D3D12_RESOURCE_BARRIER));
timed!(enhanced_barrier, ID3D12GraphicsCommandList7_Vtbl.Barrier, BARRIER, (n: u32, all: *const D3D12_BARRIER_GROUP));
timed!(copy_rays, ID3D12GraphicsCommandList4_Vtbl.CopyRaytracingAccelerationStructure, RTCOPY, (dst: u64, src: u64, mode: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE));

unsafe extern "system" fn build_rays(
    this: Ptr,
    desc: *const D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    n: u32,
    post: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
) {
    before(this);
    // SAFETY: the hooked call's own arguments; the description is the call's.
    let kind = unsafe {
        own!(this, ID3D12GraphicsCommandList4_Vtbl.BuildRaytracingAccelerationStructure)(this, desc, n, post);
        let inputs = &(*desc).Inputs;
        if inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL {
            TOP
        } else if inputs.Flags.0 & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 != 0 {
            UPDATE
        } else {
            BUILD
        }
    };
    after(this, kind);
}

unsafe extern "system" fn set_pipeline(this: Ptr, pso: Ptr) {
    // SAFETY: the hooked call's own arguments.
    unsafe { own!(this, ID3D12GraphicsCommandList_Vtbl.SetPipelineState)(this, pso) };
    if let Some(entry) = found(this) {
        lock(&entry).pso = pso as usize;
    }
}

unsafe extern "system" fn list_reset(this: Ptr, allocator: Ptr, pso: Ptr) -> HRESULT {
    // SAFETY: the hooked call's own arguments; a reset sets the list's table pointer anew, so ours goes on again.
    let hr = unsafe {
        let hr = own!(this, ID3D12GraphicsCommandList_Vtbl.Reset)(this, allocator, pso);
        shim(this, list_table);
        hr
    };
    if let Some(entry) = found(this) {
        let mut list = lock(&entry);
        *list = List { pso: pso as usize, ..List::default() };
    }
    hr
}

unsafe extern "system" fn list_close(this: Ptr) -> HRESULT {
    if let (Some(s), Some(entry)) = (STATE.get(), found(this)) {
        let mut list = lock(&entry);
        let open = std::mem::take(&mut list.open);
        if !open.commands.is_empty() {
            for (k, &block) in open.blocks.0.iter().enumerate() {
                let count = if k + 1 == open.blocks.0.len() { open.used } else { BLOCK };
                // SAFETY: an open list, our heap and read-back buffer, slots of a block this recording holds.
                unsafe {
                    borrow::<ID3D12GraphicsCommandList>(this).ResolveQueryData(
                        &s.heap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        block * BLOCK,
                        count,
                        &s.back,
                        u64::from(block * BLOCK) * 8,
                    );
                }
            }
            list.closed = Some(open);
        }
    }
    // SAFETY: the object's own method.
    unsafe { own!(this, ID3D12GraphicsCommandList_Vtbl.Close)(this) }
}

fn list_table(t: &mut [usize; hook::SLOTS]) {
    set!(t, ID3D12GraphicsCommandList_Vtbl.Close = list_close);
    set!(t, ID3D12GraphicsCommandList_Vtbl.Reset = list_reset);
    set!(t, ID3D12GraphicsCommandList_Vtbl.SetPipelineState = set_pipeline);
    set!(t, ID3D12GraphicsCommandList_Vtbl.DrawInstanced = draw);
    set!(t, ID3D12GraphicsCommandList_Vtbl.DrawIndexedInstanced = draw_indexed);
    set!(t, ID3D12GraphicsCommandList_Vtbl.Dispatch = dispatch);
    set!(t, ID3D12GraphicsCommandList6_Vtbl.DispatchMesh = dispatch_mesh);
    // (the entry's own type takes the interfaces as options of raw pointers: the same words)
    t[method!(ID3D12GraphicsCommandList_Vtbl.ExecuteIndirect)] = indirect as *const () as usize;
    set!(t, ID3D12GraphicsCommandList_Vtbl.CopyBufferRegion = copy_buffer);
    t[method!(ID3D12GraphicsCommandList_Vtbl.CopyTextureRegion)] = copy_texture as *const () as usize;
    set!(t, ID3D12GraphicsCommandList_Vtbl.CopyResource = copy_resource);
    set!(t, ID3D12GraphicsCommandList2_Vtbl.WriteBufferImmediate = write_immediate);
    set!(t, ID3D12GraphicsCommandList_Vtbl.ResolveSubresource = resolve);
    t[method!(ID3D12GraphicsCommandList1_Vtbl.ResolveSubresourceRegion)] = resolve_region as *const () as usize;
    t[method!(ID3D12GraphicsCommandList_Vtbl.ClearDepthStencilView)] = clear_depth as *const () as usize;
    t[method!(ID3D12GraphicsCommandList_Vtbl.ClearRenderTargetView)] = clear_target as *const () as usize;
    t[method!(ID3D12GraphicsCommandList_Vtbl.ClearUnorderedAccessViewUint)] = clear_uav_uint as *const () as usize;
    t[method!(ID3D12GraphicsCommandList_Vtbl.ClearUnorderedAccessViewFloat)] = clear_uav_float as *const () as usize;
    t[method!(ID3D12GraphicsCommandList_Vtbl.DiscardResource)] = discard as *const () as usize;
    set!(t, ID3D12GraphicsCommandList_Vtbl.ResourceBarrier = barrier);
    t[method!(ID3D12GraphicsCommandList7_Vtbl.Barrier)] = enhanced_barrier as *const () as usize;
    t[method!(ID3D12GraphicsCommandList4_Vtbl.BuildRaytracingAccelerationStructure)] = build_rays as *const () as usize;
    set!(t, ID3D12GraphicsCommandList4_Vtbl.CopyRaytracingAccelerationStructure = copy_rays);
}

/// A list was made: keep it and hook it. Copy lists and bundles are left alone (their queues have no stamps of ours).
fn made(hr: HRESULT, kind: D3D12_COMMAND_LIST_TYPE, out: Out) {
    let Some(s) = STATE.get() else { return };
    if hr.is_err() || !matches!(kind, D3D12_COMMAND_LIST_TYPE_DIRECT | D3D12_COMMAND_LIST_TYPE_COMPUTE) || out.is_null() {
        return;
    }
    // SAFETY: the call succeeded, `out` holds the new list.
    let p = unsafe { *out };
    if p.is_null() {
        return;
    }
    let entry = Arc::new(Mutex::new(List::default()));
    let mut all = vec![p];
    if let Ok(list) = borrow::<ID3D12CommandList>(p).cast::<ID3D12GraphicsCommandList>()
        && list.as_raw() != p
    {
        all.push(list.as_raw());
    }
    for q in all {
        s.lists.write().unwrap_or_else(|e| e.into_inner()).insert(q as usize, entry.clone());
        // SAFETY: a live new list; the entries are of its methods' types.
        unsafe { shim(q, list_table) };
    }
}

unsafe extern "system" fn create_list(
    this: Ptr,
    nodes: u32,
    kind: D3D12_COMMAND_LIST_TYPE,
    allocator: Ptr,
    pso: Ptr,
    iid: *const GUID,
    out: Out,
) -> HRESULT {
    // SAFETY: the hooked call's own arguments.
    let hr = unsafe { own!(this, ID3D12Device_Vtbl.CreateCommandList)(this, nodes, kind, allocator, pso, iid, out) };
    made(hr, kind, out);
    hr
}

unsafe extern "system" fn create_list_closed(
    this: Ptr,
    nodes: u32,
    kind: D3D12_COMMAND_LIST_TYPE,
    flags: D3D12_COMMAND_LIST_FLAGS,
    iid: *const GUID,
    out: Out,
) -> HRESULT {
    // SAFETY: the hooked call's own arguments.
    let hr = unsafe { own!(this, ID3D12Device4_Vtbl.CreateCommandList1)(this, nodes, kind, flags, iid, out) };
    made(hr, kind, out);
    hr
}

fn device_table(t: &mut [usize; hook::SLOTS]) {
    set!(t, ID3D12Device_Vtbl.CreateCommandList = create_list);
    set!(t, ID3D12Device4_Vtbl.CreateCommandList1 = create_list_closed);
}

unsafe extern "system" fn execute(this: Ptr, n: u32, lists: *const Ptr) {
    let Some(s) = STATE.get() else { return };
    let mut stamped = Vec::new();
    let mut unstamped = 0;
    for i in 0..n as usize {
        // SAFETY: the call's `n` lists.
        let p = unsafe { *lists.add(i) };
        let Some(entry) = found(p) else { continue };
        let mut list = lock(&entry);
        // (Taken: the blocks go back when the writer has read them. A list sent again unrecorded counts as unstamped.)
        match list.closed.take() {
            Some(r) => stamped.push(r),
            None => unstamped += u32::from(list.worked),
        }
    }
    let queue = {
        let queues = s.queues.read().unwrap_or_else(|e| e.into_inner());
        queues.iter().position(|q| q.queue.as_raw() == this).map(|i| (i, queues[i].clone()))
    };
    // SAFETY: the object's own method, with the call's arguments.
    unsafe { own!(this, ID3D12CommandQueue_Vtbl.ExecuteCommandLists)(this, n, lists.cast()) };
    let Some((at, queue)) = queue else { return };
    if stamped.is_empty() && unstamped == 0 {
        return;
    }
    // (With no stamped list there is nothing to wait for; the line still says the frame is not whole.)
    let mut value = 0;
    if !stamped.is_empty() {
        value = queue.value.fetch_add(1, Ordering::AcqRel) + 1;
        // SAFETY: our fence on its queue.
        if unsafe { queue.queue.Signal(&queue.fence, value) }.is_err() {
            return;
        }
    }
    let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    s.pending.fetch_add(1, Ordering::Release);
    let sent = Sent { queue: at, value, unix_ms, frame: crate::frame::current(), lists: stamped, unstamped };
    if s.sent.send(sent).is_err() {
        s.pending.fetch_sub(1, Ordering::Release);
    }
}

fn queue_table(t: &mut [usize; hook::SLOTS]) {
    t[method!(ID3D12CommandQueue_Vtbl.ExecuteCommandLists)] = execute as *const () as usize;
}
