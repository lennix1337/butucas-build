//! What a chain of dependent cache misses costs on this PC, and what visiting the records of a table in stages saves
//! (docs/design-list-translation.md). Std only; the thrashers stand for the title's 16 busy logical processors.
//!
//!     cargo run --release -p victory-gpu --example miss_chain_bench
//!
//! Four parts: a pointer chase by working-set size (the latency ladder), a hash map of 12-byte keys read hot and cold, a
//! table of 32-byte records written by one core and read by another, and a table of records each needing a chain of
//! dependent loads, handled one record at a time (as the translation does) or level by level over all records.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::Arc;
use std::time::Instant;

unsafe extern "system" {
    fn SetThreadAffinityMask(thread: isize, mask: usize) -> usize;
    fn GetCurrentThread() -> isize;
}

fn pin(cpu: usize) {
    // SAFETY: the calling thread's own pseudo handle and a one-bit mask.
    unsafe { SetThreadAffinityMask(GetCurrentThread(), 1usize << cpu) };
}

/// xorshift64: the same numbers on every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Mean ns of one dependent read over a working set of `bytes`, the set in one random cycle of cache lines.
fn chase(bytes: usize) -> f64 {
    let n = bytes / 64;
    let mut lines = vec![[0u64; 8]; n];
    let mut order: Vec<u32> = (0..n as u32).collect();
    let mut rng = Rng(88172645463325252);
    for i in (1..n).rev() {
        order.swap(i, (rng.next() % (i as u64 + 1)) as usize);
    }
    for (i, &at) in order.iter().enumerate() {
        lines[at as usize][0] = u64::from(order[(i + 1) % n]);
    }
    let hops = (n * 8).clamp(1_000_000, 4_000_000);
    let mut at = order[0] as usize;
    let started = Instant::now();
    for _ in 0..hops {
        at = lines[at][0] as usize;
    }
    std::hint::black_box(at);
    started.elapsed().as_nanos() as f64 / hops as f64
}

/// Random reads over a big array until told to stop: puts the shared cache in the state a busy PC leaves it in.
fn thrash(stop: &AtomicBool, cpu: usize, mb: usize) {
    pin(cpu);
    let n = mb * 1024 * 1024 / 8;
    let mut data = vec![1u64; n];
    let mut rng = Rng(cpu as u64 * 7919 + 1);
    let mut sum = 0u64;
    while !stop.load(Relaxed) {
        for _ in 0..4096 {
            let i = (rng.next() as usize) % n;
            sum = sum.wrapping_add(data[i]);
            data[i] = sum;
        }
    }
    std::hint::black_box(sum);
}

/// Runs `f` with six thrashers on logical processors 8 to 13 (or none).
fn with_thrashers<T>(on: bool, f: impl FnOnce() -> T) -> T {
    let stop = Arc::new(AtomicBool::new(false));
    let hands: Vec<_> = if on {
        (8..14)
            .map(|cpu| {
                let stop = stop.clone();
                std::thread::spawn(move || thrash(&stop, cpu, 512))
            })
            .collect()
    } else {
        Vec::new()
    };
    std::thread::sleep(std::time::Duration::from_millis(300));
    pin(0);
    let out = f();
    stop.store(true, Relaxed);
    for hand in hands {
        hand.join().unwrap();
    }
    out
}

/// A hash map of `size` 12-byte keys: ns a get on 64 keys (hot) and on random keys (cold).
fn map_gets(size: usize, thrashing: bool) -> (f64, f64) {
    let mut rng = Rng(12345);
    let keys: Vec<[u32; 3]> = (0..size).map(|_| [rng.next() as u32, rng.next() as u32, rng.next() as u32]).collect();
    let map: HashMap<[u32; 3], [u8; 96]> = keys.iter().map(|&k| (k, [1; 96])).collect();
    with_thrashers(thrashing, || {
        let n = 2_000_000usize;
        let mut sum = 0u64;
        let started = Instant::now();
        for i in 0..n {
            sum += u64::from(map[&keys[i & 63]][0]);
        }
        let hot = started.elapsed().as_nanos() as f64 / n as f64;
        let mut pick = Rng(777);
        let started = Instant::now();
        for _ in 0..n {
            sum += u64::from(map[&keys[(pick.next() as usize) % size]][0]);
        }
        std::hint::black_box(sum);
        (hot, started.elapsed().as_nanos() as f64 / n as f64)
    })
}

