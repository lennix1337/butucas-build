//! NVIDIA DLSS Frame Generation (DLSS-G) through NVIDIA Streamline
//! (`VICTORY_FRAME_GEN=1`, off by default), with manual hooking: the host
//! device and queue stay as they are, only the presenter's swap chain is made
//! from Streamline's proxy of the DXGI factory, so that its `Present` is
//! where the in-between frame is made and paced.
//!
//! What it needs, and where it comes from:
//!
//! - the SDK's signed DLLs (`scripts/streamline/fetch.sh` puts them in
//!   `third_party/streamline/bin/x64`; `VICTORY_STREAMLINE_SDK` names another SDK folder, as
//!   `VICTORY_DLSS_SDK` does for DLSS). Windows 10 20H1 or later, an RTX card, and hardware
//!   accelerated GPU scheduling on; without any of them Streamline says why at the first present,
//!   and the title is presented as before.
//! - the depth and motion vectors the title's upscaler reads, and its camera
//!   (`victory_hle::modules::fidelityfx`, one call a frame: [`tag_upscale`]), tagged for the frame
//!   the title's next present shows. They are tagged "valid now" in the list that records the
//!   upscale, where their states are known, so Streamline copies them and nothing depends on what
//!   the title does with them after.
//! - the scene without the interface and the interface alone (`crate::compose`'s two planes):
//!   [`tag_planes`], in the list of the present. The presented image is `ui + (1 - alpha) * scene`,
//!   as DLSS-G's recomposition expects, so the interface is not interpolated with the scene (it
//!   would ghost).
//! - Reflex, which DLSS-G requires: low latency on, and the frame's markers ([`present_start`],
//!   [`present_end`]) around the present, with its sleep at the start of the next frame.
//!
//! DLSS Super Resolution (`crate::dlss`) starts NGX before Streamline does, and in Streamline's own
//! folder (which holds `nvngx_dlss.dll` as well as `nvngx_dlssg.dll`): NGX looks for its features
//! only in the folders its first start was given, and Streamline's start would otherwise leave it
//! without DLSS Super Resolution ([`ngx_folder`]).
//!
//! A frame is named by the presents asked for before the title recorded its upscale, plus one: the
//! upscale's tags and constants, the plane tags and the present all carry that number. DLSS-G is on
//! for a present only when the frame's upscale was tagged (not in a menu, a video or a load, where
//! there is nothing to interpolate) and no resize is under way.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use crate::fg_cam;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::IDXGIFactory2;
use windows::core::Interface;

use crate::streamline::{abi, runtime};

/// The functions of a loaded `sl.interposer.dll`, and, after
/// [`Sl::resolve_features`], those of its features.
struct Sl {
    _library: runtime::Library,
    init: abi::SlInit,
    set_d3d_device: abi::SlSetD3DDevice,
    is_feature_supported: abi::SlIsFeatureSupported,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_tag_for_frame: abi::SlSetTagForFrame,
    set_constants: abi::SlSetConstants,
    upgrade_interface: abi::SlUpgradeInterface,
    features: Option<SlFeatures>,
}

struct SlFeatures {
    dlssg_get_state: abi::SlDlssgGetState,
    dlssg_set_options: abi::SlDlssgSetOptions,
    reflex_set_options: abi::SlReflexSetOptions,
    reflex_sleep: abi::SlReflexSleep,
    pcl_set_marker: abi::SlPclSetMarker,
}

// SAFETY: function pointers into a DLL retained for the process's life.
unsafe impl Send for Sl {}
// SAFETY: as above; the calls that Streamline says are not thread safe are
// made by `fg.rs` under its lock.
unsafe impl Sync for Sl {}

impl Sl {
    /// Loads `sl.interposer.dll` from `dir` after checking its Authenticode signature
    /// with a read-shared handle held across `LoadLibraryExW`, using constrained search paths,
    /// and retains the module for the lifetime of the process.
    ///
    /// # Safety
    /// `dir` must hold NVIDIA's signed Streamline DLLs of the version the headers are
    /// of (`scripts/streamline/fetch.sh` checks their signatures); loading
    /// runs the DLL's start code.
    unsafe fn load(dir: &Path) -> Result<Sl, String> {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        };
        let dll = dir.join("sl.interposer.dll");
        let _pinned = crate::streamline::verify_signature(&dll)?;
        // SAFETY: `_pinned` prevents swapping `dll` between verification and load;
        // `unload_on_drop = false` preserves process-lifetime module retention.
        let library = unsafe {
            runtime::Library::load(&dll, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32, false)
        }
        .map_err(|e| format!("{} did not load (error {e})", dll.display()))?;
        // SAFETY: each export has the signature declared in `crate::streamline::abi`.
        unsafe {
            Ok(Sl {
                init: library.symbol(c"slInit")?,
                set_d3d_device: library.symbol(c"slSetD3DDevice")?,
                is_feature_supported: library.symbol(c"slIsFeatureSupported")?,
                get_feature_function: library.symbol(c"slGetFeatureFunction")?,
                get_new_frame_token: library.symbol(c"slGetNewFrameToken")?,
                set_tag_for_frame: library.symbol(c"slSetTagForFrame")?,
                set_constants: library.symbol(c"slSetConstants")?,
                upgrade_interface: library.symbol(c"slUpgradeInterface")?,
                _library: library,
                features: None,
            })
        }
    }

    /// `slInit`.
    ///
    /// # Safety
    /// Every pointer in `pref` must stay valid for the process's life (Streamline may keep them).
    unsafe fn init(&self, pref: &abi::Preferences) -> abi::SlResult {
        // SAFETY: as the caller promises; not thread safe, called once.
        abi::SlResult(unsafe { (self.init)(pref, abi::SDK_VERSION) })
    }

    /// `slSetD3DDevice`.
    ///
    /// # Safety
    /// `device` is a live `ID3D12Device*`.
    unsafe fn set_d3d_device(&self, device: *mut c_void) -> abi::SlResult {
        // SAFETY: as the caller promises.
        abi::SlResult(unsafe { (self.set_d3d_device)(device) })
    }

    /// `slIsFeatureSupported` for the adapter with `luid`.
    fn is_feature_supported(&self, feature: u32, luid: &[u8; 8]) -> abi::SlResult {
        let info = abi::AdapterInfo {
            base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
            device_luid: luid.as_ptr(),
            device_luid_size: 8,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: a structure of the header's layout, alive through the call.
        abi::SlResult(unsafe { (self.is_feature_supported)(feature, &info) })
    }

    /// Finds the functions of DLSS-G, Reflex and PC latency (after the device is set).
    fn resolve_features(&mut self) -> Result<(), String> {
        macro_rules! feature {
            ($feature:expr, $name:literal) => {{
                let mut f: *mut c_void = std::ptr::null_mut();
                // SAFETY: a NUL-terminated name and a slot for the pointer.
                let r = abi::SlResult(unsafe { (self.get_feature_function)($feature, concat!($name, "\0").as_ptr().cast(), &mut f) });
                if !r.is_ok() || f.is_null() {
                    return Err(format!("{} not found: {r}", $name));
                }
                // SAFETY: the function Streamline hands out has the signature of the header.
                unsafe { runtime::function_from_ptr(f.cast_const()) }
            }};
        }
        self.features = Some(SlFeatures {
            dlssg_get_state: feature!(abi::FEATURE_DLSS_G, "slDLSSGGetState"),
            dlssg_set_options: feature!(abi::FEATURE_DLSS_G, "slDLSSGSetOptions"),
            reflex_set_options: feature!(abi::FEATURE_REFLEX, "slReflexSetOptions"),
            reflex_sleep: feature!(abi::FEATURE_REFLEX, "slReflexSleep"),
            pcl_set_marker: feature!(abi::FEATURE_PCL, "slPCLSetMarker"),
        });
        Ok(())
    }

    fn features(&self) -> Result<&SlFeatures, abi::SlResult> {
        // eErrorFeatureMissing
        self.features.as_ref().ok_or(abi::SlResult(31))
    }

    /// `slUpgradeInterface`: `*interface` becomes Streamline's proxy of the
    /// interface it was.
    ///
    /// # Safety
    /// `*interface` is a live COM interface pointer of a kind Streamline proxies, upgraded
    /// right after it was made.
    unsafe fn upgrade_interface(&self, interface: &mut *mut c_void) -> abi::SlResult {
        // SAFETY: as the caller promises.
        abi::SlResult(unsafe { (self.upgrade_interface)(interface) })
    }

    /// `slGetNewFrameToken` for frame `index`, with `streamline::runtime::TOKENS` held.
    fn new_frame_token(&self, index: u32) -> Result<runtime::Token, abi::SlResult> {
        runtime::acquire_frame_token(self.get_new_frame_token, index, None)
    }

    /// `slSetTagForFrame`.
    ///
    /// # Safety
    /// The resources the tags point at are live `ID3D12Resource`s in the states given; `list` is the open
    /// `ID3D12GraphicsCommandList*` that tags with `ONLY_VALID_NOW` are copied in (null if none is).
    unsafe fn set_tags(&self, token: *mut abi::FrameToken, tags: &[abi::ResourceTag], list: *mut c_void) -> abi::SlResult {
        let viewport = abi::ViewportHandle::new(0);
        // SAFETY: as the caller promises; the viewport lives through the call.
        abi::SlResult(unsafe { (self.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, list) })
    }

    /// `slSetConstants`.
    fn set_constants(&self, constants: &abi::Constants, token: *mut abi::FrameToken) -> abi::SlResult {
        let viewport = abi::ViewportHandle::new(0);
        // SAFETY: structures of the header's layout, alive through the call.
        abi::SlResult(unsafe { (self.set_constants)(constants, token, &viewport) })
    }

    /// `slDLSSGGetState`, without a request for the memory estimate.
    fn dlssg_state(&self) -> Result<abi::DlssgState, abi::SlResult> {
        let f = self.features()?;
        let mut state = abi::DlssgState::default();
        let viewport = abi::ViewportHandle::new(0);
        // SAFETY: structures of the header's layout; no options.
        let r = abi::SlResult(unsafe { (f.dlssg_get_state)(&viewport, &mut state, std::ptr::null()) });
        if r.is_ok() { Ok(state) } else { Err(r) }
    }

    /// `slDLSSGSetOptions`.
    fn dlssg_set_options(&self, options: &abi::DlssgOptions) -> abi::SlResult {
        match self.features() {
            Ok(f) => {
                let viewport = abi::ViewportHandle::new(0);
                // SAFETY: structures of the header's layout, alive through the call.
                abi::SlResult(unsafe { (f.dlssg_set_options)(&viewport, options) })
            }
            Err(r) => r,
        }
    }

    /// `slReflexSetOptions`.
    fn reflex_set_options(&self, options: &abi::ReflexOptions) -> abi::SlResult {
        match self.features() {
            // SAFETY: a structure of the header's layout, alive through the call.
            Ok(f) => abi::SlResult(unsafe { (f.reflex_set_options)(options) }),
            Err(r) => r,
        }
    }

    /// `slReflexSleep`.
    fn reflex_sleep(&self, token: *mut abi::FrameToken) -> abi::SlResult {
        match self.features() {
            // SAFETY: a token of Streamline's.
            Ok(f) => abi::SlResult(unsafe { (f.reflex_sleep)(token) }),
            Err(r) => r,
        }
    }

    /// `slPCLSetMarker`.
    fn pcl_marker(&self, marker: u32, token: *mut abi::FrameToken) -> abi::SlResult {
        match self.features() {
            // SAFETY: a token of Streamline's.
            Ok(f) => abi::SlResult(unsafe { (f.pcl_set_marker)(marker, token) }),
            Err(r) => r,
        }
    }
}

