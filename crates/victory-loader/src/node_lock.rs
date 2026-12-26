//! The lock of a node of the title's motion tasks, which the title can leave taken (`VICTORY_NODE_LOCK_PAIR`, on;
//! `=0` leaves the title as it is).
//!
//! A step of such a task runs in two halves: the first takes the node's lock and returns with it held, the second
//! gives it back, and between them the step can ask for another turn of its job. The driver of the steps and both
//! halves each ask anew whether the task is to be left out, and if so return at once. The answer can change while a
//! step is open: the driver then ends the job and nobody gives the lock back (the next job that wants the node sleeps
//! for ever and the title's watchdog ends the run). The other way round, a second half without its first gives back a
//! lock nobody took, and two threads then fit into the node. So the three places that ask keep a note of the steps
//! that hold their lock: a step left out while it holds it gives it back, and a second half whose step does not hold
//! it takes it first (at most [`PATIENCE`]; else the half is left out). Every other answer is the title's own.
//!
//! Read in the title's code (the driver and both halves); that it happens in a run of ours is not seen.
//!
//! A note is the task's, not only the node's: the halves are called by the driver on its own thread, which says the
//! task first. A step that is left out from its start to its end therefore never touches the lock another task holds.
//!
//! The places are title facts (`races.node_lock.*`, the four calls with their bytes; the two functions called are read
//! from them). All three hooks go in or none. Where the bytes are: the lock and the task are the title's memory,
//! read in place on the title's job threads. From tequila `41e52f4` by recompdev (NOTICE.md), with the notes per task.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::title_detour::{call, called, present};

/// Offsets in the title's structures: a task's node and the driver's state byte; a node's lock, whose high half is
/// a signed count (1: free, 0: held, -n: held with n threads asleep).
const TASK_NODE: usize = 0x50;
const TASK_STATE: usize = 0x60;
const NODE_LOCK: usize = 0x8;
const ONE: u64 = 1 << 32;
/// How long a second half waits for a lock its step does not have. The title holds it for microseconds.
const PATIENCE: Duration = Duration::from_millis(100);

/// Whether the task is to be left out: `(node's network, node's owner)`.
type Ask = unsafe extern "system" fn(usize, usize) -> u8;
/// Gives permits to threads that sleep on a lock: 0 when the lock had changed, with `seen` brought up to date.
type Wake = unsafe extern "system" fn(*const AtomicU64, u32, *mut u64) -> u8;

static TITLE: OnceLock<(Ask, Wake)> = OnceLock::new();

thread_local! {
    /// The task and node whose step the driver on this thread works on.
    static TURN: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

/// The driver's two kinds of steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Timed,
    Untimed,
}

impl Step {
    /// Whether the driver's state byte says that this step waits for another turn: its bit is clear only then.
    fn waits(self, state: u8) -> bool {
        state & if self == Step::Timed { 1 } else { 2 } == 0
    }
}

/// A step of a task on a node.
type Of = (usize, usize, Step);

/// The steps that hold their node's lock: a few at any time, in parts by node.
struct Held([Mutex<Vec<Of>>; 16]);

static HELD: Held = Held([const { Mutex::new(Vec::new()) }; 16]);

impl Held {
    fn part(&self, node: usize) -> std::sync::MutexGuard<'_, Vec<Of>> {
        self.0[(node >> 4 ^ node >> 10) % self.0.len()].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn note(&self, of: Of) {
        let mut held = self.part(of.1);
        if !held.contains(&of) {
            held.push(of);
        }
    }

    /// Drops the note; false if there was none.
    fn end(&self, of: Of) -> bool {
        let mut held = self.part(of.1);
        let at = held.iter().position(|&h| h == of);
        at.map(|at| held.swap_remove(at)).is_some()
    }
}

fn count(lock: u64) -> i32 {
    (lock >> 32) as i32
}

/// Gives the lock back as the title's second half does. False if it is free (the node is another by now): one permit
/// more would let two threads in.
fn give_back(lock: &AtomicU64, wake: Wake) -> bool {
    let mut seen = lock.load(Ordering::Acquire);
    loop {
        match count(seen) {
            1.. => return false,
            0 => match lock.compare_exchange(seen, seen + ONE, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(now) => seen = now,
            },
            // SAFETY: the title's own function on its own lock, as the half calls it when threads sleep.
            _ if unsafe { wake(lock, 1, &mut seen) } != 0 => return true,
            _ => {}
        }
    }
}

