//! The once-a-second sweep (`super::sweep`) on a thread of its own.
//!
//! `VICTORY_SWEEP_WORKER=1` (off by default; live with `VICTORY_AB`): the
//! whole sweep (all six parts of `sweep_part`, in their order) runs on a thread
//! of its own, and the submitting thread posts it and goes on. Off: the line
//! runs them between two submissions. In the flight poles of run
//! fl4-1203-1203-0145 the part "idle host textures" alone was the longest span
//! of the presenting thread in 13 of 124 seconds (118 ms, 10.4 at most),
//! "residency and idle lists" 55.5 ms once and "the pools' room" 23.4 ms once;
//! each lands in one frame a second, in the tail of the frame times.
//!
//! Why it is exact: the parts only let go of what the tables hold alone
//! (`Arc::strong_count` and the object's COM count, under the table's or the
//! copy's own lock, as when a title thread records beside the sweep: the six
//! list threads already race it that way), and let go through `retire`, which
//! keeps the object until the submissions begun or queued by then have
//! finished; what a submission has in its lists is held by them and stays.
//! Nothing is moved or sent to the card, so no byte of the title moves
//! differently (rules 1 to 3 of AGENTS.md are not touched). A sweep still at
//! work when the next second's comes is not run twice: that second's is left
//! out (counted in the stats line "sweep worker"). The texture part needs the
//! line when `VICTORY_POOL_RELOCATE` or `VICTORY_SWEEP_SLOT_SHOWN` is on
//! (they move or touch slots a submission may be using), and then the whole
//! sweep stays on it.
//!
//! An earlier form (`VICTORY_SWEEP_ASIDE`, parts 4 to 6 only) was flipped
//! together with two other switches from the start of a run and the title's
//! watchdog fired in loading; which of the three did it was not found, and it
//! was not run alone. Not run in the title yet.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Whether the sweep goes to the worker.
pub(super) fn on() -> bool {
    crate::toggled_off!("VICTORY_SWEEP_WORKER")
}

/// Sweeps run, microseconds of them, the longest, and those left out.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static BUSY: AtomicBool = AtomicBool::new(false);

/// A panicking sweep must not leave `BUSY` true forever: `post` would then
/// report success without a worker, and idle memory would never be reclaimed.
struct ClearBusy;
impl Drop for ClearBusy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// Whether the sweep can run on `victory-sweep` without stopping the line.
pub(super) fn can_post() -> bool {
    on() && crate::pool::relocate_line() == 0
}

/// Posts a sweep to the sweep thread. `false`: not taken, run it on this one.
pub(super) fn post() -> bool {
    static TX: OnceLock<Option<Mutex<std::sync::mpsc::Sender<()>>>> = OnceLock::new();
    // `relocate_line` moves textures between pool blocks and needs the
    // submitting thread; `let_go_free_slots` locks its own stripe and retires
    // old resources safely from the sweep thread.
    if !can_post() {
        return false;
    }
    let Some(tx) = TX.get_or_init(start) else {
        return false;
    };
    if BUSY.swap(true, Ordering::AcqRel) {
        STATS[3].fetch_add(1, Ordering::Relaxed);
        return true;
    }
    if tx.lock().unwrap_or_else(|e| e.into_inner()).send(()).is_err() {
        BUSY.store(false, Ordering::Release);
        return false;
    }
    true
}

fn start() -> Option<Mutex<std::sync::mpsc::Sender<()>>> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("victory-sweep".into())
        .spawn(move || {
            // Nothing waits for it.
            crate::cores::register_off_chain_thread();
            for () in rx {
                let _clear_busy = ClearBusy;
                let began = std::time::Instant::now();
                for step in 1..=6 {
                    super::sweep_part(step);
                }
                let us = began.elapsed().as_micros() as u64;
                let runs = STATS[0].fetch_add(1, Ordering::Relaxed) + 1;
                STATS[1].fetch_add(us, Ordering::Relaxed);
                STATS[2].fetch_max(us, Ordering::Relaxed);
                if runs.is_multiple_of(30) {
                    tracing::info!(
                        "sweep worker (VICTORY_SWEEP_WORKER), since the start: {runs} sweeps off the submitting thread, {:.2} ms each, the longest {:.1}; {} seconds' sweeps left out as the last was still at work",
                        STATS[1].load(Ordering::Relaxed) as f64 / 1e3 / runs as f64,
                        STATS[2].load(Ordering::Relaxed) as f64 / 1e3,
                        STATS[3].load(Ordering::Relaxed)
                    );
                }
            }
        })
        .ok()?;
    Some(Mutex::new(tx))
}
