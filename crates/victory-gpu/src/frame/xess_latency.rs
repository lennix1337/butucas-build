//! XeLL uses the title's existing frame correlation, independently of Reflex.
//! Missing tokens, missed input sleeps and failed SDK markers disable generation
//! for that present instead of making up simulation times at presentation.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::streamline::reflex::{Begin, Frames, Sample, SamplerIdentity, Stage};

// xell_latency_marker_t, in the SDK's order (input is sent during simulation).
const SIM_START: u32 = 0;
const SIM_END: u32 = 1;
const SUBMIT_START: u32 = 2;
const SUBMIT_END: u32 = 3;
const PRESENT_START: u32 = 4;
const PRESENT_END: u32 = 5;
const INPUT: u32 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Sampled,
    Submitting,
    Submitted,
    Presenting,
}

// XeLL's Sleep sequence must be consecutive, even when the title does not
// sample input for every presented frame. XeFG requires a unique present ID
// (SDK 3.0.2 xefg_swapchain.h: xefgSwapChainSetPresentId), not a Sleep for
// an uninstrumented, FG-disabled present. Keep those IDs disjoint. A valid
// instrumented frame always uses exactly its Sleep ID for markers and tags.
const PASSTHROUGH_FIRST: u32 = 1 << 31;

#[derive(Clone, Copy)]
struct Marked {
    title_index: u32,
    sdk_id: u32,
    phase: Phase,
}

#[derive(Clone, Copy)]
struct SerialSample {
    serial: u64,
    phase0: u64,
    sdk_id: u32,
}

#[derive(Default)]
struct Reasons {
    sleep_failed: u64,
    sleep_busy: u64,
    sample_raced: u64,
    context_reset: u64,
    stale_sleep: u64,
    sample_marker_failed: u64,
    serial_opened: u64,
    serial_duplicate: u64,
    serial_unresolved: u64,
    serial_bound: u64,
    submit_zero: u64,
    submit_unknown: u64,
    submit_no_sample: u64,
    submit_marker_failed: u64,
    present_zero: u64,
    present_unknown: u64,
    present_unbound: u64,
    present_reordered: u64,
    present_not_submitting: u64,
    ready: u64,
    submit_end_failed: u64,
    present_start_failed: u64,
    present_end_failed: u64,
    aborted: u64,
}

struct Ledger {
    frames: Frames,
    // Only successful SDK stages, bounded even if a simulation never presents.
    marked: Vec<Marked>,
    serial_pending: Vec<SerialSample>,
    last_serial: Option<u64>,
    next_sleep_id: u32,
    next_passthrough_id: u32,
    sleep_in_flight: bool,
    sleep_failed_in_context: bool,
    last_instrumented_present: u32,
    epoch: u64,
    reasons: Option<Reasons>,
    last_line: Option<Instant>,
}

impl Ledger {
    const fn new() -> Self {
        Self { frames: Frames::new(), marked: Vec::new(), serial_pending: Vec::new(), last_serial: None,
            next_sleep_id: 1, next_passthrough_id: PASSTHROUGH_FIRST,
            sleep_in_flight: false, sleep_failed_in_context: false, last_instrumented_present: 0, epoch: 0, reasons: None, last_line: None }
    }

    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.frames.reset_preserving_index();
        self.marked.clear();
        self.serial_pending.clear();
        self.last_serial = None;
        self.sleep_in_flight = false;
        self.sleep_failed_in_context = false;
        self.next_sleep_id = 1;
        self.next_passthrough_id = PASSTHROUGH_FIRST;
        self.last_instrumented_present = 0;
        self.reasons().context_reset += 1;
    }

    fn reasons(&mut self) -> &mut Reasons {
        self.reasons.get_or_insert_with(Reasons::default)
    }

    fn line(&mut self) -> Option<(crate::streamline::reflex::Counts, Reasons)> {
        let now = Instant::now();
        if self.last_line.is_some_and(|t| now.duration_since(t) < Duration::from_secs(10)) {
            return None;
        }
        self.last_line = Some(now);
        Some((self.frames.take_counts(), self.reasons.take().unwrap_or_default()))
    }

    fn phase(&self, id: u32) -> Option<Phase> {
        self.marked.iter().find(|m| m.sdk_id == id).map(|m| m.phase)
    }

    fn forget(&mut self, id: u32) {
        self.marked.retain(|m| m.sdk_id != id);
    }

    fn title_mark(&self, index: u32) -> Option<Marked> {
        self.marked.iter().find(|m| m.title_index == index).copied()
    }

    fn reserve_sleep(&mut self) -> Option<u32> {
        if self.sleep_in_flight || self.sleep_failed_in_context || self.next_sleep_id >= PASSTHROUGH_FIRST { return None; }
        let id = self.next_sleep_id;
        self.next_sleep_id += 1;
        self.sleep_in_flight = true;
        Some(id)
    }

    fn reserve_passthrough(&mut self) -> u32 {
        let id = self.next_passthrough_id;
        // Exhaustion fails closed at Session::present_begins (ID zero),
        // instead of reusing an ID from this context or the other namespace.
        self.next_passthrough_id = if id == 0 { 0 } else { id.checked_add(1).unwrap_or(0) };
        id
    }

    fn sampled(&mut self, index: u32, id: u32) {
        self.marked.retain(|m| m.title_index != index);
        // The underlying frame ledger keeps eight frames. Keep a little
        // headroom for an input sleep racing a present without growing forever.
        if self.marked.len() == 16 {
            self.marked.remove(0);
        }
        self.marked.push(Marked { title_index: index, sdk_id: id, phase: Phase::Sampled });
    }

    fn reserve_serial(&mut self, serial: u64) -> Option<u32> {
        if self.last_serial.is_some_and(|last| serial <= last) {
            self.reasons().serial_duplicate += 1;
            return None;
        }
        let id = self.reserve_sleep()?;
        self.last_serial = Some(serial);
        Some(id)
    }

    fn serial_sampled(&mut self, serial: u64, phase0: u64, sdk_id: u32) {
        // The title ring itself has sixteen entries; a sample without a
        // matching token cannot outlive that ring or occupy unbounded memory.
        if self.serial_pending.len() == 16 { self.serial_pending.remove(0); }
        self.serial_pending.push(SerialSample { serial, phase0, sdk_id });
        self.reasons().serial_opened += 1;
    }

    fn bind_serial(&mut self, index: u32, token: u64, record: Option<SerialRecord>) {
        let Some((serial, actual_token, phase0)) = record else { return };
        if actual_token != token || token == 0 || phase0 == 0 { return; }
        let Some(at) = self.serial_pending.iter().position(|p| p.serial == serial && p.phase0 == phase0) else { return };
        let sample = self.serial_pending.remove(at);
        self.sampled(index, sample.sdk_id);
        self.reasons().serial_bound += 1;
    }

    fn set(&mut self, id: u32, phase: Phase) {
        if let Some(mark) = self.marked.iter_mut().find(|m| m.sdk_id == id) { mark.phase = phase; }
    }

    fn complete(&mut self, id: u32) {
        if let Some(mark) = self.marked.iter().find(|m| m.sdk_id == id).copied() {
            self.frames.presented(mark.title_index);
        }
        self.forget(id);
    }

    fn present_id(&mut self, present: u64) -> (u32, bool) {
        let exact = self.frames.exact_presenting(present);
        if let Some(index) = exact {
            if let Some(mark) = self.title_mark(index) {
                if mark.sdk_id > self.last_instrumented_present && mark.phase == Phase::Submitting {
                    self.last_instrumented_present = mark.sdk_id;
                    self.reasons().ready += 1;
                    return (mark.sdk_id, true);
                }
                if mark.sdk_id <= self.last_instrumented_present { self.reasons().present_reordered += 1; }
                self.forget(mark.sdk_id);
            }
            self.reasons().present_not_submitting += 1;
            self.frames.presented(index);
        } else {
            self.reasons().present_unbound += 1;
        }
        (self.reserve_passthrough(), false)
    }
}

