//! Exact process-local PSO identity. The disk library name is a lookup hint,
//! not equality: it is truncated and describes some state as text.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use windows::Win32::Graphics::Direct3D12::{ID3D12PipelineState, ID3D12RootSignature};
use windows::core::{Interface, Result};

use super::GraphicsState;
use super::super::library::Pso;

// Bound the extra immutable byte copies, including when the driver refuses
// a PSO. Each distinct state/shader part is charged once, not once per PSO.
const MAX_BYTES: usize = 32 << 20;
const MAX_KEY: usize = 512 << 10;
const MAX_GROUPS: usize = 8192;
const MAX_PARTS: usize = 16384;
const MAX_CENSUS_OWNERS: usize = 65536;
const MAX_COLLISIONS: usize = 4;
static BYTES: AtomicUsize = AtomicUsize::new(0);
static EXCLUDED: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
static ADMITTED: AtomicU64 = AtomicU64::new(0);
static EQUAL: AtomicU64 = AtomicU64::new(0);

/// VICTORY_PSO_IMMUTABLE_PARTS=1 (off): the process-local exact interner
/// can share the already owned immutable DXIL allocation and its digest.
/// Persistent driver-library names and full collision checks are unchanged.
/// Fixed for the process because the in-memory key encoding is different.
fn immutable_parts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_PSO_IMMUTABLE_PARTS").is_some_and(|v| v == "1");
        crate::flight::read("VICTORY_PSO_IMMUTABLE_PARTS", if on { "on" } else { "off" });
        on
    })
}

// Memo hits and DXIL hash extents avoided, new shared part owners and
// their omitted private payload allocation extents, and the extra
// component-hash extents omitted under the interner lock. All cumulative.
static IMMUTABLE_COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
// Logical retained payload still charged against BYTES. The shader's
// own KEPT counter can drop at a sweep even while this owner stays alive.
static SHARED_LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

/// `VICTORY_PSO_CENSUS=1` writes snapshots to stderr, independent of the
/// tracing filter. A path instead of `1` additionally appends to that file.
fn census() -> Option<&'static std::ffi::OsStr> {
    static SET: OnceLock<Option<std::ffi::OsString>> = OnceLock::new();
    SET.get_or_init(|| std::env::var_os("VICTORY_PSO_CENSUS").filter(|v| !v.is_empty() && v != "0")).as_deref()
}

/// `VICTORY_PSO_INTERN=1` shares exactly equal live PSOs; off by default.
fn intern() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // Preserve the recorder's original object creation/name stream.
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() { return false; }
    *ON.get_or_init(|| std::env::var_os("VICTORY_PSO_INTERN").is_some_and(|v| v == "1"))
}

pub(super) fn enabled() -> bool {
    (intern() || census().is_some()) && super::super::library::intern_allowed()
}

