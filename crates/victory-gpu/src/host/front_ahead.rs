//! The refreshes in front of a submission, done while the submission stands in
//! the line and before the submitting thread comes to it
//! (`VICTORY_FRONT_AHEAD=1`, off by default; live with `VICTORY_AB`).
//!
//! Where the bytes are: the same one hop as without the switch, title memory
//! to a copy's CPU side (which the next send takes from there to the card, if
//! the copy has a card side). No hop is added, and none is repeated: a span
//! done ahead is not asked about and not refreshed by the submitting thread.
//! What changes is the thread and the moment. The submitting thread spent
//! 4.5 ms of 27.9 running in the refreshes in front and some 2 ms waiting for
//! its helpers there, and about 1.4 asking the write watch (p5-1129-1709),
//! with some 15 submissions standing in the line behind the one it does.
//!
//! Why it is the same bytes: the lists of a submission were submitted, so what
//! the title's CPU wrote for them is written; the title does not write it again
//! until a fence behind them is reached, which no submission in the line has
//! done. So a refresh at any moment between the submit call and the lists'
//! turn takes the bytes the lists are to see, unless something of ours or of
//! the card's changes them in between, and those spans are left alone:
//!
//! - a range that shaders, bottom-of-pipe writes or read-backs of anything
//!   before the lists write (in the line, being prepared, in the air or being
//!   landed), or the lists themselves;
//! - copies a shader was ever declared to write ([`Shadow::front_may`]). With
//!   `VICTORY_DECLARE_LEARNED` the parts of them no shader was found to write
//!   are refreshed ahead too, and once more by the submission, which finds
//!   little left ([`Shadow::front_update_partly`]);
//! - everything behind a list with a step that writes title memory on the CPU,
//!   until that list has been prepared, and behind one that is not translated;
//! - everything behind a wait of its queue that is not met and that nothing in
//!   the line or in the air is known to meet: the CPU may write what is behind
//!   it, and then meet it.
//!
//! Threads: `victory-front-*` ([`threads`] of them), each takes the first list
//! in the line that nobody began. They hold no lock of the line while they
//! copy; a copy's own locks are held as its refresh by the submitting thread
//! holds them. They ask the write watch with askings that stand beside the
//! submitting thread's ([`crate::watch::alongside`]). The submitting thread
//! never waits for them: it takes a list over as it is ([`Early::close`]), and
//! does what is not marked done itself (a copy being refreshed right then is
//! behind that copy's lock, and then has nothing new).

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

pub(crate) fn on() -> bool {
    crate::toggled_off!("VICTORY_FRONT_AHEAD")
}

/// Whether the submitting thread itself does it, for every list standing in the
/// line at once (`VICTORY_FRONT_JOINT=1`, off by default; live with
/// `VICTORY_AB`; not with `VICTORY_FRONT_AHEAD`, whose threads do the same
/// list by list).
///
/// What it is for: the frame's 25 groups of submissions each asked the write
/// watch about their own spans (5.3 ms a frame), told those with nothing new
/// (9 of 10 of some 10,000) and gave the rest to the pool's threads (7.5 ms
/// of wall for 10.8 of thread time, in 38 calls; fa1-1129-1838), while some 18
/// submissions stood in the line, mostly with the same copies. Here it is one
/// asking, one look and one call for all of them, each copy once. The bytes
/// and the rules are the module's ([`joint`]).
pub(crate) fn joint_on() -> bool {
    crate::toggled_off!("VICTORY_FRONT_JOINT")
}

/// Whether lists keep which of their folds were done ahead.
pub(super) fn early_on() -> bool {
    on() || joint_on()
}

/// How many threads (`VICTORY_FRONT_AHEAD_THREADS`, 1 to 8; 2).
fn threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_FRONT_AHEAD_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(2).clamp(1, 8)
    })
}

static ARMED: AtomicBool = AtomicBool::new(false);

/// Whether the threads were ever started (a declaration of shader writes
/// waits for their copies, [`Shadow::writing`]).
pub(crate) fn armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

/// Of one closed list: which of its folds ([`refresh::ListFront::copies`]) were
/// brought up to date ahead.
#[derive(Default)]
pub(super) struct Early {
    done: Vec<AtomicU64>,
    /// [`BEGUN`] and [`CLOSED`].
    state: AtomicU8,
}

const BEGUN: u8 = 1;
const CLOSED: u8 = 2;

