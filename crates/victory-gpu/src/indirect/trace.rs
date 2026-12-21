//! Bounded, opt-in snapshots of the GPU arguments at indirect consumption.
//!
//! `VICTORY_INDIRECT_TRACE=<directory>` waits for `<directory>/go`. The
//! comma-separated `VICTORY_INDIRECT_TRACE_FILTER` matches pipeline names,
//! shader hash prefixes, or `pso:<hex>` (`*` matches all). The suffixes
//! `_FRAMES`, `_SAMPLES`, `_PER_FRAME`, `_RECORDS` bound the window, total
//! samples, samples per frame and records per call (defaults 8, 64, 8, 4;
//! caps 4096, 32768, 32, 16). With `VICTORY_CAPTURE` set too, that same
//! window gets numbered PNGs; leave it unset for a long video probe.
//!
//! Indirect snapshots share one lazy READBACK buffer per host engine. Direct
//! and compute use different resources: each resource has only one GPU writer
//! queue. Slots are dword aligned and never recycled, including after landing
//! or reset. Per-engine capacity covers the configured sample/record caps,
//! rounded to 64 KiB: at most 20.125 MiB each, 40.25 MiB for both engines,
//! with hard limits of 32 MiB each and 64 MiB total. Backings live until
//! process exit; recordings retain their source resources until reset.
//!
//! Both copies are made immediately before the actual ExecuteIndirect,
//! including a held/merged run. `raw_at_consume` is NOT necessarily what an
//! earlier batch/window clamp read. Differences flag a clamp or a changed
//! source, not proof that the clamp is wrong. Inactive records are never
//! interpreted. The readback stays alive until the recording is reset;
//! landing checks the most recent submission's fence without waiting.
//!
//! Direct dispatches (including mesh dispatches) share the same selection
//! budget but need no GPU readback. Each PSO is sampled at most once per
//! recording-frame label. A visible FRAME label comes from the present job;
//! present boundaries identify intervals in the Host retirement-fence domain,
//! not which draw produced a pixel. Replayed recordings remain ambiguous.

//!
//! For a card that stops: the last snapshots are told by the report of a removed device
//! ([`last`]) from a mapping made with the buffer, whatever their fence says (a copy stands
//! before the execution it belongs to; one that never ran reads as zeros).
//! `VICTORY_INDIRECT_TRACE_INPUTS=<user word>:<descriptor>:<byte>:<bytes>,..` adds to each
//! snapshot bytes of the buffer that descriptor of the table at that user data word names.
//! `VICTORY_INDIRECT_TRACE_ALL=1` takes every matching operation of a frame, not a pipeline's
//! first, and logs none that landed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::{HostList, host, transition};
use crate::pipeline::host::HostPipeline;

const MAX_FRAMES: u32 = 4096;
const MAX_SAMPLES: u32 = 32768;
const MAX_RECORDS: u32 = 16;
const MAX_RECORD_BYTES: usize = 20;
const READBACK_ENGINES: usize = 2;
const MAX_READBACK_BYTES: usize = 32 << 20;
const MAX_READBACK_TOTAL_BYTES: usize = READBACK_ENGINES * MAX_READBACK_BYTES;

struct Config {
    directory: PathBuf,
    filters: Vec<String>,
    frames: u64,
    samples: u32,
    per_frame: u32,
    records: u32,
    /// Every matching operation, told only by the report of a removed device.
    all: bool,
    /// Beside the arguments: (user data word, descriptor of its table, first byte, bytes).
    inputs: Vec<(usize, u32, u64, u32)>,
}

fn number(name: &str, default: u32, most: u32) -> u32 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default).clamp(1, most)
}

fn config() -> Option<&'static Config> {
    static CONFIG: OnceLock<Option<Config>> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let directory = std::env::var_os("VICTORY_INDIRECT_TRACE")?;
        if directory.is_empty() || directory == "0" {
            return None;
        }
        let config = Config {
            directory: directory.into(),
            filters: std::env::var("VICTORY_INDIRECT_TRACE_FILTER").unwrap_or_else(|_| "*".into())
                .split(',').map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty()).collect(),
            frames: u64::from(number("VICTORY_INDIRECT_TRACE_FRAMES", 8, MAX_FRAMES)),
            samples: number("VICTORY_INDIRECT_TRACE_SAMPLES", 64, MAX_SAMPLES),
            per_frame: number("VICTORY_INDIRECT_TRACE_PER_FRAME", 8, 32),
            records: number("VICTORY_INDIRECT_TRACE_RECORDS", 4, MAX_RECORDS),
            all: std::env::var("VICTORY_INDIRECT_TRACE_ALL").is_ok_and(|v| v == "1"),
            inputs: std::env::var("VICTORY_INDIRECT_TRACE_INPUTS").unwrap_or_default().split(',').filter_map(|part| {
                let n: Vec<u32> = part.split(':').map_while(|v| v.trim().parse().ok()).collect();
                let [word, descriptor, from, bytes] = n[..] else { return None };
                (from % 4 == 0 && bytes % 4 == 0 && (4..=4096).contains(&bytes)).then_some((word as usize, descriptor, from.into(), bytes))
            }).take(8).collect(),
        };
        tracing::warn!(directory = %config.directory.display(), filters = ?config.filters,
            frames = config.frames, samples = config.samples, per_frame = config.per_frame,
            records = config.records, readback_capacity_per_engine_bytes = readback_capacity(config.samples, config.records).unwrap_or(0),
            readback_engine_limit = READBACK_ENGINES, readback_hard_limit_per_engine_bytes = MAX_READBACK_BYTES,
            readback_hard_limit_total_bytes = MAX_READBACK_TOTAL_BYTES, id = "E-GPU-INDIRECT-TRACE-ARMED",
            "indirect trace armed: create go in this directory; diagnostic copies and logging affect timing");
        Some(config)
    }).as_ref()
}

pub(crate) fn enabled() -> bool {
    config().is_some()
}

/// Count plus raw/executed arguments, sized for the largest supported kind.
/// These ordinary committed buffers use 64 KiB placement, not tight alignment.
fn readback_capacity(samples: u32, records: u32) -> Option<usize> {
    readback_capacity_with(samples, records, 0)
}

