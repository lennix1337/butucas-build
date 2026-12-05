//! Refreshes of host copies over ranges the title announced final (`victory_core::finals`;
//! `VICTORY_STREAMED_FINAL=1`, live with `VICTORY_AB`).
//!
//! The bytes are in title memory and in the copy's CPU side (and from there on the card, as for any
//! refresh). A copy takes each part of a final range once for the range's generation, whole as title
//! memory holds it then (not by the write watch: the submission's asking may be older than the bytes the
//! title placed); later refreshes pass over that part: no write-watch answer is read and nothing is compared
//! or copied. The submission's asking still covers it (not narrowed here). Only copies no shader was
//! declared to write and that send whole runs take part, and a declaration of shader writes ends the final
//! ranges it meets.
//!
//! `VICTORY_FINAL_CHECK=1`: a checksum of the title's bytes is taken ahead of the take, and again, at
//! most every 16 ms, when the part is passed over. A difference is a write nobody announced: counted,
//! said, and the range ends.
//!
//! Threads: the lane and the refresh threads.

use std::collections::{HashMap, HashSet};
use std::hash::Hasher;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use victory_core::finals;

/// A part of a final range a copy has taken.
struct Part {
    from: usize,
    to: usize,
    sum: Option<u64>,
    checked: Instant,
}

/// A copy's parts, by the final range's start, with the generation they were taken in.
#[derive(Default)]
pub(crate) struct Taken(HashMap<usize, (u64, Vec<Part>)>);

/// Parts passed over, their bytes, parts noted taken, checks, missed writes.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FINAL_CHECK").is_some_and(|v| v == "1"))
}

pub(crate) fn on() -> bool {
    finals::any() && crate::toggled_off!("VICTORY_STREAMED_FINAL")
}

