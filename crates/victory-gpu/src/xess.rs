//! Intel XeSS-FG (SDK 3.0.2) with XeLL, independent of DLSS Super Resolution.
//! The presenter alone owns the XeFG context and its proxy swap chain. The
//! latency hooks borrow the XeLL context through a weak reference; a sleep
//! never holds a lock used by the presenter.

mod abi;
pub mod sr;
#[cfg(test)]
mod smoke;

use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::*};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::streamline::{Planes, SnapshotLease, plan::{Camera, FFX_DEPTH_INFINITE, FFX_MOTION_VECTORS_JITTER_CANCELLATION}};

static API: OnceLock<Result<abi::Api, String>> = OnceLock::new();
static LATENCY: Mutex<Weak<Latency>> = Mutex::new(Weak::new());
static CREATE: Mutex<()> = Mutex::new(());
static LATENCY_LIVE: AtomicBool = AtomicBool::new(false);
static READY_GENERATION: AtomicU64 = AtomicU64::new(0);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
static BROKEN: AtomicBool = AtomicBool::new(false);
static SHOWN: AtomicU32 = AtomicU32::new(1);
static FG_ON_ALL: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN_ALL: AtomicU64 = AtomicU64::new(0);
static PRESENTS_ALL: AtomicU64 = AtomicU64::new(0);
static SDK_PRESENTS_ALL: AtomicU64 = AtomicU64::new(0);
static SDK_SHOWN_ALL: AtomicU64 = AtomicU64::new(0);

/// Opt-in wall-clock instrumentation. The previous live log reported only
/// a coarse "the host's Present" span, which includes queue and SDK calls.
/// Do not change queue order or wait policy based on that span alone.
pub(crate) const PRESENT_PHASES: [&str; 10] = [
    "get_backbuffer", "record_and_tag", "close_and_submit", "before_send_idle",
    "send_idle", "submit_marker_and_deadline", "sdk_present_id_and_marker",
    "dxgi_present", "return_markers", "sdk_present_status",
];

pub(crate) struct PresentTiming {
    last: Option<Instant>,
    micros: [u64; PRESENT_PHASES.len()],
}

impl PresentTiming {
    pub(crate) fn new(proxy: bool) -> Self {
        static ON: OnceLock<bool> = OnceLock::new();
        let on = proxy && *ON.get_or_init(|| std::env::var("VICTORY_XESS_PRESENT_TIMING").as_deref() == Ok("1"));
        Self { last: on.then(Instant::now), micros: [0; PRESENT_PHASES.len()] }
    }

    pub(crate) fn mark(&mut self, phase: usize) {
        if let Some(last) = self.last {
            let now = Instant::now();
            self.micros[phase] = now.duration_since(last).as_micros() as u64;
            self.last = Some(now);
        }
    }
}

#[derive(Default)]
struct PresentTimings {
    samples: u64,
    sum: [u64; PRESENT_PHASES.len()],
    max: [u64; PRESENT_PHASES.len()],
}

impl PresentTimings {
    fn record(&mut self, timing: PresentTiming, frame: u64) {
        if timing.last.is_none() { return; }
        self.samples += 1;
        for (i, micros) in timing.micros.into_iter().enumerate() {
            self.sum[i] += micros;
            self.max[i] = self.max[i].max(micros);
        }
        if self.samples >= 120 || timing.micros.iter().any(|&us| us >= 100_000) {
            let avg = self.sum.map(|us| us / self.samples);
            tracing::info!(frame, samples = self.samples, phases = ?PRESENT_PHASES, avg_us = ?avg, max_us = ?self.max,
                "XeSS-FG: present-path wall times (not GPU execution time)");
            *self = Self::default();
        }
    }
}

/// `VICTORY_XESS_FG=1`: use Intel's native proxy swap chain, not Streamline's.
/// The launcher must disable other FG, Streamline present hooking and Reflex.
pub fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("VICTORY_XESS_FG").is_ok_and(|v| v.trim() == "1"))
}

/// VICTORY_XESS_CADENCE_TRACE=1: world-only per-present evidence for
/// xess_cadence.py, at most 40,000 additional events. No input stack captures.
/// Keep the full correlation trace's admission and event budget unchanged.
pub(crate) fn cadence_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    static EVENTS: AtomicU32 = AtomicU32::new(0);
    crate::frame::xess_correlation_trace()
        || (*ON.get_or_init(|| std::env::var_os("VICTORY_XESS_CADENCE_TRACE").is_some_and(|v| v == "1"))
            && crate::pipeline::failures::world_up()
            && EVENTS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < 40_000).then_some(n + 1)).is_ok())
}

/// Opt-in only. The private snapshots' resting state depends on this
/// process-constant switch; non-private title resources never defer.
pub(crate) fn defer_tag() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_XESS_DEFER_TAG").as_deref() == Ok("1"))
}

