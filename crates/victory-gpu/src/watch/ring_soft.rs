//! The soft ring of blocks that rest after a write, and the first write to a
//! guarded block (`opened_for_writing`, `open_faulted`).
//! Runs on the thread that faulted and on the submit thread (ring close).
//! Guards rule 1. Neighbours: `block_state`, `guard_book`, `install_hook`.

use super::*;

/// Blocks of the chunk area that are guarded in the books alone (`VICTORY_NATIVE_RING=2`): no call made them
/// read-only, so none is made to open them.
pub(super) static RING_SOFT: Bits = Bits::new();

/// Whether stage 2 is live now: armed and not given up, and (with `VICTORY_RING_LIVE` named in `VICTORY_AB`,
/// `VICTORY_RING_LIVE=1`) in a phase where it is on. Without that variable it is live for the whole run.
pub(crate) fn ring_on() -> bool {
    victory_core::ring::active() && ring_live()
}

pub(super) fn ring_live() -> bool {
    static NAMED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*NAMED.get_or_init(|| std::env::var_os("VICTORY_RING_LIVE").is_some()) || crate::toggled_off!("VICTORY_RING_LIVE")
}

/// The title thread closes a list (stage 2): notes what it wrote, or, when an A/B phase turned the ring off, gives
/// the blocks guarded in the books alone back to the guards once.
pub(crate) fn ring_close() {
    static WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !victory_core::ring::active() {
        return;
    }
    if ring_live() {
        WAS.store(true, std::sync::atomic::Ordering::Relaxed);
        ring_noted(&victory_core::ring::closed());
    } else if WAS.swap(false, std::sync::atomic::Ordering::Relaxed) {
        ring_off();
    }
}

/// `VICTORY_NATIVE_RING=2`: the title thread closed a list; `ranges` are what it wrote since its last close
/// (the oracle's word). The blocks are opened as by a fault, and noted written: the copy of the list's
/// submission takes them. Called on the title's thread, before the list is handed on.
pub(crate) fn ring_noted(ranges: &[(usize, usize)]) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| victory_core::ring::set_check(crate::shadow::Shadow::ring_judge));
    let mut last = usize::MAX;
    for &(from, to) in ranges {
        // `VICTORY_NATIVE_R2`: the part inside the card's heap has no host copy to take and no guard to open.
        let parts = if crate::native_r2::owns_range(from, to.saturating_sub(from)) {
            crate::native_r2::outside(from, to.saturating_sub(from)).map(|(at, len)| (at, at + len))
        } else {
            [(from, to), (0, 0), (0, 0)]
        };
        for (from, to) in parts {
            for block in from / BLOCK..to.div_ceil(BLOCK) {
                if block != last {
                    open_faulted_work(block * BLOCK, true);
                    last = block;
                }
            }
        }
    }
}

/// The ring is given up: the blocks guarded in the books alone are opened (and so copied at the next asking), and
/// guarded for real from the next guarding on.
pub(crate) fn ring_off() {
    let g = guards();
    let Some((lo, hi)) = victory_core::ring::area() else { return };
    for block in lo / BLOCK..hi.div_ceil(BLOCK) {
        if RING_SOFT.any(block, block + 1) {
            RING_SOFT.clear(block);
            PROTECTED.clear(block);
            g.protected.remove(block);
            g.clean.remove(block);
            unpublish(block);
            g.opened(block);
        }
    }
}

/// `VICTORY_TABLE_RING_OPEN=0` (on unless 0; read here and at `Guards::rests`): the title's ring of descriptor tables
/// (`victory_core::r2gap`, the gap in front of R2) is written without write faults. The layer hands that memory out
/// itself, so it need not learn of the writes by trapping them: when the ring comes into a block, that block and the
/// next are opened before a table in them is written ([`ring_open`]), and neither is guarded while the ring hands
/// out of the first. Both are only the conservative answer of the write watch: an open block is told as written at every
/// asking, to the heap's records round and to the buffer copies alike, until it is guarded again, and from then a
/// write faults as before.
///
/// Why: each block of the ring is written once a turn by all the recording threads at once, and each block had been
/// guarded since the turn before: 45 faults a frame on the records' guard and 16 on the buffer copy's, 15 ms of the
/// recording threads, 12 of them in threads that faulted on a block another opened (run set1224-1224-1110).
///
/// Hops: the block being filled, the one ahead of it and those that still rest after their opening are told as
/// written, so each asking compares and copies them again (the two kept open: 128 KiB an asking at most). The heap's
/// own copy asks and copies none of the ring: its buffer has no tile there (`Shadow::refreshed_from`).
pub(crate) fn open_table_ring() {
    victory_core::r2gap::set_opener(ring_open);
}

