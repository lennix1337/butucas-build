//! NVIDIA DLSS Super Resolution and DLSS Frame Generation through NVIDIA
//! Streamline, loaded at run time from a folder of the user's; both off by
//! default.
//!
//! - `VICTORY_DLSS=1`: the title's FidelityFX upscaling (its `ffxDispatch`,
//!   served by `victory_hle::modules::fidelityfx`) is done by DLSS instead,
//!   from the same colour, depth, motion vectors, exposure and reactive mask
//!   into the same output, at the same place of the title's command list.
//!   `VICTORY_DLSS_MODE` (dlaa, quality, balanced, performance,
//!   ultraperformance; `title` is quality) is the render scale the app patches the title's
//!   renderer to; the DLSS mode follows the sizes the title then passes.
//!   `VICTORY_DLSS_PRESET` (default, j, k, l, m) picks the model.
//! - `VICTORY_FRAMEGEN=1`: DLSS Frame Generation (2x) on our present. The
//!   device's direct queue and the swap chain are made through Streamline's
//!   proxies; every present tags the depth and motion vectors of the last
//!   upscaling submitted before it, with constants made from it, and sends
//!   the latency markers Frame Generation needs (Reflex on). Needs the line
//!   of submissions (`VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1`).
//! - `VICTORY_REFLEX=on` (or `1`) or `boost`: Reflex by itself, whenever
//!   Streamline is loaded for one of the two above, with or without frame
//!   generation: `slReflexSleep` where the title asks for the reading that
//!   opens a frame's simulation ([`input_sampling`]), or where its frame
//!   begins when it reads input on few frames or none ([`frame_begins`]),
//!   each latency marker
//!   at its own time with the frame's token ([`reflex`] keeps the frames
//!   and says why the sleep goes there), and every ten seconds a line of
//!   what `slReflexGetState` reports. Unset, the calls made of Streamline
//!   are those made before the switch existed.
//! - `VICTORY_FG_PRESENT_TRACE=1`: adds the last host Present/marker
//!   observations to SDK skip warnings, not an attribution to an SDK frame.
//! - `VICTORY_DLSS_RR=1` (needs `VICTORY_DLSS=1`): loads DLSS Ray
//!   Reconstruction's plugin beside DLSS, checks support, logs the buffer
//!   tags the plugin says it needs, its version and its optimal render size
//!   for the title's output next to Super Resolution's. It does not draw:
//!   Super Resolution still takes every upscale, because the guide buffers
//!   (diffuse albedo, specular albedo, normals, roughness) of the title are
//!   not identified.
//! - `VICTORY_RR_TARGETS=1` (or a list of upscaling numbers): diagnostics
//!   that log the textures the title's passes write around the upscale
//!   ([`targets`]).
//! - `VICTORY_STREAMLINE_DIR`: the folder of `sl.interposer.dll`, its plugins
//!   and NGX's DLLs (default [`DEFAULT_DIR`]).
//!
//! Anything missing (the folder, a signature, a feature on this GPU, the
//! device hand-over) leaves the title's own upscaling and our plain present
//! as they were, with a warning in the log.
//!
//! Streamline is used with manual hooking: nothing of D3D12 or DXGI is
//! hooked globally; only the objects handed to `slUpgradeInterface` are
//! proxies (the device that makes the direct queue, the factory that makes
//! the swap chain, and what they make).

#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod abi;
mod hudless;
pub mod plan;
pub(crate) mod reflex;
pub(crate) mod runtime;
mod xess_inputs;
pub(crate) mod targets;

use hudless::{Tag, Use};
pub use plan::Mode;
pub use reflex::Reflex;

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::object::Object;

/// Where `sl.interposer.dll` is looked for without `VICTORY_STREAMLINE_DIR`.
pub const DEFAULT_DIR: &str = r"C:\dev\sdk\streamline-sdk-v2.14.16\bin\x64";
const INTERPOSER: &str = "sl.interposer.dll";
/// The project id NGX is given (engine "custom", no NVIDIA application id).
const PROJECT_ID: &CStr = c"6f0d7b2e-3a41-4c1e-9b57-2d8e4f1a9c30";
const ENGINE_VERSION: &CStr = c"VIctory 0.1";
/// The viewport of the upscaling; frame generation wants 0.
const VIEWPORT_DLSS: u32 = 1;
const VIEWPORT_FG: u32 = 0;

/// What the user asked for, read from the environment once.
#[derive(Clone, Debug)]
pub struct Asked {
    pub dlss: bool,
    pub framegen: bool,
    pub mode: Mode,
    pub preset: u32,
    pub dir: PathBuf,
    /// `VICTORY_DLSS_JITTER` and `VICTORY_DLSS_MV`: sign or scale fixes.
    pub jitter: [f32; 2],
    pub mvec: [f32; 2],
    /// `VICTORY_DLSS_REACTIVE=0`: the reactive mask is not given to DLSS.
    pub reactive: bool,
    /// `VICTORY_STREAMLINE_LOG=<folder>`: Streamline's own log there, verbose.
    pub log_dir: Option<PathBuf>,
    /// `VICTORY_FRAMEGEN_HUDLESS=0`: with frame generation, no colour
    /// without the interface is copied or tagged where the title draws its
    /// interface into the frame (Series X).
    pub hudless: bool,
    /// `VICTORY_STREAMLINE_PRESENT=1`: with DLSS and no frame generation,
    /// our swap chain is Streamline's proxy of it, so that Streamline sees
    /// the presents (its bookkeeping per frame).
    pub present_hook: bool,
    /// `VICTORY_REFLEX=on|1|boost`: Reflex by itself (the sleep before each
    /// frame's simulation, the markers at their times); `None`: as without
    /// the switch.
    pub reflex: Option<Reflex>,
    /// `VICTORY_DLSS_RR=1`: DLSS Ray Reconstruction's plugin is loaded beside DLSS (it needs `VICTORY_DLSS=1`); it loads and reports, it does not draw yet.
    pub rr: bool,
}

impl Asked {
    /// The switches; an unknown mode or preset name is an error.
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok();
        let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
        // Frame generation loaded ready but off (`VICTORY_FRAMEGEN_X=0`, for turning it on from
        // the menu) takes the swap chain for its proxy; the frame pacer needs the chain for itself,
        // so it is not loaded then (a factor picked in the menu applies at the next start). Where
        // Reflex or V-Sync stands the pacer down (`pace_thread::eligible`) it stays loaded.
        // (An unknown word is an error here too, not a silent "off".)
        let reflex = Reflex::from_switch(var("VICTORY_REFLEX").as_deref())?;
        let ready_dropped = on("VICTORY_FRAMEGEN")
            && crate::pacer::asked()
            && reflex.is_none()
            && !crate::switch::on("VICTORY_VSYNC")
            && var("VICTORY_FRAMEGEN_X").is_some_and(|v| v.trim() == "0");
        let framegen = on("VICTORY_FRAMEGEN") && !ready_dropped;
        let mode = match var("VICTORY_DLSS_MODE") {
            Some(name) => Mode::from_name(&name).ok_or_else(|| {
                format!("VICTORY_DLSS_MODE={name}: not one of dlaa, quality, balanced, performance, ultraperformance, title")
            })?,
            // Frame generation alone keeps the scene at the output's size.
            None if framegen && !on("VICTORY_DLSS") => Mode::Dlaa,
            None => Mode::Quality,
        };
        let preset = match var("VICTORY_DLSS_PRESET") {
            Some(name) => plan::preset(&name)
                .ok_or_else(|| format!("VICTORY_DLSS_PRESET={name}: not one of default, e, f, j, k, l, m"))?,
            None => 0,
        };
        Ok(Asked {
            dlss: on("VICTORY_DLSS"),
            framegen,
            mode,
            preset,
            dir: var("VICTORY_STREAMLINE_DIR").map_or_else(|| PathBuf::from(DEFAULT_DIR), PathBuf::from),
            jitter: plan::pair(var("VICTORY_DLSS_JITTER").as_deref()),
            mvec: plan::pair(var("VICTORY_DLSS_MV").as_deref()),
            reactive: var("VICTORY_DLSS_REACTIVE").is_none_or(|v| v.trim() != "0"),
            log_dir: var("VICTORY_STREAMLINE_LOG").filter(|v| !v.trim().is_empty() && v.trim() != "0").map(PathBuf::from),
            hudless: var("VICTORY_FRAMEGEN_HUDLESS").is_none_or(|v| v.trim() != "0"),
            // (With ready frame generation dropped, its proxy no longer sees the presents.)
            present_hook: on("VICTORY_STREAMLINE_PRESENT") || ready_dropped,
            reflex,
            rr: on("VICTORY_DLSS_RR"),
        })
    }

    pub fn any(&self) -> bool {
        self.dlss || self.framegen
    }
}

/// What [`init`] made available: the upscaling (the title's renderer may be
/// patched to the FidelityFX path for it) and frame generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub dlss: bool,
    pub framegen: bool,
}

/// One upscaling the title asked for: a FidelityFX `ffxDispatch` of an
/// upscale, in its own terms (`victory_hle::modules::fidelityfx` reads it).
#[derive(Clone, Copy, Debug)]
pub struct Upscale {
    /// The FidelityFX context.
    pub context: usize,
    /// The title's command list.
    pub list: *const Object,
    /// Colour, depth, motion vectors, exposure, reactive mask, transparency
    /// and composition mask, output: the title's resource (null if none) and
    /// the FidelityFX state it is in.
    pub resources: [(*const Object, u32); 7],
    pub camera: plan::Camera,
    pub pre_exposure: f32,
    pub frame_ms: f32,
}

// SAFETY: pointers to title objects that live until the list has run (the
// title's part, as on the console); nothing else is shared.
unsafe impl Send for Upscale {}

pub const COLOUR: usize = 0;
pub const DEPTH: usize = 1;
pub const MOTION: usize = 2;
pub const EXPOSURE: usize = 3;
pub const REACTIVE: usize = 4;
pub const OUTPUT: usize = 6;

/// What became of an upscaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// DLSS does it: the title's own must not run.
    Dlss,
    /// Only noted for frame generation: the title's own runs.
    Noted,
    /// Neither: the title's own runs. Why, for the log.
    No(&'static str),
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// The library's exported functions.
struct Sl {
    _library: runtime::Library,
    init: abi::SlInit,
    is_feature_supported: abi::SlIsFeatureSupported,
    evaluate_feature: abi::SlEvaluateFeature,
    free_resources: abi::SlFreeResources,
    set_tag_for_frame: abi::SlSetTagForFrame,
    get_feature_requirements: abi::SlGetFeatureRequirements,
    get_feature_version: abi::SlGetFeatureVersion,
    upgrade_interface: abi::SlUpgradeInterface,
    set_constants: abi::SlSetConstants,
    get_native_interface: abi::SlGetNativeInterface,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_d3d_device: abi::SlSetD3DDevice,
    shutdown: abi::SlShutdown,
}

static SL: OnceLock<Sl> = OnceLock::new();

/// What is on once the library is in: the switches and the features found.
struct Plan {
    asked: Asked,
    dlss: bool,
    framegen: bool,
    /// Reflex by itself: asked for (`VICTORY_REFLEX`) and, with the latency
    /// markers, supported here.
    reflex: Option<Reflex>,
    /// DLSS Ray Reconstruction: asked for (VICTORY_DLSS_RR), DLSS on, and supported here.
    rr: bool,
}

static PLAN: OnceLock<Plan> = OnceLock::new();

/// The per-feature functions, once the device is set.
#[derive(Default)]
struct Functions {
    dlss_optimal: Option<abi::SlDlssGetOptimalSettings>,
    dlss_set_options: Option<abi::SlDlssSetOptions>,
    dlssd_optimal: Option<abi::SlDlssdGetOptimalSettings>,
    dlssg_set_options: Option<abi::SlDlssgSetOptions>,
    dlssg_get_state: Option<abi::SlDlssgGetState>,
    reflex_set_options: Option<abi::SlReflexSetOptions>,
    pcl_set_marker: Option<abi::SlPclSetMarker>,
    /// Looked up with `VICTORY_REFLEX` only.
    reflex_sleep: Option<abi::SlReflexSleep>,
    reflex_get_state: Option<abi::SlReflexGetState>,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
static DLSS_READY: AtomicBool = AtomicBool::new(false);
/// The RR plugin answers (its functions were found at the device). It never means RR draws.
static RR_READY: AtomicBool = AtomicBool::new(false);
static FG_READY: AtomicBool = AtomicBool::new(false);
/// Reflex by itself runs (`VICTORY_REFLEX`, its functions found, its options
/// set): the sleep before each frame's simulation and the markers at their
/// times. While it is false every call made of Streamline is as without the
/// switch.
static REFLEX_READY: AtomicBool = AtomicBool::new(false);
/// The frames Reflex by itself has markers for, shared by the title's
/// threads and the presenting one. Held from deciding a frame's markers
/// until their token is made ([`TOKENS`] is then held), and let go before
/// the markers are sent ([`send_markers`]): so they leave in order without
/// another thread's submission waiting here for `slPCLSetMarker`. Never
/// held across the sleep, and never while waiting for [`CALLS`] (the
/// present takes that one first).
static REFLEX_FRAMES: Mutex<reflex::Frames> = Mutex::new(reflex::Frames::new());
/// Since the last Reflex line, by where the sleep was made ([`AT_READING`],
/// [`AT_ORIGIN`]): the sleeps, the microseconds they took in all, and the
/// longest of them.
static REFLEX_SLEEPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static REFLEX_SLEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static REFLEX_SLEPT_LONGEST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The sleep at the reading that opens a simulation ([`input_sampling`]).
const AT_READING: usize = 0;
/// The sleep at the origin wait of a frame with no simulation to take
/// ([`frame_begins`]).
const AT_ORIGIN: usize = 1;
/// A Reflex sleep took longer than [`reflex::SLEEP_TOO_LONG_US`]: none is
/// asked for any more ([`reflex_sleep`]); the markers go on.
static REFLEX_SLEEP_OFF: AtomicBool = AtomicBool::new(false);
/// Since the last Reflex line, microseconds: what the threads waited for
/// [`TOKENS`] in all, and the longest wait.
static REFLEX_TOKEN_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// When the last Reflex line was made (the presenting thread's alone).
static REFLEX_LINE: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Streamline's proxies kept for frame generation: the device that made the
/// direct queue and the queue the swap chain is made on.
struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Proxies {}
// SAFETY: as above.
unsafe impl Sync for Proxies {}

static PROXIES: OnceLock<Proxies> = OnceLock::new();
/// Our present goes through Streamline's swap chain.
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);
/// Our swap chain is Streamline's proxy of it ([`present_hooked`]).
static PRESENT_HOOKED: AtomicBool = AtomicBool::new(false);

/// Library calls that are not thread safe, and what the upscaling keeps
/// between frames, one caller at a time.
#[derive(Default)]
struct Calls {
    /// Only successful optimal render sizes, by output size and mode.
    optimal: Vec<([u32; 2], u32, [u32; 2])>,
    /// The mode, sizes and preset the last options named.
    last: Option<(u32, [u32; 2], [u32; 2])>,
    /// Frame generation: on, the frames for each rendered one last asked of it (0 off), and
    /// the frame whose simulation began.
    framegen_on: bool,
    framegen_times: u32,
    fg_previous_sizes: Option<plan::FgSizes>,
    fg_previous_view: Option<plan::FgView>,
    fg_last_index: Option<u32>,
    simulating: Option<u32>,
    /// DLSS-G was switched on in this run, so it may have evaluated.
    fg_evaluated: bool,
    /// A change to 3x or more that waits for DLSS-G to be done ([`hold_for_more`]).
    fg_change: Option<FgChange>,
}

/// What the last generated present's inputs signal when DLSS-G is done with them.
struct FgChange {
    done: Option<(ID3D12Fence, u64)>,
    presents: u32,
}

// SAFETY: a D3D12 fence is free-threaded, and only its completed value is read.
unsafe impl Send for FgChange {}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    optimal: Vec::new(),
    last: None,
    framegen_on: false,
    framegen_times: 0,
    fg_previous_sizes: None,
    fg_previous_view: None,
    fg_last_index: None,
    simulating: None,
    fg_evaluated: false,
    fg_change: None,
});

fn calls() -> std::sync::MutexGuard<'static, Calls> {
    CALLS.lock().unwrap_or_else(|e| e.into_inner())
}

// Counters since the last frame-rate line: upscalings done by DLSS, failed,
// left to the title; presents with frame generation on and off, frames it
// reported shown; and in all.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static FORWARDED: AtomicU64 = AtomicU64::new(0);
static FG_ON: AtomicU64 = AtomicU64::new(0);
static FG_OFF: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN: AtomicU64 = AtomicU64::new(0);
static EVALUATED_ALL: AtomicU64 = AtomicU64::new(0);
static FG_STATUS: AtomicU32 = AtomicU32::new(0);
/// Presents with frame generation on, and frames reported by all successful SDK
/// state queries (the SDK resets this count at every query).
static FG_ON_ALL: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN_ALL: AtomicU64 = AtomicU64::new(0);
static FG_STATE_OK: AtomicU64 = AtomicU64::new(0);
static FG_STATE_FAILED: AtomicU64 = AtomicU64::new(0);
static FG_SNAPSHOT_OK: AtomicU64 = AtomicU64::new(0);
static FG_SNAPSHOT_REFUSED: AtomicU64 = AtomicU64::new(0);
/// Upscalings noted so far (their ids).
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
/// [`check`] presents from its one thread, with nothing else submitting.
static CHECKING: AtomicBool = AtomicBool::new(false);

/// Native NGX cannot share ownership with an initialized or planned Streamline
/// instance, even if feature initialization subsequently failed.
#[cfg(dlss)]
pub(crate) fn native_ngx_owner_conflict() -> bool {
    SL.get().is_some() || PLAN.get().is_some()
}

/// Loads Streamline from `asked.dir` and asks for what `asked` names; call
/// once, before the host device is made (`crate::host::host`) and before the
/// title's imports are bound. Fails soft: what is not there is logged and
/// left off.
pub fn init(asked: &Asked) -> Available {
    if asked.rr && !asked.dlss {
        tracing::warn!(id = "E-GPU-STREAMLINE-VICTORY-DLSS-RR-1", "VICTORY_DLSS_RR=1: Ray Reconstruction takes the place of DLSS Super Resolution at the title's upscale, so it needs VICTORY_DLSS=1; it stays off");
    }
    if !asked.any() {
        // Reflex by itself rides on a Streamline that is loaded for DLSS or
        // frame generation: alone it loads nothing.
        if let Some(reflex) = asked.reflex {
            tracing::warn!(
                id = "E-GPU-STREAMLINE-VICTORY-REFLEX-STREAMLINE-LOADED",
                "VICTORY_REFLEX={}: Streamline is not loaded (neither VICTORY_DLSS=1 nor VICTORY_FRAMEGEN=1); Reflex stays off",
                reflex.name()
            );
        }
        return Available::default();
    }
    match load_and_init(asked, true) {
        Ok(available) => available,
        Err(why) => {
            tracing::warn!(
                folder = %asked.dir.display(),
                id = "E-GPU-STREAMLINE-STREAMLINE-DLSS-FRAME-GENERATION",
                "Streamline: {why}; DLSS and frame generation stay off, the title's own upscaling and our present run"
            );
            Available::default()
        }
    }
}

