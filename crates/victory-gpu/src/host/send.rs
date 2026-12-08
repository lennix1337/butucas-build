//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;
use super::gather::{ENTRY, Entry, MOST_GROUPS, schedule, write_entries};

pub(crate) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Whether a copy's many short runs are one gather dispatch over a table kept
/// in the submission's own memory, not a `CopyBufferRegion` each
/// (`VICTORY_COPY_BATCH=1`; off by default; A/B-able with
/// `VICTORY_AB=<s>,VICTORY_COPY_BATCH`; needs [`own`], read once).
///
/// A frame records some 730 copy commands (cardab run: 24 MB in 729 runs) for
/// the sends of changed ranges, each a command the submitting thread records
/// and the card's front end runs one after the other, with the destination's
/// state changed around them. Where one copy has [`BATCH_MIN`] or more runs of
/// at most [`BATCH_LEN`] bytes, those become entries of a table (source offset
/// in the memory, destination offset, bytes: 12 bytes an entry, laid out
/// beside the bytes in the same memory, so no hop is added) and one dispatch of
/// `gather`'s kernel does them; the longer runs keep their commands (the kernel
/// gives an entry one group of 32 threads, which is slow for a run of many
/// pages). Where the bytes are: the PC's memory is read by shaders on the card
/// through the bus exactly as the pairs already are; the destination gets the
/// same bytes in the same places, and runs that touch the same word go in
/// dispatches one behind the other (`gather::schedule`). Not measured in a run
/// yet: the line "runs of submissions' own sent in tables" says how many
/// commands it removes.
pub(crate) fn batch() -> bool {
    own() && crate::asked_for!("VICTORY_COPY_BATCH")
}

/// Runs a copy needs, at most [`BATCH_LEN`] bytes each, to be batched.
const BATCH_MIN: usize = 8;

/// The longest run that is an entry of a table.
const BATCH_LEN: usize = 4096;

/// Since the last frame-rate line, with [`batch`]: runs that went in tables,
/// dispatches that did them, copies they belonged to, bytes in them.
pub(super) static BATCHED: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

/// A compute shader's root signature and pipeline (made by [`build`]).
pub(super) struct Pass {
    pub(super) root: ID3D12RootSignature,
    pub(super) pso: ID3D12PipelineState,
}

/// Compiles `source` (its root signature inside it) and makes its pipeline,
/// named `label`. The scatter below and `super::gather` are made this way.
pub(super) fn build(host: &Host, source: &str, label: &'static str) -> Option<Pass> {
    let code = compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
    // SAFETY: the code lives through the calls; the root signature is
    // inside it.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
        let pso: ID3D12PipelineState = host
            .device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
            .ok()?;
        name(&pso, || label.into());
        Some(Pass { root, pso })
    }
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| build(host, SCATTER, "victory: changed words sent to the card")).as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    /// Made ahead by [`ahead`] (`VICTORY_FIRST_SEND_AHEAD`): [`give_back`]
    /// keeps it outside [`kept`] until the load is over or memory is pressured,
    /// so the first world send usually finds it despite later large sends.
    ahead: bool,
    /// Set on return to the spare pool, never while a submission owns it.
    idle_since: Option<std::time::Instant>,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// A submission that sends more than this is one of a load (a frame's send
/// 25 MB together), and when the last one was.
const LARGE: u64 = 48 << 20;
static LAST_LARGE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
/// How long after the last large send what was made ahead still stays: then
/// the load is over, and it was 1 GB of the PC's memory for the rest of the
/// run (run ntm2).
const LOAD_OVER: std::time::Duration = std::time::Duration::from_secs(120);

