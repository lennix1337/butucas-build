//! Steady frame pacing (`VICTORY_FRAME_PACER=1`, off by default; the player's choice in the F1 menu
//! and the launcher): a finished frame that came early is held until the beat, so long and short
//! frames come out even. It trades delay for evenness and says so: on the recorded sessions 6 to 7 ms
//! more delay on average (15 ms at p95, never more than half a frame) for `Present` calls some 5 ms
//! closer together at p95. A screen of fixed refresh shows less of that, in whole refreshes: modelled
//! at 159 Hz, p95 from 44 to 38 ms and the usual change from one frame to the next still one refresh
//! (docs/findings-frame-pacer-2026-12-22.md).
//!
//! This module is the controller and the statistics, on times given to it (nanoseconds from any
//! one start): no clock, no thread, no D3D12. `host/pace_thread.rs` is what waits and presents.
//!
//! The controller. A frame is *ready* when the card has finished its picture. It is *released*
//! (presented) at the beat, `last release + mean ready interval - GAIN * (last wait - WANTED)`:
//! the correction term drifts the wait back to [`WANTED`], so the beat neither runs ahead of the
//! frames (every one late, nothing smoothed) nor falls behind them (delay without end). Never
//! released before it is ready, and:
//! - held at most half a beat ([`HOLD_MOST`]), and never so as to leave more than [`CEIL`] between
//!   two pictures (the pacer does not make a frame time above 50 ms);
//! - not held while there are fewer than [`LEARN`] intervals to go by: the start, and after a stall
//!   (an interval of [`STALL`] or more), which forgets the beat, so there is no wind-up and no
//!   wait after a freeze or a loading screen. A far longer interval than the beat ([`OUTLIER`]) is
//!   not learnt, but [`OUTLIERS`] in a row are the new pace and the beat is learnt anew;
//! - not held while the frames meet a cap (mean interval within [`CAPPED`] of the title's own
//!   interval, or of the display's refresh where that is longer): the clock or the display paces
//!   them already;
//! - released at once when the next frame is ready (the caller's part), so no more than one frame
//!   is ever held.
//!
//! The values were picked offline over the recorded sessions (`scripts/lab/pacer-sim.py`, the same
//! rules): change them there first.

/// Intervals the beat is the mean of.
const HISTORY: usize = 12;
/// How much of the difference between the last wait and [`WANTED`] is taken off the next beat.
const GAIN: f64 = 0.1;
/// The wait the beat drifts to.
const WANTED: u64 = 4_000_000;
/// A frame is held at most this much of the beat.
const HOLD_MOST: f64 = 0.5;
/// A hold never leaves more than this between two releases.
const CEIL: u64 = 48_000_000;
/// Intervals needed before anything is held.
const LEARN: usize = 4;
/// An interval this many times the mean is not learnt from (one hitch is not the pace).
const OUTLIER: f64 = 2.5;
/// This many of them in a row are the pace: the beat is learnt anew. Without this a change from
/// 17 to 43 ms frames was never learnt and nothing was held again.
const OUTLIERS: u32 = 3;
/// An interval this long forgets the beat.
const STALL: u64 = 100_000_000;
/// Frames whose mean interval is within this of the cap's are not held.
const CAPPED: f64 = 1.05;

/// Whether the player asked for the pacer: `VICTORY_FRAME_PACER=1` (off by default; read once;
/// the F1 menu's "SMOOTH FRAMES" and the launcher's option set it). `VICTORY_FRAME_PACER_OFF=1`
/// keeps it off whatever those say: a run that measures judges the frames as they are ready
/// (`scripts/capture/capture.sh` and the launcher's measurement set it).
pub(crate) fn asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_FRAME_PACER") && !crate::switch::on("VICTORY_FRAME_PACER_OFF"))
}