fn load_and_init(asked: &Asked, require_line: bool) -> Result<Available, String> {
    let path = std::path::absolute(asked.dir.join(INTERPOSER)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {INTERPOSER} in that folder (VICTORY_STREAMLINE_DIR)"));
    }
    let _pinned = verify_signature(&path)?;
    let sl = load(&path)?;
    let sl = SL.get_or_init(|| sl);
    let dir_wide: Vec<u16> = runtime::wide(&asked.dir);
    let paths = [dir_wide.as_ptr()];
    let log_wide = asked.log_dir.as_deref().map(runtime::wide);
    // Frame generation presents from the line's thread, in order with the
    // submissions: without the line it is not loaded at all.
    let framegen_asked = asked.framegen && (!require_line || line_asked());
    if asked.framegen && !framegen_asked {
        tracing::warn!(
            id = "E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-NEEDS",
            "DLSS Frame Generation needs the line of submissions (VICTORY_THIN=1 or VICTORY_ASYNC_SUBMIT=1): frame generation stays off"
        );
    }
    if framegen_asked {
        // Before slInit: what DLSS-G and Streamline are asked then sees what was unlocked.
        crate::mfg::install(framegen_times());
    }
    let mut features = Vec::new();
    if asked.dlss {
        features.push(abi::FEATURE_DLSS);
        if asked.rr {
            features.push(abi::FEATURE_DLSS_RR);
        }
    }
    if framegen_asked {
        features.extend([abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL]);
    } else if asked.reflex.is_some() {
        // Reflex by itself: it and the latency markers without frame
        // generation (with it, they are in the list already).
        features.extend([abi::FEATURE_REFLEX, abi::FEATURE_PCL]);
    }
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: if asked.log_dir.is_some() { abi::LOG_VERBOSE } else { abi::LOG_DEFAULT },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: 1,
        path_to_logs_and_data: log_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No downloads (OTA): only what is in the folder runs.
        flags: abi::DISABLE_CL_STATE_TRACKING
            | abi::DISABLE_DEBUG_TEXT
            | abi::USE_MANUAL_HOOKING
            | abi::USE_DXGI_FACTORY_PROXY
            | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: ENGINE_VERSION.as_ptr(),
        project_id: PROJECT_ID.as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: a filled preferences structure; the library copies what it keeps.
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != 0 {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    let adapter = default_adapter();
    let luid = adapter.as_ref().map(|a| a.1);
    let supported = |feature: u32| -> Result<(), String> {
        let Some(luid) = luid else { return Err("no adapter".into()) };
        let info = abi::AdapterInfo {
            base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
            device_luid: std::ptr::from_ref(&luid).cast(),
            device_luid_size: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description that lives through the call.
        let code = unsafe { (sl.is_feature_supported)(feature, &info) };
        if code == 0 { Ok(()) } else { Err(format!("{} ({code})", abi::result_name(code))) }
    };
    let dlss = asked.dlss && report("DLSS Super Resolution", abi::FEATURE_DLSS, supported(abi::FEATURE_DLSS), sl);
    let rr = asked.rr && asked.dlss && report("DLSS Ray Reconstruction", abi::FEATURE_DLSS_RR, supported(abi::FEATURE_DLSS_RR), sl);
    if rr {
        log_required_tags(sl, abi::FEATURE_DLSS_RR, "DLSS Ray Reconstruction");
    }
    let generation = framegen_asked && report("DLSS Frame Generation", abi::FEATURE_DLSS_G, supported(abi::FEATURE_DLSS_G), sl);
    // Reflex is asked about once: for frame generation, which needs it, or
    // for itself (`VICTORY_REFLEX`). Without the switch this is the check
    // frame generation made before, at the same place.
    let reflex_supported =
        (generation || asked.reflex.is_some()) && report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl);
    let framegen = generation && reflex_supported;
    if framegen_asked && !framegen {
        crate::mfg::report(0);
    }
    // Reflex by itself needs the latency markers too (the guide: they are
    // supported on every GPU; asked all the same).
    let reflex = asked
        .reflex
        .filter(|_| reflex_supported && report("PC latency markers (PCL)", abi::FEATURE_PCL, supported(abi::FEATURE_PCL), sl));
    match (asked.reflex, reflex) {
        (Some(mode), Some(_)) => {
            tracing::info!(mode = mode.name(), "Streamline: Reflex by itself is asked for (VICTORY_REFLEX) and supported")
        }
        (Some(mode), None) => tracing::warn!(
            id = "E-GPU-STREAMLINE-VICTORY-REFLEX-REFLEX-LATENCY",
            "VICTORY_REFLEX={}: Reflex or its latency markers are not supported here; Reflex by itself stays off",
            mode.name()
        ),
        (None, _) => {}
    }
    tracing::info!(
        library = %path.display(),
        sdk = "2.14.16",
        adapter = adapter.as_ref().map_or("?", |a| a.0.as_str()),
        dlss,
        framegen,
        mode = asked.mode.name(),
        preset = asked.preset,
        "Streamline loaded (manual hooking, no downloads)"
    );
    if asked.rr {
        tracing::info!(rr, "Streamline: DLSS Ray Reconstruction is asked for (VICTORY_DLSS_RR); it loads and reports, it does not draw yet");
    }
    let _ = PLAN.set(Plan { asked: asked.clone(), dlss, framegen, reflex, rr });
    Ok(Available { dlss, framegen })
}

/// Logs whether a feature is supported, with its requirements; whether it is.
fn report(name: &str, feature: u32, supported: Result<(), String>, sl: &Sl) -> bool {
    let mut requirements: abi::FeatureRequirements = unsafe_zeroed_requirements();
    // SAFETY: a structure to fill.
    let asked = unsafe { (sl.get_feature_requirements)(feature, &mut requirements) };
    let needs = (asked == 0).then(|| {
        format!(
            "OS {} (needs {}), driver {} (needs {}){}{}",
            requirements.os_version_detected,
            requirements.os_version_required,
            requirements.driver_version_detected,
            requirements.driver_version_required,
            if requirements.flags & abi::REQUIRES_HARDWARE_SCHEDULING != 0 { ", hardware GPU scheduling" } else { "" },
            if requirements.flags & abi::REQUIRES_VSYNC_OFF != 0 { ", v-sync off" } else { "" },
        )
    });
    match supported {
        Ok(()) => {
            tracing::info!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is supported on this GPU");
            true
        }
        Err(why) => {
            tracing::warn!(requirements = needs.as_deref().unwrap_or("?"), id = "E-GPU-STREAMLINE-STREAMLINE-SUPPORTED-HERE", "Streamline: {name} is not supported here: {why}");
            false
        }
    }
}

/// Logs the buffer tags a feature's plugin says it needs, by name, so the
/// required set is read from the plugin and not guessed.
fn log_required_tags(sl: &Sl, feature: u32, name: &str) {
    let mut requirements = unsafe_zeroed_requirements();
    // SAFETY: a structure to fill.
    let code = unsafe { (sl.get_feature_requirements)(feature, &mut requirements) };
    if code != 0 {
        tracing::warn!(id = "E-GPU-STREAMLINE-STREAMLINE-REQUIREMENTS-READ", "Streamline: {name}: no requirements to read: {} ({code})", abi::result_name(code));
        return;
    }
    let count = requirements.num_required_tags as usize;
    if requirements.required_tags.is_null() || !(1..=64).contains(&count) {
        tracing::info!("Streamline: {name} names no required buffer tags");
        return;
    }
    // SAFETY: the plugin's list, valid for the count it names, read at once.
    let raw = unsafe { std::slice::from_raw_parts(requirements.required_tags, count) }.to_vec();
    let names: Vec<&str> = raw.iter().map(|&kind| abi::buffer_name(kind)).collect();
    tracing::info!(tags = ?names, kinds = ?raw, "Streamline: {name} says it needs these buffer tags");
}

fn unsafe_zeroed_requirements() -> abi::FeatureRequirements {
    // SAFETY: plain data; pointers null, counts zero.
    let mut r: abi::FeatureRequirements = unsafe { std::mem::zeroed() };
    r.base = abi::BaseStructure::new(abi::FEATURE_REQUIREMENTS, 2);
    r
}

/// Whether the switches turn the line of submissions on (frame generation
/// presents from its thread, in order with the submissions).
fn line_asked() -> bool {
    let on = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
    on("VICTORY_THIN") || on("VICTORY_ASYNC_SUBMIT")
}

// Opt-in last observations, not a coherent snapshot of the SDK's queues.
// Each packed pair is one atomic observation; no lock or SDK call is added.
static FG_TRACE_START: AtomicU64 = AtomicU64::new(0);
static FG_TRACE_END: AtomicU64 = AtomicU64::new(0);
static FG_TRACE_CALL: AtomicU64 = AtomicU64::new(0);
static FG_TRACE_RETURN: AtomicU64 = AtomicU64::new(0);
static FG_TRACE_TITLE: AtomicU64 = AtomicU64::new(0);

fn fg_trace_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FG_PRESENT_TRACE").is_some_and(|v| v == "1"))
}

fn fg_trace_pair(index: u32, thread: u32) -> u64 {
    u64::from(index) << 32 | u64::from(thread)
}

fn fg_trace_observation(pair: u64) -> (u32, u32) {
    ((pair >> 32) as u32, pair as u32)
}

fn fg_trace_skip(text: &str) -> bool {
    text.contains("Out of order frame - will skip the present")
        || text.contains("Couldn't lock the mutex on sync present - will skip the present")
        || text.contains("Couldn't lock mutex on sync present - will skip the present")
}

fn fg_trace_marker(marker: u32, index: u32) {
    let slot = match marker {
        abi::PRESENT_START => &FG_TRACE_START,
        abi::PRESENT_END => &FG_TRACE_END,
        _ => return,
    };
    if fg_trace_on() {
        slot.store(fg_trace_pair(index, crate::host::thread_id()), Relaxed);
    }
}

#[cfg(test)]
#[test]
fn fg_trace_keeps_index_and_thread_and_matches_only_skips() {
    for pair in [(0, 0), (9, 22676), (u32::MAX, u32::MAX)] {
        assert_eq!(fg_trace_observation(fg_trace_pair(pair.0, pair.1)), pair);
    }
    assert!(fg_trace_skip("dlfgPresent.cpp:1553[presentFrame] Couldn't lock the mutex on sync present - will skip the present."));
    assert!(fg_trace_skip("dlfgPresent.cpp:1553[presentFrame] Couldn't lock mutex on sync present - will skip the present."));
    assert!(fg_trace_skip("dlfgPresent.cpp:1563[presentFrame] Out of order frame - will skip the present."));
    assert!(!fg_trace_skip("Exceeded VRAM budget"));
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    // The one list of what Streamline says that is no fault (the plugin not asked for, its own
    // reset of a timer, a backbuffer extent it fills in, the alignment of a clone), shared with
    // the other frame generation path: what is not on it stays a warning.
    match runtime::told(kind, text) {
        runtime::Told::Error => tracing::error!(target: "streamline", id = "E-GPU-STREAMLINE-EVENT", "{text}"),
        runtime::Told::Warn if fg_trace_skip(text) && fg_trace_on() => tracing::warn!(
            target: "streamline",
            id = "E-GPU-STREAMLINE-EVENT",
            callback_tid = crate::host::thread_id(),
            last_title_present = FG_TRACE_TITLE.load(Relaxed),
            last_start_index_tid = ?fg_trace_observation(FG_TRACE_START.load(Relaxed)),
            last_end_index_tid = ?fg_trace_observation(FG_TRACE_END.load(Relaxed)),
            last_call_index_tid = ?fg_trace_observation(FG_TRACE_CALL.load(Relaxed)),
            last_return_index_tid = ?fg_trace_observation(FG_TRACE_RETURN.load(Relaxed)),
            "{text} (last host observations, not SDK frame attribution)"
        ),
        runtime::Told::Warn => match runtime::said(text) {
            Some(times) => tracing::warn!(target: "streamline", id = "E-GPU-STREAMLINE-EVENT", times, "{text}"),
            None => tracing::debug!(target: "streamline", "{text}"),
        },
        runtime::Told::Debug => tracing::debug!(target: "streamline", "{text}"),
    }
}

/// The adapter the device is on (`VICTORY_ADAPTER`'s, else the first), its
/// name and LUID.
fn default_adapter() -> Option<(String, windows::Win32::Foundation::LUID)> {
    // SAFETY: plain DXGI queries.
    unsafe {
        let adapter = match crate::host::chosen_adapter() {
            Some(adapter) => adapter,
            None => CreateDXGIFactory1::<IDXGIFactory1>().ok()?.EnumAdapters1(0).ok()?,
        };
        let desc = adapter.GetDesc1().ok()?;
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        Some((String::from_utf16_lossy(&desc.Description[..len]), desc.AdapterLuid))
    }
}

/// The Authenticode signature of `path` (NVIDIA signs its DLLs), checked
/// without going online. Keeps a read-shared handle open and passes it to
/// `WinVerifyTrust` so the caller can hold it across `LoadLibraryExW` (no TOCTOU swap).
pub(crate) fn verify_signature(path: &Path) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::WinTrust::*;
    let pinned = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(path)
        .map_err(|e| format!("{} could not be opened for signature check ({e})", path.display()))?;
    let file = runtime::wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: pinned.as_raw_handle(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: filled structures and `pinned` handle live through both calls.
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: as above; closes the state the first call opened.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    if code == 0 {
        Ok(pinned)
    } else {
        Err(format!("{} is not validly signed ({:#x})", path.display(), code as u32))
    }
}

fn load(path: &Path) -> Result<Sl, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    // Its own folder and System32 only, never the current folder.
    // SAFETY: `path` was verified by `verify_signature` before loading.
    let library = unsafe {
        runtime::Library::load(path, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32, true)
    }
    .map_err(|e| format!("{INTERPOSER} did not load ({e})"))?;
    // SAFETY: each export has the signature declared in `abi`.
    unsafe {
        Ok(Sl {
            init: library.symbol(c"slInit")?,
            is_feature_supported: library.symbol(c"slIsFeatureSupported")?,
            evaluate_feature: library.symbol(c"slEvaluateFeature")?,
            free_resources: library.symbol(c"slFreeResources")?,
            set_tag_for_frame: library.symbol(c"slSetTagForFrame")?,
            get_feature_requirements: library.symbol(c"slGetFeatureRequirements")?,
            get_feature_version: library.symbol(c"slGetFeatureVersion")?,
            upgrade_interface: library.symbol(c"slUpgradeInterface")?,
            set_constants: library.symbol(c"slSetConstants")?,
            get_native_interface: library.symbol(c"slGetNativeInterface")?,
            get_feature_function: library.symbol(c"slGetFeatureFunction")?,
            get_new_frame_token: library.symbol(c"slGetNewFrameToken")?,
            set_d3d_device: library.symbol(c"slSetD3DDevice")?,
            shutdown: library.symbol(c"slShutdown")?,
            _library: library,
        })
    }
}

/// Whether the title's FidelityFX calls are to be served (DLSS or frame
/// generation is on): `victory_hle` then puts its own in front of them.
pub fn serving() -> bool {
    PLAN.get().is_some_and(|p| p.dlss || p.framegen)
}

/// Whether DLSS is to take the title's upscale dispatches (`VICTORY_DLSS=1`
/// and Streamline loaded).
pub fn upscaling() -> bool {
    PLAN.get().is_some_and(|p| p.dlss)
}

/// The host device is made: Streamline is given it (`slSetD3DDevice`), the
/// feature functions are fetched, and, for frame generation, the direct
/// queue is made through Streamline's device proxy. The native queue to use
/// for everything, if it was made here.
pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let plan = PLAN.get()?;
    let sl = SL.get()?;
    // SAFETY: the native device.
    let code = unsafe { (sl.set_d3d_device)(device.as_raw()) };
    if code != 0 {
        tracing::warn!(
            id = "E-GPU-STREAMLINE-STREAMLINE-SLSETD3DDEVICE-FAILED-DLSS",
            "Streamline: slSetD3DDevice failed: {} ({code}); DLSS and frame generation stay off",
            abi::result_name(code)
        );
        return None;
    }
    let function = |feature: u32, name: &CStr| -> Option<*mut c_void> {
        let mut f = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name and an out pointer.
        let code = unsafe { (sl.get_feature_function)(feature, name.as_ptr(), &mut f) };
        if code != 0 || f.is_null() {
            tracing::warn!(
                id = "E-GPU-STREAMLINE-STREAMLINE",
                "Streamline: no {} ({}, {code})",
                name.to_string_lossy(),
                abi::result_name(code)
            );
            return None;
        }
        Some(f)
    };
    macro_rules! f {
        ($feature:expr, $name:literal, $t:ty) => {
            // SAFETY: the function of that name has the header's signature.
            function($feature, $name).map(|f| unsafe { std::mem::transmute::<*mut c_void, $t>(f) })
        };
    }
    let mut functions = Functions::default();
    if plan.dlss {
        functions.dlss_optimal = f!(abi::FEATURE_DLSS, c"slDLSSGetOptimalSettings", abi::SlDlssGetOptimalSettings);
        functions.dlss_set_options = f!(abi::FEATURE_DLSS, c"slDLSSSetOptions", abi::SlDlssSetOptions);
        let ready = functions.dlss_optimal.is_some() && functions.dlss_set_options.is_some();
        log_version(sl, abi::FEATURE_DLSS, "DLSS Super Resolution");
        DLSS_READY.store(ready, Release);
    }
    if plan.rr {
        functions.dlssd_optimal = f!(abi::FEATURE_DLSS_RR, c"slDLSSDGetOptimalSettings", abi::SlDlssdGetOptimalSettings);
        log_version(sl, abi::FEATURE_DLSS_RR, "DLSS Ray Reconstruction");
    }
    let mut queue = None;
    // Whether Reflex's options were set (they are set once).
    let mut reflex_set = false;
    if plan.framegen {
        functions.dlssg_set_options = f!(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions", abi::SlDlssgSetOptions);
        functions.dlssg_get_state = f!(abi::FEATURE_DLSS_G, c"slDLSSGGetState", abi::SlDlssgGetState);
        functions.reflex_set_options = f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions);
        functions.pcl_set_marker = f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker);
        log_version(sl, abi::FEATURE_DLSS_G, "DLSS Frame Generation");
        log_version(sl, abi::FEATURE_REFLEX, "Reflex");
        let have = functions.dlssg_set_options.is_some()
            && functions.dlssg_get_state.is_some()
            && functions.reflex_set_options.is_some()
            && functions.pcl_set_marker.is_some();
        if have {
            if let Some(reflex) = functions.reflex_set_options {
                // Low latency, which frame generation needs; with
                // `VICTORY_REFLEX` the mode that names (low latency too, or
                // with boost).
                let options = reflex_options(plan.reflex.map_or(abi::REFLEX_LOW_LATENCY, Reflex::sl_mode));
                // SAFETY: filled options.
                let code = unsafe { reflex(&options) };
                match plan.reflex {
                    None => {
                        tracing::info!(code, result = abi::result_name(code), "Streamline: Reflex low latency on (needed by frame generation)")
                    }
                    Some(mode) => tracing::info!(
                        code,
                        result = abi::result_name(code),
                        mode = mode.name(),
                        "Streamline: Reflex options set (VICTORY_REFLEX; frame generation needs low latency as well)"
                    ),
                }
                reflex_set = true;
            }
            queue = proxied_queue(sl, device);
        }
        FG_READY.store(have && queue.is_some(), Release);
        // What the card generates, asked at once (nothing is presented yet) for the log, the menu
        // and the launchers.
        if have && queue.is_some()
            && let Some(get_state) = functions.dlssg_get_state
        {
            let mut state = abi::DlssgState::default();
            let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
            // SAFETY: a structure to fill, no options.
            let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
            if fg_call_done(code) && state.num_frames_to_generate_max > 0 {
                crate::mfg::report(crate::mfg::highest(state.num_frames_to_generate_max));
            }
        }
        if !(have && queue.is_some()) {
            tracing::warn!(id = "E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-STAYS", "DLSS Frame Generation stays off: the device hand-over to Streamline did not complete");
        }
    }
    // Reflex by itself (`VICTORY_REFLEX`): its functions whenever Streamline
    // is loaded, with or without frame generation.
    let mut reflex_ready = false;
    if let Some(mode) = plan.reflex {
        // (With frame generation the first two were looked up just above.)
        functions.reflex_set_options =
            functions.reflex_set_options.or_else(|| f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions));
        functions.pcl_set_marker = functions.pcl_set_marker.or_else(|| f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker));
        functions.reflex_sleep = f!(abi::FEATURE_REFLEX, c"slReflexSleep", abi::SlReflexSleep);
        functions.reflex_get_state = f!(abi::FEATURE_REFLEX, c"slReflexGetState", abi::SlReflexGetState);
        if !plan.framegen {
            log_version(sl, abi::FEATURE_REFLEX, "Reflex");
        }
        // The sleep and the markers are both needed: one without the other
        // is no Reflex (its guide asks for both, always).
        match (functions.reflex_set_options, functions.reflex_sleep, functions.pcl_set_marker) {
            (Some(set_options), Some(_), Some(_)) => {
                // The guide: the options are set at least once.
                if !reflex_set {
                    let options = reflex_options(mode.sl_mode());
                    // SAFETY: filled options; nothing else calls the library yet.
                    let code = unsafe { set_options(&options) };
                    tracing::info!(code, result = abi::result_name(code), mode = mode.name(), "Streamline: Reflex options set (VICTORY_REFLEX)");
                }
                reflex_ready = true;
                tracing::info!(
                    mode = mode.name(),
                    frame_generation = plan.framegen,
                    state_line = functions.reflex_get_state.is_some(),
                    "Reflex by itself is on: slReflexSleep where the title's frame begins, each latency marker at its own time, a line of its state every ten seconds"
                );
            }
            _ => tracing::warn!(
                id = "E-GPU-STREAMLINE-VICTORY-REFLEX-REFLEX-LATENCY-2",
                "VICTORY_REFLEX={}: a Reflex or latency-marker function is missing; Reflex by itself stays off (frame generation's own markers as without the switch)",
                mode.name()
            ),
        }
    }
    let _ = FUNCTIONS.set(functions);
    RR_READY.store(plan.rr && FUNCTIONS.get().is_some_and(|f| f.dlssd_optimal.is_some()), Release);
    // (After the functions: a title thread that sees this finds them.)
    if reflex_ready {
        REFLEX_READY.store(true, Release);
    }
    queue
}

/// `sl::ReflexOptions` for `mode`: no frame limit, the markers not used to
/// optimize (the header: left unset unless the Reflex team says so), the
/// latency ping as the window message it is by default.
fn reflex_options(mode: u32) -> abi::ReflexOptions {
    abi::ReflexOptions {
        base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
        mode,
        frame_limit_us: 0,
        use_markers_to_optimize: false,
        virtual_key: 0,
        id_thread: 0,
    }
}

fn log_version(sl: &Sl, feature: u32, name: &str) {
    let mut version = abi::FeatureVersion {
        base: abi::BaseStructure::new(abi::FEATURE_VERSION, 1),
        version_sl: abi::Version::default(),
        version_ngx: abi::Version::default(),
    };
    // SAFETY: a structure to fill.
    let code = unsafe { (sl.get_feature_version)(feature, &mut version) };
    if code == 0 {
        tracing::info!(streamline = %version.version_sl, ngx = %version.version_ngx, "Streamline: {name} loaded");
    } else {
        tracing::warn!(id = "E-GPU-STREAMLINE-STREAMLINE-HAS-VERSION", "Streamline: {name} has no version: {} ({code})", abi::result_name(code));
    }
}

