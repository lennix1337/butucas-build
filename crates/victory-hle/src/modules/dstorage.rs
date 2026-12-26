//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! A request starts once it is submitted, not before: the title maps the
//! pages a batch is read into, and fills in their page lists, in its own
//! submit (`submit`).
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination (an address, or physical pages). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use victory_formats::bcpack::{self, Tables};
use victory_gpu::mips::Destination;

mod store;
mod destinations;

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), id = "E-HLE-DSTORAGE-DSTORAGEGETFACTORY-UNKNOWN-INTERFACE", "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, id = "E-HLE-DSTORAGE-DSTORAGE-OPENING-FILE-FAILED", "dstorage: opening a file failed");
        return from_win32(&error);
    }
    let kept = name.clone();
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let io = Io::chosen(&file);
    tracing::info!(path = name, iid = iid_text(iid), ?io, "dstorage: file opened");
    let files = Files::new(file, io);
    let id = store::FileId::of(&kept, &files.first);
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), File { files, id });
    if stream_log::on() {
        stream_log::line(format_args!("F\t{:x}\t{kept}", file as usize));
    }
    WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner()).push((file as usize, kept));
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::info!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let written = (0..capacity).map(|_| AtomicU64::new(0)).collect();
    let polled = (0..capacity).map(|_| AtomicU64::new(0)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries, written, polled },
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::info!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

/// The most `VICTORY_DSTORAGE_STAGING_MB` can ask for, in MiB.
const STAGING_MAX_MB: u64 = 512;

/// The staging floor in MiB from `VICTORY_DSTORAGE_STAGING_MB` (256 when not
/// set or not a number), at most [`STAGING_MAX_MB`]. The number is read as
/// `u128`, so one past `u64` clamps like any other huge value and does not
/// fall back to the default; and the caller's shift to bytes cannot lose
/// bits of it.
#[cfg(test)]
fn staging_floor_mb(value: Option<&str>) -> u64 {
    staging_floor_mb_for(value, None)
}

/// [`staging_floor_mb`] with the default scaled to the installed RAM when `ram_gib` is known:
/// 96 MiB from 20 GiB, 64 from 14 GiB, 32 below. The staging is the ceiling of bytes read ahead
/// of the card's use, and a PC that runs near its commit limit pays for every MiB the scheduler
/// lets pile up. `None` keeps the flat 256 MiB (also what `VICTORY_MEM_RIGHTSIZE=0` gives).
fn staging_floor_mb_for(value: Option<&str>, ram_gib: Option<u64>) -> u64 {
    let default = match ram_gib {
        Some(gb) if gb >= 20 => 96,
        Some(gb) if gb >= 14 => 64,
        Some(_) => 32,
        None => 256,
    };
    value
        .and_then(|v| v.trim().parse::<u128>().ok())
        .map_or(default, |mb| mb.min(u128::from(STAGING_MAX_MB)) as u64)
}

/// The title asks for 32 MiB and stops if this fails. Give PC worker threads
/// enough staging headroom (scaled to the RAM, see [`staging_floor_mb_for`]) so multi-MB RPF
/// chunks don't starve the remaining cores.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    static FLOOR_MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let floor = *FLOOR_MB.get_or_init(|| {
        // `VICTORY_MEM_RIGHTSIZE=0` (the group switch of the memory right-sizing cuts) goes back to the flat 256 MiB.
        let scaled = std::env::var("VICTORY_MEM_RIGHTSIZE").map_or(true, |v| v.trim() != "0");
        let ram = if scaled { physical_ram_gib().0 } else { None };
        staging_floor_mb_for(std::env::var("VICTORY_DSTORAGE_STAGING_MB").ok().as_deref(), ram)
    }) << 20;
    tracing::info!(size, floor, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = u64::from(size).max(floor);
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    files: Files,
    /// What the decoded-result store knows it by (`None`: its size and time could not be read;
    /// nothing of it is stored).
    id: Option<store::FileId>,
}

/// Keeps decoded results in `dir` across runs, with `VICTORY_DSTORAGE_CACHE=1` ([`store`]).
pub fn use_cache(dir: std::path::PathBuf) {
    store::open(dir);
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    // SAFETY: a file object we created; the executing request holds its reference.
    unsafe { &*request.source.cast::<Instance<File>>() }.state.id.as_ref()
}

/// How files are read (`VICTORY_DSTORAGE_IO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Io {
    /// `one`: all workers through the one handle, as before. The host does
    /// the reads of a handle one after the other.
    One,
    /// `handles`: a handle for each worker.
    Handles,
    /// `overlapped`: one handle, whose reads the host does side by side.
    Overlapped,
    /// `direct`: a handle for each worker, past the host's file cache.
    Direct,
}

impl Io {
    /// An explicit VICTORY_DSTORAGE_IO mode overrides the device policy for
    /// diagnosis. Otherwise serialise reads only on confirmed seeking storage.
    /// Query the file's actual volume after virtual-drive translation.
    fn chosen(file: &std::fs::File) -> Io {
        static CHOSEN: OnceLock<Option<Io>> = OnceLock::new();
        let chosen = *CHOSEN.get_or_init(|| {
            let io = match std::env::var("VICTORY_DSTORAGE_IO").as_deref().map(str::trim) {
                Ok("one") => Some(Io::One),
                Ok("handles") => Some(Io::Handles),
                Ok("overlapped") => Some(Io::Overlapped),
                Ok("direct") => Some(Io::Direct),
                _ => None,
            };
            tracing::info!(?io, "dstorage: how files are read (VICTORY_DSTORAGE_IO)");
            io
        });
        chosen.unwrap_or_else(|| {
            let seeks = seek_penalty(file);
            let io = Io::for_device(seeks);
            tracing::debug!(?seeks, ?io, "dstorage: automatic file read mode");
            io
        })
    }

    fn for_device(seeks: Option<bool>) -> Io {
        if seeks == Some(true) { Io::One } else { Io::Handles }
    }
}

/// Whether the actual volume holding the archive incurs a seek penalty.
/// No access rights are requested for the volume; an unknown result preserves
/// the existing parallel default. Only runs when a file is opened.
fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW,
        OPEN_EXISTING, VOLUME_NAME_GUID,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: the file is open and path holds the given number of u16s.
        let n = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, VOLUME_NAME_GUID) } as usize;
        match n {
            0 => return None,
            n if n >= 32768 => return None,
            n if n >= path.len() => path.resize(n + 1, 0),
            n => { path.truncate(n); break; }
        }
    }
    // VOLUME_NAME_GUID returns \\?\Volume{...}\path. Open the volume itself,
    // without the fourth separator (which would open its root directory).
    let prefix: Vec<u16> = r"\\?\Volume{".encode_utf16().collect();
    if !path.starts_with(&prefix) { return None; }
    let end = path.iter().enumerate().filter(|&(_, &c)| c == u16::from(b'\\')).nth(3)?.0;
    if path.get(end.checked_sub(1)?) != Some(&u16::from(b'}')) { return None; }
    path.truncate(end);
    path.push(0);
    // SAFETY: the volume name is NUL-terminated and requests query access only.
    let handle = unsafe { CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE,
        std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE { return None; }
    // SAFETY: the newly opened handle is ours alone.
    let volume = unsafe { std::fs::File::from_raw_handle(handle) };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut size = 0u32;
    // SAFETY: this synchronous query receives correctly sized local buffers.
    let ok = unsafe { DeviceIoControl(volume.as_raw_handle(), IOCTL_STORAGE_QUERY_PROPERTY,
        (&raw const query).cast(), size_of_val(&query) as u32,
        (&raw mut answer).cast(), size_of_val(&answer) as u32, &mut size, std::ptr::null_mut()) };
    (ok != 0 && size as usize >= size_of_val(&answer)).then_some(answer.IncursSeekPenalty)
}

/// A file as the workers read it: the handle the title opened, and those
/// made from it when a worker first reads.
struct Files {
    first: std::fs::File,
    others: Box<[OnceLock<Option<std::fs::File>>]>,
    io: Io,
}

impl Files {
    fn new(first: std::fs::File, io: Io) -> Files {
        let workers = victory_gpu::cpus::logical();
        let others = match io {
            Io::One => 0,
            Io::Overlapped => 1,
            Io::Handles | Io::Direct => workers,
        };
        Files { first, others: (0..others).map(|_| OnceLock::new()).collect(), io }
    }

    #[cfg(test)]
    fn open_for_test(path: &str, io: Io) -> Files {
        Files::new(std::fs::File::open(path).unwrap(), io)
    }

    /// Reads at `offset`; as [`FileExt::seek_read`].
    #[cfg(test)]
    fn read_at(&self, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
        self.read_raw(out.as_mut_ptr(), out.len(), offset, true)
    }

    /// Whether [`Files::read_raw`] can fill memory that is not initialized yet: every way but the
    /// one past the file cache, which may bounce through a buffer of its own and reads `out` as a slice.
    fn takes_uninit(&self) -> bool {
        self.io != Io::Direct
    }

    /// [`Files::read_at`] over `len` bytes at `out`. `init` says the bytes are initialized; when
    /// it is false (only if [`Files::takes_uninit`]) no reference to them is made, the host's read
    /// stores into them through the pointer.
    fn read_raw(&self, out: *mut u8, len: usize, offset: u64, init: bool) -> std::io::Result<usize> {
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED};
        let flags = match self.io {
            Io::One | Io::Handles => 0,
            Io::Overlapped => FILE_FLAG_OVERLAPPED,
            Io::Direct => FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING,
        };
        let other = match self.others.len() {
            0 => None,
            n => self.others[this_thread() % n].get_or_init(|| reopen(&self.first, flags)).as_ref(),
        };
        match (other, self.io) {
            (Some(file), Io::Overlapped) => read_overlapped_raw(file, out, len, offset),
            // SAFETY: `init` is true here (`takes_uninit`), so the bytes are an initialized slice.
            (Some(file), Io::Direct) => read_direct(file, unsafe { std::slice::from_raw_parts_mut(out, len) }, offset),
            // SAFETY: the same.
            (file, _) if init => file.unwrap_or(&self.first).seek_read(unsafe { std::slice::from_raw_parts_mut(out, len) }, offset),
            (file, _) => seek_read_raw(file.unwrap_or(&self.first), out, len, offset),
        }
    }
}

/// A number for this thread: 0 for the first that asks, and so on.
fn this_thread() -> usize {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    thread_local! {
        static NUMBER: usize = NEXT.fetch_add(1, Ordering::Relaxed) as usize;
    }
    NUMBER.with(|n| *n)
}

/// Another handle to `file`, for reading; `None` if the host gives none
/// (then the first one is used).
fn reopen(file: &std::fs::File, flags: u32) -> Option<std::fs::File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
    // SAFETY: a file we hold open.
    let handle = unsafe { ReOpenFile(file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, flags) };
    if handle == INVALID_HANDLE_VALUE {
        tracing::warn!(error = %std::io::Error::last_os_error(), flags, id = "E-HLE-DSTORAGE-DSTORAGE-FILE-COULD-OPENED", "dstorage: a file could not be opened again");
        return None;
    }
    // SAFETY: a handle just opened, ours alone.
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

/// A read through a handle opened for overlapped reads, waited for.
fn read_overlapped(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    read_overlapped_raw(file, out.as_mut_ptr(), out.len(), offset)
}

/// A read at `offset` through a handle that is not overlapped, into `len` bytes at `out` that need
/// not be initialized: what `FileExt::seek_read` does (the offset in an `OVERLAPPED`, at most
/// `u32::MAX` bytes, end of file as 0 bytes), without making a slice of the destination.
fn seek_read_raw(file: &std::fs::File, out: *mut u8, len: usize, offset: u64) -> std::io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_HANDLE_EOF;
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let mut overlapped = OVERLAPPED::default();
    overlapped.Anonymous.Anonymous.Offset = offset as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    let mut n = 0;
    // SAFETY: the caller owns `len` writable bytes at `out` until this returns, and a handle that
    // is not overlapped finishes the read before it returns.
    let done = unsafe { ReadFile(file.as_raw_handle(), out, len.min(u32::MAX as usize) as u32, &mut n, &mut overlapped) } != 0;
    if done {
        return Ok(n as usize);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == ERROR_HANDLE_EOF as i32 => Ok(0),
        _ => Err(error),
    }
}

/// [`read_overlapped`] over `len` bytes at `out`, which need not be initialized.
fn read_overlapped_raw(file: &std::fs::File, out: *mut u8, len: usize, offset: u64) -> std::io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, ERROR_IO_PENDING, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::CreateEventW;
    /// Set when this thread's read is done.
    struct Event(HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: our own event.
            unsafe { CloseHandle(self.0) };
        }
    }
    thread_local! {
        static DONE: Event =
            // SAFETY: a plain manual-reset event.
            Event(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
    }
    DONE.with(|done| {
        if done.0.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut overlapped = OVERLAPPED { hEvent: done.0, ..Default::default() };
        overlapped.Anonymous.Anonymous.Offset = offset as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let len = len.min(1 << 30) as u32;
        let mut n = 0;
        // SAFETY: `out` and `overlapped` stay until the read is done, which
        // is waited for.
        let mut read = unsafe {
            ReadFile(file.as_raw_handle(), out, len, std::ptr::null_mut(), &mut overlapped)
        } != 0;
        let mut error = std::io::Error::last_os_error();
        if read || error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
            // SAFETY: as above.
            read = unsafe { GetOverlappedResult(file.as_raw_handle(), &overlapped, &mut n, 1) } != 0;
            error = std::io::Error::last_os_error();
        }
        match error.raw_os_error() {
            _ if read => Ok(n as usize),
            Some(code) if code == ERROR_HANDLE_EOF as i32 => Ok(0),
            _ => Err(error),
        }
    })
}

/// A read past the file cache: of the whole sectors around the bytes, into
/// a buffer of this thread's, unless `out` takes them as they are.
fn read_direct(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    /// Every disk's sectors are at most this; offsets, sizes and addresses
    /// are multiples of it.
    const SECTOR: usize = 4096;
    /// Read at a time.
    const MOST: usize = 1 << 20;
    let sector = SECTOR as u64;
    if offset.is_multiple_of(sector) && out.len().is_multiple_of(SECTOR) && (out.as_ptr() as usize).is_multiple_of(SECTOR) {
        return read_overlapped(file, out, offset);
    }
    thread_local! {
        static BUFFER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; MOST + SECTOR]);
    }
    BUFFER.with_borrow_mut(|buffer| {
        let skip = buffer.as_ptr().align_offset(SECTOR);
        let before = (offset % sector) as usize;
        let len = (before + out.len()).next_multiple_of(SECTOR).min(MOST);
        let aligned = &mut buffer[skip..skip + len];
        let read = read_overlapped(file, aligned, offset - before as u64)?;
        let n = read.saturating_sub(before).min(out.len());
        out[..n].copy_from_slice(&aligned[before..before + n]);
        Ok(n)
    })
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
    /// For the log: when each entry was written ([`stream_log::now`]); 0
    /// once the title has seen it.
    written: Box<[AtomicU64]>,
    /// The order in which the title first asked for each pending entry, 0 while it has not: a hint for the order of
    /// starting ([`in_order`]), cleared when the entry is armed again.
    polled: Box<[AtomicU64]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let state = &unsafe { &*this }.state;
    let result = state
        .entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire));
    if result == E_PENDING
        && let Some(polled) = state.polled.get(index as usize)
        && polled.load(Ordering::Relaxed) == 0
    {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        polled.store(NEXT.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    }
    result
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    let done = status_result(this, index) != E_PENDING;
    if done && stream_log::on() {
        // SAFETY: as above.
        let written = &unsafe { &*this }.state.written;
        if let Some(at) = written.get(index as usize).map(|w| w.swap(0, Ordering::Relaxed)).filter(|&at| at != 0) {
            stream_log::line(format_args!("P\t{:x}\t{at}\t{}", this as usize, stream_log::now()));
        }
    }
    done
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
    /// Workers that started; zero when every spawn failed, so [`scheduler`]
    /// reports none instead of queueing work no worker runs.
    workers_started: AtomicUsize,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const PRIORITY_CLASSES: usize = 4;
const COST: [u64; PRIORITY_CLASSES] = [1000, 100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;
/// Prevent smaller queues from starving a staged request that needs room.
const MAX_HOL_BYPASS: usize = 4;
/// The class of the real-time queues (priority 2).
const REALTIME: usize = 3;
/// How often in a row a polled real-time read goes ahead of the oldest one.
const MAX_OVERRIDES: u8 = 3;

/// `VICTORY_DSTORAGE_ORDER` (on; `=0` shares the turns of the real-time queues by bytes, as before): their reads
/// start in the order of their submission, and one the title is polling goes ahead of the oldest, at most
/// [`MAX_OVERRIDES`] times in a row. Our logs show 17 queues of priority 2, so every read of the title is real-time.
/// Tequila says 16 of them are a texture ring whose slots the title takes back in the order it filled them, so that
/// sharing by bytes lets one late slot hold up all behind it: not checked in the title. If so, the 17th queue gains
/// nothing and now starts behind the ring's backlog unless the title polls it. Same reads, same bytes, same statuses:
/// only the order of starting. From VODKA `e06be485` by way of tequila `9375e00`. Not measured here: compare the
/// longest wait of `VICTORY_DSTORAGE_STATS=1` with this on and `=0`.
fn in_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_ORDER").is_none_or(|v| v != "0"))
}

#[derive(Clone, Copy)]
struct BlockedWinner {
    lane: u64,
    seq: u64,
    bypasses: usize,
}

struct Lanes {
    lanes: HashMap<u64, Lane>,
    /// Every accepted address read stays indexed until it lands or its
    /// queue closes. The pager takes this lock inside its allocator lock.
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    blocked: Option<BlockedWinner>,
    /// [`in_order`], and the polled reads that have gone ahead in a row.
    in_order: bool,
    overrides: u8,
    /// Workers currently parked in `scheduler.work.wait`.
    idle_workers: usize,
    /// Callers currently parked in `scheduler.finished.wait`.
    finished_waiters: usize,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; PRIORITY_CLASSES],
    now: u64,
    lane_now: [u64; PRIORITY_CLASSES],
    /// Since the last debug summary: requests, bytes written, time spent
    /// running them.
    done: (u64, u64, std::time::Duration),
    refused: u64,
    /// BCPack bytes written and time spent on them.
    bcpack: (u64, std::time::Duration),
    since: Option<std::time::Instant>,
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started, status entries
    /// not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, Read)>,
    statuses: VecDeque<(u64, Status)>,
    running: BTreeSet<u64>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: title buffers stay valid until completion; file and status objects
// carry their own atomically counted references.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: Request,
    file: Option<FileHold>,
    note: Note,
    staging: u64,
    /// [`Read::into`].
    into: Option<Destination>,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// Limit optional adaptive decompression concurrency to leave RAM for the
/// title and GPU pipeline compilation; explicit worker counts still win.
fn memory_worker_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

/// Both memory limits come from one snapshot at scheduler startup.
fn physical_ram_gib() -> (Option<u64>, Option<u64>) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut info = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: Windows writes a structure whose initialized length matches its ABI.
    if unsafe { GlobalMemoryStatusEx(&mut info) } == 0 {
        (None, None)
    } else {
        (Some(info.ullTotalPhys >> 30), Some(info.ullAvailPhys >> 30))
    }
}

fn available_worker_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb < 2 => 1,
        Some(gb) if gb < 4 => 2,
        Some(gb) if gb < 8 => 4,
        _ => usize::MAX,
    }
}

fn worker_count(all: usize, adaptive: bool, asked: Option<usize>, auto_max: Option<usize>, ram: (Option<u64>, Option<u64>)) -> usize {
    let mut default = if adaptive && all <= 12 { (all / 2).max(2) } else { all };
    if adaptive || auto_max.is_some() {
        default = default.min(memory_worker_cap(ram.0));
    }
    if let Some(max) = auto_max {
        default = default.min(max).min(available_worker_cap(ram.1));
    }
    asked.unwrap_or(default).clamp(1, all.max(1))
}

/// Where a request writes, as an address range; none for a destination of pages.
fn address_destination(request: &Request) -> Option<(usize, usize)> {
    (request.options & PAGE_DESTINATION == 0).then_some((request.destination as usize, request.destination_size as usize))
}