/// Preserve the existing AUTO policy by default. Interpolate intentionally
/// disables SDK UI composition and all optional HUD copies/tags.
pub(crate) fn ui_auto() -> bool {
    static AUTO: OnceLock<bool> = OnceLock::new();
    *AUTO.get_or_init(|| match std::env::var("VICTORY_XESS_UI").as_deref() {
        Ok("interpolate") => false,
        Ok("auto") | Err(_) => true,
        Ok(value) => {
            tracing::warn!(value, "unknown VICTORY_XESS_UI; using auto");
            true
        }
    })
}

pub fn shown_per_frame() -> u32 {
    SHOWN.load(Ordering::Relaxed)
}

/// Successful base presents for which the SDK reports FG enabled, and the
/// actual number of frames it reports sending for those same presents.
pub fn presentation_totals() -> (u64, u64) {
    (FG_ON_ALL.load(Ordering::Relaxed), FG_SHOWN_ALL.load(Ordering::Relaxed))
}

/// Successful proxy base presents, those with a valid SDK frame count, and
/// the SDK's reported frames for exactly that latter set (not scanouts).
pub fn presentation_all_totals() -> (u64, u64, u64) {
    (PRESENTS_ALL.load(Ordering::Relaxed), SDK_PRESENTS_ALL.load(Ordering::Relaxed), SDK_SHOWN_ALL.load(Ordering::Relaxed))
}

fn api() -> Option<&'static abi::Api> {
    let result = API.get_or_init(|| {
        let dir = std::env::var_os("VICTORY_XESS_DIR").map_or_else(|| PathBuf::from("third_party/xess/bin"), PathBuf::from);
        let api = abi::Api::load(&dir)?;
        let (mut fg, mut ll) = (abi::Version::default(), abi::Version::default());
        // SAFETY: the two initialized output structs match the SDK's layouts.
        let versions = unsafe { ((api.version)(&mut fg), (api.ll_version)(&mut ll)) };
        // SDK 3.0.2 ships XeSS-FG 1.3.1.78 and XeLL 1.3.2.10. The
        // API reports the first three components, not the package version.
        if versions != (0, 0) || (fg.major, fg.minor, fg.patch) != (1, 3, 1) || (ll.major, ll.minor, ll.patch) != (1, 3, 2) {
            return Err(format!("unexpected SDK versions: XeSS-FG {}.{}.{}, XeLL {}.{}.{} (results {versions:?}); use XeSS SDK 3.0.2", fg.major, fg.minor, fg.patch, ll.major, ll.minor, ll.patch));
        }
        tracing::info!(fg = "1.3.1", xell = "1.3.2", "XeSS SDK 3.0.2 loaded");
        Ok(api)
    });
    match result {
        Ok(api) => Some(api),
        Err(error) => {
            static WARN: std::sync::Once = std::sync::Once::new();
            WARN.call_once(|| tracing::warn!(%error, "XeSS-FG unavailable; using native present"));
            None
        }
    }
}

fn check(code: i32, call: &'static str) -> bool {
    if code < 0 {
        tracing::warn!(code, call, "XeSS-FG API failed");
        false
    } else {
        if code != 0 {
            tracing::debug!(code, call, "XeSS-FG API warning");
        }
        true
    }
}

unsafe extern "C" fn fg_log(message: *const c_char, level: i32, _: *mut c_void) {
    if !message.is_null() {
        // SAFETY: Intel documents a NUL-terminated string valid during the callback.
        let message = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        tracing::warn!(level, %message, "XeSS-FG SDK");
    }
}

unsafe extern "C" fn ll_log(message: *const c_char, level: i32) {
    // SAFETY: XeLL supplies the same callback-lifetime string contract.
    unsafe { fg_log(message, level, std::ptr::null_mut()) };
}

struct Latency {
    api: &'static abi::Api,
    handle: abi::Handle,
    generation: u64,
    accepting: AtomicBool,
}

// SAFETY: the XeLL sleep and marker APIs are used from the simulation and
// presenting threads; an Arc holds the context until the last such call returns.
unsafe impl Send for Latency {}
// SAFETY: no Rust data in the context is mutated except through atomics; the
// SDK accepts markers at the actual stages of the application's frame.
unsafe impl Sync for Latency {}

impl Drop for Latency {
    fn drop(&mut self) {
        // SAFETY: this is the last owner; no in-flight marker or sleep can reference it.
        let code = unsafe { (self.api.ll_destroy)(self.handle) };
        if !check(code, "xellDestroyContext") || code != 0 {
            BROKEN.store(true, Ordering::Release);
        }
        // Weak::upgrade() can already fail while Drop is still running.
        // Do not admit a new context until the destroy call actually returns.
        LATENCY_LIVE.store(false, Ordering::Release);
    }
}

fn latency_for(generation: u64) -> Option<Arc<Latency>> {
    if generation == 0 || READY_GENERATION.load(Ordering::Acquire) != generation { return None; }
    LATENCY.lock().unwrap_or_else(|e| e.into_inner()).upgrade().filter(|ll| ll.generation == generation && ll.accepting.load(Ordering::Acquire))
}

