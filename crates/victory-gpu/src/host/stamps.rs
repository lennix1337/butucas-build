//! When each submission began and ended on the card: lists made ahead, each a
//! timestamp and its way into memory the PC reads, go ahead of and behind a
//! submission. Two users: the flight recorder (`crate::flight`, always on:
//! a ring of a few hundred slots, read in a batch at each present by
//! [`resolve`] without waiting) and, in diagnostics builds, the timeline
//! (`crate::timeline`: a slot to a submission for the frames it records, and
//! while it records the ring stands still). Cost: two lists of one
//! command each in a submission's call to `ExecuteCommandLists`.

use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering, Ordering::{Acquire, Release}};

use windows::core::Interface;

use super::*;

/// Slots: submissions stamped by the timeline (three frames have some hundred
/// and twenty), or the ring of the flight recorder (a frame has some forty;
/// a slot is read each present, a hundred and more frames' worth is room).
#[cfg(feature = "diagnostics")]
const MOST: usize = 1024;
#[cfg(not(feature = "diagnostics"))]
const MOST: usize = 256;

struct Stamps {
    /// The first half the lists that go ahead, then those that go behind.
    lists: Vec<ID3D12CommandList>,
    /// The mapping of what they write, a tick count each: the slots' stamps ahead (`MOST`), behind
    /// (`MOST`), then the probes' blocks (`BLOCKS` of `MARKS`).
    back: usize,
    /// The heap and the buffer the pairs of DLSS's are made in.
    heap: ID3D12QueryHeap,
    buffer: ID3D12Resource,
    /// Keeps it all.
    _kept: ID3D12CommandAllocator,
    /// The card's ticks and the PC's counter at one moment.
    calibrated: (u64, u64),
    /// The card's ticks a second.
    frequency: u64,
}

// SAFETY: free-threaded objects, and a mapping only read.
unsafe impl Send for Stamps {}
// SAFETY: as above.
unsafe impl Sync for Stamps {}

static STAMPS: OnceLock<Option<Stamps>> = OnceLock::new();
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// The flight recorder's ring: slots given out and read so far, the kind of
/// what each slot's stamp ends (`crate::flight::K_TITLE` and on), and the submissions
/// left without stamps for want of a free slot.
static GIVEN: AtomicU64 = AtomicU64::new(0);
static READ: AtomicU64 = AtomicU64::new(0);
static KIND: [AtomicU8; MOST] = [const { AtomicU8::new(0) }; MOST];
static SLOT_FRAME: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

/// `VICTORY_GPU_PASS_TRACE=1` (off by default): emit QPC-projected GPU
/// timestamps from the flight recorder's existing sampled pass probes and
/// submission stamps. The log is sampled again at one frame in sixteen so
/// printing does not become a per-draw cost. The GPU query stream is unchanged.
pub(crate) fn pass_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GPU_PASS_TRACE").is_some_and(|v| v == "1"))
}

/// `VICTORY_GPU_PASS_TRACE_START=1` (also needs GPU_PASS_TRACE): bracket each
/// already-sampled direct-queue submission with the flight recorder's existing
/// ahead/behind timestamp lists. Off by default: there is no extra list or
/// fence on the normal path. Diagnostic timings are deliberately intrusive
/// and must not be used as an uninstrumented p95 performance comparison.
fn pass_trace_start() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    pass_trace()
        && *ON.get_or_init(|| std::env::var_os("VICTORY_GPU_PASS_TRACE_START").is_some_and(|v| v == "1"))
}

fn needs_start_stamp(timeline: bool, trace_start: bool) -> bool {
    timeline || trace_start
}

const PASS_TRACE_EVERY: u64 = 16;

/// The flight recorder samples from its own PRESENTS counter, while these
/// QPC labels refer to FRAME. Their modulo-4 phases can differ. Requiring
/// frame % 16 == 0 can therefore suppress *all* GPU pass records. Keep a
/// complete card-sample-width window per sixteen title frames instead.
fn trace_sampled_frame(frame: u64, card_every: u64) -> bool {
    frame != 0 && frame % PASS_TRACE_EVERY < card_every.clamp(1, PASS_TRACE_EVERY)
}

