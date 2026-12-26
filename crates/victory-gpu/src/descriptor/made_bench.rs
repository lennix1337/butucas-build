//! What the title's threads pay for the views they make in a frame, on the real `create_placed_srv`,
//! `create_placed_uav` and `create_cbv`: 11,700 placed views and 5,400 constant buffer views, made by
//! five threads at once (`docs/findings.md`, nc2), with the long session's 18,000 shapes in the
//! registry and `VIEWBENCH_SHAPES` (600) of them asked for in the frame. No slot lies in a shader
//! visible heap, as a title's own table entries do not.
//!
//! The time told is the threads' own cycles (`QueryThreadCycleTime`).
//!
//! The title does other work between two views (one each 9 us a thread in a frame), so each call here
//! is followed by a chain of `VIEWBENCH_GAP` multiplications (560, about 0.45 us), and the same chain
//! alone is timed beside it and taken off. With the calls back to back (`VIEWBENCH_GAP=0`) the threads
//! collide on every shared line far more often than in a title, and the old cost came out 2.5 times
//! the one here.
//!
//! Run it with the player's switches in the environment:
//! `VICTORY_VIEW_HASH_INDEX=1 VICTORY_VIEW_SHAPE_COMPACT=1 VICTORY_LOCK_SHARDS=1 <test exe>
//! descriptor::made_bench::view_cost_of_a_frames_views --exact --ignored --nocapture`.

use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const THREADS: usize = 5;
const PLACED: usize = 11_700;
const CONSTANT: usize = 5_400;
const KNOWN: u32 = 18_000;
/// Placed views of a hundred that are unordered access views.
const UNORDERED: u64 = 8;

