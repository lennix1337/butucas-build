//! `victory warm`: host pipelines made ahead of a run (`known_pipelines`), in
//! processes of their own: a compiler that crashes or hangs costs one pipeline.
//!
//! The parent names every known pipeline without making it (`Kept::name`, the
//! hash of all its host description holds), so that title pipelines that are
//! one on the host are made once, and one made before is not made again: the
//! names of those are kept by driver and by this program's path, and a change of
//! the translator costs the pipelines whose shaders it changed, not all of them.
//! The workers are few and have many threads: in one process the driver compiles a
//! program once however many pipelines want it, and its cache on disk (a database by
//! program path) has one writer; sixteen processes of one thread each took longer for the
//! same pipelines and more of the processor. Chunks hold pipelines that share a program.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use victory_hle::known_pipelines as known;

/// Pipelines a worker's thread is handed at once, about.
const CHUNK: usize = 24;
/// Worker processes at once (two, so that one works while the other is replaced).
const WORKERS: usize = 2;
/// A worker that holds this many bytes of its own takes no more and is replaced: the
/// compiler's and the translations' memory goes with it.
const HEAVY: u64 = 2 << 30;
/// A pipeline that takes longer is taken for one the compiler hangs on (the longest that
/// came out took 140 s, beside other work).
const LONGEST: Duration = Duration::from_secs(900);

/// As the runs count one that takes long.
const SLOW_MS: f64 = 1000.0;
/// A pipeline whose compile took this long goes into the host pipeline
/// library at the preload ([`into_library`]), drawn before or not. The driver's
/// own cache is no store to lean on for it: its files are capped (5.6 GB on
/// the PC of the play session of 3/12, against some 150,000 known pipelines)
/// and a name in the `made` list only says it was compiled once. In that
/// session 223 pipelines no earlier run had drawn were compiled at their
/// first draw, 203 of them listed as made; of 377 title pipelines made
/// again on a cold cache, 49 took over 500 ms (their translated code a median
/// of 89 KB, against 15 KB for those under 50 ms), and each one a draw waited
/// for was a freeze of the whole frame budget. A load from the library is a
/// few milliseconds. Under 100 ms the blob costs more room than a hitch of a
/// few frames is worth.
const STORE_MS: f64 = 100.0;

/// What ends a process that Ctrl+C reached (`STATUS_CONTROL_C_EXIT`): nothing of
/// its pipeline's doing.
const CONTROL_C: i32 = 0xC000_013A_u32 as i32;

