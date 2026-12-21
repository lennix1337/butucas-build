//! The offline batch: every shader found goes through the translator, and
//! what it cannot handle yet is tallied (decision 0003).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use victory_shader::emit::host::{self, Host};
use victory_shader::emit::{self, validator::Validator};
use victory_shader::structure::{self, Atom, LaneExit};
use victory_shader::{
    Container, HwStage, NativeProgram, RootType, ShaderError, ir,
};
use victory_shader::{io, resource};

use crate::shader::{MAX_FILE, Source, sources};

#[derive(Default)]
struct Tally {
    containers: usize,
    duplicates: usize,
    /// With `VICTORY_STORE_MARKS=1`, per kind of program (compute, other): programs marked,
    /// programs with a store that has no mark, programs with no store to mark.
    marks: [[usize; 3]; 2],
    programs: usize,
    translated: usize,
    instructions: usize,
    structured: usize,
    vector: usize,
    guarded: usize,
    /// Guards that read a mask the pass cannot see into.
    opaque: usize,
    lane_branches: usize,
    uniform_branches: usize,
    tracked: usize,
    loaded: usize,
    built: usize,
    constant: usize,
    /// Descriptors and scalar accesses with a computed address term.
    dynamic: usize,
    scalar: usize,
    used: usize,
    /// Used-resource entries whose root parameter no descriptor traces
    /// to, by resource and root type.
    untraced_used: BTreeMap<String, usize>,
    /// Root parameters descriptors trace to that no used entry names.
    unlisted: usize,
    /// Vertex and pixel programs, and those whose I/O was raised.
    io_programs: usize,
    io_raised: usize,
    interpolated: usize,
    vertex_values: usize,
    /// Exports by target kind.
    exports: BTreeMap<&'static str, usize>,
    /// Exports still packed as f16 pairs after the export patch.
    compressed: usize,
    /// Vertex and pixel programs every earlier stage handled, and how far
    /// emission got with them.
    emit_programs: usize,
    emitted: usize,
    validated: usize,
    pipelines: usize,
    /// The same for compute programs.
    cs_programs: usize,
    cs_emitted: usize,
    cs_validated: usize,
    cs_pipelines: usize,
    /// The same for mesh programs.
    ms_programs: usize,
    ms_emitted: usize,
    ms_validated: usize,
    ms_pipelines: usize,
    /// The same for geometry programs (their pipelines are made after the walk, with a vertex
    /// program of the same family: `geometry_pairs`).
    gs_programs: usize,
    gs_emitted: usize,
    gs_validated: usize,
    gs_pipelines: usize,
    /// With store marks: why a program with stores is left unmarked (`emit::marks_why`) → programs.
    marks_why: BTreeMap<&'static str, usize>,
    /// The same by the set of classes a program has.
    marks_why_sets: BTreeMap<String, usize>,
    /// Reason → programs stopped by it, and the first one.
    failed: BTreeMap<String, (usize, String)>,
    /// With `--list`: one line per program and outcome.
    list: bool,
    lines: Vec<String>,
}

impl Tally {
    fn fail(&mut self, reason: String, example: impl FnOnce() -> String) {
        if self.list {
            let e = example();
            self.lines.push(format!("{e}  {reason}"));
            self.failed.entry(reason).or_insert((0, e)).0 += 1;
            return;
        }
        self.failed
            .entry(reason)
            .or_insert_with(|| (0, example()))
            .0 += 1;
    }

    fn merge(&mut self, other: Tally) {
        self.containers += other.containers;
        for (why, n) in other.marks_why_sets {
            *self.marks_why_sets.entry(why).or_default() += n;
        }
        for (why, n) in other.marks_why {
            *self.marks_why.entry(why).or_default() += n;
        }
        for (a, b) in self.marks.iter_mut().flatten().zip(other.marks.iter().flatten()) {
            *a += b;
        }
        self.duplicates += other.duplicates;
        self.programs += other.programs;
        self.translated += other.translated;
        self.instructions += other.instructions;
        self.structured += other.structured;
        self.vector += other.vector;
        self.guarded += other.guarded;
        self.opaque += other.opaque;
        self.lane_branches += other.lane_branches;
        self.uniform_branches += other.uniform_branches;
        self.tracked += other.tracked;
        self.loaded += other.loaded;
        self.built += other.built;
        self.constant += other.constant;
        self.dynamic += other.dynamic;
        self.scalar += other.scalar;
        self.used += other.used;
        for (k, n) in other.untraced_used {
            *self.untraced_used.entry(k).or_default() += n;
        }
        self.unlisted += other.unlisted;
        self.io_programs += other.io_programs;
        self.io_raised += other.io_raised;
        self.interpolated += other.interpolated;
        self.vertex_values += other.vertex_values;
        self.compressed += other.compressed;
        self.emit_programs += other.emit_programs;
        self.emitted += other.emitted;
        self.validated += other.validated;
        self.pipelines += other.pipelines;
        self.cs_programs += other.cs_programs;
        self.cs_emitted += other.cs_emitted;
        self.cs_validated += other.cs_validated;
        self.cs_pipelines += other.cs_pipelines;
        self.ms_programs += other.ms_programs;
        self.ms_emitted += other.ms_emitted;
        self.ms_validated += other.ms_validated;
        self.ms_pipelines += other.ms_pipelines;
        self.gs_programs += other.gs_programs;
        self.gs_emitted += other.gs_emitted;
        self.gs_validated += other.gs_validated;
        self.gs_pipelines += other.gs_pipelines;
        for (k, n) in other.exports {
            *self.exports.entry(k).or_default() += n;
        }
        self.lines.extend(other.lines);
        for (reason, (n, example)) in other.failed {
            self.failed.entry(reason).or_insert((0, example)).0 += n;
        }
    }
}

/// Emitted shaders by label, shared between threads.
type Kept = std::sync::Arc<Mutex<Vec<(String, emit::HostShader)>>>;

/// The optional checks after emission, one set per thread.
struct Checks {
    /// Shaders named in `VICTORY_PAIRS` (`vs+ps,...`, label substrings),
    /// kept to build those pipelines after the walk.
    keep: Option<Kept>,
    validator: Option<Validator>,
    host: Option<(Host, emit::HostShader)>,
    /// With `--pipelines`: the vertex and geometry programs emitted, to pair after the walk.
    geometry: Option<Kept>,
}