/// The direct queue, made through Streamline's proxy of `device` (frame
/// generation hooks queue creation); the native queue is returned for our
/// use and the proxy kept for the swap chain.
fn proxied_queue(sl: &Sl, device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let mut raw = device.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the device.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == device.as_raw() {
        tracing::warn!(id = "E-GPU-STREAMLINE-STREAMLINE-DEVICE-UPGRADED", "Streamline: the device was not upgraded: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the proxy's one reference, now ours.
    let proxy_device = unsafe { ID3D12Device::from_raw(raw) };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    // SAFETY: plain queue creation through the proxy.
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-STREAMLINE-STREAMLINE-QUEUE-DEVICE-PROXY", "Streamline: no queue from the device proxy");
            return None;
        }
    };
    let mut native = std::ptr::null_mut();
    // SAFETY: a proxy queue; the native one comes back with a reference.
    let code = unsafe { (sl.get_native_interface)(proxy_queue.as_raw(), &mut native) };
    if code != 0 || native.is_null() {
        tracing::warn!(id = "E-GPU-STREAMLINE-STREAMLINE-NATIVE-QUEUE-BEHIND", "Streamline: no native queue behind the proxy: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the reference slGetNativeInterface added.
    let native = unsafe { ID3D12CommandQueue::from_raw(native) };
    tracing::info!("Streamline: the direct queue was made through the device proxy (frame generation)");
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue });
    Some(native)
}

/// For frame generation: Streamline's proxy of `factory` and the queue
/// proxy to make the swap chain with; `None` to make it as before.
pub(crate) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    if !FG_READY.load(Acquire) {
        return None;
    }
    let sl = SL.get()?;
    let queue = PROXIES.get()?.queue.clone();
    let mut raw = factory.as_raw();
    // SAFETY: as for the device: a new proxy with its own reference.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!(id = "E-GPU-STREAMLINE-STREAMLINE-DXGI-FACTORY-UPGRADED", "Streamline: the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        FG_READY.store(false, Release);
        return None;
    }
    // SAFETY: the proxy's reference, now ours.
    let proxy = unsafe { IDXGIFactory2::from_raw(raw) };
    Some((proxy, queue))
}

/// The swap chain was made through the proxy (or not, after all: then
/// frame generation stays off).
pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Release);
    HUDLESS_WANTED.store(proxied && FG_READY.load(Acquire) && PLAN.get().is_some_and(|p| p.asked.hudless), Release);
    if proxied {
        tracing::info!("Streamline: our swap chain is Streamline's proxy; DLSS Frame Generation can run on its presents");
    } else {
        FG_READY.store(false, Release);
        tracing::warn!(
            error = error.map(|e| e.to_string()).unwrap_or_default(),
            id = "E-GPU-STREAMLINE-STREAMLINE-SWAP-CHAIN-COULD",
            "Streamline: the swap chain could not be made through the proxy; made as before, frame generation off"
        );
    }
}

/// `VICTORY_STREAMLINE_PRESENT=1`, DLSS without frame generation: Streamline's
/// proxy of `swap_chain`, whose Present, ResizeBuffers and GetBuffer run
/// Streamline's hooks first (its common plugin frees what it retired and
/// keeps its video memory budget at each present; without it, it logs
/// "presentCommon() was not observed" after 60 upscalings and frees nothing
/// it retired). `swap_chain` itself if the switch is off, frame generation
/// owns the swap chain, or the upgrade fails.
pub(crate) fn present_hooked(swap_chain: IDXGISwapChain3) -> IDXGISwapChain3 {
    let (Some(plan), Some(sl)) = (PLAN.get(), SL.get()) else { return swap_chain };
    if !plan.asked.present_hook || !plan.dlss || !DLSS_READY.load(Acquire) || SWAP_CHAIN_PROXIED.load(Acquire) {
        return swap_chain;
    }
    let mut raw = swap_chain.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the swap chain.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == swap_chain.as_raw() {
        tracing::warn!(
            id = "E-GPU-STREAMLINE-STREAMLINE-SWAP-CHAIN-UPGRADED",
            "Streamline: the swap chain was not upgraded: {} ({code}); presents stay unseen by Streamline",
            abi::result_name(code)
        );
        return swap_chain;
    }
    tracing::info!("Streamline: our swap chain is Streamline's proxy of it (VICTORY_STREAMLINE_PRESENT=1): it sees every present");
    PRESENT_HOOKED.store(true, Release);
    // SAFETY: the proxy's one reference, now ours; it implements the swap
    // chain interfaces up to IDXGISwapChain4 and holds the swap chain.
    unsafe { IDXGISwapChain3::from_raw(raw) }
}

/// The frame token of frame `index`. A token is made where it is used, from
/// the frame's index: with Reflex by itself the index is the one the frame
/// got at its begin ([`reflex::Frames`]), the same for its sleep and every
/// marker, on whichever thread they happen. The caller keeps what this
/// returns until the last Streamline call that reads the token has returned
/// ([`runtime::Token`]), and takes no lock of ours meanwhile.
fn frame_token(get_new_frame_token: abi::SlGetNewFrameToken, index: u32) -> Option<runtime::Token> {
    let waits = reflex_marking().then_some(&REFLEX_TOKEN_WAITS);
    runtime::acquire_frame_token(get_new_frame_token, index, waits).ok()
}

/// Whether Reflex by itself runs (`VICTORY_REFLEX`, with Streamline loaded
/// and Reflex's functions found): the title's side then tells this module
/// where its frames begin, read input, submit and present.
#[inline]
pub(crate) fn reflex_marking() -> bool {
    REFLEX_READY.load(Relaxed)
}

/// Reflex by itself: `markers` of frame `index` sent in order, with a token
/// made from the frame's index. The caller decided them with
/// [`REFLEX_FRAMES`] held and hands its guard over here: it is let go once
/// the token is made, with [`TOKENS`] then held until the last marker has
/// returned. What another thread decides next waits for that lock, so its
/// markers still leave after these; but no thread stands on
/// [`REFLEX_FRAMES`] for this one's `slPCLSetMarker` calls (a submission of
/// the title's that owes nothing does not wait for them at all).
fn send_markers(
    sl: &Sl,
    marker: abi::SlPclSetMarker,
    index: u32,
    markers: reflex::Markers,
    frames: std::sync::MutexGuard<'_, reflex::Frames>,
) {
    if markers.is_empty() {
        return;
    }
    // Kept until the last marker below has returned: no other token is made
    // meanwhile ([`Token`]). Made with the frames' lock still held (taken
    // last, as the rule of [`TOKENS`] allows), so the order holds.
    let token = frame_token(sl.get_new_frame_token, index);
    drop(frames);
    let Some(token) = token else {
        once!(warn, index, "Reflex: no frame token for a frame's markers; they are not sent");
        return;
    };
    for which in markers.iter() {
        fg_trace_marker(which, index);
        // SAFETY: a marker of the header's for a frame token of ours, still kept alive.
        let code = unsafe { marker(which, token.as_ptr()) };
        if code != 0 {
            once!(warn, marker = which, "Reflex: slPCLSetMarker failed: {} ({code})", abi::result_name(code));
        }
    }
}

/// Reflex by itself: `slReflexSleep` before frame `index`'s simulation,
/// made `at` the reading that opened it ([`AT_READING`]) or at the origin
/// wait of a frame with no simulation to take ([`AT_ORIGIN`]). On the
/// title's own thread and under no lock of ours: the sleep may take
/// milliseconds, and the other threads' markers must not wait for it.
///
/// The sleep has no bound in the header and the title's thread stands in it,
/// so its length is watched: the longest of each place goes into the
/// ten-second line, one longer than [`reflex::SLEEP_LONG_US`] is warned of,
/// and after one longer than [`reflex::SLEEP_TOO_LONG_US`] no further sleep
/// is asked for (the markers go on). A sleep that never returns cannot be
/// ended from here.
fn reflex_sleep(sl: &Sl, sleep: abi::SlReflexSleep, index: u32, at: usize) {
    // (After a sleep that took too long there is none: see below.)
    if REFLEX_SLEEP_OFF.load(Relaxed) {
        return;
    }
    let place = if at == AT_READING { "at a reading" } else { "at the origin wait" };
    // SDK 2.14.16, reflexEntry.cpp::slSetData: the sleep branch finds the
    // token's structure header, then calls compute->sleep() without reading
    // its frame index. The ring only changes that index, so the token may
    // be let go here. Keeping TOKENS across the sleep would block the
    // preceding frame's markers on the presenting thread for its duration.
    let Some(token) = frame_token(sl.get_new_frame_token, index).map(runtime::Token::let_go) else {
        once!(warn, index, "Reflex: no frame token for a sleep; no sleep");
        return;
    };
    let began = std::time::Instant::now();
    // SAFETY: the SDK's live token object; its immutable structure header
    // stays valid when the ring changes its index, which sleep does not read.
    let code = unsafe { sleep(token) };
    let took = began.elapsed().as_micros() as u64;
    REFLEX_SLEEPS[at].fetch_add(1, Relaxed);
    REFLEX_SLEPT[at].fetch_add(took, Relaxed);
    REFLEX_SLEPT_LONGEST[at].fetch_max(took, Relaxed);
    if code != 0 {
        once!(warn, "Reflex: slReflexSleep failed: {} ({code})", abi::result_name(code));
    }
    match reflex::slept(took) {
        reflex::Slept::Fine => {}
        reflex::Slept::Long => once!(
            warn,
            index,
            place,
            "Reflex: one slReflexSleep took {:.1} ms, more than the {} ms a sleep is expected to stay under (said once; the longest is in each Reflex line)",
            took as f64 / 1000.0,
            reflex::SLEEP_LONG_US / 1000
        ),
        reflex::Slept::TooLong => {
            // This thread is the title's, in its request for a reading or
            // its wait for the frame origin: a second sleep like this one
            // and the title's frames stand. One frame is what it costs.
            // (Said once: the flag is set once.)
            if !REFLEX_SLEEP_OFF.swap(true, Relaxed) {
                tracing::warn!(
                    index,
                    place,
                    id = "E-GPU-STREAMLINE-REFLEX-ONE-SLREFLEXSLEEP-TOOK",
                    "Reflex: one slReflexSleep took {:.1} ms, more than {} ms: no further sleep is asked for in this run (Reflex's low latency needs its sleep, so it no longer works as meant); the latency markers go on",
                    took as f64 / 1000.0,
                    reflex::SLEEP_TOO_LONG_US / 1000
                );
            }
        }
    }
}

/// The title's frame begins: the wait for the frame origin made its token
/// `origin` and is about to return (`crate::frame::wait`, the only caller).
/// With Reflex by itself the frame takes the simulation the title's last
/// opening reading began ([`input_sampling`]): its sleep and its start were
/// made there, and nothing is done here. A frame with no simulation to take
/// gets an index of its own and its simulation start here, after a sleep
/// unless most of the title's last frames took a simulation
/// ([`reflex::HOLD`] says why).
///
/// On the title's own thread and under no lock of ours while it sleeps.
pub(crate) fn frame_begins(origin: u64) {
    if !reflex_marking() {
        return;
    }
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let (Some(sleep), Some(marker)) = (functions.reflex_sleep, functions.pcl_set_marker) else { return };
    let (thread, now) = (crate::host::thread_id(), crate::host::now_us());
    // The index every token of this frame is made from, here and at its
    // submissions and present.
    let begin = lock(&REFLEX_FRAMES).begin(origin, thread, now);
    let index = match begin {
        reflex::Begin::Adopted(_) => return,
        reflex::Begin::Unpaced(index) => index,
        reflex::Begin::Paced(index) => {
            reflex_sleep(sl, sleep, index, AT_ORIGIN);
            index
        }
    };
    // The simulation starts where the sleep ends, or at once: from here on
    // the title's submissions are this frame's.
    let mut frames = lock(&REFLEX_FRAMES);
    let owed = frames.reach(index, reflex::Stage::SimulationStart);
    send_markers(sl, marker, index, owed, frames);
}

/// The title asks for its current pad or keyboard reading (`victory_hle`'s
/// GameInput calls this on the title's thread at the start of that call,
/// before the reading is picked, not where our poll thread reads the host).
/// With Reflex by itself the reading that opens a simulation
/// ([`reflex::Frames::sample`]) is where Reflex sleeps: the reading is then
/// picked after the sleep, as fresh as the sleep makes it, and the
/// simulation's start and its input sample (the controller's, the one
/// input-sample marker `sl_pcl.h` has) are sent where the sleep returns.
/// Other readings send nothing. Nothing without the switch.
///
/// Under no lock of ours while it sleeps. The title's thread stands in the
/// sleep, as it stood in the origin wait's before; if the title holds a
/// lock of its own here, whoever waits for it stands too, which the sleeps'
/// longest in the ten-second line would show.
pub fn input_sampling() {
    note_input_sampling();
    // With the title's tick hooked the simulation opens at the tick, not at a reading.
    if !TICK_HOOKED.load(Relaxed) {
        open_simulation();
    }
}

/// How many readings each thread offered to [`input_sampling`], whatever the switches say, for the tests of the
/// title's pad reading (a test of one thread is not counted over by tests running beside it). Off until a test
/// asks ([`count_input_samplings`]): the title's reading path pays one load, and nothing grows.
static COUNT_INPUT_SAMPLINGS: AtomicBool = AtomicBool::new(false);
static INPUT_SAMPLINGS: Mutex<Vec<(std::thread::ThreadId, u64)>> = Mutex::new(Vec::new());

#[doc(hidden)]
pub fn count_input_samplings() {
    COUNT_INPUT_SAMPLINGS.store(true, Relaxed);
}

fn note_input_sampling() {
    if !COUNT_INPUT_SAMPLINGS.load(Relaxed) {
        return;
    }
    let id = std::thread::current().id();
    let mut counts = lock(&INPUT_SAMPLINGS);
    match counts.iter_mut().find(|(t, _)| *t == id) {
        Some((_, n)) => *n += 1,
        None => counts.push((id, 1)),
    }
}

#[doc(hidden)]
/// The count of readings `thread` has offered to [`input_sampling`].
pub fn input_samplings(thread: std::thread::ThreadId) -> u64 {
    lock(&INPUT_SAMPLINGS).iter().find(|(t, _)| *t == thread).map_or(0, |(_, n)| *n)
}

/// [`input_sampling`]'s sleep and markers; the index of the simulation opened, if one was.
fn open_simulation() -> Option<u32> {
    if !reflex_marking() {
        return None;
    }
    let (sl, functions) = (SL.get()?, FUNCTIONS.get()?);
    let (sleep, marker) = (functions.reflex_sleep?, functions.pcl_set_marker?);
    let thread = crate::host::thread_id();
    // (The frames' lock goes at the end of this statement, before the sleep.)
    let sample = lock(&REFLEX_FRAMES).sample(thread, crate::host::now_us());
    let reflex::Sample::Open(index) = sample else { return None };
    reflex_sleep(sl, sleep, index, AT_READING);
    let mut frames = lock(&REFLEX_FRAMES);
    let owed = frames.sampled(index, crate::host::now_us());
    send_markers(sl, marker, index, owed, frames);
    Some(index)
}

// `VICTORY_REFLEX_TICK=1` (off without it; needs `VICTORY_REFLEX`; ported from the fork CNF-Larp,
// NOTICE.md): the sleep and the simulation's markers stand around the title's in-game tick, on
// its update thread, in place of the pad reading that opens a simulation. The place is a fact of
// the title (`reflex.tick`), detoured by the launcher; the frame's number still reaches its
// present by the origin token ([`frame_begins`]).

static TICK_HOOKED: AtomicBool = AtomicBool::new(false);
/// The title's tick as it was.
pub static TICK_ORIGINAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static TICKS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether the tick hook is asked for.
pub fn tick_wanted() -> bool {
    let set = |name: &str| std::env::var(name).is_ok_and(|v| !matches!(v.trim(), "" | "0" | "off"));
    set("VICTORY_REFLEX_TICK") && set("VICTORY_REFLEX")
}

/// The hook was placed.
pub fn tick_hooked() {
    TICK_HOOKED.store(true, Relaxed);
    println!("reflex tick: installed 1 hooks; the sleep and the simulation's markers stand around the title's tick (VICTORY_REFLEX_TICK)");
    drop(std::thread::Builder::new().name("victory-reflex-tick-count".into()).spawn(|| {
        let mut said = 0;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
            let (ticks, opened) = (TICKS[0].load(Relaxed), TICKS[1].load(Relaxed));
            if ticks != said {
                said = ticks;
                println!("reflex tick: since the start {ticks} ticks, {opened} opened a simulation");
            }
        }
    }));
}

/// In place of the title's tick (its update thread), which takes the state alone.
pub extern "system" fn ticking(state: usize) -> usize {
    // SAFETY: the function as it was, set before the hook was placed.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(TICK_ORIGINAL.load(std::sync::atomic::Ordering::Acquire)) };
    TICKS[0].fetch_add(1, Relaxed);
    let opened = open_simulation();
    let result = original(state);
    if let Some(index) = opened {
        TICKS[1].fetch_add(1, Relaxed);
        reflex_reach(index, reflex::Stage::SimulationEnd);
    }
    result
}

/// The title submits command lists to a queue that draws (its
/// `ExecuteCommandLists` on a queue of the direct list type, on its own
/// thread, before the lists go anywhere), tagged with frame token `origin`
/// (0: not tagged). With Reflex by itself the frame's first submission ends
/// its simulation and begins its submissions.
pub(crate) fn title_submits(origin: u64) {
    if !reflex_marking() {
        return;
    }
    let (Some(sl), Some(marker)) = (SL.get(), FUNCTIONS.get().and_then(|f| f.pcl_set_marker)) else { return };
    let (thread, now) = (crate::host::thread_id(), crate::host::now_us());
    let mut frames = lock(&REFLEX_FRAMES);
    if let Some((index, owed)) = frames.submit(origin, thread, now) {
        send_markers(sl, marker, index, owed, frames);
    }
}

/// The title calls its present number `present` (the number
/// [`present_begins`] is later given, perhaps on another thread) with frame
/// token `origin` in its first plane (0: none). With Reflex by itself the
/// present is bound to its frame here, in the title's order, so that the
/// host's present finds the frame's index whenever its turn comes.
pub(crate) fn title_presents(present: u64, origin: u64) {
    if !reflex_marking() {
        return;
    }
    let thread = crate::host::thread_id();
    lock(&REFLEX_FRAMES).title_presents(present, origin, thread);
}

/// Reflex by itself, on the presenting thread: the markers frame `index`
/// owes up to `stage`, sent now.
fn reflex_reach(index: u32, stage: reflex::Stage) {
    let (Some(sl), Some(marker)) = (SL.get(), FUNCTIONS.get().and_then(|f| f.pcl_set_marker)) else { return };
    let began = std::time::Instant::now();
    let mut frames = lock(&REFLEX_FRAMES);
    let owed = match stage {
        // (The frame is over with its last marker.)
        reflex::Stage::PresentEnd => frames.presented(index),
        _ => frames.reach(index, stage),
    };
    send_markers(sl, marker, index, owed, frames);
    spent(T_MARKERS, began);
}

/// Reflex by itself at a present frame generation does not run on (it is
/// not asked for, or did not start): the frame's markers up to the present's
/// start. `None` without `VICTORY_REFLEX`.
fn reflex_present_begins(present: u64) -> Option<Presenting> {
    if !reflex_marking() {
        return None;
    }
    let index = lock(&REFLEX_FRAMES).presenting(present);
    // What the frame still owes (all of it, if the title began no frame for
    // this present), the end of its submissions, the present's start.
    reflex_reach(index, reflex::Stage::PresentStart);
    Some(Presenting { frame: index, title_present: present, hudless: None, history: None, _inputs: None })
}

