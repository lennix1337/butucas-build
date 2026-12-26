//! NVIDIA DLSS Super Resolution on the host device, through the NGX API of
//! NVIDIA's DLSS SDK (`nvsdk_ngx_d.lib`, linked by `build.rs` only when the
//! user fetched the SDK; `scripts/dlss/fetch.sh`).
//!
//! What it is for: the title upscales its frame with AMD FidelityFX
//! (`victory_hle::modules::fidelityfx_ngx`), whose dispatch names exactly what
//! DLSS takes: colour, depth and motion vectors at the render size, an
//! exposure value, the output at the display size, the camera's jitter and
//! the scale of the motion vectors. That module serves the title's calls
//! with this one instead (`VICTORY_DLSS=1`).
//!
//! The SDK's `NVSDK_NGX_D3D12_Init_with_ProjectID` finds the driver's NGX
//! core; the feature itself is `nvngx_dlss.dll`, looked for beside our
//! executable and in `VICTORY_DLSS_DIR` (by default the SDK's own folder,
//! named at build time). `VICTORY_DLSS_PRESET=<letter>` asks for a render
//! preset (`E`, `J`, `K`, `L`, `M`; unset: the driver's default for the mode),
//! and `VICTORY_DLSS_CNN=1` switches an unset preset to CNN Preset E (`5`) with
//! in-run A/B support (`VICTORY_AB=...,VICTORY_DLSS_CNN`).
//!
//! The NGX calls are C functions (`NVSDK_CONV` is `__cdecl`). Parameter
//! names and values are the SDK's (`nvsdk_ngx_defs.h`,
//! `nvsdk_ngx_helpers_d3d.h`); they are copied here as plain strings, as
//! the SDK's own helpers set them.

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
#[cfg(not(dlss))]
use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;

/// How a feature is made: the largest render size, the output size and the
/// flags of [`Flags`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Create {
    pub render: [u32; 2],
    pub output: [u32; 2],
    pub flags: Flags,
}

/// What the inputs are like, as DLSS asks at creation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// Colour in linear HDR values (not tone mapped).
    pub hdr: bool,
    /// Motion vectors at the render size (not the output's).
    pub low_res_motion: bool,
    /// Motion vectors include the camera's jitter.
    pub jittered_motion: bool,
    /// Depth is 1 near and 0 far.
    pub inverted_depth: bool,
    /// DLSS works the exposure out itself (no exposure texture).
    pub auto_exposure: bool,
}

/// One upscaling: host textures in the states DLSS needs (inputs readable by
/// compute shaders, the output in unordered access), and its values.
pub struct Inputs<'a> {
    pub color: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub motion: &'a ID3D12Resource,
    /// A 1x1 texture with the exposure, unless [`Flags::auto_exposure`].
    pub exposure: Option<&'a ID3D12Resource>,
    pub output: &'a ID3D12Resource,
    /// The camera's jitter in render pixels, as the title gives it to FSR.
    pub jitter: [f32; 2],
    /// What turns the motion vectors into render pixels.
    pub motion_scale: [f32; 2],
    /// The part of the inputs rendered this frame (dynamic resolution).
    pub render: [u32; 2],
    /// The history is not to be used (a cut).
    pub reset: bool,
    /// Title dispatch and present counters sampled before host recording.
    pub dispatch: u64,
    pub presents: u64,
    pub pre_exposure: f32,
    pub frame_ms: f32,
}

#[cfg(dlss)]
pub use sdk::{Feature, available};
#[cfg(dlss)]
pub use sdk::latewarp;

/// Explicit native Frame Warp runtime admission. Call during application
/// startup, before Streamline initialization or title-side SR discovery.
/// This does not enable a present path or change frame-generation settings.
pub fn latewarp_startup_from_env() -> Result<bool, String> {
    #[cfg(dlss)]
    {
        sdk::latewarp::startup_from_env()
    }
    #[cfg(not(dlss))]
    {
        if std::env::var_os("VICTORY_FRAME_WARP_RUNTIME_DIR").is_some() {
            Err("native Frame Warp needs a build with the NGX SDK".into())
        } else {
            Ok(false)
        }
    }
}

/// Whether this executable was built with the native NGX SDK, without starting the GPU.
pub const fn built_in() -> bool {
    cfg!(dlss)
}

/// Without the SDK: never available.
#[cfg(not(dlss))]
pub fn available() -> Result<(), String> {
    Err("this build has no DLSS (fetch the SDK with scripts/dlss/fetch.sh and build again)".into())
}

/// Without the SDK there is no feature to make.
#[cfg(not(dlss))]
pub struct Feature;

