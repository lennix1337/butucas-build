//! Bounded direct-queue packed IA command and invocation evidence.
//! One independently budgeted query per selected VS per recording. Query
//! slots are never recycled; a replay before readback makes its query
//! ambiguous. No diagnostic waits or title resource modifications.
use super::*;
use std::sync::atomic::AtomicU64;

const TARGETS: usize = 2;
const LIMIT: usize = 64;
const SLOTS: usize = TARGETS * LIMIT;
const BYTES: usize = std::mem::size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>();
const _: () = assert!(BYTES == 88);

fn parse_targets(v: &str) -> Option<Vec<String>> {
    let keys: Vec<_> = v.split(',').map(str::trim).map(str::to_ascii_lowercase).collect();
    if keys.is_empty() || keys.len() > TARGETS || keys.iter().any(|k| {
        k.len() != 64 || !k.bytes().all(|b| b.is_ascii_hexdigit())
    }) || keys.len() == 2 && keys[0] == keys[1] { return None; }
    Some(keys)
}

/// VICTORY_PACKED_DRAW_PROOF: one or two comma-separated full BLAKE3 hashes.
/// A malformed or duplicate target list disables the diagnostic entirely.
fn wanted() -> Option<&'static [String]> {
    static TARGET: OnceLock<Option<Vec<String>>> = OnceLock::new();
    TARGET.get_or_init(|| std::env::var("VICTORY_PACKED_DRAW_PROOF").ok()
        .and_then(|v| parse_targets(&v))).as_deref()
}
pub(crate) fn enabled() -> bool { wanted().is_some() || recovered_targets().is_some() }

// Separate mode shares the existing slots and retirement path, never the
// packed IA admission. A target is an exact container AND effective DXIL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage { Vs, Ps, Cs }
impl Stage {
    fn key(self) -> &'static str {
        match self { Self::Vs => "vs", Self::Ps => "ps", Self::Cs => "cs" }
    }
    fn name(self) -> &'static str {
        match self { Self::Vs => "vertex", Self::Ps => "pixel", Self::Cs => "compute" }
    }
    fn invocations(self, value: &D3D12_QUERY_DATA_PIPELINE_STATISTICS) -> u64 {
        match self { Self::Vs => value.VSInvocations, Self::Ps => value.PSInvocations,
            Self::Cs => value.CSInvocations }
    }
}
#[derive(Debug, PartialEq, Eq)]
struct RecoveredTarget { stage: Stage, container: String, dxil: String }
fn parse_recovered(value: &str) -> Option<Vec<RecoveredTarget>> {
    let mut out = Vec::new();
    for item in value.split(',') {
        let mut fields = item.trim().split(':');
        let stage = match fields.next()? {
            "vs" => Stage::Vs, "ps" => Stage::Ps, "cs" => Stage::Cs, _ => return None,
        };
        let digest = |s: &str| (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| s.to_ascii_lowercase());
        let container = digest(fields.next()?)?;
        let dxil = digest(fields.next()?)?;
        if fields.next().is_some() || out.len() == TARGETS
            || out.iter().any(|t: &RecoveredTarget| t.stage == stage && t.container == container) {
            return None;
        }
        out.push(RecoveredTarget { stage, container, dxil });
    }
    (!out.is_empty()).then_some(out)
}

