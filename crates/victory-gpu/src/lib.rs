//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

#[cfg(all(windows, feature = "diagnostics"))]
mod announce;
#[cfg(feature = "aftermath")]
mod aftermath;
#[cfg(windows)]
mod ambient;
#[cfg(feature = "ab")]
mod burn;
#[cfg(windows)]
mod aspect;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(windows)]
mod compose;
pub mod console;
// Ported from the fork CNF-Larp: the card memory budget of the mip handles (`VICTORY_STREAM_PAGER`).
#[cfg(windows)]
#[allow(dead_code)]
mod cardmem;
// Ported from the fork CNF-Larp: the mip handles' host textures cut from the pool (`VICTORY_STREAM_PAGER`).
#[cfg(windows)]
#[allow(dead_code)]
mod texheap;
// The card-only mip levels under handles (with `VICTORY_STREAM_PAGER`), ported from the
// fork CNF-Larp, and the registry of their host textures.
#[cfg(windows)]
pub mod mips;
#[cfg(windows)]
mod texevents;
#[cfg(all(windows, feature = "diagnostics"))]
mod census;
#[cfg(all(windows, feature = "diagnostics"))]
mod origin;
pub mod native_r2;
#[cfg(windows)]
pub mod present_backend;
#[cfg(windows)]
pub mod title_memory;
#[cfg(all(windows, feature = "diagnostics"))]
mod copystat;
#[cfg(windows)]
mod copyskip;
#[cfg(windows)]
pub mod memcensus;
#[cfg(windows)]
mod declare;
#[cfg(all(windows, feature = "diagnostics"))]
mod faultbook;
#[cfg(windows)]
mod cores;
pub mod cpus;
#[cfg(windows)]
pub use cores::{on_frame_thread, read_title_bytes, register_off_chain_thread, split_cpu_sets, split_mask};
#[cfg(windows)]
mod recorders;
mod title_split;
#[cfg(windows)]
pub use recorders::{note_pinned as note_pinned_thread, note_thread as note_title_thread, wanted as title_record_wanted, wide_named as title_wide_named};
#[cfg(windows)]
mod placement;
pub mod descriptor;
pub mod device;
#[cfg(windows)]
pub mod dlss;
#[cfg(windows)]
pub mod native_reflex;
#[cfg(windows)]
mod draw;
pub mod dxgi;
#[cfg(windows)]
pub mod monitor;
#[cfg(windows)]
pub mod external;
#[cfg(windows)]
pub mod fg;
#[cfg(windows)]
pub mod xess;
#[cfg(windows)]
mod fg_cam;
pub mod fence;
pub mod frame;
mod freeze;
#[cfg(windows)]
mod frames;
#[cfg(all(windows, feature = "diagnostics"))]
mod book;
pub mod hdr;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod hot;
/// The F1 settings menu is shown (`host/menu.rs`): the title gets no keyboard meanwhile
/// (read by the input module).
pub static SETTINGS_MENU_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The keys of the keyboard's stand-in gamepad, which the F1 menu changes.
pub mod keybinds;
#[cfg(windows)]
mod indirect;
#[cfg(windows)]
mod inplace;
#[cfg(windows)]
mod keyicons;
#[cfg(windows)]
mod prompts;
#[cfg(windows)]
pub use keyicons::set_mouse as set_mouse_prompts;
#[cfg(windows)]
pub use prompts::{Device as PromptDevice, set_device as set_prompt_device};
pub use prompts::movie_installed as set_prompt_movie_installed;
#[cfg(windows)]
mod port;
#[cfg(windows)]
mod port_cbv;
#[cfg(windows)]
pub mod port_descriptors;
#[cfg(windows)]
mod port_journal;
#[cfg(windows)]
mod land;
#[cfg(windows)]
mod light;
#[cfg(windows)]
mod lazy;
#[cfg(windows)]
mod marks;
pub mod list;
#[cfg(windows)]
pub mod loading;
pub mod object;
pub mod pipeline;
#[cfg(windows)]
mod picked;
#[cfg(windows)]
mod pool;
#[cfg(all(windows, feature = "diagnostics"))]
mod popwatch;
#[cfg(windows)]
pub mod photo;
#[cfg(windows)]
mod primitive;
#[cfg(windows)]
pub mod quality;
pub mod query;
pub mod queue;
#[cfg(all(windows, feature = "diagnostics"))]
pub mod replay;
#[cfg(windows)]
mod residency;
pub mod resource;
pub mod root;
#[cfg(windows)]
mod safecopy;
#[cfg(windows)]
mod rt;
#[cfg(windows)]
pub use rt::{CopyWitness, copy_witness_status, take_copy_witness};
#[cfg(windows)]
pub mod bvh;
#[cfg(windows)]
mod rt_deps;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
pub mod shader_cache;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod shadow;
// Ported from the fork CNF-Larp; reserved buffers (the pieces' and ray tracing's) and their heaps.
#[cfg(windows)]
#[allow(dead_code)]
mod heaps;
#[cfg(windows)]
#[allow(dead_code)]
mod hostmem;
#[cfg(windows)]
#[allow(dead_code)]
mod sparse;
#[cfg(windows)]
pub mod pieces;
mod sharded;
#[cfg(windows)]
mod slowmake;
#[cfg(windows)]
mod tiles;
#[cfg(windows)]
pub mod title_races;
#[cfg(windows)]
pub mod sunlight;
#[cfg(windows)]
pub mod capacities;
#[cfg(windows)]
pub mod copyback;
#[cfg(windows)]
pub mod video_planes;
#[cfg(windows)]
pub mod title_tables;
pub mod signature;
#[cfg(windows)]
pub mod streamline;
mod switch;
#[cfg(windows)]
mod table_fill;
#[cfg(all(windows, feature = "ab"))]
mod ab;
#[cfg(windows)]
mod tdr;
#[cfg(windows)]
mod texture;
#[cfg(windows)]
mod texture_tables;
pub mod timeline;
#[cfg(windows)]
pub mod flight;
#[cfg(windows)]
pub mod fast_wait;
#[cfg(windows)]
pub mod titlewrite;
#[cfg(windows)]
mod upload;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod heapfeed;
#[cfg(windows)]
pub mod heap_events;
#[cfg(windows)]
mod dirty;
mod finals;
mod fresh;
#[cfg(windows)]
mod texback;

#[cfg(windows)]
pub use host::on_failure;

/// Whether `switch` is on now, if it is one of those `VICTORY_AB` turns on and
/// off while the title runs (`ab`).
#[cfg(all(windows, feature = "ab"))]
pub fn switched(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

/// What the frame is at (`copystat::phase`), for the sampling profiler.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    copystat::phase()
}

/// Whether `VICTORY_FENCE_PARK` is on now (live with `VICTORY_AB`): the loader's hook of the title's fence
/// wait parks on the fence's value while it is.
#[cfg(windows)]
pub fn fence_park() -> bool {
    let on = crate::asked_for!("VICTORY_FENCE_PARK");
    if on {
        crate::tally!("fence_park.waits_asked");
    }
    on
}

/// Frames the title has begun (its frame waits that ended), for logs.
pub fn frames_begun() -> u64 {
    frame::current()
}