/// At most this much is kept (of the card's memory, with [`on_card`]).
/// `VICTORY_SEND_KEEP_MB=N` (off: 768, read once) keeps less of the PC's
/// memory: a frame sends 16 to 25 MB, so a spare of 256 MB should hold the
/// submissions in the air; the counter "made new" of [`lean_line`] says when
/// it does not (made on the submitting thread, 5.4 ms a frame in p4-1129-1516).
fn kept() -> u64 {
    if on_card() {
        return 256 << 20;
    }
    static MB: OnceLock<Option<u64>> = OnceLock::new();
    let lean = *MB.get_or_init(|| std::env::var("VICTORY_SEND_KEEP_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).map(|mb| mb.clamp(32, 768)));
    lean.map_or(768 << 20, |mb| mb << 20)
}

/// Bytes of the PC's memory the lean switches leave unmade or let go, since
/// the stats line before: [0] first-send memory not made ahead
/// (`VICTORY_FIRST_SEND_LEAN`), [1] spare memory let go over the lean cap,
/// [2] memory made new for a submission (every spare was too small), [3] spare
/// held now. Free RAM is the cause (findings, claude/ram-32).
pub(super) static LEAN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The "send memory" stats line when a lean switch is on.
pub(super) fn lean_line(frames: f64) -> Option<String> {
    if first_send_lean().is_none() && std::env::var_os("VICTORY_SEND_KEEP_MB").is_none() && !idle_trim_on() && !crate::memcensus::on() {
        return None;
    }
    let r = |i: usize| LEAN[i].swap(0, Ordering::Relaxed) as f64;
    let held = LEAN[3].load(Ordering::Relaxed) as f64;
    let peak = FLY[1].swap(FLY[0].load(Ordering::Relaxed), Ordering::Relaxed) as f64 / (1 << 20) as f64;
    Some(format!(
        "send memory (VICTORY_FIRST_SEND_LEAN, VICTORY_SEND_KEEP_MB; peak out with submissions {peak:.0} MB): {:.1} MB not made ahead, {:.1} MB let go over the cap, {:.2} made new a frame, spare held {:.0} MB",
        r(0) / (1 << 20) as f64,
        r(1) / (1 << 20) as f64,
        r(2) / frames,
        held / (1 << 20) as f64
    ))
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

/// a new send's capacity. the CPU still fills the same mapped upload or BAR
/// buffer and the card reads the same bytes until the submission finishes.
/// above `limit`, `give_back` must drop it, so spare capacity buys no reuse:
/// a 713 MiB send uses 713 MiB instead of 1024 MiB, with no byte hop changed.
fn memory_size(size: u64, limit: u64) -> Option<u64> {
    if size > limit {
        size.checked_next_multiple_of(u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT))
    } else {
        size.max(8 << 20).checked_next_power_of_two()
    }
}

/// A spare one that holds `size` bytes, else a new one; with whether it was
/// made just now.
fn memory(host: &Host, size: u64) -> Option<(Memory, bool)> {
    if size > LARGE {
        *LAST_LARGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    }
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            let mut m = spare.swap_remove(i);
            m.idle_since = None;
            LEAN[3].fetch_sub(m.size, Ordering::Relaxed);
            in_flight(m.size as i64);
            return Some((m, false));
        }
    }
    let capacity = memory_size(size, kept())?;
    LEAN[2].fetch_add(1, Ordering::Relaxed);
    let made = make(host, capacity);
    if let Some(m) = &made {
        in_flight(m.size as i64);
    }
    made.map(|m| (m, true))
}

/// Bytes of send memory out with submissions now, and their peak since the stats line (the memory census: peak use against
/// what is retained).
static FLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
fn in_flight(delta: i64) {
    // Saturating: keep the diagnostic count bounded even on an error path.
    let now = FLY[0]
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |held| Some(held.saturating_add_signed(delta)))
        .map_or(0, |before| before.saturating_add_signed(delta));
    FLY[1].fetch_max(now, Ordering::Relaxed);
}

/// New memory of exactly `size` bytes.
fn make(host: &Host, size: u64) -> Option<Memory> {
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
        ahead: false,
        idle_since: None,
    })
}