/// Cheap readiness check, also an immutable identity for the latency ledger.
pub(crate) fn latency_generation() -> Option<u64> {
    let generation = READY_GENERATION.load(Ordering::Acquire);
    (generation != 0).then_some(generation)
}

pub(crate) fn latency_ready() -> bool {
    latency_generation().is_some()
}

/// Call before simulation, after the title's own limiter. Never sleep while
/// holding our latency-context lock. The same SDK ID is used by every marker
/// and tag of that frame, as assigned by the latency ledger.
#[cfg(test)]
pub(crate) fn sleep(id: u32) -> bool {
    latency_generation().is_some_and(|generation| sleep_for(generation, id))
}

pub(crate) fn sleep_for(generation: u64, id: u32) -> bool {
    let Some(ll) = latency_for(generation).filter(|_| id != 0) else { return false; };
    // SAFETY: a strong reference keeps this context alive throughout the sleep.
    let result = unsafe { (ll.api.ll_sleep)(ll.handle, id) };
    check(result, "xellSleep")
}

#[cfg(test)]
pub(crate) fn marker(id: u32, stage: u32) -> bool {
    latency_generation().is_some_and(|generation| marker_for(generation, id, stage))
}

pub(crate) fn marker_for(generation: u64, id: u32, stage: u32) -> bool {
    let Some(ll) = latency_for(generation).filter(|_| id != 0 && stage < 7) else { return false; };
    // SAFETY: a live XeLL context and a valid SDK marker enum.
    let result = unsafe { (ll.api.ll_marker)(ll.handle, id, stage) };
    check(result, "xellAddMarkerData")
}

/// All input states are host D3D12 states at the moment the presenter records
/// the tagging list. The caller keeps these objects until that list's fence.
pub(crate) struct FrameInputs<'a> {
    pub depth: (&'a ID3D12Resource, u32),
    pub motion: (&'a ID3D12Resource, u32),
    pub snapshot: Option<SnapshotLease>,
    pub camera: Camera,
    pub frame_ms: f32,
}

#[derive(Clone, Copy)]
struct History {
    frame: u64,
    sizes: [[u32; 2]; 2],
    view: crate::fg_cam::Mat,
    dispatch: Option<(u64, u64)>,
    ui: u8,
}

impl History {
    fn continues(&self, frame: u64, sizes: [[u32; 2]; 2], ui: u8, camera: &Camera) -> bool {
        !camera.reset && self.frame.checked_add(1) == Some(frame) && self.sizes == sizes && self.ui == ui && self.camera_continues(camera)
    }

    fn camera_continues(&self, camera: &Camera) -> bool {
        match (self.dispatch, camera.dispatch_view) {
            (Some((stream, dispatch)), Some(next)) => stream == next.stream && dispatch.checked_add(1) == Some(next.dispatch),
            (None, None) => camera.view.is_some_and(|views| crate::fg_cam::same(&views.previous, &self.view)),
            // The global window and the dispatch-selected record do not
            // identify the same temporal stream without further evidence.
            _ => false,
        }
    }
}

/// Declare after every proxy/backbuffer-owning field in the presenter; after
/// settling the queue and waiting for pending presents, drop those objects
/// first, then this session (XeFG before XeLL, per Intel's shutdown guide).
pub(crate) struct Session {
    api: &'static abi::Api,
    handle: abi::Handle,
    ll: Arc<Latency>,
    on: bool,
    ui: bool,
    failed: bool,
    present_id: Option<u32>,
    pending: Option<(u32, History)>,
    previous: Option<History>,
    // Deferred tags survive every failure until the context is destroyed.
    // A successfully presented pair survives until an ordered later list's
    // fence, NOT merely the tagging list's fence (which precedes Present).
    deferred: Option<SnapshotLease>,
    previous_deferred: Option<SnapshotLease>,
    previous_retained: bool,
    line: Instant,
    rendered: u64,
    reported: u64,
    sent: u64,
    misses: u64,
    timings: PresentTimings,
}

// SAFETY: the host's presenter mutex exclusively owns every XeFG call and the
// context; the XeLL context is separately reference-counted for its hooks.
unsafe impl Send for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        self.ll.accepting.store(false, Ordering::Release);
        if READY_GENERATION.compare_exchange(self.ll.generation, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            crate::frame::xess_latency_reset();
        }
        SHOWN.store(1, Ordering::Relaxed);
        // SAFETY: the caller releases swapchain references and idles the GPU
        // before dropping the session. XeLL is still held by this session.
        let code = unsafe { (self.api.destroy)(self.handle) };
        if !check(code, "xefgSwapChainDestroy") || code != 0 {
            // A refused destroy can leave the proxy referring to XeLL. Keep
            // that context and the process-pinned DLLs alive, and never make
            // a second proxy in this process.
            BROKEN.store(true, Ordering::Release);
            std::mem::forget(Arc::clone(&self.ll));
            // The refused destroy may still refer to these private inputs.
            // Never let the pool reuse them in this process.
            if let Some(lease) = self.deferred.take() { std::mem::forget(lease); }
            if let Some(lease) = self.previous_deferred.take() { std::mem::forget(lease); }
        } else {
            self.deferred = None;
            self.previous_deferred = None;
        }
        crate::streamline::xess_snapshot_teardown();
    }
}

