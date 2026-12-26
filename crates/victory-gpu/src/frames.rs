//! The perf-drop line, always on, and frame times in a release build
//! (`VICTORY_FRAME_TIMES=1`, off by default).
//!
//! The perf-drop line (`E-GPU-PERF-DROP`, a warning): the frame times of each
//! 5 s window are judged at the window's end, and a window of the world whose p95
//! is over the target by more than a tenth ([`target_us`] and [`OVER`]: a
//! sixtieth of a second, or the cap's interval when it is longer) is a bad one.
//! A run of bad windows with the same cause is one line, said when it ends:
//! when it began, how long, the worst p50/p95/p99/max, and what held the frame
//! (pipelines the draws waited for, by name; paging; the phases the threads
//! were seen in, from the freeze watchdog's sampling). Nothing is said of a
//! window that meets the target, and none of a loading screen or a menu (fewer
//! than a quarter of the world's draws a frame). A run's summary line
//! (`E-GPU-PERF-SUMMARY`) follows every 5 minutes if anything was bad. The cost
//! is the work of `presented` at a window's end (a sort of 300 numbers, a few
//! locks, one read of the PC's counters), once in 5 s.
//!
//! The rest of this note: the diagnostics build's frame-rate line and its "frame times,
//! ms:" line, in the same words and at the same pace, so that
//! `scripts/capture/capture.sh` with `RELEASE=1` measures what players run.
//! Logged at info under the target `victory_gpu::frames`
//! (`VICTORY_LOG=warn,victory_gpu::frames=info`).
//!
//! The pace matters: capture.sh starts measuring after three frame-rate
//! lines in a row agree. The diagnostics build writes one every five
//! seconds (the rate over the last second, `host::Meter`); one a second
//! here made three lines three seconds, so release runs were measured
//! from some 17 s earlier in the title's loading, through its hitches.

use std::sync::Mutex;

/// A window whose p95 is over the target by more than this factor is bad: a
/// frame at the sixtieth that comes at 16.7 to 18 ms by the display's pace is
/// not a drop.
const OVER: f64 = 1.1;
/// A run of bad windows is said at this many, even if it goes on.
const RUN_MOST: u32 = 12;
/// The summary line, one each this often (microseconds of window time).
const SUMMARY_EVERY_US: u64 = 300_000_000;

/// The frame-rate line: the rate over the last second or more, one each
/// this often (the diagnostics build's `host::Meter`).
const RATE_EVERY_US: u64 = 5_000_000;
/// The frame-rate line's window.
const RATE_OVER_US: u64 = 1_000_000;
/// The frame times line, one each this often.
const TIMES_EVERY_US: u64 = 5_000_000;

/// Presents since the last window, their times (microseconds), and when the
/// last present, window and lines were.
struct Count {
    times: Vec<u64>,
    /// QPC samples at the end of each interval, only for the opt-in trace.
    qpc_ticks: Vec<u64>,
    /// First boundary of the current interval batch, not an interpolated tick.
    batch_start_qpc: Option<u64>,
    total_intervals: u64,
    frames: u64,
    last_present: u64,
    last_qpc: Option<u64>,
    since: u64,
    last_rate: u64,
    last_times: u64,
}

/// Said once, with the first presentation in diagnostics or first frame-rate
/// line in release: the value each switch of the combined run has in this process (the
/// layer reads each once; "-" is unset). Without it a log cannot tell a switch the launcher did not pass from one
/// that was passed and logs nothing.
fn switches_once() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        let names = [
            // Capture the settings inherited from the player's saved panel.
            // These are requests; the DLSS/FG initialization lines report
            // separately whether the GPU actually accepted them.
            "VICTORY_CONSOLE",
            "VICTORY_NATIVE_1440P",
            "VICTORY_DISPLAY_WIDE",
            "VICTORY_DLSS",
            "VICTORY_DLSS_MODE",
            "VICTORY_DLSS_PRESET",
            "VICTORY_REFLEX",
            "VICTORY_LOD_SCALE",
            "VICTORY_FRAME_INTERVAL_MS",
            "VICTORY_FRAMEGEN",
            "VICTORY_FRAMEGEN_X",
            "VICTORY_FRAME_GEN",
            "VICTORY_FRAME_GEN_FRAMES",
            "VICTORY_XESS_FG",
            "VICTORY_NATIVE_R2",
            "VICTORY_NATIVE_RING",
            "VICTORY_ASYNC_COMPUTE",
            "VICTORY_ASYNC_RANGES",
            "VICTORY_STORE_MARKS",
            "VICTORY_STORE_MARKS_CHECK",
            "VICTORY_STORE_MARKS_TYPED",
            "VICTORY_STORE_MARKS_NARROW",
            "VICTORY_STORE_MARKS_CENSUS",
            "VICTORY_LOOP_LANE_EXIT",
            "VICTORY_NATIVE_PASSES",
            "VICTORY_UPSCALE_MIP_BIAS",
            "VICTORY_FORCE_ANISO",
            "VICTORY_PRESENT_DEADLINE",
            "VICTORY_FRAME_PACER",
            "VICTORY_FRAME_PACER_OFF",
            "VICTORY_FENCE_PARK",
            "VICTORY_FIXED_STATE_DEDUPE",
            "VICTORY_TEXTURE_READ_CAP",
            "VICTORY_HEAP_KEEP_SPARSE",
            "VICTORY_SEND_IDLE_TRIM",
            "VICTORY_POOL_MAPPED_PRESSURE_ZERO",
            "VICTORY_KEPT_MOVE",
            "VICTORY_SNAPSHOT_PRESSURE_CAP",
            "VICTORY_MIPS_KEPT_CAP",
            "VICTORY_KEPT_MIPS_MB",
            "VICTORY_JOIN_RANGES_IN_PLACE",
            "VICTORY_MEMORY_FAULT_SCRATCH",
            "VICTORY_VIEW_HASH_INDEX",
            "VICTORY_VIEW_SHAPE_COMPACT",
        ];
        let set: Vec<String> = names
            .iter()
            .map(|n| format!("{n}={}", std::env::var(n).unwrap_or_else(|_| "-".into())))
            .collect();
        tracing::info!(target: "victory_gpu::frames", "switches in this process: {}", set.join(" "));
    });
}