/// All fields of the owned graphics state, with no pointer/padding bytes or
/// float formatting. Equal source state is sufficient (not necessary) for
/// equal effective D3D12 state; host_blend/topology/depth conversion is fixed.
pub(super) fn graphics_state(g: &GraphicsState, depth_bounds: bool) -> Option<Vec<u8>> {
    if g.inputs.len() != g.names.len() {
        return None;
    }
    let mut bytes = Vec::new();
    macro_rules! words {
        ($($v:expr),+ $(,)?) => { $(bytes.extend_from_slice(&($v as u32).to_le_bytes());)+ };
    }
    let b = &g.blend;
    words!(b.AlphaToCoverageEnable.0, b.IndependentBlendEnable.0);
    for t in &b.RenderTarget {
        words!(t.BlendEnable.0, t.LogicOpEnable.0, t.SrcBlend.0, t.DestBlend.0,
            t.BlendOp.0, t.SrcBlendAlpha.0, t.DestBlendAlpha.0, t.BlendOpAlpha.0,
            t.LogicOp.0, t.RenderTargetWriteMask);
    }
    let r = &g.rasterizer;
    words!(g.sample_mask, r.FillMode.0, r.CullMode.0, r.FrontCounterClockwise.0,
        r.DepthBias, r.DepthBiasClamp.to_bits(), r.SlopeScaledDepthBias.to_bits(),
        r.DepthClipEnable.0, r.MultisampleEnable.0, r.AntialiasedLineEnable.0,
        r.ForcedSampleCount, r.ConservativeRaster.0);
    let d = &g.depth;
    words!(d.DepthEnable.0, d.DepthWriteMask.0, d.DepthFunc.0, d.StencilEnable.0,
        d.StencilReadMask, d.StencilWriteMask, depth_bounds, g.depth_bounds);
    for f in [&d.FrontFace, &d.BackFace] {
        words!(f.StencilFailOp.0, f.StencilDepthFailOp.0, f.StencilPassOp.0, f.StencilFunc.0);
    }
    words!(g.strip_cut.0, g.topology.0, g.targets.NumRenderTargets, g.depth_format.0,
        g.samples.Count, g.samples.Quality, g.inputs.len());
    for f in g.targets.RTFormats { words!(f.0); }
    for (e, name) in g.inputs.iter().zip(&g.names) {
        // The driver reads the pointed-to name; only admit the owned layout.
        if e.SemanticName.0 != name.as_ptr().cast() || name.as_bytes().len() > MAX_KEY {
            return None;
        }
        words!(name.as_bytes().len(), e.SemanticIndex, e.Format.0, e.InputSlot,
            e.AlignedByteOffset, e.InputSlotClass.0, e.InstanceDataStepRate);
        bytes.extend_from_slice(name.as_bytes());
        if bytes.len() > MAX_KEY { return None; }
    }
    Some(bytes)
}

// Root identity is deliberately stronger than equal serialized root blobs:
// a shared PSO is bound with the very root object used to make it. Each group
// holds that root until its last lease, so pointer reuse cannot fake equality.
type Digest = [u8; 32];

/// Only constructors in this module associate a full slice with its owner.
/// Borrowed/generated code never acquires a fabricated allocation identity.
#[derive(Clone, Copy)]
pub(super) struct CodePart<'a> {
    bytes: &'a [u8],
    owner: Option<&'a Arc<Vec<u8>>>,
}

impl<'a> CodePart<'a> {
    pub(super) fn borrowed(bytes: &'a [u8]) -> Self {
        Self { bytes, owner: None }
    }

    pub(super) fn from_owner(owner: Option<&'a Arc<Vec<u8>>>) -> Self {
        match owner {
            Some(owner) => Self { bytes: owner.as_slice(), owner: Some(owner) },
            None => Self::borrowed(&[]),
        }
    }

    pub(super) fn bytes(self) -> &'a [u8] { self.bytes }
}

