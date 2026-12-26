//! The table of structures the title made (`Structure`, `MAP`), pending copies, tickets and post-build
//! size receipts (`PostBuild`), the live tables and `structure()`, the lookup a shader walk uses.
//! Runs on the title's threads (builds and copies are noted there) and the list threads.
//! Must not hold `MAP` across card work.
//! Neighbours: `calls.rs` (the hooks that fill it), `blocks.rs`, `record.rs`, `rt_publication.rs`.

use super::*;

// ---- the map ----

/// The layer's record of a host structure, by its name in [`MAP`].
pub(super) struct Structure {
    /// Unique recording generation, including every update and replacement.
    pub(super) generation: u64,
    /// First generation of this continuous backing incarnation. A free
    /// followed by a build at the same VA receives a new identity.
    pub(super) incarnation: u64,
    /// The buffer it lies in: the [`Block`] of the title's structure memory its name lies in, or
    /// its [`Slab`]'s ([`lease`](Structure::lease)).
    pub(super) resource: ID3D12Resource,
    /// Its card address: its name for one the title allocates, its range's for a prebuilt one.
    pub(super) gpu: u64,
    /// The host's size of it.
    pub(super) size: u64,
    /// Its range of a [`Slab`]: a prebuilt structure's (made by a rehydrate). `None`: one the
    /// title allocates.
    pub(super) lease: Option<Arc<Lease>>,
    /// One the title allocates in a reserved [`Block`]: the span of its bytes ([`placed`]), held
    /// by the record, the top levels built over it ([`Holds`]) and every list and heap slot that
    /// names it. `None` in a slab or a block made whole.
    pub(super) span: Option<Arc<Span>>,
    pub(super) top: bool,
    /// Built with `ALLOW_UPDATE`.
    pub(super) updatable: bool,
    /// Exact host input layout, not a lossy signature. Compaction preserves
    /// it; updates may relocate input addresses but must match the layout.
    pub(super) layout: Option<Arc<UpdateLayout>>,
    /// A top level: the bottom levels alive when it was built (what its instances may name).
    pub(super) holds: Option<Arc<Holds>>,
    /// Physical TLAS dependency owner, shared across actual VA reuse.
    pub(super) top_backing: Option<Arc<TopBacking>>,
    /// A bottom level's copy of its positions, a top level's instance
    /// array (none for a bottom level whose copy was refused, or with no triangles).
    pub(super) range: Option<Arc<Range>>,
    /// Logical geometry payload of this generation, not the reusable
    /// Range's allocation capacity or its original triangle count.
    /// Absent for TLAS arrays and BLAS without a position copy.
    pub(super) geometry_payload: Option<GeometryPayload>,
    /// A top level: the copies of the bottom levels alive when it was built.
    pub(super) ranges: Option<Arc<Vec<Arc<Range>>>>,
    /// Built with `ALLOW_COMPACTION` (a compacted structure is not compacted again).
    pub(super) compactable: bool,
    /// Where the card writes the compacted size of the full build it stands on (a [`PostBuild`]
    /// and its qword), kept through its updates: the size the title is given (only a full build
    /// asks). Kept for diagnostics and the original build's size publication.
    pub(super) compacted: Option<PostSlot>,
    /// An updated structure: where the card writes its newest update's compacted size.
    pub(super) updated: Option<PostSlot>,
    /// An update can lack a post-build buffer entirely; that must not turn its old
    /// build's compacted size into a size for this generation.
    pub(super) last_update: bool,
    /// The generation whose build or update wrote the qword [`Structure::compacted_size`] reads:
    /// this one's, or the build's that updates without the query kept (`plain_update`).
    pub(super) sized: u64,
    /// A bottom level: what says on the card that its bytes are a structure ([`super::marks`]).
    pub(super) mark: Option<Arc<super::marks::Mark>>,
    /// A prebuilt one that took another's place: that one, for the top levels the card builds
    /// before it comes to this one's build.
    pub(super) before: Option<Before>,
}

/// The structure that stood at a prebuilt one's address before it, with what keeps its bytes.
#[derive(Clone)]
pub(super) struct Before {
    lease: Arc<Lease>,
    range: Option<Arc<Range>>,
    mark: Arc<super::marks::Mark>,
    /// The frame it was replaced in.
    frame: u64,
}

impl Structure {
    /// What a structure recorded under `later` ([`behind_takes`]) has of it, as [`put`] gives one that
    /// takes another's place.
    pub(super) fn stand_behind(&mut self, later: &Structure) {
        self.top_backing.clone_from(&later.top_backing);
        self.incarnation = later.incarnation;
    }
}

impl Before {
    /// Frames a replaced one is offered for: more than stand between a list's translation and its
    /// run. Past it the new one is built, or the mark refuses it.
    const FRAMES: u64 = 8;

    /// `s` as what a new build in other memory replaces; `None` for one without a mark or range of a slab.
    pub(super) fn of(s: &Structure) -> Option<Self> {
        Some(Self {
            lease: s.lease.clone()?,
            range: s.range.clone(),
            mark: s.mark.clone()?,
            frame: crate::frame::current(),
        })
    }