/// `translate --warm <file>`: the containers whose hash the file names are
/// translated into the run's shader cache, on `jobs` threads; nothing is
/// made on the GPU. A run of the title then finds them there instead of
/// translating each at its first use.
pub fn warm(paths: Vec<PathBuf>, file: &Path, jobs: Option<usize>) -> Result<()> {
    // `--warm all`: every container found, whatever its hash.
    let all = file.as_os_str() == "all";
    let mut wanted: HashSet<String> = HashSet::new();
    if !all {
        let text = std::fs::read_to_string(file)?;
        for line in text.lines() {
            for word in line.split(|c: char| !c.is_ascii_hexdigit()) {
                if word.len() == 16 {
                    wanted.insert(word.to_ascii_lowercase());
                }
            }
        }
        anyhow::ensure!(!wanted.is_empty(), "no 16-digit shader hash in {}", file.display());
    }
    // `VICTORY_WARM_SECONDS=<n>`: stop taking new shaders after n seconds
    // (what is done stays in the cache; the next warm-up goes on from there).
    let limit = std::env::var("VICTORY_WARM_SECONDS").ok().and_then(|v| v.trim().parse::<u64>().ok());
    let cfg = victory_core::Config::load()?;
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let paths = crate::default_paths(paths)?;
    let threads = jobs.unwrap_or(4).max(1);
    let began = std::time::Instant::now();
    let done = Mutex::new(HashSet::new());
    let counts = [const { AtomicUsize::new(0) }; 5];
    for root in &paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !may_hold_shaders(&entry) {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    crate::translate::worker().spawn_scoped(s, || {
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let Some(bytes) = job.bytes() else {
                                continue;
                            };
                            let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
                            if limit.is_some_and(|n| began.elapsed().as_secs() >= n) {
                                counts[3].fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                            if (!all && !wanted.contains(&hash)) || !lock(&done).insert(hash) {
                                continue;
                            }
                            let n = counts[4].fetch_add(1, Ordering::Relaxed) + 1;
                            if n.is_multiple_of(1000) {
                                println!("warm-up      {n} shaders so far, {:.0} s", began.elapsed().as_secs_f64());
                            }
                            let which = match victory_hle::modules::d3d12x::warm_shader(&bytes) {
                                Ok(true) => 0,
                                Ok(false) => 1,
                                Err(_) => 2,
                            };
                            counts[which].fetch_add(1, Ordering::Relaxed);
                        }
                    }).expect("a translation worker thread");
                }
            });
        }
    }
    let [translated, there, failed] = [0, 1, 2].map(|i| counts[i].load(Ordering::Relaxed));
    let asked = if all { "all".to_owned() } else { wanted.len().to_string() };
    let stopped = if counts[3].load(Ordering::Relaxed) > 0 { " (stopped at the time limit)" } else { "" };
    println!(
        "warm-up      {asked} hashes asked, {} found: {translated} translated now, {there} in the cache already, {failed} do not translate; {:.1} s on {threads} threads{stopped}",
        translated + there + failed,
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Whether a file of the title is looked into for shaders: not one over
/// [`MAX_FILE`], and not a tile of its virtual textures (`.ttpf`: 40 GB of
/// texels were read at every preload, 15 s before the first shader).
fn may_hold_shaders(entry: &walkdir::DirEntry) -> bool {
    entry.file_type().is_file()
        && entry.path().extension().is_none_or(|e| !e.eq_ignore_ascii_case("ttpf"))
        && entry.metadata().map_or(0, |m| m.len()) <= MAX_FILE
}

/// Find candidate carriers, largest first. Keep only paths until their batch
/// is needed, not the contents of every file with a shader in it.
fn shader_files(paths: &[PathBuf]) -> Vec<(u64, PathBuf)> {
    let mut files: Vec<(u64, PathBuf)> = paths
        .iter()
        .flat_map(|root| walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok))
        .filter(may_hold_shaders)
        .map(|entry| (entry.metadata().map_or(0, |m| m.len()), entry.into_path()))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files
}

/// A batch of carriers fits within the byte budget, except a single file
/// larger than it. This keeps the existing maximum supported file size and
/// never drops a candidate. The limit is on file bytes, not total process
/// memory (translation and decompression need additional scratch).
const PRECOMPILE_BATCH_BYTES: u64 = 256 << 20;
const PRECOMPILE_BATCH_FILES: usize = 1024;

fn batch_end(files: &[(u64, PathBuf)], budget: u64) -> usize {
    let mut bytes = 0u64;
    for (i, (len, _)) in files.iter().take(PRECOMPILE_BATCH_FILES).enumerate() {
        if i != 0 && bytes.saturating_add(*len) > budget {
            return i;
        }
        bytes = bytes.saturating_add(*len);
    }
    files.len().min(PRECOMPILE_BATCH_FILES)
}

/// The bytes of one batch's files that hold shaders, read four at a time.
fn files_with_shaders(files: &[(u64, PathBuf)]) -> Vec<Vec<u8>> {
    let next = AtomicUsize::new(0);
    let found = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some((_, path)) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Ok(data) = std::fs::read(path)
                        && !sources(&data).is_empty()
                    {
                        lock(&found).push(data);
                    }
                }
            });
        }
    });
    found.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// The builder of the offline translate and warm threads: a deep shader
