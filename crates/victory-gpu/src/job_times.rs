//! `VICTORY_JOB_TIMES=1` (off otherwise): each job and task of the title's worker pools timed by the function it
//! runs.
//!
//! Two calls of the title are pointed here:
//!
//! - the workers' one call of a job, `call [job]`, at [`run_job`]. Some jobs are a trampoline that calls a function
//!   kept in a task the job points at, so a job's name is two addresses: the job's function and, for a trampoline,
//!   the function it goes on to. A job that answers 0 is put back in its queue by the worker, and counted here.
//! - the task graph's one call of a node's body, at [`run_node`]. A named task is a node; the job that stands for it
//!   only enters the executor, which runs the node and then, in the same call, any successor that became ready. Each
//!   body is a row of its own, named by the function it runs.
//!
//! A row's time is its own: what a body run inside it took is that body's row and is taken off the outer one. So the
//! rows of the jobs that only enter the executor hold the executor's own work. The share on a processor is of the
//! whole sampled call, bodies inside it included. Printed with the frame-rate line: calls, time and re-queues a
//! frame, the dearest first, as offsets in the title's image.
//!
//! The places and offsets are title facts (`jobs.*`), read from the title folder; without them nothing is hooked.
//! A call costs two `rdtsc`, one probe of a table of its thread and three uncontended atomic adds; one call in 16
//! also asks the kernel twice for the thread's cycles, which tells a job that works from one that waits inside.
//! While it is on, the worker's caller in a `VICTORY_PROFILE` stack is this module, not the worker.

use std::arch::x86_64::_rdtsc;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::System::Threading::GetCurrentThread;
use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;

/// Slots of one thread's table (a power of two). The title has a few hundred kinds of job; one that finds no slot
/// is counted as lost.
const SLOTS: usize = 2048;
const PROBES: usize = 16;
/// One call in this many is also timed in thread cycles.
const SAMPLE: u64 = 16;
/// Lines of the table printed.
const PRINTED: usize = 40;

/// A function the job only passes through: `task` is the pointer at `job + task_at`, the function at `task + at`,
/// and the closure it is given at `task + closure` rounded up to 16.
struct Trampoline {
    job: usize,
    at: usize,
    closure: usize,
}

/// The job column of a task's row; no job's function is at this offset.
const NODE: u64 = u64::MAX;

struct Facts {
    base: usize,
    task_at: usize,
    trampolines: Vec<Trampoline>,
    /// Where a node keeps its body's function.
    node_fn_at: usize,
    /// A closure's own thunk: the function it calls is at `shim_fn_at` of the closure.
    shim: usize,
    shim_fn_at: usize,
    /// The thunks of a plain function, one a signature: the closure's first word is the function.
    plain: Vec<usize>,
    /// `rdtsc` and the clock at the start, to turn ticks into milliseconds.
    began: (u64, Instant),
}

static FACTS: OnceLock<Facts> = OnceLock::new();

/// One kind of job on one thread. Only the owning thread stores the keys; the printer takes the counts.
#[derive(Default)]
struct Slot {
    job: AtomicU64,
    inner: AtomicU64,
    calls: AtomicU64,
    ticks: AtomicU64,
    again: AtomicU64,
    sampled_ticks: AtomicU64,
    sampled_cycles: AtomicU64,
}

struct Table {
    slots: [Slot; SLOTS],
    lost: AtomicU64,
}

static TABLES: Mutex<Vec<&'static Table>> = Mutex::new(Vec::new());

thread_local! {
    static OWN: Cell<Option<&'static Table>> = const { Cell::new(None) };
    /// Ticks of the calls measured inside the one this thread is in.
    static INSIDE: Cell<u64> = const { Cell::new(0) };
}

/// `VICTORY_JOB_TIMES=1`.
pub fn wanted() -> bool {
    crate::switch::on("VICTORY_JOB_TIMES")
}

/// Reads the facts for the image at `base` and returns the addresses the workers' call of a job and the executor's
/// call of a node's body are to go to, or the name of the first fact that is missing. Nothing is hooked by this.
pub fn prepare(base: usize) -> Result<(usize, usize), &'static str> {
    let number = |key: &'static str| victory_core::title::number(key).and_then(|n| usize::try_from(n).ok()).ok_or(key);
    let hex = |text: &str| usize::from_str_radix(text.strip_prefix("0x")?, 16).ok();
    // Every line must read: one left out is a trampoline whose jobs all come out as one nameless row.
    let trampolines = victory_core::title::list("jobs.trampolines")
        .iter()
        .map(|line| {
            let mut words = line.split(' ').map(hex);
            Some(Trampoline { job: words.next()??, at: words.next()??, closure: words.next()?? })
        })
        .collect::<Option<Vec<_>>>()
        .filter(|t| !t.is_empty())
        .ok_or("jobs.trampolines")?;
    let plain = victory_core::title::list("jobs.plain")
        .iter()
        .map(|at| hex(at))
        .collect::<Option<Vec<_>>>()
        .filter(|p| !p.is_empty())
        .ok_or("jobs.plain")?;
    let facts = Facts {
        base,
        task_at: number("jobs.task_at")?,
        trampolines,
        node_fn_at: number("jobs.node.fn_at")?,
        shim: number("jobs.shim.rva")?,
        shim_fn_at: number("jobs.shim.fn_at")?,
        plain,
        // SAFETY: reads the time stamp counter.
        began: (unsafe { _rdtsc() }, Instant::now()),
    };
    FACTS.set(facts).map_err(|_| "jobs (prepared twice)")?;
    Ok((run_job as *const () as usize, run_node as *const () as usize))
}