fn hashed(parts: &[&[u8]]) -> String {
    let mut h = blake3::Hasher::new();
    for part in parts {
        h.update(part);
    }
    // The driver keeps what is made here by program path: made by another copy of
    // this program, a pipeline is not made for this one.
    let program = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    h.update(program.as_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// What a finished preload depends on: the translator with its settings, the
/// driver, and this program's path.
fn fingerprint() -> String {
    // ("store2": what a preload stores changed, heavy compiles of STORE_MS too; a preload
    // finished before it stored too little, and --if-needed must not take it as done.)
    let known = known::fingerprint();
    if std::env::var_os("VICTORY_SHADER_CACHE_META").is_some_and(|v| v == "1") {
        // v2 metadata has a different cache entry key, not different DXIL.
        // Do not accept a v1 preload marker and migrate every shader in play.
        hashed(&[b"store2", known.as_bytes(), b"meta2"])
    } else {
        hashed(&[b"store2", known.as_bytes()])
    }
}

/// What a pipeline stored in the host pipeline library (`host-pipelines*.bin`)
/// depends on besides its content hash (`Name`): only the driver version, not
/// this executable's path. Entries whose translated DXIL, root signature, and
/// state did not change keep the same `Name` and are reused across updates and
/// release folders (layer-style cache).
fn library_under() -> String {
    let mut h = blake3::Hasher::new();
    // v1 receipts did not distinguish PSO creation from durable storage.
    // Keep the actual driver library; revalidate old receipt names once.
    h.update(b"lib2-verified");
    h.update(&known::driver().to_le_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// The original receipt is still a useful hint for driver-cache warming,
/// but cannot certify library readiness without the exact persisted files.
fn stored_hints(dir: &Path) -> (PathBuf, HashSet<Name>) {
    let file = dir.join(format!("stored-{}.bin", library_under()));
    let bytes = std::fs::read(&file).unwrap_or_default();
    let (names, tail) = bytes.as_chunks::<16>();
    let names = if tail.is_empty() { names.iter().copied().collect() } else { HashSet::new() };
    (file, names)
}

fn segment_number(name: &str) -> Option<u64> {
    if name == "host-pipelines.bin" {
        return Some(0);
    }
    let number = name.strip_prefix("host-pipelines-")?.strip_suffix(".bin")?;
    let n: u64 = number.parse().ok()?;
    (n != 0 && n.to_string() == number).then_some(n)
}

fn segment_path(dir: &Path, n: u64) -> PathBuf {
    if n == 0 { dir.join("host-pipelines.bin") } else { dir.join(format!("host-pipelines-{n}.bin")) }
}

fn segment_hash(path: &Path) -> std::io::Result<String> {
    // No heap-sized copy of the driver blob. Exclude concurrent writes
    // while hashing; callers only run before the title starts.
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new().read(true).share_mode(1).open(path)?;
    if file.metadata()?.len() == 0 {
        return Err(std::io::Error::other("empty pipeline segment"));
    }
    let mut hash = blake3::Hasher::new();
    hash.update_reader(file)?;
    Ok(hash.finalize().to_hex().to_string())
}

/// The receipt is tied to the actual persisted files, not just the driver
/// and the existence of segment zero. Extra segments may have been appended
/// by gameplay; missing, replaced or changed certified segments invalidate
/// the old receipt. Legacy names remain hints, never proof of a load.
fn receipt_adapter() -> Option<String> {
    known::adapter_make()
}

fn receipt_valid(file: &Path, adapter: &str) -> bool {
    let check = || -> Option<bool> {
        let bytes = std::fs::read(file).ok()?;
        if bytes.is_empty() || !bytes.len().is_multiple_of(16) {
            return Some(false);
        }
        // The publisher writes sorted, unique 16-byte names. Never certify
        // a malformed or duplicated inventory, even with a matching digest.
        if bytes.as_chunks::<16>().0.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Some(false);
        }
        let manifest = std::fs::read_to_string(file.with_extension("segments")).ok()?;
        let mut lines = manifest.lines();
        let mut header = lines.next()?.split_ascii_whitespace();
        let digest = blake3::hash(&bytes).to_hex();
        if header.next()? != "v2" || header.next()? != digest.as_str() || header.next()? != adapter {
            return Some(false);
        }
        let count: usize = header.next()?.parse().ok()?;
        if header.next().is_some() || count == 0 {
            return Some(false);
        }
        let mut seen = HashSet::new();
        for line in lines {
            let (number, hash) = line.split_once(' ')?;
            let n: u64 = number.parse().ok()?;
            if !seen.insert(n) || segment_hash(&segment_path(file.parent()?, n)).ok()? != hash {
                return Some(false);
            }
        }
        Some(seen.len() == count)
    };
    check().unwrap_or(false)
}

fn atomic_receipt(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp-{}", path.extension().unwrap_or_default().to_string_lossy(), std::process::id()));
    let result = (|| {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_stored_receipt(dir: &Path, file: &Path, names: &HashSet<Name>, adapter: &str) -> Result<()> {
    let mut ordered: Vec<_> = names.iter().copied().collect();
    ordered.sort_unstable();
    let bytes = ordered.as_flattened();
    let mut segments = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if let Some(n) = entry.file_name().to_str().and_then(segment_number) {
            segments.push(n);
        }
    }
    segments.sort_unstable();
    anyhow::ensure!(!segments.is_empty(), "no persisted driver library segments");
    let mut manifest = format!("v2 {} {adapter} {}\n", blake3::hash(bytes).to_hex(), segments.len());
    for n in segments {
        manifest.push_str(&format!("{n} {}\n", segment_hash(&segment_path(dir, n))?));
    }
    // The manifest also hashes the name bytes, so an interrupted publication
    // cannot pair a new name list with an old segment receipt.
    atomic_receipt(file, bytes)?;
    atomic_receipt(&file.with_extension("segments"), manifest.as_bytes())?;
    Ok(())
}

fn receipt_token(file: &Path) -> Option<String> {
    let bytes = std::fs::read(file.with_extension("segments")).ok()?;
    Some(blake3::hash(&bytes).to_hex().to_string())
}

/// What a pipeline made under its name ([`known::Kept::name`]) depends on
/// besides: the driver, and this program's path.
fn made_under() -> String {
    // ("made2": the lists of "made" names of before kept no time, so no pipeline of
    // them could be told heavy; they are made again, once, at the next preload.)
    // Earlier receipts also recorded unsuccessful host creations. They are
    // not evidence that a pipeline was actually prepared by this driver.
    hashed(&[b"made3", &known::driver().to_le_bytes()])
}

fn folder() -> Result<PathBuf> {
    let cfg = victory_core::Config::load()?;
    Ok(cfg.cache_subdir("shaders")?.with_file_name("pipelines"))
}

pub fn reserve_library() -> Result<()> {
    let dir = folder()?;
    anyhow::ensure!(known::reserve_library(dir.clone()), "pipeline cache is owned by another process or cannot be locked: {}", dir.display());
    Ok(())
}

/// Where a finished `victory preload` writes the [`fingerprint`] it ran
/// under (one a line, the last [`KEPT_PRELOADS`]: going back to other settings
/// or an earlier translator preloads nothing again), for `victory preload --if-needed` (the launcher's start).
const PRELOADED: &str = "preloaded.txt";
/// The title pipelines whose compile took [`STORE_MS`] or more, one key a line.
const HEAVY_FILE: &str = "heavy-pipelines.txt";
const KEPT_PRELOADS: usize = 16;

/// VICTORY_PRELOAD_COMPUTE=1: also prepare known, single-stage compute
/// pipelines not drawn in earlier runs. A one-time dispatch may wait for
/// seconds on its first use; preloading only previously used keys missed
/// one such known pipeline in the December 12 controls. No live wait or
/// dispatch policy is changed. Off until the larger cohort is qualified.
fn preload_compute() -> bool {
    std::env::var_os("VICTORY_PRELOAD_COMPUTE").is_some_and(|v| v == "1")
}

/// Hash the inventory offered to the library, not timings (which change every session).
/// A growing book can also make an earlier requested key available to warm.
fn inventory_key(early: &str, slow: &str, heavy: &str, book: [(u64, u128); 2], all: bool, compute: bool) -> String {
    let mut keys: Vec<_> = early_list(early).into_keys().chain(slow_list(slow)).chain(heavy_list(heavy)).collect();
    keys.sort_unstable();
    keys.dedup();
    let mut h = blake3::Hasher::new();
    // v4 includes the slow and heavy candidates that the library also stores.
    h.update(b"used4-library-candidates");
    h.update(&[u8::from(all)]);
    // Preserve existing receipts when the additional cohort is off.
    if compute {
        h.update(b"known-compute1");
    }
    for (bytes, modified) in book {
        h.update(&bytes.to_le_bytes());
        h.update(&modified.to_le_bytes());
    }
    for key in keys {
        h.update(&(key.len() as u64).to_le_bytes());
        h.update(key.as_bytes());
    }
    h.finalize().to_hex()[..16].to_owned()
}

fn inventory(dir: &Path, all: bool) -> Option<String> {
    let read = |name| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let identity = |file: &str| {
        let meta = std::fs::metadata(dir.join(file)).ok()?;
        let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
        (meta.is_file() && meta.len() != 0).then_some((meta.len(), modified))
    };
    Some(inventory_key(
        &read("early-pipelines.txt"), &read("slow-pipelines.txt"), &read(HEAVY_FILE),
        [identity("known-pipelines.bin")?, identity("known-shaders.bin")?], all, preload_compute(),
    ))
}

/// Shader readiness and readiness for the current learned pipeline inventory.
/// A legacy one-word record still certifies the shaders; it cannot certify
/// an inventory that might have grown since that preload.
pub fn preload_status(all: bool) -> Result<(bool, bool)> {
    let dir = folder()?;
    let record = std::fs::read_to_string(dir.join(PRELOADED)).unwrap_or_default();
    let base = fingerprint();
    let receipt = dir.join(format!("stored-{}.bin", library_under()));
    let pipelines = inventory(&dir, all).is_some_and(|inventory| {
        receipt_token(&receipt).is_some_and(|token| same_inventory(&record, &base, &inventory, &token))
            && receipt_adapter().is_some_and(|adapter| receipt_valid(&receipt, &adapter))
    });
    Ok((same_preload(&record, &base), pipelines))
}

/// Records that a preload finished under the current fingerprint.
pub fn mark_preloaded(all: bool, pipelines_ready: bool) -> Result<()> {
    let dir = folder()?;
    let file = dir.join(PRELOADED);
    let base = fingerprint();
    let receipt = dir.join(format!("stored-{}.bin", library_under()));
    let now = if let Some((inventory, token)) = inventory(&dir, all).filter(|_| pipelines_ready).zip(receipt_token(&receipt)) {
        format!("{base} {inventory} {token}")
    } else {
        base.clone()
    };
    let before = std::fs::read_to_string(&file).unwrap_or_default();
    let mut lines: Vec<&str> = before.lines().map(str::trim).filter(|l| {
        !l.is_empty() && *l != now
            && (pipelines_ready || l.split_whitespace().next() != Some(base.as_str()))
    }).collect();
    lines.drain(..lines.len().saturating_sub(KEPT_PRELOADS - 1));
    lines.push(&now);
    atomic_receipt(&file, lines.join("\n").as_bytes()).with_context(|| format!("writing {}", file.display()))
}

fn same_preload(record: &str, fingerprint: &str) -> bool {
    record.lines().any(|l| l.split_whitespace().next() == Some(fingerprint))
}

fn same_inventory(record: &str, fingerprint: &str, inventory: &str, token: &str) -> bool {
    record.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some(fingerprint) && words.next() == Some(inventory) && words.next() == Some(token) && words.next().is_none()
    })
}

/// A host pipeline's name, as bytes.
type Name = [u8; 16];

fn name_bytes(name: &str) -> Option<Name> {
    let mut bytes = [0; 16];
    for (at, b) in bytes.iter_mut().enumerate() {
        *b = u8::from_str_radix(name.get(2 * at..2 * at + 2)?, 16).ok()?;
    }
    Some(bytes)
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

/// The names of the selected pipelines, indexed by their original book
/// positions. An inventory-only warm need not translate unused PSOs.
fn names(book: &known::Kept, selected: &[usize]) -> Vec<Option<Name>> {
    let next = AtomicUsize::new(0);
    let all = Mutex::new(vec![None; book.count()]);
    std::thread::scope(|s| {
        for _ in 0..cores() {
            s.spawn(|| {
                const RUN: usize = 64;
                loop {
                    let at = next.fetch_add(RUN, Ordering::Relaxed);
                    if at >= selected.len() {
                        return;
                    }
                    let run: Vec<(usize, Option<Name>)> = selected[at..selected.len().min(at + RUN)].iter()
                        .map(|&n| (n, book.name(n).and_then(|name| name_bytes(&name))))
                        .collect();
                    let mut all = lock(&all);
                    for (n, name) in run {
                        all[n] = name;
                    }
                }
            });
        }
    });
    all.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// The early list's keys with their places, first drawn first. A line a
/// pipeline ("key frame ms"; the key alone from a list before the times).
fn early_list(text: &str) -> HashMap<&str, usize> {
    text.lines().enumerate().filter_map(|(at, line)| Some((line.split_whitespace().next()?, at))).collect()
}

fn slow_list(text: &str) -> HashSet<&str> {
    text.lines().filter_map(|l| l.split(' ').next()).filter(|k| !k.is_empty()).collect()
}

fn heavy_list(text: &str) -> HashSet<&str> {
    text.lines().map(str::trim).filter(|k| !k.is_empty()).collect()
}

// Used graphics/compute first, then known expensive pipelines, then the
// additional compute cohort. Both preload stages use the same admission
// and ordering, so a costly graphics miss is not left for the parent.
fn priority(early: Option<usize>, expensive: bool, compute: bool) -> (u8, usize) {
    match early {
        Some(at) => (0, at),
        None if expensive => (1, 0),
        None if compute => (2, 0),
        None => (3, 0),
    }
}

pub fn run(
    jobs: Option<usize>,
    limit: Option<usize>,
    again: bool,
    used: bool,
    list_no_host: bool,
    worker: bool,
) -> Result<bool> {
    // the listed programs are made as a run with host ray tracing makes them.
    #[cfg(windows)]
    if victory_gpu::bvh::on() && victory_gpu::bvh::supported() {
        victory_gpu::bvh::substitute();
    }
    let dir = folder()?;
    if worker {
        return work(&dir, jobs.unwrap_or(1).max(1)).map(|()| true);
    }
    let began = Instant::now();
    // (A first preload on a PC no run has written pipelines down on yet: none known.)
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    known::use_translations(dir.with_file_name("shaders"));
    let Some(book) = known::Kept::open(&dir) else {
        println!("no pipelines known yet");
        return Ok(false);
    };
    let fingerprint = made_under();
    let made_file = dir.join(format!("made-{fingerprint}.bin"));
    let bad_file = dir.join("warm-bad.txt");
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    let (early, slow, bad) = (read("early-pipelines.txt"), read("slow-pipelines.txt"), read("warm-bad.txt"));
    let (early, slow) = (early_list(&early), slow_list(&slow));
    let heavy_text = read(HEAVY_FILE);
    let heavy = heavy_list(&heavy_text);
    // Refusals are kept under the fingerprint too: a failure of an older
    // driver (or of an unversioned log) is tried again.
    let bad: HashSet<Name> = recorded_keys(&bad, &fingerprint).into_iter().filter_map(name_bytes).collect();
    let mut made: HashSet<Name> = std::fs::read(&made_file).unwrap_or_default().as_chunks::<16>().0.iter().copied().collect();
    // Reuse pipelines whose content hash (`Name`) is already stored in
    // `host-pipelines*.bin` for this driver, even across translator updates or
    // new release folders.
    let (_, in_library) = stored_hints(&dir);
    made.extend(in_library);
    // Each pipeline's place: those earlier runs drew with in the order they
    // first did, then those that took long, then the others.
    let compute = preload_compute();
    let place = |n: usize| {
        let key = book.key(n);
        priority(early.get(key.as_str()).copied(), slow.contains(key.as_str()) || heavy.contains(key.as_str()),
            compute && book.is_compute(n))
    };
    let places: Vec<(u8, usize)> = (0..book.count()).map(place).collect();
    let mut order: Vec<usize> = (0..book.count()).collect();
    order.sort_by_key(|&n| places[n]);
    if used && !list_no_host {
        order.retain(|&n| places[n].0 < 3);
    }
    let considered = order.len();
    let names = names(&book, &order);
    // (The workers have their own.)
    known::forget();
    let named_s = began.elapsed().as_secs_f64();
    let (mut seen, mut refused) = (HashSet::new(), 0);
    let mut all: Vec<usize> = Vec::new();
    for n in order {
        let Some(name) = names[n] else {
            refused += 1;
            if let Some(line) = no_host_line(list_no_host, false, &fingerprint, &book.key(n)) {
                println!("{line}");
            }
            continue;
        };
        if seen.insert(name) && (again || !made.contains(&name)) && !bad.contains(&name) && (!used || places[n].0 < 3) {
            all.push(n);
        }
    }
    all.truncate(limit.unwrap_or(usize::MAX));
    let chunks = chunks(&book, all.clone(), &places);
    let jobs = jobs.unwrap_or_else(cores).max(1);
    println!(
        "{} pipelines known, {considered} considered, {} on the host ({refused} have none; named in {named_s:.0} s), {} made before ({fingerprint}), {} bad; {} to make, {jobs} threads",
        book.count(),
        seen.len(),
        seen.iter().filter(|n| made.contains(*n)).count(),
        bad.len(),
        all.len()
    );
    let _ = std::io::stdout().flush();
    let state = Mutex::new((Vec::<f64>::new(), 0usize, 0usize));
    let append = |file: &Path| std::fs::OpenOptions::new().create(true).append(true).open(file);
    let made_out = Mutex::new(append(&made_file)?);
    // (Read back by the runs: these are made beside the others, not before.)
    let slow_out = Mutex::new(append(&dir.join("slow-pipelines.txt"))?);
    // (Read back by `into_library`: the pipelines worth a place in the library.)
    let heavy_out = Mutex::new(append(&dir.join(HEAVY_FILE))?);
    let mut bad_out = append(&bad_file)?;
    let each = |n: usize, ms: f64, there: bool| {
        if let Some(line) = no_host_line(list_no_host, there, &fingerprint, &book.key(n)) {
            println!("{line}");
        }
        if ms >= SLOW_MS {
            let _ = writeln!(lock(&slow_out), "\n{} {ms:.0}", book.key(n));
        }
        if ms >= STORE_MS {
            let _ = writeln!(lock(&heavy_out), "\n{}", book.key(n));
        }
        if there {
            let _ = lock(&made_out).write_all(&names[n].unwrap_or_default());
        }
        tell(&state, ms, there, all.len(), began);
    };
    let queue = Mutex::new(VecDeque::from(chunks));
    let (suspects, failure) = (Mutex::new(Vec::new()), Mutex::new(None));
    let workers = WORKERS.min(jobs);
    std::thread::scope(|s| {
        for w in 0..workers {
            let threads = jobs / workers + usize::from(w < jobs % workers);
            let (queue, suspects, failure, each) = (&queue, &suspects, &failure, &each);
            s.spawn(move || {
                while lock(failure).is_none() && !lock(queue).is_empty() {
                    match run_worker(threads, queue, each) {
                        Ok(None) => {}
                        Ok(Some((at, _))) => lock(suspects).extend(at),
                        Err(e) => {
                            lock(failure).get_or_insert(e);
                        }
                    }
                }
            });
        }
    });
    // Those a worker that died was at: each again in a worker of its own, which tells the
    // one that did it from those made beside it.
    for n in suspects.into_inner().unwrap_or_else(|e| e.into_inner()) {
        if lock(&failure).is_some() {
            break;
        }
        match run_worker(1, &Mutex::new(VecDeque::from([vec![n]])), &each) {
            Ok(None) => {}
            Ok(Some((_, why))) => {
                let name = names[n].unwrap_or_default().map(|b| format!("{b:02x}")).concat();
                println!("pipeline {n} {}: {why}", book.key(n));
                let _ = writeln!(bad_out, "{fingerprint} {name} {why}");
                lock(&state).2 += 1;
            }
            Err(e) => {
                lock(&failure).get_or_insert(e);
            }
        }
    }
    let (mut times, no_host, crashed) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times.get((times.len() as f64 * q) as usize).copied().unwrap_or(0.0);
    println!(
        "{} made in {:.0} s ({no_host} have no host pipeline, {crashed} ended their process); ms each: median {:.1}, p90 {:.1}, p99 {:.1}, most {:.0}, sum {:.0} s",
        times.len(),
        began.elapsed().as_secs_f64(),
        at(0.5),
        at(0.9),
        at(0.99),
        times.last().copied().unwrap_or(0.0),
        times.iter().sum::<f64>() / 1e3
    );
    match failure.into_inner().unwrap_or_else(|e| e.into_inner()) {
        Some(error) => Err(error),
        None => Ok(book.count() != 0 && no_host == 0 && crashed == 0),
    }
}

/// Counts a pipeline that was made, and says how far it is now and then.
fn tell(state: &Mutex<(Vec<f64>, usize, usize)>, ms: f64, there: bool, total: usize, began: Instant) {
    let mut state = lock(state);
    state.0.push(ms);
    state.1 += usize::from(!there);
    let count = state.0.len();
    if count == 250 || count.is_multiple_of(1000) {
        let s = began.elapsed().as_secs_f64();
        let pct = 100.0 * count as f64 / total as f64;
        // Early pipelines are the slowest, so linear ETA before 5,000 is inflated.
        if count >= 5000 {
            let left = s / count as f64 * total.saturating_sub(count) as f64;
            println!("{count} of {total} pipelines ({pct:.0} %), {s:.0} s, about {:.0} min left", left / 60.0);
        } else {
            println!("{count} of {total} pipelines ({pct:.0} %), {s:.0} s");
        }
        let _ = std::io::stdout().flush();
    }
}

/// `all` in the order to make them in, cut into chunks: those that share their
/// heaviest program together, in the order of the first of them.
fn chunks(book: &known::Kept, all: Vec<usize>, places: &[(u8, usize)]) -> Vec<Vec<usize>> {
    let with = all.into_iter().map(|n| (book.parts(n), n)).collect();
    chunks_by_parts(with, places)
}

fn chunks_by_parts(mut with: Vec<(Vec<[u8; 32]>, usize)>, places: &[(u8, usize)]) -> Vec<Vec<usize>> {
    // Shader locality must not move an unused pipeline ahead of a higher
    // priority class merely because they share a program.
    let mut first: HashMap<(u8, [u8; 32]), (u8, usize)> = HashMap::new();
    for (parts, n) in &with {
        let place = first.entry((places[*n].0, parts.first().copied().unwrap_or_default())).or_insert(places[*n]);
        *place = (*place).min(places[*n]);
    }
    with.sort_by_cached_key(|(parts, n)| (first[&(places[*n].0, parts.first().copied().unwrap_or_default())], parts.clone(), *n));
    let mut chunks: Vec<Vec<usize>> = Vec::new();
    let mut last = [0; 32];
    let mut last_class = u8::MAX;
    for (parts, n) in with {
        let lead = parts.first().copied().unwrap_or_default();
        match chunks.last_mut() {
            Some(chunk) if places[n].0 == last_class && chunk.len() < CHUNK && (lead == last || chunk.len() < CHUNK / 2) => chunk.push(n),
            _ => chunks.push(vec![n]),
        }
        last = lead;
        last_class = places[n].0;
    }
    chunks
}

/// Collects what was recorded under `fingerprint`. Failures from an older
/// fingerprint or an unversioned log are tried again.
fn recorded_keys<'a>(records: &'a str, fingerprint: &str) -> HashSet<&'a str> {
    records
        .lines()
        .filter_map(|line| {
            let (of, rest) = line.split_once(' ')?;
            if of != fingerprint {
                return None;
            }
            rest.split_ascii_whitespace().next()
        })
        .collect()
}

/// The line `--list-no-host` prints for a pipeline the host made nothing for.
/// The same confirmed refusal on `--again` prints the same pair, even if its
/// archive index changes.
fn no_host_line(list: bool, made_host: bool, fingerprint: &str, key: &str) -> Option<String> {
    (list && !made_host).then(|| format!("no-host {fingerprint} {key}"))
}

/// `victory preload`'s last step: the pipelines a run makes while it loads
/// (the early list) and those that take [`STORE_MS`] or more, made again in this
/// process and stored in the host pipeline library the runs load at their
/// start. `run` made them in processes of their own first, so the driver has
/// them and they come quickly; those that ended a process are left out. Not
/// all the known ones: one process holding the compiler's memory for 88,000
/// pipelines is what `AT_ONCE` keeps `run` from.
pub fn into_library(jobs: Option<usize>) -> Result<bool> {
    let dir = folder()?;
    let cfg = victory_core::Config::load()?;
    known::use_library(cfg.cache_subdir("shaders")?);
    let Some(book) = known::Kept::open(&dir) else { return Ok(false) };
    let began = Instant::now();
    let wanted = wanted(&dir, &book);
    store_all(jobs, &dir, &book, &wanted, began, forgotten(&book, &wanted))
}

/// Lets the driver finish the code of the library's pipelines, at most `limit` ([`known::wait_driver_quiet`]): it hands out
/// a quickly compiled one first and compiles it again behind, which a preload that ends right after the last pipeline
/// threw away. What it did is kept in its own store for this executable, so only names not finished before are loaded
/// here (`driver-done-*.bin`), the early ones first; a wait that was cut short goes on at the next preload, from where
/// the driver was. 1,425 pipelines took it 96 to 137 s on four threads; loaded again after that, 4.5 s in all.
pub fn finish_driver(limit: Duration) -> Result<()> {
    let dir = folder()?;
    let Some(book) = known::Kept::open(&dir) else { return Ok(()) };
    let file = dir.join(format!("driver-done-{}.bin", driver_store_under()));
    let mut done: HashSet<Name> = std::fs::read(&file).unwrap_or_default().as_chunks::<16>().0.iter().copied().collect();
    let indices: Vec<_> = wanted(&dir, &book).into_iter().map(|(_, n)| n).collect();
    let named = names(&book, &indices);
    let (groups, _) = group_names(&indices, &named);
    let left: Vec<(Name, usize)> = groups.into_iter().filter(|g| !done.contains(&g.0)).map(|g| (g.0, g.1)).collect();
    if left.is_empty() || limit.is_zero() {
        return Ok(());
    }
    println!(
        "The driver is making the best code of {} pipelines (up to {} s; the game may start before it is over, it goes on the next time).",
        left.len(),
        limit.as_secs()
    );
    let began = Instant::now();
    let next = AtomicUsize::new(0);
    let loaded = Mutex::new(Vec::<Name>::new());
    std::thread::scope(|s| {
        for _ in 0..cores().max(1) {
            crate::translate::worker().spawn_scoped(s, || {
                while let Some(&(name, n)) = left.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if began.elapsed() >= limit {
                        return;
                    }
                    // (As a run makes it: from the library, or by the driver where the library does not take it. One the
                    // driver refuses has no better code to wait for either.)
                    let _ = book.make(n);
                    lock(&loaded).push(name);
                }
            }).expect("a translation worker thread");
        }
    });
    known::forget();
    let mut told = Instant::now();
    let finished = known::wait_driver_quiet(limit.saturating_sub(began.elapsed()), |spent| {
        if told.elapsed() >= Duration::from_secs(15) {
            told = Instant::now();
            println!("the driver still works: {:.0} s, {spent:.0} s of processor", began.elapsed().as_secs_f64());
            let _ = std::io::stdout().flush();
        }
    });
    let loaded = loaded.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "{} of {} pipelines with the driver, {} after {:.0} s",
        loaded.len(),
        left.len(),
        if finished { "all finished" } else { "not finished yet" },
        began.elapsed().as_secs_f64()
    );
    if finished {
        done.extend(loaded);
        let mut names: Vec<Name> = done.into_iter().collect();
        names.sort_unstable();
        atomic_receipt(&file, names.as_flattened())?;
    }
    Ok(())
}

/// How long a preload lets the driver work ([`finish_driver`]): `VICTORY_DRIVER_WAIT` in seconds (0: not at all), else
/// five minutes before a game (`--if-needed`) and an hour where the preload is what was asked for.
pub fn driver_wait(before_a_game: bool) -> Duration {
    let asked = std::env::var("VICTORY_DRIVER_WAIT").ok().and_then(|v| v.trim().parse().ok());
    Duration::from_secs(asked.unwrap_or(if before_a_game { 300 } else { 3600 }))
}

/// What the driver's store of finished code goes by: the driver and the executable's path.
fn driver_store_under() -> String {
    let path = std::env::current_exe().unwrap_or_default();
    hashed(&[b"driver-done1", &known::driver().to_le_bytes(), path.as_os_str().as_encoded_bytes()])
}

/// The start of a game whose preload is complete by its receipts: whether the driver still has the code of the
/// library's pipelines ([`forgotten`]), and all of them loaded once more where it has not. `None`: it has.
pub fn remind_driver() -> Result<Option<bool>> {
    let dir = folder()?;
    let cfg = victory_core::Config::load()?;
    known::use_library(cfg.cache_subdir("shaders")?);
    let Some(book) = known::Kept::open(&dir) else { return Ok(None) };
    let began = Instant::now();
    let wanted = wanted(&dir, &book);
    if !forgotten(&book, &wanted) {
        return Ok(None);
    }
    println!("The driver no longer has the compiled pipelines of this program: loading them once more.");
    // (nor what it had made of them behind)
    let _ = std::fs::remove_file(dir.join(format!("driver-done-{}.bin", driver_store_under())));
    store_all(None, &dir, &book, &wanted, began, true).map(Some)
}

/// Whether the driver lost its compiled code of the pipelines in our library. A pipeline of the library holds a
/// name of that code, not the code: that lies in a store Windows keeps for each executable (`%LOCALAPPDATA%\D3DSCache`)
/// and in the driver's own files. Where that code is gone the library still answers every load while the driver compiles
/// (11,810 loads in 74 to 84 s with the store off or never filled, 5 s with it). What looked like the driver dropping it
/// after a game was the store being read compressed from the disk: [`crate::driver_store`]. 48 of the pipelines a run loads first are timed; over
/// [`FORGOTTEN_MS`] on average is a loss.
fn forgotten(book: &known::Kept, wanted: &[((u8, usize), usize)]) -> bool {
    const FORGOTTEN_MS: f64 = 12.0;
    let first = &wanted[..wanted.len().min(2700)];
    let sample: Vec<usize> = first.iter().step_by((first.len() / 48).max(1)).map(|&(_, n)| n).collect();
    let (mut loads, mut spent, mut opened) = (0u32, 0.0, false);
    let named = names(book, &sample); // (by place in the book)
    for &n in &sample {
        let Some(name) = named[n] else { continue };
        let expected = name.map(|b| format!("{b:02x}")).concat();
        let at = Instant::now();
        // (the first also opens the device, the library's files and the store, which is made plain before the timing)
        let loaded = book.make_cached(n, &expected) == Some(known::CachedOutcome::Loaded);
        if !opened {
            opened = true;
            crate::driver_store::make_plain();
        } else if loaded {
            loads += 1;
            spent += at.elapsed().as_secs_f64() * 1e3;
        }
    }
    let mean = spent / f64::from(loads.max(1));
    println!("the driver's copy of the library's pipelines: {loads} looked at, {mean:.1} ms each");
    loads >= 8 && mean > FORGOTTEN_MS
}

/// The pipelines worth a place in the library: one of each host pipeline, the early ones first.
fn wanted(dir: &Path, book: &known::Kept) -> Vec<((u8, usize), usize)> {
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    let (early, slow, heavy) = (read("early-pipelines.txt"), read("slow-pipelines.txt"), read(HEAVY_FILE));
    let (early, slow) = (early_list(&early), slow_list(&slow));
    let heavy = heavy_list(&heavy);
    let compute = preload_compute();
    let mut wanted: Vec<((u8, usize), usize)> = (0..book.count())
        .filter_map(|n| {
            let key = book.key(n);
            let place = priority(early.get(key.as_str()).copied(), slow.contains(key.as_str()) || heavy.contains(key.as_str()),
                compute && book.is_compute(n));
            (place.0 < 3).then_some((place, n))
        })
        .collect();
    wanted.sort_unstable();
    wanted
}

/// `again`: those an earlier preload stored are loaded too, for the driver to have their code ([`forgotten`]).
fn store_all(
    jobs: Option<usize>, dir: &Path, book: &known::Kept, wanted: &[((u8, usize), usize)], began: Instant, again: bool,
) -> Result<bool> {
    // (Only the refusals of this driver: `run` just made them.)
    let bad = std::fs::read_to_string(dir.join("warm-bad.txt")).unwrap_or_default();
    let bad: HashSet<Name> = recorded_keys(&bad, &made_under()).into_iter().filter_map(name_bytes).collect();
    let threads = jobs.unwrap_or_else(cores).max(1);
    // Those an earlier preload stored are not loaded out of the library to find that they are in it
    // (12,124 of them took 44 s, and nothing was written); keyed by driver only so
    // unchanged pipelines are reused across updates and release folders.
    let (stored_file, mut stored) = stored_hints(dir);
    let adapter = receipt_adapter().context("pipeline library adapter unavailable")?;
    let receipt_current = receipt_valid(&stored_file, &adapter);
    if !receipt_current {
        // Load each requested description before rebuilding anything. The
        // old receipt only avoided the separate driver-cache warming pass.
        stored.clear();
    }
    let fresh = Mutex::new(Vec::<Name>::new());
    let reloaded = AtomicUsize::new(0);
    let newly_stored = AtomicUsize::new(0);
    println!("into the pipeline library: {} pipelines (loading and slow ones), {threads} threads", wanted.len());
    // Group equal host names before making them. A duplicate is prepared
    // only if its representative was successfully prepared; inserting into
    // a shared `seen` set before the creation used to count failures as hits.
    let indices: Vec<_> = wanted.iter().map(|&(_, n)| n).collect();
    let named = names(book, &indices);
    let (groups, unnamed) = group_names(&indices, &named);
    let (next, count, made, failed) = (AtomicUsize::new(0), AtomicUsize::new(unnamed), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for _ in 0..threads {
            crate::translate::worker().spawn_scoped(s, || {
                while let Some(&(name, n, equivalents)) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if !bad.contains(&name) {
                        let there = (!again && stored.contains(&name)) || {
                            let expected = name.map(|b| format!("{b:02x}")).concat();
                            let made = book.make_cached(n, &expected);
                            if let Some(outcome) = made {
                                match outcome {
                                    known::CachedOutcome::Loaded => &reloaded,
                                    known::CachedOutcome::Stored => &newly_stored,
                                }.fetch_add(1, Ordering::Relaxed);
                                lock(&fresh).push(name);
                            }
                            made.is_some()
                        };
                        if there {
                            made.fetch_add(equivalents, Ordering::Relaxed);
                        } else {
                            failed.fetch_add(equivalents, Ordering::Relaxed);
                        }
                    } else {
                        failed.fetch_add(equivalents, Ordering::Relaxed);
                    }
                    let n = count.fetch_add(equivalents, Ordering::Relaxed) + equivalents;
                    if n / 500 != (n - equivalents) / 500 {
                        println!("{n} of {} library entries processed, {:.0} s", wanted.len(), began.elapsed().as_secs_f64());
                        let _ = std::io::stdout().flush();
                    }
                }
            }).expect("a translation worker thread");
        }
    });
    let fresh = fresh.into_inner().unwrap_or_else(|e| e.into_inner());
    let durable = fresh.is_empty() || known::keep_library();
    if durable && !fresh.is_empty() {
        // A segment the driver rejected may have been removed by open().
        // Never bind its old names to the newly persisted files.
        if receipt_current && !receipt_valid(&stored_file, &adapter) {
            stored.clear();
            stored.extend(fresh.iter().copied());
            write_stored_receipt(dir, &stored_file, &stored, &adapter)?;
            eprintln!("Previously certified segments changed; the remaining names must be checked by another preload.");
            return Ok(false);
        }
        stored.extend(fresh.iter().copied());
        // (nothing new to certify when they were only loaded again)
        if newly_stored.load(Ordering::Relaxed) != 0 || !receipt_current || !again {
            write_stored_receipt(dir, &stored_file, &stored, &adapter)?;
        }
    }
    if !durable {
        eprintln!("Pipeline library save was incomplete; new verified names were not recorded.");
    }
    println!("Exact host names: {} reloaded by driver, {} newly stored, {} previously certified",
        reloaded.load(Ordering::Relaxed), newly_stored.load(Ordering::Relaxed), stored.len().saturating_sub(fresh.len()));
    println!(
        "{} of {} in the pipeline library ({} of them now, {} failed, {} without a host name) in {:.0} s",
        made.load(Ordering::Relaxed),
        wanted.len(),
        fresh.len(),
        failed.load(Ordering::Relaxed),
        unnamed,
        began.elapsed().as_secs_f64()
    );
    Ok(book.count() != 0 && !groups.is_empty() && durable && unnamed == 0 && failed.load(Ordering::Relaxed) == 0)
}

