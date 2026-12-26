//! Sample the existing direct landing path without changing its decisions.
//! `VICTORY_LAND_FAULT_SAMPLE=1`: one in 64 changed direct page slices per
//! thread. Mapping state is observed AFTER the last attempted access and is
//! not a certificate that the page was in that state during a fault.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEM_RESERVE,
    MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, VirtualQuery,
};

const EVERY: u64 = 64;
const FIELDS: usize = 14;
static COUNTS: [[AtomicU64; FIELDS]; 2] = [const { [const { AtomicU64::new(0) }; FIELDS] }; 2];
static STATES: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

// Fixed joint histogram: no allocation-base keys, allocation, or overflow
// bucket. Every observed ordinary reserve has one type/capacity/protection/
// mapping class, including unavailable and changing metadata. No class
// certifies absence, handler behavior, or future mapping state.
const TYPES: [&str; 4] = ["mapped", "private", "image", "unknown"];
const CAPACITY: [&str; 2] = ["not_observed", "observed"];
const PROTECTION: [&str; 3] = ["readwrite", "other", "unknown"];
const MAPPING: [&str; 11] = [
    "run_regular_reserve",
    "run_regular_commit",
    "run_pool_reserve",
    "run_pool_commit",
    "run_unknown_section",
    "no_view_at_start",
    "holes",
    "scattered",
    "registry_contended",
    "registry_poisoned",
    "mapping_changed",
];
const ROWS: usize = TYPES.len() * CAPACITY.len() * PROTECTION.len();
static ORIGIN_COUNTS: [[AtomicU64; MAPPING.len()]; ROWS] =
    [const { [const { AtomicU64::new(0) }; MAPPING.len()] }; ROWS];
// Alias registry entries for the first physical 64 KiB page of a Run:
// one, multiple, or unknown. Entries are not a unique physical-page count.
static ALIAS_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
// Post-access cross-check only: clear/marked/unknown x reserved/committed/other.
static POOL_AUDIT: [[AtomicU64; 3]; 3] = [const { [const { AtomicU64::new(0) }; 3] }; 3];
static POOL_UNCLASSIFIED: AtomicU64 = AtomicU64::new(0);
static POOL_MAPPING_CHANGED: AtomicU64 = AtomicU64::new(0);

fn note_pool_audit(at: usize, len: usize) {
    use super::pool_commit::Observation;
    let epoch = crate::watch::changes();
    if !epoch.is_multiple_of(2) {
        POOL_MAPPING_CHANGED.fetch_add(1, Relaxed);
        return;
    }
    let Some(mark) = crate::inplace::try_observe_pool_commit(at, len) else {
        POOL_UNCLASSIFIED.fetch_add(1, Relaxed);
        return;
    };
    // SAFETY: the OS writes only the supplied information struct.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: queries virtual memory into a writable local struct of matching size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    if crate::watch::changes() != epoch {
        POOL_MAPPING_CHANGED.fetch_add(1, Relaxed);
        return;
    }
    let state = if n != size_of_val(&info) || info.Type != MEM_MAPPED { 2 } else {
        match info.State { MEM_RESERVE => 0, MEM_COMMIT => 1, _ => 2 }
    };
    let mark = match mark { Observation::Clear => 0, Observation::Marked => 1, Observation::Unknown => 2 };
    POOL_AUDIT[mark][state].fetch_add(1, Relaxed);
}

pub(crate) fn origins_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_FAULT_ORIGINS").is_some_and(|v| v == "1"))
}

fn origin_row(kind: u32, protect: u32, capacity: bool) -> usize {
    let kind = match kind {
        MEM_MAPPED => 0,
        MEM_PRIVATE => 1,
        MEM_IMAGE => 2,
        _ => 3,
    };
    let protection = match protect {
        PAGE_READWRITE => 0,
        0 => 2,
        _ => 1,
    };
    (kind * CAPACITY.len() + usize::from(capacity)) * PROTECTION.len() + protection
}

fn mapping_class(cover: crate::inplace::Cover, creation: crate::inplace::SectionCreation) -> usize {
    use crate::inplace::{Cover, SectionCreation};
    match cover {
        Cover::Run(..) => match creation {
            SectionCreation::RegularReserve => 0,
            SectionCreation::RegularCommit => 1,
            SectionCreation::PoolReserve => 2,
            SectionCreation::PoolCommit => 3,
            SectionCreation::Unknown => 4,
        },
        Cover::None => 5,
        Cover::Holes => 6,
        Cover::Scattered => 7,
    }
}