/// Reflex by itself, about every ten seconds, on the presenting thread
/// after a present: one line of what `slReflexGetState` reports and of what
/// the frames did meanwhile. With `now` (the check) at once. The state is
/// asked with the lock of the calls that are not thread safe held (the
/// header: this is one), and only then, so a present that has no line to
/// make does not wait for an upscaling being recorded.
fn reflex_line(now: bool) -> Option<String> {
    {
        let at = std::time::Instant::now();
        let mut last = lock(&REFLEX_LINE);
        // (The first line ten seconds after the first present.)
        let due = last.is_some_and(|last| at.duration_since(last) >= std::time::Duration::from_secs(10));
        if !due && !now {
            last.get_or_insert(at);
            return None;
        }
        *last = Some(at);
    }
    let _one_caller = calls();
    // (The bound an open simulation is let go after follows the frames:
    // the one it is now.)
    let (counts, stale_after_us) = {
        let mut frames = lock(&REFLEX_FRAMES);
        (frames.take_counts(), frames.stale_after_us())
    };
    // The sleeps by where they were made, each with its longest by itself:
    // an average hides the one that stood.
    let [at_reading, at_origin] = [AT_READING, AT_ORIGIN].map(|at| {
        let (sleeps, slept) = (REFLEX_SLEEPS[at].swap(0, Relaxed), REFLEX_SLEPT[at].swap(0, Relaxed));
        let longest = REFLEX_SLEPT_LONGEST[at].swap(0, Relaxed);
        format!(
            "{sleeps} of {:.2} ms on average (the longest {:.1} ms)",
            slept as f64 / 1000.0 / sleeps.max(1) as f64,
            longest as f64 / 1000.0
        )
    });
    let gap = |gap: reflex::Gap| {
        format!(
            "{:.2} ms on average over {} (the longest {:.1} ms)",
            gap.average_us() as f64 / 1000.0,
            gap.count,
            gap.longest_us as f64 / 1000.0
        )
    };
    // What the one-token-at-a-time rule cost the threads that asked.
    let [waited, waited_longest] = [0, 1].map(|i| REFLEX_TOKEN_WAITS[i].swap(0, Relaxed));
    // Whether the sleep sits at the input: nearly every frame begun should
    // have an input sample while the title reads a pad every frame, and its
    // sleeps should be at a reading. The threads and the gaps say how the
    // title's simulation and its submissions are laid out.
    let frames = format!(
        "{} frames begun: {} with an input sample, {} took the simulation a reading opened, {} had none to take and no sleep (most of the last {} frames took one), {} slept at the origin wait (fewer did); readings asked for: {} opened a simulation, {} were part of an open one, {} came before the newest frame's simulation ended, {} on another thread than the one that opens them; {} simulations let go at a reading because no origin wait took them within {} ms (the bound now), {} input samples lost (the frame was past its simulation's end when the reading's sleep returned), {} frames whose first submission came before their simulation started; sleeps at a reading {}, at the origin wait {}{}; on the frame's origin-wait thread and on another: openings {} and {}, first submissions {} and {}, title presents {} and {}; from the origin wait to the first submission {}, from the first submission to the next opening {}, from an opening to the origin wait that took it {}; {} simulations ended by a submission with the title's token and {} by one found by order, {} presented without a submission before, {} presents with no frame begun, {} presents bound by the title's token and {} by order, {} frames never presented, {:.2} ms waited for a frame token in use (the longest wait {:.2} ms)",
        counts.begun,
        counts.sampled,
        counts.adopted,
        counts.unpaced,
        reflex::HOLD,
        counts.origin_sleeps,
        counts.opened,
        counts.belongs,
        counts.held_back,
        counts.other_thread,
        counts.stale,
        stale_after_us / 1000,
        counts.lost,
        counts.submitted_before_start,
        at_reading,
        at_origin,
        if REFLEX_SLEEP_OFF.load(Relaxed) { "; NO sleep is asked for any more, one took too long (see the warning)" } else { "" },
        counts.openings_by_thread[0],
        counts.openings_by_thread[1],
        counts.first_submits_by_thread[0],
        counts.first_submits_by_thread[1],
        counts.presents_by_thread[0],
        counts.presents_by_thread[1],
        gap(counts.origin_to_submit),
        gap(counts.submit_to_open),
        gap(counts.open_to_adopt),
        counts.submitted_by_token,
        counts.submitted_by_order,
        counts.unsubmitted,
        counts.unbegun,
        counts.by_token,
        counts.by_order,
        counts.never_presented,
        waited as f64 / 1000.0,
        waited_longest as f64 / 1000.0
    );
    let Some(get_state) = FUNCTIONS.get().and_then(|f| f.reflex_get_state) else {
        return Some(format!("Reflex: no slReflexGetState, so no state; {frames}"));
    };
    let mut state = abi::ReflexState::new();
    // SAFETY: a state of the header's version 2 to fill; one caller at a time.
    let code = unsafe { get_state(&mut *state) };
    if code != 0 {
        return Some(format!("Reflex: slReflexGetState failed: {} ({code}); {frames}", abi::result_name(code)));
    }
    let available = format!(
        "low latency {}, flash indicator by the {}, ping message {:#x}",
        if state.low_latency_available != 0 { "available" } else { "NOT available" },
        if state.flash_indicator_driver_controlled != 0 { "driver" } else { "application" },
        state.stats_window_message
    );
    // The total is the difference of two of the report's time stamps, whose
    // unit the header does not name (the two GPU times are microseconds).
    let report = match reflex::latency(&state.frame_report).filter(|_| state.latency_report_available != 0) {
        Some(latency) => format!(
            "latency report over {} frames: {} from simulation start to the end of GPU rendering on average (game to render, in the report's time unit), GPU frame time {} us, GPU active render time {} us",
            latency.frames, latency.game_to_render, latency.gpu_frame_us, latency.gpu_active_render_us
        ),
        None if state.latency_report_available != 0 => "latency report available, no frame in it yet".to_string(),
        None => "no latency report available".to_string(),
    };
    Some(format!("Reflex state: {available}; {report}; since the last line: {frames}"))
}

/// The upscaling `up` asked for on the title's thread: DLSS records it at
/// this place of the title's list instead (or, with frame generation alone,
/// its inputs are noted there for the present); the title's own runs
/// otherwise.
pub fn upscale(up: &Upscale) -> Taken {
    let Some(plan) = PLAN.get() else {
        return Taken::No("Streamline is not loaded");
    };
    let dlss = plan.dlss && DLSS_READY.load(Acquire);
    let framegen = plan.framegen && FG_READY.load(Acquire);
    if !dlss && !framegen {
        return Taken::No("Streamline has no device yet, or its features did not start");
    }
    if [COLOUR, DEPTH, MOTION, OUTPUT].iter().any(|&i| up.resources[i].0.is_null()) {
        return Taken::No("a required texture (colour, depth, motion vectors, output) is missing");
    }
    if up.camera.render.contains(&0) || up.camera.output.contains(&0) {
        return Taken::No("an empty render or output size");
    }
    if dlss && let Err(why) = validate(up) {
        return Taken::No(why);
    }
    // DLSS records its barriers in the pixel read state and its work for
    // a direct list: not in a list of the compute queue
    // (`VICTORY_ASYNC_COMPUTE`), which the title's own upscaling stays in.
    if crate::list::host_engine(up.list) == crate::host::two_queues::Engine::Compute {
        // That title list's next host lists are direct lists, where DLSS is
        // recorded; this frame's stays and the title's own upscaling runs. Many
        // lists asking (the title does not reuse its lists) turns the switch off.
        crate::list::pin_direct(up.list);
        static PINNED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if PINNED.fetch_add(1, Relaxed) >= 8 {
            crate::host::async_compute::unsupported("the title's upscaling is recorded in compute lists, where DLSS is not recorded");
        }
        return Taken::No("the title's list runs on the host compute queue (VICTORY_ASYNC_COMPUTE)");
    }
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    let up = *up;
    let asked = crate::list::external(
        up.list,
        Box::new(move |host| {
            // (Tells in the flight record that a chunk held the upscaling.)
            let _upscaling = crate::timeline::span("the upscaling of a list");
            targets::upscaled(host, &up, id);
            if dlss {
                let evaluated = evaluate(host, &up, id, framegen);
                if framegen && !evaluated {
                    note(host, &up, id, None);
                }
                evaluated
            } else {
                // The title's own upscale follows this external recording.
                // Capture its exact prepared inputs before it can reuse them.
                if framegen {
                    let snapshot = if framegen_wanted() != 0 { native_fg_snapshot(host, &up) } else { None };
                    note(host, &up, id, snapshot);
                }
                false
            }
        }),
    );
    if !asked {
        return Taken::No("the title's list records nowhere (no host list)");
    }
    if dlss { Taken::Dlss } else { Taken::Noted }
}

/// The title's own upscaling ran for this reason.
pub fn forwarded() {
    FORWARDED.fetch_add(1, Relaxed);
}

/// What an upscaling's textures must be for DLSS, checked on the title's
/// thread (the title's own runs if not): host textures, in states they can
/// be in.
fn validate(up: &Upscale) -> Result<(), &'static str> {
    for (i, &(resource, state)) in up.resources.iter().enumerate() {
        if resource.is_null() || i == 5 {
            continue;
        }
        if !crate::resource::is_resource(resource) {
            return Err("a texture of the upscaling is no resource of ours");
        }
        let Some(copy) = crate::resource::host_copy(resource) else {
            return Err("a texture of the upscaling has no host copy (a buffer?)");
        };
        let wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
        if crate::host::legal_state(&copy.texture, wanted) != wanted {
            return Err(if i == OUTPUT {
                "the output cannot be written by a shader (no unordered access)"
            } else {
                "an input cannot be read by a shader"
            });
        }
    }
    Ok(())
}

/// Frame generation: what the present after this list's submission tags,
/// noted on the host list ([`submitted`] then makes it the latest).
fn note(host: &crate::host::HostList, up: &Upscale, id: u64, snapshot: Option<SnapshotLease>) {
    let mut notes = lock(&FG_NOTES);
    notes.discard(host.upscale_id());
    if let Some(snapshot) = snapshot {
        FG_SNAPSHOT_OK.fetch_add(1, Relaxed);
        notes.note(id, Noted { depth: Source::Snapshot(snapshot.clone(), 0), motion: Source::Snapshot(snapshot, 1), camera: up.camera });
    } else if framegen_wanted() != 0 {
        FG_SNAPSHOT_REFUSED.fetch_add(1, Relaxed);
    }
    // Even a rejected note must invalidate an earlier upscale when this
    // list submits; an older pair is not a substitute for this dispatch.
    host.mark_upscale(id);
}

fn native_fg_snapshot(host: &crate::host::HostList, up: &Upscale) -> Option<SnapshotLease> {
    if !crate::queue::line_on() || host.engine != crate::host::two_queues::Engine::Direct || crate::host::async_compute::tracking() {
        return None;
    }
    let input = |i: usize| {
        let (resource, state) = up.resources[i];
        // The native FSR dispatch follows; never substitute a guessed state.
        let state = plan::host_state(state).filter(|s| s & 0xc0 != 0)?;
        crate::external::prepare_input(host, resource)?;
        let (texture, actual) = crate::external::host_texture(host, resource, state)?;
        if !crate::external::state_covers(actual, state) { return None; }
        Some(texture)
    };
    let (depth, motion) = (input(DEPTH)?, input(MOTION)?);
    xess_inputs::snapshot_fg(host, (up.resources[DEPTH].0, &depth), (up.resources[MOTION].0, &motion), up.camera)
}

/// The inputs of an upscaling for frame generation.
struct Noted {
    depth: Source,
    motion: Source,
    camera: plan::Camera,
}

/// A private snapshot of the exact upscale input, or a stand-in of the
/// self-check which no subsequent title work can modify.
#[derive(Clone)]
enum Source {
    Snapshot(SnapshotLease, usize),
    Fixed(ID3D12Resource, u32),
}

impl Source {
    fn tagged(&self) -> abi::Resource {
        match self {
            Source::Snapshot(s, i) => {
                let (t, state) = s.resource(*i);
                abi::Resource::texture(t.as_raw(), state)
            }
            Source::Fixed(t, state) => abi::Resource::texture(t.as_raw(), *state),
        }
    }

    fn covers(&self, size: [u32; 2]) -> bool {
        let resource = match self { Source::Snapshot(s, i) => s.resource(*i).0, Source::Fixed(t, _) => t };
        // SAFETY: this retained resource lives through the query.
        let desc = unsafe { resource.GetDesc() };
        !size.contains(&0) && u64::from(size[0]) <= desc.Width && size[1] <= desc.Height
    }
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Source {}

// Recording IDs identify notes, but different list workers can record in
// a different order from submission. Consume the last actual submission
// once at the ordered present, including a rejected or repeated recording.
struct FgNotes<T> {
    pending: Vec<(u64, T)>,
    latest: Option<T>,
}

impl<T> FgNotes<T> {
    const fn new() -> Self {
        Self { pending: Vec::new(), latest: None }
    }

    fn note(&mut self, id: u64, note: T) {
        if self.pending.len() == 16 {
            self.pending.remove(0);
        }
        self.pending.push((id, note));
    }

    fn discard(&mut self, id: u64) {
        if id != 0 {
            self.pending.retain(|(pending, _)| *pending != id);
        }
    }

    fn submitted(&mut self, id: u64) {
        self.latest = self.pending.iter().position(|(pending, _)| *pending == id)
            .map(|i| self.pending.remove(i).1);
    }

    fn take(&mut self) -> Option<T> {
        self.latest.take()
    }
}

static FG_NOTES: Mutex<FgNotes<Noted>> = Mutex::new(FgNotes::new());

#[test]
fn fg_notes_follow_submission_not_recording_order() {
    let mut notes = FgNotes::new();
    notes.note(10, 10);
    notes.note(11, 11);
    notes.submitted(11);
    notes.submitted(10);
    assert_eq!(notes.take(), Some(10));
    assert_eq!(notes.take(), None);
    notes.note(12, 12);
    notes.submitted(12);
    notes.submitted(12);
    assert_eq!(notes.take(), None);
    notes.note(13, 13);
    notes.note(14, 14);
    notes.discard(14);
    notes.submitted(13);
    notes.submitted(14);
    assert_eq!(notes.take(), None);
}

/// A host list that recorded upscaling `id` is submitted (in submission
/// order, before the present that follows it).
pub(crate) fn submitted(id: u64) {
    if crate::xess::asked() {
        xess_inputs::submitted(id);
        return;
    }
    lock(&FG_NOTES).submitted(id);
}

/// A recording reset without submitting its note. Already submitted
/// inputs belong to the ordered present, independently of the recording.
pub(crate) fn upscale_discarded(id: u64) {
    if id != 0 && !crate::xess::asked() {
        lock(&FG_NOTES).discard(id);
    }
}

pub(crate) use xess_inputs::{note as note_xess, repeated as xess_repeated, take as xess_inputs};
pub(crate) use xess_inputs::{SnapshotLease, XessListLease, memory_bytes as xess_snapshot_bytes};

pub(crate) fn xess_snapshot_teardown() {
    HUDLESS_WANTED.store(false, Release);
    xess_inputs::teardown();
}

/// The existing host sweep already queried local VRAM/host pressure.
pub(crate) fn xess_trim_idle(pressure: bool) {
    hudless_release_idle();
    if crate::xess::asked() {
        xess_inputs::trim(pressure, !crate::xess::latency_ready());
    } else if framegen_live() {
        xess_inputs::trim(pressure, framegen_wanted() == 0);
    }
}

/// Detached recordings cannot be executed again after their last GPU
/// submission retires. Both FG backends use the existing early lease path.
pub(crate) fn snapshot_leases_enabled() -> bool {
    crate::xess::asked() || FG_READY.load(Acquire)
}

/// A native XeSS proxy and its latency context are ready. Avoid sampling
/// the title camera or copying GPU data if the selected SDK did not start.
pub fn xess_inputs_ready() -> bool {
    crate::xess::asked() && crate::xess::latency_ready()
}

/// DLSS in place of the title's upscaling, recorded into `host` (where the
/// title's list is now). Whether it recorded anything.
fn evaluate(host: &crate::host::HostList, up: &Upscale, id: u64, framegen: bool) -> bool {
    let Some(plan) = PLAN.get() else { return false };
    let camera = up.camera;
    let fail = |why: &str| {
        FAILED.fetch_add(1, Relaxed);
        tracing::warn!(upscale_id = id, id = "E-GPU-STREAMLINE-DLSS-UPSCALING-RECORDED-OUTPUT", "DLSS: the upscaling was not recorded: {why} (the output keeps what it had)");
        false
    };
    // The inputs as a compute shader's would be (aliased views, uploads of
    // title-written textures, depth twins), then in the states DLSS is told.
    let used = |i: usize| {
        !up.resources[i].0.is_null()
            && (i != REACTIVE || plan.asked.reactive)
            && (i != EXPOSURE || camera.flags & plan::FFX_AUTO_EXPOSURE == 0)
    };
    let preparing = crate::timeline::span("DLSS: the inputs prepared");
    let mut textures: Textures = Default::default();
    for i in [COLOUR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT] {
        if !used(i) {
            continue;
        }
        let (resource, state) = up.resources[i];
        if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
            return fail("an input could not be prepared");
        }
        let wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
        let Some((texture, actual)) = crate::external::host_texture(host, resource, wanted) else {
            return fail("a texture has no host copy");
        };
        if !crate::external::state_covers(actual, wanted) {
            return fail("a texture cannot be in the state DLSS needs");
        }
        textures[i] = Some((texture, actual));
    }
    preparing.end();
    // (Two timestamps of the card around it, one frame in four: what DLSS costs live, told in the flight line.)
    let mut timed = crate::host::stamps::probe(&host.list);
    // (`VICTORY_CARD_PASSES`: what the library records into the list is one command.)
    #[cfg(feature = "ab")]
    let one = crate::replay::passes::dlss(&host.list);
    let recorded = record(host.list.as_raw(), &textures, &camera, up.pre_exposure, id);
    #[cfg(feature = "ab")]
    drop(one);
    crate::host::stamps::mark(&mut timed, &host.list, crate::flight::P_DLSS);
    crate::host::stamps::finish(timed, &host.list);
    let recorded = match recorded {
        Ok(recorded) => recorded,
        Err(why) => return fail(&why),
    };
    #[cfg(feature = "diagnostics")]
    crate::replay::record::upscaled(&host.list);
    if framegen {
        let snapshot = if framegen_wanted() != 0 {
            textures[DEPTH].as_ref().zip(textures[MOTION].as_ref()).and_then(|((depth, _), (motion, _))| {
                xess_inputs::snapshot_fg(host, (up.resources[DEPTH].0, depth), (up.resources[MOTION].0, motion), camera)
            })
        } else { None };
        note(host, up, id, snapshot);
    }
    crate::external::output_written(up.resources[OUTPUT].0);
    EVALUATED.fetch_add(1, Relaxed);
    let all = EVALUATED_ALL.fetch_add(1, Relaxed) + 1;
    if all == 1 || recorded.changed {
        tracing::info!(
            render = ?camera.render,
            output = ?camera.output,
            mode = plan::sl_mode_name(recorded.mode),
            asked = plan.asked.mode.name(),
            preset = plan.asked.preset,
            optimal = ?recorded.optimal,
            hdr = camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0,
            depth_inverted = camera.depth_inverted(),
            auto_exposure = textures[EXPOSURE].is_none(),
            reactive = textures[REACTIVE].is_some(),
            display_motion_vectors = camera.display_motion_vectors(),
            jitter = ?recorded.jitter,
            mvec_scale = ?recorded.mvec_scale,
            near = camera.near,
            far = camera.far,
            fov = camera.fov_y,
            formats = ?formats(&textures),
            evaluations = all,
            "DLSS: upscaling recorded in place of the title's FidelityFX"
        );
        if RR_READY.load(Acquire) {
            rr_report(camera.output, recorded.mode, recorded.optimal);
        }
    }
    true
}

/// Colour, depth, motion vectors, exposure, reactive mask, (transparency),
/// output: the host textures DLSS is given and the states they are in.
type Textures = [Option<(ID3D12Resource, u32)>; 7];

fn formats(textures: &Textures) -> Vec<i32> {
    textures
        .iter()
        .flatten()
        .map(|(t, _)| {
            // SAFETY: a live texture.
            unsafe { t.GetDesc() }.Format.0
        })
        .collect()
}

/// What [`record`] recorded.
struct Recorded {
    mode: u32,
    optimal: Option<[u32; 2]>,
    /// Another mode or size than the last time.
    changed: bool,
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
}

/// A failed SDK query must not poison later attempts for this output/mode.
/// The callback is the real `slDLSSGetOptimalSettings` query in `record`.
fn optimal_cached(
    cache: &mut Vec<([u32; 2], u32, [u32; 2])>,
    output: [u32; 2],
    mode: u32,
    query: impl FnOnce() -> (i32, [u32; 2]),
) -> Option<[u32; 2]> {
    if let Some(&(_, _, size)) = cache.iter().find(|(o, m, _)| *o == output && *m == mode) {
        return Some(size);
    }
    let (code, size) = query();
    if code != 0 || size[0] == 0 || size[1] == 0 {
        return None;
    }
    cache.push((output, mode, size));
    Some(size)
}

/// Streamline 2.14.16 commonInterface.cpp::slEvaluateFeatureInternal checks
/// the VRAM budget after both evaluation callbacks succeeded. Result 39
/// means the commands were recorded; the SDK already logs its budget warning.
fn evaluation_result(code: i32) -> Result<(), String> {
    if matches!(code, 0 | 39) {
        Ok(())
    } else {
        Err(format!("slEvaluateFeature: {} ({code})", abi::result_name(code)))
    }
}