/// Whether a read not yet finished (enqueued, waiting or running) writes any of `[at, at + len)` by address
/// (the streamed memory's allocator, `super::pager`).
pub(crate) fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    lanes: HashMap::new(),
                    destinations: Default::default(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: STAGING,
                    starved: false,
                    blocked: None,
                    in_order: in_order(),
                    overrides: 0,
                    idle_workers: 0,
                    finished_waiters: 0,
                    clock: [0; PRIORITY_CLASSES],
                    now: 0,
                    lane_now: [0; PRIORITY_CLASSES],
                    done: Default::default(),
                    refused: 0,
                    bcpack: Default::default(),
                    since: None,
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
                workers_started: AtomicUsize::new(0),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        // `VICTORY_DSTORAGE_WORKERS=<n>` (unset: all logical CPUs, or half when
        // `VICTORY_ADAPT=1` and <= 12): caps DirectStorage decompression/copy
        // workers so bursts do not oversubscribe all CPUs ahead of list/submit threads.
        let asked = std::env::var("VICTORY_DSTORAGE_WORKERS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0);
        // `VICTORY_ADAPT` (off): on a PC of twelve logical processors or fewer the readers (they also
        // decompress) are half of them, not all: the title's own threads need those processors.
        let all = victory_gpu::cpus::logical();
        let adaptive = victory_gpu::cpus::adapt_counts();
        // `VICTORY_DSTORAGE_AVAILABLE_CAP=<max>` (off when unset): cap the
        // automatic count by installed and currently available physical RAM
        // as well as this ceiling. An explicit worker count still wins.
        let auto_max = std::env::var("VICTORY_DSTORAGE_AVAILABLE_CAP")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0);
        let ram = if asked.is_none() && (adaptive || auto_max.is_some()) { physical_ram_gib() } else { (None, None) };
        let workers = worker_count(all, adaptive, asked, auto_max, ram);
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(|| work(scheduler))
                    .is_ok()
            })
            .count();
        scheduler.workers_started.store(started, Ordering::Release);
        tracing::info!(workers = started, requested = workers, ?auto_max, installed_gib = ?ram.0, available_gib = ?ram.1, "dstorage: workers");
    });
    available(scheduler)
}

/// The scheduler itself once a worker runs; none when none started, so
/// requests fail instead of waiting on `finished` for a worker that never ran.
fn available(scheduler: &'static Scheduler) -> Option<&'static Scheduler> {
    (scheduler.workers_started.load(Ordering::Acquire) > 0).then_some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wakes at most `count` parked workers (none if none are parked or
    /// `count` is 0), avoiding a 16-worker thundering herd on small submits.
    fn wake_workers(&self, lanes: &Lanes, count: usize) {
        let n = count.min(lanes.idle_workers);
        if n == 0 {
            return;
        }
        if n >= lanes.idle_workers {
            self.work.notify_all();
        } else {
            for _ in 0..n {
                self.work.notify_one();
            }
        }
    }

    /// Wakes callers waiting for a queue slot or close, only when someone waits.
    fn notify_finished(&self, lanes: &Lanes) {
        if lanes.finished_waiters > 0 {
            self.finished.notify_all();
        }
    }
}

/// The walls trace (`VICTORY_WALLS_TRACE`): 0 or unset: off; 1: a line for
/// every read request that fails, with its file; 2: for every request (the
/// list of a launch's reads, by file and offset, is what a launch with the
/// first room's walls and one without are compared by).
fn walls_trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_WALLS_TRACE").ok().and_then(|v| v.trim().parse::<u8>().ok()).unwrap_or(0)
    })
}

/// The files opened, by the address of our file object, with their paths
/// (for the walls trace: a request names its file by that address).
static WALLS_FILES: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

/// The walls trace's line for a request that is done.
fn walls_request(request: &Request, result: &Result<(), HRESULT>, started: std::time::Instant) {
    let level = walls_trace();
    if level == 0 || (level == 1 && result.is_ok()) {
        return;
    }
    let file = if request.options & MEMORY_SOURCE != 0 {
        "memory".to_string()
    } else {
        let files = WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner());
        let source = request.source as usize;
        files.iter().find(|f| f.0 == source).map_or_else(|| "?".to_string(), |f| f.1.clone())
    };
    let hr = match result {
        Ok(()) => 0,
        Err(hr) => *hr as u32,
    };
    tracing::info!(
        file,
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        to_pages = request.options & PAGE_DESTINATION != 0,
        options = format_args!("{:#x}", request.options),
        ms = started.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        hr = format_args!("{hr:#010x}"),
        "walls trace: a read request is done"
    );
}

/// The streaming log (`VICTORY_DSTORAGE_LOG=<file>`): a line for every
/// request (`R`: queue, number, file, offset, source bytes, destination
/// bytes, options, when enqueued, submitted, started, done, result), every
/// status entry written (`S`: array, number, when enqueued, when written),
/// the title's first look at it after (`P`: array, when written, when
/// seen), every file opened (`F`), and each second what the title's mapping
/// calls cost (`M`, `xmem::map_costs`). Times are milliseconds since the
/// Unix epoch.
pub(crate) mod stream_log {
    use super::*;
    use std::io::Write;

    type Log = Mutex<std::io::BufWriter<std::fs::File>>;

    fn log() -> Option<&'static Log> {
        static LOG: OnceLock<Option<Log>> = OnceLock::new();
        LOG.get_or_init(|| {
            let path = std::env::var_os("VICTORY_DSTORAGE_LOG")?;
            let file = std::fs::File::create(&path).ok()?;
            std::thread::spawn(|| {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    if let Some(costs) = super::super::xmem::map_costs() {
                        line(format_args!("M\t{}\t{costs}", now()));
                    }
                    if let Some(log) = log() {
                        let _ = log.lock().unwrap_or_else(|e| e.into_inner()).flush();
                    }
                }
            });
            Some(Mutex::new(std::io::BufWriter::with_capacity(1 << 20, file)))
        })
        .as_ref()
    }

    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_LOG").is_some())
    }

    /// Milliseconds since the Unix epoch.
    pub(super) fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_millis() as u64)
    }

    pub(super) fn line(text: std::fmt::Arguments) {
        if let Some(log) = log() {
            let _ = writeln!(log.lock().unwrap_or_else(|e| e.into_inner()), "{text}");
        }
    }

    pub(super) fn request(job: &Job, started: std::time::Instant, result: &Result<(), HRESULT>) {
        if !on() {
            return;
        }
        let now = now();
        let ago = |t: Option<std::time::Instant>| now - t.map_or(0, |t| t.elapsed().as_millis() as u64);
        let r = &job.request;
        line(format_args!(
            "R\t{}\t{}\t{:x}\t{}\t{}\t{}\t{:x}\t{}\t{}\t{}\t{now}\t{:x}",
            job.lane,
            job.seq,
            r.source as usize,
            r.offset,
            r.source_size,
            r.destination_size,
            r.options,
            ago(job.note.enqueued),
            ago(job.note.submitted),
            ago(Some(started)),
            result.err().unwrap_or(0)
        ));
    }
}

/// The priority the workers run at (`VICTORY_DSTORAGE_PRIORITY=<n>`, from -2
/// to 0; not given: normal, as made). The title's loading made 10,000
/// requests a second of some 60 KB (reads from the file cache and copies
/// into the destination, 3 to 4.6 workers of 16 busy for 30 s in a run with
/// `VICTORY_DSTORAGE_STATS=1`), at the same priority as the threads that
/// prepare the frames and the title's own workers, with every processor
/// busy: the freezes of that minute named a worker in 'streaming: a
/// request' while the thread that sends the frame stood ready. Below normal
/// the readers take what the frame's threads leave; the loading, which
/// waits for them, takes a little longer when the processors are all busy.
fn worker_priority() -> Option<i32> {
    static PRIORITY: OnceLock<Option<i32>> = OnceLock::new();
    *PRIORITY.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_PRIORITY")
            .ok()
            .and_then(|v| v.trim().parse::<i32>().ok())
            .map(|p| p.clamp(-2, 0))
            .filter(|&p| p != 0)
    })
}

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler) {
    if let Some(priority) = worker_priority() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        // SAFETY: this thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    }
    // Loading waits for these, a frame does not: under the title's recorders
    // with `VICTORY_HELPERS_LOW` (a no-op unless it is named).
    victory_gpu::register_off_chain_thread();
    let reuse_source = source_scratch_on();
    let mut source_scratch = Vec::new();
    let mut lanes = scheduler.lock();
    loop {
        let Some(mut job) = lanes.start() else {
            if source_scratch.capacity() != 0 {
                // Drop outside the scheduler lock and recheck before sleeping.
                drop(lanes);
                source_scratch = Vec::new();
                lanes = scheduler.lock();
                continue;
            }
            lanes.idle_workers += 1;
            lanes = scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
            lanes.idle_workers -= 1;
            continue;
        };
        drop(lanes);
        let started = std::time::Instant::now();
        let traced = Traced::start(&job);
        let reading = victory_gpu::timeline::span("streaming: a request");
        let (cycles, time) = (thread_cycles(), thread_time());
        let result = execute_with_source(&job.request, job.into.as_ref(), &mut source_scratch, reuse_source);
        // Request-local decode buffers and all file borrows are gone after
        // execute. Only the optional bounded initialized worker scratch
        // can remain, without any request or title references.
        // Landing a mip can synchronously wait for GPU upload scheduling;
        // do not hold scarce source staging while it does so. The request's
        // destination, status, and `into` hold remain live until `finish`.
        if matches!(job.into.as_ref(), Some(Destination::Buffer(_))) && job.staging != 0 {
            let mut available = scheduler.lock();
            available.release_staging(&mut job);
            if std::mem::take(&mut available.starved) {
                scheduler.wake_workers(&available, available.idle_workers);
            }
        }
        // A mip handle's buffer: its bytes are landed before the status entry after the request is written
        // (`finish`), and the request's hold on the buffer goes.
        reading.end();
        if let Some(into) = job.into.take() {
            let landing = victory_gpu::timeline::span("streaming: mips::landed");
            victory_gpu::mips::landed(into, result.is_ok());
            landing.end();
        }
        charge(3, cycles);
        if time != 0 {
            CPU[4].fetch_add(thread_time().wrapping_sub(time), Ordering::Relaxed);
        }
        walls_request(&job.request, &result, started);
        stream_log::request(&job, started, &result);
        if let Some(traced) = traced {
            traced.end(&job, &result);
        }
        // Closing the last file handle must precede completion and run outside the scheduler lock.
        drop(job.file.take());
        lanes = scheduler.lock();
        lanes.finish(&job, result);
        let window = lanes.count(&job, started);
        if std::mem::take(&mut lanes.starved) {
            scheduler.wake_workers(&lanes, lanes.idle_workers);
        }
        scheduler.notify_finished(&lanes);
        // Written with the scheduler's lock let go: the title takes it at
        // every enqueue and submit, and a line goes to a pipe the launcher
        // reads one line at a time. Only when it is written at all.
        let remaps = window.is_some().then(victory_gpu::title_memory::map_stats::take).flatten();
        if let Some(window) = window
            && (stats() || tracing::enabled!(tracing::Level::DEBUG) || submit_phase_on() || reuse_source || private_zlib_chunks_on())
        {
            drop(lanes);
            if let Some(line) = &remaps {
                tracing::info!("{line}");
            }
            if stats() || tracing::enabled!(tracing::Level::DEBUG) {
                window.log();
            }
            if submit_phase_on() {
                submit_phase_report();
            }
            if reuse_source { source_scratch_line(); }
            if private_zlib_chunks_on() { private_zlib_line(); }
            lanes = scheduler.lock();
        } else if let Some(line) = remaps {
            drop(lanes);
            tracing::info!("{line}");
            lanes = scheduler.lock();
        }
    }
}

/// Whether the storage summary is an info line, so that a release build's
/// log has it (`VICTORY_DSTORAGE_STATS=1`, off by default; without it the
/// line is debug, which only a diagnostics build can show). It says how
/// much came in, how long the workers stood inside file reads, and how long
/// the title waited from a submit to its status entry: the numbers that say
/// whether a frame waits for the disk once the files are not all in
/// memory, and by which changes to how files are read are judged. It saves
/// nothing itself. `VICTORY_DSTORAGE_LOG` already gives a line per request;
/// this is the cheap summary beside the frame lines. Compiled only, not
/// read from a run yet.
fn stats() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_STATS").is_some_and(|v| v == "1"))
}

/// Bytes the workers read from files (memory sources read none), for the
/// summary ([`Lanes::count`]).
static FILE_BYTES: AtomicU64 = AtomicU64::new(0);

/// With [`stats`]: the longest time from a submit to the status entry it
/// carried, in microseconds, since the last summary. An entry with no read
/// ahead of it is written inside the submit itself and reads 0; entries
/// dropped with a closed queue are never counted.
static STATUS_LONGEST: AtomicU64 = AtomicU64::new(0);

/// What [`Lanes::count`] summed over one window.
struct Window {
    /// The window's length: from its first start to the first request that
    /// finished 5 s or more after it, so a window after a pause covers the
    /// pause.
    secs: f64,
    requests: u64,
    /// Written to destinations, and read from files.
    bytes: u64,
    file_bytes: u64,
    /// Worker seconds: busy with requests, inside file reads, on BCPack.
    busy: f64,
    reading: f64,
    /// Processor time (not wall) of the workers in all, and the shares of it
    /// that the file read, zlib and BCPack took (the rest is the copy into
    /// the destination, the notices and the page lookups).
    cpu: f64,
    cpu_shares: [f64; 3],
    bcpack: f64,
    bcpack_bytes: u64,
    /// Starts turned away for staging room (one request can be turned away
    /// many times).
    refused: u64,
    /// Requests still waiting.
    waiting: usize,
    longest_status_us: u64,
}

impl Window {
    /// Info with [`stats`], debug without; never under the scheduler's lock.
    fn log(&self) {
        let per_s = |x: f64| x / self.secs.max(1e-9);
        if stats() {
            tracing::info!(
                "dstorage, the last {:.1} s: {} requests, {:.1} MB written to destinations ({:.1} MB/s), {:.1} MB read \
                 from files; worker ms: {:.0} busy ({:.2} workers), {:.0} inside file reads (retries and the copy into the \
                 destination included), {:.0} on BCPack ({} MB); processor time of the workers {:.0} ms, of it {:.0} % file read, {:.0} % zlib, {:.0} % BCPack, {:.0} % the rest (copy into the destination, notices, page lookups); {} starts turned away for staging room; {} requests still \
                 waiting; the longest from a submit to its status entry {:.1} ms (VICTORY_DSTORAGE_STATS)",
                self.secs,
                self.requests,
                self.bytes as f64 / 1e6,
                per_s(self.bytes as f64) / 1e6,
                self.file_bytes as f64 / 1e6,
                self.busy * 1e3,
                per_s(self.busy),
                self.reading * 1e3,
                self.bcpack * 1e3,
                self.bcpack_bytes / 1_000_000,
                self.cpu * 1e3,
                self.cpu_shares[0] * 100.0,
                self.cpu_shares[1] * 100.0,
                self.cpu_shares[2] * 100.0,
                (1.0 - self.cpu_shares.iter().sum::<f64>()).max(0.0) * 100.0,
                self.refused,
                self.waiting,
                self.longest_status_us as f64 / 1e3
            );
        } else {
            tracing::debug!(
                requests = self.requests,
                mb_per_s = format_args!("{:.1}", per_s(self.bytes as f64) / 1e6),
                busy_workers = format_args!("{:.2}", per_s(self.busy)),
                reading_workers = format_args!("{:.2}", per_s(self.reading)),
                staging_waits = self.refused,
                bcpack_mb = self.bcpack_bytes / 1_000_000,
                bcpack_workers = format_args!("{:.2}", per_s(self.bcpack)),
                waiting = self.waiting,
                "dstorage: last {:.1} s",
                self.secs
            );
        }
    }
}

impl Lanes {
    /// Index a read when the queue accepts it, including before Submit.
    /// Moving it to the worker queue must not make the pager see a gap.
    fn queue_command(&mut self, id: u64, command: Command) {
        if let Command::Read(read) = &command {
            self.destinations.add(address_destination(&read.request));
        }
        self.lanes.get_mut(&id).expect("accepted queue").unsubmitted.push(command);
    }

    /// The queue closes without executing its unstarted requests. Running
    /// requests stay indexed until `finish` has written their destination.
    fn cancel_unstarted(&mut self, id: u64, files: &mut Vec<FileHold>) -> Vec<Destination> {
        let Some(lane) = self.lanes.get_mut(&id) else {
            return Vec::new();
        };
        lane.closed = true;
        let mut dropped = Vec::new();
        let reads = lane.unsubmitted.drain(..).filter_map(|command| match command {
            Command::Read(read) => Some(read),
            Command::Status(_) => None,
        }).chain(lane.reads.drain(..).map(|(_, read)| read));
        for read in reads {
            self.destinations.remove(address_destination(&read.request));
            files.extend(read.file);
            if let Some(into) = read.into {
                dropped.push(into);
            }
        }
        lane.statuses.clear(); // releases their arrays
        dropped
    }

    /// Reads submitted and not yet started, over all queues.
    fn waiting(&self) -> usize {
        self.lanes.values().map(|l| l.reads.len()).sum()
    }

