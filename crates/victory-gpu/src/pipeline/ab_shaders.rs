//! `VICTORY_AB_SHADERS=<folder>` (`ab` and diagnostics builds; off by default, read once): a set of
//! shaders compared with the game's own while the title runs, in one session.
//!
//! The folder is one `victory replay --retranslate` writes (`<hash>.dxil`, `<hash>.iface` and
//! `translation.txt`, `crate::shader_set`). The set is what `translation.txt` lists, each program
//! with the digest of its code: a `.dxil` left there by an earlier translation or put there by hand
//! is not taken. Every host pipeline the scene binds that has a program
//! of the set with other code gets a second PSO, made by threads of ours under the same root
//! signature, and the layer changes between the two every few seconds as `VICTORY_AB` does
//! (`crate::ab`: with `VICTORY_AB` unset this is `2.2r,VICTORY_AB_SHADERS`; set, it has to name
//! `VICTORY_AB_SHADERS` among its switches). Until those the scene uses are made every switch reads
//! off and no phase is counted. After each pair of phases the layer prints the paired differences
//! (card time, p50, p95) and writes them to `ab-result.txt` in the folder.
//!
//! The folder is watched. Any change to its programs or to `translation.txt` drops the set at once,
//! and what is in the folder is taken in when it is at rest and has a `translation.txt`; the
//! comparison starts anew. `ab-result.txt` never outlives its set: it says which set (number, time,
//! programs with their digests) or why nothing is compared. A set's code and `.iface` files are all
//! read when it is taken in, so nothing later is read from a folder being written.
//!
//! What follows the switch: the PSO alone. Root signature, user data, tables, samplers, store marks
//! and draw-time bindings are those of the game's translation, so a program is taken only if its
//! `.iface` says the same of them ([`shader_set::unfit`]); one that differs, or that the game runs a
//! hand-made program for, is refused by name and runs the game's code in both arms. The pipeline
//! library is neither read nor written for the second PSO. A set translated for another host is
//! refused whole.
//!
//! Where the bytes are: a set's code is read from the folder once, on the watcher thread, kept in PC
//! memory until the scene has bound the program (to the end of the set for one with other code, which
//! later pipelines need), and copied by the driver on a maker thread; nothing per frame. A bind costs
//! two atomic loads for a pipeline the set does not touch, and a lock and a reference for one it
//! does, the same in both arms. The second PSOs are driver memory, one per touched pipeline of the
//! scene, released with their set.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Release, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;

use super::{Shader, host::HostPipeline, make::Pending};
use crate::object::This;
use crate::shader_set;

mod ledger;

/// The switch's name among `VICTORY_AB`'s.
pub(crate) const SWITCH: &str = "VICTORY_AB_SHADERS";
/// How often the folder is looked at. It is taken in once two looks agree.
const POLL: Duration = Duration::from_millis(500);
/// How long a folder at rest holds code without a `translation.txt` before that is said.
const UNLISTED_AFTER: Duration = Duration::from_secs(5);
/// Free physical memory under which no further PSO is made: the PC pages under it.
const ROOM: u64 = 2 << 30;

fn folder() -> Option<&'static Path> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER.get_or_init(|| std::env::var_os(SWITCH).filter(|v| !v.is_empty() && v != "0").map(PathBuf::from)).as_deref()
}

/// Whether a comparison of shader sets was asked for.
pub(crate) fn on() -> bool {
    folder().is_some()
}

/// A program of the set.
#[derive(Clone)]
enum Program {
    /// Not bound by the scene yet: its code, its `.iface` if it has one, and the code's digest.
    Unseen(Arc<Vec<u8>>, Option<Arc<str>>, Arc<str>),
    /// Other code under the same interface: the second PSO gets it. The code and its digest.
    Take(Arc<Vec<u8>>, Arc<str>),
    /// The very code the game runs.
    Same,
    /// Not compared, and why.
    Refused(Arc<str>),
}

struct Set {
    generation: u32,
    folder: PathBuf,
    taken: Instant,
    /// The local time it was taken in.
    at: String,
    /// What the result says of how it was translated, and of files left out.
    notes: Vec<String>,
    programs: Mutex<BTreeMap<String, Program>>,
    /// Second PSOs made, and pipelines the host refused one for.
    made: AtomicU32,
    failed: AtomicU32,
}

