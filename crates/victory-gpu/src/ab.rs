//! Diagnostics: switches that change while the title runs, so that one run
//! measures both sides in the same scene. `VICTORY_AB=<seconds>,<switch>[,<switch>..]`:
//! every so many seconds, at a present, the next phase begins; switch number
//! n is on in the phases whose number has bit n, so that all combinations
//! come one after another, again and again. Each phase's frame times are
//! logged at its end (the frames of its first second left out). A switch
//! named here does not go by its own variable any more.
//!
//! `VICTORY_AB=<seconds>r,<switch>..` (up to 24 of them) draws the switches of
//! each phase at random and gives the next phase the opposite of each: every
//! phase then says something about every switch, where all combinations of
//! 12 switches would take hours (`scripts/capture/abmany.py` reads it). The
//! first 0.3 s of such a phase are left out. Phases with a world frame's draws
//! only, so the load spends none of them.
//!
//! `VICTORY_AB_SHADERS=<folder>` (`pipeline/ab_shaders.rs`) is a switch of
//! these too: with `VICTORY_AB` unset it alone changes, as `2.2r`; with it set it
//! has to be named there. While such a switch is among them and the set's
//! pipelines are not made, every switch reads off and no phase is counted.
//!
//! `VICTORY_AB_FRAMES=1` (off by default): after each phase's line, a line with
//! every frame time the phase counted (`A/B frames <n> bits <b>: ..`), so that
//! `scripts/lab/lab.py` can give p95 and p99 over all the frames of a side and
//! an interval for them. One short string a phase, built at the present where
//! the phase ends, whose next 0.3 s are left out anyway.
//!
//! The length of a phase matters more than the number of pairs. With the
//! capture's camera turning, frame times of the runs of 19/12 had a period of
//! 2.2 s (0.2 s bins: -0.28 at a lag of 1.1 s, +0.44 at 2.2 s), so two phases of
//! 1.2 s side by side saw opposite halves of a turn: the difference of their
//! medians spread 2.8 ms with nothing changed, against 1.3 ms at 2.2 s (444 and
//! 241 pairs cut from 83 runs). Use a whole turn, `2.2r`.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

struct Asked {
    seconds: f64,
    /// Drawn at random (`r`), in opposite pairs.
    random: bool,
    switches: Vec<String>,
}

/// These switches choose a persistent representation; a phase change
/// cannot relabel existing entries or their accounting as the other mode.
fn fixed_mip_switch(text: &str) -> Option<&str> {
    text.split(',').skip(1).flat_map(|part| part.split('+')).map(str::trim)
        .find(|name| matches!(*name, "VICTORY_MIPS_GOING_FIFO" | "VICTORY_MIPS_BC_BASE"))
}

fn parse(text: &str) -> Option<Asked> {
    if fixed_mip_switch(text).is_some() {
        return None;
    }
    let mut parts = text.split(',').map(str::trim);
    let first = parts.next()?;
    let random = first.ends_with('r');
    let seconds = first.trim_end_matches('r').parse::<f64>().ok().filter(|s| *s > if random { 0.4 } else { 1.0 })?;
    let switches: Vec<String> = parts.filter(|s| !s.is_empty()).map(str::to_string).collect();
    (!switches.is_empty() && switches.len() <= if random { 24 } else { 8 }).then_some(Asked { seconds, random, switches })
}

/// The phase length of a comparison of shader sets asked for by itself: a whole turn of the
/// capture's camera (above).
#[cfg(windows)]
const SHADERS_ALONE: f64 = 2.2;

/// What a run with `VICTORY_AB` unset compares: the shader sets, if a folder of them is given.
fn unasked() -> Option<Asked> {
    #[cfg(windows)]
    if crate::pipeline::ab_shaders::on() {
        let switches = vec![crate::pipeline::ab_shaders::SWITCH.to_string()];
        return Some(Asked { seconds: SHADERS_ALONE, random: true, switches });
    }
    None
}

fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED.get_or_init(|| {
        let Ok(text) = std::env::var("VICTORY_AB") else { return unasked() };
        #[cfg(windows)]
        if crate::pipeline::ab_shaders::on() && !text.contains(crate::pipeline::ab_shaders::SWITCH) {
            println!("shader A/B: VICTORY_AB does not name VICTORY_AB_SHADERS: the set is not compared (unset VICTORY_AB, or name it)");
        }
        if let Some(name) = fixed_mip_switch(&text) {
            tracing::warn!(name, "A/B disabled: switch requires a fresh process; compare matched independent runs");
            return None;
        }
        parse(&text)
    }).as_ref()
}

