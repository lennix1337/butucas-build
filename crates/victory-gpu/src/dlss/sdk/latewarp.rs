//! Direct NGX feature 15, using the same native NGX device startup as SR.
//! Parameter names are documented by the MIT-licensed reflex2-warp-lab
//! (https://github.com/chasmlol/reflex2-warp-lab). No proprietary code or
//! runtime is included. This backend has no present or launcher caller yet.
//!
//! One instance may have only one recording outstanding. The recording owns
//! its matrices, textures and feature until the caller proves completion or
//! discards the unsubmitted list. No wait on a future camera or GPU readback.

use std::ffi::{CStr, c_char, c_void};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G8X24_TYPELESS,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
};
use windows::core::Interface;
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

use super::{
    CommonInfo, ENGINE_CUSTOM, Logging, NVSDK_NGX_D3D12_AllocateParameters,
    NVSDK_NGX_D3D12_CreateFeature, NVSDK_NGX_D3D12_DestroyParameters,
    NVSDK_NGX_D3D12_EvaluateFeature_C, NVSDK_NGX_D3D12_ReleaseFeature,
    NVSDK_NGX_Parameter_SetD3d12Resource, NVSDK_NGX_Parameter_SetUI, PROJECT, PathList, Result32,
    SUCCESS, VERSION_API, start_ngx, wide,
};
use crate::fg_cam::{Mat, invert};

const FEATURE: i32 = 15; // NVSDK_NGX_Feature_Reserved15
const DLL: &str = "nvngx_latewarp.dll";
// NVIDIA runtime 310.7.0, independently verified in the native D3D12 probe.
const SIZE: u64 = 931_952;
const HASH: [u8; 32] = [
    0x4c, 0xd0, 0x75, 0xc1, 0x60, 0x24, 0x58, 0xf7, 0x31, 0x48, 0x0d, 0xb3, 0x9c, 0x8c, 0x84, 0x96,
    0x5f, 0xb1, 0x5c, 0x36, 0xe7, 0x7c, 0x5e, 0xcc, 0x33, 0x04, 0xa6, 0xc1, 0x99, 0xa8, 0x93, 0xd2,
];
static LOST_RECORDING: AtomicBool = AtomicBool::new(false);
static STARTUP: OnceLock<Result<Ready, String>> = OnceLock::new();
const RUNTIME_ENV: &str = "VICTORY_FRAME_WARP_RUNTIME_DIR";

mod session;
pub use session::Session;
mod matrix_buffer;

/// Called exactly in the native application startup phase, before any
/// Streamline or SR initialization. Admission is immutable per process.
pub(crate) fn startup_from_env() -> Result<bool, String> {
    let Some(dir) = std::env::var_os(RUNTIME_ENV) else {
        return Ok(false);
    };
    // SAFETY: application startup owns the initialization order. prepare
    // rejects conflicting latency and frame-generation modes.
    STARTUP
        .get_or_init(|| unsafe { prepare(Path::new(&dir)) })
        .as_ref()
        .map(|_| true)
        .map_err(Clone::clone)
}