fn note_origin(at: usize, len: usize, info: &MEMORY_BASIC_INFORMATION, epoch: u64) {
    let row = origin_row(
        info.Type,
        info.AllocationProtect,
        crate::capacities::observed_heap_address(at),
    );
    let class = if !epoch.is_multiple_of(2) || crate::watch::changes() != epoch {
        10
    } else {
        let observation = crate::inplace::try_observe_cover(at, len);
        if crate::watch::changes() != epoch {
            10
        } else {
            match observation {
                Ok((cover, creation, aliases)) => {
                    let class = mapping_class(cover, creation);
                    if class <= 4 {
                        let alias = match aliases {
                            Some(1) => 0,
                            Some(n) if n > 1 => 1,
                            _ => 2,
                        };
                        ALIAS_COUNTS[alias].fetch_add(1, Relaxed);
                    }
                    class
                }
                Err(crate::inplace::CoverReadError::Contended) => 8,
                Err(crate::inplace::CoverReadError::Poisoned) => 9,
            }
        }
    };
    ORIGIN_COUNTS[row][class].fetch_add(1, Relaxed);
}

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAND_FAULT_SAMPLE").is_some_and(|v| v == "1"))
}

thread_local! {
    static NEXT: Cell<u64> = const { Cell::new(0x8a5c_7d93_152b_f61e) };
}

pub(super) struct Sample {
    start: Instant,
    phase: [u64; 4],
    retries: u64,
    snapshot_failed: bool,
    first_failed: bool,
    final_take: bool,
    took: bool,
    len: usize,
}

impl Sample {
    pub(super) fn start(len: usize, took: bool) -> Option<Self> {
        if !NEXT.with(|n| {
            let mut i = n.get();
            i ^= i << 13;
            i ^= i >> 7;
            i ^= i << 17;
            n.set(i);
            i.is_multiple_of(EVERY)
        }) {
            return None;
        }
        Some(Self {
            start: Instant::now(),
            phase: [0; 4],
            retries: 0,
            snapshot_failed: false,
            first_failed: false,
            final_take: false,
            took,
            len,
        })
    }

    fn lap(&mut self, phase: usize) {
        let now = Instant::now();
        self.phase[phase] = (now - self.start).as_nanos() as u64;
        self.start = now;
    }

    pub(super) fn snapshot(&mut self, failed: bool) {
        self.snapshot_failed = failed;
        self.lap(0);
    }

    pub(super) fn first(&mut self, failed: bool) {
        self.first_failed = failed;
        self.lap(1);
    }

    pub(super) fn retry(&mut self, count: u64) {
        self.retries = count;
        self.lap(2);
    }

    pub(super) fn finish(mut self, at: usize, missing: bool, final_take: bool) {
        self.final_take = final_take;
        self.lap(3);
        let values = [
            1,
            self.len as u64,
            u64::from(self.took),
            u64::from(self.snapshot_failed),
            u64::from(self.first_failed),
            self.retries,
            u64::from(self.final_take),
            self.phase[0],
            self.phase[1],
            self.phase[2],
            self.phase[3],
            u64::from(self.len == super::PAGE),
            u64::from(at.is_multiple_of(4)),
            u64::from(self.retries > 0),
        ];
        for (counter, value) in COUNTS[usize::from(missing)].iter().zip(values) {
            counter.fetch_add(value, Relaxed);
        }
        if missing {
            // Query outside the exception handler, with no new locks held.
            let origins = origins_on();
            let epoch = if origins { crate::watch::changes() } else { 0 };
            // SAFETY: all-zero `MEMORY_BASIC_INFORMATION` is valid and overwritten by `VirtualQuery`.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the OS writes only the supplied information struct.
            let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
            let state = if n != size_of_val(&info) {
                6
            } else {
                match info.State {
                    MEM_RESERVE if crate::watch::placeholder_at(at) => 0,
                    MEM_RESERVE => 1,
                    MEM_FREE => 2,
                    MEM_COMMIT if info.Protect & PAGE_GUARD != 0 => 3,
                    MEM_COMMIT if info.Protect & PAGE_NOACCESS != 0 => 4,
                    MEM_COMMIT => 5,
                    _ => 6,
                }
            };
            STATES[state].fetch_add(1, Relaxed);
            if state == 1 && origins {
                note_origin(at, self.len, &info, epoch);
            }
        }
        if super::pool_commit::on() {
            note_pool_audit(at, self.len);
        }
    }
}