/// Streamline's log lines in our log: its errors as errors, its warnings as
/// warnings (those of no fault, in `runtime::told`, and the rest for debugging).
unsafe extern "C" fn log_to_tracing(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: Streamline passes a NUL-terminated line, valid for the call.
    let line = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let line = line.trim_end();
    match runtime::told(kind, line) {
        runtime::Told::Error => tracing::error!(id = "E-GPU-FG-SL-STREAMLINE", "Streamline: {line}"),
        runtime::Told::Warn => match runtime::said(line) {
            Some(times) => tracing::warn!(id = "E-GPU-FG-SL-STREAMLINE", times, "Streamline: {line}"),
            None => tracing::debug!("Streamline: {line}"),
        },
        runtime::Told::Debug => tracing::debug!("Streamline: {line}"),
    }
}

/// `VICTORY_FRAME_GEN=1`: frame generation on. Read once.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_FRAME_GEN"))
}

/// `VICTORY_FRAME_GEN_UI=1`: when the interface plane is not the size of the back buffer (this
/// console profile draws it at 2160p, the output is 1080p), a scaled copy of it at the back buffer's
/// size is made on the card in the list that composes and tagged in its place, as DLSS-G wants the
/// interface and the scene at the back buffer's size. Off by default; read once.
pub fn ui_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_FRAME_GEN_UI"))
        && (wanted() || crate::streamline::framegen_live())
}

/// Scale only when a frame-generation path can consume the two SDR planes.
pub(crate) fn wants_ui_copy(frame: u64, size: [u32; 2], scene: &ID3D12Resource, interface: &ID3D12Resource) -> bool {
    if !ui_wanted()
        || !(crate::streamline::wants_present_ui() || (ready().is_some() && tagged().contains(frame as u32)))
    {
        return false;
    }
    // SAFETY: plain queries of live textures.
    let (scene, ui) = unsafe { (scene.GetDesc(), interface.GetDesc()) };
    let output = (u64::from(size[0]), size[1]);
    (scene.Width, scene.Height) == output && (ui.Width, ui.Height) != output
}

/// `VICTORY_FRAME_GEN_FRAMES=<n>`: frames generated for each rendered one (1: twice the rate, the
/// default), at most what the card does.
fn frames_asked() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| crate::mfg::kept(crate::switch::parsed::<u32>("VICTORY_FRAME_GEN_FRAMES").unwrap_or(1).clamp(1, 5) + 1) - 1)
}

/// Resolve the DLL folder shared by frame generation and NGX. An explicit SDK root
/// takes precedence over the DLL directory selected by the launcher.
fn sdk_bin() -> PathBuf {
    if let Some(root) = std::env::var_os("VICTORY_STREAMLINE_SDK").filter(|value| !value.is_empty()) {
        return PathBuf::from(root).join("bin").join("x64");
    }
    if let Some(dir) = std::env::var_os("VICTORY_STREAMLINE_DIR").filter(|value| !value.is_empty()) {
        return PathBuf::from(dir);
    }
    PathBuf::from(env!("VICTORY_STREAMLINE_SDK")).join("bin").join("x64")
}

/// Where NGX is to look for its features when frame generation is on: Streamline's folder, which has
/// DLSS Super Resolution's DLL too. `None`: not on, or no SDK there (`crate::dlss` goes by its own).
#[cfg(dlss)]
pub(crate) fn ngx_folder() -> Option<PathBuf> {
    let bin = sdk_bin();
    (wanted() && bin.join("nvngx_dlss.dll").is_file() && bin.join("sl.interposer.dll").is_file()).then_some(bin)
}

/// Streamline, started: its functions, and the lock for the calls it says are not thread safe.
struct Ready {
    sl: Sl,
    control: Mutex<Control>,
}

/// What the presenting thread keeps between presents.
struct Control {
    /// DLSS-G's mode as last set.
    on: bool,
    /// Frames generated per rendered frame, as given to DLSS-G (at most its own most).
    generated: u32,
    /// Presents left with generation off after a resize.
    cooldown: u32,
    /// The size of the swap chain's buffers, as DLSS-G was told.
    told: [u32; 2],
    /// The size of depth and motion vectors, as DLSS-G was told.
    told_render: [u32; 2],
    /// The frame whose first markers were sent last.
    started: Option<u32>,
    /// Failures of DLSS-G's own status already said (a set of bits).
    said: u32,
    /// Since the last line of the log: presents, those with generation on, frames shown, since when.
    presents: u64,
    on_presents: u64,
    shown: u64,
    missed: u64,
    since: Instant,
}

static READY: OnceLock<Option<Ready>> = OnceLock::new();

fn ready() -> Option<&'static Ready> {
    READY.get().and_then(Option::as_ref)
}