/// The controller's state. [`Controller::ready`] then [`Controller::released`], once a frame.
pub(crate) struct Controller {
    /// The last ready intervals, a ring of `len` with the next written at `at`, and their sum.
    history: [u64; HISTORY],
    len: usize,
    at: usize,
    sum: u64,
    /// Intervals in a row that were not learnt from.
    outliers: u32,
    /// The last frame's ready time.
    ready: Option<u64>,
    /// The last release and how long that frame had waited.
    release: Option<(u64, u64)>,
}

impl Controller {
    pub(crate) const fn new() -> Self {
        Controller { history: [0; HISTORY], len: 0, at: 0, sum: 0, outliers: 0, ready: None, release: None }
    }

    fn forget(&mut self) {
        (self.len, self.at, self.sum, self.outliers) = (0, 0, 0, 0);
    }

    fn learn(&mut self, interval: u64) {
        if self.len == HISTORY {
            self.sum -= self.history[self.at];
        } else {
            self.len += 1;
        }
        self.history[self.at] = interval;
        self.sum += interval;
        self.at = (self.at + 1) % HISTORY;
    }

    fn mean(&self) -> Option<f64> {
        (self.len > 0).then(|| self.sum as f64 / self.len as f64)
    }

    /// A frame is ready at `now`; `cap` is the interval of the cap over the frames (the title's
    /// clock or the display's refresh, the longer). When to release it: `now` or later.
    pub(crate) fn ready(&mut self, now: u64, cap: u64) -> u64 {
        let interval = self.ready.map(|before| now.saturating_sub(before));
        self.ready = Some(now);
        let Some(interval) = interval else { return now };
        if interval >= STALL {
            self.forget();
            return now;
        }
        if self.len < LEARN || self.mean().is_some_and(|mean| (interval as f64) < OUTLIER * mean) {
            self.outliers = 0;
            self.learn(interval);
        } else {
            self.outliers += 1;
            if self.outliers == OUTLIERS {
                self.forget();
                self.learn(interval);
            }
        }
        let (Some(beat), Some((last, waited))) = (self.mean(), self.release) else { return now };
        if self.len < LEARN || beat <= cap as f64 * CAPPED {
            return now;
        }
        let target = last as f64 + beat - GAIN * (waited as f64 - WANTED as f64);
        let target = (target.max(0.0) as u64).min(now + (beat * HOLD_MOST) as u64).min(last + CEIL);
        target.max(now)
    }

    /// The frame last given to [`Controller::ready`] was released at `at`.
    pub(crate) fn released(&mut self, at: u64) {
        let waited = self.ready.map_or(0, |ready| at.saturating_sub(ready));
        self.release = Some((at, waited));
    }
}

/// The frames of one statistics window: when each was ready and when it was shown.
#[derive(Default)]
pub(crate) struct Window {
    /// Interval to the frame before (ready, shown) and the wait, per frame, in nanoseconds.
    ready: Vec<u64>,
    shown: Vec<u64>,
    waits: Vec<u64>,
    last: Option<(u64, u64)>,
    /// Frames held, and holds cut short by the next frame.
    pub(crate) held: u32,
    pub(crate) cut: u32,
}

/// Percentiles of one series of frame intervals, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Intervals {
    pub(crate) p50: f64,
    pub(crate) p95: f64,
    pub(crate) p99: f64,
    /// The median change from one interval to the next.
    pub(crate) step: f64,
    pub(crate) over_50: u32,
}

/// What a window says: the true ready times and the shown ones, side by side. "Shown" is the
/// `Present` call: what a screen shows is coarser (`host/pace_thread.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Summary {
    pub(crate) frames: usize,
    pub(crate) ready: Intervals,
    pub(crate) shown: Intervals,
    /// The delay added: mean and p95, in milliseconds.
    pub(crate) wait: f64,
    pub(crate) wait_p95: f64,
    pub(crate) held: u32,
    pub(crate) cut: u32,
}

/// Nearest rank of a sorted series, in milliseconds (0 for none).
fn at(sorted: &[u64], p: usize) -> f64 {
    sorted.len().checked_sub(1).map_or(0.0, |last| sorted[last * p / 100] as f64 / 1e6)
}

