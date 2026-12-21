//! The store of compiled pipelines Windows keeps for this program, made plain.
//!
//! D3D12 writes it to `%LOCALAPPDATA%\D3DSCache\<name made of the program's path>` and asks NTFS to compress its files
//! (19/12: 513 of 513 since 2/12, in folders that are not compressed). Compiled code does not compress: 11.12 GB lay in
//! 11.09. What it costs is the reading: the 2 GB of one program came off an NVMe disk at 30 MB/s, and with nothing
//! of them in memory, as after a game, one pipeline of our library took 59.5 ms to load; 1.5 ms from the same file
//! uncompressed. The contents stay as they are, only NTFS's way of keeping them changes.
//!
//! Two halves: [`keep_plain`] has this process not ask for the compression (Windows' `D3DSCache.dll` asks again each time
//! it opens the store, so undoing it alone lasts until the next start), [`make_plain`] undoes what earlier runs left.
//! Only this process's copy of the library is touched; other programs and the system's setting stay as they are.

use std::ffi::c_void;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;

#[repr(C)]
struct Region {
    base: usize,
    allocation: usize,
    allocation_protect: u32,
    partition: u16,
    size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}
const _: () = assert!(size_of::<Region>() == 48);

const MEM_MAPPED: u32 = 0x4_0000;
const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x800;
const FSCTL_SET_COMPRESSION: u32 = 0x9_C040;
/// Others may read, write and delete it meanwhile: the runtime has it open.
const SHARE_ALL: u32 = 7;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualQuery(at: *const c_void, region: *mut Region, size: usize) -> usize;
    fn GetCurrentProcess() -> *mut c_void;
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn VirtualProtect(at: *const c_void, size: usize, protect: u32, before: *mut u32) -> i32;
    fn K32GetMappedFileNameW(process: *mut c_void, at: *const c_void, name: *mut u16, size: u32) -> u32;
    fn DeviceIoControl(
        file: *mut c_void, code: u32, input: *const c_void, input_size: u32, output: *mut c_void, output_size: u32,
        returned: *mut u32, overlapped: *mut c_void,
    ) -> i32;
}

type IoControl =
    unsafe extern "system" fn(*mut c_void, u32, *const c_void, u32, *mut c_void, u32, *mut u32, *mut c_void) -> i32;

/// What `D3DSCache.dll` calls in place of `DeviceIoControl`: the wish for a compressed file is answered as granted and
/// left undone (the file works the same either way), everything else goes through.
unsafe extern "system" fn io_control(
    file: *mut c_void, code: u32, input: *const c_void, input_size: u32, output: *mut c_void, output_size: u32,
    returned: *mut u32, overlapped: *mut c_void,
) -> i32 {
    if code == FSCTL_SET_COMPRESSION {
        if !returned.is_null() {
            // SAFETY: checked non-null; the caller's own count.
            unsafe { returned.write(0) };
        }
        return 1;
    }
    // SAFETY: the caller's arguments, unchanged.
    unsafe { DeviceIoControl(file, code, input, input_size, output, output_size, returned, overlapped) }
}

/// Has this process leave its store of pipelines uncompressed. Called once at the start, before any device exists (the
/// library is the one D3D12 loads a moment later). `false`: this Windows' library is not as expected, nothing is changed.
pub fn keep_plain() -> bool {
    const SYSTEM32: u32 = 0x800;
    const PAGE_READWRITE: u32 = 4;
    let name: Vec<u16> = "D3DSCache.dll\0".encode_utf16().collect();
    // SAFETY: a zero-ended name, looked for in the system's folder alone.
    let base = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), SYSTEM32) }.cast::<u8>();
    if base.is_null() {
        return false;
    }
    // SAFETY: `base` is a module the loader mapped and nobody unloads (we keep its count); its headers and import
    // tables lie inside it at the offsets its own headers give, each list ended by a zero entry.
    unsafe {
        let word = |at: usize| base.add(at).cast::<u32>().read_unaligned() as usize;
        let text = |at: usize| std::ffi::CStr::from_ptr(base.add(at).cast());
        // (optional header of a 64-bit image: its import directory)
        let mut library = word(word(0x3C) + 24 + 112 + 8);
        while library != 0 && word(library + 12) != 0 {
            let (names, calls) = (word(library), word(library + 16));
            let mut i = 0;
            while names != 0 && base.add(names).cast::<usize>().add(i).read_unaligned() != 0 {
                let entry = base.add(names).cast::<usize>().add(i).read_unaligned();
                if entry >> 63 == 0 && text(entry + 2) == c"DeviceIoControl" {
                    let place = base.add(calls).cast::<usize>().add(i);
                    let mut before = 0;
                    if VirtualProtect(place.cast(), 8, PAGE_READWRITE, &mut before) == 0 {
                        return false;
                    }
                    let ours: IoControl = io_control;
                    place.write(ours as usize);
                    VirtualProtect(place.cast(), 8, before, &mut before);
                    return true;
                }
                i += 1;
            }
            library += 20;
        }
    }
    false
}