/// VICTORY_RECOVERED_STAGE_PROOF=vs:container_blake3:dxil_blake3[,ps:...].
/// Up to two full stage identities, 64 samples each, Direct queue only.
/// Requires VICTORY_WORKLOAD_PSO_IDENTITY=1. A valid packed mode takes
/// precedence; its IA bounds and receipt format are unchanged.
fn recovered_targets() -> Option<&'static [RecoveredTarget]> {
    static TARGET: OnceLock<Option<Vec<RecoveredTarget>>> = OnceLock::new();
    TARGET.get_or_init(|| {
        if wanted().is_some()
            || !std::env::var_os("VICTORY_WORKLOAD_PSO_IDENTITY").is_some_and(|v| v == "1") {
            return None;
        }
        let targets = parse_recovered(&std::env::var("VICTORY_RECOVERED_STAGE_PROOF").ok()?)?;
        let configured = targets.iter().map(|t| format!("{}:{}:{}", t.stage.key(), t.container, t.dxil))
            .collect::<Vec<_>>().join(",");
        tracing::info!(targets = %configured, "recovered proof configuration");
        Some(targets)
    }).as_deref()
}
fn recovered_index(targets: &[RecoveredTarget], stage: &str, container: &[u8], dxil: &[u8],
    observe: Option<(&'static str, bool)>) -> u8 {
    if dxil.is_empty() || !targets.iter().any(|t| t.stage.name() == stage) { return 0; }
    let container_hash = blake3::hash(container).to_hex();
    let mut mask = 0;
    for (index, t) in targets.iter().enumerate() {
        if t.stage.name() != stage || t.container != container_hash.as_str() { continue; }
        let effective = blake3::hash(dxil).to_hex();
        let matches = t.dxil == effective.as_str();
        if let Some((route, eligible)) = observe {
            // Separately budget matching/mismatched and eligible/ineligible
            // builds per target. No claim of demand or query reservation.
            static SAID: [[AtomicU64; 4]; TARGETS] = [const { [const { AtomicU64::new(0) }; 4] }; TARGETS];
            let category = usize::from(matches) * 2 + usize::from(eligible);
            if SAID[index][category].fetch_update(Ordering::Relaxed, Ordering::Relaxed,
                |n| (n < 8).then_some(n + 1)).is_ok() {
                tracing::info!(target: "victory_gpu::host::recovered_stage_provenance",
                    stage, container = %container_hash, expected_dxil = %t.dxil, effective_dxil = %effective,
                    route, eligible, matches, frame = crate::frame::current(), "recovered stage in successful PSO request");
            }
        }
        if matches {
            mask |= 1u8 << index;
        }
    }
    mask
}
/// Called on successful creation/load from the exact request's stage slices.
/// A request without canonical identity or a supported route can be logged
/// for selection, but never admits a receipt.
pub(crate) fn recovered_mask<'a>(stages: impl Iterator<Item = (&'static str, &'a [u8], &'a [u8])>,
    route: &'static str, eligible: bool) -> u8 {
    let Some(targets) = recovered_targets() else { return 0 };
    let mask = stages.fold(0, |mask, (stage, container, dxil)|
        mask | recovered_index(targets, stage, container, dxil, Some((route, eligible))));
    if !eligible { return 0; }
    if mask != 0 { let _ = backing(); }
    mask
}
fn recovered_ticket(ticket: u64) -> Option<&'static RecoveredTarget> {
    recovered_targets()?.get(slot(ticket) / LIMIT)
}
fn positive_invocations(n: u64) -> bool { n != 0 && n != u64::MAX }
/// Exact identity only: provenance probes must not allocate a query heap.
pub(crate) fn target_index(bytes: &[u8]) -> Option<usize> {
    let keys = wanted()?;
    let hash = blake3::hash(bytes).to_hex();
    keys.iter().position(|v| v == hash.as_str())
}
pub(crate) fn target_hash(index: usize) -> Option<&'static str> {
    wanted()?.get(index).map(String::as_str)
}
pub(crate) fn target(bytes: &[u8]) -> Option<usize> {
    let index = target_index(bytes)?;
    // Allocate on the pipeline worker, before a sampled draw can reach a
    // recording thread. Failure still permits command-only evidence.
    let _ = backing();
    Some(index)
}

struct Backing {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
}
// SAFETY: D3D12 interfaces are free-threaded. Each ticket owns a unique
// slot; its progress lock serializes readback against every replay reserve.
unsafe impl Send for Backing {}
// SAFETY: backing is immutable; disjoint slots have independent ownership.
unsafe impl Sync for Backing {}

fn backing() -> Option<&'static Backing> {
    static BACKING: OnceLock<Option<Backing>> = OnceLock::new();
    BACKING.get_or_init(|| {
        let device = &host()?.device;
        let mut heap = None;
        let mut back = None;
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (SLOTS * BYTES) as u64, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
        };
        // SAFETY: valid standard direct-queue query heap and readback buffer.
        let result = unsafe {
            device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS, Count: SLOTS as u32, NodeMask: 0,
            }, &mut heap).and_then(|()| device.CreateCommittedResource(&props,
                D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back))
        };
        if let Err(error) = result {
            tracing::warn!(%error, "packed invocation query unavailable");
            return None;
        }
        Some(Backing { heap: heap?, back: back? })
    }).as_ref()
}

static NEXT: [AtomicU64; TARGETS] = [const { AtomicU64::new(0) }; TARGETS];
fn allocate(next: &AtomicU64, target: usize) -> Option<u64> {
    let n = next.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
        |n| (n < LIMIT as u64).then_some(n + 1)).ok()?;
    Some((target * LIMIT) as u64 + n + 1)
}
fn slot(ticket: u64) -> usize { (ticket - 1) as usize }

#[derive(Clone, Copy, PartialEq, Eq)]
struct Execution { domain: usize, fence: u64, native: usize }