fn trace_frame(frame: u64) -> bool {
    pass_trace() && trace_sampled_frame(frame, crate::flight::card_every())
}

/// Project a GPU timestamp onto QPC using two queue clock calibrations.
/// `fallback` is (QPC Hz, GPU Hz), used if the second calibration has not
/// advanced. QPC remains an estimate: queue clock drift is not bounded here.
pub(super) fn gpu_qpc(tick: u64, first: (u64, u64), last: (u64, u64), fallback: (u64, u64)) -> Option<u64> {
    let (num, den) = if last.0 > first.0 && last.1 >= first.1 {
        (last.1 - first.1, last.0 - first.0)
    } else {
        fallback
    };
    if den == 0 || num == 0 {
        return None;
    }
    let difference = i128::from(tick) - i128::from(first.0);
    let projected = i128::from(first.1).checked_add(difference.checked_mul(i128::from(num))? / i128::from(den))?;
    u64::try_from(projected).ok()
}

pub(crate) fn qpc_hz() -> u64 {
    static HZ: OnceLock<u64> = OnceLock::new();
    *HZ.get_or_init(|| {
        let mut hz = 0i64;
        // SAFETY: a valid out pointer to the operating system's QPC frequency.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut hz) };
        hz.max(1) as u64
    })
}

#[cfg(test)]
mod pass_trace_tests {
    use super::*;

    #[test]
    fn trace_sampling_handles_every_card_phase_not_only_zero_mod_sixteen() {
        for every in [1u64, 2, 3, 4, 5, 8, 16] {
            for phase in 0..every {
                let sampled = (1..=64 * every)
                    .filter(|frame| frame % every == phase)
                    .filter(|&frame| trace_sampled_frame(frame, every))
                    .count();
                assert!(sampled > 0, "card_every={every} phase={phase} has no GPU-pass trace");
            }
        }
        assert!(!trace_sampled_frame(0, 4));
        assert_eq!((1..=64).filter(|&frame| trace_sampled_frame(frame, 4) && frame % 4 == 1).count(), 4);
        assert_eq!((1..=64).filter(|&frame| trace_sampled_frame(frame, 1)).count(), 4);
    }

    #[test]
    fn release_submission_start_requires_explicit_trace_opt_in() {
        assert!(!needs_start_stamp(false, false));
        assert!(needs_start_stamp(false, true));
        assert!(needs_start_stamp(true, false));
        assert!(needs_start_stamp(true, true));
    }

    #[test]
    fn card_ticks_project_to_the_qpc_calibration() {
        assert_eq!(gpu_qpc(120, (100, 1_000), (200, 1_200), (10, 1)), Some(1_040));
        assert_eq!(gpu_qpc(90, (100, 1_000), (200, 1_200), (10, 1)), Some(980));
    }

    #[test]
    fn projection_fallback_and_out_of_range_are_explicit() {
        assert_eq!(gpu_qpc(120, (100, 1_000), (100, 1_000), (10, 1)), Some(1_200));
        assert_eq!(gpu_qpc(120, (100, 1_000), (100, 1_000), (0, 1)), None);
        assert_eq!(gpu_qpc(0, (100, 1_000), (200, 1_200), (10, 1)), Some(800));
        assert_eq!(gpu_qpc(0, (100, 100), (200, 300), (10, 1)), None);
    }
}

fn pass_label(label: u8) -> &'static str {
    match label {
        crate::flight::P_DLSS => "dlss",
        crate::flight::P_SEND_COPIES => "send_copies",
        crate::flight::P_SEND_PASSES => "send_passes",
        crate::flight::P_SEND_HASHES => "send_hashes",
        crate::flight::P_PRESENT_COMPOSE => "present_compose",
        crate::flight::P_PRESENT_REST => "present_rest",
        crate::flight::P_XESS_SR => "xess_sr",
        _ => "unknown",
    }
}