/// Whether `VICTORY_FIRST_SEND_AHEAD=1` (off by default, read once, so not
/// A/B-able): while the title loads, a thread of low priority makes one
/// send's memory of `VICTORY_FIRST_SEND_MB` (default 256, rounded up to a
/// power of two, 8 to 1024) and writes to each of its pages, and keeps it
/// in [`SPARE`]. The first send of the world, which takes every copy's first
/// bytes at once, then finds memory already made and mapped instead of
/// making it (the allocation, `MakeResident`) and faulting every page of it
/// in on the submitting thread, which stood still for seconds there (the
/// span "copies in the card's memory: taken"; [`take`] says where the time
/// went when it passes [`SLOW_TAKE_MS`]). Nothing is made when the process
/// is short of RAM or commit. The size is the memory's: a send that needs more makes
/// its own as before.
fn first_send_ahead() -> Option<u64> {
    static MB: OnceLock<Option<u64>> = OnceLock::new();
    *MB.get_or_init(|| {
        if !std::env::var_os("VICTORY_FIRST_SEND_AHEAD").is_some_and(|v| v == "1") {
            return None;
        }
        let mb = std::env::var("VICTORY_FIRST_SEND_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256);
        Some((mb.clamp(8, 1024) << 20).next_power_of_two())
    })
}

/// `VICTORY_FIRST_SEND_LEAN=1` (off, read once): the memory made ahead is
/// 256 MB, not `VICTORY_FIRST_SEND_MB`, when the PC has under that many GB
/// of RAM available as the title loads (the value of the switch, default 24:
/// the game holds 18 to 20 GB at once, and 1 GiB written page by page is 1 GB
/// resident for 2 minutes after the last large send). The first send then
/// makes what it lacks, as it did before the memory was made ahead.
fn first_send_lean() -> Option<u64> {
    static GB: OnceLock<Option<u64>> = OnceLock::new();
    *GB.get_or_init(|| {
        let v = std::env::var("VICTORY_FIRST_SEND_LEAN").ok()?;
        match v.trim() {
            "" | "0" => None,
            "1" => Some(24),
            n => n.parse::<u64>().ok(),
        }
    })
}

/// Called once a frame by the title's present: with
/// `VICTORY_FIRST_SEND_AHEAD=1`, starts the thread that makes the memory of
/// the first send ([`first_send_ahead`]).
pub(crate) fn ahead() {
    let Some(mut size) = first_send_ahead() else {
        return;
    };
    if let (Some(gb), Some(free)) = (first_send_lean(), crate::host::available_physical_ram())
        && free < gb << 30
        && size > 256 << 20
    {
        static SAID: std::sync::Once = std::sync::Once::new();
        let (free_gb, full_mb) = (free >> 30, size >> 20);
        SAID.call_once(|| {
            LEAN[0].fetch_add(size - (256 << 20), Ordering::Relaxed);
            tracing::info!(
                "first send ahead (VICTORY_FIRST_SEND_LEAN): {free_gb} GB of RAM available, under {gb}, so 256 MB are made ahead, not {full_mb} MB"
            );
        });
        size = 256 << 20;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let made = std::thread::Builder::new().name("victory-send-ahead".into()).spawn(move || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: the calling thread's own priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let Some(host) = crate::host::host() else {
                return;
            };
            // short of RAM or commit: the first send makes its own as before.
            if crate::residency::critical_commit() || crate::residency::pressured() {
                tracing::info!(id = "E-GPU-SEND-AHEAD-SKIPPED", "first send ahead (VICTORY_FIRST_SEND_AHEAD): short of RAM or commit, not made");
                return;
            }
            let began = std::time::Instant::now();
            let Some(mut memory) = make(host, size) else {
                return;
            };
            memory.ahead = true;
            // One write to each page of the mapping: the faults are ours
            // here, not the submitting thread's. (Upload memory is write
            // combined: it is only written, never read.)
            // SAFETY: inside the mapping of `memory.size` bytes, which
            // nobody else holds yet.
            unsafe {
                let base = memory.data as *mut u8;
                for at in (0..memory.size as usize).step_by(4096) {
                    base.add(at).write_volatile(0);
                }
            }
            tracing::info!(
                mb = size >> 20,
                ms = began.elapsed().as_millis() as u64,
                "first send ahead (VICTORY_FIRST_SEND_AHEAD): memory made and touched, kept for the first send of the world"
            );
            return_to_spares(memory);
        });
        if made.is_err() {
            tracing::warn!(id = "E-GPU-SEND-AHEAD-THREAD", "the first send ahead thread could not be started (VICTORY_FIRST_SEND_AHEAD)");
        }
    });
}