/// The function `callee` goes on to when it is one of the thunks, else `callee`, as an offset in the image.
///
/// # Safety
/// `callee` is about to be called with `closure`, so what a thunk reads there is readable.
unsafe fn resolve(facts: &Facts, callee: usize, closure: usize) -> u64 {
    let rva = callee.wrapping_sub(facts.base);
    let at = if rva == facts.shim {
        facts.shim_fn_at
    } else if facts.plain.contains(&rva) {
        0
    } else {
        return rva as u64;
    };
    // SAFETY: the thunk reads this word of the closure it is given.
    let under = unsafe { ((closure + at) as *const usize).read_unaligned() };
    under.wrapping_sub(facts.base) as u64
}

/// The two addresses a job is known by, as offsets in the image.
///
/// # Safety
/// `job` is a job the title's worker is about to run, so its function and, for a trampoline, its task are readable.
unsafe fn name(facts: &Facts, job: *const u8) -> (usize, u64, u64) {
    // SAFETY: by the contract; the worker itself calls through this word.
    let run = unsafe { job.cast::<usize>().read_unaligned() };
    let rva = run.wrapping_sub(facts.base);
    let mut inner = 0;
    if let Some(t) = facts.trampolines.iter().find(|t| t.job == rva) {
        // SAFETY: the trampoline about to run reads the same words.
        let task = unsafe { job.add(facts.task_at).cast::<usize>().read_unaligned() };
        if task != 0 {
            // SAFETY: as above.
            let callee = unsafe { ((task + t.at) as *const usize).read_unaligned() };
            // SAFETY: the trampoline calls it with this closure.
            inner = unsafe { resolve(facts, callee, (task + t.closure + 15) & !15) };
        }
    }
    (run, rva as u64, inner)
}

fn table() -> &'static Table {
    OWN.get().unwrap_or_else(|| {
        let table: &'static Table = Box::leak(Box::new(Table { slots: std::array::from_fn(|_| Slot::default()), lost: AtomicU64::new(0) }));
        TABLES.lock().unwrap_or_else(|e| e.into_inner()).push(table);
        OWN.set(Some(table));
        table
    })
}