impl Early {
    /// For `n` folds; room for none with the switch off.
    pub(super) fn new(n: usize) -> Early {
        Early { done: if early_on() { (0..n.div_ceil(64)).map(|_| AtomicU64::new(0)).collect() } else { Vec::new() }, state: AtomicU8::new(0) }
    }

    /// The submitting thread takes the list over.
    pub(super) fn close(&self) {
        self.state.fetch_or(CLOSED, Ordering::AcqRel);
    }

    fn closed(&self) -> bool {
        self.state.load(Ordering::Acquire) & CLOSED != 0
    }

    /// Whether the caller is the one that does the list.
    fn begin(&self) -> bool {
        !self.done.is_empty() && self.state.fetch_or(BEGUN, Ordering::AcqRel) == 0
    }

    fn open(&self) -> bool {
        !self.done.is_empty() && self.state.load(Ordering::Acquire) == 0
    }

    pub(super) fn done(&self, i: usize) -> bool {
        self.done.get(i / 64).is_some_and(|w| w.load(Ordering::Acquire) >> (i % 64) & 1 != 0)
    }

    /// Nothing is done of a list that is submitted once more as it is: what
    /// was found done was for the submission that takes it over now. (Nobody
    /// begins it again: [`CLOSED`] stays.)
    pub(super) fn forget(&self) {
        self.done.iter().for_each(|w| w.store(0, Ordering::Release));
    }

    fn set(&self, i: usize) {
        if let Some(w) = self.done.get(i / 64) {
            w.fetch_or(1 << (i % 64), Ordering::Release);
        }
    }
}


/// `VICTORY_WARM_AT_CLOSE=1` (off by default; read at each close, so
/// `VICTORY_AB=<s>,VICTORY_WARM_AT_CLOSE` flips it live; `VICTORY_WARM_THREADS`,
/// 1 to 4, 2): when a list closes (`HostList::summarize`, on a thread of the
/// recorders), the copies it refreshes are brought up to date on threads of
/// their own, before the title submits it and long before the submitting
/// thread comes to it.
///
/// Where the bytes are: the same one hop, title memory to the copy's CPU side,
/// that the submission's own refresh makes; a byte the title does not write
/// again is not moved a second time (the submission's refresh asks the write
/// watch, which finds what was written since, and copies those pages only).
///
/// Why rule 1 holds: the title may write until it submits, so nothing here is
/// trusted. Unlike [`bring_up`] no fold is marked done (`Early::set` is never
/// called): the submitting thread refreshes every span as without the switch,
/// and the journal tells it, per page, what was written after this refresh's
/// asking (the kernel's write watch is reset by every asking; a write while
/// the copy is read is found by the next one). So the picture does not depend
/// on whether the title wrote before or after the close, only on the protocol
/// that two refreshes of one copy in a row already keep
/// (`refreshed_ranges_hold_title_memory` plays it). Rule 3: a byte the title
/// writes again after the close is moved twice.
///
/// What is left out, as in [`bring_up`] (a copy shaders were ever declared to
/// write, one in place or an arena, a range flights in the air write, ranges
/// the list's own steps give), and also a range a put of a copy done in a
/// list may still write ([`super::placed_wait::pending_meets`]).
/// What the lists in front of this one in the line do is not known at the close:
/// a title buffer copy done on the CPU or a step of ours there writes title
/// memory later, and the kernel's watch or `wrote` tells the submission's
/// refresh of the pages it wrote.
pub(crate) fn warm_on() -> bool {
    crate::toggled_off!("VICTORY_WARM_AT_CLOSE")
}

fn warm_threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_WARM_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(2).clamp(1, 4))
}

type WarmQueue = (Mutex<std::collections::VecDeque<Arc<summary::Summary>>>, std::sync::Condvar);
static WARM: WarmQueue = (Mutex::new(std::collections::VecDeque::new()), std::sync::Condvar::new());
/// Lists warmed, copies refreshed, copies with nothing new, lists dropped
/// (the queue was long), microseconds of the threads, bytes copied.
static WARMED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// The most lists waiting; older ones are let go (their submission is near).
const WARM_MOST: usize = 64;