/// lowering overflows the 1 MiB default stack of a Windows thread and ends the
/// whole process. 12 MiB is only reserved (Rust's `stack_size` passes
/// `STACK_SIZE_PARAM_IS_A_RESERVATION` to `CreateThread`); pages are committed
/// as the stack grows. `VICTORY_WORKER_STACK_MB` changes it, 0 leaves the size
/// to Rust.
pub(crate) fn worker() -> std::thread::Builder {
    let mb = std::env::var("VICTORY_WORKER_STACK_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(12).min(1024);
    let builder = std::thread::Builder::new();
    if mb == 0 { builder } else { builder.stack_size(mb << 20) }
}

/// Use the requested offline translation target or the caller's defaults.
pub(crate) fn configure_host(default_wave: u32, default_rdna: bool) {
    // An explicitly requested NVIDIA target has its own defaults. Never
    // infer the vendor from wave size (other GPUs can also have wave32).
    let nvidia = std::env::var_os("VICTORY_HOST_NVIDIA").is_some_and(|v| v == "1");
    let wave = ["VICTORY_HOST_MAX_WAVE", "VICTORY_HOST_WAVE"].into_iter()
        .find_map(|name| std::env::var(name).ok().and_then(|v| v.trim().parse().ok()))
        .unwrap_or(if nvidia { 32 } else { default_wave });
    let rdna = std::env::var_os("VICTORY_HOST_RDNA").map_or(default_rdna && !nvidia, |v| v == "1");
    victory_shader::emit::set_host_max_wave(wave);
    victory_shader::emit::set_host_rdna(rdna);
    victory_shader::emit::set_host_nvidia(nvidia);
}

pub fn run(
    paths: Vec<PathBuf>,
    validate: bool,
    pipelines: bool,
    list: bool,
    jobs: Option<usize>,
) -> Result<()> {
    // Dumped shaders and validator reports are game-derived (rule #1).
    if let Some(dir) = std::env::var_os("VICTORY_EMIT_DUMP") {
        victory_core::ensure_outside_repo(Path::new(&dir))?;
    }
    let production = std::env::var_os("VICTORY_TRANSLATE_PRODUCTION").is_some_and(|v| v == "1");
    if production {
        anyhow::ensure!(
            !std::env::var_os("VICTORY_TRANSLATE_HEAP_PAIR").is_some_and(|v| v == "1"),
            "production translation must select its own retry layout"
        );
        println!("translation  production container translator (stage census not run)");
    }
    let paths = crate::default_paths(paths)?;
    configure_host(0, false);
    let dll = validate.then(Validator::default_path).flatten();
    if validate {
        Validator::load(dll.as_deref()).map_err(anyhow::Error::msg)?;
        println!(
            "validator    {}",
            dll.as_ref()
                .map_or("dxil.dll".into(), |p| p.display().to_string())
        );
    }
    if pipelines {
        Host::new(false).map_err(anyhow::Error::msg)?;
    }
    let pairs: Vec<(String, String)> = std::env::var("VICTORY_PAIRS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once('+'))
        .map(|(v, p)| (v.trim().to_owned(), p.trim().to_owned()))
        .collect();
    let kept = std::sync::Arc::new(Mutex::new(Vec::new()));
    let kept_geometry: Kept = std::sync::Arc::new(Mutex::new(Vec::new()));
    let threads =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let seen = Mutex::new(HashSet::new());
    let total = Mutex::new(Tally::default());
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !may_hold_shaders(&entry) {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    crate::translate::worker().spawn_scoped(s, || {
                        let mut t = Tally {
                            list,
                            ..Tally::default()
                        };
                        let mut checks = Checks {
                            keep: (!pairs.is_empty()).then(|| kept.clone()),
                            validator: validate
                                .then(|| Validator::load(dll.as_deref()).ok())
                                .flatten(),
                            host: pipelines
                                .then(|| Host::new(false).ok().map(|h| (h, host::stub_ps())))
                                .flatten(),
                            geometry: pipelines.then(|| kept_geometry.clone()),
                        };
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            translate(job, entry.path(), &seen, &mut t, &mut checks);
                        }
                        lock(&total).merge(t);
                    }).expect("a translation worker thread");
                }
            });
        }
    }
    let mut t = total.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "containers   {} ({} duplicates skipped)",
        t.containers, t.duplicates
    );
    if !production {
        println!(
            "programs     {} translated of {} ({} IR instructions)",
            t.translated, t.programs, t.instructions
        );
        println!(
            "structured   {} of {} ({} vector instructions, {} guarded, {} on opaque masks; \
             branches {} per lane, {} uniform)",
            t.structured,
            t.translated,
            t.vector,
            t.guarded,
            t.opaque,
            t.lane_branches,
            t.uniform_branches
        );
        println!(
            "resources    {} of {} tracked (descriptors {} loaded, {} built, {} constant; \
             {} scalar accesses; {} with a computed term)",
            t.tracked, t.translated, t.loaded, t.built, t.constant, t.scalar, t.dynamic
        );
        println!(
            "  used-resource entries {}: {} not traced {:?}; {} traced parameters not listed",
            t.used,
            t.untraced_used.values().sum::<usize>(),
            t.untraced_used,
            t.unlisted
        );
        println!(
            "I/O          {} of {} vertex and pixel programs raised ({} interpolations, \
             {} vertex values; exports {:?}, {} still f16 pairs)",
            t.io_raised, t.io_programs, t.interpolated, t.vertex_values, t.exports, t.compressed
        );
    }
    println!(
        "DXIL         {} emitted of {} vertex and pixel programs; {} validated, {} pipelines",
        t.emitted, t.emit_programs, t.validated, t.pipelines
    );
    println!(
        "             {} emitted of {} compute programs; {} validated, {} pipelines",
        t.cs_emitted, t.cs_programs, t.cs_validated, t.cs_pipelines
    );
    println!(
        "             {} emitted of {} mesh programs; {} validated, {} pipelines",
        t.ms_emitted, t.ms_programs, t.ms_validated, t.ms_pipelines
    );
    if !production && emit::store_marks() {
        for (kind, [marked, partial, none]) in ["compute", "vertex, pixel and mesh"].into_iter().zip(t.marks) {
            println!(
                "store marks  {kind} programs: {marked} marked, {partial} with a store that cannot be marked (translated as without), {none} with nothing to mark"
            );
        }
    }
    let mut why: Vec<_> = t.marks_why.iter().collect();
    why.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
    for (why, n) in why {
        println!("store marks  unmarked programs with a store of this class (a program may have several): {n:>6}  {why}");
    }
    for (set, n) in &t.marks_why_sets {
        println!("store marks  unmarked programs by the set of classes: {n:>6}  {set}");
    }
    let (gs_pipelines, gs_lines) = if pipelines {
        geometry_pairs(&lock(&kept_geometry))
    } else {
        (0, Vec::new())
    };
    t.gs_pipelines += gs_pipelines;
    println!(
        "             {} emitted of {} geometry programs; {} validated, {} pipelines (with a vertex program)",
        t.gs_emitted, t.gs_programs, t.gs_validated, t.gs_pipelines
    );
    t.lines.extend(gs_lines);
    if !pairs.is_empty() {
        let host = Host::new(false).map_err(anyhow::Error::msg)?;
        let kept = lock(&kept);
        let find = |name: &str| kept.iter().find(|(l, _)| l.contains(name));
        for (v, p) in &pairs {
            let made = match (find(v), find(p)) {
                (Some((_, vs)), Some((_, ps))) => if vs.stage == HwStage::Ms {
                    host.mesh_pipeline(vs, ps)
                } else {
                    host.pipeline(vs, ps)
                }
                .map(|_| "pipeline created".to_owned())
                .unwrap_or_else(|e| e),
                _ => "not emitted".to_owned(),
            };
            println!("pair {v} + {p}: {made}");
        }
    }
    let emitted = t.emitted + t.cs_emitted + t.ms_emitted + t.gs_emitted;
    let validated = t.validated + t.cs_validated + t.ms_validated + t.gs_validated;
    let attempted = t.containers.saturating_sub(t.duplicates);
    let production_ok = attempted > 0 && emitted == attempted && t.failed.is_empty()
        && (!validate || validated == emitted)
        && (!pipelines || (t.pipelines == t.emitted && t.cs_pipelines == t.cs_emitted
            && t.ms_pipelines == t.ms_emitted && t.gs_emitted == 0));
    if production {
        println!("production   {emitted}/{attempted} containers emitted; {validated} validated; {} offline pipelines (non-GS)",
            t.pipelines + t.cs_pipelines + t.ms_pipelines);
    }
    let mut lines = t.lines;
    lines.sort();
    for l in lines {
        println!("{l}");
    }
    let mut failed: Vec<_> = t.failed.into_iter().collect();
    failed.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
    for (reason, (n, example)) in failed {
        println!("  {n:>7}  {reason}  (e.g. {example})");
    }
    anyhow::ensure!(!production || production_ok,
        "production diagnostic incomplete (including missing requested checks or unsupported GS pipeline qualification)");
    Ok(())
}