    /// Its half of a row of [`Live::marks`]: dword, stamp, card address, the pool offset of its copy.
    fn row(&self) -> [u32; 5] {
        let gpu = self.lease.gpu;
        [self.mark.slot, self.mark.stamp, gpu as u32, (gpu >> 32) as u32, self.range.as_ref().map_or(NONE, |r| r.at as u32)]
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TriangleLayout {
    flags: i32,
    vertex_format: i32,
    vertices: u32,
    stride: u64,
    index_format: i32,
    indices: u32,
    transform: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct UpdateLayout {
    top: bool,
    flags: u32,
    count: u32,
    triangles: Vec<TriangleLayout>,
}

impl UpdateLayout {
    pub(super) fn capture(top: bool, flags: u32, count: u32, geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> Option<Self> {
        let mut triangles = Vec::new();
        if !top {
            for d in geometries {
                if d.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                    return None;
                }
                // SAFETY: only the triangle union member is selected.
                let t = unsafe { d.Anonymous.Triangles };
                triangles.push(TriangleLayout {
                    flags: d.Flags.0,
                    vertex_format: t.VertexFormat.0,
                    vertices: t.VertexCount,
                    stride: t.VertexBuffer.StrideInBytes,
                    index_format: t.IndexFormat.0,
                    indices: t.IndexCount,
                    transform: t.Transform3x4 != 0,
                });
            }
        }
        Some(Self { top, flags: flags & !0x20, count, triangles })
    }

    pub(super) fn compatible(old: Option<&Self>, new: Option<&Self>) -> bool {
        // Necessary host layout compatibility, not a proof of unchanged
        // index contents, valid source GPU execution, or guest ownership.
        matches!((old, new), (Some(a), Some(b)) if a.flags & 1 != 0 && a == b)
    }
}

impl Structure {
    /// A position range may be overwritten in place only for the same
    /// BLAS backing. A previous TLAS array has a different owner/format,
    /// even when the guest allocation and native VA are reused.
    pub(super) fn reusable_geometry(&self, resource: &ID3D12Resource, gpu: u64, need: u64) -> Option<Arc<Range>> {
        let r = self.range.as_ref()?;
        geometry_reusable(self.top, r.array, self.gpu == gpu && self.resource.as_raw() == resource.as_raw(), r.len, need)
            .then(|| r.clone())
    }

    /// The immutable qword snapshot of the exact completed producer.
    fn qword(slot: &PostSlot) -> Option<u64> {
        slot.landed().map(|r| r.bytes)
    }

    /// Only the post-build slot of this recording generation. D3D12 does not
    /// guarantee that updating preserves the compacted size. This proves the
    /// private GPU producer completed, not that the title received/used its
    /// size through the separate shadow/guest-memory landing path.
    pub(super) fn compacted_size(&self) -> Option<u64> {
        let slot = newest_post(self.last_update, self.compacted.as_ref(), self.updated.as_ref())?;
        slot.landed()?.for_generation(self.sized)
    }

    pub(super) fn copy_source(&self) -> CopySource {
        CopySource {
            generation: self.generation,
            gpu: self.gpu,
            size: self.size,
            top: self.top,
            updatable: self.updatable,
            compactable: self.compactable,
        }
    }

    /// Its newest update's compacted size, written, is not its full build's.
    pub(super) fn resized(&self) -> bool {
        let written = |slot: &Option<PostSlot>| slot.as_ref().and_then(Self::qword).filter(|&n| n != 0);
        matches!((written(&self.updated), written(&self.compacted)), (Some(update), Some(build)) if update != build)
    }
}

/// `VICTORY_RT_UPDATE_PLAIN` (on; 0 asks as before): an update on an NVIDIA card is built without
/// `ALLOW_COMPACTION` and without the query of its compacted size, with which the driver can hang or
/// fault (VODKA `resolved_build_flags`, "Xid 109"). An update keeps the topology, so the size is the
/// build's (no update was seen to leave another, `C_UPDATE_RESIZED` 0 over every run counted), and
/// the title asks for it at full builds alone.
pub(super) fn plain_update(flags: u32) -> bool {
    flags & PERFORM_UPDATE != 0 && victory_shader::emit::host_nvidia() && crate::toggled!("VICTORY_RT_UPDATE_PLAIN")
}

pub(super) fn newest_post<T>(last_update: bool, build: Option<T>, update: Option<T>) -> Option<T> {
    if last_update { update } else { build }
}

/// The identity and extent of the source at the title's call. An address, even
/// with the same extent and flags, is not the identity of a replacement build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CopySource {
    pub(super) generation: u64,
    pub(super) gpu: u64,
    pub(super) size: u64,
    pub(super) top: bool,
    pub(super) updatable: bool,
    pub(super) compactable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CompactTicket {
    pub(super) source: CopySource,
    pub(super) bytes: u64,
}

impl CompactTicket {
    pub(super) fn capture(source: CopySource, pending: bool, size: impl FnOnce() -> Option<u64>) -> Result<Self, usize> {
        if !source.compactable {
            return Err(C_COMPACT_UNFLAGGED);
        }
        if pending || source.generation == 0 {
            return Err(C_COMPACT_UNREAD);
        }
        let bytes = size().filter(|&n| n != 0 && n <= source.size).ok_or(C_COMPACT_UNREAD)?;
        Ok(Self { source, bytes })
    }

    pub(super) fn matches(self, source: CopySource, pending: bool, size: impl FnOnce() -> Option<u64>) -> bool {
        self.source == source && Self::capture(source, pending, size) == Ok(self)
    }

    /// Whether what stands at a bottom level source when the copy's list is translated is still
    /// what the copy reads: the same bytes' address on the same terms, no larger than this
    /// ticket allowed for. Its generation may be another's (an update is in place), but then a
    /// range of a compacted size holds it only where `size`, the standing one's, is that size
    /// still (D3D12 does not say an update keeps it; a range of the source's size holds any).
    /// The caller has made sure the title did not give the source back since its call
    /// ([`Pending::released_since`]).
    pub(super) fn same_place(self, now: CopySource, size: impl FnOnce() -> Option<u64>) -> bool {
        !self.source.top
            && !now.top
            && now.compactable
            && now.updatable == self.source.updatable
            && now.gpu == self.source.gpu
            && now.size <= self.source.size
            && (now.generation == self.source.generation || self.bytes == self.source.size || size() == Some(self.bytes))
    }

    pub(super) fn disjoint(self, dest: u64) -> bool {
        let (Some(source_end), Some(dest_end)) = (self.source.gpu.checked_add(self.source.size), dest.checked_add(self.bytes)) else {
            return false;
        };
        source_end <= dest || dest_end <= self.source.gpu
    }
}

/// A layer buffer the host builds of one call write their compacted sizes into
/// (D3D12 post-build information), a qword a structure built with `ALLOW_COMPACTION`: mapped,
/// zero until the card has written it. Held by the structures whose sizes it has (read at a
/// compaction copy) and by the list that writes it.
pub(crate) struct PostBuild {
    pub(super) resource: ID3D12Resource,
    pub(super) data: *mut u8,
    pub(super) gpu: u64,
    pub(super) qwords: usize,
    pub(super) receipt: Mutex<PostReceipt>,
}

/// The exact structure recording and its qword in a specific private post-build buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PostIdentity {
    pub(super) source: u64,
    pub(super) generation: u64,
    pub(super) index: u32,
}

/// This handle drives the actual build descriptor and actual staging CopyBufferRegion.
/// It never recovers identity from a staging address or an equal size.
#[derive(Clone)]
pub(super) struct PostSlot {
    pub(super) identity: PostIdentity,
    post: Arc<PostBuild>,
}

/// The exact private GPU producer's immutable completed qword.
/// This is NOT proof of the final guest staging bytes: shadow landing can merge
/// writes and later flights. A getter must not treat it as a guest receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LandedPostSlot {
    identity: PostIdentity,
    bytes: u64,
}

impl LandedPostSlot {
    fn for_generation(self, generation: u64) -> Option<u64> {
        (generation != 0 && self.identity.generation == generation).then_some(self.bytes)
    }
}

impl PostSlot {
    pub(super) fn new(post: Arc<PostBuild>, source: u64, generation: u64, index: u32) -> Self {
        assert!(generation != 0 && (index as usize) < post.qwords);
        Self { identity: PostIdentity { source, generation, index }, post }
    }

    fn offset(&self) -> u64 {
        8 * u64::from(self.identity.index)
    }