fn submission_label(kind: u8) -> &'static str {
    match kind {
        crate::flight::K_TITLE => "title_direct",
        crate::flight::K_COMPUTE => "title_compute_kind",
        crate::flight::K_OWN => "layer",
        crate::flight::K_SENDS => "send",
        crate::flight::K_FETCH => "fetch",
        _ => "unknown",
    }
}

/// Whether the host GPU exists (it is made on first use: this does not make it).
pub(crate) fn host_ready() -> bool {
    super::HOST.get().is_some_and(Option::is_some)
}

/// Makes the lists, before the recording begins (the timeline), or once the
/// run is under way (the flight recorder, on a thread of its own).
pub(crate) fn timeline_ready() {
    let Some(host) = host() else {
        return;
    };
    STAMPS.get_or_init(|| match host.make_stamps() {
        Ok(stamps) => Some(stamps),
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-HOST-STAMPS-TIMELINE-WITHOUT-CARD-S", "the timeline is without the card's times");
            None
        }
    });
}

/// The place of the next submission's stamps: the timeline's while it
/// records, else the flight recorder's (`kind`: what the stamp ends, `crate::flight::K_TITLE` and on).
pub(super) fn take(kind: u8) -> Option<usize> {
    if STAMPS.get()?.is_none() {
        return None;
    }
    if crate::timeline::on() {
        let at = NEXT.fetch_add(1, Ordering::Relaxed);
        return (at < MOST).then_some(at);
    }
    if !crate::flight::on() || !crate::flight::card_on() || !crate::flight::card_sample() {
        return None;
    }
    let given = GIVEN.load(Ordering::Relaxed);
    // A slot not read yet is not used again: its lists may still be on the card.
    if given - READ.load(Acquire) >= (MOST - 8) as u64 {
        crate::flight::CARD_LOST.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // (Submissions come one at a time under the submission lock; the exchange keeps it true without.)
    if GIVEN.compare_exchange(given, given + 1, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return None;
    }
    let at = given as usize % MOST;
    KIND[at].store(kind, Ordering::Relaxed);
    if pass_trace() {
        SLOT_FRAME[at].store(crate::frame::current(), Ordering::Relaxed);
    }
    crate::flight::slot_given(at);
    Some(at)
}

/// `VICTORY_FLIGHT_SEND_START=1` (off by default, read once): stamp the GPU
/// start of sampled copy sends too. The ordinary flight stamp records only
/// their end; its estimated start includes queue waits and other GPU work.
/// This is a diagnosis, not a speed switch: one extra closed GPU list is
/// submitted for each sampled send. The existing ring and retirement own it.
fn send_start_stamp() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FLIGHT_SEND_START").is_some_and(|v| v == "1"))
}

/// A send on the direct queue that is not a title submission (`kind`: `K_SENDS`, `K_FETCH`):
/// the optional list just ahead and the list just behind it. Flight recorder
/// only; neither list is taken unless this frame is sampled.
fn other(kind: u8) -> Option<(Option<ID3D12CommandList>, ID3D12CommandList)> {
    if crate::timeline::on() {
        return None;
    }
    let at = take(kind)?;
    crate::flight::note_sent(at);
    let (sampled_ahead, behind) = lists(at)?;
    // Use only one start list even if both diagnostic flags were requested.
    let ahead = if sampled_ahead.is_some() {
        sampled_ahead
    } else if kind == crate::flight::K_SENDS && send_start_stamp() {
        Some(STAMPS.get()?.as_ref()?.lists[at].clone())
    } else {
        None
    };
    Some((ahead, behind))
}

/// What a submission's stamp ends: lists of ours alone (`submit`: the present's, a settled copy) or the
/// title's, of its compute queue or the direct one (the flight line tells their card time apart).
pub(super) fn kind(ours: bool) -> u8 {
    if ours {
        crate::flight::K_OWN
    } else if two_queues::title_kind() == Some(two_queues::COMPUTE) {
        crate::flight::K_COMPUTE
    } else {
        crate::flight::K_TITLE
    }
}