/// Takes the lock if it comes free within `patience`: a wait without end here would be the same freeze again.
fn take(lock: &AtomicU64, patience: Duration) -> bool {
    let began = Instant::now();
    loop {
        let seen = lock.load(Ordering::Acquire);
        if count(seen) > 0 {
            if lock.compare_exchange(seen, seen - ONE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return true;
            }
        } else if began.elapsed() < patience {
            std::thread::sleep(Duration::from_millis(1));
        } else {
            return false;
        }
    }
}

/// Said the 1st, 2nd, 4th, .. time each thing is done.
#[cold]
fn said(what: usize, step: Step) {
    static TIMES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    let times = TIMES[what].fetch_add(1, Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        let what = [
            "was left out while it held its node's lock: given back",
            "went on without its node's lock: taken first",
            "went on without its node's lock, which stayed taken: left out",
        ][what];
        tracing::warn!(id = "E-LOADER-NODE-LOCK-PAIR", times, "a motion task's {step:?} step {what} (VICTORY_NODE_LOCK_PAIR)");
    }
}

/// The lock of `node`.
///
/// # Safety
/// `node` is a live node of the title's.
unsafe fn lock_of<'a>(node: usize) -> &'a AtomicU64 {
    // SAFETY: by contract; the title changes it with locked instructions.
    unsafe { &*((node + NODE_LOCK) as *const AtomicU64) }
}

unsafe extern "system" fn driver_asked(network: usize, owner: usize, task: usize, timed: u32) -> u8 {
    let Some(&(ask, wake)) = TITLE.get() else { return 0 };
    // SAFETY: the title's own arguments.
    let answer = unsafe { ask(network, owner) };
    // SAFETY: the driver has just read the node from this task, whose turn is on this thread.
    let node = unsafe { ((task + TASK_NODE) as *const usize).read() };
    TURN.set((task, node));
    if answer != 0 {
        // SAFETY: as above.
        let state = unsafe { ((task + TASK_STATE) as *const u8).read() };
        let step = if timed as u8 != 0 { Step::Timed } else { Step::Untimed };
        // SAFETY: as above.
        if step.waits(state) && HELD.end((task, node, step)) && give_back(unsafe { lock_of(node) }, wake) {
            said(0, step);
        }
    }
    answer
}

/// What a half is told. `first` takes the lock next unless left out; the second gives it back at its end.
fn half(held: &Held, of: Of, first: bool, left_out: bool, lock: &AtomicU64, wake: Wake) -> bool {
    let step = of.2;
    if first {
        if left_out {
            held.end(of);
        } else {
            held.note(of);
        }
        return left_out;
    }
    let noted = held.end(of);
    if left_out {
        if noted && give_back(lock, wake) {
            said(0, step);
        }
        return true;
    }
    // A free lock is not held by this step, whatever an old note says.
    if noted && count(lock.load(Ordering::Acquire)) <= 0 {
        return false;
    }
    if take(lock, PATIENCE) {
        said(1, step);
        false
    } else {
        said(2, step);
        true
    }
}

fn half_asked(network: usize, owner: usize, node: usize, first: u32, step: Step) -> u8 {
    let Some(&(ask, wake)) = TITLE.get() else { return 0 };
    // SAFETY: the title's own arguments.
    let answer = unsafe { ask(network, owner) };
    let (task, turn) = TURN.get();
    // a half of a node the driver on this thread does not name is left to the title.
    if turn != node {
        return answer;
    }
    // SAFETY: the node this half works on.
    let lock = unsafe { lock_of(node) };
    let left_out = half(&HELD, (task, node, step), first as u8 != 0, answer != 0, lock, wake);
    if left_out && answer == 0 { 1 } else { answer }
}

unsafe extern "system" fn timed_asked(network: usize, owner: usize, node: usize, first: u32) -> u8 {
    half_asked(network, owner, node, first, Step::Timed)
}

unsafe extern "system" fn untimed_asked(network: usize, owner: usize, node: usize, first: u32) -> u8 {
    half_asked(network, owner, node, first, Step::Untimed)
}

// The question's own arguments do not say which step it is for. At each of the three calls the title keeps that in
// registers a call preserves (read in its code; the bytes of the calls are compared before anything is hooked).

/// The driver has its task in rsi and whether the step is the timed one in r15d.
#[unsafe(naked)]
unsafe extern "system" fn driver_asks(_network: usize, _owner: usize) -> u8 {
    core::arch::naked_asm!("mov r8, rsi", "mov r9d, r15d", "jmp {to}", to = sym driver_asked)
}