    pub(super) fn info(&self) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
        // Bind exactly the slot named by the actual build command. The
        // existing private fence still decides whether execution occurred.
        let mut r = self.post.receipt.lock().unwrap_or_else(|e| e.into_inner());
        assert!(r.identities.insert(self.identity.index, self.identity).is_none());
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: self.post.gpu + self.offset(),
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
        }
    }

    fn landed(&self) -> Option<LandedPostSlot> {
        let mut r = self.post.receipt.lock().unwrap_or_else(|e| e.into_inner());
        if r.identities.get(&self.identity.index) != Some(&self.identity) {
            return None;
        }
        let bytes = self.post.completed_locked(&mut r, self.identity.index)?;
        Some(LandedPostSlot { identity: self.identity, bytes })
    }

    /// Preserve the original per-qword deferred refresh/write and ownership.
    fn prepare_staging(&self, l: &HostList, copy: &Arc<crate::shadow::Shadow>, dest: u64) {
        copy.refresh(l, dest, 8);
        copy.gpu_writes(l, dest, 8);
        l.hold(Box::new((self.clone(), copy.clone(), dest)));
    }

    /// The original live staging operation.
    pub(super) fn record_staging(&self, l: &HostList, copy: Arc<crate::shadow::Shadow>, dest: u64) {
        self.prepare_staging(l, &copy, dest);
        self.copy_staging(l, &copy, dest, 8);
        self.note_staged(&copy, dest);
    }

    fn copy_staging(&self, l: &HostList, copy: &Arc<crate::shadow::Shadow>, dest: u64, bytes: u64) {
        // SAFETY: same open list as the producer; both resources are held.
        // The buffer promotes to COPY_DEST. Restore COMMON before any later
        // title command or list may read it, including in the same execute.
        unsafe {
            l.list.CopyBufferRegion(&copy.buffer, copy.offset(dest), &self.post.resource, self.offset(), bytes);
            l.list.ResourceBarrier(&[transition(&copy.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        }
        l.note_card_copy(&copy.buffer);
    }

    fn note_staged(&self, copy: &Arc<crate::shadow::Shadow>, dest: u64) {
        if !stage_receipt_on() { return; }
        let Ok(mut r) = self.post.receipt.try_lock() else {
            STAGE_LOST.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if r.stages.len() >= MAX_STAGE_RECEIPTS || r.state != PostState::Recorded
            || r.identities.get(&self.identity.index) != Some(&self.identity) {
            STAGE_LOST.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // Private diagnostic: identity is an actual command's slot and
        // destination, not a lookup by the bytes it happens to contain.
        r.stages.push(StageRecord {
            identity: self.identity, destination: dest, shadow: Arc::as_ptr(copy) as usize,
            offset: copy.offset(dest),
        });
        STAGE_RECORDED.fetch_add(1, Ordering::Relaxed);
    }
}

const MAX_STAGE_RUN: usize = 64;
const MAX_STAGE_RECEIPTS: usize = 4096;
static STAGE_QWORDS: AtomicU64 = AtomicU64::new(0);
static STAGE_RUNS: AtomicU64 = AtomicU64::new(0);
static STAGE_MERGED: AtomicU64 = AtomicU64::new(0);
static STAGE_RECORDED: AtomicU64 = AtomicU64::new(0);
static STAGE_LANDED: AtomicU64 = AtomicU64::new(0);
static STAGE_LOST: AtomicU64 = AtomicU64::new(0);
static STAGE_SAMPLES: AtomicU64 = AtomicU64::new(0);

/// VICTORY_RT_POST_STAGE=1 counts contiguous same-allocation qword runs;
/// =2 also records each run as one copy. Off unless explicitly requested.
pub(super) fn stage_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_RT_POST_STAGE").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

/// VICTORY_RT_POST_STAGE_RECEIPT=1 records at most 4096 occurrences per
/// private post buffer, with 64 detail samples process-wide. No guest
/// publication or exclusive-writer claim follows from this observation.
fn stage_receipt_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RT_POST_STAGE_RECEIPT").is_some_and(|v| v == "1"))
}

pub(super) fn stage_status() -> String {
    if stage_mode() == 0 && !stage_receipt_on() { return String::new(); }
    format!("; post staging: mode={} qwords={} candidate runs={} copies avoided={} recorded={} landed={} lost={}",
        stage_mode(), STAGE_QWORDS.load(Ordering::Relaxed), STAGE_RUNS.load(Ordering::Relaxed),
        STAGE_MERGED.load(Ordering::Relaxed), STAGE_RECORDED.load(Ordering::Relaxed),
        STAGE_LANDED.load(Ordering::Relaxed), STAGE_LOST.load(Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StageRecord {
    identity: PostIdentity,
    destination: u64,
    shadow: usize,
    offset: u64,
}

impl StageRecord {
    fn qword(self, identities: &BTreeMap<u32, PostIdentity>, values: &[u64]) -> Option<u64> {
        (identities.get(&self.identity.index) == Some(&self.identity))
            .then(|| values.get(self.identity.index as usize).copied()).flatten()
    }
}

fn adjacent_stage(same_post: bool, same_shadow: bool, left: (u32, u64, u64), right: (u32, u64, u64)) -> bool {
    let (left_index, left_dest, left_offset) = left;
    let (right_index, right_dest, right_offset) = right;
    same_post && same_shadow && left_index.checked_add(1) == Some(right_index)
        && left_dest.checked_add(8) == Some(right_dest) && left_offset.checked_add(8) == Some(right_offset)
}

type StageCopy = (PostSlot, Arc<crate::shadow::Shadow>, u64);

/// Adjacent copies inside one give_sizes call. No title operation, consumer,
/// or different resource can enter a run. All bytes remain on the GPU; the
/// only work removed is duplicate copy launches and intermediate transitions
/// to COMMON on disjoint adjacent destination qwords.
#[derive(Default)]
pub(super) struct StageRun(Vec<StageCopy>);

impl StageRun {
    fn adjacent(a: &StageCopy, b: &StageCopy) -> bool {
        adjacent_stage(Arc::ptr_eq(&a.0.post, &b.0.post), Arc::ptr_eq(&a.1, &b.1),
            (a.0.identity.index, a.2, a.1.offset(a.2)), (b.0.identity.index, b.2, b.1.offset(b.2)))
    }

    pub(super) fn push(&mut self, l: &HostList, slot: &PostSlot, copy: Arc<crate::shadow::Shadow>, dest: u64, mode: u8) {
        let next = (slot.clone(), copy, dest);
        if self.0.len() >= MAX_STAGE_RUN || self.0.last().is_some_and(|a| !Self::adjacent(a, &next)) {
            self.flush(l, mode);
        }
        self.0.push(next);
    }

    pub(super) fn flush(&mut self, l: &HostList, mode: u8) {
        let Some((first, copy, dest)) = self.0.first() else { return; };
        STAGE_QWORDS.fetch_add(self.0.len() as u64, Ordering::Relaxed);
        STAGE_RUNS.fetch_add(1, Ordering::Relaxed);
        if mode == 2 && self.0.len() > 1 {
            for (slot, shadow, at) in &self.0 {
                slot.prepare_staging(l, shadow, *at);
            }
            first.copy_staging(l, copy, *dest, 8 * self.0.len() as u64);
            for (slot, shadow, at) in &self.0 {
                slot.note_staged(shadow, *at);
            }
            STAGE_MERGED.fetch_add(self.0.len() as u64 - 1, Ordering::Relaxed);
        } else {
            for (slot, shadow, at) in &self.0 {
                slot.record_staging(l, shadow.clone(), *at);
            }
        }
        self.0.clear();
    }
}

#[cfg(test)]
#[allow(clippy::undocumented_unsafe_blocks)]
mod typed_post_tests {
    use super::*;

    #[test]
    fn equal_qwords_are_not_a_replacement_generation_receipt() {
        let old = PostIdentity { source: 0x1000, generation: 7, index: 0 };
        let replacement = PostIdentity { generation: 8, ..old };
        let another_slot = PostIdentity { index: 1, ..old };
        let receipt = LandedPostSlot { identity: old, bytes: 256 };
        assert_eq!(receipt.for_generation(7), Some(256));
        assert_eq!(receipt.for_generation(8), None);
        assert_eq!(receipt.for_generation(0), None);
        assert_ne!(receipt, LandedPostSlot { identity: replacement, bytes: 256 });
        assert_ne!(receipt, LandedPostSlot { identity: another_slot, bytes: 256 });
    }

    #[test]
    fn stage_admission_requires_contiguous_source_destination_and_incarnations() {
        let yes = |post, shadow, si, di, d, off| adjacent_stage(post, shadow, (si, 100, 20), (di, d, off));
        assert!(yes(true, true, 1, 2, 108, 28));
        assert!(!yes(false, true, 1, 2, 108, 28));
        assert!(!yes(true, false, 1, 2, 108, 28));
        assert!(!yes(true, true, 1, 3, 108, 28));
        assert!(!yes(true, true, 1, 2, 100, 28));
        assert!(!yes(true, true, 1, 2, 108, 29));
        assert!(!yes(true, true, u32::MAX, 0, 108, 28));
    }

    #[test]
    fn stage_receipt_requires_the_exact_recorded_identity() {
        let identity = PostIdentity { source: 0x1000, generation: 7, index: 0 };
        let stage = StageRecord { identity, destination: 0x2000, shadow: 3, offset: 0 };
        let mut identities = BTreeMap::from([(0, identity)]);
        assert_eq!(stage.qword(&identities, &[256]), Some(256));
        identities.insert(0, PostIdentity { generation: 8, ..identity });
        assert_eq!(stage.qword(&identities, &[256]), None);
        identities.insert(0, identity);
        assert_eq!(stage.qword(&identities, &[]), None);
    }

    #[test]
    fn private_receipt_revoked_before_rescue_cannot_land() {
        let mut issued = PostState::Recorded;
        assert!(issued.reserve());
        assert!(issued.bind());
        assert!(issued.issue());
        // Even a private signal that had reached one cannot authorize a
        // result after the actual send-thread rescue has revoked it.
        issued.revoke();
        assert!(!issued.land(1));
        assert!(!issued.reserve());
        let mut normal = PostState::Recorded;
        assert!(normal.reserve());
        assert!(normal.bind());
        assert!(normal.issue());
        assert!(normal.land(1));
    }

    /// Explicit hardware test: actual producer copies and subsequent source
    /// reads, both within a list and after title-list rollover. This is not a
    /// title-specific semantic publication or BVH execution qualification.
    #[test]
    #[ignore = "requires a real D3D12 device and isolated debug-layer process"]
    fn staging_copy_is_readable_before_execute_group_decay() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let host = host().expect("a real D3D12 device");
        // Same isolated fixture allocation strategy as card_steps' hardware
        // test. Memory remains mapped through all host reads and landings.
        let title = unsafe { VirtualAlloc(std::ptr::null(), 64 << 10, MEM_RESERVE | MEM_COMMIT | 0x20_0000, PAGE_READWRITE) };
        assert!(!title.is_null());
        let at = title as u64;
        let owner = at as usize;
        crate::shadow::register(owner, at, 64 << 10);
        let staging = crate::shadow::find(at, 16).expect("a staging shadow");
        for (split, merged) in [(false, false), (false, true), (true, false), (true, true)] {
            let post = super::super::record::post_build(2).expect("a private post buffer");
            let values = [0x1234_5678_u64 + u64::from(split), 0x9876_5432_u64];
            unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), post.data.cast::<u64>(), 2) };
            let producer = host.new_list().unwrap();
            let consumer = host.new_list().unwrap();
            let back = host.read_back_buffer(16).unwrap();
            unsafe {
                producer.list.ResourceBarrier(&[transition(&post.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            // Both writes target the same shadow at distinct offsets.
            let first = PostSlot::new(post.clone(), 0x1000, 1, 0);
            let second = PostSlot::new(post.clone(), 0x2000, 2, 1);
            if merged {
                let mut run = StageRun::default();
                run.push(&producer, &first, staging.clone(), at, 2);
                run.push(&producer, &second, staging.clone(), at + 8, 2);
                run.flush(&producer, 2);
            } else {
                first.record_staging(&producer, staging.clone(), at);
                second.record_staging(&producer, staging.clone(), at + 8);
            }
            let copy = if split { &consumer } else { &producer };
            copy.keep(&back);
            copy.hold(Box::new(staging.clone()));
            unsafe {
                copy.list.CopyBufferRegion(&back, 0, &staging.buffer, staging.offset(at), 16);
            }
            producer.close();
            if split {
                consumer.close();
                host.execute(&[&producer, &consumer]);
            } else {
                host.execute(&[&producer]);
            }
            let mut data = std::ptr::null_mut();
            unsafe {
                back.Map(0, None, Some(&mut data)).unwrap();
                assert!(!data.is_null());
                assert_eq!(std::slice::from_raw_parts(data.cast::<u64>(), 2), values.as_slice());
                back.Unmap(0, None);
            }
        }
        crate::shadow::unregister(owner, at);
    }
}

/// A single recording may be admitted once, and only a private queue signal
/// following its actual execution can issue a receipt. A rescued/shared host
/// fence, an unsubmitted list, or a repeated recording never qualifies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum PostState {
    #[default]
    Recorded,
    Reserved,
    Bound,
    Issued,
    Complete,
    Revoked,
}

impl PostState {
    pub(super) fn reserve(&mut self) -> bool {
        let first = *self == Self::Recorded;
        *self = if first { Self::Reserved } else { Self::Revoked };
        first
    }

    pub(super) fn revoke(&mut self) {
        *self = Self::Revoked;
    }

    pub(super) fn bind(&mut self) -> bool {
        if *self != Self::Reserved {
            return false;
        }
        *self = Self::Bound;
        true
    }

    pub(super) fn issue(&mut self) -> bool {
        if *self != Self::Bound {
            return false;
        }
        *self = Self::Issued;
        true
    }

    /// The actual host-list landing callback must follow completion of the
    /// exact private fence, not just a shared high-water mark. A premature,
    /// duplicate, or device-removed landing permanently revokes the proof.
    pub(super) fn land(&mut self, value: u64) -> bool {
        let complete = *self == Self::Issued && value == 1;
        *self = if complete { Self::Complete } else { Self::Revoked };
        complete
    }
}

#[derive(Default)]
pub(super) struct PostReceipt {
    pub(super) state: PostState,
    pub(super) fence: Option<ID3D12Fence>,
    values: Vec<u64>,
    identities: BTreeMap<u32, PostIdentity>,
    stages: Vec<StageRecord>,
}

impl PostBuild {
    /// Called before a host recording may be sent, including repeated or
    /// unsupported submissions. Reserve alone says nothing about execution.
    pub(crate) fn reserve(&self) {
        let mut r = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        if !r.state.reserve() {
            // Keep a previously bound fence alive even on revocation: its
            // signal may already be in the queue.
            r.values.clear();
        }
    }

    /// A rescued submission cannot authorize a later private result even
    /// if its private fence happened to have been issued before the panic.
    pub(crate) fn revoke(&self) {
        let mut r = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        r.state.revoke();
        r.values.clear();
        // Keep its private fence and resources alive through the flight.
    }

    fn reserved(&self) -> bool {
        self.receipt.lock().unwrap_or_else(|e| e.into_inner()).state == PostState::Reserved
    }

    fn bind(&self, fence: &ID3D12Fence) -> bool {
        let mut r = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        if r.state.bind() {
            r.fence = Some(fence.clone());
            return true;
        }
        false
    }

    fn issued(&self, ok: bool) {
        let mut r = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        if ok {
            r.state.issue();
        } else {
            r.state = PostState::Revoked;
        }
    }

    /// Called once at the exact list's host landing, after ordinary copy-back.
    /// This is not a certificate of a particular guest address's final bytes.
    pub(crate) fn land(&self) {
        let mut r = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: this private fence is retained by the receipt and never
        // signalled by a CPU path, a rescue, or another submission.
        let value = r.fence.as_ref().map_or(0, |fence| unsafe { fence.GetCompletedValue() });
        if r.state.land(value) {
            // SAFETY: the exact producer of this fresh allocation has
            // completed. The mutex excludes a concurrent re-reservation;
            // the allocation and mapping are retained by self.
            r.values = (0..self.qwords)
                .map(|i| unsafe { std::ptr::read_volatile(self.data.cast::<u64>().add(i)) })
                .collect();
        } else {
            r.values.clear();
        }
        // The same private fence follows the producer AND its recorded
        // staging copies. This proves GPU execution of those occurrences,
        // not the final guest bytes or that another writer did not overwrite.
        for stage in std::mem::take(&mut r.stages) {
            if r.state == PostState::Complete && let Some(qword) = stage.qword(&r.identities, &r.values) {
                STAGE_LANDED.fetch_add(1, Ordering::Relaxed);
                if STAGE_SAMPLES.fetch_add(1, Ordering::Relaxed) < 64 {
                    tracing::info!(identity = ?stage.identity, destination = stage.destination,
                        shadow = stage.shadow, offset = stage.offset, qword,
                        "rt post staging receipt: exact private producer and copy completed; guest publication unproven");
                }
            } else {
                STAGE_LOST.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn completed_locked(&self, r: &mut PostReceipt, slot: u32) -> Option<u64> {
        if r.state != PostState::Complete {
            return None;
        }
        // No later polling can turn an unlanded producer into a receipt.
        // SAFETY: `r.fence` is a live private fence owned by this `PostBuild`.
        if unsafe { r.fence.as_ref()?.GetCompletedValue() } != 1 {
            r.state = PostState::Revoked;
            r.values.clear();
            return None;
        }
        r.values.get(slot as usize).copied()
    }

    /// The isolated hardware fixture writes raw post-build qwords without a
    /// title structure identity. This observes only its private allocation;
    /// production callers must use the typed PostSlot receipt instead.
    #[cfg(all(test, feature = "diagnostics"))]
    pub(super) fn completed_size(&self, slot: u32) -> Option<u64> {
        let mut r = self.receipt.lock().unwrap_or_else(|e| e.into_inner());
        self.completed_locked(&mut r, slot)
    }
}

/// Called ONLY after actual direct-queue ExecuteCommandLists, before the
/// ordinary host signal. A fresh private fence avoids accepting a later
/// shared host fence value or the send thread's panic-rescue signal. No wait
/// is added. Unsupported queue paths leave receipts unissued.
pub(crate) fn issue_post_builds(device: &ID3D12Device, queue: &ID3D12CommandQueue, posts: &[Arc<PostBuild>]) {
    if !posts.iter().any(|p| p.reserved()) {
        return;
    }
    // SAFETY: a fresh private fence, and the exact queue that just executed
    // all the corresponding lists. A failed signal publishes no receipt.
    let fence: ID3D12Fence = match unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) } {
        Ok(fence) => fence,
        Err(_) => return,
    };
    // Bind ownership before submitting the signal; a racing repeated
    // recording revokes the proof but cannot drop its in-flight fence.
    let bound: Vec<_> = posts.iter().filter(|p| p.bind(&fence)).collect();
    if bound.is_empty() {
        return;
    }
    // SAFETY: `queue` is the live direct queue and `fence` is the fresh fence created above.
    let ok = unsafe { queue.Signal(&fence, 1) }.is_ok();
    for post in bound {
        post.issued(ok);
    }
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping only read.
unsafe impl Send for PostBuild {}
// SAFETY: as above.
unsafe impl Sync for PostBuild {}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Structure {}

/// The host structures by name, in address order: a card address in a [`Block`] for one the
/// title allocates, a title address of streamed memory for a prebuilt one (the two never meet:
/// [`structure_buffer`]). A range of streamed memory taken back finds the prebuilt structures
/// named in it ([`released`]); a block released, the structures in it ([`freed`]).
static MAP: Mutex<Option<BTreeMap<u64, Structure>>> = Mutex::new(None);

pub(super) fn map() -> std::sync::MutexGuard<'static, Option<BTreeMap<u64, Structure>>> {
    bump_heap_structures_gen();
    MAP.lock().unwrap_or_else(|e| e.into_inner())
}

/// For the memory owners line: host structures alive and their bytes. The
/// map's lock is taken only if free, and nothing is changed by the look.
pub(crate) fn alive_now() -> Option<(usize, u64)> {
    let m = MAP.try_lock().ok()?;
    Some(m.as_ref().map_or((0, 0), |m| (m.len(), m.values().map(|s| s.size).sum())))
}

/// Changes of what a top level's instance pass reads of the bottom levels in [`MAP`] (their
/// name, card address, buffer and copy), counted under the map's lock: [`live`] makes its
/// table again only after one.
static BOTTOMS: AtomicU64 = AtomicU64::new(1);

/// What the instance pass reads of a bottom level, with the chunks of its span (what a top
/// level built over it holds of its memory); `None` for a top level.
#[allow(clippy::type_complexity)]
fn bottom(s: &Structure) -> Option<(u64, usize, usize, usize, Option<(u64, u32, u32)>)> {
    use windows::core::Interface;
    (!s.top).then(|| {
        (
            s.gpu,
            s.resource.as_raw() as usize,
            if super::instance_index::enabled() {
                s.lease.as_ref().map_or(0, |lease| Arc::as_ptr(lease) as usize)
            } else {
                0
            },
            s.range.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize),
            s.span.as_ref().map(|p| p.chunks()),
        )
    })
}

/// Whether a build or copy whose list is sent before the one that mapped `later` at the same title
/// address may still be recorded, where `later` stands: the same bytes on the same terms, so the two
/// follow each other there as on the console.
///
/// Why it must be: lists are translated on several threads beside each other. With the title a frame
/// ahead (a world's first frames, after seconds of programs being made), the later frame's list was
/// mapped first, and the earlier frame's build was dropped as out of date, though its list and the
/// rays of its frame went to the card first. They traced the top level of a frame long past, whose
/// bottom levels that very list had built again elsewhere: a read through a pointer of no meaning,
/// and the device lost (run ck-1-1219: all four losses whose lists were written down).
///
/// `VICTORY_RT_BUILD_BEHIND=0`: dropped, as before.
pub(super) fn behind_takes(later: &Structure, top: bool, resource: &ID3D12Resource, gpu: u64, lease: &Option<Arc<Lease>>) -> bool {
    crate::toggled!("VICTORY_RT_BUILD_BEHIND")
        && later.top == top
        && later.gpu == gpu
        && later.resource.as_raw() == resource.as_raw()
        && match (&later.lease, lease) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
}

/// Maps `s` at `at`.
pub(super) fn put(m: &mut BTreeMap<u64, Structure>, at: u64, mut s: Structure) {
    if s.top {
        s.top_backing = Some(TopBacking::for_resource(&s.resource, s.gpu));
    }
    if let Some(old) = m.get(&at).filter(|old| old.top) {
        let same = s.top && old.gpu == s.gpu && old.resource.as_raw() == s.resource.as_raw()
            && match (&old.lease, &s.lease) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            };
        if same {
            s.incarnation = old.incarnation;
        } else {
            forget_shown(at, old.incarnation);
        }
    }
    let new = bottom(&s);
    #[cfg(feature = "diagnostics")]
    with(&ENDED, |e| e.remove(&at));
    let old = m.insert(at, s);
    if new != old.as_ref().and_then(bottom) {
        BOTTOMS.fetch_add(1, Ordering::Relaxed);
    }
}

// ---- the order of the title's calls ----
//
// The title's builds, copies, frees and releases come on its thread in an order; the record of a
// build or copy ([`MAP`]) is made later, when the list's words are translated
// (`list::external`). Until then it is pending here: a copy or update that follows finds its
// source ([`pending_at`]), and a free, release or refusal that follows it ([`end_pending`]) leaves
// it unrecorded ([`Ticket::ended`]). Locked after [`MAP`], never before it.

/// What a later call needs of a structure whose record is pending.
#[derive(Clone, Copy)]
pub(super) struct Coming {
    pub(super) epoch: u64,
    pub(super) size: u64,
    pub(super) top: bool,
    pub(super) updatable: bool,
}

#[derive(Default)]
pub(super) struct Pending {
    /// Counts the pends and ends.
    epoch: u64,
    /// By destination, the newest pending record.
    pub(super) coming: BTreeMap<u64, Coming>,
    /// The ranges ended while records were pending: from, to, when.
    pub(super) ended: Vec<(u64, u64, u64)>,
    /// Recording tickets and unpromoted placement reservations alive.
    /// Both keep the release journal, even before a placement has succeeded.
    out: usize,
}

impl Pending {
    fn next_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.checked_add(1).expect("host ray tracing recording generation exhausted");
        self.epoch
    }

    fn reserve_placement(&mut self) -> u64 {
        let epoch = self.next_epoch();
        self.out += 1;
        epoch
    }

    fn placement_current(&self, dest: u64, epoch: u64, mapped_generation: Option<u64>) -> bool {
        !mapped_generation.is_some_and(|generation| generation > epoch)
            && !self.coming.get(&dest).is_some_and(|c| c.epoch > epoch)
            && !self.ended.iter().any(|&(from, to, when)| when > epoch && (from..to).contains(&dest))
    }

    fn finish_hold(&mut self) {
        self.out -= 1;
        if self.out == 0 {
            self.coming.clear();
            self.ended.clear();
        }
    }

    fn end_range(&mut self, from: u64, len: u64) {
        if self.out == 0 {
            return;
        }
        let epoch = self.next_epoch();
        let to = from.saturating_add(len.max(1));
        self.coming.retain(|&dest, _| !(from..to).contains(&dest));
        self.ended.push((from, to, epoch));
    }

    /// A pending record can supersede the source found in MAP. An observed
    /// release can also be waiting to remove it under the map lock.
    pub(super) fn source_unsettled(&self, at: u64, generation: u64) -> bool {
        self.coming.contains_key(&at) || self.released_since(at, generation)
    }

    /// Whether the title gave the memory at `at` back after `since`. Known only for a `since`
    /// a hold has kept the journal from (a ticket's or a reservation's epoch, or before).
    pub(super) fn released_since(&self, at: u64, since: u64) -> bool {
        self.ended.iter().any(|&(from, to, when)| when > since && (from..to).contains(&at))
    }
}

static PENDING: Mutex<Pending> = Mutex::new(Pending { epoch: 0, coming: BTreeMap::new(), ended: Vec::new(), out: 0 });

pub(super) fn pending() -> std::sync::MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keep the existing release journal alive BEFORE asking the guest allocator
/// for the destination's extent. No host lock is held over that query.
/// Unlike a Ticket, this is not a pending build/copy: it publishes no Coming
/// until an actual host placement succeeded. Its epoch identifies this call,
/// not the guest allocation's complete lifetime or later GPU execution.
pub(super) struct PlacementReservation {
    dest: u64,
    epoch: u64,
}

impl PlacementReservation {
    pub(super) fn take(dest: u64) -> Self {
        Self { dest, epoch: pending().reserve_placement() }
    }

    /// Promote at the original call epoch, never at a new epoch after the
    /// guest lookup. MAP -> PENDING excludes a concurrent recorded replacement
    /// or an observed release racing promotion. The Ticket then owns its own
    /// journal hold through actual list translation.
    pub(super) fn promote(&self, size: u64, top: bool, updatable: bool) -> Option<Ticket> {
        let m = map();
        let mut p = pending();
        let generation = m.as_ref().and_then(|m| m.get(&self.dest)).map(|s| s.generation);
        if !p.placement_current(self.dest, self.epoch, generation) {
            return None;
        }
        p.out += 1;
        p.coming.insert(self.dest, Coming { epoch: self.epoch, size, top, updatable });
        Some(Ticket { dest: self.dest, epoch: self.epoch, size })
    }

    /// The existing refusal must not remove a newer allocation's record.
    /// Make the retirement and journal update conditional on the same epoch;
    /// drop the removed structure outside both locks.
    pub(super) fn refuse(&self) {
        let old = {
            let mut m = map();
            let mut p = pending();
            let generation = m.as_ref().and_then(|m| m.get(&self.dest)).map(|s| s.generation);
            if !p.placement_current(self.dest, self.epoch, generation) {
                return;
            }
            p.end_range(self.dest, 1);
            m.as_mut().and_then(|m| gone(m, self.dest))
        };
        drop(old);
    }
}

impl Drop for PlacementReservation {
    fn drop(&mut self) {
        pending().finish_hold();
    }
}

/// One pending record; dropped once its list has been translated (or is not).
pub(super) struct Ticket {
    pub(super) dest: u64,
    pub(super) epoch: u64,
    pub(super) size: u64,
}

impl Ticket {
    /// Refuse a job before publishing its own recording. A late failure
    /// must not erase a replacement at the same title address.
    pub(super) fn refuse_recording(&self) {
        self.discard_record(false);
    }

    fn discard_record(&self, published: bool) {
        let old = {
            let mut m = map();
            let Some(m) = m.as_mut() else { return };
            if !m.get(&self.dest).is_some_and(|s| discardable_generation(self.epoch, s.generation, published))
                || (!published && self.ended()) {
                return;
            }
            gone(m, self.dest)
        };
        drop(old);
    }

    /// Whether the title ended the memory of the record since its call.
    pub(super) fn ended(&self) -> bool {
        self.ended_in(&pending())
    }

    pub(super) fn ended_in(&self, p: &Pending) -> bool {
        p.released_since(self.dest, self.epoch)
    }
}

fn discardable_generation(epoch: u64, mapped: u64, published: bool) -> bool {
    if published { mapped == epoch } else { mapped <= epoch }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut p = pending();
        if p.coming.get(&self.dest).is_some_and(|c| c.epoch == self.epoch) {
            p.coming.remove(&self.dest);
        }
        p.finish_hold();
    }
}

/// The structures named in `[from, from + len)` end now, the pending ones too.
pub(super) fn end_pending(from: u64, len: u64) {
    // Serialize array removal with the release journal. Neither lock is
    // held when dropping the pool range owners.
    let ended = {
        let mut p = pending();
        p.end_range(from, len);
        take_arrays(from, len)
    };
    drop(ended);
}

#[cfg(test)]
mod placement_epoch_tests {
    use super::*;

    #[test]
    fn observed_release_during_guest_lookup_survives_with_no_recording_ticket() {
        let mut p = Pending::default();
        let dest = 0x8000;
        let epoch = p.reserve_placement();
        assert_eq!(p.out, 1);
        assert!(p.coming.is_empty(), "a lookup is not a pending record");
        assert!(p.placement_current(dest, epoch, None));
        // Same-address release/reallocation while range_at is outside host locks.
        p.end_range(dest, 1);
        assert!(!p.placement_current(dest, epoch, None));
        let replacement = p.reserve_placement();
        assert!(p.placement_current(dest, replacement, None));
        assert!(!p.placement_current(dest, epoch, Some(replacement)));
        p.finish_hold();
        assert!(!p.placement_current(dest, epoch, None), "second live hold retains journal");
        p.finish_hold();
        assert!(p.ended.is_empty());
    }

    #[test]
    fn delayed_build_or_rehydrate_cannot_obtain_a_new_epoch_after_release() {
        let mut p = Pending::default();
        let dest = 0x8000;
        let original = p.reserve_placement();
        p.end_range(dest - 0x100, 0x200);
        let replacement = p.reserve_placement();
        p.coming.insert(dest, Coming { epoch: replacement, size: 256, top: false, updatable: false });
        assert!(!p.placement_current(dest, original, None));
        assert!(p.placement_current(dest, replacement, None));
        p.coming.remove(&dest);
        assert!(!p.placement_current(dest, original, Some(replacement)));
        p.finish_hold();
        p.finish_hold();
    }

    #[test]
    fn failed_recording_cannot_erase_a_newer_structure() {
        assert!(discardable_generation(10, 9, false));
        assert!(discardable_generation(10, 10, false));
        assert!(!discardable_generation(10, 11, false));
        assert!(!discardable_generation(10, 9, true));
        assert!(discardable_generation(10, 10, true));
        assert!(!discardable_generation(10, 11, true));
    }

    #[test]
    fn stale_promotion_or_refusal_cannot_supersede_newer_pending_or_recorded_copy() {
        let mut p = Pending::default();
        let dest = 0x8000;
        let old = p.reserve_placement();
        let new = p.reserve_placement();
        p.coming.insert(dest, Coming { epoch: new, size: 256, top: false, updatable: false });
        assert!(!p.placement_current(dest, old, None));
        assert!(p.placement_current(dest, new, None));
        p.coming.remove(&dest);
        assert!(!p.placement_current(dest, old, Some(new)));
        // An unrelated release must not prevent a valid compaction.
        p.end_range(dest + 0x1000, 0x100);
        assert!(p.placement_current(dest, new, Some(old)));
        // A backing-block release, not just an exact-address release, ends it.
        p.end_range(dest - 0x1000, 0x2000);
        assert!(!p.placement_current(dest, new, None));
    }
}

/// The pending record at `dest`.
pub(super) fn pending_at(dest: u64) -> Option<Coming> {
    pending().coming.get(&dest).copied()
}

/// Takes the structure mapped at `at` out.
pub(super) fn gone(m: &mut BTreeMap<u64, Structure>, at: u64) -> Option<Structure> {
    let old = m.remove(&at);
    if let Some(s) = &old {
        #[cfg(feature = "aftermath")]
        crate::aftermath::note(format_args!("gone dest={at:x} gpu={:x} top={} epoch={}", s.gpu, s.top, s.generation));
        if s.top {
            // MAP -> HEAP_SLOTS; invalidate the old publication at removal.
            forget_shown(at, s.incarnation);
        } else {
            BOTTOMS.fetch_add(1, Ordering::Relaxed);
        }
    }
    old
}

/// The bottom levels alive, as a top level's instance pass reads them: the table of (name,
/// card address) in the order of the names (the two equal for a structure the title
/// allocates; the pass puts a prebuilt one's card address in place of its title address),
/// beside each entry the pool offset of its copy, what a top level built from the table holds
/// ([`Holds`]), and the copies' ranges.
pub(crate) struct Live {
    pub(super) table: Vec<u64>,
    pub(super) offsets: Vec<u32>,
    /// The dword and stamp of each entry's [`super::marks::Mark`], 0 0 for none; then the same,
    /// the card address and the copy's offset of the structure before it ([`Before`]); one dword 0.
    pub(super) marks: Vec<[u32; 8]>,
    _marks: Vec<Arc<super::marks::Mark>>,
    pub(super) holds: Arc<Holds>,
    pub(super) ranges: Arc<Vec<Arc<Range>>>,
    /// One immutable upload for this exact bottom-level snapshot.
    pub(super) indexed: Mutex<super::instance_index::Cached>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Live {}
// SAFETY: as above.
unsafe impl Sync for Live {}

/// [`Live`]s made, for the report.
pub(super) static TABLES: AtomicU64 = AtomicU64::new(0);

/// The last [`Live`] made and the count of [`BOTTOMS`] it was made at.
static LIVE: Mutex<Option<(u64, Arc<Live>)>> = Mutex::new(None);

/// The frame ([`crate::frame::current`]) of the last [`live`] call, hit or miss.
static LIVE_FRAME: AtomicU64 = AtomicU64::new(0);

/// How many frames [`live`] must not have been asked for before a stale cache may go: a pause menu
/// (frames go on, no top level is built, the same scene comes back) is left alone for this long.
const STALE_FRAMES: u64 = 600;

/// Adapted from VODKA 658fe2e (`take_stale_tables`), GPL-3.0-or-later.
/// `VICTORY_RT_TRIM_STALE_LIVE` (on; `=0` is the kill switch, read once): once a second the sweep lets go of
/// the cached [`Live`] when (a) a bottom level changed since it was made and that was already so at the
/// previous sweep, and (b) no top-level build has asked for a table for [`STALE_FRAMES`] frames. Until
/// then the cache keeps the leases, position ranges, spans and index upload of every bottom level alive at
/// its snapshot, including those the title has freed since (a world unload with no top level built after it).
/// A cache whose count still equals [`BOTTOMS`] is never let go: it is what the next build reuses.
/// Why nothing in use goes: a list that built or bound a top level from the table holds its own `Arc<Live>`
/// ([`keep_holds`], `rt_live_upload`) until it is reset, and a top level holds its [`Holds`]; the cache's
/// reference is one more owner, so a list recorded and not yet sent, or a submission in flight, still has
/// everything it names. Why a late reader sees a whole table, not an empty one: [`live`] finds no cache,
/// builds the table anew from the structures alive at that moment and keeps it, as after any change of
/// [`BOTTOMS`]. The reference goes through [`crate::host::retire`] (after the submissions running now),
/// and with the cache's lock already let go, so the COM objects drop outside every lock of ours.
pub(crate) fn trim_live_tables() {
    static PREVIOUS: AtomicU64 = AtomicU64::new(0);
    if !crate::toggled!("VICTORY_RT_TRIM_STALE_LIVE") {
        return;
    }
    let current = BOTTOMS.load(Ordering::Relaxed);
    let previous = PREVIOUS.swap(current, Ordering::Relaxed);
    let idle = crate::frame::current().saturating_sub(LIVE_FRAME.load(Ordering::Relaxed));
    if idle < STALE_FRAMES {
        return;
    }
    // A build asking for a table holds the lock for the whole making of it: skip, the next sweep looks again.
    let Ok(mut kept) = LIVE.try_lock() else { return };
    let old = match kept.as_ref() {
        Some((made_at, _)) if *made_at < current && *made_at < previous => kept.take(),
        _ => None,
    };
    drop(kept);
    if let Some((_, live)) = old {
        crate::host::retire(live);
    }
}

/// Retain a shared BLAS backing exactly once, without duplicating its COM
/// reference for each suballocation (Larp #6124). Ranges, leases and spans
/// are separate owners and must still be retained for every bottom level.
fn hold_unique<T: Clone>(held: &mut std::collections::HashSet<usize>, buffers: &mut Vec<T>, key: usize, buffer: &T) {
    if held.insert(key) {
        buffers.push(buffer.clone());
    }
}

/// The bottom levels alive now ([`Live`]): the one made last while no bottom level changed
/// since, else made here (the map is locked for the reading of its entries only).
pub(super) fn live() -> Arc<Live> {
    LIVE_FRAME.store(crate::frame::current(), Ordering::Relaxed);
    let mut kept = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (at, live) = {
        let mut m = map();
        let at = BOTTOMS.load(Ordering::Relaxed);
        if let Some((made_at, live)) = kept.as_ref()
            && *made_at == at
        {
            return live.clone();
        }
        let mut table = Vec::new();
        let mut offsets = Vec::new();
        let (mut marks, mut marks_held) = (Vec::new(), Vec::new());
        let mut buffers = Vec::new();
        let mut leases = Vec::new();
        let mut spans = Vec::new();
        let mut ranges = Vec::new();
        let mut held = std::collections::HashSet::new();
        let frame = crate::frame::current();
        if let Some(m) = m.as_mut() {
            // BTreeMap order is the title-address order required by lookup.
            for (&address, s) in m.iter_mut().filter(|(_, s)| !s.top) {
                table.extend([address, s.gpu]);
                offsets.push(s.range.as_ref().map_or(NONE, |r| r.at as u32));
                s.before.take_if(|b| frame.saturating_sub(b.frame) > Before::FRAMES);
                let [slot, stamp] = s.mark.as_ref().map_or([0; 2], |m| [m.slot, m.stamp]);
                let [a, b, c, d, e] = s.before.as_ref().map_or([0; 5], Before::row);
                marks.push([slot, stamp, a, b, c, d, e, 0]);
                marks_held.extend(s.mark.clone());
                if let Some(b) = &s.before {
                    marks_held.push(b.mark.clone());
                    hold_unique(&mut held, &mut buffers, b.lease.resource.as_raw() as usize, &b.lease.resource);
                    leases.push(b.lease.clone());
                    ranges.extend(b.range.clone());
                }
                hold_unique(&mut held, &mut buffers, s.resource.as_raw() as usize, &s.resource);
                if let Some(lease) = &s.lease { leases.push(lease.clone()); }
                if let Some(span) = &s.span { spans.push(span.clone()); }
                if let Some(range) = &s.range { ranges.push(range.clone()); }
            }
        }
        let live = Arc::new(Live {
            table, offsets, marks, _marks: marks_held, ranges: Arc::new(ranges),
            holds: Arc::new(Holds { buffers, leases, spans }),
            indexed: Mutex::default(),
        });
        (at, live)
    };
    TABLES.fetch_add(1, Ordering::Relaxed);
    let old = kept.replace((at, live.clone()));
    drop(kept);
    // Retire the cache's reference outside both locks. Existing TLAS/list
    // Arcs still own everything they reference, as before.
    drop(old);
    live
}

#[cfg(test)]
#[test]
fn live_shared_backing_is_cloned_only_once() {
    let a = Arc::new(7);
    let b = Arc::new(8);
    let mut held = std::collections::HashSet::new();
    let mut buffers = Vec::new();
    for value in [&a, &b, &a, &a, &b] {
        hold_unique(&mut held, &mut buffers, Arc::as_ptr(value) as usize, value);
    }
    assert_eq!(buffers.len(), 2);
    assert_eq!(Arc::strong_count(&a), 2);
    assert_eq!(Arc::strong_count(&b), 2);
    drop(buffers);
    assert_eq!(Arc::strong_count(&a), 1);
    assert_eq!(Arc::strong_count(&b), 1);
}

/// What a top level holds of the bottom levels alive when it was built ([`Live`]): the buffers
/// they lie in, each once (the arena's [`Block`], the [`Slab`]s), the prebuilt ones'
/// ranges ([`Lease`]) and the spans of the others' bytes in a reserved block ([`Span`]), so
/// that no buffer a top level's instances may name is released, no slab range is another
/// structure's, and no chunk of a bottom level's memory is unmapped, while the top level stands
/// or a list that built or used it is not reset (a top-level build may read its bottom levels).
/// (A range of the arena is the title's to hand out again, by its own order.)
pub(super) struct Holds {
    #[allow(dead_code)]
    buffers: Vec<ID3D12Resource>,
    #[allow(dead_code)]
    leases: Vec<Arc<Lease>>,
    #[allow(dead_code)]
    spans: Vec<Arc<Span>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Holds {}
// SAFETY: as above.
unsafe impl Sync for Holds {}

/// What a top level holds, held by a list as one thing.
struct Held(#[allow(dead_code)] Arc<Holds>);
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Held {}

/// `list` keeps what a top level holds until it is reset: the set once, whatever its
/// length.
pub(super) fn keep_holds(list: &HostList, holds: &Arc<Holds>) {
    if list.first(Arc::as_ptr(holds) as usize) {
        list.hold(Box::new(Held(holds.clone())));
    }
}

/// `list` keeps the span of a structure's bytes (if it has one) until it is reset: once.
pub(super) fn keep_span(list: &HostList, span: &Option<Arc<Span>>) {
    if let Some(span) = span
        && list.first(Arc::as_ptr(span) as usize)
    {
        list.hold(Box::new(span.clone()));
    }
}

/// COM resource ownership alone does not retain a slab suballocation.
pub(super) fn keep_lease(list: &HostList, lease: &Option<Arc<Lease>>) {
    if let Some(lease) = lease
        && list.first(Arc::as_ptr(lease) as usize)
    {
        list.hold(Box::new(lease.clone()));
    }
}

/// The list already has the exact same allocation pinned until reset when
/// its identity was seen before. Never deduplicate by range offset, content,
/// or GPU address; those may belong to a different incarnation.
pub(super) fn keep_position_owner<T: Send + Sync + 'static>(list: &HostList, owner: &Arc<T>) {
    if !crate::asked_for!("VICTORY_RT_POSITION_HOLD_REUSE") {
        list.hold(Box::new(owner.clone()));
    } else if !list.hold_arc_once(owner) {
        RT_POSITION_HOLD_HIT.fetch_add(1, Ordering::Relaxed);
    }
}

/// The record at `at` ends, as the title gives the memory there back (counted: a structure
/// was there, or none was).
pub(super) fn end_at(at: u64) {
    end_pending(at, 1);
    let gone = map().as_mut().and_then(|m| gone(m, at));
    C[if gone.is_some() { C_FREED } else { C_FREED_OTHER }].fetch_add(1, Ordering::Relaxed);
    ended(at, gone);
}

/// The structure at `at`, taken out of the map, ends: the heap slots that show it stop, and the
/// diagnostics' records of it. Dropped here, with no lock of this module held: its buffer, and
/// its range of a [`Slab`], live on while a top level or a list holds them.
pub(super) fn ended(at: u64, gone: Option<Structure>) {
    // gone() already invalidated this incarnation. Existing slots retain
    // their owners until overwritten; do not remove a newer publication.
    let _ = at;
    #[cfg(feature = "diagnostics")]
    {
        with(&MADE, |m| m.remove(&at));
        with(&TOPS, |m| m.remove(&at));
    }
    drop(gone);
}

/// The streaming allocator takes back `[at, at + len)` of its arena (`crate::pager`, a block or
/// a small page's slots, beside `crate::pieces::released`): the structures named in it end, as
/// [`freed`] ends one. On the console a prebuilt structure is bytes of its resource's memory
/// and goes with it; the title frees none. A structure the title
/// allocates is named by a card address, which never lies in streamed memory's range
/// ([`structure_buffer`]), so only prebuilt ones are found here (any other is counted).
///
/// Called under the title's pager lock and the allocator's, from a title thread: this module's
/// locks are taken one at a time here ([`MAP`], then [`HEAP_SLOTS`], the diagnostics' maps, and
/// [`SLABS`] and the positions' pool as the structures drop), and no lock of this module is held
/// where the pager's are taken.
pub(crate) fn released(at: usize, len: usize) {
    if made().is_none() || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at as u64 + len as u64);
    end_pending(from, len as u64);
    let ended_here: Vec<(u64, Structure)> = {
        let mut m = map();
        let Some(m) = m.as_mut() else { return };
        let names: Vec<u64> = m.range(from..to).map(|(&a, _)| a).collect();
        names.into_iter().filter_map(|a| gone(m, a).map(|s| (a, s))).collect()
    };
    for (name, s) in ended_here {
        C[C_ENDED_WITH_MEMORY].fetch_add(1, Ordering::Relaxed);
        if s.lease.is_none() {
            C[C_ENDED_UNLEASED].fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        with(&ENDED, |e| e.insert(name, ()));
        ended(name, Some(s));
    }
}

/// The host GPU address of the top level a structure view names, for a translated query
/// (`draw.rs`): the host structure mapped at `title`, else our empty one; kept alive with
/// what it holds until `list` is reset. `None` before [`Ready`] is made: the dispatch is
/// dropped. Counted for the program `hash` (as logs name it), whose structure view `view`
/// (its slot: `sites::view_slot` for a program of the table, the `k` a replacement's
/// declaration gives otherwise) this is.
///
/// Beside it, from the same look-up, the address of that top level's instance array
/// ([`SLOT_INSTANCES`]): for the empty top level, or one with no instances, the pool's start
/// (a top level with no instances has no hit, so it is not read).
pub(crate) fn structure(list: &HostList, title: Option<u64>, hash: &str, view: u32) -> Option<(u64, u64)> {
    #[cfg(feature = "diagnostics")]
    if let (Some(t), Some(k)) = (title, u64::from_str_radix(hash, 16).ok().and_then(victory_shader::emit::sites::program)) {
        with(&BOUND_TOPS, |m| m.insert((k, view), t));
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = view;
    let ready = made();
    let Some(ready) = ready else {
        count(hash, P_DROPPED);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "host ray tracing: a program translated with ray queries is dispatched before the host side is ready \
                 (no builder call yet, the builder not hooked, or the tier refused): its dispatches are dropped until it is"
            );
        });
        return None;
    };
    list.note_rt_read();
    let pool = ready.copies.gpu;
    if let Some(title) = title
        && let Some(s) = map().as_ref().and_then(|m| m.get(&title)).filter(|s| s.top)
    {
        list.keep(&s.resource);
        keep_span(list, &s.span);
        keep_lease(list, &s.lease);
        if let Some(holds) = &s.holds {
            keep_holds(list, holds);
        }
        if let Some(backing) = &s.top_backing { list.hold_arc_once(backing); }
        if let Some(r) = &s.ranges {
            keep_position_owner(list, r);
        }
        let array = match &s.range {
            Some(r) => {
                keep_position_owner(list, r);
                pool + r.at
            }
            None => pool,
        };
        count(hash, P_BOUND_HOST);
        #[cfg(feature = "aftermath")]
        crate::aftermath::note(format_args!(
            "trace list={:x} program={hash} view={view} top={title:x} gpu={:x} epoch={} array={array:x}",
            list.list.as_raw() as usize, s.gpu, s.generation,
        ));
        return Some((s.gpu, array));
    }
    list.keep(&ready.empty);
    count(hash, P_BOUND_EMPTY);
    // SAFETY: a live buffer.
    Some((unsafe { ready.empty.GetGPUVirtualAddress() }, pool))
}
