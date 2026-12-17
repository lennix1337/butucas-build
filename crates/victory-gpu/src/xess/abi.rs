//! C ABI subset of Intel XeSS SDK v3.0.2 (tag 8fe81bd):
//! inc/xess_fg/xefg_swapchain{,_d3d12}.h and inc/xell/xell{,_d3d12}.h.
//! The SDK's structures use pack(8); its enums occupy four bytes.

use std::ffi::{CStr, c_char, c_void};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_DESC1;
use windows::core::GUID;
use windows_sys::Win32::Foundation::HMODULE;

pub(super) type Handle = *mut c_void;
type Ptr = *mut c_void;
type ResultCode = i32;

pub(super) const INVERTED_DEPTH: u32 = 1;
pub(super) const UNTIL_NEXT_PRESENT: u32 = 0;
pub(super) const ONLY_NOW: u32 = 1;
pub(super) const HUDLESS: u32 = 0;
pub(super) const DEPTH: u32 = 1;
pub(super) const MOTION: u32 = 2;
pub(super) const UI: u32 = 3;

#[repr(C)]
#[derive(Default)]
pub(super) struct Version {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
    pub reserved: u16,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct InitParams {
    pub application_swapchain: Ptr,
    pub flags: u32,
    pub max_interpolated: u32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
    pub buffer_heap: Ptr,
    pub buffer_offset: u64,
    pub texture_heap: Ptr,
    pub texture_offset: u64,
    pub pipeline_library: Ptr,
    pub ui_mode: u32,
}

#[repr(C)]
pub(super) struct ResourceData {
    pub kind: u32,
    pub validity: u32,
    pub base: [u32; 2],
    pub size: [u32; 2],
    pub resource: Ptr,
    pub state: i32,
}

#[repr(C)]
pub(super) struct FrameConstants {
    pub view: [[f32; 4]; 4],
    pub projection: [[f32; 4]; 4],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub reset_history: u32,
    pub frame_ms: f32,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Properties {
    pub descriptors: u32,
    pub buffer_heap_size: u64,
    pub texture_heap_size: u64,
    pub constant_buffer_size: u64,
    pub max_interpolations: u32,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct PresentStatus {
    pub frames_presented: u32,
    pub fg_result: i32,
    pub fg_enabled: u32,
}

#[repr(C)]
pub(super) struct SleepParams {
    pub minimum_interval_us: u32,
    // bLowLatencyMode is the first bit of the second uint32_t; boost is unsupported.
    pub flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<Version>() == 8);
    assert!(std::mem::size_of::<InitParams>() == 72);
    assert!(std::mem::offset_of!(InitParams, ui_mode) == 64);
    assert!(std::mem::size_of::<ResourceData>() == 40);
    assert!(std::mem::offset_of!(ResourceData, resource) == 24);
    assert!(std::mem::offset_of!(ResourceData, state) == 32);
    assert!(std::mem::size_of::<FrameConstants>() == 152);
    assert!(std::mem::size_of::<Properties>() == 40);
    assert!(std::mem::offset_of!(Properties, max_interpolations) == 32);
    assert!(std::mem::size_of::<PresentStatus>() == 12);
    assert!(std::mem::size_of::<SleepParams>() == 8);
};

type Create = unsafe extern "C" fn(Ptr, *mut Handle) -> ResultCode;
type Destroy = unsafe extern "C" fn(Handle) -> ResultCode;
type GetVersion = unsafe extern "C" fn(*mut Version) -> ResultCode;
type GetProperties = unsafe extern "C" fn(Handle, *mut Properties) -> ResultCode;
type Init = unsafe extern "C" fn(Handle, HWND, *const DXGI_SWAP_CHAIN_DESC1, Ptr, Ptr, Ptr, *const InitParams) -> ResultCode;
type GetSwapchain = unsafe extern "C" fn(Handle, *const GUID, *mut Ptr) -> ResultCode;
type TagResource = unsafe extern "C" fn(Handle, Ptr, u32, *const ResourceData) -> ResultCode;
type TagConstants = unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> ResultCode;
type SetU32 = unsafe extern "C" fn(Handle, u32) -> ResultCode;
type GetStatus = unsafe extern "C" fn(Handle, *mut PresentStatus) -> ResultCode;
type SetLatency = unsafe extern "C" fn(Handle, Handle) -> ResultCode;
type FgLog = unsafe extern "C" fn(*const c_char, i32, Ptr);
type SetFgLog = unsafe extern "C" fn(Handle, i32, FgLog, Ptr) -> ResultCode;
type LlLog = unsafe extern "C" fn(*const c_char, i32);
type SetLlLog = unsafe extern "C" fn(Handle, i32, LlLog) -> ResultCode;
type SetSleep = unsafe extern "C" fn(Handle, *const SleepParams) -> ResultCode;
type Marker = unsafe extern "C" fn(Handle, u32, u32) -> ResultCode;

pub(super) struct Api {
    _fg: Library,
    _ll: Library,
    pub create: Create,
    pub destroy: Destroy,
    pub version: GetVersion,
    pub properties: GetProperties,
    pub init: Init,
    pub swapchain: GetSwapchain,
    pub tag_resource: TagResource,
    pub tag_constants: TagConstants,
    pub set_enabled: SetU32,
    pub set_present_id: SetU32,
    pub last_status: GetStatus,
    pub set_latency: SetLatency,
    pub set_ui: SetU32,
    pub fg_log: SetFgLog,
    pub ll_create: Create,
    pub ll_destroy: Destroy,
    pub ll_version: GetVersion,
    pub ll_set_sleep: SetSleep,
    pub ll_sleep: SetU32,
    pub ll_marker: Marker,
    pub ll_log: SetLlLog,
}

struct Library(HMODULE);

// SAFETY: these are owned Windows module handles; the exports are immutable.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: balances the reference taken in open.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

impl Library {
    fn open(path: &Path) -> Result<Self, String> {
        use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: absolute NUL-terminated path; dependency search is restricted to its folder and System32.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            Err(format!("{}: {}", path.display(), std::io::Error::last_os_error()))
        } else {
            Ok(Self(module))
        }
    }