fn sum(from: usize, to: usize) -> Option<u64> {
    let mut bytes = vec![0u8; to - from];
    if !crate::host::read_into(from as *const u8, &mut bytes) {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(&bytes);
    Some(h.finish())
}

fn first_sum(from: usize, to: usize) -> Result<Option<u64>, ()> {
    if checking() {
        sum(from, to).map(Some).ok_or(())
    } else {
        Ok(None)
    }
}

/// The refresh of `[from, to)` (inside the copy) around what is final: `clear` says whether no shader write
/// is pending, `take` copies a whole readable range (None if a page is missing),
/// `refresh` is the normal refresh, and `force` refreshes whole after an unreadable take.
pub(crate) fn refresh(
    taken: &std::sync::Mutex<Taken>,
    from: usize,
    to: usize,
    clear: impl Fn(usize, usize) -> bool,
    take: impl Fn(usize, usize) -> Option<usize>,
    refresh: impl Fn(usize, usize) -> usize,
    force: impl Fn(usize, usize) -> usize,
) -> usize {
    // A release, remap or announced write takes the registry's write lock before
    // it changes title memory. Hold its read lease through the skipped refresh
    // and the title -> CPU-copy read, so neither side can change underneath us.
    let ranges = finals::read();
    let found = ranges.within(from, to);
    if found.is_empty() {
        drop(ranges);
        return refresh(from, to);
    }
    let mut skips: Vec<(usize, usize)> = Vec::new();
    // Range start, end, generation, part start, part end and checksum.
    let mut fresh: Vec<(usize, usize, u64, usize, usize, Option<u64>)> = Vec::new();
    let mut reused: Vec<(usize, u64, usize, usize)> = Vec::new();
    let mut missed: Vec<(usize, usize, u64)> = Vec::new();
    {
        let mut taken = taken.lock().unwrap_or_else(|e| e.into_inner());
        // Churn in a reused copy must not retain every old placement forever.
        if taken.0.len() > ranges.count().saturating_mul(2).saturating_add(32) {
            taken.0.retain(|&start, (generation, _)| ranges.current(start, *generation));
        }
        for &(start, end, generation) in &found {
            let (a, b) = (start.max(from), end.min(to));
            let entry = taken.0.entry(start).or_insert_with(|| (generation, Vec::new()));
            if entry.0 != generation {
                *entry = (generation, Vec::new());
            }
            entry.1.sort_unstable_by_key(|p| p.from);
            let mut range_skips = Vec::new();
            let mut range_fresh = Vec::new();
            let mut range_reused = Vec::new();
            let mut at = a;
            let mut invalid = false;
            for part in entry.1.iter_mut().filter(|p| p.from < b && p.to > a) {
                if let Some(first) = part.sum
                    && part.checked.elapsed() >= Duration::from_millis(16)
                {
                    part.checked = Instant::now();
                    COUNTS[3].fetch_add(1, Relaxed);
                    if sum(part.from, part.to) != Some(first) {
                        invalid = true;
                        break;
                    }
                }
                let (x, y) = (part.from.max(at), part.to.min(b));
                if x >= y {
                    continue;
                }
                if x > at && clear(at, x) {
                    match first_sum(at, x) {
                        Ok(check) => {
                            range_fresh.push((start, end, generation, at, x, check));
                            range_skips.push((at, x));
                        }
                        Err(()) => {
                            invalid = true;
                            break;
                        }
                    }
                }
                if clear(x, y) {
                    range_skips.push((x, y));
                    range_reused.push((start, generation, x, y));
                }
                at = y;
            }
            if !invalid && at < b && clear(at, b) {
                match first_sum(at, b) {
                    Ok(check) => {
                        range_fresh.push((start, end, generation, at, b, check));
                        range_skips.push((at, b));
                    }
                    Err(()) => invalid = true,
                }
            }
            if invalid {
                entry.1.clear();
                missed.push((start, end, generation));
                // A checksum failure cannot rely on the write watch: the
                // title's unannounced change was never recorded there.
                skips.push((a, b));
                continue;
            }
            skips.extend(range_skips);
            fresh.extend(range_fresh);
            reused.extend(range_reused);
        }
    }
    let (mut at, mut bytes) = (from, 0);
    for &(a, b) in &skips {
        if a > at {
            bytes += refresh(at, a);
        }
        at = b;
    }
    if at < to {
        bytes += refresh(at, to);
    }
    let mut successful = Vec::new();
    let mut failed = HashSet::new();
    for &(start, _, generation, a, b, checksum) in &fresh {
        match take(a, b) {
            Some(n) if n == b - a => {
                bytes += n;
                successful.push((start, generation, a, b, checksum));
            }
            _ => {
                failed.insert((start, generation));
            }
        }
    }
    // A partial read may have written part of the CPU side. An unannounced
    // change was not in the watch either. Refill the whole affected range
    // directly in both cases, then forget its final generation.
    let missing: HashSet<(usize, u64)> = missed.iter().map(|&(start, _, generation)| (start, generation)).collect();
    for &(start, end, generation) in &found {
        if failed.contains(&(start, generation)) || missing.contains(&(start, generation)) {
            bytes += force(start.max(from), end.min(to));
        }
    }
    if !successful.is_empty() || !failed.is_empty() {
        let mut taken = taken.lock().unwrap_or_else(|e| e.into_inner());
        for &(start, generation) in &failed {
            if let Some(entry) = taken.0.get_mut(&start)
                && entry.0 == generation
            {
                entry.1.clear();
            }
        }
        for (start, generation, a, b, sum) in successful {
            if failed.contains(&(start, generation)) {
                continue;
            }
            if let Some(entry) = taken.0.get_mut(&start)
                && entry.0 == generation
                && clear(a, b)
                && !entry.1.iter().any(|p| p.from < b && p.to > a)
            {
                COUNTS[2].fetch_add(1, Relaxed);
                entry.1.push(Part { from: a, to: b, sum, checked: Instant::now() });
            }
        }
    }
    for &(start, generation, a, b) in &reused {
        if !failed.contains(&(start, generation)) {
            COUNTS[0].fetch_add(1, Relaxed);
            COUNTS[1].fetch_add((b - a) as u64, Relaxed);
        }
    }
    // End requires the write lock: do it only after the leased refresh. A
    // later placement may already have replaced this generation by then.
    drop(ranges);
    for (start, end, generation) in missed {
        let n = COUNTS[4].fetch_add(1, Relaxed) + 1;
        if n <= 16 {
            tracing::warn!(
                id = "E-GPU-FINAL-MISSED-WRITE",
                address = format_args!("{start:#x}"),
                len = end - start,
                n,
                "title memory announced final changed or became unreadable (VICTORY_FINAL_CHECK): the range ends"
            );
        }
        finals::end_generation(start, generation);
    }
    for (start, generation) in failed {
        finals::end_generation(start, generation);
    }
    bytes
}

/// The periodic line, if anything was ever final.
pub(crate) fn stats_line(frames: f64) -> Option<String> {
    let (made, ended, live) = finals::counts();
    if made == 0 {
        return None;
    }
    let c: [u64; 5] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    let per = |n: u64| n as f64 / frames.max(1.0);
    Some(format!(
        "final title memory (VICTORY_STREAMED_FINAL): {live} ranges now, {made} made and {ended} ended since the start; per \
         frame {:.1} refreshes passed over ({:.2} MB), {:.1} parts taken; checks {:.1} a frame, missed writes {} in this window",
        per(c[0]),
        per(c[1]) / 1e6,
        per(c[2]),
        per(c[3]),
        c[4]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::sync::Mutex;

    struct Fixture {
        title: Vec<u8>,
        held: RefCell<Vec<u8>>,
        taken: Mutex<Taken>,
        takes: Cell<usize>,
        normal: Cell<usize>,
        forced: Cell<usize>,
        fail_take: Cell<bool>,
        clear: Cell<bool>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                title: vec![3; 64],
                held: RefCell::new(vec![0; 64]),
                taken: Mutex::default(),
                takes: Cell::new(0),
                normal: Cell::new(0),
                forced: Cell::new(0),
                fail_take: Cell::new(false),
                clear: Cell::new(true),
            }
        }

        fn start(&self) -> usize {
            self.title.as_ptr() as usize
        }

        fn copy(&self, a: usize, b: usize) -> usize {
            let from = a - self.start();
            let to = b - self.start();
            self.held.borrow_mut()[from..to].copy_from_slice(&self.title[from..to]);
            b - a
        }

        fn run(&self) -> usize {
            let (start, end) = (self.start(), self.start() + self.title.len());
            refresh(
                &self.taken,
                start,
                end,
                |_, _| self.clear.get(),
                |a, b| {
                    self.takes.set(self.takes.get() + 1);
                    if self.fail_take.get() {
                        self.held.borrow_mut()[a - start] = 0xff;
                        None
                    } else {
                        Some(self.copy(a, b))
                    }
                },
                |a, b| {
                    self.normal.set(self.normal.get() + 1);
                    self.copy(a, b)
                },
                |a, b| {
                    self.forced.set(self.forced.get() + 1);
                    self.copy(a, b)
                },
            )
        }
    }

    #[test]
    fn one_copy_per_generation_and_new_placement_retakes_bytes() {
        let mut f = Fixture::new();
        let start = f.start();
        finals::make(start, 0, 64);
        assert_eq!(f.run(), 64);
        assert_eq!(f.run(), 0);
        assert_eq!(f.takes.get(), 1);
        assert_eq!(f.normal.get(), 0);
        f.title[4] = 8;
        finals::make(start, 0, 64);
        assert_eq!(f.run(), 64);
        assert_eq!(f.takes.get(), 2);
        assert_eq!(*f.held.borrow(), f.title);
        finals::end(start, 64);
    }

    #[test]
    fn pending_shader_write_disables_the_skip() {
        let f = Fixture::new();
        let start = f.start();
        finals::make(start, 0, 64);
        assert_eq!(f.run(), 64);
        f.clear.set(false);
        assert_eq!(f.run(), 64);
        assert_eq!(f.takes.get(), 1);
        assert_eq!(f.normal.get(), 1);
        finals::end(start, 64);
    }

    #[test]
    fn releasing_one_of_two_adjacent_ranges_refreshes_only_that_part() {
        let f = Fixture::new();
        let start = f.start();
        finals::make(start, 0, 32);
        finals::make(start + 32, 0, 32);
        assert_eq!(f.run(), 64);
        assert_eq!(f.takes.get(), 2);
        assert_eq!(f.run(), 0);
        finals::end(start, 32);
        assert_eq!(f.run(), 32);
        assert_eq!(f.normal.get(), 1);
        assert_eq!(f.takes.get(), 2);
        finals::end(start + 32, 32);
    }

    #[test]
    fn failed_take_forces_whole_copy_and_ends_the_generation() {
        let f = Fixture::new();
        let start = f.start();
        finals::make(start, 0, 64);
        f.fail_take.set(true);
        assert_eq!(f.run(), 64);
        assert_eq!(f.forced.get(), 1);
        assert_eq!(*f.held.borrow(), f.title);
        assert!(finals::read().within(start, start + 64).is_empty());
        assert_eq!(f.run(), 64);
        assert_eq!(f.takes.get(), 1);
        assert_eq!(f.normal.get(), 1);
    }

    #[test]
    fn a_changed_checksum_invalidates_the_full_range() {
        let mut f = Fixture::new();
        let start = f.start();
        finals::make(start, 0, 64);
        f.run();
        {
            let mut taken = f.taken.lock().unwrap();
            let entry = taken.0.get_mut(&start).unwrap();
            entry.1[0].sum = sum(start, start + 64);
            entry.1[0].checked = Instant::now() - Duration::from_millis(30);
        }
        f.title[7] = 42;
        assert_eq!(f.run(), 64);
        assert_eq!(f.forced.get(), 1);
        assert_eq!(f.normal.get(), 0);
        assert_eq!(*f.held.borrow(), f.title);
        assert!(finals::read().within(start, start + 64).is_empty());
    }

    #[test]
    fn expired_placements_do_not_accumulate_in_one_shadow() {
        let f = Fixture::new();
        let start = f.start();
        finals::make(start, 0, 64);
        {
            let mut taken = f.taken.lock().unwrap();
            for i in 0..1024 {
                taken.0.insert(i + 1, (1, Vec::new()));
            }
        }
        f.run();
        assert_eq!(f.taken.lock().unwrap().0.len(), 1);
        finals::end(start, 64);
    }
}
