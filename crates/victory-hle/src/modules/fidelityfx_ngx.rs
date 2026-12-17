//! `amd_fidelityfx_loader_xbox.dll`: AMD FidelityFX's API, served by NVIDIA
//! DLSS on the host GPU (`VICTORY_DLSS=ngx`). Without the switch, or if DLSS
//! is not there (`victory_gpu::dlss::available`), this module stays out of
//! the registry and the title's own console DLLs run as before.
//!
//! The title upscales its frame with FidelityFX Super Resolution through
//! this API (the FidelityFX SDK's, MIT): five functions over chains of
//! descriptions, each starting with a type id and the next one's address;
//! contexts are opaque pointers. Its upscaling dispatch names what DLSS
//! takes: colour, depth and motion vectors at the render size, an exposure,
//! the output at the display size, the camera's jitter in render pixels and
//! the scale that turns its motion vectors into render pixels, with the
//! same conventions (motion from this frame's pixel to the last one's). So
//! here a context is a DLSS feature, made on the first dispatch with the
//! context's flags and largest sizes, and a dispatch is a DLSS evaluation,
//! recorded into the title's command list where the title calls it
//! (`victory_gpu::external`). Queries are answered as FSR answers them
//! (quality ratios, render sizes, the Halton jitter sequence), so the title
//! renders and jitters as it would for FSR. Other effects (frame
//! generation) are refused; reactive and transparency masks are not used.
//!
//! What FSR does that is not done: sharpening, and the reactive mask's
//! generation (its dispatch does nothing).
//! A context's DLSS feature outlives the context: lists that evaluate it
//! may not have run yet, so its NGX objects are given back behind the
//! card's work (`victory_gpu::host::retire`) once the last holder lets go.
#![allow(non_snake_case)]
// Title code calls these through its import table.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use victory_gpu::dlss;
use victory_gpu::external::{self, NON_PIXEL_SHADER_RESOURCE, UNORDERED_ACCESS, Work};
use victory_gpu::xess::sr;

use crate::{HleModule, hle_export};

// Return codes.
const OK: u32 = 0;
const UNKNOWN_TYPE: u32 = 2;
const NO_PROVIDER: u32 = 4;
const PARAMETER: u32 = 6;

// Description types (`ffx_api.h`, `ffx_upscale.h`).
const CONFIGURE_GLOBAL_DEBUG: u64 = 7;
const GET_VERSIONS: u64 = 4;
const GET_PROVIDER_VERSION: u64 = 6;
const CREATE_UPSCALE: u64 = 0x1_0000;
const DISPATCH_UPSCALE: u64 = 0x1_0001;
const RATIO_FROM_QUALITY: u64 = 0x1_0002;
const RENDER_SIZE_FROM_QUALITY: u64 = 0x1_0003;
const JITTER_PHASE_COUNT: u64 = 0x1_0004;
const JITTER_OFFSET: u64 = 0x1_0005;
const GENERATE_REACTIVE_MASK: u64 = 0x1_0006;
const CONFIGURE_KEY_VALUE: u64 = 0x1_0007;
const GPU_MEMORY_USAGE: u64 = 0x1_0008;
const GPU_MEMORY_USAGE_2: u64 = 0x1_0009;
const RESOURCE_REQUIREMENTS: u64 = 0x1_000a;

// Context flags.
const HDR: u32 = 1 << 0;
const DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const DEPTH_INFINITE: u32 = 1 << 4;
const AUTO_EXPOSURE: u32 = 1 << 5;

/// The one provider offered, by id and name.
const VERSION_ID: u64 = 0xd155_0001;
const VERSION_NAME: &std::ffi::CStr = c"4.1.2 (NVIDIA DLSS)";

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}

/// An upscaler context: flags, largest render and output sizes, a message
/// callback.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: usize,
}

/// A resource, its description (type, format, sizes, mips, flags, usage)
/// and the state it is in.
#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

/// One upscaling: the command list; colour, depth, motion vectors,
/// exposure, reactive mask, transparency mask and output; jitter,
/// motion-vector scale, render and output sizes; then sharpening (on,
/// amount), frame time, pre-exposure, reset, camera near, far, field of
/// view, metres per unit, flags.
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    list: *mut c_void,
    resources: [Resource; 7],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    render_size: [u32; 2],
    upscale_size: [u32; 2],
    sharpen: u32,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u32,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = assert!(size_of::<CreateUpscale>() == 0x30);