#[cfg(not(dlss))]
impl Feature {
    pub fn new(_: &ID3D12GraphicsCommandList, _: Create) -> Result<Feature, String> {
        available().map(|()| Feature)
    }
    pub fn create(&self) -> Create {
        Create { render: [0; 2], output: [0; 2], flags: Flags::default() }
    }
    pub fn evaluate(&self, _: &ID3D12GraphicsCommandList, _: &Inputs) -> Result<(), String> {
        available()
    }
}

/// DLSS's quality mode for an upscale from `render` to `output` wide: the
/// mode whose ratio is nearest above (DLAA for none).
pub fn quality(render: [u32; 2], output: [u32; 2]) -> i32 {
    // NVSDK_NGX_PerfQuality_Value: MaxPerf, Balanced, MaxQuality,
    // UltraPerformance, UltraQuality, DLAA.
    let ratio = output[0] as f32 / render[0].max(1) as f32;
    match ratio {
        r if r <= 1.01 => 5,
        r if r <= 1.55 => 2,
        r if r <= 1.75 => 1,
        r if r <= 2.05 => 0,
        _ => 3,
    }
}

/// What NGX is given of the title's per-frame values. The title's FSR
/// conventions are DLSS's (jitter in render pixels as applied to the camera,
/// motion vectors from this frame's pixel to the last one's, scaled into
/// render pixels), so they go through as they are; only what NGX would take
/// wrongly is made safe. A zero motion scale means "none given" (1), a
/// pre-exposure must be above 0 (1 otherwise), a jitter or frame time that
/// is not a finite number would poison the history (0), and the rendered
/// part of the inputs is at most the size the feature was made for.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(dlss), allow(dead_code))]
pub(crate) struct Resolved {
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub render: [u32; 2],
    pub pre_exposure: f32,
    pub frame_ms: f32,
}

#[cfg_attr(not(dlss), allow(dead_code))]
pub(crate) fn resolve(
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    render: [u32; 2],
    pre_exposure: f32,
    frame_ms: f32,
    max_render: [u32; 2],
) -> Resolved {
    let finite = |v: f32| if v.is_finite() { v } else { 0.0 };
    let scale = |v: f32| if v == 0.0 || !v.is_finite() { 1.0 } else { v };
    let size = |v: u32, max: u32| if v == 0 { max } else { v.min(max) };
    Resolved {
        jitter: jitter.map(finite),
        motion_scale: motion_scale.map(scale),
        render: [size(render[0], max_render[0]), size(render[1], max_render[1])],
        pre_exposure: if pre_exposure.is_finite() && pre_exposure > 0.0 { pre_exposure } else { 1.0 },
        frame_ms: finite(frame_ms).max(0.0),
    }
}

#[cfg_attr(not(dlss), allow(dead_code))]
pub(crate) const CNN_PRESET: u32 = 5;

/// Parses `VICTORY_DLSS_PRESET=<letter>` as NGX's preset number (`E` 5, `J` 10, `K` 11, ...).
/// Empty or `"default"` leaves the driver's default (`None`).
#[cfg(test)]
pub(crate) fn parse_preset(raw: &str) -> Option<u32> {
    checked_preset(raw).ok().flatten()
}

/// Preserve the local driver-default and CNN policy; reject values outside
/// NGX's known letter range before passing a hint to the SDK.
#[cfg(any(dlss, test))]
fn checked_preset(raw: &str) -> Result<Option<u32>, &str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return Ok(None);
    }
    match trimmed.as_bytes() {
        [letter] if (b'A'..=b'O').contains(&letter.to_ascii_uppercase()) =>
            Ok(Some(u32::from(letter.to_ascii_uppercase() - b'A') + 1)),
        _ => Err(trimmed),
    }
}

/// Which NGX feature instance ran on an evaluation when `VICTORY_DLSS_PRESET` is unset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(dlss), allow(dead_code))]
pub(crate) enum ActiveModel {
    Default,
    Cnn,
}

/// Tracks the previous evaluation and model: a missing evaluation or a model
/// switch invalidates the history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(dlss), allow(dead_code))]
pub(crate) struct ModelTracker {
    last: Option<ActiveModel>,
    last_evaluation: Option<(u64, u64, bool)>,
}

#[cfg_attr(not(dlss), allow(dead_code))]
impl ModelTracker {
    pub(crate) fn step(&mut self, next: ActiveModel, caller_reset: bool) -> bool {
        let switched = self.last.is_some_and(|prev| prev != next);
        self.last = Some(next);
        caller_reset || switched
    }