    /// Tells the lines under the frame rate (`victory_gpu::loading`) how
    /// many reads wait; called under the scheduler's lock wherever that
    /// number changes, so the overlay needs no lock of its own.
    fn publish_waiting(&self) {
        victory_gpu::loading::DSTORAGE_WAITING.store(
            u32::try_from(self.waiting()).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
    }

    /// Counts a finished request; about every 5 s the window's sums, for
    /// the caller to write once the lock is let go ([`Window::log`]).
    fn count(&mut self, job: &Job, started: std::time::Instant) -> Option<Window> {
        let (requests, bytes, busy) = &mut self.done;
        *requests += 1;
        *bytes += u64::from(job.request.destination_size);
        *busy += started.elapsed();
        if job.request.options & BCPACK != 0 {
            self.bcpack.0 += u64::from(job.request.destination_size);
            self.bcpack.1 += started.elapsed();
        }
        let since = *self.since.get_or_insert(started);
        let elapsed = since.elapsed();
        if elapsed.as_secs() < 5 {
            return None;
        }
        // (Taken once a window, whether the line is written or not.)
        let refused = std::mem::take(&mut self.refused);
        let window = Window {
            secs: elapsed.as_secs_f64(),
            requests: *requests,
            bytes: *bytes,
            file_bytes: FILE_BYTES.swap(0, Ordering::Relaxed),
            busy: busy.as_secs_f64(),
            reading: READING.swap(0, Ordering::Relaxed) as f64 / 1e9,
            cpu: CPU[4].swap(0, Ordering::Relaxed) as f64 / 1e7,
            cpu_shares: {
                let taken: [u64; 4] = std::array::from_fn(|i| CPU[i].swap(0, Ordering::Relaxed));
                let all = taken[3].max(1) as f64;
                [taken[0] as f64 / all, taken[1] as f64 / all, taken[2] as f64 / all]
            },
            bcpack: self.bcpack.1.as_secs_f64(),
            bcpack_bytes: self.bcpack.0,
            refused,
            waiting: self.waiting(),
            longest_status_us: STATUS_LONGEST.swap(0, Ordering::Relaxed),
        };
        self.done = Default::default();
        self.bcpack = Default::default();
        self.since = None;
        Some(window)
    }

    /// The real-time queue other than `winner` whose next read the title is waiting for, the earliest polled first:
    /// the read stands before the queue's first status entry, the title has asked for that entry, and the staging
    /// buffer has room.
    fn polled(&self, winner: u64, fits: impl Fn(u64) -> bool) -> Option<u64> {
        let waited = self.lanes.iter().filter_map(|(&id, lane)| {
            if lane.class != REALTIME || id == winner {
                return None;
            }
            let (seq, read) = lane.reads.front()?;
            let (barrier, status) = lane.statuses.front()?;
            if seq >= barrier || !fits(staging_bytes(&read.request)) {
                return None;
            }
            let polled = status.polled().load(Ordering::Relaxed);
            (polled != 0).then_some((polled, *seq, id))
        });
        waited.min().map(|(.., id)| id)
    }

    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes (a real-time one: the one
    /// submitted first, or polled; [`in_order`]), if the staging buffer
    /// has room for it (or nothing else holds any). Other queues may pass a
    /// blocked winner a bounded number of times while staging is occupied.
    fn start(&mut self) -> Option<Job> {
        if let Some(blocked) = self.blocked
            && !self.lanes.get(&blocked.lane)
                .and_then(|lane| lane.reads.front())
                .is_some_and(|(seq, _)| *seq == blocked.seq)
        {
            self.blocked = None;
        }
        let clock = self.clock;
        let staged = self.staged;
        let capacity = self.staging;
        let in_order = self.in_order;
        let key = |lane: &Lane, seq: u64| {
            let share = if in_order && lane.class == REALTIME { 0 } else { lane.clock };
            (clock[lane.class], lane.class, share, seq)
        };
        let fits = |size: u64| staged == 0 || staged.saturating_add(size) <= capacity;
        let (_, winner, winner_seq, winner_size) = self.lanes.iter()
            .filter_map(|(&id, lane)| {
                let (seq, read) = lane.reads.front()?;
                Some((key(lane, *seq), id, *seq, staging_bytes(&read.request)))
            })
            .min_by_key(|&(priority, _, _, _)| priority)?;
        let id = if fits(winner_size) {
            if self.blocked.is_some_and(|blocked| blocked.lane == winner && blocked.seq == winner_seq) {
                self.blocked = None;
            }
            winner
        } else {
            let bypasses = self.blocked.map_or(0, |blocked| blocked.bypasses);
            if self.blocked.is_none_or(|blocked| blocked.lane != winner || blocked.seq != winner_seq) {
                self.blocked = Some(BlockedWinner { lane: winner, seq: winner_seq, bypasses });
            }
            if bypasses >= MAX_HOL_BYPASS {
                self.starved = true;
                self.refused += 1;
                return None;
            }
            let Some(bypass) = self.lanes.iter()
                .filter_map(|(&id, lane)| {
                    let (seq, read) = lane.reads.front()?;
                    fits(staging_bytes(&read.request)).then_some((key(lane, *seq), id))
                })
                .min_by_key(|&(priority, _)| priority)
                .map(|(_, id)| id)
            else {
                self.starved = true;
                self.refused += 1;
                return None;
            };
            if let Some(blocked) = &mut self.blocked {
                blocked.bypasses += 1;
            }
            bypass
        };
        // A polled read ahead of the oldest: never in place of a staging bypass, and only within the class.
        let mut id = id;
        if in_order && id == winner && self.lanes[&id].class == REALTIME {
            match self.polled(id, fits) {
                Some(waited) if self.overrides < MAX_OVERRIDES => {
                    self.overrides += 1;
                    id = waited;
                }
                _ => self.overrides = 0,
            }
        }
        let lane = self.lanes.get_mut(&id)?;
        let class = lane.class;
        let (seq, Read { request, note, .. }) = lane.reads.front()?;
        let (seq, request, note) = (*seq, *request, *note);
        let staging = staging_bytes(&request);
        let (_, Read { into, file, .. }) = lane.reads.pop_front()?;
        lane.running.insert(seq);
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        let job = Job {
            lane: id,
            seq,
            request,
            file,
            note,
            staging,
            into,
        };
        // the pop above is what changed the count
        self.publish_waiting();
        Some(job)
    }

    /// Frees the request's temporary source/decode staging while leaving its
    /// destination and completion outstanding until synchronous mip landing.
    fn release_staging(&mut self, job: &mut Job) {
        self.staged -= std::mem::take(&mut job.staging);
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        self.destinations.remove(address_destination(&job.request));
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            lane.running.remove(&job.seq);
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers; `early` when the
    /// title has not asked for it ([`queue`]).
    fn submit(&mut self, id: u64, early: bool) {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        trace_batch(id, &lane.unsubmitted, early);
        for command in lane.unsubmitted.drain(..) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(mut read) => {
                    read.note.submitted(&read.request, early);
                    lane.reads.push_back((seq, read));
                }
                Command::Status(mut status) => {
                    if stats() {
                        status.submitted = Some(std::time::Instant::now());
                    }
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        lane.flush();
        self.publish_waiting();
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 2).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeSet::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first().copied()).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            if stream_log::on() {
                let at = stream_log::now();
                stream_log::line(format_args!("S\t{:x}\t{seq}\t{}\t{at}", status.array as usize, status.enqueued));
                status.written().store(at, Ordering::Relaxed);
            }
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            if let Some(at) = status.submitted {
                STATUS_LONGEST.fetch_max(at.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// Upper bound of temporary bytes a running request may hold in addition
/// to its source/destination owned by the title. Keep the 32 MiB concurrency
/// gate conservative: a file read can hold an input buffer, ZLIB followed
/// by BCPack holds the inflated intermediate too, and a compressed physical
/// destination may require a contiguous decoded-output buffer.
///
/// Plain file reads currently land directly in the destination (read_into,
/// by_pieces), so charging their source size is a conservative reservation,
/// not a claim that this path always allocates a second host buffer.
fn staging_bytes(request: &Request) -> u64 {
    let from_file = request.options & MEMORY_SOURCE == 0;
    let two_stages = request.options & ZLIB != 0 && request.options & BCPACK != 0;
    let compressed = request.options & (ZLIB | BCPACK) != 0;
    let pages = request.options & PAGE_DESTINATION != 0;
    u64::from(from_file) * u64::from(request.source_size)
        + u64::from(two_stages) * u64::from(request.intermediate_size)
        + u64::from(compressed && pages) * u64::from(request.destination_size)
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    if !lanes.lanes.contains_key(&id) {
        return;
    }
    let mut files = Vec::new();
    let dropped = lanes.cancel_unstarted(id, &mut files);
    lanes.publish_waiting();
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes.finished_waiters += 1;
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
        lanes.finished_waiters -= 1;
    }
    lanes.lanes.remove(&id);
    scheduler.notify_finished(&lanes);
    drop(lanes);
    drop(files);
    // The mip subsystem may complete a change and queue GPU work here.
    // Do not hold the storage scheduler lock across that boundary.
    for into in dropped {
        victory_gpu::mips::landed(into, false);
    }
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers.
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

const PAGE: usize = 64 * 1024;

/// A file source stays alive from enqueue to completion, even if the caller
/// releases its own reference. Memory sources and unsupported requests are not file objects.
/// Adapted from Clancy's DirectStorage lifetime fix (82c43071).
struct FileHold(*mut Instance<File>);

impl FileHold {
    fn acquire(request: &Request) -> Option<Self> {
        if request.options & !(ZLIB | BCPACK | PAGE_DESTINATION) != 0 || request.source.is_null() {
            return None;
        }
        let file = request.source.cast_mut().cast::<Instance<File>>();
        add_ref_instance(file);
        Some(Self(file))
    }
}

impl Drop for FileHold {
    fn drop(&mut self) {
        release(self.0);
    }
}

enum Command {
    Read(Read),
    Status(Status),
}

/// A refused command never runs, but its mip destination still needs the
/// completion notification that a failed worker read would have sent.
fn drop_unrun(command: Command) {
    if let Command::Read(Read { into: Some(into), .. }) = command {
        victory_gpu::mips::landed(into, false);
    }
}

/// An enqueued request, and what the trace knows of it.
struct Read {
    request: Request,
    file: Option<FileHold>,
    note: Note,
    /// Where its bytes go when that is not title memory: a mip handle's
    /// transient buffer (`victory_gpu::mips::destination`, `VICTORY_STREAM_PAGER`),
    /// asked at the enqueue and held to the request's end, or refused. None:
    /// title memory, as always.
    into: Option<Destination>,
}

/// The streaming trace (`VICTORY_DSTORAGE_TRACE`): 0 or unset: off; 1: a
/// line for every batch, and for every request whose page list, or whose
/// pages' mapping, changed when it should not have, or whose bytes another
/// running request writes too; 2: a line for every request.
fn trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_TRACE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

/// When a request was enqueued and submitted, and what its page list held
/// then (a hash; 0 without a list). Only filled in for the trace, but for
/// `early`.
#[derive(Clone, Copy, Default)]
struct Note {
    enqueued: Option<std::time::Instant>,
    at_enqueue: u64,
    submitted: Option<std::time::Instant>,
    at_submit: u64,
    /// Started before the title's submit.
    early: bool,
}

impl Note {
    fn enqueued(request: &Request) -> Note {
        match trace() {
            0 if stream_log::on() => Note { enqueued: Some(std::time::Instant::now()), ..Note::default() },
            0 => Note::default(),
            _ => Note {
                enqueued: Some(std::time::Instant::now()),
                at_enqueue: list_hash(request),
                ..Note::default()
            },
        }
    }

    fn submitted(&mut self, request: &Request, early: bool) {
        self.early = early;
        if trace() > 0 || stream_log::on() {
            self.submitted = Some(std::time::Instant::now());
        }
        if trace() > 0 {
            self.at_submit = list_hash(request);
        }
    }
}

/// A hash of the page numbers a request's list holds now; 0 without one.
fn list_hash(request: &Request) -> u64 {
    list_of(request).map_or(0, |pages| {
        // FNV-1a; never 0.
        pages.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &p| (h ^ p as u64).wrapping_mul(0x100_0000_01b3)) | 1
    })
}

/// The page numbers a request's list holds now.
fn list_of(request: &Request) -> Option<Vec<usize>> {
    (request.options & PAGE_DESTINATION != 0 && !request.destination.is_null()).then(|| {
        let (offset, len) = Traced::bytes(request);
        read_list(request.destination.cast(), offset, len)
    })
}

/// The trace's line for a batch: how much of it goes to pages, and how many
/// of those lists the title filled in since it enqueued them (its protocol:
/// most of them; a batch started `early` runs on what they held before).
fn trace_batch(queue: u64, commands: &[Command], early: bool) {
    if trace() == 0 {
        return;
    }
    let reads = || {
        commands.iter().filter_map(|c| match c {
            Command::Read(read) => Some(read),
            Command::Status(_) => None,
        })
    };
    let (mut to_pages, mut filled, mut empty) = (0, 0, 0);
    for read in reads().filter(|r| r.request.options & PAGE_DESTINATION != 0) {
        to_pages += 1;
        filled += usize::from(list_hash(&read.request) != read.note.at_enqueue);
        empty += usize::from(list_of(&read.request).is_some_and(|l| l.contains(&0)));
    }
    tracing::info!(
        queue,
        early,
        commands = commands.len(),
        to_pages,
        lists_filled_since_enqueued = filled,
        lists_not_filled = empty,
        oldest_ms = reads().next().and_then(|r| r.note.enqueued).map_or(0, |t| t.elapsed().as_millis() as u64),
        "dstorage trace: a batch"
    );
}

/// The bytes of pages that running requests write, for the trace: by page
/// number, the request and its bytes in the page.
type Writers = HashMap<usize, Vec<(u64, usize, usize)>>;
static WRITERS: Mutex<Option<Writers>> = Mutex::new(None);

/// A running request in the trace.
struct Traced {
    pages: Vec<usize>,
    at_start: u64,
    shown: Vec<(usize, usize)>,
}

impl Traced {
    fn start(job: &Job) -> Option<Traced> {
        if trace() == 0 {
            return None;
        }
        let at_start = list_hash(&job.request);
        let pages = list_of(&job.request).unwrap_or_default();
        let (offset, len) = Traced::bytes(&job.request);
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for (i, &page) in pages.iter().enumerate().filter(|(_, p)| **p != 0) {
                let from = offset.max(i * PAGE) - i * PAGE;
                let to = (offset + len).min((i + 1) * PAGE) - i * PAGE;
                let others = writers.entry(page).or_default();
                for &(other, a, b) in others.iter().filter(|&&(_, a, b)| a < to && from < b) {
                    tracing::warn!(
                        page,
                        from,
                        to,
                        seq = job.seq,
                        other,
                        other_from = a,
                        other_to = b,
                        id = "E-HLE-DSTORAGE-DSTORAGE-TRACE-TWO-RUNNING",
                        "dstorage trace: two running requests write the same bytes of a page"
                    );
                }
                others.push((job.seq, from, to));
            }
        }
        let shown = super::xmem::pages_shown(&pages, offset, len);
        Some(Traced { pages, at_start, shown })
    }

    /// Where in its first page a request's destination starts, and its size.
    fn bytes(request: &Request) -> (usize, usize) {
        ((request.page_offset & 0xffff) as usize, request.destination_size as usize)
    }

    fn end(self, job: &Job, result: &Result<(), HRESULT>) {
        let (offset, len) = Traced::bytes(&job.request);
        let at_end = list_hash(&job.request);
        let moved = super::xmem::pages_shown(&self.pages, offset, len) != self.shown;
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for page in &self.pages {
                if let Some(others) = writers.get_mut(page) {
                    others.retain(|w| w.0 != job.seq);
                    if others.is_empty() {
                        writers.remove(page);
                    }
                }
            }
        }
        let note = &job.note;
        // A request of the title's submit: its list is filled in by then,
        // and stays.
        let late = note.at_submit != self.at_start || self.at_start != at_end;
        if trace() < 2 && !late && !moved && !note.early && result.is_ok() {
            return;
        }
        let since = |t: Option<std::time::Instant>| t.map_or(0, |t| t.elapsed().as_millis() as u64);
        tracing::info!(
            seq = job.seq,
            queue = job.lane,
            early = note.early,
            list = format_args!("{:p}", job.request.destination),
            page_offset = job.request.page_offset,
            size = len,
            enqueued_ms_ago = since(note.enqueued),
            submitted_ms_ago = since(note.submitted),
            at_enqueue = format_args!("{:016x}", note.at_enqueue),
            at_submit = format_args!("{:016x}", note.at_submit),
            at_start = format_args!("{:016x}", self.at_start),
            at_end = format_args!("{at_end:016x}"),
            list_changed_late = late,
            mapping_changed = moved,
            first_page = self.pages.first().copied().unwrap_or(0),
            ok = result.is_ok(),
            "dstorage trace: a request"
        );
    }
}

/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// For the log.
    enqueued: u64,
    /// With [`stats`]: when the title submitted it.
    submitted: Option<std::time::Instant>,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }

    fn written(&self) -> &AtomicU64 {
        // SAFETY: as above.
        &unsafe { &*self.array }.state.written[self.index as usize]
    }

    fn polled(&self) -> &AtomicU64 {
        // SAFETY: as above.
        &unsafe { &*self.array }.state.polled[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let note = Note::enqueued(&request);
    // `VICTORY_STREAM_PAGER`: a destination in a mip handle's buffer is held from here on (`victory_gpu::mips::landed`).
    let into = victory_gpu::mips::on()
        .then(|| address_destination(&request))
        .flatten()
        .map(|(at, len)| victory_gpu::mips::destination(at, len))
        .filter(|d| !matches!(d, Destination::Title));
    let file = FileHold::acquire(&request);
    queue(this, Command::Read(Read { request, file, note, into }));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(state) = (unsafe { array.as_ref() }).map(|a| &a.state) else {
        return;
    };
    let Some(entry) = state.entries.get(index as usize) else {
        tracing::warn!(index, id = "E-HLE-DSTORAGE-DSTORAGE-STATUS-ENTRY-OUT", "dstorage: status entry out of range");
        return;
    };
    state.polled[index as usize].store(0, Ordering::Relaxed);
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    let enqueued = stream_log::now();
    queue(this, Command::Status(Status { array, index, enqueued, submitted: None }));
}

/// Whether a queue submits itself once half of it is enqueued
/// (`VICTORY_DSTORAGE_HALF=1`), as DirectStorage for the PC does and as ours
/// did. The title's batches (up to 4,095 requests, in queues of 4,159) hold
/// more than half now and then, and it maps the pages they go to and fills
/// in their page lists in its own submit, after it has enqueued them all
/// (the batch's mapping list first, which writes the page lists; then the
/// status entry; then our submit). So 2,079 requests, three or four times a load, ran on lists of
/// page 0, or, worse, of the pages the addresses had shown before: their
/// data went into whatever those pages belonged to by then, and the pages it
/// was for stayed as they were.
fn half_submits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_HALF").is_some_and(|v| v == "1"))
}

/// Adds a command to the queue; blocks while the queue is full. A queue
/// that is full of commands nobody submitted submits itself, since nothing
/// else could make room.
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        drop_unrun(command);
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            drop(lanes);
            drop_unrun(command);
            return;
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        if !lane.unsubmitted.is_empty() && lane.reads.is_empty() && lane.running.is_empty() {
            tracing::warn!(
                queue = id,
                commands = lane.unsubmitted.len(),
                id = "E-HLE-DSTORAGE-DSTORAGE-QUEUE-FULL-COMMANDS",
                "dstorage: a queue full of commands that are not submitted submits itself"
            );
            let n = lane.unsubmitted.len();
            lanes.submit(id, true);
            scheduler.wake_workers(&lanes, n);
            continue;
        }
        lanes.finished_waiters += 1;
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
        lanes.finished_waiters -= 1;
    }
    lanes.queue_command(id, command);
    let lane = lanes.lanes.get(&id).expect("accepted queue");
    if half_submits() && lane.unsubmitted.len() >= (lane.capacity / 2).max(1) {
        let n = lane.unsubmitted.len();
        lanes.submit(id, true);
        scheduler.wake_workers(&lanes, n);
    }
}

/// `VICTORY_DSTORAGE_SUBMIT_PHASE=1` measures the title's Submit call without
/// changing its scheduler operations. Off means no clock reads, events, or
/// extra spans. Set the capture's `victory_hle::modules::dstorage=info` filter
/// to receive bounded batches from a storage worker outside the scheduler lock.
fn submit_phase_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_SUBMIT_PHASE").is_some_and(|v| v == "1"))
}

/// Every sample has three disjoint measured phases (lock, submit, wake). Each
/// phase has two independently QPC-bracketed TSC stamps, not the flight's
/// relative TSC origin. The same absolute QPC counter is in `frame ends, qpc`;
/// flight spans require an independent QPC/TSC anchor to join by time. Neither
/// clock identifies a particular GPU submission or displayed Present.
#[derive(Clone, Copy, Default)]
struct SubmitPhaseStamp {
    qpc: u64,
    tsc: u64,
    bracket_ticks: u64,
}

#[derive(Clone, Copy, Default)]
struct SubmitPhaseSample {
    uid: u64,
    stamps: [SubmitPhaseStamp; 6],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    // These kernel32 exports need no extra Cargo feature or dependency.
    fn QueryPerformanceCounter(ticks: *mut i64) -> i32;
    fn QueryPerformanceFrequency(ticks: *mut i64) -> i32;
}

fn submit_phase_stamp() -> SubmitPhaseStamp {
    // SAFETY: x86-64 has RDTSC; QPC writes only its local i64 out parameter.
    let before = unsafe { core::arch::x86_64::_rdtsc() };
    let mut qpc = 0i64;
    // SAFETY: the out parameter is valid, and a failed query is marked invalid.
    let valid = unsafe { QueryPerformanceCounter(&mut qpc) } != 0;
    // SAFETY: as for the first RDTSC above.
    let after = unsafe { core::arch::x86_64::_rdtsc() };
    let width = after.wrapping_sub(before);
    SubmitPhaseStamp {
        qpc: if valid { qpc.max(0) as u64 } else { 0 },
        tsc: before.wrapping_add(width / 2),
        bracket_ticks: width,
    }
}

/// The ring is never acquired while the scheduler is locked. Each writer
/// claims a slot by a single atomic CAS; a contested or overwritten event is
/// reported as loss, never waited upon. A worker drains at most 512 entries
/// once per existing storage summary window, not on the title's calling path.
const SUBMIT_PHASE_CAP: usize = 512;

struct SubmitPhaseSlot {
    version: AtomicU64,
    qpc: [AtomicU64; 6],
    tsc: [AtomicU64; 6],
    brackets: [AtomicU64; 6],
}

impl SubmitPhaseSlot {
    const fn new() -> Self {
        Self {
            version: AtomicU64::new(0),
            qpc: [const { AtomicU64::new(0) }; 6],
            tsc: [const { AtomicU64::new(0) }; 6],
            brackets: [const { AtomicU64::new(0) }; 6],
        }
    }

    fn write(&self, sample: SubmitPhaseSample) -> bool {
        let busy = sample.uid << 1 | 1;
        let old = self.version.load(Ordering::Acquire);
        if old & 1 != 0 || old >= busy {
            return false;
        }
        if self.version.compare_exchange(old, busy, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return false;
        }
        for (i, stamp) in sample.stamps.iter().enumerate() {
            self.qpc[i].store(stamp.qpc, Ordering::Relaxed);
            self.tsc[i].store(stamp.tsc, Ordering::Relaxed);
            self.brackets[i].store(stamp.bracket_ticks, Ordering::Relaxed);
        }
        self.version.store(sample.uid << 1, Ordering::Release);
        true
    }

    fn read(&self) -> Option<SubmitPhaseSample> {
        let version = self.version.load(Ordering::Acquire);
        if version == 0 || version & 1 != 0 {
            return None;
        }
        let stamps = std::array::from_fn(|i| SubmitPhaseStamp {
            qpc: self.qpc[i].load(Ordering::Relaxed),
            tsc: self.tsc[i].load(Ordering::Relaxed),
            bracket_ticks: self.brackets[i].load(Ordering::Relaxed),
        });
        (self.version.load(Ordering::Acquire) == version).then_some(SubmitPhaseSample { uid: version >> 1, stamps })
    }
}

struct SubmitPhaseRecorder {
    next_uid: AtomicU64,
    lost: AtomicU64,
    reporting: AtomicBool,
    slots: [SubmitPhaseSlot; SUBMIT_PHASE_CAP],
    seen: [AtomicU64; SUBMIT_PHASE_CAP],
}

