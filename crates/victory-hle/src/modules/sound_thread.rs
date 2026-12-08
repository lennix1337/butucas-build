//! Scheduling for threads known to produce or consume audio.

/// `VICTORY_SOUND_THREADS=1` (off by default): register the audio decoder and
/// callers of audio commands with Windows MMCSS. Do not infer sound threads
/// from their sleep patterns, pin cores, or raise ordinary thread priority.
#[cfg(windows)]
pub(super) fn register() {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("VICTORY_SOUND_THREADS").is_some_and(|v| v == "1")) {
        return;
    }
    // The registration belongs to the calling thread; keep it until that
    // thread exits, including when Windows refuses the first attempt.
    let _ = REGISTRATION.try_with(|_| ());
}

#[cfg(not(windows))]
pub(super) fn register() {}

#[cfg(windows)]
struct Registration(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Registration {
    fn new() -> Self {
        use windows_sys::Win32::System::Threading::{AvSetMmThreadCharacteristicsW, GetCurrentThreadId};
        let mut index = 0;
        // SAFETY: null-terminated task name and writable task index; this
        // registers only the calling thread.
        let handle = unsafe { AvSetMmThreadCharacteristicsW(windows_sys::w!("Pro Audio"), &mut index) };
        // SAFETY: queries the calling thread's id.
        let thread = unsafe { GetCurrentThreadId() };
        tracing::info!(thread, registered = !handle.is_null(), "audio thread multimedia scheduling");
        Self(handle)
    }
}

#[cfg(windows)]
impl Drop for Registration {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle was obtained on this same thread and has
            // not been reverted. Its thread-local owner is dropped once.
            unsafe { windows_sys::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.0) };
        }
    }
}

#[cfg(windows)]
thread_local! {
    static REGISTRATION: Registration = Registration::new();
}
