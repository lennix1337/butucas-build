//! Early signals: telling the title a fence value is reached before the
//! relay lands the flight, when nothing can observe a difference, and the
//! checks of whether a wait is met.
//! Called from the submit thread and the title's queue calls. Guards rule 2:
//! what a flight still owes title memory is settled before it is told.
//! Neighbours: `line`, `settle`, `relay`, `late_helper`.

use super::*;

/// Diagnostics: how long the title's fence signals take to reach it, from
/// its Signal call to the value set by the thread that lands flights, in
/// three parts: in our line until put behind the flights, in the air until
/// the landing that sets it began, and that landing.
#[cfg(feature = "diagnostics")]
pub(crate) mod signal_age {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;

    type Times = (Instant, Option<Instant>);
    static AT: Mutex<Option<HashMap<(usize, u64), Times>>> = Mutex::new(None);
    static SUM: Mutex<([f64; 4], u64)> = Mutex::new(([0.0; 4], 0));

    pub(crate) fn called(fence: usize, value: u64) {
        let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
        let map = at.get_or_insert_with(HashMap::new);
        // Signals set some other way are never taken out.
        if map.len() > 4096 {
            map.clear();
        }
        map.insert((fence, value), (Instant::now(), None));
    }

    pub(crate) fn lined(fence: usize, value: u64) {
        if let Some(e) = AT.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.get_mut(&(fence, value))) {
            e.1 = Some(Instant::now());
        }
    }

    pub(crate) fn set(fence: usize, value: u64, landing: Instant) {
        let Some((called, lined)) = AT.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&(fence, value))) else {
            return;
        };
        let Some(lined) = lined else { return };
        let now = Instant::now();
        let ms = |a: Instant, b: Instant| b.saturating_duration_since(a).as_secs_f64() * 1e3;
        let mut sum = SUM.lock().unwrap_or_else(|e| e.into_inner());
        let parts = [ms(called, now), ms(called, lined), ms(lined, landing), ms(landing, now)];
        for (s, p) in sum.0.iter_mut().zip(parts) {
            *s += p;
        }
        sum.1 += 1;
        if sum.1 == 500 {
            let n = sum.1 as f64;
            tracing::info!(
                "the title's fence signals, from its call to the value set, on average over {}: {:.2} ms; in our line {:.2}, in the air {:.2}, the landing {:.2}",
                sum.1,
                sum.0[0] / n,
                sum.0[1] / n,
                sum.0[2] / n,
                sum.0[3] / n
            );
            *sum = ([0.0; 4], 0);
        }
    }
}

/// `VICTORY_EARLY_SIGNAL` (off by default, live with `VICTORY_AB`): 1, the
/// title's fences are set when the submissions before them are sent, not when
/// they have run and landed; 2, its bottom-of-pipe writes too.
///
/// Why: the title waits for fences before it goes on with a frame, and they
/// were set 30 ms after its Signal call, 26 of them in our line, so title and
/// submitting thread took turns: p95 -5.96 +-1.52 ms (es2, 15 pairs).
///
/// What a fence lets the title do is use the memory behind it again. What the
/// CPU wrote there for the submissions before it was taken by then (they are
/// sent); what the card reads are our copies of it, and their windows are
/// refreshed in place for the frame after. So the card may be one frame behind
/// the line's thread and no more ([`early_bound`]); the title reuses what it
/// gave the frame before the last one.
pub(super) fn early_signals() -> bool {
    crate::toggled_off!("VICTORY_EARLY_SIGNAL")
}

/// The line's thread has done a present ([`early_signals`]): waits until the
/// card has run what was sent at the present before this one.
pub(crate) fn early_bound() {
    static BEFORE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !early_signals() {
        BEFORE.store(0, Ordering::Relaxed);
        return;
    }
    let now = line().target;
    let before = BEFORE.swap(now, Ordering::Relaxed);
    let Some(host) = host() else { return };
    // SAFETY: our fence; no event: the call returns when it has the value,
    // which the send thread signals by itself.
    unsafe {
        if host.fence.GetCompletedValue() < before {
            let _phase = crate::freeze::enter("waiting for the card: the frame before (VICTORY_EARLY_SIGNAL)");
            let _wait = crate::freeze::fence_wait("host", host.fence.as_raw() as usize, before);
            let _ = host.fence.SetEventOnCompletion(before, HANDLE::default());
        }
    }
}

