//! The part of NVIDIA Streamline's API that DLSS Frame Generation needs,
//! written from the SDK's public headers (`sl.h`, `sl_core_api.h`,
//! `sl_core_types.h`, `sl_consts.h`, `sl_dlss_g.h`, `sl_reflex.h`, `sl_pcl.h`,
//! version 2.14.16; MIT licence), which `scripts/streamline/fetch.sh` puts in
//! `third_party/streamline/include`. Nothing is linked: `sl.interposer.dll` is
//! loaded at run time, only with `VICTORY_FRAME_GEN=1` (`src/fg.rs`).
//!
//! The headers are C++: a reference parameter is a pointer here, an `enum
//! class` its integer, and every structure starts with the 32 bytes of
//! `sl::BaseStructure` (a chain pointer, a GUID naming the type, a version).
//! The layout of each structure used here was printed by a C++ compiler from
//! the headers and is asserted in the tests below, so a header that moves a
//! field is caught by the build of the next version, not by a crash.

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};

/// `sl::kSDKVersion` of the headers written from (2.14.16): what `slInit`
/// is told the host was built against.
pub const SDK_VERSION: u64 = (2 << 48) | (14 << 32) | (16 << 16) | 0xfedc;

/// `sl::Feature` values.
pub const FEATURE_REFLEX: u32 = 3;
pub const FEATURE_PCL: u32 = 4;
pub const FEATURE_DLSS_G: u32 = 1000;

/// `sl::BufferType` values.
pub const BUFFER_DEPTH: u32 = 0;
pub const BUFFER_MOTION_VECTORS: u32 = 1;
pub const BUFFER_HUDLESS_COLOR: u32 = 2;
pub const BUFFER_UI_COLOR_AND_ALPHA: u32 = 23;

/// `sl::INVALID_FLOAT`: what a constant not given holds.
pub const INVALID_FLOAT: f32 = 3.402_823_5e38;

/// `sl::Result`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SlResult(pub i32);

impl SlResult {
    pub const OK: SlResult = SlResult(0);

    pub fn is_ok(self) -> bool {
        self == Self::OK
    }

    /// The enumerator's name (`sl_result.h`).
    pub fn name(self) -> &'static str {
        const NAMES: [&str; 40] = [
            "eOk",
            "eErrorIO",
            "eErrorDriverOutOfDate",
            "eErrorOSOutOfDate",
            "eErrorOSDisabledHWS",
            "eErrorDeviceNotCreated",
            "eErrorNoSupportedAdapterFound",
            "eErrorAdapterNotSupported",
            "eErrorNoPlugins",
            "eErrorVulkanAPI",
            "eErrorDXGIAPI",
            "eErrorD3DAPI",
            "eErrorNRDAPI",
            "eErrorNVAPI",
            "eErrorReflexAPI",
            "eErrorNGXFailed",
            "eErrorJSONParsing",
            "eErrorMissingProxy",
            "eErrorMissingResourceState",
            "eErrorInvalidIntegration",
            "eErrorMissingInputParameter",
            "eErrorNotInitialized",
            "eErrorComputeFailed",
            "eErrorInitNotCalled",
            "eErrorExceptionHandler",
            "eErrorInvalidParameter",
            "eErrorMissingConstants",
            "eErrorDuplicatedConstants",
            "eErrorMissingOrInvalidAPI",
            "eErrorCommonConstantsMissing",
            "eErrorUnsupportedInterface",
            "eErrorFeatureMissing",
            "eErrorFeatureNotSupported",
            "eErrorFeatureMissingHooks",
            "eErrorFeatureFailedToLoad",
            "eErrorFeatureWrongPriority",
            "eErrorFeatureMissingDependency",
            "eErrorFeatureManagerInvalidState",
            "eErrorInvalidState",
            "eWarnOutOfVRAM",
        ];
        usize::try_from(self.0).ok().and_then(|i| NAMES.get(i).copied()).unwrap_or("unknown")
    }
}

impl std::fmt::Display for SlResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.name(), self.0)
    }
}

/// `sl::StructType`, a GUID.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StructType {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> StructType {
    StructType { data1, data2, data3, data4 }
}

const PREFERENCES: StructType = guid(0x1ca1_0965, 0xbf8e, 0x432b, [0x8d, 0xa1, 0x67, 0x16, 0xd8, 0x79, 0xfb, 0x14]);
const RESOURCE: StructType = guid(0x3a9d_70cf, 0x2418, 0x4b72, [0x83, 0x91, 0x13, 0xf8, 0x72, 0x1c, 0x72, 0x61]);
const RESOURCE_TAG: StructType = guid(0x4c6a_5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]);
const VIEWPORT_HANDLE: StructType = guid(0x171b_6435, 0x9b3c, 0x4fc8, [0x99, 0x94, 0xfb, 0xe5, 0x25, 0x69, 0xaa, 0xa4]);
const CONSTANTS: StructType = guid(0xdcd3_5ad7, 0x4e4a, 0x4bad, [0xa9, 0x0c, 0xe0, 0xc4, 0x9e, 0xb2, 0x3a, 0xfe]);
const ADAPTER_INFO: StructType = guid(0x0677_315f, 0xa746, 0x4492, [0x9f, 0x42, 0xcb, 0x61, 0x42, 0xc9, 0xc3, 0xd4]);
const DLSSG_OPTIONS: StructType = guid(0xfac5_f1cb, 0x2dfd, 0x4f36, [0xa1, 0xe6, 0x3a, 0x9e, 0x86, 0x52, 0x56, 0xc5]);
const DLSSG_STATE: StructType = guid(0xcc8a_c8e1, 0xa179, 0x44f5, [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61]);
const REFLEX_OPTIONS: StructType = guid(0xf03a_f81a, 0x6d0b, 0x4902, [0xa6, 0x51, 0xc4, 0x96, 0x5e, 0x21, 0x54, 0x34]);

