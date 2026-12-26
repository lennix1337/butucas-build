//! One frame's D3D12 work recorded and run again, to find out what it costs
//! the card and to try changes on it in seconds (docs/replay.md).
//!
//! [`record`] hooks the host's D3D12 objects (`hook`) and keeps what a frame
//! needs; `snap` writes one frame down; [`play`] runs it. `wire` is what a
//! capture holds, `rays` ray tracing, `pso` pipeline descriptions, `states` the states textures
//! are in, `edit` the experiments, `gpu` helpers, `leave` when a resident
//! replay (`play/resident.rs`) must give the card back.

#[cfg(feature = "diagnostics")]
mod edit;
#[cfg(feature = "diagnostics")]
mod gpu;
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
mod hook;
pub(crate) mod passes;
#[cfg(feature = "diagnostics")]
pub mod leave;
#[cfg(feature = "diagnostics")]
pub mod play;
#[cfg(feature = "diagnostics")]
mod pso;
#[cfg(feature = "diagnostics")]
mod psocache;
#[cfg(feature = "diagnostics")]
mod rays;
#[cfg(feature = "diagnostics")]
pub mod record;
#[cfg(feature = "diagnostics")]
mod snap;
#[cfg(feature = "diagnostics")]
pub(crate) use snap::note_list;
#[cfg(feature = "diagnostics")]
mod states;
#[cfg(feature = "diagnostics")]
mod wire;

/// The name of the argument clamp's pipeline, by which its passes are
/// recognised.
pub const CLAMP: &str = "victory: argument clamp";
/// The name of the pipeline that compares and hashes card buffers.
pub const COMPARE: &str = "victory: card compare";