/// Every shader found into the cache runs translate from.
pub fn precompile(paths: Vec<PathBuf>, jobs: Option<usize>) -> Result<()> {
    let cfg = victory_core::Config::load()?;
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let paths = crate::default_paths(paths)?;
    let threads =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let started = std::time::Instant::now();
    let files = shader_files(&paths);
    let done = AtomicUsize::new(0);
    let seen = Mutex::new(HashSet::new());
    let failed = Mutex::new(BTreeMap::<String, (usize, String)>::new());
    let mut remaining = files.as_slice();
    let mut containers = 0usize;
    while !remaining.is_empty() {
        let end = batch_end(remaining, PRECOMPILE_BATCH_BYTES);
        let carriers = files_with_shaders(&remaining[..end]);
        remaining = &remaining[end..];
        // Largest shaders first within each batch; keep global deduplication
        // and accounting. All borrowed jobs finish before carriers are freed.
        let mut jobs: Vec<Source> = carriers.iter().flat_map(|data| sources(data)).collect();
        jobs.sort_by_key(|job| std::cmp::Reverse(job.size()));
        containers += jobs.len();
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads.min(jobs.len()) {
                crate::translate::worker().spawn_scoped(s, || {
                    while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let Some(bytes) = job.bytes() else { continue };
                        let hash = blake3::hash(&bytes);
                        if !lock(&seen).insert(hash) {
                            continue;
                        }
                        // A translator panic (an assert in the lowering) fails
                        // this container, not the whole batch.
                        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            victory_hle::modules::d3d12x::precompile(&bytes)
                        })) {
                            Ok(Ok(_)) => {
                                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                                if n.is_multiple_of(1000) {
                                    use std::io::Write;
                                    println!("{n} shaders in the cache, {:.0} s", started.elapsed().as_secs_f64());
                                    let _ = std::io::stdout().flush();
                                }
                            }
                            Ok(Err(why)) => {
                                let mut failed = lock(&failed);
                                failed.entry(why).or_insert_with(|| (0, hash.to_hex()[..16].to_owned())).0 += 1;
                            }
                            Err(_) => {
                                let mut failed = lock(&failed);
                                failed.entry("translation panicked".into()).or_insert_with(|| (0, hash.to_hex()[..16].to_owned())).0 += 1;
                            }
                        }
                    }
                }).expect("a translation worker thread");
            }
        });
    }
    println!("{containers} shader containers found, {:.0} s", started.elapsed().as_secs_f64());
    let failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
    // Containers that hold no program (nothing in them to draw) are counted apart: they are
    // not translations lost, unlike the stages of a kind the translator does not handle.
    let empty: usize = failed.iter().filter(|(why, _)| why.contains("a container with no shader program")).map(|(_, f)| f.0).sum();
    println!(
        "{} shaders in the cache, {} do not translate, {empty} containers hold no shader program, {:.0} s",
        done.load(Ordering::Relaxed),
        failed.values().map(|f| f.0).sum::<usize>() - empty,
        started.elapsed().as_secs_f64()
    );
    // (On the error stream: thousands of lines, kept out of a preload's progress window.)
    for (why, (n, hash)) in failed {
        eprintln!("  {n:>5}  {why}  (e.g. {hash})");
    }
    Ok(())
}

