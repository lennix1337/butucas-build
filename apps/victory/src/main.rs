//! `victory`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

/// Rust's own allocations go through mimalloc (feature `mimalloc`) instead of the process heap, which the
/// title's threads and the drivers share: the submitting thread grows vectors on every submission. Not
/// a `diagnostics` build: its counting allocator in `victory-gpu` is the global allocator there.
#[cfg(all(feature = "mimalloc", not(feature = "diagnostics")))]
#[global_allocator]
static HEAP: victory_hle::memcensus::Watch<mimalloc::MiMalloc> = victory_hle::memcensus::Watch(mimalloc::MiMalloc);

/// Process counters and mimalloc's own OS reservation/commit accounting for
/// `VICTORY_MEM_CENSUS=1`. These are distinct, overlapping quantities.
#[cfg(all(feature = "mimalloc", not(feature = "diagnostics")))]
fn heap_probe() -> String {
    // libmimalloc-sys 0.1.49, mimalloc v3, mimalloc-stats.h (MI_STAT_VERSION
    // 5). The unused suffix is 535 words of other counters and size bins.
    // The API checks both size and version before copying the structure.
    #[repr(C)]
    struct StatCount {
        total: i64,
        peak: i64,
        current: i64,
    }
    #[repr(C)]
    struct Stats {
        size: usize,
        version: usize,
        pages: StatCount,
        reserved: StatCount,
        committed: StatCount,
        rest: [u64; 535],
    }
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<Stats>() == 4368);
    #[repr(C)]
    struct SubprocessId {
        id: *mut std::ffi::c_void,
    }
    unsafe extern "C" {
        fn mi_process_info(
            elapsed: *mut usize,
            user: *mut usize,
            system: *mut usize,
            rss: *mut usize,
            peak_rss: *mut usize,
            commit: *mut usize,
            peak_commit: *mut usize,
            faults: *mut usize,
        );
        fn mi_subproc_main() -> SubprocessId;
        fn mi_subproc_stats_get_exclusive(subprocess: SubprocessId, stats: *mut Stats) -> bool;
    }
    let mut v = [0usize; 8];
    let p = v.as_mut_ptr();
    // SAFETY: eight words for the eight outputs; the function only writes them.
    unsafe { mi_process_info(p, p.add(1), p.add(2), p.add(3), p.add(4), p.add(5), p.add(6), p.add(7)) };
    let mut text = format!(
        "whole process: {} MB resident ({} MB at the peak), {} MB committed ({} MB at the peak), {} page faults",
        v[3] >> 20,
        v[4] >> 20,
        v[5] >> 20,
        v[6] >> 20,
        v[7]
    );
    // The OS allocation paths update reserved/committed in the subprocess
    // stats directly, even with MI_STAT=0 in release. The exclusive getter
    // copies those counters without visiting heaps or merging/resetting the
    // calling thread's stats. This is a non-atomic accounting sample, not
    // live allocation bytes, and cannot by itself identify reclaimable pages.
    // SAFETY: Stats is plain integer data, with the v5 header initialized.
    let mut stats: Stats = unsafe { std::mem::zeroed() };
    stats.size = size_of::<Stats>();
    stats.version = 5;
    // SAFETY: both functions are the public v3 API; the main subprocess
    // remains alive, and the getter validates the caller's layout header.
    let ok = unsafe { mi_subproc_stats_get_exclusive(mi_subproc_main(), &raw mut stats) };
    use std::fmt::Write;
    if ok {
        let _ = write!(text, "; mimalloc main subprocess: reserved_bytes={} committed_bytes={} reserved_peak_bytes={} committed_peak_bytes={} snapshot=non_atomic", stats.reserved.current, stats.committed.current, stats.reserved.peak, stats.committed.peak);
    } else {
        text.push_str("; mimalloc main subprocess stats unavailable (ABI size/version check)");
    }
    text
}

/// Only tests whether mimalloc registered the page of an arbitrary address; no live-block or
/// whole-reservation ownership is implied. The probe is used only with `VICTORY_MEM_CENSUS=1`.
#[cfg(all(feature = "mimalloc", not(feature = "diagnostics"), windows))]
fn mimalloc_page_probe(address: usize) -> bool {
    // mimalloc v3 exports this with its static C allocator; the Rust `extended` feature is not enabled.
    unsafe extern "C" {
        fn mi_is_in_heap_region(p: *const std::ffi::c_void) -> bool;
    }
    // SAFETY: mimalloc v3 checks its own page map and accepts an arbitrary address without reading it.
    unsafe { mi_is_in_heap_region(address as *const std::ffi::c_void) }
}

