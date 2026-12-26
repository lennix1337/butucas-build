//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
//!
//! `VICTORY_FRAME_INTERVAL_MS=<ms>` ticks at that interval whatever the
//! title sets (16.667: 60 a second; 0: no wait at all, every wait ends at
//! once); unset, the title's interval as before. The loader gives the title
//! the matching frame rate too (`victory_loader::frame_rate`), as the title
//! would otherwise keep to its 30 with a limiter of its own.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

#[cfg(windows)]
mod xess_latency;
#[cfg(windows)]
mod xess_adaptive;
#[cfg(windows)]
pub(crate) use xess_adaptive::{xess_adaptive_allow, xess_adaptive_present, xess_adaptive_reset};
#[cfg(windows)]
pub(crate) use xess_latency::{xess_latency_reset, xess_present_abort, xess_present_end, xess_present_id, xess_present_start, xess_submit_end};
#[cfg(windows)]
pub(crate) use xess_latency::{correlation_trace as xess_correlation_trace, xess_title_presents, xess_title_submits};
#[cfg(windows)]
pub use xess_latency::xess_input_sampling;
#[cfg(windows)]
pub use xess_latency::{native_reflex_input_begin, native_reflex_input_end};
#[cfg(windows)]
pub(crate) use xess_latency::native_reflex_title_presents;

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
/// The event the title waits for before it presents (the flip).
const FLIP: u32 = 2;

/// `VICTORY_FRAME_INTERVAL_MS`: the interval asked for in place of the
/// title's (zero: no wait). Read once.
fn asked() -> Option<Duration> {
    static ASKED: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let spec = std::env::var("VICTORY_FRAME_INTERVAL_MS").ok()?;
        let ms = parse_ms(&spec);
        match ms {
            Some(d) => tracing::info!(interval = ?d, "frame interval of ours in place of the title's (VICTORY_FRAME_INTERVAL_MS)"),
            None => tracing::warn!(spec, id = "E-GPU-FRAME-VICTORY-FRAME-INTERVAL-MS", "VICTORY_FRAME_INTERVAL_MS: expected milliseconds from 0 to 1000; the title's interval kept"),
        }
        ms
    })
}

/// The frame time the run aims at, in microseconds: the interval asked for
/// with `VICTORY_FRAME_INTERVAL_MS` (the cap) when it is longer than a sixtieth
/// of a second, else a sixtieth (no cap, or one above 60). The perf-drop line
/// ([`crate::frames`]) measures against it.
pub(crate) fn target_us() -> u64 {
    asked().map_or(16_667, |d| (d.as_micros() as u64).max(16_667))
}

/// The title's frame interval on our clock now: what was asked for, else the title's own, else a
/// sixtieth of a second; zero without a wait.
pub(crate) fn interval() -> Duration {
    clock().as_ref().map_or_else(|| asked().or_else(interval_override).unwrap_or(SIXTIETH), |c| c.interval)
}

/// `16.667` → 16,667 us; 0 → zero; negative, more than a second or not a
/// number → `None`.
fn parse_ms(spec: &str) -> Option<Duration> {
    let ms = spec.trim().parse::<f64>().ok().filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))?;
    Some(Duration::from_nanos((ms * 1e6).round() as u64))
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    period: u32,
    flags: u32,
) -> HRESULT {
    let asked_by_title = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    // VICTORY_FRAME_INTERVAL_MS (with the title's own rate patched to match)
    // first, then VICTORY_FRAME_INTERVAL_US (our clock alone).
    let interval = asked().or_else(interval_override).unwrap_or(asked_by_title);
    tracing::info!(?interval, title = ?asked_by_title, period, flags, "frame interval");
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
    S_OK
}

/// The interval `VICTORY_FRAME_INTERVAL_US` asks for, if any (read once).
fn interval_override() -> Option<Duration> {
    static US: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    US.get_or_init(|| parse_us(std::env::var("VICTORY_FRAME_INTERVAL_US").ok().as_deref()))
        .map(Duration::from_micros)
}

