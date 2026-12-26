//! What the pass over the buffer views costs a frame, on the real
//! `heap_buffer_pass` and a real heap: `PASSBENCH_VIEWS` (70,000) placed
//! buffer views over `PASSBENCH_COPIES` (3,600) registered buffers of title memory, and
//! `PASSBENCH_CHANGES` (1,500) of them written again before each pass, as the
//! game's lines of growth show (5,000 to 6,500 slots looked at a pass, 65,000
//! to 93,000 views, 3,600 copies; diagnostics logs of 19/12). Nothing of the
//! title, no list, nothing sent.
//!
//! The time told is the cycles of this thread (the aside thread's part) and of
//! the views pool's threads. The caches are warmer than in the game, where
//! every other thread runs beside: read the figures as a floor.

use super::*;
use crate::object::{IUNKNOWN, S_OK};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
}

const TITLE_SLOTS: u32 = 1_245_184;

thread_local! {
    /// The pass's [`heap_verdicts`], for what this thread runs.
    pub(in crate::draw) static VERDICTS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
const BUFFER_BYTES: u64 = 0x4000;

fn number(key: &str, or: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x.wrapping_mul(0x94D0_49BB_1331_11EB) >> 8
}

/// Handles of this process's threads whose name begins with `part`, kept
/// open: a snapshot of the threads costs milliseconds, a look at a handle not.
fn threads(part: &str) -> Vec<*mut std::ffi::c_void> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading as th;
    let mut found = Vec::new();
    // SAFETY: a snapshot of our own walked with a sized entry; handles opened here.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let process = th::GetCurrentProcessId();
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..std::mem::zeroed() };
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == process {
                let thread = th::OpenThread(th::THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut name = std::ptr::null_mut();
                    let mut keep = false;
                    if th::GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                        let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                        keep = String::from_utf16_lossy(std::slice::from_raw_parts(name, len)).starts_with(part);
                        windows_sys::Win32::Foundation::LocalFree(name.cast());
                    }
                    if keep {
                        found.push(thread.cast());
                    } else {
                        windows_sys::Win32::Foundation::CloseHandle(thread);
                    }
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        windows_sys::Win32::Foundation::CloseHandle(snapshot);
    }
    found
}

/// The cycles of `of` so far, added up.
fn cycles(of: &[*mut std::ffi::c_void]) -> u64 {
    of.iter()
        .map(|&t| {
            let mut n = 0;
            // SAFETY: a thread handle kept open, or this thread's own.
            unsafe { QueryThreadCycleTime(t, &mut n) };
            n
        })
        .sum()
}

/// This thread's own handle (a pseudo handle, good on this thread alone).
fn own() -> *mut std::ffi::c_void {
    // SAFETY: no arguments.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThread().cast() }
}

fn cycles_per_ms() -> f64 {
    // SAFETY: the time stamp counter.
    let (began, from) = (std::time::Instant::now(), unsafe { std::arch::x86_64::_rdtsc() });
    std::thread::sleep(std::time::Duration::from_millis(100));
    // SAFETY: as above.
    (unsafe { std::arch::x86_64::_rdtsc() } - from) as f64 / (began.elapsed().as_secs_f64() * 1000.0)
}

/// Title memory with a write watch and a view heap of `slots` slots with `views` placed buffer views of it, one of
/// every three slots, as the title's bindless ones lie.
struct Title {
    memory: *mut u8,
    heap: &'static crate::descriptor::Heap,
    copies: u64,
}

