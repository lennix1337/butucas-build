//! Bounded, opt-in submitted title-list receipt. No GPU readback, no private
//! bytes or addresses in the sidecar. A command digest commits to selected
//! native arguments, not resource contents, indirect records or GPU work.
//! Normal direct-queue fence completion is a separate, optional certificate.
use super::*;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use crate::pipeline::host::HostPipeline;
pub(super) mod async_link;

// One fixed-size fold per live recording. At most these many output records.
const MAX_LISTS: usize = 262_144;
const MAX_GROUPS: usize = 131_072;
// H1: 262136 lists / 53760 groups in 89.99 s. Even charging all
// those records to its first 27.84 s of gameplay, 200 s needs <1.89M
// lists / 387k groups at that rate. This is a bound, not a promise.
const FULL_LISTS: usize = 2_097_152;
const FULL_GROUPS: usize = 524_288;

#[derive(Clone, Copy)]
struct Limits { groups: usize, lists: usize }
impl Limits {
    fn new(full: bool) -> Self {
        if full { Self { groups: FULL_GROUPS, lists: FULL_LISTS } }
        else { Self { groups: MAX_GROUPS, lists: MAX_LISTS } }
    }
    fn admits(self, groups: usize, lists: usize, native: usize) -> bool {
        groups < self.groups && native <= MAX_JOB && lists.saturating_add(native) <= self.lists
    }
}
const MAX_JOB: usize = 4096;
const MAX_OPS: u64 = 1_048_576;
pub(crate) const DIRECT: usize = 0;
pub(crate) const INDEXED: usize = 1;
pub(crate) const DISPATCH: usize = 2;
pub(crate) const MESH: usize = 3;
pub(crate) const INDIRECT: usize = 4;
pub(crate) const BUFFER: usize = 5;
pub(crate) const TEXTURE: usize = 6;
pub(crate) const PSO: usize = 7;
pub(crate) const ROOT: usize = 8;
pub(crate) const HEAPS: usize = 9;
pub(crate) const VERTEX_VIEW: usize = 10;
pub(crate) const INDEX_VIEW: usize = 11;
pub(crate) const ROOT_CONSTANTS: usize = 12;
pub(crate) const ROOT_VIEW: usize = 13;
pub(crate) const ROOT_TABLE: usize = 14;
const KINDS: usize = 15;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WORKLOAD_RECEIPT").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// Exact leased owner; a later lookup cannot substitute for it.
pub(crate) fn owner(p: Option<&HostPipeline>, bound: usize) -> Option<[u8;32]> {
    if !enabled() { return None; }
    let p = p?;
    if p.pso.as_raw() as usize != bound { return None; }
    p.workload_identity.as_ref().map(|i| i.pso)
}

fn add(dst: &mut u64, n: u64, bad: &mut bool) {
    if let Some(v) = dst.checked_add(n) { *dst = v; } else { *bad = true; }
}

pub(super) struct Recording {
    id: u64,
    commands: blake3::Hasher,
    auxiliary: blake3::Hasher,
    counts: [u64; KINDS],
    quantities: [u64; KINDS],
    unknown: u64,
    bad: bool,
    ops: u64,
}

/// Selected indirect sample joins the exact folded recording and physical
/// command ordinal, never the guest call, resource address or a raw PSO pointer.
#[derive(Clone, Copy)]
pub(crate) struct IndirectIdentity {
    pub(super) recording: u64,
    pub(super) ordinal: u64,
    pub(super) owner: [u8; 32],
    pub(super) kind: u64,
}

impl Recording {
    fn indirect(&mut self, owner: Option<[u8;32]>, args: &[u64], max: u64) -> Option<IndirectIdentity> {
        let before = self.ops;
        self.op(INDIRECT, owner, args, Some(max));
        if self.bad || self.ops != before + 1 || max == 0 { return None; }
        Some(IndirectIdentity { recording: self.id, ordinal: self.ops, owner: owner?, kind: *args.first()? })
    }

    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut commands = blake3::Hasher::new();
        commands.update(b"workload title commands v1");
        let mut auxiliary = blake3::Hasher::new();
        auxiliary.update(b"workload title copies and binds v1");
        Self { id, commands, auxiliary, counts: [0; KINDS], quantities: [0; KINDS], unknown: 0, bad: id == 0, ops: 0 }
    }

    fn op(&mut self, kind: usize, owner: Option<[u8;32]>, args: &[u64], quantity: Option<u64>) {
        if self.ops >= MAX_OPS || kind >= KINDS { self.bad = true; return; }
        self.ops += 1;
        add(&mut self.counts[kind], 1, &mut self.bad);
        if let Some(n) = quantity { add(&mut self.quantities[kind], n, &mut self.bad); }
        else { self.unknown |= 1 << kind; }
        // Shader operations and PSO binds must carry the full identity.
        if (kind <= INDIRECT || kind == PSO || kind == ROOT) && owner.is_none() {
            self.unknown |= 1 << (16 + kind);
        }
        // Indirect arguments are GPU data, even if the max/stride is known.
        if kind == INDIRECT { self.unknown |= 1 << 32; }
        let h = if kind <= INDIRECT { &mut self.commands } else { &mut self.auxiliary };
        h.update(&[kind as u8, u8::from(owner.is_some())]);
        if let Some(id) = owner { h.update(&id); }
        h.update(&(args.len() as u64).to_le_bytes());
        for a in args { h.update(&a.to_le_bytes()); }
        h.update(&[u8::from(quantity.is_some())]);
        if let Some(n) = quantity { h.update(&n.to_le_bytes()); }
    }
}