fn readback_capacity_with(samples: u32, records: u32, inputs: usize) -> Option<usize> {
    if !(1..=MAX_SAMPLES).contains(&samples) || !(1..=MAX_RECORDS).contains(&records) {
        return None;
    }
    let each = 4 + 2 * records as usize * MAX_RECORD_BYTES + inputs;
    let bytes = each.checked_mul(samples as usize)?;
    let alignment = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as usize;
    let capacity = bytes.checked_add(alignment - 1)? / alignment * alignment;
    (capacity <= MAX_READBACK_BYTES).then_some(capacity)
}

#[derive(Default)]
struct ReadbackSlots {
    used: usize,
    capacity: usize,
}

impl ReadbackSlots {
    fn reserve(&mut self, bytes: usize) -> Option<usize> {
        if bytes == 0 || !bytes.is_multiple_of(4) {
            return None;
        }
        let end = self.used.checked_add(bytes)?;
        if end > self.capacity {
            return None;
        }
        let at = self.used;
        self.used = end;
        Some(at)
    }
}

struct ReadbackArena {
    buffer: Option<ID3D12Resource>,
    device: usize,
    /// The buffer's mapping, for the report of a removed device (`Map` fails after one).
    mapped: usize,
    slots: ReadbackSlots,
    snapshots: u32,
    allocation_failed: bool,
}

// Host and async_compute::State each own one queue for the entire process.
// Only those queues execute HostLists; the retire and relay copy queues do not.
static READBACK: [Mutex<ReadbackArena>; READBACK_ENGINES] = [const { Mutex::new(ReadbackArena {
    buffer: None, device: 0, mapped: 0, slots: ReadbackSlots { used: 0, capacity: 0 },
    snapshots: 0, allocation_failed: false,
}) }; READBACK_ENGINES];
static READBACK_MISSES: AtomicU64 = AtomicU64::new(0);

/// An offset belongs to one recorded snapshot for the entire process. A replay
/// may write that offset again, but another recording never receives it.
/// ID3D12Resource clones retain the shared backing without making new heaps.
fn reserve_readback(engine: usize, bytes: usize) -> Result<(ID3D12Resource, usize), &'static str> {
    let config = config().ok_or("trace disabled")?;
    let host = host().ok_or("no host")?;
    let inputs = config.inputs.iter().map(|i| i.3 as usize).sum();
    let capacity = readback_capacity_with(config.samples, config.records, inputs).ok_or("invalid readback byte budget")?;
    let arena = READBACK.get(engine).ok_or("unsupported host engine")?;
    let mut arena = arena.lock().unwrap_or_else(|e| e.into_inner());
    if arena.allocation_failed {
        return Err("readback allocation already failed");
    }
    if arena.buffer.is_none() {
        let Some(buffer) = host.read_back_buffer(capacity as u64) else {
            arena.allocation_failed = true;
            return Err("no shared readback buffer");
        };
        let mut mapped = std::ptr::null_mut();
        // SAFETY: a readback buffer of ours, mapped for the process's life.
        if unsafe { buffer.Map(0, None, Some(&mut mapped)) }.is_ok() {
            arena.mapped = mapped as usize;
        }
        arena.device = host.device.as_raw() as usize;
        arena.slots.capacity = capacity;
        arena.buffer = Some(buffer);
        tracing::warn!(engine, capacity_bytes = capacity, hard_limit_bytes = MAX_READBACK_BYTES,
            total_hard_limit_bytes = MAX_READBACK_TOTAL_BYTES,
            id = "E-GPU-INDIRECT-TRACE-BACKING",
            "trace readback allocated once for this engine; slots are never recycled during this process");
    }
    if arena.device != host.device.as_raw() as usize {
        return Err("trace readback belongs to another device");
    }
    let at = arena.slots.reserve(bytes).ok_or("trace readback byte budget exhausted")?;
    arena.snapshots += 1;
    Ok((arena.buffer.as_ref().ok_or("no shared readback buffer")?.clone(), at))
}

fn matching(config: &Config, pipeline: &HostPipeline) -> Vec<usize> {
    let name = pipeline.name.to_ascii_lowercase();
    config.filters.iter().enumerate().filter_map(|(i, filter)| {
        let matched = if let Some(address) = filter.strip_prefix("pso:") {
            usize::from_str_radix(address.trim_start_matches("0x"), 16).ok()
                == Some(pipeline.pso.as_raw() as usize)
        } else {
            filter == "*" || name.contains(filter.as_str())
                || pipeline.stages.iter().any(|s| s.shader.hash.starts_with(filter.as_str()))
        };
        matched.then_some(i)
    }).collect()
}

struct Identity {
    pipeline: usize,
    filters: Vec<usize>,
    matching: u64,
    selected: u32,
    limited: u64,
    frames: Vec<u64>,
}

#[derive(Default)]
struct Window {
    checked: u64,
    first: Option<u64>,
    per_frame: Vec<u32>,
    samples: u32,
    matching: u64,
    limited: u64,
    identities: Vec<Identity>,
    identity_limit: u64,
    filter_matching: Vec<u64>,
    filter_selected: Vec<u32>,
    ended: bool,
}

impl Window {
    /// One first matching operation per PSO and frame; total/per-frame caps
    /// still apply. A late thread cannot reopen a frame's already used quota.
    fn reserve(&mut self, config: &Config, frame: u64, pipeline: usize, filters: &[usize]) -> Option<u32> {
        let first = self.first?;
        let index = frame.checked_sub(first)?;
        if self.ended || config.frames == 0 || config.frames > u64::from(MAX_FRAMES)
            || index >= config.frames || filters.is_empty()
        {
            return None;
        }
        self.per_frame.resize(config.frames as usize, 0);
        self.matching += 1;
        self.filter_matching.resize(config.filters.len(), 0);
        self.filter_selected.resize(config.filters.len(), 0);
        for &i in filters {
            self.filter_matching[i] += 1;
        }
        let i = match self.identities.iter().position(|v| v.pipeline == pipeline) {
            Some(i) => i,
            None if self.identities.len() < 256 => {
                self.identities.push(Identity { pipeline, filters: filters.to_vec(), matching: 0,
                    selected: 0, limited: 0, frames: vec![0; config.frames.div_ceil(64) as usize] });
                self.identities.len() - 1
            }
            None => {
                self.identity_limit += 1;
                self.limited += 1;
                return None;
            }
        };
        let identity = &mut self.identities[i];
        identity.matching += 1;
        let bit = 1u64 << (index % 64);
        let seen = &mut identity.frames[index as usize / 64];
        let in_frame = &mut self.per_frame[index as usize];
        if (*seen & bit != 0 && !config.all) || *in_frame >= config.per_frame || self.samples >= config.samples {
            identity.limited += 1;
            self.limited += 1;
            return None;
        }
        *seen |= bit;
        identity.selected += 1;
        *in_frame += 1;
        self.samples += 1;
        for &i in filters {
            self.filter_selected[i] += 1;
        }
        Some(self.samples)
    }