/// Prevent SR from silently taking the first NGX path list before the
/// explicitly requested native warp runtime has been admitted.
pub(super) fn require_startup() -> Result<(), String> {
    if std::env::var_os(RUNTIME_ENV).is_none() {
        return Ok(());
    }
    STARTUP
        .get()
        .ok_or("native Frame Warp startup must precede native SR")?
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

pub(super) struct Runtime {
    pub(super) path: PathBuf,
    // Deny file replacement and writes for as long as the process owns NGX.
    _file: File,
}

impl Runtime {
    fn open(dir: &Path) -> Result<Self, String> {
        if !dir.is_absolute() {
            return Err("latewarp requires an explicit absolute runtime directory".into());
        }
        let path = dir
            .join(DLL)
            .canonicalize()
            .map_err(|e| format!("{DLL}: {e}"))?;
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .map_err(|e| e.to_string())?;
        if file.metadata().map_err(|e| e.to_string())?.len() != SIZE {
            return Err("latewarp runtime is not the qualified 310.7.0 binary (size)".into());
        }
        let mut bytes = Vec::with_capacity(SIZE as usize);
        file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let mut digest = [0; 32];
        // SAFETY: Windows SHA-256 pseudohandle and live, bounded input/output buffers.
        let code = unsafe {
            BCryptHash(
                BCRYPT_SHA256_ALG_HANDLE,
                std::ptr::null(),
                0,
                bytes.as_ptr(),
                bytes.len() as u32,
                digest.as_mut_ptr(),
                32,
            )
        };
        if code != 0 || digest != HASH {
            return Err("latewarp runtime is not the qualified 310.7.0 binary (SHA-256)".into());
        }
        crate::streamline::verify_signature(&path)?;
        Ok(Self { path, _file: file })
    }

    fn check_loaded(&self) -> Result<(), String> {
        use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
        use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
        // Query by exact full path, never the ambiguous basename. The
        // canonical Windows path may have the extended-length DOS prefix;
        // try the equivalent ordinary DOS spelling if necessary.
        let name = wide(self.path.as_os_str());
        let mut loaded: HMODULE = std::ptr::null_mut();
        // SAFETY: NUL-terminated full path and writable output. Flags zero
        // acquire a reference, but do not load a new DLL.
        let mut found = unsafe { GetModuleHandleExW(0, name.as_ptr(), &mut loaded) } != 0;
        let prefix = [92u16, 92, 63, 92];
        if !found && name.starts_with(&prefix) && name.get(5) == Some(&58) {
            // SAFETY: same absolute DOS path without the extended prefix.
            found = unsafe { GetModuleHandleExW(0, name[4..].as_ptr(), &mut loaded) } != 0;
        }
        if !found || loaded.is_null() {
            return Err("NGX did not load the explicit latewarp DLL (check OTA selection)".into());
        }
        struct ModuleRef(HMODULE);
        impl Drop for ModuleRef {
            fn drop(&mut self) {
                // SAFETY: balances the successful GetModuleHandleExW above.
                unsafe { FreeLibrary(self.0) };
            }
        }
        let loaded = ModuleRef(loaded);
        let mut buf = vec![0u16; 32768];
        // SAFETY: live module and writable buffer of the reported length.
        let len =
            unsafe { GetModuleFileNameW(loaded.0, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 || len == buf.len() {
            return Err("cannot establish the loaded latewarp module path".into());
        }
        use std::os::windows::ffi::OsStringExt;
        let loaded_path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
        let loaded_path = loaded_path.canonicalize().map_err(|e| e.to_string())?;
        if loaded_path != self.path {
            return Err(format!(
                "NGX loaded latewarp from an unexpected directory: {}",
                loaded_path.display()
            ));
        }
        Ok(())
    }

    fn check_selected(&self, data: &Path) -> Result<(), String> {
        self.check_loaded()?;
        // Presence alone is not selection: NGX considers OTA snippets too.
        // This directory was created exclusively for this native NGX start.
        let log = std::fs::read_to_string(data.join("nvngx.log"))
            .map_err(|e| format!("latewarp selected-snippet log unavailable: {e}"))?;
        let (path, version) =
            selected_snippet(&log).ok_or("NGX has not reported a selected latewarp snippet")?;
        let selected = Path::new(path).canonicalize().map_err(|e| e.to_string())?;
        if version != "310.7.0" || selected != self.path {
            return Err(format!(
                "NGX selected an unqualified latewarp snippet: {path} ({version})"
            ));
        }
        Ok(())
    }
}

fn selected_snippet(log: &str) -> Option<(&str, &str)> {
    // Match only the SDK's actual secure-load selection receipt, not an
    // earlier candidate load or metadata-validation message.
    let line = log.lines().rev().find(|line| {
        line.contains("[NGXSecureLoadFeature:") && line.contains(" feature latewarp snippet:")
    })?;
    let (_, value) = line.split_once(" feature latewarp snippet:")?;
    let (path, version) = value.rsplit_once(" version:")?;
    Some((path.trim().trim_matches('"'), version.trim()))
}

// Public NGX SDK discovery ABI. The identifier union's largest member is
// ProjectIdDescription; use that member because native SR uses ProjectID.
#[repr(C)]
struct ProjectId {
    project: *const c_char,
    engine: i32,
    version: *const c_char,
}
#[repr(C)]
struct Identifier {
    kind: i32,
    project: ProjectId,
}
#[repr(C)]
struct Discovery {
    sdk: i32,
    feature: i32,
    identifier: Identifier,
    data_path: *const u16,
    common: *const CommonInfo,
}
#[repr(C)]
struct Requirements {
    supported: u32,
    min_arch: u32,
    min_os: [c_char; 255],
}
const _: () = {
    assert!(size_of::<ProjectId>() == 24);
    assert!(size_of::<Identifier>() == 32);
    assert!(size_of::<Discovery>() == 56);
    assert!(size_of::<Requirements>() == 264);
    assert!(std::mem::offset_of!(Discovery, common) == 48);
};
unsafe extern "C" {
    fn NVSDK_NGX_D3D12_GetFeatureRequirements(
        adapter: *mut c_void,
        info: *const Discovery,
        result: *mut Requirements,
    ) -> Result32;
    fn NVSDK_NGX_Parameter_SetVoidPointer(
        parameters: *mut c_void,
        name: *const c_char,
        value: *mut c_void,
    );
}

/// A native feature admission. This is not a guarantee of image quality.
/// The caller still needs to qualify the selected runtime from the NGX log:
/// NGX can consider OTA versions independently of its explicit path list.
pub struct Ready {
    runtime: &'static Runtime,
    data: &'static Path,
}

/// Starts the existing native NGX context with an additional explicit local
/// directory, before SR calls `available`. No second init or shutdown.
///
/// # Safety
/// The process must be configured before any other NGX/Streamline owner starts,
/// and no Streamline or FG owner may be enabled for this session. The caller
/// must supply the lawfully obtained runtime, confirm the NGX-selected snippet
/// and qualify this project's identifier (the standalone probe used a sample
/// application ID). This is startup work, never a title or present-thread call.
pub unsafe fn prepare(dir: &Path) -> Result<Ready, String> {
    let asked = crate::streamline::Asked::from_env()?;
    if asked.any()
        || asked.reflex.is_some()
        || asked.present_hook
        || asked.rr
        || crate::fg::wanted()
        || crate::xess::asked()
        || crate::streamline::native_ngx_owner_conflict()
        || crate::streamline::framegen_live()
        || crate::streamline::reflex_marking()
    {
        return Err("latewarp requires native NGX without Streamline or frame generation".into());
    }
    let runtime = Runtime::open(dir)?;
    let started = start_ngx(Some(runtime))?;
    let runtime = started
        .latewarp
        .as_ref()
        .ok_or("NGX was started without latewarp")?;
    let host = crate::host::host().ok_or("no host GPU")?;
    // SAFETY: live host device, adapter query by its own LUID.
    let adapter = unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| {
                factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid())
            })
            .map_err(|e| e.to_string())?
    };
    // SAFETY: live adapter, plain description query.
    if unsafe { adapter.GetDesc1() }
        .map_err(|e| e.to_string())?
        .VendorId
        != 0x10de
    {
        return Err("latewarp requires an NVIDIA adapter".into());
    }
    let wide_dirs: Vec<_> = started.directories.iter().map(|dir| wide(dir)).collect();
    let paths: Vec<_> = wide_dirs.iter().map(|dir| dir.as_ptr()).collect();
    let common = CommonInfo {
        paths: PathList {
            path: paths.as_ptr(),
            length: paths.len() as u32,
        },
        internal: std::ptr::null_mut(),
        logging: Logging {
            callback: None,
            minimum: 2,
            others_off: false,
        },
    };
    let data = wide(started.data.as_os_str());
    let info = Discovery {
        sdk: VERSION_API,
        feature: FEATURE,
        identifier: Identifier {
            kind: 1,
            project: ProjectId {
                project: PROJECT.as_ptr(),
                engine: ENGINE_CUSTOM,
                version: c"1.0".as_ptr(),
            },
        },
        data_path: data.as_ptr(),
        common: &common,
    };
    let mut req = Requirements {
        supported: u32::MAX,
        min_arch: 0,
        min_os: [0; 255],
    };
    // SAFETY: correct SDK structures, same project and adapter as native startup.
    let code = unsafe { NVSDK_NGX_D3D12_GetFeatureRequirements(adapter.as_raw(), &info, &mut req) };
    if code != SUCCESS || req.supported != 0 {
        return Err(format!(
            "latewarp requirements refused (NGX {code:#x}, support {:#x})",
            req.supported
        ));
    }
    runtime.check_selected(&started.data)?;
    tracing::info!(path = %runtime.path.display(), min_arch = req.min_arch, "latewarp: native feature requirements accepted");
    Ok(Ready {
        runtime,
        data: &started.data,
    })
}