/// Declared deferred work, not executed traffic. Occurrences (including
/// RefreshSet members) are counted with multiplicity, not a union/span.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Declared {
    bytes: [u64; 9],
    opaque: u64,
    bad: bool,
}

/// Per *submission occurrence*, not recording. Only copy_mapped's true
/// result certifies the original-source whole-copy path. False can include
/// partial/fallback bytes. Taken, early and wide paths are separately named
/// requested quantities, never inferred CPU traffic.
#[derive(Clone, Copy, Default)]
pub(super) struct Cpu {
    values: [u64; 14],
    bad: bool,
}
impl Cpu {
    pub(super) fn note(&mut self, category: usize, len: usize) {
        add(&mut self.values[2 * category], 1, &mut self.bad);
        add(&mut self.values[2 * category + 1], len as u64, &mut self.bad);
    }
}

impl Declared {
    pub(super) fn step(&mut self, step: &Step) {
        let (kind, n) = match step {
            Step::Copy(_, _, n) => (0, *n),
            Step::Fill(_, _, n, _) => (1, *n),
            Step::Refresh(_, _, n) => (2, *n),
            Step::RefreshSet(s) => {
                for m in s.members() { add(&mut self.bytes[2], m.len as u64, &mut self.bad); }
                return;
            }
            Step::GpuWrite(_, _, n) => (3, *n),
            Step::Texture(s) => (4, s.memory().1),
            Step::Plane((_, n), _) => (5, *n),
            Step::Placed(p) => (6, p.len),
            Step::Run(_) | Step::Host(..) => { add(&mut self.opaque, 1, &mut self.bad); return; }
        };
        add(&mut self.bytes[kind], n as u64, &mut self.bad);
    }
    pub(super) fn finish(&mut self, d: &Deferred) {
        for &(_, _, n) in &d.writes { add(&mut self.bytes[7], n as u64, &mut self.bad); }
        for &(_, _, rows) in &d.backs {
            if let Some(n) = (rows.row as u64).checked_mul((rows.rows * rows.slices) as u64) { add(&mut self.bytes[8], n, &mut self.bad); }
            else { self.bad = true; }
        }
    }
}

struct Occurrence {
    native: usize, // never written to disk
    used: bool,
    id: u64,
    commands: blake3::Hash,
    auxiliary: blake3::Hash,
    counts: [u64; KINDS],
    quantities: [u64; KINDS],
    unknown: u64,
    bad: bool,
    declared: Declared,
    cpu: Cpu,
}

impl HostList {
    pub(crate) fn mark_warp_recording(&self, claim: std::sync::Arc<crate::fg_cam::WarpRecordingClaim>, serial: u64, output_copy: u64) {
        let mut held = self.warp_claim.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = held.as_ref() {
            old.poison();
            claim.poison();
            return;
        }
        claim.recorded(serial, output_copy);
        *held = Some(claim);
    }

    /// Read/create the existing per-recording identity without changing its
    /// command fold. The V2 L row joins this ID to each native occurrence.
    pub(crate) fn warp_workload_recording(&self) -> Option<u64> {
        if !enabled() { return None; }
        let mut guard = self.workload.lock().unwrap_or_else(|e| e.into_inner());
        let recording = guard.get_or_insert_with(|| Box::new(Recording::new()));
        (!recording.bad && recording.id != 0).then_some(recording.id)
    }

    pub(crate) fn workload_op(&self, kind: usize, owner: Option<[u8;32]>, args: &[u64], quantity: Option<u64>) {
        if !enabled() { return; }
        self.workload.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| Box::new(Recording::new())).op(kind, owner, args, quantity);
    }

    /// Same command fold as workload_op(INDIRECT), with a link for the
    /// already-selected physical invocation query. Merged held commands
    /// still use workload_op and remain unqualified by this sample path.
    pub(crate) fn workload_indirect(&self, owner: Option<[u8;32]>, args: &[u64], max: u64) -> Option<IndirectIdentity> {
        if !enabled() { return None; }
        self.workload.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| Box::new(Recording::new())).indirect(owner, args, max)
    }

    pub(crate) fn workload_buffer(&self, dst_offset: u64, src_offset: u64, len: u64) {
        self.workload_op(BUFFER, None, &[dst_offset, src_offset, len], Some(len));
    }

    fn workload_snapshot(&self, native: usize, cpu: Cpu) -> Occurrence {
        let mut guard = self.workload.lock().unwrap_or_else(|e| e.into_inner());
        let r = guard.get_or_insert_with(|| Box::new(Recording::new()));
        let mut o = Occurrence { native, used: false, id: r.id, commands: r.commands.finalize(), auxiliary: r.auxiliary.finalize(), counts: r.counts,
            quantities: r.quantities, unknown: r.unknown, bad: r.bad || native == 0, declared: Declared::default(), cpu };
        drop(guard);
        let d = self.deferred();
        o.declared = summary::workload_declared(&d);
        o
    }
}