fn intervals(series: &[u64]) -> Intervals {
    let mut steps: Vec<u64> = series.windows(2).map(|w| w[0].abs_diff(w[1])).collect();
    let mut sorted = series.to_vec();
    sorted.sort_unstable();
    steps.sort_unstable();
    Intervals {
        p50: at(&sorted, 50),
        p95: at(&sorted, 95),
        p99: at(&sorted, 99),
        step: at(&steps, 50),
        over_50: sorted.iter().filter(|&&i| i > 50_000_000).count() as u32,
    }
}

impl Window {
    /// A frame that was ready at `ready` and shown at `shown`.
    pub(crate) fn frame(&mut self, ready: u64, shown: u64) {
        if let Some((r, s)) = self.last {
            self.ready.push(ready.saturating_sub(r));
            self.shown.push(shown.saturating_sub(s));
            self.waits.push(shown.saturating_sub(ready));
        }
        self.last = Some((ready, shown));
    }

    /// The frames since the last call, summed up; `None` if there were none.
    pub(crate) fn take(&mut self) -> Option<Summary> {
        if self.ready.is_empty() {
            return None;
        }
        let mut waits = std::mem::take(&mut self.waits);
        waits.sort_unstable();
        let summary = Summary {
            frames: self.ready.len(),
            ready: intervals(&self.ready),
            shown: intervals(&self.shown),
            wait: waits.iter().sum::<u64>() as f64 / waits.len() as f64 / 1e6,
            wait_p95: at(&waits, 95),
            held: std::mem::take(&mut self.held),
            cut: std::mem::take(&mut self.cut),
        };
        self.ready.clear();
        self.shown.clear();
        Some(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const CLOCK: u64 = 16_666_667;

    /// Ready times from intervals (milliseconds), from 1 s.
    fn ready(intervals: &[u64]) -> Vec<u64> {
        let mut at = 1000 * MS;
        std::iter::once(at)
            .chain(intervals.iter().map(|i| {
                at += i * MS;
                at
            }))
            .collect()
    }

    /// The release of each frame, as the thread does it: at the controller's time, or when the next
    /// frame is ready if that comes first.
    fn run(ready: &[u64]) -> Vec<u64> {
        let mut c = Controller::new();
        ready
            .iter()
            .enumerate()
            .map(|(i, &r)| {
                let mut at = c.ready(r, CLOCK);
                if let Some(&next) = ready.get(i + 1) {
                    at = at.min(next.max(r));
                }
                c.released(at);
                at
            })
            .collect()
    }

    fn steps(times: &[u64]) -> Vec<u64> {
        times.windows(3).map(|w| (w[2] - w[1]).abs_diff(w[1] - w[0])).collect()
    }

    fn holds_keep_the_rules(ready: &[u64], shown: &[u64]) {
        for (i, (&r, &s)) in ready.iter().zip(shown).enumerate() {
            assert!(s >= r, "frame {i} shown before it was ready");
            if i > 0 {
                assert!(s >= shown[i - 1], "frame {i} out of order");
                assert!(s == r || s - shown[i - 1] <= CEIL, "frame {i}: a hold made a gap of {} ns", s - shown[i - 1]);
            }
        }
    }

    #[test]
    fn steady_frames_settle_at_the_wanted_wait_and_keep_their_interval() {
        let r = ready(&[30; 300]);
        let s = run(&r);
        holds_keep_the_rules(&r, &s);
        let wait = s[300] - r[300];
        assert!(wait.abs_diff(WANTED) < MS / 10, "{wait}");
        assert!((s[300] - s[299]).abs_diff(30 * MS) < MS / 100);
    }

    #[test]
    fn long_and_short_frames_come_out_even() {
        let r = ready(&[22, 38].repeat(200));
        let s = run(&r);
        holds_keep_the_rules(&r, &s);
        // Once settled: the 16 ms swing of the ready times is under 3 ms shown, and the mean
        // interval is the ready times' own.
        let step = *steps(&s[100..]).iter().max().unwrap();
        assert!(step < 3 * MS, "{step}");
        assert!((s[400] - s[100]).abs_diff(r[400] - r[100]) < 10 * MS);
        let mean_wait = (100..400).map(|i| s[i] - r[i]).sum::<u64>() / 300;
        assert!(mean_wait < 15 * MS, "{mean_wait}");
    }

    #[test]
    fn a_stall_forgets_the_beat_and_nothing_waits_after_it() {
        let mut intervals = [22, 38].repeat(50);
        intervals.push(4000);
        intervals.extend([5, 5, 5, 30, 30]);
        let r = ready(&intervals);
        let s = run(&r);
        holds_keep_the_rules(&r, &s);
        // The stalled frame and the ones until the beat is learnt again are shown as they come,
        // a burst after the freeze included.
        for i in 101..105 {
            assert_eq!(s[i], r[i], "frame {i}");
        }
    }

    #[test]
    fn one_hitch_is_not_learnt_as_the_pace() {
        let mut intervals = vec![30; 50];
        intervals.extend([95, 95]);
        intervals.extend([30; 20]);
        let r = ready(&intervals);
        let s = run(&r);
        holds_keep_the_rules(&r, &s);
        assert_eq!((s[51], s[52]), (r[51], r[52]), "the late frames are not held");
        // The beat is still 30 ms: no frame after them is held for longer than before.
        assert!((53..73).all(|i| s[i] - r[i] <= WANTED + MS), "{:?}", &s[53..73]);
    }

    #[test]
    fn a_pace_far_slower_is_learnt_after_a_few_frames() {
        // From a menu's 60 to a scene of 45 ms frames, more than 2.5 times as long, no stall.
        let mut intervals = [16, 17, 17].repeat(20);
        intervals.extend([45; 60]);
        let r = ready(&intervals);
        let s = run(&r);
        holds_keep_the_rules(&r, &s);
        let wait = s[120] - r[120];
        assert!(wait.abs_diff(WANTED) < MS / 2, "{wait}");
    }

    #[test]
    fn frames_that_keep_up_with_the_clock_are_not_held() {
        // A menu at 60 with a millisecond of jitter.
        let r = ready(&[16, 17, 17, 16, 18, 16].repeat(40));
        assert_eq!(run(&r), r);
    }

    #[test]
    fn a_change_of_pace_does_not_wind_up() {
        let mut intervals = vec![20; 60];
        intervals.extend([45; 60]);
        intervals.extend([20; 60]);
        let r = ready(&intervals);
        let s = run(&r);
        holds_keep_the_rules(&r, &s);
        for (i, (&r, &s)) in r.iter().zip(&s).enumerate() {
            assert!(s - r <= (45.0 * HOLD_MOST) as u64 * MS + MS, "frame {i} waited {}", s - r);
        }
        // Back at the old pace the wait is back where it was.
        assert!((s[180] - r[180]).abs_diff(WANTED) < MS, "{}", s[180] - r[180]);
    }

    #[test]
    fn very_long_frames_are_never_held_past_the_ceiling() {
        let r = ready(&[60, 30, 60, 30, 70, 20].repeat(20));
        let s = run(&r);
        holds_keep_the_rules(&r, &s);
    }

    #[test]
    fn a_window_keeps_ready_and_shown_apart() {
        let mut w = Window::default();
        assert_eq!(w.take(), None);
        let (mut r, mut s) = (0, 0);
        for i in 0..101u64 {
            w.frame(r, s + 5 * MS);
            r += if i % 2 == 0 { 20 } else { 60 } * MS;
            s += 40 * MS;
        }
        w.held = 7;
        let got = w.take().unwrap();
        assert_eq!(got.frames, 100);
        assert_eq!((got.ready.p95, got.ready.step, got.ready.over_50), (60.0, 40.0, 50));
        assert_eq!((got.shown.p50, got.shown.p95, got.shown.step, got.shown.over_50), (40.0, 40.0, 0.0, 0));
        assert_eq!((got.held, got.cut), (7, 0));
        assert_eq!(w.take(), None);
    }
}