const _: () = assert!(victory_core::r2gap::OPEN_BLOCK == BLOCK);

/// Opens what is guarded of `[from, to)`, which the title is about to write (its recording thread, in its table
/// allocation). No fault: the port 6 line tells its openings and their time apart from the faults' (a claim's wait
/// in here is in no fault's record).
fn ring_open(from: usize, to: usize) {
    if !crate::toggled!("VICTORY_TABLE_RING_OPEN") || !PROTECTED.any(from / BLOCK, to.div_ceil(BLOCK)) {
        return;
    }
    let _span = crate::timeline::span("the table ring's blocks opened");
    let began = std::time::Instant::now();
    for block in from / BLOCK..to.div_ceil(BLOCK) {
        if PROTECTED.any(block, block + 1) && open_faulted_work(block * BLOCK, false).0 != 0 {
            PORT6.ring_opened.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    PORT6.ring_open_ns.fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// The title is about to write block by block around `at`: as by a fault.
pub(crate) fn opened_for_writing(at: usize) {
    open_faulted(at);
}

/// Opens the guarded block at `at` for a write of the title's that faulted
/// there (or is about to be made), and notes it opened: how many blocks were
/// opened (0: it was not guarded, or another thread opened it first), and how
/// long the guards' lock was waited for.
///
/// With renderer port #6 the lock is taken shared and the claims of the block
/// and of its page's other views are waited for, in order: the block's state
/// is changed by nobody else meanwhile, and other faults go on beside this.
pub(super) fn open_faulted(at: usize) -> (usize, std::time::Duration) {
    #[cfg(feature = "diagnostics")]
    {
        let began = std::time::Instant::now();
        let r = open_faulted_work(at, true);
        crate::origin::fault(at, began.elapsed().as_nanos() as u64);
        r
    }
    #[cfg(not(feature = "diagnostics"))]
    open_faulted_work(at, true)
}

/// [`open_faulted`] without its book entry. `fault`: whether a write is being served, which the port 6 line counts
/// among the faults and their waits (not the ring's openings ahead of the title).
pub(super) fn open_faulted_work(at: usize, fault: bool) -> (usize, std::time::Duration) {
    let block = at / BLOCK;
    let began = std::time::Instant::now();
    if !port_guard() {
        let g = guards();
        let waited = began.elapsed();
        let opened = open(&g, at, at + 1);
        if opened != 0 {
            g.opened(block);
        }
        return (opened, waited);
    }
    let g = guards_shared();
    let waited = began.elapsed();
    if fault {
        PORT6.fault_wait_ns.fetch_add(waited.as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
    let mut views: Vec<usize> = vec![block];
    loop {
        let _claims = Claims::wait_for(&views);
        if !g.protected.contains(block) {
            return (0, waited);
        }
        let given = if g.aliased.contains(block) {
            // (The views as the table has them now, as `open` looks them up;
            // a view mapped after this opens what is guarded of the page
            // again, holding the lock alone: `views_mapped`.)
            let mut now: Vec<usize> = crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect();
            now.push(block);
            now.sort_unstable();
            now.dedup();
            if now.iter().any(|b| views.binary_search(b).is_err()) {
                // Their claims too, in order: again.
                views = now;
                continue;
            }
            Some(now)
        } else {
            None
        };
        let opened = open_given(&g, at, at + 1, given.as_deref());
        if opened != 0 {
            g.opened(block);
            if fault {
                PORT6.faults.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        return (opened, waited);
    }
}