static LEDGER: Mutex<Ledger> = Mutex::new(Ledger::new());

/// VICTORY_XESS_CORRELATION_TRACE=1: bounded, world-only evidence of the
/// actual title calls, not synthetic XeLL markers. The trace has no effect
/// on admission, timing IDs or interpolation history. Off for normal play.
pub(crate) fn correlation_trace() -> bool {
    use std::sync::{OnceLock, atomic::{AtomicU32, Ordering}};
    static ON: OnceLock<bool> = OnceLock::new();
    static EVENTS: AtomicU32 = AtomicU32::new(0);
    *ON.get_or_init(|| std::env::var_os("VICTORY_XESS_CORRELATION_TRACE").is_some_and(|v| v == "1"))
        && crate::pipeline::failures::world_up()
        && EVENTS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < 16_384).then_some(n + 1)).is_ok()
}

#[inline(never)]
fn input_sites() -> [usize; 12] {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [std::ptr::null_mut::<std::ffi::c_void>(); 12];
    // SAFETY: twelve writable output slots; no hash output. Captured on
    // the actual input call, outside the frame ledger lock.
    unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    frames.map(|p| p as usize)
}

/// The loader publishes the mapped main image before title code executes.
/// Read its PE headers with the existing fault-safe title reader, once, so
/// host/inlined runtime frames and system DLL frames cannot form a key.
fn title_image_range(base: usize) -> Option<(usize, usize)> {
    static RANGE: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();
    if base == 0 { return None; }
    if let Some(&range) = RANGE.get() { return (range.0 == base).then_some(range); }
    let mut dos = [0u8; 64];
    if !crate::cores::read_title_bytes(base as *const u8, &mut dos) || &dos[..2] != b"MZ" { return None; }
    let off = u32::from_le_bytes(dos[60..64].try_into().ok()?) as usize;
    if !(64..=1 << 20).contains(&off) { return None; }
    let mut nt = [0u8; 84];
    if !crate::cores::read_title_bytes(base.checked_add(off)? as *const u8, &mut nt)
        || &nt[..4] != b"PE\0\0" || u16::from_le_bytes(nt[24..26].try_into().ok()?) != 0x20b
        || u16::from_le_bytes(nt[20..22].try_into().ok()?) < 60 { return None; }
    let size = u32::from_le_bytes(nt[80..84].try_into().ok()?) as usize;
    if size < off + nt.len() { return None; }
    let range = (base, base.checked_add(size)?);
    let &cached = RANGE.get_or_init(|| range);
    (cached == range).then_some(cached)
}

// Optional local-only serial facts. The mapped image and instruction
// signatures must match; no title offsets are embedded here. The original
// diagnostic-only file is also accepted, without enabling serial admission.
struct SerialFacts {
    addresses: [usize; 4],
    reader: Option<SamplerIdentity>,
}

static SERIAL_TRACE: std::sync::OnceLock<Option<SerialFacts>> = std::sync::OnceLock::new();

fn trace_address(range: (usize, usize), rva: usize, len: usize) -> Option<usize> {
    let at = range.0.checked_add(rva)?;
    (at.checked_add(len)? <= range.1 && len != 0).then_some(at)
}

fn next_rva(fields: &mut std::str::SplitWhitespace<'_>) -> Option<usize> {
    usize::from_str_radix(fields.next()?, 16).ok()
}