pub(super) fn log() {
    if !on() {
        return;
    }
    for (missing, counters) in COUNTS.iter().enumerate() {
        let c: [u64; FIELDS] = std::array::from_fn(|i| counters[i].swap(0, Relaxed));
        if c[0] == 0 {
            continue;
        }
        let us = |i: usize| c[i] as f64 / (c[0] as f64 * 1000.0);
        tracing::info!(
            "landing fault sample 1/{EVERY}: final_missing={missing} slices={} bytes={} take={} snapshot_failed={} first_failed={} retries={} final_take={} full_pages={} aligned={} retried={} mean_us snapshot={:.3} first={:.3} retry={:.3} final={:.3}",
            c[0],
            c[1],
            c[2],
            c[3],
            c[4],
            c[5],
            c[6],
            c[11],
            c[12],
            c[13],
            us(7),
            us(8),
            us(9),
            us(10)
        );
    }
    let s: [u64; 7] = std::array::from_fn(|i| STATES[i].swap(0, Relaxed));
    if s.iter().any(|&n| n != 0) {
        tracing::info!(
            "landing fault sample post-access state: placeholder={} reserve={} free={} guard={} noaccess={} committed_other={} unknown={}",
            s[0],
            s[1],
            s[2],
            s[3],
            s[4],
            s[5],
            s[6]
        );
    }
    if origins_on() {
        let mut total = 0u64;
        for (row, counters) in ORIGIN_COUNTS.iter().enumerate() {
            let c: [u64; MAPPING.len()] = std::array::from_fn(|i| counters[i].swap(0, Relaxed));
            let samples: u64 = c.iter().sum();
            if samples == 0 {
                continue;
            }
            total += samples;
            let kind = TYPES[row / (CAPACITY.len() * PROTECTION.len())];
            let capacity = CAPACITY[row / PROTECTION.len() % CAPACITY.len()];
            let protect = PROTECTION[row % PROTECTION.len()];
            tracing::info!(
                "landing reserve aggregate: type={kind} capacity_range={capacity} allocation_protect={protect} samples={samples} run_regular_reserve={} run_regular_commit={} run_pool_reserve={} run_pool_commit={} run_unknown_section={} no_view_at_start={} holes={} scattered={} registry_contended={} registry_poisoned={} mapping_changed={}",
                c[0],
                c[1],
                c[2],
                c[3],
                c[4],
                c[5],
                c[6],
                c[7],
                c[8],
                c[9],
                c[10],
            );
        }
        let aliases: [u64; 3] = std::array::from_fn(|i| ALIAS_COUNTS[i].swap(0, Relaxed));
        if total != 0 || aliases.iter().any(|&n| n != 0) {
            tracing::info!(
                "landing reserve aggregates post-access: samples={total} overflow=0 run_alias_entries_one={} multiple={} unknown={}; section creation mode is not page commitment; unknown is not proof of absence; observational only, independently drained counters",
                aliases[0],
                aliases[1],
                aliases[2],
            );
        }
    }
    if super::pool_commit::on() {
        let c = POOL_AUDIT.each_ref().map(|row| row.each_ref().map(|v| v.swap(0, Relaxed)));
        let unclassified = POOL_UNCLASSIFIED.swap(0, Relaxed);
        let mapping_changed = POOL_MAPPING_CHANGED.swap(0, Relaxed);
        tracing::info!("landing pool commit audit post-access: clear_reserve={} clear_commit={} clear_other={} marked_reserve={} marked_commit={} marked_other={} unknown_reserve={} unknown_commit={} unknown_other={} unclassified={unclassified} mapping_changed={mapping_changed} revoked={}; not an absence certificate, concurrent writers possible",
            c[0][0], c[0][1], c[0][2], c[1][0], c[1][1], c[1][2], c[2][0], c[2][1], c[2][2], super::pool_commit::audit_revoked());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_rows_are_exhaustive_and_disjoint() {
        let mut seen = [false; ROWS];
        for kind in [MEM_MAPPED, MEM_PRIVATE, MEM_IMAGE, 0] {
            for capacity in [false, true] {
                for protect in [PAGE_READWRITE, PAGE_NOACCESS, 0] {
                    let row = origin_row(kind, protect, capacity);
                    assert!(!seen[row]);
                    seen[row] = true;
                }
            }
        }
        assert!(seen.into_iter().all(|v| v));
    }

    #[test]
    fn mapping_classes_do_not_infer_pool_from_unregistered_runs() {
        use crate::inplace::{Cover, SectionCreation::*};
        assert_eq!(mapping_class(Cover::Run(1, 0), RegularReserve), 0);
        assert_eq!(mapping_class(Cover::Run(2, 4096), RegularCommit), 1);
        assert_eq!(mapping_class(Cover::Run(3, 0), PoolReserve), 2);
        assert_eq!(mapping_class(Cover::Run(4, 0), PoolCommit), 3);
        assert_eq!(mapping_class(Cover::Run(5, 0), Unknown), 4);
        assert_eq!(mapping_class(Cover::None, Unknown), 5);
        assert_eq!(mapping_class(Cover::Holes, Unknown), 6);
        assert_eq!(mapping_class(Cover::Scattered, Unknown), 7);
    }
}