const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<DispatchUpscale>() == 0x1b0);

#[repr(C)]
struct GetVersions {
    header: Header,
    create_kind: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const c_char,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const c_char,
}

#[repr(C)]
struct RatioFromQuality {
    header: Header,
    mode: u32,
    ratio: *mut f32,
}

#[repr(C)]
struct RenderSizeFromQuality {
    header: Header,
    display: [u32; 2],
    mode: u32,
    width: *mut u32,
    height: *mut u32,
}

#[repr(C)]
struct JitterPhaseCount {
    header: Header,
    render_width: u32,
    display_width: u32,
    count: *mut i32,
}

#[repr(C)]
struct JitterOffset {
    header: Header,
    index: i32,
    phases: i32,
    x: *mut f32,
    y: *mut f32,
}

#[repr(C)]
struct MemoryUsage {
    header: Header,
    usage: *mut [u64; 2],
}

#[repr(C)]
struct MemoryUsage2 {
    header: Header,
    device: *mut c_void,
    max_render: [u32; 2],
    max_output: [u32; 2],
    flags: u32,
    usage: *mut [u64; 2],
}

#[repr(C)]
struct ResourceRequirements {
    header: Header,
    required: u64,
    optional: u64,
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// Whether description type `kind` is seen for the first time (to log what
/// is not served once per type).
fn first(kind: u64) -> bool {
    static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    !seen.contains(&kind) && {
        seen.push(kind);
        true
    }
}

/// A context the title made: what it asked for, and the DLSS feature once
/// the first dispatch made it.
struct Context {
    create: CreateUpscale,
    feature: Arc<Mutex<Option<dlss::Feature>>>,
    sr_feature: Arc<Mutex<Option<Arc<Mutex<sr::Feature>>>>>,
    dispatches: AtomicU64,
    stream: u64,
}

/// Whether DLSS serves the title's FidelityFX calls: `VICTORY_DLSS=ngx` and
/// DLSS there on the host GPU. Asked when the import registry is made.
pub fn serving() -> bool {
    static SERVING: OnceLock<bool> = OnceLock::new();
    *SERVING.get_or_init(|| {
        if sr::asked() {
            return match sr::available() {
                Ok(()) => {
                    tracing::info!("XeSS SR serves the title's FidelityFX upscaler");
                    true
                }
                Err(why) => {
                    tracing::error!(%why, "XeSS SR was requested but is unavailable");
                    false
                }
            };
        }
        if std::env::var_os("VICTORY_DLSS").is_none_or(|v| v != "ngx") {
            return false;
        }
        match dlss::available() {
            Ok(()) => {
                tracing::info!("DLSS serves the title's FidelityFX upscaler (VICTORY_DLSS=ngx)");
                true
            }
            Err(why) => {
                tracing::warn!(id = "E-HLE-FIDELITYFX-NGX-VICTORY-DLSS-NGX-BUT", "VICTORY_DLSS=ngx, but {why}; the title's own FidelityFX runs");
                false
            }
        }
    })
}

/// FSR's per-dimension ratio of a quality mode.
fn ratio(mode: u32) -> Option<f32> {
    Some(match mode {
        0 => 1.0,
        1 => 1.5,
        2 => 1.7,
        3 => 2.0,
        4 => 3.0,
        _ => return None,
    })
}

/// FSR's jitter phase count: 8 times the square of the ratio.
fn phase_count(render_width: u32, display_width: u32) -> i32 {
    let ratio = display_width as f32 / render_width.max(1) as f32;
    (8.0 * ratio * ratio) as i32
}

/// Element `index` (from 1) of the Halton sequence of `base`.
fn halton(mut index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    while index > 0 {
        f /= base as f32;
        result += f * (index % base) as f32;
        index /= base;
    }
    result
}

/// FSR's jitter offset for `index` in a sequence of `phases`: Halton (2, 3)
/// centred on the pixel.
fn jitter(index: i32, phases: i32) -> [f32; 2] {
    let i = index.rem_euclid(phases.max(1)) + 1;
    [halton(i, 2) - 0.5, halton(i, 3) - 0.5]
}

/// A FidelityFX resource state as a host resource state; `None` for those a
/// host texture cannot be in (generic read, indirect arguments).
fn host_state(state: u32) -> Option<u32> {
    Some(match state {
        0x1 | 0x80 => 0,  // common, present
        0x2 => 0x8,       // unordered access
        0x4 => 0x40,      // compute read
        0x8 => 0x80,      // pixel read
        0xc => 0xc0,      // both
        0x10 => 0x800,    // copy source
        0x20 => 0x400,    // copy destination
        0x100 => 0x4,     // render target
        0x200 => 0x10,    // depth write
        _ => return None,
    })
}

/// The kinds in a chain of descriptions, for the log.
fn kinds(mut at: *const Header) -> Vec<String> {
    let mut kinds = Vec::new();
    // SAFETY: the title's chain, ended by a null pointer.
    while let Some(h) = unsafe { at.as_ref() } {
        kinds.push(format!("{:#x}", h.kind));
        at = h.next;
        if kinds.len() > 16 {
            break;
        }
    }
    kinds
}

extern "C" fn ffxCreateContext(context: *mut *mut c_void, desc: *mut Header, _memory: *const c_void) -> u32 {
    if context.is_null() || desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a chain of descriptions.
    let kind = unsafe { (*desc).kind };
    if kind != CREATE_UPSCALE {
        once!(warn, kind = format_args!("{kind:#x}"), "FidelityFX: only the upscaler is served by DLSS; another effect was refused");
        return NO_PROVIDER;
    }
    // SAFETY: an upscaler description, by its type.
    let create = unsafe { desc.cast::<CreateUpscale>().read() };
    if sr::asked() && let Err(why) = sr::validate_size(create.max_render, create.max_output) {
        tracing::error!(%why, render = ?create.max_render, output = ?create.max_output, "XeSS SR refused an unsupported context size");
        return NO_PROVIDER;
    }
    tracing::info!(
        render = ?create.max_render,
        output = ?create.max_output,
        flags = format_args!("{:#x}", create.flags),
        chain = ?kinds(desc),
        provider = if sr::asked() { "XeSS SR" } else { "DLSS NGX" },
        "FidelityFX: the title made a host upscaler context"
    );
    static STREAMS: AtomicU64 = AtomicU64::new(1);
    let stream = STREAMS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).unwrap_or(0);
    let made = Box::new(Context { create, feature: Arc::default(), sr_feature: Arc::default(), dispatches: AtomicU64::new(0), stream });
    // SAFETY: the title's slot for its context.
    unsafe { *context = Box::into_raw(made).cast() };
    OK
}