/// Process-wide adapter usage, not an allocation attribution to the SDK.
fn memory_stats(device: &ID3D12Device, factory: &IDXGIFactory2) -> Option<[[u64; 2]; 2]> {
    let factory: IDXGIFactory4 = factory.cast().ok()?;
    // SAFETY: query the device's actual adapter and both memory segments.
    unsafe {
        let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()?;
        let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local).ok()?;
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared).ok()?;
        Some([[local.Budget, local.CurrentUsage], [shared.Budget, shared.CurrentUsage]])
    }
}

/// Make the XeFG swap chain directly from its description. The native chain
/// does not exist yet, so a failed initialization can fall back to DXGI without
/// transferring or invalidating a caller-owned COM reference.
pub(crate) fn create_swapchain(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    factory: &IDXGIFactory2,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<(IDXGISwapChain3, Session)> {
    if !asked() || BROKEN.load(Ordering::Acquire) { return None; }
    let _creation = CREATE.lock().unwrap_or_else(|e| e.into_inner());
    if BROKEN.load(Ordering::Acquire) { return None; }
    let api = api()?;
    if LATENCY_LIVE.load(Ordering::Acquire) {
        tracing::warn!("XeSS-FG: previous latency context still alive; using native present");
        return None;
    }
    let before = memory_stats(device, factory);
    let snapshots_before = crate::streamline::xess_snapshot_bytes();
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    if generation == 0 {
        BROKEN.store(true, Ordering::Release);
        return None;
    }
    let mut ll_handle = std::ptr::null_mut();
    // SAFETY: native device lives beyond the context; SDK writes a handle to ll_handle.
    let ll_result = unsafe { (api.ll_create)(device.as_raw(), &mut ll_handle) };
    if !check(ll_result, "xellD3D12CreateContext") || ll_handle.is_null() {
        tracing::warn!("XeLL: native device/driver is unsupported or context creation failed");
        return None;
    }
    LATENCY_LIVE.store(true, Ordering::Release);
    let ll = Arc::new(Latency { api, handle: ll_handle, generation, accepting: AtomicBool::new(false) });
    // SAFETY: callback has no borrowed user data and lives for the process.
    check(unsafe { (api.ll_log)(ll_handle, 2, ll_log) }, "xellSetLoggingCallback");
    let sleep_mode = abi::SleepParams { minimum_interval_us: 0, flags: 1 };
    // SAFETY: low latency enabled; no second frame limiter or boost.
    if !check(unsafe { (api.ll_set_sleep)(ll_handle, &sleep_mode) }, "xellSetSleepMode") { return None; }
    let mut handle = std::ptr::null_mut();
    // SAFETY: native device and writable output handle.
    if !check(unsafe { (api.create)(device.as_raw(), &mut handle) }, "xefgSwapChainD3D12CreateContext") || handle.is_null() { return None; }
    // From here on, all early exits destroy XeFG first and XeLL second.
    let session = Session { api, handle, ll, on: false, ui: false, failed: false, present_id: None, pending: None, previous: None,
        deferred: None, previous_deferred: None, previous_retained: false, line: Instant::now(), rendered: 0, reported: 0, sent: 0, misses: 0,
        timings: PresentTimings::default() };
    // SAFETY: callback and contexts live until destruction.
    check(unsafe { (api.fg_log)(handle, 2, fg_log, std::ptr::null_mut()) }, "xefgSwapChainSetLoggingCallback");
    // SAFETY: both live contexts, retained in session in dependency order.
    if !check(unsafe { (api.set_latency)(handle, ll_handle) }, "xefgSwapChainSetLatencyReduction") { return None; }
    let mut props = abi::Properties::default();
    // SAFETY: the SDK fills a version-matched properties structure.
    if !check(unsafe { (api.properties)(handle, &mut props) }, "xefgSwapChainGetProperties") || props.max_interpolations == 0 { return None; }
    // Only 2x is exposed: 3x/4x is Intel Arc-only on this SDK. The title's
    // captured FFX flags 0x29 describe reversed depth and non-jittered MV;
    // tag_frame refuses different conventions instead of misinterpreting them.
    let params = abi::InitParams { flags: abi::INVERTED_DEPTH, max_interpolated: 1, creation_node_mask: 1, visible_node_mask: 1, ..Default::default() };
    // SAFETY: no existing chain for hwnd; native queue and factory live during
    // initialization, and the queue outlives the proxy. Fullscreen desc is null.
    if !check(unsafe { (api.init)(handle, hwnd, desc, std::ptr::null_mut(), queue.as_raw(), factory.as_raw(), &params) }, "xefgSwapChainD3D12InitFromSwapChainDesc") { return None; }
    let mut raw = std::ptr::null_mut();
    // SAFETY: the IID names the exact COM interface returned with an owned reference.
    let result = unsafe { (api.swapchain)(handle, &IDXGISwapChain3::IID, &mut raw) };
    if raw.is_null() { check(result, "xefgSwapChainD3D12GetSwapChainPtr"); return None; }
    // SAFETY: the non-null output is the owned interface requested above.
    let chain = unsafe { IDXGISwapChain3::from_raw(raw) };
    if !check(result, "xefgSwapChainD3D12GetSwapChainPtr") { return None; }
    let after = memory_stats(device, factory);
    let snapshots_after = crate::streamline::xess_snapshot_bytes();
    // No publication lock while taking the frame ledger's lock. The new
    // generation is still invisible to input/simulation hooks.
    crate::frame::xess_latency_reset();
    *LATENCY.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&session.ll);
    session.ll.accepting.store(true, Ordering::Release);
    READY_GENERATION.store(generation, Ordering::Release);
    tracing::info!(max_supported = props.max_interpolations, deferred = defer_tag(), ui_auto = ui_auto(), generation,
        sdk_buffer_heap_bytes = props.buffer_heap_size, sdk_texture_heap_bytes = props.texture_heap_size,
        sdk_constant_buffer_bytes = props.constant_buffer_size, sdk_descriptors = props.descriptors,
        dxgi_budget_usage_before = ?before, dxgi_budget_usage_after = ?after,
        snapshot_allocation_logical_before = ?snapshots_before, snapshot_allocation_logical_after = ?snapshots_after,
        "XeSS-FG 2x proxy ready; SDK requirements and process DXGI usage (local, nonlocal; bytes)");
    Some((chain, session))
}