/// The DLSS evaluation of `textures` recorded into the open command list
/// `list`: the mode whose render size holds the title's, the options, the
/// frame's constants (frame `id` of the upscaling's viewport), the textures
/// as local tags. The textures are left in the states given.
fn record(list: *mut c_void, textures: &Textures, camera: &plan::Camera, pre_exposure: f32, id: u64) -> Result<Recorded, String> {
    let (Some(plan), Some(sl), Some(functions)) = (PLAN.get(), SL.get(), FUNCTIONS.get()) else {
        return Err("Streamline is not ready".into());
    };
    let (Some(optimal_of), Some(set_options)) = (functions.dlss_optimal, functions.dlss_set_options) else {
        return Err("no DLSS functions".into());
    };
    // (Timed with frame generation: its present shares this lock and
    // Streamline with the upscaling.)
    let began = plan.framegen.then(std::time::Instant::now);
    let waiting = crate::timeline::span("waiting for Streamline's calls");
    let mut calls = calls();
    waiting.end();
    if let Some(began) = began {
        spent(T_UPSCALE_LOCK, began);
    }
    let output = camera.output;
    let optimal = |calls: &mut Calls, mode: u32| -> Option<[u32; 2]> {
        optimal_cached(&mut calls.optimal, output, mode, || {
            let options = abi::DlssOptions::new(mode, output, plan.asked.preset);
            let mut settings = abi::DlssOptimalSettings::default();
            // SAFETY: filled options and a structure to fill.
            let code = unsafe { optimal_of(&options, &mut settings) };
            (code, [settings.optimal_render_width, settings.optimal_render_height])
        })
    };
    // Smallest first, up to the first mode whose render size holds the title's: the larger modes
    // are not asked for (the choice below is the smallest that holds, so they cannot change it).
    let mut sizes: Vec<(u32, Option<[u32; 2]>)> = Vec::new();
    for &m in &plan::MODES {
        let size = optimal(&mut calls, m);
        sizes.push((m, size));
        if size.is_some_and(|s| s[0] >= camera.render[0] && s[1] >= camera.render[1] && s[0] <= output[0] && s[1] <= output[1]) {
            break;
        }
    }
    let optimal_of_mode = |m: u32| sizes.iter().find(|s| s.0 == m).and_then(|s| s.1);
    let mode = plan::pick_mode(camera.render, output, optimal_of_mode)
        .ok_or_else(|| format!("no DLSS mode takes a {:?} render for a {output:?} output", camera.render))?;
    let mut options = abi::DlssOptions::new(mode, output, plan.asked.preset);
    options.pre_exposure = if pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    options.color_buffers_hdr = abi::boolean(camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0);
    options.use_auto_exposure = abi::boolean(textures[EXPOSURE].is_none());
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    // SAFETY: filled options for our viewport.
    let code = unsafe { set_options(&viewport, &options) };
    if code != 0 {
        return Err(format!("slDLSSSetOptions: {} ({code})", abi::result_name(code)));
    }
    let changed = calls.last != Some((mode, camera.render, output));
    calls.last = Some((mode, camera.render, output));
    // (Its fields first: the token is made when all is ready for it.)
    let constants = camera.constants(plan.asked.jitter, plan.asked.mvec);
    // The token stays in our keeping from here until
    // the evaluation below has returned ([`Token`]): the constants and the
    // evaluation must name the same frame, and other threads would make
    // several tokens meanwhile. Their markers wait for as long as DLSS
    // takes to record (the Reflex line has the wait).
    let waiting = crate::timeline::span("waiting for a Streamline frame token");
    let token = frame_token(sl.get_new_frame_token, id as u32).ok_or("no frame token")?;
    waiting.end();
    // SAFETY: constants for this frame and viewport.
    let code = unsafe { (sl.set_constants)(&constants, token.as_ptr(), &viewport) };
    if code != 0 {
        return Err(format!("slSetConstants: {} ({code})", abi::result_name(code)));
    }
    let kinds = [
        (COLOUR, abi::BUFFER_SCALING_INPUT_COLOR, camera.render),
        (DEPTH, abi::BUFFER_DEPTH, camera.render),
        (MOTION, abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        (EXPOSURE, abi::BUFFER_EXPOSURE, [1, 1]),
        (REACTIVE, abi::BUFFER_BIAS_CURRENT_COLOR_HINT, camera.render),
        (OUTPUT, abi::BUFFER_SCALING_OUTPUT_COLOR, output),
    ];
    let mut resources: Vec<(abi::Resource, u32, [u32; 2])> = kinds
        .iter()
        .filter_map(|&(i, kind, size)| {
            textures[i].as_ref().map(|(t, state)| (abi::Resource::texture(t.as_raw(), *state), kind, size))
        })
        .collect();
    let mut tags: Vec<abi::ResourceTag> = resources
        .iter_mut()
        .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_EVALUATE, abi::Extent::sized(*size)))
        .collect();
    let mut inputs: Vec<*const abi::BaseStructure> = vec![std::ptr::from_ref(&viewport.base)];
    inputs.extend(tags.iter_mut().map(|t| std::ptr::from_ref(&t.base)));
    // (NGX and the driver: on a card over its budget Streamline warns from here.)
    let evaluating = crate::freeze::call("slEvaluateFeature", 0);
    // SAFETY: an open command list; inputs that live through the call.
    let code = unsafe { (sl.evaluate_feature)(abi::FEATURE_DLSS, token.as_ptr(), inputs.as_ptr(), inputs.len() as u32, list) };
    drop(evaluating);
    // The last call that reads the token has returned.
    drop(token);
    evaluation_result(code)?;
    if let Some(began) = began {
        spent(T_UPSCALE, began);
    }
    Ok(Recorded { mode, optimal: optimal_of_mode(mode), changed, jitter: constants.jitter_offset, mvec_scale: constants.mvec_scale })
}

/// What DLSS Ray Reconstruction would render at for this output, logged
/// beside Super Resolution's. Nothing is evaluated: its guide buffers are
/// not identified, so this only asks the plugin a question.
fn rr_report(output: [u32; 2], mode: u32, sr_optimal: Option<[u32; 2]>) {
    let Some(optimal_of) = FUNCTIONS.get().and_then(|f| f.dlssd_optimal) else { return };
    // The header marks the function not thread safe; `record` let go of the
    // lock by now.
    let _one_caller = calls();
    let options = abi::DlssdOptions::new(mode, output);
    let mut settings = abi::DlssdOptimalSettings::default();
    // SAFETY: filled options and a structure to fill; one caller at a time.
    let code = unsafe { optimal_of(&options, &mut settings) };
    if code == 0 {
        // only an answered query shows the plugin answering
        once!(info, "DLSS Ray Reconstruction: loaded and answering, not drawing: it needs the diffuse albedo, specular albedo, normals and roughness of the title's own passes, and none of those targets is identified yet, so DLSS Super Resolution still does every upscale (VICTORY_RR_TARGETS=1 logs the candidates)");
        tracing::info!(
            mode = plan::sl_mode_name(mode),
            ?output,
            rr_render = ?[settings.optimal_render_width, settings.optimal_render_height],
            rr_min = ?[settings.render_width_min, settings.render_height_min],
            rr_max = ?[settings.render_width_max, settings.render_height_max],
            sr_render = ?sr_optimal,
            "DLSS Ray Reconstruction: optimal render size for this output (beside Super Resolution's)"
        );
    } else {
        tracing::warn!(
            code,
            result = abi::result_name(code),
            mode = plan::sl_mode_name(mode),
            ?output,
            id = "E-GPU-STREAMLINE-DLSS-RAY-RECONSTRUCTION-SLDLSSDGETOPTIMALSETTINGS",
            "DLSS Ray Reconstruction: slDLSSDGetOptimalSettings failed"
        );
    }
}

/// The title's FidelityFX upscaler `context` is destroyed: what DLSS made
/// for it goes once submitted work has run.
pub fn upscaler_destroyed(context: usize) {
    let (Some(sl), true) = (SL.get(), DLSS_READY.load(Acquire)) else { return };
    let _ = context;
    crate::external::finish_submitted();
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    let mut calls = calls();
    // SAFETY: our viewport; nothing that names it is in flight.
    let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS, &viewport) };
    calls.last = None;
    tracing::info!(code, result = abi::result_name(code), "DLSS: the title's upscaler was destroyed; DLSS let go of its resources");
}

/// The title's interface composite where the interface is no plane of the
/// present (Series X): one triangle that blends the interface target
/// (3840x2160, premultiplied) over the frame's colour, with these vertex and
/// pixel shaders, the frame's last draw into the texture it presents. Seen
/// in every frame listing of 2026-11-26 (stock 3840x2160 output: once a
/// frame, after the scene's composite into the same texture) and bound from
/// frame 3 on in the 1440p runs with DLSS; `draw::State::native_frontend_viewport`
/// (DexNom's) names the same draw. draw.rs places the same draw in the middle
/// of a wide picture (`State::interface_band`), so both read the one pair.
/// These are the hashes of the title's own containers (`streamline.interface_composite`
/// of the title's facts; without them the draw is not found by hash). With
/// `VICTORY_PIPELINE_PIECES=1` the stages are containers of ours with other
/// hashes, so the draw is matched by the program a stage holds
/// (`Shader::is`, which resolves the title's container of the same program
/// from the book of earlier runs): `draw::State::interface_band`,
/// `draw::State::native_frontend_viewport` and `before_target_draw` all ask
/// it. `interface_band` also takes a draw by shape (`HostPipeline::over`)
/// when the book does not know the program.
pub(crate) fn interface_composite() -> &'static [&'static str] {
    static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
    LIST.get_or_init(|| victory_core::title::list("streamline.interface_composite"))
}

/// Whether draws are looked at for the colour without the interface: frame
/// generation runs on our swap chain and `VICTORY_FRAMEGEN_HUDLESS` is not 0.
#[inline]
pub(crate) fn hudless_wanted() -> bool {
    HUDLESS_WANTED.load(Relaxed) && (crate::xess::asked() || framegen_wanted() != 0)
}

static HUDLESS_WANTED: AtomicBool = AtomicBool::new(false);

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [std::sync::atomic::AtomicUsize; 4] = [const { std::sync::atomic::AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// Whether the host texture `texture` is one the title presents ([`SHOWN`]).
pub(crate) fn presented(texture: &ID3D12Resource) -> bool {
    let address = texture.as_raw() as usize;
    SHOWN.iter().any(|s| s.load(Relaxed) == address)
}

/// A copy of a presented texture taken in front of the interface composite.
struct HudlessSlot {
    size: [u32; 2],
    format: i32,
    texture: ID3D12Resource,
    // XeSS must not mistake a reused COM address for the earlier target.
    // Keep its identity through selection, even if its drawing list retires.
    target_hold: Option<ID3D12Resource>,
    usage: Use<ID3D12Fence>,
}

static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);
static HUD_TEXTURES: Mutex<[Option<HudlessSlot>; 2]> = Mutex::new([None, None]);

// Since the last line about it (every ten seconds): copies recorded, presents
// tagged with one, presents with frame generation on that had none, composite
// draws, those after a copy in their list, draws of other pipelines into a
// presented texture.
static HUD_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`interface_composite`]; `triangle`: one
/// triangle, one instance), the target as it is now, the frame without the
/// interface, is copied into a texture of ours, recorded into `list` in
/// front of the draw; the present after the list's submission tags it as
/// the colour without the interface. One copy a list. Other pipelines that
/// draw into a presented texture are named in the log once each: the
/// interface is in the copy if one of them draws it before the composite.
pub(crate) fn before_target_draw(
    list: &crate::host::HostList,
    target: crate::object::This,
    pipeline: &crate::pipeline::host::HostPipeline,
    triangle: bool,
) {
    // Repeated execution and the present's read of a HUDless copy are
    // ordered only on the presenting direct queue.
    if !crate::queue::line_on() || list.engine != crate::host::two_queues::Engine::Direct || crate::host::async_compute::tracking() {
        return;
    }
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        return;
    }
    let hashes = interface_composite();
    let composite = triangle && !hashes.is_empty() && hashes.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.is(hash)));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state,
                triangle,
                after_the_copy_in_its_list = list.hudless() != 0,
                "DLSS Frame Generation: this pipeline draws into the texture the title presents (the scene's composite does; an interface drawn here before the interface composite would be in the colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Relaxed);
        return;
    }
    let began = std::time::Instant::now();
    // A fixed-rest texture may ignore ensure_state's request for COPY_SOURCE.
    let Some(source) = crate::resource::made_copy(target) else { return };
    const COPY_SOURCE: u32 = 0x800;
    if source.texture.as_raw() != texture.as_raw() || source.rest.is_some_and(|s| s & COPY_SOURCE == 0)
        || crate::host::legal_state(texture, COPY_SOURCE) != COPY_SOURCE { return; }
    let id = HUD_NEXT_ID.fetch_add(1, Relaxed) + 1;
    let Some(copy) = hudless_texture(texture, id, shown) else { return };
    // The target as a copy's source: the composite's own preparation makes
    // it a render target again.
    crate::list::ensure_state_copy(list, source, COPY_SOURCE);
    // SAFETY: an open list; the source is in the copy source state in it,
    // ours stays a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(&copy, texture) };
    list.keep(&copy);
    list.keep(texture);
    list.hold_xess_snapshot(XessListLease::hudless(id));
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Relaxed);
    spent(T_COPY, began);
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    once!(
        info,
        width = desc.Width,
        height = desc.Height,
        format = desc.Format.0,
        pipeline = %pipeline.name,
        state = %pipeline.state,
        "DLSS Frame Generation: the colour without the interface is copied in front of the title's interface composite (first time)"
    );
}

/// One of the two textures the colour without the interface is copied to
/// (copy `id`'s), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown.
fn hudless_texture(target: &ID3D12Resource, id: u64, shown: usize) -> Option<ID3D12Resource> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        once!(
            warn,
            format = desc.Format.0,
            levels = desc.MipLevels,
            samples = desc.SampleDesc.Count,
            "DLSS Frame Generation: the presented texture cannot be copied for the colour without the interface; none is tagged"
        );
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let host = crate::host::host()?;
    let mut textures = lock(&HUD_TEXTURES);
    let slot = reusable_hudless(&mut textures, host.hudless_copy_completed())?;
    if slot.as_ref().is_none_or(|s| s.size != size || s.format != format.0) {
        // Resize replaces only a free slot; a copy or a tag can still own
        // the old texture. No pixels move outside the card.
        match texture(&host.device, size, format, D3D12_RESOURCE_FLAG_NONE, COPY_DEST) {
            Ok(texture) => {
                crate::residency::set_committed(&host.device, &texture, crate::residency::Priority::Critical);
                *slot = Some(HudlessSlot { size, format: format.0, texture, target_hold: None, usage: Use::default() });
            }
            Err(e) => {
                once!(warn, error = %e, "DLSS Frame Generation: no texture for the colour without the interface; none is tagged");
                return None;
            }
        }
    }
    let slot = slot.as_mut()?;
    slot.target_hold = Some(target.clone());
    slot.usage.begin(id, shown);
    Some(slot.texture.clone())
}

// No GPU wait: if both slots are busy, this frame has no HUDless copy.
fn reusable_hudless(slots: &mut [Option<HudlessSlot>; 2], completed: u64) -> Option<&mut Option<HudlessSlot>> {
    let available = slots.iter().position(|slot| slot.as_ref().is_none_or(|s| {
        // SAFETY: the slot owns the D3D12 fence returned by Streamline.
        s.usage.reusable(completed, |fence| unsafe { fence.GetCompletedValue() })
    }));
    // Keep a submitted copy for its present when possible. When the pool
    // fills, reclaim the oldest untagged copy that the GPU has finished.
    let i = available.or_else(|| slots.iter().enumerate().filter_map(|(i, slot)| {
        Some((slot.as_ref()?.usage.unused_copy(completed)?, i))
    }).min().map(|(_, i)| i))?;
    Some(&mut slots[i])
}

/// Seconds (sweeps) the colour-without-interface textures have gone unasked for.
static HUD_IDLE: AtomicU32 = AtomicU32::new(0);

/// Seconds without a request before the two textures go.
const HUD_IDLE_SECONDS: u32 = 30;

/// Gives back the two colour-without-interface textures (2 x width x height x 4 bytes, double in half
/// float: about 30 MB at 1440p, 66 MB at 4K) once neither frame generation nor XeSS has asked for them
/// for [`HUD_IDLE_SECONDS`]. Idea from VODKA (`trim_copies`/`clean_idle_inputs` of its frame generation),
/// own code. `VICTORY_HUDLESS_IDLE_RELEASE` (on; `=0` is the kill switch, read once). Once a second, from
/// the retire sweep.
/// Why it is safe: only a slot with no recording that can still execute, no pending tag and a finished
/// copy and a finished SDK read ([`Use::reusable`]) is taken; a busy one waits for the next sweep. The
/// texture and the target it held go through [`crate::host::retire`], so submissions running now finish
/// first, and they drop outside the lock. The next toggle finds a `None` slot in [`hudless_texture`],
/// which makes the texture anew; nothing else keeps an address of the old one (the tag path runs only
/// under [`hudless_wanted`], and any asking resets the count here).
fn hudless_release_idle() {
    if !crate::toggled!("VICTORY_HUDLESS_IDLE_RELEASE") {
        return;
    }
    if hudless_wanted() || framegen_live() || crate::xess::asked() {
        HUD_IDLE.store(0, Relaxed);
        return;
    }
    if HUD_IDLE.fetch_add(1, Relaxed) + 1 < HUD_IDLE_SECONDS {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let completed = host.hudless_copy_completed();
    let mut freed = Vec::new();
    {
        let mut textures = lock(&HUD_TEXTURES);
        for slot in textures.iter_mut() {
            // SAFETY: the slot owns the D3D12 fence returned by Streamline.
            let idle = slot.as_ref().is_some_and(|s| s.usage.reusable(completed, |fence| unsafe { fence.GetCompletedValue() }));
            if idle && let Some(slot) = slot.take() {
                freed.push((slot.texture, slot.target_hold));
            }
        }
    }
    for (texture, hold) in freed {
        crate::host::retire((texture, hold));
    }
}

/// A host list that recorded copy `id` is submitted. `fence` is the host
/// queue signal after its copy, not the fence covering Streamline's reads.
pub(crate) fn hudless_submitted(id: u64, fence: u64, order: usize) {
    for slot in lock(&HUD_TEXTURES).iter_mut().flatten() {
        if slot.usage.recording.is_some_and(|(pending, _)| pending == id) {
            let _ = slot.usage.submitted(id, fence, order);
            break;
        }
    }
}

/// The recording can no longer execute (reset, drop, or a detached list
/// whose final GPU submission finished). Submitted tags retain their fence.
pub(crate) fn hudless_discarded(id: u64) {
    if id != 0 {
        for slot in lock(&HUD_TEXTURES).iter_mut().flatten() {
            slot.usage.discard(id);
            if matches!(slot.usage.tag, Tag::Available) {
                slot.target_hold = None;
            }
        }
    }
}

/// The first matching copy submitted since the preceding ordered present.
/// Consume all other submitted copies, including those of another target.
fn hudless_for(resource: &ID3D12Resource, tag: bool, size: [u32; 2]) -> Option<(usize, ID3D12Resource)> {
    let shown = resource.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Relaxed) as usize % SHOWN.len()].store(shown, Relaxed);
    }
    let mut slots = lock(&HUD_TEXTURES);
    let poisoned = slots.iter().flatten().any(|slot| slot.usage.repeated == Some(shown));
    let choice = slots.iter().enumerate().filter_map(|(i, slot)| {
        let slot = slot.as_ref()?;
        let usage = &slot.usage;
        match usage.tag {
            Tag::Submitted { target, order } if target == shown && slot.size == size => Some((usage.copy_fence, order, i)),
            _ => None,
        }
    }).min().filter(|_| tag && !poisoned).map(|(_, _, i)| i);
    for (i, slot) in slots.iter_mut().enumerate() {
        if let Some(slot) = slot {
            slot.usage.repeated = None;
            if matches!(slot.usage.tag, Tag::Submitted { .. }) {
                slot.usage.tag = if Some(i) == choice { Tag::Presenting } else { Tag::Available };
                slot.target_hold = None;
            }
        }
    }
    let i = choice?;
    Some((i, slots[i].as_ref()?.texture.clone()))
}

// XeSS RV_ONLY_NOW copies the tagged resource in the present list; it never
// reads this slot again after that list's GPU work is complete. The list's
// existing flight lifetime is the lease, including synchronous presents.
struct XessHudlessLease(usize);

impl Drop for XessHudlessLease {
    fn drop(&mut self) {
        if let Some(slot) = &mut lock(&HUD_TEXTURES)[self.0]
            && matches!(slot.usage.tag, Tag::Presenting)
        {
            slot.usage.tag = Tag::Available;
        }
    }
}

/// A Series X colour copy for the active XeSS presenter. Like the SDK's
/// other RV_ONLY_NOW inputs it must be tagged before this list is closed.
/// The slot rests in COPY_DEST. XeFG brackets its tag in exact COPY_SOURCE
/// and restores COPY_DEST before the present list closes.
pub(crate) fn xess_hudless(list: &crate::host::HostList, planes: &Planes<'_>, tag: bool) -> Option<ID3D12Resource> {
    static ON: OnceLock<bool> = OnceLock::new();
    let wanted = *ON.get_or_init(|| std::env::var("VICTORY_FRAMEGEN_HUDLESS").as_deref() != Ok("0"))
        && crate::xess::ui_auto() && planes.overlay.is_none() && !planes.hdr_blend;
    HUDLESS_WANTED.store(wanted && tag, Release);
    let selected = hudless_for(planes.base.0, tag && wanted, planes.size);
    let (index, resource) = selected?;
    let lease = XessHudlessLease(index);
    // SAFETY: selected owns the texture through this query.
    let desc = unsafe { resource.GetDesc() };
    if desc.Width != u64::from(planes.size[0]) || desc.Height != planes.size[1] {
        return None;
    }
    list.keep(&resource);
    list.hold(Box::new(lease));
    Some(resource)
}