extern "C" fn ffxDestroyContext(context: *mut *mut c_void, _memory: *const c_void) -> u32 {
    // SAFETY: the title passes its context's slot.
    let Some(made) = (unsafe { context.as_mut() }).filter(|c| !c.is_null()) else {
        return PARAMETER;
    };
    // SAFETY: made by `ffxCreateContext`, destroyed once.
    let made = unsafe { Box::from_raw(made.cast::<Context>()) };
    victory_gpu::fg::invalidate_warp_dispatch();
    // SAFETY: as above.
    unsafe { *context = std::ptr::null_mut() };
    tracing::info!(dispatches = made.dispatches.load(Ordering::Relaxed), "FidelityFX: the title destroyed an upscaler context");
    // (Recorded upscalings still hold the feature; it goes with the last.)
    drop(made);
    OK
}

/// Settings (debug messages, FSR's tuning keys) mean nothing to DLSS.
extern "C" fn ffxConfigure(_context: *mut *mut c_void, desc: *const Header) -> u32 {
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    if kind != CONFIGURE_KEY_VALUE && kind != CONFIGURE_GLOBAL_DEBUG && first(kind) {
        tracing::info!(kind = format_args!("{kind:#x}"), "FidelityFX: a setting DLSS has no use for");
    }
    OK
}