fn init(device: &ID3D12Device) -> Result<Ready, String> {
    // NGX before Streamline, in Streamline's folder (see the module's text).
    if crate::dlss::ngx_asked() && crate::dlss::available().is_err() {
        tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-DLSS-SUPER", "frame generation: DLSS Super Resolution is not available; the title's own upscaler runs");
    }
    let bin = sdk_bin();
    if !bin.join("sl.interposer.dll").is_file() {
        return Err(format!("{} has no Streamline (scripts/streamline/fetch.sh puts it there)", bin.display()));
    }
    crate::mfg::install(frames_asked() + 1);
    // SAFETY: NVIDIA's signed DLLs from the SDK folder (the fetch script checks their signatures).
    let mut sl = unsafe { Sl::load(&bin) }?;
    // Streamline may keep what the preferences point at: it is given to the process for good.
    let wide = |p: &Path| -> &'static [u16] { Box::leak(runtime::wide(p).into_boxed_slice()) };
    let plugins: &'static [*const u16; 1] = Box::leak(Box::new([wide(&bin).as_ptr()]));
    let logs = std::env::temp_dir().join("victory-sl");
    let _ = std::fs::create_dir_all(&logs);
    let features: &'static [u32; 3] = Box::leak(Box::new([abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL]));
    let version: &'static CString = Box::leak(Box::new(CString::new("1.0").map_err(|e| e.to_string())?));
    let project: &'static CString = Box::leak(Box::new(
        CString::new("5e2f9a3c-1b7d-4c8e-9a6f-0d3b2c1e4f57").map_err(|e| e.to_string())?,
    ));
    let mut pref = abi::Preferences::new();
    pref.paths_to_plugins = plugins.as_ptr();
    pref.num_paths_to_plugins = 1;
    pref.path_to_logs_and_data = wide(&logs).as_ptr();
    pref.log_message_callback = Some(log_to_tracing);
    pref.flags = abi::USE_MANUAL_HOOKING | abi::USE_FRAME_BASED_RESOURCE_TAGGING;
    pref.features_to_load = features.as_ptr();
    pref.num_features_to_load = features.len() as u32;
    pref.project_id = project.as_ptr();
    pref.engine_version = version.as_ptr();
    // SAFETY: every pointer in `pref` is to memory leaked above; called once, before the swap chain.
    let r = unsafe { sl.init(&pref) };
    if !r.is_ok() {
        return Err(format!("slInit: {r}"));
    }
    // SAFETY: the host's live native device.
    let r = unsafe { sl.set_d3d_device(device.as_raw()) };
    if !r.is_ok() {
        return Err(format!("slSetD3DDevice: {r}"));
    }
    // SAFETY: a plain query of a live device.
    let luid = unsafe { device.GetAdapterLuid() };
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
    bytes[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
    let r = sl.is_feature_supported(abi::FEATURE_DLSS_G, &bytes);
    if !r.is_ok() {
        return Err(format!("DLSS-G is not supported here: {r} (needs Windows 10 20H1+, an RTX card, a recent driver and hardware accelerated GPU scheduling on)"));
    }
    sl.resolve_features()?;
    let r = sl.reflex_set_options(&abi::ReflexOptions::new(abi::REFLEX_LOW_LATENCY));
    if !r.is_ok() {
        tracing::warn!(result = %r, id = "E-GPU-FG-FRAME-GENERATION-REFLEX-LOW", "frame generation: Reflex low latency was not set; DLSS-G will not run without it");
    }
    Ok(Ready {
        sl,
        control: Mutex::new(Control {
            on: false,
            generated: 0,
            cooldown: 0,
            told: [0; 2],
            told_render: [0; 2],
            started: None,
            said: 0,
            presents: 0,
            on_presents: 0,
            shown: 0,
            missed: 0,
            since: Instant::now(),
        }),
    })
}

/// Before the presenter's swap chain is made: starts Streamline (once) and gives back the factory to
/// make it from: Streamline's proxy if frame generation is wanted and could start, `factory` itself if
/// not (the title is presented as without it).
pub(crate) fn factory(device: &ID3D12Device, factory: IDXGIFactory2) -> IDXGIFactory2 {
    if !wanted() {
        return factory;
    }
    if let Some(why) = setup_problem(
        std::env::var("VICTORY_DLSS").ok().as_deref(),
        std::env::var("VICTORY_FRAMEGEN").ok().as_deref(),
    ) {
        tracing::warn!(id = "E-GPU-FG-VICTORY-FRAME-GEN-1", "VICTORY_FRAME_GEN=1, but {why}");
    }
    let state = READY.get_or_init(|| match init(device) {
        Ok(r) => {
            tracing::info!(target: "victory_gpu::frames", generated = frames_asked(), "frame generation: Streamline started, DLSS-G supported");
            Some(r)
        }
        Err(why) => {
            tracing::warn!(id = "E-GPU-FG-VICTORY-FRAME-GEN-1-2", "VICTORY_FRAME_GEN=1, but {why}; presenting without frame generation");
            None
        }
    });
    let Some(state) = state else { return factory };
    let mut raw = factory.as_raw();
    // SAFETY: a live factory, just made; the call puts Streamline's proxy of it (with a reference of
    // its own) in `raw`, and ours stays the native one.
    let r = unsafe { state.sl.upgrade_interface(&mut raw) };
    if !r.is_ok() || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!(result = %r, id = "E-GPU-FG-FRAME-GENERATION-DXGI-FACTORY", "frame generation: the DXGI factory was not upgraded; presenting without it");
        return factory;
    }
    // SAFETY: Streamline's proxy, an `IDXGIFactory2` whose reference is now ours.
    unsafe { IDXGIFactory2::from_raw(raw) }
}

/// What in the switches keeps this path from ever getting a frame's depth and motion vectors, or makes
/// it start a second Streamline: with either, generation never turns on and nothing else says why.
/// The depth and the vectors are seen at the title's FidelityFX upscale, which only the NGX path
/// (`VICTORY_DLSS=ngx`, `victory_hle::modules::fidelityfx_ngx`) hands to this module; the other path
/// (`VICTORY_FRAMEGEN`, `crate::streamline`) has a Streamline of its own, and two cannot share the device.
fn setup_problem(dlss: Option<&str>, framegen: Option<&str>) -> Option<&'static str> {
    if framegen.is_some_and(|v| v.trim() == "1") {
        return Some("VICTORY_FRAMEGEN=1 (the other path, with its own Streamline) is on too: use one of the two");
    }
    if dlss.map(str::trim) != Some("ngx") {
        return Some("VICTORY_DLSS is not ngx, so no upscale reaches frame generation and it will never turn on (set VICTORY_DLSS=ngx)");
    }
    None
}

/// What the title's upscale dispatch says of the camera and the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The part of depth and motion vectors rendered this frame.
    pub render: [u32; 2],
    /// The camera's jitter in render pixels, and the scale from motion vectors to render pixels.
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    /// The distances the upscaler was given (it may give the far plane first when depth is inverted).
    pub near: f32,
    pub far: f32,
    /// Vertical field of view in radians (0: not given).
    pub fov: f32,
    pub depth_inverted: bool,
    pub depth_infinite: bool,
    /// The motion vectors keep the jitter of the frame.
    pub jittered: bool,
    /// The history is cut (no connection to the last frame).
    pub reset: bool,
    /// The camera's view this frame and the last, from the title's memory ([`sample_view`]); none until
    /// they were found.
    pub view: Option<crate::fg_cam::Views>,
}

/// The field of view used when the title gives none.
const DEFAULT_FOV: f32 = std::f32::consts::FRAC_PI_3;

pub(crate) use crate::fg_cam::projection;

/// The constants Streamline is given for a frame, from the title's own numbers: its camera's field of
/// view, planes, aspect, jitter, motion scale and cut, and how depth and motion vectors are made. The
/// upscale dispatch carries no matrices: the camera's views come from the title's memory
/// ([`sample_view`]); without them the previous frame's clip space is taken to be this one's (the motion
/// vectors still hold the camera's motion).
pub(crate) fn constants(c: &Camera) -> abi::Constants {
    let (w, h) = (c.render[0].max(1) as f32, c.render[1].max(1) as f32);
    let fov = if c.fov.is_finite() && c.fov > 0.01 && c.fov < 3.1 { c.fov } else { DEFAULT_FOV };
    let (view_to_clip, clip_to_view) = projection(fov, w / h, c.near, c.far, c.depth_inverted, c.depth_infinite);
    let identity = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let scale = |v: f32| if v == 0.0 || !v.is_finite() { 1.0 } else { v };
    let mut k = abi::Constants::unset();
    k.camera_view_to_clip = view_to_clip;
    k.clip_to_camera_view = clip_to_view;
    k.clip_to_prev_clip = identity;
    k.prev_clip_to_clip = identity;
    // The camera's own motion between the two frames, from the title's matrices, with the projection
    // made above (no jitter). A cut has no last frame: the identity stays.
    if let Some(v) = c.view.filter(|_| !c.reset)
        && let Some((to_prev, from_prev)) = fg_cam::clip_matrices(&v, &view_to_clip, &clip_to_view)
    {
        k.clip_to_prev_clip = to_prev;
        k.prev_clip_to_clip = from_prev;
    }
    k.jitter_offset = [finite(c.jitter[0]), finite(c.jitter[1])];
    k.mvec_scale = [scale(c.motion_scale[0]) / w, scale(c.motion_scale[1]) / h];
    k.camera_pinhole_offset = [0.0, 0.0];
    k.camera_pos = [0.0, 0.0, 0.0];
    k.camera_up = [0.0, 1.0, 0.0];
    k.camera_right = [1.0, 0.0, 0.0];
    k.camera_fwd = [0.0, 0.0, 1.0];
    if let Some((pos, right, up, fwd)) = c.view.and_then(|v| fg_cam::pose(&v.current)) {
        (k.camera_pos, k.camera_right, k.camera_up, k.camera_fwd) = (pos, right, up, fwd);
    }
    k.camera_near = c.near.min(c.far).max(1e-4);
    k.camera_far = c.near.max(c.far).min(1.0e9);
    k.camera_fov = fov;
    k.camera_aspect_ratio = w / h;
    k.depth_inverted = u8::from(c.depth_inverted);
    k.camera_motion_included = abi::TRUE;
    k.motion_vectors_3d = abi::FALSE;
    k.reset = u8::from(c.reset);
    k.motion_vectors_jittered = u8::from(c.jittered);
    k
}