fn verify_trace_signature(range: (usize, usize), rva: usize, signature: &str) -> Option<()> {
    let signature = victory_core::title::hex(signature)?;
    if !(7..=32).contains(&signature.len()) { return None; }
    let at = trace_address(range, rva, signature.len())?;
    let mut actual = [0u8; 32];
    (crate::cores::read_title_bytes(at as *const u8, &mut actual[..signature.len()])
        && actual[..signature.len()] == signature).then_some(())
}

fn serial_trace_facts(range: (usize, usize), bytes: &[u8]) -> Option<SerialFacts> {
    // enabled byte, current serial, previous serial, ring, signature RVA,
    // signature bytes; all addresses are image-relative hexadecimal values.
    let mut fields = std::str::from_utf8(bytes).ok()?.split_whitespace();
    let addresses = [trace_address(range, next_rva(&mut fields)?, 1)?, trace_address(range, next_rva(&mut fields)?, 8)?,
        trace_address(range, next_rva(&mut fields)?, 8)?, trace_address(range, next_rva(&mut fields)?, 16 * 0x90)?];
    verify_trace_signature(range, next_rva(&mut fields)?, fields.next()?)?;
    let reader = if let Some(first) = fields.next() {
        let chain = [usize::from_str_radix(first, 16).ok()?, next_rva(&mut fields)?, next_rva(&mut fields)?];
        for &rva in &chain { trace_address(range, rva, 1)?; }
        verify_trace_signature(range, next_rva(&mut fields)?, fields.next()?)?;
        Some(SamplerIdentity::Callsite(chain))
    } else { None };
    if fields.next().is_some() { return None; }
    Some(SerialFacts { addresses, reader })
}

fn serial_trace_init(range: (usize, usize)) {
    SERIAL_TRACE.get_or_init(|| {
        let bytes = victory_core::title::file("xess-serial-trace.txt")?;
        serial_trace_facts(range, &bytes)
    });
}

fn trace_read<const N: usize>(address: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    crate::cores::read_title_bytes(address as *const u8, &mut bytes).then_some(bytes)
}

// Ring entry: full serial, exact assigned token, and phase-0 QPC. Treat
// concurrent title writes as observations only; never infer a missing token.
type SerialRecord = (u64, u64, u64);
type SerialSnapshot = (u8, u64, u64, Option<SerialRecord>, Option<SerialRecord>, Option<SerialRecord>, u32);

fn trace_serial_record(ring: usize, slot: usize) -> Option<SerialRecord> {
    let bytes = trace_read::<0x30>(ring + slot * 0x90)?;
    let serial = u64::from_le_bytes(bytes[..8].try_into().ok()?);
    let token = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let phase0 = u64::from_le_bytes(bytes[0x28..0x30].try_into().ok()?);
    (serial != u64::MAX && serial & 15 == slot as u64).then_some((serial, token, phase0))
}

/// Snapshot order: profiling enabled, current/previous serial, their ring
/// records, matching token record, and number of matches. The existing
/// bounded correlation trace is the only caller. No reads in normal play.
fn trace_serial(token: u64) -> Option<SerialSnapshot> {
    let [enabled, current, previous, ring] = SERIAL_TRACE.get()?.as_ref()?.addresses;
    let enabled = trace_read::<1>(enabled)?[0];
    let current = u64::from_le_bytes(trace_read::<8>(current)?);
    let previous = u64::from_le_bytes(trace_read::<8>(previous)?);
    let record = |serial| trace_serial_record(ring, (serial & 15) as usize).filter(|r| r.0 == serial);
    let mut matched = None;
    let mut matches = 0;
    if token != 0 {
        for slot in 0..16 {
            if let Some(r) = trace_serial_record(ring, slot).filter(|r| r.1 == token) {
                matches += 1;
                matched = Some(r);
            }
        }
    }
    Some((enabled, current, previous, record(current), record(previous),
        matched.filter(|_| matches == 1), matches))
}

/// VICTORY_XESS_SERIAL=1 requests exact simulation-to-token binding through
/// the locally certified title ring. Code default is off.
fn serial_requested() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_XESS_SERIAL").is_some_and(|v| v == "1"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CorrelationMode {
    Legacy,
    Serial,
}

static MODE: std::sync::OnceLock<CorrelationMode> = std::sync::OnceLock::new();

fn select_mode(mode: &std::sync::OnceLock<CorrelationMode>, requested: bool, certified: impl FnOnce() -> bool) -> CorrelationMode {
    *mode.get_or_init(|| {
        if requested && certified() { CorrelationMode::Serial } else { CorrelationMode::Legacy }
    })
}

/// Select before the first input can reserve a Sleep ID. This decision
/// persists across context resets: no per-frame fallback or mixing of the
/// serial and legacy ledgers. A startup submit with no preceding input
/// cannot have a successful sample and does not select a mode.
fn input_mode(image_base: usize) -> CorrelationMode {
    select_mode(&MODE, serial_requested(), || {
        let certified = title_image_range(image_base).is_some_and(|range| {
            serial_trace_init(range);
            SERIAL_TRACE.get().and_then(|f| f.as_ref()).is_some_and(|f| f.reader.is_some())
        });
        tracing::info!(target: "victory_gpu::xess::latency", certified,
            "XeLL serial certificate checked; false retains existing input correlation");
        certified
    })
}

fn serial_selected() -> bool {
    MODE.get() == Some(&CorrelationMode::Serial)
}

