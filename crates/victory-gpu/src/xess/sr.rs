//! Native XeSS Super Resolution, independent of XeSS-FG and NGX.
//! No vendor DLL is loaded until explicitly requested. The caller owns all
//! resource barriers and retains each Feature on every recorded list's fence.
mod abi;
#[cfg(test)]
mod smoke;

use crate::dlss::{Create, Inputs};
use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicU64, Ordering}};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
use windows::core::Interface;

static API: OnceLock<Result<abi::Api, String>> = OnceLock::new();
// The SDK explicitly is not thread-safe and recommends all calls on the
// initialization thread. THIN has multiple recorder threads, so a mutex
// alone is not sufficient. Every native SDK call runs on a single dedicated
// thread. A zero-capacity rendezvous bounds the queue; caller waits before
// touching its command list again. The executor never takes host locks.
type Request = Box<dyn FnOnce() + Send + 'static>;
fn on_sdk<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    static SERVICE: OnceLock<Result<std::sync::mpsc::SyncSender<Request>, String>> = OnceLock::new();
    let service = SERVICE.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::sync_channel::<Request>(0);
        std::thread::Builder::new().name("victory-xess-sr".into()).spawn(move || {
            while let Ok(request) = receive.recv() { request(); }
        }).map_err(|e| format!("XeSS-SR executor: {e}"))?;
        Ok(send)
    }).as_ref().map_err(Clone::clone)?;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    service.send(Box::new(move || { let _ = send.send(f()); }))
        .map_err(|_| "XeSS-SR executor stopped before request".to_string())?;
    receive.recv().map_err(|_| "XeSS-SR executor stopped during request".to_string())
}

pub fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("VICTORY_XESS_SR").is_ok_and(|v| v.trim() == "1"))
}

fn api() -> Result<&'static abi::Api, String> {
    API.get_or_init(|| {
        let dir = std::env::var_os("VICTORY_XESS_DIR").map_or_else(|| PathBuf::from("third_party/xess/bin"), PathBuf::from);
        let api = abi::Api::load(&dir)?;
        let mut version = abi::Version::default();
        // SAFETY: exact SDK ABI and writable version structure.
        check(unsafe { (api.version)(&mut version) }, "xessGetVersion")?;
        if (version.major, version.minor, version.patch) != (2, 0, 2) {
            return Err(format!("unexpected XeSS-SR API {}.{}.{}", version.major, version.minor, version.patch));
        }
        Ok(api)
    }).as_ref().map_err(Clone::clone)
}

fn check(result: i32, operation: &str) -> Result<(), String> {
    if result < 0 {
        Err(format!("XeSS-SR {operation}: {result}"))
    } else {
        if result != 0 { tracing::warn!(result, operation, "XeSS-SR SDK warning"); }
        Ok(())
    }
}

unsafe extern "C" fn log(message: *const c_char, level: i32) {
    if !message.is_null() {
        // SAFETY: the callback receives a NUL-terminated string valid until return.
        let message = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        tracing::warn!(level, %message, "XeSS-SR SDK");
    }
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quality {
    UltraPerformance = 100, Performance = 101, Balanced = 102, Quality = 103,
    UltraQuality = 104, UltraQualityPlus = 105, Aa = 106,
}
impl Quality {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "ultraperformance" | "ultra-performance" => Self::UltraPerformance,
            "performance" => Self::Performance,
            "balanced" => Self::Balanced,
            "quality" => Self::Quality,
            "ultraquality" | "ultra-quality" => Self::UltraQuality,
            "ultraqualityplus" | "ultra-quality-plus" => Self::UltraQualityPlus,
            "aa" | "native" | "dlaa" => Self::Aa,
            _ => return None,
        })
    }
}
const QUALITIES: [Quality; 7] = [Quality::Aa, Quality::UltraQualityPlus, Quality::UltraQuality, Quality::Quality, Quality::Balanced, Quality::Performance, Quality::UltraPerformance];