/// [`execute`] of the host copies' send (the compare, the copies a submission is prepared with).
///
/// # Safety
/// As [`execute`].
pub(super) unsafe fn sends(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    // SAFETY: the caller's.
    unsafe { execute(queue, crate::flight::K_SENDS, lists) }
}

/// [`execute`] of the relay's fetch of what shaders wrote.
///
/// # Safety
/// As [`execute`].
pub(super) unsafe fn fetch(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    // SAFETY: the caller's.
    unsafe { execute(queue, crate::flight::K_FETCH, lists) }
}

/// `queue.ExecuteCommandLists(lists)`, optionally bracketed by timestamp
/// lists in the same call. With an ahead stamp, the flight line can separate
/// the actual GPU duration from time spent waiting for the queue to reach it.
///
/// # Safety
/// As `ExecuteCommandLists`: closed lists of this device, the caller's to keep until they have run.
unsafe fn execute(queue: &ID3D12CommandQueue, kind: u8, lists: &[Option<ID3D12CommandList>]) {
    match other(kind) {
        // SAFETY: the caller's.
        None => unsafe { queue.ExecuteCommandLists(lists) },
        Some((ahead, behind)) => {
            let mut all = Vec::with_capacity(lists.len() + 1 + usize::from(ahead.is_some()));
            if let Some(ahead) = ahead {
                all.push(Some(ahead));
            }
            all.extend_from_slice(lists);
            all.push(Some(behind));
            // SAFETY: the caller's lists, and the stamp's own, closed.
            unsafe { queue.ExecuteCommandLists(&all) };
        }
    }
}

/// The list that goes ahead of the submission at `at`, and the one behind.
/// Start timestamp lists are used by the detailed timeline or by explicit
/// opt-in GPU pass profiling. Otherwise flight recording takes its start from
/// the send time and the previous submission's end, avoiding an extra 7-15 us
/// of CPU work per sampled submission; the trailing timestamp is unchanged.
pub(super) fn lists(at: usize) -> Option<(Option<ID3D12CommandList>, ID3D12CommandList)> {
    let stamps = STAMPS.get()?.as_ref()?;
    let ahead = needs_start_stamp(crate::timeline::on(), pass_trace_start()).then(|| stamps.lists[at].clone());
    Some((ahead, stamps.lists[MOST + at].clone()))
}

/// By place, from when to when a submission ran on the card, in ticks of
/// the PC's counter. Once the card has run them.
#[cfg(feature = "diagnostics")]
pub(crate) fn timeline_stamps() -> Vec<(u64, u64)> {
    times(NEXT.load(Ordering::Relaxed).min(MOST))
}

/// The stamps are used from the first again, for the next timeline.
#[cfg(feature = "diagnostics")]
pub(crate) fn timeline_restart() {
    if let Some(Some(stamps)) = STAMPS.get() {
        // SAFETY: the mapping holds twice `MOST` tick counts; the card wrote
        // them some frames ago.
        unsafe { std::ptr::write_bytes(stamps.back as *mut u8, 0, 16 * MOST) };
    }
    NEXT.store(0, Ordering::Relaxed);
}

/// The first `taken` of them.
#[cfg(feature = "diagnostics")]
fn times(taken: usize) -> Vec<(u64, u64)> {
    let (Some(Some(stamps)), Some(host)) = (STAMPS.get(), host()) else {
        return Vec::new();
    };
    let (mut card, mut pc) = (0, 0);
    // SAFETY: plain queries; the mapping holds twice `MOST` tick counts.
    let (frequency, back) = unsafe {
        if host.queue.GetClockCalibration(&mut card, &mut pc).is_err() {
            return Vec::new();
        }
        let frequency = host.queue.GetTimestampFrequency().unwrap_or(0);
        (frequency, std::slice::from_raw_parts(stamps.back as *const u64, 2 * MOST))
    };
    if frequency == 0 {
        return Vec::new();
    }
    // By the two calibrations, the card's clock as it ran between them.
    let (card0, pc0) = stamps.calibrated;
    let rate = match card.saturating_sub(card0) {
        0 => 1e7 / frequency as f64,
        passed => pc.saturating_sub(pc0) as f64 / passed as f64,
    };
    let place = |ticks: u64| (pc0 as f64 + (ticks as f64 - card0 as f64) * rate) as u64;
    (0..taken)
        .map(|at| match (back[at], back[MOST + at]) {
            (0, _) | (_, 0) => (0, 0),
            (from, to) => (place(from), place(to)),
        })
        .collect()
}