fn translate(
    source: &Source,
    path: &Path,
    seen: &Mutex<HashSet<blake3::Hash>>,
    t: &mut Tally,
    checks: &mut Checks,
) {
    let example = || format!("{}{}", path.display(), source.label());
    let Some(bytes) = source.bytes() else {
        return t.fail("corrupt record".into(), example);
    };
    // The hash a run's log names the shader by (`hash=` in "first bind",
    // "shader does not translate", "host pipeline refused").
    let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
    // Diagnostics: `VICTORY_TRANSLATE_ONLY=<hash prefix>,...` translates
    // those containers alone.
    static ONLY: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let only = ONLY.get_or_init(|| {
        std::env::var("VICTORY_TRANSLATE_ONLY")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect()
    });
    if !only.is_empty() && !only.iter().any(|o| hash.starts_with(o.as_str())) {
        return;
    }
    let example = || format!("{}{} #{hash}", path.display(), source.label());
    t.containers += 1;
    let Ok(container) = Container::parse(&bytes) else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    let Some(dxil) = container.native_part().map(|p| p.data) else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    // `~`: the hash of the code alone; containers that differ only around
    // it are translated once, the others listed as duplicates of it.
    let code = blake3::hash(dxil);
    let code8 = code.to_hex()[..8].to_owned();
    let example = || format!("{} ~{code8}", example());
    // `VICTORY_DUMP_MATCH=<dir>;<text>|<text>...`: the containers whose
    // line holds one of the texts (a name, `#hash`), as the title has them.
    if let Ok(spec) = std::env::var("VICTORY_DUMP_MATCH")
        && let Some((dir, texts)) = spec.split_once(';')
    {
        let line = example();
        if texts.split('|').any(|text| !text.is_empty() && line.contains(text)) {
            let name: String = source
                .label()
                .chars()
                .skip_while(|c| *c != ' ')
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(70)
                .collect();
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(std::path::Path::new(dir).join(format!("{name}.{hash}.cdxil")), &bytes[..]);
        }
    }
    // An original container may have an exact restoration that a container
    // with the same native part does not. Keep both in the offline validation.
    let production = std::env::var_os("VICTORY_TRANSLATE_PRODUCTION").is_some_and(|v| v == "1");
    let identity = if production || victory_shader::patch::decal_on() || victory_shader::patch::on() {
        blake3::hash(&bytes)
    } else { code };
    if !lock(seen).insert(identity) {
        t.duplicates += 1;
        if t.list {
            t.lines.push(format!("{}  duplicate", example()));
        }
        return;
    }
    // Validate the exact HostShader returned by the production entry point,
    // not a forced stage form or an existing cache entry. The real retry
    // order (heap pair, BFM, marks, etc.) stays inside emit::translate.
    if production {
        match emit::with_shader(&hash, || emit::translate(&bytes)) {
            Ok(shader) => {
                let stage = shader.stage;
                *counter(t, stage, 0) += 1;
                *counter(t, stage, 1) += 1;
                let label = || format!("{} {:?} production", example(), stage);
                if t.list {
                    t.lines.push(format!("{}  dxil blake3={}", label(), blake3::hash(&shader.dxil).to_hex()));
                }
                check(shader, &container, t, checks, label);
            }
            Err(ShaderError::Unsupported { offset, what }) => {
                t.fail(format!("production: {what}"), || format!("{} at {offset:#x}", example()));
            }
            Err(e) => t.fail(format!("production: {e}"), example),
        }
        return;
    }
    // Explicit diagnostic arm: the ordinary stage census does not run the
    // production translate_forms() retry. Scope the existing paired layout
    // across parsing, lowering, and offline checks; never guess a heap.
    let parse = || victory_shader::native::container_programs(&bytes, &container);
    let paired = std::env::var_os("VICTORY_TRANSLATE_HEAP_PAIR").is_some_and(|v| v == "1");
    let programs = match if paired {
        victory_shader::native::pieces::with_heap_pair(parse)
    } else {
        parse()
    } {
        Ok(p) => p,
        Err(e) => return t.fail(e.to_string(), example),
    };
    // `VICTORY_FAIL_DUMP=<dir>`: the first 3 containers of each failure reason, as the title
    // has them (`.cdxil`), to work on a translator gap offline
    let dump = std::env::var_os("VICTORY_FAIL_DUMP");
    let before: Option<BTreeMap<String, usize>> = dump.as_ref().map(|_| t.failed.iter().map(|(k, v)| (k.clone(), v.0)).collect());
    let run = || emit::with_shader(&hash, || translate_programs(&container, programs, &example, t, checks));
    if paired {
        victory_shader::native::pieces::with_heap_pair(run);
    } else {
        run();
    }
    if let (Some(dir), Some(before)) = (dump, before) {
        for (reason, (n, _)) in &t.failed {
            let was = before.get(reason).copied().unwrap_or(0);
            if *n > was && was < 3 {
                let stem: String = reason.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).take(60).collect();
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{stem}_{was}.cdxil")), &bytes[..]);
            }
        }
    }
}

fn translate_programs(container: &Container, programs: Vec<NativeProgram>, example: &dyn Fn() -> String, t: &mut Tally, checks: &mut Checks) {
    for p in programs {
        t.programs += 1;
        match victory_shader::spill::build(&p) {
            Ok(program) => {
                t.translated += 1;
                t.instructions += program.blocks.iter().map(|b| b.insts.len()).sum::<usize>();
                // Per-lane descriptors are traced on the per-lane form; its
                // failure is listed after the resources' and I/O's.
                let structured = structure::structure(&program);
                let lanes = structured.as_ref().ok();
                let res = match resource::track(&program, &p.layout, p.stage, lanes) {
                    Ok(r) => {
                        tally_resources(&p, &r, t);
                        Some(r)
                    }
                    Err(ShaderError::Unsupported { offset, what }) => {
                        t.fail(format!("resources: {what}"), || {
                            format!("{} {:?} at {offset:#x}", example(), p.stage)
                        });
                        None
                    }
                    Err(e) => {
                        t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage));
                        None
                    }
                };
                let graphics = matches!(p.stage, HwStage::Vs | HwStage::Ps);
                let compute = p.stage == HwStage::Cs;
                let mut raised = None;
                if graphics || compute || matches!(p.stage, HwStage::Ms | HwStage::Gs) {
                    t.io_programs += usize::from(graphics);
                    match io::raise(&program, &p) {
                        Ok(r) => {
                            if graphics {
                                tally_io(&r, t);
                            }
                            raised = Some(r);
                        }
                        Err(ShaderError::Unsupported { offset, what }) => t
                            .fail(format!("I/O: {what}"), || {
                                format!("{} {:?} at {offset:#x}", example(), p.stage)
                            }),
                        Err(e) => t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage)),
                    }
                }
                let structured = match structured {
                    Ok(s) => {
                        tally_structured(&program, &s, t);
                        Some(s)
                    }
                    Err(e) => {
                        let reason = match e {
                            ShaderError::Unsupported { what, .. } => format!("structure: {what}"),
                            ShaderError::Isa { reason, .. } => format!("structure: {reason}"),
                            e => e.to_string(),
                        };
                        t.fail(reason, || format!("{} {:?}", example(), p.stage));
                        None
                    }
                };
                if let (Some(r), Some(i), Some(s)) = (res, raised, structured) {
                    let label = || format!("{} {:?}", example(), p.stage);
                    *counter(t, p.stage, 0) += 1;
                    let (made, complete) = emit::emit_with_marks(container, &p, &program, &s, &i, &r);
                    // (A program with a store that has no mark is taken as without the marks.)
                    let made = if emit::store_marks() {
                        let marked = made.as_ref().is_ok_and(|m| {
                            m.user_data.iter().any(|u| u.root == victory_shader::native::RootType::Other(emit::USER_MARK_SLOT))
                        });
                        if made.is_ok() {
                            t.marks[usize::from(!compute)][if marked { 0 } else if complete { 2 } else { 1 }] += 1;
                            if !complete {
                                if t.list {
                                    t.lines.push(format!("{}  store marks: unmarked ({})", label(), emit::marks_why_all().join(" + ")));
                                }
                                for why in emit::marks_why_all() {
                                    *t.marks_why.entry(why).or_default() += 1;
                                }
                                // (And the set as a whole: which classes come together.)
                                let mut all = emit::marks_why_all();
                                all.sort_unstable();
                                *t.marks_why_sets.entry(all.join(" + ")).or_default() += 1;
                            }
                        }
                        // (A marked program whose code is the plain one is a mark that is not there.)
                        if marked && let (Ok(m), Ok(plain)) = (&made, emit::emit_with_retries(container, &p, &program, &s, &i, &r)) && m.dxil == plain.dxil {
                            t.fail("store marks: a marked program's code is the plain code".to_owned(), label);
                        }
                        if made.is_ok() && !complete { emit::emit_with_retries(container, &p, &program, &s, &i, &r) } else { made }
                    } else {
                        made
                    };
                    match made {
                        Ok(shader) => {
                            census_line(&label(), &p, &program, &shader);
                            *counter(t, p.stage, 1) += 1;
                            check(shader, container, t, checks, label);
                        }
                        Err(ShaderError::Unsupported { offset, what }) => t
                            .fail(format!("emit: {what}"), || {
                                format!("{} at {offset:#x}", label())
                            }),
                        Err(e) => t.fail(format!("emit: {e}"), label),
                    }
                }
            }
            Err(e) => {
                let reason = match e {
                    ShaderError::Unsupported { what, .. } => format!("unsupported: {what}"),
                    e => e.to_string(),
                };
                t.fail(reason, || format!("{} {:?}", example(), p.stage));
            }
        }
    }
}

