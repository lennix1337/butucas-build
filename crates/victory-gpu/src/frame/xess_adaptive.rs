//! Optional frame generation policy based on successful base Present returns.
//! It does not pace the title, count generated frames or override XeLL validity.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const ENTER: Duration = Duration::from_millis(25); // 40 base FPS
const LEAVE: Duration = Duration::from_nanos(1_000_000_000 / 35); // 35 base FPS
const GAP: Duration = Duration::from_millis(250);
const GOOD: u8 = 12;
const BAD: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Stable,
    Recovered,
    Slow,
    Gap,
    Reset,
}

struct Policy {
    last: Option<Instant>,
    last_line: Option<Instant>,
    allowed: bool,
    good: u8,
    bad: u8,
}

impl Policy {
    const fn new() -> Self {
        Self { last: None, last_line: None, allowed: false, good: 0, bad: 0 }
    }

    fn reset(&mut self) -> Change {
        let was = self.allowed;
        let last_line = self.last_line;
        *self = Self::new();
        self.last_line = last_line;
        if was { Change::Reset } else { Change::Stable }
    }

    fn allow_at(&self, now: Instant) -> bool {
        self.allowed && self.last.and_then(|last| now.checked_duration_since(last)).is_some_and(|elapsed| elapsed < GAP)
    }

    fn observe(&mut self, returned: Instant, success: bool) -> Change {
        if !success {
            return self.reset();
        }
        let Some(last) = self.last.replace(returned) else { return Change::Stable };
        let Some(interval) = returned.checked_duration_since(last) else {
            let change = self.reset();
            self.last = Some(returned);
            return if change == Change::Reset { Change::Gap } else { change };
        };
        // A load, pause or lost presentation is not a sample of steady FPS.
        if interval.is_zero() || interval >= GAP {
            let change = self.reset();
            self.last = Some(returned);
            return if change == Change::Reset { Change::Gap } else { change };
        }
        if self.allowed {
            self.good = 0;
            self.bad = if interval > LEAVE { self.bad + 1 } else { 0 };
            if self.bad >= BAD {
                self.allowed = false;
                self.bad = 0;
                return Change::Slow;
            }
        } else {
            self.bad = 0;
            self.good = if interval <= ENTER { self.good + 1 } else { 0 };
            if self.good >= GOOD {
                self.allowed = true;
                self.good = 0;
                return Change::Recovered;
            }
        }
        Change::Stable
    }
}

static POLICY: Mutex<Policy> = Mutex::new(Policy::new());

/// Off by default. The opt-in policy starts with native output and requires
/// 12 intervals at >=40 base FPS before permitting FG; 4 consecutive
/// intervals below 35 FPS, a >=250 ms gap, failure or resize disable it.
fn xess_adaptive_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_XESS_ADAPTIVE").is_some_and(|v| v == "1"))
}

/// The presenting thread queries this before tagging. All existing XeLL and
/// input validity gates still apply; this is only permission to interpolate.
pub(crate) fn xess_adaptive_allow() -> bool {
    !xess_adaptive_enabled() || POLICY.lock().unwrap_or_else(|e| e.into_inner()).allow_at(Instant::now())
}

/// Sample the actual base Present return, not queued work or generated FPS.
pub(crate) fn xess_adaptive_present(presented: bool, returned: Instant) {
    if !xess_adaptive_enabled() { return; }
    let (change, line) = {
        let mut p = POLICY.lock().unwrap_or_else(|e| e.into_inner());
        let interval_us = presented.then(|| p.last.and_then(|last| returned.checked_duration_since(last)).map(|d| d.as_micros() as u64)).flatten();
        let change = p.observe(returned, presented);
        let line = if p.last_line.is_none_or(|last| returned.saturating_duration_since(last) >= Duration::from_secs(10)) {
            p.last_line = Some(returned);
            Some((p.allowed, p.good, p.bad, interval_us))
        } else { None };
        (change, line)
    };
    log(change);
    if let Some((allowed, good, bad, interval_us)) = line {
        tracing::info!(target: "victory_gpu::frames", allowed, good_streak = good, bad_streak = bad,
            base_interval_us = ?interval_us, "XeSS adaptive: eligibility (12 intervals at 40+ FPS to enter, 4 below 35 FPS to leave)");
    }
}

pub(crate) fn xess_adaptive_reset() {
    if !xess_adaptive_enabled() { return; }
    let change = POLICY.lock().unwrap_or_else(|e| e.into_inner()).reset();
    log(change);
}

fn log(change: Change) {
    // Transitions only; a gap while already off need not generate a warning.
    match change {
        Change::Recovered => tracing::info!(target: "victory_gpu::frames", "XeSS adaptive: FG eligible after 12 consecutive intervals at 40+ base FPS"),
        Change::Slow => tracing::info!(target: "victory_gpu::frames", "XeSS adaptive: FG held off after 4 consecutive intervals below 35 base FPS"),
        Change::Gap => tracing::info!(target: "victory_gpu::frames", "XeSS adaptive: FG held off after base presentation discontinuity"),
        Change::Reset => tracing::info!(target: "victory_gpu::frames", "XeSS adaptive: FG held off after presentation failure or reset"),
        Change::Stable => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(p: &mut Policy, at: &mut Instant, us: u64, count: usize) {
        for _ in 0..count {
            *at += Duration::from_micros(us);
            p.observe(*at, true);
        }
    }

    #[test]
    fn enters_and_leaves_only_after_consecutive_intervals() {
        let mut p = Policy::new();
        let mut at = Instant::now();
        p.observe(at, true);
        steps(&mut p, &mut at, 25_000, 11);
        assert!(!p.allowed);
        steps(&mut p, &mut at, 27_000, 1);
        steps(&mut p, &mut at, 25_000, 11);
        assert!(!p.allowed);
        steps(&mut p, &mut at, 25_000, 1);
        assert!(p.allowed);
        steps(&mut p, &mut at, 29_000, 3);
        assert!(p.allowed);
        steps(&mut p, &mut at, 27_000, 1);
        steps(&mut p, &mut at, 29_000, 3);
        assert!(p.allowed);
        steps(&mut p, &mut at, 29_000, 1);
        assert!(!p.allowed);
    }

    #[test]
    fn gap_and_failure_require_new_warmup() {
        let mut p = Policy::new();
        let mut at = Instant::now();
        p.observe(at, true);
        steps(&mut p, &mut at, 20_000, 12);
        assert!(p.allowed);
        assert!(!p.allow_at(at + GAP));
        steps(&mut p, &mut at, 250_000, 1);
        assert!(!p.allowed);
        steps(&mut p, &mut at, 20_000, 12);
        assert!(p.allowed);
        p.observe(at, false);
        assert!(!p.allowed);
        steps(&mut p, &mut at, 20_000, 12);
        assert!(!p.allowed); // first success is only a timestamp anchor
        steps(&mut p, &mut at, 20_000, 1);
        assert!(p.allowed);
    }
}