/// Marks inside one list of ours, to tell what its card time is made of (`crate::flight` labels
/// `P_DLSS` and on). A probe is a block of [`MARKS`] consecutive timestamps of the heap: [`probe`] makes the
/// first mark, [`Probe::mark`] one more, each labelled with what ran since the mark before it, and
/// [`Probe::end`] resolves them all in one command. Only in a stamped frame (one in four), and only
/// while the block's last pair has been read: else none, and nothing is recorded. Cost: a timestamp a
/// mark and one resolve a list, on the card; a mark waits for what is before it in the list.
pub(crate) struct Probe {
    block: usize,
    used: usize,
}

/// Timestamps of a block, and the blocks (a frame has some fifty marks over some twenty lists).
const MARKS: usize = 8;
const BLOCKS: usize = 64;
static BLOCK_NEXT: AtomicUsize = AtomicUsize::new(0);
/// Marks made in a block (0: free), and the label of each.
static BLOCK_USED: [AtomicU8; BLOCKS] = [const { AtomicU8::new(0) }; BLOCKS];
static BLOCK_LABEL: [[AtomicU8; MARKS]; BLOCKS] = [const { [const { AtomicU8::new(0) }; MARKS] }; BLOCKS];
static BLOCK_FRAME: [AtomicU64; BLOCKS] = [const { AtomicU64::new(0) }; BLOCKS];

/// The first mark, at the start of `list` (open).
pub(crate) fn probe(list: &ID3D12GraphicsCommandList) -> Option<Probe> {
    let Some(Some(stamps)) = STAMPS.get() else {
        return None;
    };
    if !crate::flight::on() || !crate::flight::card_on() || !crate::flight::card_sample() || crate::timeline::on() {
        return None;
    }
    let block = BLOCK_NEXT.fetch_add(1, Ordering::Relaxed) % BLOCKS;
    // Reserve immediately; another recording thread can wrap BLOCK_NEXT
    // before this probe reaches Probe::end and publishes its count.
    if BLOCK_USED[block].compare_exchange(0, u8::MAX, Ordering::AcqRel, Acquire).is_err() {
        return None;
    }
    if pass_trace() {
        BLOCK_FRAME[block].store(crate::frame::current(), Ordering::Relaxed);
    }
    // (A block holds nothing the card has not written when it is free: `resolve` clears it once read.)
    // SAFETY: an open list; the heap holds the block.
    unsafe { list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, (2 * MOST + block * MARKS) as u32) };
    Some(Probe { block, used: 1 })
}

impl Probe {
    /// What ran in `list` since the mark before was `label` (`crate::flight::P_*`).
    pub(crate) fn mark(&mut self, list: &ID3D12GraphicsCommandList, label: u8) {
        let Some(Some(stamps)) = STAMPS.get() else {
            return;
        };
        if self.used >= MARKS {
            return;
        }
        BLOCK_LABEL[self.block][self.used].store(label, Ordering::Relaxed);
        // SAFETY: an open list; the heap holds the block.
        unsafe { list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, (2 * MOST + self.block * MARKS + self.used) as u32) };
        self.used += 1;
    }

    /// The marks are resolved into the mapping; `resolve` reads them once the card has run the list.
    pub(crate) fn end(self, list: &ID3D12GraphicsCommandList) {
        let Some(Some(stamps)) = STAMPS.get() else {
            return;
        };
        let first = 2 * MOST + self.block * MARKS;
        // SAFETY: an open list; the heap and buffer hold the block (a readback buffer, always a copy destination).
        unsafe {
            list.ResolveQueryData(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, first as u32, self.used as u32, &stamps.buffer, first as u64 * 8);
        }
        BLOCK_USED[self.block].store(self.used as u8, Release);
    }
}