/// Microseconds from the variable's text; none for empty, 0 or not a number.
fn parse_us(text: Option<&str>) -> Option<u64> {
    text?.trim().parse().ok().filter(|&us| us > 0)
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub(crate) fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// The rate frames really begin at, for the title's own question "what is my
/// frame rate" (`VICTORY_FRAME_DT_FIX=1`: the loader points the title's
/// getter at this cell; without the switch nothing reads it).
/// The getter is `1e6 / frame_time`, and the frame time is the limiter's
/// target, which for no limit is 1 ms: the title was told 1000 frames a
/// second while frames took 33 ms. Scripts and the count scaler read it. 30
/// (the title's own setting) until frames have been timed.
static MEASURED_FPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(30);
/// Exponential mean of the time between frame beginnings, in nanoseconds
/// (0: none yet), and when the last frame began (nanoseconds since
/// `epoch`). Only the title's frame-begin wait writes them, once a frame.
static MEAN_NS: AtomicU64 = AtomicU64::new(0);
static BEGAN_NS: AtomicU64 = AtomicU64::new(0);

/// Address of the cell the title's frame rate getter is pointed at.
pub fn measured_fps_address() -> usize {
    MEASURED_FPS.as_ptr() as usize
}

/// Shortest and longest frame time that count as measured: a stall (a load,
/// a pipeline wait of seconds) says nothing of the rate the scene runs at,
/// and under 1 ms the title's own "no limit" is already reached.
const MEASURE_MIN_NS: u64 = 1_000_000;
const MEASURE_MAX_NS: u64 = 200_000_000;

/// The mean after a frame of `sample` ns (one eighth of its weight).
fn fold_mean(mean: u64, sample: u64) -> u64 {
    let sample = sample.clamp(MEASURE_MIN_NS, MEASURE_MAX_NS);
    if mean == 0 { sample } else { mean - mean / 8 + sample / 8 }
}

/// The rate a mean frame time is, as the whole number the title takes. Not
/// 40: the title's scaler has a value for exactly 40 (0.7) and none near
/// it, so a rate that wavers around 40 would flip its counts back and forth.
fn fps_of(mean_ns: u64) -> u32 {
    let fps = (1e9 / mean_ns.max(1) as f64).round() as u32;
    if fps == 40 { 41 } else { fps.clamp(1, 1000) }
}

/// Called once a frame, as it begins (title's thread, after the clock's wait).
fn note_frame_begun() {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let now = EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1;
    let before = BEGAN_NS.swap(now, Ordering::Relaxed);
    if before == 0 {
        return;
    }
    let mean = fold_mean(MEAN_NS.load(Ordering::Relaxed), now - before);
    MEAN_NS.store(mean, Ordering::Relaxed);
    MEASURED_FPS.store(fps_of(mean), Ordering::Relaxed);
}

/// For tests of what is done once a frame.
#[cfg(test)]
pub(crate) fn test_advance() {
    FRAME.fetch_add(1, Ordering::Relaxed);
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn tick_after(first: u64, interval: Duration, elapsed: Duration, previous: u64) -> (u64, Duration) {
    if interval.is_zero() {
        // No wait: every wait ends at once, on a tick of its own.
        return (previous + 1, Duration::ZERO);
    }
    let elapsed = elapsed.as_nanos();
    let interval = interval.as_nanos().max(1);
    let tick = (first + (elapsed / interval + 1) as u64).max(previous + 1);
    let at = u128::from(tick - first) * interval;
    (tick, Duration::from_nanos(at.saturating_sub(elapsed) as u64))
}

fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: asked().or_else(interval_override).unwrap_or(SIXTIETH),
        first: 0,
    });
    tick_after(c.first, c.interval, c.start.elapsed(), last(kind).load(Ordering::Relaxed))
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (run 58: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    // `VICTORY_LATE_WAITS=1` sleeps to the next tick, as before.
    static SLEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*SLEEP.get_or_init(|| std::env::var_os("VICTORY_LATE_WAITS").is_some_and(|v| v == "1"))
        && limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    let _called = crate::timeline::span("the title's frame wait");
    let hr = if wait > limit {
        std::thread::sleep(limit);
        TIMEOUT
    } else {
        // `VICTORY_PRESENT_DEADLINE`: the flip wait ends `lead` before its tick and
        // the send thread holds the present to the tick (`hold_present`), so the
        // chain after the wake (title thread, line, send thread) has slack to
        // spend instead of landing after the tick.
        let wait_now = if kind == FLIP && deadline_on() { wait.saturating_sub(lead()) } else { wait };
        if !wait_now.is_zero() {
            let slept = std::time::Instant::now();
            std::thread::sleep(wait_now);
            crate::title_split::frame_waited(slept.elapsed().as_micros() as u64);
        }
        if kind == FLIP {
            *FLIP_AT.lock().unwrap_or_else(|e| e.into_inner()) = tick_at(tick);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        #[cfg(windows)]
        crate::title_races::frame(frame);
        // `VICTORY_REFLEX`: the frame's Reflex index is settled here
        // (nothing without the switch). This wait is the title's own start
        // of a frame, once per frame (only a wait that makes a token gets
        // here, not a poll that timed out without one, nor a wait for the
        // vertical blank or the flip), and the token it makes is the
        // frame's name: the title hands it back with the frame's
        // submissions and its present.
        //
        // The Reflex sleep is usually not here. The runs with it here
        // showed the title reading its pad after this frame's first
        // submission, nearly every frame in the world: what the frame
        // submits right after this wait is a simulation made before it,
        // the reading is a later frame's input, and the sleep here held
        // back a finished frame instead of delaying that input. So the sleep
        // and the simulation's start are made at the reading that opens a
        // simulation (`streamline::input_sampling`), and this frame takes
        // that simulation. Only for a frame with no simulation to take,
        // while the title reads input on few of its frames or none (loads,
        // cutscenes, menus that read now and then), is the sleep still
        // made here, after our own clock's wait (above), on the title's
        // thread with no lock of ours held.
        #[cfg(windows)]
        crate::streamline::frame_begins(frame);
        #[cfg(windows)]
        xess_latency::origin(frame, timeout_ms, flags);
        pace::begun();
        note_frame_begun();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::debug!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait"
    );
    hr
}

/// `VICTORY_PRESENT_DEADLINE=1` (off by default, live with `VICTORY_AB`): the
/// DXGI Present of a frame is held to the tick its flip wait stood for, by a
/// high-resolution waitable timer and a short spin, and the flip wait itself ends
/// `VICTORY_PRESENT_LEAD_US` (default 2000) before the tick. With it off the title
/// presents when the wait ends, after the tick plus the wake and the line's
/// hand-offs, whose lateness is the tail of the screen's frame times (nulldraws
/// run of 2/12: present 0.34 ms after the tick at the median, 2.0 ms at p95).
/// Where the bytes are: none; this moves the time of a call, not data. Who
/// reads it: the title's thread (flip wait) and the send thread (Present).
/// The counters run in both arms.
pub(crate) fn deadline_on() -> bool {
    crate::toggled_off!("VICTORY_PRESENT_DEADLINE")
}

fn env_us(name: &str, default: u64) -> Duration {
    Duration::from_micros(std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default))
}