/// Removes the largest unprotected spares until the others fit `limit`.
/// `state` gives their bytes and first-send protection; the caller drops the
/// returned objects outside its lock.
fn trim_spare<T>(spare: &mut Vec<T>, limit: u64, state: impl Fn(&T) -> (u64, bool)) -> Vec<T> {
    let mut gone = Vec::new();
    spare.sort_by_key(|m| std::cmp::Reverse(state(m).0));
    // The largest that was not made ahead goes first. What was made ahead is
    // not counted: 1 GB of it was over the limit alone, so every other one
    // went, and every submission made its memory anew on the submitting
    // thread (5.4 ms a frame of waiting for the driver, p4-1129-1516).
    let mut held = spare.iter().map(&state).filter(|(_, ahead)| !ahead).map(|(size, _)| size).sum::<u64>();
    while held > limit {
        let Some(at) = spare.iter().position(|m| !state(m).1) else {
            break;
        };
        let memory = spare.remove(at);
        held -= state(&memory).0;
        gone.push(memory);
    }
    gone
}

/// `VICTORY_SEND_IDLE_TRIM=1`: under host pressure, reclaim send buffers
/// that were not taken for at least five seconds. Keep recent spares for
/// ordinary submissions; never inspect or release in-flight memory.
fn idle_trim_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_IDLE_TRIM").is_some_and(|v| v == "1"))
}

const SEND_IDLE: std::time::Duration = std::time::Duration::from_secs(5);

fn expired_spares<T>(spare: &mut Vec<T>, now: std::time::Instant, since: impl Fn(&T) -> Option<std::time::Instant>) -> Vec<T> {
    spare.extract_if(.., |m| since(m).is_some_and(|at| now.saturating_duration_since(at) >= SEND_IDLE)).collect()
}

/// The pressure sweep can run without another send having finished. Take
/// only idle buffers out of the same pool that `memory` takes them from.
pub(super) fn trim_idle() {
    if !idle_trim_on() || !crate::residency::pressured() {
        return;
    }
    let Ok(mut spare) = SPARE.try_lock() else { return };
    let gone = expired_spares(&mut spare, std::time::Instant::now(), |m| m.idle_since);
    if gone.is_empty() {
        return;
    }
    let held = spare.iter().map(|m| m.size).sum::<u64>();
    LEAN[3].store(held, Ordering::Relaxed);
    drop(spare);
    let bytes = gone.iter().map(|m| m.size).sum::<u64>();
    tracing::info!(released_mib = bytes >> 20, spare_mib = held >> 20, "idle send buffers let go under host pressure (VICTORY_SEND_IDLE_TRIM)");
    drop_spares(gone);
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    in_flight(-(memory.size as i64));
    return_to_spares(memory);
}

/// The prewarm worker also returns an upload here, without an in-flight count.
fn return_to_spares(mut memory: Memory) {
    let over = LAST_LARGE.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|at| at.elapsed() > LOAD_OVER);
    let pressure = crate::residency::pressured();
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    if idle_trim_on() {
        memory.idle_since = Some(std::time::Instant::now());
    }
    spare.push(memory);
    if over || pressure {
        // these uploads are idle: their submissions have finished. under
        // pressure the first-send reservation must fit the same cap too;
        // removing its protection lets the largest buffer go before small
        // buffers in steady use, instead of emptying the pool around it.
        spare.iter_mut().for_each(|m| m.ahead = false);
    }
    let gone = trim_spare(&mut spare, kept(), |m| (m.size, m.ahead));
    for memory in &gone {
        LEAN[1].fetch_add(memory.size, Ordering::Relaxed);
    }
    LEAN[3].store(spare.iter().map(|m| m.size).sum(), Ordering::Relaxed);
    drop(spare);
    drop_spares(gone);
}

fn drop_spares(gone: Vec<Memory>) {
    // (Letting go of a block this large takes the kernel long, and this is
    // the landing thread.)
    if gone.iter().any(|m| m.size > LARGE) {
        let _ = std::thread::Builder::new().name("victory-send-gone".into()).spawn(move || drop(gone));
    }
}