/// Captured after deferred steps and late coming, at the actual native cast.
/// Repeated list occurrences are retained individually, not deduplicated.
#[derive(Default)]
pub(super) struct Batch {
    entries: Vec<Occurrence>,
    bad: bool,
    warp: Vec<WarpOccurrence>,
}

struct WarpOccurrence {
    native: usize,
    claim: std::sync::Arc<crate::fg_cam::WarpRecordingClaim>,
    executed: bool,
}

impl Batch {
    pub(super) fn capture(&mut self, list: &HostList, native: Option<&ID3D12CommandList>, cpu: Cpu) {
        if crate::fg_cam::warp_dispatch_receipts_enabled()
            && let Some(claim) = list.warp_claim.lock().unwrap_or_else(|e| e.into_inner()).clone()
        {
            if let Some(native) = native.filter(|_| list.engine == two_queues::Engine::Direct && !async_compute::tracking()) {
                let native = native.as_raw() as usize;
                let mut ambiguous = false;
                for prior in &self.warp {
                    if prior.native == native || std::sync::Arc::ptr_eq(&prior.claim, &claim) { prior.claim.poison(); ambiguous = true; }
                }
                if !ambiguous && self.warp.len() < 16 {
                    self.warp.push(WarpOccurrence { native, claim, executed: false });
                } else { claim.poison(); }
            } else { claim.poison(); }
        }
        if !enabled() { return; }
        if self.entries.len() >= MAX_JOB { self.bad = true; return; }
        let o = list.workload_snapshot(native.map_or(0, |n| n.as_raw() as usize), cpu);
        if self.entries.iter().any(|prior| prior.native == o.native && prior.id != o.id) { self.bad = true; }
        self.entries.push(o);
    }
    fn take(&mut self, native: usize) -> Option<&Occurrence> {
        let n = self.entries.iter_mut().find(|o| !o.used && o.native == native && native != 0)?;
        n.used = true;
        Some(n)
    }
    pub(super) fn remaining(&self) -> bool { self.bad || self.entries.iter().any(|o| !o.used) }

    pub(super) fn has_warp(&self) -> bool { !self.warp.is_empty() }

    fn warp_executed(&mut self, group: &[Option<ID3D12CommandList>], fence: u64, host: &Host) {
        if self.warp.is_empty() { return; }
        if !direct_domain(host) || async_compute::tracking() {
            for o in &self.warp { o.claim.poison(); }
            return;
        }
        for o in &mut self.warp {
            let count = group.iter().flatten().filter(|n| n.as_raw() as usize == o.native).count();
            if count == 0 { continue; }
            if count != 1 || o.executed { o.claim.poison(); }
            else { o.claim.executed(fence); o.executed = true; }
        }
    }

    pub(super) fn warp_signalled(&self, fence: u64, success: bool) {
        for o in &self.warp {
            if !o.executed { o.claim.poison(); }
            else { o.claim.signalled(fence, success); }
        }
    }
}

fn qpc() -> u64 {
    let mut q = 0i64;
    // SAFETY: writable counter, no GPU work or wait.
    if unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut q) } == 0 || q <= 0 { 0 } else { q as u64 }
}
pub(super) fn begin() -> u64 {
    // Initialize the sidecar before the first native call, so a zero-delay
    // capture includes its first group and excludes file-open time from QPC.
    if enabled() && sink().is_some() { qpc() } else { 0 }
}

#[derive(Default)]
struct FenceProof {
    last_end: u64,
    signalled: bool,
    observed: bool,
    // Domain 0 = ordinary Host direct, 1 = async-plan direct, 2 = compute.
    domains: u8,
    engine_end: [u64;2],
    retirement: Option<Box<async_link::Retirement>>,
    links_observed: bool,
    // Normal direct-only end, later same-engine Ld binding and observation.
    direct_end: u64,
    direct_linked: bool,
    direct_link_observed: bool,
}