/// Finds the camera's view of this frame and the last in the title's memory (`camera.window.rva` and
/// `camera.window.len` of the title's facts, from the image at `image_base`) and puts them in `camera.view`
/// ([`fg_cam`] says how they are found and proved). Called by the title's thread that dispatches the upscale,
/// so the window is as that frame left it. Says once what is missing when they are not found.
pub fn sample_view(camera: &mut Camera, image_base: usize) {
    sample_view_impl(camera, image_base, false, None);
}

pub use crate::fg_cam::{WarpDispatchPose, WarpDispatchProvider, WarpDispatchPublication, WarpRecordingClaim};

pub fn invalidate_warp_dispatch() { fg_cam::invalidate_warp_dispatch(); }

/// Independent, opt-in actual dispatch camera capture. No FG gating and
/// no history/identity fallback. Reserve at the HLE call, before validating
/// or recording it, so duplicate or failed dispatches poison the pair.
pub fn begin_warp_dispatch() -> Option<WarpDispatchPublication> {
    if !fg_cam::warp_dispatch_receipts_enabled() { return None; }
    fg_cam::begin_warp_dispatch(crate::queue::presents_asked().checked_add(1)?)
}

#[allow(clippy::too_many_arguments)] // one dispatch's own facts
pub fn capture_warp_dispatch(publication: &mut WarpDispatchPublication, provider: WarpDispatchProvider,
    camera: &Camera, output: [u32; 2], image_base: usize, stream: u64, dispatch: u64, flags: u32, tls_index: Option<u32>) {
    let candidate = publication.frame();
    let pose = (|| {
        let presents = crate::queue::presents_asked();
        if presents.checked_add(1) != Some(candidate) || !camera.depth_inverted || camera.depth_infinite
            || camera.render.contains(&0) || output.contains(&0) || camera.reset
            || !camera.near.is_finite() || !camera.far.is_finite() || camera.near.min(camera.far) <= 0.0
            || camera.near == camera.far || !(camera.fov.is_finite() && camera.fov > 0.01 && camera.fov < 3.1) { return None; }
        let evidence = fg_cam::DispatchEvidence { image_base, dispatch, presents, flags, tls_index,
            parameters: [camera.near, camera.far, camera.fov], reset: camera.reset };
        let rva = usize::try_from(victory_core::title::number("camera.window.rva")?).ok()?;
        let len = usize::try_from(victory_core::title::number("camera.window.len")?).ok()?.clamp(64, 0x4000);
        let (p, _) = projection(camera.fov, camera.render[0] as f32 / camera.render[1] as f32, camera.near, camera.far, true, false);
        let pose = fg_cam::capture_warp_dispatch(provider, stream, &evidence, &p, camera.jitter, camera.render, output, image_base.checked_add(rva)?, len, candidate)?;
        (crate::queue::presents_asked() == presents).then_some(pose)
    })();
    publication.captured(pose);
}

/// Independent capture-only camera observation, also when FG is disabled.
pub fn camera_motion_diagnostic_enabled() -> bool { fg_cam::motion_enabled() }

/// Called after GameInput publishes the capture's overridden pad reading.
pub fn camera_motion_acknowledged() { fg_cam::motion_ack(); }

pub fn sample_camera_motion(camera: &Camera, image_base: usize, stream: u64, dispatch: u64, presents: u64, flags: u32, tls_index: Option<u32>) {
    let evidence = fg_cam::DispatchEvidence { image_base, dispatch, presents, flags, tls_index, parameters: [camera.near, camera.far, camera.fov], reset: camera.reset };
    fg_cam::observe_motion(stream, &evidence, || {
        if stream == 0 || !camera.depth_inverted || camera.depth_infinite || camera.render.contains(&0) || !(camera.fov.is_finite() && camera.fov > 0.01 && camera.fov < 3.1) { return None; }
        let rva = usize::try_from(victory_core::title::number("camera.window.rva")?).ok()?;
        let len = usize::try_from(victory_core::title::number("camera.window.len")?).ok()?.clamp(64, 0x4000);
        let (p, _) = projection(camera.fov, camera.render[0] as f32 / camera.render[1] as f32, camera.near, camera.far, true, false);
        fg_cam::verified_dispatch_view(&evidence, &p, camera.jitter, camera.render, image_base.checked_add(rva)?, len)
    });
}

/// XeFG consumes each frame's own projection independently, so a changing
/// field of view need not invalidate otherwise verified historical views.
pub fn sample_view_xess(camera: &mut Camera, image_base: usize, stream: u64, dispatch: u64, presents: u64, flags: u32, tls_index: Option<u32>) -> Option<crate::streamline::plan::DispatchView> {
    let evidence = fg_cam::DispatchEvidence { image_base, dispatch, presents, flags, tls_index, parameters: [camera.near, camera.far, camera.fov], reset: camera.reset };
    let direct = (|| {
        if stream == 0 || !camera.depth_inverted || camera.depth_infinite || camera.render.contains(&0) || !(camera.fov.is_finite() && camera.fov > 0.01 && camera.fov < 3.1) { return None; }
        let rva = usize::try_from(victory_core::title::number("camera.window.rva")?).ok()?;
        let len = usize::try_from(victory_core::title::number("camera.window.len")?).ok()?.clamp(64, 0x4000);
        let (p, _) = projection(camera.fov, camera.render[0] as f32 / camera.render[1] as f32, camera.near, camera.far, true, false);
        let current = fg_cam::certified_dispatch_view(&evidence, &p, camera.jitter, camera.render, image_base.checked_add(rva)?, len)?;
        Some(crate::streamline::plan::DispatchView { current, dispatch, stream })
    })();
    if direct.is_some() && !wanted() {
        CAMERA_STATS[0].fetch_add(1, Ordering::Relaxed);
        CAMERA_STATS[3].fetch_add(1, Ordering::Relaxed);
        return direct;
    }
    sample_view_impl(camera, image_base, true, Some(&evidence));
    direct
}