/// The two real cameras, unjittered, row-vector matrices. The target is the
/// newest certified camera, not the previous frame, nor a guessed mouse delta.
#[derive(Clone, Copy)]
pub struct Cameras {
    pub rendered_view: Mat,
    pub rendered_projection: Mat,
    pub target_view: Mat,
    pub target_projection: Mat,
}

fn valid_cameras(c: &Cameras) -> bool {
    [
        c.rendered_view,
        c.rendered_projection,
        c.target_view,
        c.target_projection,
    ]
    .iter()
    .all(|m| {
        m.iter().flatten().all(|v| v.is_finite())
            && invert(m).is_some_and(|inv| inv.iter().flatten().all(|v| v.is_finite()))
    })
}

/// Only the three-resource CPU-matrix route from the isolated probe.
/// Full-size RGBA8 scene/output; qualified full or half-size device depth.
/// No UI, optional motion, async matrix buffer, or generated frames yet.
pub struct Inputs<'a> {
    pub hudless: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub cameras: Cameras,
    pub depth_inverted: bool,
    pub frame_id: u32,
}

fn valid_shape(d: &D3D12_RESOURCE_DESC, size: [u32; 2]) -> bool {
    !size.contains(&0)
        && d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && d.Width == u64::from(size[0])
        && d.Height == size[1]
        && d.DepthOrArraySize == 1
        && d.MipLevels == 1
        && d.SampleDesc.Count == 1
        && d.SampleDesc.Quality == 0
        && d.Layout == D3D12_TEXTURE_LAYOUT_UNKNOWN
}

