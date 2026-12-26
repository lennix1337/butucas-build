//! Runs a title's original x86-64 code natively, inside our process.
//!
//! Xbox Series X|S executables are x86-64 PE32+ images built for a Zen 2
//! CPU, so the machine code needs no translation. What differs is the
//! platform underneath, so the loader's job is to:
//!
//! 1. [`prepare()`] a lightly patched copy of the image (pure, portable): mark
//!    it as a DLL, remove its entry point and import directory, and detach
//!    its TLS callbacks, so the Windows loader maps it, relocates it,
//!    allocates its static TLS and registers its unwind tables, but runs
//!    none of its code and resolves none of its imports;
//! 2. load that copy as a real module (debuggers, profilers, crash dumps
//!    and stack walks all see it); this step is Windows-only;
//! 3. map the DLLs the title ships beside it the same way
//!    (`load_title_dlls`);
//! 4. bind every import ourselves through an [`ImportResolver`], our
//!    runtime (`victory-hle`), the host or the title's DLLs, and route
//!    anything unresolved to a generated stub that reports exactly what
//!    was called;
//! 5. initialise the title's DLLs, then run TLS callbacks and the entry
//!    point on a thread with the stack size the image asks for; from then
//!    on, pass every thread start and end on to the attached images.

#[cfg(windows)]
mod console_insn;
mod crash;
#[cfg(windows)]
mod fence_park;
mod pool_check;
#[cfg(windows)]
mod hooks;
#[cfg(windows)]
pub mod ownership_observer;
#[cfg(windows)]
pub mod cb_align;
#[cfg(windows)]
pub mod descriptor_sites;
pub mod frame_rate;
pub mod title_settings;
pub mod prepare;
pub(crate) mod publish;
pub mod resolve;
#[cfg(all(windows, feature = "diagnostics"))]
mod profile;
#[cfg(all(windows, feature = "diagnostics"))]
mod stacks;
#[cfg(windows)]
mod threads;
#[cfg(windows)]
mod thunks;
#[cfg(windows)]
mod tls;
#[cfg(windows)]
pub mod title_detour;
#[cfg(windows)]
pub mod node_lock;
// Patches and detours for more recording threads (`VICTORY_SUBRENDER_WORKERS`), ported from the fork
// CNF-Larp (NOTICE.md).
#[cfg(windows)]
mod after;
#[cfg(windows)]
mod detour;
#[cfg(windows)]
mod relocate;
#[cfg(windows)]
mod replay;
#[cfg(windows)]
pub mod title_pools;
#[cfg(windows)]
pub mod write_sites;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use after::call_after;
#[cfg(windows)]
pub use detour::{DetourError, call_site, call_stub, detour, patch};
#[cfg(windows)]
pub use relocate::{MoveError, Moved, function_ends, move_data};
#[cfg(windows)]
pub use replay::{MAX_ADDED, detour_found, detourable, replay_bytes, replay_dirty, replay_for, replay_install, replayed};
#[cfg(windows)]
pub use hooks::{on_placed, place_hooked};
pub use tls::title_tls_index;
#[cfg(windows)]
pub use crash::{
    also_on_crash, locate, log_crash, log_crashes_to, name_image, note_title_output, report_crashes,
    report_unhandled,
};
#[cfg(all(windows, feature = "diagnostics"))]
pub use crash::save_on_crash;
pub use prepare::{PrepareError, PreparedImage, prepare};
pub use resolve::{ImportResolver, Provenance, Resolution};
#[cfg(all(windows, feature = "diagnostics"))]
pub use stacks::{dump_stacks, dump_stacks_on_schedule};
#[cfg(all(windows, feature = "diagnostics"))]
pub use profile::profile_on_schedule;
#[cfg(windows)]
pub use fence_park::set_gate as set_fence_park_gate;
#[cfg(windows)]
pub use threads::disable_thread_calls;
#[cfg(windows)]
pub use thunks::{UnimplementedPolicy, unimplemented_call_count};
#[cfg(windows)]
pub use windows::{
    BindReport, LoadedImage, MissingImport, WithTitleDlls, load, load_title_dll, load_title_dlls,
};

/// The flat file name of a title DLL, accepting only leading current-directory
/// components. Used for mapping, binding and missing-package diagnostics.
#[must_use]
pub fn title_dll_name(mut name: &str) -> Option<&str> {
    while let Some(rest) = name.strip_prefix("./").or_else(|| name.strip_prefix(".\\")) {
        name = rest;
    }
    if name.is_empty() || name == "." || name == ".." || name.ends_with(['.', ' '])
        || name.bytes().any(|b| matches!(b, b'/' | b'\\' | b':' | 0))
    {
        return None;
    }
    Some(name)
}

/// `DLL_PROCESS_ATTACH`, for TLS callbacks.
pub const DLL_PROCESS_ATTACH: u32 = 1;
/// `DLL_PROCESS_DETACH`.
pub const DLL_PROCESS_DETACH: u32 = 0;

#[cfg(test)]
mod title_dll_name_tests {
    use super::title_dll_name;

    #[test]
    fn title_names_are_flat_and_current_directory_aliases_collapse() {
        assert_eq!(title_dll_name("Bink2Scarlett.dll"), Some("Bink2Scarlett.dll"));
        assert_eq!(title_dll_name("./.\\own.dll"), Some("own.dll"));
        for name in ["", ".", "..", "./", "../a.dll", "..\\a.dll", "sub/a.dll",
            "sub\\a.dll", "/a.dll", "\\a.dll", "C:a.dll", "a.dll:stream",
            "a.dll.", "a.dll ", "a\0.dll"] {
            assert_eq!(title_dll_name(name), None, "{name:?}");
        }
    }
}