/// A list closed with this summary.
pub(super) fn warm_post(sum: Arc<summary::Summary>) {
    if !warm_on() {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        for n in 0..warm_threads() {
            let made = std::thread::Builder::new().name(format!("victory-warm-{n}")).spawn(warm_serve);
            if made.is_err() {
                tracing::warn!(id = "E-GPU-HOST-WARM-THREAD", "a thread of the refreshes at a list's close could not be started (VICTORY_WARM_AT_CLOSE)");
            }
        }
    });
    let mut queue = WARM.0.lock().unwrap_or_else(|e| e.into_inner());
    if queue.len() >= WARM_MOST {
        queue.pop_front();
        WARMED[3].fetch_add(1, Ordering::Relaxed);
    }
    queue.push_back(sum);
    drop(queue);
    WARM.1.notify_one();
}

fn warm_serve() {
    crate::shadow::solo_thread();
    #[cfg(windows)]
    let mut priority = crate::cores::Priority::new();
    let _beside = crate::watch::alongside();
    let mut room = Room::default();
    loop {
        #[cfg(windows)]
        priority.keep();
        let sum = {
            let mut queue = WARM.0.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(sum) = queue.pop_front() {
                    break sum;
                }
                queue = WARM.1.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        };
        if warm_on() {
            let began = std::time::Instant::now();
            warm_one(&sum, &mut room);
            WARMED[4].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }
}

/// [`bring_up`] without the line's facts and without marking anything done.
fn warm_one(sum: &summary::Summary, room: &mut Room) {
    let Room { written, at, spans, ranges } = room;
    WARMED[0].fetch_add(1, Ordering::Relaxed);
    written.clear();
    let mut all = Vec::new();
    join_ranges(&mut all, super::line().written().iter().copied());
    written.append(&mut all);
    at.clear();
    for (i, (key, _)) in sum.front.shadows().iter().enumerate() {
        at.insert(*key, i);
    }
    spans.clear();
    for (n, &(key, from, to, given)) in sum.front.copies().iter().enumerate() {
        if from >= to || given {
            continue;
        }
        let Some(&i) = at.get(&key) else { continue };
        if sum.front.shadows()[i].1.front_may() && !touches(written, from, to) && !super::placed_wait::pending_meets(from, to) {
            spans.push((n, i, from, to));
        }
    }
    if spans.is_empty() {
        return;
    }
    let shadow = |i: usize| &sum.front.shadows()[i].1;
    ranges.clear();
    ranges.extend(spans.iter().filter(|s| shadow(s.1).asked_ahead()).map(|s| (s.2, s.3)));
    crate::watch::ask_once(ranges);
    {
        let look = crate::watch::look();
        spans.retain(|&(_, i, from, to)| {
            let s = shadow(i);
            let known = s.nothing_new_since(&look, from, to - from) || s.nothing_new_in(&look, from, to - from);
            if known {
                WARMED[2].fetch_add(1, Ordering::Relaxed);
            }
            !known
        });
    }
    for &(_, i, from, to) in spans.iter() {
        if shadow(i).front_update(from, to) {
            WARMED[1].fetch_add(1, Ordering::Relaxed);
        }
    }
    crate::watch::ask_once_end();
}

/// [`WARMED`], for the frame line.
fn warm_line(frames: f64) {
    let s: Vec<f64> = WARMED.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if s[0] > 0.0 {
        tracing::info!(
            "refreshes at a list's close, per frame (VICTORY_WARM_AT_CLOSE): {:.1} lists, {:.0} copies refreshed, {:.0} with nothing new, \
             {:.1} lists let go; {:.2} ms, all threads",
            s[0],
            s[1],
            s[2],
            s[3],
            s[4] / 1e3
        );
    }
}

/// What the line needs to know of a list in it.
#[derive(Clone)]
pub(crate) struct Facts(Arc<summary::Summary>);

impl Facts {
    /// Of `list`: none if it has no summary (nothing behind it in the line can
    /// be judged then).
    pub(crate) fn of(list: &HostList) -> Option<Facts> {
        list.summary().map(Facts)
    }

    /// Whether some step of it writes title memory on the CPU.
    pub(crate) fn writes_title(&self) -> bool {
        self.0.copy_or_run
    }

    /// Whether nobody began it.
    pub(crate) fn open(&self) -> bool {
        self.0.early.open()
    }

    pub(crate) fn begin(&self) -> bool {
        self.0.early.begin()
    }
}

/// Since the last frame line: lists begun, folds looked at, done as they had
/// nothing new, refreshed, left for what something writes, left as the copy
/// may not, left as the list was taken over; bytes; and what the submitting
/// thread found: spans done, spans still to do.
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
const LISTS: usize = 0;
const FOLDS: usize = 1;
const CLEAN: usize = 2;
const UPDATED: usize = 3;
const WRITTEN: usize = 4;
const MAY_NOT: usize = 5;
const TAKEN_OVER: usize = 6;
const BYTES: usize = 7;
const FOUND: usize = 8;
const LEFT: usize = 9;
const US: usize = 10;
/// With [`joint_on`]: passes made, and the copies they looked at.
const PASSES: usize = 11;
const SPANS: usize = 12;

fn add(what: usize, n: usize) {
    STATS[what].fetch_add(n as u64, Ordering::Relaxed);
}

pub(crate) fn copied(bytes: usize) {
    add(BYTES, bytes);
}

/// What [`Batch::plan_front`] found done, and not.
pub(super) fn found(done: usize, left: usize) {
    add(FOUND, done);
    add(LEFT, left);
}

/// [`STATS`], for the frame line.
pub(super) fn line(frames: f64) {
    warm_line(frames);
    let s: Vec<f64> = STATS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if s[LISTS] > 0.0 || s[FOUND] > 0.0 {
        tracing::info!(
            "refreshes in front done ahead, per frame (VICTORY_FRONT_AHEAD): {:.1} lists begun with {:.0} copies: {:.0} had nothing new, \
             {:.0} refreshed ({:.1} MB), {:.0} left for what something writes, {:.0} of copies shaders write, {:.0} as the list was taken over; \
             {:.2} ms, all threads; the submitting thread found {:.0} done and {:.0} to do; jointly (VICTORY_FRONT_JOINT) {:.1} times, {:.0} copies",
            s[LISTS],
            s[FOLDS],
            s[CLEAN],
            s[UPDATED],
            s[BYTES] / 1e6,
            s[WRITTEN],
            s[MAY_NOT],
            s[TAKEN_OVER],
            s[US] / 1e3,
            s[FOUND],
            s[LEFT],
            s[PASSES],
            s[SPANS],
        );
    }
}

/// Threads asleep in [`serve`], and what they sleep at.
static ASLEEP: AtomicU64 = AtomicU64::new(0);
static MOVED: (Mutex<u64>, std::sync::Condvar) = (Mutex::new(0), std::sync::Condvar::new());

/// The line has something new: an entry, or a list of one translated. Cheap
/// when the threads are awake, or the switch is off.
pub(crate) fn wake() {
    if ASLEEP.load(Ordering::SeqCst) == 0 {
        return;
    }
    *MOVED.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    MOVED.1.notify_one();
}

/// Starts the threads, once, if the switch is (or may come) on.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !on() || armed() {
        return;
    }
    STARTED.call_once(|| {
        ARMED.store(true, Ordering::SeqCst);
        for n in 0..threads() {
            let made = std::thread::Builder::new().name(format!("victory-front-{n}")).spawn(serve);
            if made.is_err() {
                tracing::warn!(id = "E-GPU-HOST-FRONT-AHEAD-THREAD", "a thread of the refreshes in front done ahead could not be started (VICTORY_FRONT_AHEAD)");
            }
        }
    });
}