/// Marks of the list that was not stamped: nothing.
pub(crate) fn mark(probe: &mut Option<Probe>, list: &ID3D12GraphicsCommandList, label: u8) {
    if let Some(p) = probe {
        p.mark(list, label);
    }
}

/// [`Probe::end`] of a probe there may not be.
pub(crate) fn finish(probe: Option<Probe>, list: &ID3D12GraphicsCommandList) {
    if let Some(p) = probe {
        p.end(list);
    }
}

/// Reads the stamps the card has written since the last call, in the order
/// the submissions were given them, and hands each to the flight recorder
/// (`crate::flight::card`). Called by the frame's thread at each present; it
/// never waits: a slot whose lists have not run is left for the next call.
pub(crate) fn resolve() {
    let (Some(Some(stamps)), Some(host)) = (STAMPS.get(), host()) else {
        return;
    };
    let trace = pass_trace();
    // Most presents contain no trace-selected probe. Keep the extra driver
    // calibration call off those presents; the flight ring already takes its
    // own calibration below when there are submissions to resolve.
    let trace_probe_ready = trace && BLOCK_USED.iter().enumerate().any(|(block, used)| {
        let used = usize::from(used.load(Acquire));
        (2..=MARKS).contains(&used) && trace_frame(BLOCK_FRAME[block].load(Ordering::Relaxed))
    });
    let calibration = if trace_probe_ready {
        let (mut card, mut pc) = (0, 0);
        // SAFETY: reading the running direct queue's GPU and QPC clocks.
        unsafe { host.queue.GetClockCalibration(&mut card, &mut pc) }.ok().map(|()| (card, pc))
    } else {
        None
    };
    // The probes' blocks: the last mark written means the list has run; the time between marks is
    // the label of the later one. Then the block is cleared and free.
    let back = stamps.back as *mut u64;
    for block in 0..BLOCKS {
        let used = usize::from(BLOCK_USED[block].load(Acquire));
        // u8::MAX means the recording thread reserved this block but has
        // not yet published its query count.
        if used == 0 || used > MARKS {
            continue;
        }
        let first = 2 * MOST + block * MARKS;
        // SAFETY: the mapping holds the blocks; the card wrote a block's marks before the last can be read.
        let at = |k: usize| unsafe { back.add(first + k).read_volatile() };
        if at(used - 1) == 0 {
            continue;
        }
        // A probe that made no labelled interval still has one resolved
        // timestamp. Reclaim its block after that timestamp reaches memory.
        if used == 1 {
            // SAFETY: the sole resolved timestamp of this completed probe.
            unsafe { back.add(first).write_volatile(0) };
            BLOCK_USED[block].store(0, Release);
            continue;
        }
        for k in 1..used {
            let (from, to) = (at(k - 1), at(k));
            if from != 0 && to >= from && stamps.frequency != 0 {
                crate::flight::part(BLOCK_LABEL[block][k].load(Ordering::Relaxed), ((to - from) as f64 * 1e9 / stamps.frequency as f64) as u64);
                let frame = BLOCK_FRAME[block].load(Ordering::Relaxed);
                if trace_frame(frame)
                    && let Some(now) = calibration
                    && let (Some(first_qpc), Some(last_qpc)) = (
                        gpu_qpc(from, stamps.calibrated, now, (qpc_hz(), stamps.frequency)),
                        gpu_qpc(to, stamps.calibrated, now, (qpc_hz(), stamps.frequency)),
                    )
                {
                    tracing::info!(target: "victory_gpu::gpu_pass",
                        "gpu pass v1 kind=part queue=direct frame_hint={frame} label={} start_qpc={first_qpc} end_qpc={last_qpc} qpc_hz={} gpu_ticks={} block={block}",
                        pass_label(BLOCK_LABEL[block][k].load(Ordering::Relaxed)), qpc_hz(), to - from);
                }
            }
        }
        for k in 0..used {
            // SAFETY: as above.
            unsafe { back.add(first + k).write_volatile(0) };
        }
        BLOCK_USED[block].store(0, Release);
    }
    let given = GIVEN.load(Ordering::Relaxed);
    let mut at = READ.load(Ordering::Relaxed);
    if at == given {
        return;
    }
    let (mut card, mut pc) = calibration.unwrap_or((0, 0));
    // SAFETY: a plain query of a live queue, if one wasn't taken for the pass probes.
    if calibration.is_none() && unsafe { host.queue.GetClockCalibration(&mut card, &mut pc) }.is_err() || stamps.frequency == 0 {
        return;
    }
    let (card0, pc0) = stamps.calibrated;
    // The PC's ticks to a card tick, as the clocks ran between the two calibrations.
    let rate = match card.saturating_sub(card0) {
        0 => 1e7 / stamps.frequency as f64,
        passed => pc.saturating_sub(pc0) as f64 / passed as f64,
    };
    let place = |ticks: u64| (pc0 as f64 + (ticks as f64 - card0 as f64) * rate).max(0.0) as u64;
    // SAFETY: the mapping holds twice `MOST` tick counts; the card wrote
    // those of a slot before the lists behind it were done, and writes them
    // again only when the slot is given out again, which it is not until it
    // has been read (`take`). Both are cleared when read, so a half written
    // pair (one of them still zero) is left for the next call.
    // Read in the order of the slots, but not in the order they ran: a send of the relay's or of the
    // card's work takes its slot when it is sent, ahead of or behind the title submission whose
    // stamp was taken when it was prepared. So the batch is put in order of its ends first.
    let mut ran: Vec<(u64, Option<u64>, u8, u64)> = Vec::new();
    while at < given {
        let slot = at as usize % MOST;
        // SAFETY: as above.
        let (from, to) = unsafe { (back.add(slot).read_volatile(), back.add(MOST + slot).read_volatile()) };
        if to == 0 {
            // Lists that never ran (a failed send): after half the ring it is let go.
            if given - at > (MOST / 2) as u64 {
                crate::flight::CARD_LOST.fetch_add(1, Ordering::Relaxed);
                at += 1;
                continue;
            }
            break;
        }
        // SAFETY: as above.
        unsafe {
            back.add(slot).write_volatile(0);
            back.add(MOST + slot).write_volatile(0);
        }
        // (No stamp ahead, unless the timeline put one: the flight recorder dates the start by the send.)
        if to >= from {
            ran.push((place(to), (from != 0).then(|| place(from)), KIND[slot].load(Ordering::Relaxed), slot as u64));
        }
        at += 1;
    }
    ran.sort_by_key(|r| r.0);
    for (to, from, kind, slot) in ran {
        let frame = SLOT_FRAME[slot as usize % MOST].load(Ordering::Relaxed);
        if trace_frame(frame) {
            tracing::info!(target: "victory_gpu::gpu_pass",
                "gpu pass v1 kind=send queue=direct frame_hint={frame} label={} start_qpc={} end_qpc={to} qpc_hz={} block={slot}",
                submission_label(kind), from.unwrap_or(0), qpc_hz());
        }
        crate::flight::card(kind, from, to, slot);
    }
    READ.store(at, Release);
}