/// What a present writes.
#[derive(Debug, Default, PartialEq)]
struct Lines {
    /// Frames per second and ms per frame.
    rate: Option<(f64, f64)>,
    /// Each frame's time since the last line, in microseconds.
    times: Option<Vec<u64>>,
    /// The matching presentation boundary for each frame time (QPC ticks).
    qpc_ticks: Option<Vec<u64>>,
    /// A tail violation, available at its present rather than five seconds later.
    hitch_us: Option<u64>,
    /// Consecutive real QPC boundaries, when both were sampled.
    qpc_interval: Option<u64>,
    interval_index: u64,
    interval_start_qpc: Option<u64>,
    batch_start_qpc: Option<u64>,
}

impl Count {
    const fn new() -> Self {
        Count { times: Vec::new(), qpc_ticks: Vec::new(), batch_start_qpc: None, total_intervals: 0, frames: 0, last_present: 0, last_qpc: None, since: 0, last_rate: 0, last_times: 0 }
    }

    /// A frame presented at `now` (microseconds).
    fn presented(&mut self, now: u64, qpc: Option<u64>) -> Lines {
        let mut lines = Lines::default();
        if self.last_present > 0 {
            let interval = now.saturating_sub(self.last_present);
            if self.times.is_empty() {
                self.batch_start_qpc = self.last_qpc;
            }
            self.total_intervals += 1;
            lines.interval_index = self.total_intervals;
            lines.interval_start_qpc = self.last_qpc;
            self.times.push(interval);
            lines.hitch_us = (interval > 50_000).then_some(interval);
            lines.qpc_interval = qpc.zip(self.last_qpc).and_then(|(end, start)| end.checked_sub(start));
            if let Some(qpc) = qpc {
                self.qpc_ticks.push(qpc);
            }
            self.frames += 1;
        }
        self.last_present = now;
        self.last_qpc = qpc;
        if self.since == 0 {
            (self.since, self.last_rate, self.last_times) = (now, now, now);
            return lines;
        }
        if now >= self.since + RATE_OVER_US {
            let ms = (now - self.since) as f64 / 1e3 / self.frames.max(1) as f64;
            (self.since, self.frames) = (now, 0);
            if now >= self.last_rate + RATE_EVERY_US {
                self.last_rate = now;
                lines.rate = Some((1000.0 / ms, ms));
            }
        }
        if now >= self.last_times + TIMES_EVERY_US {
            lines.times = Some(std::mem::take(&mut self.times));
            lines.batch_start_qpc = self.batch_start_qpc.take();
            if !self.qpc_ticks.is_empty() {
                lines.qpc_ticks = Some(std::mem::take(&mut self.qpc_ticks));
            }
            self.last_times = now;
        }
        lines
    }
}

static COUNT: Mutex<Count> = Mutex::new(Count::new());

/// Match the integral acceptance clock and its strict >50 ms boundary.
/// Do not let the rounded microsecond clock override a valid QPC interval.
fn hitch_ms(lines: &Lines, hz: u64) -> Option<f64> {
    if let Some(ticks) = lines.qpc_interval.filter(|_| hz != 0) {
        return (u128::from(ticks) * 20 > u128::from(hz)).then(|| ticks as f64 * 1_000.0 / hz as f64);
    }
    lines.hitch_us.map(|us| us as f64 / 1e3)
}

/// Draws run and frames presented as of the last frame-rate line, for the
/// draws a frame since it: capture.sh tells the world from the loading
/// screens by that count (a world frame has thousands, a loading screen a
/// handful), so a release run can start measuring on the first steady world
/// lines instead of waiting out a fixed time.
#[cfg(not(feature = "diagnostics"))]
static AT_RATE: Mutex<(u64, u64, u64)> = Mutex::new((0, 0, 0));
/// Frames presented so far, counted here.
#[cfg(not(feature = "diagnostics"))]
static PRESENTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Frames presented so far.
#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
pub(crate) fn presents() -> u64 {
    PRESENTS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(feature = "diagnostics"))]
fn on() -> bool {
    crate::toggled_off!("VICTORY_FRAME_TIMES")
}

/// `VICTORY_FRAME_QPC=1` (off by default, release only): record the actual QPC tick of
/// every call to `presented`, then write one batch beside its five-second frame-times
/// line. The tick marks the CPU's presentation boundary, not display scanout or GPU
/// completion. QPC permits alignment with DXGI ETW without interpolating a frame's time.
/// No file write or extra lock happens at each present. The additional Vec
/// stores eight bytes per interval and can occasionally grow under Count's
/// existing lock; that overhead must be measured before comparing release p99.
#[cfg(not(feature = "diagnostics"))]
fn frame_qpc() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_FRAME_QPC").is_ok_and(|v| v == "1"))
}

/// Independent low-volume player receipt: no switch-stat dump or FPS meter.
/// Batches include sequence numbers so dropped log lines are detectable.
#[cfg(not(feature = "diagnostics"))]
fn frame_journal() -> bool {
    crate::asked_for!("VICTORY_FRAME_JOURNAL")
}