/// A take longer than this says where the time went ([`take`]).
const SLOW_TAKE_MS: u128 = 50;

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
    /// With [`batch`]: the runs that are entries of a table (offset in the
    /// copy, in the memory, bytes), where the table starts in the memory, the
    /// entries of each dispatch (indices into `table`) and, once laid out,
    /// where each dispatch's entries are and how many.
    table: Vec<(usize, u64, usize)>,
    table_at: u64,
    levels: Vec<Vec<usize>>,
    dispatches: Vec<(u64, u32)>,
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
    /// Bytes of memory used.
    used: u64,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    let batching = batch() && super::gather::pass(host).is_some();
    for (shadow, ranges) in dirty {
        let mut runs = Vec::new();
        let mut table = Vec::new();
        for &(a, b) in ranges.iter().filter(|r| !short(r)) {
            runs.push((a, at, b - a));
            at += ((b - a) as u64).next_multiple_of(16);
        }
        let (mut table_at, mut levels) = (0, Vec::new());
        if batching
            && runs.iter().filter(|r| r.2 <= BATCH_LEN).count() >= BATCH_MIN
            && super::gather::writable(&shadow.buffer)
        {
            let small: Vec<Entry> = runs
                .iter()
                .filter(|r| r.2 <= BATCH_LEN)
                .map(|&(a, to, n)| Entry { src: to, dst: a as u64, len: n as u64 })
                .collect();
            // (Not whole words, or too far for a 32-bit offset, or too many
            // overlaps: the copy keeps its commands.)
            if small.iter().all(Entry::fits)
                && at + small.len() as u64 * ENTRY < u64::from(u32::MAX) / 2
                && let Some(plan) = schedule(&small, 1)
            {
                table = runs.iter().copied().filter(|r| r.2 <= BATCH_LEN).collect();
                runs.retain(|r| r.2 > BATCH_LEN);
                levels = plan;
                table_at = at;
                at += (table.len() as u64 * ENTRY).next_multiple_of(16);
            }
        }
        let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
        copies.push(Copy { runs, pairs: (at, words as u32), table, table_at, levels, dispatches: Vec::new() });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    let asked = std::time::Instant::now();
    let (memory, made) = memory(host, at)?;
    let in_memory = asked.elapsed();
    let mut moves: Vec<(usize, usize, usize)> = Vec::new();
    let mut work: Vec<(usize, &[(usize, usize)], usize)> = Vec::new();
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        moves.extend(copy.runs.iter().chain(&copy.table).map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = memory.data + copy.pairs.0 as usize;
        for ranges in ranges.chunks(RUNS_AT_A_TIME) {
            let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((from, ranges, to));
                to += words * 8;
            }
        }
    }
    let one = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        for &(a, b) in ranges.iter().filter(|r| short(r)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    // The tables, beside the bytes they say where to take (`batch`).
    for copy in &mut copies {
        if copy.table.is_empty() {
            continue;
        }
        let entries: Vec<Entry> =
            copy.table.iter().map(|&(a, to, n)| Entry { src: to, dst: a as u64, len: n as u64 }).collect();
        let mut cursor = copy.table_at;
        for order in &copy.levels {
            // SAFETY: the memory's mapping of `memory.size` bytes, ours alone
            // until the submission runs; `take` reserved the table's room.
            let at = unsafe { write_entries(memory.data, memory.size, &mut cursor, &entries, order) }
                .expect("the table's room was reserved");
            copy.dispatches.push((at, order.len() as u32));
        }
        BATCHED[0].fetch_add(entries.len() as u64, Ordering::Relaxed);
        BATCHED[1].fetch_add(copy.dispatches.len() as u64, Ordering::Relaxed);
        BATCHED[2].fetch_add(1, Ordering::Relaxed);
        BATCHED[3].fetch_add(entries.iter().map(|e| e.len).sum(), Ordering::Relaxed);
    }
    let clock = super::card_part(super::CardPart::LayingOutSends, began);
    let pairing = std::time::Instant::now();
    crate::land::each_under(work.len(), &one);
    let copying = std::time::Instant::now();
    let clock = super::card_part(super::CardPart::Pairs, clock);
    let (bytes, runs, words) = (
        moves.iter().map(|m| m.2 as u64).sum::<u64>(),
        moves.len(),
        copies.iter().map(|c| u64::from(c.pairs.1)).sum::<u64>(),
    );
    STATS[0].fetch_add(bytes, Ordering::Relaxed);
    STATS[1].fetch_add(runs as u64, Ordering::Relaxed);
    STATS[2].fetch_add(words, Ordering::Relaxed);
    crate::shadow::copy_all(moves);
    super::card_part(super::CardPart::RunsCopied, clock);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    // Always on and cheap: a take that stood still says in which part, so
    // that a slow copy can be told from a new allocation (the pages of memory
    // made just now are faulted in by these copies).
    if began.elapsed().as_millis() >= SLOW_TAKE_MS {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 100 {
            // Before the world's frames the big takes are the boot's: the
            // first sends are 0.5 to 1.2 GB and their memory is made then
            // (`VICTORY_FIRST_SEND_AHEAD` makes it earlier); info. A slow
            // take in the world is a stall and stays a warning.
            macro_rules! say {
                ($level:ident) => {
                    tracing::$level!(
                        id = "E-GPU-SEND-TAKE-SLOW",
                        total_ms = began.elapsed().as_millis() as u64,
                        memory_ms = in_memory.as_millis() as u64,
                        made,
                        asked_mb = at >> 20,
                        memory_mb = memory.size >> 20,
                        pairs_ms = copying.duration_since(pairing).as_millis() as u64,
                        copy_ms = copying.elapsed().as_millis() as u64,
                        copy_mb = bytes >> 20,
                        runs,
                        pairs = words,
                        copies = copies.len(),
                        "a take of the bytes a submission sends up stood still"
                    )
                };
            }
            #[cfg(windows)]
            let world = crate::pipeline::failures::world_up();
            #[cfg(not(windows))]
            let world = true;
            // A pool miss (`made`) is the pool growing, and a count at info;
            // a slow copy of memory already made is the stall.
            if world && !made {
                say!(warn);
            } else {
                say!(info);
            }
        }
    }
    Some(Own { memory, copies, used: at })
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
        from: Option<&ID3D12Resource>,
        probe: &mut Option<super::stamps::Probe>,
    ) {
        // (With `crate::host::upq`: a copy of the memory in the card's.)
        let source = from.unwrap_or(&self.memory.buffer);
        // SAFETY: the caller's.
        unsafe { record(host, list, &self.copies, |i| &dirty[i].0, looked, source, probe) }
    }

    /// The memory and the bytes of it used.
    pub(super) fn source(&self) -> (&ID3D12Resource, u64) {
        (&self.memory.buffer, self.used)
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }

    /// The sends apart from the memory they come from (or `from`): recorded
    /// by another thread (`VICTORY_SENDS_BEHIND`).
    pub(super) fn apart(self, from: Option<ID3D12Resource>) -> (Sends, Memory) {
        let source = from.unwrap_or_else(|| self.memory.buffer.clone());
        (Sends { copies: self.copies, source }, self.memory)
    }
}