#[derive(Clone, Copy, Debug)]
struct Range {
    optimal: [u32; 2],
    min: [u32; 2],
    max: [u32; 2],
}
impl Range {
    fn contains(self, size: [u32; 2], output: [u32; 2]) -> bool {
        if size.contains(&0) || output.contains(&0) { return false; }
        // Allow at most one input pixel of rounding of the output aspect
        // ratio. The SDK requires matching aspect ratios, not cropped inputs.
        let lhs = u64::from(size[0]) * u64::from(output[1]);
        let rhs = u64::from(size[1]) * u64::from(output[0]);
        lhs.abs_diff(rhs) <= u64::from(output[0].max(output[1]))
            && (0..2).all(|i| (self.min[i]..=self.max[i]).contains(&size[i]))
    }
}

struct Context {
    api: &'static abi::Api,
    // Only the executor dereferences this context address. No raw-pointer
    // Send assertion is required; it is owned until DestroyContext.
    handle: usize,
    _device: ID3D12Device,
}
impl Context {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let native = device.clone();
        let (api, handle) = on_sdk(move || -> Result<_, String> {
            let api = api()?;
            let mut handle = std::ptr::null_mut();
            // SAFETY: real device, writable output handle; every SDK call
            // runs exclusively on this same executor.
            check(unsafe { (api.create)(native.as_raw(), &mut handle) }, "xessD3D12CreateContext")?;
            if handle.is_null() { return Err("XeSS-SR returned no context".into()); }
            // SAFETY: live context, static callback lifetime.
            let result = unsafe {
                check((api.logging)(handle, 2, log), "xessSetLoggingCallback")
                    .and_then(|()| check((api.driver)(handle), "xessIsOptimalDriver"))
            };
            if let Err(error) = result {
                // SAFETY: freshly created, no GPU work references it.
                let _ = unsafe { (api.destroy)(handle) };
                return Err(error);
            }
            Ok((api, handle as usize))
        })??;
        Ok(Self { api, handle, _device: device.clone() })
    }
    fn range(&self, output: [u32; 2], quality: Quality) -> Result<Range, String> {
        if output.contains(&0) { return Err("zero XeSS-SR output".into()); }
        let (api, handle) = (self.api, self.handle);
        on_sdk(move || {
            let mut r = Range { optimal: [0; 2], min: [0; 2], max: [0; 2] };
            // SAFETY: context and all resolution structures valid throughout.
            check(unsafe { (api.optimal)(handle as abi::Handle, &output, quality as i32, &mut r.optimal, &mut r.min, &mut r.max) }, "xessGetOptimalInputResolution")?;
            if !r.contains(r.optimal, output) { return Err(format!("invalid XeSS-SR size range {r:?} for {output:?}")); }
            Ok(r)
        })?
    }
}
impl Drop for Context {
    fn drop(&mut self) {
        let (api, handle) = (self.api, self.handle);
        // SAFETY: caller's list leases outlive GPU work using this context;
        // probe contexts never record work. Executor excludes other SDK calls.
        let result = on_sdk(move || check(unsafe { (api.destroy)(handle as abi::Handle) }, "xessDestroyContext")).and_then(|r| r);
        if let Err(error) = result {
            // Do not let an undestroyed SDK context retain a stale device.
            std::mem::forget(self._device.clone());
            tracing::warn!(%error, "XeSS-SR context destruction failed");
        }
    }
}

pub fn available() -> Result<(), String> {
    // Preflight only; never cache "no host" before startup has created it.
    let host = crate::host::host().ok_or("there is no host GPU")?;
    static PROBE: OnceLock<Result<(), String>> = OnceLock::new();
    PROBE.get_or_init(|| Context::new(&host.device).map(drop)).clone()
}