    fn finish(&mut self, config: &Config, frame: u64) {
        self.ended = true;
        DONE.store(true, Ordering::Release);
        // Held requests can still reserve their slots after sampling ends.
        let mut readback_capacity_bytes = 0;
        let mut readback_reserved_bytes_at_end = 0;
        let mut readback_snapshots_at_end = 0;
        let mut allocation_failed = false;
        for arena in &READBACK {
            let arena = arena.lock().unwrap_or_else(|e| e.into_inner());
            readback_capacity_bytes += arena.slots.capacity;
            readback_reserved_bytes_at_end += arena.slots.used;
            readback_snapshots_at_end += arena.snapshots;
            allocation_failed |= arena.allocation_failed;
        }
        tracing::warn!(frame, samples = self.samples, sample_limit = config.samples,
            readback_capacity_bytes, readback_reserved_bytes_at_end, readback_snapshots_at_end, allocation_failed,
            readback_misses_at_end = READBACK_MISSES.load(Ordering::Relaxed),
            matching_calls = self.matching, zero_matches = self.matching == 0,
            calls_limited = self.limited, identity_limit_calls = self.identity_limit,
            sample_limit_reached = self.samples >= config.samples,
            id = "E-GPU-INDIRECT-TRACE-END", "trace sampling ended; only the first matching operation per PSO/frame was sampled; pending snapshots still land after their fence");
        for (i, filter) in config.filters.iter().enumerate() {
            let matching_calls = self.filter_matching.get(i).copied().unwrap_or(0);
            let selected_samples = self.filter_selected.get(i).copied().unwrap_or(0);
            tracing::warn!(filter, matching_calls, selected_samples, zero_matches = matching_calls == 0,
                id = "E-GPU-INDIRECT-TRACE-FILTER", "trace filter coverage; absence covers observed direct dispatch/mesh and indirect calls only");
        }
        for identity in &self.identities {
            tracing::warn!(pso = format_args!("{:#x}", identity.pipeline), filters = ?identity.filters,
                matching_calls = identity.matching, selected_samples = identity.selected,
                calls_limited = identity.limited, sampled_frames = identity.frames.iter().map(|v| v.count_ones()).sum::<u32>(),
                id = "E-GPU-INDIRECT-TRACE-COVERAGE", "trace identity coverage; unselected instances and records remain unobserved");
        }
    }
}

static FIRST: AtomicU64 = AtomicU64::new(0);
static END: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicBool = AtomicBool::new(false);

/// Only presentation capture asks this; it does not enable per-draw dumps.
pub(crate) fn captures(frame: u64) -> bool {
    let first = FIRST.load(Ordering::Acquire);
    first != 0 && (first..END.load(Ordering::Relaxed)).contains(&frame)
}

static WINDOW: Mutex<Window> = Mutex::new(Window {
    checked: 0, first: None, per_frame: Vec::new(), samples: 0,
    matching: 0, limited: 0, identities: Vec::new(), identity_limit: 0,
    filter_matching: Vec::new(), filter_selected: Vec::new(), ended: false,
});

/// Shared with native statistics; the argument quota does not end this window.
fn start_window(config: &Config, window: &mut Window, frame: u64) -> Option<u64> {
    if window.first.is_none() {
        if frame <= window.checked {
            return None;
        }
        window.checked = frame;
        if !config.directory.join("go").is_file() {
            return None;
        }
        window.first = Some(frame);
        let end = frame.saturating_add(config.frames);
        END.store(end, Ordering::Relaxed);
        FIRST.store(frame, Ordering::Release);
        let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let line = format!("first_frame={frame} end_frame={end} unix_ms={unix_ms}\n");
        if let Err(error) = std::fs::write(config.directory.join("started.txt"), line) {
            tracing::warn!(%error, id = "E-GPU-INDIRECT-TRACE-START-FILE", "indirect trace start marker not written");
        }
        tracing::warn!(first_frame = frame, end_frame = end, unix_ms,
            id = "E-GPU-INDIRECT-TRACE-START", "indirect trace window started; frame labels describe recording, not GPU completion");
    }
    window.first
}

pub(super) fn stats_epoch() -> u64 {
    FIRST.load(Ordering::Acquire)
}

pub(super) fn stats_active(frame: u64) -> bool {
    let Some(config) = config() else { return false };
    let mut first = FIRST.load(Ordering::Acquire);
    if first == 0 {
        let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let Some(start) = start_window(config, &mut window, frame) else { return false };
        first = start;
    }
    frame >= first && frame < END.load(Ordering::Acquire)
}

pub(super) fn stats_matches(pipeline: &HostPipeline) -> bool {
    config().is_some_and(|config| !matching(config, pipeline).is_empty())
}

fn select(config: &Config, frame: u64, pipeline: &HostPipeline) -> Option<u32> {
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if window.ended {
        return None;
    }
    let first = start_window(config, &mut window, frame)?;
    if frame < first {
        return None;
    }
    if frame >= first.saturating_add(config.frames) || window.samples >= config.samples {
        window.finish(config, frame);
        return None;
    }
    let filters = matching(config, pipeline);
    let before = window.identities.len();
    let sample = window.reserve(config, frame, pipeline.pso.as_raw() as usize, &filters);
    if window.identities.len() != before {
        let shaders: Vec<_> = pipeline.stages.iter().map(|s| format!("{}:{}", s.shader.stage, s.shader.hash)).collect();
        tracing::warn!(pso = format_args!("{:#x}", pipeline.pso.as_raw() as usize), pipeline = %pipeline.name,
            shaders = ?shaders, filters = ?filters, id = "E-GPU-INDIRECT-TRACE-IDENTITY", "trace matched a pipeline identity");
    }
    sample
}

#[derive(Clone, Copy)]
struct Boundary {
    frame: u64,
    list: usize,
    recording: u64,
    marked: bool,
    domain: usize,
    fence: u64,
}

impl Boundary {
    fn interval(self, previous: Option<Self>) -> Option<(u64, u64)> {
        let previous = previous?;
        (previous.domain == self.domain && previous.fence < self.fence)
            .then_some((previous.fence, self.fence))
    }
}

