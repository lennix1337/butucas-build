//! Shared plumbing for every VIctory crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`title`]: what is known of one title, from files of the user's.
//! * [`errid`]: stable ids (the `id` field, `E-...`) of the logged errors and warnings.

pub mod config;
pub mod errid;
pub mod facts;
pub mod finals;
pub mod logging;
pub mod policy;
pub mod r2gap;
pub mod ring;
pub mod table_fill;
pub mod title;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};
pub mod pad;