type Ranges = Vec<(Quality, Range)>;
fn ranges(output: [u32; 2]) -> Result<Ranges, String> {
    static CACHE: Mutex<Option<HashMap<[u32; 2], Ranges>>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(values) = cache.get(&output) { return Ok(values.clone()); }
    let host = crate::host::host().ok_or("there is no host GPU")?;
    let ctx = Context::new(&host.device)?;
    let values: Vec<_> = QUALITIES.into_iter().filter_map(|q| ctx.range(output, q).ok().map(|r| (q, r))).collect();
    if values.is_empty() { return Err(format!("XeSS-SR has no valid quality settings for {output:?}")); }
    // Bounded per-process size cache, not a cache of GPU resources.
    if cache.len() >= 32 { cache.clear(); }
    cache.insert(output, values.clone());
    Ok(values)
}
fn select(values: &[(Quality, Range)], render: [u32; 2], output: [u32; 2], explicit: Option<Quality>) -> Result<(Quality, Range), String> {
    values.iter().copied().filter(|(q, r)| explicit.is_none_or(|e| e == *q) && r.contains(render, output))
        .min_by_key(|(_, r)| u64::from(r.optimal[0].abs_diff(render[0])) + u64::from(r.optimal[1].abs_diff(render[1])))
        .ok_or_else(|| format!("XeSS-SR has no SDK-supported quality range for {render:?} -> {output:?} (requested {explicit:?})"))
}
fn explicit_quality() -> Result<Option<Quality>, String> {
    match std::env::var("VICTORY_XESS_SR_QUALITY") {
        Ok(v) if !v.trim().is_empty() => Quality::from_name(&v).map(Some).ok_or_else(|| format!("unknown XeSS-SR quality {v:?}")),
        _ => Ok(None),
    }
}
pub fn optimal(output: [u32; 2], quality: Quality) -> Result<[u32; 2], String> {
    ranges(output)?.iter().find(|(q, _)| *q == quality).map(|(_, r)| r.optimal)
        .ok_or_else(|| format!("XeSS-SR quality {quality:?} unsupported for {output:?}"))
}
pub fn validate_size(render: [u32; 2], output: [u32; 2]) -> Result<(), String> {
    select(&ranges(output)?, render, output, explicit_quality()?).map(|_| ())
}

struct History {
    previous: Option<(u64, u64)>,
    // Unlike previous (temporal history), the dispatch high-water mark
    // survives skipped/invalid frames. An older parallel recording must
    // never advance the SDK's internal history ping-pong state.
    recorded: Option<u64>,
    serial: u64,
    poisoned: bool,
}

/// SDK temporal state advances at recording time. A token follows the
/// recording until reset and is consumed in actual host submission order.
/// A missing, reversed or repeated recording must not reach the GPU.
pub struct Submission {
    submitted: Arc<AtomicU64>,
    serial: u64,
}