fn covers(resource: &ID3D12Resource, size: [u32; 2], exact: bool) -> bool {
    // SAFETY: caller retains the resource while recording.
    let d = unsafe { resource.GetDesc() };
    !size.contains(&0) && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.SampleDesc.Count == 1 && d.DepthOrArraySize == 1
        && if exact { d.Width == u64::from(size[0]) && d.Height == size[1] } else { d.Width >= u64::from(size[0]) && d.Height >= size[1] }
}

fn color_matches(resource: &ID3D12Resource, size: [u32; 2], format: DXGI_FORMAT) -> bool {
    // SAFETY: caller retains the resource during the call.
    covers(resource, size, true) && unsafe { resource.GetDesc() }.Format == format
}

fn constants(camera: Camera, frame_ms: f32, reset: bool) -> Option<abi::FrameConstants> {
    // XeFG takes pixel motion vectors with scale (not the NDC scale used by
    // Streamline). The FFX scale multiplies stored vectors into render pixels.
    if !camera.depth_inverted() || camera.flags & FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0 || camera.motion_size() != camera.render {
        return None;
    }
    let view = if let Some(dispatch) = camera.dispatch_view { dispatch.current } else { camera.view.filter(|v| v.told_apart)?.current };
    if camera.render.contains(&0) || !view.iter().flatten().all(|v| v.is_finite()) || crate::fg_cam::pose(&view).is_none()
        || !camera.jitter.iter().all(|v| v.is_finite() && v.abs() <= 0.5)
        || !camera.motion_scale.iter().all(|v| v.is_finite() && *v != 0.0) {
        return None;
    }
    let c = camera.planes_in_order();
    if !(c.near.is_finite() && c.near > 0.0 && c.far > c.near && c.fov_y > 0.0 && c.fov_y < std::f32::consts::PI) { return None; }
    let (projection, inverse) = crate::fg_cam::projection(c.fov_y, c.render[0] as f32 / c.render[1] as f32, c.near, c.far, true, c.flags & FFX_DEPTH_INFINITE != 0);
    if !projection.iter().chain(&inverse).flatten().all(|v| v.is_finite()) { return None; }
    Some(abi::FrameConstants { view, projection, jitter: c.jitter, motion_scale: c.motion_scale, reset_history: u32::from(reset || c.reset), frame_ms: if frame_ms.is_finite() && frame_ms > 0.0 { frame_ms } else { 0.0 } })
}

impl Session {
    pub(crate) fn record_present_timing(&mut self, timing: PresentTiming, frame: u64) {
        self.timings.record(timing, frame);
    }

