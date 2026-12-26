//! What one write of the title's into a guarded block of view memory costs, on the real handler
//! (`crate::titlewrite::store`, `crate::watch`), and what it would cost made without the fault.
//! Times are the thread's own cycles. `FAULTBENCH_BUSY=n` runs `n` threads that touch memory
//! beside, so that a change of protection has other processors to tell (as in the game).
//!
//! `cargo test --profile quick -p victory-gpu --lib -- --ignored --nocapture write_fault_cost`
#![allow(clippy::undocumented_unsafe_blocks)]

use super::tests::{drop_views, two_views};
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

const BLOCKS: usize = 128;
const SIZE: usize = BLOCKS * BLOCK;
const ROUNDS: usize = 60;

fn ticks() -> u64 {
    unsafe { std::arch::x86_64::_rdtsc() }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// A store of one byte the handler does not know (`rep stosb`), as the title's and the runtime's
/// long copies are.
unsafe fn unknown_store(at: usize, byte: u8) {
    unsafe {
        std::arch::asm!("rep stosb", inout("rdi") at => _, inout("rcx") 1usize => _, in("al") byte, options(nostack));
    }
}

#[test]
#[ignore = "a measurement"]
fn write_fault_cost() {
    let (section, one, two) = two_views(SIZE);
    crate::title_memory::title_memory_section(section, SIZE as u64, true);
    for at in (one..one + SIZE).step_by(4096) {
        unsafe { (at as *mut u8).write_volatile(1) };
    }
    for at in (two..two + SIZE).step_by(4096) {
        unsafe { (at as *const u8).read_volatile() };
    }
    crate::titlewrite::ON_IN_TEST.set(true);
    let stop = AtomicBool::new(false);
    let busy: usize = std::env::var("FAULTBENCH_BUSY").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let (clock, from) = (std::time::Instant::now(), ticks());
    std::thread::sleep(std::time::Duration::from_millis(200));
    let ticks_a_ns = (ticks() - from) as f64 / clock.elapsed().as_nanos() as f64;
    std::thread::scope(|scope| {
        for _ in 0..busy {
            scope.spawn(|| {
                let mut v = vec![0u64; 1 << 17];
                while !stop.load(Ordering::Relaxed) {
                    for x in v.iter_mut().step_by(8) {
                        *x = x.wrapping_add(1);
                    }
                }
            });
        }
        let mut results: Vec<(&str, Vec<f64>)> = Vec::new();
        let mut arm = |name: &'static str, ns: f64| match results.iter_mut().find(|r| r.0 == name) {
            Some(r) => r.1.push(ns),
            None => results.push((name, vec![ns])),
        };
        // Ranges are guarded by the asking, as a submission's; every block is read-only after it.
        let reguard = || {
            guard(one, one + SIZE);
        };
        reguard();
        for round in 0..ROUNDS {
            let per = |t: u64| (ticks() - t) as f64 / ticks_a_ns / BLOCKS as f64;
            // A store that changes the block: done beside the guard.
            reguard();
            let t = ticks();
            for b in 0..BLOCKS {
                unsafe { ((one + b * BLOCK + 64) as *mut u32).write_volatile(round as u32 + 7) };
            }
            arm("fault, stored beside (changed)", per(t));
            // A store that leaves it as it is.
            reguard();
            let t = ticks();
            for b in 0..BLOCKS {
                unsafe { ((one + b * BLOCK + 64) as *mut u32).write_volatile(round as u32 + 7) };
            }
            arm("fault, left out (same)", per(t));
            // A store that is not understood: the block is opened.
            reguard();
            let t = ticks();
            for b in 0..BLOCKS {
                unsafe { unknown_store(one + b * BLOCK + 128, round as u8) };
            }
            arm("fault, block opened (unknown store)", per(t));
            // The next asking guards what was opened.
            let t = ticks();
            reguard();
            arm("asking that guards an opened block again", per(t));
            // The same bytes put beside with no fault: what a site of the title's changed to
            // call would cost.
            let t = ticks();
            for b in 0..BLOCKS {
                let at = one + b * BLOCK + 192;
                if crate::watch::guards_any(at, 4) {
                    let done = put_beside(at / BLOCK, 8, |delta| unsafe { (at.wrapping_add(delta) as *mut u32).write_volatile(round as u32) });
                    assert!(done != Beside::Cannot);
                }
            }
            arm("no fault: guard looked up, stored beside", per(t));
            // The same with the block open: the look and the store.
            unsafe { unknown_store(one + 8, 0) };
            let t = ticks();
            for k in 0..BLOCKS {
                let at = one + 256 + k * 32;
                if !crate::watch::guards_any(at, 4) {
                    unsafe { (at as *mut u32).write_volatile(round as u32) };
                }
            }
            arm("no fault: guard looked up, block open", per(t));
        }
        stop.store(true, Ordering::Relaxed);
        eprintln!("FAULTBENCH {BLOCKS} blocks, {ROUNDS} rounds, {busy} busy threads");
        for (name, v) in results {
            let mut s = v.clone();
            s.sort_by(f64::total_cmp);
            eprintln!("  {name}: {:.0} ns (quartiles {:.0} to {:.0})", median(v), s[s.len() / 4], s[s.len() * 3 / 4]);
        }
    });
    crate::titlewrite::ON_IN_TEST.set(false);
    drop_views(section, &[one, two], SIZE);
    crate::title_memory::title_memory_section_gone(section);
}
