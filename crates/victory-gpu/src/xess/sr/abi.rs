//! XeSS SDK v3.0.2, SR API 2.0.2 (xess.h / xess_d3d12.h), x64 C ABI.
use std::ffi::{CStr, c_char, c_void};
use std::io::Read;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::path::Path;
use windows_sys::Win32::Foundation::HMODULE;

pub(super) type Handle = *mut c_void;
pub(super) const HIGH_RES_MV: u32 = 1;
pub(super) const INVERTED_DEPTH: u32 = 2;
pub(super) const EXPOSURE_TEXTURE: u32 = 4;
pub(super) const LDR: u32 = 64;
pub(super) const JITTERED_MV: u32 = 128;
pub(super) const AUTO_EXPOSURE: u32 = 256;

#[repr(C)]
#[derive(Default)]
pub(super) struct Version {
    pub major: u16, pub minor: u16, pub patch: u16, pub reserved: u16,
}
#[repr(C)]
#[derive(Default)]
pub(super) struct Init {
    pub output: [u32; 2],
    pub quality: i32,
    pub flags: u32,
    pub creation_mask: u32,
    pub visible_mask: u32,
    pub buffer_heap: *mut c_void,
    pub buffer_offset: u64,
    pub texture_heap: *mut c_void,
    pub texture_offset: u64,
    pub pipeline_library: *mut c_void,
}
#[repr(C)]
#[derive(Default)]
pub(super) struct Execute {
    pub color: *mut c_void,
    pub motion: *mut c_void,
    pub depth: *mut c_void,
    pub exposure: *mut c_void,
    pub responsive: *mut c_void,
    pub output: *mut c_void,
    pub jitter: [f32; 2],
    pub exposure_scale: f32,
    pub reset_history: u32,
    pub render: [u32; 2],
    pub color_base: [u32; 2],
    pub motion_base: [u32; 2],
    pub depth_base: [u32; 2],
    pub responsive_base: [u32; 2],
    pub reserved: [u32; 2],
    pub output_base: [u32; 2],
    pub heap: *mut c_void,
    pub heap_offset: u32,
}
const _: () = {
    assert!(std::mem::size_of::<Version>() == 8);
    assert!(std::mem::size_of::<Init>() == 64);
    assert!(std::mem::offset_of!(Init, pipeline_library) == 56);
    assert!(std::mem::size_of::<Execute>() == 136);
    assert!(std::mem::offset_of!(Execute, jitter) == 48);
    assert!(std::mem::offset_of!(Execute, heap) == 120);
};
type Create = unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32;
type Destroy = unsafe extern "C" fn(Handle) -> i32;
type GetVersion = unsafe extern "C" fn(*mut Version) -> i32;
type GetOptimal = unsafe extern "C" fn(Handle, *const [u32; 2], i32, *mut [u32; 2], *mut [u32; 2], *mut [u32; 2]) -> i32;
type InitFn = unsafe extern "C" fn(Handle, *const Init) -> i32;
type ExecuteFn = unsafe extern "C" fn(Handle, *mut c_void, *const Execute) -> i32;
type SetScale = unsafe extern "C" fn(Handle, f32, f32) -> i32;
type SetExposure = unsafe extern "C" fn(Handle, f32) -> i32;
type SetLog = unsafe extern "C" fn(Handle, i32, unsafe extern "C" fn(*const c_char, i32)) -> i32;
type OptimalDriver = unsafe extern "C" fn(Handle) -> i32;

struct Library(HMODULE);
// SAFETY: owned module handle, immutable exports.
unsafe impl Send for Library {}
// SAFETY: owned module handle, immutable exports.
unsafe impl Sync for Library {}
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: balances one LoadLibraryExW reference.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}
impl Library {
    fn export(&self, name: &CStr) -> Result<*const c_void, String> {
        // SAFETY: live verified module and NUL-terminated symbol.
        unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(self.0, name.as_ptr().cast()) }
            .map(|f| f as *const c_void).ok_or_else(|| format!("missing XeSS-SR export {}", name.to_string_lossy()))
    }
}
pub(super) struct Api {
    pub create: Create,
    pub destroy: Destroy,
    pub version: GetVersion,
    pub optimal: GetOptimal,
    pub init: InitFn,
    pub execute: ExecuteFn,
    pub velocity_scale: SetScale,
    pub exposure_multiplier: SetExposure,
    pub logging: SetLog,
    pub driver: OptimalDriver,
    _library: Library,
}
impl Api {
    pub fn load(dir: &Path) -> Result<Self, String> {
        use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
        use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32};
        let path = dir.join("libxess.dll").canonicalize().map_err(|e| format!("libxess.dll: {e}"))?;
        // Pin the exact official v3.0.2 release binary before loading it,
        // keeping the handle open without write/delete sharing.
        let mut file = std::fs::OpenOptions::new().read(true).share_mode(1).open(&path).map_err(|e| e.to_string())?;
        const SIZE: u64 = 77_795_704;
        const HASH: [u8; 32] = [0x25, 0x16, 0x59, 0xdd, 0x84, 0xa3, 0xe8, 0x4d, 0xe6, 0x7c, 0x88, 0x6a, 0x41, 0x86, 0xe0, 0x1f, 0x3e, 0xca, 0x49, 0xb0, 0x06, 0x41, 0x90, 0x6f, 0xe3, 0x8b, 0xb6, 0xb8, 0x07, 0xe5, 0xd5, 0xb7];
        if file.metadata().map_err(|e| e.to_string())?.len() != SIZE {
            return Err("libxess.dll does not match SDK 3.0.2 (size)".into());
        }
        let mut bytes = Vec::with_capacity(SIZE as usize);
        file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let mut hash = [0; 32];
        // SAFETY: SHA256 Windows algorithm pseudohandle and valid buffers.
        let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, std::ptr::null(), 0, bytes.as_ptr(), bytes.len() as u32, hash.as_mut_ptr(), 32) };
        if status != 0 || hash != HASH { return Err("libxess.dll does not match SDK 3.0.2 (SHA256)".into()); }
        drop(bytes);
        let _pinned = crate::streamline::verify_signature(&path)?;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: verified absolute path, constrained dependency search.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() { return Err(format!("libxess.dll: {}", std::io::Error::last_os_error())); }
        let lib = Library(module);
        macro_rules! get {
            ($name:literal, $ty:ty) => {
                // SAFETY: exact ABI declared in the SDK headers.
                unsafe { std::mem::transmute::<*const c_void, $ty>(lib.export($name)?) }
            };
        }
        Ok(Self {
            create: get!(c"xessD3D12CreateContext", Create),
            destroy: get!(c"xessDestroyContext", Destroy),
            version: get!(c"xessGetVersion", GetVersion),
            optimal: get!(c"xessGetOptimalInputResolution", GetOptimal),
            init: get!(c"xessD3D12Init", InitFn),
            execute: get!(c"xessD3D12Execute", ExecuteFn),
            velocity_scale: get!(c"xessSetVelocityScale", SetScale),
            exposure_multiplier: get!(c"xessSetExposureMultiplier", SetExposure),
            logging: get!(c"xessSetLoggingCallback", SetLog),
            driver: get!(c"xessIsOptimalDriver", OptimalDriver),
            _library: lib,
        })
    }
}