#[derive(Default)]
struct Presents {
    previous: Option<Boundary>,
    emitted: u32,
    truncated: bool,
}

impl Presents {
    fn observe(&mut self, current: Boundary, started: bool, limit: u32) -> Option<(Option<Boundary>, Boundary)> {
        let previous = self.previous.replace(current);
        if !started {
            return None;
        }
        if self.emitted >= limit {
            self.truncated = true;
            return None;
        }
        self.emitted += 1;
        Some((previous, current))
    }
}

fn present_boundary(current: Boundary) {
    static PRESENTS: Mutex<Presents> = Mutex::new(Presents { previous: None, emitted: 0, truncated: false });
    let Some(config) = config() else { return };
    let mut presents = PRESENTS.lock().unwrap_or_else(|e| e.into_inner());
    let was_truncated = presents.truncated;
    // Recording and presentation may be ahead of each other. Keep extra
    // boundaries, but never turn a short probe into an unlimited present log.
    let limit = config.frames as u32 * 2 + 4;
    let pair = presents.observe(current, FIRST.load(Ordering::Acquire) != 0, limit);
    if let Some((previous, current)) = pair {
        let same_domain = current.interval(previous).is_some();
        tracing::warn!(present_frame = current.frame, present_fence = current.fence,
            retirement_fence = format_args!("{:#x}", current.domain),
            previous_present_frame = ?previous.map(|p| p.frame),
            previous_present_fence = ?previous.map(|p| p.fence), interval_valid = same_domain,
            present_list = format_args!("{:#x}", current.list), recording = current.recording,
            marker_drawn = current.marked, id = "E-GPU-INDIRECT-TRACE-PRESENT",
            "present job enqueued; frame is written on its backbuffer; interval is Host retirement-domain submission order, not pixel causality or display completion");
    } else if !was_truncated && presents.truncated {
        tracing::warn!(limit, id = "E-GPU-INDIRECT-TRACE-PRESENT-LIMIT",
            "trace present boundaries ended; samples outside recorded fence intervals remain unattributed");
    }
}

/// Owned by Deferred, so moving a HostList does not change its identity.
#[derive(Default)]
pub(crate) struct Recording {
    serial: u64,
    ordinal: u64,
    pub(crate) held: Vec<Request>,
    pub(crate) snapshots: Vec<Snapshot>,
    pub(crate) direct: Vec<Direct>,
    pub(crate) decal: Vec<std::sync::Arc<crate::draw::decal_capture::Snapshot>>,
    pub(crate) stats: super::stats::Recording,
    present: Option<(u64, usize, bool)>,
    submitted: u64,
    last_fence: u64,
    reported: u64,
    reports: u32,
}

impl Recording {
    pub(crate) fn serial(&mut self) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if self.serial == 0 {
            self.serial = NEXT.fetch_add(1, Ordering::Relaxed);
        }
        self.serial
    }

    pub(crate) fn ordinal(&mut self) -> (u64, u64) {
        let serial = self.serial();
        self.ordinal += 1;
        (serial, self.ordinal)
    }

    /// The present job whose backbuffer this recording labels.
    pub(crate) fn present(&mut self, frame: u64, list: usize, marked: bool) {
        self.ordinal();
        self.present = Some((frame, list, marked));
    }

    /// Before queueing each occurrence of this recording, even duplicates.
    pub(crate) fn submitted(&mut self, fence: u64, domain: &ID3D12Fence) {
        self.stats.submitted(fence, domain);
        if let Some((frame, list, marked)) = self.present {
            present_boundary(Boundary { frame, list, marked, recording: self.serial,
                domain: domain.as_raw() as usize, fence });
        }
        if !self.snapshots.is_empty() || !self.direct.is_empty() {
            self.submitted += 1;
            self.last_fence = fence;
        }
    }

    /// The caller holds Deferred across this check and Map. A later submit
    /// must update last_fence under that same lock before sending the list.
    pub(crate) fn land(&mut self, fence: &ID3D12Fence) {
        self.stats.land(fence);
        for snapshot in &self.decal { snapshot.land(); }
        if self.snapshots.is_empty() && self.direct.is_empty() {
            return;
        }
        // SAFETY: querying a live host fence; MAX denotes device removal.
        let complete = unsafe { fence.GetCompletedValue() };
        let Some(ambiguous) = self.ready(complete) else { return };
        for snapshot in &self.snapshots {
            snapshot.land(self.submitted, self.last_fence, fence.as_raw() as usize, ambiguous);
        }
        for direct in &self.direct {
            direct.land(self.submitted, self.last_fence, fence.as_raw() as usize, ambiguous);
        }
    }

    fn ready(&mut self, complete: u64) -> Option<bool> {
        if self.submitted == self.reported || complete == u64::MAX || complete < self.last_fence {
            return None;
        }
        let ambiguous = self.submitted - self.reported > 1;
        self.reported = self.submitted;
        if self.reports >= 2 {
            if self.reports == 2 {
                tracing::warn!(recording = self.serial, submitted_executions = self.submitted,
                    id = "E-GPU-INDIRECT-TRACE-REPLAY-LIMIT",
                    "trace recording reported twice; later reexecutions remain unobserved; buffers stay retained until reset");
                self.reports += 1;
            }
            return None;
        }
        self.reports += 1;
        Some(ambiguous)
    }
}

pub(crate) struct Request {
    sample: u32,
    frame: u64,
    list: usize,
    recording: u64,
    ordinal: u64,
    pipeline: usize,
    name: String,
    shaders: Vec<String>,
    kind: u32,
    stride: u32,
    max: u32,
    records: u32,
    source: (ID3D12Resource, u64, u64),
    count: Option<(ID3D12Resource, u64, u64)>,
    at: u64,
    clamp_pass: bool,
    /// Buffers beside the arguments (`VICTORY_INDIRECT_TRACE_INPUTS`): offset, bytes.
    pub(crate) inputs: Vec<(ID3D12Resource, u64, u32)>,
}

/// The buffers `VICTORY_INDIRECT_TRACE_INPUTS` names for an execution with user data `words`.
pub(crate) fn inputs(list: &HostList, words: &[u32]) -> Vec<(ID3D12Resource, u64, u32)> {
    let Some(config) = config() else { return Vec::new() };
    config.inputs.iter().filter_map(|&(word, descriptor, from, bytes)| {
        let slot = words.get(word)? / 32 + descriptor;
        let (address, len) = crate::descriptor::host::slot_range(slot)?;
        (from + u64::from(bytes) <= len).then_some(())?;
        let shadow = crate::shadow::find_any(address + from, bytes.into())?;
        list.keep_resource(&shadow.buffer);
        Some((shadow.buffer.clone(), shadow.offset(address + from), bytes))
    }).collect()
}