struct SubmitPhaseBatch {
    samples: Vec<SubmitPhaseSample>,
    lost: u64,
}

impl SubmitPhaseRecorder {
    const fn new() -> Self {
        Self {
            next_uid: AtomicU64::new(0),
            lost: AtomicU64::new(0),
            reporting: AtomicBool::new(false),
            slots: [const { SubmitPhaseSlot::new() }; SUBMIT_PHASE_CAP],
            seen: [const { AtomicU64::new(0) }; SUBMIT_PHASE_CAP],
        }
    }

    fn next_uid(&self) -> u64 {
        self.next_uid.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn record(&self, sample: SubmitPhaseSample) {
        let i = sample.uid as usize % SUBMIT_PHASE_CAP;
        let previous = self.slots[i].version.load(Ordering::Acquire);
        if !self.slots[i].write(sample) {
            self.lost.fetch_add(1, Ordering::Relaxed);
        } else if previous != 0 && previous & 1 == 0 && previous >> 1 > self.seen[i].load(Ordering::Relaxed) {
            // Older completed evidence was overwritten before a worker read it.
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn drain(&self) -> Option<SubmitPhaseBatch> {
        if self.reporting.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            return None;
        }
        struct Release<'a>(&'a AtomicBool);
        impl Drop for Release<'_> {
            fn drop(&mut self) { self.0.store(false, Ordering::Release); }
        }
        let _release = Release(&self.reporting);
        let mut samples = Vec::new();
        for (slot, seen) in self.slots.iter().zip(&self.seen) {
            if let Some(sample) = slot.read()
                && sample.uid > seen.load(Ordering::Relaxed)
            {
                seen.store(sample.uid, Ordering::Relaxed);
                samples.push(sample);
            }
        }
        samples.sort_unstable_by_key(|sample| sample.uid);
        Some(SubmitPhaseBatch { samples, lost: self.lost.swap(0, Ordering::Relaxed) })
    }
}

static SUBMIT_PHASE_RECORDER: SubmitPhaseRecorder = SubmitPhaseRecorder::new();

fn submit_phase_frequency() -> u64 {
    static HZ: OnceLock<u64> = OnceLock::new();
    *HZ.get_or_init(|| {
        let mut hz = 0i64;
        // SAFETY: local valid out parameter; invalid frequency is reported as unknown.
        if unsafe { QueryPerformanceFrequency(&mut hz) } != 0 { hz.max(0) as u64 } else { 0 }
    })
}

fn submit_phase_duration_us(sample: &SubmitPhaseSample, phase: usize, hz: u64) -> Option<u64> {
    let (first, last) = (sample.stamps[phase * 2].qpc, sample.stamps[phase * 2 + 1].qpc);
    (hz > 0 && first > 0 && last >= first)
        .then_some(((last.saturating_sub(first) as u128 * 1_000_000) / u128::from(hz.max(1))) as u64)
}

fn submit_phase_percentile(sorted: &[u64], p: usize) -> Option<u64> {
    sorted.get((sorted.len().saturating_mul(p).saturating_add(99) / 100).saturating_sub(1)).copied()
}

/// All formatting and logging is performed by an existing storage worker
/// after dropping its scheduler guard, never on the title's Submit thread.
fn submit_phase_report() {
    if !tracing::enabled!(tracing::Level::INFO) {
        return;
    }
    let Some(batch) = SUBMIT_PHASE_RECORDER.drain() else { return };
    if batch.samples.is_empty() && batch.lost == 0 { return; }
    let hz = submit_phase_frequency();
    let phases = ["scheduler.lock", "lanes.submit", "wake_workers"];
    for (i, name) in phases.into_iter().enumerate() {
        let mut durations: Vec<_> = batch.samples.iter().filter_map(|sample| submit_phase_duration_us(sample, i, hz)).collect();
        durations.sort_unstable();
        tracing::info!(phase = name, valid = durations.len(), samples = batch.samples.len(), lost = batch.lost,
            p50_us = ?submit_phase_percentile(&durations, 50), p95_us = ?submit_phase_percentile(&durations, 95),
            qpc_hz = hz, "dstorage submit: phase summary (QPC, observed calls only; not exclusive frame time)");
    }
    // Eight complete calls per line limits trace size and avoids per-call IO.
    for group in batch.samples.chunks(8) {
        use std::fmt::Write as _;
        let mut text = String::new();
        for sample in group {
            let _ = write!(text, " uid={}:qpc=", sample.uid);
            for stamp in &sample.stamps {
                let _ = write!(text, "{}@{}+{},", stamp.qpc, stamp.tsc, stamp.bracket_ticks);
            }
        }
        tracing::info!("dstorage submit: phase events QPC@TSC+bracket (lock 0-1, submit 2-3, wake 4-5):{text}");
    }
}

/// The optional path runs exactly the existing lock -> submit -> wake order.
/// Only six paired clocks and three named flight spans run under that lock;
/// publication is deferred until after the guard is dropped.
fn submit_with_phase_stamps(scheduler: &Scheduler, id: u64, uid: u64) -> SubmitPhaseSample {
    let wait = victory_gpu::timeline::span("dstorage submit: scheduler.lock wait");
    let before_lock = submit_phase_stamp();
    let mut lanes = scheduler.lock();
    let after_lock = submit_phase_stamp();
    drop(wait);
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::debug!(commands = pending, "dstorage: submit");
    let submit = victory_gpu::timeline::span("dstorage submit: lanes.submit");
    let before_submit = submit_phase_stamp();
    lanes.submit(id, false);
    let after_submit = submit_phase_stamp();
    drop(submit);
    let wake = victory_gpu::timeline::span("dstorage submit: wake_workers");
    let before_wake = submit_phase_stamp();
    scheduler.wake_workers(&lanes, pending);
    let after_wake = submit_phase_stamp();
    drop(wake);
    drop(lanes);
    SubmitPhaseSample { uid, stamps: [before_lock, after_lock, before_submit, after_submit, before_wake, after_wake] }
}

/// The title's submit, where its page lists become valid ([`half_submits`]):
/// the pages are mapped just before, also those under addresses without a
/// list (memory only the CPU sees).
extern "system" fn submit(this: QueueRef) {
    let _called = victory_gpu::timeline::span("the title's DirectStorage Submit");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    if submit_phase_on() {
        let uid = SUBMIT_PHASE_RECORDER.next_uid();
        let sample = submit_with_phase_stamps(scheduler, id, uid);
        SUBMIT_PHASE_RECORDER.record(sample);
        return;
    }
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::debug!(commands = pending, "dstorage: submit");
    lanes.submit(id, false);
    scheduler.wake_workers(&lanes, pending);
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Reads, inflates and/or unpacks, and writes one request.
#[cfg(test)]
fn execute(request: &Request, into: Option<&Destination>) -> Result<(), HRESULT> {
    execute_with_source(request, into, &mut Vec::new(), false)
}

fn execute_with_source(request: &Request, into: Option<&Destination>, scratch: &mut Vec<u8>, reuse: bool) -> Result<(), HRESULT> {
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| {
        tracing::warn!(
            options = format_args!("{options:#x}"),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name),
            hr = format_args!("{:#010x}", hr as u32),
            id = "E-HLE-DSTORAGE-DSTORAGE-REQUEST-FAILED",
            "dstorage: request failed: {why}"
        );
        hr
    };
    if options & !(ZLIB | BCPACK | PAGE_DESTINATION | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    // Memory sources and plain direct mip reads have no file input bounce.
    if options & MEMORY_SOURCE != 0
        || (options & (ZLIB | BCPACK) == 0 && matches!(into, Some(Destination::Buffer(_))))
    {
        *scratch = Vec::new();
    }
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        // A file read can stall for disk I/O, retry or fail short. Do it
        // into host memory BEFORE opening the title's guarded destination:
        // holding those guards across disk waits makes them vulnerable to
        // being re-armed mid-read, and would report a write even on failure.
        // The same staging reservation accounts for this bounce buffer.
        // A mip handle's transient buffer (`Destination::Buffer`) is the layer's own memory: it
        // has no guards to be re-armed and nothing reads it before its last byte has landed
        // (`mips::landed`, a failed request marks the buffer failed and its levels are not
        // uploaded). The file is read straight into it, with no zeroed bounce vector and no
        // second copy; the bytes in it on success are the same.
        let direct = matches!(into, Some(Destination::Buffer(_)));
        let bounced = if options & MEMORY_SOURCE == 0 && !direct {
            Some(file_source(request, scratch, reuse).map_err(|hr| fail(hr, "reading the plain source"))?)
        } else {
            None
        };
        return into_destination(request, into, size, true, |out, at| {
            if let Some(data) = &bounced {
                let end = at.checked_add(out.len()).ok_or(E_INVALIDARG)?;
                let from = data.get(at..end).ok_or(E_INVALIDARG)?;
                // A title destination can be temporarily PAGE_READONLY while
                // another thread reopens a guard. A Rust memcpy would raise
                // an unhandled access violation; an NT kernel copy reports
                // failure instead. Avoid WriteProcessMemory's expensive
                // VirtualQuery walk on the title's large allocations.
                #[link(name = "ntdll", kind = "raw-dylib")]
                unsafe extern "system" {
                    fn NtWriteVirtualMemory(
                        process: *mut std::ffi::c_void,
                        base: *mut std::ffi::c_void,
                        buffer: *const std::ffi::c_void,
                        size: usize,
                        written: *mut usize,
                    ) -> i32;
                }
                use windows_sys::Win32::System::Threading::GetCurrentProcess;
                let mut copied = false;
                for attempt in 0..=READ_RETRIES {
                    let mut written = 0;
                    // SAFETY: the source belongs to this request, and the
                    // kernel validates the guest's destination pages.
                    let ok = unsafe {
                        NtWriteVirtualMemory(
                            GetCurrentProcess(), out.as_mut_ptr().cast(),
                            from.as_ptr().cast(), from.len(), &mut written,
                        ) >= 0
                    };
                    if ok && written == from.len() {
                        copied = true;
                        break;
                    }
                    if attempt != READ_RETRIES {
                        std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
                    }
                }
                if !copied { return Err(E_INVALIDARG); }
                Ok(out.len())
            } else {
                read_into(request, out, at).map(|()| out.len())
            }
        })
        .map_err(|hr| fail(hr, "copying"));
    }
    // A file-backed zlib-only request into an owned mip buffer has no
    // title guards, and failed requests cannot publish its levels. Avoid
    // retaining the whole compressed file extent while inflating it.
    // The original staging reservation is deliberately unchanged.
    if options == ZLIB && matches!(into, Some(Destination::Buffer(_)))
        && (SOURCE_SCRATCH_CAP + 1..=PRIVATE_ZLIB_MAX).contains(&(request.source_size as usize))
        && private_zlib_chunks_on()
    {
        *scratch = Vec::new(); // same as file_source for this size
        check_file_extent(request).map_err(|hr| fail(hr, "reading the source"))?;
        let source_len = request.source_size as usize;
        let mut tries = 0;
        let done = into_destination(request, into, size, false, |out, _| {
            inflate_chunks(source_len, PRIVATE_ZLIB_CHUNK, out, |at, bytes| {
                read_into_with_retries(request, bytes, at, &mut tries)
            })
        });
        if done.is_ok() {
            PRIVATE_ZLIB_COUNTS[0].fetch_add(1, Ordering::Relaxed);
            PRIVATE_ZLIB_COUNTS[1].fetch_add(source_len as u64, Ordering::Relaxed);
            PRIVATE_ZLIB_COUNTS[2].fetch_add((source_len - PRIVATE_ZLIB_CHUNK) as u64, Ordering::Relaxed);
        }
        return done.map_err(|hr| fail(hr, "reading or inflating the private mip source"));
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    // The console's order: zlib first, then BCPack (unpacked_source).
    // The last stage into `out` (the destination's size): BCPack with tables, else zlib.
    let unpack = |source: &[u8], out: &mut [u8]| match tables {
        Some(tables) => {
            let from = thread_cycles();
            let done = bcpack::decode(bc, source, out, tables);
            charge(2, from);
            done.map(|()| out.len()).map_err(|e| fail(INVALID_DATA, &e.to_string()))
        }
        None => {
            let from = thread_cycles();
            let done = inflate_request(request, source, out);
            charge(1, from);
            done.map_err(|hr| fail(hr, "zlib"))
        }
    };
    // The store (`VICTORY_DSTORAGE_CACHE=1`): a BCPack request from a file it holds is written
    // from there, through the same destination path as a decode.
    let wanted = store::wanted(request, file_id(request));
    if let Some(wanted) = &wanted
        && let Some(stored) = wanted.get()
    {
        let bytes = stored.bytes();
        if store::check() {
            let mut decoded = vec![0; size];
            let n = with_unpacked_source(request, bc, scratch, reuse, fail, |source| unpack(source, &mut decoded)).ok();
            wanted.checked(request, bytes, n.map(|n| &decoded[..n]));
        }
        let n = bytes.len().min(size);
        return into_destination(request, into, size, false, |out, _| {
            out[..n].copy_from_slice(&bytes[..n]);
            Ok(n)
        });
    }
    let mut kept = None;
    with_unpacked_source(request, bc, scratch, reuse, fail, |source| {
        into_destination(request, into, size, false, |out, _| {
            let n = unpack(source, out)?;
            if let Some(wanted) = &wanted {
                kept = wanted.keep(&out[..n]);
            }
            Ok(n)
        })
    })?;
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(())
}

thread_local! {
    static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
        std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
#[cfg(test)]
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    // SAFETY: `u8` and `MaybeUninit<u8>` have the same layout, and every byte
    // that is initialized stays so (the inflater only stores into the slice).
    inflate_uninit(source, unsafe { &mut *(out as *mut [u8] as *mut [std::mem::MaybeUninit<u8>]) })
}

/// [`inflate`] over memory that need not be initialized. On `Ok(n)` the first
/// `n` bytes of `out` are written; on an error nothing is promised about them.
fn inflate_uninit(source: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) -> Result<usize, HRESULT> {
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [std::mem::MaybeUninit::<u8>::uninit(); 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress_uninit(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// `VICTORY_DSTORAGE_UNCACHED_RETRY=0` turns the retry of [`inflate_request`] off.
fn uncached_retry() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_UNCACHED_RETRY").is_none_or(|v| v != "0"))
}

/// Requests whose zlib stream failed and was read again past the file cache,
/// and those the second read saved.
static UNCACHED_RETRIES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`inflate`] of a request's source. A zlib stream carries its own checksum,
/// so a failure on bytes that came from a file may be a bad page of the host's
/// file cache and not a bad archive (a second buffered read would see the same
/// page). Only then, and only here, the source is read again through a handle
/// that skips the cache, and inflated again if the bytes differ. The
/// first read's bytes are never altered, the output is rewritten from its
/// start, and a failure of the second read leaves the first error. Cold: it
/// costs nothing while streams are good. Idea of faisalkindi's
/// recompdev/tequila#8 (VODKA 8824de0), without that tree's decoded-stream cache.
fn inflate_request(request: &Request, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    // SAFETY: as in `inflate`: the same bytes, only stored into.
    inflate_request_uninit(request, source, unsafe { &mut *(out as *mut [u8] as *mut [std::mem::MaybeUninit<u8>]) })
}

/// [`inflate_request`] over memory that need not be initialized (the
/// intermediate of a zlib-then-BCPack request, which the inflater fills and
/// nothing reads past what it wrote).
fn inflate_request_uninit(request: &Request, source: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) -> Result<usize, HRESULT> {
    let first = inflate_uninit(source, out);
    let Err(hr) = first else { return first };
    if request.options & MEMORY_SOURCE != 0
        || source.is_empty()
        || source.len() != request.source_size as usize
        || !uncached_retry()
    {
        return first;
    }
    let again = reread_uncached(request, source.len());
    let differs = again.as_ref().map(|bytes| bytes.as_slice() != source);
    tracing::warn!(
        offset = request.offset,
        source_size = request.source_size,
        reread = again.is_some(),
        differs = ?differs,
        id = "E-HLE-DSTORAGE-ZLIB-RETRY",
        "dstorage: a zlib stream failed; its source was read again past the file cache"
    );
    UNCACHED_RETRIES[0].fetch_add(1, Ordering::Relaxed);
    let (Some(again), Some(true)) = (again, differs) else { return Err(hr) };
    let done = inflate_uninit(&again, out)?;
    UNCACHED_RETRIES[1].fetch_add(1, Ordering::Relaxed);
    Ok(done)
}

/// The request's source read again through a handle with no buffering; none
/// when the host refuses the handle or the read comes short.
#[cold]
fn reread_uncached(request: &Request, len: usize) -> Option<Vec<u8>> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED};
    // SAFETY: a file object we created; the executing request holds its reference.
    let files = &unsafe { &*request.source.cast::<Instance<File>>() }.state.files;
    let handle = reopen(&files.first, FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING)?;
    let mut bytes = vec![0u8; len];
    let mut done = 0;
    while done < len {
        match read_direct(&handle, &mut bytes[done..], request.offset + done as u64) {
            Ok(n) if n != 0 => done += n,
            _ => return None,
        }
    }
    Some(bytes)
}

const PRIVATE_ZLIB_CHUNK: usize = 64 << 10;
const PRIVATE_ZLIB_MAX: usize = 16 << 20;
static PRIVATE_ZLIB_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn private_zlib_chunks_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_PRIVATE_ZLIB_CHUNKS").is_some_and(|v| v == "1"))
}

fn private_zlib_line() {
    let [requests, source_bytes, omitted_input_extent] =
        PRIVATE_ZLIB_COUNTS.each_ref().map(|n| n.load(Ordering::Relaxed));
    tracing::info!(requests, source_bytes, omitted_input_extent,
        chunk_bytes = PRIVATE_ZLIB_CHUNK, maximum_source = PRIVATE_ZLIB_MAX,
        "dstorage: private zlib chunks (cumulative successful source extents, not resident bytes)");
}