/// The work between two views: `steps` multiplications, each waiting for the one before, fenced so
/// that the view beside them does not run under them.
fn gap(steps: u64) {
    // SAFETY: a fence, on every x86-64.
    unsafe { core::arch::x86_64::_mm_lfence() };
    let mut x = 1u64;
    for _ in 0..steps {
        x = std::hint::black_box(x.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    }
    std::hint::black_box(x);
    // SAFETY: as above.
    unsafe { core::arch::x86_64::_mm_lfence() };
}

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// The descriptions of shape `n`: a buffer of its own length, so that each is a shape of its own.
fn descriptions(n: u32, address: u64) -> ([u32; 14], [u32; 16]) {
    let wide = mix(u64::from(n));
    let mut resource = [0u32; 14];
    resource[0] = 1;
    resource[2] = 0x1000;
    resource[4] = 256 * (n + 1);
    resource[6] = 1;
    resource[7] = 1 | (wide as u32 & 0xff) << 16;
    resource[9] = 1;
    resource[11] = 1;
    let mut desc = [0u32; 16];
    desc[0] = if wide >> 8 & 1 == 0 { 0 } else { 39 + (wide >> 9 & 15) as u32 };
    desc[1] = 1;
    desc[2] = 0x1688;
    desc[6] = 64 * (n + 1);
    desc[7] = [4, 16, 32, 48][(wide >> 16 & 3) as usize];
    desc[10] = address as u32;
    desc[11] = (address >> 32) as u32;
    (resource, desc)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
}

fn cycles() -> u64 {
    let mut n = 0;
    // SAFETY: the calling thread's pseudo handle and a local out value.
    unsafe { QueryThreadCycleTime(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut n) };
    n
}

#[test]
#[ignore = "a bench: prints what a frame's view creation costs the title's threads"]
fn view_cost_of_a_frames_views() {
    let number = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(or);
    let frames = number("VIEWBENCH_FRAMES", 60) as usize;
    let used = number("VIEWBENCH_SHAPES", 600).clamp(1, u64::from(KNOWN)) as u32;
    let steps = number("VIEWBENCH_GAP", 560);
    // The registry of a long session: every shape was seen once.
    let mut slot = [0u8; 64];
    let handle = slot.as_mut_ptr() as u64;
    for n in 0..KNOWN {
        let (resource, desc) = descriptions(n, 0x4000_0000);
        super::create_placed_srv(std::ptr::null_mut(), &resource, &desc, handle);
    }
    // Which shapes a frame asks for: `used` of them, spread over the registry, the first ones asked most.
    let pick = |draw: u64| -> u32 {
        let spread = mix(draw);
        let a = (spread % u64::from(used)) as u32;
        let b = ((spread >> 32) % u64::from(used)) as u32;
        (a.min(b) * (KNOWN / used)) % KNOWN
    };
    let ready = Barrier::new(THREADS);
    let spent: Vec<AtomicU64> = (0..frames).map(|_| AtomicU64::new(0)).collect();
    let spent_constant: Vec<AtomicU64> = (0..frames).map(|_| AtomicU64::new(0)).collect();
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            let (ready, spent, spent_constant, pick) = (&ready, &spent, &spent_constant, &pick);
            scope.spawn(move || {
                let mut slots = vec![[0u64; 4]; PLACED / THREADS + CONSTANT / THREADS];
                let base = slots.as_mut_ptr() as u64;
                // The frame's descriptions are the title's: made before, only read while timed.
                let placed: Vec<(bool, [u32; 14], [u32; 16])> = (0..PLACED / THREADS)
                    .map(|i| {
                        let draw = mix((thread as u64) << 32 | i as u64);
                        let shape = pick(draw);
                        let (resource, desc) = descriptions(shape, 0x4000_0000 + (draw >> 40 << 8));
                        (draw % 100 < UNORDERED, resource, desc)
                    })
                    .collect();
                let constants: Vec<[u32; 4]> = (0..CONSTANT / THREADS)
                    .map(|i| {
                        let at = 0x5000_0000u64 + 256 * mix((thread as u64) << 40 | i as u64) % (1 << 24);
                        [at as u32, (at >> 32) as u32, 256 * (1 + (i as u32 % 4)), 0]
                    })
                    .collect();
                for frame in 0..frames {
                    ready.wait();
                    let start = cycles();
                    for (i, (unordered, resource, desc)) in placed.iter().enumerate() {
                        let handle = base + 32 * i as u64;
                        if *unordered {
                            super::create_placed_uav(std::ptr::null_mut(), resource, desc, handle);
                        } else {
                            super::create_placed_srv(std::ptr::null_mut(), resource, desc, handle);
                        }
                        gap(steps);
                    }
                    let middle = cycles();
                    for (i, desc) in constants.iter().enumerate() {
                        super::create_cbv(std::ptr::null_mut(), desc, base + 32 * (PLACED / THREADS + i) as u64);
                        gap(steps);
                    }
                    let end = cycles();
                    // The same chains with no view between them.
                    for _ in 0..placed.len() {
                        gap(steps);
                    }
                    let between = cycles();
                    for _ in 0..constants.len() {
                        gap(steps);
                    }
                    let last = cycles();
                    spent[frame].fetch_add((middle - start).saturating_sub(between - end), Relaxed);
                    spent_constant[frame].fetch_add((end - middle).saturating_sub(last - between), Relaxed);
                }
                std::hint::black_box(&slots);
            });
        }
    });
    // Cycles a millisecond, from a busy wait on this thread.
    let (from, began) = (cycles(), std::time::Instant::now());
    while began.elapsed().as_millis() < 200 {
        std::hint::spin_loop();
    }
    let per_ms = (cycles() - from) as f64 / (began.elapsed().as_secs_f64() * 1e3);
    let told = |name: &str, frame_cycles: &[AtomicU64], views: usize| {
        let mut ms: Vec<f64> = frame_cycles.iter().skip(2).map(|c| c.load(Relaxed) as f64 / per_ms).collect();
        ms.sort_by(f64::total_cmp);
        let at = |q: usize| ms[(ms.len() - 1) * q / 4];
        eprintln!(
            "VIEWBENCH {name}: {views} views a frame, {used} shapes, {THREADS} threads, gap {steps}: thread time a frame median {:.3} ms (quartiles {:.3} to {:.3}), {:.0} ns a view",
            at(2), at(1), at(3), at(2) * 1e6 / views as f64,
        );
    };
    told("placed", &spent, PLACED);
    told("constant", &spent_constant, CONSTANT);
}