/// `VICTORY_SHADER_CENSUS=<file>`: one line per emitted program, appended:
/// its label, the console program's instructions by encoding class (a
/// static count of the whole program, not of one thread's path), and the
/// host module's instructions by kind (`emit::census::KINDS`).
fn census_line(label: &str, native: &NativeProgram, p: &ir::Program, shader: &emit::HostShader) {
    use std::io::Write;
    use victory_shader::gfx10::Fields;
    static OUT: std::sync::OnceLock<Option<Mutex<std::fs::File>>> = std::sync::OnceLock::new();
    let Some(out) = OUT.get_or_init(|| {
        let path = std::env::var_os("VICTORY_SHADER_CENSUS")?;
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(Mutex::new(file))
    }) else {
        return;
    };
    let Some(census) = emit::census::take(&shader.dxil) else {
        return;
    };
    // total, vector, scalar, descriptor loads, buffer and memory, image, LDS, control, other
    let mut console = [0u32; 9];
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        console[0] += 1;
        let k = match &inst.fields {
            Fields::Valu(_) => 1,
            Fields::Sop { .. } => 2,
            Fields::Smem { .. } => 3,
            Fields::Buffer { .. } | Fields::Flat { .. } => 4,
            Fields::Image { .. } => 5,
            Fields::Ds { .. } => 6,
            Fields::Sopp { .. } => 7,
            _ => 8,
        };
        console[k] += 1;
    }
    let mut line = format!("{label}\twave64={}", u8::from(native.wave64));
    for (name, n) in ["c_total", "c_valu", "c_sop", "c_smem", "c_buffer", "c_image", "c_ds", "c_sopp", "c_other"].iter().zip(console) {
        line.push_str(&format!("\t{name}={n}"));
    }
    for (name, n) in emit::census::KINDS.iter().zip(census.counts) {
        line.push_str(&format!("\t{name}={n}"));
    }
    line.push('\n');
    let _ = lock(out).write_all(line.as_bytes());
}

/// Validates an emitted shader if asked to.
fn check(
    mut shader: emit::HostShader,
    source: &Container,
    t: &mut Tally,
    checks: &mut Checks,
    label: impl Fn() -> String,
) {
    if let Some(keep) = &checks.keep {
        lock(keep).push((label(), shader.clone()));
    }
    // With `--list`: a hash of the module and of what the host binds for it,
    // to show which shaders a change to the translator touches.
    if t.list {
        let hash = blake3::hash(format!("{shader:?}").as_bytes()).to_hex();
        t.lines.push(format!("{}  emitted {}", label(), &hash[..16]));
    }
    // `VICTORY_EMIT_DUMP` with `--list`: every emitted shader as a file.
    if t.list
        && let Ok(dir) = std::env::var("VICTORY_EMIT_DUMP")
    {
        let name: String = label()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let _ = std::fs::write(
            format!("{dir}/{}.dxil", &name[name.len().saturating_sub(100)..]),
            &shader.dxil,
        );
    }
    // `VICTORY_GS_PS=<text>`: the pixel programs whose line has this text are kept, to be tried
    // behind each geometry program.
    static PIXELS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let pixels = PIXELS.get_or_init(|| std::env::var("VICTORY_GS_PS").unwrap_or_default());
    if let Some(keep) = &checks.geometry
        && (matches!(shader.stage, HwStage::Vs | HwStage::Gs)
            || shader.stage == HwStage::Ps && !pixels.is_empty() && label().contains(pixels.as_str()))
    {
        lock(keep).push((label(), shader.clone()));
    }
    // (a geometry program's pipeline is made after the walk, with the vertex program it runs
    // behind)
    if let Some((h, stub_ps)) = checks.host.as_ref().filter(|_| shader.stage != HwStage::Gs) {
        let made = match shader.stage {
            HwStage::Vs => h.pipeline_piece(source, &shader, stub_ps).map(drop),
            HwStage::Cs => h.compute_pipeline(&shader).map(drop),
            HwStage::Ms => h.mesh_pipeline(&shader, stub_ps).map(drop),
            _ => host::stub_vs(&shader).and_then(|vs| h.pipeline(&vs, &shader).map(drop)),
        };
        match made {
            Ok(()) => {
                *counter(t, shader.stage, 3) += 1;
                if t.list {
                    t.lines.push(format!("{}  pipeline created", label()));
                }
            }
            Err(e) => t.fail(format!("pipeline: {e}"), &label),
        }
    }
    let Some(v) = checks.validator.as_mut() else {
        if t.list && checks.host.is_none() {
            t.lines.push(format!("{}  emitted", label()));
        }
        return;
    };
    match v.validate(&mut shader.dxil) {
        Ok(()) => {
            *counter(t, shader.stage, 2) += 1;
            if t.list {
                t.lines.push(format!("{}  validated", label()));
            }
        }
        Err(text) => {
            let first = text
                .lines()
                .find(|l| l.contains("error"))
                .unwrap_or(text.lines().next().unwrap_or(""))
                .to_owned();
            if let Ok(dir) = std::env::var("VICTORY_EMIT_DUMP") {
                let n = t
                    .failed
                    .get(&format!("validator: {first}"))
                    .map_or(0, |f| f.0);
                if n < 3 {
                    let name = format!(
                        "{dir}/{}_{n}",
                        first
                            .chars()
                            .filter(char::is_ascii_alphanumeric)
                            .take(40)
                            .collect::<String>()
                    );
                    let _ = std::fs::write(format!("{name}.dxil"), &shader.dxil);
                    let _ = std::fs::write(format!("{name}.txt"), format!("{}\n{text}", label()));
                }
            }
            t.fail(format!("validator: {first}"), label);
        }
    }
}

