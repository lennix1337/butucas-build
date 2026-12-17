//! Optional Vulkan 1.1 aperture evidence, matched to the actual DXGI LUID.
//! This is not a BIOS bit and never admits a D3D12 allocation: OPTIONS16
//! and successful resource creation remain the authority for GPU_UPLOAD.
use std::ffi::{c_char, c_void};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

// Vulkan core ABI, 64-bit Windows; see vulkan_core.h. The properties payload
// is intentionally opaque except for its initial five uint32_t fields.
type Handle = *mut c_void;
#[repr(C)]
struct AppInfo {
    ty: u32, next: *const c_void, name: *const c_char, version: u32,
    engine: *const c_char, engine_version: u32, api: u32,
}
#[repr(C)]
struct CreateInfo {
    ty: u32, next: *const c_void, flags: u32, app: *const AppInfo,
    layer_count: u32, layers: *const *const c_char,
    extension_count: u32, extensions: *const *const c_char,
}
#[repr(C)]
struct IdProperties {
    ty: u32, next: *mut c_void, device_uuid: [u8; 16], driver_uuid: [u8; 16],
    luid: [u8; 8], node_mask: u32, luid_valid: u32,
}
#[repr(C, align(8))]
struct Properties2 {
    ty: u32, next: *mut c_void, properties: [u32; 512],
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MemoryType { flags: u32, heap: u32 }
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MemoryHeap { size: u64, flags: u32 }
#[repr(C)]
#[derive(Default)]
struct MemoryProperties {
    type_count: u32, types: [MemoryType; 32], heap_count: u32, heaps: [MemoryHeap; 16],
}

type Create = unsafe extern "system" fn(*const CreateInfo, *const c_void, *mut Handle) -> i32;
type Destroy = unsafe extern "system" fn(Handle, *const c_void);
type Enumerate = unsafe extern "system" fn(Handle, *mut u32, *mut Handle) -> i32;
type Properties = unsafe extern "system" fn(Handle, *mut Properties2);
type Memory = unsafe extern "system" fn(Handle, *mut MemoryProperties);

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: our successful LoadLibraryExW reference.
        unsafe { FreeLibrary(self.0) };
    }
}
struct Instance(Handle, Destroy);
impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: our successfully created instance; loader outlives it.
        unsafe { (self.1)(self.0, null()) };
    }
}

fn visible_local(p: &MemoryProperties) -> Option<u64> {
    let types = p.types.get(..p.type_count as usize)?;
    let heaps = p.heaps.get(..p.heap_count as usize)?;
    let mut largest = 0;
    for t in types {
        let h = heaps.get(t.heap as usize)?;
        // VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT | HOST_VISIBLE_BIT;
        // VK_MEMORY_HEAP_DEVICE_LOCAL_BIT.
        if t.flags & 3 == 3 && h.flags & 1 != 0 {
            largest = largest.max(h.size);
        }
    }
    Some(largest)
}

pub(super) fn visible_bytes(luid: windows::Win32::Foundation::LUID) -> Option<u64> {
    let target = [luid.LowPart.to_le_bytes(), luid.HighPart.to_le_bytes()].concat();
    let name: Vec<u16> = "vulkan-1.dll\0".encode_utf16().collect();
    // SAFETY: load the system Vulkan loader, with no arbitrary search path.
    let module = unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() { return None; }
    let library = Library(module);
    // SAFETY: these are named Vulkan loader exports, with the core 1.1
    // signatures above. Resolve every required export before creating.
    unsafe {
        let create: Create = std::mem::transmute(GetProcAddress(library.0, c"vkCreateInstance".as_ptr().cast())?);
        let destroy: Destroy = std::mem::transmute(GetProcAddress(library.0, c"vkDestroyInstance".as_ptr().cast())?);
        let enumerate: Enumerate = std::mem::transmute(GetProcAddress(library.0, c"vkEnumeratePhysicalDevices".as_ptr().cast())?);
        let properties: Properties = std::mem::transmute(GetProcAddress(library.0, c"vkGetPhysicalDeviceProperties2".as_ptr().cast())?);
        let memory: Memory = std::mem::transmute(GetProcAddress(library.0, c"vkGetPhysicalDeviceMemoryProperties".as_ptr().cast())?);
        let app = AppInfo { ty: 0, next: null(), name: null(), version: 0, engine: null(), engine_version: 0, api: (1 << 22) | (1 << 12) };
        let info = CreateInfo { ty: 1, next: null(), flags: 0, app: &app, layer_count: 0, layers: null(), extension_count: 0, extensions: null() };
        let mut handle = null_mut();
        if create(&info, null(), &mut handle) != 0 || handle.is_null() { return None; }
        let instance = Instance(handle, destroy);
        let mut count = 0;
        if enumerate(instance.0, &mut count, null_mut()) != 0 || !(1..=64).contains(&count) { return None; }
        let mut devices = vec![null_mut(); count as usize];
        if enumerate(instance.0, &mut count, devices.as_mut_ptr()) != 0 || count as usize > devices.len() { return None; }
        let mut result = None;
        for &physical in &devices[..count as usize] {
            if physical.is_null() { return None; }
            let mut id = IdProperties { ty: 1000071004, next: null_mut(), device_uuid: [0; 16], driver_uuid: [0; 16], luid: [0; 8], node_mask: 0, luid_valid: 0 };
            let mut props = Properties2 { ty: 1000059001, next: (&mut id as *mut IdProperties).cast(), properties: [0; 512] };
            properties(physical, &mut props);
            if id.luid_valid != 1 || id.luid.as_slice() != target { continue; }
            // No ambiguous linked-node or integrated/UMA interpretation.
            if id.node_mask != 1 || props.properties[4] != 2 || result.is_some() { return None; }
            let mut mem = MemoryProperties::default();
            memory(physical, &mut mem);
            result = Some(visible_local(&mem)?);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aperture_layout_and_filter() {
        assert_eq!(size_of::<IdProperties>(), 64);
        assert_eq!(std::mem::offset_of!(Properties2, properties), 16);
        assert_eq!(size_of::<MemoryProperties>(), 520);
        assert_eq!(std::mem::offset_of!(MemoryProperties, heaps), 264);
        let mut p = MemoryProperties { type_count: 3, heap_count: 2, ..Default::default() };
        p.heaps[0] = MemoryHeap { size: 12 << 30, flags: 1 };
        p.heaps[1] = MemoryHeap { size: 32 << 30, flags: 0 };
        p.types[0] = MemoryType { flags: 1, heap: 0 };
        p.types[1] = MemoryType { flags: 3, heap: 1 };
        p.types[2] = MemoryType { flags: 3, heap: 0 };
        assert_eq!(visible_local(&p), Some(12 << 30));
        p.type_count = 2;
        assert_eq!(visible_local(&p), Some(0));
        p.types[1].heap = 2;
        assert_eq!(visible_local(&p), None);
    }
    #[test]
    #[ignore = "real Vulkan loader and matching discrete D3D12 adapter"]
    fn aperture_real_adapter() {
        let host = super::super::host().expect("D3D12 host");
        // SAFETY: query of the live host device.
        let luid = unsafe { host.device.GetAdapterLuid() };
        let bytes = visible_bytes(luid).expect("unique discrete adapter with valid Vulkan LUID");
        println!("Vulkan CPU-visible local heap bytes: {bytes}");
    }
}