fn serial_current() -> Option<SerialRecord> {
    let [enabled, current, _, ring] = SERIAL_TRACE.get()?.as_ref()?.addresses;
    if trace_read::<1>(enabled)?[0] != 1 { return None; }
    let serial = u64::from_le_bytes(trace_read::<8>(current)?);
    if serial == u64::MAX { return None; }
    let record = trace_serial_record(ring, (serial & 15) as usize)?;
    (record.0 == serial && record.1 == 0 && record.2 != 0
        && u64::from_le_bytes(trace_read::<8>(current)?) == serial
        && trace_read::<1>(enabled)?[0] == 1).then_some(record)
}

fn serial_token(token: u64) -> Option<SerialRecord> {
    let [enabled, _, _, ring] = SERIAL_TRACE.get()?.as_ref()?.addresses;
    if token == 0 || trace_read::<1>(enabled)?[0] != 1 { return None; }
    let bytes = trace_read::<{16 * 0x90}>(ring)?;
    let mut matched = None;
    for (slot, entry) in bytes.as_chunks::<0x90>().0.iter().enumerate() {
        let serial = u64::from_le_bytes(entry[..8].try_into().ok()?);
        let actual_token = u64::from_le_bytes(entry[8..16].try_into().ok()?);
        let phase0 = u64::from_le_bytes(entry[0x28..0x30].try_into().ok()?);
        if actual_token != token || serial == u64::MAX || serial & 15 != slot as u64 { continue; }
        if matched.is_some() { return None; }
        matched = Some((serial, actual_token, phase0));
    }
    let record = matched?;
    (record.2 != 0 && trace_serial_record(ring, (record.0 & 15) as usize)? == record
        && trace_read::<1>(enabled)?[0] == 1).then_some(record)
}

/// Native NVAPI sleep uses the same independently certified input caller and
/// title serial as XeLL, but never adopts the legacy heuristic. A reading
/// is not proof that simulation started here. Keep the actual serial alive
/// across the input handoff; the driver call occurs before the hub lock.
pub fn native_reflex_input_begin(kind: u32, image_base: usize) -> Option<(u64, u64)> {
    if kind != 0x10 || !crate::native_reflex::admitted() { return None; }
    let range = title_image_range(image_base)?;
    serial_trace_init(range);
    let reader = SERIAL_TRACE.get()?.as_ref()?.reader?;
    if caller_identity(&input_sites(), range) != Some(reader) { return None; }
    let (serial, _, phase0) = serial_current()?;
    if !crate::native_reflex::begin(serial, phase0) { return None; }
    if serial_current() != Some((serial, 0, phase0)) {
        crate::native_reflex::abandon(serial, phase0);
        return None;
    }
    Some((serial, phase0))
}

/// Called only after the actual GameInput handoff (and outside its lock).
/// A failed or raced reading cannot become a latency sample for another job.
pub fn native_reflex_input_end(ticket: Option<(u64, u64)>, succeeded: bool) {
    let Some((serial, phase0)) = ticket else { return };
    if succeeded && serial_current() == Some((serial, 0, phase0)) {
        let _ = crate::native_reflex::input_sampled(serial, phase0);
    } else {
        crate::native_reflex::abandon(serial, phase0);
    }
}

/// Join the title's present token to an actual sampled serial. This is a
/// diagnostic receipt, not a host Present or a render-completion marker.
pub(crate) fn native_reflex_title_presents(frame: u64, origin: u64) {
    if !crate::native_reflex::admitted() { return; }
    let sampled = serial_token(origin).is_some_and(|(serial, _, phase0)| {
        crate::native_reflex::has_sampled(serial, phase0)
    });
    use std::sync::atomic::{AtomicU64, Ordering};
    static MATCHED: AtomicU64 = AtomicU64::new(0);
    static TOTAL: AtomicU64 = AtomicU64::new(0);
    if sampled { MATCHED.fetch_add(1, Ordering::Relaxed); }
    let total = TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
    if total == 1 || total.is_multiple_of(300) {
        tracing::info!(frame, origin, sampled, total, matched = MATCHED.load(Ordering::Relaxed),
            "native Reflex: exact input to title-present receipt (not physical present)");
    }
}

/// Use the first three consecutive return addresses in the actual title
/// image, not a hash, guessed thread ID, or a hardcoded title offset.
/// The 9/12 capture proved the identical keyboard/pad update call paths
/// run on eight distinct worker threads. Different callers stay distinct.
fn caller_identity(sites: &[usize], range: (usize, usize)) -> Option<SamplerIdentity> {
    let (base, end) = range;
    if base >= end { return None; }
    let in_title = |at: usize| (base..end).contains(&at);
    let start = sites.iter().position(|&at| in_title(at))?;
    let group = sites.get(start..start.checked_add(3)?)?;
    if !group.iter().all(|&at| in_title(at)) { return None; }
    Some(SamplerIdentity::Callsite([group[0] - base, group[1] - base, group[2] - base]))
}

/// VICTORY_XESS_CALLSITE=1: match the semantic input reader across job
/// worker migration. The player defaults enable it; 0 restores thread
/// identity. A failed unwind never impersonates another call path.
fn callsite_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_XESS_CALLSITE").is_some_and(|v| v == "1"))
}

fn ledger() -> std::sync::MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(|e| e.into_inner())
}

/// The old context must be unpublished before this call; do not hold its
/// publication lock while resetting the ledger.
pub(crate) fn xess_latency_reset() {
    ledger().reset();
}

