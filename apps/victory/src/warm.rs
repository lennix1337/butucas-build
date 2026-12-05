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
    hashed(&[b"store2", known::fingerprint().as_bytes()])
}

/// What a pipeline stored in the host pipeline library (`host-pipelines*.bin`)
/// depends on besides its content hash (`Name`): only the driver version, not
/// this executable's path. Entries whose translated DXIL, root signature, and
/// state did not change keep the same `Name` and are reused across updates and
/// release folders (layer-style cache).
fn library_under() -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"lib1");
    h.update(&known::driver().to_le_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// Reads the 16-byte content hashes already stored in `host-pipelines*.bin` for
/// the current driver (migrating any legacy per-exe `stored-<made_under>.bin`
/// entries on first read).
fn stored_names(dir: &Path) -> (PathBuf, HashSet<Name>) {
    let stored_file = dir.join(format!("stored-{}.bin", library_under()));
    if !dir.join("host-pipelines.bin").exists() {
        let _ = std::fs::remove_file(&stored_file);
        return (stored_file, HashSet::new());
    }
    let mut stored: HashSet<Name> = std::fs::read(&stored_file)
        .unwrap_or_default()
        .as_chunks::<16>()
        .0
        .iter()
        .copied()
        .collect();
    let legacy = dir.join(format!("stored-{}.bin", made_under()));
    if legacy != stored_file
        && let Ok(bytes) = std::fs::read(&legacy)
    {
        stored.extend(bytes.as_chunks::<16>().0.iter().copied());
    }
    (stored_file, stored)
}

/// What a pipeline made under its name ([`known::Kept::name`]) depends on
/// besides: the driver, and this program's path.
fn made_under() -> String {
    // ("made2": the lists of "made" names of before kept no time, so no pipeline of
    // them could be told heavy; they are made again, once, at the next preload.)
    hashed(&[b"made2", &known::driver().to_le_bytes()])
}

fn folder() -> Result<PathBuf> {
    let cfg = victory_core::Config::load()?;
    Ok(cfg.cache_subdir("shaders")?.with_file_name("pipelines"))
}

/// Where a finished `victory preload` writes the [`fingerprint`] it ran
/// under (one a line, the last [`KEPT_PRELOADS`]: going back to other settings
/// or an earlier translator preloads nothing again), for `victory preload --if-needed` (the launcher's start).
const PRELOADED: &str = "preloaded.txt";
/// The title pipelines whose compile took [`STORE_MS`] or more, one key a line.
const HEAVY_FILE: &str = "heavy-pipelines.txt";
const KEPT_PRELOADS: usize = 16;

/// Whether a preload finished under this translator, its settings, the
/// driver and this program's path.
pub fn preloaded() -> Result<bool> {
    let record = std::fs::read_to_string(folder()?.join(PRELOADED)).unwrap_or_default();
    Ok(same_preload(&record, &fingerprint()))
}

/// Records that a preload finished under the current fingerprint.
pub fn mark_preloaded() -> Result<()> {
    let file = folder()?.join(PRELOADED);
    let now = fingerprint();
    let before = std::fs::read_to_string(&file).unwrap_or_default();
    let mut lines: Vec<&str> = before.lines().map(str::trim).filter(|l| !l.is_empty() && *l != now).collect();
    lines.drain(..lines.len().saturating_sub(KEPT_PRELOADS - 1));
    lines.push(&now);
    std::fs::write(&file, lines.join("\n")).with_context(|| format!("writing {}", file.display()))
}

fn same_preload(record: &str, fingerprint: &str) -> bool {
    record.lines().any(|l| l.trim() == fingerprint)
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

/// The name of each known pipeline's host pipeline, on every core.
fn names(book: &known::Kept) -> Vec<Option<Name>> {
    let next = AtomicUsize::new(0);
    let all = Mutex::new(vec![None; book.count()]);
    std::thread::scope(|s| {
        for _ in 0..cores() {
            s.spawn(|| {
                const RUN: usize = 64;
                loop {
                    let at = next.fetch_add(RUN, Ordering::Relaxed);
                    if at >= book.count() {
                        return;
                    }
                    let run: Vec<Option<Name>> = (at..book.count().min(at + RUN))
                        .map(|n| book.name(n).and_then(|name| name_bytes(&name)))
                        .collect();
                    lock(&all)[at..at + run.len()].copy_from_slice(&run);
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

pub fn run(
    jobs: Option<usize>,
    limit: Option<usize>,
    again: bool,
    used: bool,
    list_no_host: bool,
    worker: bool,
) -> Result<()> {
    // the listed programs are made as a run with host ray tracing makes them.
    #[cfg(windows)]
    if victory_gpu::bvh::on() && victory_gpu::bvh::supported() {
        victory_gpu::bvh::substitute();
    }
    let dir = folder()?;
    if worker {
        return work(&dir, jobs.unwrap_or(1).max(1));
    }
    let began = Instant::now();
    // (A first preload on a PC no run has written pipelines down on yet: none known.)
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    known::use_translations(dir.with_file_name("shaders"));
    let Some(book) = known::Kept::open(&dir) else {
        println!("no pipelines known yet");
        return Ok(());
    };
    let fingerprint = made_under();
    let made_file = dir.join(format!("made-{fingerprint}.bin"));
    let bad_file = dir.join("warm-bad.txt");
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    let (early, slow, bad) = (read("early-pipelines.txt"), read("slow-pipelines.txt"), read("warm-bad.txt"));
    let (early, slow) = (early_list(&early), slow_list(&slow));
    // Refusals are kept under the fingerprint too: a failure of an older
    // driver (or of an unversioned log) is tried again.
    let bad: HashSet<Name> = recorded_keys(&bad, &fingerprint).into_iter().filter_map(name_bytes).collect();
    let mut made: HashSet<Name> = std::fs::read(&made_file).unwrap_or_default().as_chunks::<16>().0.iter().copied().collect();
    // Reuse pipelines whose content hash (`Name`) is already stored in
    // `host-pipelines*.bin` for this driver, even across translator updates or
    // new release folders.
    let (_, in_library) = stored_names(&dir);
    made.extend(in_library);
    let names = names(&book);
    // (The workers have their own.)
    known::forget();
    let named_s = began.elapsed().as_secs_f64();
    // Each pipeline's place: those earlier runs drew with in the order they
    // first did, then those that took long, then the others.
    let place = |n: usize| {
        let key = book.key(n);
        match early.get(key.as_str()) {
            Some(&at) => (0, at),
            None => (if slow.contains(key.as_str()) { 1 } else { 2 }, 0),
        }
    };
    let places: Vec<(u8, usize)> = (0..book.count()).map(place).collect();
    let mut order: Vec<usize> = (0..book.count()).collect();
    order.sort_by_key(|&n| places[n]);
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
        if seen.insert(name) && (again || !made.contains(&name)) && !bad.contains(&name) && (!used || places[n].0 == 0) {
            all.push(n);
        }
    }
    all.truncate(limit.unwrap_or(usize::MAX));
    let chunks = chunks(&book, all.clone(), &places);
    let jobs = jobs.unwrap_or_else(cores).max(1);
    println!(
        "{} pipelines known, {} on the host ({refused} have none; named in {named_s:.0} s), {} made before ({fingerprint}), {} bad; {} to make, {jobs} threads",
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
        let _ = lock(&made_out).write_all(&names[n].unwrap_or_default());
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
        None => Ok(()),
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
    let mut with: Vec<(Vec<[u8; 32]>, usize)> = all.into_iter().map(|n| (book.parts(n), n)).collect();
    let mut first: HashMap<[u8; 32], (u8, usize)> = HashMap::new();
    for (parts, n) in &with {
        let place = first.entry(parts.first().copied().unwrap_or_default()).or_insert(places[*n]);
        *place = (*place).min(places[*n]);
    }
    with.sort_by_cached_key(|(parts, n)| (first[&parts.first().copied().unwrap_or_default()], parts.clone(), *n));
    let mut chunks: Vec<Vec<usize>> = Vec::new();
    let mut last = [0; 32];
    for (parts, n) in with {
        let lead = parts.first().copied().unwrap_or_default();
        match chunks.last_mut() {
            Some(chunk) if chunk.len() < CHUNK && (lead == last || chunk.len() < CHUNK / 2) => chunk.push(n),
            _ => chunks.push(vec![n]),
        }
        last = lead;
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
pub fn into_library(jobs: Option<usize>) -> Result<()> {
    let dir = folder()?;
    let cfg = victory_core::Config::load()?;
    known::use_library(cfg.cache_subdir("shaders")?);
    let Some(book) = known::Kept::open(&dir) else { return Ok(()) };
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    let (bad, early, slow, heavy) =
        (read("warm-bad.txt"), read("early-pipelines.txt"), read("slow-pipelines.txt"), read(HEAVY_FILE));
    // (Only the refusals of this driver: `run` just made them.)
    let bad: HashSet<Name> = recorded_keys(&bad, &made_under()).into_iter().filter_map(name_bytes).collect();
    let (early, slow) = (early_list(&early), slow_list(&slow));
    let heavy: HashSet<&str> = heavy.lines().map(str::trim).filter(|k| !k.is_empty()).collect();
    let began = Instant::now();
    // One of each host pipeline, the early ones first.
    let mut wanted: Vec<(usize, usize)> = (0..book.count())
        .filter_map(|n| {
            let key = book.key(n);
            let early = early.get(key.as_str()).copied();
            (early.is_some() || slow.contains(key.as_str()) || heavy.contains(key.as_str()))
                .then_some((early.unwrap_or(usize::MAX), n))
        })
        .collect();
    wanted.sort_unstable();
    let threads = jobs.unwrap_or_else(cores).max(1);
    // Those an earlier preload stored are not loaded out of the library to find that they are in it
    // (12,124 of them took 44 s, and nothing was written); keyed by driver only so
    // unchanged pipelines are reused across updates and release folders.
    let (stored_file, stored) = stored_names(&dir);
    let fresh = Mutex::new(Vec::<Name>::new());
    println!("into the pipeline library: {} pipelines (loading and slow ones), {threads} threads", wanted.len());
    let (next, count, made) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let seen = Mutex::new(HashSet::new());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(&(_, n)) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = book.name(n).and_then(|name| name_bytes(&name));
                    if let Some(name) = name
                        && !bad.contains(&name)
                    {
                        let there = !lock(&seen).insert(name) || stored.contains(&name) || {
                            let made = book.make(n).1;
                            if made {
                                lock(&fresh).push(name);
                            }
                            made
                        };
                        made.fetch_add(usize::from(there), Ordering::Relaxed);
                    }
                    let n = count.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_multiple_of(500) {
                        println!("{n} of {} in the library, {:.0} s", wanted.len(), began.elapsed().as_secs_f64());
                        let _ = std::io::stdout().flush();
                    }
                }
            });
        }
    });
    let fresh = fresh.into_inner().unwrap_or_else(|e| e.into_inner());
    if !fresh.is_empty() {
        known::keep_library();
        let mut out = std::fs::OpenOptions::new().create(true).append(true).open(&stored_file)?;
        out.write_all(fresh.as_flattened())?;
    }
    println!(
        "{} of {} in the pipeline library ({} of them now) in {:.0} s",
        made.load(Ordering::Relaxed),
        wanted.len(),
        fresh.len(),
        began.elapsed().as_secs_f64()
    );
    Ok(())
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