/// [`Own::apart`].
pub(super) struct Sends {
    copies: Vec<Copy>,
    source: ID3D12Resource,
}

impl Sends {
    /// As [`Own::record`]; `shadows`: those of what was taken, in order.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        shadows: &[std::sync::Arc<Shadow>],
        probe: &mut Option<super::stamps::Probe>,
    ) {
        // SAFETY: the caller's.
        unsafe { record(host, list, &self.copies, |i| &shadows[i], |_| false, &self.source, probe) }
    }
}

/// [`Own::record`]'s commands; `shadow_of`: the copy each of `copies` is of.
///
/// # Safety
/// As there.
unsafe fn record<'a>(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    copies: &[Copy],
    shadow_of: impl Fn(usize) -> &'a std::sync::Arc<Shadow>,
    looked: impl Fn(&Shadow) -> bool,
    source: &ID3D12Resource,
    probe: &mut Option<super::stamps::Probe>,
) {
    {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for (i, copy) in copies.iter().enumerate() {
            let shadow = shadow_of(i);
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, source, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            let dispatched = copy.pairs.1 > 0 || !copy.dispatches.is_empty();
            if dispatched {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || dispatched)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            super::stamps::mark(probe, list, crate::flight::P_SEND_COPIES);
            if let Some(gather) = super::gather::pass(host)
                && copies.iter().any(|c| !c.dispatches.is_empty())
            {
                // The runs that are entries of tables: the table is in the
                // same memory as the bytes, so both views start at the same
                // address.
                list.SetComputeRootSignature(&gather.root);
                list.SetPipelineState(&gather.pso);
                let base = source.GetGPUVirtualAddress();
                list.SetComputeRootShaderResourceView(1, base);
                list.SetComputeRootShaderResourceView(2, base);
                for (i, copy) in copies.iter().enumerate().filter(|(_, c)| !c.dispatches.is_empty()) {
                    let shadow = shadow_of(i);
                    list.SetComputeRootUnorderedAccessView(3, shadow.buffer.GetGPUVirtualAddress());
                    for (k, &(at, count)) in copy.dispatches.iter().enumerate() {
                        if k > 0 {
                            // Runs that share a word with an earlier one.
                            list.ResourceBarrier(&[super::gather::uav_barrier(&shadow.buffer)]);
                        }
                        let mut done = 0;
                        while done < count {
                            let n = (count - done).min(MOST_GROUPS);
                            let part = (at + u64::from(done) * ENTRY) as u32;
                            list.SetComputeRoot32BitConstants(0, 1, std::ptr::from_ref(&part).cast(), 0);
                            list.Dispatch(n, 1, 1);
                            done += n;
                        }
                    }
                }
            }
            if let Some(pass) = pass(host)
                && copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, source.GetGPUVirtualAddress());
                for (i, copy) in copies.iter().enumerate().filter(|(_, c)| c.pairs.1 > 0) {
                    let shadow = shadow_of(i);
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
            super::stamps::mark(probe, list, crate::flight::P_SEND_PASSES);
        }
    }
}