/// `sl::BaseStructure`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Base {
    next: *mut c_void,
    kind: StructType,
    version: usize,
}

impl Base {
    const fn new(kind: StructType, version: usize) -> Base {
        Base { next: std::ptr::null_mut(), kind, version }
    }
}

/// `sl::Boolean` (a `char`).
pub const FALSE: u8 = 0;
pub const TRUE: u8 = 1;
pub const INVALID: u8 = 2;

/// `sl::PreferenceFlags`.
pub const FLAG_USE_MANUAL_HOOKING: u64 = 1 << 2;
pub const FLAG_USE_FRAME_BASED_RESOURCE_TAGGING: u64 = 1 << 7;

/// `sl::LogLevel` and `sl::LogType`.
pub const LOG_DEFAULT: u32 = 1;
pub const LOG_WARN: u32 = 1;
pub const LOG_ERROR: u32 = 2;

pub type LogCallback = extern "C" fn(kind: u32, message: *const c_char);

/// `sl::Preferences`.
#[repr(C)]
pub struct Preferences {
    pub base: Base,
    pub show_console: bool,
    pub log_level: u32,
    pub paths_to_plugins: *const *const u16,
    pub num_paths_to_plugins: u32,
    pub path_to_logs_and_data: *const u16,
    pub allocate_callback: *const c_void,
    pub release_callback: *const c_void,
    pub log_message_callback: Option<LogCallback>,
    pub flags: u64,
    pub features_to_load: *const u32,
    pub num_features_to_load: u32,
    pub application_id: u32,
    /// `sl::EngineType`: 0 is `eCustom`.
    pub engine: u32,
    pub engine_version: *const c_char,
    pub project_id: *const c_char,
    /// `sl::RenderAPI`: 1 is `eD3D12`.
    pub render_api: u32,
}

impl Preferences {
    pub fn new() -> Preferences {
        Preferences {
            base: Base::new(PREFERENCES, 1),
            show_console: false,
            log_level: LOG_DEFAULT,
            paths_to_plugins: std::ptr::null(),
            num_paths_to_plugins: 0,
            path_to_logs_and_data: std::ptr::null(),
            allocate_callback: std::ptr::null(),
            release_callback: std::ptr::null(),
            log_message_callback: None,
            // Not `eAllowOTA`: nothing is downloaded behind the player's back.
            flags: 0,
            features_to_load: std::ptr::null(),
            num_features_to_load: 0,
            application_id: 0,
            engine: 0,
            engine_version: std::ptr::null(),
            project_id: std::ptr::null(),
            render_api: 1,
        }
    }
}

/// `sl::AdapterInfo`.
#[repr(C)]
pub struct AdapterInfo {
    base: Base,
    device_luid: *mut u8,
    device_luid_size: u32,
    vk_physical_device: *mut c_void,
}

/// `sl::ViewportHandle`.
#[repr(C)]
pub struct Viewport {
    base: Base,
    value: u32,
}

impl Viewport {
    pub const fn new(value: u32) -> Viewport {
        Viewport { base: Base::new(VIEWPORT_HANDLE, 1), value }
    }
}

/// `sl::Extent`: the part of a resource to use.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Extent {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
}

/// `sl::Resource`: a Direct3D 12 texture and the state it will be in when
/// Streamline uses it.
#[repr(C)]
pub struct Resource {
    base: Base,
    /// `sl::ResourceType`: 0 is `eTex2d`.
    kind: u8,
    native: *mut c_void,
    memory: *mut c_void,
    view: *mut c_void,
    state: u32,
    width: u32,
    height: u32,
    native_format: u32,
    mip_levels: u32,
    array_layers: u32,
    gpu_virtual_address: u64,
    flags: u32,
    usage: u32,
    internal_flags: u16,
    reserved: u16,
}

impl Resource {
    /// A 2D texture `native` (an `ID3D12Resource*`) in D3D12 resource state `state`.
    pub fn texture(native: *mut c_void, state: u32) -> Resource {
        Resource {
            base: Base::new(RESOURCE, 1),
            kind: 0,
            native,
            memory: std::ptr::null_mut(),
            view: std::ptr::null_mut(),
            state,
            width: 0,
            height: 0,
            native_format: 0,
            mip_levels: 0,
            array_layers: 0,
            gpu_virtual_address: 0,
            flags: 0,
            usage: 0,
            internal_flags: 0,
            reserved: 0,
        }
    }
}

/// `sl::ResourceLifecycle`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Lifecycle {
    /// The resource may change right after the tag: Streamline copies it with
    /// the command list given.
    OnlyValidNow = 0,
}

/// `sl::ResourceTag`.
#[repr(C)]
pub struct ResourceTag {
    base: Base,
    resource: *mut Resource,
    kind: u32,
    lifecycle: u32,
    extent: Extent,
}