struct Sink {
    file: BufWriter<std::fs::File>,
    groups: usize,
    lists: usize,
    stopped: bool,
    cut: bool,
    limits: Limits,
    late_gaps: std::collections::HashSet<&'static str>,
    start: u64,
    last_end: u64,
    last_fence: u64,
    fences: std::collections::BTreeMap<u64, FenceProof>,
    // Only admitted fences enter either set. Each moves pending -> linked
    // -> observed at most once; post-CUT link signals drain existing state.
    direct_pending: std::collections::BTreeSet<(u64,u64)>, // terminal QPC, host job fence
    direct_waiting: std::collections::BTreeMap<(u64,u64),u64>, // Ld value, job fence -> signal hi
    async_gap: bool,
}
fn sink() -> Option<&'static Mutex<Sink>> {
    static OUT: OnceLock<Option<Mutex<Sink>>> = OnceLock::new();
    OUT.get_or_init(|| {
        let path = std::env::var_os("VICTORY_WORKLOAD_RECEIPT")?;
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path);
        let Ok(file) = file else { tracing::warn!("workload receipt file could not be created (use a new path)"); return None; };
        let mut hz = 0i64;
        // SAFETY: writable counter frequency.
        if unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut hz) } == 0 || hz <= 0 { return None; }
        let full = async_link::enabled() || std::env::var_os("VICTORY_WORKLOAD_FULL").is_some_and(|s| s == "1");
        let limits = Limits::new(full);
        // Do not lose the crossing gameplay-entry interval. Its preceding
        // QPC endpoint is only known retrospectively. Full starts at first
        // instrumented submission, irrespective of the delayed-mode knob.
        let delay = if full { 0 } else { std::env::var("VICTORY_WORKLOAD_DELAY_MS").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0).min(180_000) };
        let start = qpc().checked_add(delay.checked_mul(hz as u64)? / 1000)?;
        let mut file = BufWriter::with_capacity(64 << 10, file);
        let (scope, completion) = if async_link::enabled() {
            ("title_selected_native_queue_engines", "normal_host_direct_or_async_link_fences")
        } else { ("title_selected_native_direct_queue", "normal_host_direct_fence") };
        writeln!(file, "V 2 {} {hz} {start} {} {} scope={scope} helpers=omitted resources=unknown completion={completion} binds=selected_native_only copies=selected_native_only indirect=metadata_only identity={}", std::process::id(), limits.groups, limits.lists, u8::from(std::env::var_os("VICTORY_WORKLOAD_PSO_IDENTITY").is_some_and(|v| v == "1"))).ok()?;
        file.flush().ok()?;
        Some(Mutex::new(Sink { file, groups: 0, lists: 0, stopped: false, cut: false, limits, late_gaps: Default::default(), start, last_end: 0, last_fence: 0, fences: Default::default(), direct_pending: Default::default(), direct_waiting: Default::default(), async_gap: false }))
    }).as_ref()
}

impl Sink {
    fn stop(&mut self, reason: &str) {
        if self.stopped { return; }
        self.stopped = true;
        let _ = writeln!(self.file, "STOP {} {} {reason}", self.groups, self.lists).and_then(|_| self.file.flush());
        tracing::warn!(reason, groups = self.groups, lists = self.lists, "workload receipt stopped");
    }
    // CUT is an admission watermark, not a terminal STOP. Preserve S/C
    // for already emitted fences (including a shared cut fence). Only a
    // bounded set of later hazards can be written; no new proof entries.
    fn cut(&mut self, lo: u64, hi: u64, fence: u64, reason: &str, domain: u8) -> std::io::Result<()> {
        if self.cut { return Ok(()); }
        self.cut = true;
        if async_link::enabled() {
            writeln!(self.file, "CUT {} {} {lo} {hi} {fence} {reason} {domain}", self.groups, self.lists)?;
        } else { writeln!(self.file, "CUT {} {} {lo} {hi} {fence} {reason}", self.groups, self.lists)?; }
        self.file.flush()?;
        tracing::warn!(groups = self.groups, lists = self.lists, lo, hi, fence, "workload receipt admission capped; draining retained proofs");
        Ok(())
    }
    fn group(&mut self, batch: &mut Batch, group: &[Option<ID3D12CommandList>], start: u64, end: u64, fence: u64, domain: u8) -> std::io::Result<()> {
        // Preflight the bounded record count before emitting a group. The
        // number of native slots is an upper bound on title occurrences.
        // Fence numbers are reserved by the one host submission lock. Cuts
        // can share a value until its normal Signal; reuse or regression is
        // ambiguous even if a later fence happens to be complete.
        if fence == 0 || fence == u64::MAX || fence < self.last_fence
            || domain > 2 || (domain != 0 && !async_link::enabled())
            || self.fences.get(&fence).is_some_and(|p| p.signalled || p.observed || p.retirement.is_some() || p.direct_end != 0
                || (p.domains & 1 != 0) != (domain == 0))
        {
            self.stop("ambiguous-fence"); return Ok(());
        }
        if start == 0 || end < start || start < self.last_end {
            self.stop("invalid-qpc-order"); return Ok(());
        }
        self.last_fence = fence;
        if self.cut || !self.limits.admits(self.groups, self.lists, group.len()) {
            self.last_end = end;
            // A normal signal/observation for a retained fence must also
            // be behind later physical cuts of that same submission.
            if let Some(proof) = self.fences.get_mut(&fence) {
                proof.last_end = end;
                proof.domains |= 1 << domain;
                if domain != 0 { proof.engine_end[domain as usize - 1] = end; }
            }
            self.cut(start, end, fence, "group-capacity", domain)?;
            // Still consume the real membership, so later remaining() is
            // not a fabricated unmatched-list gap just because of the cap.
            for native in group.iter().flatten() { let _ = batch.take(native.as_raw() as usize); }
            return Ok(());
        }
        self.groups += 1;
        let seq = self.groups;
        let mut title = 0;
        let mut other = 0;
        let mut nulls = 0;
        let bad = batch.bad || start == 0 || end < start || start < self.last_end;
        self.last_end = self.last_end.max(end);
        if async_link::enabled() {
            writeln!(self.file, "G {seq} {start} {end} {fence} {} {} {domain}", group.len(), u8::from(bad))?;
        } else { writeln!(self.file, "G {seq} {start} {end} {fence} {} {}", group.len(), u8::from(bad))?; }
        for native in group {
            let Some(native) = native else { nulls += 1; continue; };
            let Some(o) = batch.take(native.as_raw() as usize) else { other += 1; continue; };
            title += 1;
            self.lists += 1;
            write!(self.file, "L {seq} {} {} {} {} {}", o.id, o.commands.to_hex(), o.auxiliary.to_hex(), o.unknown, u8::from(o.bad || o.declared.bad || o.cpu.bad))?;
            for n in o.counts.into_iter().chain(o.quantities).chain(o.declared.bytes).chain([o.declared.opaque]).chain(o.cpu.values) { write!(self.file, " {n}")?; }
            writeln!(self.file)?;
        }
        writeln!(self.file, "E {seq} {title} {other} {nulls}")?;
        let proof = self.fences.entry(fence).or_default();
        proof.last_end = end;
        proof.domains |= 1 << domain;
        if domain != 0 { proof.engine_end[domain as usize - 1] = end; }
        // Periodic complete groups survive forced process termination. The
        // incomplete tail is never a complete capture interval.
        if seq.is_multiple_of(32) { self.file.flush()?; }
        Ok(())
    }
}

