//! Shared NVIDIA Streamline runtime helpers used by both `streamline.rs`
//! (`VICTORY_DLSS` / `VICTORY_FRAMEGEN` / `VICTORY_REFLEX`) and `fg.rs`
//! (`VICTORY_FRAME_GEN`): DLL loading and export lookup, UTF-16 path encoding,
//! frame-token serialization, and harmless SDK warning filtering.

use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};

use super::abi;

/// Encodes `path` as a NUL-terminated UTF-16 buffer for Win32 wide APIs.
pub(crate) fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Converts a raw symbol address into function pointer type `F`.
///
/// # Safety
/// `address` must be the address of a function with the ABI signature `F`.
pub(crate) unsafe fn function_from_ptr<F: Copy>(address: *const c_void) -> F {
    assert_eq!(size_of::<F>(), size_of::<*const c_void>(), "a function pointer");
    // SAFETY: caller guarantees `address` matches `F`, and sizes are equal.
    unsafe { std::mem::transmute_copy(&address) }
}

/// A loaded `sl.interposer.dll` handle with an explicit unloading policy.
///
/// `streamline.rs` loads with `unload_on_drop = true` (RAII `FreeLibrary`),
/// while `fg.rs` loads with `unload_on_drop = false` (retained for the life
/// of the process).
pub(crate) struct Library {
    module: HMODULE,
    unload_on_drop: bool,
}

impl Drop for Library {
    fn drop(&mut self) {
        if self.unload_on_drop {
            // SAFETY: this owns the reference LoadLibraryExW took.
            unsafe { FreeLibrary(self.module) };
        }
    }
}

// SAFETY: a Win32 module handle is safe to share across threads.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

impl Library {
    /// Loads the DLL at `path` with explicit `LoadLibraryExW` search `flags`
    /// and drop-time unloading policy `unload_on_drop`.
    ///
    /// # Safety
    /// `path` must point to a trusted Streamline DLL; loading executes its
    /// `DllMain`.
    pub(crate) unsafe fn load(path: &Path, flags: u32, unload_on_drop: bool) -> Result<Self, std::io::Error> {
        let file = wide(path);
        // SAFETY: `file` is NUL-terminated; caller guarantees `path` is trusted.
        let module = unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), flags) };
        if module.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Library { module, unload_on_drop })
    }

    /// Resolves an exported symbol from `sl.interposer.dll` as function pointer
    /// type `F`.
    ///
    /// # Safety
    /// The exported symbol `name` must have the ABI signature `F`.
    pub(crate) unsafe fn symbol<F: Copy>(&self, name: &CStr) -> Result<F, String> {
        // SAFETY: `self.module` is loaded and `name` is NUL-terminated.
        let found = unsafe { GetProcAddress(self.module, name.as_ptr().cast()) }
            .ok_or_else(|| format!("sl.interposer.dll has no {}", name.to_string_lossy()))?;
        // SAFETY: `found` is a valid function pointer and caller guarantees `F`.
        Ok(unsafe { function_from_ptr(found as usize as *const c_void) })
    }
}

/// Streamline 2.14.16's `slGetNewFrameToken` returns a slot in a fixed ring
/// and advances it for each different index requested; its own mutex protects
/// that call, not a caller still reading a returned slot. Tokens are made on
/// recording, composing, and presenting threads, so one is made and used at a
/// time. Taken last: nothing of ours is taken while it is held, and
/// `slReflexSleep` (which blocks) is called after [`Token::let_go`].
static TOKENS: Mutex<()> = Mutex::new(());

/// A frame token and the [`TOKENS`] lock guard that keeps another thread from
/// advancing Streamline's token ring while this token is in use.
pub(crate) struct Token {
    token: *mut abi::FrameToken,
    _held: MutexGuard<'static, ()>,
}

impl Token {
    /// The raw `sl::FrameToken*` while this guard holds [`TOKENS`].
    pub(crate) fn as_ptr(&self) -> *mut abi::FrameToken {
        self.token
    }

    /// Releases [`TOKENS`] and returns the raw `sl::FrameToken*` for
    /// `slReflexSleep`, which blocks and does not read the slot's mutable
    /// frame index in SDK 2.14.16.
    pub(crate) fn let_go(self) -> *mut abi::FrameToken {
        self.token
    }
}

/// Acquires [`TOKENS`] and calls `slGetNewFrameToken` for `index`.
///
/// When `waits` is `Some([total_us, max_us])`, measures lock wait time in
/// microseconds and updates both atomics. When `None`, skips clock sampling so
/// callers that do not report Reflex wait stats pay no extra overhead.
pub(crate) fn acquire_frame_token(
    get_new_frame_token: abi::SlGetNewFrameToken,
    index: u32,
    waits: Option<&[AtomicU64; 2]>,
) -> Result<Token, abi::SlResult> {
    let asked = waits.map(|_| std::time::Instant::now());
    let held = TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some(waits), Some(asked)) = (waits, asked) {
        let waited = asked.elapsed().as_micros() as u64;
        waits[0].fetch_add(waited, Ordering::Relaxed);
        waits[1].fetch_max(waited, Ordering::Relaxed);
    }
    let mut token: *mut abi::FrameToken = std::ptr::null_mut();
    // SAFETY: `token` is writable pointer storage and `index` lives through the call.
    let result = abi::SlResult(unsafe { get_new_frame_token(&mut token, &index) });
    if result.is_ok() && !token.is_null() {
        Ok(Token { token, _held: held })
    } else {
        Err(result)
    }
}