fn depth_extent(
    color: &D3D12_RESOURCE_DESC,
    depth: &D3D12_RESOURCE_DESC,
    out: &D3D12_RESOURCE_DESC,
    size: [u32; 2],
    inverted: bool,
) -> Option<[u32; 2]> {
    let valid_color = [color, out].iter().all(|d| valid_shape(d, size))
        && color.Format == DXGI_FORMAT_R8G8B8A8_UNORM
        && out.Format == color.Format
        && !color
            .Flags
            .contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        && !depth
            .Flags
            .contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        && out
            .Flags
            .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    if !valid_color {
        return None;
    }
    let full = valid_shape(depth, size);
    let half_size = size.map(|v| v / 2);
    let half = size.iter().all(|v| v % 2 == 0) && valid_shape(depth, half_size);
    // Only the synthetic probe's qualified resource types/extent relations.
    // The mixed-extent and typeless depth runs used reversed Z.
    match depth.Format {
        DXGI_FORMAT_R32_FLOAT if full => Some(size),
        DXGI_FORMAT_R32_FLOAT if half && inverted => Some(half_size),
        DXGI_FORMAT_R32G8X24_TYPELESS
            if half
                && inverted
                && depth
                    .Flags
                    .contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) =>
        {
            Some(half_size)
        }
        _ => None,
    }
}

fn check_device(object: &ID3D12DeviceChild, device: &ID3D12Device) -> Result<(), String> {
    let mut found: Option<ID3D12Device> = None;
    // SAFETY: live child and writable COM output.
    unsafe { object.GetDevice(&mut found) }.map_err(|e| e.to_string())?;
    if found
        .as_ref()
        .is_none_or(|found| found.as_raw() != device.as_raw())
    {
        return Err("latewarp input belongs to a different D3D12 device".into());
    }
    Ok(())
}

fn check_list(list: &ID3D12GraphicsCommandList, device: &ID3D12Device) -> Result<(), String> {
    // SAFETY: plain query of a live list.
    if unsafe { list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return Err("latewarp needs the host direct queue".into());
    }
    check_device(list, device)
}

/// An idle, reusable feature instance; owned by a single recording at a time.
pub struct Feature {
    device: ID3D12Device,
    handle: usize,
    params: usize,
    size: [u32; 2],
    last_frame: Option<u32>,
    matrix_buffer: Option<matrix_buffer::MatrixBuffer>,
}

impl Drop for Feature {
    fn drop(&mut self) {
        // SAFETY: the only route back to an idle Feature proves physical
        // completion. A discarded Recording destroys the idle instance too.
        unsafe {
            if self.handle != 0 {
                NVSDK_NGX_D3D12_ReleaseFeature(self.handle as *mut c_void);
            }
            NVSDK_NGX_D3D12_DestroyParameters(self.params as *mut c_void);
        }
    }
}

struct InFlight {
    feature: Feature,
    _textures: Option<[ID3D12Resource; 3]>,
    _cameras: Option<Box<Cameras>>,
    status: Result<(), String>,
    // None: CPU matrices/creation. Some(false): GPU upload requires a
    // genuine latest view before submission. Some(true): immutable latch.
    late_latched: Option<bool>,
}

/// Owns every object touched by a recorded command list. Even on a failed
/// SDK call the list must be discarded or physically completed before release.
#[must_use = "retire the exact recording with completed or discarded"]
pub struct Recording(Option<InFlight>);

impl Recording {
    pub fn status(&self) -> Result<(), String> {
        let flight = self.0.as_ref().expect("live recording");
        flight.status.clone()?;
        if flight.late_latched == Some(false) {
            return Err("latewarp matrix recording requires an actual pre-submit latch".into());
        }
        Ok(())
    }

    /// Update the exact private matrix upload after SDK recording and before
    /// the only submission. A real target view with unchanged projection is
    /// required; no target prediction or wait on another producer.
    ///
    /// # Safety
    /// This list has never been submitted. The caller has certified the
    /// latest view's identity, continuity, producer time and unchanged
    /// projection against the stored rendered receipt. No concurrent submit.
    pub unsafe fn latch(&mut self, target_view: Mat) -> Result<(), String> {
        let flight = self.0.as_mut().expect("live recording");
        flight.status.clone()?;
        if flight.late_latched != Some(false) {
            return Err("latewarp recording does not have a pending matrix latch".into());
        }
        let cameras = flight
            ._cameras
            .as_ref()
            .expect("late recording has cameras");
        let pair = matrix_buffer::pair(cameras, target_view)
            .ok_or("invalid latewarp target matrix pair")?;
        flight
            .feature
            .matrix_buffer
            .as_mut()
            .expect("late recording owns upload")
            .write(pair)?;
        flight.late_latched = Some(true);
        Ok(())
    }