/// How long before its tick the flip wait ends (`VICTORY_PRESENT_LEAD_US`).
fn lead() -> Duration {
    static LEAD: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *LEAD.get_or_init(|| env_us("VICTORY_PRESENT_LEAD_US", 2000))
}

/// How long the hold spins at its end (`VICTORY_PRESENT_SPIN_US`): the
/// high-resolution timer at time-critical priority wakes 0.5 ms late at the
/// median for waits up to 2 ms, p99 0.58 ms, max 0.62 ms (probe outside the
/// game, 12 busy threads), so the timer is set 0.6 ms short and the rest is a spin.
pub(crate) fn spin() -> Duration {
    static SPIN: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    // `VICTORY_ADAPT` (off): a third of it while the processors are nearly all busy (the spin runs at time-critical).
    let spin = *SPIN.get_or_init(|| env_us("VICTORY_PRESENT_SPIN_US", 600));
    if crate::cpus::saturated() { spin / 3 } else { spin }
}

/// The instant of a tick of our clock.
fn tick_at(tick: u64) -> Option<Instant> {
    let clock = clock();
    let c = clock.as_ref()?;
    if c.interval.is_zero() {
        return None;
    }
    let ticks = tick.checked_sub(c.first)?;
    Some(c.start + Duration::from_nanos((u128::from(ticks) * c.interval.as_nanos()).min(u128::from(u64::MAX)) as u64))
}