impl Submission {
    pub(crate) fn accept(&self) -> bool {
        self.submitted.compare_exchange(self.serial - 1, self.serial, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

/// One immutable SDK context; never reinitialize against in-flight work.
/// The HLE must attach a strong lease to the work list BEFORE evaluate, even
/// when the SDK returns an error, and keep it through GPU fence completion.
pub struct Feature {
    context: Context,
    create: Create,
    quality: Quality,
    range: Range,
    state: Mutex<History>,
    submitted: Arc<AtomicU64>,
}

impl Feature {
    pub fn new(list: &ID3D12GraphicsCommandList, create: Create) -> Result<Self, String> {
        let mut device = None;
        // SAFETY: a live D3D12 graphics list and writable COM output pointer.
        unsafe { list.GetDevice::<ID3D12Device>(&mut device) }.map_err(|e| e.to_string())?;
        let device = device.ok_or("XeSS-SR list has no device")?;
        Self::for_device(&device, create)
    }
    fn for_device(device: &ID3D12Device, create: Create) -> Result<Self, String> {
        let context = Context::new(device)?;
        let values: Vec<_> = QUALITIES.into_iter().filter_map(|q| context.range(create.output, q).ok().map(|r| (q, r))).collect();
        let (quality, range) = select(&values, create.render, create.output, explicit_quality()?)?;
        // HDR auto-exposure and explicit exposure texture are mutually
        // exclusive. LDR uses exposure 1.0, per SDK recommendations.
        let f = create.flags;
        let flags = (if !f.low_res_motion { abi::HIGH_RES_MV } else { 0 })
            | (if f.inverted_depth { abi::INVERTED_DEPTH } else { 0 })
            | (if f.jittered_motion { abi::JITTERED_MV } else { 0 })
            | (if !f.hdr { abi::LDR } else if f.auto_exposure { abi::AUTO_EXPOSURE } else { abi::EXPOSURE_TEXTURE });
        let (api, handle) = (context.api, context.handle);
        on_sdk(move || {
            let init = abi::Init { output: create.output, quality: quality as i32, flags, creation_mask: 1, visible_mask: 1, ..Default::default() };
            // SAFETY: SDK initialization is CPU-side, does not record caller
            // list commands, and uses its own temporary allocations/queues.
            check(unsafe { (api.init)(handle as abi::Handle, &init) }, "xessD3D12Init")
        })??;
        tracing::info!(?create, ?quality, ?range, "XeSS-SR initialized");
        Ok(Self { context, create, quality, range, state: Mutex::new(History { previous: None, recorded: None, serial: 0, poisoned: false }), submitted: Arc::new(AtomicU64::new(0)) })
    }
    pub fn create(&self) -> Create { self.create }
    pub fn quality(&self) -> Quality { self.quality }
    /// True if an SDK Execute call failed and might have recorded commands.
    /// The caller must not retry another upscaler on the same list in that case.
    pub fn poisoned(&self) -> bool { self.state.lock().unwrap_or_else(|e| e.into_inner()).poisoned }
    pub fn evaluate(&self, list: &ID3D12GraphicsCommandList, inputs: &Inputs<'_>) -> Result<Submission, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.poisoned { return Err("XeSS-SR context previously failed during Execute".into()); }
        if state.recorded.is_some_and(|d| inputs.dispatch <= d) {
            return Err(format!("XeSS-SR refused duplicate/out-of-order dispatch {} after {:?}", inputs.dispatch, state.recorded));
        }
        let valid = validate_inputs(self.create, self.range, inputs);
        if let Err(error) = valid { state.previous = None; return Err(error); }
        let reset = inputs.reset || state.previous.is_none_or(|(d, p)| inputs.dispatch != d.wrapping_add(1) || inputs.presents.wrapping_sub(p) > 1);
        let (api, handle) = (self.context.api, self.context.handle);
        // SDK scales motion from stored values into pixels; title FFX
        // dispatch supplies the same convention. Pre-exposed HDR uses the
        // inverse pre-exposure multiplier for either exposure mode.
        let multiplier = if self.create.flags.hdr { inputs.pre_exposure.recip() } else { 1.0 };
        let f = self.create.flags;
        // Transfer owned COM references and values, not borrowed pointers.
        // The caller waits synchronously and has exclusive list ownership.
        let (list, color, motion, depth, exposure, output) = (list.clone(), inputs.color.clone(), inputs.motion.clone(),
            inputs.depth.clone(), inputs.exposure.cloned(), inputs.output.clone());
        let (motion_scale, jitter, render) = (inputs.motion_scale, inputs.jitter, inputs.render);
        let (result, attempted) = match on_sdk(move || {
            let handle = handle as abi::Handle;
            // SAFETY: initialized context, serialized SDK executor.
            let scales = unsafe {
                check((api.velocity_scale)(handle, motion_scale[0], motion_scale[1]), "xessSetVelocityScale")
                    .and_then(|()| check((api.exposure_multiplier)(handle, multiplier), "xessSetExposureMultiplier"))
            };
            if let Err(error) = scales { return (Err(error), false); }
            let exec = abi::Execute {
                color: color.as_raw(), motion: motion.as_raw(),
                depth: if f.low_res_motion { depth.as_raw() } else { std::ptr::null_mut() },
                exposure: if f.hdr && !f.auto_exposure { exposure.as_ref().map_or(std::ptr::null_mut(), |r| r.as_raw()) } else { std::ptr::null_mut() },
                output: output.as_raw(), jitter, exposure_scale: 1.0,
                reset_history: u32::from(reset), render, ..Default::default()
            };
            // SAFETY: caller provides shader-readable inputs and UAV output,
            // holds resources/context until its fence, and pauses recording
            // on this exact list until this synchronous request returns.
            (check(unsafe { (api.execute)(handle, list.as_raw(), &exec) }, "xessD3D12Execute"), true)
        }) {
            Ok(r) => r,
            // A disconnected executor may have recorded part of a dispatch.
            Err(error) => (Err(error), true),
        };
        if let Err(error) = result {
            state.poisoned = attempted;
            state.previous = None;
            Err(error)
        } else {
            state.previous = Some((inputs.dispatch, inputs.presents));
            state.recorded = Some(inputs.dispatch);
            state.serial = state.serial.checked_add(1).ok_or("XeSS-SR submission serial exhausted")?;
            Ok(Submission { submitted: self.submitted.clone(), serial: state.serial })
        }
    }
}

fn texture(r: &ID3D12Resource, size: [u32; 2]) -> Result<D3D12_RESOURCE_DESC, String> {
    // SAFETY: the caller holds the resource.
    let d = unsafe { r.GetDesc() };
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.DepthOrArraySize != 1 || d.SampleDesc.Count != 1
        || d.Width < u64::from(size[0]) || d.Height < size[1] {
        return Err(format!("XeSS-SR invalid texture extent/shape for {size:?}: {}x{}", d.Width, d.Height));
    }
    Ok(d)
}
fn color_format(f: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match f {
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => DXGI_FORMAT_R32G32B32A32_FLOAT,
        _ => return None,
    })
}
fn validate_inputs(create: Create, range: Range, inputs: &Inputs<'_>) -> Result<(), String> {
    if !range.contains(inputs.render, create.output) || (0..2).any(|i| inputs.render[i] > create.render[i]) {
        return Err(format!("XeSS-SR render size outside selected quality range: {:?}", inputs.render));
    }
    if !inputs.jitter.iter().all(|v| v.is_finite() && v.abs() <= 0.5) || !inputs.motion_scale.iter().all(|v| v.is_finite() && *v != 0.0)
        || (create.flags.hdr && !(inputs.pre_exposure.is_finite() && inputs.pre_exposure > 0.0 && inputs.pre_exposure.recip().is_finite())) {
        return Err("invalid XeSS-SR jitter/motion scale/pre-exposure".into());
    }
    let color = texture(inputs.color, inputs.render)?;
    let output = texture(inputs.output, create.output)?;
    if inputs.color.as_raw() == inputs.output.as_raw() || color_format(color.Format) != Some(output.Format)
        || !output.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        return Err(format!("XeSS-SR unsupported color/output formats or alias: {:?} -> {:?}", color.Format, output.Format));
    }
    let motion = texture(inputs.motion, if create.flags.low_res_motion { inputs.render } else { create.output })?;
    if !matches!(motion.Format, DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS) {
        return Err(format!("XeSS-SR unsupported motion format {:?}", motion.Format));
    }
    if create.flags.low_res_motion {
        let depth = texture(inputs.depth, inputs.render)?;
        if !matches!(depth.Format, DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM) {
            return Err(format!("XeSS-SR unsupported depth format {:?}", depth.Format));
        }
    }
    if create.flags.hdr && !create.flags.auto_exposure {
        let exposure = texture(inputs.exposure.ok_or("XeSS-SR exposure texture required")?, [1, 1])?;
        if exposure.Width != 1 || exposure.Height != 1 || !matches!(exposure.Format, DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R16_FLOAT | DXGI_FORMAT_R32_TYPELESS) {
            return Err("XeSS-SR requires 1x1 float exposure".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn temporal_recordings_must_submit_in_exact_order_once() {
        let submitted = Arc::new(AtomicU64::new(0));
        let a = Submission { submitted: submitted.clone(), serial: 1 };
        let b = Submission { submitted: submitted.clone(), serial: 2 };
        assert!(!b.accept());
        assert!(a.accept());
        assert!(!a.accept());
        assert!(b.accept());
        assert!(!b.accept());
    }
    #[test]
    fn sdk_quality_range_is_required() {
        let q = [(Quality::Balanced, Range { min: [900, 506], max: [1000, 563], optimal: [960, 540] })];
        assert!(select(&q, [960, 540], [1920, 1080], None).is_ok());
        assert!(select(&q, [960, 520], [1920, 1080], None).is_err());
        assert!(select(&q, [960, 540], [1920, 1080], Some(Quality::Quality)).is_err());
    }
}