impl ResourceTag {
    /// Tags `resource` (which must outlive the call that is given the tag) as buffer type `kind`.
    pub fn new(resource: &mut Resource, kind: u32, lifecycle: Lifecycle, extent: Extent) -> ResourceTag {
        ResourceTag { base: Base::new(RESOURCE_TAG, 1), resource, kind, lifecycle: lifecycle as u32, extent }
    }
}

/// `sl::float4x4`: rows of four floats.
pub type Matrix = [[f32; 4]; 4];

/// A matrix of values not given.
pub const UNSET_MATRIX: Matrix = [[INVALID_FLOAT; 4]; 4];

/// `sl::Constants`, version 2. [`Constants::unset`] holds what the C++
/// constructor holds: every number "invalid" until it is set.
#[repr(C)]
pub struct Constants {
    base: Base,
    pub camera_view_to_clip: Matrix,
    pub clip_to_camera_view: Matrix,
    pub clip_to_lens_clip: Matrix,
    pub clip_to_prev_clip: Matrix,
    pub prev_clip_to_clip: Matrix,
    pub jitter_offset: [f32; 2],
    pub mvec_scale: [f32; 2],
    pub camera_pinhole_offset: [f32; 2],
    pub camera_pos: [f32; 3],
    pub camera_up: [f32; 3],
    pub camera_right: [f32; 3],
    pub camera_fwd: [f32; 3],
    pub camera_near: f32,
    pub camera_far: f32,
    pub camera_fov: f32,
    pub camera_aspect_ratio: f32,
    pub motion_vectors_invalid_value: f32,
    pub depth_inverted: u8,
    pub camera_motion_included: u8,
    pub motion_vectors_3d: u8,
    pub reset: u8,
    pub orthographic_projection: u8,
    pub motion_vectors_dilated: u8,
    pub motion_vectors_jittered: u8,
    pub min_relative_linear_depth_object_separation: f32,
}