fn serial_input_sampling(generation: u64, reader: SamplerIdentity, kind: u32, trace: bool) {
    let expected = SERIAL_TRACE.get().and_then(|f| f.as_ref()).and_then(|f| f.reader);
    if expected != Some(reader) { return; }
    let (serial, phase0, id, epoch) = {
        let mut l = ledger();
        if crate::xess::latency_generation() != Some(generation) || l.sleep_failed_in_context { return; }
        if l.sleep_in_flight {
            l.reasons().sleep_busy += 1;
            return;
        }
        let Some((serial, _, phase0)) = serial_current() else {
            l.reasons().serial_unresolved += 1;
            return;
        };
        let Some(id) = l.reserve_serial(serial) else { return };
        if trace {
            tracing::info!(target: "victory_gpu::xess::correlation", at_us = crate::host::now_us(),
                thread = crate::host::thread_id(), kind, serial, phase0, id, "serial input sleep");
        }
        (serial, phase0, id, l.epoch)
    };
    let slept = crate::xess::sleep_for(generation, id);
    let mut l = ledger();
    if epoch != l.epoch || crate::xess::latency_generation() != Some(generation) {
        l.reasons().stale_sleep += 1;
        return;
    }
    l.sleep_in_flight = false;
    if !slept {
        l.reasons().sleep_failed += 1;
        l.sleep_failed_in_context = true;
    } else if serial_current() != Some((serial, 0, phase0)) {
        // The title advanced during Sleep. Do not claim its already submitted
        // simulation or a subsequent simulation with this SDK ID.
        l.reasons().sample_raced += 1;
    } else if crate::xess::marker_for(generation, id, SIM_START) && crate::xess::marker_for(generation, id, INPUT) {
        l.serial_sampled(serial, phase0, id);
    } else {
        l.reasons().sample_marker_failed += 1;
    }
}

/// The title asks for current input. Called before taking its reading lock;
/// no ledger lock is held during the SDK sleep.
pub fn xess_input_sampling(kind: u32, image_base: usize) {
    let Some(generation) = crate::xess::latency_generation() else { return };
    let serial_mode = input_mode(image_base) == CorrelationMode::Serial;
    // The certified serial reader is the GameInput keyboard reading (kind
    // 0x10); the following pad reading of the same job cannot open a second
    // sample. Avoid its otherwise unnecessary stack walk and title reads.
    // The original policy and its diagnostic traces still see both devices.
    if serial_mode && kind != 0x10 { return; }
    let thread = crate::host::thread_id();
    let trace = correlation_trace();
    let callsite = callsite_on();
    let image = (trace || callsite || serial_mode).then(|| title_image_range(image_base)).flatten();
    if trace && let Some(range) = image { serial_trace_init(range); }
    let range = (callsite || serial_mode).then_some(image).flatten();
    let sites = (trace || range.is_some()).then(input_sites);
    let reader = range.zip(sites.as_ref()).and_then(|(r, s)| caller_identity(s, r)).unwrap_or(SamplerIdentity::Thread(thread));
    if serial_mode {
        serial_input_sampling(generation, reader, kind, trace);
        return;
    }
    let (index, id, epoch) = {
        let mut l = ledger();
        if crate::xess::latency_generation() != Some(generation) { return; }
        // Never reserve a second Sleep ID before the previous call returns:
        // a title thread switch or stale simulation must not reorder calls.
        if l.sleep_failed_in_context { return; }
        if l.sleep_in_flight {
            l.reasons().sleep_busy += 1;
            return;
        }
        let at_us = crate::host::now_us();
        let sample = l.frames.sample_from(thread, at_us, reader);
        if trace {
            tracing::info!(target: "victory_gpu::xess::correlation", at_us, thread, kind, ?sites, ?sample, ?reader, serial = ?trace_serial(0),
                origin_counter = crate::frames_begun(), "input");
        }
        let Sample::Open(index) = sample else { return };
        let Some(id) = l.reserve_sleep() else { return };
        (index, id, l.epoch)
    };
    let slept = crate::xess::sleep_for(generation, id);
    let mut l = ledger();
    if epoch != l.epoch || crate::xess::latency_generation() != Some(generation) {
        l.reasons().stale_sleep += 1;
        return;
    }
    l.sleep_in_flight = false;
    let before_submit = l.frames.sample_still_before_submit(index);
    let owed = l.frames.sampled(index, crate::host::now_us());
    if !slept {
        l.reasons().sleep_failed += 1;
        // The SDK does not report whether a failed call consumed the ID.
        // Do not cascade sequence errors or guess the next accepted ID.
        l.sleep_failed_in_context = true;
    } else if !before_submit || owed.is_empty() {
        l.reasons().sample_raced += 1;
    } else if crate::xess::marker_for(generation, id, SIM_START) && crate::xess::marker_for(generation, id, INPUT) {
        l.sampled(index, id);
    } else {
        l.reasons().sample_marker_failed += 1;
    }
}

/// The title's origin wait adopts the simulation that opened at input.
/// Without one, advance only the correlation ledger, never the SDK markers.
pub(super) fn origin(frame: u64, timeout_ms: u32, flags: u32) {
    let Some(generation) = crate::xess::latency_generation() else { return };
    let mut l = ledger();
    if crate::xess::latency_generation() != Some(generation) { return; }
    let thread = crate::host::thread_id();
    let at_us = crate::host::now_us();
    let begin = l.frames.begin(frame, thread, at_us);
    if correlation_trace() {
        tracing::info!(target: "victory_gpu::xess::correlation", at_us, thread, token = frame, timeout_ms, flags, ?begin, serial = ?trace_serial(frame), "origin");
    }
    match begin {
        Begin::Adopted(_) => {}
        Begin::Paced(id) | Begin::Unpaced(id) => {
            l.frames.reach(id, Stage::SimulationStart);
        }
    }
}