/// Only after the actual ExecuteCommandLists returned. This is a CPU queue
/// submission receipt, not a completed fence or shader invocation receipt.
pub(super) fn submitted(batch: &mut Batch, group: &[Option<ID3D12CommandList>], start: u64, fence: u64, host: &Host) {
    batch.warp_executed(group, fence, host);
    if !enabled() { return; }
    submitted_at(batch, group, start, qpc(), fence, host, 0);
}

fn submitted_at(batch: &mut Batch, group: &[Option<ID3D12CommandList>], start: u64, end: u64, fence: u64, host: &Host, domain: u8) {
    if !direct_domain(host) { gap("ambiguous-host-domain", fence); return; }
    let Some(out) = sink() else { return; };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    if out.stopped { return; }
    if start != 0 && start < out.start {
        // Consume membership even outside the output window, so replay or
        // earlier cuts cannot be misattributed to a later emitted group.
        for n in group.iter().flatten() { let _ = batch.take(n.as_raw() as usize); }
        return;
    }
    if out.group(batch, group, start, end, fence, domain).is_err() { out.stop("io-error"); }
}

// Domain 1 is the singleton Host's physical direct queue and its fence,
// not a title queue, a COM address written to disk, or the relay-fetch fence.
fn direct_domain(host: &Host) -> bool {
    super::HOST.get().and_then(Option::as_ref).is_some_and(|h| std::ptr::eq(h, host))
}

/// Only call after Signal on that host's direct queue returns. Rescue never
/// calls this. The async retire queue may also signal host.fence, so tracking
/// that mode (including previously made compute lists) is unqualified.
pub(super) fn normal_signal(host: &Host, fence: u64, success: bool) {
    if !enabled() { return; }
    if !success { gap("normal-signal-failed", fence); return; }
    if !direct_domain(host) { gap("ambiguous-host-domain", fence); return; }
    if async_link::enabled() { record_direct_end(host, fence); }
    if async_compute::tracking() {
        gap(if async_link::enabled() { "async-host-fence-ambiguous" } else { "async-compute-domain" }, fence);
        return;
    }
    let Some(out) = sink() else { return; };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    if out.stopped { return; }
    let at = qpc();
    let Some(p) = out.fences.get_mut(&fence) else { return; }; // before window
    if p.domains != 1 || p.signalled || at == 0 || at < p.last_end { out.stop("ambiguous-signal"); return; }
    p.signalled = true;
    if writeln!(out.file, "S 1 {fence} {at}").and_then(|_| out.file.flush()).is_err() { out.stop("io-error"); }
}

