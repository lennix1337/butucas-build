//! How many logical processors this process has, and whether they are all busy.
//!
//! `VICTORY_CPUS=<n>` (off unless set; read once, at the start, before any thread of ours runs):
//! the process may run on `n` logical processors only, whole cores first (both processors of a
//! core, then the next core), to try a PC with fewer cores than this one. A hard affinity of the
//! title's is cut to those processors ([`fit`]), as on a PC that only has them.
//! `std::thread::available_parallelism` does not see the mask on Windows, so every count of
//! threads asks [`logical`] instead (the same number when nothing is set).
//!
//! `VICTORY_ADAPT=1` (off by default; read once for the counts, live with `VICTORY_AB` for the
//! spins): the spins of ours that keep a core while they wait ([`saturated`]) shorten while the
//! process's processors are nearly all busy, and the title's file readers are fewer where the PC
//! has twelve logical processors or fewer. A spin takes a core the title's threads could use; with
//! processors free it buys latency, with none free it only takes. How it is judged: the busy time
//! of the processors of the mask, from the system's counters, looked at every half second by
//! whoever asks first (about 10 microseconds, a call).

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// The processors the limit leaves (a mask of group 0), 0 while there is none.
static LIMIT: AtomicUsize = AtomicUsize::new(0);

#[cfg(windows)]
fn process_mask() -> Option<usize> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: our own process and two places for the masks.
    let got = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
    (got && process != 0).then_some(process)
}

#[cfg(not(windows))]
fn process_mask() -> Option<usize> {
    None
}

/// The mask of `want` logical processors out of `allowed`, whole cores first (`cores` in any order).
fn pick_mask(cores: &[crate::placement::Core], allowed: usize, want: usize) -> usize {
    let mut cores: Vec<&crate::placement::Core> = cores.iter().filter(|c| c.mask & allowed != 0).collect();
    cores.sort_by_key(|c| c.mask.trailing_zeros());
    let mut mask = 0usize;
    for core in cores {
        let mut left = core.mask & allowed;
        while left != 0 && (mask.count_ones() as usize) < want {
            let bit = left & left.wrapping_neg();
            mask |= bit;
            left &= !bit;
        }
    }
    if (mask.count_ones() as usize) < want {
        // (No core list: the lowest processors of the mask.)
        let mut left = allowed & !mask;
        while left != 0 && (mask.count_ones() as usize) < want {
            let bit = left & left.wrapping_neg();
            mask |= bit;
            left &= !bit;
        }
    }
    mask
}

/// `VICTORY_CPUS`: called once, first thing, before threads are made.
#[cfg(windows)]
pub fn limit_from_env() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessAffinityMask};
    let Some(want) = std::env::var("VICTORY_CPUS").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n > 0) else {
        return;
    };
    let Some(allowed) = process_mask() else {
        tracing::warn!(id = "E-GPU-CPUS-MASK", "VICTORY_CPUS is not applied: the process's processors are not known");
        return;
    };
    if want >= allowed.count_ones() as usize {
        tracing::info!(want, have = allowed.count_ones(), "VICTORY_CPUS asks for as many processors as there are: nothing changes");
        return;
    }
    let mask = pick_mask(&crate::placement::cores(), allowed, want);
    // SAFETY: our own process; the new mask is a part of the old one. It moves the threads that exist too.
    if unsafe { SetProcessAffinityMask(GetCurrentProcess(), mask) } == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), id = "E-GPU-CPUS-SET", "VICTORY_CPUS: the process's processors could not be set");
        return;
    }
    LIMIT.store(mask, Relaxed);
    tracing::info!(want, mask = format_args!("{mask:#x}"), "the process runs on fewer logical processors (VICTORY_CPUS)");
}

#[cfg(not(windows))]
pub fn limit_from_env() {}

/// A mask the title asks for, cut to the processors the limit leaves (all of them if it would leave none).
/// Unchanged while there is no limit.
pub fn fit(mask: usize) -> usize {
    let limit = LIMIT.load(Relaxed);
    if limit == 0 {
        return mask;
    }
    let cut = mask & limit;
    if cut == 0 { limit } else { cut }
}

/// Whether `VICTORY_CPUS` took effect.
pub fn limited() -> bool {
    LIMIT.load(Relaxed) != 0
}