/// `VICTORY_AB_FRAMES=1` (off by default, read once): each phase's frame times are logged too.
fn frames_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AB_FRAMES").is_some_and(|v| v == "1"))
}

/// The switches that are on now, a bit each.
static BITS: AtomicU32 = AtomicU32::new(0);

/// Whether `switch` is on now, if it is one of those that change.
pub(crate) fn pick(switch: &str) -> Option<bool> {
    bit(switch).map(on)
}

/// The number of `switch` among those that change.
pub(crate) fn bit(switch: &str) -> Option<u32> {
    // (`A+B` names one bit for both switches: they go on and off together.)
    Some(asked()?.switches.iter().position(|s| s.split('+').any(|one| one == switch))? as u32)
}

thread_local! {
    /// The switches this thread reads its own value of (a bit each), and those values:
    /// the translation replay (`list/thin/replay.rs`) runs one list twice on one thread,
    /// a switch off and on, while the other threads go by the phase.
    static HERE: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// Whether the switch of that number is on now.
pub(crate) fn on(bit: u32) -> bool {
    let (mask, value) = HERE.get();
    (if mask >> bit & 1 != 0 { value } else { BITS.load(Relaxed) }) >> bit & 1 != 0
}

/// This thread reads the switches of `mask` as `value` says until it is called again
/// (with 0, 0: by the phase, as every thread does).
pub(crate) fn here(mask: u32, value: u32) {
    HERE.set((mask, value));
}

/// The names of the switches that change, in the order of their bits.
pub(crate) fn names() -> &'static [String] {
    asked().map_or(&[], |a| &a.switches)
}

/// The switches on in phase `number` of `asked`.
fn bits_of(asked: &Asked, number: u64) -> u32 {
    let all = (1u64 << asked.switches.len()) as u32 - 1;
    if !asked.random {
        return number as u32 & all;
    }
    if number < 2 {
        return if number == 0 { 0 } else { all };
    }
    // (splitmix64 of the pair's number)
    let mut x = (number / 2).wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (if number.is_multiple_of(2) { x } else { !x }) as u32 & all
}

/// What the run has seen of the phase under way.
struct Phase {
    started: std::time::Instant,
    number: u64,
    /// The number of the first phase since `started`: a whole pair, or cycle of all switches.
    base: u64,
    /// Held: a shader set is compared and its pipelines are not made yet.
    held: bool,
    began: std::time::Instant,
    last: std::time::Instant,
    drawn: u64,
    frames: Vec<f32>,
    draws: u64,
    /// The threads' cycles when the first frame counted ended.
    cpu: Option<([u64; GROUPS.len()], u64, std::time::Instant, Vec<(String, u64)>)>,
}

/// The process's threads by name, for the CPU each phase took of them.
const GROUPS: [&str; 5] = ["list", "submit", "wide", "ours", "rest"];

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
}

/// The cycles of the process's threads so far, by group ([`GROUPS`]), and the
/// processor's own clock. `look`: also find threads started since (some
/// milliseconds: once a phase).
fn cycles(look: bool) -> ([u64; GROUPS.len()], u64, Vec<(String, u64)>) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadDescription, OpenThread, THREAD_QUERY_INFORMATION};
    static KNOWN: Mutex<Option<std::collections::HashMap<u32, (usize, usize, String)>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_default();
    let mut sum = [0; GROUPS.len()];
    // SAFETY: a snapshot of our own, walked with a sized entry; a thread's
    // handle is kept for as long as the process lives (its cycles stay
    // readable after it ends); the name is the system's, freed as asked.
    unsafe {
        let snapshot = if look { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) } else { INVALID_HANDLE_VALUE };
        if snapshot != INVALID_HANDLE_VALUE {
            let own = GetCurrentProcessId();
            let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == own
                    && let std::collections::hash_map::Entry::Vacant(new) = known.entry(entry.th32ThreadID)
                {
                    let thread = OpenThread(THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        let (mut name, mut text) = (std::ptr::null_mut(), String::new());
                        if GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                            let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                            text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                            LocalFree(name.cast());
                        }
                        let group = match text.strip_prefix("victory-") {
                            Some(t) if t.starts_with("list-") => 0,
                            Some(t) if t.starts_with("submit") => 1,
                            Some(t) if t.starts_with("wide") => 2,
                            Some(_) => 3,
                            None => 4,
                        };
                        // The name a thread is counted under in the per-thread list: its
                        // name without the number at its end, or its id when it has none.
                        let key = if text.is_empty() { format!("t{}", entry.th32ThreadID) } else { text.trim_end_matches(|c: char| c.is_ascii_digit() || c == '-').to_string() };
                        new.insert((thread as usize, group, key));
                    }
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        let mut by_name = std::collections::BTreeMap::<String, u64>::new();
        for (thread, group, key) in known.values() {
            let mut n = 0;
            QueryThreadCycleTime(*thread as *mut _, &mut n);
            sum[*group] += n;
            *by_name.entry(key.clone()).or_default() += n;
        }
        (sum, std::arch::x86_64::_rdtsc(), by_name.into_iter().collect())
    }
}