fn sample_view_impl(camera: &mut Camera, image_base: usize, varying_history_projection: bool, evidence: Option<&fg_cam::DispatchEvidence>) {
    use std::sync::Once;
    static NO_FACTS: Once = Once::new();
    static NOT_FOUND: AtomicU32 = AtomicU32::new(0);
    let (Some(rva), Some(len)) = (victory_core::title::number("camera.window.rva"), victory_core::title::number("camera.window.len")) else {
        NO_FACTS.call_once(|| {
            tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-CAMERA-FACTS", "frame generation: the title's facts have no camera.window.rva and camera.window.len, so the camera's motion is not known to DLSS-G (it gets an identity clip-to-previous-clip)");
        });
        return;
    };
    let len = len.clamp(64, 0x4000) as usize;
    CAMERA_STATS[0].fetch_add(1, Ordering::Relaxed);
    let (w, h) = (camera.render[0].max(1) as f32, camera.render[1].max(1) as f32);
    let fov = if camera.fov.is_finite() && camera.fov > 0.01 && camera.fov < 3.1 { camera.fov } else { DEFAULT_FOV };
    let (p, _) = projection(fov, w / h, camera.near, camera.far, camera.depth_inverted, camera.depth_infinite);
    let Some(address) = image_base.checked_add(rva as usize) else { return };
    let Some(matches) = fg_cam::read_views(address, len, &p, varying_history_projection, evidence, |start, bytes| crate::cores::read_title_bytes(start as *const u8, bytes)) else {
        if CAMERA_STATS[1].fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-CAMERA-UNREADABLE", address = format_args!("{address:#x}"), len, "frame generation: the title's camera window could not be read, so the camera's motion is not known to DLSS-G (identity clip-to-previous-clip)");
        }
        return;
    };
    let found = match matches {
        fg_cam::Matches::Verified(view) => {
            // Both slots and their ordering are independently validated from the
            // title's projection, duplicated rotations and history toggle.
            camera.view = Some(view);
            CAMERA_STATS[3].fetch_add(1, Ordering::Relaxed);
            return;
        }
        fg_cam::Matches::Candidates(found) => found,
    };
    if found.is_empty() {
        CAMERA_STATS[2].fetch_add(1, Ordering::Relaxed);
        if NOT_FOUND.fetch_add(1, Ordering::Relaxed).is_multiple_of(600) {
            tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-CAMERA-NOT-FOUND", fov, near = camera.near, far = camera.far, render = ?camera.render, jitter = ?camera.jitter, depth_inverted = camera.depth_inverted, depth_infinite = camera.depth_infinite, reset = camera.reset, "frame generation: no verified camera view pair in the title's window");
        }
        return;
    }
    let mut tracker = fg_cam::TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    let tracker = tracker.get_or_insert_with(Default::default);
    if camera.reset {
        tracker.forget();
    }
    camera.view = tracker.resolve(&found);
    if camera.view.is_some_and(|v| v.told_apart) {
        CAMERA_STATS[3].fetch_add(1, Ordering::Relaxed);
    } else {
        CAMERA_STATS[4].fetch_add(1, Ordering::Relaxed);
    }
    // Views found and moving, but the last frame's slot never learned: the identity is what DLSS-G gets
    // for as long as that lasts, and nothing else says so.
    if tracker.untold_frames() >= 120 {
        static ROLES: std::sync::Once = std::sync::Once::new();
        ROLES.call_once(|| {
            let slots: Vec<String> = found.iter().map(|(at, _)| format!("{at:#x}")).collect();
            tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-CAMERA-ROLES", ?slots, "frame generation: the camera's views are found in the title's window and move, but no slot holds what another held a frame before, so the last frame's view is not known to DLSS-G (identity clip-to-previous-clip)");
        });
    }
}

/// What [`sample_view`] met since the last periodic line of frame generation: upscales sampled, windows
/// that could not be read, upscales with no projection found, with the two views told apart, with the
/// views found but not told apart.
static CAMERA_STATS: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

/// The frames whose upscale was tagged and whose present has not come yet: the last few.
#[derive(Default)]
struct Tagged {
    frames: [Option<u32>; 8],
    next: usize,
    /// Frames whose constants were already sent, kept after their present took the tag: Streamline
    /// takes one set of constants a frame token (a second is eErrorDuplicatedConstants), and a second
    /// upscale of the same frame can be recorded after that frame's present has been looked at.
    sent: [Option<u32>; 16],
    next_sent: usize,
}

impl Tagged {
    fn insert(&mut self, frame: u32) {
        if !self.contains(frame) {
            self.frames[self.next] = Some(frame);
            self.next = (self.next + 1) % self.frames.len();
        }
    }

    fn contains(&self, frame: u32) -> bool {
        self.frames.contains(&Some(frame))
    }

    /// True for the first call with `frame`: its constants are to be sent now, and never again.
    fn first_constants(&mut self, frame: u32) -> bool {
        if self.sent.contains(&Some(frame)) {
            return false;
        }
        self.sent[self.next_sent] = Some(frame);
        self.next_sent = (self.next_sent + 1) % self.sent.len();
        true
    }

    /// Whether `frame` was tagged; its tag is used up (and older ones, whose present never came, are
    /// let go with the ring's turns).
    fn take(&mut self, frame: u32) -> bool {
        match self.frames.iter_mut().find(|f| **f == Some(frame)) {
            Some(slot) => {
                *slot = None;
                true
            }
            None => false,
        }
    }
}

static TAGGED: Mutex<Tagged> = Mutex::new(Tagged { frames: [None; 8], next: 0, sent: [None; 16], next_sent: 0 });

fn tagged() -> std::sync::MutexGuard<'static, Tagged> {
    TAGGED.lock().unwrap_or_else(|e| e.into_inner())
}

/// The last frame whose upscale was tagged (0: none yet).
static LAST_TAGGED: AtomicU32 = AtomicU32::new(0);

/// The render size of the last tagged upscale (width in the high half), for DLSS-G's options.
static RENDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether `frame` follows `last` (the last tagged frame, 0 for none) with nothing between.
fn connected(last: u32, frame: u32) -> bool {
    last != 0 && frame == last.wrapping_add(1)
}

/// Give the SDK the reset based on the last *accepted* tag, and publish that
/// history only if token, constants and tags all succeeded. `first_constants`
/// remains reserved by the caller even on failure: sending that frame's
/// constants a second time can be rejected as duplicated by Streamline.
fn record_accepted_tag(
    frame: u32,
    render: [u32; 2],
    last: &AtomicU32,
    ever: &std::sync::atomic::AtomicBool,
    size: &std::sync::atomic::AtomicU64,
    attempt: impl FnOnce(bool) -> Option<(bool, bool)>,
) -> bool {
    let reset = !connected(last.load(Ordering::Relaxed), frame);
    if !attempt(reset).is_some_and(|(constants, tags)| constants && tags) {
        return false;
    }
    last.store(frame, Ordering::Relaxed);
    size.store(u64::from(render[0]) << 32 | u64::from(render[1]), Ordering::Relaxed);
    ever.store(true, Ordering::Relaxed);
    true
}

/// The constants Streamline is given, in one info line: at the first frame and whenever a number
/// that is not the camera's jitter or the cut flag changes, so that one run shows what DLSS-G got.
fn say_constants(k: &abi::Constants) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    let m = |a: &abi::Float4x4| format!("[{:.4} {:.4} {:.4} {:.4}]", a[0][0], a[1][1], a[2][2], a[3][2]);
    let stable = format!(
        "view_to_clip(diag, z) {} clip_to_prev_clip {} mvec_scale {:?} near {} far {} fov {:.4} aspect {:.4} depth_inverted {} camera_motion_included {} mvec_3d {} mvec_jittered {} mvec_dilated {} ortho {}",
        m(&k.camera_view_to_clip),
        if k.clip_to_prev_clip[0][0] == 1.0 && k.clip_to_prev_clip[1][1] == 1.0 { "identity" } else { "set" },
        k.mvec_scale,
        k.camera_near,
        k.camera_far,
        k.camera_fov,
        k.camera_aspect_ratio,
        k.depth_inverted,
        k.camera_motion_included,
        k.motion_vectors_3d,
        k.motion_vectors_jittered,
        k.motion_vectors_dilated,
        k.orthographic_projection,
    );
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != stable {
        tracing::info!(target: "victory_gpu::frames", jitter = ?k.jitter_offset, reset = k.reset, "frame generation: constants sent to Streamline: {stable}");
        *last = stable;
    }
}

/// Presents the title has asked for so far: what an upscale recorded now is followed by (one more is
/// the present that shows its frame).
pub fn presents_so_far() -> u64 {
    crate::queue::presents_asked()
}

/// Set by the first upscale that reached [`tag_upscale`]: without one, generation cannot turn on.
static EVER_TAGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Presents without a tagged upscale to report: roughly ten seconds at the launcher's 30 a second.
const UNTAGGED_PRESENTS_TOLD_AT: u64 = 300;