    fn reset_for(&mut self, model: ActiveModel, cut: bool, dispatch: u64, presents: u64) -> bool {
        // The motion vectors span only one frame. A present gap also catches
        // a frame for which the title never called the dispatch entry point.
        let lost = self.last_evaluation.map_or(dispatch != 0, |(last_dispatch, last_present, ok)| {
            !ok || dispatch != last_dispatch.wrapping_add(1) || presents.wrapping_sub(last_present) > 1
        });
        self.step(model, cut) || lost
    }

    fn evaluated(&mut self, dispatch: u64, presents: u64, success: bool) {
        self.last_evaluation = Some((dispatch, presents, success));
    }
}

/// Whether an NGX log line is only its first look for a core of its own beside
/// the executable: NGX tries `_nvngx.dll` and `nvngx.dll` in the folders it was
/// given and then in the driver's store, so error 126 (module not found) while
/// loading the core is the expected miss. In every run of 28/11 (logs lsum60b,
/// probes, rtcanteen, reccanteen) the two lines came first and "NGX started on
/// the host GPU, Super Resolution available" 2 to 30 s later. A start that does
/// fail returns an error of its own from `start`, so nothing is hidden by
/// logging these as debug.
#[cfg(any(dlss, test))]
fn is_local_core_miss(line: &str) -> bool {
    line.to_ascii_lowercase().contains("failed to load ngxcore: 126")
}

#[cfg(dlss)]
mod sdk {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
    use windows::core::Interface;

    use super::{ActiveModel, CNN_PRESET, Create, Inputs, ModelTracker, checked_preset, quality};

    pub mod latewarp;

    type Result32 = u32;
    const SUCCESS: Result32 = 1;
    /// `NVSDK_NGX_VERSION_API_MACRO`, the SDK version the headers are of.
    const VERSION_API: i32 = 0x15;
    const ENGINE_CUSTOM: i32 = 0;
    const FEATURE_SUPER_SAMPLING: i32 = 1;
    const LOGGING_ON: i32 = 1;
    /// A GUID-like name of ours, as the SDK asks of a project without an
    /// id from NVIDIA.
    const PROJECT: &CStr = c"6f1c2a4e-3d5b-4c7a-9e8f-1a2b3c4d5e6f";

    #[repr(C)]
    struct PathList {
        path: *const *const u16,
        length: u32,
    }

    type Log = extern "C" fn(*const c_char, i32, i32);

    #[repr(C)]
    struct Logging {
        callback: Option<Log>,
        minimum: i32,
        others_off: bool,
    }

    #[repr(C)]
    struct CommonInfo {
        paths: PathList,
        internal: *mut c_void,
        logging: Logging,
    }

    unsafe extern "C" {
        fn NVSDK_NGX_D3D12_Init_with_ProjectID(
            project: *const c_char,
            engine: i32,
            engine_version: *const c_char,
            data_path: *const u16,
            device: *mut c_void,
            info: *const CommonInfo,
            version: i32,
        ) -> Result32;
        fn NVSDK_NGX_D3D12_GetCapabilityParameters(out: *mut *mut c_void) -> Result32;
        fn NVSDK_NGX_D3D12_AllocateParameters(out: *mut *mut c_void) -> Result32;
        fn NVSDK_NGX_D3D12_DestroyParameters(parameters: *mut c_void) -> Result32;
        fn NVSDK_NGX_D3D12_CreateFeature(
            list: *mut c_void,
            feature: i32,
            parameters: *mut c_void,
            out: *mut *mut c_void,
        ) -> Result32;
        fn NVSDK_NGX_D3D12_EvaluateFeature_C(
            list: *mut c_void,
            feature: *const c_void,
            parameters: *const c_void,
            progress: *const c_void,
        ) -> Result32;
        fn NVSDK_NGX_D3D12_ReleaseFeature(feature: *mut c_void) -> Result32;
        fn NVSDK_NGX_Parameter_SetI(parameters: *mut c_void, name: *const c_char, value: i32);
        fn NVSDK_NGX_Parameter_SetUI(parameters: *mut c_void, name: *const c_char, value: u32);
        fn NVSDK_NGX_Parameter_SetF(parameters: *mut c_void, name: *const c_char, value: f32);
        fn NVSDK_NGX_Parameter_SetD3d12Resource(
            parameters: *mut c_void,
            name: *const c_char,
            value: *mut c_void,
        );
        fn NVSDK_NGX_Parameter_GetI(
            parameters: *mut c_void,
            name: *const c_char,
            value: *mut i32,
        ) -> Result32;
    }