/// The frames' mean and p50/p90/p95/p99. None of the slow frames are removed
/// except the phase's first second (switch and pipeline settling).
fn summary(frames: &mut [f32]) -> (f32, f32, f32, f32, f32) {
    if frames.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }
    let mean = frames.iter().sum::<f32>() / frames.len() as f32;
    frames.sort_by(f32::total_cmp);
    (
        mean,
        frames[frames.len() / 2],
        frames[frames.len() * 9 / 10],
        frames[frames.len() * 95 / 100],
        frames[frames.len() * 99 / 100],
    )
}

/// The title's present ends on this thread. `change`: called when another
/// phase begins, before any switch changes, with what `switch` is and what it
/// will be.
pub(crate) fn presented(change: impl Fn(&str, bool, bool)) {
    let Some(asked) = asked() else {
        return;
    };
    static PHASE: Mutex<Option<Phase>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let drawn = crate::draw::drawn();
    let mut phase = PHASE.lock().unwrap_or_else(|e| e.into_inner());
    let p = phase.get_or_insert_with(|| Phase {
        started: now,
        number: 0,
        base: 0,
        held: false,
        began: now,
        last: now,
        drawn,
        frames: Vec::new(),
        draws: 0,
        cpu: None,
    });
    // A shader set not ready: every switch off, and the phases begin after those counted so far.
    #[cfg(windows)]
    let shaders = asked.switches.iter().position(|s| s == crate::pipeline::ab_shaders::SWITCH);
    #[cfg(windows)]
    if shaders.is_some() {
        if !crate::pipeline::ab_shaders::settled() {
            if p.number > p.base {
                let cycle = if asked.random { 2 } else { 1 << asked.switches.len() };
                p.base = (p.number / cycle + 1) * cycle;
            }
            (p.number, p.held, p.cpu, p.draws) = (p.base, true, None, 0);
            p.frames.clear();
            apply(asked, BITS.load(Relaxed), 0, &change);
            (p.last, p.drawn) = (now, drawn);
            return;
        }
        if p.held {
            (p.held, p.started, p.began) = (false, now, now);
            apply(asked, 0, bits_of(asked, p.number), &change);
        }
    }
    if (now - p.began).as_secs_f64() > if asked.random { 0.3 } else { 1.0 } {
        #[cfg(windows)]
        if shaders.is_some() && p.frames.is_empty() {
            crate::pipeline::ab_shaders::count_from();
        }
        p.frames.push((now - p.last).as_secs_f32() * 1000.0);
        p.draws += drawn.saturating_sub(p.drawn);
        if p.cpu.is_none() && p.number > 0 {
            let (sum, clock, named) = cycles(false);
            p.cpu = Some((sum, clock, now, named));
        }
    }
    (p.last, p.drawn) = (now, drawn);
    let number = p.base + ((now - p.started).as_secs_f64() / asked.seconds) as u64;
    if number == p.number {
        return;
    }
    // The load and its screens are no phase: the first one lasts until the world.
    if asked.random && p.number == 0 && (p.draws as f64) < 1000.0 * p.frames.len() as f64 {
        (p.started, p.began, p.draws) = (now, now, 0);
        p.frames.clear();
        return;
    }
    let (was, will) = (bits_of(asked, p.number), bits_of(asked, number));
    let cpu = p.cpu.take().map_or(String::new(), |(from, clock, at, named_from)| {
        let (to, tsc, named) = cycles(false);
        let a_ms = tsc.saturating_sub(clock) as f64 / (at.elapsed().as_secs_f64() * 1000.0).max(1.0);
        let frames = p.frames.len().saturating_sub(1).max(1) as f64;
        let text = GROUPS.iter().zip(to.iter().zip(from)).fold(", cpu ms a frame".to_string(), |text, (name, (to, from))| {
            format!("{text} {name} {:.2}", to.saturating_sub(from) as f64 / a_ms / frames)
        });
        // The same by thread name (numbers at its end left off; a thread with no name by its
        // id), the ones with 0.3 ms a frame and more, the most first: what a group is made of.
        let mut by: Vec<(&str, f64)> = named
            .iter()
            .map(|(key, to)| {
                let from = named_from.iter().find(|(k, _)| k == key).map_or(0, |(_, c)| *c);
                (key.as_str(), to.saturating_sub(from) as f64 / a_ms / frames)
            })
            .filter(|(_, ms)| *ms >= 0.3)
            .collect();
        by.sort_by(|a, b| b.1.total_cmp(&a.1));
        by.iter().fold(format!("{text}; by thread name"), |text, (key, ms)| format!("{text} {key} {ms:.2}"))
    });
    cycles(true);
    let (mean, median, most, p95, p99) = summary(&mut p.frames);
    let on: Vec<&str> = asked.switches.iter().enumerate().filter(|(n, _)| was >> n & 1 != 0).map(|(_, s)| s.as_str()).collect();
    tracing::info!(
        target: "victory_gpu::frames",
        "A/B phase {} bits {was} on [{}]: {} frames, mean {mean:.1} ms, median {median:.1}, p90 {most:.1}, p95 {p95:.1}, p99 {p99:.1}, {:.0} draws a frame{cpu}",
        p.number,
        on.join(" "),
        p.frames.len(),
        p.draws as f64 / p.frames.len().max(1) as f64
    );
    if frames_asked() {
        // (Sorted by `summary`: the order inside a phase is not kept, and nothing reads it.)
        let text = p.frames.iter().map(|ms| format!("{ms:.2}")).collect::<Vec<_>>().join(" ");
        tracing::info!(target: "victory_gpu::frames", "A/B frames {} bits {was}: {text}", p.number);
    }
    #[cfg(windows)]
    if let Some(n) = shaders {
        let draws = p.draws as f64 / p.frames.len().max(1) as f64;
        crate::pipeline::ab_shaders::phase(p.number, was >> n & 1 != 0, &p.frames, draws);
    }
    apply(asked, was, will, &change);
    (p.number, p.began, p.draws) = (number, now, 0);
    p.frames.clear();
}