#[derive(Default)]
struct Progress {
    first: Option<Execution>,
    reserved: bool,
    ambiguous: bool,
    executed: bool,
    normal_signal: bool,
    settled: bool,
    query_recorded: bool,
    indirect_workload: Option<workload_receipt::IndirectIdentity>,
}
impl Progress {
    const fn new() -> Self { Self { first: None, reserved: false, ambiguous: false,
        executed: false, normal_signal: false, settled: false, query_recorded: false, indirect_workload: None } }
    fn reserve(&mut self, e: Option<Execution>) {
        // Even an unsupported path may overwrite this query. A second
        // physical execution before readback cannot certify the first.
        self.ambiguous |= self.reserved || e.is_none();
        self.reserved = true;
        if self.first.is_none() { self.first = e; }
    }
    fn execute(&mut self, e: Execution) -> bool {
        if self.first != Some(e) || self.executed { return false; }
        self.executed = true;
        true
    }
    fn signal(&mut self, e: Execution) -> bool {
        if !self.executed || self.normal_signal || self.first != Some(e) { return false; }
        self.normal_signal = true;
        true
    }
    fn matches(&self, domain: usize, fence: u64) -> bool {
        self.first.is_some_and(|e| e.domain == domain && e.fence == fence)
    }
    fn can_settle(&self, domain: usize, fence: u64, complete: u64) -> bool {
        self.executed && self.normal_signal && !self.settled && self.matches(domain, fence)
            && completed(fence, complete)
    }
    fn can_read(&self) -> bool { self.query_recorded && !self.ambiguous }
}
static PROGRESS: [Mutex<Progress>; SLOTS] = [const { Mutex::new(Progress::new()) }; SLOTS];
fn progress(ticket: u64) -> std::sync::MutexGuard<'static, Progress> {
    PROGRESS[slot(ticket)].lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy)]
pub(super) struct Receipt { ticket: u64, recording: usize, native: usize }

fn matched(native: usize, lists: &[Option<ID3D12CommandList>]) -> bool {
    lists.iter().flatten().any(|l| l.as_raw() as usize == native)
}
fn completed(fence: u64, value: u64) -> bool {
    fence != 0 && value != u64::MAX && value >= fence
}

/// Consumed by the matching physical draw; never exposed to an unrelated call.
pub(crate) struct Sample { ticket: u64, hash: &'static str, query: Option<&'static Backing>, owner: usize }

impl Sample {
    pub(crate) fn ticket(&self) -> u64 { self.ticket }
    pub(crate) fn link_indirect_workload(&self, p: &crate::pipeline::host::HostPipeline,
        link: Option<workload_receipt::IndirectIdentity>) {
        let Some(link) = link else { return };
        if self.query.is_none() || self.owner != std::ptr::from_ref(p) as usize
            || !p.workload_identity.as_ref().is_some_and(|i| i.pso == link.owner) { return; }
        let mut state = progress(self.ticket);
        if state.indirect_workload.is_some() { state.ambiguous = true; return; }
        state.indirect_workload = Some(link);
    }
}

/// Only a positive statistic for one selected physical command, not the
/// ExecuteIndirect record count, dispatch dimensions, resource contents or
/// the number of nonzero records. Existing query and retirement path only.
fn note_workload_indirect(p: &Progress, ticket: u64, fence: u64, stage: &'static str, invocations: u64) {
    let Some(link) = p.indirect_workload else { return };
    if !p.can_read() || !p.settled || !positive_invocations(invocations)
        || async_compute::tracking() { return; }
    tracing::info!(target: "victory_gpu::host::workload_indirect_proof",
        ticket, recording_id = link.recording, command_ordinal = link.ordinal,
        effective_pso = %blake3::Hash::from_bytes(link.owner).to_hex(),
        command_kind = link.kind, fence, stage, invocations,
        "workload indirect positive invocation");
}

impl HostList {
    pub(crate) fn begin_packed_draw(&self, p: &crate::pipeline::host::HostPipeline) -> Option<Sample> {
        let target = p.packed_proof?;
        let hash = wanted()?.get(target)?.as_str();
        self.begin_selected(p, target, hash)
    }

    /// Called around one actual command, after the caller prepared this
    /// leased owner. A shared COM PSO has the reconciled full description;
    /// a stale/different physical binding cannot acquire a sample.
    pub(crate) fn begin_recovered(&self, p: &crate::pipeline::host::HostPipeline, bound: usize) -> Option<Sample> {
        if p.recovered_proof == 0 || p.packed_vertex || p.mesh
            || p.pso.as_raw() as usize != bound || p.workload_identity.is_none() {
            return None;
        }
        let targets = recovered_targets()?;
        for (index, target) in targets.iter().enumerate() {
            if p.recovered_proof & (1u8 << index) != 0
                && let Some(sample) = self.begin_selected(p, index, &target.container) {
                return Some(sample);
            }
        }
        None
    }