/// The planes a present shows (Series S: the scene and the interface over
/// it), the host states they are in, and the back buffer's size.
pub(crate) struct Planes<'a> {
    pub base: (&'a ID3D12Resource, u32),
    pub overlay: Option<(&'a ID3D12Resource, u32)>,
    pub size: [u32; 2],
    /// The back buffer is HDR10 and holds a conversion or a blend of the
    /// title's planes, so they are not in its colour space and are not
    /// tagged (the frame generation guide wants the hudless colour and the
    /// interface in the back buffer's colour space, and
    /// Blend(Hudless, UI) = FinalColor).
    pub hdr_blend: bool,
}

/// The DLSS-G guide §5.1 requires the two optional inputs to reconstruct the
/// back buffer. An extent crops a texture; it does not scale the separate 4K
/// interface to our output. Clear both tags when either plane needs scaling.
fn separate_plane_tags(resources: &mut [abi::Resource; 2], sizes: [(u64, u32); 2], output: [u32; 2]) -> [abi::ResourceTag; 2] {
    let matches = sizes == [(u64::from(output[0]), output[1]); 2];
    let extent = if matches { abi::Extent::sized(output) } else { abi::Extent::default() };
    let [base, over] = resources;
    [
        abi::ResourceTag::new(if matches { base } else { std::ptr::null_mut() }, abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, extent),
        abi::ResourceTag::new(if matches { over } else { std::ptr::null_mut() }, abi::BUFFER_UI_COLOR_AND_ALPHA, abi::VALID_UNTIL_PRESENT, extent),
    ]
}

/// What [`present_begins`] began, for [`present_ends`].
pub(crate) struct Presenting {
    /// Keep the index across Present, not a borrowed SDK token: upscaling
    /// can make more tokens while the presenting thread waits.
    frame: u32,
    title_present: u64,
    hudless: Option<usize>,
    // A candidate belongs to this Present only. A missing token or failed
    // Present must not leave it as the next frame's predecessor.
    history: Option<(plan::FgSizes, Option<plan::FgView>)>,
    // Keep the host texture owners, not only SDK COM references, through Present.
    _inputs: Option<(Source, Source)>,
}

fn fg_index_advances(last: &mut Option<u32>, index: u32) -> bool {
    if last.is_some_and(|previous| {
        let delta = index.wrapping_sub(previous);
        delta == 0 || delta >= (1 << 31)
    }) {
        return false;
    }
    *last = Some(index);
    true
}

#[test]
fn fg_index_rejects_repeats_and_regressions() {
    let mut last = None;
    assert!(fg_index_advances(&mut last, u32::MAX - 1));
    assert!(fg_index_advances(&mut last, u32::MAX));
    assert!(fg_index_advances(&mut last, 0));
    assert!(!fg_index_advances(&mut last, 0));
    assert!(!fg_index_advances(&mut last, u32::MAX));
    assert!(fg_index_advances(&mut last, 1));
}

/// Before our swap chain's Present of title frame `frame`: with frame
/// generation, the frame's latency markers, constants and tags, and whether
/// frame generation runs on it (it does when an upscaling was submitted
/// since the last present). With Reflex by itself (`VICTORY_REFLEX`) the
/// markers are the frame's own, those it still owes, with or without frame
/// generation.
pub(crate) fn present_begins(frame: u64, planes: Planes<'_>) -> Result<Option<Presenting>, ()> {
    if !FG_READY.load(Acquire) || !SWAP_CHAIN_PROXIED.load(Acquire) {
        return Ok(reflex_present_begins(frame));
    }
    // The tagged textures' states are those the submissions before this
    // present left: only the line of submissions orders the two.
    if !crate::queue::line_on() && !CHECKING.load(Relaxed) {
        HUDLESS_WANTED.store(false, Relaxed);
        once!(warn, "DLSS Frame Generation: the line of submissions did not start; frame generation stays off");
        return Ok(reflex_present_begins(frame));
    }
    // Where the interface is no plane of its own (Series X): the copy of
    // this texture taken in front of the title's interface composite.
    let copy_wanted = planes.overlay.is_none() && !planes.hdr_blend && hudless_wanted();
    let (sl, functions) = (SL.get().ok_or(())?, FUNCTIONS.get().ok_or(())?);
    let (set_options, marker) = (functions.dlssg_set_options.ok_or(())?, functions.pcl_set_marker.ok_or(())?);
    let began = std::time::Instant::now();
    // The index the frame's tokens are made from: the present's number, or
    // with Reflex by itself the index the frame got where its simulation
    // began, at the reading that opened it or at its origin wait (its sleep
    // and its earlier markers had tokens of the same index; the constants
    // and tags below get it too, as frame generation wants the present's
    // markers and the constants to name one frame).
    let title_present = frame;
    let marking = reflex_marking();
    let frame = if marking {
        lock(&REFLEX_FRAMES).presenting(frame)
    } else {
        frame as u32
    };
    // A repeated/regressed token cannot carry new FG inputs or markers.
    // Disable by viewport (no token needed) before the native present.
    // Keep the last accepted index and clear temporal history.
    {
        let mut calls = calls();
        if !fg_index_advances(&mut calls.fg_last_index, frame) {
            let _ = lock(&FG_NOTES).take();
            let _ = hudless_for(planes.base.0, false, planes.size);
            calls.fg_previous_sizes = None;
            calls.fg_previous_view = None;
            let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
            let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
            let off = disable_for_resize(&mut calls.framegen_on, || {
                // SAFETY: disabling this viewport does not require a token.
                unsafe { set_options(&viewport, &options) }
            });
            if off {
                calls.framegen_times = 0;
                FG_PER.store(1, Relaxed);
                FG_OFF.fetch_add(1, Relaxed);
            }
            drop(calls);
            if marking { let _ = lock(&REFLEX_FRAMES).presented(frame); }
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            let n = LOGGED.fetch_add(1, Relaxed);
            if n < 8 || n.is_multiple_of(64) {
                tracing::warn!(frame, title_present, off, count = n + 1, "DLSS Frame Generation: repeated or regressed present token; generation skipped");
            }
            return if off { Ok(None) } else { Err(()) };
        }
    }
    if marking {
        // Complete earlier markers only for the new ordered token.
        reflex_reach(frame, reflex::Stage::SubmitEnd);
    }
    let mark = |m: u32, token: *mut abi::FrameToken| {
        let began = std::time::Instant::now();
        fg_trace_marker(m, frame);
        // SAFETY: the caller keeps the token until this call returns.
        unsafe { marker(m, token) };
        spent(T_MARKERS, began);
    };
    let mut calls = calls();
    // Consume even when the present has no usable token.
    let fresh = lock(&FG_NOTES).take();
    let previous_sizes = calls.fg_previous_sizes.take();
    let previous_view = calls.fg_previous_view.take();
    // Take the token last, after CALLS and the submitted inputs: an
    // upscaling cannot replace it while this thread waits for either.
    let Some(kept) = frame_token(sl.get_new_frame_token, frame) else {
        let _ = hudless_for(planes.base.0, false, planes.size);
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        let off = disable_for_resize(&mut calls.framegen_on, || {
            // SAFETY: filled options for the presenting thread; no frame token required.
            unsafe { set_options(&viewport, &options) }
        });
        if off {
            calls.framegen_times = 0;
            FG_PER.store(1, Relaxed);
        }
        drop(calls);
        if marking {
            let _ = lock(&REFLEX_FRAMES).presented(frame);
        }
        if !off {
            once!(warn, "DLSS Frame Generation: token unavailable and SDK refused OFF; present cancelled");
        } else {
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            let n = LOGGED.fetch_add(1, Relaxed);
            if n < 8 || n.is_multiple_of(64) {
                tracing::info!(frame, title_present, count = n + 1, "DLSS Frame Generation: frame token unavailable; switched off for this frame");
            }
        }
        return if off { Ok(None) } else { Err(()) };
    };
    let token = kept.as_ptr();
    if !marking {
        if calls.simulating != Some(frame) {
            mark(abi::SIMULATION_START, token);
        }
        calls.simulating = None;
        mark(abi::SIMULATION_END, token);
        mark(abi::RENDER_SUBMIT_START, token);
        mark(abi::RENDER_SUBMIT_END, token);
    }
    let wanted = requested_framegen();
    let hold = hold_for_more(&mut calls, sl, functions.dlssg_get_state, wanted);
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    let mut hudless_slot = None;
    let mut tagged_sizes = None;
    let mut tagged_view = None;
    let mut inputs = None;
    let mut off_reason = "on";
    let fresh = if wanted == 0 {
        off_reason = "wanted_off";
        None
    } else if let Some(Noted { depth, motion, camera }) = fresh {
        if let Some(plan) = PLAN.get() {
            if !depth.covers(camera.render) || !motion.covers(camera.motion_size()) || planes.size.contains(&0) {
                off_reason = "bad_cover";
                None
            } else if let Some(mut constants) = camera.fg_constants(plan.asked.jitter, plan.asked.mvec) {
                let sizes = [camera.render, camera.motion_size(), camera.output, planes.size];
                let view = plan::fg_camera(&mut constants, camera.view, camera.dispatch_view, previous_view, plan::fg_reset(previous_sizes, sizes, camera.reset), title_present, slfg_dispatch_camera_certified());
                Some((depth, motion, camera, constants, sizes, view))
            } else {
                off_reason = "no_constants";
                None
            }
        } else {
            off_reason = "no_plan";
            None
        }
    } else {
        off_reason = "no_note";
        None
    };
    let on = if let Some((depth, motion, camera, constants, sizes, view)) = fresh {
        // SAFETY: constants for this frame and viewport.
        let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
        let constants_ready = code == 0;
        if code != 0 {
            off_reason = "set_constants_err";
            once!(warn, "frame generation: slSetConstants: {} ({code})", abi::result_name(code));
        }
        let hudless = hudless_for(planes.base.0, copy_wanted && constants_ready && wanted != 0, planes.size);
        let mut resources = vec![
            (depth.tagged(), abi::BUFFER_DEPTH, camera.render),
            (motion.tagged(), abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        ];
        // Two planes: the scene is the colour without the interface, the
        // interface plane its colour and alpha (premultiplied, as `compose`
        // blends it).
        let mut separate = planes.overlay.map(|(over, over_state)| {
            // SAFETY: both resources are live throughout this call.
            let (base_desc, over_desc) = unsafe { (planes.base.0.GetDesc(), over.GetDesc()) };
            ([abi::Resource::texture(planes.base.0.as_raw(), planes.base.1), abi::Resource::texture(over.as_raw(), over_state)],
                [(base_desc.Width, base_desc.Height), (over_desc.Width, over_desc.Height)])
        });
        if separate.is_none() && let Some((_, copy)) = &hudless {
            // One plane with the interface drawn into it: the copy taken in
            // front of the interface composite (ours, always a copy's
            // destination; Streamline holds it until the tags of the frame
            // go).
            resources.push((abi::Resource::texture(copy.as_raw(), COPY_DEST), abi::BUFFER_HUDLESS_COLOR, planes.size));
            HUD_COUNTS[HUD_TAGGED].fetch_add(1, Relaxed);
        } else if separate.is_none() && hudless_wanted() && !planes.hdr_blend {
            HUD_COUNTS[HUD_MISSING].fetch_add(1, Relaxed);
        }
        let mut tags: Vec<abi::ResourceTag> = resources
            .iter_mut()
            .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(*size)))
            .collect();
        if let Some((resources, sizes)) = &mut separate {
            let optional = separate_plane_tags(resources, *sizes, planes.size);
            if optional[0].resource.is_null() {
                once!(warn, output = ?planes.size, planes = ?sizes, "frame generation: separate planes do not match the back buffer; the interface is interpolated with the scene");
            }
            tags.extend(optional);
        } else {
            // Frame-local absence is explicit. Omitting either optional
            // tag can retain a previous frame's COM reference or input.
            if hudless.is_none() {
                tags.push(abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, abi::Extent::default()));
            }
            tags.push(abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_UI_COLOR_AND_ALPHA, abi::VALID_UNTIL_PRESENT, abi::Extent::default()));
        }
        // SAFETY: tags of live textures in the states they are in at the
        // present (the line of submissions sends the present after them).
        let code = if constants_ready {
            // SAFETY: tags of retained resources for this frame.
            unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) }
        } else { code };
        hudless_slot = hudless.as_ref().map(|(slot, _)| *slot);
        if constants_ready && code != 0 {
            off_reason = "set_tag_err";
            once!(warn, "frame generation: slSetTagForFrame: {} ({code})", abi::result_name(code));
        } else if code == 0 {
            tagged_sizes = Some(sizes);
            tagged_view = view;
        }
        once!(
            info,
            render = ?camera.render,
            output = ?camera.output,
            back_buffer = ?planes.size,
            interface_plane = planes.overlay.is_some(),
            interface_free_copy = hudless.is_some(),
            hdr_blend = planes.hdr_blend,
            depth_state = format_args!("{:#x}", resources[0].0.state),
            motion_state = format_args!("{:#x}", resources[1].0.state),
            near = constants.camera_near,
            far = constants.camera_far,
            fov = constants.camera_fov,
            depth_inverted = camera.depth_inverted(),
            jitter = ?constants.jitter_offset,
            mvec_scale = ?constants.mvec_scale,
            "DLSS Frame Generation: first frame with depth and motion vectors tagged"
        );
        // Tags alone do not make a frame valid: DLSS-G must receive the
        // camera constants for that same frame (the SDK guide, section 8).
        inputs = Some((depth, motion));
        constants_ready && code == 0
    } else {
        // Consume this frame's copies even though none is tagged.
        let _ = hudless_for(planes.base.0, false, planes.size);
        false
    };
    if (!on || wanted == 0 || hold) && calls.framegen_on {
            // No upscaling this frame (a menu, a load): what was tagged may
            // no longer hold what it did.
            let tags = [abi::BUFFER_DEPTH, abi::BUFFER_MOTION_VECTORS, abi::BUFFER_HUDLESS_COLOR, abi::BUFFER_UI_COLOR_AND_ALPHA]
                .map(|kind| abi::ResourceTag::new(std::ptr::null_mut(), kind, abi::VALID_UNTIL_PRESENT, abi::Extent::default()));
            // SAFETY: null tags.
            unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
    }
    // The constants and tags are set: other threads may make tokens again.
    drop(kept);
    let on = on && wanted != 0 && !hold;
    let times = if on { wanted } else { 0 };
    if on != calls.framegen_on || times != calls.framegen_times {
        let mut options = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        // `VICTORY_FRAMEGEN_X=2..6`: frames shown for each one rendered (2 unless set), no more
        // than this card and driver generate (the state says how many: 5 on an RTX 50; 1 on an
        // RTX 40 that was not unlocked, `crate::mfg`).
        let mut generated = wanted.max(2) - 1;
        // Above 2x an RTX 40 needs the rest of the unlock, before the options say so.
        if on && generated > 1 {
            crate::mfg::ask_more();
        }
        if on
            && let Some(get_state) = functions.dlssg_get_state
        {
            let mut state = abi::DlssgState::default();
            // SAFETY: a structure to fill, no options.
            let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
            // Even the capability query consumes the SDK's presented-frame count.
            if calls.framegen_on {
                record_sdk_query(code, state.num_frames_actually_presented);
            }
            let most = if fg_call_done(code) { crate::mfg::highest(state.num_frames_to_generate_max) - 1 } else { 1 };
            if fg_call_done(code) {
                crate::mfg::report(most + 1);
            }
            if generated > most {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(asked = generated + 1, given = most + 1, id = "E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-MORE", "DLSS Frame Generation: more frames asked than this card generates; the highest it does is used");
                }
                generated = most;
            }
        }
        options.num_frames_to_generate = generated;
        FG_TIMES.store(generated + 1, Relaxed);
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = 2;
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        options.on_error_callback = Some(present_error);
        // SAFETY: filled options for viewport 0, on the presenting thread.
        let code = unsafe { set_options(&viewport, &options) };
        let prev_on = calls.framegen_on;
        tracing::info!(frame, prev_on, on, reason = off_reason, times = generated + 1, code, result = abi::result_name(code), "DLSS Frame Generation switched");
        if on && !fg_call_done(code) {
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            let n = LOGGED.fetch_add(1, Relaxed);
            if n < 8 || n.is_multiple_of(64) {
                tracing::warn!(frame, times = generated + 1, code, result = abi::result_name(code), count = n + 1, "DLSS Frame Generation: SDK refused ON");
            }
        }
        // 39, "warning: out of VRAM": the options are set all the same, with the card's memory
        // past its budget. Taken as set: asked again at every present (1,828 times in one
        // run, after the menu's 3X on a full 12 GB card) it showed no generated frame at all.
        if code == 39 {
            tracing::warn!(times = generated + 1, id = "E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-CARD", "DLSS Frame Generation is on with the card's memory past its budget: frames may come unevenly (the launcher leaves it room when it is on from the start)");
        }
        if fg_call_done(code) {
            calls.framegen_on = on;
            calls.fg_evaluated |= on;
            // What was asked (the driver may give fewer): not set again until that changes.
            calls.framegen_times = times;
            if !on {
                FG_PER.store(1, Relaxed);
            }
        } else if !on && calls.framegen_on {
            if let Some(i) = hudless_slot.take() {
                hudless_release_presenting(i);
            }
            once!(warn, code, "DLSS Frame Generation: invalid inputs and SDK refused OFF; present cancelled");
            drop(calls);
            if marking {
                let _ = lock(&REFLEX_FRAMES).presented(frame);
            }
            return Err(());
        }
    }
    let history = if calls.framegen_on && on {
        tagged_sizes.map(|sizes| (sizes, tagged_view))
    } else { None };
    if history.is_some() {
        if let Some((Source::Snapshot(snapshot, _), _)) = &inputs {
            snapshot.fg_tagged();
        }
    } else if let Some(i) = hudless_slot.take() {
        // No generated present will read this selected copy (OFF accepted
        // or ON refused while already OFF). Retain its write ownership.
        hudless_release_presenting(i);
    }
    if calls.framegen_on {
        FG_ON.fetch_add(1, Relaxed);
        // What it takes of the card's memory: before its first present and
        // some seconds of presents later.
        let presents = FG_ON_ALL.fetch_add(1, Relaxed) + 1;
        if (presents == 1 || presents == 240)
            && !CHECKING.load(Relaxed)
            && let Some(host) = crate::host::host()
        {
            host.log_video_memory(if presents == 1 {
                "right before the first present with frame generation on"
            } else {
                "240 presents with frame generation on later"
            });
        }
    } else {
        FG_OFF.fetch_add(1, Relaxed);
    }
    drop(calls);
    if marking {
        reflex_reach(frame, reflex::Stage::PresentStart);
    } else {
        let token = frame_token(sl.get_new_frame_token, frame).ok_or(())?;
        mark(abi::PRESENT_START, token.as_ptr());
    }
    spent(T_BEFORE, began);
    Ok(Some(Presenting { frame, title_present, hudless: hudless_slot, history, _inputs: inputs }))
}

/// A change to 3x or more after DLSS-G has run takes a write into its code
/// (`crate::mfg`), and it may still be evaluating the last one-frame request on
/// Streamline's thread. In order: off for one present, its last inputs done,
/// its resources freed, the write, on again. True: frame generation stays off
/// for this present. On the presenting thread, before the frame's constants
/// and tags; nothing here waits.
fn hold_for_more(calls: &mut Calls, sl: &Sl, get_state: Option<abi::SlDlssgGetState>, wanted: u32) -> bool {
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    if wanted <= 2 {
        calls.fg_change = None;
        return false;
    }
    if calls.fg_change.is_none() {
        if !calls.fg_evaluated || !crate::mfg::check_closed() {
            return false;
        }
        let mut done = None;
        if let Some(get_state) = get_state {
            let mut state = abi::DlssgState::default();
            // SAFETY: a structure to fill, no options.
            let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
            if calls.framegen_on {
                record_sdk_query(code, state.num_frames_actually_presented);
            }
            if fg_call_done(code) && state.last_present_inputs_processing_completion_fence_value != 0 {
                // SAFETY: the SDK's fence, borrowed; the clone holds its own reference.
                let fence = unsafe { ID3D12Fence::from_raw_borrowed(&state.inputs_processing_completion_fence) }.cloned();
                done = fence.map(|f| (f, state.last_present_inputs_processing_completion_fence_value));
            }
        }
        calls.fg_change = Some(FgChange { done, presents: 0 });
    }
    // Still on: this present is the one that switches it off.
    if calls.framegen_on {
        return true;
    }
    if let Some(change) = &mut calls.fg_change
        // SAFETY: a plain query of a fence we hold.
        && change.done.as_ref().is_some_and(|(fence, value)| unsafe { fence.GetCompletedValue() } < *value)
    {
        change.presents += 1;
        if change.presents == 240 {
            tracing::info!("DLSS Frame Generation: still waiting for the last generated frame's inputs before the change to 3x or more; frame generation is off until then");
        }
        return true;
    }
    calls.fg_change = None;
    // SAFETY: our viewport, frame generation off and done with its inputs.
    let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS_G, &viewport) };
    crate::mfg::ask_more();
    tracing::info!(code, result = abi::result_name(code), "DLSS Frame Generation: off, its resources freed, unlocked for 3x and above; switching on again");
    false
}