/// The timed half has its node in rdi and in ebx whether it is the first.
#[unsafe(naked)]
unsafe extern "system" fn timed_asks(_network: usize, _owner: usize) -> u8 {
    core::arch::naked_asm!("mov r8, rdi", "mov r9d, ebx", "jmp {to}", to = sym timed_asked)
}

/// The other half has its node in rsi and in ebx whether it is the first.
#[unsafe(naked)]
unsafe extern "system" fn untimed_asks(_network: usize, _owner: usize) -> u8 {
    core::arch::naked_asm!("mov r8, rsi", "mov r9d, ebx", "jmp {to}", to = sym untimed_asked)
}

/// Hooks the three calls, if the title's facts name them and the image holds them.
///
/// # Safety
/// `base` is the mapped image of `size` bytes whose original BLAKE3 is `hash`, and none of its code runs yet.
pub unsafe fn install(base: usize, size: usize, hash: &blake3::Hash) {
    if std::env::var_os("VICTORY_NODE_LOCK_PAIR").is_some_and(|v| v == "0") {
        return;
    }
    const DRIVER: &str = "races.node_lock.driver";
    const TIMED: &str = "races.node_lock.timed";
    const UNTIMED: &str = "races.node_lock.untimed";
    const WAKE: &str = "races.node_lock.wake";
    // SAFETY: the caller's.
    let all = [DRIVER, TIMED, UNTIMED, WAKE].iter().all(|key| unsafe { present(base, size, hash, key) });
    let (Some(ask), Some(wake), true) = (called(base, DRIVER), called(base, WAKE), all) else {
        println!("title races:   motion task locks not paired (no facts races.node_lock.*, or other bytes)");
        return;
    };
    if called(base, TIMED) != Some(ask) || called(base, UNTIMED) != Some(ask) {
        println!("title races:   motion task locks not paired (the three calls ask different functions)");
        return;
    }
    // SAFETY: the two functions the title's own calls name, in this exact image.
    let title = unsafe { (std::mem::transmute::<usize, Ask>(ask), std::mem::transmute::<usize, Wake>(wake)) };
    if TITLE.set(title).is_err() {
        return;
    }
    // Halves first: a half whose driver is not hooked leaves the answer to the title (no task is said).
    let mut placed = true;
    for (key, hook) in [(TIMED, timed_asks as *const () as usize), (UNTIMED, untimed_asks as *const () as usize), (DRIVER, driver_asks as *const () as usize)] {
        // SAFETY: the bytes are there (above); the hook takes what the function it stands for takes, plus the
        // registers named at it; no title code runs yet.
        placed = placed && unsafe { call(base, size, hash, key, hook) };
    }
    if placed {
        println!("title races:   motion task locks paired");
    } else {
        println!("title races:   motion task locks not paired (a call could not be hooked)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "system" fn no_sleepers(_: *const AtomicU64, _: u32, _: *mut u64) -> u8 {
        unreachable!("nobody sleeps here")
    }

    /// A wrong note here frees a lock another task holds, or waits for one this thread holds: two threads in a node,
    /// or the freeze this is against. Neither is seen before a long run of the title.
    #[test]
    fn a_task_left_out_never_touches_the_lock_of_another() {
        const FREE: u64 = ONE + 0x7F;
        let (held, lock) = (Held([const { Mutex::new(Vec::new()) }; 16]), AtomicU64::new(FREE));
        let at = |task, first, left_out| half(&held, (task, 0x1000, Step::Timed), first, left_out, &lock, no_sleepers);
        // task 1's first half takes the lock and asks for another turn.
        assert!(!at(1, true, false));
        assert!(take(&lock, Duration::ZERO));
        // task 2 of the same node is left out from its start to its end.
        assert!(at(2, true, true));
        assert!(at(2, false, true));
        assert_eq!(count(lock.load(Ordering::Relaxed)), 0);
        // task 1's second half finds its note and takes nothing.
        assert!(!at(1, false, false));
        assert_eq!(count(lock.load(Ordering::Relaxed)), 0);
        lock.store(FREE, Ordering::Relaxed);
        // left out while holding: given back once.
        assert!(!at(1, true, false));
        assert!(take(&lock, Duration::ZERO));
        assert!(at(1, false, true));
        assert_eq!(lock.load(Ordering::Relaxed), FREE);
        // a second half without its first takes the lock before it gives it back.
        assert!(!at(1, false, false));
        assert_eq!(count(lock.load(Ordering::Relaxed)), 0);
    }
}