impl Title {
    fn new(slots: u32, views: u64, copies: u64) -> Title {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let _host = crate::host::host().expect("a hardware host GPU is required");
        crate::descriptor::host::probe_view_limit();
        let bytes = (copies * BUFFER_BYTES) as usize;
        // Low in the address space, as the title's memory is: a record then names a placed view whole, not an entry.
        // SAFETY: a private mapping with a write watch, kept until the process ends.
        let memory: *mut u8 = (0x20u64..0x40)
            .map(|gib| unsafe { VirtualAlloc((gib << 32) as *const _, bytes, MEM_COMMIT | MEM_RESERVE | 0x20_0000, PAGE_READWRITE) })
            .find(|at| !at.is_null())
            .unwrap_or(std::ptr::null_mut())
            .cast();
        assert!(!memory.is_null(), "title memory with a write watch");
        // Each of the title's buffers is known to the layer, as its `CreatePlacedResource` calls make it: a view then
        // finds its buffer's copy. Without this the views fall into a few windows of loose memory, and the pass has
        // one range a window to publish instead of one a buffer.
        for n in 0..copies {
            let at = memory as u64 + n * BUFFER_BYTES;
            crate::shadow::register(at as usize, at, BUFFER_BYTES);
        }
        #[repr(C)]
        struct Extended {
            desc: [u32; 4],
            placement: [u64; 2],
        }
        let desc = Extended { desc: [0, slots, 1, 0], placement: [0, 0] };
        let mut made = std::ptr::null();
        assert_eq!(crate::descriptor::create_heap(std::ptr::null(), std::ptr::from_ref(&desc.desc).cast(), &IUNKNOWN, &mut made), S_OK);
        let title = Title { memory, heap: crate::descriptor::heap(made), copies };
        for k in 0..views {
            title.write(k, 0);
        }
        title
    }

    fn slot(k: u64) -> u32 {
        (64 + k * 3 + mix(k) % 3) as u32
    }

    /// View `k`'s record written through the layer, as the title's `CreateShaderResourceView` call writes it.
    fn write(&self, k: u64, turn: u64) {
        let n = mix(k ^ 0x55) % self.copies;
        let at = self.memory as u64 + n * BUFFER_BYTES + (mix(k ^ turn << 32) % 32) * 256;
        let resource = [1, 0, 0, 0, 0x1000, 0, 1, 0x10001, 0, 1, 0, 1, 0, 0];
        let view = [0, 1, 0x1688, 0, 0, 0, 64, 16, 0, 0, at as u32, (at >> 32) as u32, 0, 0, 0, 0];
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &view, self.heap.handle(Self::slot(k)).expect("a slot"));
    }

    /// View `from`'s record copied over view `to`'s as bytes, which no call of ours sees.
    fn copy_bytes(&self, to: u64, from: u64) {
        let (to, from) = (self.heap.handle(Self::slot(to)).expect("a slot"), self.heap.handle(Self::slot(from)).expect("a slot"));
        // SAFETY: two 32-byte records of the title's heap.
        unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, 32) };
    }
}

/// The refreshes of a pass as a set.
fn published(batch: &crate::host::aside::RefreshBatch) -> std::collections::BTreeSet<(usize, u64, u64)> {
    batch.as_slice().iter().map(|(shadow, from, to)| (std::sync::Arc::as_ptr(shadow) as usize, *from, *to)).collect()
}

#[test]
fn a_verdict_round_publishes_what_a_round_of_full_looks_does() {
    let title = Title::new(1 << 16, 3_000, 64);
    let host = title.heap.host().expect("a host view heap");
    let mut frame = 1;
    // A round of passes with or without the verdicts; the last one's refreshes.
    let mut round = |on: bool| {
        VERDICTS.set(Some(on));
        let mut last = Default::default();
        for _ in 0..HEAP_ROUND {
            last = published(&heap_buffer_pass(title.heap, host, frame));
            frame += 1;
        }
        last
    };
    round(false);
    for turn in 1..4u64 {
        // Settled with verdicts, then records written through the layer and copied as bytes.
        round(true);
        for k in 0..100 {
            title.write(mix(turn * 1000 + k) % 3_000, turn);
            title.copy_bytes(mix(turn * 2000 + k) % 3_000, mix(turn * 3000 + k) % 3_000);
        }
        let by_verdicts = round(true);
        let by_looks = round(false);
        // A range a buffer: with a range or two the comparison says nothing about the slots.
        assert!(by_looks.len() as u64 > title.copies / 2, "{} ranges of {} buffers", by_looks.len(), title.copies);
        assert_eq!(by_verdicts, by_looks, "turn {turn}");
    }
    VERDICTS.set(None);
}