/// First exact tagged direct submission, on the title's submitting thread.
pub(crate) fn xess_title_submits(origin: u64) {
    let Some(generation) = crate::xess::latency_generation() else { return };
    let mut l = ledger();
    if crate::xess::latency_generation() != Some(generation) { return; }
    if origin == 0 {
        l.reasons().submit_zero += 1;
        return;
    }
    let thread = crate::host::thread_id();
    let at_us = crate::host::now_us();
    let Some(owed) = l.frames.exact_submit(origin, thread, at_us) else {
        l.reasons().submit_unknown += 1;
        return;
    };
    if let Some((index, _)) = owed {
        if serial_selected() {
            l.bind_serial(index, origin, serial_token(origin));
        }
        if correlation_trace() {
            tracing::info!(target: "victory_gpu::xess::correlation", at_us, thread, token = origin, index,
                sampled = l.title_mark(index).is_some(), serial = ?trace_serial(origin), "first submit");
        }
        let Some(Marked { sdk_id: id, phase: Phase::Sampled, .. }) = l.title_mark(index) else {
            l.reasons().submit_no_sample += 1;
            return;
        };
        if crate::xess::marker_for(generation, id, SIM_END) && crate::xess::marker_for(generation, id, SUBMIT_START) {
            l.set(id, Phase::Submitting);
        } else {
            l.reasons().submit_marker_failed += 1;
            l.forget(id);
        }
    }
}

/// Bind the exact first-plane title token to its queued present ordinal.
pub(crate) fn xess_title_presents(present: u64, origin: u64) {
    if let Some(generation) = crate::xess::latency_generation() {
        let mut l = ledger();
        if crate::xess::latency_generation() != Some(generation) { return; }
        if origin == 0 {
            l.reasons().present_zero += 1;
        } else {
            let thread = crate::host::thread_id();
            let bound = l.frames.exact_title_present(present, origin, thread);
            if correlation_trace() {
                tracing::info!(target: "victory_gpu::xess::correlation", at_us = crate::host::now_us(), thread,
                    present, token = origin, bound, serial = ?trace_serial(origin), "title present");
            }
            if !bound { l.reasons().present_unknown += 1; }
        }
    }
}

/// Called once for each XeSS proxy present, before recording its FG tags.
/// A fallback ID is unique, but never qualifies for interpolation.
pub(crate) fn xess_present_id(frame: u64) -> (u32, bool) {
    let (result, line) = {
        let mut l = ledger();
        let result = l.present_id(frame);
        if correlation_trace() {
            tracing::info!(target: "victory_gpu::xess::correlation", at_us = crate::host::now_us(), present = frame,
                id = result.0, ready = result.1, "host present");
        }
        (result, l.line())
    };
    if let Some((c, r)) = line {
        tracing::info!(target: "victory_gpu::xess::latency",
            begun = c.begun, adopted = c.adopted, opened = c.opened, belongs = c.belongs,
            held_back = c.held_back, other_thread = c.other_thread, stale = c.stale,
            openings_same_thread = c.openings_by_thread[0], openings_other_thread = c.openings_by_thread[1],
            first_submit_same_thread = c.first_submits_by_thread[0], first_submit_other_thread = c.first_submits_by_thread[1],
            sleep_failed = r.sleep_failed, sample_raced = r.sample_raced, sample_marker_failed = r.sample_marker_failed,
            sleep_busy = r.sleep_busy,
            serial_opened = r.serial_opened, serial_duplicate = r.serial_duplicate,
            serial_unresolved = r.serial_unresolved, serial_bound = r.serial_bound,
            context_reset = r.context_reset, stale_sleep = r.stale_sleep,
            submit_zero = r.submit_zero, submit_unknown = r.submit_unknown, submit_no_sample = r.submit_no_sample,
            submit_marker_failed = r.submit_marker_failed, present_zero = r.present_zero, present_unknown = r.present_unknown,
            present_unbound = r.present_unbound, present_reordered = r.present_reordered,
            present_not_submitting = r.present_not_submitting, ready = r.ready,
            submit_end_failed = r.submit_end_failed, present_start_failed = r.present_start_failed,
            present_end_failed = r.present_end_failed, aborted = r.aborted,
            "XeLL correlation: input, exact title tokens and FG eligibility since last line (ready is before final markers)");
    }
    result
}

/// Called after all preceding submission jobs have reached the host queue.
pub(crate) fn xess_submit_end(id: u32) -> bool {
    let Some(generation) = crate::xess::latency_generation() else { return false };
    let mut l = ledger();
    if crate::xess::latency_generation() != Some(generation) || l.phase(id) != Some(Phase::Submitting) {
        return false;
    }
    if crate::xess::marker_for(generation, id, SUBMIT_END) {
        l.set(id, Phase::Submitted);
        true
    } else {
        l.reasons().submit_end_failed += 1;
        l.forget(id);
        false
    }
}

/// Immediately before the real proxy Present call (after any pacing hold).
pub(crate) fn xess_present_start(id: u32) -> bool {
    let Some(generation) = crate::xess::latency_generation() else { return false };
    let mut l = ledger();
    if crate::xess::latency_generation() != Some(generation) || l.phase(id) != Some(Phase::Submitted) {
        return false;
    }
    if crate::xess::marker_for(generation, id, PRESENT_START) {
        l.set(id, Phase::Presenting);
        true
    } else {
        l.reasons().present_start_failed += 1;
        l.forget(id);
        false
    }
}

/// Immediately after the real proxy Present call, including failed calls.
pub(crate) fn xess_present_end(id: u32) {
    let generation = crate::xess::latency_generation();
    let mut l = ledger();
    if l.phase(id) == Some(Phase::Presenting)
        && !generation.is_some_and(|generation| crate::xess::marker_for(generation, id, PRESENT_END))
    {
        l.reasons().present_end_failed += 1;
    }
    l.complete(id);
}