/// The tick the last flip wait ended on (what the next present stands for).
static FLIP_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Taken by the title's thread at its present: the tick this frame's present
/// belongs to.
pub(crate) fn flip_deadline() -> Option<Instant> {
    *FLIP_AT.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// The deadline of the present job this thread is running.
    static PRESENT_AT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Set (and cleared) around a present job of the line.
pub(crate) fn set_present_deadline(at: Option<Instant>) {
    PRESENT_AT.set(at);
}

/// The present job's deadline.
pub(crate) fn present_deadline() -> Option<Instant> {
    PRESENT_AT.get()
}

/// Upper edges (microseconds, signed) of the lateness buckets.
const EDGES: [i64; 23] = [
    -4000, -3000, -2000, -1500, -1000, -700, -500, -300, -200, -100, 0, 100, 200, 300, 500, 750, 1000, 1500, 2000, 3000, 5000, 8000, i64::MAX,
];
/// [arm: off, on][arrival, call][bucket], and the frames of each arm.
static HIST: [[[AtomicU64; 23]; 2]; 2] = [const { [const { [const { AtomicU64::new(0) }; 23] }; 2] }; 2];

/// Presents held with the card's work done by the time of the wait / not done
/// (`VICTORY_PRESENT_DEADLINE`, on arm only).
static CARD: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn signed_us(a: Instant, b: Instant) -> i64 {
    if a >= b { a.duration_since(b).as_micros() as i64 } else { -(b.duration_since(a).as_micros() as i64) }
}

fn bucket(us: i64) -> usize {
    EDGES.iter().position(|&e| us <= e).unwrap_or(EDGES.len() - 1)
}

/// Called by whoever calls DXGI's Present, just before it: waits for the
/// deadline with the switch on, and counts when the frame was ready against
/// the tick (arrival) and when the call was made (call), in both arms.
/// `card`, when given, waits (at most the time it is given) until the card has
/// finished what was queued before the present, so that the flip, which the card
/// makes when it has run the present, lands at the tick; it says whether the
/// card was done. If it is not, the present goes at once (it queues behind the
/// work anyway).
pub(crate) fn hold_present(deadline: Option<Instant>, card: Option<&dyn Fn(Duration) -> bool>) {
    let Some(at) = deadline else { return };
    let on = deadline_on();
    let arrived = signed_us(Instant::now(), at);
    if on && arrived < 0 {
        // The timer's wake is late under load unless the thread outranks the
        // busy ones (probe outside the game, 12 busy threads on 16 logical:
        // overshoot p95 14 to 20 ms at normal priority, p99 0.58 ms and max
        // 0.62 ms at time-critical, for 1 to 16 ms waits), so the hold runs at
        // time-critical and gives the priority back at its end.
        let _boost = Boost::new();
        let hold = at.saturating_duration_since(Instant::now());
        crate::tally!("present_deadline.held_us", hold.as_micros());
        if let Some(card) = card {
            let done = card(hold.saturating_sub(spin()));
            CARD[usize::from(done)].fetch_add(1, Ordering::Relaxed);
            if !done {
                crate::tally!("present_deadline.card_not_done");
            }
        }
        let hold = at.saturating_duration_since(Instant::now());
        let early = hold.saturating_sub(spin());
        if !early.is_zero() {
            timer_wait(early);
        }
        while Instant::now() < at {
            std::hint::spin_loop();
        }
    }
    if on && arrived >= 0 {
        // Already past the tick when the hold was asked: nothing to hold.
        crate::tally!("present_deadline.late_us", arrived as u64);
    }
    let called = signed_us(Instant::now(), at);
    HIST[usize::from(on)][0][bucket(arrived)].fetch_add(1, Ordering::Relaxed);
    HIST[usize::from(on)][1][bucket(called)].fetch_add(1, Ordering::Relaxed);
}

/// The calling thread at time-critical priority until dropped.
pub(crate) struct Boost(i32);

impl Boost {
    #[cfg(windows)]
    pub(crate) fn new() -> Self {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
        // SAFETY: plain calls on the calling thread's pseudo handle.
        unsafe {
            let was = GetThreadPriority(GetCurrentThread());
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            Boost(was)
        }
    }
    #[cfg(not(windows))]
    pub(crate) fn new() -> Self {
        Boost(0)
    }
}

impl Drop for Boost {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: plain call on the calling thread's pseudo handle, with the priority it had.
        unsafe {
            windows_sys::Win32::System::Threading::SetThreadPriority(windows_sys::Win32::System::Threading::GetCurrentThread(), self.0);
        }
    }
}