static SET: RwLock<Option<Arc<Set>>> = RwLock::new(None);
/// The generation of [`SET`]; 0 with none.
static GENERATION: AtomicU32 = AtomicU32::new(0);
static LOADS: AtomicU32 = AtomicU32::new(0);
/// The generation whose phases have begun.
static SETTLED: AtomicU32 = AtomicU32::new(0);
/// Binds of the set's arm whose second PSO was not made yet, since the counted part of the phase began.
static MISSED: AtomicU64 = AtomicU64::new(0);
static LEDGER: Mutex<ledger::Ledger> = Mutex::new(ledger::Ledger::new());
/// The pipelines whose slot holds a second PSO, so that [`unload`] can release them. Locked before
/// any slot's own lock.
static MADE: Mutex<Vec<Weak<Pending>>> = Mutex::new(Vec::new());
/// One writer of `ab-result.txt` at a time.
static RESULT: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn current() -> Option<Arc<Set>> {
    SET.read().unwrap_or_else(|e| e.into_inner()).clone()
}

const NONE: u64 = 1;
const QUEUED: u64 = 2;
const READY: u64 = 3;

/// A pipeline's part in the comparison (`Pending::ab`).
#[derive(Default)]
pub(super) struct Slot {
    /// The set's generation it was looked at for, times 4, plus [`NONE`], [`QUEUED`] or [`READY`].
    state: AtomicU64,
    pso: Mutex<Option<ID3D12PipelineState>>,
}

struct Queue {
    waiting: VecDeque<(u32, Arc<Pending>)>,
    making: u32,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { waiting: VecDeque::new(), making: 0 });
static WORK: Condvar = Condvar::new();

fn queue() -> MutexGuard<'static, Queue> {
    lock(&QUEUE)
}

/// The PSO to bind for the title's pipeline `this` in place of the host pipeline's own; `None` for
/// that one. On the thread that records the list.
pub(crate) fn pick(this: This) -> Option<ID3D12PipelineState> {
    let generation = GENERATION.load(Acquire);
    if generation == 0 || this.is_null() {
        return None;
    }
    let set_arm = crate::ab::bit(SWITCH).is_some_and(crate::ab::on);
    pick_in(&super::pipeline(this).host, generation, set_arm)
}

fn pick_in(pending: &Arc<Pending>, generation: u32, set_arm: bool) -> Option<ID3D12PipelineState> {
    let slot = &pending.ab;
    let mut state = slot.state.load(Acquire);
    if state >> 2 != u64::from(generation) {
        let set = current().filter(|s| s.generation == generation)?;
        let wanted = {
            let programs = lock(&set.programs);
            pending.parts().0.iter().any(|s| programs.contains_key(&s.hash))
        };
        let new = u64::from(generation) << 2 | if wanted { QUEUED } else { NONE };
        // (several threads bind one pipeline: one of them queues it)
        if slot.state.compare_exchange(state, new, Release, Acquire).is_ok() && wanted {
            queue().waiting.push_back((generation, pending.clone()));
            WORK.notify_one();
        }
        state = slot.state.load(Acquire);
    }
    match state & 3 {
        // (both arms take the lock and a reference, and the game's drops it: a bind costs the CPU the
        // same in each, or the difference would be read as the set's)
        READY => {
            let pso = lock(&slot.pso).clone();
            pso.filter(|_| set_arm)
        }
        QUEUED if set_arm => {
            MISSED.fetch_add(1, Relaxed);
            None
        }
        _ => None,
    }
}

fn maker() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    // SAFETY: the pseudo handle of this thread and a plain priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    loop {
        {
            let mut q = queue();
            while q.waiting.is_empty() {
                q = WORK.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        }
        make_one();
    }
}

/// Makes the second PSO of the pipeline waiting longest, if one is.
fn make_one() {
    let (generation, pending) = {
        let mut q = queue();
        let Some(next) = q.waiting.pop_front() else { return };
        q.making += 1;
        next
    };
    // (counted down however the making ends: a panic of the driver's caller must not hold the phases for good)
    struct Making;
    impl Drop for Making {
        fn drop(&mut self) {
            queue().making -= 1;
        }
    }
    let _making = Making;
    let Some(set) = current().filter(|s| s.generation == generation) else { return };
    let made = make_for(&set, &pending);
    let mut holders = lock(&MADE);
    // (the set went while the driver worked: `unload` has been over the slots, or waits for this lock)
    if GENERATION.load(Acquire) != generation {
        return;
    }
    let slot = &pending.ab;
    let mut pso = lock(&slot.pso);
    let state = u64::from(generation) << 2;
    let new = state | if made.is_some() { READY } else { NONE };
    if slot.state.compare_exchange(state | QUEUED, new, Release, Relaxed).is_ok() {
        if made.is_some() {
            set.made.fetch_add(1, Relaxed);
            holders.push(Arc::downgrade(&pending));
        }
        *pso = made;
    }
}