fn requested_framegen() -> u32 {
    // What is asked right now (the F1 menu changes it while the title runs): off, or the frames
    // shown for each one rendered. The swap chain stays Streamline's proxy either way.
    // `VICTORY_FRAMEGEN_CYCLE=<presents>` (a check with nobody at the keys): the amount is asked
    // anew every that many presents, in turn 2, 4, off and 6, as the settings menu would.
    static CYCLE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let every = *CYCLE.get_or_init(|| std::env::var("VICTORY_FRAMEGEN_CYCLE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    if every > 0 {
        static PRESENTS: AtomicU32 = AtomicU32::new(0);
        let n = PRESENTS.fetch_add(1, Relaxed);
        if n.is_multiple_of(every) {
            set_framegen([2, 4, 0, 6][(n / every % 4) as usize]);
        }
    }
    framegen_wanted()
}

// Since the last frame-rate line, microseconds: on the presenting thread
// before the present (of them in the latency markers), in the present call
// (and the longest), after it (of them asking frame generation's state); on
// the threads that record upscalings, recording one (of them waiting for our
// lock); recording the copy of the colour without the interface.
static TIMES: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const T_BEFORE: usize = 0;
const T_MARKERS: usize = 1;
const T_PRESENT: usize = 2;
const T_PRESENT_LONGEST: usize = 3;
const T_AFTER: usize = 4;
const T_STATE: usize = 5;
const T_UPSCALE: usize = 6;
const T_UPSCALE_LOCK: usize = 7;
const T_COPY: usize = 8;

fn spent(slot: usize, since: std::time::Instant) {
    TIMES[slot].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
}

/// When the present call of a frame [`present_begins`] began begins: `None`
/// without frame generation (nothing is timed then).
pub(crate) fn present_called(presenting: &Option<Presenting>) -> Option<std::time::Instant> {
    if let Some(p) = presenting.as_ref().filter(|_| fg_trace_on()) {
        FG_TRACE_TITLE.store(p.title_present, Relaxed);
        FG_TRACE_CALL.store(fg_trace_pair(p.frame, crate::host::thread_id()), Relaxed);
    }
    presenting.is_some().then(std::time::Instant::now)
}

/// The present call that began at `called` returned.
pub(crate) fn present_returned(called: Option<std::time::Instant>) {
    if let Some(called) = called {
        if fg_trace_on() {
            // The host presenter serializes calls and returns on its thread.
            FG_TRACE_RETURN.store(FG_TRACE_CALL.load(Relaxed), Relaxed);
        }
        let took = called.elapsed().as_micros() as u64;
        TIMES[T_PRESENT].fetch_add(took, Relaxed);
        TIMES[T_PRESENT_LONGEST].fetch_max(took, Relaxed);
    }
}

unsafe extern "C" fn present_error(error: *const i32) {
    // SAFETY: the error for the call.
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once!(warn, hresult = format_args!("{:#x}", code as u32), "DLSS Frame Generation: a present failed");
    // A removed or hung device is named at the first place that sees it, which is often this one
    // (Streamline's own present thread), before any thread of ours finds it.
    if matches!(code as u32, 0x887a0005 | 0x887a0006 | 0x887a0007 | 0x887a0020) {
        crate::host::log_removal_context();
    }
}

/// Frames shown for each one rendered with frame generation on, as asked at the start:
/// `VICTORY_FRAMEGEN_X=2..6` (2 unless set); 0: ready but off until the settings menu asks.
fn framegen_times() -> u32 {
    static TIMES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *TIMES.get_or_init(|| {
        let asked = std::env::var("VICTORY_FRAMEGEN_X").ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(2, |n| if n == 0 { 0 } else { n.clamp(2, 6) });
        // One above 2x saved before the unlock existed is not a choice of it (`crate::mfg`).
        crate::mfg::kept(asked)
    })
}

/// Frames shown for each one rendered, as last given to frame generation.
static FG_TIMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(2);

/// What is asked of frame generation now: 0 off, 2..6 frames shown for each one rendered;
/// `u32::MAX`: not asked yet (then [`framegen_times`], the start's).
static FG_WANTED: AtomicU32 = AtomicU32::new(u32::MAX);
/// Frames frame generation showed for the last frame presented (1 while it is off).
static FG_PER: AtomicU32 = AtomicU32::new(1);

fn framegen_wanted() -> u32 {
    match FG_WANTED.load(Relaxed) {
        u32::MAX => framegen_times(),
        n => n,
    }
}

static SLFG_CERTIFIED_READY: AtomicBool = AtomicBool::new(false);

fn slfg_dispatch_camera() -> bool {
    static CERTIFIED: OnceLock<bool> = OnceLock::new();
    *CERTIFIED.get_or_init(|| std::env::var_os("VICTORY_SLFG_CAMERA").is_some_and(|v| v == "1")
        && std::env::var_os("VICTORY_SLFG_DISPATCH_CAMERA").is_some_and(|v| v == "1"))
}

fn slfg_dispatch_camera_certified() -> bool {
    slfg_dispatch_camera() && SLFG_CERTIFIED_READY.load(Acquire)
}

/// VICTORY_SLFG_CAMERA=1: sample the existing title camera reader at dispatch.
/// Keep the previous Streamline behaviour unless explicitly enabled.
pub fn sample_fg_view(camera: &mut plan::Camera, image_base: usize, stream: u64, dispatch: u64, flags: u32, tls_index: Option<u32>) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("VICTORY_SLFG_CAMERA").as_deref() == Ok("1"))
        || !framegen_live() || framegen_wanted() == 0 {
        return;
    }
    let ordered = camera.planes_in_order();
    // The sample must use the same depth convention as the submitted FG projection.
    let mut sample = crate::fg::Camera {
        render: ordered.render, jitter: ordered.jitter, motion_scale: ordered.motion_scale,
        near: ordered.near, far: ordered.far, fov: ordered.fov_y,
        depth_inverted: ordered.depth_inverted(),
        depth_infinite: !ordered.far.is_finite() || ordered.far >= 1e30,
        jittered: ordered.flags & plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0,
        reset: ordered.reset, view: None,
    };
    // The selected post-processing record need not be the global updater's
    // current view. Only use it when the independent record proof succeeds.
    if slfg_dispatch_camera() && crate::fg_cam::has_certified_dispatch_facts(image_base) {
        SLFG_CERTIFIED_READY.store(true, Release);
        let direct = (|| {
            if stream == 0 || !sample.depth_inverted || sample.depth_infinite || sample.render.contains(&0)
                || !(sample.fov.is_finite() && sample.fov > 0.01 && sample.fov < 3.1) { return None; }
            let rva = usize::try_from(victory_core::title::number("camera.window.rva")?).ok()?;
            let len = usize::try_from(victory_core::title::number("camera.window.len")?).ok()?.clamp(64, 0x4000);
            let (p, _) = crate::fg_cam::projection(sample.fov, sample.render[0] as f32 / sample.render[1] as f32, sample.near, sample.far, true, false);
            let evidence = crate::fg_cam::DispatchEvidence { image_base, dispatch, presents: 0, flags, tls_index,
                parameters: [sample.near, sample.far, sample.fov], reset: sample.reset };
            let current = crate::fg_cam::sl_certified_dispatch_view(&evidence, &p, sample.jitter, sample.render, image_base.checked_add(rva)?, len)?;
            Some(plan::DispatchView { current, dispatch, stream })
        })();
        camera.dispatch_view = direct;
        return;
    }
    crate::fg::sample_view(&mut sample, image_base);
    camera.view = sample.view;
}

/// Whether frame generation was loaded and the card can run it, before there is a swap chain
/// (the frame pacer then leaves the chain to it).
pub(crate) fn framegen_ready() -> bool {
    FG_READY.load(Acquire)
}

/// Whether frame generation can be switched and changed while the title runs: it was planned
/// at the start, so our swap chain is Streamline's proxy (the F1 menu asks).
pub(crate) fn framegen_live() -> bool {
    FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire)
}

/// The present-time tag path is active. Do not advance the framegen cycle
/// here: only the actual Present consumes that setting.
pub(crate) fn wants_present_ui() -> bool {
    framegen_live() && framegen_wanted() != 0 && (crate::queue::line_on() || CHECKING.load(Relaxed))
}

/// Asks frame generation off (0) or for `times` frames shown for each one rendered (2..6),
/// from the next present on.
pub(crate) fn set_framegen(times: u32) {
    FG_WANTED.store(if times == 0 { 0 } else { times.clamp(2, 6) }, Relaxed);
    tracing::info!(times, "DLSS Frame Generation: asked from the settings menu");
}

/// For the frame-rate texts: frames shown for each one rendered (1 without frame generation).
pub(crate) fn shown_per_frame() -> u32 {
    FG_PER.load(Relaxed).max(1)
}

/// Monotonic counts of base presents made with FG enabled and of frames the
/// SDK reports presenting for those calls. The latter is not a DXGI scanout
/// count; a display trace is needed to measure what reached the screen.
/// Only the frame-times log without `diagnostics` reads it.
#[cfg(not(feature = "diagnostics"))]
pub(crate) fn presentation_totals() -> (u64, u64) {
    (FG_ON_ALL.load(Relaxed), FG_SHOWN_ALL.load(Relaxed))
}

// slDLSSGGetState reports frames since the previous query, including queries
// made to change multipliers. A failed query must not count its unfilled state;
// a full card's warning still fills it;
// a successful zero is valid and must remain distinct from failure.
fn sdk_reported_frames(code: i32, frames: u32) -> Option<u32> {
    fg_call_done(code).then_some(frames)
}

fn record_sdk_query(code: i32, frames: u32) {
    if let Some(frames) = sdk_reported_frames(code, frames) {
        FG_STATE_OK.fetch_add(1, Relaxed);
        FG_SHOWN.fetch_add(u64::from(frames), Relaxed);
        FG_SHOWN_ALL.fetch_add(u64::from(frames), Relaxed);
    } else {
        FG_STATE_FAILED.fetch_add(1, Relaxed);
    }
}

/// VICTORY_FG_INTERVALS=1: report the frame meter's intervals with SDK
/// results, query failures and foreground status. This samples foreground
/// once per frame-rate line, without work on each present; set
/// VICTORY_LOG=warn,victory_gpu::streamline::fg_stats=info to retain it.
/// None of these are display scanout times; displayed p99 needs DXGI/ETW.
fn fg_intervals_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_FG_INTERVALS").is_ok_and(|v| v == "1"))
}

fn foreground_from_process(process: u32, ours: u32) -> &'static str {
    if process == 0 {
        "unknown"
    } else if process == ours {
        "foreground"
    } else {
        "background"
    }
}

fn foreground_now() -> &'static str {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    let mut foreground_pid = 0;
    // SAFETY: both calls only inspect the current foreground window.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut foreground_pid) };
    foreground_from_process(foreground_pid, std::process::id())
}

/// After our swap chain's Present: the frame's last marker, the next
/// frame's first, and what frame generation reports. With Reflex by itself
/// the next frame's first marker is not sent here, and about every ten
/// seconds its state is logged.
pub(crate) fn present_ends(presenting: Option<Presenting>, present_ok: bool) {
    let Some(Presenting { frame, hudless, history, _inputs, .. }) = presenting else { return };
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let Some(marker) = functions.pcl_set_marker else { return };
    let began = std::time::Instant::now();
    let mut calls = if reflex_marking() {
        // Reflex by itself: the frame's last marker, and the frame is over.
        // The next frame's simulation start is not marked here: it is marked
        // where that frame's sleep returns ([`input_sampling`] or
        // [`frame_begins`]).
        reflex_reach(frame, reflex::Stage::PresentEnd);
        if let Some(line) = reflex_line(false) {
            tracing::info!("{line}");
        }
        // Without frame generation there is nothing more to ask, and no
        // reason to wait here for an upscaling that holds the lock.
        if !FG_READY.load(Acquire) {
            return;
        }
        calls()
    } else {
        if let Some(token) = frame_token(sl.get_new_frame_token, frame) {
            fg_trace_marker(abi::PRESENT_END, frame);
            // SAFETY: this frame's token, kept alive until the marker returns.
            unsafe { marker(abi::PRESENT_END, token.as_ptr()) };
        }
        let mut calls = calls();
        if let Some(next) = frame_token(sl.get_new_frame_token, frame.wrapping_add(1)) {
            // SAFETY: as above, for the next frame.
            unsafe { marker(abi::SIMULATION_START, next.as_ptr()) };
            calls.simulating = Some(frame.wrapping_add(1));
        }
        spent(T_MARKERS, began);
        calls
    };
    if !present_ok {
        calls.fg_previous_sizes = None;
        calls.fg_previous_view = None;
    }
    // (Frame generation's state: only while it is on, so only with its
    // functions found.)
    if calls.framegen_on
        && let Some(get_state) = functions.dlssg_get_state
    {
        let mut state = abi::DlssgState::default();
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        let asked = std::time::Instant::now();
        // SAFETY: a structure to fill, no options (no estimate asked).
        let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
        spent(T_STATE, asked);
        record_sdk_query(code, state.num_frames_actually_presented);
        // The aggregate frame count is not a receipt for this particular
        // Present. Reject a known host/SDK failure; a successful status does
        // not assert that any particular generated frame reached scanout.
        if let Some((sizes, view)) = fg_history_after_present(history, present_ok, fg_call_done(code).then_some(state.status)) {
            calls.fg_previous_sizes = Some(sizes);
            calls.fg_previous_view = view;
        }
        if fg_call_done(code) {
            if present_ok && state.status == 0 && let Some((Source::Snapshot(snapshot, _), _)) = &_inputs {
                // SAFETY: successful SDK GetState, borrowed D3D12 fence
                // for this present. The receipt retains its own reference.
                let fence = unsafe { ID3D12Fence::from_raw_borrowed(&state.inputs_processing_completion_fence) }.cloned();
                snapshot.fg_completed(fence, state.last_present_inputs_processing_completion_fence_value);
            } else if matches!(_inputs, Some((Source::Snapshot(..), _))) {
                static LOGGED: AtomicU64 = AtomicU64::new(0);
                let n = LOGGED.fetch_add(1, Relaxed);
                if n < 4 || n.is_multiple_of(64) {
                    tracing::warn!(frame, present_ok, code, status = format_args!("{:#x}", state.status), count = n + 1, "DLSS Frame Generation: snapshot completion skipped; pool slot stays Pending");
                }
            }
            hudless_presented(hudless, present_ok, &state);
            FG_PER.store(state.num_frames_actually_presented.max(1), Relaxed);
            let before = FG_STATUS.swap(state.status, Relaxed);
            if state.status != before {
                tracing::warn!(
                    status = format_args!("{:#x}", state.status),
                    id = "E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-STATUS",
                    "DLSS Frame Generation status changed (0 ok, 1 output too small, 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 back buffer index not asked)"
                );
            }
        } else if matches!(_inputs, Some((Source::Snapshot(..), _))) {
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            let n = LOGGED.fetch_add(1, Relaxed);
            if n < 4 || n.is_multiple_of(64) {
                tracing::warn!(frame, present_ok, code, result = abi::result_name(code), count = n + 1, "DLSS Frame Generation: GetState failed; pool slot stays Pending");
            }
        }
    } else if calls.framegen_on && matches!(_inputs, Some((Source::Snapshot(..), _))) {
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        let n = LOGGED.fetch_add(1, Relaxed);
        if n < 4 || n.is_multiple_of(64) {
            tracing::warn!(frame, present_ok, count = n + 1, "DLSS Frame Generation: GetState missing; pool slot stays Pending");
        }
    }
    spent(T_AFTER, began);
}

fn fg_history_after_present<T>(history: Option<T>, present_ok: bool, sdk_status: Option<u32>) -> Option<T> {
    history.filter(|_| present_ok && sdk_status == Some(0))
}

fn hudless_release_presenting(i: usize) {
    if let Some(slot) = &mut lock(&HUD_TEXTURES)[i]
        && matches!(slot.usage.tag, Tag::Presenting)
    {
        slot.usage.tag = Tag::Available;
    }
}

/// Use the SDK's completion fence for the inputs to the just-presented
/// frame (DLSS-G Programming Guide §15.1), not Victory's copy fence.
fn hudless_presented(slot: Option<usize>, present_ok: bool, state: &abi::DlssgState) {
    let Some(i) = slot.filter(|_| present_ok && state.status == 0) else { return };
    let value = state.last_present_inputs_processing_completion_fence_value;
    if value == 0 {
        return;
    }
    // SAFETY: a successful D3D12 GetState returns a borrowed ID3D12Fence
    // for the last Present on this thread. Own a ref while polling it.
    let fence = unsafe { ID3D12Fence::from_raw_borrowed(&state.inputs_processing_completion_fence) }.cloned();
    if let Some(fence) = fence
        && let Some(slot) = &mut lock(&HUD_TEXTURES)[i]
    {
        slot.usage.tag = Tag::Reading(fence, value);
    }
}

/// The SDK does the whole call even when it warns that the card is over
/// budget (39): options are applied, and the state it was asked for is filled.
pub(crate) fn fg_call_done(code: i32) -> bool {
    matches!(code, 0 | 39)
}

/// Only record OFF after the SDK accepted it. The closure is the actual SDK
/// call in production and a deterministic return value in the regression.
pub(crate) fn disable_for_resize(on: &mut bool, off: impl FnOnce() -> i32) -> bool {
    if !*on {
        return true;
    }
    if !fg_call_done(off()) {
        return false;
    }
    *on = false;
    true
}

/// Our swap chain's buffers are about to be made again: frame generation is
/// off until the next present with an upscaling (Streamline asks so).
pub(crate) fn resizing() -> bool {
    if !FG_READY.load(Acquire) || !SWAP_CHAIN_PROXIED.load(Acquire) {
        return true;
    }
    let mut calls = calls();
    if calls.framegen_on {
        let Some(set_options) = FUNCTIONS.get().and_then(|f| f.dlssg_set_options) else { return false };
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        let mut code = 0;
        if !disable_for_resize(&mut calls.framegen_on, || {
            // SAFETY: filled options.
            code = unsafe { set_options(&viewport, &options) };
            code
        }) {
            tracing::warn!(id = "E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-RESIZE-OFF-REFUSED", code, result = abi::result_name(code), "DLSS Frame Generation refused OFF before swap chain resize; resize cancelled");
            return false;
        }
        calls.framegen_times = 0;
        FG_PER.store(1, Relaxed);
    }
    // Copies waiting for a tag on the old buffers will not be presented.
    calls.fg_previous_sizes = None;
    calls.fg_previous_view = None;
    // Keep their write fence and leave Streamline's in-flight slots alone.
    for slot in lock(&HUD_TEXTURES).iter_mut().flatten() {
        if matches!(slot.usage.tag, Tag::Submitted { .. }) {
            slot.usage.tag = Tag::Available;
            slot.target_hold = None;
        }
    }
    true
}

/// `victory upscaler-check`: Streamline, DLSS and DLSS Frame Generation on
/// this PC, without the title. Always: the library loads (signature,
/// `slInit`) and says what this GPU supports. With `device`: the host device
/// is made and handed over (versions, the queue through the device proxy
/// for frame generation), DLSS's render sizes for `output` are listed, and
/// DLSS runs three times on stand-in textures of the sizes `mode` gives.
/// With `present` too: three seconds of presents in a window of ours, with
/// stand-in depth and motion vectors tagged, frame generation on. The lines
/// say what happened.
pub fn check(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = check_run(output, device, present);
    lines.extend(shut_down());
    lines
}

/// The host device was made for [`check`].
static CHECK_DEVICE: AtomicBool = AtomicBool::new(false);

/// The end of [`check`] with a device: frame generation off, our swap chain
/// let go, Streamline shut down (`slShutdown`), before the process ends.
/// Streamline's guide asks for the shutdown before the devices go. Without
/// it the process failed fast at its exit after `--present` (exit code
/// 0xC0000409, which some shells show as 9), with frame generation on and
/// its swap chain still up; with it the exit code is 0 (2026-11-27, SDK
/// 2.14.16). Nothing of Streamline is called afterwards.
/// `VICTORY_CHECK_TEARDOWN=0`: left out.
fn shut_down() -> Option<String> {
    if !CHECK_DEVICE.load(Relaxed) || std::env::var("VICTORY_CHECK_TEARDOWN").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let (sl, host) = (SL.get()?, crate::host::host()?);
    resizing();
    host.drop_presenter();
    for ready in [&FG_READY, &DLSS_READY, &SWAP_CHAIN_PROXIED, &HUDLESS_WANTED, &REFLEX_READY, &RR_READY] {
        ready.store(false, Release);
    }
    *lock(&FG_NOTES) = FgNotes::new();
    // SAFETY: initialised; nothing of it is in use or called from here on.
    let code = unsafe { (sl.shutdown)() };
    if code == 0 {
        *lock(&HUD_TEXTURES) = [None, None];
    }
    Some(format!("Streamline shut down: {} ({code})", abi::result_name(code)))
}

/// Textures of ours until this process uses `percent` of its budget of the card's memory, for
/// `VICTORY_CHECK_FILL`; let go with what comes back. The line says what was reached.
fn fill_card(host: &crate::host::Host, percent: u64) -> (Vec<ID3D12Resource>, String) {
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
    let mut held = Vec::new();
    let read = || host.video_memory().map_or([0; 2], |[budget, used, ..]| [budget, used]);
    let [mut budget, mut used] = read();
    // (128 MiB each: 256 are more than any card of today holds)
    while budget > 0 && used < budget / 100 * percent && held.len() < 256 {
        let one = texture(&host.device, [4096, 4096], DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ);
        let Ok(one) = one else { break };
        held.push(one);
        [budget, used] = read();
    }
    let line = format!("the card is filled: {} of {} MB of this process's budget", used >> 20, budget >> 20);
    (held, line)
}

