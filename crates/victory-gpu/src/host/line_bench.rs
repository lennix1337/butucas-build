//! What the submitting thread and the kept threads pay to prepare a submission's refreshes, on the
//! real `Batch` and `Shadow::update` over write-watched memory, with the shape of a street frame
//! (diagnostics lines of 19/12: 9.6 submissions a frame, 360 copies each in front of the steps,
//! five of six told to copy nothing by the memo, 20 MB a frame copied). Nothing of the title, no
//! card: the copies are unbacked, so what goes to the card is not here.
//!
//! The time told is processor cycles of the whole process (the helpers' park and unpark, and the
//! kernel's work for them, are charged to their threads) less those of the threads that play the
//! rest of the game, and the wall time of the thread that plays the line.
//!
//! `cargo test --locked --profile quick -p victory-gpu --lib -- --ignored --nocapture
//! --test-threads=1 line_bench` with the player's switches in the environment (`scripts/lab/linebench.py`).
//! `LINEBENCH_SUBS` (600), `LINEBENCH_SPANS` (360), `LINEBENCH_HOT` (60: spans of a submission the
//! title wrote), `LINEBENCH_PAGES` (8: 4 KiB pages written in each), `LINEBENCH_GAP_US` (2000: the
//! line's pause between submissions), `LINEBENCH_LOAD` (0: threads busy with other work).

use super::{Batch, lean};
use crate::shadow::Shadow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
use windows_sys::Win32::System::WindowsProgramming::{QueryProcessCycleTime, QueryThreadCycleTime};

const MEM_WRITE_WATCH: u32 = 0x20_0000;
/// Copies and the bytes of each.
const COPIES: usize = 3072;
const COPY: usize = 64 << 10;

fn number(name: &str, or: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(or)
}

fn process_cycles() -> u64 {
    let mut n = 0;
    // SAFETY: this process's pseudo handle and a live u64.
    unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut n) };
    n
}

fn thread_cycles() -> u64 {
    let mut n = 0;
    // SAFETY: this thread's pseudo handle and a live u64.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) };
    n
}

/// Cycles of the counter `QueryThreadCycleTime` gives, a microsecond.
fn cycles_a_us() -> f64 {
    let (began, at) = (Instant::now(), thread_cycles());
    while began.elapsed() < Duration::from_millis(200) {
        std::hint::spin_loop();
    }
    (thread_cycles() - at) as f64 / began.elapsed().as_secs_f64() / 1e6
}