/// Emission counts of `stage`'s kind: 0 programs, 1 emitted, 2 validated,
/// 3 pipelines.
/// The pipelines of the geometry programs kept (with the vertex programs): each is made with a
/// vertex program of its family (`VS_<name>` for `GS_<name>`, the n-th of the family for the
/// n-th geometry program, in order of label) and a pixel program that reads nothing. Returns
/// how many were made, and with `--list` a line for each.
fn geometry_pairs(kept: &[(String, emit::HostShader)]) -> (usize, Vec<String>) {
    // `<name>` of a label naming `<prefix>_<name>.<hash>.cdxil` (a file of a dump)
    let family = |label: &str, prefix: &str| -> Option<String> {
        let file = label.split(".cdxil").next()?.rsplit(['\\', '/']).next()?;
        let name = file.strip_prefix(prefix)?;
        Some(name.split('.').next()?.to_owned())
    };
    let mut gs: Vec<_> = kept.iter().filter(|(_, s)| s.stage == HwStage::Gs).collect();
    gs.sort_by(|a, b| a.0.cmp(&b.0));
    let Ok(host) = Host::new(false) else {
        return (0, Vec::new());
    };
    let ps = host::stub_ps();
    let pixels: Vec<_> = kept.iter().filter(|(_, s)| s.stage == HwStage::Ps).collect();
    let mut used: BTreeMap<String, usize> = BTreeMap::new();
    let (mut made, mut lines) = (0, Vec::new());
    for (label, g) in gs {
        let Some(name) = family(label, "GS_") else {
            continue;
        };
        let mut vs: Vec<_> = kept
            .iter()
            .filter(|(l, s)| s.stage == HwStage::Vs && family(l, "VS_").as_deref() == Some(&name))
            .collect();
        vs.sort_by(|a, b| a.0.cmp(&b.0));
        // The n-th of the family first, then the others in order: the host refuses a vertex
        // program that does not write what the geometry program reads, and the dump does not say
        // which vertex program a geometry program ran behind.
        let n = *used.entry(name.clone()).or_default();
        *used.get_mut(&name).expect("just inserted") += 1;
        let mut outcome = "no vertex program of its family".to_owned();
        for k in 0..vs.len() {
            let (_, v) = vs[(n + k) % vs.len()];
            match host.geometry_pipeline(v, g, &ps) {
                Ok(_) => {
                    made += 1;
                    outcome = if k == 0 {
                        "pipeline created".to_owned()
                    } else {
                        format!("pipeline created with the vertex program {k} further on")
                    };
                    break;
                }
                Err(e) if k == 0 => outcome = format!("pipeline: {e}"),
                Err(_) => {}
            }
        }
        lines.push(format!("{label}  with its vertex program: {outcome}"));
        // Behind the same vertex program, a real pixel program of the family: the first that fits.
        // (a pixel program and its geometry program share the id after the first underscore: the id is the family)
        let id = |name: &str| name.split_once('_').map(|(_, id)| id.to_owned());
        let ours: Vec<_> = pixels
            .iter()
            .filter(|(l, _)| family(l, "PS_").and_then(|n| id(&n)) == id(&name))
            .collect();
        if !ours.is_empty() {
            let real = vs.iter().find_map(|(_, v)| {
                ours.iter().find_map(|(l, p)| host.geometry_pipeline(v, g, p).ok().map(|_| l))
            });
            lines.push(format!(
                "{label}  with a real pixel program: {}",
                real.map_or("none fits".to_owned(), |l| format!("pipeline created ({l})"))
            ));
        }
    }
    (made, lines)
}

fn counter(t: &mut Tally, stage: HwStage, k: usize) -> &mut usize {
    let [a, b, c, d] = match stage {
        HwStage::Cs => [
            &mut t.cs_programs,
            &mut t.cs_emitted,
            &mut t.cs_validated,
            &mut t.cs_pipelines,
        ],
        HwStage::Ms => [
            &mut t.ms_programs,
            &mut t.ms_emitted,
            &mut t.ms_validated,
            &mut t.ms_pipelines,
        ],
        HwStage::Gs => [
            &mut t.gs_programs,
            &mut t.gs_emitted,
            &mut t.gs_validated,
            &mut t.gs_pipelines,
        ],
        _ => [
            &mut t.emit_programs,
            &mut t.emitted,
            &mut t.validated,
            &mut t.pipelines,
        ],
    };
    [a, b, c, d].into_iter().nth(k).expect("0 to 3")
}

fn tally_io(r: &io::Io, t: &mut Tally) {
    t.io_raised += 1;
    for (_, i) in &r.interps {
        match i {
            io::Interp::Interpolated { .. } => t.interpolated += 1,
            io::Interp::Vertex { .. } => t.vertex_values += 1,
            io::Interp::Weighted { .. } => t.interpolated += 1,
        }
    }
    for e in &r.exports {
        let kind = match e.target {
            io::Target::Color(_) => "color",
            io::Target::Depth => "depth",
            io::Target::Null => "null",
            io::Target::Position(_) => "position",
            io::Target::Param { .. } => "param",
            io::Target::Unread => "unread param",
            io::Target::Primitive => "primitive",
            io::Target::PrimitiveParam { .. } => "primitive param",
        };
        *t.exports.entry(kind).or_default() += 1;
        t.compressed += usize::from(e.compressed);
    }
}