pub(super) fn early_writes() -> bool {
    static TOO: OnceLock<bool> = OnceLock::new();
    early_signals() && *TOO.get_or_init(|| crate::switch::parsed::<u32>("VICTORY_EARLY_SIGNAL").unwrap_or(0) >= 2)
}

pub(super) fn tell_writes(items: &mut Vec<Late>, writes: Vec<(usize, crate::queue::Written, usize)>) {
    if early_writes() {
        for (at, what, bytes) in writes {
            what.write(at as *mut u8, bytes);
            crate::fresh::own(&[(at, at + bytes)], 0);
        }
        return;
    }
    items.extend(writes.into_iter().map(|(at, what, bytes)| Late::Write(at, what, bytes)));
}

/// A fence signal on a queue ([`late`]): goes behind the flights in the
/// air, if there are any, and is set when they are settled. Whether it
/// did; if not the caller sets the fence now.
pub(crate) fn late_signal(fence: usize, value: u64) -> bool {
    if !late() || early_signals() {
        return false;
    }
    let mut line = line();
    if line.line.is_empty() && !line.settling {
        return false;
    }
    line.line.push(Late::Signal(crate::fence::OwnedFence::retain(fence as crate::object::This), value));
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    signal_age::lined(fence, value);
    drop(line);
    // A signal alone (behind a settle under way) has no flight to wake
    // the helper thread for it.
    wake_late_helper();
    RELAY_MOVED.notify_one();
    true
}

/// A queue stands at a wait for `value` of `fence` ([`late`], `VICTORY_LATE_FENCE`): whether a signal of
/// that fence to `value` or more is already in the line behind flights in the air, so the fence will be
/// set when they land. Only signals not yet taken out for landing count: one being landed is met in a
/// moment anyway.
pub(crate) fn late_fence_pending(fence: usize, value: u64) -> bool {
    late() && !early_signals() && line().line.iter().any(|l| matches!(l, Late::Signal(f, v) if f.addr() == fence && *v >= value))
}

/// A queue stands at `wait`, which memory does not meet now ([`late`]):
/// whether it is met once the flights in the air have run. A flight's
/// bottom-of-pipe write of a value that meets it says yes without a wait
/// for the card: the part behind the wait goes to the card behind that
/// flight, which is the order the wait asks for. If the flights may write
/// the value in a way not known here (shaders, a timestamp, another
/// width), they are settled and memory is asked again.
pub(crate) fn late_met(wait: &crate::list::ValueWait) -> bool {
    if let Some(met) = late_met_known(wait) {
        return met;
    }
    settle_now(WHY_VALUE);
    wait.met()
}

/// [`late_met`] without a wait for the card; `None`: it has to be waited for.
pub(crate) fn late_met_known(wait: &crate::list::ValueWait) -> Option<bool> {
    late_met_in(&line(), wait)
}

pub(super) fn late_met_in(line: &Line, wait: &crate::list::ValueWait) -> Option<bool> {
    let (address, bytes) = wait.place();
    if line.line.is_empty() && line.in_hand.is_empty() {
        return Some(false);
    }
    let mut unsure = touches(&line.written, address, address + bytes);
    // (With the relay: first the writes of flights being landed.)
    let writes = line.in_hand.iter().map(|(at, what, n)| (at, what, n)).chain(line.line.iter().filter_map(|item| match item {
        Late::Write(at, what, n) => Some((at, what, n)),
        _ => None,
    }));
    for (at, what, n) in writes {
        if *at >= address + bytes || address >= *at + *n {
            continue;
        }
        match what {
            crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                if wait.holds_for(*v) {
                    LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                    return Some(true);
                }
            }
            _ => unsure = true,
        }
    }
    if !unsure {
        return Some(false);
    }
    None
}

/// The number of the flight in the air whose bottom-of-pipe write meets
/// `wait` ([`late_met_known`]), for `two_queues`: the part behind the wait
/// goes to the card behind that flight, on the one queue; on a queue of its
/// own it would have to wait for it. `None`: memory meets it now, the
/// flight is being landed (the card has run it), or no flight's write does.
pub(crate) fn late_met_by(wait: &crate::list::ValueWait) -> Option<u64> {
    if !late() || wait.met() {
        return None;
    }
    let (address, bytes) = wait.place();
    let line = line();
    let mut flight = None;
    for item in &line.line {
        match item {
            Late::Run(f) => flight = Some(f.number),
            Late::Write(at, crate::queue::Written::Value(v), n) if *at == address && *n >= bytes && wait.holds_for(*v) => {
                return flight;
            }
            _ => {}
        }
    }
    None
}