fn make_for(set: &Set, pending: &Pending) -> Option<ID3D12PipelineState> {
    let (shaders, graphics) = pending.parts();
    let game = pending.made_now()?;
    let mut code = HashMap::new();
    for shader in shaders {
        if let Some(Program::Take(bytes, _)) = set.judge(shader) {
            code.insert(shader.hash.clone(), bytes);
        }
    }
    if code.is_empty() {
        return None;
    }
    if crate::residency::critical_commit() || crate::host::available_physical_ram().is_some_and(|free| free < ROOM) {
        static SAID: Once = Once::new();
        SAID.call_once(|| println!("shader A/B: no room for more pipelines (memory is short); some keep the game's code in both arms"));
        set.failed.fetch_add(1, Relaxed);
        return None;
    }
    let made = with_code(code, || super::library::without(|| HostPipeline::new(shaders, graphics)));
    // (what `draw` decides by the host pipeline must hold for both of its PSOs)
    let like = made.filter(|p| (p.compute, p.mesh, p.rects, p.packed_vertex) == (game.compute, game.mesh, game.rects, game.packed_vertex));
    if like.is_none() {
        set.failed.fetch_add(1, Relaxed);
        println!("shader A/B: the host refused {shaders:?} with the set's code; the game's runs in both arms");
    }
    Some(like?.pso)
}

impl Set {
    /// What the set has for `shader`; `None` if nothing.
    fn judge(&self, shader: &Arc<Shader>) -> Option<Program> {
        let program = lock(&self.programs).get(&shader.hash)?.clone();
        let Program::Unseen(code, interface, digest) = program else { return Some(program) };
        // (outside the lock: the game's own code may be read from the cache here)
        let looked = match look(shader, &code, interface.as_deref()) {
            Ok(true) => Program::Take(code, digest),
            Ok(false) => Program::Same,
            Err(why) => Program::Refused(why.into()),
        };
        let mut programs = lock(&self.programs);
        let held = programs.get_mut(&shader.hash)?;
        if matches!(held, Program::Unseen(..)) {
            if let Program::Refused(why) = &looked {
                println!("shader A/B: {shader:?} refused: {why}; the game's code runs in both arms");
            }
            *held = looked;
        }
        Some(held.clone())
    }

    fn count(&self, what: fn(&Program) -> bool) -> usize {
        lock(&self.programs).values().filter(|p| what(p)).count()
    }

    /// Which set this is, what became of its programs, and how it was translated.
    fn head(&self) -> String {
        let mut text = format!(
            "set {} of {}, taken in at {}: {} programs taken, {} as the game's own, {} refused, {} not bound by the scene yet; \
             {} pipelines made, {} left as the game's",
            self.generation,
            self.folder.display(),
            self.at,
            self.count(|p| matches!(p, Program::Take(..))),
            self.count(|p| matches!(p, Program::Same)),
            self.count(|p| matches!(p, Program::Refused(_))),
            self.count(|p| matches!(p, Program::Unseen(..))),
            self.made.load(Relaxed),
            self.failed.load(Relaxed)
        );
        for note in &self.notes {
            text.push_str("\n  ");
            text.push_str(note);
        }
        text
    }

    /// The programs compared, each with the digest of its code, and the refused with why.
    fn listed(&self) -> String {
        let programs = lock(&self.programs);
        let taken: Vec<String> = programs
            .iter()
            .filter_map(|(hash, p)| match p {
                Program::Take(_, digest) => Some(format!("{hash} {}", digest.get(..16).unwrap_or(digest))),
                _ => None,
            })
            .collect();
        let mut text = String::new();
        if !taken.is_empty() {
            text.push_str("\n  compared (program, digest of its code):");
            for line in taken.chunks(3) {
                text.push_str("\n    ");
                text.push_str(&line.join(",  "));
            }
        }
        for (hash, p) in programs.iter() {
            if let Program::Refused(why) = p {
                text.push_str(&format!("\n  refused {hash}: {why}"));
            }
        }
        text
    }
}