fn key(root: usize, kind: u8, state: &[u8], codes: &[CodePart<'_>]) -> Digest {
    let mut h = blake3::Hasher::new();
    h.update(&(root as u64).to_le_bytes());
    h.update(&[kind]);
    h.update(&(codes.len() as u64).to_le_bytes());
    for part in std::iter::once(state).chain(codes.iter().map(|part| part.bytes)) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    *h.finalize().as_bytes()
}

const MEMO_SLOTS: usize = 64;
type DigestMemo = [Option<(Weak<Vec<u8>>, Digest)>; MEMO_SLOTS];

/// A weak Arc keeps the allocation identity from being recycled, not the
/// DXIL payload. Mutable access through Arc::make_mut would dissociate this
/// weak generation; a later owner cannot inherit its digest by address.
fn memo_digest(memo: &mut DigestMemo, owner: &Arc<Vec<u8>>) -> (Digest, bool) {
    let ptr = Arc::as_ptr(owner) as usize;
    let slot = &mut memo[((ptr >> 4) ^ (ptr >> 12) ^ (ptr >> 20)) & (MEMO_SLOTS - 1)];
    if let Some((old, digest)) = slot
        && old.as_ptr() == Arc::as_ptr(owner)
    {
        return (*digest, true);
    }
    let digest = *blake3::hash(owner).as_bytes();
    *slot = Some((Arc::downgrade(owner), digest));
    (digest, false)
}

fn component_digest(code: CodePart<'_>) -> Digest {
    let Some(owner) = code.owner else { return *blake3::hash(code.bytes).as_bytes() };
    thread_local! {
        static MEMO: std::cell::RefCell<Option<Box<DigestMemo>>> = const { std::cell::RefCell::new(None) };
    }
    let (digest, hit) = MEMO.with_borrow_mut(|memo| {
        memo_digest(memo.get_or_insert_with(|| Box::new([const { None }; MEMO_SLOTS])), owner)
    });
    if hit {
        IMMUTABLE_COUNTS[0].fetch_add(1, Relaxed);
        IMMUTABLE_COUNTS[1].fetch_add(code.bytes.len() as u64, Relaxed);
    }
    digest
}

/// Hash each component once, before taking the process-wide interner lock.
/// Its ordered length and digest locate a bucket, not an equality proof.
/// At most three code stages, as in the existing admission path.
struct ComponentKey {
    group: Digest,
    parts: [Digest; 4],
}

fn component_key(root: usize, kind: u8, state: &[u8], codes: &[CodePart<'_>]) -> Option<ComponentKey> {
    if codes.len() > 3 { return None; }
    let mut h = blake3::Hasher::new();
    h.update(b"victory exact PSO component key v1");
    h.update(&(root as u64).to_le_bytes());
    h.update(&[kind]);
    h.update(&(codes.len() as u64).to_le_bytes());
    let mut parts = [[0; 32]; 4];
    for (i, code) in std::iter::once(CodePart::borrowed(state)).chain(codes.iter().copied()).enumerate() {
        let digest = component_digest(code);
        parts[i] = digest;
        h.update(&(code.bytes.len() as u64).to_le_bytes());
        h.update(&digest);
    }
    Some(ComponentKey { group: *h.finalize().as_bytes(), parts })
}

enum PartBytes {
    Owned(Box<[u8]>),
    Shared(Arc<Vec<u8>>),
}

struct Part(PartBytes);

impl Part {
    fn bytes(&self) -> &[u8] {
        match &self.0 {
            PartBytes::Owned(bytes) => bytes,
            PartBytes::Shared(bytes) => bytes.as_slice(),
        }
    }

    fn matches(&self, code: CodePart<'_>) -> bool {
        if let (PartBytes::Shared(old), Some(owner)) = (&self.0, code.owner)
            && Arc::ptr_eq(old, owner)
        {
            return true;
        }
        self.bytes() == code.bytes
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        BYTES.fetch_sub(self.bytes().len(), Relaxed);
        if matches!(&self.0, PartBytes::Shared(_)) {
            SHARED_LIVE_BYTES.fetch_sub(self.bytes().len(), Relaxed);
        }
    }
}

#[derive(Default)]
struct Live {
    shared: Weak<Pso>,
    owners: HashMap<usize, usize>,
}

struct Group {
    kind: u8,
    root: ID3D12RootSignature,
    // State followed by the ordered shader stages, including absent stages.
    parts: Box<[Arc<Part>]>,
    live: Mutex<Live>,
    make: Mutex<()>,
}

impl Group {
    fn matches(&self, root: &ID3D12RootSignature, kind: u8, state: &[u8], codes: &[CodePart<'_>]) -> bool {
        self.root.as_raw() == root.as_raw() && self.kind == kind && self.parts.len() == 1 + codes.len()
            && self.parts.iter().zip(std::iter::once(CodePart::borrowed(state)).chain(codes.iter().copied())).all(|(p, b)| p.matches(b))
    }
}

type WeakTable<T> = HashMap<Digest, Vec<Weak<T>>>;

#[derive(Default)]
struct Cache {
    groups: WeakTable<Group>,
    parts: WeakTable<Part>,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn prune<T>(map: &mut WeakTable<T>) {
    map.retain(|_, bucket| {
        bucket.retain(|w| w.strong_count() != 0);
        !bucket.is_empty()
    });
}

fn part(map: &mut WeakTable<Part>, code: CodePart<'_>, component: Option<Digest>) -> Option<Arc<Part>> {
    let bytes = code.bytes;
    if component.is_some() {
        IMMUTABLE_COUNTS[4].fetch_add(bytes.len() as u64, Relaxed);
    }
    let digest = component.unwrap_or_else(|| *blake3::hash(bytes).as_bytes());
    if let Some(bucket) = map.get_mut(&digest) {
        bucket.retain(|w| w.strong_count() != 0);
        for old in bucket.iter().filter_map(Weak::upgrade) {
            if old.matches(code) { return Some(old); }
        }
        if bucket.len() >= MAX_COLLISIONS { return None; }
    }
    if map.len() >= MAX_PARTS { prune(map); }
    if map.len() >= MAX_PARTS || bytes.len() > MAX_BYTES.saturating_sub(BYTES.load(Relaxed)) { return None; }
    // Charge the same bounded payload as before. A Vec with spare capacity
    // uses the exact-size old copy rather than pinning a larger allocation.
    let part = if component.is_some() && let Some(owner) = code.owner
        && owner.capacity() == owner.len() && !owner.is_empty()
    {
        IMMUTABLE_COUNTS[2].fetch_add(1, Relaxed);
        IMMUTABLE_COUNTS[3].fetch_add(bytes.len() as u64, Relaxed);
        SHARED_LIVE_BYTES.fetch_add(bytes.len(), Relaxed);
        Arc::new(Part(PartBytes::Shared(owner.clone())))
    } else {
        Arc::new(Part(PartBytes::Owned(bytes.into())))
    };
    BYTES.fetch_add(bytes.len(), Relaxed);
    map.entry(digest).or_default().push(Arc::downgrade(&part));
    Some(part)
}

fn group(root: &ID3D12RootSignature, kind: u8, state: &[u8], codes: &[CodePart<'_>], digest: Digest, components: Option<&ComponentKey>) -> Option<Arc<Group>> {
    let mut all = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bucket) = all.groups.get_mut(&digest) {
        bucket.retain(|w| w.strong_count() != 0);
        for old in bucket.iter().filter_map(Weak::upgrade) {
            if old.matches(root, kind, state, codes) { return Some(old); }
        }
        if bucket.len() >= MAX_COLLISIONS { return None; }
    }
    if all.groups.len() >= MAX_GROUPS { prune(&mut all.groups); }
    if all.groups.len() >= MAX_GROUPS || codes.len() > 3 { return None; }
    let mut parts = Vec::with_capacity(1 + codes.len());
    for (i, code) in std::iter::once(CodePart::borrowed(state)).chain(codes.iter().copied()).enumerate() {
        if code.bytes.len() > MAX_KEY { return None; }
        parts.push(part(&mut all.parts, code, components.map(|c| c.parts[i]))?);
    }
    let group = Arc::new(Group { kind, root: root.clone(), parts: parts.into_boxed_slice(), live: Mutex::default(), make: Mutex::default() });
    all.groups.entry(digest).or_default().push(Arc::downgrade(&group));
    Some(group)
}

struct ExactLease {
    group: Arc<Group>,
    pso: Arc<Pso>,
}

impl Drop for ExactLease {
    fn drop(&mut self) {
        let mut live = self.group.live.lock().unwrap_or_else(|e| e.into_inner());
        let ptr = self.pso.pso.as_raw() as usize;
        if let Some(n) = live.owners.get_mut(&ptr) {
            *n -= 1;
            if *n == 0 { live.owners.remove(&ptr); }
        }
    }
}

// Independent digest census: candidates only, never consulted for reuse.
// It needs no bytecode copies, and remains useful even at the exact byte cap.
#[derive(Default)]
struct Candidates {
    live: HashMap<Digest, HashMap<usize, usize>>,
    owners: usize,
    admitted: u64,
    excluded: u64,
}

fn candidates() -> &'static Mutex<Candidates> {
    static LIVE: OnceLock<Mutex<Candidates>> = OnceLock::new();
    LIVE.get_or_init(Default::default)
}

struct CandidateLease {
    digest: Digest,
    // Keep both identities live until their counters have been removed.
    _root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

impl CandidateLease {
    fn new(digest: Option<Digest>, root: &ID3D12RootSignature, pso: &ID3D12PipelineState) -> Option<Self> {
        census()?;
        let mut all = candidates().lock().unwrap_or_else(|e| e.into_inner());
        let Some(digest) = digest.filter(|_| all.owners < MAX_CENSUS_OWNERS) else {
            all.excluded += 1;
            return None;
        };
        *all.live.entry(digest).or_default().entry(pso.as_raw() as usize).or_default() += 1;
        all.owners += 1;
        all.admitted += 1;
        Some(Self { digest, _root: root.clone(), pso: pso.clone() })
    }
}

impl Drop for CandidateLease {
    fn drop(&mut self) {
        let mut all = candidates().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(group) = all.live.get_mut(&self.digest) {
            let ptr = self.pso.as_raw() as usize;
            if let Some(n) = group.get_mut(&ptr) {
                *n -= 1;
                if *n == 0 { group.remove(&ptr); }
            }
            if group.is_empty() { all.live.remove(&self.digest); }
        }
        all.owners -= 1;
    }
}

/// The host pipeline owns these leases, never the weak lookup tables. A
/// recorded list independently retains its COM objects through completion.
pub(crate) struct Lease {
    _exact: Option<ExactLease>,
    _candidate: Option<CandidateLease>,
    reused: bool,
}

pub(super) fn should_name(lease: &Option<Lease>) -> bool {
    !lease.as_ref().is_some_and(|l| l.reused)
}

type Made = (Pso, Option<Lease>);

pub(super) fn obtain(
    root: &ID3D12RootSignature, kind: u8, state: Option<&[u8]>, codes: &[CodePart<'_>],
    identity: Option<super::WorkloadIdentity>,
    make: impl FnOnce() -> Result<Pso>,
) -> Result<Made> {
    // Only actual successful create/load results acquire this identity.
    // Intern hits retain the original object's identity below.
    let make = || make().map(|mut pso| {
        pso.workload_identity = identity.map(Arc::new);
        pso
    });
    if !enabled() { return make().map(|pso| (pso, None)); }
    let components = if immutable_parts() {
        state.and_then(|s| component_key(root.as_raw() as usize, kind, s, codes))
    } else { None };
    let digest = state.map(|s| components.as_ref().map_or_else(|| key(root.as_raw() as usize, kind, s, codes), |c| c.group));
    let group = if intern() {
        let group = state.zip(digest).and_then(|(s, d)| group(root, kind, s, codes, d, components.as_ref()));
        if group.is_none() { EXCLUDED.fetch_add(1, Relaxed); }
        group
    } else {
        None
    };
    let (mut pso, exact, reused) = if let Some(group) = group {
        // Only equal descriptions share a creation lock. No driver call
        // under the global cache or census lock.
        let making = group.make.lock().unwrap_or_else(|e| e.into_inner());
        let shared = group.live.lock().unwrap_or_else(|e| e.into_inner()).shared.upgrade();
        let reused = shared.is_some();
        let pso = if let Some(pso) = shared {
            HITS.fetch_add(1, Relaxed);
            pso
        } else { Arc::new(make()?) };
        {
            let mut live = group.live.lock().unwrap_or_else(|e| e.into_inner());
            if !live.owners.is_empty() { EQUAL.fetch_add(1, Relaxed); }
            *live.owners.entry(pso.pso.as_raw() as usize).or_default() += 1;
            live.shared = Arc::downgrade(&pso);
        }
        ADMITTED.fetch_add(1, Relaxed);
        drop(making);
        (Pso { pso: pso.pso.clone(), loaded: pso.loaded, workload_identity: pso.workload_identity.clone() }, Some(ExactLease { group, pso }), reused)
    } else { (make()?, None, false) };
    // The old intern key is not this canonical descriptor. If the original
    // successful object and the present request disagree, fail closed for
    // this owner's diagnostic only; leave existing cache policy untouched.
    pso.workload_identity = super::workload_identity::reconcile(pso.workload_identity, identity);
    let candidate = CandidateLease::new(digest, root, &pso.pso);
    let lease = (exact.is_some() || candidate.is_some()).then_some(Lease { _exact: exact, _candidate: candidate, reused });
    Ok((pso, lease))
}

pub(crate) fn report() {
    if immutable_parts() {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let last = LAST.load(Relaxed);
        if now.saturating_sub(last) >= 10_000 && LAST.compare_exchange(last, now, Relaxed, Relaxed).is_ok() {
            let [digest_hits, dxil_hash_bytes, shared_parts, shared_payload_bytes, lock_rehash_bytes] =
                IMMUTABLE_COUNTS.each_ref().map(|n| n.load(Relaxed));
            tracing::info!(digest_hits, dxil_hash_bytes, shared_parts, shared_payload_bytes, lock_rehash_bytes,
                shared_live_bytes = SHARED_LIVE_BYTES.load(Relaxed),
                "PSO immutable parts (cumulative omitted repeated hash extents and private payload copies, not resident bytes)");
        }
    }
    let Some(path) = census() else { return };
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Relaxed);
    if now.saturating_sub(last) < 10_000 || LAST.compare_exchange(last, now, Relaxed, Relaxed).is_err() { return; }
    let (groups, part_buckets) = {
        let mut all = cache().lock().unwrap_or_else(|e| e.into_inner());
        let mut live = Vec::new();
        prune(&mut all.parts);
        all.groups.retain(|_, bucket| {
            bucket.retain(|weak| {
                if let Some(group) = weak.upgrade() { live.push(group); true } else { false }
            });
            !bucket.is_empty()
        });
        (live, all.parts.len())
    };
    let (mut owners, mut unique, mut objects) = (0usize, 0usize, 0usize);
    let mut logical_key_bytes = 0usize;
    for group in &groups {
        let live = group.live.lock().unwrap_or_else(|e| e.into_inner());
        if live.owners.is_empty() { continue; }
        unique += 1;
        owners += live.owners.values().sum::<usize>();
        objects += live.owners.len();
        logical_key_bytes += group.parts.iter().map(|p| p.bytes().len()).sum::<usize>();
    }
    let (candidate_owners, candidate_groups, candidate_objects, candidate_admitted, candidate_excluded) = {
        let all = candidates().lock().unwrap_or_else(|e| e.into_inner());
        (all.owners, all.live.len(), all.live.values().map(HashMap::len).sum::<usize>(), all.admitted, all.excluded)
    };
    // Object counts are distinct COM pointers per description group, not a
    // process-wide count of the driver's allocations. The snapshot is not
    // atomic across groups, and digest candidates do not establish equality.
    let line = format!("PSO census pid={} ms={now} intern={} live_owners={owners} exact_groups={unique} live_objects={objects} duplicate_objects={} admitted={} equal_live_requests={} reuse_hits={} excluded_attempts={} key_bytes={} exact_logical_key_bytes={logical_key_bytes} exact_part_buckets={part_buckets} candidate_live_owners={candidate_owners} candidate_digest_groups={candidate_groups} candidate_live_objects={candidate_objects} candidate_duplicate_objects={} candidate_admitted={candidate_admitted} candidate_excluded={candidate_excluded}",
        std::process::id(), intern(), objects.saturating_sub(unique), ADMITTED.load(Relaxed), EQUAL.load(Relaxed), HITS.load(Relaxed), EXCLUDED.load(Relaxed), BYTES.load(Relaxed), candidate_objects.saturating_sub(candidate_groups));
    let _ = writeln!(std::io::stderr().lock(), "{line}");
    if path != "1" && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_distinguish_stage_boundaries_kind_root_and_float_bits() {
        let a_codes = [CodePart::borrowed(b"ab"), CodePart::borrowed(b"c")];
        let b_codes = [CodePart::borrowed(b"a"), CodePart::borrowed(b"bc")];
        let x_codes = [CodePart::borrowed(b"x")];
        assert_ne!(key(1, 0, b"", &a_codes), key(1, 0, b"", &b_codes));
        assert_ne!(key(1, 0, b"", &x_codes), key(2, 0, b"", &x_codes));
        assert_ne!(key(1, 0, b"", &x_codes), key(1, 1, b"", &x_codes));
        let component = |root, kind, state: &[u8], codes: &[CodePart<'_>]| component_key(root, kind, state, codes).unwrap().group;
        assert_ne!(component(1, 0, b"", &a_codes), component(1, 0, b"", &b_codes));
        assert_ne!(component(1, 0, b"", &x_codes), component(2, 0, b"", &x_codes));
        assert_ne!(component(1, 0, b"", &x_codes), component(1, 1, b"", &x_codes));
        assert_ne!(component(1, 0, b"a", &x_codes), component(1, 0, b"b", &x_codes));
        let a = GraphicsState::default();
        let mut b = GraphicsState::default();
        assert_eq!(graphics_state(&a, false), graphics_state(&b, false));
        b.rasterizer.DepthBiasClamp = -0.0;
        assert_ne!(graphics_state(&a, false), graphics_state(&b, false));
        assert_ne!(graphics_state(&a, false), graphics_state(&a, true));
        b.rasterizer.DepthBiasClamp = f32::from_bits(0x7fc00001);
        let first = graphics_state(&b, false);
        b.rasterizer.DepthBiasClamp = f32::from_bits(0x7fc00002);
        assert_ne!(first, graphics_state(&b, false));
    }

    #[test]
    fn immutable_parts_share_only_full_equal_bytes() {
        let mut parts = WeakTable::new();
        let a = part(&mut parts, CodePart::borrowed(b"abc"), None).unwrap();
        let b = part(&mut parts, CodePart::borrowed(b"abc"), None).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        // Simulate a digest collision: the bucket already contains different
        // bytes, which must never become the part returned for this key.
        let collision = *blake3::hash(b"def").as_bytes();
        parts.insert(collision, vec![Arc::downgrade(&a)]);
        let c = part(&mut parts, CodePart::borrowed(b"def"), None).unwrap();
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.bytes(), b"def");
        assert!(Arc::ptr_eq(&c, &part(&mut parts, CodePart::borrowed(b"def"), None).unwrap()));
        let weak = Arc::downgrade(&a);
        drop(a);
        drop(b);
        assert!(weak.upgrade().is_none());
        prune(&mut parts);
        assert_eq!(parts.len(), 1);
    }

    #[test]
    fn component_memo_only_reuses_the_exact_live_allocation() {
        let mut memo = [const { None }; MEMO_SLOTS];
        let mut owner = Arc::new(vec![1u8; 2048]);
        let (first, hit) = memo_digest(&mut memo, &owner);
        assert!(!hit);
        assert_eq!(memo_digest(&mut memo, &owner), (first, true));
        assert_eq!(first, *blake3::hash(&owner).as_bytes());
        let weak = Arc::downgrade(&owner);
        assert!(Arc::get_mut(&mut owner).is_none());
        // With the weak identity still present, make_mut must dissociate it.
        Arc::make_mut(&mut owner)[0] = 2;
        assert!(weak.upgrade().is_none());
        let (changed, hit) = memo_digest(&mut memo, &owner);
        assert!(!hit);
        assert_ne!(changed, first);
        assert_eq!(changed, *blake3::hash(&owner).as_bytes());
        let other = Arc::new(owner.as_ref().clone());
        assert_eq!(memo_digest(&mut memo, &other), (changed, false));
    }

    #[test]
    fn component_parts_pin_exact_payload_and_check_collisions() {
        let mut parts = WeakTable::new();
        let owner = Arc::new(vec![1u8; 1024].into_boxed_slice().into_vec());
        let code = CodePart::from_owner(Some(&owner));
        let digest = *blake3::hash(code.bytes()).as_bytes();
        let shared = part(&mut parts, code, Some(digest)).unwrap();
        assert!(matches!(&shared.0, PartBytes::Shared(held) if Arc::ptr_eq(held, &owner)));
        assert_eq!(Arc::strong_count(&owner), 2);
        assert!(Arc::ptr_eq(&shared, &part(&mut parts, code, Some(digest)).unwrap()));
        let distinct = Arc::new(vec![2u8; 1024]);
        let collision = part(&mut parts, CodePart::from_owner(Some(&distinct)), Some(digest)).unwrap();
        assert!(!Arc::ptr_eq(&shared, &collision));
        assert_eq!(collision.bytes(), distinct.as_slice());
        let mut spare = Vec::with_capacity(128);
        spare.extend_from_slice(b"spare");
        let spare = Arc::new(spare);
        let copy = part(&mut parts, CodePart::from_owner(Some(&spare)), Some(*blake3::hash(&spare).as_bytes())).unwrap();
        assert!(matches!(&copy.0, PartBytes::Owned(_)));
        drop(owner);
        assert_eq!(shared.bytes(), &[1u8; 1024]);
    }
}