/// A reserved present was abandoned before the actual DXGI call.
pub(crate) fn xess_present_abort(id: u32) {
    let mut l = ledger();
    l.reasons().aborted += 1;
    l.complete(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_addresses_cannot_escape_mapped_image() {
        assert_eq!(trace_address((0x1000, 0x2000), 0xff8, 8), Some(0x1ff8));
        assert_eq!(trace_address((0x1000, 0x2000), 0xff9, 8), None);
        assert_eq!(trace_address((0x1000, 0x2000), usize::MAX, 8), None);
        assert_eq!(trace_address((0x1000, 0x2000), 0, 0), None);
    }

    #[test]
    fn serial_mode_is_opt_in_and_latched_before_sampling() {
        use std::sync::OnceLock;
        let off = OnceLock::new();
        assert_eq!(select_mode(&off, false, || panic!("off must not read certificate")), CorrelationMode::Legacy);
        assert_eq!(select_mode(&off, true, || panic!("must not reselect")), CorrelationMode::Legacy);

        let missing = OnceLock::new();
        assert_eq!(select_mode(&missing, true, || false), CorrelationMode::Legacy);
        assert_eq!(select_mode(&missing, true, || panic!("must not reselect after missing certificate")), CorrelationMode::Legacy);

        let valid = OnceLock::new();
        assert_eq!(valid.get(), None); // a render-only submit does not choose a policy
        assert_eq!(select_mode(&valid, true, || true), CorrelationMode::Serial);
        assert_eq!(select_mode(&valid, true, || panic!("unresolved frame must not fall back")), CorrelationMode::Serial);
        assert_eq!(select_mode(&valid, false, || panic!("must not reselect after context reset")), CorrelationMode::Serial);
    }

    #[test]
    fn serial_overlap_binds_each_sleep_to_its_actual_token() {
        let mut l = Ledger::new();
        let first = l.reserve_serial(40).unwrap();
        l.sleep_in_flight = false;
        l.serial_sampled(40, 100, first);
        // Next simulation begins before the previous title origin/submit.
        let second = l.reserve_serial(41).unwrap();
        l.sleep_in_flight = false;
        l.serial_sampled(41, 200, second);
        assert_eq!(second, first + 1);
        assert_eq!(l.reserve_serial(41), None);
        assert_eq!(l.reserve_serial(40), None);
        for (token, serial, phase0, sdk) in [(70, 40, 100, first), (71, 41, 200, second)] {
            let Begin::Paced(index) = l.frames.begin(token, 1, token) else { panic!("exact origin") };
            l.frames.reach(index, Stage::SimulationStart);
            assert!(matches!(l.frames.exact_submit(token, 1, token + 1), Some(Some(_))));
            l.bind_serial(index, token, Some((serial, token, phase0)));
            assert_eq!(l.title_mark(index).unwrap().sdk_id, sdk);
            l.set(sdk, Phase::Submitting);
            assert!(l.frames.exact_title_present(token, token, 1));
            assert_eq!(l.present_id(token), (sdk, true));
            l.complete(sdk);
        }
        assert!(l.serial_pending.is_empty());
    }

    #[test]
    fn serial_binding_rejects_unknown_token_phase_and_duplicate_consumption() {
        let mut l = Ledger::new();
        let id = l.reserve_serial(40).unwrap();
        l.sleep_in_flight = false;
        l.serial_sampled(40, 100, id);
        l.bind_serial(1, 90, None);
        l.bind_serial(1, 90, Some((40, 91, 100)));
        l.bind_serial(1, 90, Some((40, 90, 101)));
        l.bind_serial(1, 90, Some((41, 90, 100)));
        assert!(l.title_mark(1).is_none());
        l.bind_serial(1, 90, Some((40, 90, 100)));
        assert_eq!(l.title_mark(1).unwrap().sdk_id, id);
        l.bind_serial(2, 91, Some((40, 91, 100)));
        assert!(l.title_mark(2).is_none());
        l.reset();
        assert!(l.serial_pending.is_empty());
        assert_eq!(l.reserve_serial(40), Some(1));
    }

    #[test]
    fn caller_identity_ignores_host_frames_but_requires_three_title_returns() {
        let range = (0x1000, 0x9000);
        let expected = Some(SamplerIdentity::Callsite([0x10, 0x220, 0x330]));
        assert_eq!(caller_identity(&[0x100, 0x200, 0x1010, 0x1220, 0x1330, 0xa000], range), expected);
        assert_eq!(caller_identity(&[0x1010, 0x1220, 0x1330], range), expected);
        assert_eq!(caller_identity(&[0x1010, 0xa000, 0x1220, 0x1330], range), None);
        assert_eq!(caller_identity(&[0x1010, 0x1220], range), None);
        assert_ne!(caller_identity(&[0x1010, 0x1220, 0x1340], range), expected);
    }

    #[test]
    fn migrating_input_job_keeps_exact_sleep_and_present_ids_without_accepting_other_callers() {
        let mut l = Ledger::new();
        let reader = SamplerIdentity::Callsite([1, 2, 3]);
        let unrelated = SamplerIdentity::Callsite([1, 2, 4]);
        for token in 1..=24u64 {
            let thread = (token % 8 + 1) as u32;
            let at = token * 1000;
            let Sample::Open(index) = l.frames.sample_from(thread, at, reader) else { panic!("same reader migrated") };
            assert_eq!(l.frames.sample_from(thread + 10, at + 1, reader), Sample::Belongs);
            assert_eq!(l.frames.sample_from(thread, at + 2, unrelated), Sample::OtherThread);
            let id = l.reserve_sleep().unwrap();
            l.sleep_in_flight = false;
            l.frames.sampled(index, at + 3);
            l.sampled(index, id);
            assert_eq!(l.frames.begin(token, 99, at + 4), Begin::Adopted(index));
            assert!(matches!(l.frames.exact_submit(token, 99, at + 5), Some(Some(_))));
            l.set(id, Phase::Submitting);
            assert!(l.frames.exact_title_present(token, token, 99));
            assert_eq!(l.present_id(token), (id, true));
            assert_eq!(u64::from(id), token);
            l.complete(id);
        }
    }

    fn correlated(l: &mut Ledger, origin: u64, present: u64) -> u32 {
        let Sample::Open(index) = l.frames.sample(1, 1) else { panic!("sample not opened") };
        let id = l.reserve_sleep().unwrap();
        l.sleep_in_flight = false;
        l.frames.sampled(index, 2);
        l.sampled(index, id);
        assert!(matches!(l.frames.begin(origin, 1, 3), Begin::Adopted(i) if i == index));
        assert!(matches!(l.frames.exact_submit(origin, 1, 4), Some(Some(_))));
        l.set(id, Phase::Submitting);
        l.frames.exact_title_present(present, origin, 1);
        id
    }

    #[test]
    fn exact_frame_uses_same_id_for_tags_and_markers() {
        let mut l = Ledger::new();
        let id = correlated(&mut l, 10, 20);
        assert_eq!(l.present_id(20), (id, true));
    }

    #[test]
    fn missing_or_reordered_binding_cannot_enable_generation() {
        let mut l = Ledger::new();
        let id = correlated(&mut l, 10, 20);
        l.frames.exact_title_present(19, 999, 1);
        let (fallback, ready) = l.present_id(19);
        assert!(fallback > id && !ready);
        let (next, ready) = l.present_id(20);
        assert_eq!((next, ready), (id, true));
    }

    #[test]
    fn failed_sdk_stage_is_not_ready() {
        let mut l = Ledger::new();
        let id = correlated(&mut l, 10, 20);
        l.forget(id);
        assert_eq!(l.present_id(20), (PASSTHROUGH_FIRST, false));
    }

    #[test]
    fn context_reset_drops_old_stages_and_starts_new_sdk_sequence() {
        let mut l = Ledger::new();
        let old = correlated(&mut l, 10, 20);
        let epoch = l.epoch;
        l.reset();
        assert_ne!(l.epoch, epoch);
        assert!(l.phase(old).is_none());
        assert!(l.frames.exact_presenting(20).is_none());
        assert!(!l.frames.sample_still_before_submit(old));
        let (fallback, ready) = l.present_id(20);
        assert!(fallback > old && !ready);
        let next = correlated(&mut l, 11, 21);
        assert_eq!(next, 1);
        assert_eq!(l.present_id(21), (next, true));
    }

    #[test]
    fn submission_during_sleep_cannot_qualify_late_sample() {
        let mut l = Ledger::new();
        let Sample::Open(id) = l.frames.sample(1, 1) else { panic!("sample not opened") };
        assert!(matches!(l.frames.begin(10, 2, 2), Begin::Adopted(i) if i == id));
        assert!(matches!(l.frames.exact_submit(10, 2, 3), Some(None)));
        assert!(!l.frames.sample_still_before_submit(id));
        l.frames.sampled(id, 4);
        l.frames.exact_title_present(20, 10, 2);
        assert_eq!(l.present_id(20), (PASSTHROUGH_FIRST, false));
    }

    #[test]
    fn unknown_submission_and_repeat_present_do_not_bind() {
        let mut l = Ledger::new();
        let Sample::Open(id) = l.frames.sample(1, 1) else { panic!("sample not opened") };
        l.frames.sampled(id, 2);
        assert!(matches!(l.frames.begin(10, 1, 3), Begin::Adopted(i) if i == id));
        assert!(l.frames.exact_submit(0, 1, 4).is_none());
        assert!(l.frames.exact_submit(99, 1, 5).is_none());
        assert!(matches!(l.frames.exact_submit(10, 1, 6), Some(Some(_))));
        let sdk_id = l.reserve_sleep().unwrap();
        l.sleep_in_flight = false;
        l.sampled(id, sdk_id);
        l.set(sdk_id, Phase::Submitting);
        l.frames.exact_title_present(20, 10, 1);
        l.frames.exact_title_present(21, 10, 1);
        assert_eq!(l.present_id(20), (sdk_id, true));
        let (repeat, ready) = l.present_id(21);
        assert_eq!((repeat, ready), (PASSTHROUGH_FIRST, false));
    }

    #[test]
    fn skipped_title_frames_and_passthrough_do_not_skip_sleep_ids() {
        let mut l = Ledger::new();
        let first = correlated(&mut l, 10, 20);
        assert_eq!(l.present_id(20), (first, true));
        l.complete(first);
        assert_eq!(l.present_id(21), (PASSTHROUGH_FIRST, false));
        assert!(matches!(l.frames.begin(11, 2, 10), Begin::Unpaced(_) | Begin::Paced(_)));
        l.frames.exact_title_present(22, 11, 2);
        assert_eq!(l.present_id(22), (PASSTHROUGH_FIRST + 1, false));
        assert_eq!(l.reserve_sleep(), Some(first + 1));
        assert_eq!(l.reserve_sleep(), None);
    }

    #[test]
    fn failed_sleep_disables_only_this_context() {
        let mut l = Ledger::new();
        assert_eq!(l.reserve_sleep(), Some(1));
        l.sleep_in_flight = false;
        l.sleep_failed_in_context = true;
        assert_eq!(l.reserve_sleep(), None);
        l.reset();
        assert_eq!(l.reserve_sleep(), Some(1));
    }
}
