//! `victory replay <capture> --serve <folder>`: the frame loaded once, then asked (docs/replay.md "A resident replay").
//! The other side is `scripts/lab/resident.py`.
//!
//! The folder is the whole protocol, one server a folder. `lock` is held while the server lives. `state.toml` says
//! what runs and how far it is. A request is `req-<name>.toml`, its answer `res-<name>.toml`, each written aside and
//! renamed. A file `quit` sends the server away; why it left is in `left`.
//!
//! It leaves, and with it all it holds of the card: when a game or a capture starts, when a replay runs beside the
//! frame it holds, when the first in the card's line (`<folder>\..\card`) is one who does not ask it, after ten minutes with nothing to
//! do, when asked, and after any failure to run a frame. Each is looked for by a thread of its own, so that a load or
//! a long compile does not hide it.

use std::fs::File;
use std::io::Write as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use victory_hle::replay::leave;
use victory_hle::replay::play::Options;
use victory_hle::replay::play::resident::{Answer, Arm, Resident};

const IDLE: Duration = Duration::from_secs(600);

#[derive(Serialize)]
struct State<'a> {
    pid: u32,
    identity: &'a str,
    /// The command line after the program: who asks compares it with the one it would start.
    args: &'a [String],
    phase: &'a str,
}

#[derive(Deserialize)]
struct Request {
    /// The asker's ticket in the card's line, which it holds while it waits: when it can be removed, nobody waits.
    ticket: Option<PathBuf>,
    loops: u32,
    /// Loops whose command times are not written.
    skip: u32,
    stamps: Option<PathBuf>,
    arm: Vec<AskedArm>,
}

#[derive(Deserialize)]
struct AskedArm {
    words: String,
    /// What `victory replay <capture>` would be given for this arm.
    args: Vec<String>,
}

#[derive(Default, Serialize)]
struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// The server is gone once it has answered, or soon after.
    #[serde(skip_serializing_if = "Option::is_none")]
    leaving: Option<String>,
    seconds: f64,
    arm: Vec<ArmAnswer>,
}

#[derive(Serialize)]
struct ArmAnswer {
    frame_ms: Vec<f64>,
    pictures: Vec<String>,
    exact: usize,
    swapped: usize,
    refused: usize,
    compiled: usize,
    recorded: bool,
    /// The lists were recorded after the driver had finished its code of their pipelines: always, from this server
    /// on. An answer without it is of one that recorded at once, and the ledger takes it for no later request.
    settled: bool,
    textures: std::collections::BTreeMap<String, Vec<String>>,
}

impl From<Answer> for ArmAnswer {
    fn from(a: Answer) -> Self {
        ArmAnswer {
            frame_ms: a.frame_ms,
            pictures: a.pictures,
            exact: a.exact,
            swapped: a.swapped,
            refused: a.refused,
            compiled: a.compiled,
            recorded: a.recorded,
            settled: true,
            textures: a.textures,
        }
    }
}

/// What the watching thread and the answering one share.
struct Now {
    /// The answer a request is waiting for.
    asked: Option<PathBuf>,
    /// The frame's memory is on the card.
    holding: bool,
    /// Since the last answer.
    since: Instant,
}