fn memory(len: usize, watched: bool) -> usize {
    let kind = MEM_RESERVE | MEM_COMMIT | if watched { MEM_WRITE_WATCH } else { 0 };
    // SAFETY: a new region, checked before it is written over its whole length.
    let at = unsafe { VirtualAlloc(std::ptr::null(), len, kind, PAGE_READWRITE) } as usize;
    assert_ne!(at, 0);
    // SAFETY: as above.
    unsafe { std::ptr::write_bytes(at as *mut u8, 1, len) };
    at
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

/// The threads of the rest of the game: each walks 8 MiB of its own until told to stop, and says
/// how many cycles it used.
struct Load {
    stop: Arc<AtomicBool>,
    threads: Vec<(
        std::thread::JoinHandle<()>,
        Arc<std::sync::atomic::AtomicU64>,
    )>,
}

impl Load {
    fn start(n: usize) -> Load {
        let stop = Arc::new(AtomicBool::new(false));
        let threads = (0..n)
            .map(|_| {
                let stop = stop.clone();
                let used = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let told = used.clone();
                let thread = std::thread::spawn(move || {
                    let mut room = vec![1u64; (8 << 20) / 8];
                    let mut at = 0;
                    while !stop.load(Relaxed) {
                        for _ in 0..2000 {
                            at = (at + 4099) % room.len();
                            room[at] = room[at].wrapping_mul(3).wrapping_add(1);
                        }
                        told.store(thread_cycles(), Relaxed);
                    }
                    std::hint::black_box(&room);
                });
                (thread, used)
            })
            .collect();
        Load { stop, threads }
    }

    fn used(&self) -> u64 {
        self.threads.iter().map(|t| t.1.load(Relaxed)).sum()
    }

    fn end(self) {
        self.stop.store(true, Relaxed);
        self.threads.into_iter().for_each(|t| t.0.join().unwrap());
    }
}

#[test]
#[ignore = "a bench: run it by name"]
fn line_cost_of_a_frames_refreshes() {
    let subs = number("LINEBENCH_SUBS", 600);
    let spans = number("LINEBENCH_SPANS", 360);
    let hot = number("LINEBENCH_HOT", 60).min(spans);
    let pages = number("LINEBENCH_PAGES", 8);
    let gap = Duration::from_micros(number("LINEBENCH_GAP_US", 2000) as u64);
    let title = memory(COPIES * COPY, true);
    let side = memory(COPIES * COPY, false);
    let copies: Vec<Arc<Shadow>> = (0..COPIES)
        .map(|i| {
            Shadow::unbacked(
                (title + i * COPY) as u64,
                (side + i * COPY) as *mut u8,
                COPY as u64,
                false,
            )
        })
        .collect();
    let _one = crate::watch::ask_once_test_lock();
    // The line's own cycles: the asking, naming the refreshes, the flush.
    let parts: [std::cell::Cell<u64>; 3] = Default::default();
    let prepare = |named: &[(usize, usize, usize)]| {
        let asked: Vec<(usize, usize)> = named.iter().map(|&(_, a, n)| (a, a + n)).collect();
        let at = thread_cycles();
        crate::watch::ask_once(&asked);
        let asking = thread_cycles();
        let mut batch = Batch::reused();
        for &(i, at, n) in named {
            batch.add(&copies[i], at, n);
        }
        let adding = thread_cycles();
        batch.flush(lean::Cause::End);
        let flushing = thread_cycles();
        crate::watch::ask_once_end();
        batch.give_back();
        for (cell, took) in parts
            .iter()
            .zip([asking - at, adding - asking, flushing - adding])
        {
            cell.set(cell.get() + took);
        }
    };
    // Every copy taken whole once.
    let all: Vec<(usize, usize, usize)> =
        (0..COPIES).map(|i| (i, title + i * COPY, COPY)).collect();
    prepare(&all);
    prepare(&all);
    let rate = cycles_a_us();
    let load = Load::start(number("LINEBENCH_LOAD", 0));
    std::thread::sleep(Duration::from_millis(200));
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let (mut process, mut own, mut walls) = (0u64, 0u64, Vec::with_capacity(subs));
    for sub in 0..subs + 20 {
        // The submission's copies: those the title writes first (a ring that moves), then the rest.
        let first_hot = random.below(COPIES / 8);
        let named: Vec<(usize, usize, usize)> = (0..spans)
            .map(|k| {
                let i = if k < hot {
                    (first_hot + k) % (COPIES / 8)
                } else {
                    COPIES / 8 + random.below(COPIES - COPIES / 8)
                };
                (i, title + i * COPY, COPY)
            })
            .collect();
        // The title's writes of this submission.
        for &(i, at, _) in &named[..hot] {
            for p in 0..pages {
                let page = (i * 7 + p * 3 + sub) % (COPY / 4096);
                // SAFETY: a page of a copy's title memory, which lives as long as the process.
                unsafe { ((at + page * 4096) as *mut u8).write_volatile(sub as u8) };
            }
        }
        if sub == 20 {
            parts.iter().for_each(|cell| cell.set(0));
        }
        std::thread::sleep(gap);
        let before = (process_cycles(), load.used(), thread_cycles());
        let began = Instant::now();
        prepare(&named);
        let wall = began.elapsed();
        // (The helpers go back to sleep before the count is read.)
        std::thread::sleep(Duration::from_micros(300));
        let after = (process_cycles(), load.used(), thread_cycles());
        if sub >= 20 {
            process += (after.0 - before.0).saturating_sub(after.1 - before.1);
            own += after.2 - before.2;
            walls.push(wall.as_secs_f64() * 1e6);
        }
    }
    load.end();
    let parts = parts
        .each_ref()
        .map(|cell| cell.get() as f64 / rate / subs as f64);
    // What the copies hold is what the title's memory holds, where it was refreshed.
    prepare(&all);
    for i in (0..COPIES).step_by(61) {
        // SAFETY: a copy's bytes on both sides; nothing writes them now.
        let (a, b) = unsafe {
            (
                std::slice::from_raw_parts((title + i * COPY) as *const u8, COPY),
                std::slice::from_raw_parts((side + i * COPY) as *const u8, COPY),
            )
        };
        assert!(a == b, "copy {i} differs");
    }
    walls.sort_by(f64::total_cmp);
    let mean = walls.iter().sum::<f64>() / walls.len() as f64;
    let us = |cycles: u64| cycles as f64 / rate / subs as f64;
    println!(
        "linebench: a submission of {spans} spans ({hot} written, {pages} pages each): all threads {:.0} us of processor, the line's \
         thread {:.0} us (asking {:.0}, naming {:.0}, flush {:.0}); the line's wall p50 {:.0} p95 {:.0} mean {mean:.0} us",
        us(process),
        us(own),
        parts[0],
        parts[1],
        parts[2],
        walls[walls.len() / 2],
        walls[walls.len() * 95 / 100],
    );
}

/// What one fork-join of the kept threads costs beyond its work: `POOLBENCH_ITEMS` (400) numbers, each
/// busy `POOLBENCH_NS` (300) but every sixteenth `POOLBENCH_LONG_NS` (8000), `POOLBENCH_CALLS` (2000)
/// calls `POOLBENCH_GAP_US` (1000) apart. The work is time on the clock, so more threads do not make it
/// dearer: what the process uses above the work is the queue, the wakes and the sleeps.
/// `POOLBENCH_SOLO=1` does it all on the caller, for the work's own figure.
#[test]
#[ignore = "a bench: run it by name"]
fn pool_cost_of_a_fork_join() {
    let items = number("POOLBENCH_ITEMS", 400);
    let short = number("POOLBENCH_NS", 300);
    let long = number("POOLBENCH_LONG_NS", 8000);
    let calls = number("POOLBENCH_CALLS", 2000);
    let gap = Duration::from_micros(number("POOLBENCH_GAP_US", 1000) as u64);
    if number("POOLBENCH_SOLO", 0) == 1 {
        crate::shadow::solo_thread();
    }
    let rate = cycles_a_us();
    let load = Load::start(number("LINEBENCH_LOAD", 0));
    std::thread::sleep(Duration::from_millis(200));
    let (mut process, mut own, mut walls) = (0u64, 0u64, Vec::with_capacity(calls));
    for call in 0..calls + 20 {
        std::thread::sleep(gap);
        let before = (process_cycles(), load.used(), thread_cycles());
        let began = Instant::now();
        crate::shadow::wide_each(items, move |i| {
            let busy = Duration::from_nanos(if i % 16 == 0 { long } else { short } as u64);
            let began = Instant::now();
            while began.elapsed() < busy {
                std::hint::spin_loop();
            }
        });
        let wall = began.elapsed();
        // (The helpers go back to sleep before the count is read.)
        std::thread::sleep(Duration::from_micros(300));
        let after = (process_cycles(), load.used(), thread_cycles());
        if call >= 20 {
            process += (after.0 - before.0).saturating_sub(after.1 - before.1);
            own += after.2 - before.2;
            walls.push(wall.as_secs_f64() * 1e6);
        }
    }
    load.end();
    walls.sort_by(f64::total_cmp);
    let us = |cycles: u64| cycles as f64 / rate / calls as f64;
    let work = (items.div_ceil(16) * long + (items - items.div_ceil(16)) * short) as f64 / 1e3;
    println!(
        "poolbench: {items} numbers, {work:.0} us of work: all threads {:.0} us of processor, the caller {:.0} us; wall p50 {:.0} p95 {:.0} us",
        us(process),
        us(own),
        walls[walls.len() / 2],
        walls[walls.len() * 95 / 100],
    );
}