/// A partial/mixed QPC batch cannot certify exact interval boundaries.
#[cfg(any(not(feature = "diagnostics"), test))]
fn journal_boundaries(start: Option<u64>, ends: Option<&[u64]>, count: usize) -> Option<(u64, &[u64])> {
    let start = start.filter(|&v| v != 0)?;
    let ends = ends?;
    (ends.len() == count && ends.first().is_some_and(|&v| v >= start)
        && ends.windows(2).all(|w| w[1] >= w[0])).then_some((start, ends))
}

#[cfg(not(feature = "diagnostics"))]
fn qpc_now() -> u64 {
    let mut ticks = 0i64;
    // SAFETY: QueryPerformanceCounter receives a valid writable pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

#[cfg(not(feature = "diagnostics"))]
fn qpc_hz() -> u64 {
    static HZ: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *HZ.get_or_init(|| {
        let mut hz = 0i64;
        // SAFETY: QueryPerformanceFrequency receives a valid writable pointer.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut hz) };
        hz.max(1) as u64
    })
}

/// `VICTORY_PRESENT_LOG=<file>` (`ab` builds): the performance counter at each present, eight
/// bytes each, for a sampler of stacks outside to tell long frames' samples from the others'.
#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
fn present_log() {
    use std::io::Write;
    static FILE: std::sync::OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("VICTORY_PRESENT_LOG")?;
        Some(Mutex::new(std::io::BufWriter::with_capacity(1024, std::fs::File::create(path).ok()?)))
    });
    if let Some(file) = file {
        let mut at = 0i64;
        // SAFETY: a plain query.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut at) };
        let _ = file.lock().unwrap_or_else(|e| e.into_inner()).write_all(&at.to_le_bytes());
    }
}