/// The logical processors the process may run on: what `available_parallelism` says, less what the mask takes.
pub fn logical() -> usize {
    let all = std::thread::available_parallelism().map_or(4, |n| n.get());
    process_mask().map_or(all, |m| all.min(m.count_ones() as usize))
}

/// `VICTORY_ADAPT`, read once: the counts.
pub fn adapt_counts() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_ADAPT"))
}

/// `VICTORY_ADAPT` now (live in a `VICTORY_AB` run).
fn adapt() -> bool {
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_ADAPT") {
        return on;
    }
    adapt_counts()
}

/// Whether the processors of the process are nearly all busy, with `VICTORY_ADAPT` on: false when it is off.
/// Busy from 92 percent of the processors' time in the last half second, free again under 85.
pub fn saturated() -> bool {
    if !adapt() {
        return false;
    }
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    static AT_MS: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
    let was = AT_MS.load(Relaxed);
    if now.saturating_sub(was) >= 500 && AT_MS.compare_exchange(was, now, Relaxed, Relaxed).is_ok() {
        sample();
    }
    SATURATED.load(Relaxed) != 0
}

static SATURATED: AtomicU32 = AtomicU32::new(0);
static PREV: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static SAMPLES: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

#[cfg(windows)]
fn sample() {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: i32, info: *mut core::ffi::c_void, len: u32, returned: *mut u32) -> i32;
    }
    // SystemProcessorPerformanceInformation (class 8): per processor 48 bytes, the first three
    // counters being idle, kernel (idle included) and user time.
    let mut buffer = [0u64; 6 * 128];
    let mut returned = 0u32;
    // SAFETY: a buffer of 6144 bytes, which the call fills in at most.
    let status = unsafe { NtQuerySystemInformation(8, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut returned) };
    let Some(mask) = process_mask() else { return };
    if status < 0 {
        return;
    }
    let (mut idle, mut total) = (0u64, 0u64);
    for (i, e) in buffer.as_chunks::<6>().0.iter().take(returned as usize / 48).enumerate() {
        if i < usize::BITS as usize && mask >> i & 1 != 0 {
            idle += e[0];
            total += e[1] + e[2];
        }
    }
    let (was_idle, was_total) = (PREV[0].swap(idle, Relaxed), PREV[1].swap(total, Relaxed));
    if was_total == 0 || total <= was_total {
        return;
    }
    let busy = 1000 - (idle.saturating_sub(was_idle) * 1000 / (total - was_total)).min(1000) as u32;
    let now = SATURATED.load(Relaxed) != 0;
    let next = if now { busy >= 850 } else { busy >= 920 };
    SATURATED.store(u32::from(next), Relaxed);
    let n = SAMPLES[0].fetch_add(1, Relaxed) + 1;
    let s = SAMPLES[1].fetch_add(u64::from(next), Relaxed) + u64::from(next);
    if n.is_multiple_of(60) || next != now {
        tracing::info!(busy_permille = busy, saturated = next, samples = n, saturated_samples = s, "the process's processors (VICTORY_ADAPT)");
    }
}

#[cfg(not(windows))]
fn sample() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placement::Core;

    fn core(bits: &[u32]) -> Core {
        Core { mask: bits.iter().fold(0, |m, b| m | 1 << b), cpus: bits.iter().map(|b| (*b, *b)).collect() }
    }

    #[test]
    fn whole_cores_first() {
        let cores = [core(&[2, 3]), core(&[0, 1]), core(&[4, 5])];
        assert_eq!(pick_mask(&cores, 0x3f, 4), 0b1111);
        assert_eq!(pick_mask(&cores, 0x3f, 3), 0b0111);
        assert_eq!(pick_mask(&cores, 0x3c, 2), 0b1100);
    }

    #[cfg(windows)]
    #[test]
    fn the_limit_takes_effect_and_the_sampler_runs() {
        let have = logical();
        if have < 4 {
            return;
        }
        // SAFETY: this test is the only reader of the variable.
        unsafe { std::env::set_var("VICTORY_CPUS", "2") };
        limit_from_env();
        assert!(limited());
        assert_eq!(logical(), 2);
        assert_eq!(fit(usize::MAX).count_ones(), 2);
        sample();
        let spin = Instant::now();
        while spin.elapsed().as_millis() < 30 {
            std::hint::spin_loop();
        }
        sample();
        assert!(SAMPLES[0].load(Relaxed) >= 1);
    }
}