    /// NGX's lines in our log: errors as warnings, the rest for debugging.
    extern "C" fn log(message: *const c_char, _level: i32, _feature: i32) {
        if message.is_null() {
            return;
        }
        // SAFETY: NGX passes a NUL-terminated line, valid for the call.
        let line = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        let line = line.trim_end();
        if line.to_ascii_lowercase().contains("error") && !super::is_local_core_miss(line) {
            tracing::warn!(id = "E-GPU-DLSS-NGX", "NGX: {line}");
        } else {
            tracing::debug!("NGX: {line}");
        }
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain([0]).collect()
    }

    /// NGX's feature search does not accept the extended-length local DOS
    /// path returned by Windows canonicalize. Change only its spelling at
    /// the SDK boundary; keep the canonical runtime path for file identity.
    fn ngx_directory(path: &std::ffi::OsStr) -> std::ffi::OsString {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use std::path::{Component, Path, Prefix};
        if matches!(Path::new(path).components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)))
            && Path::new(path).is_absolute()
        {
            let units: Vec<u16> = path.encode_wide().collect();
            // VerbatimDisk is exactly the \\?\X: prefix. Preserve the
            // remainder verbatim, including non-ASCII UTF-16 code units.
            if units.starts_with(&[92, 92, 63, 92]) {
                return std::ffi::OsString::from_wide(&units[4..]);
            }
        }
        path.to_owned()
    }

    #[cfg(test)]
    #[test]
    fn ngx_directory_only_normalizes_absolute_verbatim_local_dos_paths() {
        use std::ffi::OsStr;
        assert_eq!(ngx_directory(OsStr::new(r"\\?\D:\VIctory-data\ext\nvidia-framewarp\310.7.0")), OsStr::new(r"D:\VIctory-data\ext\nvidia-framewarp\310.7.0"));
        for unchanged in [r"D:\SDK\bin", r"\\?\UNC\server\share\bin", r"\\server\share\bin", r"\\?\Volume{abc}\bin", r"D:relative", r"relative\bin"] {
            assert_eq!(ngx_directory(OsStr::new(unchanged)), OsStr::new(unchanged));
        }
    }

    /// NGX is started on the host device and offers DLSS there; started once.
    pub fn available() -> Result<(), String> {
        static SR: OnceLock<Result<(), String>> = OnceLock::new();
        SR.get_or_init(|| {
            // An explicitly configured Frame Warp session needs its verified
            // runtime path in the *first* native NGX initialization. Never
            // implicitly initialize it on a title dispatch thread.
            latewarp::require_startup()?;
            crate::native_reflex::require_startup()?;
            start_ngx(None)?;
            sr_capabilities()
        }).clone()
    }

    struct Started {
        latewarp: Option<latewarp::Runtime>,
        data: std::path::PathBuf,
        directories: Vec<std::ffi::OsString>,
    }

    /// Both direct NGX features share the same device, project and first path list.
    /// An explicit latewarp directory must be admitted before that first call;
    /// NGX does not accept a second initialization to change its paths.
    fn start_ngx(latewarp: Option<latewarp::Runtime>) -> Result<&'static Started, String> {
        static STARTED: OnceLock<Result<Started, String>> = OnceLock::new();
        let requested = latewarp.as_ref().map(|runtime| runtime.path.clone());
        let started = STARTED.get_or_init(|| start(latewarp)).as_ref().map_err(Clone::clone)?;
        if requested.as_ref().is_some_and(|path| started.latewarp.as_ref().map(|runtime| &runtime.path) != Some(path)) {
            return Err("NGX already started without this latewarp directory; restart with the explicit path before SR".into());
        }
        Ok(started)
    }

    fn start(latewarp: Option<latewarp::Runtime>) -> Result<Started, String> {
        let host = crate::host::host().ok_or("there is no host GPU")?;
        // With frame generation on, NGX looks where Streamline's own start will (NGX keeps only the
        // folders its first start was given, `crate::fg`).
        let dir = std::env::var_os("VICTORY_DLSS_DIR")
            .or_else(|| crate::fg::ngx_folder().map(Into::into))
            .unwrap_or_else(|| env!("VICTORY_DLSS_DLL_DIR").into());
        let mut directories = vec![ngx_directory(&dir)];
        if let Some(path) = latewarp.as_ref().and_then(|runtime| runtime.path.parent()) {
            directories.push(ngx_directory(path.as_os_str()));
        }
        let wide_dirs: Vec<_> = directories.iter().map(|dir| wide(dir)).collect();
        let paths: Vec<_> = wide_dirs.iter().map(|dir| dir.as_ptr()).collect();
        let info = CommonInfo {
            paths: PathList { path: paths.as_ptr(), length: paths.len() as u32 },
            internal: std::ptr::null_mut(),
            logging: Logging { callback: Some(log), minimum: if latewarp.is_some() { 2 } else { LOGGING_ON }, others_off: false },
        };
        // NGX writes its own logs there.
        let base = std::env::temp_dir().join("victory-ngx");
        let data = if latewarp.is_some() {
            // Never accept a prior process's selected-snippet receipt.
            std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
            let path = base.join(format!("latewarp-{}-{stamp}", std::process::id()));
            std::fs::create_dir(&path).map_err(|e| e.to_string())?;
            path
        } else {
            let _ = std::fs::create_dir_all(&base);
            base
        };
        let data_wide = wide(data.as_os_str());
        // SAFETY: NUL-terminated strings and a live device; NGX copies the
        // paths it keeps.
        let code = unsafe {
            NVSDK_NGX_D3D12_Init_with_ProjectID(
                PROJECT.as_ptr(),
                ENGINE_CUSTOM,
                c"1.0".as_ptr(),
                data_wide.as_ptr(),
                host.device.as_raw(),
                &info,
                VERSION_API,
            )
        };
        if code != SUCCESS {
            return Err(format!("NGX did not start on the host GPU (code {code:#x})"));
        }
        Ok(Started { latewarp, data, directories })
    }

    fn sr_capabilities() -> Result<(), String> {
        let mut caps = std::ptr::null_mut();
        // SAFETY: NGX was started; it owns the parameters it hands out here.
        let code = unsafe { NVSDK_NGX_D3D12_GetCapabilityParameters(&mut caps) };
        if code != SUCCESS || caps.is_null() {
            return Err(format!("NGX has no capabilities to report (code {code:#x})"));
        }
        let get = |name: &CStr| {
            let mut value = 0;
            // SAFETY: NGX's own parameters and a NUL-terminated name.
            let code = unsafe { NVSDK_NGX_Parameter_GetI(caps, name.as_ptr(), &mut value) };
            (code == SUCCESS).then_some(value)
        };
        let available = get(c"SuperSampling.Available").unwrap_or(0);
        let driver = get(c"SuperSampling.NeedsUpdatedDriver").unwrap_or(0);
        let init = get(c"SuperSampling.FeatureInitResult").unwrap_or(0);
        // SAFETY: the capability parameters are given back, as the SDK asks.
        unsafe { NVSDK_NGX_D3D12_DestroyParameters(caps) };
        if available != 1 {
            return Err(format!(
                "DLSS is not available on the host GPU (needs a newer driver: {driver}, feature init result {init:#x})"
            ));
        }
        tracing::info!("DLSS: NGX started on the host GPU, Super Resolution available");
        Ok(())
    }

    /// `VICTORY_DLSS_CNN=1`: when `VICTORY_DLSS_PRESET` is unset, evaluate with
    /// CNN Preset E (`5`) instead of the driver default, A/B-toggleable in-run.
    fn cnn_asked() -> bool {
        crate::toggled_off!("VICTORY_DLSS_CNN")
    }

    /// One NGX feature instance: its handle and the parameters it is evaluated with.
    #[derive(Clone, Copy)]
    struct Instance {
        handle: usize,
        parameters: usize,
    }

    enum CnnState {
        Uninit,
        Ready(Instance),
        Refused,
    }

    struct State {
        default: Instance,
        cnn: CnnState,
        tracker: ModelTracker,
    }

    /// One DLSS feature: its primary NGX instance, an optional lazy CNN Preset E
    /// instance for `VICTORY_DLSS_CNN`, and model-switch tracking.
    pub struct Feature {
        state: Mutex<State>,
        create: Create,
        allow_cnn: bool,
    }

    /// A feature's NGX objects, given back when this is dropped.
    struct Released {
        handle: usize,
        parameters: usize,
    }

    impl Drop for Released {
        fn drop(&mut self) {
            // SAFETY: made by `create_instance`, given back once.
            unsafe {
                NVSDK_NGX_D3D12_ReleaseFeature(self.handle as *mut c_void);
                NVSDK_NGX_D3D12_DestroyParameters(self.parameters as *mut c_void);
            }
        }
    }

    impl Drop for Feature {
        /// Lists that evaluate the feature may not have run yet, or not been
        /// sent: its NGX objects go once every submission running or queued
        /// now has finished (`crate::host::retire`).
        fn drop(&mut self) {
            let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
            crate::host::retire(Released { handle: state.default.handle, parameters: state.default.parameters });
            if let CnnState::Ready(cnn) = std::mem::replace(&mut state.cnn, CnnState::Uninit) {
                crate::host::retire(Released { handle: cnn.handle, parameters: cnn.parameters });
            }
        }
    }

    fn create_instance(
        list: &ID3D12GraphicsCommandList,
        create: Create,
        preset: Option<u32>,
    ) -> Result<Instance, String> {
        let mut parameters = std::ptr::null_mut();
        // SAFETY: NGX was started.
        let code = unsafe { NVSDK_NGX_D3D12_AllocateParameters(&mut parameters) };
        if code != SUCCESS || parameters.is_null() {
            return Err(format!("NGX gave no parameters (code {code:#x})"));
        }
        let f = create.flags;
        let flags = i32::from(f.hdr)
            | i32::from(f.low_res_motion) << 1
            | i32::from(f.jittered_motion) << 2
            | i32::from(f.inverted_depth) << 3
            | i32::from(f.auto_exposure) << 6;
        let mode = quality(create.render, create.output);
        // SAFETY: parameters NGX gave and NUL-terminated names.
        unsafe {
            let ui = |n: &CStr, v| NVSDK_NGX_Parameter_SetUI(parameters, n.as_ptr(), v);
            let i = |n: &CStr, v| NVSDK_NGX_Parameter_SetI(parameters, n.as_ptr(), v);
            ui(c"CreationNodeMask", 1);
            ui(c"VisibilityNodeMask", 1);
            ui(c"Width", create.render[0]);
            ui(c"Height", create.render[1]);
            ui(c"OutWidth", create.output[0]);
            ui(c"OutHeight", create.output[1]);
            i(c"PerfQualityValue", mode);
            i(c"DLSS.Feature.Create.Flags", flags);
            i(c"DLSS.Enable.Output.Subrects", 0);
            if let Some(preset) = preset {
                for n in [
                    c"DLSS.Hint.Render.Preset.DLAA",
                    c"DLSS.Hint.Render.Preset.Quality",
                    c"DLSS.Hint.Render.Preset.Balanced",
                    c"DLSS.Hint.Render.Preset.Performance",
                    c"DLSS.Hint.Render.Preset.UltraPerformance",
                    c"DLSS.Hint.Render.Preset.UltraQuality",
                ] {
                    ui(n, preset);
                }
            }
        }
        let mut handle = std::ptr::null_mut();
        // SAFETY: an open list, parameters set above.
        let code = unsafe {
            NVSDK_NGX_D3D12_CreateFeature(list.as_raw(), FEATURE_SUPER_SAMPLING, parameters, &mut handle)
        };
        if code != SUCCESS || handle.is_null() {
            // SAFETY: given back, the feature was not made.
            unsafe { NVSDK_NGX_D3D12_DestroyParameters(parameters) };
            return Err(format!("DLSS was not made for {create:?} (code {code:#x})"));
        }
        tracing::info!(?create, mode, flags = format_args!("{flags:#x}"), ?preset, "DLSS: feature made");
        Ok(Instance { handle: handle as usize, parameters: parameters as usize })
    }

    impl Feature {
        /// Makes the feature, recording its first work into `list`.
        pub fn new(list: &ID3D12GraphicsCommandList, create: Create) -> Result<Feature, String> {
            available()?;
            let explicit = preset();
            let default = create_instance(list, create, explicit)?;
            Ok(Feature {
                state: Mutex::new(State { default, cnn: CnnState::Uninit, tracker: ModelTracker::default() }),
                create,
                allow_cnn: explicit.is_none(),
            })
        }

        pub fn create(&self) -> Create {
            self.create
        }

        /// Records one upscaling into `list`.
        pub fn evaluate(&self, list: &ID3D12GraphicsCommandList, inputs: &Inputs) -> Result<(), String> {
            let v = super::resolve(
                inputs.jitter,
                inputs.motion_scale,
                inputs.render,
                inputs.pre_exposure,
                inputs.frame_ms,
                self.create.render,
            );
            let want_cnn = self.allow_cnn && cnn_asked();
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if want_cnn && matches!(state.cnn, CnnState::Uninit) {
                match create_instance(list, self.create, Some(CNN_PRESET)) {
                    Ok(instance) => state.cnn = CnnState::Ready(instance),
                    Err(why) => {
                        tracing::warn!(
                            id = "E-GPU-DLSS-CNN-REFUSED",
                            "DLSS: CNN preset E refused ({why}); falling back to default"
                        );
                        state.cnn = CnnState::Refused;
                    }
                }
            }
            let (model, instance) = match (want_cnn, &state.cnn) {
                (true, CnnState::Ready(cnn)) => (ActiveModel::Cnn, *cnn),
                _ => (ActiveModel::Default, state.default),
            };
            let before = state.tracker.last_evaluation;
            let reset = state.tracker.reset_for(model, inputs.reset, inputs.dispatch, inputs.presents);
            // A history we throw away and the title did not ask to: a dispatch or a present that did
            // not follow the last, a failed evaluation, another model. No log said so, so whether it
            // happens in steady play was not known.
            if reset && !inputs.reset && before.is_some() {
                static OURS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let n = OURS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!(
                        n,
                        last = ?before,
                        dispatch = inputs.dispatch,
                        presents = inputs.presents,
                        ?model,
                        "DLSS: history reset by the layer, not by the title (said at 1, 2, 4, 8 ...; last is dispatch, present, success)"
                    );
                }
            }
            let parameters = instance.parameters as *mut c_void;
            // SAFETY: the chosen instance's handle and parameters are owned by `state`
            // under this lock, live textures are held by `list`, and names are NUL-terminated.
            let code = unsafe {
                let res = |n: &CStr, r: Option<&ID3D12Resource>| {
                    NVSDK_NGX_Parameter_SetD3d12Resource(
                        parameters,
                        n.as_ptr(),
                        r.map_or(std::ptr::null_mut(), |r| r.as_raw()),
                    )
                };
                let f = |n: &CStr, v| NVSDK_NGX_Parameter_SetF(parameters, n.as_ptr(), v);
                let ui = |n: &CStr, v| NVSDK_NGX_Parameter_SetUI(parameters, n.as_ptr(), v);
                res(c"Color", Some(inputs.color));
                res(c"Output", Some(inputs.output));
                res(c"Depth", Some(inputs.depth));
                res(c"MotionVectors", Some(inputs.motion));
                res(c"ExposureTexture", inputs.exposure);
                f(c"Jitter.Offset.X", v.jitter[0]);
                f(c"Jitter.Offset.Y", v.jitter[1]);
                f(c"MV.Scale.X", v.motion_scale[0]);
                f(c"MV.Scale.Y", v.motion_scale[1]);
                NVSDK_NGX_Parameter_SetI(parameters, c"Reset".as_ptr(), i32::from(reset));
                ui(c"DLSS.Render.Subrect.Dimensions.Width", v.render[0]);
                ui(c"DLSS.Render.Subrect.Dimensions.Height", v.render[1]);
                f(c"DLSS.Pre.Exposure", v.pre_exposure);
                f(c"DLSS.Exposure.Scale", 1.0);
                f(c"FrameTimeDeltaInMsec", v.frame_ms);
                // (Two timestamps of the card around it, a frame in four: the flight line's DLSS figure.)
                let mut timed = crate::host::stamps::probe(list);
                let code = NVSDK_NGX_D3D12_EvaluateFeature_C(
                    list.as_raw(),
                    instance.handle as *const c_void,
                    parameters,
                    std::ptr::null(),
                );
                crate::host::stamps::mark(&mut timed, list, crate::flight::P_DLSS);
                crate::host::stamps::finish(timed, list);
                code
            };
            state.tracker.evaluated(inputs.dispatch, inputs.presents, code == SUCCESS);
            drop(state);
            if code == SUCCESS { Ok(()) } else { Err(format!("DLSS evaluation failed (code {code:#x})")) }
        }
    }

    /// `VICTORY_DLSS_PRESET=<letter>` as NGX's preset number (E 5, J 10, K 11, ...).
    fn preset() -> Option<u32> {
        static PRESET: OnceLock<Option<u32>> = OnceLock::new();
        *PRESET.get_or_init(|| {
            let raw = std::env::var("VICTORY_DLSS_PRESET").ok()?;
            checked_preset(&raw).unwrap_or_else(|value| {
                tracing::warn!(id = "E-GPU-DLSS-PRESET-INVALID", value, "invalid VICTORY_DLSS_PRESET; using the existing driver-default policy (A to O or default)");
                None
            })
        })
    }
}