/// A frame was presented: every five seconds the window's frame times are
/// judged ([`window`]), and with `VICTORY_FRAME_TIMES=1` the frame-rate line
/// (the last second's) and the frame times are logged.
pub(crate) fn presented() -> Option<u64> {
    // (A diagnostics build writes these lines from `host::Meter`; only the perf-drop window runs there.)
    // Capture effective launch settings in diagnostics too; its frame-rate
    // lines come from Meter instead of the release-only branch below.
    #[cfg(feature = "diagnostics")]
    switches_once();
    #[cfg(not(feature = "diagnostics"))]
    let verbose = on();
    #[cfg(not(feature = "diagnostics"))]
    let journal = frame_journal();
    let now = crate::host::now_us();
    #[cfg(not(feature = "diagnostics"))]
    let qpc = (journal || (verbose && frame_qpc())).then(|| crate::flight::hitch_boundary_qpc().unwrap_or_else(qpc_now)).filter(|&v| v != 0);
    #[cfg(feature = "diagnostics")]
    let qpc = None;
    #[cfg(not(feature = "diagnostics"))]
    let mut presents = 0;
    #[cfg(not(feature = "diagnostics"))]
    if verbose {
        #[cfg(feature = "ab")]
        present_log();
        presents = PRESENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    }
    let lines = COUNT.lock().unwrap_or_else(|e| e.into_inner()).presented(now, qpc);
    // A separate receipt for each tail interval also preserves hitches in
    // the last unfinished batch, unless the log writer itself loses it.
    #[cfg(not(feature = "diagnostics"))]
    if journal && let Some(ms) = hitch_ms(&lines, qpc_hz()) {
        tracing::info!(target: "victory_gpu::frame_journal", interval=lines.interval_index, elapsed_us=now,
            qpc_start=?lines.interval_start_qpc, qpc_end=?qpc, hz=qpc_hz(), ms,
            world_hint=crate::freeze::in_world(), "base hitch (CPU present boundaries)");
    }
    // The ring's high-volume threads may keep only the last second. An
    // opt-in tail diagnostic asks for its dump at the offending present,
    // outside Count's lock, not at the end of the five-second batch.
    if crate::asked_for!("VICTORY_HITCH_FLIGHT_50") {
        #[cfg(not(feature = "diagnostics"))]
        let hz = qpc_hz();
        #[cfg(feature = "diagnostics")]
        let hz = 0;
        if let Some(ms) = hitch_ms(&lines, hz)
            && hitch_flight(crate::freeze::in_world(), ms, now, 50.0)
        {
            crate::flight::dump_async("hitch-over-50ms");
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    if verbose && let Some((fps, ms)) = lines.rate {
        let drawn = crate::draw::drawn();
        let dropped_ever = crate::draw::dropped_ever();
        let (draws, dropped, window) = {
            let mut at = AT_RATE.lock().unwrap_or_else(|e| e.into_inner());
            let frames = presents.saturating_sub(at.1).max(1) as f64;
            let per = [drawn.saturating_sub(at.0), dropped_ever.saturating_sub(at.2)].map(|n| n as f64 / frames);
            *at = (drawn, presents, dropped_ever);
            (per[0], per[1], frames)
        };
        // (What flickers in a cold run: a draw whose pipeline is not made yet is left out.)
        let making = crate::pipeline::making();
        tracing::info!(
            target: "victory_gpu::frames",
            "{fps:.1} fps, {ms:.1} ms/frame (release), {draws:.0} draws/frame, {dropped:.1} dropped, {making} pipelines being made"
        );
        crate::draw::drop_reasons_line(window);
        crate::frame::pace_report();
        switches_once();
        // The stats lines of the switches, which the diagnostics build writes from `host::Meter` and a release
        // build did not write at all (a run with the line absent could not tell a switch that was off from one
        // that was not reported).
        crate::host::switch_lines(window);
        #[cfg(feature = "ab")]
        {
            let t = crate::draw::TABLES_MADE.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed));
            tracing::info!(target: "victory_gpu::frames", "tables made {} slots {} named {} over {presents} presents", t[0], t[1], t[2]);
            let t = crate::draw::CBV_SNAPSHOTS.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed));
            tracing::info!(target: "victory_gpu::frames", "tables made again for a write over their constants {} let go at a cut of their list {}", t[0], t[1]);
            tracing::info!(target: "victory_gpu::frames", "dwords the title had written over before a landing came for them {}", crate::land::NEWER_KEPT.swap(0, std::sync::atomic::Ordering::Relaxed));
            crate::fresh::line();
            crate::draw::native_census::line();
            crate::draw::native::line();
            let t = crate::queue::lane_since_start();
            tracing::info!(target: "victory_gpu::frames", "the line's thread in this window, ms: worked {} empty {} stuck {} title at presents {} room {}; runs {} joined {} over {presents} presents", t[0], t[1], t[2], t[3], t[4], t[5], t[6]);
            let t = crate::draw::REST_USED.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed));
            tracing::info!(target: "victory_gpu::frames", "tables made from an earlier one's descriptors {} slots {}", t[0], t[1]);
            let t = crate::draw::TABLES_OF.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed));
            tracing::info!(target: "victory_gpu::frames", "tables of: with constants {} without {}; the rest seen this frame {} lately {} never {}; constants {} indexed {}", t[0], t[1], t[2], t[3], t[4], t[5], t[6]);
        }
    }
    if let Some(times) = lines.times {
        #[cfg(not(feature = "diagnostics"))]
        if verbose {
            let ms: Vec<String> = times.iter().map(|&us| format!("{:.1}", us as f64 / 1e3)).collect();
            tracing::info!(target: "victory_gpu::frames", "frame times, ms: {}", ms.join(" "));
            // Counts of real submitted presents and the SDK's reported FG
            // presentation output are different clocks. These cumulative
            // counts let offline reports subtract successive batches without
            // treating generated frames as rendered frames or scanout events.
            let (fg_on, fg_shown) = if crate::xess::asked() {
                crate::xess::presentation_totals()
            } else {
                crate::streamline::presentation_totals()
            };
            tracing::info!(
                target: "victory_gpu::frames",
                "rendered present intervals in batch: {}; FG-on base presents since start: {fg_on}; SDK-reported frames presented with FG since start: {fg_shown} (not measured display scanouts)",
                times.len()
            );
            if let Some(ticks) = &lines.qpc_ticks {
                // A dynamic on/off of FRAME_TIMES while QPC is enabled can
                // leave a partial batch: do not export an incorrectly aligned
                // tick sequence or panic in a measurement build.
                if times.len() == ticks.len() {
                    let ticks = ticks.iter().map(u64::to_string).collect::<Vec<_>>();
                    tracing::info!(target: "victory_gpu::frames", "frame ends, qpc hz={}: {}", qpc_hz(), ticks.join(" "));
                    // One wall-clock/QPC bracket per batch gives a bounded UTC
                    // projection for paging.csv. The actual presentation timestamps
                    // above are still QPC ticks; UTC is only an estimate because the
                    // system clock is read somewhere between these two QPC reads.
                    // This is never done per frame, or while Count's lock is held.
                    let lo = qpc_now();
                    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                    let hi = qpc_now();
                    if let Ok(epoch) = epoch {
                        tracing::info!(
                            target: "victory_gpu::frames",
                            "frame qpc utc anchor: unix_ns={} qpc_lo={lo} qpc_hi={hi} hz={}",
                            epoch.as_nanos(), qpc_hz()
                        );
                    }
                }
            }
        }
        let world = window(&times, now);
        #[cfg(feature = "diagnostics")]
        let _ = world;
        #[cfg(not(feature = "diagnostics"))]
        if journal {
            let first = lines.interval_index.saturating_sub(times.len() as u64).saturating_add(1);
            let (fg_on, fg_shown) = if crate::xess::asked() {
                crate::xess::presentation_totals()
            } else {
                crate::streamline::presentation_totals()
            };
            let boundaries = journal_boundaries(lines.batch_start_qpc, lines.qpc_ticks.as_deref(), times.len());
            if let Some((start, ends)) = boundaries {
                tracing::info!(target: "victory_gpu::frame_journal", first, last=lines.interval_index, elapsed_us=now,
                    world_window=?world, hz=qpc_hz(), qpc_start=start, qpc_ends=?ends,
                    fg_on, fg_shown, "base interval batch (CPU present boundaries)");
            } else {
                tracing::info!(target: "victory_gpu::frame_journal", first, last=lines.interval_index, elapsed_us=now,
                    world_window=?world, intervals_us=?times, fg_on, fg_shown,
                    "base interval batch (QPC incomplete)");
            }
        }
    }
    qpc
}

// --- the perf-drop line -----------------------------------------------------

/// p50, p95, p99 and max of frame times (microseconds), in milliseconds; none for no frames.
fn percentiles(times: &[u64]) -> Option<[f64; 4]> {
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    let last = sorted.len().checked_sub(1)?;
    let at = |p: usize| sorted[(last * p / 100).min(last)] as f64 / 1e3;
    Some([at(50), at(95), at(99), sorted[last] as f64 / 1e3])
}

/// One window, judged.
struct Judged {
    /// Seconds since the start at the window's start, and its length in microseconds.
    at_s: u64,
    len_us: u64,
    /// p50, p95, p99 and max, in milliseconds.
    ms: [f64; 4],
    /// What held the frame: a short key to fold runs by, and the details.
    cause: String,
    detail: String,
}