impl Table {
    /// The slot of `(job, inner)`; taken on the first call of its kind. Only the owning thread calls this.
    fn slot(&self, job: u64, inner: u64) -> Option<&Slot> {
        let mut i = ((job ^ inner.rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize;
        for _ in 0..PROBES {
            let slot = &self.slots[i % SLOTS];
            let held = slot.job.load(Relaxed);
            if held == 0 {
                slot.inner.store(inner, Relaxed);
                slot.job.store(job, std::sync::atomic::Ordering::Release);
                return Some(slot);
            }
            if held == job && slot.inner.load(Relaxed) == inner {
                return Some(slot);
            }
            i = i.wrapping_add(1);
        }
        None
    }
}

fn cycles() -> u64 {
    let mut n = 0;
    // SAFETY: the pseudo handle of this thread and a u64 to write.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) };
    n
}

/// Times `call` in the row `(job, inner)` of this thread, less what was measured inside it, and returns its answer;
/// an answer of 0 is counted in the row when `requeued` says the caller puts it back.
fn timed(job: u64, inner: u64, requeued: bool, call: impl FnOnce() -> u8) -> u8 {
    let table = table();
    let Some(slot) = table.slot(job, inner) else {
        table.lost.fetch_add(1, Relaxed);
        return call();
    };
    let sample = (slot.calls.fetch_add(1, Relaxed) % SAMPLE == 0).then(cycles);
    let outer = INSIDE.replace(0);
    // SAFETY: reads the time stamp counter.
    let began = unsafe { _rdtsc() };
    let done = call();
    // SAFETY: as above.
    let ticks = unsafe { _rdtsc() }.wrapping_sub(began);
    let inside = INSIDE.replace(outer.wrapping_add(ticks));
    crate::flight::job(job, inner, began, ticks);
    slot.ticks.fetch_add(ticks.saturating_sub(inside), Relaxed);
    if let Some(before) = sample {
        slot.sampled_cycles.fetch_add(cycles().wrapping_sub(before), Relaxed);
        slot.sampled_ticks.fetch_add(ticks, Relaxed);
    }
    if requeued && done == 0 {
        slot.again.fetch_add(1, Relaxed);
    }
    done
}

/// Stands in the title's worker for `job->run(job)`; runs on the title's job threads. A C++ exception of the job
/// passes through it (nothing here needs dropping).
unsafe extern "system-unwind" fn run_job(job: *const u8) -> u8 {
    type Run = unsafe extern "system-unwind" fn(*const u8) -> u8;
    // SAFETY: set before the call was pointed here; `job` is the worker's.
    let (run, rva, inner) = unsafe { name(FACTS.get().unwrap_unchecked(), job) };
    // SAFETY: the word the worker would have called.
    let run: Run = unsafe { std::mem::transmute::<usize, Run>(run) };
    // SAFETY: with the argument it would have passed. The job may be freed or queued again by the time this
    // returns: it is not read after.
    timed(rva, inner, true, || unsafe { run(job) })
}

/// Stands in the title's task executor for `node->body(closure, node)`; runs on whichever thread the executor does.
unsafe extern "system-unwind" fn run_node(closure: *const u8, node: *const u8) -> u8 {
    type Body = unsafe extern "system-unwind" fn(*const u8, *const u8) -> u8;
    // SAFETY: set before the call was pointed here.
    let facts = unsafe { FACTS.get().unwrap_unchecked() };
    // SAFETY: the executor calls through this word of its node.
    let body = unsafe { node.add(facts.node_fn_at).cast::<usize>().read_unaligned() };
    // SAFETY: the body is about to be called with this closure.
    let inner = unsafe { resolve(facts, body, closure as usize) };
    // SAFETY: the word the executor would have called.
    let body: Body = unsafe { std::mem::transmute::<usize, Body>(body) };
    // SAFETY: with the arguments it would have passed.
    timed(NODE, inner, false, || unsafe { body(closure, node) })
}

/// Calls, ticks, re-queues, sampled ticks and sampled cycles of one kind of job.
type Sum = [u64; 5];

/// The table of the window just ended, per frame, with the frame-rate line. Says nothing with the switch off.
pub(crate) fn line(frames: f64) {
    let Some(facts) = FACTS.get() else { return };
    let mut all: HashMap<(u64, u64), Sum> = HashMap::new();
    let mut lost = 0;
    for table in TABLES.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        lost += table.lost.swap(0, Relaxed);
        for slot in &table.slots {
            let job = slot.job.load(std::sync::atomic::Ordering::Acquire);
            if job == 0 {
                continue;
            }
            // `calls` also picks the sampled call, so taking it moves the sampling on; nothing depends on which.
            let counts = [&slot.calls, &slot.ticks, &slot.again, &slot.sampled_ticks, &slot.sampled_cycles].map(|c| c.swap(0, Relaxed));
            let sum = all.entry((job, slot.inner.load(Relaxed))).or_default();
            for (to, n) in sum.iter_mut().zip(counts) {
                *to += n;
            }
        }
    }
    // SAFETY: reads the time stamp counter.
    let ticks_per_ms = (unsafe { _rdtsc() }.wrapping_sub(facts.began.0)) as f64 / (facts.began.1.elapsed().as_secs_f64() * 1e3);
    let mut rows: Vec<((u64, u64), Sum)> = all.into_iter().filter(|(_, s)| s[0] > 0).collect();
    rows.sort_unstable_by_key(|(_, s)| std::cmp::Reverse(s[1]));
    let frames = frames.max(1.0);
    let ms = |ticks: u64| ticks as f64 / ticks_per_ms / frames;
    let total: Sum = rows.iter().fold([0; 5], |mut t, (_, s)| {
        t.iter_mut().zip(s).for_each(|(to, n)| *to += n);
        t
    });
    let tasks: u64 = rows.iter().filter(|((job, _), _)| *job == NODE).map(|(_, s)| s[0]).sum();
    tracing::info!(
        "title jobs (VICTORY_JOB_TIMES=1), per frame: {:.0} calls of jobs and {:.0} of task bodies, {} kinds, {:.2} ms inside them, {:.1} re-queued, {} calls with no slot",
        (total[0] - tasks) as f64 / frames,
        tasks as f64 / frames,
        rows.len(),
        ms(total[1]),
        total[2] as f64 / frames,
        lost,
    );
    for ((job, inner), [calls, ticks, again, sampled_ticks, sampled_cycles]) in rows.into_iter().take(PRINTED) {
        // The share of the time the thread had a processor, from the sampled calls; none sampled: not said.
        let on_cpu = if sampled_ticks > 0 { format!("{:.0} %", 100.0 * sampled_cycles as f64 / sampled_ticks as f64) } else { "?".into() };
        let kind = if job == NODE { "task".into() } else { format!("job {job:#x} ->") };
        tracing::info!(
            "title {kind} {inner:#x}: {:.1} calls, {:.1} us each, {:.3} ms of its own, {on_cpu} of the whole call on a processor, {:.1} re-queued",
            calls as f64 / frames,
            ticks as f64 / ticks_per_ms * 1e3 / calls as f64,
            ms(ticks),
            again as f64 / frames,
        );
    }
}