#[cfg(all(test, windows, feature = "mimalloc", not(feature = "diagnostics")))]
mod mimalloc_page_probe_tests {
    use super::mimalloc_page_probe;
    use std::ffi::c_void;

    const MEM_RESERVE: u32 = 0x2000;
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32;
    }

    struct Reservation(*mut c_void);

    impl Drop for Reservation {
        fn drop(&mut self) {
            // SAFETY: this is the base of the one reservation made by VirtualAlloc below.
            let _ = unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn live_mimalloc_vec_and_external_private_reservation_are_distinct() {
        let live = vec![7u8; 2 << 20];
        assert!(mimalloc_page_probe(live.as_ptr() as usize));

        // Reserve 1 GiB of virtual addresses, but commit only 1 MiB.
        // SAFETY: the OS chooses an address; no memory is accessed until MEM_COMMIT succeeds.
        let address = unsafe { VirtualAlloc(std::ptr::null_mut(), 1 << 30, MEM_RESERVE, PAGE_READWRITE) };
        assert!(!address.is_null(), "VirtualAlloc reserve failed: {}", std::io::Error::last_os_error());
        let _reservation = Reservation(address);
        // SAFETY: commit within the reservation just made.
        let committed = unsafe { VirtualAlloc(address, 1 << 20, MEM_COMMIT, PAGE_READWRITE) };
        assert_eq!(committed, address, "VirtualAlloc commit failed: {}", std::io::Error::last_os_error());
        // SAFETY: the first and last bytes lie within the 1 MiB committed region.
        unsafe {
            *(committed as *mut u8) = 1;
            *((committed as *mut u8).add((1 << 20) - 1)) = 2;
        }
        assert!(!mimalloc_page_probe(committed as usize));
        assert!(!mimalloc_page_probe((committed as usize) + (1 << 20) - 1));
        std::hint::black_box(live);
    }
}

#[cfg(all(windows, target_env = "msvc", feature = "agility"))]
mod agility;
mod census;
mod inspect;
#[cfg(windows)]
#[cfg(windows)]
mod pieces;
mod play;
mod ps5_pro;
#[cfg(windows)]
mod mips;
#[cfg(windows)]
mod port_hooks;
#[cfg(all(windows, feature = "diagnostics"))]
mod replay;
#[cfg(all(windows, feature = "diagnostics"))]
mod serve;
mod run;
#[cfg(windows)]
mod record_room;
#[cfg(windows)]
mod subrender;
mod shader;
mod title_check;
#[cfg(windows)]
mod smooth_motion;
mod translate;
mod walks;
#[cfg(windows)]
mod upscale;
#[cfg(windows)]
mod warm;
#[cfg(windows)]
mod driver_store;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
pub(crate) use victory_xlate::default_paths;

#[derive(Parser)]
#[command(
    name = "victory",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the configured
    /// game and test-title directories.
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found.
        #[arg(long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`VICTORY_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
        /// Warm the run's shader cache: a file of shader hashes (the 16
        /// hex digits a run's log names a shader by, anywhere in a line);
        /// the containers with those hashes are translated into the
        /// cache and nothing else is done. Set `VICTORY_HOST_WAVE` and
        /// `VICTORY_VIEW_LIMIT` to what the run's log says of the host.
        #[arg(long)]
        warm: Option<PathBuf>,
    },
    /// Translate every shader found (as `translate` finds them) into the
    /// shader cache, so that no run has to: a few minutes, once per change
    /// of the translator.
    Shaders {
        paths: Vec<PathBuf>,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
    },
    /// Make the host pipelines of every pipeline the title ever created
    /// (runs with `VICTORY_PIPELINE_BOOK=1` write them down), so that the
    /// driver's cache on disk has them before a run needs one: once per driver,
    /// and those a change of the translator changed. Goes on where it was stopped.
    #[cfg(windows)]
    Warm {
        /// Threads that make pipelines (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
        /// At most this many pipelines.
        #[arg(long)]
        limit: Option<usize>,
        /// Those made before too.
        #[arg(long)]
        again: bool,
        /// Only the pipelines earlier runs drew with.
        #[arg(long)]
        used: bool,
        /// Print a no-host line with the fingerprint and pipeline key for each refusal.
        #[arg(long)]
        list_no_host: bool,
        /// (What the processes it starts are given: make the pipelines whose
        /// numbers come on the standard input.)
        #[arg(long, hide = true)]
        worker: bool,
    },
    /// Preload: `shaders` and then `warm` over the title's folder, and the
    /// pipelines a run makes while it loads stored in the pipeline library
    /// the runs start with; what they say is shown as they go (the F1 menu's "PRELOAD SHADERS" has the
    /// launcher do this before the title starts). A while, maybe long on
    /// slower hardware; an update of the translator or the driver needs it
    /// again. Stopped, it goes on where it was the next time.
    #[cfg(windows)]
    Preload {
        /// The title's folder (default: the configured game folder).
        paths: Vec<PathBuf>,
        /// Nothing when a preload already finished under this translator,
        /// its settings, the driver and this program (`Play-VIctory.cmd`
        /// asks so before every start).
        #[arg(long)]
        if_needed: bool,
        /// Load the known compute PSOs from immutable driver library segments.
        /// A missing or refused PSO is reported, never compiled or stored.
        #[arg(long, conflicts_with = "if_needed")]
        verify_library: bool,
        /// Reconcile known PSOs with the persisted library without scanning the title.
        /// Does not certify shader preload readiness; missing PSOs may be built.
        #[arg(long, conflicts_with_all = ["if_needed", "verify_library", "paths"])]
        library_only: bool,
        /// Probe explicit critical compute PSOs using the bounded live policy.
        #[arg(long, conflicts_with_all = ["if_needed", "verify_library", "library_only", "paths"])]
        runtime_critical: bool,
    },
    /// Play: the title with this fork's settings, as a start with no
    /// command at all does (a double click on the program beside the
    /// title's executable). F1 in the game is the settings
    /// menu, F3 the stats panel.
    #[cfg(windows)]
    Play(play::Play),
    /// Fetch NVIDIA's DLSS and frame generation files from NVIDIA's GitHub
    /// (about 70 MB) to where `play` looks for them.
    #[cfg(windows)]
    GetDlss,
    /// Turn NVIDIA Smooth Motion (the driver's frame generation, RTX 40 and
    /// 50 series, Direct3D 12) on or off for victory.exe in the driver's own
    /// settings (NVAPI), or show them. Never applied by `play` or by default:
    /// `on` stays in the driver until `off`, which deletes the two settings
    /// again (the driver's default). Needs the NVIDIA driver.
    #[cfg(windows)]
    SmoothMotion {
        #[arg(value_enum)]
        action: smooth_motion::Action,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Run a captured frame's GPU work again (diagnostics builds; see
    /// docs/replay.md).
    #[cfg(all(windows, feature = "diagnostics"))]
    Replay(Box<replay::Replay>),
    /// Show the resolved configuration and check it.
    Config,
    /// Check the title facts and compression tables in use against the executable, without starting the title.
    CheckTitle {
        /// The executable. A folder before it, which earlier launchers give, is accepted and not read.
        #[arg(required = true, num_args = 1..=2, value_name = "EXE")]
        paths: Vec<PathBuf>,
    },
    /// Verify this binary contains the native Frame Warp qualification path.
    /// Does not initialize the GPU or certify gameplay support.
    #[cfg(all(windows, feature = "diagnostics"))]
    FrameWarpCapability,
    /// Check NVIDIA Streamline, DLSS and DLSS Frame Generation on this PC
    /// without the title (`VICTORY_STREAMLINE_DIR`, `VICTORY_DLSS_MODE`,
    /// `VICTORY_DLSS_PRESET`): what loads and what this GPU supports; with
    /// --device, the host device handed over and DLSS run three times on
    /// stand-in textures; with --present too, three seconds of presents with
    /// frame generation in a window of ours.
    #[cfg(windows)]
    UpscalerCheck {
        /// The output size, `<width>x<height>`.
        #[arg(long, default_value = "2560x1440")]
        output: String,
        /// Make the host device and run DLSS on it.
        #[arg(long)]
        device: bool,
        /// Present for three seconds with frame generation (with --device).
        #[arg(long)]
        present: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
    /// Series X, with the detail of a PS5 Pro quality profile written to the title's settings (`ps5_pro`).
    #[value(name = "ps5-pro")]
    Ps5Pro,
}

impl Console {
    /// The Series X render path (the console the title sees is the same for both).
    fn series_x(self) -> bool {
        !matches!(self, Console::SeriesS)
    }
}

/// Feature `pgo` (built with `-Cprofile-generate` by scripts/pgo.sh): the counters go to their file every
/// 20 s, because a captured game is stopped from outside and the runtime only writes them at exit.
#[cfg(feature = "pgo")]
fn write_profile() {
    unsafe extern "C" {
        fn __llvm_profile_write_file() -> i32;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(20));
        // SAFETY: the profile runtime's own call, linked in by `-Cprofile-generate`; it takes no arguments.
        unsafe { __llvm_profile_write_file() };
    });
}