#[cfg(windows)]
fn timer_wait(d: Duration) {
    use windows_sys::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
    };
    thread_local! {
        static TIMER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    if TIMER.get() == 0 {
        // SAFETY: plain call; a null name and null attributes make an unnamed timer of ours.
        let h = unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) };
        TIMER.set(h as usize);
    }
    let h = TIMER.get() as windows_sys::Win32::Foundation::HANDLE;
    let due = -((d.as_nanos() / 100) as i64);
    // SAFETY: `h` is this thread's timer (or null, which the call refuses); `due` lives through the call.
    if !h.is_null() && unsafe { SetWaitableTimer(h, &due, 0, None, std::ptr::null(), 0) } != 0 {
        // SAFETY: the same handle, waited by the thread that owns it.
        unsafe { WaitForSingleObject(h, INFINITE) };
    } else {
        std::thread::sleep(d);
    }
}

#[cfg(not(windows))]
fn timer_wait(d: Duration) {
    std::thread::sleep(d);
}

/// The counters of both arms, one line, since the start (logged with the
/// frame rate): frames ready before the tick, after it, and the lateness of the
/// frame's arrival and of the call to Present against the tick (p50, p95).
/// Only the release frame-rate line calls it; a diagnostics build has its own lines.
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) fn pace_report() {
    for (arm, name) in ["off", "on"].iter().enumerate() {
        let h: Vec<Vec<u64>> = (0..2).map(|k| HIST[arm][k].iter().map(|n| n.load(Ordering::Relaxed)).collect()).collect();
        let total: u64 = h[0].iter().sum();
        if total == 0 {
            continue;
        }
        let before: u64 = h[0].iter().zip(EDGES).filter(|&(_, e)| e <= 0).map(|(n, _)| *n).sum();
        let pct = |v: &[u64], q: f64| {
            let want = (total as f64 * q).ceil() as u64;
            let mut seen = 0;
            for (n, e) in v.iter().zip(EDGES) {
                seen += n;
                if seen >= want {
                    return e;
                }
            }
            i64::MAX
        };
        tracing::info!(
            target: "victory_gpu::frames",
            "present deadline {name}: {total} presents, ready before the tick {before} ({:.1} %), after {}; arrival against the tick (us, bucket upper edge) p50 {} p95 {}; call p50 {} p95 {}; card done when the hold began {} not done {}",
            before as f64 * 100.0 / total as f64,
            total - before,
            pct(&h[0], 0.5),
            pct(&h[0], 0.95),
            pct(&h[1], 0.5),
            pct(&h[1], 0.95),
            if arm == 1 { CARD[1].load(Ordering::Relaxed) } else { 0 },
            if arm == 1 { CARD[0].load(Ordering::Relaxed) } else { 0 }
        );
    }
}