    /// # Safety
    /// Every GPU execution of this exact recording has physically completed,
    /// the device is not removed, and no future submission/replay may use it.
    pub unsafe fn completed(mut self) -> Result<Feature, String> {
        let flight = self.0.take().expect("live recording");
        flight.clear_pointers();
        flight.status?;
        if flight.late_latched == Some(false) {
            return Err("latewarp matrix recording completed without a certified latch".into());
        }
        Ok(flight.feature)
    }

    /// # Safety
    /// The list was never submitted and has been permanently discarded;
    /// none of its commands can run later. Do not reuse a failed instance.
    pub unsafe fn discarded(mut self) {
        if let Some(flight) = self.0.take() {
            flight.clear_pointers();
            drop(flight);
        }
    }
}

impl InFlight {
    fn clear_pointers(&self) {
        // Only evaluation supplied these raw addresses. The feature, COM
        // owners and camera box all remain live while clearing the parameters.
        // Called only after a proven completion or permanent discard.
        if self._cameras.is_none() {
            return;
        }
        let params = self.feature.params as *mut c_void;
        // SAFETY: exclusive live NGX parameter object, no future GPU use.
        unsafe {
            for name in [
                c"Latewarp.WorldToViewMatrix",
                c"Latewarp.ViewToClipMatrix",
                c"Latewarp.PrevRenderedWorldToViewMatrix",
                c"Latewarp.PrevRenderedViewToClipMatrix",
                c"Latewarp.MatrixBuffer",
            ] {
                NVSDK_NGX_Parameter_SetVoidPointer(params, name.as_ptr(), std::ptr::null_mut());
            }
            for name in [
                c"Latewarp.HudlessColor",
                c"Depth",
                c"Output",
                c"Latewarp.Backbuffer",
                c"Latewarp.UIColorAlpha",
                c"MotionVectors",
                c"Latewarp.NoWarpMask",
            ] {
                NVSDK_NGX_Parameter_SetD3d12Resource(params, name.as_ptr(), std::ptr::null_mut());
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if let Some(flight) = self.0.take() {
            // Unknown GPU ownership is not a completion proof. Quarantine this
            // instance rather than releasing resources still reachable by GPU.
            // Refuse subsequent recordings so a lost lease cannot cause
            // repeated permanent allocations.
            LOST_RECORDING.store(true, Ordering::Release);
            tracing::error!(
                id = "E-GPU-LATEWARP-LOST-RECORDING",
                "latewarp: recording lost without completion; quarantining its resources and refusing further recordings"
            );
            std::mem::forget(flight);
        }
    }
}

impl Ready {
    /// Record creation. No submit or wait is performed here.
    ///
    /// # Safety
    /// Open host direct list; native NGX is the exclusive owner as in prepare;
    /// the caller must confirm the selected runtime in the NGX log and retain
    /// the returned Recording until its exact completion or discard.
    pub unsafe fn record_create(
        &self,
        list: &ID3D12GraphicsCommandList,
        size: [u32; 2],
    ) -> Result<Recording, String> {
        if LOST_RECORDING.load(Ordering::Acquire) {
            return Err("latewarp was quarantined after a lost recording".into());
        }
        if size.contains(&0) || size.iter().any(|&v| v > 16384) {
            return Err("invalid latewarp output extent".into());
        }
        self.runtime.check_selected(self.data)?;
        let host = crate::host::host().ok_or("no host GPU")?;
        check_list(list, &host.device)?;
        let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ..Default::default()
        };
        // SAFETY: matching D3D12 format query structure.
        unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut support).cast(),
                size_of_val(&support) as u32,
            )
        }
        .map_err(|e| e.to_string())?;
        let required = D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD | D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE;
        if support.Support2.0 & required.0 != required.0 {
            return Err("latewarp output format lacks typed UAV load/store".into());
        }
        let mut params = std::ptr::null_mut();
        // SAFETY: shared NGX context is live.
        let code = unsafe { NVSDK_NGX_D3D12_AllocateParameters(&mut params) };
        if code != SUCCESS || params.is_null() {
            if !params.is_null() {
                // SAFETY: no command has been recorded with these parameters.
                unsafe { NVSDK_NGX_D3D12_DestroyParameters(params) };
            }
            return Err(format!("latewarp allocate parameters failed ({code:#x})"));
        }
        let mut handle = std::ptr::null_mut();
        // SAFETY: live parameters, open direct list and the validated feature ID.
        let code = unsafe {
            NVSDK_NGX_Parameter_SetUI(params, c"Latewarp.Output.Width".as_ptr(), size[0]);
            NVSDK_NGX_Parameter_SetUI(params, c"Latewarp.Output.Height".as_ptr(), size[1]);
            NVSDK_NGX_D3D12_CreateFeature(list.as_raw(), FEATURE, params, &mut handle)
        };
        let feature = Feature {
            device: host.device.clone(),
            handle: handle as usize,
            params: params as usize,
            size,
            last_frame: None,
            matrix_buffer: None,
        };
        let status = if code == SUCCESS && !handle.is_null() {
            // Even on refusal here, return the recording with all owners;
            // CreateFeature may already have recorded GPU work.
            self.runtime.check_selected(self.data)
        } else {
            Err(format!("latewarp create failed ({code:#x})"))
        };
        Ok(Recording(Some(InFlight {
            feature,
            _textures: None,
            _cameras: None,
            status,
            late_latched: None,
        })))
    }
}