    fn export(&self, name: &CStr) -> Result<*const c_void, String> {
        // SAFETY: loaded module and NUL-terminated symbol.
        unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(self.0, name.as_ptr().cast()) }
            .map(|f| f as *const c_void).ok_or_else(|| format!("missing XeSS export {}", name.to_string_lossy()))
    }
}

// Pin the exact SDK 3.0.2 binaries from intel/xess tag v3.0.2 (8fe81bd),
// independently of their reported API version. Trusting a caller-selected
// DLL or merely checking its exports would run arbitrary code before any
// version check. Keep the read handles open across both loads to deny file
// replacement/write between verification and loading.
fn verified(path: &Path, length: u64, expected: [u8; 32]) -> Result<(PathBuf, File), String> {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
    let mut file = OpenOptions::new().read(true).share_mode(1).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if file.metadata().map_err(|e| e.to_string())?.len() != length {
        return Err(format!("{}: not the SDK 3.0.2 binary (length)", path.display()));
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hash = [0u8; 32];
    // SAFETY: the SHA-256 algorithm pseudo-handle is supplied by Windows;
    // the byte buffer and fixed-size output live for this call.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, bytes.as_ptr(), bytes.len() as u32, hash.as_mut_ptr(), hash.len() as u32) };
    if status != 0 || hash != expected {
        return Err(format!("{}: not the SDK 3.0.2 binary (SHA-256)", path.display()));
    }
    crate::streamline::verify_signature(&path)?;
    Ok((path, file))
}

impl Api {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let (ll_path, _ll_file) = verified(&dir.join("libxell.dll"), 415_368, [0xd2, 0x03, 0x0d, 0xcd, 0x69, 0x4f, 0xda, 0x8f, 0x2e, 0xc7, 0xe0, 0x44, 0xb1, 0x3e, 0x6d, 0xb8, 0xf0, 0xb5, 0x6d, 0x4b, 0xa9, 0x11, 0x3a, 0x5e, 0xfa, 0xd3, 0x34, 0xe3, 0xf3, 0xde, 0xd8, 0xc7])?;
        let (fg_path, _fg_file) = verified(&dir.join("libxess_fg.dll"), 22_957_432, [0xec, 0x5e, 0x0c, 0x65, 0xe0, 0x75, 0x57, 0x0c, 0x6e, 0xde, 0x72, 0x61, 0x8b, 0xb6, 0x66, 0xd0, 0xbe, 0x0c, 0x2e, 0x10, 0xb2, 0xea, 0x97, 0x62, 0xc0, 0xfe, 0x8c, 0xb8, 0xe3, 0x75, 0xab, 0x27])?;
        let ll = Library::open(&ll_path)?;
        let fg = Library::open(&fg_path)?;
        macro_rules! get {
            ($lib:ident, $name:literal, $ty:ty) => {
                // SAFETY: exact v3.0.2 C export signature, as declared above.
                unsafe { std::mem::transmute::<*const c_void, $ty>($lib.export($name)?) }
            };
        }
        Ok(Self {
            create: get!(fg, c"xefgSwapChainD3D12CreateContext", Create),
            destroy: get!(fg, c"xefgSwapChainDestroy", Destroy),
            version: get!(fg, c"xefgSwapChainGetVersion", GetVersion),
            properties: get!(fg, c"xefgSwapChainGetProperties", GetProperties),
            init: get!(fg, c"xefgSwapChainD3D12InitFromSwapChainDesc", Init),
            swapchain: get!(fg, c"xefgSwapChainD3D12GetSwapChainPtr", GetSwapchain),
            tag_resource: get!(fg, c"xefgSwapChainD3D12TagFrameResource", TagResource),
            tag_constants: get!(fg, c"xefgSwapChainTagFrameConstants", TagConstants),
            set_enabled: get!(fg, c"xefgSwapChainSetEnabled", SetU32),
            set_present_id: get!(fg, c"xefgSwapChainSetPresentId", SetU32),
            last_status: get!(fg, c"xefgSwapChainGetLastPresentStatus", GetStatus),
            set_latency: get!(fg, c"xefgSwapChainSetLatencyReduction", SetLatency),
            set_ui: get!(fg, c"xefgSwapChainSetUiCompositionState", SetU32),
            fg_log: get!(fg, c"xefgSwapChainSetLoggingCallback", SetFgLog),
            ll_create: get!(ll, c"xellD3D12CreateContext", Create),
            ll_destroy: get!(ll, c"xellDestroyContext", Destroy),
            ll_version: get!(ll, c"xellGetVersion", GetVersion),
            ll_set_sleep: get!(ll, c"xellSetSleepMode", SetSleep),
            ll_sleep: get!(ll, c"xellSleep", SetU32),
            ll_marker: get!(ll, c"xellAddMarkerData", Marker),
            ll_log: get!(ll, c"xellSetLoggingCallback", SetLlLog),
            _fg: fg,
            _ll: ll,
        })
    }
}