impl Host {
    fn make_stamps(&self) -> windows::core::Result<Stamps> {
        let Some((buffer, back)) = self.shared_buffer(8 * (2 * MOST + BLOCKS * MARKS) as u64) else {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY));
        };
        // SAFETY: plain object creation; a fresh mapping of that size.
        unsafe {
            std::ptr::write_bytes(back, 0, 8 * (2 * MOST + BLOCKS * MARKS));
            let mut heap: Option<ID3D12QueryHeap> = None;
            self.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: (2 * MOST + BLOCKS * MARKS) as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let mut lists = Vec::with_capacity(2 * MOST);
            for at in 0..2 * MOST as u32 {
                let list: ID3D12GraphicsCommandList =
                    self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, at);
                list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, at, 1, &buffer, u64::from(at) * 8);
                list.Close()?;
                lists.push(list.cast()?);
            }
            let (mut card, mut pc) = (0, 0);
            self.queue.GetClockCalibration(&mut card, &mut pc)?;
            Ok(Stamps {
                frequency: self.queue.GetTimestampFrequency()?,
                lists,
                back: back as usize,
                heap,
                buffer,
                _kept: allocator,
                calibrated: (card, pc),
            })
        }
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod tests {
    use super::*;

    /// What goes ahead of and behind a submission says when it ran, by the
    /// PC's own counter.
    #[test]
    fn a_submissions_times_are_the_pcs() {
        let Some(host) = host() else {
            return;
        };
        timeline_ready();
        let Some((Some(ahead), behind)) = lists(5) else {
            return;
        };
        let sent = crate::timeline::ticks();
        {
            let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
            *submitted += 1;
            // SAFETY: closed lists; the fence and event are the host's, under
            // its lock.
            unsafe {
                host.queue.ExecuteCommandLists(&[Some(ahead), Some(behind)]);
                host.queue.Signal(&host.fence, *submitted).unwrap();
                host.fence.SetEventOnCompletion(*submitted, host.event).unwrap();
                WaitForSingleObject(host.event, INFINITE);
            }
        }
        let done = crate::timeline::ticks();
        let times = times(6);
        assert_eq!(times[4], (0, 0), "not run");
        let (from, to) = times[5];
        // (The two clocks agree to some tens of microseconds.)
        let near = 2_000;
        assert!(from <= to && from + near >= sent && to <= done + near, "{sent} {from} {to} {done}");
    }
}