/// Observe only on normal sync/settle/relay paths already known to have
/// passed their fence gate. No new event, wait, query heap, or GPU timestamp.
/// Relay can observe a fast completion before the sender publishes S; both
/// rows are independently joined to the same fence and groups by the parser.
pub(super) fn observed(host: &Host, fence: u64, path: &'static str) {
    if !enabled() { return; }
    if !direct_domain(host) { gap("ambiguous-host-domain", fence); return; }
    if async_link::enabled() {
        observe_direct_links(host);
        let async_job = sink().is_some_and(|out| out.lock().unwrap_or_else(|e| e.into_inner()).fences.get(&fence)
            .is_some_and(|p| p.domains & !1 != 0));
        if async_job { observe_async(host, fence, path); return; }
    }
    if async_compute::tracking() {
        gap(if async_link::enabled() { "async-host-fence-ambiguous" } else { "async-compute-domain" }, fence);
        return;
    }
    // SAFETY: plain queries of the same live singleton host fence/device.
    let complete = unsafe { host.fence.GetCompletedValue() };
    // SAFETY: live singleton host device; plain device-removed query.
    if complete == u64::MAX || complete < fence || unsafe { host.device.GetDeviceRemovedReason() }.is_err() {
        gap("unhealthy-fence-observation", fence); return;
    }
    let Some(out) = sink() else { return; };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    if out.stopped { return; }
    let at = qpc();
    let Some(p) = out.fences.get_mut(&fence) else { return; };
    if p.observed { return; }
    if p.domains != 1 || at == 0 || at < p.last_end { out.stop("ambiguous-observation"); return; }
    p.observed = true;
    if writeln!(out.file, "C 1 {fence} {complete} {at} {path}").and_then(|_| out.file.flush()).is_err() { out.stop("io-error"); }
}

/// Mark only a normally finished direct-only job, after its actual
/// successful Host Signal. This marker does NOT certify that shared fence.
/// A rescue does not reach either caller; skipped executions cannot join.
fn record_direct_end(host: &Host, fence: u64) {
    if !direct_domain(host) { gap("ambiguous-host-domain", fence); return; }
    let at = qpc();
    let Some(out) = sink() else { return; };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    if out.stopped { return; }
    let Some(p) = out.fences.get_mut(&fence) else { return; };
    if !matches!(p.domains, 1 | 2) || p.retirement.is_some() || p.direct_end != 0 || at == 0 || at < p.last_end {
        out.stop("ambiguous-direct-end"); return;
    }
    p.direct_end = at;
    out.direct_pending.insert((at,fence));
    // The subsequent K flush (or ordinary S/C) persists D before evidence.
    if writeln!(out.file, "D {fence} {at}").is_err() { out.stop("io-error"); }
}

/// Called only by a normal actual Ld Signal on this same Host's direct
/// queue, after the existing link order check. Non-overlapping CPU call
/// brackets establish queue enqueue order: D ended before Signal began.
/// Never substitute a later Host-fence value, a compute link or a rescue.
fn link_direct(host: &Host, link: async_link::Link) {
    if !direct_domain(host) { gap("ambiguous-host-domain", 0); return; }
    let Some(out) = sink() else { return; };
    {
        let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
        if out.stopped { return; }
        let mut wrote = false;
        while let Some(&(at,fence)) = out.direct_pending.first() {
            // Equal QPC ticks are not a strict bracket proof.
            if at >= link.bracket.lo { break; }
            out.direct_pending.pop_first();
            let Some(p) = out.fences.get_mut(&fence) else { out.stop("ambiguous-direct-link"); return; };
            if p.direct_end != at || p.direct_linked || p.retirement.is_some() || !matches!(p.domains,1 | 2) {
                out.stop("ambiguous-direct-link"); return;
            }
            p.direct_linked = true;
            out.direct_waiting.insert((link.value,fence), link.bracket.hi);
            if writeln!(out.file, "K {fence} {} {} {} {} {}", link.value, link.bracket.lo, link.bracket.hi,
                link.previous, link.previous_hi).is_err() { out.stop("io-error"); return; }
            wrote = true;
        }
        if wrote && out.file.flush().is_err() { out.stop("io-error"); return; }
    }
    observe_direct_links(host);
}

/// A healthy independent physical Ld observation. A fast query may occur
/// before a concurrent K is published; only drain bindings whose signal
/// bracket ended before this observation. No new event or wait.
fn observe_direct_links(host: &Host) {
    let Some(out) = sink() else { return; };
    {
        let out = out.lock().unwrap_or_else(|e| e.into_inner());
        if out.stopped || out.direct_waiting.is_empty() { return; }
    }
    // SAFETY: live singleton host device; plain device-removed query.
    if !direct_domain(host) || !async_link::healthy(1) || unsafe { host.device.GetDeviceRemovedReason() }.is_err() {
        gap("async-link-unhealthy", 0); return;
    }
    let Some(complete) = async_compute::direct_link_completed() else { gap("async-link-unhealthy", 0); return; };
    // SAFETY: live singleton host device; plain device-removed query.
    if complete == u64::MAX || !async_link::healthy(1) || unsafe { host.device.GetDeviceRemovedReason() }.is_err() {
        gap("async-link-unhealthy", 0); return;
    }
    let at = qpc();
    if at == 0 { gap("async-link-unhealthy", 0); return; }
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    if out.stopped { return; }
    let mut wrote = false;
    while let Some((&(value,fence),&hi)) = out.direct_waiting.first_key_value() {
        if value > complete || hi > at { break; }
        out.direct_waiting.pop_first();
        let Some(p) = out.fences.get_mut(&fence) else { out.stop("ambiguous-direct-observation"); return; };
        if !p.direct_linked || p.direct_link_observed || !matches!(p.domains,1 | 2) || p.retirement.is_some() {
            out.stop("ambiguous-direct-observation"); return;
        }
        p.direct_link_observed = true;
        if writeln!(out.file, "U {fence} {value} {complete} {at}").is_err() { out.stop("io-error"); return; }
        wrote = true;
    }
    if wrote && out.file.flush().is_err() { out.stop("io-error"); }
}