extern "C" fn ffxQuery(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description of the kind it names, whose
    // pointers are to its own memory.
    unsafe {
        let kind = (*desc).kind;
        match kind {
            GET_VERSIONS => {
                let q = &mut *desc.cast::<GetVersions>();
                if q.count.is_null() {
                    return PARAMETER;
                }
                let room = *q.count;
                *q.count = 1;
                if room > 0 {
                    if !q.ids.is_null() {
                        *q.ids = VERSION_ID;
                    }
                    if !q.names.is_null() {
                        *q.names = if sr::asked() { c"XeSS SR (Intel)".as_ptr() } else { VERSION_NAME.as_ptr() };
                    }
                }
                OK
            }
            GET_PROVIDER_VERSION => {
                let q = &mut *desc.cast::<ProviderVersion>();
                q.id = VERSION_ID;
                q.name = if sr::asked() { c"XeSS SR (Intel)".as_ptr() } else { VERSION_NAME.as_ptr() };
                OK
            }
            RATIO_FROM_QUALITY => {
                let q = &mut *desc.cast::<RatioFromQuality>();
                match (ratio(q.mode), q.ratio.as_mut()) {
                    (Some(r), Some(out)) => {
                        *out = r;
                        OK
                    }
                    _ => PARAMETER,
                }
            }
            RENDER_SIZE_FROM_QUALITY => {
                let q = &mut *desc.cast::<RenderSizeFromQuality>();
                let Some(r) = ratio(q.mode) else { return PARAMETER };
                let [w, h] = q.display.map(|d| (d as f32 / r) as u32);
                if let Some(out) = q.width.as_mut() {
                    *out = w;
                }
                if let Some(out) = q.height.as_mut() {
                    *out = h;
                }
                once!(info, display = ?q.display, mode = q.mode, render = ?[w, h], "FidelityFX: the title asked for its render size");
                OK
            }
            JITTER_PHASE_COUNT => {
                let q = &mut *desc.cast::<JitterPhaseCount>();
                match q.count.as_mut() {
                    Some(out) => {
                        *out = phase_count(q.render_width, q.display_width);
                        OK
                    }
                    None => PARAMETER,
                }
            }
            JITTER_OFFSET => {
                let q = &mut *desc.cast::<JitterOffset>();
                let [x, y] = jitter(q.index, q.phases);
                if let Some(out) = q.x.as_mut() {
                    *out = x;
                }
                if let Some(out) = q.y.as_mut() {
                    *out = y;
                }
                OK
            }
            GPU_MEMORY_USAGE => {
                if let Some(out) = (*desc.cast::<MemoryUsage>()).usage.as_mut() {
                    *out = [0; 2];
                }
                OK
            }
            GPU_MEMORY_USAGE_2 => {
                if let Some(out) = (*desc.cast::<MemoryUsage2>()).usage.as_mut() {
                    *out = [0; 2];
                }
                OK
            }
            RESOURCE_REQUIREMENTS => {
                let q = &mut *desc.cast::<ResourceRequirements>();
                // Colour, depth, motion vectors; the exposure may be given.
                q.required = 0x7;
                q.optional = 0x8;
                OK
            }
            _ => {
                let _ = context;
                if first(kind) {
                    tracing::warn!(kind = format_args!("{kind:#x}"), id = "E-HLE-FIDELITYFX-NGX-FIDELITYFX-QUERY-DLSS-DOES", "FidelityFX: a query DLSS does not answer");
                }
                UNKNOWN_TYPE
            }
        }
    }
}