#[cfg(test)]
mod cost {
    use super::*;
    use windows::core::Interface;

    /// What the two stamp lists cost the CPU in a submission: the call to `ExecuteCommandLists` with a
    /// plain closed list, and with the stamps' lists around it, in nanoseconds a call (the number the
    /// flight recorder's cost line uses, `STAMP_NS`). Run with `--nocapture`.
    #[test]
    fn stamps_cost() {
        let Some(host) = host() else {
            return;
        };
        timeline_ready();
        if lists(0).is_none() {
            return;
        }
        let stamps_list = |k: usize, behind: bool| {
            let s = STAMPS.get().unwrap().as_ref().unwrap();
            s.lists[if behind { MOST + k } else { k }].clone()
        };
        // SAFETY: plain object creation; a closed empty list, executed on the host's queue the way
        // the stamps' own lists are; the fence is waited for between rounds.
        unsafe {
            let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let plain: ID3D12GraphicsCommandList =
                host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            plain.Close().unwrap();
            let plain: ID3D12CommandList = plain.cast().unwrap();
            let mut ns = [0u128; 3];
            let rounds = 40;
            let per = 100usize;
            for with in [0usize, 1, 2, 0, 1, 2] {
                for _ in 0..rounds {
                    let mut spent = std::time::Duration::ZERO;
                    for k in 0..per {
                        let t = std::time::Instant::now();
                        match with {
                            1 => {
                                let (a, b) = (stamps_list(k, false), stamps_list(k, true));
                                host.queue.ExecuteCommandLists(&[Some(a), Some(plain.clone()), Some(b)]);
                            }
                            2 => {
                                let b = stamps_list(k, true);
                                host.queue.ExecuteCommandLists(&[Some(plain.clone()), Some(b)]);
                            }
                            _ => host.queue.ExecuteCommandLists(&[Some(plain.clone())]),
                        }
                        spent += t.elapsed();
                    }
                    ns[with] += spent.as_nanos();
                    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
                    *submitted += 1;
                    host.queue.Signal(&host.fence, *submitted).unwrap();
                    host.fence.SetEventOnCompletion(*submitted, host.event).unwrap();
                    WaitForSingleObject(host.event, INFINITE);
                }
            }
            let calls = (2 * rounds * per) as f64;
            let [plain_ns, two, one] = ns.map(|n| n as f64 / calls);
            println!(
                "stamps: ExecuteCommandLists {plain_ns:.0} ns with a plain list, {two:.0} ns with two stamp lists around it (+{:.0}), {one:.0} ns with one behind it (+{:.0})",
                two - plain_ns,
                one - plain_ns
            );
        }
    }
}