/// How even the frames are (`VICTORY_TIMER_LOG=1`): the times between frame
/// beginnings, logged every 5 s by bands, with the pairs of a short frame
/// next to a long one (a 16/33 alternation shows as many of them).
mod pace {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Upper edges of the bands, in milliseconds (the last band is open).
    const BANDS: [f64; 6] = [12.0, 20.0, 28.0, 38.0, 55.0, 70.0];

    struct Stats {
        since: Instant,
        last: Option<Instant>,
        last_ms: f64,
        bands: [u32; 7],
        sum_ms: f64,
        max_ms: f64,
        n: u32,
        alternations: u32,
    }

    static STATS: Mutex<Option<Stats>> = Mutex::new(None);

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("VICTORY_TIMER_LOG").is_ok_and(|v| v.trim() == "1"))
    }

    pub(super) fn begun() {
        if !on() {
            return;
        }
        let now = Instant::now();
        let mut stats = STATS.lock().unwrap_or_else(|e| e.into_inner());
        let s = stats.get_or_insert_with(|| Stats {
            since: now,
            last: None,
            last_ms: 0.0,
            bands: [0; 7],
            sum_ms: 0.0,
            max_ms: 0.0,
            n: 0,
            alternations: 0,
        });
        if let Some(last) = s.last.replace(now) {
            let ms = (now - last).as_secs_f64() * 1e3;
            let band = BANDS.iter().position(|&edge| ms < edge).unwrap_or(BANDS.len());
            s.bands[band] += 1;
            s.sum_ms += ms;
            s.max_ms = s.max_ms.max(ms);
            if s.n > 0 && (ms < 20.0 && s.last_ms > 28.0 || ms > 28.0 && s.last_ms < 20.0) {
                s.alternations += 1;
            }
            s.last_ms = ms;
            s.n += 1;
        }
        if now - s.since >= Duration::from_secs(5) && s.n > 0 {
            tracing::info!(
                frames = s.n,
                mean_ms = format_args!("{:.2}", s.sum_ms / f64::from(s.n)),
                max_ms = format_args!("{:.1}", s.max_ms),
                bands = ?s.bands,
                alternations = s.alternations,
                "frame pacing: times between frame beginnings (bands <12, <20, <28, <38, <55, <70, more ms)"
            );
            s.since = now;
            s.bands = [0; 7];
            s.sum_ms = 0.0;
            s.max_ms = 0.0;
            s.n = 0;
            s.alternations = 0;
        }
    }
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interval_asked_for_is_microseconds_above_zero() {
        assert_eq!(parse_us(Some("16667")), Some(16_667));
        assert_eq!(parse_us(Some(" 8333 ")), Some(8_333));
        assert_eq!(parse_us(Some("0")), None);
        assert_eq!(parse_us(Some("")), None);
        assert_eq!(parse_us(Some("fast")), None);
        assert_eq!(parse_us(None), None);
    }

    #[test]
    fn the_measured_rate_follows_frames_and_ignores_stalls() {
        assert_eq!(fps_of(33_333_333), 30);
        assert_eq!(fps_of(16_666_667), 60);
        assert_eq!(fps_of(1_000_000), 1000);
        assert_eq!(fps_of(25_000_000), 41);
        assert_eq!(fold_mean(0, 33_000_000), 33_000_000);
        // A two second load moves the mean by what a 200 ms frame would.
        let mean = fold_mean(33_000_000, 2_000_000_000);
        assert_eq!(mean, 33_000_000 - 33_000_000 / 8 + 25_000_000);
        assert_eq!(fold_mean(33_000_000, 0), 33_000_000 - 33_000_000 / 8 + 125_000);
    }

    #[test]
    fn the_switch_reads_milliseconds() {
        assert_eq!(parse_ms("16.667"), Some(Duration::from_micros(16_667)));
        assert_eq!(parse_ms(" 8.333 "), Some(Duration::from_micros(8_333)));
        assert_eq!(parse_ms("0"), Some(Duration::ZERO));
        assert_eq!(parse_ms("-1"), None);
        assert_eq!(parse_ms("1001"), None);
        assert_eq!(parse_ms("NaN"), None);
        assert_eq!(parse_ms("fast"), None);
    }

    #[test]
    fn waits_end_on_ticks_and_count_frames() {
        let null = std::ptr::null();
        assert_eq!(set_interval(null, null, 2_000, 1, 0), S_OK);
        let mut first = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut first), S_OK);
        let mut second = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut second), S_OK);
        assert!(second > first);
        // A scheduler wake can be arbitrarily late; there is no correct
        // upper wall-time bound for a sleep under unrelated test load.
        assert_eq!(wait(null, 0, 0, std::ptr::null(), 0, &mut second), TIMEOUT);
        // Tokens count frames, a frame started early on a time-out too.
        let mut early = 0;
        let flags = TOKEN_ON_TIMEOUT;
        assert_eq!(
            wait(null, 0, 0, std::ptr::null(), flags, &mut early),
            TIMEOUT
        );
        let mut next = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut next), S_OK);
        assert!(early == second + 1 && next == early + 1);
        assert!(LAST[0].load(Ordering::Relaxed) >= 2);

        // The title's loop (the clock is global, so in the same test): an
        // origin poll that times out (and starts the frame), then a
        // blocking flip wait. Each flip takes its own tick.
        const FLIP: u32 = 2;
        // A busy PC can skip whole ticks. The invariant is that two waits
        // of the same kind never claim the same tick, not that a descheduled
        // test thread receives every tick.
        assert_eq!(set_interval(null, null, 60_000, 3, 0), S_OK);
        let mut token = 0;
        let flips: Vec<u64> = (0..4)
            .map(|_| {
                let _ = wait(null, 0, 0, std::ptr::null(), TOKEN_ON_TIMEOUT, &mut token);
                assert_eq!(wait(null, FLIP, u32::MAX, std::ptr::null(), 0, &mut token), S_OK);
                LAST[2].load(Ordering::Relaxed)
            })
            .collect();
        assert!(flips.windows(2).all(|w| w[1] > w[0]), "{flips:?}");
        // Even when a flip wait begins on the tick another just ended on.
        let (tick, _) = next_tick(FLIP);
        assert!(tick > flips[3]);
    }

    #[test]
    fn overdue_clock_skips_ticks_but_never_reuses_one() {
        let interval = Duration::from_millis(60);
        // The first wait ended on tick 1, but this thread then lost 190 ms
        // to the OS scheduler. The next wait must not claim tick 2: that
        // deadline has passed. This is intentional catch-up, not a lost frame.
        let (tick, remaining) = tick_after(0, interval, Duration::from_millis(190), 1);
        assert_eq!(tick, 4);
        assert_eq!(remaining, Duration::from_millis(50));
        // If the caller chooses late-wait catch-up, it can consume tick 3
        // immediately, rather than waiting for tick 4. Either way it cannot
        // demand a consecutive tick after arbitrarily long descheduling.
        let (following, remaining) = tick_after(0, interval, Duration::from_millis(190), 4);
        assert_eq!(following, 5);
        assert_eq!(remaining, Duration::from_millis(110));
        assert_eq!(tick_after(11, Duration::ZERO, Duration::from_secs(5), 15), (16, Duration::ZERO));
    }
}