/// Warnings of Streamline that tell of no fault of ours or of the PC, seen in
/// a play session of 14 minutes (124 lines): a plugin of its folder that we did
/// not ask for, which it skips (the features we load are a list of ours, and one
/// asked for and not there is reported on its own; `sl.dlss_g` and `sl.reflex`
/// were warnings in every run with frame generation or Reflex off); advice on how the host should call it; what it corrects itself (a
/// backbuffer extent we do not give, the alignment of a clone it makes); and
/// its own timer reset after a long frame, which the freeze watchdog reports
/// with its cause. A warning not listed here stays a warning.
const HARMLESS: [&str; 5] = [
    "since it is was not requested by the host",
    "must be synchronized with the present thread",
    "Invalid backbuffer resource extent, IF optionally specified",
    "unsupported alignment that is being overridden",
    "Frame rate over 100.00ms, reseting frame timer",
];

/// The level a Streamline log line keeps in our log.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Told {
    Error,
    Warn,
    /// A line of no fault.
    Debug,
}

/// Warnings that tell of a state, which Streamline says again at every evaluation while it holds
/// ("Exceeded VRAM budget": 93 lines in one run). Every other warning is an event (a present
/// skipped is one frame), and each of its lines is said.
const STATES: [&str; 1] = ["Exceeded VRAM budget"];

/// Whether this Streamline warning is said now: `None` if not. An event always is (`Some(None)`);
/// a state at the first time and each power of two after, with the time it is (`Some(Some(n))`).
pub(crate) fn said(line: &str) -> Option<Option<u64>> {
    static SEEN: [AtomicU64; STATES.len()] = [const { AtomicU64::new(0) }; STATES.len()];
    let Some(state) = STATES.iter().position(|s| line.contains(s)) else {
        return Some(None);
    };
    let times = SEEN[state].fetch_add(1, Ordering::Relaxed) + 1;
    times.is_power_of_two().then_some(Some(times))
}

pub(crate) fn told(kind: u32, line: &str) -> Told {
    match kind {
        abi::LOG_ERROR => Told::Error,
        abi::LOG_WARN if HARMLESS.iter().any(|h| line.contains(h)) => Told::Debug,
        abi::LOG_WARN => Told::Warn,
        _ => Told::Debug,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_streamlines_real_faults_are_warnings() {
        assert_eq!(told(abi::LOG_WARN, "Ignoring plugin 'sl.dlss' since it is was not requested by the host"), Told::Debug);
        assert_eq!(told(abi::LOG_WARN, "Ignoring plugin 'sl.dlss_g' since it is was not requested by the host"), Told::Debug);
        assert_eq!(told(abi::LOG_WARN, "Out of order frame - will skip the present."), Told::Warn);
        assert_eq!(told(abi::LOG_ERROR, "Frame rate over 100.00ms, reseting frame timer"), Told::Error);
    }

    #[test]
    fn a_state_is_said_at_each_doubling_and_every_event_is_said() {
        let state = |time: u32| format!("[{time}us]a.cpp:1[f] Exceeded VRAM budget, stuttering can be expected");
        let told: Vec<Option<Option<u64>>> = (0..5).map(|t| said(&state(t))).collect();
        assert_eq!(told, [Some(Some(1)), Some(Some(2)), None, Some(Some(4)), None]);
        for _ in 0..5 {
            assert_eq!(said("Out of order frame - will skip the present."), Some(None));
        }
    }

    #[test]
    fn acquire_frame_token_rejects_errors_and_null() {
        unsafe extern "C" fn fail(_token: *mut *mut abi::FrameToken, _index: *const u32) -> i32 {
            21 // eErrorNotInitialized
        }
        unsafe extern "C" fn ok_null(token: *mut *mut abi::FrameToken, _index: *const u32) -> i32 {
            // SAFETY: caller provides writable out-pointer storage.
            unsafe { *token = std::ptr::null_mut() };
            0
        }
        assert_eq!(acquire_frame_token(fail, 1, None).err(), Some(abi::SlResult(21)));
        assert_eq!(acquire_frame_token(ok_null, 1, None).err(), Some(abi::SlResult::OK));
    }

    #[test]
    fn acquire_frame_token_tracks_waits_and_lets_go() {
        static DUMMY: AtomicU64 = AtomicU64::new(0);
        unsafe extern "C" fn ok_token(token: *mut *mut abi::FrameToken, index: *const u32) -> i32 {
            // SAFETY: caller provides writable out-pointer storage and a live index.
            unsafe {
                DUMMY.store(u64::from(*index), Ordering::Relaxed);
                *token = std::ptr::from_ref(&DUMMY).cast_mut().cast();
            }
            0
        }
        let waits = [AtomicU64::new(0), AtomicU64::new(0)];
        let token = acquire_frame_token(ok_token, 42, Some(&waits)).expect("token");
        assert!(!token.as_ptr().is_null());
        assert_eq!(DUMMY.load(Ordering::Relaxed), 42);
        let raw = token.let_go();
        assert!(!raw.is_null());
        assert!(waits[0].load(Ordering::Relaxed) >= waits[1].load(Ordering::Relaxed));
    }
}