#[cfg(test)]
mod spare_tests {
    use super::{expired_spares, memory_size, trim_spare};

    #[test]
    fn pressure_reclaims_only_expired_returned_sends() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut spare = vec![(256, Some(start)), (32, Some(start + second * 4)), (16, Some(start + second)), (8, None)];
        // A buffer taken by a submission is not in the spare list. A
        // recently returned one receives a new idle timestamp.
        let mut in_flight = spare.remove(2);
        let gone = expired_spares(&mut spare, start + second * 5, |m| m.1);
        assert_eq!(gone, vec![(256, Some(start))]);
        assert_eq!(spare, vec![(32, Some(start + second * 4)), (8, None)]);
        in_flight.1 = Some(start + second * 5);
        spare.push(in_flight);
        assert!(expired_spares(&mut spare, start + second * 8, |m| m.1).is_empty());
        assert_eq!(expired_spares(&mut spare, start + second * 9, |m| m.1), vec![(32, Some(start + second * 4))]);
        assert_eq!(spare, vec![(8, None), (16, Some(start + second * 5))]);
    }

    #[test]
    fn send_capacity_changes_only_above_the_spare_cap() {
        let cap = 256 << 20;
        for (needed, expected) in [
            (0, 8 << 20),
            (8 << 20, 8 << 20),
            ((8 << 20) + 1, 16 << 20),
            (255 << 20, cap),
            (cap, cap),
            (cap + 1, cap + (64 << 10)),
            (713 << 20, 713 << 20),
            ((713 << 20) + 1, (713 << 20) + (64 << 10)),
        ] {
            assert_eq!(memory_size(needed, cap), Some(expected), "{needed} bytes");
        }
        assert_eq!(memory_size(0, 0), Some(8 << 20));
        assert_eq!(memory_size(1, 0), Some(64 << 10));
        assert_eq!(memory_size(u64::MAX, cap), None);
        assert_eq!(memory_size(u64::MAX, u64::MAX), None);
    }

    #[test]
    fn an_unprotected_first_send_leaves_small_spares_reusable() {
        for size in [256, 1024] {
            // give_back removes first-send protection under host pressure.
            let mut spare = vec![(size, false), (32, false), (16, false)];
            assert_eq!(trim_spare(&mut spare, 256, |m| *m), vec![(size, false)]);
            assert_eq!(spare, vec![(32, false), (16, false)]);
        }
    }

    #[test]
    fn a_protected_first_send_does_not_empty_the_normal_pool() {
        let mut spare = vec![(1024, true), (256, false), (32, false), (16, false)];
        assert_eq!(trim_spare(&mut spare, 256, |m| *m), vec![(256, false)]);
        assert_eq!(spare, vec![(1024, true), (32, false), (16, false)]);
    }

    #[test]
    fn an_unprotected_spare_within_the_limit_is_kept() {
        let mut spare = vec![(256, false)];
        assert!(trim_spare(&mut spare, 256, |m| *m).is_empty());
        assert_eq!(spare, vec![(256, false)]);
    }
}