/// Whether `code` of the set is other code that may stand for the game's: `false` for the very code.
fn look(shader: &Arc<Shader>, code: &[u8], interface: Option<&str>) -> Result<bool, String> {
    if super::replace::code(&shader.hash).is_some() || super::native::code(&shader.hash).is_some() {
        return Err("the game runs a hand-made program in its place".into());
    }
    let game = shader.dxil().ok_or("the game has no code for it")?;
    if *game == code {
        return Ok(false);
    }
    let translated = shader.translated().ok_or("the game does not translate it")?;
    let interface = interface.ok_or("no .iface beside it")?;
    match shader_set::unfit(&translated.host, code, interface) {
        Some(why) => Err(why),
        None => Ok(true),
    }
}

thread_local! {
    /// The set's code for the pipeline this thread is making.
    static CODE: RefCell<Option<HashMap<String, Arc<Vec<u8>>>>> = const { RefCell::new(None) };
}

/// The code `Shader::dxil` hands out for `hash` in place of the game's, on a maker thread.
pub(super) fn overridden(hash: &str) -> Option<Arc<Vec<u8>>> {
    CODE.with_borrow(|code| code.as_ref()?.get(hash).cloned())
}

fn with_code<T>(code: HashMap<String, Arc<Vec<u8>>>, f: impl FnOnce() -> T) -> T {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            CODE.set(None);
        }
    }
    CODE.set(Some(code));
    let _restore = Restore;
    f()
}

/// The set's files by name, with their length and time.
type Listing = BTreeMap<String, (u64, Option<SystemTime>)>;

fn listing(folder: &Path) -> Listing {
    let Ok(entries) = std::fs::read_dir(folder) else { return Listing::new() };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let ours = name.ends_with(".dxil") || name.ends_with(".iface") || name == shader_set::SETTINGS_FILE;
            let data = ours.then(|| e.metadata().ok())??;
            Some((name, (data.len(), data.modified().ok())))
        })
        .collect()
}

/// Whether the listing is of a set wholly written, or of none.
fn whole(listing: &Listing) -> bool {
    listing.contains_key(shader_set::SETTINGS_FILE) || !listing.keys().any(|n| n.ends_with(".dxil"))
}

/// What the watcher does after a look at the folder.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    /// The folder is no longer what was taken in: what is compared goes at once.
    Drop,
    /// At rest, with a `translation.txt` or no code at all: take it in.
    Take,
    /// At rest for a while with code and no `translation.txt`.
    Unlisted,
}

#[derive(Default)]
struct Watch {
    seen: Listing,
    /// What was taken in; `None` from a change until the next take.
    taken: Option<Listing>,
    /// Since when nothing is taken, and whether the missing `translation.txt` was said since then.
    since: Option<Instant>,
    said: bool,
}

impl Watch {
    fn look(&mut self, now: Listing, at: Instant) -> Step {
        let at_rest = now == self.seen;
        self.seen = now;
        if let Some(taken) = &self.taken {
            if *taken == self.seen {
                return Step::Wait;
            }
            (self.taken, self.since, self.said) = (None, Some(at), false);
            return Step::Drop;
        }
        let since = *self.since.get_or_insert(at);
        if !at_rest {
            return Step::Wait;
        }
        if whole(&self.seen) {
            self.taken = Some(self.seen.clone());
            return Step::Take;
        }
        if !self.said && at.duration_since(since) >= UNLISTED_AFTER {
            self.said = true;
            return Step::Unlisted;
        }
        Step::Wait
    }
}

fn watch(folder: &'static Path) {
    let mut watch = Watch::default();
    // (whatever an earlier session left in `ab-result.txt` is not this one's)
    status(folder, None, &format!("watching {} since {}: nothing is compared yet", folder.display(), clock()));
    loop {
        match watch.look(listing(folder), Instant::now()) {
            Step::Wait => {}
            Step::Drop => {
                unload();
                let why = "the folder changed, the set before is dropped: nothing is compared until what is there is at rest with a translation.txt";
                status(folder, None, &format!("{}: {why}", clock()));
            }
            Step::Take => take(folder, &watch.seen),
            Step::Unlisted => status(
                folder,
                None,
                &format!(
                    "{}: nothing is compared: the folder holds .dxil files and no translation.txt. A translation that failed or is \
                     still under way, or a tool that writes none (`pass.py rtr -w` does not): translate with `victory replay --retranslate`",
                    clock()
                ),
            ),
        }
        std::thread::sleep(POLL);
    }
}