const RECT_NAMES: [[&CStr; 4]; 7] = [
    [
        c"Latewarp.Backbuffer.Subrect.Base.X",
        c"Latewarp.Backbuffer.Subrect.Base.Y",
        c"Latewarp.Backbuffer.Subrect.Width",
        c"Latewarp.Backbuffer.Subrect.Height",
    ],
    [
        c"Latewarp.HudlessColor.Subrect.Base.X",
        c"Latewarp.HudlessColor.Subrect.Base.Y",
        c"Latewarp.HudlessColor.Subrect.Width",
        c"Latewarp.HudlessColor.Subrect.Height",
    ],
    [
        c"Latewarp.UIColorAlpha.Subrect.Base.X",
        c"Latewarp.UIColorAlpha.Subrect.Base.Y",
        c"Latewarp.UIColorAlpha.Subrect.Width",
        c"Latewarp.UIColorAlpha.Subrect.Height",
    ],
    [
        c"Latewarp.Depth.Subrect.Base.X",
        c"Latewarp.Depth.Subrect.Base.Y",
        c"Latewarp.Depth.Subrect.Width",
        c"Latewarp.Depth.Subrect.Height",
    ],
    [
        c"Latewarp.MV.Subrect.Base.X",
        c"Latewarp.MV.Subrect.Base.Y",
        c"Latewarp.MV.Subrect.Width",
        c"Latewarp.MV.Subrect.Height",
    ],
    [
        c"Latewarp.Output.Subrect.Base.X",
        c"Latewarp.Output.Subrect.Base.Y",
        c"Latewarp.Output.Subrect.Width",
        c"Latewarp.Output.Subrect.Height",
    ],
    [
        c"Latewarp.NoWarpMask.Subrect.Base.X",
        c"Latewarp.NoWarpMask.Subrect.Base.Y",
        c"Latewarp.NoWarpMask.Subrect.Width",
        c"Latewarp.NoWarpMask.Subrect.Height",
    ],
];

fn rect(params: *mut c_void, names: [&CStr; 4], size: [u32; 2]) {
    for (name, value) in names.into_iter().zip([0, 0, size[0], size[1]]) {
        // SAFETY: called only with a live exclusively owned parameter object.
        unsafe { NVSDK_NGX_Parameter_SetUI(params, name.as_ptr(), value) };
    }
}

impl Feature {
    fn prepare_late_buffer(&mut self, input: &Inputs<'_>) -> Result<(), String> {
        // The independently exercised buffer route was 1440p RGBA8 with
        // 720p D32S8 typeless reversed device depth and a fixed projection.
        // Other combinations require their own qualification.
        // SAFETY: plain description query on the live, validated texture.
        let depth = unsafe { input.depth.GetDesc() };
        if self.size != [2560, 1440]
            || !input.depth_inverted
            || depth.Format != DXGI_FORMAT_R32G8X24_TYPELESS
            || depth.Width != 1280
            || depth.Height != 720
            || input.cameras.rendered_projection != input.cameras.target_projection
        {
            return Err("latewarp GPU matrix route is only qualified for reversed-Z 1440p/720p D32S8 and unchanged projection".into());
        }
        if self.matrix_buffer.is_none() {
            self.matrix_buffer = Some(matrix_buffer::MatrixBuffer::new(&self.device)?);
        }
        self.matrix_buffer.as_mut().expect("matrix upload").reset()
    }