/// The title's upscale of the frame whose present is number `at + 1` is being recorded into `list`:
/// its constants and its depth and motion vectors (host textures in the compute-readable state, which
/// is the one the tags say) go to Streamline for that frame. Streamline copies the textures in `list`
/// (they are tagged valid for now only), so what the title does with them next does not matter.
/// Does nothing unless frame generation was asked for and Streamline started. One tag a frame: a
/// second upscale in a frame is not tagged again.
pub fn tag_upscale(at: u64, camera: &Camera, list: &ID3D12GraphicsCommandList, depth: &ID3D12Resource, motion: &ID3D12Resource) {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    let Some(r) = ready() else { return };
    let frame = (at + 1) as u32;
    // One set of constants and tags a frame, whatever became of its present: see `Tagged::sent`.
    if !tagged().first_constants(frame) {
        return;
    }
    // The guide's `reset`: the previous frame has no connection to this one. Besides the title's own
    // cut, that is the first tagged frame after presents that had no upscale (a menu, a video, a
    // load): DLSS-G's last pair of inputs is from before them.
    let accepted = record_accepted_tag(frame, camera.render, &LAST_TAGGED, &EVER_TAGGED, &RENDER, |cut| {
        let camera = &Camera { reset: camera.reset || cut, ..*camera };
        let constants = constants(camera);
        let mut depth_res = abi::Resource::texture(depth.as_raw(), NON_PIXEL_SHADER_RESOURCE);
        let mut motion_res = abi::Resource::texture(motion.as_raw(), NON_PIXEL_SHADER_RESOURCE);
        let extent = abi::Extent { top: 0, left: 0, width: camera.render[0], height: camera.render[1] };
        let tags = [
            abi::ResourceTag::new(&raw mut depth_res, abi::BUFFER_DEPTH, abi::ONLY_VALID_NOW, extent),
            abi::ResourceTag::new(&raw mut motion_res, abi::BUFFER_MOTION_VECTORS, abi::ONLY_VALID_NOW, extent),
        ];
        // The token is made and used here and nowhere else (one at a time, see `streamline::runtime::TOKENS`).
        let Ok(token) = r.sl.new_frame_token(frame) else { return None };
        let set = r.sl.set_constants(&constants, token.as_ptr());
        // SAFETY: two live textures in their declared states, and the recording list is open.
        let tag = unsafe { r.sl.set_tags(token.as_ptr(), &tags, list.as_raw()) };
        drop(token);
        if set.is_ok() && tag.is_ok() {
            say_constants(&constants);
        }
        if !set.is_ok() || !tag.is_ok() {
            static TOLD: AtomicU32 = AtomicU32::new(0);
            if TOLD.fetch_add(1, Ordering::Relaxed) < 5 {
                tracing::warn!(constants = %set, tags = %tag, frame, id = "E-GPU-FG-FRAME-GENERATION-STREAMLINE-REFUSED", "frame generation: Streamline refused the frame's constants or tags");
            }
        }
        Some((set.is_ok(), tag.is_ok()))
    });
    if accepted {
        tagged().insert(frame);
    }
}

/// In the list that composes the display: the two planes it read (scene without the interface, and
/// the interface with its alpha, both of `size` and in the pixel-shader-readable state) go to
/// Streamline for `frame`, so that the interface is not interpolated with the scene. Only for a
/// frame whose upscale was tagged; a plane of another size is left out (Streamline wants the size of
/// the back buffer).
pub(crate) fn tag_planes(frame: u64, list: &ID3D12GraphicsCommandList, size: [u32; 2], scene: &ID3D12Resource, interface: &ID3D12Resource) {
    const PIXEL_SHADER_RESOURCE: u32 = 0x80;
    let Some(r) = ready() else { return };
    let frame = frame as u32;
    if !tagged().contains(frame) {
        return;
    }
    let same = |t: &ID3D12Resource| {
        // SAFETY: a plain query of a live texture.
        let d = unsafe { t.GetDesc() };
        d.Width == u64::from(size[0]) && d.Height == size[1]
    };
    if !same(scene) || !same(interface) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            // SAFETY: plain queries of live textures.
            let (a, b) = unsafe { (scene.GetDesc(), interface.GetDesc()) };
            tracing::warn!(
                ?size,
                scene = ?(a.Width, a.Height),
                interface = ?(b.Width, b.Height),
                id = "E-GPU-FG-FRAME-GENERATION-PLANES-SIZE",
                "frame generation: the planes are not the size of the back buffer; the interface is interpolated with the scene"
            );
        });
        return;
    }
    let token = match r.sl.new_frame_token(frame) {
        Ok(t) => t,
        Err(_) => return,
    };
    let mut scene_res = abi::Resource::texture(scene.as_raw(), PIXEL_SHADER_RESOURCE);
    let mut ui_res = abi::Resource::texture(interface.as_raw(), PIXEL_SHADER_RESOURCE);
    let extent = abi::Extent { top: 0, left: 0, width: size[0], height: size[1] };
    let tags = [
        abi::ResourceTag::new(&raw mut scene_res, abi::BUFFER_HUDLESS_COLOR, abi::ONLY_VALID_NOW, extent),
        abi::ResourceTag::new(&raw mut ui_res, abi::BUFFER_UI_COLOR_AND_ALPHA, abi::ONLY_VALID_NOW, extent),
    ];
    // SAFETY: two live textures in the state said, and the open list that reads them.
    let tag = unsafe { r.sl.set_tags(token.as_ptr(), &tags, list.as_raw()) };
    drop(token);
    if !tag.is_ok() {
        static TOLD: AtomicU32 = AtomicU32::new(0);
        if TOLD.fetch_add(1, Ordering::Relaxed) < 5 {
            tracing::warn!(tags = %tag, frame, id = "E-GPU-FG-FRAME-GENERATION-STREAMLINE-REFUSED-2", "frame generation: Streamline refused the planes' tags");
        }
    }
}

/// DLSS-G's mode for a present, from what is known: wanted and the frame tagged, and no resize
/// near. Returns whether it is on, and the presents left of the resize's pause.
fn plan(tagged: bool, cooldown: u32) -> (bool, u32) {
    (tagged && cooldown == 0, cooldown.saturating_sub(1))
}

/// A rejected mode change must be retried on the next present.
fn record_mode_if_accepted(
    on: &mut bool,
    told: &mut [u32; 2],
    told_render: &mut [u32; 2],
    code: i32,
    asked: bool,
    size: [u32; 2],
    render: [u32; 2],
) -> bool {
    if !crate::streamline::fg_call_done(code) {
        return false;
    }
    (*on, *told, *told_render) = (asked, size, render);
    true
}

/// The swap chain's buffers are about to be made again (another size or format): generation is off
/// for this present and the next two, as the DLSS-G guide asks for any change of the window.
pub(crate) fn resizing() -> bool {
    let Some(r) = ready() else { return true };
    let mut c = r.control.lock().unwrap_or_else(|e| e.into_inner());
    c.cooldown = 3;
    if c.on {
        let mut o = abi::DlssgOptions::new(abi::DLSSG_OFF);
        o.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        let mut result = abi::SlResult::OK;
        if !crate::streamline::disable_for_resize(&mut c.on, || {
            result = r.sl.dlssg_set_options(&o);
            result.0
        }) {
            tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-RESIZE-OFF-REFUSED", %result, "frame generation: Streamline refused OFF before swap chain resize; resize cancelled");
            return false;
        }
        tracing::info!(target: "victory_gpu::frames", %result, "frame generation: off for a resize of the swap chain");
    }
    true
}