/// Read exactly the old request's entire source, but expose only one bounded
/// chunk to the inflater at a time. A finished stream may have trailing bytes;
/// the old full read checked those bytes for I/O failure, so drain them too.
/// Even if inflate fails, a later file read failure still wins, as before.
/// The caller may write a prefix on failure ONLY into a held private mip
/// destination which is never uploaded after a failed request.
fn inflate_chunks(
    source_len: usize,
    chunk_len: usize,
    out: &mut [u8],
    mut read: impl FnMut(usize, &mut [u8]) -> Result<(), HRESULT>,
) -> Result<usize, HRESULT> {
    if chunk_len == 0 { return Err(E_INVALIDARG); }
    // One chunk buffer a thread, kept at the private chunk size at most (no growth past it), instead
    // of a zeroed allocation for every request. Taken out of the cell so that nothing is borrowed
    // while the reads run; put back when the request is over.
    thread_local! {
        static CHUNK: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let wanted = source_len.min(chunk_len);
    let keep = lean_buffers() && chunk_len <= PRIVATE_ZLIB_CHUNK;
    let mut chunk = if keep { CHUNK.with_borrow_mut(std::mem::take) } else { Vec::new() };
    if chunk.len() < wanted {
        chunk = vec![0u8; wanted];
    }
    let done = inflate_chunks_in(source_len, wanted, &mut chunk, out, &mut read);
    if keep {
        CHUNK.with_borrow_mut(|cell| *cell = chunk);
    }
    done
}

fn inflate_chunks_in(
    source_len: usize,
    wanted: usize,
    chunk: &mut [u8],
    out: &mut [u8],
    read: &mut impl FnMut(usize, &mut [u8]) -> Result<(), HRESULT>,
) -> Result<usize, HRESULT> {
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        let out_len = out.len();
        let mut empty = [0u8; 1];
        let dest = if out_len == 0 { &mut empty[..] } else { out };
        let mut terminal: Option<Result<usize, HRESULT>> = None;
        let mut at = 0;
        while at < source_len {
            let n = wanted.min(source_len - at);
            read(at, &mut chunk[..n])?;
            let final_chunk = at + n == source_len;
            if terminal.is_none() {
                let mut consumed = 0usize;
                loop {
                    let before_in = state.total_in() as usize;
                    let before_out = state.total_out() as usize;
                    // The whole previous chunk was consumed before this
                    // one became visible; only unused bytes of this chunk
                    // are passed to zlib again.
                    let Some(input) = chunk[..n].get(consumed..) else {
                        terminal = Some(Err(INVALID_DATA));
                        break;
                    };
                    let Some(output) = dest.get_mut(before_out..) else {
                        terminal = Some(Err(INVALID_DATA));
                        break;
                    };
                    let from = thread_cycles();
                    let status = state.decompress(input, output, zlib_rs::InflateFlush::NoFlush);
                    charge(1, from);
                    let after_in = state.total_in() as usize;
                    let after_out = state.total_out() as usize;
                    let Some(next) = after_in.checked_sub(before_in).and_then(|delta| consumed.checked_add(delta))
                        .filter(|&next| next <= n)
                    else {
                        terminal = Some(Err(INVALID_DATA));
                        break;
                    };
                    if after_out < before_out || after_out > dest.len() {
                        terminal = Some(Err(INVALID_DATA));
                        break;
                    }
                    let advanced = next != consumed || after_out != before_out;
                    consumed = next;
                    match status {
                        Ok(zlib_rs::Status::StreamEnd) => {
                            terminal = Some(if after_out <= out_len { Ok(after_out) } else { Err(INVALID_DATA) });
                            break;
                        }
                        Ok(zlib_rs::Status::Ok) if advanced => {
                            if consumed == n && !final_chunk { break; }
                            // At EOF the original inflater also continues
                            // with empty input while it makes progress.
                        }
                        // A partial input boundary is not a malformed
                        // stream. Only advance to the next read once all
                        // bytes of this chunk were consumed.
                        Ok(zlib_rs::Status::Ok | zlib_rs::Status::BufError)
                            if consumed == n && !final_chunk => break,
                        _ => {
                            terminal = Some(Err(INVALID_DATA));
                            break;
                        }
                    }
                }
            }
            at += n;
        }
        terminal.unwrap_or(Err(INVALID_DATA))
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!(id = "E-HLE-DSTORAGE-DSTORAGE-BCPACK-REQUESTS-FAIL", "dstorage: BCPack requests fail: {why} (more at debug)");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::debug!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables VIctory ships with.
#[cfg(not(test))]
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

/// Tests decode streams made against tables of their own, from this folder.
#[cfg(test)]
static BCPACK_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

#[cfg(test)]
fn use_bcpack_tables(dir: std::path::PathBuf) {
    let _ = BCPACK_DIR.set(dir);
}

#[cfg(test)]
fn load_bcpack_tables() -> Result<Tables, String> {
    let dir = BCPACK_DIR.get().ok_or("no folder set for the test tables")?;
    let bytes = std::fs::read(dir.join("tables.bin")).map_err(|e| e.to_string())?;
    Tables::parse(&bytes).map_err(|e| e.to_string())
}

/// Bounded per-worker scratch cap for zlib-inflated BCPack intermediate buffers
/// (at most 1 MiB per worker so streaming avoids per-request zero-fills without
/// retaining multi-megabyte buffers).
const PACKED_SCRATCH_CAP: usize = 1 << 20;

/// The console's order: zlib first, then BCPack. The worker's file input and
/// bounded zlib scratch are borrowed until their last use in this request.
fn with_unpacked_source<R>(
    request: &Request,
    bc: u8,
    scratch: &mut Vec<u8>,
    reuse: bool,
    fail: impl Fn(HRESULT, &str) -> HRESULT,
    f: impl FnOnce(&[u8]) -> Result<R, HRESULT>,
) -> Result<R, HRESULT> {
    let source = read_source(request, scratch, reuse).map_err(|hr| fail(hr, "reading the source"))?;
    if bc == 0 || request.options & ZLIB == 0 {
        return f(&source);
    }
    let packed_size = request.intermediate_size as usize;
    if reuse && packed_size > 0 && packed_size <= PACKED_SCRATCH_CAP {
        thread_local! {
            static PACKED_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        return PACKED_SCRATCH.with_borrow_mut(|packed| {
            if packed.len() < packed_size {
                // Grow only up to the requested size (never geometrically past the cap).
                *packed = vec![0; packed_size];
            }
            let from = thread_cycles();
            let n = inflate_request(request, &source, &mut packed[..packed_size]);
            charge(1, from);
            let n = n.map_err(|hr| fail(hr, "zlib"))?;
            f(&packed[..n])
        });
    }
    if lean_buffers() {
        // The intermediate is written by the inflater from its first byte and read only as far as
        // the inflater wrote: zeroing it first (a page-sized memset a request, over 1 MiB or
        // without the worker scratch) is work nothing sees.
        let mut packed: Vec<u8> = Vec::with_capacity(packed_size);
        let from = thread_cycles();
        let n = inflate_request_uninit(request, &source, &mut packed.spare_capacity_mut()[..packed_size]);
        charge(1, from);
        let n = n.map_err(|hr| fail(hr, "zlib"))?;
        // SAFETY: `inflate_request_uninit` wrote the first `n` bytes, and `n <= packed_size`
        // (it fails when the stream is longer than the output).
        unsafe { packed.set_len(n) };
        return f(&packed);
    }
    let mut packed = vec![0; packed_size];
    let from = thread_cycles();
    let n = inflate_request(request, &source, &mut packed);
    charge(1, from);
    let n = n.map_err(|hr| fail(hr, "zlib"))?;
    f(&packed[..n])
}

/// `VICTORY_DSTORAGE_LEAN_BUFFERS=0` (on by default, read once) goes back to the zeroed
/// intermediate of a large zlib-then-BCPack request and to a fresh 64 KiB chunk buffer for each
/// private zlib request.
fn lean_buffers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_LEAN_BUFFERS").is_none_or(|v| v != "0"))
}

fn read_source<'a>(request: &Request, scratch: &'a mut Vec<u8>, reuse: bool) -> Result<Cow<'a, [u8]>, HRESULT> {
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Cow::Borrowed(bytes));
    }
    file_source(request, scratch, reuse)
}

/// VICTORY_DSTORAGE_SOURCE_SCRATCH=1 (off): retain one initialized small
/// allocation per busy worker; release on idle or larger/direct requests.
const SOURCE_SCRATCH_CAP: usize = 256 << 10;
fn source_scratch_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_SOURCE_SCRATCH").is_some_and(|v| v == "1"))
}

// Cumulative successful full reads, [reused count, reused bytes,
// fresh small count, fresh small bytes]. Not OS commitment.
static SOURCE_SCRATCH_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
fn source_scratch_line() {
    let [reused, avoided, fresh, fresh_bytes] = SOURCE_SCRATCH_COUNTS.each_ref().map(|v| v.load(Ordering::Relaxed));
    tracing::info!(reused, allocations_avoided = reused, allocation_bytes_avoided = avoided,
        zero_init_bytes_avoided = avoided, fresh, fresh_bytes, per_worker_cap = SOURCE_SCRATCH_CAP,
        "dstorage: source scratch cumulative successful reads; allocation/initialization extents, not OS commit");
}

/// Preserve initialized length after a smaller read. A failure returns
/// no slice. Every later successful read overwrites its entire exposed
/// prefix, regardless of any earlier partial read.
fn fill_source_scratch(
    scratch: &mut Vec<u8>, len: usize, fill: impl FnOnce(&mut [u8]) -> Result<(), HRESULT>,
) -> Result<(&[u8], bool), HRESULT> {
    assert!(len != 0 && len <= SOURCE_SCRATCH_CAP);
    let reused = scratch.len() >= len;
    if !reused {
        // No geometric growth beyond the cap.
        *scratch = vec![0; len];
    }
    fill(&mut scratch[..len])?;
    Ok((&scratch[..len], reused))
}

fn file_source<'a>(request: &Request, scratch: &'a mut Vec<u8>, reuse: bool) -> Result<Cow<'a, [u8]>, HRESULT> {
    let size = request.source_size as usize;
    if !reuse || size == 0 || size > SOURCE_SCRATCH_CAP {
        *scratch = Vec::new();
        return Ok(Cow::Owned(read_file_bytes(request)?));
    }
    check_file_extent(request)?;
    let (bytes, reused) = fill_source_scratch(scratch, size, |out| read_into(request, out, 0))?;
    let slot = if reused { 0 } else { 2 };
    SOURCE_SCRATCH_COUNTS[slot].fetch_add(1, Ordering::Relaxed);
    SOURCE_SCRATCH_COUNTS[slot + 1].fetch_add(size as u64, Ordering::Relaxed);
    Ok(Cow::Borrowed(bytes))
}

/// `VICTORY_DSTORAGE_CACHED_FILE_SIZE=1`: reuse the file extent recorded
/// while opening the read-only handle. Off retains the per-request query.
fn cached_file_size() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_CACHED_FILE_SIZE").is_some_and(|v| v == "1"))
}

/// Reads the request's file for `source_size` bytes at `offset`.
///
/// The range is checked against the file's length first: a request past the
/// end fails with [`END_OF_FILE`] instead of allocating the size it asked for
/// (a title can ask for `u32::MAX`, 4 GiB) on the way to failing.
fn read_file_bytes(request: &Request) -> Result<Vec<u8>, HRESULT> {
    let size = request.source_size as usize;
    if size == 0 {
        return Ok(Vec::new());
    }
    check_file_extent(request)?;
    // The read fills every byte or fails (and then the vector is dropped): zeroing a large source
    // first was a memset of all of it (`VICTORY_DSTORAGE_LEAN_BUFFERS=0` keeps it). Not past the file
    // cache, whose way of reading takes a slice.
    // SAFETY: a file request's source is a file object we created, the executing request holds its reference.
    let uninit = request.options & MEMORY_SOURCE == 0
        && unsafe { &*request.source.cast::<Instance<File>>() }.state.files.takes_uninit();
    if lean_buffers() && uninit {
        let mut bytes: Vec<u8> = Vec::with_capacity(size);
        read_raw_with_retries(request, bytes.as_mut_ptr(), size, 0, &mut 0, false)?;
        // SAFETY: the read returned `Ok`, so all `size` bytes were stored.
        unsafe { bytes.set_len(size) };
        return Ok(bytes);
    }
    let mut bytes = vec![0; size];
    read_into(request, &mut bytes, 0)?;
    Ok(bytes)
}

/// Preserve the original EOF/overflow check before allocation or reuse.
fn check_file_extent(request: &Request) -> Result<(), HRESULT> {
    // SAFETY: a file object we created; the executing request holds its reference.
    let file = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    // The file is opened for read with FILE_SHARE_READ only, as are the
    // worker handles. Its size is fixed for that object's lifetime. Use the
    // metadata already read at open instead of querying the shared first
    // handle on every worker's read. If that query failed, retain the old
    // per-request check and its error.
    let file_len = match file.id.as_ref().filter(|_| cached_file_size()) {
        Some(id) => id.size(),
        None => file.files.first.metadata().map_err(|error| from_win32(&error))?.len(),
    };
    if request
        .offset
        .checked_add(u64::from(request.source_size))
        .is_none_or(|end| end > file_len)
    {
        return Err(END_OF_FILE);
    }
    Ok(())
}

/// Nanoseconds workers spent reading files, for the debug summary.
static READING: AtomicU64 = AtomicU64::new(0);

/// With [`stats`]: what the workers' own processor time went to, by stage,
/// since the last summary. The summary's "busy" is wall time, and with every
/// processor taken it counts the time a worker stood ready as well; this is
/// the part the processors actually ran. Cycles of the thread
/// (`QueryThreadCycleTime`, so a preempted worker is not charged): the
/// file read, zlib, BCPack, and all of a request; 100 ns units of
/// `GetThreadTimes` (user and kernel) for the processor time in all, which
/// the cycles are scaled to. Written by the workers, taken by the window.
static CPU: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The calling thread's cycles, 0 unless [`stats`] asks for them.
fn thread_cycles() -> u64 {
    if !stats() {
        return 0;
    }
    let mut cycles = 0u64;
    // SAFETY: this thread's own pseudo handle and a local out value.
    unsafe {
        windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            &mut cycles,
        )
    };
    cycles
}

/// The calling thread's user and kernel time in 100 ns units, 0 unless
/// [`stats`] asks for it.
fn thread_time() -> u64 {
    if !stats() {
        return 0;
    }
    use windows_sys::Win32::Foundation::FILETIME;
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let [mut created, mut exited, mut kernel, mut user] = [zero; 4];
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    // SAFETY: this thread's own pseudo handle and local out values.
    unsafe {
        windows_sys::Win32::System::Threading::GetThreadTimes(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    ticks(kernel) + ticks(user)
}

/// Adds the cycles since `from` to stage `stage` of [`CPU`].
fn charge(stage: usize, from: u64) {
    if from != 0 {
        CPU[stage].fetch_add(thread_cycles().wrapping_sub(from), Ordering::Relaxed);
    }
}

/// How often a read the host refuses is tried again (about 0.25 s in all).
const READ_RETRIES: u32 = 8;

/// Fills `out` from the request's file or memory, `at` bytes into the
/// source (0 for the whole source; a piece of a destination that crosses
/// a border of physical pages is read from where it belongs).
fn read_into(request: &Request, out: &mut [u8], at: usize) -> Result<(), HRESULT> {
    read_into_with_retries(request, out, at, &mut 0)
}

fn read_into_with_retries(request: &Request, out: &mut [u8], at: usize, tries: &mut u32) -> Result<(), HRESULT> {
    read_raw_with_retries(request, out.as_mut_ptr(), out.len(), at, tries, true)
}

/// [`read_into_with_retries`] over `len` bytes at `out`; `init` false when they are not initialized
/// yet (only when the file's way of reading takes them so, [`Files::takes_uninit`]; a memory
/// source always does).
fn read_raw_with_retries(request: &Request, out: *mut u8, len: usize, at: usize, tries: &mut u32, init: bool) -> Result<(), HRESULT> {
    let cycles = thread_cycles();
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds at + out.len() bytes until
        // completion. Raw memory-to-memory copies can overlap (or be
        // identical), so memmove semantics avoid constructing aliased Rust
        // shared and mutable slices.
        unsafe { std::ptr::copy(request.source.cast::<u8>().add(at), out, len) };
        charge(0, cycles);
        return Ok(());
    }
    // SAFETY: a file object we created; the executing request holds its reference.
    let files = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .files;
    let started = std::time::Instant::now();
    let mut done = 0;
    let result = loop {
        if done == len {
            break Ok(());
        }
        // SAFETY: `done < len`, inside the caller's bytes.
        let error = match files.read_raw(unsafe { out.add(done) }, len - done, request.offset + (at + done) as u64, init) {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => {
                done += n;
                continue;
            }
            Err(error) => error,
        };
        // File reads target an owned bounce/source buffer, not guarded title
        // memory. Retry host I/O without changing the title's memory state.
        tracing::warn!(
            %error,
            offset = request.offset,
            size = len,
            done,
            tries = *tries,
            id = "E-HLE-DSTORAGE-DSTORAGE-READ-FILE-FAILED",
            "dstorage: a read of the file failed"
        );
        if *tries == READ_RETRIES {
            break Err(from_win32(&error));
        }
        std::thread::sleep(std::time::Duration::from_millis(1 << *tries));
        *tries += 1;
    };
    READING.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    FILE_BYTES.fetch_add(done as u64, Ordering::Relaxed);
    // the 5 s summary swaps FILE_BYTES to 0, so the overlay's MB/s keeps a
    // counter of its own, which the meter takes once a second
    victory_gpu::loading::DSTORAGE_READ_BYTES.fetch_add(done as u64, Ordering::Relaxed);
    charge(0, cycles);
    result
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so an address is written in place;
/// physical pages are too when they are consecutive pages of one
/// allocation, and otherwise go through a buffer. `fill` gets the bytes to
/// fill and how far into the destination they start; with `by_pieces` it
/// may be called once per run of pages (a plain copy, which can start
/// anywhere), so that a destination over a border between sections
/// (`VICTORY_SECTION_MB`) is written in place, a piece at a time, and not
/// through a buffer. A decoder needs all its output in one slice and passes
/// false; it still goes through a buffer over a border.
fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    len: usize,
    by_pieces: bool,
    mut fill: impl FnMut(&mut [u8], usize) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    match into {
        // A mip handle's transient buffer (`VICTORY_STREAM_PAGER`): the layer's own memory, held by the request
        // ([`Read::into`]), at the address the title's request names; no title memory to open or tell of.
        Some(Destination::Buffer(_)) => {
            // SAFETY: the buffer holds `[destination, destination + destination_size)` (`mips::destination`
            // found it whole there), and only this request writes those bytes.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out, 0).map(drop);
        }
        Some(Destination::Refused) => return Err(E_INVALIDARG),
        Some(Destination::Title) | None => {}
    }
    if request.options & PAGE_DESTINATION == 0 {
        // Raw reads land through the kernel, which does not fault into the
        // GPU side's guard on title buffers; open them first, and until the
        // bytes are there.
        let writing = victory_gpu::title_memory::kernel_writing(request.destination as usize, len);
        // SAFETY: the title's destination holds `destination_size` bytes, at
        // least `len`, and nothing else writes it until completion.
        let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
        let filled = fill(out, 0).map(drop);
        drop(writing);
        // Again now that the bytes are there: a texture looked at in between
        // was uploaded without them (`xmem::pages_written`).
        if super::xmem::stream_notice() {
            victory_gpu::title_memory::kernel_will_write(request.destination as usize, len);
        } else {
            victory_gpu::title_memory::title_memory_written(request.destination as usize, len, false);
        }
        return filled;
    }
    let offset = (request.page_offset & 0xffff) as usize;
    let list = request.destination.cast();
    let mut pages = page_list(list, offset, len);
    // The title sees its destination through the pages its list names: if
    // it names others by the time the data is written, they get it as well.
    // (Said aloud: by the title's protocol a submitted request's list stays
    // as it is.)
    for _ in 0..3 {
        into_pages(&pages, offset, len, by_pieces, &mut fill)?;
        // VICTORY_DSTORAGE_LIST_COMPARE_LEAN=1: the unchanged page list
        // needs no second allocation. Read every volatile page in order,
        // even after a mismatch, and retain the same captured values.
        static LEAN: OnceLock<bool> = OnceLock::new();
        let now = if *LEAN.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_LIST_COMPARE_LEAN").is_some_and(|v| v == "1")) {
            let changed = changed_pages(&pages, |i| {
                // SAFETY: the same page-list extent as read_list; submitted
                // requests keep the list valid until completion.
                unsafe { list.add(i).read_volatile() }
            });
            let Some(now) = changed else { break };
            now
        } else {
            let now = read_list(list, offset, len);
            if now == pages { break; }
            now
        };
        if !super::xmem::pages_known(&now, offset, len) {
            break;
        }
        tracing::warn!(
            list = format_args!("{list:p}"),
            offset,
            len,
            first = pages.first(),
            first_now = now.first(),
            id = "E-HLE-DSTORAGE-DSTORAGE-DESTINATION-S-PAGE",
            "dstorage: a destination's page list changed during the write; written to its new pages too"
        );
        pages = now;
    }
    Ok(())
}

/// Runs `fill` on `len` bytes of `pages`, from `offset` into the first
/// ([`into_destination`] says what `by_pieces` is).
fn into_pages(
    pages: &[usize],
    offset: usize,
    len: usize,
    by_pieces: bool,
    mut fill: impl FnMut(&mut [u8], usize) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    // Consecutive pages of one allocation (the usual case): written in
    // place through one view.
    if let Some(mut window) = super::xmem::page_window(pages, offset, len) {
        let filled = fill(window.bytes(), 0).map(drop);
        super::xmem::pages_written(pages, offset, len);
        return filled;
    }
    // A plain copy over several runs (pages of other allocations, or of
    // other sections of one): each run is read straight into its own view,
    // with no buffer in between. A view the host refuses is tried again, as
    // below.
    let mut data = Vec::new();
    let n = if by_pieces {
        len
    } else {
        data.resize(len, 0);
        fill(&mut data, 0)?
    };
    // A page the title has just made, or a view the host refuses for a moment (commit
    // or address space short while a load maps many at once), can come right a little
    // later: tried again before the request fails (`VICTORY_DSTORAGE_RETRIES`, default 12,
    // about 1.5 s in all).
    static RETRIES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let retries = *RETRIES.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_RETRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(12)
    });
    let mut write = || {
        if by_pieces {
            super::xmem::fill_physical(pages, offset, len, &mut |out, at| fill(out, at).map(drop))
        } else {
            Ok(super::xmem::write_physical(pages, offset, &data[..n]))
        }
    };
    let mut written = write()?;
    let mut tries = 0;
    while !written && tries < retries {
        std::thread::sleep(std::time::Duration::from_millis((2u64 << tries.min(6)).min(128)));
        tries += 1;
        written = write()?;
    }
    if written {
        super::xmem::pages_written(pages, offset, n);
        if tries > 0 {
            tracing::info!(offset, len, tries, "dstorage: a destination's physical pages written after a retry");
        }
        Ok(())
    } else {
        let known = super::xmem::pages_known(pages, offset, len);
        tracing::warn!(known, last_error = std::io::Error::last_os_error().raw_os_error(), id = "E-HLE-DSTORAGE-DSTORAGE-RETRIES-USED-UP", "dstorage: retries used up");
        // Said aloud: the title never reads a request's result
        // (it only polls for completion), so a destination left unwritten
        // is a model or texture that silently holds whatever its pages
        // held before.
        tracing::warn!(
            offset,
            len,
            pages = pages.len(),
            id = "E-HLE-DSTORAGE-DSTORAGE-DESTINATION-S-PHYSICAL",
            "dstorage: a destination's physical pages could not be written (unknown page or a host failure); its request fails"
        );
        Err(E_INVALIDARG)
    }
}