/// Record the actual successful per-engine signals, matched successful
/// retire waits and normal retire signal. No inference from the planner or
/// the aggregate host fence's numerical threshold.
fn record_retirement(host: &Host, fence: u64, proof: async_link::Retirement) {
    if !direct_domain(host) { gap("ambiguous-host-domain", fence); return; }
    let Some(out) = sink() else { return; };
    {
        let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
        if out.stopped { return; }
        let Some(p) = out.fences.get_mut(&fence) else { return; };
        if p.domains & 1 != 0 || p.retirement.is_some() || p.direct_end != 0
            || !proof.valid(fence, p.domains >> 1, p.engine_end, p.last_end) {
            out.stop("ambiguous-async-retirement"); return;
        }
        p.retirement = Some(Box::new(proof));
        let write = (|| -> std::io::Result<()> {
            write!(out.file, "R {fence} {}", proof.mask)?;
            for (l, w) in proof.links.into_iter().zip(proof.waits) {
                write!(out.file, " {} {} {} {} {} {} {}", l.value, l.bracket.lo, l.bracket.hi,
                    l.previous, l.previous_hi, w.lo, w.hi)?;
            }
            writeln!(out.file, " {} {} {} {} {}", proof.host_wait.0, proof.host_wait.1.lo, proof.host_wait.1.hi,
                proof.signal.lo, proof.signal.hi)?;
            out.file.flush()
        })();
        if write.is_err() { out.stop("io-error"); return; }
    }
    // Fast relay may have passed its host gate before R was published.
    // Independently query the actual link fences now; no added wait.
    observe_async(host, fence, "signal");
}

fn observe_async(host: &Host, fence: u64, path: &'static str) {
    let Some(out) = sink() else { return; };
    let proof = {
        let out = out.lock().unwrap_or_else(|e| e.into_inner());
        if out.stopped { return; }
        let Some(p) = out.fences.get(&fence) else { return; };
        if p.links_observed { return; }
        let Some(proof) = p.retirement.as_deref().copied() else { return; };
        proof
    };
    // SAFETY: live singleton host device; plain device-removed query.
    if !async_link::healthy(proof.mask) || unsafe { host.device.GetDeviceRemovedReason() }.is_err() {
        gap("async-link-unhealthy", fence); return;
    }
    let Some(mut complete) = async_compute::link_completed() else { gap("async-link-unhealthy", fence); return; };
    for (i, value) in complete.iter_mut().enumerate() {
        if proof.mask & (1 << i) == 0 { *value = 0; continue; }
        if *value == u64::MAX { gap("async-link-unhealthy", fence); return; }
        if *value < proof.links[i].value {
            if path != "signal" { gap("async-link-incomplete-at-retirement", fence); }
            return;
        }
    }
    // SAFETY: live singleton host device; plain device-removed query.
    if !async_link::healthy(proof.mask) || unsafe { host.device.GetDeviceRemovedReason() }.is_err() {
        gap("async-link-unhealthy", fence); return;
    }
    let at = qpc();
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    if out.stopped { return; }
    let Some(p) = out.fences.get_mut(&fence) else { return; };
    if p.links_observed { return; }
    if at < proof.signal.hi || p.retirement.as_deref() != Some(&proof) {
        out.stop("ambiguous-async-observation"); return;
    }
    p.links_observed = true;
    if writeln!(out.file, "O {fence} {} {} {at} {path}", complete[0], complete[1]).and_then(|_| out.file.flush()).is_err() {
        out.stop("io-error");
    }
}