    fn validate_record(
        &self,
        list: &ID3D12GraphicsCommandList,
        input: &Inputs<'_>,
    ) -> Result<[u32; 2], String> {
        if LOST_RECORDING.load(Ordering::Acquire) {
            return Err("latewarp was quarantined after a lost recording".into());
        }
        check_list(list, &self.device)?;
        if input.frame_id == 0
            || self.last_frame.is_some_and(|last| input.frame_id <= last)
            || !valid_cameras(&input.cameras)
        {
            return Err(
                "latewarp requires finite certified cameras and a newer nonzero frame ID".into(),
            );
        }
        for texture in [input.hudless, input.depth, input.output] {
            check_device(texture, &self.device)?;
        }
        // SAFETY: plain queries of the three live resources.
        let (color, depth, output) = unsafe {
            (
                input.hudless.GetDesc(),
                input.depth.GetDesc(),
                input.output.GetDesc(),
            )
        };
        let depth_size = depth_extent(&color, &depth, &output, self.size, input.depth_inverted)
            .ok_or("latewarp requires a qualified RGBA8 and full/half-size device depth route")?;
        if input.hudless.as_raw() == input.output.as_raw()
            || input.depth.as_raw() == input.output.as_raw()
        {
            return Err("latewarp output must not alias an input".into());
        }
        Ok(depth_size)
    }

    /// Record a warp, consuming this idle instance. The backend does not
    /// change resource states or restore descriptor heaps; caller owns both.
    ///
    /// # Safety
    /// Same host direct list; certified matching camera/texture producer
    /// identity; HUDless and depth in NON_PIXEL_SHADER_RESOURCE, output UAV;
    /// non-aliasing backing, all input bytes immutable through execution.
    /// Caller retains returned Recording until exact completion/discard, and
    /// rebinds its own descriptor heaps and pipeline state after NGX.
    pub unsafe fn record(
        self,
        list: &ID3D12GraphicsCommandList,
        input: &Inputs<'_>,
    ) -> Result<Recording, String> {
        let depth_size = self.validate_record(list, input)?;
        // SAFETY: caller contract and validation above.
        Ok(unsafe { self.record_validated(list, input, depth_size, false) })
    }