/// The page numbers `list` holds now, one per 64 KiB of destination.
fn read_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    (0..(offset + len).div_ceil(PAGE))
        // SAFETY: the title passes a page number per 64 KiB of
        // destination, which holds at least `len` bytes from `offset`;
        // it may be writing them.
        .map(|i| unsafe { list.add(i).read_volatile() })
        .collect()
}

/// Compare a snapshot with one fresh read of each element. Once changed,
/// retain the matching prefix and every newly read value (including zeros).
fn changed_pages(expected: &[usize], mut read: impl FnMut(usize) -> usize) -> Option<Vec<usize>> {
    let mut changed: Option<Vec<usize>> = None;
    for (i, &before) in expected.iter().enumerate() {
        let page = read(i);
        match &mut changed {
            Some(now) => now.push(page),
            None if page != before => {
                let mut now = Vec::with_capacity(expected.len());
                now.extend_from_slice(&expected[..i]);
                now.push(page);
                changed = Some(now);
            }
            None => {}
        }
    }
    changed
}

#[cfg(test)]
#[test]
fn changed_pages_preserves_each_volatile_observation() {
    let before = [7, 8, 9, 10];
    for now in [[7, 8, 9, 10], [0, 8, 9, 10], [7, 0, 11, 10], [7, 8, 9, 0]] {
        let mut reads = Vec::new();
        let changed = changed_pages(&before, |i| { reads.push(i); now[i] });
        assert_eq!(reads, [0, 1, 2, 3]);
        assert_eq!(changed, (now != before).then(|| now.to_vec()));
    }
    assert_eq!(changed_pages(&[], |_| panic!("read past empty list")), None);
}