/// The local time of day.
fn clock() -> String {
    // SAFETY: the system fills the whole structure it is given.
    let t = unsafe {
        let mut t = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

/// Writes `ab-result.txt`. Something said of a set (`of`) is not written once that set is gone.
fn write_result(folder: &Path, of: Option<u32>, text: &str) {
    let _one = lock(&RESULT);
    if of.is_some_and(|generation| generation != GENERATION.load(Acquire)) {
        return;
    }
    if let Err(e) = std::fs::write(folder.join(shader_set::RESULT_FILE), format!("{text}\n"))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        println!("shader A/B: the result was not written: {e}");
    }
}

/// Where the comparison stands, to the log and to `ab-result.txt` in place of what was there.
fn status(folder: &Path, of: Option<u32>, text: &str) {
    println!("shader A/B: {text}");
    write_result(folder, of, &format!("shader A/B: {text}"));
}

/// No set: the game's own code alone, and the second PSOs released (the lists that bound one hold
/// their own reference).
fn unload() {
    GENERATION.store(0, Release);
    *SET.write().unwrap_or_else(|e| e.into_inner()) = None;
    queue().waiting.clear();
    let holders = std::mem::take(&mut *lock(&MADE));
    for pending in holders.iter().filter_map(Weak::upgrade) {
        *lock(&pending.ab.pso) = None;
    }
}

/// The programs `translation.txt` lists, read now, and what is to be said of them; no other file of
/// the folder. `game`: [`shader_set::settings`] of this process. `Err`: why nothing is compared.
fn read_set(folder: &Path, listing: &Listing, game: &str) -> Result<(BTreeMap<String, Program>, Vec<String>), String> {
    let manifest = std::fs::read_to_string(folder.join(shader_set::SETTINGS_FILE)).map_err(|e| format!("translation.txt is unreadable: {e}"))?;
    let differs = shader_set::differences(game, &manifest);
    if !differs.host.is_empty() {
        return Err(format!("it was translated for another host: {}", differs.host.join("; ")));
    }
    let listed = shader_set::listed(&manifest);
    if listed.is_empty() {
        return Err("translation.txt lists no program: translate with `victory replay --retranslate` of a build that lists them".into());
    }
    let mut programs = BTreeMap::new();
    for (hash, digest) in listed {
        let path = folder.join(format!("{hash}.dxil"));
        let code = std::fs::read(&path).map_err(|e| format!("{hash}.dxil, which translation.txt lists, is unreadable: {e}"))?;
        if shader_set::digest(&code) != digest {
            return Err(format!(
                "{hash}.dxil is not the code translation.txt lists: written since by a tool that writes no translation.txt \
                 (`pass.py rtr -w` does not); translate again with `victory replay --retranslate`"
            ));
        }
        let interface = std::fs::read_to_string(path.with_extension("iface")).ok().map(Arc::from);
        programs.insert(hash, Program::Unseen(Arc::new(code), interface, digest.into()));
    }
    let mut notes: Vec<String> = differs.switches.iter().map(|line| format!("translated with another switch, {line}")).collect();
    if differs.source {
        notes.push("translated by a translator of other sources than the game's".into());
    }
    let others = listing.keys().filter(|n| n.strip_suffix(".dxil").is_some_and(|hash| !programs.contains_key(hash))).count();
    if others > 0 {
        notes.push(format!("{others} .dxil files of the folder are not in translation.txt and are not compared"));
    }
    Ok((programs, notes))
}

/// Takes the folder's set in place of the one before.
fn take(folder: &Path, listing: &Listing) {
    unload();
    if !listing.keys().any(|n| n.ends_with(".dxil")) {
        status(folder, None, &format!("{}: no set in {}: the game's own code alone", clock(), folder.display()));
        return;
    }
    let (programs, notes) = match read_set(folder, listing, &shader_set::settings()) {
        Ok(read) => read,
        Err(why) => {
            status(folder, None, &format!("{}: the set in {} is refused, nothing is compared: {why}", clock(), folder.display()));
            return;
        }
    };
    let generation = LOADS.fetch_add(1, Relaxed) + 1;
    let set = Set {
        generation,
        folder: folder.to_owned(),
        taken: Instant::now(),
        at: clock(),
        notes,
        programs: Mutex::new(programs),
        made: AtomicU32::new(0),
        failed: AtomicU32::new(0),
    };
    let head = set.head();
    *SET.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(set));
    *lock(&LEDGER) = ledger::Ledger::new();
    GENERATION.store(generation, Release);
    status(folder, Some(generation), &format!("{head}\n  not measuring yet: the second pipelines are made as the scene binds them"));
}