    unsafe fn record_validated(
        mut self,
        list: &ID3D12GraphicsCommandList,
        input: &Inputs<'_>,
        depth_size: [u32; 2],
        late: bool,
    ) -> Recording {
        // Keep all three resources and the four CPU matrices through the exact
        // recording; no subsequent evaluation can mutate the same parameters.
        let cameras = Box::new(input.cameras);
        let textures = [
            input.hudless.clone(),
            input.depth.clone(),
            input.output.clone(),
        ];
        let params = self.params as *mut c_void;
        // SAFETY: exclusive feature/parameter ownership, live matrices, names
        // and resources; caller has certified list state and backing lifetime.
        let code = unsafe {
            let res = |name: &CStr, r: Option<&ID3D12Resource>| {
                NVSDK_NGX_Parameter_SetD3d12Resource(
                    params,
                    name.as_ptr(),
                    r.map_or(std::ptr::null_mut(), |r| r.as_raw()),
                )
            };
            let pointer = |name: &CStr, m: &Mat| {
                NVSDK_NGX_Parameter_SetVoidPointer(
                    params,
                    name.as_ptr(),
                    (m as *const Mat).cast_mut().cast(),
                )
            };
            let ui = |name: &CStr, v| NVSDK_NGX_Parameter_SetUI(params, name.as_ptr(), v);
            res(c"Latewarp.HudlessColor", Some(input.hudless));
            res(c"Depth", Some(input.depth));
            res(c"Output", Some(input.output));
            for name in [
                c"Latewarp.Backbuffer",
                c"Latewarp.UIColorAlpha",
                c"MotionVectors",
                c"Latewarp.NoWarpMask",
            ] {
                res(name, None);
            }
            for (index, names) in RECT_NAMES.into_iter().enumerate() {
                rect(
                    params,
                    names,
                    if index == 3 { depth_size } else { self.size },
                );
            }
            NVSDK_NGX_Parameter_SetVoidPointer(
                params,
                c"Latewarp.MatrixBuffer".as_ptr(),
                if late {
                    self.matrix_buffer
                        .as_ref()
                        .expect("prepared late buffer")
                        .resource
                        .as_raw()
                } else {
                    std::ptr::null_mut()
                },
            );
            if late {
                // Match the independently exercised buffer ABI exactly.
                NVSDK_NGX_Parameter_SetVoidPointer(
                    params,
                    c"Latewarp.WorldToViewMatrix".as_ptr(),
                    std::ptr::null_mut(),
                );
            } else {
                pointer(c"Latewarp.WorldToViewMatrix", &cameras.target_view);
            }
            pointer(c"Latewarp.ViewToClipMatrix", &cameras.target_projection);
            pointer(
                c"Latewarp.PrevRenderedWorldToViewMatrix",
                &cameras.rendered_view,
            );
            pointer(
                c"Latewarp.PrevRenderedViewToClipMatrix",
                &cameras.rendered_projection,
            );
            ui(c"Latewarp.DepthInverted", u32::from(input.depth_inverted));
            ui(c"Latewarp.EvalFlags", 0);
            ui(c"Latewarp.UsePremultiplyUIAlpha", 0);
            ui(c"Latewarp.IsRenderedFrame", 0);
            ui(c"Latewarp.FrameID", input.frame_id);
            NVSDK_NGX_D3D12_EvaluateFeature_C(
                list.as_raw(),
                self.handle as *const c_void,
                params,
                std::ptr::null(),
            )
        };
        self.last_frame = Some(input.frame_id);
        let status = if code == SUCCESS {
            Ok(())
        } else {
            Err(format!("latewarp evaluate failed ({code:#x})"))
        };
        Recording(Some(InFlight {
            feature: self,
            _textures: Some(textures),
            _cameras: Some(cameras),
            status,
            late_latched: late.then_some(false),
        }))
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod smoke;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fg_cam::IDENTITY;

    #[test]
    fn selected_snippet_requires_secure_load_receipt_and_uses_latest_selection() {
        let candidate =
            "[NGXLoadLibrary:34] Loaded library from path (C:/candidate/nvngx_latewarp.dll)";
        assert_eq!(selected_snippet(candidate), None);
        let selected = "[NGXSecureLoadFeature:1621] app 3AC09EF feature latewarp snippet: D:/local path/nvngx_latewarp.dll version: 310.7.0";
        assert_eq!(
            selected_snippet(selected),
            Some(("D:/local path/nvngx_latewarp.dll", "310.7.0"))
        );
        let later = format!(
            "{candidate}\n{selected}\n[NGXSecureLoadFeature:1621] app 3AC09EF feature latewarp snippet: C:/OTA/160.bin version: 310.8.0"
        );
        assert_eq!(
            selected_snippet(&later),
            Some(("C:/OTA/160.bin", "310.8.0"))
        );
    }

    fn shape(
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1280,
            Height: 720,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            Flags: flags,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        }
    }
    #[test]
    fn only_probe_texture_contract_is_admitted() {
        let color = shape(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE);
        let depth = shape(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let out = shape(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        );
        assert_eq!(
            depth_extent(&color, &depth, &out, [1280, 720], false),
            Some([1280, 720])
        );
        assert_eq!(
            depth_extent(&color, &depth, &color, [1280, 720], false),
            None
        );
        assert_eq!(depth_extent(&color, &color, &out, [1280, 720], false), None);
        assert_eq!(depth_extent(&color, &depth, &out, [640, 360], false), None);
        assert_eq!(
            depth_extent(
                &color,
                &D3D12_RESOURCE_DESC {
                    Width: 640,
                    ..depth
                },
                &out,
                [1280, 720],
                true
            ),
            None
        );
        assert_eq!(
            depth_extent(
                &D3D12_RESOURCE_DESC {
                    Flags: D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
                    ..color
                },
                &depth,
                &out,
                [1280, 720],
                true
            ),
            None
        );
        let color = D3D12_RESOURCE_DESC {
            Width: 2560,
            Height: 1440,
            ..color
        };
        let out = D3D12_RESOURCE_DESC {
            Width: 2560,
            Height: 1440,
            ..out
        };
        assert_eq!(
            depth_extent(&color, &depth, &out, [2560, 1440], true),
            Some([1280, 720])
        );
        assert_eq!(
            depth_extent(&color, &depth, &out, [2560, 1440], false),
            None
        );
        let ds = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R32G8X24_TYPELESS,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..depth
        };
        assert_eq!(
            depth_extent(&color, &ds, &out, [2560, 1440], true),
            Some([1280, 720])
        );
        assert_eq!(
            depth_extent(
                &color,
                &D3D12_RESOURCE_DESC {
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                    ..ds
                },
                &out,
                [2560, 1440],
                true
            ),
            None
        );
    }
    #[test]
    fn matrix_admission_refuses_nonfinite_and_singular() {
        let c = Cameras {
            rendered_view: IDENTITY,
            rendered_projection: IDENTITY,
            target_view: IDENTITY,
            target_projection: IDENTITY,
        };
        assert!(valid_cameras(&c));
        let mut bad = c;
        bad.target_view[0][0] = f32::NAN;
        assert!(!valid_cameras(&bad));
        bad = c;
        bad.target_projection = [[0.0; 4]; 4];
        assert!(!valid_cameras(&bad));
    }
    #[test]
    fn runtime_preflight_rejects_relative_missing_and_unqualified_files() {
        assert!(Runtime::open(Path::new(".")).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(Runtime::open(dir.path()).is_err());
        std::fs::write(dir.path().join(DLL), b"not a runtime").unwrap();
        assert!(Runtime::open(dir.path()).is_err());
    }
}