/// A snapshot as the report of a removed device reads it.
struct Kept {
    what: String,
    engine: usize,
    at: usize,
    dwords: usize,
}

static KEPT: Mutex<std::collections::VecDeque<Kept>> = Mutex::new(std::collections::VecDeque::new());

/// The last snapshots recorded, from the mapping (after the device was removed).
pub(crate) fn last() -> String {
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    for k in kept.iter() {
        let mapped = READBACK[k.engine].lock().unwrap_or_else(|e| e.into_inner()).mapped;
        if mapped == 0 { continue; }
        // SAFETY: a slot of the buffer, mapped for the process's life; the card is gone.
        let words: Vec<u32> = (0..k.dwords)
            .map(|i| unsafe { ((mapped + k.at) as *const u32).add(i).read_volatile() }).collect();
        text.push_str(&format!("; indirect trace {}: {words:x?}", k.what));
    }
    text
}

impl Request {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        list: &HostList,
        pipeline: &HostPipeline,
        (kind, stride, max): (u32, u32, u32),
        source: (&ID3D12Resource, u64, u64),
        count: Option<(&ID3D12Resource, u64, u64)>,
        at: u64,
        clamp_pass: bool,
    ) -> Option<Self> {
        let config = config()?;
        if DONE.load(Ordering::Acquire) {
            return None;
        }
        let (recording, ordinal) = list.indirect_trace_ordinal();
        let frame = crate::queue::presented() + 1;
        let sample = select(config, frame, pipeline)?;
        Some(Self {
            sample, frame, list: list.list.raw() as usize, recording, ordinal,
            pipeline: pipeline.pso.as_raw() as usize,
            name: pipeline.name.to_string(),
            shaders: pipeline.stages.iter().map(|s| format!("{}:{}", s.shader.stage, s.shader.hash)).collect(),
            kind, stride, max, records: max.min(config.records),
            source: (source.0.clone(), source.1, source.2),
            count: count.map(|(b, at, title)| (b.clone(), at, title)),
            at, clamp_pass, inputs: Vec::new(),
        })
    }

    pub(crate) fn record_held(self, list: &HostList, buffer: &ID3D12Resource, run: &super::merge::Run) {
        // Held starts with the title's signature. Only a joined run replaces
        // it with one whose stride is the scratch step.
        let stride = if run.records == 1 { self.stride } else { run.step };
        self.record(list, buffer, (run.at, stride, run.records));
    }

    pub(crate) fn not_executed(self, reason: &'static str) {
        tracing::warn!(sample = self.sample, record_frame = self.frame,
            list = format_args!("{:#x}", self.list), recording = self.recording,
            indirect_ordinal = self.ordinal, pso = format_args!("{:#x}", self.pipeline),
            pipeline = %self.name, shaders = ?self.shaders, kind = self.kind, reason,
            id = "E-GPU-INDIRECT-TRACE-NOT-EXECUTED", "selected indirect trace did not execute; no GPU snapshot expected");
    }

    /// At actual consumption, before a later clamp can overwrite scratch.
    pub(crate) fn record(self, list: &HostList, buffer: &ID3D12Resource, (at, stride, max): (u64, u32, u32)) {
        let Some(words) = super::min_stride(self.kind).map(|bytes| bytes as usize / 4) else { return };
        let records = self.records as usize;
        let arguments = 4 + 2 * records * words * 4;
        let bytes = arguments + self.inputs.iter().map(|i| i.2 as usize).sum::<usize>();
        let fits = |buffer: &ID3D12Resource, base: u64, step: u32, n: usize, size: u64| {
            // SAFETY: a live resource; bounds only, no CPU argument reads.
            let desc = unsafe { buffer.GetDesc() };
            desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER && (n == 0
                || base.checked_add((n as u64 - 1) * u64::from(step)).and_then(|v| v.checked_add(size))
                    .is_some_and(|end| end <= desc.Width))
        };
        if !fits(&self.source.0, self.source.1, self.stride, records, (words * 4) as u64)
            || !fits(buffer, self.at, stride, records, (words * 4) as u64)
            || self.count.as_ref().is_some_and(|(b, off, _)| !fits(b, *off, 4, 1, 4))
        {
            tracing::warn!(sample = self.sample, recording = self.recording, ordinal = self.ordinal,
                id = "E-GPU-INDIRECT-TRACE-BOUNDS", "indirect trace unavailable: snapshot would exceed a GPU buffer");
            return;
        }
        let (back, back_at) = match reserve_readback(list.engine as usize, bytes) {
            Ok(slot) => slot,
            Err(reason) => {
                READBACK_MISSES.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(sample = self.sample, record_frame = self.frame, bytes, reason,
                    id = "E-GPU-INDIRECT-TRACE-ALLOCATION", "indirect trace unavailable: no readback slot");
                return;
            }
        };
        // The original shadow and count use COMMON/GENERIC_READ promotion,
        // as in record_clamp_after. COPY_SOURCE adds a read usage; no new
        // global UAV wait is introduced. Scratch has an explicit state.
        // SAFETY: ranges checked above, readback COPY_DEST, open list. The
        // snapshot retains every resource through all replays until reset.
        unsafe {
            if let Some((count, offset, _)) = &self.count {
                list.list.CopyBufferRegion(&back, back_at as u64, count, *offset, 4);
            }
            for i in 0..records {
                list.list.CopyBufferRegion(&back, (back_at + 4 + i * words * 4) as u64,
                    &self.source.0, self.source.1 + i as u64 * u64::from(self.stride), (words * 4) as u64);
            }
            let mut to = (back_at + arguments) as u64;
            for (input, from, bytes) in &self.inputs {
                list.list.CopyBufferRegion(&back, to, input, *from, u64::from(*bytes));
                to += u64::from(*bytes);
            }
            if records > 0 {
                list.list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                for i in 0..records {
                    list.list.CopyBufferRegion(&back, (back_at + 4 + (records + i) * words * 4) as u64,
                        buffer, self.at + i as u64 * u64::from(stride), (words * 4) as u64);
                }
                list.list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT)]);
            }
        }
        {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            if kept.len() >= 24 { kept.pop_front(); }
            kept.push_back(Kept {
                what: format!("{} frame {} list {:#x} {}", self.sample, self.frame, self.list, self.name),
                engine: list.engine as usize, at: back_at, dwords: bytes / 4,
            });
        }
        list.keep_indirect_trace(Snapshot {
            request: self, back, back_at, _source: buffer.clone(), bytes, words,
            execute_at: at, execute_stride: stride, execute_max: max,
            consume_frame: crate::queue::presented() + 1,
        });
    }
}