impl Constants {
    pub fn unset() -> Constants {
        Constants {
            base: Base::new(CONSTANTS, 2),
            camera_view_to_clip: UNSET_MATRIX,
            clip_to_camera_view: UNSET_MATRIX,
            clip_to_lens_clip: UNSET_MATRIX,
            clip_to_prev_clip: UNSET_MATRIX,
            prev_clip_to_clip: UNSET_MATRIX,
            jitter_offset: [INVALID_FLOAT; 2],
            mvec_scale: [INVALID_FLOAT; 2],
            camera_pinhole_offset: [INVALID_FLOAT; 2],
            camera_pos: [INVALID_FLOAT; 3],
            camera_up: [INVALID_FLOAT; 3],
            camera_right: [INVALID_FLOAT; 3],
            camera_fwd: [INVALID_FLOAT; 3],
            camera_near: INVALID_FLOAT,
            camera_far: INVALID_FLOAT,
            camera_fov: INVALID_FLOAT,
            camera_aspect_ratio: INVALID_FLOAT,
            motion_vectors_invalid_value: INVALID_FLOAT,
            depth_inverted: INVALID,
            camera_motion_included: INVALID,
            motion_vectors_3d: INVALID,
            reset: INVALID,
            orthographic_projection: FALSE,
            motion_vectors_dilated: FALSE,
            motion_vectors_jittered: FALSE,
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

/// `sl::DLSSGMode`.
pub const DLSSG_OFF: u32 = 0;
pub const DLSSG_ON: u32 = 1;

/// `sl::DLSSGFlags`.
pub const DLSSG_RETAIN_RESOURCES_WHEN_OFF: u32 = 1 << 3;

/// `sl::DLSSGOptions`, version 5.
#[repr(C)]
pub struct DlssgOptions {
    base: Base,
    pub mode: u32,
    pub num_frames_to_generate: u32,
    pub flags: u32,
    pub dynamic_res_width: u32,
    pub dynamic_res_height: u32,
    pub num_back_buffers: u32,
    pub mvec_depth_width: u32,
    pub mvec_depth_height: u32,
    pub color_width: u32,
    pub color_height: u32,
    pub color_buffer_format: u32,
    pub mvec_buffer_format: u32,
    pub depth_buffer_format: u32,
    pub hud_less_buffer_format: u32,
    pub ui_buffer_format: u32,
    pub on_error_callback: *const c_void,
    reserved15: u8,
    pub queue_parallelism_mode: u32,
    pub enable_user_interface_recomposition: u8,
    pub dynamic_target_frame_rate: f32,
}

impl DlssgOptions {
    pub fn new() -> DlssgOptions {
        DlssgOptions {
            base: Base::new(DLSSG_OPTIONS, 5),
            mode: DLSSG_OFF,
            num_frames_to_generate: 1,
            flags: 0,
            dynamic_res_width: 0,
            dynamic_res_height: 0,
            num_back_buffers: 0,
            mvec_depth_width: 0,
            mvec_depth_height: 0,
            color_width: 0,
            color_height: 0,
            color_buffer_format: 0,
            mvec_buffer_format: 0,
            depth_buffer_format: 0,
            hud_less_buffer_format: 0,
            ui_buffer_format: 0,
            on_error_callback: std::ptr::null(),
            reserved15: INVALID,
            queue_parallelism_mode: 0,
            enable_user_interface_recomposition: FALSE,
            dynamic_target_frame_rate: 0.0,
        }
    }
}

/// `sl::DLSSGState`, version 4: what DLSS-G says of itself.
#[repr(C)]
pub struct DlssgState {
    base: Base,
    pub estimated_vram_usage_in_bytes: u64,
    /// `sl::DLSSGStatus`, a set of failure bits; 0 is `eOk`.
    pub status: u32,
    pub min_width_or_height: u32,
    /// Frames presented since the last call that asked.
    pub num_frames_actually_presented: u32,
    pub num_frames_to_generate_max: u32,
    reserved4: u8,
    pub is_vsync_support_available: u8,
    pub inputs_processing_completion_fence: *mut c_void,
    pub last_present_inputs_processing_completion_fence_value: u64,
    pub is_dynamic_mfg_supported: u8,
}

impl DlssgState {
    pub fn new() -> DlssgState {
        DlssgState {
            base: Base::new(DLSSG_STATE, 4),
            estimated_vram_usage_in_bytes: 0,
            status: 0,
            min_width_or_height: 0,
            num_frames_actually_presented: 0,
            num_frames_to_generate_max: 0,
            reserved4: 0,
            is_vsync_support_available: 0,
            inputs_processing_completion_fence: std::ptr::null_mut(),
            last_present_inputs_processing_completion_fence_value: 0,
            is_dynamic_mfg_supported: 0,
        }
    }
}

/// `sl::ReflexMode`.
pub const REFLEX_LOW_LATENCY: u32 = 1;

/// `sl::ReflexOptions`.
#[repr(C)]
pub struct ReflexOptions {
    base: Base,
    pub mode: u32,
    pub frame_limit_us: u32,
    pub use_markers_to_optimize: bool,
    pub virtual_key: u16,
    pub id_thread: u32,
}

impl ReflexOptions {
    pub fn new(mode: u32) -> ReflexOptions {
        ReflexOptions {
            base: Base::new(REFLEX_OPTIONS, 1),
            mode,
            frame_limit_us: 0,
            use_markers_to_optimize: false,
            virtual_key: 0,
            id_thread: 0,
        }
    }
}

/// `sl::PCLMarker`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Marker {
    SimulationStart = 0,
    SimulationEnd = 1,
    RenderSubmitStart = 2,
    RenderSubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
}

/// Streamline's guide (2.10) says `slGetNewFrameToken` is not thread safe, and its tokens are few objects
/// used in turn: a token made on one thread can name another frame by the time a second thread has made its
/// own. The tokens here are made on the title's recording threads (the upscale's constants and tags), on the
/// presenting one (markers) and on the one that composes, so one is made and used at a time. A second
/// `slSetConstants` in a frame (`eErrorDuplicatedConstants`), a present Streamline skips as "out of order" or
/// for a mutex it "couldn't lock" came from tokens made across threads. Taken last: nothing of ours is
/// taken while it is held, and the sleep (which blocks) is called after the token is let go.
static TOKENS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A frame token and the lock that keeps another from being made while this one is used.
pub struct Token {
    token: FrameToken,
    _held: std::sync::MutexGuard<'static, ()>,
}

impl Token {
    /// The token by itself, for a call that blocks (the sleep): another may be made from here on.
    pub fn let_go(self) -> FrameToken {
        self.token
    }
}

impl std::ops::Deref for Token {
    type Target = FrameToken;
    fn deref(&self) -> &FrameToken {
        &self.token
    }
}

/// `sl::FrameToken`: an object Streamline owns; the pointer is what every
/// call takes by reference.
#[derive(Clone, Copy)]
pub struct FrameToken(*mut c_void);

// SAFETY: the token is Streamline's, valid for the frame it names and for its
// few frames after. The calls that take it are made while [`Token`] holds
// [`TOKENS`] (the one that makes tokens is not thread safe, see there).
unsafe impl Send for FrameToken {}
// SAFETY: as above.
unsafe impl Sync for FrameToken {}

type InitFn = unsafe extern "C" fn(*const Preferences, u64) -> i32;
type SetDeviceFn = unsafe extern "C" fn(*mut c_void) -> i32;
type SupportedFn = unsafe extern "C" fn(u32, *const AdapterInfo) -> i32;
type FeatureFn = unsafe extern "C" fn(u32, *const c_char, *mut *mut c_void) -> i32;
type TokenFn = unsafe extern "C" fn(*mut *mut c_void, *const u32) -> i32;
type TagFn = unsafe extern "C" fn(*const c_void, *const Viewport, *const ResourceTag, u32, *mut c_void) -> i32;
type ConstantsFn = unsafe extern "C" fn(*const Constants, *const c_void, *const Viewport) -> i32;
type UpgradeFn = unsafe extern "C" fn(*mut *mut c_void) -> i32;
type GetStateFn = unsafe extern "C" fn(*const Viewport, *mut DlssgState, *const DlssgOptions) -> i32;
type SetOptionsFn = unsafe extern "C" fn(*const Viewport, *const DlssgOptions) -> i32;
type ReflexOptionsFn = unsafe extern "C" fn(*const ReflexOptions) -> i32;
type SleepFn = unsafe extern "C" fn(*const c_void) -> i32;
type MarkerFn = unsafe extern "C" fn(u32, *const c_void) -> i32;

/// The functions of a loaded `sl.interposer.dll`, and, after
/// [`Sl::resolve_features`], those of its features.
pub struct Sl {
    init: InitFn,
    set_d3d_device: SetDeviceFn,
    is_feature_supported: SupportedFn,
    get_feature_function: FeatureFn,
    get_new_frame_token: TokenFn,
    set_tag_for_frame: TagFn,
    set_constants: ConstantsFn,
    upgrade_interface: UpgradeFn,
    features: Option<Features>,
}

struct Features {
    dlssg_get_state: GetStateFn,
    dlssg_set_options: SetOptionsFn,
    reflex_set_options: ReflexOptionsFn,
    reflex_sleep: SleepFn,
    pcl_set_marker: MarkerFn,
}

// SAFETY: function pointers into a DLL that stays loaded for the process's life.
unsafe impl Send for Sl {}
// SAFETY: as above; the calls that Streamline says are not thread safe are
// made by `fg.rs` under its lock.
unsafe impl Sync for Sl {}

/// A function pointer of type `F` from an export's address.
///
/// # Safety
/// `address` is the address of a function with the signature `F`.
unsafe fn function<F: Copy>(address: *mut c_void) -> F {
    assert_eq!(size_of::<F>(), size_of::<*mut c_void>(), "a function pointer");
    // SAFETY: as the caller promises, and the sizes are equal.
    unsafe { std::mem::transmute_copy(&address) }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

impl Sl {
    /// Loads `sl.interposer.dll` from `dir` and finds its core functions.
    ///
    /// # Safety
    /// `dir` must hold NVIDIA's Streamline DLLs of the version the headers are
    /// of (`scripts/streamline/fetch.sh` checks their signatures); loading
    /// runs the DLL's start code.
    pub unsafe fn load(dir: &Path) -> Result<Sl, String> {
        let dll = dir.join("sl.interposer.dll");
        let path = wide(&dll);
        // SAFETY: a NUL-terminated absolute path; the flag makes the DLL's own
        // folder part of the search for the DLLs it needs.
        let module: HMODULE = unsafe { LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() {
            return Err(format!("{} did not load (error {})", dll.display(), std::io::Error::last_os_error()));
        }
        macro_rules! find {
            ($name:literal) => {{
                // SAFETY: the module is loaded; the name is NUL-terminated.
                let found = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) };
                match found {
                    // SAFETY: the DLL's export has the signature of the header.
                    Some(f) => unsafe { function(f as usize as *mut c_void) },
                    None => return Err(format!("sl.interposer.dll has no {}", $name)),
                }
            }};
        }
        Ok(Sl {
            init: find!("slInit"),
            set_d3d_device: find!("slSetD3DDevice"),
            is_feature_supported: find!("slIsFeatureSupported"),
            get_feature_function: find!("slGetFeatureFunction"),
            get_new_frame_token: find!("slGetNewFrameToken"),
            set_tag_for_frame: find!("slSetTagForFrame"),
            set_constants: find!("slSetConstants"),
            upgrade_interface: find!("slUpgradeInterface"),
            features: None,
        })
    }

    /// `slInit`.
    ///
    /// # Safety
    /// Every pointer in `pref` must stay valid for the process's life (Streamline may keep them).
    pub unsafe fn init(&self, pref: &Preferences) -> SlResult {
        // SAFETY: as the caller promises; not thread safe, called once.
        SlResult(unsafe { (self.init)(pref, SDK_VERSION) })
    }

    /// `slSetD3DDevice`.
    ///
    /// # Safety
    /// `device` is a live `ID3D12Device*`.
    pub unsafe fn set_d3d_device(&self, device: *mut c_void) -> SlResult {
        // SAFETY: as the caller promises.
        SlResult(unsafe { (self.set_d3d_device)(device) })
    }

    /// `slIsFeatureSupported` for the adapter with `luid`.
    pub fn is_feature_supported(&self, feature: u32, luid: &mut [u8; 8]) -> SlResult {
        let info = AdapterInfo {
            base: Base::new(ADAPTER_INFO, 1),
            device_luid: luid.as_mut_ptr(),
            device_luid_size: 8,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: a structure of the header's layout, alive through the call.
        SlResult(unsafe { (self.is_feature_supported)(feature, &info) })
    }

    /// Finds the functions of DLSS-G, Reflex and PC latency (after the device is set).
    pub fn resolve_features(&mut self) -> Result<(), String> {
        macro_rules! feature {
            ($feature:expr, $name:literal) => {{
                let mut f: *mut c_void = std::ptr::null_mut();
                // SAFETY: a NUL-terminated name and a slot for the pointer.
                let r = SlResult(unsafe { (self.get_feature_function)($feature, concat!($name, "\0").as_ptr().cast(), &mut f) });
                if !r.is_ok() || f.is_null() {
                    return Err(format!("{} not found: {r}", $name));
                }
                // SAFETY: the function Streamline hands out has the signature of the header.
                unsafe { function(f) }
            }};
        }
        self.features = Some(Features {
            dlssg_get_state: feature!(FEATURE_DLSS_G, "slDLSSGGetState"),
            dlssg_set_options: feature!(FEATURE_DLSS_G, "slDLSSGSetOptions"),
            reflex_set_options: feature!(FEATURE_REFLEX, "slReflexSetOptions"),
            reflex_sleep: feature!(FEATURE_REFLEX, "slReflexSleep"),
            pcl_set_marker: feature!(FEATURE_PCL, "slPCLSetMarker"),
        });
        Ok(())
    }

    fn features(&self) -> Result<&Features, SlResult> {
        // eErrorFeatureMissing
        self.features.as_ref().ok_or(SlResult(31))
    }

    /// `slUpgradeInterface`: `*interface` becomes Streamline's proxy of the
    /// interface it was.
    ///
    /// # Safety
    /// `*interface` is a live COM interface pointer of a kind Streamline proxies, upgraded
    /// right after it was made.
    pub unsafe fn upgrade_interface(&self, interface: &mut *mut c_void) -> SlResult {
        // SAFETY: as the caller promises.
        SlResult(unsafe { (self.upgrade_interface)(interface) })
    }

    /// `slGetNewFrameToken` for frame `index`, with [`TOKENS`] held: the caller makes its calls with
    /// the token (constants, tags, markers) and drops it, nothing else is waited for meanwhile.
    pub fn new_frame_token(&self, index: u32) -> Result<Token, SlResult> {
        let held = TOKENS.lock().unwrap_or_else(|e| e.into_inner());
        let mut token: *mut c_void = std::ptr::null_mut();
        // SAFETY: a slot for the pointer and a frame index that lives through the call.
        let r = SlResult(unsafe { (self.get_new_frame_token)(&mut token, &index) });
        if r.is_ok() && !token.is_null() { Ok(Token { token: FrameToken(token), _held: held }) } else { Err(r) }
    }

    /// `slSetTagForFrame`.
    ///
    /// # Safety
    /// The resources the tags point at are live `ID3D12Resource`s in the states given; `list` is the open
    /// `ID3D12GraphicsCommandList*` that tags with [`Lifecycle::OnlyValidNow`] are copied in (null if none is).
    pub unsafe fn set_tags(&self, token: FrameToken, tags: &[ResourceTag], list: *mut c_void) -> SlResult {
        let viewport = Viewport::new(0);
        // SAFETY: as the caller promises; the viewport lives through the call.
        SlResult(unsafe { (self.set_tag_for_frame)(token.0, &viewport, tags.as_ptr(), tags.len() as u32, list) })
    }

    /// `slSetConstants`.
    pub fn set_constants(&self, constants: &Constants, token: FrameToken) -> SlResult {
        let viewport = Viewport::new(0);
        // SAFETY: structures of the header's layout, alive through the call.
        SlResult(unsafe { (self.set_constants)(constants, token.0, &viewport) })
    }

    /// `slDLSSGGetState`, without a request for the memory estimate.
    pub fn dlssg_state(&self) -> Result<DlssgState, SlResult> {
        let f = self.features()?;
        let mut state = DlssgState::new();
        let viewport = Viewport::new(0);
        // SAFETY: structures of the header's layout; no options.
        let r = SlResult(unsafe { (f.dlssg_get_state)(&viewport, &mut state, std::ptr::null()) });
        if r.is_ok() { Ok(state) } else { Err(r) }
    }

    /// `slDLSSGSetOptions`.
    pub fn dlssg_set_options(&self, options: &DlssgOptions) -> SlResult {
        match self.features() {
            Ok(f) => {
                let viewport = Viewport::new(0);
                // SAFETY: structures of the header's layout, alive through the call.
                SlResult(unsafe { (f.dlssg_set_options)(&viewport, options) })
            }
            Err(r) => r,
        }
    }

    /// `slReflexSetOptions`.
    pub fn reflex_set_options(&self, options: &ReflexOptions) -> SlResult {
        match self.features() {
            // SAFETY: a structure of the header's layout, alive through the call.
            Ok(f) => SlResult(unsafe { (f.reflex_set_options)(options) }),
            Err(r) => r,
        }
    }

    /// `slReflexSleep`.
    pub fn reflex_sleep(&self, token: FrameToken) -> SlResult {
        match self.features() {
            // SAFETY: a token of Streamline's.
            Ok(f) => SlResult(unsafe { (f.reflex_sleep)(token.0) }),
            Err(r) => r,
        }
    }

    /// `slPCLSetMarker`.
    pub fn pcl_marker(&self, marker: Marker, token: FrameToken) -> SlResult {
        match self.features() {
            // SAFETY: a token of Streamline's.
            Ok(f) => SlResult(unsafe { (f.pcl_set_marker)(marker as u32, token.0) }),
            Err(r) => r,
        }
    }
}

/// Warnings of Streamline that tell of no fault of ours or of the PC, seen in
/// a play session of 14 minutes (124 lines): the plugin we do not use, which it
/// skips; advice on how the host should call it; what it corrects itself (a
/// backbuffer extent we do not give, the alignment of a clone it makes); and
/// its own timer reset after a long frame, which the freeze watchdog reports
/// with its cause. A warning not listed here stays a warning.
const HARMLESS: [&str; 5] = [
    "Ignoring plugin 'sl.dlss' since it is was not requested",
    "must be synchronized with the present thread",
    "Invalid backbuffer resource extent, IF optionally specified",
    "unsupported alignment that is being overridden",
    "Frame rate over 100.00ms, reseting frame timer",
];

/// The level a Streamline log line keeps in our log.
#[derive(Debug, PartialEq)]
pub(crate) enum Told {
    Error,
    Warn,
    /// A line of no fault.
    Debug,
}

pub(crate) fn told(kind: u32, line: &str) -> Told {
    match kind {
        LOG_ERROR => Told::Error,
        LOG_WARN if HARMLESS.iter().any(|h| line.contains(h)) => Told::Debug,
        LOG_WARN => Told::Warn,
        _ => Told::Debug,
    }
}

/// Streamline's log lines in our log: its errors as errors, its warnings as
/// warnings (those of no fault, [`HARMLESS`], and the rest for debugging).
pub extern "C" fn log_to_tracing(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: Streamline passes a NUL-terminated line, valid for the call.
    let line = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let line = line.trim_end();
    match told(kind, line) {
        Told::Error => tracing::error!(id = "E-GPU-FG-SL-STREAMLINE", "Streamline: {line}"),
        Told::Warn => tracing::warn!(id = "E-GPU-FG-SL-STREAMLINE", "Streamline: {line}"),
        Told::Debug => tracing::debug!("Streamline: {line}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn only_streamlines_real_faults_are_warnings() {
        assert_eq!(told(LOG_WARN, "Ignoring plugin 'sl.dlss' since it is was not requested by the host"), Told::Debug);
        assert_eq!(told(LOG_WARN, "Out of order frame - will skip the present."), Told::Warn);
        assert_eq!(told(LOG_ERROR, "Frame rate over 100.00ms, reseting frame timer"), Told::Error);
    }

    /// Sizes and offsets as a C++ compiler (MSVC, x64) prints them for the
    /// 2.14.16 headers: the layout the DLLs read.
    #[test]
    fn structures_have_the_layout_of_the_headers() {
        assert_eq!(size_of::<Base>(), 32);
        assert_eq!(offset_of!(Base, kind), 8);
        assert_eq!(offset_of!(Base, version), 24);

        assert_eq!(size_of::<Preferences>(), 144);
        assert_eq!(offset_of!(Preferences, show_console), 32);
        assert_eq!(offset_of!(Preferences, log_level), 36);
        assert_eq!(offset_of!(Preferences, paths_to_plugins), 40);
        assert_eq!(offset_of!(Preferences, num_paths_to_plugins), 48);
        assert_eq!(offset_of!(Preferences, path_to_logs_and_data), 56);
        assert_eq!(offset_of!(Preferences, log_message_callback), 80);
        assert_eq!(offset_of!(Preferences, flags), 88);
        assert_eq!(offset_of!(Preferences, features_to_load), 96);
        assert_eq!(offset_of!(Preferences, num_features_to_load), 104);
        assert_eq!(offset_of!(Preferences, application_id), 108);
        assert_eq!(offset_of!(Preferences, engine), 112);
        assert_eq!(offset_of!(Preferences, engine_version), 120);
        assert_eq!(offset_of!(Preferences, project_id), 128);
        assert_eq!(offset_of!(Preferences, render_api), 136);

        assert_eq!(size_of::<Resource>(), 112);
        assert_eq!(offset_of!(Resource, kind), 32);
        assert_eq!(offset_of!(Resource, native), 40);
        assert_eq!(offset_of!(Resource, state), 64);
        assert_eq!(offset_of!(Resource, gpu_virtual_address), 88);
        assert_eq!(offset_of!(Resource, internal_flags), 104);

        assert_eq!(size_of::<ResourceTag>(), 64);
        assert_eq!(offset_of!(ResourceTag, resource), 32);
        assert_eq!(offset_of!(ResourceTag, kind), 40);
        assert_eq!(offset_of!(ResourceTag, lifecycle), 44);
        assert_eq!(offset_of!(ResourceTag, extent), 48);
        assert_eq!(size_of::<Extent>(), 16);

        assert_eq!(size_of::<Viewport>(), 40);
        assert_eq!(offset_of!(Viewport, value), 32);
        assert_eq!(size_of::<AdapterInfo>(), 56);
        assert_eq!(offset_of!(AdapterInfo, device_luid_size), 40);
        assert_eq!(offset_of!(AdapterInfo, vk_physical_device), 48);

        assert_eq!(size_of::<Constants>(), 456);
        assert_eq!(offset_of!(Constants, camera_view_to_clip), 32);
        assert_eq!(offset_of!(Constants, clip_to_camera_view), 96);
        assert_eq!(offset_of!(Constants, clip_to_lens_clip), 160);
        assert_eq!(offset_of!(Constants, clip_to_prev_clip), 224);
        assert_eq!(offset_of!(Constants, prev_clip_to_clip), 288);
        assert_eq!(offset_of!(Constants, jitter_offset), 352);
        assert_eq!(offset_of!(Constants, mvec_scale), 360);
        assert_eq!(offset_of!(Constants, camera_pinhole_offset), 368);
        assert_eq!(offset_of!(Constants, camera_pos), 376);
        assert_eq!(offset_of!(Constants, camera_up), 388);
        assert_eq!(offset_of!(Constants, camera_right), 400);
        assert_eq!(offset_of!(Constants, camera_fwd), 412);
        assert_eq!(offset_of!(Constants, camera_near), 424);
        assert_eq!(offset_of!(Constants, camera_far), 428);
        assert_eq!(offset_of!(Constants, camera_fov), 432);
        assert_eq!(offset_of!(Constants, camera_aspect_ratio), 436);
        assert_eq!(offset_of!(Constants, motion_vectors_invalid_value), 440);
        assert_eq!(offset_of!(Constants, depth_inverted), 444);
        assert_eq!(offset_of!(Constants, camera_motion_included), 445);
        assert_eq!(offset_of!(Constants, reset), 447);
        assert_eq!(offset_of!(Constants, motion_vectors_jittered), 450);
        assert_eq!(offset_of!(Constants, min_relative_linear_depth_object_separation), 452);

        assert_eq!(size_of::<DlssgOptions>(), 120);
        assert_eq!(offset_of!(DlssgOptions, mode), 32);
        assert_eq!(offset_of!(DlssgOptions, num_frames_to_generate), 36);
        assert_eq!(offset_of!(DlssgOptions, flags), 40);
        assert_eq!(offset_of!(DlssgOptions, num_back_buffers), 52);
        assert_eq!(offset_of!(DlssgOptions, mvec_depth_width), 56);
        assert_eq!(offset_of!(DlssgOptions, color_buffer_format), 72);
        assert_eq!(offset_of!(DlssgOptions, ui_buffer_format), 88);
        assert_eq!(offset_of!(DlssgOptions, on_error_callback), 96);
        assert_eq!(offset_of!(DlssgOptions, reserved15), 104);
        assert_eq!(offset_of!(DlssgOptions, queue_parallelism_mode), 108);
        assert_eq!(offset_of!(DlssgOptions, enable_user_interface_recomposition), 112);
        assert_eq!(offset_of!(DlssgOptions, dynamic_target_frame_rate), 116);

        assert_eq!(size_of::<DlssgState>(), 88);
        assert_eq!(offset_of!(DlssgState, estimated_vram_usage_in_bytes), 32);
        assert_eq!(offset_of!(DlssgState, status), 40);
        assert_eq!(offset_of!(DlssgState, num_frames_actually_presented), 48);
        assert_eq!(offset_of!(DlssgState, num_frames_to_generate_max), 52);
        assert_eq!(offset_of!(DlssgState, is_vsync_support_available), 57);
        assert_eq!(offset_of!(DlssgState, inputs_processing_completion_fence), 64);
        assert_eq!(offset_of!(DlssgState, is_dynamic_mfg_supported), 80);

        assert_eq!(size_of::<ReflexOptions>(), 48);
        assert_eq!(offset_of!(ReflexOptions, frame_limit_us), 36);
        assert_eq!(offset_of!(ReflexOptions, use_markers_to_optimize), 40);
        assert_eq!(offset_of!(ReflexOptions, virtual_key), 42);
        assert_eq!(offset_of!(ReflexOptions, id_thread), 44);
    }

    /// The type GUIDs and versions the C++ compiler printed (a DLL
    /// refuses a structure whose type or version it does not know).
    #[test]
    fn structures_name_their_types() {
        let k = |t: StructType| (t.data1, t.data2, t.data3, u64::from_be_bytes(t.data4));
        assert_eq!(k(Preferences::new().base.kind), (0x1ca1_0965, 0xbf8e, 0x432b, 0x8da1_6716_d879_fb14));
        assert_eq!(k(Resource::texture(std::ptr::null_mut(), 0).base.kind), (0x3a9d_70cf, 0x2418, 0x4b72, 0x8391_13f8_721c_7261));
        assert_eq!(k(Viewport::new(0).base.kind), (0x171b_6435, 0x9b3c, 0x4fc8, 0x9994_fbe5_2569_aaa4));
        assert_eq!(k(Constants::unset().base.kind), (0xdcd3_5ad7, 0x4e4a, 0x4bad, 0xa90c_e0c4_9eb2_3afe));
        assert_eq!(k(DlssgOptions::new().base.kind), (0xfac5_f1cb, 0x2dfd, 0x4f36, 0xa1e6_3a9e_8652_56c5));
        assert_eq!(k(DlssgState::new().base.kind), (0xcc8a_c8e1, 0xa179, 0x44f5, 0x97fa_e741_12f9_bc61));
        assert_eq!(k(ReflexOptions::new(0).base.kind), (0xf03a_f81a, 0x6d0b, 0x4902, 0xa651_c496_5e21_5434));
        assert_eq!(k(ADAPTER_INFO), (0x0677_315f, 0xa746, 0x4492, 0x9f42_cb61_42c9_c3d4));
        assert_eq!(k(RESOURCE_TAG), (0x4c6a_5aad, 0xb445, 0x496c, 0x87ff_1af3_845b_e653));
        assert_eq!(Constants::unset().base.version, 2);
        assert_eq!(DlssgOptions::new().base.version, 5);
        assert_eq!(DlssgState::new().base.version, 4);
    }

    #[test]
    fn results_have_names() {
        assert_eq!(SlResult(0).name(), "eOk");
        assert_eq!(SlResult(4).name(), "eErrorOSDisabledHWS");
        assert_eq!(SlResult(39).name(), "eWarnOutOfVRAM");
        assert_eq!(SlResult(40).name(), "unknown");
        assert_eq!(SlResult(-1).name(), "unknown");
        assert_eq!(SDK_VERSION, 0x0002_000e_0010_fedc);
    }
}