extern "C" fn ffxDispatch(context: *mut *mut c_void, desc: *const Header) -> u32 {
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    if kind == GENERATE_REACTIVE_MASK {
        once!(info, "FidelityFX: the title generates a reactive mask; DLSS does not use one, nothing done");
        return OK;
    }
    if kind != DISPATCH_UPSCALE {
        if first(kind) {
            tracing::warn!(kind = format_args!("{kind:#x}"), id = "E-HLE-FIDELITYFX-NGX-FIDELITYFX-DISPATCH-DLSS-DOES", "FidelityFX: a dispatch DLSS does not do");
        }
        return UNKNOWN_TYPE;
    }
    let mut warp = victory_gpu::fg::begin_warp_dispatch();
    // SAFETY: the title passes its context's slot.
    let Some(&made) = (unsafe { context.as_ref() }).filter(|c| !c.is_null()) else {
        return PARAMETER;
    };
    // SAFETY: made by `ffxCreateContext`, alive until destroyed.
    let made = unsafe { &*made.cast::<Context>() };
    // SAFETY: an upscaling, by its type.
    let d = unsafe { desc.cast::<DispatchUpscale>().read() };
    // Count even the dispatches whose list or inputs we could not record.
    let n = made.dispatches.fetch_add(1, Ordering::Relaxed);
    // Colour, depth, motion vectors and output are needed.
    if [0, 1, 2, 6].iter().any(|&i| d.resources[i].resource.is_null()) || d.list.is_null() {
        once!(warn, "FidelityFX: an upscaling without colour, depth, motion vectors or output; not done");
        return PARAMETER;
    }
    let c = made.create;
    let output = if d.upscale_size == [0, 0] { c.max_output } else { d.upscale_size };
    static JITTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if d.jitter != [0.0, 0.0] {
        JITTERED.store(true, Ordering::Relaxed);
        once!(info, jitter = ?d.jitter, dispatch = n, "FidelityFX: the first upscaling with a jitter");
    } else if n == 256 && !JITTERED.load(Ordering::Relaxed) {
        once!(warn, "FidelityFX: 256 upscalings and no jitter yet; DLSS gets a still camera");
    }
    if n == 0 {
        let described = |i: usize| {
            let r = &d.resources[i];
            format!("{:#x} fmt {} {}x{} state {:#x}", r.resource as usize, r.description[1], r.description[2], r.description[3], r.state)
        };
        tracing::info!(
            render = ?d.render_size, output = ?output, jitter = ?d.jitter, motion_scale = ?d.motion_scale,
            color = described(0), depth = described(1), motion = described(2), exposure = described(3),
            reactive = described(4), transparency = described(5), out = described(6),
            pre_exposure = d.pre_exposure, reset = d.reset, near = d.near, far = d.far, fov = d.fov,
            sharpen = d.sharpen, sharpness = d.sharpness, flags = format_args!("{:#x}", d.flags),
            provider = if sr::asked() { "XeSS SR" } else { "DLSS NGX" },
            "FidelityFX: the title's first host upscaling"
        );
    }
    let create = dlss::Create {
        render: c.max_render,
        output,
        flags: dlss::Flags {
            hdr: c.flags & HDR != 0,
            low_res_motion: c.flags & DISPLAY_RESOLUTION_MOTION_VECTORS == 0,
            jittered_motion: c.flags & MOTION_VECTORS_JITTERED != 0,
            inverted_depth: c.flags & DEPTH_INVERTED != 0,
            auto_exposure: c.flags & AUTO_EXPOSURE != 0,
        },
    };
    let feature = made.feature.clone();
    let sr_feature = made.sr_feature.clone();
    let res = d.resources.map(|r| (r.resource as usize, r.state));
    let xess = victory_gpu::streamline::xess_inputs_ready();
    let camera = || victory_gpu::fg::Camera {
        // a zero render size means the context's largest, never an empty extent
        render: [0, 1].map(|i| if d.render_size[i] == 0 { c.max_render[i] } else { d.render_size[i].min(c.max_render[i].max(1)) }),
        jitter: d.jitter,
        motion_scale: d.motion_scale,
        near: d.near,
        far: d.far,
        fov: d.fov,
        depth_inverted: c.flags & DEPTH_INVERTED != 0,
        depth_infinite: c.flags & DEPTH_INFINITE != 0,
        jittered: c.flags & MOTION_VECTORS_JITTERED != 0,
        reset: d.reset != 0,
        view: None,
    };
    if let (Some(publication), Some(base), Some(dispatch)) = (warp.as_mut(), crate::runtime::main_image(), n.checked_add(1))
        && (0..2).all(|i| d.render_size[i] <= c.max_render[i]) {
        victory_gpu::fg::capture_warp_dispatch(publication, victory_gpu::fg::WarpDispatchProvider::NativeNgx,
            &camera(), output, base, made.stream, dispatch, d.flags, victory_loader::title_tls_index());
    }
    let mut values = Values {
        jitter: d.jitter,
        motion_scale: d.motion_scale,
        render: if sr::asked() { [0, 1].map(|i| if d.render_size[i] == 0 { c.max_render[i] } else { d.render_size[i] }) } else { d.render_size },
        reset: d.reset != 0,
        pre_exposure: d.pre_exposure,
        frame_ms: d.frame_ms,
        // The camera, for frame generation (`victory_gpu::fg`), and the presents asked for so far,
        // which name the frame this upscaling is part of.
        camera: (victory_gpu::fg::wanted() || xess).then_some(camera()),
        xess_camera: xess.then_some(victory_gpu::streamline::plan::Camera {
            render: [0, 1].map(|i| if d.render_size[i] == 0 { c.max_render[i] } else { d.render_size[i].min(c.max_render[i].max(1)) }),
            output,
            jitter: d.jitter,
            motion_scale: d.motion_scale,
            near: d.near,
            far: d.far,
            fov_y: d.fov,
            reset: d.reset != 0,
            flags: c.flags,
            view: None,
            dispatch_view: None,
        }),
        dispatch: n,
        presents: victory_gpu::fg::presents_so_far(),
        warp_serial: warp.as_ref().and_then(|p| p.observed_serial()),
    };
    if victory_gpu::fg::camera_motion_diagnostic_enabled()
        && let Some(base) = crate::runtime::main_image() {
        victory_gpu::fg::sample_camera_motion(&camera(), base, made.stream, n, values.presents, d.flags, victory_loader::title_tls_index());
    }
    // The camera's matrices live in the title's memory, as this frame's recording left them: read them
    // here, on the title's thread, not later on the list thread.
    let mut dispatch_view = None;
    if let Some(camera) = values.camera.as_mut() {
        match crate::runtime::main_image() {
            Some(base) if xess => dispatch_view = victory_gpu::fg::sample_view_xess(camera, base, made.stream, n, values.presents, d.flags, victory_loader::title_tls_index()),
            Some(base) => victory_gpu::fg::sample_view(camera, base),
            None => once!(warn, "frame generation: the title's image is not known, so its camera's motion cannot be read"),
        }
        if let Some(xess_camera) = values.xess_camera.as_mut() {
            // The input capture rejects ambiguous roles and counts them
            // separately from a missing camera window or projection.
            xess_camera.view = camera.view;
            xess_camera.dispatch_view = dispatch_view;
        }
    }
    let claim = if !sr::asked() { warp.as_ref().and_then(|p| p.recording_claim()) } else { None };
    let recorded_claim = claim.clone();
    let job: external::Job = Box::new(move |work: &Work| {
        if sr::asked() && !work.ordered_direct() {
            work.fail_xess_sr("requires the ordered direct queue, without asynchronous compute");
        }
        if let Err(why) = upscale(work, &feature, &sr_feature, create, &values, res, recorded_claim.as_ref()) {
            if sr::asked() {
                work.fail_xess_sr(&why);
            }
            once!(warn, "FidelityFX upscaling not done: {why}");
        }
    });
    if !external::record_warp(d.list as usize, claim, job) {
        if let Some(publication) = warp { publication.finish(false); }
        once!(warn, "FidelityFX: the title's command list could not take the upscaling");
        return PARAMETER;
    }
    if let Some(publication) = warp { publication.finish(true); }
    OK
}

