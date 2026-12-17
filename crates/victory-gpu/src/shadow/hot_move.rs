//! Moving hot copies to the card side: the switches, counters and the
//! `rebalance_hot` pass, and `memory()`, the totals the stats line prints.
//! Runs on the submit thread once per frame. Guards rule 3 for copies the
//! shaders read most. Neighbours: `card_room`, `card_side`, `host::hot`.

use super::*;

/// Whether windows of title memory are given card sides by how much shaders
/// read them (`VICTORY_HOT_ON_CARD=1`; off by default, and with it unset
/// nothing here runs: no ask is counted and no window is moved). Live with
/// `VICTORY_AB` (diagnostics builds).
///
/// Where the bytes are: a window is title memory copied into a buffer in the
/// PC's memory (the CPU's side); with a card side the card has a second
/// buffer that shaders read, kept current by the same send as any card copy
/// (`card_dirty`). Without one every vertex, index or constant a draw takes
/// from it crosses the bus (190-250 MB a frame in the player build). The room
/// for card sides is [`window_card_most`] (1,024 MiB on an 11 GB card):
/// windows made first took it, 1 GB more of windows had none. This takes the
/// room from windows that are read little and gives it to windows that are
/// read most per byte ([`crate::hot`]). The cap is not raised.
///
/// How a swap goes, once a second (the sweep, [`let_go_idle`], on the thread
/// that submits), a few windows a look:
/// 1. the new window is made like any window ([`new_window`]: its CPU side from
///    the pool, its card side from [`window_room_for`], which is told the
///    bytes the swap takes from other windows, so that the cap is held against
///    what is left after it and the budget line is the 97 hundredths of the
///    card and never more);
/// 2. under the table's write lock, the window it replaces and each window
///    that gives the room are looked at again: only if the table alone holds
///    each (no list that recorded it, no slot that views it, nobody holding
///    it for a submission) and none was ever declared written by shaders, the
///    new window takes its place and the victims leave the table; otherwise
///    nothing changes and the new one is dropped;
/// 3. the victims are let go through `host::retire` like any copy, which drops
///    them `host::bury_lag` submissions later; their bytes are counted in
///    [`HOT_PENDING`] until then, are not held against the cap (they are not
///    room anyone can use) and bound the looks (`HOT_PENDING_MOST`): at most
///    that many bytes are on the card beyond the cap at any time.
///
/// What a swap costs in bytes: the new window starts as any new window does,
/// its CPU side zeros and its pages copied from title memory when a list asks
/// for them (what a window of this table cost to make, no more), sent up whole
/// once (the extra send, counted in [`hot_line`]); from then on only what the
/// title changes goes up (`CARD_STATS`). Nothing is copied from the old window.
/// A window that loses its card side is made again when asked for, from title
/// memory, by the ordinary path.
pub(super) fn hot_on() -> bool {
    crate::asked_for!("VICTORY_HOT_ON_CARD")
}