/// A run of bad windows of one cause.
struct Run {
    at_s: u64,
    windows: u32,
    len_us: u64,
    worst: [f64; 4],
    cause: String,
    /// The details of the worst window.
    detail: String,
}

/// What the run of windows has been so far.
struct Perf {
    /// The window before's end ([`crate::host::now_us`]; 0: none), the draws then and the paging then.
    prev: Option<(u64, u64, crate::freeze::PagingMark)>,
    run: Option<Run>,
    windows: u64,
    bad: u64,
    bad_us: u64,
    /// The worst p95 and when (seconds).
    worst: Option<(f64, u64)>,
    last_summary: u64,
    /// The capture folder the first bad window of the asked cause started (`VICTORY_RECORD_ON_DROP`).
    #[cfg_attr(not(all(windows, feature = "diagnostics")), allow(dead_code))]
    recorded: Option<String>,
}

/// `VICTORY_RECORD_ON_DROP` (off by default; read once; with `VICTORY_RECORD`, docs/replay.md,
/// a diagnostics build): `card` (or `1`) starts the frame recorder at the first bad window whose
/// cause is the card (a thread waiting for it: phase "waiting for the card..."), `any` at the first
/// bad window of any cause, in the way of the `go` trigger file; the line names the folder. The
/// capture stands the title still some 25 s, so a run that asks for it is a diagnostics run.
#[cfg(all(windows, feature = "diagnostics"))]
fn record_on_drop() -> Option<bool> {
    static ON: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_RECORD_ON_DROP").ok()?.trim() {
        "any" => Some(true),
        "card" | "1" => Some(false),
        _ => None,
    })
}

static PERF: Mutex<Perf> = Mutex::new(Perf { prev: None, run: None, windows: 0, bad: 0, bad_us: 0, worst: None, last_summary: 0, recorded: None });