/// Reconstruct the exact host descriptions from the current known compute
/// book and require actual driver loads, even for names in the receipt.
/// No dispatch is submitted and a miss cannot fall through to compilation.
pub fn verify_compute_library() -> Result<bool> {
    let began = Instant::now();
    let dir = folder()?;
    let cfg = victory_core::Config::load()?;
    known::use_library_read_only(cfg.cache_subdir("shaders")?);
    let Some(book) = known::Kept::open(&dir) else { return Ok(false) };
    let (receipt, recorded) = stored_hints(&dir);
    println!("compute library verification: {} persisted name receipts, segment receipt valid={}", recorded.len(),
        receipt_adapter().is_some_and(|adapter| receipt_valid(&receipt, &adapter)));
    let indices: Vec<_> = (0..book.count()).filter(|&n| book.is_compute(n)).collect();
    let named = names(&book, &indices);
    let (groups, unnamed) = group_names(&indices, &named);
    let (next, loaded, loaded_records, recorded_count, recorded_loaded) =
        (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    // Bound concurrent driver work; each PSO is released before the next.
    let threads = cores().min(4);
    std::thread::scope(|s| {
        for _ in 0..threads {
            crate::translate::worker().spawn_scoped(s, || {
                while let Some(&(name, n, equivalents)) = groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let expected = name.map(|b| format!("{b:02x}")).concat();
                    let in_receipt = recorded.contains(&name);
                    recorded_count.fetch_add(usize::from(in_receipt), Ordering::Relaxed);
                    if book.make_cached(n, &expected) == Some(known::CachedOutcome::Loaded) {
                        loaded.fetch_add(1, Ordering::Relaxed);
                        loaded_records.fetch_add(equivalents, Ordering::Relaxed);
                        recorded_loaded.fetch_add(usize::from(in_receipt), Ordering::Relaxed);
                    } else {
                        println!("compute library miss: {} receipt={in_receipt}", book.key(n));
                    }
                }
            }).expect("a translation worker thread");
        }
    });
    let loaded = loaded.load(Ordering::Relaxed);
    println!("compute library: {loaded}/{} distinct host names actually loaded, {}/{} title records, {unnamed} unnamed; {}/{} receipt names actually loaded; {:.2} s, private bytes {}",
        groups.len(), loaded_records.load(Ordering::Relaxed), indices.len(), recorded_loaded.load(Ordering::Relaxed),
        recorded_count.load(Ordering::Relaxed), began.elapsed().as_secs_f64(), known::held());
    Ok(!indices.is_empty() && unnamed == 0 && loaded == groups.len())
}