/// A host texture's format, width and height, for the log.
fn described(texture: &victory_gpu::external::Texture) -> (i32, u64, u32) {
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    (desc.Format.0, desc.Width, desc.Height)
}

/// Run an upscaling with its temporary host states. On success preserve the
/// title's original restoration of all non-null resources (including unused
/// masks); on failure restore only resources actually transitioned. A later
/// input, feature creation or evaluation can fail after earlier transitions
/// have been recorded into the title's list, which continues after this job.
fn with_restored_textures<T, E>(
    res: [(usize, u32); 7],
    exposure_needed: bool,
    mut transition: impl FnMut(usize, u32) -> Result<T, E>,
    evaluate: impl FnOnce(&T, &T, &T, Option<&T>, &T) -> Result<(), E>,
    mut restore: impl FnMut(usize, u32),
) -> Result<(), E> {
    // At most colour, depth, motion, exposure and output. No allocation in a
    // frame's DLSS path.
    let mut touched = [0usize; 5];
    let mut count = 0;
    let result = (|| {
        let mut get = |i: usize, state| {
            let texture = transition(i, state)?;
            touched[count] = i;
            count += 1;
            Ok(texture)
        };
        let color = get(0, NON_PIXEL_SHADER_RESOURCE)?;
        let depth = get(1, NON_PIXEL_SHADER_RESOURCE)?;
        let motion = get(2, NON_PIXEL_SHADER_RESOURCE)?;
        let exposure = if exposure_needed { Some(get(3, NON_PIXEL_SHADER_RESOURCE)?) } else { None };
        let output = get(6, UNORDERED_ACCESS)?;
        evaluate(&color, &depth, &motion, exposure.as_ref(), &output)
    })();
    let restored: &[usize] = if result.is_ok() { &[0, 1, 2, 3, 4, 5, 6] } else { &touched[..count] };
    for &i in restored {
        if res[i].0 == 0 {
            continue;
        }
        if let Some(state) = host_state(res[i].1) {
            restore(res[i].0, state);
        }
    }
    result
}