#[test]
#[ignore = "a measurement, a process of its own with the player's switches in the environment"]
fn pass_cost_of_a_frames_buffer_views() {
    let views = number("PASSBENCH_VIEWS", 70_000);
    let copies = number("PASSBENCH_COPIES", 3_600);
    let changes = number("PASSBENCH_CHANGES", 1_500);
    let frames = number("PASSBENCH_FRAMES", 48);
    let title = Title::new(TITLE_SLOTS, views, copies);
    let heap = title.heap;
    let host = heap.host().expect("a host view heap");
    let write = |k: u64, turn: u64| title.write(k, turn);
    let began = std::time::Instant::now();
    let first = heap_buffer_pass(heap, host, 1);
    println!("first pass: {} refreshes, {:.1} ms", first.as_slice().len(), began.elapsed().as_secs_f64() * 1000.0);
    let per_ms = cycles_per_ms();
    // Warm up one round, then measure.
    for frame in 2..2 + HEAP_ROUND {
        std::hint::black_box(heap_buffer_pass(heap, host, frame));
    }
    let pool = threads("victory-views");
    let rounds = number("PASSBENCH_ROUNDS", 7) as usize;
    // [full looks, verdicts]: (wall, this thread, pool) ms a pass, a round each.
    let mut got: [Vec<[f64; 3]>; 2] = [Vec::new(), Vec::new()];
    let mut frame = 2 + HEAP_ROUND;
    // `PASSBENCH_ONLY=0` or `1`: one arm alone, for a sampler.
    let only = std::env::var("PASSBENCH_ONLY").ok().and_then(|v| v.parse::<usize>().ok());
    for round in 0..2 * rounds {
        let arm = only.unwrap_or(round % 2);
        VERDICTS.set(Some(arm == 1));
        // A round of passes to settle (the flip forgets every verdict).
        for _ in 0..2 * HEAP_ROUND {
            std::hint::black_box(heap_buffer_pass(heap, host, frame));
            frame += 1;
        }
        let (mut wall, mut here, mut there) = (0.0, 0u64, 0u64);
        for _ in 0..frames {
            for k in 0..changes {
                write(mix(frame * 7919 + k) % views, frame);
            }
            // (The pool threads of the pass before go back to sleep while the records are written.)
            let (mine, theirs) = (cycles(&[own()]), cycles(&pool));
            let began = std::time::Instant::now();
            std::hint::black_box(heap_buffer_pass(heap, host, frame));
            wall += began.elapsed().as_secs_f64() * 1000.0;
            here += cycles(&[own()]) - mine;
            std::thread::sleep(std::time::Duration::from_micros(200));
            there += cycles(&pool) - theirs;
            frame += 1;
        }
        let n = frames as f64;
        got[arm].push([wall / n, here as f64 / per_ms / n, there as f64 / per_ms / n]);
    }
    println!("{views} views, {copies} buffers, {changes} written a pass; {rounds} rounds an arm of {frames} passes, medians [spread]");
    for (arm, name) in [(0, "full looks"), (1, "verdicts")].into_iter().filter(|&(arm, _)| !got[arm].is_empty()) {
        let part = |i: usize| {
            let mut v: Vec<f64> = got[arm].iter().map(|r| r[i]).collect();
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[0], v[v.len() - 1])
        };
        let mut sum: Vec<f64> = got[arm].iter().map(|r| r[1] + r[2]).collect();
        sum.sort_by(f64::total_cmp);
        println!(
            "{name:11}: wall {:.3}, this thread {:.3}, views pool {:.3}, thread ms a pass {:.3} [{:.3} to {:.3}]",
            part(0).0, part(1).0, part(2).0, sum[sum.len() / 2], sum[0], sum[sum.len() - 1]
        );
    }
    VERDICTS.set(None);
}