    fn tag(&self, list: &ID3D12GraphicsCommandList, id: u32, kind: u32, resource: (&ID3D12Resource, u32), size: [u32; 2], deferred: bool) -> bool {
        // XeFG's HUD-less copy uses legacy COPY_SOURCE barriers internally.
        // A wider read state, or our private slot's COPY_DEST, is not that
        // exact state. Restore the caller's state even on a refused tag.
        let old = D3D12_RESOURCE_STATES(resource.1 as i32);
        let bracket = kind == abi::HUDLESS && !deferred && old != D3D12_RESOURCE_STATE_COPY_SOURCE;
        if bracket {
            // SAFETY: the ordered open present list owns the tagged colour;
            // its exact incoming state was restored by the presenter.
            unsafe { list.ResourceBarrier(&[crate::host::transition(resource.0, old, D3D12_RESOURCE_STATE_COPY_SOURCE)]) };
        }
        let state = if bracket { D3D12_RESOURCE_STATE_COPY_SOURCE } else { old };
        let data = abi::ResourceData { kind, validity: if deferred { abi::UNTIL_NEXT_PRESENT } else { abi::ONLY_NOW },
            base: [0; 2], size, resource: resource.0.as_raw(), state: state.0 };
        // SAFETY: direct list is open; resource lives through the copy list's
        // fence. ONLY_NOW records a GPU copy in this list before later title
        // writes, and Intel transitions from/to the incoming state itself.
        // UNTIL_NEXT_PRESENT uses the SDK's documented null-list path.
        // Its private resource is retained by Session even if tagging fails.
        let result = unsafe { (self.api.tag_resource)(self.handle, if deferred { std::ptr::null_mut() } else { list.as_raw() }, id, &data) };
        if bracket {
            // SAFETY: ONLY_NOW restores its incoming state; our barrier
            // restores the state that the following host/title work expects.
            unsafe { list.ResourceBarrier(&[crate::host::transition(resource.0, D3D12_RESOURCE_STATE_COPY_SOURCE, old)]) };
        }
        check(result, "xefgSwapChainD3D12TagFrameResource") && result == 0
    }

    /// Called on the next present list before it is sent. Keep the previous
    /// matching Present's inputs through a fence placed behind its GPU work.
    /// The session itself still holds them until this Present succeeds.
    pub(crate) fn retain_previous_snapshot(&mut self, list: &crate::host::HostList) {
        self.previous_retained = self.previous_deferred.is_some();
        if let Some(lease) = &self.previous_deferred {
            lease.retain_for_list(list);
        }
    }