/// An unsupported queue path, incomplete native join, or rescue is a gap,
/// not zero work. Separate records prevent joining across it.
pub(super) fn gap(reason: &'static str, fence: u64) {
    if !enabled() { return; }
    let Some(out) = sink() else { return; };
    let at = qpc();
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    // A pre-window rescue, async retire or ordering anomaly can satisfy a
    // later numerical threshold on the same fence. Keep those gaps even
    // before the delayed recording window. Missing title membership alone
    // cannot advance the physical fence and keeps its existing window rule.
    if out.stopped || (reason == "unmatched-title-list" && at != 0 && at < out.start) { return; }
    if matches!(reason, "async-compute-domain" | "async-host-fence-ambiguous") {
        if out.async_gap { return; }
        out.async_gap = true;
    }
    if out.cut || out.groups >= out.limits.groups {
        if out.cut(at, at, fence, "gap-capacity", 255).is_err() { out.stop("io-error"); return; }
        // Reasons are a closed set of static call-site strings. Dedup only
        // after CUT, preserving the first occurrence of each hazard even
        // when all admission slots are exhausted. Never discard async gaps.
        if out.late_gaps.insert(reason)
            && writeln!(out.file, "Y {at} {fence} {reason}").and_then(|_| out.file.flush()).is_err()
        { out.stop("io-error"); }
        return;
    }
    out.groups += 1;
    let seq = out.groups;
    if writeln!(out.file, "X {seq} {at} {fence} {reason}").and_then(|_| out.file.flush()).is_err() { out.stop("io-error"); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workload_full_limits_cover_h1_conservative_rate_but_remain_bounded() {
        let full = Limits::new(true);
        assert!(full.admits(386_208, 1_883_000, MAX_JOB));
        assert!(full.admits(FULL_GROUPS - 1, FULL_LISTS - MAX_JOB, MAX_JOB));
        assert!(!full.admits(FULL_GROUPS, 0, 0));
        assert!(!full.admits(0, FULL_LISTS - MAX_JOB + 1, MAX_JOB));
        assert!(!full.admits(0, 0, MAX_JOB + 1));
        let old = Limits::new(false);
        assert!(!old.admits(53_760, 262_136, 9));
    }
    #[test]
    fn workload_receipt_digest_order_and_multiplicity() {
        let mut a = Recording::new(); let mut b = Recording::new();
        a.op(DIRECT, Some([1;32]), &[3, 2, 0, 0], Some(6));
        b.op(DIRECT, Some([1;32]), &[3, 2, 0, 0], Some(6));
        assert_eq!(a.commands.finalize(), b.commands.finalize());
        a.op(PSO, Some([1;32]), &[], Some(1));
        assert_eq!(a.commands.finalize(), b.commands.finalize());
        assert_ne!(a.auxiliary.finalize(), b.auxiliary.finalize());
        b.op(DIRECT, Some([1;32]), &[3, 2, 0, 0], Some(6));
        assert_ne!(a.commands.finalize(), b.commands.finalize());
        assert_eq!(b.quantities[DIRECT], 12);
    }
    #[test]
    fn workload_receipt_missing_and_indirect_are_explicit() {
        let mut r = Recording::new();
        r.op(INDIRECT, None, &[1, 32, 4], Some(4));
        assert_ne!(r.unknown & (1 << (16 + INDIRECT)), 0);
        assert_ne!(r.unknown & (1 << 32), 0);
        r.op(TEXTURE, None, &[], None);
        assert_ne!(r.unknown & (1 << TEXTURE), 0);
        r.ops = MAX_OPS;
        r.op(DIRECT, Some([1;32]), &[], Some(0));
        assert!(r.bad);
    }
    #[test]
    fn workload_receipt_duplicate_native_occurrences_are_consumed() {
        let make = |id| Occurrence { native: 1, used: false, id, commands: blake3::hash(b"a"), auxiliary: blake3::hash(b"b"),
            counts: [0; KINDS], quantities: [0; KINDS], unknown: 0, bad: false, declared: Declared::default(), cpu: Cpu::default() };
        let mut batch = Batch { entries: vec![make(7), make(7)], bad: false, warp: Vec::new() };
        assert_eq!(batch.take(1).unwrap().id, 7);
        assert!(batch.remaining());
        assert_eq!(batch.take(1).unwrap().id, 7);
        assert!(!batch.remaining());
        assert!(batch.take(1).is_none());
    }
    #[test]
    fn workload_indirect_sample_link_does_not_change_fold() {
        let mut a = Recording::new(); let mut b = Recording::new();
        let owner = Some([9;32]); let args = [0,3,16,16,4,0,0];
        a.op(DIRECT, owner, &[3], Some(3));
        b.op(DIRECT, owner, &[3], Some(3));
        let link = a.indirect(owner, &args, 3).unwrap();
        b.op(INDIRECT, owner, &args, Some(3));
        assert_eq!(link.recording, a.id);
        assert_eq!(link.ordinal, 2);
        assert_eq!(link.owner, [9;32]);
        assert_eq!(a.commands.finalize(), b.commands.finalize());
        assert_eq!(a.unknown, b.unknown);
        assert_eq!(a.counts, b.counts);
        assert!(a.indirect(None, &args, 3).is_none());
        a.ops = MAX_OPS;
        assert!(a.indirect(owner, &args, 3).is_none());
    }
    #[test]
    fn workload_receipt_cpu_quantities_are_distinct() {
        let mut a = Cpu::default();
        a.note(0, 17); a.note(2, 23); a.note(3, 41); a.note(6, 12);
        assert_eq!(a.values, [1,17,0,0,1,23,1,41,0,0,0,0,1,12]);
        assert!(!a.bad);
    }
}