/// Right before the proxy's `Present` of frame `frame` (a swap chain of `size`, `buffers` buffers):
/// DLSS-G on or off for it, and the frame's markers.
pub(crate) fn present_start(frame: u64, size: [u32; 2], buffers: u32) {
    let Some(r) = ready() else { return };
    let frame = frame as u32;
    let mut c = r.control.lock().unwrap_or_else(|e| e.into_inner());
    let tagged = tagged().take(frame);
    let (on, cooldown) = plan(tagged, c.cooldown);
    c.cooldown = cooldown;
    c.presents += 1;
    c.missed += u64::from(!tagged);
    if c.presents == UNTAGGED_PRESENTS_TOLD_AT && !EVER_TAGGED.load(Ordering::Relaxed) {
        // A menu or a load tags nothing, so this is said only if the world never did either.
        // Once: every later window of a menu or a load would say the same.
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-PRESENTS-UPSCALE", "frame generation: {} presents and no upscale of the title reached it (no depth or motion vectors): generation stays off; DLSS must serve the title's FidelityFX (VICTORY_DLSS=ngx, and DLSS there, see the log's first lines)", c.presents));
    }
    if c.generated == 0 {
        // The most this card generates for a rendered frame, as DLSS-G says (more on Ada once
        // `crate::mfg` unlocked it).
        if frames_asked() > 1 {
            crate::mfg::ask_more();
        }
        c.generated = match r.sl.dlssg_state() {
            Ok(s) if s.num_frames_to_generate_max > 0 => {
                let most = crate::mfg::highest(s.num_frames_to_generate_max);
                crate::mfg::report(most);
                tracing::info!(target: "victory_gpu::frames", max = most - 1, asked = frames_asked(), "frame generation: frames DLSS-G generates for each rendered frame, at most");
                frames_asked().min(most - 1)
            }
            _ => 1,
        };
    }
    // Depth and motion vectors are rendered smaller than the back buffer; DLSS-G is told their size
    // (the guide's "expected width of the input render targets") besides the extents of the tags.
    let render = RENDER.load(Ordering::Relaxed);
    let render = [(render >> 32) as u32, render as u32];
    if on != c.on || (on && (c.told != size || c.told_render != render)) {
        let mut o = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        o.mvec_depth_width = render[0];
        o.mvec_depth_height = render[1];
        o.num_frames_to_generate = c.generated;
        o.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        o.num_back_buffers = buffers;
        o.color_width = size[0];
        o.color_height = size[1];
        o.enable_user_interface_recomposition = abi::TRUE;
        let result = r.sl.dlssg_set_options(&o);
        if !result.is_ok() || c.presents < 4 || frame.is_multiple_of(600) {
            tracing::info!(target: "victory_gpu::frames", %result, on, frame, "frame generation: mode set");
        }
        let control = &mut *c;
        if !record_mode_if_accepted(&mut control.on, &mut control.told, &mut control.told_render, result.0, on, size, render) {
            tracing::warn!(id = "E-GPU-FG-FRAME-GENERATION-MODE-REFUSED", frame, %result, "frame generation: Streamline refused the mode; will retry on the next present");
        }
    }
    if let Ok(token) = r.sl.new_frame_token(frame) {
        if c.started != Some(frame) {
            start_markers(&r.sl, token.as_ptr());
            c.started = Some(frame);
        }
        let _ = r.sl.pcl_marker(abi::RENDER_SUBMIT_END, token.as_ptr());
        let _ = r.sl.pcl_marker(abi::PRESENT_START, token.as_ptr());
    }
}

/// The markers of the start of a frame: the title's simulation and recording are one stretch of work
/// to us, so the whole of it is "render submit".
fn start_markers(sl: &Sl, token: *mut abi::FrameToken) {
    let _ = sl.pcl_marker(abi::SIMULATION_START, token);
    let _ = sl.pcl_marker(abi::SIMULATION_END, token);
    let _ = sl.pcl_marker(abi::RENDER_SUBMIT_START, token);
}

/// Right after the proxy's `Present`: the frame's end marker, what DLSS-G says of itself, and then
/// Reflex's sleep for the next frame, whose first markers follow it.
pub(crate) fn present_end(frame: u64) {
    let Some(r) = ready() else { return };
    let frame = frame as u32;
    let mut c = r.control.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(token) = r.sl.new_frame_token(frame) {
        let _ = r.sl.pcl_marker(abi::PRESENT_END, token.as_ptr());
    }
    if c.on {
        match r.sl.dlssg_state() {
            Ok(s) => {
                c.on_presents += 1;
                c.shown += u64::from(s.num_frames_actually_presented.max(1));
                if s.status != 0 && s.status != c.said {
                    c.said = s.status;
                    tracing::warn!(status = format_args!("{:#x}", s.status), frame, id = "E-GPU-FG-FRAME-GENERATION-DLSS-G", "frame generation: DLSS-G reports a problem (bits: 1 resolution too low, 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 no GetCurrentBackBufferIndex)");
                }
            }
            Err(result) => tracing::debug!(%result, "frame generation: no state"),
        }
    }
    if c.since.elapsed().as_secs() >= 5 {
        let secs = c.since.elapsed().as_secs_f64();
        let rendered = c.presents as f64 / secs;
        // Frames shown: those of the presents with generation on, as DLSS-G counted them, and one for each of the others.
        let shown = (c.shown + c.presents - c.on_presents) as f64 / secs;
        SHOWN_X100.store((shown * 100.0) as u32, Ordering::Relaxed);
        tracing::info!(
            target: "victory_gpu::frames",
            "frame generation: {shown:.1} frames shown a second for {rendered:.1} rendered ({:.2} per rendered frame); generation on for {} of {} presents, {} presents without the frame's upscale tagged; DLSS-G generates {} for each; camera of the title read in {} upscales: {} with this frame's and the last frame's view told apart, {} with views found and not told apart, {} with no projection found, {} unreadable",
            shown / rendered.max(0.001),
            c.on_presents,
            c.presents,
            c.missed,
            c.generated,
            CAMERA_STATS[0].swap(0, Ordering::Relaxed),
            CAMERA_STATS[3].swap(0, Ordering::Relaxed),
            CAMERA_STATS[4].swap(0, Ordering::Relaxed),
            CAMERA_STATS[2].swap(0, Ordering::Relaxed),
            CAMERA_STATS[1].swap(0, Ordering::Relaxed)
        );
        (c.presents, c.on_presents, c.shown, c.missed, c.since) = (0, 0, 0, 0, Instant::now());
    }
    let next = frame.wrapping_add(1);
    // The sleep blocks: its token is let go first, so that the title's threads are not kept from theirs.
    if let Ok(token) = r.sl.new_frame_token(next) {
        let _ = r.sl.reflex_sleep(token.let_go());
    }
    if let Ok(token) = r.sl.new_frame_token(next) {
        start_markers(&r.sl, token.as_ptr());
        c.started = Some(next);
    }
}

/// Frames shown a second (times 100), as last logged; 0 without generation.
static SHOWN_X100: AtomicU32 = AtomicU32::new(0);

/// The frames shown a second with generation on, as last logged; `None` without.
pub(crate) fn shown_rate() -> Option<f64> {
    Some(SHOWN_X100.load(Ordering::Relaxed)).filter(|&n| n > 0).map(|n| f64::from(n) / 100.0)
}