/// The folder of the store this process has open: the one whose index (`*.dxcache-shm`) is mapped here.
fn folder() -> Option<PathBuf> {
    let mut at = 0x1_0000usize;
    let mut name = [0u16; 1024];
    loop {
        // SAFETY: plain integers, zero is valid for each of them.
        let mut region: Region = unsafe { std::mem::zeroed() };
        // SAFETY: the region is ours and of the size said; any address may be asked about.
        if unsafe { VirtualQuery(at as *const c_void, &mut region, size_of::<Region>()) } == 0 {
            return None;
        }
        if region.kind == MEM_MAPPED {
            // SAFETY: the buffer is ours and of the size said; the process handle is the pseudo handle.
            let n = unsafe {
                K32GetMappedFileNameW(GetCurrentProcess(), at as *const c_void, name.as_mut_ptr(), name.len() as u32)
            } as usize;
            if let Some(found) = store_of(&String::from_utf16_lossy(&name[..n])) {
                return Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("D3DSCache").join(found));
            }
        }
        at = region.base.checked_add(region.size)?;
    }
}

/// The store's own name out of its index's path (`\Device\...\D3DSCache\<name>\<adapter>.dxcache-shm`).
fn store_of(path: &str) -> Option<&str> {
    let (folder, file) = path.rsplit_once('\\')?;
    let (parent, name) = folder.rsplit_once('\\')?;
    (file.ends_with(".dxcache-shm") && parent.ends_with("\\D3DSCache")).then_some(name)
}

/// Takes the compression off the store of this program. Called by the preload (never by the running game) once a
/// first pipeline has opened it; nothing to do from the second time on ([`keep_plain`]). The
/// first time it reads a store of 2 GB in about a minute.
pub fn make_plain() {
    let Some(folder) = folder() else { return };
    let Ok(files) = std::fs::read_dir(&folder) else { return };
    for file in files.flatten() {
        let name = file.file_name();
        let kept = name.to_string_lossy();
        let Ok(about) = file.metadata() else { continue };
        if about.file_attributes() & FILE_ATTRIBUTE_COMPRESSED == 0 || !(kept.ends_with(".dxcache") || kept.ends_with("-wal")) {
            continue;
        }
        let mb = about.len() >> 20;
        if mb > 100 {
            println!("Windows compressed this program's store of pipelines ({mb} MB), which makes it slow to read: undoing that, once.");
        }
        let began = std::time::Instant::now();
        let done = std::fs::OpenOptions::new().read(true).write(true).share_mode(SHARE_ALL).open(file.path()).and_then(|open| {
            let (none, mut returned) = (0u16, 0u32);
            // SAFETY: the handle is open for reading and writing, the input is the two bytes of `none`, no output asked.
            let ok = unsafe {
                DeviceIoControl(
                    open.as_raw_handle(), FSCTL_SET_COMPRESSION, (&raw const none).cast(), 2, std::ptr::null_mut(), 0,
                    &mut returned, std::ptr::null_mut(),
                )
            };
            if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        });
        match done {
            Ok(()) if mb > 100 => println!("store of pipelines uncompressed in {:.0} s", began.elapsed().as_secs_f64()),
            Ok(()) => {}
            Err(why) => eprintln!("The store of pipelines stays compressed ({why}): pipelines may load slowly after a game."),
        }
    }
}
