//! The title's descriptor heap as it is written, through the layer's own paths: tables handed out of the ring by
//! `victory_core::r2gap` at the title's own entry, records beside it, several threads on neighbouring slots of the
//! same blocks, the ring turning; lists closed and submitted while the records round (`Tracked::take`, also between
//! submissions, too early) and a buffer copy of the ring take what was written. At each submission every record of
//! its lists is in both copies: a write the watch missed is a stale descriptor on the card.
//!
//! The measurement, with the thread time the recorders spend writing and the faults, before and after:
//! `cargo test --profile quick -p victory-gpu --lib -- --ignored --nocapture table_ring_cost`, and again with
//! `VICTORY_TABLE_RING_OPEN=0`.
#![allow(clippy::undocumented_unsafe_blocks)]

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};
use victory_core::r2gap;

const RECORDERS: usize = 5;
/// The records beside the ring, and the ring (16 slabs of 1 MiB).
const BESIDE_BYTES: usize = 4 << 20;
const RING_BYTES: usize = 16 << 20;
const SIZE: usize = BESIDE_BYTES + RING_BYTES;
const RECORD: usize = 32;
static INC: u32 = RECORD as u32;
const LISTS: usize = 2;

/// Lists handed to the submitting thread and lists it has finished, since the process began (the ring keeps its
/// stamps from one run to the next).
static SENT: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
/// Write faults in the heap of the run under way: beside the ring, and in it.
static FAULT_AT: AtomicUsize = AtomicUsize::new(0);
static FAULTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

extern "win64" fn spare(_: usize, _: u32, _: u32) -> usize {
    static SPARE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SPARE.get_or_init(|| Box::leak(vec![0u8; 1 << 16].into_boxed_slice()).as_mut_ptr() as usize)
}

unsafe extern "system" fn count_faults(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes the exception being dispatched.
    let r = unsafe { &*(*info).ExceptionRecord };
    let from = FAULT_AT.load(SeqCst);
    if r.ExceptionCode == windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION
        && r.NumberParameters >= 2
        && from != 0
        && r.ExceptionInformation[1].wrapping_sub(from) < SIZE
    {
        FAULTS[usize::from(r.ExceptionInformation[1] - from >= BESIDE_BYTES)].fetch_add(1, SeqCst);
    }
    windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_CONTINUE_SEARCH
}

/// The player's settings of the watch, on this thread.
fn as_played(rest: Duration) {
    PORT_GUARD_IN_TEST.set(true);
    PORT_JOURNAL_IN_TEST.set(true);
    bits::CLAIM_PARK_IN_TEST.set(true);
    REST_IN_TEST.set(rest);
}

/// A closed list: its tables `(address, records, stamp)` and the records it wrote beside the ring `(slot, stamp)`.
struct List {
    tables: Vec<(usize, u32, u64)>,
    beside: Vec<(usize, u64)>,
}

fn stamp_of(stamp: u64, record: u32) -> [u64; 4] {
    [stamp, u64::from(record), !stamp, stamp.wrapping_mul(0x9e37_79b9_7f4a_7c15)]
}

/// Takes what was written of `[from, from + bytes)` into the copy, as the records round and a buffer refresh do.
fn take(tracked: &Tracked, copy: &mut [u64], from: usize, bytes: usize) {
    for (at, to) in tracked.take(from, from + bytes) {
        for word in (at..to).step_by(8) {
            // SAFETY: a word of the view the run maps.
            copy[(word - from) / 8] = unsafe { (word as *const u64).read_volatile() };
        }
    }
}

#[derive(Default)]
struct Report {
    tables: u64,
    /// Beside the ring, and in it.
    faults: [u64; 2],
    /// Nanoseconds the recorders spent allocating and writing, all of them.
    writing: u64,
    wall: Duration,
    /// Records of a submitted list that a copy did not have.
    missed: u64,
    spare: u64,
}