/// `VICTORY_DLSS=ngx`: DLSS Super Resolution straight through NGX (this module,
/// with `victory_hle::modules::fidelityfx_ngx` serving the title's FidelityFX
/// calls). `VICTORY_DLSS=1` is the Streamline path instead (`crate::streamline`);
/// the two never run together.
pub fn ngx_asked() -> bool {
    std::env::var_os("VICTORY_DLSS").is_some_and(|v| v == "ngx")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_titles_values_go_through_and_unsafe_ones_are_made_safe() {
        let max = [960, 540];
        let ok = resolve([0.25, -0.5], [-960.0, 540.0], [960, 540], 2.0, 16.6, max);
        assert_eq!(
            ok,
            Resolved { jitter: [0.25, -0.5], motion_scale: [-960.0, 540.0], render: [960, 540], pre_exposure: 2.0, frame_ms: 16.6 }
        );
        let bad = resolve([f32::NAN, f32::INFINITY], [0.0, f32::NAN], [0, 2000], 0.0, -1.0, max);
        assert_eq!(
            bad,
            Resolved { jitter: [0.0, 0.0], motion_scale: [1.0, 1.0], render: [960, 540], pre_exposure: 1.0, frame_ms: 0.0 }
        );
        assert_eq!(resolve([0.0; 2], [1.0; 2], [800, 450], f32::NAN, 0.0, max).render, [800, 450]);
        assert_eq!(resolve([0.0; 2], [1.0; 2], [800, 450], f32::NAN, 0.0, max).pre_exposure, 1.0);
    }

    #[test]
    fn only_the_miss_of_the_core_is_quiet() {
        let miss = "[t] [NGXLoadLibrary:332] error: failed to load NGXCore: 126 (D:\\run\\_nvngx.dll)";
        assert!(is_local_core_miss(miss));
        assert!(!is_local_core_miss(&miss.replace("126", "5")));
        assert!(!is_local_core_miss("error: failed to load nvngx_dlss: 126 (D:\\run\\nvngx_dlss.dll)"));
    }

    #[test]
    fn the_mode_follows_the_ratio() {
        assert_eq!(quality([3840, 2160], [3840, 2160]), 5);
        assert_eq!(quality([2560, 1440], [3840, 2160]), 2);
        assert_eq!(quality([2258, 1270], [3840, 2160]), 1);
        assert_eq!(quality([1920, 1080], [3840, 2160]), 0);
        assert_eq!(quality([1280, 720], [3840, 2160]), 3);
    }

    #[test]
    fn preset_parses_letters_and_default() {
        assert_eq!(parse_preset(""), None);
        assert_eq!(parse_preset("default"), None);
        assert_eq!(parse_preset("DEFAULT"), None);
        assert_eq!(parse_preset("e"), Some(CNN_PRESET));
        assert_eq!(parse_preset(" E "), Some(5));
        assert_eq!(parse_preset("j"), Some(10));
        assert_eq!(parse_preset("k"), Some(11));
        assert_eq!(parse_preset("l"), Some(12));
        assert_eq!(parse_preset("m"), Some(13));
        assert_eq!(parse_preset("1"), None);
        assert_eq!(parse_preset("unknown"), None);
        assert_eq!(checked_preset(" o "), Ok(Some(15)));
        for value in ["P", "Z", "16", "99", "-1", "KL"] {
            assert_eq!(checked_preset(value), Err(value));
        }
    }

    #[test]
    fn model_switch_resets_only_for_one_transition_frame() {
        let mut tracker = ModelTracker::default();
        assert!(!tracker.step(ActiveModel::Default, false));
        assert!(!tracker.step(ActiveModel::Default, false));
        assert!(tracker.step(ActiveModel::Default, true));
        // Switching Default -> Cnn forces Reset = 1 for that one frame.
        assert!(tracker.step(ActiveModel::Cnn, false));
        assert!(!tracker.step(ActiveModel::Cnn, false));
        // Switching Cnn -> Default forces Reset = 1 for that one frame.
        assert!(tracker.step(ActiveModel::Default, false));
        assert!(!tracker.step(ActiveModel::Default, false));

        // Starting directly in Cnn does not fabricate a switch reset on frame 1.
        let mut cold_cnn = ModelTracker::default();
        assert!(!cold_cnn.step(ActiveModel::Cnn, false));
        assert!(cold_cnn.step(ActiveModel::Default, false));
    }
}

