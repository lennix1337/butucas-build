//! Opt-in, device-free measurement of the real Summary front joins. No title
//! data, D3D device or watch/refresh execution; only synthetic closed-list facts.
#![allow(clippy::undocumented_unsafe_blocks)]

use super::*;
use crate::shadow::Shadow;
use std::hint::black_box;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

const BLOCK: usize = 4096;
const BASE: usize = 0x1000_0000;
const ROUNDS: usize = 21;
const REPS: usize = 32;

fn copies(n: usize) -> Vec<Arc<Shadow>> {
    // Same device-free helper as the other Summary tests. unbacked() keeps
    // an Arc forever to avoid releasing its dummy COM pointer, so the small
    // backing allocation is deliberately kept for this test process too.
    let data: *mut u8 = unsafe { VirtualAlloc(std::ptr::null(), n * BLOCK, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() };
    assert!(!data.is_null());
    (0..n).map(|i| {
        Shadow::unbacked((BASE + i * BLOCK) as u64, data.wrapping_add(i * BLOCK), BLOCK as u64, false)
    }).collect()
}

/// Real Deferred -> Summary::of, with the same extra plan as summarize at
/// close. A write-only first touch, refresh after write, repeated reads and
/// shared owners exercise the original range/order rules.
fn fixture(copies: &[Arc<Shadow>], lists: usize, width: usize, stride: usize) -> Vec<Deferred> {
    (0..lists).map(|list| {
        let mut d = Deferred::default();
        for j in 0..width {
            let i = (list * stride + j) % copies.len();
            let shadow = &copies[i];
            let at = BASE + i * BLOCK + (list % 8) * 64;
            if j % 11 == 0 {
                d.copies.push(Step::GpuWrite(shadow.clone(), at, 16));
            }
            if j % 17 != 0 {
                d.copies.push(Step::Refresh(shadow.clone(), at, 128));
                d.copies.push(Step::Refresh(shadow.clone(), at + 192, 32));
            }
            if j % 7 == 0 {
                d.copies.push(Step::GpuWrite(shadow.clone(), at, 16));
                d.copies.push(Step::Refresh(shadow.clone(), at + 256, 32));
            }
        }
        d
    }).collect()
}

fn equal(a: &[Span], b: &[Span]) {
    assert_eq!(a.len(), b.len());
    for ((a, f, t), (b, x, y)) in a.iter().zip(b) {
        assert!(Arc::ptr_eq(a, b));
        assert_eq!((f, t), (x, y));
    }
}

fn time(mut run: impl FnMut()) -> Duration {
    let at = Instant::now();
    for _ in 0..REPS {
        run();
    }
    at.elapsed()
}

fn percentile(samples: &mut [Duration], numerator: usize, denominator: usize) -> f64 {
    samples.sort_unstable();
    samples[(samples.len() - 1) * numerator / denominator].as_secs_f64() * 1e6 / REPS as f64
}

fn measure(name: &str, lists: &[Deferred], parts: &[usize]) {
    let sums: Vec<_> = lists.iter().map(|d| Arc::new(Summary::of_with_plan(d, true))).collect();
    let sums = sums.as_slice();
    // Include the actual fallback caller's allocation of a fronts Vec, not
    // a prebuilt input the submit path does not have. Keep Summary construction
    // outside the timed join, and measure the incremental close plan separately.
    let old = || {
        let fronts: Vec<_> = sums.iter().map(|s| &s.front).collect();
        refresh::join_fronts(&fronts, parts)
    };
    let new = || join_prepared(sums, parts, false).expect("prepared switch and plans required");
    let before = old();
    let (after, done) = new();
    equal(&before, &after);
    assert!(done.is_empty());
    // Actual early branch with no completed folds must have identical todo.
    let (after_early, done_early) = join_prepared(sums, parts, true).unwrap();
    equal(&before, &after_early);
    assert!(done_early.is_empty());
    let output = before.len();
    let old_output_cap = before.capacity();
    let new_output_cap = after.capacity();
    drop((before, after, after_early));

    let mut old_run = || drop(black_box(old()));
    let mut new_run = || drop(black_box(new()));
    let mut plain_fold = || {
        for d in lists {
            drop(black_box(refresh::list_front(black_box(&d.copies), true)));
        }
    };
    let mut old_fold = || {
        for d in lists {
            let front = refresh::list_front(black_box(&d.copies), true);
            let plan = FrontPlan::of(&front).expect("within bound");
            drop(black_box((front, plan)));
        }
    };
    let mut bound_fold = || {
        for d in lists {
            let (front, indices) = refresh::list_front_bound(black_box(&d.copies), true, MOST_LIST).expect("within bound");
            let plan = FrontPlan::from_indices(&front, indices).expect("within bound");
            drop(black_box((front, plan)));
        }
    };
    for _ in 0..4 {
        let _ = time(&mut old_run);
        let _ = time(&mut new_run);
        let _ = time(&mut plain_fold);
        let _ = time(&mut old_fold);
        let _ = time(&mut bound_fold);
    }
    let (mut a, mut b, mut plain, mut old_close, mut bound_close) = (Vec::with_capacity(ROUNDS), Vec::with_capacity(ROUNDS), Vec::with_capacity(ROUNDS), Vec::with_capacity(ROUNDS), Vec::with_capacity(ROUNDS));
    for round in 0..ROUNDS {
        // Alternate the order so a consistent thermal or scheduling drift is
        // not assigned to one arm. No timer inside the actual join itself.
        if round % 2 == 0 {
            a.push(time(&mut old_run));
            b.push(time(&mut new_run));
        } else {
            b.push(time(&mut new_run));
            a.push(time(&mut old_run));
        }
        if round % 2 == 0 {
            plain.push(time(&mut plain_fold));
            old_close.push(time(&mut old_fold));
            bound_close.push(time(&mut bound_fold));
        } else {
            bound_close.push(time(&mut bound_fold));
            old_close.push(time(&mut old_fold));
            plain.push(time(&mut plain_fold));
        }
    }
    let a50 = percentile(&mut a, 1, 2);
    let b50 = percentile(&mut b, 1, 2);
    let p50 = percentile(&mut plain, 1, 2);
    let c50 = percentile(&mut old_close, 1, 2);
    let f50 = percentile(&mut bound_close, 1, 2);
    let a90 = percentile(&mut a, 9, 10);
    let b90 = percentile(&mut b, 9, 10);
    let p90 = percentile(&mut plain, 9, 10);
    let c90 = percentile(&mut old_close, 9, 10);
    let f90 = percentile(&mut bound_close, 9, 10);
    let touches: usize = sums.iter().map(|s| s.front.copies().len()).sum();
    let owners: usize = sums.iter().map(|s| s.front.shadows().len()).sum();
    let (map_cap, places_cap) = ROOM.with(|room| {
        let held = room.take();
        let caps = held.as_ref().map_or((0, 0), |(map, places)| (map.capacity(), places.capacity()));
        room.set(held);
        caps
    });
    println!("{name}: lists={} touches={touches} owner_refs={owners} outputs={output} parts={} plan_bytes={} old_us_p50={a50:.3} old_us_p90={a90:.3} prepared_us_p50={b50:.3} prepared_us_p90={b90:.3} plain_fold_us_p50={p50:.3} plain_fold_us_p90={p90:.3} separate_fold_bind_us_p50={c50:.3} separate_fold_bind_us_p90={c90:.3} bound_fold_us_p50={f50:.3} bound_fold_us_p90={f90:.3} delta_join_us={:.3} delta_total_cpu_us={:.3} scratch_map_cap={map_cap} scratch_places_cap={places_cap} place_bytes={} old_output_cap={old_output_cap} prepared_output_cap={new_output_cap}", sums.len(), parts.len(), touches * size_of::<u16>(), a50-b50, a50-b50+p50-f50, size_of::<Place>());
}

/// Run twice, in fresh test processes with VICTORY_JOIN_FLAT=0 and =1, and
/// VICTORY_PREP_FRONT_PLAN=1. The latter is necessary to use the actual
/// submit consumer; no global switch mutation in this test.
#[test]
#[ignore = "opt-in CPU-only actual Summary front join benchmark"]
fn prepared_front_join_benchmark() {
    assert!(on(), "set VICTORY_PREP_FRONT_PLAN=1 before the test process starts");
    println!("VICTORY_JOIN_FLAT={:?}; rounds={ROUNDS} reps={REPS}; microseconds per group including result drop; close cost is all list bindings in group", std::env::var("VICTORY_JOIN_FLAT"));
    let copies = copies(2048);
    measure("small-single", &fixture(&copies, 1, 64, 0), &[]);
    measure("large-single", &fixture(&copies, 1, 1700, 0), &[]);
    measure("group-high-overlap", &fixture(&copies, 8, 220, 32), &[3, 6]);
    measure("group-low-overlap", &fixture(&copies, 8, 220, 220), &[3, 6]);
}

#[test]
fn prepared_front_indices_admit_exact_bindings_only() {
    let copies = copies(16);
    let lists = fixture(&copies, 1, 16, 0);
    let sum = Summary::of_with_plan(&lists[0], true);
    let front = &sum.front;
    let indices = sum.front_plan.as_ref().unwrap().indices.to_vec();
    let made = FrontPlan::from_indices(front, indices.clone()).unwrap();
    assert_eq!(&*made.indices, &indices[..]);
    let k = front.copies().iter().position(|&(_, from, to, _)| from < to).unwrap();
    let mut bad = indices.clone();
    bad[k] = NO_SHADOW;
    assert!(FrontPlan::from_indices(front, bad).is_none());
    let mut bad = indices.clone();
    bad[k] = front.shadows().len() as u16;
    assert!(FrontPlan::from_indices(front, bad).is_none());
    let mut bad = indices.clone();
    bad[k] = (bad[k] + 1) % front.shadows().len() as u16;
    assert!(FrontPlan::from_indices(front, bad).is_none());
    assert!(FrontPlan::from_indices(front, indices[..indices.len() - 1].to_vec()).is_none());
}
