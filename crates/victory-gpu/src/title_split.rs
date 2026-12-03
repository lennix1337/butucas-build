//! Where the title's present thread spends a frame (`VICTORY_TITLE_SPLIT=1`, off by default, read once).
//!
//! Question it answers: is the frame the title's own work, or are we in its way? The thread that calls
//! Present is timed from one present to the next and split into: running (its own CPU, from the thread's
//! cycle counter), waiting in our present wait (the line has not sent the frame before), waiting in our
//! frame wait (the tick), and the rest (blocked on the title's own joins and fences, or ready and not
//! running: the scheduler). The rest cannot be told apart here; a trace (`PROFILE=1`) does that. It also
//! splits the slowest 5 percent of the last frames from the median ones, so the part that grows is seen.
//!
//! Where the bytes are: none. Thread: the title's present thread, once a frame (two time reads and one
//! cycle read, about 1 us), and the log line from the same thread every 240 presents.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Whether `VICTORY_TITLE_SPLIT` is on.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TITLE_SPLIT"))
}

/// Microseconds the title's threads slept in our frame wait since the last present (`frame::wait`).
static FRAME_WAIT_US: AtomicU64 = AtomicU64::new(0);

/// `frame::wait` slept this long.
pub(crate) fn frame_waited(us: u64) {
    if on() {
        FRAME_WAIT_US.fetch_add(us, Relaxed);
    }
}

/// One frame of the present thread, microseconds.
#[derive(Clone, Copy)]
struct Frame {
    wall: u64,
    cycles: u64,
    present_wait: u64,
    frame_wait: u64,
}

const WINDOW: usize = 240;

struct State {
    last: Option<(Instant, u64)>,
    frames: Vec<Frame>,
    /// Thread cycles and thread time (100 ns) since the start: cycles per millisecond, whatever the clock does.
    total_cycles: u64,
    total_times: u64,
}

static STATE: Mutex<State> = Mutex::new(State { last: None, frames: Vec::new(), total_cycles: 0, total_times: 0 });

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
}

fn thread_cycles() -> u64 {
    let mut cycles = 0u64;
    // SAFETY: the calling thread's pseudo handle and a local out value.
    unsafe { QueryThreadCycleTime(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut cycles) };
    cycles
}

/// The thread's user plus kernel time in 100 ns (tick-grained: it only calibrates the cycle counter).
fn thread_times() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: the calling thread's pseudo handle and four local out values.
    unsafe { windows_sys::Win32::System::Threading::GetThreadTimes(windows_sys::Win32::System::Threading::GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) };
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    t(k) + t(u)
}

/// The title's present thread is at its present call, after it waited `present_wait_us` for the line.
pub(crate) fn at_present(present_wait_us: u64) {
    if !on() {
        return;
    }
    let (now, cycles, times) = (Instant::now(), thread_cycles(), thread_times());
    let frame_wait = FRAME_WAIT_US.swap(0, Relaxed);
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((then, was)) = s.last.replace((now, cycles)) {
        let frame = Frame {
            wall: now.duration_since(then).as_micros() as u64,
            cycles: cycles.saturating_sub(was),
            present_wait: present_wait_us,
            frame_wait,
        };
        s.total_cycles += frame.cycles;
        s.frames.push(frame);
    }
    s.total_times = times;
    if s.frames.len() >= WINDOW {
        let per_ms = (s.total_cycles as f64 / (s.total_times as f64 / 1e4)).max(1.0);
        let mut frames = std::mem::take(&mut s.frames);
        drop(s);
        report(&mut frames, per_ms);
    }
}

fn report(frames: &mut [Frame], cycles_per_ms: f64) {
    frames.sort_by_key(|f| f.wall);
    let n = frames.len();
    let mean = |set: &[Frame]| {
        let k = set.len().max(1) as f64;
        let sum = |g: fn(&Frame) -> u64| set.iter().map(g).sum::<u64>() as f64 / 1000.0 / k;
        let (wall, wait, frame) = (sum(|f| f.wall), sum(|f| f.present_wait), sum(|f| f.frame_wait));
        let run = set.iter().map(|f| f.cycles).sum::<u64>() as f64 / cycles_per_ms / k;
        format!("wall {wall:.2}, running {run:.2}, our present wait {wait:.2}, our frame wait {frame:.2}, rest {:.2}", wall - run - wait - frame)
    };
    tracing::info!(
        "the title's present thread, ms a frame over {n} frames (VICTORY_TITLE_SPLIT; rest = blocked on the title's own joins and fences, or ready and not running): \
         all: {}; median fifth: {}; slowest 5 percent: {}",
        mean(frames),
        mean(&frames[n * 2 / 5..n * 3 / 5]),
        mean(&frames[n - (n / 20).max(1)..])
    );
}