/// For the window's caption: the rate of frames shown, with generation on.
pub(crate) fn caption() -> String {
    match SHOWN_X100.load(Ordering::Relaxed) {
        0 => String::new(),
        x => format!(" | frame generation {:.0} fps shown", x as f32 / 100.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera() -> Camera {
        Camera {
            render: [960, 540],
            jitter: [0.25, -0.125],
            motion_scale: [1.0, 1.0],
            near: 10000.0,
            far: 0.15,
            fov: 0.582_913_6,
            depth_inverted: true,
            depth_infinite: false,
            jittered: true,
            reset: false,
            view: None,
        }
    }

    fn mul(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
        let mut m = [[0.0; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                m[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        m
    }

    /// A view point (x, y, z, 1) as a row, through the matrix: depth after the division by w.
    fn depth_of(m: &[[f32; 4]; 4], z: f32) -> f32 {
        let clip: Vec<f32> = (0..4).map(|j| z * m[2][j] + m[3][j]).collect();
        clip[2] / clip[3]
    }

    #[test]
    fn the_projection_is_the_cameras_own_and_inverts() {
        for (inverted, infinite) in [(false, false), (true, false), (false, true), (true, true)] {
            let (p, q) = projection(0.5829, 16.0 / 9.0, 0.15, 10000.0, inverted, infinite);
            let one = mul(&p, &q);
            for i in 0..4 {
                for j in 0..4 {
                    let want = f32::from(i == j);
                    assert!((one[i][j] - want).abs() < 1e-3, "{inverted} {infinite} {i}{j}: {one:?}");
                }
            }
        }
        // The title's 33 degrees field of view: ys is 1 / tan(half of it).
        let (p, _) = projection(0.582_913_6, 16.0 / 9.0, 0.15, 10000.0, true, false);
        assert!((p[1][1] - 1.0 / (0.582_913_6f32 / 2.0).tan()).abs() < 1e-4);
        assert!((p[0][0] - p[1][1] * 9.0 / 16.0).abs() < 1e-4);
    }

    #[test]
    fn depth_runs_the_way_the_title_makes_it() {
        // Inverted: 1 at the near plane, 0 at the far one (the title's depth, flags 0x29).
        let (p, _) = projection(0.58, 1.78, 0.15, 10000.0, true, false);
        assert!((depth_of(&p, 0.15) - 1.0).abs() < 1e-4);
        assert!(depth_of(&p, 10000.0).abs() < 1e-4);
        let (p, _) = projection(0.58, 1.78, 0.15, 10000.0, false, false);
        assert!(depth_of(&p, 0.15).abs() < 1e-4);
        assert!((depth_of(&p, 10000.0) - 1.0).abs() < 1e-4);
        // Infinite far plane, inverted: n / z.
        let (p, _) = projection(0.58, 1.78, 0.15, f32::MAX, true, true);
        assert!((depth_of(&p, 1.5) - 0.1).abs() < 1e-4);
    }

    #[test]
    fn constants_come_from_the_dispatch() {
        let k = constants(&camera());
        // The planes are near and far whichever the upscaler named first.
        assert_eq!((k.camera_near, k.camera_far), (0.15, 10000.0));
        assert_eq!(k.camera_fov, 0.582_913_6);
        assert!((k.camera_aspect_ratio - 16.0 / 9.0).abs() < 1e-5);
        assert_eq!(k.depth_inverted, abi::TRUE);
        assert_eq!(k.camera_motion_included, abi::TRUE);
        assert_eq!(k.motion_vectors_3d, abi::FALSE);
        assert_eq!(k.reset, abi::FALSE);
        assert_eq!(k.motion_vectors_jittered, abi::TRUE);
        assert_eq!(k.jitter_offset, [0.25, -0.125]);
        // Motion vectors in render pixels: one render width is 1 in Streamline's units.
        assert_eq!(k.mvec_scale, [1.0 / 960.0, 1.0 / 540.0]);
        let mut cut = camera();
        cut.reset = true;
        cut.depth_inverted = false;
        cut.motion_scale = [-960.0, 540.0];
        let k = constants(&cut);
        assert_eq!((k.reset, k.depth_inverted), (abi::TRUE, abi::FALSE));
        assert_eq!(k.mvec_scale, [-1.0, 1.0]);
        // The projection in the constants is the one of the camera's field of view.
        let (p, q) = projection(0.582_913_6, 16.0 / 9.0, 0.15, 10000.0, false, false);
        assert_eq!((k.camera_view_to_clip, k.clip_to_camera_view), (p, q));
    }

    #[test]
    fn numbers_that_would_poison_the_generator_are_made_safe() {
        let mut bad = camera();
        bad.fov = 0.0;
        bad.jitter = [f32::NAN, f32::INFINITY];
        bad.motion_scale = [0.0, f32::NAN];
        bad.near = 0.0;
        bad.far = f32::INFINITY;
        let k = constants(&bad);
        assert_eq!(k.camera_fov, DEFAULT_FOV);
        assert_eq!(k.jitter_offset, [0.0, 0.0]);
        assert_eq!(k.mvec_scale, [1.0 / 960.0, 1.0 / 540.0]);
        assert!(k.camera_near > 0.0 && k.camera_far.is_finite());
        assert!(k.camera_view_to_clip.iter().flatten().all(|v| v.is_finite()));
        assert!(k.clip_to_camera_view.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn a_frame_after_a_gap_is_a_cut() {
        assert!(!connected(0, 1), "the first tagged frame has no past");
        assert!(connected(7, 8));
        assert!(!connected(7, 9), "presents with no upscale between: a menu, a video or a load");
        assert!(!connected(7, 7));
        assert!(connected(u32::MAX, 0));
    }

    #[test]
    fn a_frames_tag_is_used_once_and_old_ones_fall_out() {
        let mut t = Tagged::default();
        t.insert(5);
        t.insert(5);
        assert!(t.contains(5));
        assert!(t.take(5));
        assert!(!t.take(5), "a tag shows one present");
        assert!(!t.take(6), "a frame that was not tagged is not on");
        // Frames whose present never came are let go by the ring's turns.
        for f in 10..30 {
            t.insert(f);
        }
        assert!(!t.contains(10) && t.contains(29));
    }

    #[test]
    fn a_frames_constants_are_sent_once_even_after_its_present() {
        let mut t = Tagged::default();
        assert!(t.first_constants(7));
        t.insert(7);
        assert!(t.take(7));
        assert!(!t.first_constants(7), "a second upscale of the frame is eErrorDuplicatedConstants");
        assert!(t.first_constants(8));
    }

    #[test]
    fn only_fully_accepted_sdk_tags_advance_camera_history() {
        use std::sync::atomic::{AtomicBool, AtomicU64};

        // These are the production history inputs, kept local so tests do not
        // share the live process' FG atomics or depend on test ordering.
        for rejected in [None, Some((false, true)), Some((true, false))] {
            let (last, ever, render) = (AtomicU32::new(7), AtomicBool::new(true), AtomicU64::new(123));
            let mut sent = Tagged::default();
            assert!(sent.first_constants(8));
            let mut first_reset = None;
            assert!(!record_accepted_tag(8, [960, 540], &last, &ever, &render, |reset| {
                first_reset = Some(reset);
                rejected
            }));
            assert_eq!(first_reset, Some(false), "8 follows the last accepted tag 7");
            assert_eq!(last.load(Ordering::Relaxed), 7);
            assert!(ever.load(Ordering::Relaxed));
            assert_eq!(render.load(Ordering::Relaxed), 123);
            assert!(!sent.first_constants(8), "a failed or partially accepted frame stays reserved");

            assert!(sent.first_constants(9));
            let mut next_reset = None;
            assert!(record_accepted_tag(9, [1280, 720], &last, &ever, &render, |reset| {
                next_reset = Some(reset);
                Some((true, true))
            }));
            assert_eq!(next_reset, Some(true), "the rejected frame must cause a camera cut");
            assert_eq!(last.load(Ordering::Relaxed), 9);
            assert_eq!(render.load(Ordering::Relaxed), (1280u64 << 32) | 720);
        }
    }

    #[test]
    fn first_success_publishes_all_history_after_sdk_confirmation() {
        use std::sync::atomic::{AtomicBool, AtomicU64};

        let (last, ever, render) = (AtomicU32::new(0), AtomicBool::new(false), AtomicU64::new(0));
        assert!(!record_accepted_tag(1, [960, 540], &last, &ever, &render, |_| Some((true, false))));
        assert_eq!(last.load(Ordering::Relaxed), 0);
        assert!(!ever.load(Ordering::Relaxed));
        assert_eq!(render.load(Ordering::Relaxed), 0);

        let mut first_reset = None;
        assert!(record_accepted_tag(2, [1920, 1080], &last, &ever, &render, |reset| {
            first_reset = Some(reset);
            Some((true, true))
        }));
        assert_eq!(first_reset, Some(true));
        assert_eq!(last.load(Ordering::Relaxed), 2);
        assert!(ever.load(Ordering::Relaxed));
        assert_eq!(render.load(Ordering::Relaxed), (1920u64 << 32) | 1080);
    }

    #[test]
    fn generation_is_on_for_a_tagged_frame_and_pauses_after_a_resize() {
        assert_eq!(plan(true, 0), (true, 0));
        assert_eq!(plan(false, 0), (false, 0), "a menu, a video or a load: nothing to interpolate");
        assert_eq!(plan(true, 3), (false, 2));
        assert_eq!(plan(true, 1), (false, 0));
        assert_eq!(plan(true, 0), (true, 0));
    }

    #[test]
    fn a_refused_mode_retains_last_accepted_dimensions_for_retry() {
        let (mut on, mut told, mut render) = (true, [1920, 1080], [960, 540]);
        assert!(!record_mode_if_accepted(&mut on, &mut told, &mut render, 5, false, [2560, 1440], [1280, 720]));
        assert_eq!((on, told, render), (true, [1920, 1080], [960, 540]));
        assert!(record_mode_if_accepted(&mut on, &mut told, &mut render, 39, false, [2560, 1440], [1280, 720]));
        assert_eq!((on, told, render), (false, [2560, 1440], [1280, 720]));
    }

    #[test]
    fn legacy_framegen_resize_obeys_the_actual_off_decision() {
        let mut on = true;
        assert!(!crate::streamline::disable_for_resize(&mut on, || 5));
        assert!(on);
        assert!(crate::streamline::disable_for_resize(&mut on, || 0));
        assert!(!on);
        assert!(crate::streamline::disable_for_resize(&mut on, || panic!("already off")));
    }

    #[test]
    fn the_switches_that_starve_frame_generation_are_named() {
        assert_eq!(setup_problem(Some("ngx"), None), None);
        assert_eq!(setup_problem(Some("ngx"), Some("0")), None);
        assert!(setup_problem(Some("1"), None).unwrap().contains("VICTORY_DLSS"));
        assert!(setup_problem(None, None).unwrap().contains("VICTORY_DLSS"));
        assert!(setup_problem(Some("ngx"), Some("1")).unwrap().contains("VICTORY_FRAMEGEN"));
    }

    #[test]
    fn the_switch_is_off_unless_set() {
        // (Another test may set it for the whole process: only the default is checked.)
        if std::env::var_os("VICTORY_FRAME_GEN").is_none() {
            assert!(!wanted());
            #[cfg(dlss)]
            assert!(ngx_folder().is_none());
        }
    }
}