/// Windows given a card side, bytes sent up for them whole, windows that lost
/// theirs and their bytes, since the last frame line.
pub(super) static HOT_MOVES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// At the last look: the bytes a second that shaders asked of windows with a
/// card side, and without one.
pub(super) static HOT_READ: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Bytes of card sides let go by swaps and not dropped yet (they leave
/// [`WINDOW_CARD_BYTES`] when the copies drop, `host::bury_lag` submissions
/// after). Beyond the cap while they last; bounded by `HOT_PENDING_MOST`.
pub(super) static HOT_PENDING: AtomicU64 = AtomicU64::new(0);
pub(super) const HOT_PENDING_MOST: u64 = 128 << 20;
/// Looks to skip after a window could not be given a card side, so that no
/// D3D12 buffer is made and dropped on every look.
pub(super) static HOT_PAUSE: AtomicU64 = AtomicU64::new(0);
pub(super) const HOT_PAUSE_LOOKS: u64 = 8;
/// Looks a window must have been seen at before it may move either way (a
/// window just made, or just moved, has no heat yet), the bytes of card sides
/// made at one look, and the time the makings may take on the submitting
/// thread.
pub(super) const HOT_MIN_AGE: u64 = 8;
pub(super) const HOT_MOVE_MOST: u64 = 32 << 20;
pub(super) const HOT_MOVE_TIME: std::time::Duration = std::time::Duration::from_millis(2);

/// For the frame line, when [`hot_on`]: what the last looks moved (per
/// frame, `frames` since the last line) and what they saw shaders ask.
pub(crate) fn hot_line(frames: f64) -> Option<String> {
    if !hot_on() {
        return None;
    }
    let [made, sent, lost, freed] = HOT_MOVES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    let [on_card, off_card, churn] = HOT_READ.each_ref().map(|n| n.load(Ordering::Relaxed));
    let [arc, buffer, other] = HOT_HELD.each_ref().map(|n| n.load(Ordering::Relaxed));
    let [refused, dropped] = HOT_REFUSED.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    Some(format!(
        "windows by what shaders read (VICTORY_HOT_ON_CARD): per frame {:.3} given a card side ({:.2} MB sent whole, the \
         extra send), {:.3} lost theirs ({:.2} MB); asked of windows in the last second: {} MB with a card side, {} MB \
         without; {} MB rewritten by the title (charged twice against a card side); windows read without a card \
         side that could not move: {arc} held by a list's copy, {buffer} by a slot or list's buffer, {other} by \
         shaders' writes; swaps refused for room {refused}, dropped before or at the recheck {dropped}; {} MB of \
         let-go card sides not dropped yet",
        made as f64 / frames,
        sent as f64 / 1e6 / frames,
        lost as f64 / frames,
        freed as f64 / 1e6 / frames,
        on_card >> 20,
        off_card >> 20,
        churn >> 20,
        HOT_PENDING.load(Ordering::Relaxed) >> 20
    ))
}

/// Whether a window may change its copy now: the table alone holds it (the
/// count of the `Arc` in the table is the caller's, so that it is read under
/// the lock that hands copies out), no slot views its buffer and no list keeps
/// it ([`let_go_idle`] lets go of a window by the same two counts), and
/// shaders never wrote it (their changes would be lost with the copy).
/// Where it is not, says which count held it (1 a list or pass holds the
/// `Arc`, 2 a slot or list holds the buffer, 3 shaders write it), for
/// [`HOT_HELD`]. A window asked for every frame is nearly always held by a
/// list not yet reset; the counts say how often. It is not let past on that
/// account: a slot that shows the old buffer reads it with no refresh once
/// the table names another copy, and the buffer's count does not tell a slot
/// from a list.
pub(super) fn hot_held(shadow: &Arc<Shadow>) -> Option<usize> {
    if !(shadow.window && shadow.place.is_none() && !shadow.mapped && !shadow.arena)
        || shadow.written.load(Ordering::Relaxed)
    {
        return Some(3);
    }
    if Arc::strong_count(shadow) != 1 {
        return Some(1);
    }
    if crate::host::references(&shadow.buffer) != 1 {
        return Some(2);
    }
    None
}

pub(super) fn hot_movable(shadow: &Arc<Shadow>) -> bool {
    hot_held(shadow).is_none()
}

/// At the last look: windows that read something and had no card side but
/// were held by a list's `Arc`, by a buffer count (slot or list), or were
/// shaders' targets, so that no swap could take them.
pub(super) static HOT_HELD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Swaps refused for room (or a failed buffer), and dropped before or at the
/// recheck, since the last frame line.
pub(super) static HOT_REFUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// One look at the windows (once a second, from [`let_go_idle`], on the thread
/// that submits): ranks them by the bytes shaders asked of each
/// ([`crate::hot`]) and exchanges a few card sides. The bytes asked of each
/// window since the last look are smoothed (3 parts old, 1 new); what is asked
/// is an upper bound of what a draw reads (no counter says what a draw reads
/// of a bound range).
pub(super) fn rebalance_hot() {
    let mut held = [0u64; 3];
    let windows: Vec<crate::hot::Window> = {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .filter(|(_, s)| s.window && s.place.is_none() && !s.mapped && !s.arena)
            .map(|(&key, s)| {
                let asked = s.hot[0].swap(0, Ordering::Relaxed);
                let old = s.hot[1].load(Ordering::Relaxed);
                let heat = (old.saturating_mul(3) / 4).saturating_add(asked / 4);
                s.hot[1].store(heat, Ordering::Relaxed);
                let age = s.hot[2].fetch_add(1, Ordering::Relaxed).saturating_add(1);
                let rewritten = s.hot[3].swap(0, Ordering::Relaxed);
                let churn = (s.hot[4].load(Ordering::Relaxed).saturating_mul(3) / 4).saturating_add(rewritten / 4);
                s.hot[4].store(churn, Ordering::Relaxed);
                if heat > 0
                    && s.card.is_none()
                    && age >= HOT_MIN_AGE
                    && let Some(why) = hot_held(s)
                {
                    held[why - 1] += 1;
                }
                crate::hot::Window {
                    key,
                    size: s.len,
                    score: heat,
                    churn,
                    carded: s.card.is_some() && !s.hot_gone.load(Ordering::Relaxed),
                    // Rechecked under the write lock before anything moves.
                    movable: age >= HOT_MIN_AGE && hot_movable(s),
                }
            })
            .collect()
    };
    let read = |carded: bool| windows.iter().filter(|w| w.carded == carded).map(|w| w.score).sum::<u64>();
    HOT_READ[0].store(read(true), Ordering::Relaxed);
    HOT_READ[1].store(read(false), Ordering::Relaxed);
    HOT_READ[2].store(windows.iter().map(|w| w.churn).sum::<u64>(), Ordering::Relaxed);
    for (n, held) in HOT_HELD.iter().zip(held) {
        n.store(held, Ordering::Relaxed);
    }
    if HOT_PAUSE.load(Ordering::Relaxed) > 0 {
        HOT_PAUSE.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let pending = HOT_PENDING.load(Ordering::Relaxed);
    if pending >= HOT_PENDING_MOST {
        return;
    }
    // What the cap is held against: the card sides in the table, as the room
    // test counts them.
    let live = window_counted().saturating_sub(pending);
    let plan = crate::hot::plan(&windows, window_card_most(), live, HOT_MOVE_MOST);
    let began = std::time::Instant::now();
    let mut made_any = false;
    let mut failed = false;
    for swap in plan.swaps {
        if began.elapsed() > HOT_MOVE_TIME || HOT_PENDING.load(Ordering::Relaxed) >= HOT_PENDING_MOST {
            break;
        }
        let (start, len) = swap.promote;
        // Looked at under the read lock before anything is made: a window
        // that is held already is not built for (a piece of up to 32 MB, sent
        // whole).
        {
            let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
            if !map.get(&(start, len)).is_some_and(|o| o.card.is_none() && hot_movable(o)) {
                HOT_REFUSED[1].fetch_add(1, Ordering::Relaxed);
                continue;
            }
        }
        // Made outside the table's lock (it creates D3D12 buffers), with the
        // credit the victims give and the room the plan found free; the room
        // test refuses it if the card or the cap has no room. A refusal is
        // for this swap only (later ones may carry more room); looks pause
        // below when none of them could be made.
        HOT_MAKING.with(|m| m.set(Some((swap.credit, swap.spare))));
        let made = new_window(start, len, true);
        HOT_MAKING.with(|m| m.set(None));
        let Some(made) = made else {
            HOT_REFUSED[0].fetch_add(1, Ordering::Relaxed);
            failed = true;
            continue;
        };
        made_any = true;
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        // Everything is looked at again under the write lock: a list or a
        // slot that took a copy since the plan was made keeps it where it is,
        // and then nothing changes (the old copy goes on being read and
        // refreshed, and the new one is dropped).
        let old_free = map.get(&(start, len)).is_some_and(|o| o.card.is_none() && hot_movable(o));
        let victims: Vec<(u64, u64)> = swap
            .victims
            .iter()
            .copied()
            .filter(|key| map.get(key).is_some_and(|v| v.card.is_some() && hot_movable(v)))
            .collect();
        let freed: u64 = victims.iter().filter_map(|key| map.get(key)).map(|v| v.len).sum();
        // The cap, with the new card side counted already, against the card
        // sides that are left in the table.
        let fits = window_counted().saturating_sub(HOT_PENDING.load(Ordering::Relaxed) + freed) <= window_card_most();
        if !old_free || !fits {
            drop(map);
            // A piece no list or table ever held, made on this thread: it
            // goes at once (a queued drop would keep its bytes counted in the
            // cap for `bury_lag` submissions), and the looks pause, as the
            // same plan would be made again.
            drop(made);
            HOT_REFUSED[1].fetch_add(1, Ordering::Relaxed);
            HOT_PAUSE.store(HOT_PAUSE_LOOKS, Ordering::Relaxed);
            break;
        }
        let gone: Vec<Arc<Shadow>> = victims.iter().filter_map(|key| map.remove(key)).collect();
        // The heat goes with the window; its age starts again, so that it
        // does not lose its card side at the next look.
        if let Some(old) = map.get(&(start, len)) {
            made.hot[1].store(old.hot[1].load(Ordering::Relaxed), Ordering::Relaxed);
            made.used.store(old.used.load(Ordering::Relaxed), Ordering::Relaxed);
            made.asked[0].store(old.asked[0].load(Ordering::Relaxed), Ordering::Relaxed);
            made.asked[1].store(old.asked[1].load(Ordering::Relaxed), Ordering::Relaxed);
            made.unsized_asks.store(old.unsized_asks.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        let old = map.insert((start, len), made);
        LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst);
        drop(map);
        HOT_MOVES[0].fetch_add(1, Ordering::Relaxed);
        HOT_MOVES[1].fetch_add(len, Ordering::Relaxed);
        for shadow in gone {
            HOT_MOVES[2].fetch_add(1, Ordering::Relaxed);
            HOT_MOVES[3].fetch_add(shadow.len, Ordering::Relaxed);
            // Counted before it is let go: it drops no sooner than that.
            HOT_PENDING.fetch_add(shadow.len, Ordering::Relaxed);
            shadow.hot_gone.store(true, Ordering::Relaxed);
            crate::host::retire(shadow);
        }
        if let Some(old) = old {
            crate::host::retire(old);
        }
    }
    // Every swap refused for room or a failed buffer: not tried again on the
    // next looks, so that no D3D12 buffer is made on each.
    if failed && !made_any {
        HOT_PAUSE.store(HOT_PAUSE_LOOKS, Ordering::Relaxed);
    }
}

/// For the memory line: host copies alive and their bytes, of them the
/// windows of memory outside buffers and their bytes, and the snapshot
/// buffers kept for reuse and the bytes they reserve.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 6] {
    let (windows, window_bytes) = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        // Each copy once: a window may stand under several keys.
        let mut seen = std::collections::HashSet::new();
        let bytes: u64 = loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| s.len)
            .sum();
        (seen.len() as u64, bytes)
    };
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        (pool.len() as u64, pool.iter().map(|v| v.capacity() as u64).sum::<u64>())
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        kept,
        kept_bytes,
    ]
}