fn serve() {
    crate::shadow::solo_thread();
    #[cfg(windows)]
    let mut priority = crate::cores::Priority::new();
    let _beside = crate::watch::alongside();
    let mut room = Room::default();
    loop {
        #[cfg(windows)]
        priority.keep();
        // (Counted before the look, so that a wake after it is not lost; the
        // time limit is for the waits the CPU meets without a call of ours.)
        ASLEEP.fetch_add(1, Ordering::SeqCst);
        let seen = *MOVED.0.lock().unwrap_or_else(|e| e.into_inner());
        let found = if on() { crate::queue::front_look() } else { None };
        match found {
            Some((mine, before)) => {
                ASLEEP.fetch_sub(1, Ordering::SeqCst);
                let began = std::time::Instant::now();
                bring_up(&mine, &before, &mut room);
                add(US, began.elapsed().as_micros() as usize);
            }
            None => {
                let wait = std::time::Duration::from_millis(if on() { 2 } else { 100 });
                let held = MOVED.0.lock().unwrap_or_else(|e| e.into_inner());
                if *held == seen {
                    drop(MOVED.1.wait_timeout(held, wait).unwrap_or_else(|e| e.into_inner()));
                }
                ASLEEP.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

/// Room kept from list to list.
#[derive(Default)]
struct Room {
    written: Vec<(usize, usize)>,
    at: ByCopy<usize>,
    /// Fold, copy (its place among the list's), from, to.
    spans: Vec<(usize, usize, usize, usize)>,
    ranges: Vec<(usize, usize)>,
}

/// Brings the copies `mine` refreshes up to date; `before`: everything in the
/// line before it, its own submission's lists and itself.
fn bring_up(mine: &Facts, before: &[Facts], room: &mut Room) {
    let sum = &mine.0;
    let Room { written, at, spans, ranges } = room;
    add(LISTS, 1);
    add(FOLDS, sum.front.copies().len());
    // First what is in the line, then what is in the air: what goes from the
    // one to the other meanwhile is in one of them (and what is landed by
    // then is in title memory).
    written.clear();
    let mut all = Vec::new();
    join_ranges(&mut all, before.iter().flat_map(|f| f.0.written.iter().copied()).chain(super::line().written().iter().copied()));
    written.append(&mut all);
    at.clear();
    for (i, (key, _)) in sum.front.shadows().iter().enumerate() {
        at.insert(*key, i);
    }
    let (mut left, mut may_not) = (0, 0);
    let mut partly: Vec<(usize, usize, usize)> = Vec::new();
    spans.clear();
    for (n, &(key, from, to, given)) in sum.front.copies().iter().enumerate() {
        if from >= to {
            continue;
        }
        let Some(&i) = at.get(&key) else { continue };
        if given || !sum.front.shadows()[i].1.front_may() {
            if sum.front.shadows()[i].1.front_partly() {
                partly.push((i, from, to));
            }
            may_not += 1;
        } else if touches(written, from, to) {
            left += 1;
        } else {
            spans.push((n, i, from, to));
        }
    }
    add(WRITTEN, left);
    add(MAY_NOT, may_not);
    if spans.is_empty() && partly.is_empty() {
        return;
    }
    let shadow = |i: usize| &sum.front.shadows()[i].1;
    ranges.clear();
    ranges.extend(spans.iter().filter(|s| shadow(s.1).asked_ahead()).map(|s| (s.2, s.3)));
    ranges.extend(partly.iter().filter(|s| shadow(s.0).asked_ahead()).map(|s| (s.1, s.2)));
    crate::watch::ask_once(ranges);
    // Those with nothing new, told with one look at the journal.
    let mut clean = 0;
    {
        let look = crate::watch::look();
        spans.retain(|&(n, i, from, to)| {
            let s = shadow(i);
            let known = s.nothing_new_since(&look, from, to - from) || s.nothing_new_in(&look, from, to - from);
            if known {
                sum.early.set(n);
                clean += 1;
            }
            !known
        });
    }
    add(CLEAN, clean);
    let mut updated = 0;
    for (k, &(n, i, from, to)) in spans.iter().enumerate() {
        if sum.early.closed() {
            add(TAKEN_OVER, spans.len() - k);
            break;
        }
        if shadow(i).front_update(from, to) {
            sum.early.set(n);
            updated += 1;
        }
    }
    add(UPDATED, updated);
    for &(i, from, to) in &partly {
        if sum.early.closed() {
            break;
        }
        shadow(i).front_update_partly(from, to);
    }
    crate::watch::ask_once_end();
}

/// Copies to a job of [`joint`]'s.
const RUN: usize = 32;

/// [`joint_on`]: brings the copies up to date that the lists of `groups`
/// refresh: the submission about to be prepared and those that stand in the
/// line behind it, in order, each with whether its lists may be begun (not
/// behind a wait that nothing is known to meet). `groups` ends at the first
/// with a step that writes title memory on the CPU.
///
/// Runs on the submitting thread, which declares the ranges shaders write, so
/// no declaration comes between. What a list's shaders write counts from its
/// own submission on, and for all behind it, as in [`bring_up`].
pub(crate) fn joint(groups: &[(Vec<Facts>, bool)]) {
    // (The submission's own lists alone: its own preparing does them.)
    if !groups.iter().skip(1).any(|(facts, free)| *free && facts.iter().any(Facts::open)) {
        return;
    }
    let began = std::time::Instant::now();
    let _span = crate::timeline::span("refreshes in front: of all that stand in the line");
    let mut written = Vec::new();
    join_ranges(&mut written, super::line().written().iter().copied());
    /// A copy, the span of its refreshes, and what may be done of it.
    struct Place<'a> {
        shadow: &'a crate::shadow::Shadow,
        from: usize,
        to: usize,
        kind: u8,
    }
    const ALONE: u8 = 0;
    const PARTLY: u8 = 1;
    const WHOLE: u8 = 2;
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut places: Vec<Place> = Vec::new();
    // The folds that hang on a copy's being done: list, fold, copy.
    let mut folds: Vec<(&Early, usize, usize)> = Vec::new();
    let (mut lists, mut looked, mut left, mut may_not) = (0, 0, 0, 0);
    for (facts, free) in groups {
        join_ranges(&mut written, facts.iter().flat_map(|f| f.0.written.iter().copied()));
        if !free {
            continue;
        }
        for f in facts {
            if !f.begin() {
                continue;
            }
            let sum = &f.0;
            lists += 1;
            for (n, &(key, from, to, given)) in sum.front.copies().iter().enumerate() {
                if from >= to {
                    continue;
                }
                looked += 1;
                let i = *at.entry(key).or_insert_with(|| {
                    // SAFETY: the key is the address of a copy the list
                    // refreshes, whose `Arc` the list's fold holds
                    // (`ListFront::shadows`), and `groups` holds the fold.
                    let shadow = unsafe { &*(key as *const crate::shadow::Shadow) };
                    let kind = if shadow.front_may() {
                        WHOLE
                    } else if shadow.front_partly() {
                        PARTLY
                    } else {
                        ALONE
                    };
                    places.push(Place { shadow, from: usize::MAX, to: 0, kind });
                    places.len() - 1
                });
                let p = &mut places[i];
                let whole = p.kind == WHOLE && !given;
                if !whole {
                    may_not += 1;
                } else if touches(&written, from, to) {
                    left += 1;
                    continue;
                }
                if whole || p.kind == PARTLY {
                    (p.from, p.to) = (p.from.min(from), p.to.max(to));
                }
                if whole {
                    folds.push((&sum.early, n, i));
                }
            }
        }
    }
    // Those that cost most first, each alone; the others in runs.
    let heavy = |p: &Place| p.kind == PARTLY || p.shadow.heat() >= 64 << 10;
    let mut order: Vec<usize> = (0..places.len()).filter(|&i| places[i].from < places[i].to).collect();
    order.sort_by_key(|&i| !heavy(&places[i]));
    let solo = order.partition_point(|&i| heavy(&places[i]));
    order[..solo].sort_by_key(|&i| std::cmp::Reverse(places[i].shadow.heat()));
    let ranges: Vec<(usize, usize)> =
        order.iter().map(|&i| &places[i]).filter(|p| p.shadow.asked_ahead()).map(|p| (p.from, p.to)).collect();
    crate::watch::ask_once(&ranges);
    let jobs = solo + (order.len() - solo).div_ceil(RUN);
    let run_of = |job: usize| {
        if job < solo { job..job + 1 } else { solo + (job - solo) * RUN..(solo + (job - solo + 1) * RUN).min(order.len()) }
    };
    // Per job: which of its copies are done, and how many were refreshed.
    let found: Vec<(u32, u32)> = crate::shadow::wide_map(jobs, |job| {
        let run = &order[run_of(job)];
        let (mut done, mut updated) = (0u32, 0u32);
        {
            let look = crate::watch::look();
            for (k, &i) in run.iter().enumerate() {
                let p = &places[i];
                let len = p.to - p.from;
                if p.kind == WHOLE && (p.shadow.nothing_new_since(&look, p.from, len) || p.shadow.nothing_new_in(&look, p.from, len)) {
                    done |= 1 << k;
                }
            }
        }
        for (k, &i) in run.iter().enumerate() {
            let p = &places[i];
            if p.kind == PARTLY {
                p.shadow.front_update_partly(p.from, p.to);
            } else if done >> k & 1 == 0 && p.shadow.front_update(p.from, p.to) {
                done |= 1 << k;
                updated += 1;
            }
        }
        (done, updated)
    });
    crate::watch::ask_once_end();
    let mut done = vec![false; places.len()];
    for (job, (bits, _)) in found.iter().enumerate() {
        for (k, &i) in order[run_of(job)].iter().enumerate() {
            done[i] = bits >> k & 1 != 0;
        }
    }
    for (early, n, i) in folds {
        if done[i] {
            early.set(n);
        }
    }
    let updated: usize = found.iter().map(|f| f.1 as usize).sum();
    add(LISTS, lists);
    add(FOLDS, looked);
    add(SPANS, order.len());
    add(PASSES, 1);
    add(CLEAN, done.iter().filter(|d| **d).count().saturating_sub(updated));
    add(UPDATED, updated);
    add(WRITTEN, left);
    add(MAY_NOT, may_not);
    add(US, began.elapsed().as_micros() as usize);
}