fn start() {
    static START: Once = Once::new();
    let Some(folder) = folder() else { return };
    START.call_once(|| {
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
            if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
                println!("shader A/B: no thread ({e}); nothing is compared");
            }
        };
        spawn("victory-ab-watch", Box::new(move || watch(folder)));
        let makers = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).max(2);
        for k in 0..makers {
            spawn(&format!("victory-ab-make-{k}"), Box::new(maker));
        }
    });
}

/// Whether phases may be counted: a set is in and the second PSOs the scene asked for are made.
/// Once so for a set it stays so; a pipeline first bound later is made on the way, and the phase
/// that wanted it says so. At each present (`crate::ab`).
pub(crate) fn settled() -> bool {
    start();
    let ready = ready();
    if !ready {
        // (held, nothing is counted: a phase begun for a set that went would keep every list's span
        // for as long as the session lasts)
        crate::host::card_time::phase_drop();
    }
    ready
}

fn ready() -> bool {
    let Some(set) = current() else { return false };
    if SETTLED.load(Relaxed) == set.generation {
        return true;
    }
    // (the scene's binds take a frame to ask, the driver's own threads a moment to finish)
    if set.taken.elapsed() < Duration::from_secs(2) {
        return false;
    }
    {
        let q = queue();
        if !q.waiting.is_empty() || q.making != 0 {
            return false;
        }
    }
    if set.made.load(Relaxed) == 0 {
        // (said again every few seconds: the scene may not be on screen yet, and the control of an
        // unchanged translator ends here)
        static SAID: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
        let mut said = lock(&SAID);
        let first = said.is_none_or(|(generation, _)| generation != set.generation);
        if set.taken.elapsed() > Duration::from_secs(10) && (first || said.is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(5))) {
            *said = Some((set.generation, Instant::now()));
            let text = format!("shader A/B: {}\n  nothing to compare: the scene binds no pipeline with other code{}", set.head(), set.listed());
            if first {
                println!("{text}");
            }
            write_result(&set.folder, Some(set.generation), &text);
        }
        return false;
    }
    SETTLED.store(set.generation, Relaxed);
    status(&set.folder, Some(set.generation), &format!("{}\n  phases begin; no pair yet{}", set.head(), set.listed()));
    true
}

/// The counted part of a phase begins.
pub(crate) fn count_from() {
    MISSED.store(0, Relaxed);
    crate::host::card_time::phase_begin();
}

/// A counted phase ended: `frames` are its frame times in ms, sorted, `draws` its draws a frame.
pub(crate) fn phase(number: u64, set_arm: bool, frames: &[f32], draws: f64) {
    let Some(set) = current().filter(|s| SETTLED.load(Relaxed) == s.generation) else { return };
    let missed = MISSED.swap(0, Relaxed);
    let per = frames.len().max(1) as f64;
    let card = crate::host::card_time::phase_busy_ms().map(|ms| ms.map(|ms| ms / per));
    let arm = if set_arm { "set" } else { "game" };
    let said = card.map_or("not stamped".to_owned(), |[direct, compute]| format!("{direct:.2} ms a frame, compute queue {compute:.2}"));
    tracing::info!(target: "victory_gpu::frames", "shader A/B phase {number}: {arm}, card {said}, {missed} binds not made yet");
    let report = {
        let mut ledger = lock(&LEDGER);
        let phase = ledger::Phase { number, set: set_arm, frames: frames.to_vec(), draws, card, missed };
        ledger.add(phase).then(|| ledger.report())
    };
    if let Some(report) = report {
        let text = format!("shader A/B: {}\n{report}", set.head());
        println!("{text}");
        write_result(&set.folder, Some(set.generation), &format!("{text}{}", set.listed()));
    }
}

/// A word for the frame-rate line (the overlay draws upper case, digits and a few marks).
pub(crate) fn screen() -> Option<String> {
    folder()?;
    let Some(set) = current() else { return Some("AB NO SET".into()) };
    if SETTLED.load(Relaxed) != set.generation {
        let waiting = {
            let q = queue();
            q.waiting.len() + q.making as usize
        };
        return Some(if waiting > 0 { format!("AB MAKING {waiting}") } else { "AB NOTHING YET".into() });
    }
    Some(lock(&LEDGER).short())
}

#[cfg(test)]
mod tests;