    /// On the ordered present list after its source states are restored and
    /// before it closes. No source data is held across another frame: XeFG
    /// records the necessary copies into that list, on the same direct queue.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tag_frame(&mut self, frame: u64, id: u32, list: &ID3D12GraphicsCommandList, inputs: Option<FrameInputs<'_>>, planes: Planes<'_>, hudless: Option<(&ID3D12Resource, u32)>, format: DXGI_FORMAT) -> bool {
        self.pending = None;
        if self.failed || self.present_id.is_some() { return false; }
        if self.deferred.is_some() || (self.previous_deferred.is_some() && !self.previous_retained) {
            self.fail();
            return false;
        }
        let Some(inputs) = inputs.filter(|_| id != 0) else { return false; };
        let c = inputs.camera;
        if !covers(inputs.depth.0, c.render, false) || !covers(inputs.motion.0, c.render, false) || planes.size.contains(&0) { return false; }
        // UI extraction is optional. Only pass matching output-sized planes
        // in the back buffer's colour space, never scaled or HDR-converted ones.
        let separate = planes.overlay.filter(|(ui, _)| ui_auto() && !planes.hdr_blend && color_matches(planes.base.0, planes.size, format) && color_matches(ui, planes.size, format));
        let hudless = hudless.filter(|(color, _)| ui_auto() && !planes.hdr_blend && color_matches(color, planes.size, format));
        // AUTO selects different modes for one/two optional textures. A
        // change of mode must reset history even when composition stays on.
        let ui = if separate.is_some() { 2 } else if hudless.is_some() { 1 } else { 0 };
        let sizes = [c.render, planes.size];
        // XeFG retains its own previous view. For dispatch-certified views,
        // compare the actual dispatch stream and ordinal instead of the
        // title's global updater history, which can advance independently.
        let reset = self.previous.is_none_or(|prev| !prev.continues(frame, sizes, ui, &c));
        let Some(constants) = constants(c, inputs.frame_ms, reset) else { return false; };
        if cadence_trace() {
            tracing::info!(target: "victory_gpu::xess::correlation", frame, id, ui, reset, camera_reset = c.reset,
                previous_frame = self.previous.map(|p| p.frame), view_continuous = self.previous.is_some_and(|p| p.camera_continues(&c)),
                dispatch_verified = c.dispatch_view.is_some(),
                "tag history");
        }
        // Intel's sample enables FG before tagging and only tags while it
        // is enabled; OFF marks history for cleanup at the next enable.
        // Change the UI state before recording the SDK resource copies.
        if self.ui != (ui != 0) {
            // SAFETY: presenter exclusively owns the context.
            let result = unsafe { (self.api.set_ui)(self.handle, u32::from(ui != 0)) };
            if !check(result, "xefgSwapChainSetUiCompositionState") || result != 0 {
                self.fail();
                return false;
            }
            self.ui = ui != 0;
        }
        if !self.enabled(true) { return false; }
        // SAFETY: initialized constants, with row-major view/projection and the exact same ID as the tags.
        let result = unsafe { (self.api.tag_constants)(self.handle, id, &constants) };
        if !check(result, "xefgSwapChainTagFrameConstants") || result != 0 { return false; }
        self.deferred = inputs.snapshot.filter(|lease| defer_tag() && lease.matches(inputs.depth, inputs.motion));
        let deferred = self.deferred.is_some();
        let tagged = self.tag(list, id, abi::DEPTH, inputs.depth, c.render, deferred)
            && self.tag(list, id, abi::MOTION, inputs.motion, c.render, deferred)
            && if let Some(overlay) = separate {
                self.tag(list, id, abi::HUDLESS, planes.base, planes.size, false)
                    && self.tag(list, id, abi::UI, overlay, planes.size, false)
            } else if let Some(color) = hudless {
                self.tag(list, id, abi::HUDLESS, color, planes.size, false)
            } else { true };
        if !tagged {
            // A partial deferred tag can retain a reference. The SDK has
            // no cancel-tag operation; do not recycle the pair or proxy.
            if deferred { self.fail(); }
            return false;
        }
        self.pending = Some((id, History { frame, sizes, view: constants.view, dispatch: c.dispatch_view.map(|d| (d.stream, d.dispatch)), ui }));
        true
    }

    fn enabled(&mut self, on: bool) -> bool {
        if self.on == on { return true; }
        // SAFETY: presenter has exclusive use of the context.
        let result = unsafe { (self.api.set_enabled)(self.handle, u32::from(on)) };
        if !check(result, "xefgSwapChainSetEnabled") || result != 0 {
            self.fail();
            return false;
        }
        self.on = on;
        if !on { SHOWN.store(1, Ordering::Relaxed); }
        true
    }

    fn fail(&mut self) {
        self.failed = true;
        self.pending = None;
        self.previous = None;
        self.ll.accepting.store(false, Ordering::Release);
        if READY_GENERATION.compare_exchange(self.ll.generation, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            crate::frame::xess_latency_reset();
        }
        BROKEN.store(true, Ordering::Release);
        SHOWN.store(1, Ordering::Relaxed);
    }

    /// A failed control transition cannot establish the actual SDK state.
    /// Release the proxy after settling the queue and fall back to native DXGI.
    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    /// Called after the tagged list was submitted and immediately before
    /// Present. Returning false means the caller must skip Present (we could
    /// not establish a valid present ID or safely turn off interpolation).
    pub(crate) fn present_begins(&mut self, id: u32, tagged: bool) -> bool {
        if self.failed { return false; }
        let valid = tagged && self.pending.is_some_and(|(tag_id, _)| tag_id == id);
        if id == 0 || self.present_id.is_some() {
            self.fail();
            return false;
        }
        // SAFETY: no other Present call can intervene; the ID names this frame only.
        let result = unsafe { (self.api.set_present_id)(self.handle, id) };
        if !check(result, "xefgSwapChainSetPresentId") || result != 0 {
            self.fail();
            return false;
        }
        self.present_id = Some(id);
        if valid && self.on { return true; }
        self.disable_for_present(id)
    }

    /// A late XeLL marker failure is handled without setting the same present
    /// ID twice. The proxy may present the rendered frame only if OFF succeeds.
    pub(crate) fn disable_for_present(&mut self, id: u32) -> bool {
        if self.failed || self.present_id != Some(id) {
            self.fail();
            return false;
        }
        self.pending = None;
        self.previous = None;
        self.enabled(false)
    }

    /// SDK reports submitted presentation count, not a measurement of display
    /// scanouts. Never report generated frames from a failed or occluded Present.
    pub(crate) fn present_ends(&mut self, id: u32, present_ok: bool) {
        if present_ok { PRESENTS_ALL.fetch_add(1, Ordering::Relaxed); }
        let matched = self.present_id.take() == Some(id);
        if present_ok && matched && !self.failed {
            if self.previous_deferred.is_some() && !self.previous_retained {
                self.fail();
            } else {
                self.previous_deferred = self.deferred.take();
            }
        } else if self.deferred.is_some() || self.previous_deferred.is_some() {
            // No proof the matching present consumed the resource. Keep
            // both leases until the settled proxy is destroyed.
            self.fail();
        }
        self.previous_retained = false;
        let history = self.pending.take().filter(|(tag_id, _)| *tag_id == id).map(|(_, history)| history);
        self.previous = if present_ok && matched && self.on && !self.failed { history } else { None };
        if !present_ok || !matched || self.failed { SHOWN.store(1, Ordering::Relaxed); return; }
        let mut status = abi::PresentStatus::default();
        // SAFETY: status is queried after this Present returned, with exclusive context use.
        let code = unsafe { (self.api.last_status)(self.handle, &mut status) };
        if cadence_trace() {
            tracing::info!(target: "victory_gpu::xess::correlation", id, code, result = status.fg_result,
                enabled = status.fg_enabled, frames = status.frames_presented, requested = self.on, "SDK present status");
        }
        // A positive SDK result can still carry a valid status (history
        // reset/resize warnings are expected); code 5 specifically means
        // that no status exists and must not be counted as zero frames.
        let status_available = code >= 0 && code != 5;
        let reported = status_available && (1..=2).contains(&status.frames_presented);
        // Do not assume history was accepted when the SDK reports no
        // status, a frame-ID mismatch or incompatible resource sizes.
        // TOO_FEW_FRAMES (3) is normal during history bootstrap, so it
        // must NOT cause a perpetual reset loop.
        if !reported || matches!(code, 4 | 6) || matches!(status.fg_result, 4 | 6) {
            self.previous = None;
        }
        if reported {
            SDK_PRESENTS_ALL.fetch_add(1, Ordering::Relaxed);
            SDK_SHOWN_ALL.fetch_add(u64::from(status.frames_presented), Ordering::Relaxed);
            if status.fg_enabled != 0 {
                FG_ON_ALL.fetch_add(1, Ordering::Relaxed);
                FG_SHOWN_ALL.fetch_add(u64::from(status.frames_presented), Ordering::Relaxed);
            }
        }
        let count = if reported && status.fg_enabled != 0 && self.on { status.frames_presented } else { 1 };
        if status_available && status.fg_enabled == 0 && self.on {
            // The proxy can turn FG off itself (e.g. fullscreen exclusive).
            // Re-establish its actual state before next frame's tag calls.
            self.on = false;
            self.previous = None;
        }
        if code < 0 || (status_available && status.fg_result < 0) {
            self.previous = None;
            self.misses += 1;
            check(code, "xefgSwapChainGetLastPresentStatus");
            if status_available { check(status.fg_result, "XeSS-FG interpolation"); }
            // Device/driver errors cannot safely be repaired by resubmitting
            // another set of inputs against the same failed proxy.
            if matches!(code, -5 | -6 | -8 | -17) || (status_available && matches!(status.fg_result, -5 | -6 | -8 | -17)) {
                self.fail();
            }
        }
        SHOWN.store(if self.failed { 1 } else { count }, Ordering::Relaxed);
        self.rendered += 1;
        if reported {
            self.reported += 1;
            self.sent += u64::from(status.frames_presented);
        }
        let elapsed = self.line.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            tracing::info!(target: "victory_gpu::xess::present", rendered = self.rendered, sdk_reported = self.reported, sent = self.sent, generated = self.sent.saturating_sub(self.reported), errors = self.misses, base_fps = self.rendered as f64 / elapsed, sent_fps = self.sent as f64 / elapsed, "XeSS-FG: rendered frames and SDK-reported frames sent for presentation");
            self.rendered = 0;
            self.reported = 0;
            self.sent = 0;
            self.misses = 0;
            self.line = Instant::now();
        }
    }

    /// The proxy supports ResizeBuffers; the presenter must wait for all work
    /// and release backbuffer references before resizing. Disabling clears
    /// history, and the next tagged frame explicitly resets it.
    pub(crate) fn resizing(&mut self) -> bool {
        self.pending = None;
        self.previous = None;
        self.present_id = None;
        if self.failed { return false; }
        self.enabled(false)
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use crate::fg_cam::{IDENTITY, Views};
    use crate::streamline::plan::DispatchView;

    fn camera() -> Camera {
        Camera { jitter: [0.0; 2], motion_scale: [1.0; 2], render: [1280, 720], output: [2560, 1440],
            near: 0.1, far: 100.0, fov_y: 1.0, reset: false, flags: crate::streamline::plan::FFX_DEPTH_INVERTED,
            view: None, dispatch_view: Some(DispatchView { current: IDENTITY, stream: 2, dispatch: 5 }) }
    }

    #[test]
    fn certified_history_requires_the_same_contiguous_dispatch_and_present() {
        let mut c = camera();
        let sizes = [c.render, c.output];
        let h = History { frame: 7, sizes, view: IDENTITY, dispatch: Some((2, 4)), ui: 0 };
        assert!(h.continues(8, sizes, 0, &c));
        assert!(!h.continues(9, sizes, 0, &c));
        assert!(!h.continues(8, [[1, 1], c.output], 0, &c));
        assert!(!h.continues(8, sizes, 1, &c));
        c.reset = true;
        assert!(!h.continues(8, sizes, 0, &c));
        c.reset = false;
        c.dispatch_view.as_mut().unwrap().dispatch = 6;
        assert!(!h.continues(8, sizes, 0, &c));
        c.dispatch_view.as_mut().unwrap().dispatch = 5;
        c.dispatch_view.as_mut().unwrap().stream = 3;
        assert!(!h.continues(8, sizes, 0, &c));
        c.dispatch_view = None;
        c.view = Some(Views { current: IDENTITY, previous: IDENTITY, told_apart: true });
        assert!(!h.continues(8, sizes, 0, &c));
        let legacy = History { dispatch: None, ..h };
        assert!(legacy.continues(8, sizes, 0, &c));
        c.view.as_mut().unwrap().previous[3][0] = 1.0;
        assert!(!legacy.continues(8, sizes, 0, &c));
    }

    #[test]
    fn constants_use_certified_current_without_an_invented_previous_view() {
        let mut c = camera();
        c.dispatch_view.as_mut().unwrap().current[3][0] = 3.0;
        let constants = constants(c, 20.0, false).expect("certified current camera");
        assert_eq!(constants.view[3][0], 3.0);
        assert_eq!(constants.reset_history, 0);
    }
}
