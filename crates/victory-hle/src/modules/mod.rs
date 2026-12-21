//! Implementations, one module per area of the console API.
//!
//! Adding an API: write an `extern "system"` function named exactly like
//! the import, then list it with `hle_export!` in the module's `module()`.
//! Run `victory census` over your titles to see what is still missing.
//!
//! Planned areas (driven by census results, not by completeness):
//! `file` (package paths), `thread` (TLS callbacks for title threads),
//! `xaudio2`, `xstore` stubs.

#[cfg(windows)]
pub mod apu;
pub mod audio;
pub mod bink;
#[cfg(windows)]
pub mod bvh_builder;
pub mod d3d12x;
pub mod display;
pub mod dsp;
#[cfg(windows)]
pub mod dstorage;
#[cfg(windows)]
pub mod fidelityfx;
#[cfg(windows)]
pub(super) mod fidelityfx_abi;
#[cfg(windows)]
pub mod fidelityfx_ngx;
#[cfg(windows)]
pub mod files;
pub mod gameinput;
pub mod kernel;
#[cfg(windows)]
pub mod lifecycle;
#[cfg(windows)]
pub mod media;
#[cfg(windows)]
pub mod net;
#[cfg(windows)]
pub mod pager;
#[cfg(windows)]
pub mod placement;
pub mod rpcrt4;
#[cfg(all(windows, feature = "diagnostics"))]
pub mod sleep_watch;
mod sound_thread;
pub mod speech;
pub mod storage;
pub mod stream_band;
pub mod xasync;
pub mod xg;
pub mod xgame;
pub mod xgameruntime;
pub mod xgamesave;
pub mod xgameui;
#[cfg(windows)]
pub mod xmem;
pub mod xnetworking;
pub mod xpackage;
pub mod xstore;
pub mod xsystem;
pub mod xuser;

use crate::HleModule;

pub(crate) fn all() -> Vec<HleModule> {
    let mut all = vec![
        kernel::module(),
        xgameruntime::module(),
        gameinput::module(),
        d3d12x::module(),
        audio::module(),
        dsp::module(),
        xg::module(),
    ];
    #[cfg(windows)]
    all.push(apu::module());
    #[cfg(windows)]
    all.push(media::module());
    #[cfg(windows)]
    all.push(dstorage::module());
    #[cfg(windows)]
    all.push(files::module());
    #[cfg(windows)]
    all.push(lifecycle::module());
    #[cfg(windows)]
    all.push(net::module());
    all.push(rpcrt4::module());
    // The title's `CreateThread`, only with `VICTORY_PLACEMENT` set (the import is bound once).
    #[cfg(windows)]
    if placement::serving() {
        all.push(placement::module());
    }
    #[cfg(windows)]
    all.push(xmem::module());
    #[cfg(windows)]
    all.push(xsystem::module());
    // Only with `VICTORY_DLSS=ngx` and DLSS there: else the title's own
    // FidelityFX DLLs serve these imports.
    #[cfg(windows)]
    if fidelityfx_ngx::serving() {
        all.push(fidelityfx_ngx::module());
    }
    // The live switch of the loader's hook of the title's fence wait (`VICTORY_FENCE_PARK`).
    #[cfg(windows)]
    victory_loader::set_fence_park_gate(victory_gpu::fence_park);
    // The flight recorder's rings go beside the crash files.
    #[cfg(windows)]
    victory_loader::also_on_crash(victory_gpu::flight::dump_crash);
    // The title's `Sleep`, timed by caller, only when asked for (the import
    // is bound once, so this is a load-time switch).
    #[cfg(all(windows, feature = "diagnostics"))]
    if sleep_watch::serving() {
        all.push(sleep_watch::module());
    }
    all
}