pub(crate) struct Direct {
    sample: u32,
    frame: u64,
    list: usize,
    recording: u64,
    ordinal: u64,
    pipeline: usize,
    name: String,
    shaders: Vec<String>,
    kind: &'static str,
    requested: [u32; 3],
    groups: [u32; 3],
}

/// Immediately after the direct command was recorded, with its actual
/// emitted group counts. No readback or command is inserted into the list.
pub(crate) fn direct(list: &HostList, pipeline: &HostPipeline, kind: &'static str, requested: [u32; 3], groups: [u32; 3]) {
    let Some(config) = config() else { return };
    if DONE.load(Ordering::Acquire) {
        return;
    }
    let (recording, ordinal) = list.indirect_trace_ordinal();
    let frame = crate::queue::presented() + 1;
    let Some(sample) = select(config, frame, pipeline) else { return };
    list.keep_direct_trace(Direct {
        sample, frame, list: list.list.raw() as usize, recording, ordinal,
        pipeline: pipeline.pso.as_raw() as usize, name: pipeline.name.to_string(),
        shaders: pipeline.stages.iter().map(|s| format!("{}:{}", s.shader.stage, s.shader.hash)).collect(),
        kind, requested, groups,
    });
}

impl Direct {
    fn land(&self, submitted: u64, fence: u64, domain: usize, ambiguous: bool) {
        tracing::warn!(sample = self.sample, record_frame = self.frame,
            list = format_args!("{:#x}", self.list), recording = self.recording, operation_ordinal = self.ordinal,
            pso = format_args!("{:#x}", self.pipeline), pipeline = %self.name, shaders = ?self.shaders,
            kind = self.kind, requested_dimensions = ?self.requested, executed_groups = ?self.groups,
            zero_groups = self.groups.contains(&0), submitted_executions = submitted,
            recording_reused = submitted > 1, replay_ambiguous = ambiguous,
            retirement_fence = format_args!("{:#x}", domain), fence,
            id = "E-GPU-INDIRECT-TRACE-DIRECT", "selected direct command's submission retired; CPU arguments only, no output-buffer capture");
    }
}

pub(crate) struct Snapshot {
    request: Request,
    back: ID3D12Resource,
    back_at: usize,
    _source: ID3D12Resource,
    bytes: usize,
    words: usize,
    execute_at: u64,
    execute_stride: u32,
    execute_max: u32,
    consume_frame: u64,
}

fn active(max: u32, count: Option<u32>, copied: u32) -> (u32, usize) {
    let active = count.unwrap_or(max).min(max);
    (active, active.min(copied) as usize)
}

fn zero(kind: u32, record: &[u32]) -> bool {
    record[..if kind <= 1 { 2 } else { 3 }].contains(&0)
}

/// Invalid under this backend's argument guard limits, not a title diagnosis.
fn invalid(kind: u32, record: &[u32], widest: u32) -> bool {
    match kind {
        0 | 1 => record[0] >= 1 << 23 || u64::from(record[0]) * u64::from(record[1]) > 1 << 26,
        2 => record[0] > widest || record[1] > 65_535 || record[2] > 65_535
            || u128::from(record[0]) * u128::from(record[1]) * u128::from(record[2]) > 1 << 20,
        10 => record[0] > 65_535 || record[1] > 1 || record[2] > 1,
        _ => true,
    }
}