/// `frames` presents of `tables` tables a list; `work` spins of the recording between two tables; `busy` threads
/// beside that keep processors taken.
fn run(frames: usize, tables: usize, work: Duration, busy: usize, rest: Duration) -> Report {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: a view of a section of our own.
    let (section, base) = unsafe {
        let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
        let base = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
        assert!(base != 0 && base.is_multiple_of(BLOCK));
        title_memory_remapped(base, SIZE);
        crate::inplace::title_memory_view(base, SIZE, section as usize, 0);
        (section as usize, base)
    };
    let ring = base + BESIDE_BYTES;
    as_played(rest);
    let records = track(base, SIZE, true).expect("a view");
    let buffer = track(ring, RING_BYTES, true).expect("a view");
    FAULT_AT.store(base, SeqCst);
    FAULTS.iter().for_each(|f| f.store(0, SeqCst));
    // SAFETY: a handler that only counts; ahead of the guards' own, and taken away below.
    let counting = unsafe { AddVectoredExceptionHandler(1, Some(count_faults)) };
    let fell = r2gap::busy().1;
    r2gap::arm_for_check(ring, base + SIZE, &INC, spare);
    r2gap::set_finished(|| DONE.load(SeqCst));
    open_table_ring();
    let copies = Mutex::new((vec![0u64; SIZE / 8], vec![0u64; RING_BYTES / 8]));
    let (send, lists) = mpsc::channel::<List>();
    let frame = Barrier::new(RECORDERS);
    let stop = AtomicBool::new(false);
    let (writing, missed, made) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let began = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..busy {
            s.spawn(|| {
                let mut v = vec![0u64; 1 << 17];
                while !stop.load(SeqCst) {
                    for x in v.iter_mut().step_by(8) {
                        *x = x.wrapping_add(1);
                    }
                }
            });
        }
        // The submitting thread: the round and the buffer's taking, then every record of the list is looked at.
        let submit = s.spawn(|| {
            as_played(rest);
            for list in lists {
                let mut c = copies.lock().unwrap_or_else(|e| e.into_inner());
                take(&records, &mut c.0, base, SIZE);
                take(&buffer, &mut c.1, ring, RING_BYTES);
                for (at, n, stamp) in list.tables {
                    // (A table of the spare memory is no part of the heap.)
                    if at < ring || at >= base + SIZE {
                        continue;
                    }
                    for i in 0..n {
                        let at = at + i as usize * RECORD;
                        let want = stamp_of(stamp, i);
                        let got = |copy: &[u64], from: usize| copy[(at - from) / 8..][..4] == want;
                        if !got(&c.0, base) || !got(&c.1, ring) {
                            missed.fetch_add(1, SeqCst);
                        }
                    }
                }
                for (slot, stamp) in list.beside {
                    // (Its thread may have written the slot again since; never an older word.)
                    if c.0[slot * RECORD / 8] < stamp {
                        missed.fetch_add(1, SeqCst);
                    }
                }
                drop(c);
                DONE.fetch_add(1, SeqCst);
            }
        });
        // Rounds between submissions, reading what may not be written yet (`VICTORY_HEAP_SYNC_EARLY`).
        let early = s.spawn(|| {
            as_played(rest);
            while !stop.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
                let mut c = copies.lock().unwrap_or_else(|e| e.into_inner());
                take(&records, &mut c.0, base, SIZE);
            }
        });
        let recorders: Vec<_> = (0..RECORDERS)
            .map(|t| {
                let (send, frame, writing, made) = (send.clone(), &frame, &writing, &made);
                s.spawn(move || {
                    as_played(rest);
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = move |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    let mut stamp = (t as u64 + 1) << 48;
                    let mut spent = 0u64;
                    for _ in 0..frames {
                        for _ in 0..LISTS {
                            let mut list = List { tables: Vec::with_capacity(tables), beside: Vec::new() };
                            for k in 0..tables {
                                let n = 1 + next(14) as u32;
                                stamp += 1;
                                let began = Instant::now();
                                let mut at = 0u64;
                                // SAFETY: a local out pointer; the ring is armed.
                                unsafe { r2gap::tables(0, &raw mut at, n) };
                                for i in 0..n {
                                    for (w, v) in stamp_of(stamp, i).into_iter().enumerate() {
                                        // SAFETY: the table just handed out.
                                        unsafe { ((at as usize + i as usize * RECORD + w * 8) as *mut u64).write_volatile(v) };
                                    }
                                }
                                // A record beside the ring now and then: a slot of this thread's, between the others'.
                                if k % 256 == 0 {
                                    let slot = next(BESIDE_BYTES / RECORD / RECORDERS) * RECORDERS + t;
                                    // SAFETY: a slot of the view below the ring.
                                    unsafe { ((base + slot * RECORD) as *mut u64).write_volatile(stamp) };
                                    list.beside.push((slot, stamp));
                                }
                                spent += began.elapsed().as_nanos() as u64;
                                list.tables.push((at as usize, n, stamp));
                                let until = Instant::now() + work;
                                while Instant::now() < until {
                                    std::hint::spin_loop();
                                }
                            }
                            made.fetch_add(tables as u64, SeqCst);
                            SENT.fetch_add(1, SeqCst);
                            send.send(list).expect("the submitting thread");
                        }
                        if frame.wait().is_leader() {
                            r2gap::tick(SENT.load(SeqCst));
                        }
                        frame.wait();
                    }
                    writing.fetch_add(spent, SeqCst);
                })
            })
            .collect();
        drop(send);
        let ended: Vec<_> = recorders.into_iter().map(std::thread::ScopedJoinHandle::join).collect();
        let submitted = submit.join();
        stop.store(true, SeqCst);
        let early = early.join();
        assert!(ended.iter().all(Result::is_ok) && submitted.is_ok() && early.is_ok());
    });
    let wall = began.elapsed();
    r2gap::disarm_after_check();
    // SAFETY: the handler added above.
    unsafe { RemoveVectoredExceptionHandler(counting) };
    FAULT_AT.store(0, SeqCst);
    title_memory_remapped(base, SIZE);
    // SAFETY: the view and the section made above.
    unsafe {
        UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut _ });
        CloseHandle(section as *mut std::ffi::c_void);
    }
    Report {
        tables: made.load(SeqCst),
        faults: std::array::from_fn(|i| FAULTS[i].load(SeqCst)),
        writing: writing.load(SeqCst),
        wall,
        missed: missed.load(SeqCst),
        spare: r2gap::busy().1 - fell,
    }
}

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, RemoveVectoredExceptionHandler};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};