/// A writer core fills a table of `n` records of 32 bytes; a reader core reads 12 bytes of each and hashes them.
/// Mean ns the reader takes for one table.
fn cross_core(n: usize, writer: usize, reader: usize, tables: usize) -> f64 {
    let words: Arc<Vec<AtomicU64>> = Arc::new((0..tables * n * 4 + 64).map(|_| AtomicU64::new(0)).collect());
    let turn = Arc::new(AtomicU64::new(0));
    let (w_words, w_turn) = (words.clone(), turn.clone());
    let hand = std::thread::spawn(move || {
        pin(writer);
        for t in 0..tables as u64 {
            while w_turn.load(Acquire) != 2 * t {
                std::hint::spin_loop();
            }
            for i in 0..n {
                for j in 0..4 {
                    w_words[(t as usize * n + i) * 4 + j].store(t * 31 + i as u64 + j as u64, Relaxed);
                }
            }
            w_turn.store(2 * t + 1, Release);
        }
    });
    pin(reader);
    let (mut total, mut sink) = (0u128, 0u64);
    for t in 0..tables as u64 {
        while turn.load(Acquire) != 2 * t + 1 {
            std::hint::spin_loop();
        }
        let started = Instant::now();
        let mut h = 0u64;
        for i in 0..n {
            let b = (t as usize * n + i) * 4;
            h = h.wrapping_mul(31).wrapping_add(words[b].load(Relaxed) ^ words[b + 1].load(Relaxed) ^ words[b + 2].load(Relaxed));
        }
        total += started.elapsed().as_nanos();
        sink ^= h;
        turn.store(2 * t + 2, Release);
    }
    hand.join().unwrap();
    std::hint::black_box(sink);
    total as f64 / tables as f64
}

/// A little ALU work with a data-dependent result: the code between two loads of the translation.
fn work(iterations: u32, mut x: u64) -> u64 {
    for _ in 0..iterations {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        x ^= x >> 29;
    }
    std::hint::black_box(x)
}

/// A table of `n` records, each a chain of `depth` dependent random loads over `mb` MB with `w` iterations of work
/// after each load. Mean ns a table handled record by record, and handled level by level over all its records.
fn staged(mb: usize, n: usize, depth: usize, w: u32, thrashing: bool) -> (f64, f64) {
    assert!(n <= 64);
    let words = mb * 1024 * 1024 / 8;
    let mut rng = Rng(99);
    let data: Vec<u64> = (0..words).map(|_| rng.next() % words as u64).collect();
    with_thrashers(thrashing, || {
        let tables = 20_000usize;
        let mut sum = 0u64;
        let mut seeds = Rng(4242);
        let started = Instant::now();
        for _ in 0..tables {
            let mut starts = [0usize; 64];
            for at in &mut starts[..n] {
                *at = (seeds.next() % words as u64) as usize;
            }
            for &start in &starts[..n] {
                let mut at = start;
                for _ in 0..depth {
                    at = data[at] as usize;
                    sum = sum.wrapping_add(work(w, at as u64));
                }
            }
        }
        let serial = started.elapsed().as_nanos() as f64 / tables as f64;
        let serial_sum = sum;
        sum = 0;
        seeds = Rng(4242);
        let started = Instant::now();
        for _ in 0..tables {
            let mut at = [0usize; 64];
            for a in &mut at[..n] {
                *a = (seeds.next() % words as u64) as usize;
            }
            for _ in 0..depth {
                for a in &mut at[..n] {
                    *a = data[*a] as usize;
                }
                for a in &at[..n] {
                    sum = sum.wrapping_add(work(w, *a as u64));
                }
            }
        }
        assert_eq!(sum, serial_sum, "staging changed the records read");
        std::hint::black_box(sum);
        (serial, started.elapsed().as_nanos() as f64 / tables as f64)
    })
}

fn main() {
    pin(0);
    println!("pointer chase, ns a dependent read (the thread alone):");
    for kb in [32usize, 512, 4096, 32768, 98304, 262144, 1048576] {
        println!("  {kb:>8} KB  {:6.1} ns", chase(kb * 1024));
    }
    println!("hash map of 12-byte keys, ns a get (hot = 64 keys, cold = random keys):");
    for size in [8192usize, 131072, 1048576] {
        let (hot, cold) = map_gets(size, false);
        let (hot_t, cold_t) = map_gets(size, true);
        println!("  {size:>8} keys  quiet hot {hot:5.1} cold {cold:6.1}   six thrashers hot {hot_t:5.1} cold {cold_t:6.1}");
    }
    println!("table written by one core, read by another (12 bytes of each 32-byte record, hashed), ns a table:");
    for n in [1usize, 4, 12, 24] {
        let sibling = cross_core(n, 0, 1, 20000);
        let other = cross_core(n, 0, 4, 20000);
        println!("  {n:>2} records  smt sibling {sibling:6.0}  other core {other:6.0}  ({:.1} ns a record)", other / n as f64);
    }
    println!("12 records, each a chain of dependent loads with work between, ns a table (one record at a time / by level):");
    for (mb, thrashing) in [(64usize, false), (1024, false), (1024, true)] {
        for depth in [4usize, 8] {
            let (serial, level) = staged(mb, 12, depth, 8, thrashing);
            println!(
                "  {mb:>5} MB thrashers {thrashing:5} depth {depth}: {serial:7.0} / {level:7.0}  x{:.1}  ({:.0} ns a record one at a time)",
                serial / level,
                serial / 12.0
            );
        }
    }
}