/// Keep the first (highest-priority) representative of each host name and
/// the number of title pipelines it represents. Missing names are not hits.
fn group_names(indices: &[usize], names: &[Option<Name>]) -> (Vec<(Name, usize, usize)>, usize) {
    let mut slots = HashMap::<Name, usize>::new();
    let mut groups: Vec<(Name, usize, usize)> = Vec::new();
    let mut unnamed = 0;
    for &n in indices {
        let Some(name) = names.get(n).copied().flatten() else {
            unnamed += 1;
            continue;
        };
        let slot = *slots.entry(name).or_insert_with(|| {
            let slot = groups.len();
            groups.push((name, n, 0));
            slot
        });
        groups[slot].2 += 1;
    }
    (groups, unnamed)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a worker's thread has in hand.
#[derive(Default)]
struct Hand {
    /// Of its chunk: the rest, the one it is at first.
    rest: VecDeque<usize>,
    /// Since when it is at that one.
    at: Option<Instant>,
}

impl Hand {
    /// One line of the thread's ("at n", "made n ms there"); `Some` when it finishes a
    /// pipeline. Lines in the wrong order or out of the chunk are errors, so that a confused
    /// worker never marks a pipeline made or bad.
    fn record(&mut self, kind: &str, words: &mut std::str::SplitAsciiWhitespace) -> Result<Option<(usize, f64, bool)>> {
        let n: usize = words.next().context("missing warm worker index")?.parse()?;
        anyhow::ensure!(self.rest.front() == Some(&n), "unexpected warm worker index {n}");
        if kind == "at" {
            anyhow::ensure!(self.at.is_none() && words.next().is_none(), "invalid warm worker start for {n}");
            self.at = Some(Instant::now());
            return Ok(None);
        }
        let ms: f64 = words.next().context("missing warm worker duration")?.parse()?;
        let there = match words.next() {
            Some("0") => false,
            Some("1") => true,
            _ => anyhow::bail!("invalid warm worker result for {n}"),
        };
        anyhow::ensure!(
            self.at.take().is_some() && ms.is_finite() && ms >= 0.0 && words.next().is_none(),
            "invalid warm worker completion for {n}"
        );
        self.rest.pop_front();
        Ok(Some((n, ms, there)))
    }
}

/// The pipelines a worker that ended was at, and why it ended.
type Died = (Vec<usize>, String);

/// Runs a worker of `threads` threads over `queue` until that is empty or the worker's
/// memory is full. `None`: it ended well. A worker that died gives back the chunks it had to
/// the queue but for the pipelines it was at.
fn run_worker(threads: usize, queue: &Mutex<VecDeque<Vec<usize>>>, each: &(impl Fn(usize, f64, bool) + Sync)) -> Result<Option<Died>> {
    let spawned = std::env::current_exe().and_then(|exe| {
        use std::os::windows::process::CommandExt;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        // (Ctrl+C is the parent's: its end closes the worker's input, which ends the worker.)
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        Command::new(exe)
            .args(["warm", "--worker", "--jobs", &threads.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
    });
    let mut process = spawned.context("starting the pipeline warm worker")?;
    let (input, output) = (process.stdin.take(), process.stdout.take());
    let process = Arc::new(Mutex::new(process));
    let hands: Vec<Mutex<Hand>> = (0..threads).map(|_| Mutex::default()).collect();
    let (over, hung) = (AtomicBool::new(false), AtomicBool::new(false));
    let read = std::thread::scope(|s| {
        s.spawn(|| watch(&process, &hands, &over, &hung));
        let read = (|| -> Result<()> {
            let (mut input, output) = (input.context("no input of the worker")?, output.context("no output of the worker")?);
            for line in BufReader::new(output).lines() {
                let line = line.context("reading warm worker output")?;
                let mut words = line.split_ascii_whitespace();
                let Some(kind @ ("want" | "at" | "made")) = words.next() else { continue };
                let t: usize = words.next().context("missing warm worker thread")?.parse()?;
                let mut hand = lock(hands.get(t).context("unknown warm worker thread")?);
                if kind != "want" {
                    if let Some((n, ms, there)) = hand.record(kind, &mut words)? {
                        each(n, ms, there);
                    }
                    continue;
                }
                anyhow::ensure!(hand.rest.is_empty(), "warm worker thread {t} wants more before it is done");
                let chunk = lock(queue).pop_front().unwrap_or_default();
                let list: Vec<String> = chunk.iter().map(usize::to_string).collect();
                hand.rest = chunk.into();
                // (A worker that is gone does not take it: its output ends.)
                let _ = writeln!(input, "{t} {}", list.join(" "));
            }
            Ok(())
        })();
        if read.is_err() {
            let _ = lock(&process).kill();
        }
        over.store(true, Ordering::Relaxed);
        read
    });
    let status = lock(&process).wait().context("waiting for the pipeline warm worker")?;
    read?;
    anyhow::ensure!(status.code() != Some(CONTROL_C), "stopped");
    let mut at = Vec::new();
    for hand in hands {
        let mut hand = hand.into_inner().unwrap_or_else(|e| e.into_inner());
        if hand.at.is_some() {
            at.extend(hand.rest.pop_front());
        }
        if !hand.rest.is_empty() {
            lock(queue).push_front(hand.rest.into());
        }
    }
    if status.success() {
        return Ok(None);
    }
    anyhow::ensure!(!at.is_empty(), "warm worker ended between pipelines: {status}");
    let why = if hung.load(Ordering::Relaxed) { "hung".to_owned() } else { status.to_string() };
    Ok(Some((at, why)))
}

/// Ends a worker one of whose threads hangs, until `over`.
fn watch(process: &Mutex<Child>, hands: &[Mutex<Hand>], over: &AtomicBool, hung: &AtomicBool) {
    while !over.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        if hands.iter().any(|h| lock(h).at.is_some_and(|at| at.elapsed() > LONGEST)) {
            hung.store(true, Ordering::Relaxed);
            let _ = lock(process).kill();
            return;
        }
    }
}

/// What such a process does: each thread asks for a chunk ("want"), makes it and says so.
fn work(dir: &Path, threads: usize) -> Result<()> {
    let cfg = victory_core::Config::load()?;
    known::use_translations(cfg.cache_subdir("shaders")?);
    let book = known::Kept::open(dir).context("no pipelines known")?;
    let tell = |line: std::fmt::Arguments| {
        // (The lock is the whole line's.)
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            // Whoever asked is gone.
            std::process::exit(1);
        }
    };
    let (give, take): (Vec<_>, Vec<_>) = (0..threads).map(|_| std::sync::mpsc::channel::<Vec<usize>>()).unzip();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            let mut numbers = line.split_ascii_whitespace().filter_map(|n| n.parse::<usize>().ok());
            if let Some(t) = numbers.next().and_then(|t| give.get(t)) {
                let _ = t.send(numbers.collect());
            }
        }
        // Whoever asked is gone.
        std::process::exit(1);
    });
    std::thread::scope(|s| {
        for (t, take) in take.into_iter().enumerate() {
            let (book, tell) = (&book, &tell);
            s.spawn(move || {
                while known::held() < HEAVY {
                    tell(format_args!("want {t}"));
                    let chunk = take.recv().unwrap_or_default();
                    if chunk.is_empty() {
                        return;
                    }
                    for n in chunk {
                        tell(format_args!("at {t} {n}"));
                        let (ms, there) = book.make(n);
                        tell(format_args!("made {t} {n} {ms:.2} {}", u8::from(there)));
                    }
                }
            });
        }
    });
    // Without what a run's end does (nothing to save, the host's threads).
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expensive_pipelines_and_used_work_precede_unused_compute_even_with_shared_shaders() {
        let places = [
            priority(Some(8), false, false),
            priority(None, true, false),
            priority(None, false, true),
            priority(None, false, false),
            priority(Some(3), false, false),
        ];
        let a = [1; 32];
        let b = [2; 32];
        let with = vec![(vec![a], 2), (vec![a], 0), (vec![a], 3), (vec![b], 1), (vec![b], 4)];
        let chunks = chunks_by_parts(with, &places);
        assert_eq!(chunks, vec![vec![4, 0], vec![1], vec![2], vec![3]]);
    }

    #[test]
    fn stored_receipt_requires_every_certified_segment_and_name_byte() {
        let dir = std::env::temp_dir().join(format!("victory-pso-receipt-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("stored-test.bin");
        let zero = segment_path(&dir, 0);
        let one = segment_path(&dir, 1);
        std::fs::write(&zero, b"first").unwrap();
        std::fs::write(&one, b"second").unwrap();
        let names = HashSet::from([[1; 16], [2; 16]]);
        std::fs::write(&file, [1; 16]).unwrap();
        assert!(!receipt_valid(&file, "adapter"), "legacy name list is not a segment receipt");
        write_stored_receipt(&dir, &file, &names, "adapter").unwrap();
        assert!(receipt_valid(&file, "adapter"));
        assert!(!receipt_valid(&file, "different adapter"));
        std::fs::write(segment_path(&dir, 2), b"new gameplay segment").unwrap();
        assert!(receipt_valid(&file, "adapter"), "additional segments do not invalidate old ones");
        std::fs::write(&one, b"SECOND").unwrap();
        assert!(!receipt_valid(&file, "adapter"), "same-length modification is detected");
        std::fs::write(&one, b"second").unwrap();
        assert!(receipt_valid(&file, "adapter"));
        let manifest_file = file.with_extension("segments");
        let manifest = std::fs::read_to_string(&manifest_file).unwrap();
        std::fs::write(&manifest_file, manifest.lines().take(2).collect::<Vec<_>>().join("\n")).unwrap();
        assert!(!receipt_valid(&file, "adapter"), "a truncated list cannot certify a subset");
        std::fs::write(&manifest_file, manifest).unwrap();
        std::fs::remove_file(&one).unwrap();
        assert!(!receipt_valid(&file, "adapter"), "missing numbered segment is detected");
        std::fs::write(&one, b"second").unwrap();
        assert!(receipt_valid(&file, "adapter"));
        std::fs::write(&file, [3; 32]).unwrap();
        assert!(!receipt_valid(&file, "adapter"), "mixed name and manifest generations are detected");
        let manifest = std::fs::read_to_string(&manifest_file).unwrap();
        let (_, segments) = manifest.split_once('\n').unwrap();
        for malformed in [[[1u8; 16], [1u8; 16]], [[2u8; 16], [1u8; 16]]] {
            let bytes = malformed.as_flattened();
            std::fs::write(&file, bytes).unwrap();
            std::fs::write(&manifest_file, format!("v2 {} adapter 2\n{segments}", blake3::hash(bytes).to_hex())).unwrap();
            assert!(!receipt_valid(&file, "adapter"), "matching digest does not certify duplicate or unordered names");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn warm_results_follow_the_driver_and_program() {
        let records = "current crashed exit code: 101\n\
                       current finished\n\
                       previous slow timed out\n\
                       legacy-key exit code: 101\n\
                       current\n";
        assert_eq!(recorded_keys(records, "current"), HashSet::from(["crashed", "finished"]));
        assert_eq!(recorded_keys(records, "previous"), HashSet::from(["slow"]));
        assert!(recorded_keys(records, "new").is_empty());
    }

    #[test]
    fn a_preload_counts_only_under_its_own_fingerprint() {
        assert!(same_preload("fedcba9876543210\r\n", "fedcba9876543210"));
        assert!(!same_preload("fedcba9876543210", "0123456789abcdef"));
        assert!(!same_preload("", "fedcba9876543210"));
        assert!(same_preload("base inventory", "base"));
        assert!(!same_inventory("base", "base", "inventory", "token"));
        assert!(!same_inventory("base inventory", "base", "inventory", "token"));
        assert!(same_inventory("base inventory token\nold other", "base", "inventory", "token"));
        assert!(!same_inventory("base inventory token", "base", "changed", "token"));
        assert!(!same_inventory("base inventory token", "base", "inventory", "changed"));
    }

    #[test]
    fn pipeline_inventory_ignores_timing_but_not_new_keys_or_book_growth() {
        let book = [(10, 1), (20, 2)];
        let before = inventory_key("first 1 2\nsecond 3 4", "", "", book, false, false);
        assert_eq!(before, inventory_key("second 9 9\nfirst 2 2\nfirst 3 3", "", "", book, false, false));
        assert_ne!(before, inventory_key("first\nsecond\nnew", "", "", book, false, false));
        assert_ne!(before, inventory_key("first\nsecond", "", "", [(11, 1), (20, 2)], false, false));
        assert_ne!(before, inventory_key("first\nsecond", "", "", [(10, 1), (20, 3)], false, false));
        assert_ne!(before, inventory_key("first\nsecond", "", "", book, true, false));
        assert_ne!(before, inventory_key("first\nsecond", "", "", book, false, true));
    }

    #[test]
    fn preload_readiness_changes_when_a_new_heavy_pipeline_is_learned() {
        let dir = std::env::temp_dir().join(format!("victory-preload-inventory-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for name in ["known-pipelines.bin", "known-shaders.bin"] {
            std::fs::write(dir.join(name), b"book").unwrap();
        }
        std::fs::write(dir.join("early-pipelines.txt"), "early 1 2").unwrap();
        let before = inventory(&dir, false).unwrap();
        std::fs::write(dir.join(HEAVY_FILE), "heavy").unwrap();
        let after = inventory(&dir, false).unwrap();
        std::fs::write(dir.join(HEAVY_FILE), "heavy\nheavy\nearly\n").unwrap();
        let repeated = inventory(&dir, false).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_ne!(before, after);
        assert_eq!(after, repeated);
    }

    #[test]
    fn warm_groups_duplicates_without_counting_missing_names() {
        let a = [1; 16];
        let b = [2; 16];
        let names = [Some(a), None, Some(b), Some(a)];
        assert_eq!(group_names(&[3, 1, 2, 0, 8], &names), (vec![(a, 3, 2), (b, 2, 1)], 2));
    }

    #[test]
    fn listing_no_host_results_is_opt_in() {
        use clap::Parser;
        for (extra, expected) in [(None, false), (Some("--list-no-host"), true)] {
            let args = ["victory", "warm"].into_iter().chain(extra);
            let cli = crate::Cli::try_parse_from(args).unwrap();
            assert!(matches!(cli.command, crate::Command::Warm { list_no_host, .. } if list_no_host == expected));
        }
    }

    #[test]
    fn only_confirmed_no_host_results_are_listed_on_request() {
        let outcomes = [("one", true), ("two", false), ("three", true)];
        let lines = |list, fingerprint| {
            outcomes
                .iter()
                .filter_map(|(key, host)| no_host_line(list, *host, fingerprint, key))
                .collect::<Vec<_>>()
        };
        assert!(lines(false, "build-a").is_empty());
        assert_eq!(lines(true, "build-a"), ["no-host build-a two"]);
        assert_eq!(lines(true, "build-b"), ["no-host build-b two"]);
    }

    #[test]
    fn out_of_order_results_are_errors() {
        let mut hand = Hand { rest: [7, 3].into(), at: None };
        let mut say = |kind: &str, rest: &str| hand.record(kind, &mut rest.split_ascii_whitespace());
        assert!(say("made", "7 0.1 1").is_err());
        assert!(say("at", "3").is_err());
        say("at", "7").unwrap();
        assert!(say("made", "3 0.0 0").is_err());
        assert!(say("made", "7 0.0 ?").is_err());
    }
}