/// With the ring's blocks left open, no record of a submitted list is missed: with
/// blocks guarded again at once (the most faults) and with the rest after a write as played.
#[test]
fn every_record_of_a_submitted_list_is_in_the_copies() {
    for rest in [Duration::ZERO, Duration::from_micros(3000)] {
        let r = run(24, 600, Duration::ZERO, 0, rest);
        assert_eq!(r.missed, 0, "rest {rest:?}: of {} tables", r.tables);
        assert_eq!(r.tables, (24 * RECORDERS * LISTS * 600) as u64);
    }
}

#[test]
#[ignore = "a measurement"]
fn table_ring_cost() {
    let frames = 100;
    // 12,000 tables of some 240 bytes a frame, as the run's 10,800 to 15,100 and 2.5 to 3.1 MB.
    let work = Duration::from_nanos(4000);
    let busy: usize = std::env::var("TABLEBENCH_BUSY").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let open = std::env::var("VICTORY_TABLE_RING_OPEN").unwrap_or_default() != "0";
    let r = run(frames, 1200, work, busy, Duration::from_micros(3000));
    let per = |n: u64| n as f64 / frames as f64;
    eprintln!(
        "TABLEBENCH ring open {open}, {busy} busy threads: per frame {:.0} tables, {:.1} write faults in the ring and {:.1} beside it, {:.2} thread ms \
         allocating and writing, frame {:.2} ms; missed {}, tables from the spare allocator {}",
        per(r.tables),
        per(r.faults[1]),
        per(r.faults[0]),
        per(r.writing) / 1e6,
        r.wall.as_secs_f64() * 1000.0 / frames as f64,
        r.missed,
        r.spare,
    );
    assert_eq!(r.missed, 0);
}