/// The request's page numbers. A list is the part of the title's own page
/// table (one number per 64 KiB of its address range) that describes the
/// destination, filled in when the title submits the batch, so it is valid
/// here. It is only ever overwritten: an address the title unmapped keeps
/// the number of the page it had, which the title maps elsewhere soon after,
/// so a number the title owns says nothing about whether it is the right
/// one ([`half_submits`]). Page 0 does (an address never mapped yet): a list
/// with a page the title does not own is read again for a while, up to
/// 1.5 s; what it holds then is used as it is.
fn page_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    let mut pages = read_list(list, offset, len);
    if super::xmem::pages_known(&pages, offset, len) {
        return pages;
    }
    // Timed from here: what took long before was the lock on the page table
    // (which the title's mapping calls hold), not the list.
    let started = std::time::Instant::now();
    let mut known = false;
    while !known && started.elapsed().as_millis() < 1500 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        pages = read_list(list, offset, len);
        known = super::xmem::pages_known(&pages, offset, len);
    }
    tracing::warn!(
        ms = started.elapsed().as_millis() as u64,
        known,
        id = "E-HLE-DSTORAGE-DSTORAGE-DESTINATION-S-PAGE-2",
        "dstorage: a destination's page list was not filled in yet"
    );
    pages
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
static QUEUE_VTABLE: Methods<12> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::modules::xgameruntime::method;

    fn call<F: Copy>(object: *mut c_void, slot: usize) -> F {
        // SAFETY: every object here starts with the runtime header.
        method(unsafe { &*object.cast::<Object>() }, slot)
    }

    fn factory() -> *mut c_void {
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        factory
    }

    fn open(path: &std::path::Path) -> *mut c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let open: extern "system" fn(*mut c_void, *const u16, *const Guid, Out) -> HRESULT =
            call(factory(), 0x20);
        let mut file = std::ptr::null_mut();
        assert_eq!(
            open(factory(), wide.as_ptr(), std::ptr::null(), &mut file),
            S_OK
        );
        file
    }

    fn status_array(capacity: u32) -> *mut c_void {
        let create: extern "system" fn(
            *mut c_void,
            u32,
            *const c_char,
            *const Guid,
            Out,
        ) -> HRESULT = call(factory(), 0x28);
        let mut array = std::ptr::null_mut();
        let name = c"test".as_ptr();
        assert_eq!(
            create(factory(), capacity, name, std::ptr::null(), &mut array),
            S_OK
        );
        array
    }

    fn new_queue(source_type: u64) -> *mut c_void {
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type,
            capacity: 0x80,
            priority: 0,
            name: c"test".as_ptr(),
            unknown: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        queue
    }

    fn request(
        options: u64,
        destination: *mut c_void,
        destination_size: usize,
        source: *const c_void,
        offset: u64,
        source_size: usize,
    ) -> Request {
        Request {
            options,
            destination,
            page_offset: 0,
            destination_size: destination_size as u32,
            source,
            offset,
            source_size: source_size as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn enqueue(queue: *mut c_void, request: &Request) {
        let f: extern "system" fn(*mut c_void, *const Request) = call(queue, 0x18);
        f(queue, request);
    }

    fn enqueue_status(queue: *mut c_void, array: *mut c_void, index: u32) {
        let f: extern "system" fn(*mut c_void, *mut c_void, u32) = call(queue, 0x20);
        f(queue, array, index);
    }

    fn void(object: *mut c_void, slot: usize) {
        let f: extern "system" fn(*mut c_void) = call(object, slot);
        f(object);
    }

    fn result(array: *mut c_void, index: u32) -> HRESULT {
        let f: extern "system" fn(*mut c_void, u32) -> HRESULT = call(array, 0x20);
        f(array, index)
    }

    /// Polls as the title does, then returns the entry's result.
    fn wait(array: *mut c_void, index: u32) -> HRESULT {
        let done: extern "system" fn(*mut c_void, u32) -> bool = call(array, 0x18);
        let start = Instant::now();
        while !done(array, index) {
            assert!(start.elapsed() < Duration::from_secs(10), "never completed");
            std::thread::sleep(Duration::from_millis(1));
        }
        result(array, index)
    }

    fn file_with(bytes: &[u8]) -> (tempfile::TempDir, *mut c_void) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, bytes).unwrap();
        let file = open(&path);
        (dir, file)
    }

    #[test]
    fn queued_file_survives_callers_release() {
        let (_dir, file) = file_with(b"queued data");
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 11];
        let r = request(0, out.as_mut_ptr().cast(), out.len(), file, 0, out.len());
        enqueue(queue, &r);
        // The caller can release its reference before Submit.
        assert_eq!(release(file.cast::<Instance<File>>()), 1);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(&out, b"queued data");
    }

    #[test]
    fn cancelled_file_read_releases_its_reference() {
        let (_dir, file) = file_with(b"queued data");
        let mut l = lanes(STAGING);
        l.lanes.insert(7, Lane::new(0, 32));
        let mut out = [0u8; 11];
        let r = request(0, out.as_mut_ptr().cast(), out.len(), file, 0, out.len());
        let held = FileHold::acquire(&r);
        l.queue_command(7, Command::Read(Read { request: r, file: held, note: Note::default(), into: None }));
        let mut files = Vec::new();
        assert!(l.cancel_unstarted(7, &mut files).is_empty());
        assert_eq!(files.len(), 1);
        drop(files);
        assert_eq!(release(file.cast::<Instance<File>>()), 0);
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn request_layout_is_the_titles() {
        assert_eq!(size_of::<Request>(), 0x48);
        assert_eq!(std::mem::offset_of!(Request, destination_size), 0x18);
        assert_eq!(std::mem::offset_of!(Request, source), 0x20);
        assert_eq!(std::mem::offset_of!(Request, source_size), 0x30);
        assert_eq!(std::mem::offset_of!(Request, name), 0x40);
        assert_eq!(std::mem::offset_of!(QueueDesc, unknown), 0x18);
    }

    fn compress_zlib(plain: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(plain.len())];
        let (packed, rc) =
            zlib_rs::compress_slice(&mut buf, plain, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        packed.to_vec()
    }

    #[test]
    fn raw_and_zlib_reads_from_a_file() {
        let plain = pattern(300_000);
        let packed = compress_zlib(&plain);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));

        let mut raw = vec![0u8; 1000];
        let mut inflated = vec![0u8; plain.len()];
        let at = |b: &mut Vec<u8>| b.as_mut_ptr().cast();
        enqueue(queue, &request(0, at(&mut raw), 1000, file, 5000, 1000));
        let offset = plain.len() as u64;
        let zlib = request(
            ZLIB,
            at(&mut inflated),
            plain.len(),
            file,
            offset,
            packed.len(),
        );
        enqueue(queue, &zlib);
        enqueue_status(queue, array, 0);
        assert_eq!(result(array, 0), E_PENDING, "pending until done");
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(raw, plain[5000..6000]);
        assert_eq!(inflated, plain);
        void(queue, 0x40);
    }

    #[test]
    fn failed_raw_file_read_cannot_modify_or_publish_a_partial_title_destination() {
        let (_dir, file) = file_with(b"only three bytes");
        let mut destination = [0xa5u8; 64];
        let r = request(0, destination.as_mut_ptr().cast(), destination.len(), file, 0, destination.len());
        assert_eq!(execute(&r, None), Err(END_OF_FILE));
        assert_eq!(destination, [0xa5; 64], "a short file must not leak its partial read into title memory");
    }

    #[test]
    fn raw_memory_sources_may_overlap_the_destination_without_aliasing() {
        let mut bytes = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let r = request(
            MEMORY_SOURCE,
            std::ptr::null_mut(),
            6,
            bytes.as_ptr().cast(),
            0,
            6,
        );
        read_into(&r, &mut bytes[2..8], 0).unwrap();
        assert_eq!(bytes, [1, 2, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn raw_file_bounce_still_writes_cross_allocation_physical_page_runs() {
        use crate::modules::xmem;
        let allocate = |n: usize| {
            let (mut pages, mut given) = (vec![0usize; n], n);
            assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()), 1);
            pages
        };
        let (a, b) = (allocate(1), allocate(2));
        let mut list: Vec<usize> = a.iter().chain(&b).copied().collect();
        let plain = pattern(2 * PAGE + 500);
        let (_dir, file) = file_with(&plain);
        let r = request(PAGE_DESTINATION, list.as_mut_ptr().cast(), plain.len(), file, 0, plain.len());
        assert_eq!(execute(&r, None), Ok(()));
        assert_eq!(xmem::page_window(&a, 0, PAGE).unwrap().bytes(), &plain[..PAGE]);
        assert_eq!(xmem::page_window(&b, 0, PAGE + 500).unwrap().bytes(), &plain[PAGE..]);
        assert_eq!(xmem::XMemFreePhysicalPages(1, a.as_ptr()), 1);
        assert_eq!(xmem::XMemFreePhysicalPages(2, b.as_ptr()), 1);
    }

    #[test]
    fn memory_sources_inflate_too() {
        let plain = pattern(70_000);
        let packed = compress_zlib(&plain);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut out = vec![0u8; plain.len()];
        let options = ZLIB | MEMORY_SOURCE;
        let r = request(
            options,
            out.as_mut_ptr().cast(),
            out.len(),
            packed.as_ptr().cast(),
            0,
            packed.len(),
        );
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, plain);
    }

    #[test]
    fn statuses_complete_in_order_with_the_first_failure() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(3));
        // Requests in flight together run in any order, so none of them
        // shares a destination (failed ones leave theirs undefined).
        let mut buffers = [[0u8; 16]; 5];
        let [failed, failed_too, out, other, bcpack] = buffers.each_mut().map(|b| b.as_mut_ptr().cast());

        // Segment 0: a read past the end, then a bad stream; the first wins.
        enqueue(queue, &request(0, failed, 16, file, 4090, 16));
        enqueue(queue, &request(ZLIB, failed_too, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        // Segment 1: two reads.
        enqueue(queue, &request(0, other, 16, file, 0, 16));
        enqueue(queue, &request(0, out, 16, file, 100, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        // Segment 2: a BCPack request (BC7) whose stream is empty fails.
        with_test_tables();
        enqueue(queue, &request(7 << 1, bcpack, 16, file, 0, 0));
        enqueue_status(queue, array, 2);
        void(queue, 0x30);

        assert_eq!(wait(array, 2), INVALID_DATA);
        assert_eq!(result(array, 0), END_OF_FILE);
        assert_eq!(result(array, 1), S_OK);
        assert_eq!(buffers[2], contents[100..116]);
        assert_eq!(buffers[3], contents[..16]);
    }

    #[test]
    fn half_a_queue_waits_for_the_submit() {
        use crate::modules::xmem;
        // Two pages the title owns: the one its list still names from
        // earlier, and the one it maps for this batch when it submits.
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let [stale, right] = pages;
        let plain = pattern(64);
        let mut list = [stale];
        let (queue, array) = (new_queue(1), status_array(1));
        // More than half of the queue's 128.
        for i in 0..100 {
            let mut r = request(
                PAGE_DESTINATION | MEMORY_SOURCE,
                list.as_mut_ptr().cast(),
                plain.len(),
                plain.as_ptr().cast(),
                0,
                plain.len(),
            );
            r.page_offset = i * 64;
            enqueue(queue, &r);
        }
        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: our own list, which a worker may be reading.
        unsafe { std::ptr::write_volatile(list.as_mut_ptr(), right) };
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        let bytes = |page: usize| -> Vec<u8> {
            xmem::page_window(&[page], 0, 6400).unwrap().bytes().to_vec()
        };
        assert!(bytes(stale) == [0; 6400], "written to the page the list named before");
        assert!(bytes(right) == plain.repeat(100), "not written to the page the list names");
    }

    #[test]
    fn a_full_queue_submits_itself() {
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4,
            priority: 1,
            name: c"small".as_ptr(),
            unknown: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut outs = [[0u8; 16]; 4];
        for out in &mut outs[..2] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        enqueue_status(queue, array, 0);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(result(array, 0), E_PENDING, "three of four: not submitted");
        // One more than fits: would wait for good.
        for out in &mut outs[2..] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        assert_eq!(wait(array, 0), S_OK);
        void(queue, 0x40);
        assert!(outs[..2].iter().all(|out| out[..] == pattern(64)[8..24]));
    }

    #[test]
    fn a_copy_over_two_allocations_is_read_a_run_at_a_time() {
        use crate::modules::xmem;
        let allocate = |n: usize| {
            let (mut pages, mut given) = (vec![0usize; n], n);
            assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()), 1);
            pages
        };
        let (a, b) = (allocate(1), allocate(2));
        let mut list: Vec<usize> = a.iter().chain(&b).copied().collect();
        let len = 2 * PAGE + 500;
        let source = pattern(len);
        let r = request(PAGE_DESTINATION | MEMORY_SOURCE, list.as_mut_ptr().cast(), len, source.as_ptr().cast(), 0, len);
        let mut calls = Vec::new();
        let written = into_destination(&r, None, len, true, |out, at| {
            calls.push(at);
            read_into(&r, out, at).map(|()| out.len())
        });
        assert_eq!(written, Ok(()));
        assert_eq!(calls, vec![0, PAGE]);
        assert!(xmem::page_window(&a, 0, PAGE).unwrap().bytes() == &source[..PAGE]);
        assert!(xmem::page_window(&b, 0, PAGE + 500).unwrap().bytes() == &source[PAGE..]);
        assert_eq!(xmem::XMemFreePhysicalPages(1, a.as_ptr()), 1);
        assert_eq!(xmem::XMemFreePhysicalPages(2, b.as_ptr()), 1);
    }

    #[test]
    fn a_list_that_changes_during_the_write_has_its_new_pages_written() {
        use crate::modules::xmem;
        let mut pages = [0usize; 4];
        let mut n = 4;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        // In place (consecutive pages) and through a buffer.
        for old in [[pages[0], pages[1]], [pages[1], pages[0]]] {
            let new = [pages[3], pages[2]];
            let mut list = old;
            let at = list.as_mut_ptr();
            let len = PAGE + 100;
            let r = request(PAGE_DESTINATION, at.cast(), len, std::ptr::null(), 0, len);
            let mut runs = 0;
            let written = into_destination(&r, None, len, false, |out, _| {
                runs += 1;
                out.fill(0xa5);
                // SAFETY: our own list.
                unsafe { at.cast::<[usize; 2]>().write_volatile(new) };
                Ok(out.len())
            });
            assert_eq!((written, runs), (Ok(()), 2));
            assert!(xmem::page_window(&new[..1], 0, PAGE).unwrap().bytes().iter().all(|&b| b == 0xa5));
            assert!(xmem::page_window(&new[1..], 0, 100).unwrap().bytes().iter().all(|&b| b == 0xa5));
            for page in new {
                xmem::page_window(&[page], 0, PAGE).unwrap().bytes().fill(0);
            }
        }
    }

    #[test]
    fn the_staging_floor_is_read_wide_and_capped() {
        assert_eq!(staging_floor_mb(None), 256);
        assert_eq!(staging_floor_mb(Some(" 100 ")), 100);
        assert_eq!(staging_floor_mb(Some("0")), 0);
        assert_eq!(staging_floor_mb(Some("512")), 512);
        assert_eq!(staging_floor_mb(Some("513")), 512);
        // 2^44 MiB shifted to bytes would wrap to 0 in a u64.
        assert_eq!(staging_floor_mb(Some("17592186044416")), 512);
        // Past u64 and past u128's neighbours: clamps, does not fall to 256.
        assert_eq!(staging_floor_mb(Some("18446744073709551616")), 512);
        assert_eq!(staging_floor_mb(Some("340282366920938463463374607431768211455")), 512);
        for bad in ["abc", "-5", "", "1.5"] {
            assert_eq!(staging_floor_mb(Some(bad)), 256, "{bad:?}");
        }
    }

    /// A file read whose range runs past the file's end fails with
    /// `END_OF_FILE` before the request's size is allocated (a title can ask
    /// for `u32::MAX` bytes).
    #[test]
    fn open_file_length_is_stable_while_a_request_holds_it() {
        let (dir, file) = file_with(b"hello");
        let path = dir.path().join("data.bin");
        // An open DirectStorage file denies other writers and deletions.
        assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
        // SAFETY: the object is still held by this test.
        let opened = unsafe { &*file.cast::<Instance<File>>() };
        assert_eq!(opened.state.id.as_ref().map(store::FileId::size), Some(5));
        let r = request(0, std::ptr::null_mut(), 4, file, 1, 4);
        assert_eq!(read_file_bytes(&r).unwrap(), b"ello");
        assert_eq!(release(file.cast::<Instance<File>>()), 0);
        // A later object sees the new extent, rather than a path-keyed size.
        std::fs::write(&path, b"hello again").unwrap();
        let reopened = open(&path);
        let r = request(0, std::ptr::null_mut(), 6, reopened, 5, 6);
        assert_eq!(read_file_bytes(&r).unwrap(), b" again");
        assert_eq!(release(reopened.cast::<Instance<File>>()), 0);
    }

    #[test]
    fn a_past_eof_file_read_fails_without_allocating_source_size() {
        let (_dir, file) = file_with(b"hello");
        let r = request(0, std::ptr::null_mut(), u32::MAX as usize, file, 2, u32::MAX as usize);
        assert_eq!(read_file_bytes(&r), Err(END_OF_FILE));
        assert_eq!(read_source(&r, &mut Vec::new(), false).unwrap_err(), END_OF_FILE);
        let mut scratch = vec![0x77; 32];
        assert_eq!(read_source(&r, &mut scratch, true).unwrap_err(), END_OF_FILE);
        assert!(scratch.is_empty());
        let past = request(0, std::ptr::null_mut(), 4, file, 3, 4);
        assert_eq!(read_file_bytes(&past), Err(END_OF_FILE));
        // A range that fits, up to the last byte, still comes back.
        let fits = request(0, std::ptr::null_mut(), 4, file, 1, 4);
        assert_eq!(read_file_bytes(&fits).unwrap(), b"ello");
        let empty = request(0, std::ptr::null_mut(), 0, file, 99, 0);
        assert_eq!(read_file_bytes(&empty).unwrap(), b"");
    }

    #[test]
    fn source_scratch_only_exposes_complete_initialized_reads() {
        let mut scratch = Vec::new();
        let (first, reused) = fill_source_scratch(&mut scratch, 64, |out| {
            assert!(out.iter().all(|&b| b == 0));
            out.fill(0x12);
            Ok(())
        }).unwrap();
        assert!(!reused);
        let address = first.as_ptr();
        assert_eq!(first, &[0x12; 64]);
        assert_eq!(fill_source_scratch(&mut scratch, 16, |out| {
            out[..4].fill(0x99);
            Err(END_OF_FILE)
        }).unwrap_err(), END_OF_FILE);
        let (short, reused) = fill_source_scratch(&mut scratch, 12, |out| {
            out.fill(0x34);
            Ok(())
        }).unwrap();
        assert!(reused);
        assert_eq!(short.as_ptr(), address);
        assert_eq!(short, &[0x34; 12]);
        let (whole, reused) = fill_source_scratch(&mut scratch, 64, |out| {
            out.fill(0x56);
            Ok(())
        }).unwrap();
        assert!(reused);
        assert_eq!(whole.as_ptr(), address);
        assert_eq!(whole, &[0x56; 64]);
        let (grown, reused) = fill_source_scratch(&mut scratch, 128, |out| {
            assert!(out.iter().all(|&b| b == 0));
            out.fill(0x78);
            Ok(())
        }).unwrap();
        assert!(!reused);
        assert_eq!(grown, &[0x78; 128]);
        assert!(scratch.capacity() <= SOURCE_SCRATCH_CAP);
    }

    #[test]
    fn source_scratch_across_file_objects_and_eof() {
        let (_dir_a, a) = file_with(b"abcdefgh");
        let (_dir_b, b) = file_with(b"ZYXWVUTS");
        let mut scratch = Vec::new();
        let first = request(0, std::ptr::null_mut(), 8, a, 0, 8);
        let bytes = file_source(&first, &mut scratch, true).unwrap();
        assert_eq!(&*bytes, b"abcdefgh");
        let address = bytes.as_ptr();
        drop(bytes);
        let next = request(0, std::ptr::null_mut(), 4, b, 2, 4);
        let bytes = file_source(&next, &mut scratch, true).unwrap();
        assert_eq!(&*bytes, b"XWVU");
        assert_eq!(bytes.as_ptr(), address);
        drop(bytes);
        let past = request(0, std::ptr::null_mut(), 5, b, 4, 5);
        assert_eq!(file_source(&past, &mut scratch, true).unwrap_err(), END_OF_FILE);
        let next = request(0, std::ptr::null_mut(), 4, a, 4, 4);
        assert_eq!(&*file_source(&next, &mut scratch, true).unwrap(), b"efgh");
        assert_eq!(release(a.cast::<Instance<File>>()), 0);
        assert_eq!(release(b.cast::<Instance<File>>()), 0);
    }

    #[test]
    fn a_read_into_memory_guarded_for_a_moment_is_tried_again() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, PAGE_READONLY, VirtualAlloc, VirtualProtect,
        };
        let plain = pattern(3 * 4096);
        let (_dir, file) = file_with(&plain);
        // SAFETY: a fresh allocation; its middle page is read-only until the
        // thread opens it, as a guard of the GPU side's would be.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), plain.len(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert_ne!(at, 0);
        let protect = move |to| {
            let mut old = 0;
            // SAFETY: as above.
            unsafe { VirtualProtect((at + 4096) as *const _, 4096, to, &mut old) }
        };
        assert_ne!(protect(PAGE_READONLY), 0);
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            protect(PAGE_READWRITE)
        });
        let r = request(0, at as *mut c_void, plain.len(), file, 0, plain.len());
        assert_eq!(execute(&r, None), Ok(()));
        assert_ne!(opener.join().unwrap(), 0);
        // SAFETY: as above, all of it readable.
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, plain.len()) }, plain);
    }

    /// What ways of reading a file give, at `VICTORY_BENCH_FILE` (a file of
    /// the title's, only read): 24 threads, requests of 48 KiB at random,
    /// first from places nobody read lately, then the same once more.
    /// `VICTORY_BENCH_FILE=... cargo test --release -p victory-hle --lib
    /// read_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn read_bench() {
        const THREADS: usize = 24;
        const SIZE: usize = 48 << 10;
        const READS: usize = 12_000;
        let path = std::env::var("VICTORY_BENCH_FILE").expect("VICTORY_BENCH_FILE");
        let len = std::fs::metadata(&path).unwrap().len();
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 | 1;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..2 {
            for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct] {
                let file = Files::open_for_test(&path, mode);
                let at: Vec<u64> = (0..READS).map(|_| (random() % (len - SIZE as u64)) & !15).collect();
                for pass in ["cold", "again"] {
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let busy = AtomicU64::new(0);
                    let start = Instant::now();
                    std::thread::scope(|s| {
                        for _ in 0..THREADS {
                            s.spawn(|| {
                                let mut out = vec![0u8; SIZE];
                                while let Some(&at) = at.get(next.fetch_add(1, Ordering::Relaxed)) {
                                    let began = Instant::now();
                                    let mut done = 0;
                                    while done < SIZE {
                                        done += file.read_at(&mut out[done..], at + done as u64).unwrap();
                                    }
                                    busy.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                                }
                            });
                        }
                    });
                    let took = start.elapsed().as_secs_f64();
                    println!(
                        "{round} {mode:?} {pass}: {:.0} MB/s, {:.2} ms a read",
                        (READS * SIZE) as f64 / took / 1e6,
                        busy.load(Ordering::Relaxed) as f64 / READS as f64 / 1e3
                    );
                }
            }
        }
    }

    #[test]
    fn automatic_io_serialises_confirmed_seeking_storage() {
        assert_eq!(Io::for_device(Some(false)), Io::Handles);
        assert_eq!(Io::for_device(Some(true)), Io::One);
        assert_eq!(Io::for_device(None), Io::Handles);
    }

    /// Every way of reading a file gives its bytes, also past its end.
    #[test]
    fn every_way_of_reading_gives_the_same_bytes() {
        let plain = pattern(300_001);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, &plain).unwrap();
        for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct] {
            let file = Files::open_for_test(path.to_str().unwrap(), mode);
            for (at, len) in [(0, 4096), (1, 100), (4095, 2), (8192, 200_000), (12_345, 250_000), (299_990, 11), (300_000, 1)] {
                let mut out = vec![0u8; len];
                let mut done = 0;
                while done < len {
                    let n = file.read_at(&mut out[done..], (at + done) as u64).unwrap();
                    assert_ne!(n, 0, "{mode:?} {at} {len}");
                    done += n;
                }
                assert!(out == plain[at..at + len], "{mode:?} {at} {len}");
            }
            let mut out = [0u8; 16];
            assert_eq!(file.read_at(&mut out, 299_999).unwrap(), 2, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 300_001).unwrap(), 0, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 400_000).unwrap(), 0, "{mode:?}");
        }
    }

    /// Lanes without workers: what `start` picks, and when statuses land.
    fn lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            blocked: None,
            in_order: true,
            overrides: 0,
            idle_workers: 0,
            finished_waiters: 0,
            clock: [0; PRIORITY_CLASSES],
            now: 0,
            lane_now: [0; PRIORITY_CLASSES],
            done: Default::default(),
            refused: 0,
            bcpack: Default::default(),
            since: None,
        }
    }

    fn read(lanes: &mut Lanes, id: u64, options: u64, size: u32) {
        let mut r = request(options, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
        (r.destination_size, r.source_size) = (size, size);
        let note = Note::default();
        lanes.queue_command(id, Command::Read(Read { request: r, file: None, note, into: None }));
    }

    #[test]
    fn realtime_requests_have_a_distinct_weighted_clock() {
        assert_eq!([-1, 0, 1, 2].map(|p| Lane::new(p, 8).class), [0, 1, 2, 3]);
        assert_eq!(Lane::new(i8::MIN, 8).class, 0);
        assert_eq!(Lane::new(i8::MAX, 8).class, 3);
        let mut l = lanes(STAGING);
        for (id, priority) in [(0, 1), (1, 1), (2, 2)] {
            l.lanes.insert(id, Lane::new(priority, 8));
            read(&mut l, id, 0, 4096);
            l.submit(id, false);
        }
        let high = l.start().unwrap();
        assert_eq!(high.lane, 0);
        l.finish(&high, Ok(()));
        let realtime = l.start().unwrap();
        assert_eq!(realtime.lane, 2);
        l.finish(&realtime, Ok(()));
        let remaining = l.start().unwrap();
        assert_eq!(remaining.lane, 1);
        l.finish(&remaining, Ok(()));
        assert_eq!(l.staged, 0);
    }

    #[test]
    fn submit_retains_pending_capacity_and_global_sequence_across_batches() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        l.lanes.insert(1, Lane::new(0, 64));
        let mut retained = None;
        for (batch, id) in [0, 1, 0].into_iter().enumerate() {
            for item in 0..4 {
                let mut r = request(0, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
                (r.destination_size, r.source_size) = (16, 16);
                r.tag = (batch * 4 + item) as u64;
                l.queue_command(id, Command::Read(Read { request: r, file: None, note: Note::default(), into: None }));
            }
            let pending = &l.lanes[&id].unsubmitted;
            let allocation = (pending.capacity(), pending.as_ptr());
            if id == 0 {
                assert_eq!(*retained.get_or_insert(allocation), allocation);
            }
            l.submit(id, batch == 1);
            let pending = &l.lanes[&id].unsubmitted;
            assert!(pending.is_empty());
            assert_eq!((pending.capacity(), pending.as_ptr()), allocation);
        }
        let mut reads: Vec<_> = l.lanes.values().flat_map(|lane| lane.reads.iter().map(|(seq, read)| (*seq, read.request.tag))).collect();
        reads.sort_unstable();
        assert_eq!(reads, (0..12).map(|n| (n, n)).collect::<Vec<_>>());
        assert_eq!(l.next_seq, 12);
        l.submit(0, false);
        assert_eq!(l.next_seq, 12);
        let pending = &l.lanes[&0].unsubmitted;
        assert_eq!((pending.capacity(), pending.as_ptr()), retained.unwrap());
    }

    #[test]
    fn submit_phase_ring_counts_real_uid_order_and_recovers_after_invalid_clock() {
        // A synthetic QPC clock (1 MHz) isolates percentiles from the host's
        // speed. Invalid QPC cannot silently become a zero-microsecond sample.
        let recorder = SubmitPhaseRecorder::new();
        let sample = |uid: u64, valid: bool| {
            let mut stamps = [SubmitPhaseStamp::default(); 6];
            for phase in 0..3 {
                let begin = uid * 100_000 + phase as u64 * 20_000;
                stamps[phase * 2] = SubmitPhaseStamp { qpc: if valid { begin } else { 0 }, tsc: begin * 4, bracket_ticks: 8 };
                stamps[phase * 2 + 1] = SubmitPhaseStamp {
                    qpc: if valid { begin + uid * (phase as u64 + 1) * 100 } else { 0 },
                    tsc: (begin + uid * (phase as u64 + 1) * 100) * 4,
                    bracket_ticks: 9,
                };
            }
            SubmitPhaseSample { uid, stamps }
        };
        for _ in 0..9 {
            let uid = recorder.next_uid();
            recorder.record(sample(uid, true));
        }
        let batch = recorder.drain().expect("one reporter");
        assert_eq!(batch.samples.iter().map(|s| s.uid).collect::<Vec<_>>(), (1..=9).collect::<Vec<_>>());
        assert_eq!(batch.lost, 0);
        let mut lock_us: Vec<u64> = batch.samples.iter().filter_map(|s| submit_phase_duration_us(s, 0, 1_000_000)).collect();
        lock_us.sort_unstable();
        assert_eq!((submit_phase_percentile(&lock_us, 50), submit_phase_percentile(&lock_us, 95)), (Some(500), Some(900)));
        assert!(recorder.drain().unwrap().samples.is_empty(), "reported samples cannot be duplicated");

        let invalid = recorder.next_uid();
        recorder.record(sample(invalid, false));
        let restored = recorder.next_uid();
        recorder.record(sample(restored, true));
        let after = recorder.drain().unwrap();
        assert_eq!(after.samples.iter().map(|s| s.uid).collect::<Vec<_>>(), vec![10, 11]);
        assert_eq!(submit_phase_duration_us(&after.samples[0], 0, 1_000_000), None);
        assert_eq!(submit_phase_duration_us(&after.samples[1], 0, 1_000_000), Some(1100));

        // Overwrite capacity is fixed; a late, older writer cannot replace a
        // newer event, and evidence loss is explicit rather than fabricated.
        let ring = SubmitPhaseRecorder::new();
        ring.record(sample(1, true));
        ring.record(sample(1 + SUBMIT_PHASE_CAP as u64, true));
        ring.record(sample(1, true));
        let last = ring.drain().unwrap();
        assert_eq!(last.samples.len(), 1);
        assert_eq!(last.samples[0].uid, 1 + SUBMIT_PHASE_CAP as u64);
        assert_eq!(last.lost, 2);
    }

    #[test]
    fn the_scheduler_is_none_when_no_worker_started() {
        // Pure construction: the started count is a field, so no spawn
        // failure needs staging; `available` is the decision `scheduler` makes.
        let with_workers = |started| -> &'static Scheduler {
            Box::leak(Box::new(Scheduler {
                lanes: Mutex::new(lanes(STAGING)),
                work: Condvar::new(),
                finished: Condvar::new(),
                workers_started: AtomicUsize::new(started),
            }))
        };
        assert!(available(with_workers(0)).is_none());
        let some = with_workers(1);
        assert!(std::ptr::eq(available(some).expect("a worker started"), some));
    }

    #[test]
    fn submit_phase_live_scheduler_failure_then_success_keeps_status_order() {
        let mut lanes = lanes(STAGING);
        lanes.lanes.insert(7, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        // SAFETY: the two entries belong to the test-created status array.
        for entry in unsafe { &(*array).state.entries } {
            entry.store(E_PENDING, Ordering::Release);
        }
        let scheduler = Scheduler {
            lanes: Mutex::new(lanes),
            work: Condvar::new(),
            finished: Condvar::new(),
            workers_started: AtomicUsize::new(1),
        };
        let enqueue_status = |index| {
            add_ref_instance(array);
            Command::Status(Status { array, index, enqueued: 0, submitted: None })
        };
        {
            let mut lanes = scheduler.lock();
            read(&mut lanes, 7, MEMORY_SOURCE, 16);
            lanes.queue_command(7, enqueue_status(0));
        }
        let failed = submit_with_phase_stamps(&scheduler, 7, 1);
        assert_eq!(failed.uid, 1);
        assert!(failed.stamps.windows(2).all(|pair| pair[1].qpc >= pair[0].qpc && pair[0].qpc > 0));
        {
            let mut lanes = scheduler.lock();
            let job = lanes.start().expect("read submitted by real scheduler");
            lanes.finish(&job, Err(INVALID_DATA));
        }
        assert_eq!(result(array.cast(), 0), INVALID_DATA);
        assert_eq!(result(array.cast(), 1), E_PENDING);

        {
            let mut lanes = scheduler.lock();
            read(&mut lanes, 7, MEMORY_SOURCE, 16);
            lanes.queue_command(7, enqueue_status(1));
        }
        let restored = submit_with_phase_stamps(&scheduler, 7, 2);
        assert_eq!(restored.uid, 2);
        {
            let mut lanes = scheduler.lock();
            let job = lanes.start().expect("second submit must not inherit failed result");
            lanes.finish(&job, Ok(()));
            assert_eq!(lanes.next_seq, 4, "two reads and two status entries");
            assert!(lanes.lanes[&7].running.is_empty());
        }
        assert_eq!((result(array.cast(), 0), result(array.cast(), 1)), (INVALID_DATA, S_OK));
    }

    #[test]
    fn destination_index_covers_enqueue_submit_running_completion_and_cancel() {
        let mut lanes = lanes(STAGING);
        lanes.lanes.insert(7, Lane::new(0, 32));
        let address = 0x18000usize;
        let mut enqueue = |size: u32| {
            let r = request(MEMORY_SOURCE, address as *mut c_void, size as usize, std::ptr::null(), 0, 0);
            lanes.queue_command(7, Command::Read(Read { request: r, file: None, note: Note::default(), into: None }));
        };
        enqueue(0);
        enqueue(0x3000);
        enqueue(0x3000); // duplicate range, one request may complete before another
        assert!(lanes.destinations.meets(address, 1), "already held before Submit");
        assert!(lanes.destinations.meets(address + 0x2fff, 1));
        assert!(!lanes.destinations.meets(address + 0x3000, 1), "adjacent is not overlapping");
        assert!(!lanes.destinations.meets(address, 0));

        lanes.submit(7, false);
        assert!(lanes.destinations.meets(address, 1));
        let zero = lanes.start().unwrap();
        lanes.finish(&zero, Ok(())); // zero-sized requests must never hide another read
        let running = lanes.start().unwrap();
        assert!(lanes.destinations.meets(address, 1));
        assert!(lanes.cancel_unstarted(7, &mut Vec::new()).is_empty()); // discards the last duplicate while one read runs
        assert!(lanes.destinations.meets(address, 1), "running write remains protected");
        lanes.finish(&running, Ok(()));
        assert!(!lanes.destinations.meets(address, 0x3000));
    }

    #[test]
    fn cancelled_reads_end_transient_mip_changes() {
        use victory_gpu::mips::{self, Kind, Range};
        let mut lanes = lanes(STAGING);
        lanes.lanes.insert(7, Lane::new(0, 32));
        let make = |texinfo| {
            let handle = mips::hand_out(&Range {
                kind: Kind::Whole, texinfo, class: 0, desc: [0; 14], first: 0,
                size: 64, cpu_read: true, shifted: false, content: None,
            });
            let ptr = mips::read_into(handle, 0, 64);
            mips::issued(handle);
            assert!(mips::reads_pending(handle));
            let into = mips::destination(ptr as usize, 64);
            assert!(matches!(into, Destination::Buffer(_)));
            let r = request(MEMORY_SOURCE, ptr.cast(), 64, std::ptr::null(), 0, 64);
            (handle, Command::Read(Read { request: r, file: None, note: Note::default(), into: Some(into) }))
        };
        let (submitted, command) = make(0x1000);
        lanes.queue_command(7, command);
        lanes.submit(7, false);
        let (unsubmitted, command) = make(0x2000);
        lanes.queue_command(7, command);
        let dropped = lanes.cancel_unstarted(7, &mut Vec::new());
        assert_eq!(dropped.len(), 2);
        for into in dropped {
            mips::landed(into, false);
        }
        let (refused, command) = make(0x3000);
        drop_unrun(command);
        for handle in [submitted, unsubmitted, refused] {
            assert!(!mips::reads_pending(handle));
            mips::release(handle);
        }
    }

    /// The summary's window: nothing before 5 s, then the window's sums,
    /// the turned-away starts taken with it, and a fresh window after.
    #[test]
    fn a_window_is_summed_once_it_is_five_seconds_old() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        for _ in 0..3 {
            read(&mut l, 0, 0, 1000);
        }
        l.submit(0, false);
        let started = std::time::Instant::now();
        let job = l.start().unwrap();
        l.finish(&job, Ok(()));
        assert!(l.count(&job, started).is_none());
        l.refused = 4;
        l.since = Some(started - std::time::Duration::from_secs(6));
        let job = l.start().unwrap();
        l.finish(&job, Ok(()));
        let window = l.count(&job, started).unwrap();
        assert_eq!((window.requests, window.bytes, window.refused, window.waiting), (2, 2000, 4, 1));
        assert!(window.secs >= 6.0);
        assert_eq!(l.refused, 0);
        assert!(l.since.is_none());
    }

    #[test]
    fn priorities_share_by_bytes_about_tenfold() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 4096));
        l.lanes.insert(1, Lane::new(1, 4096));
        l.lanes.insert(2, Lane::new(2, 4096));
        for _ in 0..400 {
            for id in 0..3 {
                read(&mut l, id, 0, 4096);
            }
        }
        (0..3).for_each(|id| l.submit(id, false));
        let mut started = [0u32; 3];
        for _ in 0..330 {
            let job = l.start().unwrap();
            started[job.lane as usize] += 1;
            l.finish(&job, Ok(()));
        }
        // Each successive class receives ten times the bytes of the lower
        // class, apart from the final partial virtual-time cycle.
        assert_eq!(started, [3, 30, 297], "{started:?}");
    }

    #[test]
    fn staging_bounds_compressed_bytes_in_flight() {
        let mut l = lanes(100);
        l.lanes.insert(0, Lane::new(0, 64));
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, MEMORY_SOURCE, 1000); // raw memory: no host staging allocation
        l.submit(0, false);
        let first = l.start().unwrap();
        assert!(l.start().is_none(), "60 + 60 > 100");
        l.finish(&first, Ok(()));
        let second = l.start().unwrap();
        let raw = l.start().unwrap();
        assert_eq!((second.staging, raw.staging), (60, 0));
        // Alone, a request larger than the buffer still runs.
        read(&mut l, 0, ZLIB, 500);
        l.submit(0, false);
        assert!(l.start().is_none());
        l.finish(&second, Ok(()));
        assert!(l.start().is_some());
    }

    #[test]
    fn staging_bypasses_blocked_lane_at_most_four_times() {
        let mut l = lanes(100);
        for id in 0..3 {
            l.lanes.insert(id, Lane::new(0, 64));
        }
        read(&mut l, 0, ZLIB, 70);
        read(&mut l, 1, ZLIB, 70);
        for _ in 0..8 {
            read(&mut l, 2, ZLIB, 1);
        }
        for id in 0..3 {
            l.submit(id, false);
        }
        let first = l.start().unwrap();
        assert_eq!(first.lane, 0);
        let bypasses: Vec<_> = (0..MAX_HOL_BYPASS).map(|_| l.start().unwrap()).collect();
        assert!(bypasses.iter().all(|job| job.lane == 2));
        assert!(l.start().is_none(), "the blocked lane must eventually get staging room");
        l.finish(&first, Ok(()));
        let winner = l.start().unwrap();
        assert_eq!(winner.lane, 1);
        l.finish(&winner, Ok(()));
        for job in bypasses {
            l.finish(&job, Ok(()));
        }
        assert_eq!(l.staged, 0);
    }

    #[test]
    fn blocked_winner_identity_includes_lane_when_sequences_match() {
        let setup = |second_size| {
            let mut l = lanes(100);
            l.lanes.insert(0, Lane::new(0, 8));
            l.lanes.insert(1, Lane::new(2, 8));
            read(&mut l, 0, ZLIB, 70);
            read(&mut l, 1, ZLIB, second_size);
            l.submit(0, false);
            l.submit(1, false);
            let seq = l.lanes[&0].reads.front().unwrap().0;
            l.lanes.get_mut(&1).unwrap().reads.front_mut().unwrap().0 = seq;
            l.staged = 70;
            l.blocked = Some(BlockedWinner { lane: 0, seq, bypasses: 2 });
            // Lane 1 is the next winner even though its class is lower.
            l.clock[1] = 1;
            (l, seq)
        };

        // A fitting winner from another lane cannot clear the old blocked winner.
        let (mut l, seq) = setup(1);
        assert_eq!(l.start().unwrap().lane, 1);
        let blocked = l.blocked.unwrap();
        assert_eq!((blocked.lane, blocked.seq, blocked.bypasses), (0, seq, 2));

        // A blocked winner from another lane takes ownership of the budget.
        let (mut l, seq) = setup(70);
        assert!(l.start().is_none());
        let blocked = l.blocked.unwrap();
        assert_eq!((blocked.lane, blocked.seq, blocked.bypasses), (1, seq, 2));
    }

    #[test]
    fn adaptive_dstorage_workers_are_capped_by_physical_ram() {
        assert_eq!(memory_worker_cap(Some(15)), 4);
        assert_eq!(memory_worker_cap(Some(23)), 6);
        assert_eq!(memory_worker_cap(Some(31)), 12);
        assert_eq!(memory_worker_cap(Some(63)), 16);
        assert_eq!(memory_worker_cap(Some(128)), 24);
        assert_eq!(memory_worker_cap(None), 8);
    }

    #[test]
    fn startup_worker_cap_respects_memory_thresholds_and_explicit_override() {
        let auto = |available| worker_count(16, false, None, Some(6), (Some(31), available));
        for (gib, expected) in [(0, 1), (1, 1), (2, 2), (3, 2), (4, 4), (7, 4), (8, 6), (32, 6)] {
            assert_eq!(auto(Some(gib)), expected);
        }
        assert_eq!(auto(None), 6);
        assert_eq!(worker_count(16, false, None, Some(6), (Some(15), Some(20))), 4);
        assert_eq!(worker_count(8, true, None, Some(6), (Some(31), Some(20))), 4);
        assert_eq!(worker_count(16, false, Some(9), Some(6), (Some(15), Some(0))), 9);
        assert_eq!(worker_count(4, true, Some(9), Some(6), (Some(15), Some(0))), 4);
        assert_eq!(worker_count(16, false, None, None, (Some(15), Some(0))), 16);
        assert_eq!(worker_count(16, true, None, None, (Some(15), Some(0))), 4);
        assert_eq!(worker_count(0, false, None, Some(6), (None, None)), 1);
    }

    #[test]
    fn staging_reserves_file_input_intermediate_and_decoded_physical_bytes() {
        let mut r = request(0, std::ptr::null_mut(), 512, std::ptr::null(), 0, 96);
        r.intermediate_size = 128;

        r.options = 0; // file: conservative input reservation, even when directly copied
        assert_eq!(staging_bytes(&r), 96);
        r.options = MEMORY_SOURCE;
        assert_eq!(staging_bytes(&r), 0);

        r.options = ZLIB; // one compressed stage from a file
        assert_eq!(staging_bytes(&r), 96);
        r.options = ZLIB | BCPACK; // both input and intermediate are simultaneously live
        assert_eq!(staging_bytes(&r), 96 + 128);
        r.options = ZLIB | BCPACK | MEMORY_SOURCE;
        assert_eq!(staging_bytes(&r), 128);

        r.options = PAGE_DESTINATION | ZLIB;
        assert_eq!(staging_bytes(&r), 96 + 512);
        r.options = PAGE_DESTINATION | ZLIB | BCPACK;
        assert_eq!(staging_bytes(&r), 96 + 128 + 512);
        r.options = PAGE_DESTINATION | ZLIB | BCPACK | MEMORY_SOURCE;
        assert_eq!(staging_bytes(&r), 128 + 512);
        r.options = PAGE_DESTINATION | MEMORY_SOURCE; // raw page copies are streamed by runs
        assert_eq!(staging_bytes(&r), 0);
    }

    #[test]
    fn staging_gate_reserves_and_releases_exactly_for_concurrent_requests() {
        fn queue(l: &mut Lanes, options: u64, source: usize, intermediate: u32) {
            let mut r = request(options, std::ptr::null_mut(), 128, std::ptr::null(), 0, source);
            r.intermediate_size = intermediate;
            l.queue_command(0, Command::Read(Read { request: r, file: None, note: Note::default(), into: None }));
        }
        let mut l = lanes(300);
        l.lanes.insert(0, Lane::new(0, 64));
        queue(&mut l, 0, 180, 0); // a raw file input reserves 180 bytes conservatively
        queue(&mut l, MEMORY_SOURCE | ZLIB | BCPACK, 40, 200); // only intermediate stages
        queue(&mut l, MEMORY_SOURCE, 64, 0); // a direct copy reserves nothing
        l.submit(0, false);

        let first = l.start().unwrap();
        assert_eq!((first.staging, l.staged), (180, 180));
        assert!(l.start().is_none(), "180 + 200 exceeds the 300-byte staging limit");
        l.finish(&first, Ok(()));
        assert_eq!(l.staged, 0);

        let second = l.start().unwrap();
        assert_eq!((second.staging, l.staged), (200, 200));
        let third = l.start().unwrap();
        assert_eq!((third.staging, l.staged), (0, 200));
        l.finish(&third, Ok(()));
        assert_eq!(l.staged, 200);
        l.finish(&second, Ok(()));
        assert_eq!(l.staged, 0);

        queue(&mut l, MEMORY_SOURCE | ZLIB | BCPACK, 40, 400);
        l.submit(0, false);
        let oversized = l.start().unwrap();
        assert_eq!((oversized.staging, l.staged), (400, 400),
            "a request larger than the gate may still run when no other request is staged");
        l.finish(&oversized, Ok(()));
        assert_eq!(l.staged, 0);
    }

    #[test]
    fn early_staging_release_starts_another_read_without_completing_landing() {
        let mut l = lanes(100);
        l.lanes.insert(0, Lane::new(0, 8));
        l.lanes.insert(1, Lane::new(0, 8));
        let array = status_array(1).cast::<Instance<StatusArray>>();
        // SAFETY: test-owned status array.
        unsafe { (*array).state.entries[0].store(E_PENDING, Ordering::Release) };
        let address = 0x18000usize;
        let mut first_request = request(ZLIB, address as *mut c_void, 70, std::ptr::null(), 0, 0);
        first_request.source_size = 70;
        l.queue_command(0, Command::Read(Read { request: first_request, file: None, note: Note::default(), into: None }));
        add_ref_instance(array);
        l.queue_command(0, Command::Status(Status { array, index: 0, enqueued: 0, submitted: None }));
        read(&mut l, 1, ZLIB, 40);
        l.submit(0, false);
        l.submit(1, false);

        let mut landing = l.start().expect("first read");
        assert_eq!((landing.lane, landing.staging, l.staged), (0, 70, 70));
        assert!(l.destinations.meets(address, 70));
        assert!(l.start().is_none(), "the second request cannot fit yet");

        // `execute` is finished but `mips::landed` has not returned.
        l.release_staging(&mut landing);
        assert_eq!((landing.staging, l.staged), (0, 0));
        assert_eq!(result(array.cast(), 0), E_PENDING);
        assert!(l.destinations.meets(address, 70));
        assert!(l.lanes[&0].running.contains(&landing.seq));
        let other = l.start().expect("second read may start before landing");
        assert_eq!((other.lane, other.staging, l.staged), (1, 40, 40));
        l.finish(&other, Ok(()));
        l.finish(&landing, Ok(()));
        assert_eq!(l.staged, 0, "release before landing must not decrement twice");
        assert!(!l.destinations.meets(address, 70));
        assert_eq!(result(array.cast(), 0), S_OK);
    }

    #[test]
    fn a_status_waits_for_every_earlier_read() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        let status = |index| {
            add_ref_instance(array);
            Command::Status(Status { array, index, enqueued: 0, submitted: None })
        };
        read(&mut l, 0, 0, 16);
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(0));
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(1));
        // SAFETY: an array we created.
        for entry in unsafe { &(*array).state.entries }.iter() {
            entry.store(E_PENDING, Ordering::Release);
        }
        l.submit(0, false);
        let jobs: Vec<Job> = (0..3).map(|_| l.start().unwrap()).collect();
        // The last read and the first finish; the second then fails.
        l.finish(&jobs[2], Ok(()));
        l.finish(&jobs[0], Ok(()));
        let results = || (result(array.cast(), 0), result(array.cast(), 1));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(&jobs[1], Err(INVALID_DATA));
        assert_eq!(results(), (INVALID_DATA, S_OK));
    }

    #[test]
    fn zlib_then_bcpack() {
        with_test_tables();
        let packed = compress_zlib(&BC4_STREAM);
        let (_dir, file) = file_with(&packed);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        let options = ZLIB | 4 << 1;
        let mut r = request(options, out.as_mut_ptr().cast(), 16, file, 0, packed.len());
        r.intermediate_size = BC4_STREAM.len() as u32;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    /// BCPack tables we made (uniform models; BC4 index pairs: low 3 bits,
    /// next 3 bits), in a folder kept for the test process.
    fn with_test_tables() {
        static DIR: OnceLock<()> = OnceLock::new();
        DIR.get_or_init(|| {
            let mut t = Vec::new();
            for m in 0..128 {
                let g = m / 16;
                for b in 0..9 {
                    let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                    t.extend_from_slice(&f.to_le_bytes());
                }
            }
            t.extend([0; 256 + 64 + 256]);
            t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4));
            t.resize(bcpack::TABLES_SIZE, 0);
            let dir = tempfile::tempdir().unwrap().keep();
            std::fs::write(dir.join("tables.bin"), t).unwrap();
            use_bcpack_tables(dir);
        });
    }

    /// Two BC4 blocks from the format's test encoder: endpoints 10, -3 with
    /// indices p -> p & 7, then the same block plus 1 everywhere.
    const BC4_STREAM: [u8; 88] = [
        0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 4, 4, 4, 4, 1, 1, 1, 1, 0x10, 0x10, 0x10, 0x10, 2, 1,
        0, 0, 0, 0, 0, 0, 0, 0, 0x14, 5, 0x20, 0x68, 0xb0, 0xf8, 3, 3, 2, 2, 0x24, 0x24, 0x24,
        0x24, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 0x10, 0x10, 0x10, 0x10, 0, 0, 0, 0,
        0x20, 0x68, 0xb0, 0xf8, 0x24, 0x24, 0x24, 0x24, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    /// What `BC4_STREAM` unpacks to.
    fn bc4_blocks() -> [u8; 16] {
        let code = [0u64, 2, 3, 4, 5, 6, 7, 1];
        let block = |e0: u64, e1: u64, add: usize| {
            let bits = (0..16).fold(0, |a, p| a | code[(p + add) & 7] << (16 + 3 * p));
            (e0 | e1 << 8 | bits).to_le_bytes()
        };
        let mut out = [0; 16];
        out[..8].copy_from_slice(&block(138, 125, 0));
        out[8..].copy_from_slice(&block(139, 126, 1));
        out
    }

    #[test]
    fn bcpack_requests_unpack_into_the_destination() {
        with_test_tables();
        let mut contents = pattern(100);
        contents.extend_from_slice(&BC4_STREAM);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(4 << 1, out.as_mut_ptr().cast(), 16, file, 100, 88));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn a_closed_queue_completes_nothing() {
        let (_dir, file) = file_with(&pattern(64));
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x40);
        void(queue, 0x30);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(result(array, 0), E_PENDING);
        assert_eq!(out, [0; 16]);
    }

    #[test]
    fn physical_page_destinations() {
        use crate::modules::xmem;
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(
            xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()),
            1
        );
        // Where the title would see them: a reservation of 64 KiB pages.
        let mapped = xmem::XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            0x2000 | 0x2040_0000, // reserve, 64 KiB pages
            0,
            0x04,
        );
        assert!(!mapped.is_null());
        assert_eq!(
            xmem::XMemMapPhysicalPages(mapped, 2, pages.as_ptr()),
            mapped
        );

        let plain = pattern(100);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            pages.as_mut_ptr().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        r.page_offset = (PAGE - 40) as u64; // across the page boundary
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        // SAFETY: both pages are mapped read-write.
        let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>().add(PAGE - 40), 100) };
        assert_eq!(seen, plain);
    }
    #[test]
    fn zlib_into_pages_in_place_and_across_allocations() {
        use crate::modules::xmem;
        let allocate = |n: usize| {
            let (mut pages, mut given) = (vec![0usize; n], n);
            assert_eq!(
                xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
                1
            );
            pages
        };
        let (a, b) = (allocate(3), allocate(1));
        let plain = pattern(2 * PAGE + 100);
        let packed = compress_zlib(&plain);
        // One allocation's pages in order (one window), then pages of two
        // (through a buffer), both from 50 bytes into the first.
        let mut destinations = [a.clone(), vec![a[0], a[1], b[0]]];
        let (queue, array) = (new_queue(1), status_array(1));
        for pages in &mut destinations {
            let mut r = request(
                ZLIB | PAGE_DESTINATION | MEMORY_SOURCE,
                pages.as_mut_ptr().cast(),
                plain.len(),
                packed.as_ptr().cast(),
                0,
                packed.len(),
            );
            r.page_offset = 50;
            enqueue(queue, &r);
        }
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        for pages in &destinations {
            let mapped = xmem::XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                0x2000 | 0x2040_0000, // reserve, 64 KiB pages
                0,
                0x04,
            );
            assert!(!mapped.is_null());
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, pages.as_ptr()),
                mapped
            );
            // SAFETY: all three pages are mapped read-write.
            let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), 3 * PAGE) };
            assert!(seen[..50].iter().all(|&b| b == 0));
            assert_eq!(seen[50..50 + plain.len()], plain);
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, std::ptr::null()),
                mapped
            );
        }
        assert_eq!(xmem::XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(xmem::XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn private_chunked_zlib_matches_whole_input_on_boundaries_and_trailing_bytes() {
        // Incompressible data crosses the production 64KiB read boundary.
        let mut rng = 0x3141_5926u32;
        let plain: Vec<u8> = (0..300_001).map(|_| {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng as u8
        }).collect();
        let packed = compress_zlib(&plain);
        assert!(packed.len() > SOURCE_SCRATCH_CAP);
        let mut trailing = packed.clone();
        trailing.extend_from_slice(&vec![0x5a; 70_001]);
        let empty = compress_zlib(&[]);
        let small = compress_zlib(b"an odd-sized stream");
        let mut bad = packed.clone();
        *bad.last_mut().unwrap() ^= 1;
        for (input, len, chunks) in [
            (packed.as_slice(), plain.len(), &[257, 65536][..]),
            (packed.as_slice(), plain.len()+19, &[257, 65536][..]),
            (packed.as_slice(), plain.len()-1, &[257, 65536][..]),
            (trailing.as_slice(), plain.len(), &[257, 65536][..]),
            (&packed[..packed.len()-1], plain.len(), &[257, 65536][..]),
            (bad.as_slice(), plain.len(), &[257, 65536][..]),
            (empty.as_slice(), 0, &[1, 2, 7][..]),
            (small.as_slice(), 0, &[1, 2, 7][..]),
            (small.as_slice(), 19, &[1, 2, 7][..]),
            (small.as_slice(), 27, &[1, 2, 7][..]),
            (&[][..], 27, &[1, 2, 7][..]),
        ] {
            let mut expected = vec![0xa5; len + 16];
            let result = inflate(input, &mut expected[..len]);
            for &chunk in chunks {
                let mut actual = vec![0xa5; len + 16];
                let mut read = 0;
                let got = inflate_chunks(input.len(), chunk, &mut actual[..len], |at, dst| {
                    assert_eq!(at, read);
                    assert!(dst.len() <= chunk);
                    dst.copy_from_slice(&input[at..at+dst.len()]);
                    read += dst.len();
                    Ok(())
                });
                assert_eq!(got, result, "input {}, output {len}, chunk {chunk}", input.len());
                assert_eq!(read, input.len()); // includes trailing bytes and invalid streams
                if got.is_ok() { assert_eq!(actual, expected); }
                assert_eq!(&actual[len..], &[0xa5; 16]);
            }
        }
    }

    #[test]
    fn private_chunked_zlib_drains_after_end_or_error_and_preserves_io_failure() {
        let mut input = compress_zlib(b"short");
        let tail = input.len();
        input.extend_from_slice(&[0x5a; 80]);
        for corrupt in [false, true] {
            let mut input = input.clone();
            if corrupt { input[0] ^= 0xff; }
            let mut output = [0xa5; 64];
            let got = inflate_chunks(input.len(), 7, &mut output, |at, dst| {
                if at >= tail { return Err(END_OF_FILE); }
                dst.copy_from_slice(&input[at..at+dst.len()]);
                Ok(())
            });
            assert_eq!(got, Err(END_OF_FILE));
        }
    }

    #[test]
    fn zlib_inflate_handles_short_exact_empty_and_bad_streams() {
        let plain = pattern(65_537);
        let packed = compress_zlib(&plain);

        // Exact fit.
        let mut exact = vec![0u8; plain.len()];
        assert_eq!(inflate(&packed, &mut exact), Ok(plain.len()));
        assert_eq!(exact, plain);

        // Short stream into a larger buffer passes and returns bytes written;
        // guard bytes outside the slice passed to `inflate` stay untouched.
        let mut larger = vec![0xAA; plain.len() + 64];
        assert_eq!(
            inflate(&packed, &mut larger[..plain.len() + 32]),
            Ok(plain.len())
        );
        assert_eq!(&larger[..plain.len()], &plain[..]);
        assert!(larger[plain.len() + 32..].iter().all(|&b| b == 0xAA));

        // Empty valid stream passes for empty or non-empty destinations.
        let empty = compress_zlib(&[]);
        assert_eq!(inflate(&empty, &mut []), Ok(0));
        let mut scratch = [0x55u8; 4];
        assert_eq!(inflate(&empty, &mut scratch), Ok(0));

        // Oversized stream (destination too small, including empty) fails.
        let mut small = vec![0u8; plain.len() - 1];
        assert_eq!(inflate(&packed, &mut small), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut []), Err(INVALID_DATA));

        // Truncated stream (missing trailer or payload bytes) fails.
        let mut out = vec![0u8; plain.len()];
        assert_eq!(
            inflate(&packed[..packed.len() - 1], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(
            inflate(&packed[..packed.len() / 2], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(inflate(&[], &mut out), Err(INVALID_DATA));

        // Corrupt Adler-32 trailer fails.
        let mut bad_adler = packed.clone();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert_eq!(inflate(&bad_adler, &mut out), Err(INVALID_DATA));

        // Corrupt header/payload fails, and subsequent valid inflate on the
        // same thread still succeeds (verifies thread-local state reset).
        let mut bad_body = packed.clone();
        bad_body[2] ^= 0xFF;
        assert_eq!(inflate(&bad_body, &mut out), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut out), Ok(plain.len()));
        assert_eq!(out, plain);
    }
}
