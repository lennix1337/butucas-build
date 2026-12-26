//! `xlate`: `victory replay --retranslate` without the program around it (see the library's head). Its name
//! does not start with `victory`, so that it never stands in the card's line: it touches no card.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

// Translation is mostly small allocations from every processor: the process heap makes it take much longer.
#[global_allocator]
static HEAP: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Translate a recorded frame's title shaders into a folder `victory replay --shaders` takes. The
/// translator's `VICTORY_*` switches are read from the environment; `VICTORY_HOST_NVIDIA=1` for NVIDIA.
#[derive(Parser)]
struct Args {
    /// The capture (its `capture-<n>` folder, or the folder that holds it).
    capture: PathBuf,
    /// Where the `<hash>.dxil` go.
    into: PathBuf,
    /// Only these exact title shader hashes; none: every program of the frame.
    hashes: Vec<String>,
    /// The view heap's null slot, as the capture's shaders have it.
    #[arg(long, default_value_t = 0)]
    view_limit: u32,
    /// Where raw twins of views start (0: none).
    #[arg(long, default_value_t = 0)]
    raw_views: u32,
    /// The heap slot of the index buffer of tables (0: tables are slots).
    #[arg(long, default_value_t = 0)]
    index_tables: u32,
}

fn main() -> Result<()> {
    let a = Args::parse();
    victory_core::ensure_outside_repo(&a.into)?;
    victory_xlate::retranslate(&a.capture, &a.into, a.view_limit, a.raw_views, a.index_tables, &a.hashes)
}