impl Snapshot {
    fn land(&self, submitted: u64, fence: u64, domain: usize, ambiguous: bool) {
        if config().is_some_and(|c| c.all) { return; }
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: self.back_at, End: self.back_at + self.bytes };
        // SAFETY: Recording::land checked the latest submission's fence,
        // holding the same lock that submission updates before queueing.
        // Other recordings have disjoint slots; Map/Unmap are thread-safe
        // and nested mappings are ref-counted. Map returns the buffer base.
        let mapped = unsafe { self.back.Map(0, Some(&read), Some(&mut data)) };
        if let Err(error) = mapped {
            tracing::warn!(sample = self.request.sample, %error, id = "E-GPU-INDIRECT-TRACE-MAP", "indirect trace unavailable: readback mapping failed");
            return;
        }
        if data.is_null() {
            // SAFETY: balance the successful Map even if no pointer was returned.
            unsafe { self.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
            return;
        }
        // SAFETY: this dword-aligned slot lies inside the backing. Only its
        // recording writes it, and that recording's latest fence is complete.
        let values = unsafe {
            std::slice::from_raw_parts(data.cast::<u8>().add(self.back_at).cast::<u32>(), self.bytes / 4)
        }.to_vec();
        // SAFETY: this mapping was read only.
        unsafe { self.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
        let r = &self.request;
        let count = r.count.as_ref().map(|_| values[0]);
        let (executed, observed) = active(r.max, count, r.records);
        let raw: Vec<&[u32]> = values[1..1 + observed * self.words].chunks_exact(self.words).collect();
        let start = 1 + r.records as usize * self.words;
        let final_args: Vec<&[u32]> = values[start..start + observed * self.words].chunks_exact(self.words).collect();
        static WIDEST: OnceLock<u32> = OnceLock::new();
        let widest = *WIDEST.get_or_init(|| super::widest(host().is_some_and(|h| super::amd(&h.device))));
        let raw_zero: Vec<usize> = raw.iter().enumerate().filter_map(|(i, a)| zero(r.kind, a).then_some(i)).collect();
        let final_zero: Vec<usize> = final_args.iter().enumerate().filter_map(|(i, a)| zero(r.kind, a).then_some(i)).collect();
        let invalid_raw: Vec<usize> = raw.iter().enumerate().filter_map(|(i, a)| invalid(r.kind, a, widest).then_some(i)).collect();
        let changed: Vec<usize> = raw.iter().zip(&final_args).enumerate().filter_map(|(i, (a, b))| (a != b).then_some(i)).collect();
        tracing::warn!(
            sample = r.sample, record_frame = r.frame, consume_record_frame = self.consume_frame,
            list = format_args!("{:#x}", r.list), recording = r.recording, indirect_ordinal = r.ordinal,
            pso = format_args!("{:#x}", r.pipeline), pipeline = %r.name, shaders = ?r.shaders,
            kind = r.kind, original_address = format_args!("{:#x}", r.source.2),
            original_resource = format_args!("{:#x}", r.source.0.as_raw() as usize), original_offset = r.source.1,
            count_address = ?r.count.as_ref().map(|(_, _, title)| *title), count_at_consume = ?count,
            count_resource = ?r.count.as_ref().map(|(buffer, _, _)| buffer.as_raw() as usize),
            count_offset = ?r.count.as_ref().map(|(_, at, _)| *at),
            requested_max = r.max, executed_count = executed, sampled_records = observed,
            records_truncated = executed as usize > observed, count_zero = executed == 0,
            original_stride = r.stride, scratch_at = r.at, execute_at = self.execute_at,
            scratch_resource = format_args!("{:#x}", self._source.as_raw() as usize),
            readback_resource = format_args!("{:#x}", self.back.as_raw() as usize),
            readback_offset = self.back_at, readback_bytes = self.bytes,
            execute_stride = self.execute_stride, execute_max = self.execute_max,
            record_in_execute = (r.at - self.execute_at) / u64::from(self.execute_stride),
            clamp_pass_recorded = r.clamp_pass, clamp_input_unverified = true,
            raw_at_consume = ?raw, executed_arguments = ?final_args,
            raw_zero = ?raw_zero, executed_zero = ?final_zero, invalid_under_guard = ?invalid_raw,
            clamped_or_source_changed = ?changed, submitted_executions = submitted,
            recording_reused = submitted > 1, replay_ambiguous = ambiguous,
            retirement_fence = format_args!("{:#x}", domain), fence,
            id = "E-GPU-INDIRECT-TRACE-SAMPLE", "indirect trace GPU snapshot"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_recording_requires_the_latest_fence_and_reports_once() {
        let mut recording = Recording { submitted: 2, last_fence: 20, ..Default::default() };
        assert_eq!(recording.ready(10), None);
        assert_eq!(recording.ready(u64::MAX), None);
        assert_eq!(recording.ready(20), Some(true));
        assert_eq!(recording.ready(20), None);
        recording.submitted = 3;
        recording.last_fence = 30;
        assert_eq!(recording.ready(20), None);
        assert_eq!(recording.ready(30), Some(false));
        assert_eq!(recording.ready(30), None);
        recording.submitted = 4;
        recording.last_fence = 40;
        assert_eq!(recording.ready(40), None);
        assert_eq!(recording.reports, 3);
        assert_eq!(recording.reported, 4);
        recording.submitted = 5;
        recording.last_fence = 50;
        assert_eq!(recording.ready(40), None);
        assert_eq!(recording.ready(50), None);
        assert_eq!(recording.reports, 3);
    }

    fn limits() -> Config {
        Config { directory: PathBuf::new(), filters: (0..9).map(|i| format!("filter{i}")).collect(),
            frames: 24, samples: 256, per_frame: 12, records: 2, all: false, inputs: Vec::new() }
    }

    #[test]
    fn selection_spreads_nine_identities_across_frames_and_rejects_late_duplicates() {
        let config = limits();
        let mut window = Window { first: Some(100), ..Default::default() };
        for frame in 100..124 {
            for identity in 0..9 {
                assert!(window.reserve(&config, frame, identity, &[identity]).is_some());
                for _ in 0..10 {
                    assert_eq!(window.reserve(&config, frame, identity, &[identity]), None);
                }
            }
        }
        assert_eq!(window.samples, 216);
        assert!(window.identities.iter().all(|i| i.selected == 24 && i.matching == 264 && i.limited == 240));
        assert_eq!(window.filter_selected, vec![24; 9]);
        assert_eq!(window.reserve(&config, 99, 0, &[0]), None);
        assert_eq!(window.reserve(&config, 100, 0, &[0]), None);
        assert_eq!(window.reserve(&config, 124, 0, &[0]), None);
        assert_eq!(window.samples, 216);
    }

    #[test]
    fn selection_enforces_frame_total_and_identity_census_limits() {
        let mut config = limits();
        config.samples = 14;
        let mut window = Window { first: Some(10), ..Default::default() };
        for identity in 0..300 {
            let selected = window.reserve(&config, 10, identity, &[0]);
            assert_eq!(selected.is_some(), identity < 12);
        }
        assert_eq!(window.identities.len(), 256);
        assert_eq!(window.identity_limit, 44);
        assert_eq!(window.reserve(&config, 11, 0, &[0]), Some(13));
        assert_eq!(window.reserve(&config, 11, 1, &[0]), Some(14));
        assert_eq!(window.reserve(&config, 11, 2, &[0]), None);
        assert_eq!(window.samples, 14);
        assert_eq!(window.filter_matching[0], 303);
    }

    #[test]
    fn selection_covers_4096_frames_without_reopening_old_quotas() {
        let mut config = limits();
        config.frames = u64::from(MAX_FRAMES);
        config.samples = MAX_SAMPLES;
        config.per_frame = 8;
        let mut window = Window { first: Some(100), ..Default::default() };
        for index in 0..MAX_FRAMES {
            for identity in 0..8 {
                assert_eq!(window.reserve(&config, 100 + u64::from(index), identity, &[identity]),
                    Some(index * 8 + identity as u32 + 1));
            }
        }
        assert_eq!(window.samples, MAX_SAMPLES);
        assert_eq!(window.per_frame, vec![8; MAX_FRAMES as usize]);
        assert!(window.identities.iter().all(|v| v.frames == vec![u64::MAX; 64]));
        for index in [0, 31, 32, 63, 64, 2048, 4095] {
            assert_eq!(window.reserve(&config, 100 + index, 0, &[0]), None);
        }
        assert_eq!(window.reserve(&config, 99, 0, &[0]), None);
        assert_eq!(window.reserve(&config, 100 + u64::from(MAX_FRAMES), 0, &[0]), None);
        assert_eq!(window.samples, MAX_SAMPLES);
    }

    #[test]
    fn late_frames_above_32_keep_identity_and_frame_limits() {
        let mut config = limits();
        config.frames = 65;
        config.per_frame = 1;
        let mut window = Window { first: Some(100), ..Default::default() };
        assert_eq!(window.reserve(&config, 164, 0, &[0]), Some(1));
        assert_eq!(window.reserve(&config, 132, 1, &[1]), Some(2));
        assert_eq!(window.reserve(&config, 164, 0, &[0]), None);
        assert_eq!(window.reserve(&config, 164, 2, &[2]), None);
        assert_eq!(window.reserve(&config, 131, 3, &[3]), Some(3));
        assert_eq!(window.reserve(&config, 132, 4, &[4]), None);
        assert_eq!(window.reserve(&config, 165, 5, &[5]), None);
        assert_eq!(window.samples, 3);
        assert_eq!(window.per_frame[31..=32], [1, 1]);
        assert_eq!(window.per_frame[64], 1);
        config.frames = u64::from(MAX_FRAMES) + 1;
        assert_eq!(window.reserve(&config, 133, 5, &[5]), None);
        assert_eq!(window.per_frame.len(), 65);
    }

    #[test]
    fn readback_capacity_caps_committed_bytes_for_the_largest_arguments() {
        for kind in [0, 1, 2, 10] {
            assert!(super::super::min_stride(kind).unwrap() as usize <= MAX_RECORD_BYTES);
        }
        assert_eq!(readback_capacity(64, 4), Some(65536));
        assert_eq!(readback_capacity(MAX_SAMPLES, 2), Some(2_752_512));
        assert_eq!(readback_capacity(MAX_SAMPLES, MAX_RECORDS), Some(21_102_592));
        assert!(readback_capacity(MAX_SAMPLES, MAX_RECORDS).unwrap() < MAX_READBACK_BYTES);
        assert_eq!(readback_capacity(0, 1), None);
        assert_eq!(readback_capacity(MAX_SAMPLES + 1, 1), None);
        assert_eq!(readback_capacity(1, MAX_RECORDS + 1), None);
        assert_eq!(readback_capacity(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn readback_slots_stay_disjoint_and_never_recycle() {
        let bytes = 4 + 2 * MAX_RECORDS as usize * MAX_RECORD_BYTES;
        let capacity = readback_capacity(MAX_SAMPLES, MAX_RECORDS).unwrap();
        let mut slots = ReadbackSlots { capacity, ..Default::default() };
        for i in 0..MAX_SAMPLES as usize {
            assert_eq!(slots.reserve(bytes), Some(i * bytes));
        }
        assert_eq!(slots.used, capacity);
        assert_eq!(slots.reserve(4), None);
        assert_eq!(slots.reserve(0), None);
        assert_eq!(slots.reserve(3), None);
        assert_eq!(slots.used, capacity);

        let mut mixed = ReadbackSlots { capacity: 1024, ..Default::default() };
        let mut end = 0;
        for bytes in [4, 28, 52, 84, 644] {
            assert_eq!(mixed.reserve(bytes), Some(end));
            end += bytes;
        }
        assert_eq!(mixed.used, end);
        assert_eq!(mixed.reserve(usize::MAX - 3), None);
        assert_eq!(mixed.used, end);
    }

    #[test]
    fn engine_arenas_have_separate_slots_and_a_combined_byte_limit() {
        use crate::host::two_queues::Engine;
        let direct = Engine::Direct as usize;
        let compute = Engine::Compute as usize;
        assert_ne!(direct, compute);
        assert!(direct < READBACK_ENGINES && compute < READBACK_ENGINES);
        let capacity = readback_capacity(MAX_SAMPLES, MAX_RECORDS).unwrap();
        assert_eq!(capacity * READBACK_ENGINES, 42_205_184);
        assert!(capacity * READBACK_ENGINES <= MAX_READBACK_TOTAL_BYTES);
        let mut arenas: [ReadbackSlots; READBACK_ENGINES] = std::array::from_fn(|_| {
            ReadbackSlots { capacity, ..Default::default() }
        });
        assert_eq!(arenas[direct].reserve(capacity), Some(0));
        assert_eq!(arenas[direct].reserve(4), None);
        assert_eq!(arenas[compute].reserve(84), Some(0));
        assert_eq!(arenas[compute].reserve(84), Some(84));
        assert_eq!(arenas[direct].used, capacity);
        assert_eq!(arenas[compute].used, 168);
    }

    #[test]
    fn present_intervals_keep_the_pretrigger_boundary_and_reject_other_domains() {
        let boundary = |frame, fence, domain| Boundary { frame, fence, domain,
            list: 1, recording: frame, marked: true };
        let mut presents = Presents::default();
        assert!(presents.observe(boundary(9, 100, 1), false, 2).is_none());
        let (before, after) = presents.observe(boundary(10, 120, 1), true, 2).unwrap();
        assert_eq!(before.map(|b| b.frame), Some(9));
        assert_eq!(after.interval(before), Some((100, 120)));
        assert_eq!(boundary(11, 130, 2).interval(Some(after)), None);
        assert_eq!(boundary(11, 110, 1).interval(Some(after)), None);
        assert_eq!(boundary(11, 120, 1).interval(Some(after)), None);
        assert!(presents.observe(boundary(11, 140, 1), true, 2).is_some());
        assert!(presents.observe(boundary(12, 160, 1), true, 2).is_none());
        assert!(presents.truncated);
        assert_eq!(presents.emitted, 2);
        assert_eq!(presents.previous.map(|b| b.frame), Some(12));
    }

    #[test]
    fn count_limits_records_before_interpreting_unwritten_tail() {
        assert_eq!(active(100, Some(0), 4), (0, 0));
        assert_eq!(active(100, Some(2), 4), (2, 2));
        assert_eq!(active(2, Some(100), 4), (2, 2));
        assert_eq!(active(100, None, 4), (100, 4));
        assert_eq!(active(0, None, 0), (0, 0));
    }

    #[test]
    fn guard_flags_do_not_overflow_on_garbage_records() {
        assert!(invalid(2, &[u32::MAX; 3], 65_535));
        assert!(invalid(0, &[u32::MAX; 4], 65_535));
        assert!(invalid(10, &[65_536, 1, 1], 65_535));
        assert!(!invalid(2, &[1 << 20, 1, 1], 1 << 20));
        assert!(!invalid(1, &[100, 2, u32::MAX, u32::MAX, u32::MAX], 65_535));
        assert!(zero(2, &[1, 0, 1]));
        assert!(!zero(1, &[3, 1, 0, 0, 0]));
    }
}