#[cfg(test)]
mod history_tests {
    use super::{ActiveModel, ModelTracker};

    fn evaluate(history: &mut ModelTracker, dispatch: u64, presents: u64, cut: bool, ok: bool) -> bool {
        let reset = history.reset_for(ActiveModel::Default, cut, dispatch, presents);
        history.evaluated(dispatch, presents, ok);
        reset
    }

    #[test]
    fn a_missed_dispatch_resets_the_next_evaluation_only() {
        let mut history = ModelTracker::default();
        let mut run = |dispatch, presents| evaluate(&mut history, dispatch, presents, false, true);
        assert!(!run(0, 0));
        assert!(!run(1, 1));
        assert!(run(3, 2)); // Dispatch 2 did not make it to NGX.
        assert!(!run(4, 3));
        assert!(run(5, 5)); // The title skipped the dispatch altogether.
        assert!(!run(6, 6));
    }

    #[test]
    fn a_failed_evaluation_retries_the_reset_until_success() {
        let mut history = ModelTracker::default();
        let mut run = |dispatch, cut, ok| evaluate(&mut history, dispatch, dispatch, cut, ok);
        assert!(!run(0, false, true));
        assert!(run(1, true, false));
        assert!(run(2, false, false));
        assert!(run(3, false, true));
        assert!(!run(4, false, true));
    }
}