/// `VICTORY_FLIGHT_ON_SEVERE_DROP=1`: reserve a separate flight dump for
/// the first world window with p95 of at least 100 ms. Startup freezes can
/// exhaust the watchdog's first-three quota before the slowdown starts.
fn severe_flight(world: bool, p95_ms: f64) -> bool {
    static TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    world && p95_ms >= 100.0 && crate::asked_for!("VICTORY_FLIGHT_ON_SEVERE_DROP")
        && crate::flight::on() && !TAKEN.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// `VICTORY_FLIGHT_ON_HITCH` (on unless `0`; only with the severe-drop dump
/// asked for): by default a flight dump for a world window whose slowest frame took 100 ms
/// or more though its p95 did not (a hitch, where [`severe_flight`] wants a
/// window slow all through), at most three a run and not within 20 s of the last.
/// `VICTORY_HITCH_FLIGHT_50=1` instead requests the hitch dump at the present
/// that just exceeded 50 ms, before the busy threads overwrite their rings.
/// This is an opt-in diagnostic, not a clean performance measurement.
/// In the capture floor-ctl2 the one severe-drop dump went to the load's windows
/// (p95 over 100 ms at 61 s), and a 113 ms frame of the world at 107 s, in which the send
/// thread stood 93 ms in `ExecuteCommandLists`, had no ring to read. It only decides
/// whether a file is written, on a thread of its own, so nothing the title or the
/// card does changes.
fn hitch_flight(world: bool, max_ms: f64, now_us: u64, threshold_ms: f64) -> bool {
    static TAKEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if max_ms < threshold_ms || !crate::asked_for!("VICTORY_FLIGHT_ON_SEVERE_DROP") || !crate::flight::on() || !crate::toggled!("VICTORY_FLIGHT_ON_HITCH") {
        return false;
    }
    // In a capture, the script's freshly created world marker is stronger
    // than the approximate internal world heuristic. Do not spend the
    // diagnostic budget on loading screens before that boundary.
    static MARKER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let marker = MARKER.get_or_init(|| std::env::var_os("VICTORY_HITCH_GAMEPLAY_MARKER")
        .filter(|p| !p.is_empty()).map(std::path::PathBuf::from));
    let explicit = crate::asked_for!("VICTORY_HITCH_FLIGHT_50") && marker.is_some();
    if !(if explicit { marker.as_ref().is_some_and(|p| p.is_file()) } else { world }) {
        return false;
    }
    let last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    // Diagnostic-only, bounded controls. More dumps can themselves perturb
    // the frame; use a separate diagnostic capture, never an acceptance run.
    static EXPLICIT_LIMITS: std::sync::OnceLock<(u32, u64)> = std::sync::OnceLock::new();
    let (budget, spacing) = if explicit {
        *EXPLICIT_LIMITS.get_or_init(|| {
            let budget = std::env::var("VICTORY_HITCH_FLIGHT_BUDGET").ok().and_then(|s| s.parse::<u32>().ok()).unwrap_or(8).clamp(1, 24);
            let spacing_ms = std::env::var("VICTORY_HITCH_FLIGHT_SPACING_MS").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(2000).clamp(500, 20_000);
            (budget, spacing_ms * 1000)
        })
    } else { (3, 20_000_000) };
    if TAKEN.load(std::sync::atomic::Ordering::Relaxed) >= budget || (last != 0 && now_us.saturating_sub(last) < spacing) {
        return false;
    }
    LAST.store(now_us, std::sync::atomic::Ordering::Relaxed);
    TAKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

impl Run {
    fn text(&self, target_ms: f64) -> String {
        format!(
            "perf drop: at={}s for={:.0}s windows={} target={target_ms:.1}ms p50={:.1}ms p95={:.1}ms p99={:.1}ms max={:.1}ms cause={} {}",
            self.at_s,
            self.len_us as f64 / 1e6,
            self.windows,
            self.worst[0],
            self.worst[1],
            self.worst[2],
            self.worst[3],
            self.cause,
            self.detail,
        )
    }
}

impl Perf {
    /// A window that met the target, was not the world's, or had no frames: ends the run.
    fn good(&mut self) -> Option<Run> {
        self.run.take()
    }

    /// A bad window: folds into the run of its cause; a run of another cause, or one
    /// of [`RUN_MOST`] windows, is returned to be said.
    fn bad(&mut self, w: Judged) -> Option<Run> {
        self.bad += 1;
        self.bad_us += w.len_us;
        if self.worst.is_none_or(|(p95, _)| w.ms[1] > p95) {
            self.worst = Some((w.ms[1], w.at_s));
        }
        let said = match &mut self.run {
            Some(r) if r.cause == w.cause && r.windows < RUN_MOST => {
                r.windows += 1;
                r.len_us += w.len_us;
                if w.ms[1] > r.worst[1] {
                    r.detail = w.detail;
                }
                for (a, b) in r.worst.iter_mut().zip(w.ms) {
                    *a = a.max(b);
                }
                return None;
            }
            run => run.take(),
        };
        self.run = Some(Run { at_s: w.at_s, windows: 1, len_us: w.len_us, worst: w.ms, cause: w.cause, detail: w.detail });
        said
    }
}

/// The window of `times` (microseconds each frame took) that ended at `now`.
/// Which thread: the line's, at a present, once in 5 s.
fn window(times: &[u64], now: u64) -> Option<bool> {
    let target_us = crate::frame::target_us();
    let draws = crate::draw::drawn();
    let mut perf = PERF.lock().unwrap_or_else(|e| e.into_inner());
    let prev = perf.prev.replace((now, draws, crate::freeze::paging_mark()));
    // What the freeze watchdog saw is emptied every window, bad or not.
    let phases = crate::freeze::take_phases();
    let slow_list = crate::list::thin::take_slowest();
    let (at, drawn_before, mark) = prev?;
    let ms = percentiles(times)?;
    let per_frame = draws.saturating_sub(drawn_before) as f64 / times.len() as f64;
    let world = crate::freeze::in_world() && per_frame >= crate::pipeline::failures::WORLD_DRAWS / 4.0;
    let dump = severe_flight(world, ms[1]) || (!crate::asked_for!("VICTORY_HITCH_FLIGHT_50") && hitch_flight(world, ms[3], now, 100.0));
    let mut said = Vec::new();
    if !world {
        said.extend(perf.good());
    } else {
        perf.windows += 1;
        if ms[1] * 1e3 <= target_us as f64 * OVER {
            said.extend(perf.good());
        } else {
            let pipes = crate::freeze::pipeline_waits(at);
            let paging = crate::freeze::paging_since(&mark);
            let cause = if pipes.as_ref().is_some_and(|p| p.0 >= 50 || p.1 > 0) {
                "pipeline".to_string()
            } else if paging.as_ref().is_some_and(|p| p.1) {
                "paging".to_string()
            } else if let Some((name, _, _)) = phases.first() {
                format!("phase:{name}")
            } else {
                "unattributed".to_string()
            };
            let top: Vec<String> = phases
                .iter()
                .take(3)
                .map(|(n, ms, max_ms)| {
                    if *max_ms > 0 {
                        format!("'{n}' {ms} ms (max {max_ms} ms)")
                    } else {
                        format!("'{n}' {ms} ms")
                    }
                })
                .collect();
            let slow_calls = crate::freeze::slow_in_window(now.saturating_sub(at), 3)
                .map_or_else(String::new, |s| format!(" slow_calls=[{s}]"));
            let slow_list_text = slow_list
                .map_or_else(String::new, |s| format!(" slow_list=[{s}]"));
            #[cfg_attr(not(all(windows, feature = "diagnostics")), allow(unused_mut))]
            let mut detail = format!(
                "pipelines=[{}] phases=[{}]{}{}{}",
                pipes.map_or_else(|| "none waited for".to_string(), |(ms, drops, text)| format!("waited {ms} ms, {drops} draws dropped: {text}")),
                if top.is_empty() { "no thread was inside a named phase: the title's own CPU or the card".to_string() } else { top.join(", ") },
                paging.map_or_else(String::new, |p| format!(" {}", p.0)),
                slow_calls,
                slow_list_text,
            );
            #[cfg(all(windows, feature = "diagnostics"))]
            if perf.recorded.is_none()
                && let Some(any) = record_on_drop()
                && (any || cause.strip_prefix("phase:").is_some_and(|p| p.starts_with("waiting for the card")))
                && let Some(folder) = crate::replay::record::trigger()
            {
                perf.recorded = Some(folder.display().to_string());
                detail.push_str(&format!(" recorded={}", folder.display()));
            }
            let judged = Judged { at_s: at / 1_000_000, len_us: now.saturating_sub(at), ms, cause, detail };
            said.extend(perf.bad(judged));
        }
    }
    let target_ms = target_us as f64 / 1e3;
    let mut lines: Vec<(&str, String)> = said.iter().map(|r| ("E-GPU-PERF-DROP", r.text(target_ms))).collect();
    if perf.last_summary == 0 {
        perf.last_summary = now;
    } else if now.saturating_sub(perf.last_summary) >= SUMMARY_EVERY_US {
        perf.last_summary = now;
        lines.extend(summary(&mut perf, now, target_ms));
    }
    drop(perf);
    if dump {
        // Sample the actual adapter at the severe world drop, not just at startup.
        if let Some(memory) = crate::host::host().and_then(|h| h.video_memory()) {
            say_memory_at_drop(memory);
        }
        crate::host::memory_owners_at_drop();
        crate::flight::dump_async("severe-drop");
    }
    // (Said outside the lock: the log's counting takes its own.)
    for (_, text) in lines {
        match text.starts_with("perf drop") {
            true => tracing::warn!(target: "victory_gpu::frames", id = "E-GPU-PERF-DROP", "{text}"),
            false => tracing::warn!(target: "victory_gpu::frames", id = "E-GPU-PERF-SUMMARY", "{text}"),
        }
    }
    Some(world)
}

/// The card's memory as DXGI counts it for this process, said at a severe drop (`[local budget, local used,
/// nonlocal budget, nonlocal used]`, bytes). It has its own id: without one the line was counted as "-" in
/// the play summary, which could not say what it was.
fn say_memory_at_drop([local_budget, local_used, nonlocal_budget, nonlocal_used]: [u64; 4]) {
    tracing::warn!(target: "victory_gpu::frames", id = "E-GPU-PERF-DROP-MEMORY", local_budget, local_used, nonlocal_budget, nonlocal_used,
        "severe-drop DXGI process memory (bytes)");
}

/// The summary line, with the open run said first, if anything was bad or warned of.
fn summary(perf: &mut Perf, now: u64, target_ms: f64) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(run) = perf.run.take() {
        out.push(("E-GPU-PERF-DROP", run.text(target_ms)));
    }
    let warned: Vec<String> = victory_core::logging::warning_counts()
        .into_iter()
        .filter(|(id, _)| id != "E-GPU-PERF-SUMMARY")
        .map(|(id, n)| format!("{id}={n}"))
        .collect();
    if perf.bad > 0 || !warned.is_empty() {
        out.push((
            "E-GPU-PERF-SUMMARY",
            format!(
                "play summary: at={}s windows={} over_target={} time_over={:.0}s worst_p95={} warnings: {}",
                now / 1_000_000,
                perf.windows,
                perf.bad,
                perf.bad_us as f64 / 1e6,
                perf.worst.map_or_else(|| "-".to_string(), |(ms, at)| format!("{ms:.1}ms at {at}s")),
                if warned.is_empty() { "none".to_string() } else { warned.join(" ") },
            ),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Count, Judged, Perf, hitch_ms, percentiles};

    /// Keeps the `id` field of each event said while it is set.
    struct Ids(std::sync::Arc<std::sync::Mutex<Vec<Option<String>>>>);
    impl tracing::Subscriber for Ids {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool { true }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id { tracing::span::Id::from_u64(1) }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Find(Option<String>);
            impl tracing::field::Visit for Find {
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "id" { self.0 = Some(value.to_owned()); }
                }
                fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
            }
            let mut find = Find(None);
            event.record(&mut find);
            self.0.lock().unwrap().push(find.0);
        }
    }

    #[test]
    fn the_memory_said_at_a_severe_drop_has_an_id_the_summary_can_count() {
        let said = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Ids(said.clone()), || super::say_memory_at_drop([11, 8, 15, 2]));
        assert_eq!(*said.lock().unwrap(), [Some("E-GPU-PERF-DROP-MEMORY".to_owned())]);
    }

    fn bad(at_s: u64, p95: f64, cause: &str) -> Judged {
        Judged { at_s, len_us: 5_000_000, ms: [p95 - 5.0, p95, p95 * 1.5, p95 * 2.0], cause: cause.into(), detail: format!("d{at_s}") }
    }

    #[test]
    fn percentiles_of_frame_times() {
        let times: Vec<u64> = (1..=100).map(|i| i * 1000).collect();
        assert_eq!(percentiles(&times), Some([50.0, 95.0, 99.0, 100.0]));
        assert_eq!(percentiles(&[]), None);
    }

    #[test]
    fn bad_windows_of_one_cause_are_one_run_said_when_it_ends() {
        let mut p = Perf { prev: None, run: None, windows: 0, bad: 0, bad_us: 0, worst: None, last_summary: 0, recorded: None };
        assert!(p.bad(bad(10, 25.0, "pipeline")).is_none());
        assert!(p.bad(bad(15, 31.0, "pipeline")).is_none());
        assert!(p.bad(bad(20, 20.0, "pipeline")).is_none());
        let run = p.good().expect("the run ends with a good window");
        assert_eq!((run.at_s, run.windows, run.worst[1], run.detail.as_str()), (10, 3, 31.0, "d15"));
        assert!(run.text(16.7).contains("for=15s windows=3 target=16.7ms"), "{}", run.text(16.7));
        assert!(run.text(16.7).contains("p95=31.0ms p99=46.5ms max=62.0ms"));
        assert!(p.good().is_none(), "a good window after a good one says nothing");
        assert_eq!(p.worst, Some((31.0, 15)));
    }

    #[test]
    fn a_new_cause_ends_the_run_before() {
        let mut p = Perf { prev: None, run: None, windows: 0, bad: 0, bad_us: 0, worst: None, last_summary: 0, recorded: None };
        assert!(p.bad(bad(10, 25.0, "pipeline")).is_none());
        let said = p.bad(bad(15, 25.0, "paging")).expect("the pipeline run is said");
        assert_eq!((said.cause.as_str(), said.windows), ("pipeline", 1));
        assert_eq!(p.run.as_ref().map(|r| r.cause.as_str()), Some("paging"));
    }

    /// 30 frames a second for `seconds`, from 1 s: the frame-rate lines.
    fn rates(seconds: u64) -> Vec<(u64, f64)> {
        let mut c = Count::new();
        let frame = 1_000_000 / 30;
        (0..seconds * 30)
            .filter_map(|i| {
                let now = 1_000_000 + i * frame;
                c.presented(now, None).rate.map(|(fps, _)| (now, fps))
            })
            .collect()
    }

    #[test]
    fn the_frame_rate_line_comes_every_five_seconds_as_in_diagnostics_builds() {
        // One a second made capture.sh's "three lines agree" three seconds
        // of the title's loading instead of fifteen.
        let lines = rates(31);
        assert_eq!(lines.len(), 5, "{lines:?}");
        for pair in lines.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= 5_000_000, "{lines:?}");
        }
    }

    #[test]
    fn the_frame_rate_is_the_last_seconds() {
        let mut c = Count::new();
        let mut now = 1_000_000;
        // Five seconds at 30 fps, then seven at 10 fps: the last line,
        // whose second was all at 10 fps, says 10.
        for _ in 0..150 {
            now += 33_333;
            c.presented(now, None);
        }
        let mut rate = None;
        for _ in 0..70 {
            now += 100_000;
            rate = c.presented(now, None).rate.or(rate);
        }
        let (fps, _) = rate.expect("a frame-rate line");
        assert!((fps - 10.0).abs() < 1.5, "{fps}");
    }

    #[test]
    fn frame_times_hold_every_frame_since_the_last_line() {
        let mut c = Count::new();
        let (mut all, mut lines, mut last) = (0, 0, 0);
        for i in 0..400u64 {
            if let Some(times) = c.presented(1_000_000 + i * 33_333, None).times {
                (all, lines, last) = (all + times.len(), lines + 1, i);
            }
        }
        // Frame `i` ends the `i`th frame time: none lost, none twice.
        assert_eq!((lines, all), (2, last as usize));
    }

    #[test]
    fn a_hitch_is_available_at_its_present_with_a_strict_fifty_ms_boundary() {
        let mut c = Count::new();
        c.presented(1_000_000, None);
        assert_eq!(c.presented(1_050_000, None).hitch_us, None);
        let hitch = c.presented(1_100_001, None);
        assert_eq!(hitch.hitch_us, Some(50_001));
        assert!(hitch.times.is_none());
    }

    #[test]
    fn hitch_diagnostic_prefers_exact_qpc_boundaries() {
        let mut c = Count::new();
        c.presented(1_000_000, Some(1_000_000));
        let equal = c.presented(1_050_001, Some(1_500_000));
        assert!(equal.hitch_us.is_some());
        assert_eq!(hitch_ms(&equal, 10_000_000), None);
        let greater = c.presented(1_100_001, Some(2_000_001));
        assert_eq!(greater.hitch_us, None);
        assert!(hitch_ms(&greater, 10_000_000).unwrap() > 50.0);
        c.presented(1_150_001, None);
        let gap = c.presented(1_200_002, Some(3_000_000));
        assert_eq!(gap.qpc_interval, None);
        assert_eq!(hitch_ms(&gap, 10_000_000), Some(50.001));
    }

    #[test]
    fn opt_in_qpc_has_one_real_boundary_per_interval() {
        let mut c = Count::new();
        // The first present has no preceding interval, so its QPC is not exported.
        let first = c.presented(1_000_000, Some(100));
        assert!(first.times.is_none());
        assert!(first.qpc_ticks.is_none());
        let mut reported = None;
        for i in 1..=205u64 {
            let lines = c.presented(1_000_000 + 25_000 * i, Some(100 + 250 * i));
            if lines.times.is_some() {
                reported = Some(lines);
                break;
            }
        }
        let reported = reported.expect("five-second block");
        let times = reported.times.expect("intervals");
        let qpc = reported.qpc_ticks.expect("matching QPC samples");
        assert_eq!(times.len(), 200);
        assert!(times.iter().all(|&v| v == 25_000));
        assert_eq!(qpc.len(), times.len());
        assert_eq!(qpc.first(), Some(&350));
        assert_eq!(qpc.last(), Some(&50_100));
        assert!(qpc.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn qpc_trace_off_keeps_only_original_interval_series() {
        let mut c = Count::new();
        c.presented(1_000_000, None);
        let lines = c.presented(6_000_000, None);
        assert_eq!(lines.times, Some(vec![5_000_000]));
        assert_eq!(lines.qpc_ticks, None);
    }

    #[test]
    fn journal_preserves_first_boundary_and_contiguous_ordinals() {
        let mut c = Count::new();
        c.presented(1_000_000, Some(100));
        for i in 1..=400u64 {
            let lines = c.presented(1_000_000 + 25_000 * i, Some(100 + 250 * i));
            assert_eq!(lines.interval_index, i);
            assert_eq!(lines.interval_start_qpc, Some(100 + 250 * (i - 1)));
            if i % 200 == 0 {
                let times = lines.times.unwrap();
                let (start, ends) = super::journal_boundaries(lines.batch_start_qpc, lines.qpc_ticks.as_deref(), times.len()).unwrap();
                assert_eq!(start, 100 + 250 * (i - 200));
                assert_eq!(ends.last(), Some(&(100 + 250 * i)));
            }
        }
        assert!(super::journal_boundaries(None, Some(&[200]), 1).is_none());
        assert!(super::journal_boundaries(Some(100), Some(&[200]), 2).is_none());
        assert!(super::journal_boundaries(Some(100), Some(&[200, 150]), 2).is_none());
    }
}