fn check_run(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut asked = match Asked::from_env() {
        Ok(asked) => asked,
        Err(why) => return vec![why],
    };
    asked.dlss = true;
    // (`VICTORY_STREAMLINE_PRESENT=1` is for DLSS without frame generation.)
    asked.framegen = !asked.present_hook;
    let available = match load_and_init(&asked, false) {
        Ok(available) => available,
        Err(why) => return vec![format!("Streamline did not load from {}: {why}", asked.dir.display())],
    };
    lines.push(format!(
        "Streamline loaded from {}: DLSS {}, frame generation {} on this GPU",
        asked.dir.display(),
        if available.dlss { "supported" } else { "NOT supported" },
        if available.framegen {
            "supported"
        } else if asked.framegen {
            "NOT supported"
        } else {
            "not asked for (VICTORY_STREAMLINE_PRESENT=1)"
        }
    ));
    if !device {
        return lines;
    }
    let Some(host) = crate::host::host() else {
        lines.push("no host D3D12 device".into());
        return lines;
    };
    CHECK_DEVICE.store(true, Relaxed);
    let (dlss, framegen) = (DLSS_READY.load(Acquire), FG_READY.load(Acquire));
    lines.push(format!("device handed over: DLSS ready {dlss}, frame generation ready {framegen} (queue through Streamline's device proxy)"));
    let render = asked.mode.render_size(output);
    let camera = plan::Camera {
        jitter: [0.0, 0.0],
        motion_scale: [render[0] as f32, render[1] as f32],
        render,
        output,
        // (The far plane first, as the title names them.)
        near: 10_000.0,
        far: 0.15,
        fov_y: 1.0,
        reset: true,
        flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
        view: None,
        dispatch_view: None,
    };
    let device = &host.device;
    let made = (|| -> windows::core::Result<_> {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let depth = texture(device, render, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ)?;
        let motion = texture(device, render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let colour = texture(device, render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let out = texture(device, output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
        let base = texture(device, output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, 0)?;
        Ok((depth, motion, colour, out, base))
    })();
    let (depth, motion, colour, out, base) = match made {
        Ok(made) => made,
        Err(e) => {
            lines.push(format!("stand-in textures not made: {e}"));
            return lines;
        }
    };
    // `VICTORY_CHECK_FILL=<percent>`: the card is filled to that share of this process's budget first and until the
    // check ends, and DLSS is recorded 60 times: what a call of it costs the processor on a full card, without the title.
    let fill = std::env::var("VICTORY_CHECK_FILL").ok().and_then(|v| v.trim().parse::<u64>().ok());
    let filling = fill.map(|percent| fill_card(host, percent));
    if let Some((_, line)) = &filling {
        lines.push(line.clone());
    }
    if dlss {
        // (Known once the first evaluation asked for them.)
        let sizes = || -> String {
            let calls = calls();
            let sizes: Vec<String> = calls
                .optimal
                .iter()
                .filter(|(o, _, _)| *o == output)
                .map(|&(_, m, s)| format!("{} {:?}", plan::sl_mode_name(m), s))
                .collect();
            if sizes.is_empty() { "?".into() } else { sizes.join(", ") }
        };
        let mut textures: Textures = Default::default();
        textures[COLOUR] = Some((colour, SHADER_READ));
        textures[DEPTH] = Some((depth.clone(), SHADER_READ));
        textures[MOTION] = Some((motion.clone(), SHADER_READ));
        textures[OUTPUT] = Some((out, UNORDERED));
        // (`VICTORY_STREAMLINE_PRESENT=1`: DLSS alone, with a present through
        // Streamline's proxy of our swap chain after each upscaling, more of
        // them than Streamline waits for a present.)
        let hooked = present && asked.present_hook && !framegen;
        // With `VICTORY_REFLEX` and no frame generation the frame's markers
        // and sleep are tried too, as the title's frames go (the same order
        // as with frame generation below): Reflex by itself has its own
        // check on the PC without the title.
        let reflexed = hooked && reflex_marking();
        let mut took = Vec::new();
        for round in 0..if hooked { 120 } else if fill.is_some() { 60 } else { 3 } {
            if reflexed {
                frame_begins(round + 1);
                title_submits(round + 1);
                input_sampling();
                title_presents(round + 1, round + 1);
            }
            if hooked && (round > 0 || reflexed) {
                host.present_planes(&base, 0, None, round + 1);
            }
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            let list = match host.new_list() {
                Ok(list) => list,
                Err(e) => {
                    lines.push(format!("no command list: {e}"));
                    return lines;
                }
            };
            let started = std::time::Instant::now();
            let recorded = record(list.list.as_raw(), &textures, &camera, 1.0, id);
            took.push(started.elapsed().as_secs_f64() * 1000.0);
            list.close();
            host.execute_sync_internal(&list);
            // SAFETY: a plain query.
            let removed = unsafe { device.GetDeviceRemovedReason() };
            match (recorded, removed) {
                (Ok(r), Ok(())) if round == 0 => lines.push(format!(
                    "DLSS ran on the GPU: {render:?} -> {output:?} as {} (optimal {:?}); render sizes for {output:?}: {}",
                    plan::sl_mode_name(r.mode),
                    r.optimal,
                    sizes()
                )),
                (Ok(_), Ok(())) => {}
                (Err(why), _) => {
                    lines.push(format!("DLSS did not run: {why}"));
                    return lines;
                }
                (_, Err(e)) => {
                    lines.push(format!("the device was removed after DLSS ran: {e}"));
                    return lines;
                }
            }
        }
        if fill.is_some() && took.len() > 10 {
            // (the first ones make DLSS's own textures)
            let first = took[0];
            let mut rest = took.split_off(10);
            rest.sort_by(f64::total_cmp);
            let at = |share: f64| rest[((rest.len() - 1) as f64 * share) as usize];
            lines.push(format!(
                "recording DLSS on the processor: first {first:.2} ms, then p50 {:.2}, p90 {:.2}, most {:.2} ms",
                at(0.5),
                at(0.9),
                at(1.0)
            ));
        }
        lines.push(if hooked {
            format!(
                "DLSS ran 120 times on stand-in textures with a present after each; our swap chain is {}Streamline's proxy of it (VICTORY_STREAMLINE_PRESENT=1); the device is fine",
                if PRESENT_HOOKED.load(Relaxed) { "" } else { "NOT " }
            )
        } else {
            "DLSS ran three times on stand-in textures; the device is fine".into()
        });
        if reflexed && let Some(line) = reflex_line(true) {
            lines.push(line);
        }
    }
    if present && framegen {
        CHECKING.store(true, Relaxed);
        let (on, shown) = (FG_ON_ALL.load(Relaxed), FG_SHOWN_ALL.load(Relaxed));
        // A stand-in for the colour without the interface, tagged as the
        // copies in front of the title's interface composite are: ours, a
        // copy's destination, of the back buffer's size and format.
        let copy = {
            use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
            texture(device, output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, COPY_DEST).ok()
        };
        let tagged = HUD_COUNTS[HUD_TAGGED].load(Relaxed);
        for frame in 1..=180u64 {
            // With `VICTORY_REFLEX`: the frame as the title's go, so that
            // the sleeps, the markers and the state are tried here too (it
            // begins, submits, takes the reading of the next frame's
            // simulation, and calls its present with its token; the first
            // frame sleeps at the origin wait, the others take the
            // simulation the reading before opened). Nothing without the
            // switch.
            frame_begins(frame);
            title_submits(frame);
            input_sampling();
            title_presents(frame, frame);
            lock(&FG_NOTES).latest = Some(Noted {
                depth: Source::Fixed(depth.clone(), SHADER_READ),
                motion: Source::Fixed(motion.clone(), SHADER_READ),
                camera,
            });
            if let Some(copy) = &copy {
                let mut slots = lock(&HUD_TEXTURES);
                if let Some(slot) = reusable_hudless(&mut slots, host.hudless_copy_completed()) {
                    // The stand-in is never written. Use the same tag path as a title copy.
                    *slot = Some(HudlessSlot {
                        size: output,
                        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM.0,
                        texture: copy.clone(),
                        target_hold: None,
                        usage: Use { copy_fence: 0, tag: Tag::Submitted { target: base.as_raw() as usize, order: 0 }, ..Default::default() },
                    });
                }
            }
            host.present_planes(&base, 0, None, frame);
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        crate::host::settle_for_fence();
        lines.push(format!(
            "frame generation: 180 presents, {} with it on, {} frames shown by it, {} presents tagged with a colour without the interface, status {:#x} (0 is fine){}",
            FG_ON_ALL.load(Relaxed) - on,
            FG_SHOWN_ALL.load(Relaxed) - shown,
            HUD_COUNTS[HUD_TAGGED].load(Relaxed) - tagged,
            FG_STATUS.load(Relaxed),
            if SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; the swap chain is NOT Streamline's proxy" }
        ));
        // What the state holds, and with which result: 39 on a full card.
        if let Some(get_state) = FUNCTIONS.get().and_then(|f| f.dlssg_get_state) {
            let mut state = abi::DlssgState::default();
            // SAFETY: a structure to fill, no options.
            let code = unsafe { get_state(&abi::ViewportHandle::new(VIEWPORT_FG), &mut state, std::ptr::null()) };
            lines.push(format!(
                "frame generation's state: {} ({code}), up to {} generated, inputs fence {} at {}",
                abi::result_name(code),
                state.num_frames_to_generate_max,
                if state.inputs_processing_completion_fence.is_null() { "missing" } else { "given" },
                state.last_present_inputs_processing_completion_fence_value
            ));
        }
        // With `VICTORY_REFLEX`: what its state says after those presents.
        if reflex_marking()
            && let Some(line) = reflex_line(true)
        {
            lines.push(line);
        }
        // SAFETY: a plain query.
        if let Err(e) = unsafe { device.GetDeviceRemovedReason() } {
            lines.push(format!("the device was removed while presenting: {e}"));
        }
    } else if present {
        lines.push("frame generation is not ready: no presents tried".into());
    }
    lines
}

const SHADER_READ: u32 = 0xc0;
const UNORDERED: u32 = 0x8;
const COPY_DEST: u32 = 0x400;

/// A stand-in texture for [`check`] (its contents are whatever the memory held).
fn texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: u32,
) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    let _call = crate::freeze::call("CreateCommittedResource (a Streamline texture)", 0);
    // SAFETY: plain texture creation.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATES(state as i32), None, &mut made)?
    };
    made.ok_or_else(windows::core::Error::empty)
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let Some(plan) = PLAN.get() else { return };
    let [done, failed, forwarded, on, off, shown] =
        [&EVALUATED, &FAILED, &FORWARDED, &FG_ON, &FG_OFF, &FG_SHOWN].map(|c| c.swap(0, Relaxed));
    if plan.dlss || forwarded > 0 {
        tracing::info!(
            "DLSS per frame: {:.2} upscalings by DLSS, {:.2} failed, {:.2} left to the title's FidelityFX ({} by DLSS so far)",
            done as f64 / frames,
            failed as f64 / frames,
            forwarded as f64 / frames,
            EVALUATED_ALL.load(Relaxed)
        );
    }
    if plan.framegen {
        tracing::info!(
            "DLSS Frame Generation: {on} presents with it on, {off} off, {shown} frames shown by it (status {:#x}){}",
            FG_STATUS.load(Relaxed),
            if FG_READY.load(Relaxed) && SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; not running (see above)" }
        );
        let (queries_ok, queries_failed) = (
            FG_STATE_OK.swap(0, Relaxed),
            FG_STATE_FAILED.swap(0, Relaxed),
        );
        if fg_intervals_enabled() {
            let foreground_at_line_end = foreground_now();
            let (snapshot_allocation_bytes, snapshot_logical_bytes) = xess_inputs::memory_bytes();
            let snapshots_recorded = FG_SNAPSHOT_OK.swap(0, Relaxed);
            let snapshots_refused = FG_SNAPSHOT_REFUSED.swap(0, Relaxed);
            let refused = xess_inputs::take_fg_refused();
            let (pool_pending, pool_direct_queue, pool_reading, pool_free) = xess_inputs::fg_pool_summary();
            tracing::info!(
                target: "victory_gpu::streamline::fg_stats",
                foreground_at_line_end, base_fg_on_attempts = on, base_fg_off_attempts = off,
                sdk_frames_reported = shown,
                queries_ok, queries_failed,
                snapshots_recorded, snapshots_refused,
                refused_not_ordered = refused[0], refused_motion_size = refused[1],
                refused_no_copy = refused[2], refused_no_state = refused[3],
                refused_not_read = refused[4], refused_same_res = refused[5],
                refused_bad_desc = refused[6], refused_pool_busy = refused[7],
                refused_alloc_failed = refused[8],
                pool_pending, pool_direct_queue, pool_reading, pool_free,
                snapshot_allocation_bytes, snapshot_logical_bytes,
                "FG frame-rate interval (SDK reported, not display scanout)"
            );
        }
        // Where the time of a frame goes in Streamline's calls.
        let t: Vec<u64> = TIMES.iter().map(|t| t.swap(0, Relaxed)).collect();
        if on + off > 0 {
            let ms = |slot: usize| t[slot] as f64 / 1000.0 / frames;
            tracing::info!(
                "DLSS Frame Generation, time per frame: the presenting thread {:.2} ms before the present call, {:.2} ms in it (the longest {:.1} ms), {:.2} ms after it; of those {:.2} ms in the latency markers and {:.2} ms asking frame generation's state; an upscaling recorded in {:.2} ms ({:.2} ms of it waiting for the lock it shares with the present); the copy of the colour without the interface recorded in {:.3} ms",
                ms(T_BEFORE),
                ms(T_PRESENT),
                t[T_PRESENT_LONGEST] as f64 / 1000.0,
                ms(T_AFTER),
                ms(T_MARKERS),
                ms(T_STATE),
                ms(T_UPSCALE),
                ms(T_UPSCALE_LOCK),
                ms(T_COPY)
            );
        }
        // Every tenth line (about ten seconds): the colour without the
        // interface, where the title draws the interface into the frame.
        static LINES: AtomicU32 = AtomicU32::new(0);
        if hudless_wanted() && LINES.fetch_add(1, Relaxed) % 10 == 9 {
            let [copies, tagged, missing, composites, again, others] = [0, 1, 2, 3, 4, 5].map(|i| HUD_COUNTS[i].swap(0, Relaxed));
            tracing::info!(
                "DLSS Frame Generation, colour without the interface, last ten lines: {copies} copies in front of the title's interface composite, {tagged} presents tagged with one, {missing} presents with frame generation on had none; {composites} interface composite draws into a presented texture ({again} after a copy in their list), {others} draws of other pipelines into one"
            );
        }
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    static CURRENT: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn reuse_token(token: *mut *mut abi::FrameToken, index: *const u32) -> i32 {
        // SAFETY: frame_token gives this stub writable pointer storage and
        // a live index. The opaque token is read only by this test.
        unsafe {
            CURRENT.store(*index, SeqCst);
            *token = std::ptr::from_ref(&CURRENT).cast_mut().cast();
        }
        0
    }

    #[test]
    fn another_thread_cannot_replace_a_token_while_its_calls_use_it() {
        // No Streamline or optional Reflex setup: the upscaling and present
        // still have to protect tokens when those markers are off. Model an
        // SDK that reuses a token's storage on the next request.
        let first = frame_token(reuse_token, 7).expect("first token");
        let (asking, asked) = mpsc::channel();
        let (made, received) = mpsc::channel();
        std::thread::scope(|threads| {
            threads.spawn(move || {
                asking.send(()).unwrap();
                let next = frame_token(reuse_token, 8).expect("next token");
                made.send(CURRENT.load(SeqCst)).unwrap();
                drop(next);
            });
            asked.recv().unwrap();
            let replaced_early = received.recv_timeout(Duration::from_millis(50)).ok();
            let still_named = CURRENT.load(SeqCst);
            drop(first);
            let next = replaced_early.or_else(|| received.recv_timeout(Duration::from_secs(5)).ok());
            assert_eq!(replaced_early, None, "another request ran while the first token was in use");
            assert_eq!(still_named, 7);
            assert_eq!(next, Some(8));
        });
    }
}

#[cfg(test)]
mod fg_telemetry_tests {
    use super::{fg_history_after_present, foreground_from_process, sdk_reported_frames};

    #[test]
    fn history_is_committed_only_after_successful_present_and_status() {
        assert_eq!(fg_history_after_present(Some(7), true, Some(0)), Some(7));
        assert_eq!(fg_history_after_present(Some(7), false, Some(0)), None);
        assert_eq!(fg_history_after_present(Some(7), true, Some(8)), None);
        assert_eq!(fg_history_after_present(Some(7), true, None), None);
        assert_eq!(fg_history_after_present(None::<u32>, true, Some(0)), None);
    }

    #[test]
    fn sdk_queries_keep_zero_distinct_from_failure_and_missing() {
        assert_eq!(sdk_reported_frames(5, 99), None);
        assert_eq!(sdk_reported_frames(39, 2), Some(2), "a full card's warning fills the state");
        assert_eq!(sdk_reported_frames(0, 0), Some(0));
        assert_eq!(sdk_reported_frames(0, 2), Some(2));
        // A pre-options GetState consumes the same count as a post-Present
        // GetState; collecting both is necessary to retain all SDK frames.
        let polls = [(0, 2), (0, 1), (5, 99), (0, 0)];
        assert_eq!(polls.into_iter().filter_map(|(code, frames)| sdk_reported_frames(code, frames)).sum::<u32>(), 3);
    }

    #[test]
    fn foreground_process_can_be_unknown_or_different() {
        assert_eq!(foreground_from_process(0, 123), "unknown");
        assert_eq!(foreground_from_process(123, 123), "foreground");
        assert_eq!(foreground_from_process(321, 123), "background");
    }
}

#[cfg(test)]
mod resize_off_tests {
    use super::{disable_for_resize, fg_call_done};

    #[test]
    fn refused_off_preserves_state_and_retries_actual_sdk_callback() {
        let mut on = true;
        let mut invoked = 0;
        assert!(!disable_for_resize(&mut on, || {
            invoked += 1;
            5
        }));
        assert!(on);
        assert!(disable_for_resize(&mut on, || {
            invoked += 1;
            0
        }));
        assert!(!on);
        assert_eq!(invoked, 2);
        assert!(disable_for_resize(&mut on, || panic!("SDK must not be called when already off")));
    }

    #[test]
    fn warning_39_applies_off_but_other_errors_do_not() {
        assert!(fg_call_done(0));
        assert!(fg_call_done(39));
        assert!(!fg_call_done(1));
        let mut on = true;
        assert!(disable_for_resize(&mut on, || 39));
        assert!(!on);
    }
}

#[cfg(test)]
mod evaluation_result_tests {
    use super::evaluation_result;

    #[test]
    fn vram_warning_records_output_but_actual_errors_do_not() {
        // The same result gate used by record, before evaluate marks the
        // host texture written. Only the post-evaluation warning is success.
        assert!(evaluation_result(0).is_ok());
        assert!(evaluation_result(39).is_ok());
        for code in 1..39 {
            assert!(evaluation_result(code).is_err(), "SDK error {code}");
        }
        assert!(evaluation_result(40).is_err());
        assert!(evaluation_result(-1).is_err());
        assert!(evaluation_result(0).is_ok());
    }
}

#[cfg(test)]
#[test]
fn separate_plane_tags_clear_both_when_either_needs_scaling() {
    let mut resources = [abi::Resource::texture(std::ptr::null_mut(), 0); 2];
    let output = [2560, 1440];
    let exact = (2560, 1440);
    for sizes in [[exact, (3840, 2160)], [(1920, 1080), exact], [exact, (2560, 2160)]] {
        let tags = separate_plane_tags(&mut resources, sizes, output);
        assert_eq!(tags[0].kind, abi::BUFFER_HUDLESS_COLOR);
        assert_eq!(tags[1].kind, abi::BUFFER_UI_COLOR_AND_ALPHA);
        assert!(tags.iter().all(|t| t.resource.is_null() && t.extent == abi::Extent::default()));
    }
    let tags = separate_plane_tags(&mut resources, [exact; 2], output);
    assert_eq!(tags[0].resource, &raw mut resources[0]);
    assert_eq!(tags[1].resource, &raw mut resources[1]);
    assert!(tags.iter().all(|t| t.lifecycle == abi::VALID_UNTIL_PRESENT && t.extent == abi::Extent::sized(output)));
}

#[cfg(test)]
mod optimal_cache_tests {
    use super::optimal_cached;

    #[test]
    fn failed_and_invalid_sdk_queries_retry_then_cache_only_valid_sizes() {
        let mut cache = Vec::new();
        let output = [2560, 1440];
        let mode = 2;
        let mut sdk_calls = 0;
        assert_eq!(optimal_cached(&mut cache, output, mode, || {
            sdk_calls += 1;
            (5, [1280, 720])
        }), None);
        assert_eq!(optimal_cached(&mut cache, output, mode, || {
            sdk_calls += 1;
            (0, [0, 720])
        }), None);
        assert_eq!(optimal_cached(&mut cache, output, mode, || {
            sdk_calls += 1;
            (0, [1280, 0])
        }), None);
        assert!(cache.is_empty(), "neither SDK errors nor invalid dimensions can be cached");
        assert_eq!(optimal_cached(&mut cache, output, mode, || {
            sdk_calls += 1;
            (0, [1280, 720])
        }), Some([1280, 720]));
        assert_eq!(optimal_cached(&mut cache, output, mode, || {
            sdk_calls += 1;
            panic!("a valid cached size must not call the SDK again")
        }), Some([1280, 720]));
        assert_eq!(sdk_calls, 4);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn cached_optimal_size_is_separated_by_output_and_mode() {
        let mut cache = Vec::new();
        assert_eq!(optimal_cached(&mut cache, [2560, 1440], 2, || (0, [1280, 720])), Some([1280, 720]));
        assert_eq!(optimal_cached(&mut cache, [1920, 1080], 2, || (0, [960, 540])), Some([960, 540]));
        assert_eq!(optimal_cached(&mut cache, [2560, 1440], 3, || (0, [1600, 900])), Some([1600, 900]));
        assert_eq!(optimal_cached(&mut cache, [2560, 1440], 2, || panic!("wrong output or mode key")), Some([1280, 720]));
        assert_eq!(cache.len(), 3);
    }
}