/// What an upscaling passes through to DLSS as it is.
#[derive(Clone, Copy)]
struct Values {
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    render: [u32; 2],
    reset: bool,
    pre_exposure: f32,
    frame_ms: f32,
    /// The camera, when frame generation is on.
    camera: Option<victory_gpu::fg::Camera>,
    xess_camera: Option<victory_gpu::streamline::plan::Camera>,
    dispatch: u64,
    /// Presents the title had asked for when it asked for this upscaling.
    presents: u64,
    warp_serial: Option<u64>,
}

/// The upscaling on the host list: inputs readable by compute shaders, the
/// output in unordered access, DLSS evaluated (its feature made first if
/// there is none for these sizes), then each texture back in the state the
/// title says it is in.
fn upscale(
    work: &Work,
    feature: &Mutex<Option<dlss::Feature>>,
    sr_feature: &Mutex<Option<Arc<Mutex<sr::Feature>>>>,
    create: dlss::Create,
    v: &Values,
    res: [(usize, u32); 7],
    warp_claim: Option<&Arc<victory_gpu::fg::WarpRecordingClaim>>,
) -> Result<(), String> {
    with_restored_textures(
        res,
        !create.flags.auto_exposure && res[3].0 != 0,
        |i, state| {
            work.texture(res[i].0, state).ok_or_else(|| {
                if i == 6 {
                    format!("the output ({:#x}) has no host texture with unordered access", res[i].0)
                } else {
                    format!("input {i} ({:#x}) has no readable host texture", res[i].0)
                }
            })
        },
        |color, depth, motion, exposure, output| {
            let inputs = dlss::Inputs {
                    color,
                    depth,
                    motion,
                    exposure,
                    output,
                    jitter: v.jitter,
                    motion_scale: v.motion_scale,
                    render: v.render,
                    reset: v.reset,
                    dispatch: v.dispatch,
                    presents: v.presents,
                    pre_exposure: v.pre_exposure,
                    frame_ms: v.frame_ms,
                };
            if sr::asked() {
                let mut slot = sr_feature.lock().unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_none_or(|f| f.lock().unwrap_or_else(|e| e.into_inner()).create() != create) {
                    *slot = Some(Arc::new(Mutex::new(sr::Feature::new(work.list(), create)?)));
                }
                let f = slot.as_ref().ok_or("no XeSS SR feature")?;
                // Keep even a failed evaluation's context until retirement:
                // the SDK may already have recorded work on this list.
                work.hold(Box::new(f.clone()));
                let ticket = work.time_xess_sr(|| f.lock().unwrap_or_else(|e| e.into_inner()).evaluate(work.list(), &inputs))?;
                work.mark_xess_sr(ticket);
            } else {
                let mut feature = feature.lock().unwrap_or_else(|e| e.into_inner());
                if feature.as_ref().is_none_or(|f| f.create() != create) {
                    *feature = Some(dlss::Feature::new(work.list(), create)?);
                }
                let Some(f) = feature.as_ref() else { return Err("no feature".into()) };
                f.evaluate(work.list(), &inputs)?;
            }
            work.written(res[6].0);
            if let Some(serial) = v.warp_serial {
                work.note_warp_recording(serial, warp_claim, res[6].0, output);
            }
            if let Some(camera) = v.camera.as_ref().filter(|_| victory_gpu::fg::wanted()) {
                // Depth and motion vectors are readable now, in this list: frame generation takes its copy here.
                victory_gpu::fg::tag_upscale(v.presents, camera, work.list(), depth, motion);
            }
            if let Some(camera) = v.xess_camera {
                work.note_xess(v.presents, (res[1].0, depth), (res[2].0, motion), camera, v.frame_ms);
            }
            once!(info, color = ?described(color), depth = ?described(depth), motion = ?described(motion),
                exposure = ?exposure.map(described), output = ?described(output),
                "FidelityFX: the first host upscaling recorded, host textures (format, width, height)");
            Ok(())
        },
        |resource, state| work.put(resource, state),
    )
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "fidelityfx",
        dlls: &["amd_fidelityfx_loader_xbox.dll"],
        exports: vec![
            hle_export!(ffxConfigure),
            hle_export!(ffxCreateContext),
            hle_export!(ffxDestroyContext),
            hle_export!(ffxDispatch),
            hle_export!(ffxQuery),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FSR's own numbers: 1.5x gives 18 phases, the first offsets are
    /// Halton (2, 3) from 1, centred.
    #[test]
    fn jitter_is_fsrs() {
        assert_eq!(phase_count(2560, 3840), 18);
        assert_eq!(phase_count(1920, 3840), 32);
        assert_eq!(jitter(0, 18), [0.0, 1.0 / 3.0 - 0.5]);
        assert_eq!(jitter(1, 18), [-0.25, 2.0 / 3.0 - 0.5]);
        assert_eq!(jitter(18, 18), jitter(0, 18));
    }

    #[test]
    fn states_read_as_the_pc_backend_reads_them() {
        assert_eq!(host_state(0xc), Some(0xc0));
        assert_eq!(host_state(0x2), Some(0x8));
        assert_eq!(host_state(0x200), Some(0x10));
        assert_eq!(host_state(0x14), None);
    }

    /// Exercise the same acquisition/evaluation/restoration sequence as the
    /// NGX job, without a GPU, stopping at each possible failing operation.
    #[test]
    fn upscale_restores_only_successful_transitions_on_every_result() {
        use std::cell::RefCell;

        let res = [
            (10, 0x4), (20, 0x8), (30, 0xc), (40, 0x10),
            (50, 0x2), (60, 0x2), (70, 0x2),
        ];
        let acquired = [0, 1, 2, 3, 6];
        for fail in 0..=6 {
            let events = RefCell::new(Vec::new());
            let mut reached = 0;
            let result = with_restored_textures(
                res,
                true,
                |i, state| {
                    events.borrow_mut().push(("transition", i, state));
                    let here = reached;
                    reached += 1;
                    if here == fail { Err("transition") } else { Ok(i) }
                },
                |color, depth, motion, exposure, output| {
                    assert_eq!((*color, *depth, *motion, exposure.copied(), *output), (0, 1, 2, Some(3), 6));
                    events.borrow_mut().push(("feature", 0, 0));
                    if fail == 5 { return Err("feature") }
                    events.borrow_mut().push(("evaluate", 0, 0));
                    if fail == 6 { return Err("evaluate") }
                    Ok(())
                },
                |resource, state| events.borrow_mut().push(("restore", resource, state)),
            );
            assert!(!result.is_ok());
            let events = events.into_inner();
            let restored: Vec<_> = events.iter().filter(|e| e.0 == "restore").copied().collect();
            let count = fail.min(acquired.len());
            let expected: Vec<_> = acquired[..count]
                .iter()
                .map(|&i| ("restore", res[i].0, host_state(res[i].1).unwrap()))
                .collect();
            assert_eq!(restored, expected, "failure at step {fail}");
            assert!(!restored.iter().any(|e| e.1 == res[4].0 || e.1 == res[5].0));
        }

        let events = RefCell::new(Vec::new());
        let success = with_restored_textures(
            res,
            false,
            |i, state| { events.borrow_mut().push(("transition", i, state)); Ok::<_, ()>(i) },
            |_, _, _, exposure, _| { assert!(exposure.is_none()); Ok(()) },
            |resource, state| events.borrow_mut().push(("restore", resource, state)),
        );
        assert!(success.is_ok());
        let restored: Vec<_> = events.into_inner().into_iter().filter(|e| e.0 == "restore").collect();
        assert_eq!(restored, [0, 1, 2, 3, 4, 5, 6].map(|i| ("restore", res[i].0, host_state(res[i].1).unwrap())));
    }

    #[test]
    fn without_the_switch_the_titles_own_runs() {
        if std::env::var_os("VICTORY_DLSS").is_none() {
            assert!(!serving());
        }
    }
}