/// Written aside and renamed, so that the reader never sees half of it.
fn put(file: &Path, text: &str) -> Result<()> {
    let aside = file.with_extension("tmp");
    std::fs::write(&aside, text).with_context(|| format!("{}", aside.display()))?;
    // (A reader that has the old one open just now makes the rename fail: tried again.)
    for _ in 0..100 {
        if std::fs::rename(&aside, file).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::fs::rename(&aside, file).with_context(|| format!("{}", file.display()))
}

fn answer(file: &Path, response: &Response) -> Result<()> {
    put(file, &toml::to_string(response)?)
}

fn leave_now(folder: &Path, asked: Option<&Path>, why: &str) -> ! {
    eprintln!("the resident replay leaves: {why}");
    // (Written before the answer: who reads either knows why.)
    let _ = put(&folder.join("left"), why);
    if let Some(file) = asked {
        let _ = answer(file, &Response { error: Some(format!("the resident replay left: {why}")), leaving: Some(why.to_owned()), ..Default::default() });
    }
    leave::end_now()
}

/// The reason to go that another's turn gives: who is first in the card's line does not ask this server.
fn turn_of_another(folder: &Path) -> Option<String> {
    leave::foreign_first(&folder.parent()?.join("card")).map(|who| format!("another's turn on the card ({who})"))
}

fn watch(folder: PathBuf, now: Arc<Mutex<Now>>) {
    let mut looked = None::<Instant>;
    loop {
        let (asked, holding, since) = {
            let n = now.lock().unwrap_or_else(PoisonError::into_inner);
            (n.asked.clone(), n.holding, n.since)
        };
        let mut why = folder.join("quit").exists().then(|| "asked to".to_owned());
        if why.is_none() && looked.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            looked = Some(Instant::now());
            let capture = folder.parent().and_then(Path::parent).is_some_and(|d| d.join("capture.lock").is_dir());
            why = capture.then(|| "a capture starts".to_owned()).or_else(|| leave::other_on_card(holding));
        }
        // With a request in hand the card is the asker's, and it is first in the line until it has its answer.
        if why.is_none() && asked.is_none() {
            why = holding.then(|| turn_of_another(&folder)).flatten().or_else(|| (since.elapsed() >= IDLE).then(|| "idle".to_owned()));
        }
        if let Some(why) = why {
            // (What is in hand is read again: a request taken meanwhile is answered too.)
            let n = now.lock().unwrap_or_else(PoisonError::into_inner);
            leave_now(&folder, n.asked.as_deref(), &why);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The lock `file` with this process's number in it, held as long as the returned file is open: a process that dies
/// lets it go.
fn lock(file: &Path) -> std::io::Result<File> {
    // Others may read it, none may remove it or write it: how they know its holder lives.
    let mut held = std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(1).open(file)?;
    writeln!(held, "{}", std::process::id())?;
    Ok(held)
}

/// What stands on the card that a warming process must not disturb: a game, or a capture of one.
fn game(capture_lock: &Path) -> Option<String> {
    capture_lock.is_dir().then(|| "a capture".to_owned()).or_else(|| leave::other_on_card(false))
}

/// `victory replay --warm <folder> .. --warm-lock <file> <capture>`: the pipelines of the folders' shaders compiled
/// outside the card's line, by one process at a time on the machine (`lock_file`, in the lab's folder). It ends when a
/// game or a capture runs or starts, and when another warms, and never waits for one: from the one path it is a
/// `victory.exe`, which `capture.sh` waits for. Who asked waits and starts it again (`resident.py`), and sets its
/// priority (below normal).
pub(crate) fn warm(capture: &Path, sets: &[PathBuf], lock_file: &Path, options: &Options) -> Result<()> {
    let capture_lock = lock_file.parent().and_then(Path::parent).unwrap_or(Path::new(".")).join("capture.lock");
    if let Some(why) = game(&capture_lock) {
        println!("the warming leaves: {why}");
        return Ok(());
    }
    let _lock = match lock(lock_file) {
        Ok(held) => held,
        // 32: the file is another's (ERROR_SHARING_VIOLATION).
        Err(e) if e.raw_os_error() == Some(32) => {
            println!("the warming leaves: another warming runs");
            return Ok(());
        }
        Err(e) => return Err(e).with_context(|| format!("{}", lock_file.display())),
    };
    std::thread::Builder::new().name("victory-warm-watch".into()).spawn(move || {
        // (The capture lock is looked at often: a capture that asks for no other `victory.exe` looks right after taking
        // it. The processes once a second, and twice in a row: a `victory` of another's that is just ending has no
        // command line to read and counts as a game, and minutes of compiling are not given up for that.)
        let mut seen = false;
        for turn in 0_u32.. {
            let mut why = capture_lock.is_dir().then(|| "a capture".to_owned());
            if why.is_none() && turn % 10 == 0 {
                let other = leave::other_on_card(false);
                why = other.clone().filter(|_| seen);
                seen = other.is_some();
            }
            if let Some(why) = why {
                println!("the warming leaves: {why}");
                leave::end_now();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })?;
    let began = Instant::now();
    let done = victory_hle::replay::play::warm(capture, options, sets)?;
    println!(
        "warmed: {} pipelines compiled in {:.0} s, the last {:.0} s of them waiting for the driver ({:.0} s of processor); {} MB of memory at the most",
        done.compiled,
        began.elapsed().as_secs_f64(),
        done.waited,
        done.processor,
        done.peak >> 20
    );
    Ok(())
}

/// Serves `folder` with the frame of `capture`. `parse` makes a replay's options of its command line after `replay`.
pub(crate) fn run(capture: &Path, folder: &Path, parse: &dyn Fn(&[String]) -> Result<Options>) -> Result<()> {
    std::fs::create_dir_all(folder)?;
    let _lock = lock(&folder.join("lock")).map_err(|e| anyhow!("a resident replay already serves {}: {e}", folder.display()))?;
    for entry in std::fs::read_dir(folder)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("req-") || name.starts_with("res-") || name == "quit" || name == "left" {
            std::fs::remove_file(entry.path())?;
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let state = |phase: &str| -> Result<()> {
        put(&folder.join("state.toml"), &toml::to_string(&State { pid: std::process::id(), identity: crate::replay::IDENTITY, args: &args, phase })?)
    };
    state("starting")?;
    let now = Arc::new(Mutex::new(Now { asked: None, holding: false, since: Instant::now() }));
    let shared = now.clone();
    let watched = folder.to_owned();
    std::thread::Builder::new().name("victory-serve-watch".into()).spawn(move || watch(watched, shared))?;
    let lock_now = || now.lock().unwrap_or_else(PoisonError::into_inner);

    // The load options are the server's own command line, without what serves.
    let mut load_args = Vec::new();
    let mut rest = args.iter().skip_while(|a| *a != "replay").skip(1);
    while let Some(a) = rest.next() {
        if a == "--serve" {
            rest.next();
        } else {
            load_args.push(a.clone());
        }
    }
    let load = parse(&load_args)?;
    let began = Instant::now();
    let mut resident = Resident::open(capture, &load)?;
    eprintln!("warm in {:.1} s", began.elapsed().as_secs_f64());
    state("warm")?;
    loop {
        let request = std::fs::read_dir(folder)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "toml") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("req-"))
            })
            .min();
        let Some(request) = request else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        let name = request.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let response_file = folder.join(name.replacen("req-", "res-", 1));
        lock_now().asked = Some(response_file.clone());
        let began = Instant::now();
        let mut response = Response::default();
        match read(&request, &load_args, parse) {
            Err(e) => response.error = Some(format!("{e:#}")),
            Ok((asked, arms)) => {
                lock_now().holding = true;
                let wanted = || match &asked.ticket {
                    // Removed: nobody held it. Refused: the asker does.
                    Some(t) => std::fs::remove_file(t).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound),
                    None => true,
                };
                let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    resident.run(&arms, asked.loops.max(1), asked.skip, asked.stamps.as_deref(), &wanted)
                }));
                match run {
                    Ok(Ok(answers)) => response.arm = answers.into_iter().map(ArmAnswer::from).collect(),
                    Ok(Err(e)) => response.error = Some(format!("{e:#}")),
                    Err(panic) => {
                        let text = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()));
                        response.error = Some(format!("the resident replay panicked: {}", text.unwrap_or_default()));
                    }
                }
                // What a failed run left behind is not known: the next request gets a new one.
                response.leaving = response.error.as_ref().map(|_| "the run failed".to_owned());
            }
        }
        response.seconds = began.elapsed().as_secs_f64();
        if let Some(error) = &response.error {
            eprintln!("{name}: {error}");
        }
        std::fs::remove_file(&request).ok();
        if let Some(why) = response.leaving.clone() {
            put(&folder.join("left"), &why)?;
            answer(&response_file, &response)?;
            leave::end_now();
        }
        answer(&response_file, &response)?;
        let mut n = lock_now();
        (n.asked, n.since) = (None, Instant::now());
    }
}

/// A request and the options of its arms. The frame's memory is placed as the server was started: an arm cannot say
/// otherwise.
fn read(file: &Path, load_args: &[String], parse: &dyn Fn(&[String]) -> Result<Options>) -> Result<(Request, Vec<Arm>)> {
    let request: Request = toml::from_str(&std::fs::read_to_string(file)?)?;
    let load = parse(load_args)?;
    let arms = request
        .arm
        .iter()
        .map(|a| {
            let line: Vec<String> = load_args.iter().chain(&a.args).cloned().collect();
            let options = parse(&line).with_context(|| format!("arm arguments {:?}", a.args))?;
            anyhow::ensure!(
                (options.buffers, &options.restore, options.index_identity, options.debug, options.breadcrumbs)
                    == (load.buffers, &load.restore, load.index_identity, load.debug, load.breadcrumbs)
                    && options.only_buffers == load.only_buffers,
                "an arm cannot place the frame's memory otherwise than the server has it: {:?}",
                a.args
            );
            Ok(Arm { words: a.words.clone(), options })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((request, arms))
}