/// Identify the actual running binary even if a release label is unchanged.
/// No executable path or account/host name goes into the header.
fn run_header() -> String {
    let binary = (|| -> std::io::Result<_> {
        let file = std::fs::File::open(std::env::current_exe()?)?;
        let bytes = file.metadata()?.len();
        let mut hash = blake3::Hasher::new();
        hash.update_reader(file)?;
        Ok(format!("{bytes} bytes, BLAKE3 {}", hash.finalize().to_hex()))
    })().unwrap_or_else(|_| "binary fingerprint unavailable".into());
    let processors = std::thread::available_parallelism().map_or(0, |n| n.get());
    format!("victory        {} ({binary})\nsystem         {} {}, {processors} available logical processors", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH)
}

#[cfg(windows)]
fn write_capture_preload_receipt(path: &std::ffi::OsStr, ready: bool) -> Result<()> {
    use std::io::Write;
    anyhow::ensure!(ready, "capture preload readiness is not certified");
    // The capture owns a new directory. Never replace an old receipt.
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(b"VICTORY_PRELOAD_READY_V1\n")?;
    file.sync_all()?;
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn capture_preload_receipt_requires_readiness_and_fresh_path() {
    let dir = std::env::temp_dir().join(format!("victory-capture-preload-{}-{}",
        std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("receipt.txt");
    assert!(write_capture_preload_receipt(path.as_os_str(), false).is_err());
    assert!(!path.exists());
    write_capture_preload_receipt(path.as_os_str(), true).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"VICTORY_PRELOAD_READY_V1\n");
    assert!(write_capture_preload_receipt(path.as_os_str(), true).is_err());
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}

/// Freed heap pages go back to Windows after 200 ms instead of mimalloc v3's 1000, and the pages of a
/// new block are committed as they are used, not all at once: less commit held for the same live data.
/// From VODKA ec760fe (GPL-3.0-or-later), which had it from DarlingLucia 03ad2d8. The numbers are places
/// in `mi_option_e` of the v3 header that the pinned libmimalloc-sys 0.1.49 builds; look again when the
/// pin moves. These are defaults only: `MIMALLOC_PURGE_DELAY=1000` and `MIMALLOC_PAGE_COMMIT_ON_DEMAND=0`
/// in the environment still win, and give the old behaviour back.
#[cfg(all(feature = "mimalloc", not(feature = "diagnostics"), windows))]
fn tune_allocator() {
    const PURGE_DELAY: i32 = 15;
    const PAGE_COMMIT_ON_DEMAND: i32 = 40;
    unsafe extern "C" {
        fn mi_option_set_default(option: i32, value: std::ffi::c_long);
    }
    // SAFETY: writes mimalloc's own option table, at two places valid in the pinned version.
    unsafe {
        mi_option_set_default(PURGE_DELAY, 200);
        mi_option_set_default(PAGE_COMMIT_ON_DEMAND, 1);
    }
}

fn main() -> Result<()> {
    #[cfg(all(feature = "mimalloc", not(feature = "diagnostics"), windows))]
    {
        tune_allocator();
        victory_hle::memcensus::start();
        victory_hle::memcensus::set_heap_probe(heap_probe);
        victory_hle::memcensus::set_heap_region_probe(mimalloc_page_probe);
    }
    #[cfg(feature = "pgo")]
    write_profile();
    // The audio recorder `run` starts for `VICTORY_AUDIO_CAPTURE`.
    #[cfg(all(windows, feature = "diagnostics"))]
    if std::env::var_os("VICTORY_AUDIO_CAPTURE").is_some() {
        victory_core::logging::init("info");
        if victory_hle::modules::audio::capture::child() {
            return Ok(());
        }
    }
    // Before any device: the driver's store of this program stays uncompressed.
    #[cfg(windows)]
    if !driver_store::keep_plain() {
        eprintln!("Windows' store of pipelines is not as expected: it stays compressed and slow to read.");
    }
    // Started with nothing after its name (a double click): play.
    let bare = std::env::args_os().len() == 1;
    let cli = if bare && cfg!(windows) { Cli::parse_from(["victory", "play"]) } else { Cli::parse() };
    // Play puts its settings into the environment and names its log file
    // before anything else is set up.
    #[cfg(windows)]
    if let Command::Play(options) = &cli.command {
        // (Read before `prepare` clears the `VICTORY_...` variables: the menu's restart sets it.)
        let preload = options.preload || std::env::var_os("VICTORY_PRELOAD").is_some_and(|v| v == "1");
        let auto_preload = std::env::var_os("VICTORY_PRELOAD_AUTO").is_none_or(|v| v != "0");
        let done = play::prepare(options).and_then(|ready| {
            if preload || auto_preload {
                play::preload(&ready.exe, !preload);
            }
            victory_core::logging::init_with_header("info", &run_header());
            // (After the log starts, to be seen in it; the mask also moves the threads that exist.)
            victory_gpu::cpus::limit_from_env();
            let console = if ready.series_s { Console::SeriesS } else if ready.ps5_pro { Console::Ps5Pro } else { Console::SeriesX };
            run::run(&ready.exe, Unimplemented::Trap, false, true, console)
        });
        if let Err(e) = &done
            && bare
        {
            eprintln!("Error: {e:#}");
            play::hold_window();
        }
        return done;
    }
    if matches!(&cli.command, Command::Run { execute: true, .. }) {
        victory_core::logging::init_with_header("info", &run_header());
    } else {
        victory_core::logging::init("info");
    }
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => shader::run(paths, verbose || disasm, disasm),
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
            warm,
        } => {
            // `VICTORY_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
            if let Some(n) = std::env::var("VICTORY_VIEW_LIMIT").ok().and_then(|v| v.trim().parse().ok()) {
                victory_shader::emit::set_view_heap_limit(n);
            }
            // `VICTORY_INDEX_TABLES=<heap slot>`: translate tables as `VICTORY_NATIVE_DRAW` does
            if let Some(n) = std::env::var("VICTORY_INDEX_TABLES").ok().and_then(|v| v.parse().ok()) {
                victory_shader::emit::set_index_tables(n);
            }
            if let Some(file) = warm {
                translate::configure_host(0, false);
                return translate::warm(paths, &file, jobs);
            }
            translate::run(paths, validate, pipelines, list, jobs)
        }
        Command::Shaders { paths, jobs } => translate::precompile(paths, jobs),
        #[cfg(windows)]
        Command::Warm { jobs, limit, again, used, list_no_host, worker } => {
            if !worker { warm::reserve_library()?; }
            warm::run(jobs, limit, again, used, list_no_host, worker).map(|_| ())
        }
        #[cfg(windows)]
        Command::Preload { paths, if_needed, verify_library, library_only, runtime_critical } => {
            if runtime_critical {
                anyhow::ensure!(!victory_gpu::bvh::on(),
                    "runtime-critical is a standalone probe without the title's RT host hooks; use actual startup for this mode");
                let cfg = victory_core::Config::load()?;
                victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
                let ((loaded, requested), (retained, graphics_requested)) = victory_gpu::pipeline::prepare_critical();
                println!("critical compute: {loaded}/{requested} PSOs retained in this standalone probe");
                if graphics_requested != 0 {
                    println!("critical graphics: {retained}/{graphics_requested} PSOs retained in this standalone probe");
                }
                anyhow::ensure!((requested != 0 || graphics_requested != 0) && loaded == requested
                    && retained == graphics_requested, "critical live preparation incomplete");
                return Ok(());
            }
            warm::reserve_library()?;
            if verify_library {
                anyhow::ensure!(warm::verify_compute_library()?, "compute pipeline library verification incomplete");
                return Ok(());
            }
            if library_only {
                anyhow::ensure!(warm::into_library(None)?, "pipeline library reconciliation incomplete");
                return Ok(());
            }
            let preload_all = std::env::var_os("VICTORY_PRELOAD_ALL").is_some_and(|v| v == "1");
            // A capture may require an explicit receipt from this invocation,
            // rather than treating the player's best-effort exit 0 as proof.
            let capture_receipt = std::env::var_os("VICTORY_PRELOAD_READY_RECEIPT");
            let (mut shaders_ready, pipelines_ready) = if if_needed { warm::preload_status(preload_all)? } else { (false, false) };
            // (the record of the title's walking programs holds for the files it was made over:
            // a new version of the title is read again)
            if !walks::recorded() {
                shaders_ready = false;
            }
            if shaders_ready && pipelines_ready {
                println!("Shaders already preloaded for this build, its settings and this driver.");
                if warm::remind_driver()? == Some(false) {
                    eprintln!("Not every pipeline could be loaded again; the game makes the rest as it needs them.");
                }
                warm::finish_driver(warm::driver_wait(true))?;
                if let Some(path) = capture_receipt {
                    write_capture_preload_receipt(&path, true)?;
                }
                return Ok(());
            }
            play::explain_preload();
            if !shaders_ready {
                println!("Step 1 of 3: translating the title's shaders.");
                translate::precompile(paths, None)?;
            } else {
                println!("Step 1 of 3: existing shader translations are current; updating learned pipelines.");
            }
            // By default preload only compiles pipelines earlier runs actually
            // drew (`used = true`, ~1-3 min instead of compiling 90k-150k unused
            // known pipelines for 80+ min); new areas compile lazily in the
            // game's background workers. `VICTORY_PRELOAD_ALL=1` restores full
            // warming of every known pipeline.
            if preload_all {
                println!("Step 2 of 3: making every known pipeline.");
            } else {
                println!("Step 2 of 3: making the pipelines earlier runs used.");
            }
            let warmed = warm::run(None, None, false, !preload_all, false, false)?;
            println!("Step 3 of 3: storing the loading pipelines where the game starts from.");
            let stored = warm::into_library(None)?;
            if !warmed || !stored {
                eprintln!("Pipeline preload incomplete: shader translations are retained, but pipeline readiness is not certified. See the preceding counts and errors.");
            }
            warm::mark_preloaded(preload_all, warmed && stored)?;
            warm::finish_driver(warm::driver_wait(if_needed))?;
            if let Some(path) = capture_receipt {
                let ready = warmed && stored && warm::preload_status(preload_all)? == (true, true);
                write_capture_preload_receipt(&path, ready)?;
            }
            Ok(())
        }
        #[cfg(windows)]
        Command::Play(_) => unreachable!("handled above"),
        #[cfg(windows)]
        Command::GetDlss => play::get_dlss(),
        #[cfg(windows)]
        Command::SmoothMotion { action } => smooth_motion::run(action),
        Command::Run {
            exe,
            unimplemented,
            strict,
            execute,
            console,
            title_args,
        } => {
            victory_hle::runtime::set_title_args(title_args);
            run::run(&exe, unimplemented, strict, execute, console)
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        Command::Replay(options) => replay::run(*options),
        Command::Config => show_config(),
        Command::CheckTitle { paths } => title_check::run(&paths[paths.len() - 1]),
        #[cfg(all(windows, feature = "diagnostics"))]
        Command::FrameWarpCapability => {
            anyhow::ensure!(victory_gpu::dlss::built_in(), "Frame Warp qualification requires native NGX");
            println!("victory-frame-warp-qualification-v1");
            Ok(())
        }
        #[cfg(windows)]
        Command::UpscalerCheck { output, device, present } => {
            let size = output
                .split_once(['x', 'X'])
                .and_then(|(w, h)| Some([w.trim().parse().ok()?, h.trim().parse().ok()?]))
                .ok_or_else(|| anyhow::anyhow!("--output {output}: not <width>x<height>"))?;
            for line in victory_hle::streamline::check(size, device || present, present) {
                println!("{line}");
            }
            Ok(())
        }
    }
}

fn show_config() -> Result<()> {
    let cfg = victory_core::Config::load()?;
    let status = |p: &Option<PathBuf>| match p {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!(
        "config file : {}",
        cfg.source
            .as_ref()
            .map_or("(none)".into(), |p| p.display().to_string())
    );
    println!("game_dir    : {}", status(&cfg.game_dir));
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for t in &cfg.test_titles {
        println!("test_title  : {}", status(&Some(t.clone())));
    }
    for p in cfg
        .game_dir
        .iter()
        .chain(&cfg.test_titles)
        .chain([&cfg.cache_dir, &cfg.data_dir])
    {
        if let Err(e) = victory_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}