/// The switches go from `was` to `will`.
fn apply(asked: &Asked, was: u32, will: u32, change: &impl Fn(&str, bool, bool)) {
    if was != will {
        for (n, switch) in asked.switches.iter().enumerate() {
            change(switch, was >> n & 1 != 0, will >> n & 1 != 0);
        }
    }
    BITS.store(will, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_and_seconds_are_read_and_frames_summed_up() {
        let a = parse("10, VICTORY_A,VICTORY_B").unwrap();
        let r = parse("1.2r,VICTORY_A,VICTORY_B").unwrap();
        assert!(r.random && (0..40).step_by(2).all(|n| bits_of(&r, n) ^ bits_of(&r, n + 1) == 3));
        assert_eq!((a.seconds, a.switches), (10.0, vec!["VICTORY_A".to_string(), "VICTORY_B".to_string()]));
        assert!(parse("10").is_none());
        assert!(parse("x,VICTORY_A").is_none());
        assert!(parse("0,VICTORY_A").is_none());
        assert!(parse("10,VICTORY_MIPS_GOING_FIFO").is_none());
        assert!(parse("10,VICTORY_A+VICTORY_MIPS_BC_BASE").is_none());
        assert!(parse("10,VICTORY_MIPS_TRIM_ONCE").is_some());
        assert_eq!(summary(&mut [30.0, 10.0, 20.0]), (20.0, 20.0, 30.0, 30.0, 30.0));
        assert_eq!(summary(&mut []), (0.0, 0.0, 0.0, 0.0, 0.0));
        let mut frames = (1..=100).map(|v| v as f32).collect::<Vec<_>>();
        assert_eq!(summary(&mut frames), (50.5, 51.0, 91.0, 96.0, 100.0));
        assert_eq!(pick("VICTORY_NONE_SUCH"), None);
    }
}