fn tally_resources(p: &NativeProgram, r: &resource::Resources, t: &mut Tally) {
    t.tracked += 1;
    t.scalar += r.scalar.len();
    t.dynamic += r.scalar.iter().filter(|s| s.1.dynamic.is_some()).count();
    let address = |load| r.scalar.iter().find(|s| s.0 == load).map(|s| s.1);
    let mut traced = HashSet::new();
    for leaf in r.descriptors.iter().flat_map(|d| d.source.leaves()) {
        let a = match *leaf {
            resource::Source::Loaded { load, .. } | resource::Source::Fetched { load, .. } => {
                t.loaded += 1;
                address(load)
            }
            resource::Source::Built { address, .. } => {
                t.built += 1;
                t.dynamic += usize::from(address.dynamic.is_some());
                Some(address)
            }
            resource::Source::Constant(_) => {
                t.constant += 1;
                None
            }
            resource::Source::Phi { .. }
            | resource::Source::Select { .. }
            | resource::Source::Lanes { .. }
            | resource::Source::LanePhi { .. } => {
                unreachable!("leaves are no phis, selects or per-lane choices")
            }
        };
        // Heaps hold dynamic resources, which no used entry lists; code
        // tables are no root parameter.
        // CODE and MEMORY are sentinel parameter indexes, not entries of
        // the root layout. A raw address has no used root to count; indexing
        // it here panicked the offline translator's resource census.
        if let Some(layout) = a.and_then(|a| p.layout.get(a.param))
            && !matches!(layout.root, RootType::ResourceHeap | RootType::SamplerHeap)
        {
            traced.insert(layout.user_data);
        }
    }
    // Root constants are listed as a CBV, read straight from the SGPRs.
    traced.extend(
        r.params
            .iter()
            .map(|&(_, param, _)| &p.layout[param])
            .filter(|l| l.root == RootType::Constants)
            .map(|l| l.user_data),
    );
    let listed: HashSet<u8> = p.used.iter().map(|u| u.user_data).collect();
    t.used += p.used.len();
    // Immediate samplers are literals in the code: the distinct sampler
    // values (decoded) are matched against the listed entries, which do not
    // say which value is whose.
    let mut values: Vec<emit::StaticSampler> = Vec::new();
    for d in r
        .descriptors
        .iter()
        .filter(|d| d.role == resource::Role::Sampler)
    {
        for leaf in d.source.leaves() {
            if let resource::Source::Constant(words) = leaf
                && let Ok(w) = <[u32; 4]>::try_from(&words[..words.len().min(4)])
            {
                let s = emit::StaticSampler::from_words(w);
                if !values.contains(&s) {
                    values.push(s);
                }
            }
        }
    }
    // Engines often declare equal samplers at several registers, so equal
    // values may stand for several entries, but never more values than
    // entries.
    let immediate = p
        .used
        .iter()
        .filter(|u| u.root == RootType::ImmediateSampler)
        .count();
    let samplers_match = !values.is_empty() && values.len() <= immediate;
    let matched = |u: &&victory_shader::UsedResource| {
        if u.root == RootType::ImmediateSampler {
            samplers_match
        } else {
            traced.contains(&u.user_data)
        }
    };
    for u in p.used.iter().filter(|u| !matched(u)) {
        *t.untraced_used
            .entry(format!("{:?} via {:?}", u.kind, u.root))
            .or_default() += 1;
    }
    t.unlisted += traced.difference(&listed).count();
}

fn tally_structured(program: &ir::Program, s: &structure::Structured, t: &mut Tally) {
    t.structured += 1;
    for (block, guards) in program.blocks.iter().zip(&s.guards) {
        t.vector += block
            .insts
            .iter()
            .filter(|i| i.read(ir::Reg::S(ir::EXEC)).is_some())
            .count();
        for &g in guards.iter().flatten() {
            t.guarded += 1;
            let support = s.bools.support(g);
            t.opaque += usize::from(support.iter().any(|a| matches!(a, Atom::Opaque(_))));
        }
    }
    for exit in &s.exits {
        if let LaneExit::Branch { when, .. } = *exit {
            if s.bools
                .support(when)
                .iter()
                .all(|a| matches!(a, Atom::Uniform(_)))
            {
                t.uniform_branches += 1;
            } else {
                t.lane_branches += 1;
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    #[test]
    fn carrier_batches_keep_all_files_and_isolate_oversized_ones() {
        use super::{PRECOMPILE_BATCH_FILES, batch_end};
        use std::path::PathBuf;
        let files: Vec<_> = [900, 300, 200, 100, 50, 0].into_iter()
            .enumerate().map(|(i, size)| (size, PathBuf::from(i.to_string()))).collect();
        let mut remaining = files.as_slice();
        let mut batches = Vec::new();
        while !remaining.is_empty() {
            let end = batch_end(remaining, 512);
            batches.push(remaining[..end].iter().map(|(n, _)| *n).collect::<Vec<_>>());
            remaining = &remaining[end..];
        }
        assert_eq!(batches, [vec![900], vec![300, 200], vec![100, 50, 0]]);
        let zero = vec![(0, PathBuf::new()); PRECOMPILE_BATCH_FILES + 1];
        assert_eq!(batch_end(&zero, 512), PRECOMPILE_BATCH_FILES);
        assert_eq!(batch_end(&[], 512), 0);
    }

    /// Shader dumps are game-derived, so a dump directory in the repo is refused.
    #[test]
    fn emit_dump_inside_repo_is_refused() {
        // SAFETY: no other test in this binary touches the environment.
        unsafe { std::env::set_var("VICTORY_EMIT_DUMP", env!("CARGO_MANIFEST_DIR")) };
        let missing = std::env::temp_dir().join("victory-translate-no-such-dir");
        let err = super::run(vec![missing], false, false, false, Some(1)).unwrap_err();
        // SAFETY: as above; unset so a later test's `run` is not refused.
        unsafe { std::env::remove_var("VICTORY_EMIT_DUMP") };
        assert!(
            matches!(
                err.downcast_ref(),
                Some(victory_core::PolicyError::InsideRepo { .. })
            ),
            "{err}"
        );
    }
}