    fn begin_selected(&self, p: &crate::pipeline::host::HostPipeline, target: usize, hash: &'static str) -> Option<Sample> {
        if self.engine != two_queues::Engine::Direct
            || self.packed_draw_ticket[target].load(Ordering::Relaxed) != 0 { return None; }
        let ticket = allocate(&NEXT[target], target)?;
        self.packed_draw_ticket[target].compare_exchange(0, ticket, Ordering::Release, Ordering::Relaxed).ok()?;
        let query = backing();
        if let Some(b) = query {
            // SAFETY: open Direct list, never-recycled exclusive slot. End
            // follows the one physical command, before any other draw.
            unsafe { self.list.BeginQuery(&b.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, slot(ticket) as u32) };
        }
        Some(Sample { ticket, hash, query, owner: std::ptr::from_ref(p) as usize })
    }

    fn end_packed_draw(&self, sample: Sample) -> (u64, &'static str, bool) {
        let Sample { ticket, hash, query, .. } = sample;
        if let Some(b) = query {
            let slot = slot(ticket);
            // SAFETY: the preceding Begin belongs to this recording and
            // physical command; resolve writes only its aligned private slot.
            unsafe {
                self.list.EndQuery(&b.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, slot as u32);
                self.list.ResolveQueryData(&b.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, slot as u32,
                    1, &b.back, (slot * BYTES) as u64);
            }
            progress(ticket).query_recorded = true;
        }
        (ticket, hash, query.is_some())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn packed_draw_recorded(&self, p: &crate::pipeline::host::HostPipeline, sample: Sample,
        kind: &'static str, count: u32, instances: u32, first: u32, base: i32, first_instance: u32) {
        let (ticket, hash, query) = self.end_packed_draw(sample);
        tracing::info!(ticket, recording = self.list.raw() as usize, owner = std::ptr::from_ref(p) as usize,
            pso = p.pso.as_raw() as usize, vs = %hash, pipeline = %p.name, rect_stage = p.rects, query,
            kind, count, instances, first, base, first_instance, "packed draw recorded");
    }

    pub(crate) fn packed_indirect_recorded(&self, p: &crate::pipeline::host::HostPipeline, sample: Sample,
        (command_kind, max, stride, step): (u32, u32, u32, u32),
        (arguments, buffer, at): (u64, usize, u64), counter: Option<u64>, clamped: bool) {
        let (ticket, hash, query) = self.end_packed_draw(sample);
        let kind = if command_kind == 0 { "indirect" } else { "indirect-indexed" };
        tracing::info!(ticket, recording = self.list.raw() as usize, owner = std::ptr::from_ref(p) as usize,
            pso = p.pso.as_raw() as usize, vs = %hash, pipeline = %p.name, rect_stage = p.rects, query,
            kind, max, stride, step, arguments, buffer, at, ?counter, clamped, "packed draw recorded");
    }

    /// args are physical command fields, never a read of GPU indirect records:
    /// direct: count, instances, first, first_instance; indexed: count,
    /// instances, first, base (u32 bits), first_instance; dispatch: x,y,z;
    /// indirect: max,stride,step,counted,clamped. Unused fields are zero.
    pub(crate) fn recovered_recorded(&self, p: &crate::pipeline::host::HostPipeline, sample: Sample,
        kind: &'static str, args: [u64; 6]) {
        let same_owner = sample.owner == std::ptr::from_ref(p) as usize;
        let (ticket, _, query) = self.end_packed_draw(sample);
        let Some(target) = recovered_ticket(ticket) else { return };
        let Some(identity) = p.workload_identity.as_ref().filter(|_| same_owner) else {
            progress(ticket).ambiguous = true;
            return;
        };
        tracing::info!(ticket, recording = self.list.raw() as usize, owner = std::ptr::from_ref(p) as usize,
            pso = p.pso.as_raw() as usize, stage = target.stage.name(), container = %target.container,
            dxil = %target.dxil, effective_pso = %blake3::Hash::from_bytes(identity.pso).to_hex(),
            root = %blake3::Hash::from_bytes(identity.root).to_hex(), frame = crate::frame::current(),
            rect_stage = p.rects, query, kind, ?args, "recovered command recorded");
    }

    pub(super) fn packed_draw_receipts(&self, actual: &ID3D12CommandList, out: &mut Vec<Receipt>) {
        for entry in &self.packed_draw_ticket {
            let ticket = entry.load(Ordering::Acquire);
            if ticket != 0 { out.push(Receipt { ticket, recording: self.list.raw() as usize, native: actual.as_raw() as usize }); }
        }
    }

    pub(super) fn packed_draw_landed(&self, fence: u64, host: &ID3D12Fence, device: &ID3D12Device) {
        for entry in &self.packed_draw_ticket {
            let ticket = entry.load(Ordering::Acquire);
            if ticket != 0 { settle(ticket, self.list.raw() as usize, host, fence, device, &mut progress(ticket)); }
        }
    }
}

// Must be called BEFORE each actual native submission, not after. The
// progress lock is also held while reading this slot on the CPU: no later
// submission can begin writing it during the read. Duplicate receipts are
// conservatively ambiguous, rather than assumed to be one execution.
pub(super) fn reserve(receipts: &[Receipt], lists: &[Option<ID3D12CommandList>], host: &ID3D12Fence, fence: u64) {
    for r in receipts {
        let matches = lists.iter().flatten().filter(|l| l.as_raw() as usize == r.native).count();
        if matches != 0 {
            let mut p = progress(r.ticket);
            let e = Execution { domain: host.as_raw() as usize, fence, native: r.native };
            p.reserve(Some(e));
            if matches > 1 { p.reserve(Some(e)); }
        }
    }
}

pub(super) fn unsupported(receipts: &[Receipt]) {
    for r in receipts { progress(r.ticket).reserve(None); }
}

pub(super) fn executed(receipts: &[Receipt], lists: &[Option<ID3D12CommandList>], host: &ID3D12Fence, fence: u64) {
    for r in receipts {
        if matched(r.native, lists) && progress(r.ticket).execute(Execution { domain: host.as_raw() as usize, fence, native: r.native }) {
            if recovered_ticket(r.ticket).is_some() {
                tracing::info!(ticket = r.ticket, recording = r.recording, native = r.native, fence, domain = host.as_raw() as usize, "recovered command executed");
            } else {
                tracing::info!(ticket = r.ticket, recording = r.recording, native = r.native, fence, "packed draw executed");
            }
        }
    }
}

pub(super) fn signalled(receipts: &[Receipt], host: &ID3D12Fence, fence: u64, device: &ID3D12Device) {
    for r in receipts {
        let mut p = progress(r.ticket);
        if p.signal(Execution { domain: host.as_raw() as usize, fence, native: r.native }) {
            if recovered_ticket(r.ticket).is_some() {
                tracing::info!(ticket = r.ticket, recording = r.recording, native = r.native, fence, domain = host.as_raw() as usize, "recovered command normal signal");
            } else {
                tracing::info!(ticket = r.ticket, recording = r.recording, native = r.native, fence, "packed draw normal signal");
            }
            // A fast GPU may have already retired on the relay before this
            // CPU thread publishes the successful Signal call. Either side
            // can complete the join, but only after normal signal success.
            settle(r.ticket, r.recording, host, fence, device, &mut p);
        }
    }
}

pub(super) fn settled_group(receipts: &[Receipt], lists: &[Option<ID3D12CommandList>], host: &ID3D12Fence, fence: u64, device: &ID3D12Device) {
    for r in receipts {
        if matched(r.native, lists) { settle(r.ticket, r.recording, host, fence, device, &mut progress(r.ticket)); }
    }
}

fn settle(ticket: u64, recording: usize, host: &ID3D12Fence, fence: u64, device: &ID3D12Device, p: &mut Progress) {
    if p.settled || !p.normal_signal || !p.matches(host.as_raw() as usize, fence) { return; }
    // SAFETY: live host fence and device. A removed device is not completion.
    let complete = unsafe { host.GetCompletedValue() };
    // SAFETY: live device; plain device-removed status query.
    if !p.can_settle(host.as_raw() as usize, fence, complete) || unsafe { device.GetDeviceRemovedReason() }.is_err() { return; }
    p.settled = true;
    let recovered = recovered_ticket(ticket);
    if recovered.is_some() {
        tracing::info!(ticket, recording, fence, domain = host.as_raw() as usize, complete, "recovered command settled");
    } else {
        tracing::info!(ticket, recording, fence, complete, "packed draw settled");
    }
    if !p.can_read() {
        if recovered.is_some() {
            tracing::info!(ticket, recording, fence, domain = host.as_raw() as usize, query_recorded = p.query_recorded, replay_ambiguous = p.ambiguous,
                "recovered invocation unavailable");
        } else {
            tracing::info!(ticket, recording, fence, query_recorded = p.query_recorded, replay_ambiguous = p.ambiguous,
                "packed invocation unavailable");
        }
        return;
    }
    let Some(value) = read_query(ticket) else {
        if recovered.is_some() {
            tracing::warn!(ticket, recording, fence, domain = host.as_raw() as usize, "recovered invocation readback unavailable");
        } else {
            tracing::warn!(ticket, recording, fence, "packed invocation readback unavailable");
        }
        return;
    };
    // SAFETY: reject a removal that raced the Map before publishing results.
    if unsafe { device.GetDeviceRemovedReason() }.is_err() { return; }
    if let Some(target) = recovered {
        let invocations = target.stage.invocations(&value);
        note_workload_indirect(p, ticket, fence, target.stage.key(), invocations);
        tracing::info!(ticket, recording, fence, domain = host.as_raw() as usize, stage = target.stage.name(), container = %target.container,
            dxil = %target.dxil, positive = positive_invocations(invocations), invocations,
            vs_invocations = value.VSInvocations, ps_invocations = value.PSInvocations,
            cs_invocations = value.CSInvocations, ia_vertices = value.IAVertices,
            ia_primitives = value.IAPrimitives, gs_invocations = value.GSInvocations,
            gs_primitives = value.GSPrimitives, "recovered invocation result");
        return;
    }
    let positive = value.VSInvocations > 0 && value.VSInvocations != u64::MAX;
    note_workload_indirect(p, ticket, fence, "vs", value.VSInvocations);
    tracing::info!(ticket, recording, fence, positive, vs_invocations = value.VSInvocations,
        ia_vertices = value.IAVertices, ia_primitives = value.IAPrimitives,
        gs_invocations = value.GSInvocations, gs_primitives = value.GSPrimitives,
        ps_invocations = value.PSInvocations, "packed invocation result");
}

fn read_query(ticket: u64) -> Option<D3D12_QUERY_DATA_PIPELINE_STATISTICS> {
    let b = backing()?;
    let begin = slot(ticket) * BYTES;
    let range = D3D12_RANGE { Begin: begin, End: begin + BYTES };
    let mut data = std::ptr::null_mut();
    // SAFETY: caller owns the ticket lock, has observed the successful
    // normal signal and completed first fence, and excludes every later
    // reservation that could overwrite this slot. Other slots are disjoint.
    unsafe { b.back.Map(0, Some(&range), Some(&mut data)) }.ok()?;
    // SAFETY: Map's pointer spans the resource. Only the one retired record
    // is read; Unmap declares no CPU writes, including the null-pointer case.
    unsafe {
        let value = (!data.is_null()).then(|| std::ptr::read_unaligned(data.cast::<u8>().add(begin).cast()));
        b.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        value
    }
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod tests {
    use super::*;

    /// Isolated real D3D12 query exercise: one physical direct call and one
    /// physical counted indirect call from different PSOs on the same list.
    /// Synthetic VS identities only; title translation is tested elsewhere.
    #[test]
    #[ignore = "fresh process, two distinct synthetic VICTORY_PACKED_DRAW_PROOF hashes, VICTORY_D3D12_DEBUG=1, VICTORY_RESIDENT_ASYNC=0"]
    fn packed_two_target_query_hardware() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::s;
        assert_eq!(wanted().expect("two configured synthetic hashes").len(), 2);
        assert!(!crate::asked_for!("VICTORY_RESIDENT_ASYNC"));
        let host = host().expect("a real D3D12 device");
        let make_pipeline = |index| {
            let text = format!(r#"
                [RootSignature("RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT)")]
                float4 main(uint id : SV_VertexID) : SV_Position {{
                    return float4(id == 1 ? 1.0 : -1.0, id == 2 ? 1.0 : -1.0, {index}.0 * 0.25, 1.0);
                }}"#);
            let code = crate::host::compile(&text, s!("main"), s!("vs_5_1")).unwrap();
            // SAFETY: the embedded signature and shader remain live through creation.
            let (root, pso) = unsafe {
                let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
                let pso = host.device.CreateGraphicsPipelineState(&D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    VS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    SampleMask: u32::MAX,
                    RasterizerState: D3D12_RASTERIZER_DESC {
                        FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE,
                        DepthClipEnable: true.into(), ..Default::default()
                    },
                    DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                        DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO, DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                        ..Default::default()
                    },
                    PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
                }).unwrap();
                (root, pso)
            };
            crate::pipeline::host::HostPipeline {
                compute: false,
                mesh_compute: None, writes_buffers: false, stores_textures: false, mesh: false, root, pso, loaded: false, _pso_lease: None, workload_identity: None,
                stages: Vec::new(), slots: 0, inputs: Vec::new(), rects: false, over: false,
                packed_vertex: false, packed_proof: Some(index), recovered_proof: 0, rect_inputs: Default::default(), recorded: Default::default(),
                name: format!("synthetic query VS {index}").into(), state: String::new(),
                bake_shader: Default::default(), stamp: None,
            }
        };
        let p0 = make_pipeline(0);
        let p1 = make_pipeline(1);
        let list = host.new_list().unwrap();
        // One upload buffer: a single indirect draw record at 4 and its count at 20.
        let words = [0u32, 3, 2, 0, 0, 1];
        let mut args: Option<ID3D12Resource> = None;
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 24, Height: 1,
            DepthOrArraySize: 1, MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
        };
        let arg = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, ..Default::default() };
        let mut signature: Option<ID3D12CommandSignature> = None;
        // SAFETY: bounded test uploads and one-argument command signature, all
        // owners retained through the completed test fence below.
        let (args, signature) = unsafe {
            host.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut args).unwrap();
            let args = args.unwrap();
            let mut data = std::ptr::null_mut();
            args.Map(0, None, Some(&mut data)).unwrap();
            assert!(!data.is_null());
            std::ptr::copy_nonoverlapping(words.as_ptr(), data.cast(), words.len());
            args.Unmap(0, None);
            host.device.CreateCommandSignature(&D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: 16, NumArgumentDescs: 1, pArgumentDescs: &arg, NodeMask: 0,
            }, None::<&ID3D12RootSignature>, &mut signature).unwrap();
            (args, signature.unwrap())
        };
        // SAFETY: these are open-list native state calls, with live PSOs.
        unsafe {
            list.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.list.RSSetViewports(&[D3D12_VIEWPORT { Width: 1.0, Height: 1.0, MaxDepth: 1.0, ..Default::default() }]);
            list.list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: 1, bottom: 1 }]);
            list.list.SetGraphicsRootSignature(&p0.root);
            list.list.SetPipelineState(&p0.pso);
        }
        let s0 = list.begin_packed_draw(&p0).expect("target 0 reservation");
        assert!(s0.query.is_some());
        let ticket0 = s0.ticket;
        // SAFETY: the resource-free synthetic VS is bound on an open list.
        unsafe { list.list.DrawInstanced(3, 1, 0, 0) };
        list.packed_draw_recorded(&p0, s0, "direct", 3, 1, 0, 0, 0);
        assert!(list.begin_packed_draw(&p0).is_none(), "one sample per target per list");
        // SAFETY: the second distinct PSO is bound before its own query.
        unsafe {
            list.list.SetGraphicsRootSignature(&p1.root);
            list.list.SetPipelineState(&p1.pso);
        }
        let s1 = list.begin_packed_draw(&p1).expect("target 1 has its own list slot");
        assert!(s1.query.is_some());
        let ticket1 = s1.ticket;
        // SAFETY: exact 16-byte record and four-byte count are in the upload resource.
        unsafe { list.list.ExecuteIndirect(&signature, 1, &args, 4, Some(&args), 20) };
        list.packed_indirect_recorded(&p1, s1, (0, 1, 16, 16), (4, args.as_raw() as usize, 4), Some(20), false);
        list.close();
        let native = list.list.cast::<ID3D12CommandList>().unwrap();
        let mut receipts = Vec::new();
        list.packed_draw_receipts(&native, &mut receipts);
        assert_eq!(receipts.len(), 2);
        let lists = [Some(native)];
        // SAFETY: isolated test submission, no gameplay resources or extra
        // production waits. All objects remain alive until this test fence.
        let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        reserve(&receipts, &lists, &fence, 1);
        unsafe { host.queue().ExecuteCommandLists(&lists) };
        executed(&receipts, &lists, &fence, 1);
        unsafe {
            host.queue().Signal(&fence, 1).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            let done = WaitForSingleObject(event, 10_000);
            CloseHandle(event).unwrap();
            assert_eq!(done, WAIT_OBJECT_0);
        }
        // Simulate the relay winning the race against publication of Signal.
        settled_group(&receipts, &lists, &fence, 1, &host.device);
        assert!(!progress(ticket0).settled && !progress(ticket1).settled);
        signalled(&receipts, &fence, 1, &host.device);
        for (ticket, vertices) in [(ticket0, 3), (ticket1, 6)] {
            let p = progress(ticket);
            assert!(p.settled && p.can_read());
            let v = read_query(ticket).expect("retired exclusive query");
            assert_eq!(v.IAVertices, vertices, "query must cover its own command only");
            assert!(v.VSInvocations > 0 && v.VSInvocations != u64::MAX);
            eprintln!("packed query ticket {ticket}: IA {}, VS {}", v.IAVertices, v.VSInvocations);
        }
        assert_eq!(host.log_messages(), None, "packed query debug layer");
    }

    #[test]
    fn recovered_stage_requires_full_container_and_effective_dxil() {
        let container = b"synthetic container";
        let dxil = b"synthetic translated stage";
        let a = blake3::hash(container).to_hex();
        let b = blake3::hash(dxil).to_hex();
        let targets = parse_recovered(&format!("vs:{a}:{b},ps:{a}:{b}")).unwrap();
        assert_eq!(recovered_index(&targets, "vertex", container, dxil, None), 1);
        assert_eq!(recovered_index(&targets, "pixel", container, dxil, None), 2);
        assert_eq!(recovered_index(&targets, "compute", container, dxil, None), 0);
        assert_eq!(recovered_index(&targets, "vertex", b"other", dxil, None), 0);
        assert_eq!(recovered_index(&targets, "vertex", container, b"replacement", None), 0);
        assert_eq!(recovered_index(&targets, "vertex", container, b"", None), 0);
        assert!(parse_recovered(&format!("vs:{a}:{b},vs:{a}:{a}")).is_none());
        assert!(parse_recovered(&format!("vs:{a}")).is_none());
        assert!(parse_recovered(&format!("gs:{a}:{b}")).is_none());
        assert!(parse_recovered(&format!("vs:{a}:{b},ps:{a}:{b},cs:{a}:{b}")).is_none());
    }
    #[test]
    fn recovered_invocation_is_for_the_selected_stage_only() {
        let mut v = D3D12_QUERY_DATA_PIPELINE_STATISTICS { VSInvocations: 3, PSInvocations: 0,
            CSInvocations: 0, ..Default::default() };
        assert!(positive_invocations(Stage::Vs.invocations(&v)));
        assert!(!positive_invocations(Stage::Ps.invocations(&v)));
        assert!(!positive_invocations(Stage::Cs.invocations(&v)));
        v.PSInvocations = 17;
        v.CSInvocations = u64::MAX;
        assert!(positive_invocations(Stage::Ps.invocations(&v)));
        assert!(!positive_invocations(Stage::Cs.invocations(&v)));
        v.CSInvocations = 64;
        assert!(positive_invocations(Stage::Cs.invocations(&v)));
    }
    #[test]
    fn packed_fence_is_not_completion_on_removal_or_pending() {
        assert!(!completed(3, u64::MAX));
        assert!(!completed(3, 2));
        assert!(!completed(0, 0));
        assert!(completed(3, 3));
        assert!(completed(3, 4));
    }
    #[test]
    fn packed_target_budgets_are_independent() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        assert_eq!(parse_targets(&format!("{a},{b}")).unwrap(), [a.clone(), b.to_lowercase()]);
        assert!(parse_targets(&format!("{a},{a}")).is_none());
        assert!(parse_targets(&format!("{a},x")).is_none());
        assert!(parse_targets(&format!("{a},{b},{a}")).is_none());
        let next = [AtomicU64::new(0), AtomicU64::new(0)];
        for ticket in 1..=LIMIT as u64 { assert_eq!(allocate(&next[0], 0), Some(ticket)); }
        assert_eq!(allocate(&next[0], 0), None);
        assert_eq!(allocate(&next[1], 1), Some(LIMIT as u64 + 1));
    }
    #[test]
    fn packed_receipt_needs_normal_signal_and_unambiguous_query() {
        let e = Execution { domain: 10, fence: 3, native: 5 };
        let mut p = Progress::new();
        p.query_recorded = true;
        assert!(!p.execute(e));
        assert!(!p.signal(e));
        p.reserve(Some(e));
        assert!(p.execute(e));
        assert!(!p.can_settle(10, 3, 5)); // rescue/later fence alone
        assert!(!p.signal(Execution { domain: 11, ..e }));
        assert!(!p.signal(Execution { fence: 4, ..e }));
        assert!(!p.signal(Execution { native: 6, ..e }));
        assert!(p.signal(e));
        assert!(!p.can_settle(10, 3, 2));
        assert!(!p.can_settle(10, 3, u64::MAX));
        assert!(p.can_settle(10, 3, 3));
        assert!(p.can_read());
        p.reserve(Some(Execution { fence: 4, ..e }));
        assert!(!p.can_read()); // same closed list may overwrite its query
        assert!(p.can_settle(10, 3, 4)); // command evidence is separate
        p.settled = true;
        assert!(!p.can_settle(10, 3, 4));
        let mut async_first = Progress::new();
        async_first.query_recorded = true;
        async_first.reserve(None);
        async_first.reserve(Some(e));
        assert!(async_first.execute(e));
        assert!(async_first.signal(e));
        assert!(!async_first.can_read());
    }
}
