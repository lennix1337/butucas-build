//! The objects the host structures are made with: the passes' shared state (`Ready`, `Copies`), the pool
//! of card ranges (`Pool`, `Range`, `allocate`) and the empty and plain buffers (`make_empty`, `buffer`).
//! Runs on the list threads (`victory-list-*`) and the submit thread; made once, on first use.
//! Must not make the objects on the title's threads: a first use there would stall a frame.
//! Neighbours: `structures.rs`, `blocks.rs`, `record.rs`, `crate::sparse`.

use super::*;

/// The pool's size, `VICTORY_RT_POSITIONS_MB` (MiB, 1 to 4095: a pool offset is a dword),
/// default [`POOL_MB`]. The triangles alive are not known before a run counts them; the report
/// says the pool's most used.
fn pool_bytes() -> u64 {
    let mb = std::env::var("VICTORY_RT_POSITIONS_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&mb| (1..4096).contains(&mb))
        .unwrap_or(POOL_MB);
    mb << 20
}

/// [`pool_bytes`] by default. Not measured: the triangles alive (a copy is 36 bytes a
/// triangle). Host structures were 144.1 MB in one run and 229.4 MB in another.
const POOL_MB: u64 = 512;

/// The pool's chunk where it is a reserved buffer ([`Sparse`]): its ranges are taken first fit
/// ([`Runs`]), so what is in use lies low, and a chunk of several tiles is mapped in one go.
const POOL_CHUNK: u64 = 1 << 20;

/// A chunk of a block of the title's structure memory where it is a reserved buffer: one tile
/// (where the title's allocators put a structure in a block was not read).
pub(super) const BLOCK_CHUNK: u64 = 64 << 10;

/// The root UAV `u<SLOT_POOL> space1` of a replacement that declares positions: the pool
/// ([`Range`]), read only.
pub(crate) const SLOT_POOL: u8 = victory_shader::emit::sites::SLOT_POOL;
/// The root UAV `u<SLOT_INSTANCES + k> space1`: the instance array of the top level bound at
/// `t<SLOT_RTAS + k>` (in the pool, read only), beside the structure view `k`.
pub(crate) const SLOT_INSTANCES: u8 = victory_shader::emit::sites::SLOT_RTAS;

/// The structure view whose instance array root UAV `slot` is.
pub(crate) fn instances_view(slot: u8) -> Option<usize> {
    let k = slot.checked_sub(SLOT_INSTANCES)?;
    (k < victory_shader::emit::sites::RTAS_VIEWS).then_some(usize::from(k))
}

/// Whether root UAV `slot` is one of the positions' ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
pub(crate) fn is_positions_slot(slot: u8) -> bool {
    slot == SLOT_POOL || instances_view(slot).is_some()
}

/// An instance array's dword for an instance whose bottom level has no copy.
pub(super) const NONE: u32 = u32::MAX;

/// What the host side needs, made once: the device's ray-tracing interface, our passes,
/// the empty top level and the counters' buffer.
pub(super) struct Ready {
    pub(super) device: ID3D12Device5,
    pub(super) prebuild_cache: super::prebuild_cache::Cache,
    pub(super) decode: Pass,
    pub(super) positions: Pass,
    /// The empty top level (built and run before anything could bind it).
    pub(super) empty: ID3D12Resource,
    /// The sites' counters (`victory_shader::emit::sites::RT_COUNTS` dwords), then the
    /// instance misses: written by shaders, read here.
    pub(super) counts: ID3D12Resource,
    /// The stamps of the bottom levels the card has built ([`super::marks`]).
    pub(super) marks: ID3D12Resource,
    #[cfg(any(feature = "diagnostics", feature = "aftermath"))]
    pub(super) counts_data: usize,
    pub(super) copies: Copies,
}

/// The positions' pool and passes.
pub(super) struct Copies {
    /// The pool, held for the process's life (the passes and binds use `gpu`): a reserved
    /// buffer mapped where its ranges lie ([`Range`]), or one made whole.
    _pool: ID3D12Resource,
    pub(super) gpu: u64,
    /// Our pass that writes a bottom level's copy ([`TRIANGLES`]).
    pub(super) triangles: Pass,
    /// Our pass that copies a range of the pool to another ([`COPY`]).
    pub(super) copy: Pass,
    /// [`INSTANCES`], which also writes the instance array.
    pub(super) instances: Pass,
    /// Optional, with the same root layout. Compilation failure leaves
    /// the regular instance pass and host RT available.
    pub(super) indexed_instances: Option<Pass>,
}

// SAFETY: D3D12 objects are free-threaded; `counts_data` is a persistent mapping only read.
unsafe impl Send for Ready {}
// SAFETY: as above.
unsafe impl Sync for Ready {}

static READY: OnceLock<Option<Ready>> = OnceLock::new();

/// [`Ready`], made at the first ask (from a builder hook, the prebuild's or the structure
/// memory's detour: no lock of the layer is held there, and making it runs a list of ours);
/// `None` without the builder's hooks or below ray-tracing tier 1.1.
pub(super) fn ready() -> Option<&'static Ready> {
    if !crate::bvh::hooked() {
        return None;
    }
    READY
        .get_or_init(|| {
            let r = make_ready();
            if r.is_none() {
                tracing::warn!(
                    "host ray tracing: off, the title's build, rehydrate and copy calls make no structures, and the \
                     dispatches of the programs translated with host queries are dropped"
                );
            }
            r
        })
        .as_ref()
}

/// [`Ready`] if it is made, without making it.
pub(super) fn made() -> Option<&'static Ready> {
    READY.get().and_then(Option::as_ref)
}

fn make_ready() -> Option<Ready> {
    let host = host()?;
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    let tier = if asked.is_ok() { options.RaytracingTier.0 } else { 0 };
    super::hardware::report(&host.device, asked.is_ok().then_some(tier));
    TIER.store(tier as u64, Ordering::Relaxed);
    tracing::info!(tier = format_args!("{}.{}", tier / 10, tier % 10), "host ray tracing: the device's ray-tracing tier");
    if tier < D3D12_RAYTRACING_TIER_1_1.0 {
        tracing::warn!("host ray tracing: needs tier 1.1 (inline ray queries, the tier-1.1 vertex formats)");
        return None;
    }
    let device = host.device.cast::<ID3D12Device5>().ok()?;
    let decode = pass(&host.device, "packed indices", DECODE, &DECODE_ROOT)?;
    let positions = pass(&host.device, "quantised positions", POSITIONS, &POSITIONS_ROOT)?;
    let size = pool_bytes();
    let Some(copies) = make_copies(&host.device, size) else {
        tracing::warn!(
            mb = size >> 20,
            "host ray tracing: the positions' pool or passes could not be made (its size: VICTORY_RT_POSITIONS_MB)"
        );
        return None;
    };
    tracing::info!(mb = size >> 20, "host ray tracing: on, the triangles' positions are copied into a pool");
    let dwords = COUNTS_DWORDS;
    // Where the counters live. Shaders add to them (the instance pass's misses, a site's
    // hits), and only a diagnostics build reads them back on the CPU (`counts_data`, the
    // periodic report), so only it keeps them in the PC's memory, where a shader's atomic
    // add crosses the bus. A release build has them in the card's own memory, written by
    // shaders and never read: the same bytes counted, with no trip over the bus. Source:
    // larp 1da3c203 (a device-local counts buffer for builds without diagnostics).
    #[cfg(any(feature = "diagnostics", feature = "aftermath"))]
    let (counts, data) = {
        let bytes = CRUMBS.map_or(u64::from(dwords) * 4, |(at, len)| at + len);
        // A frame being recorded (`VICTORY_RECORD`) is to cost in its replay what the player's costs: its counters are
        // on the card, as in a release build, and the report reads zeros.
        #[cfg(feature = "diagnostics")]
        let recording = !cfg!(feature = "aftermath") && crate::replay::record::on();
        #[cfg(not(feature = "diagnostics"))]
        let recording = false;
        if recording {
            let unread = Box::leak(vec![0u32; dwords as usize].into_boxed_slice());
            (host.uav_buffer(bytes)?, unread.as_mut_ptr().cast::<u8>())
        } else {
            let (counts, data) = host.shared_buffer(bytes)?;
            // SAFETY: the mapping of a buffer of that many bytes.
            unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
            (counts, data)
        }
    };
    // (A device-local buffer is made zeroed, as the mapping above was.)
    #[cfg(not(any(feature = "diagnostics", feature = "aftermath")))]
    let counts = host.uav_buffer(u64::from(dwords) * 4)?;
    crate::host::name(&counts, || "host ray tracing counts".into());
    // (made zeroed, and no stamp is 0)
    let marks = host.uav_buffer(u64::from(super::marks::MARKS) * 4)?;
    crate::host::name(&marks, || "host ray tracing built marks".into());
    let empty = make_empty(host, &device)?;
    Some(Ready {
        device,
        prebuild_cache: super::prebuild_cache::Cache::new(),
        decode,
        positions,
        empty,
        counts,
        marks,
        #[cfg(any(feature = "diagnostics", feature = "aftermath"))]
        counts_data: data as usize,
        copies,
    })
}

/// The pool (in unordered access for good: it is written on some lists and read on others,
/// on both queues, and no list knows at its recording what state another left it in; a buffer
/// is promoted to it from the common state at its first use in a list) and its passes. The
/// pool is a reserved buffer ([`Sparse`], chunks of [`POOL_CHUNK`]): a run uses what its
/// triangles need of it, and its offsets stay where they are. Where one cannot be made it is
/// made whole.
fn make_copies(device: &ID3D12Device, size: u64) -> Option<Copies> {
    let triangles = pass(device, "triangle positions", TRIANGLES, &TRIANGLES_ROOT)?;
    let copy = pass(device, "copies of positions", COPY, &COPY_ROOT)?;
    let instances = pass(device, "instances with their copies", INSTANCES, &INSTANCES_ROOT)?;
    let indexed_instances = super::instance_index::enabled().then(|| {
        pass(device, "indexed instances with their copies", &super::instance_index::shader(INSTANCES), &INSTANCES_ROOT)
    }).flatten();
    const WHAT: &str = "ray tracing positions' pool";
    let sparse = Sparse::new(size, POOL_CHUNK, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, Class::Positions);
    let pool = match &sparse {
        Some(s) => {
            s.resource().clone()
        }
        None => {
            crate::sparse::whole(Class::Positions);
            buffer(size, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, WHAT)?
        }
    };
    crate::host::name(&pool, || "host ray tracing: the positions' pool".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { pool.GetGPUVirtualAddress() };
    *ranges() = Some(Pool::new(size, sparse));
    Some(Copies { _pool: pool, gpu, triangles, copy, instances, indexed_instances })
}

/// The first dwords of the counts buffer: the sites' counters, the instance misses, then the
/// samples of the committed hits (`victory_shader::emit::sites::SAMPLES_AT`).
const COUNT_DWORDS: u32 = victory_shader::emit::sites::SAMPLES_AT + victory_shader::emit::sites::SAMPLES;

/// The counts buffer has [`POSITION_COUNTS`] dwords from here: what a
/// replacement that reads positions counts (`shaders/replace/README.md`, "Ray tracing"): per
/// block b (0 to 3) at 3b lanes at the block's position test, lanes with positions, normals of
/// length 0; at 12 lanes at the facing test, lanes passing it. The replacement writes them at
/// byte 4 x this (34000), which its sources state (`RT_COUNTS_AT`); the dwords between
/// [`COUNT_DWORDS`] and it are unused.
pub(crate) const POSITION_COUNTS_AT: u32 = 34000 / 4;
const POSITION_COUNTS: u32 = 16;
const _: () = assert!(COUNT_DWORDS <= POSITION_COUNTS_AT);

/// Dwords of the counts buffer.
pub(super) const COUNTS_DWORDS: u32 = POSITION_COUNTS_AT + POSITION_COUNTS;

/// With the `aftermath` feature, bytes of the counts buffer (from, how many) for a replacement under
/// test to write what each of its lanes is about to do. They lie in the PC's memory and outlive the
/// device: after a fault the lanes that never reached their end name the read that did not return.
#[cfg(any(feature = "diagnostics", feature = "aftermath"))]
const CRUMBS: Option<(u64, u64)> = if cfg!(feature = "aftermath") { Some((1 << 16, 8 << 20)) } else { None };

/// Those bytes, after the device was found removed.
#[cfg(feature = "aftermath")]
pub(crate) fn crumbs() -> Option<Vec<u8>> {
    let (at, len) = CRUMBS?;
    let data = made()?.counts_data + at as usize;
    // SAFETY: inside the mapping made with the buffer, which lives as long as the process.
    Some(unsafe { std::slice::from_raw_parts(data as *const u8, len as usize) }.to_vec())
}

// ---- the pool ----

/// A range of the pool: a bottom level's copy of its triangles' positions, or a top level's
/// instance array. Its bytes go back to the pool when the last holder lets it go: the host
/// structure it belongs to, the top levels built while it was alive, and each list that wrote
/// or bound it (until that list is reset), as for a structure's buffer. Those are every list
/// that names its bytes (a pass that writes it, a copy from or into it, a bind of the top level
/// whose array it is or whose instances' copies it holds), so the range holds the span of its
/// bytes in a reserved pool ([`Span`]): they are mapped while it lives. A pass writes a copy or
/// an array before anything reads it, so a chunk mapped anew holds nothing that is read.
///
/// A copy: dword 0 the geometries G, dwords 1 to G the first triangle of each geometry, dword
/// G + 1 the triangles; from byte 4 (G + 2) 36 bytes a triangle, its three vertices' float3 in
/// the order of its indices, after the geometry's Transform3x4 (the bottom level's space). An
/// array: one dword an instance, in the top level's instance order: the pool offset of the
/// copy of the bottom level the instance names, or [`NONE`].
pub(crate) struct Range {
    pub(super) at: u64,
    pub(super) len: u64,
    /// A copy's triangles; 0 for an array.
    pub(super) triangles: u64,
    pub(super) array: bool,
    /// Its bytes' memory in a reserved pool ([`allocate`]); `None` in a whole one.
    span: Option<Span>,
}

impl Drop for Range {
    fn drop(&mut self) {
        if let Some(p) = ranges().as_mut() {
            p.give(self);
        }
    }
}

/// Free runs of a range of bytes, taken first fit: offset to length, none touching another. The
/// positions' pool ([`Pool`]) and each buffer of the prebuilt structures ([`Slab`]) are one.
pub(super) struct Runs(BTreeMap<u64, u64>);

impl Runs {
    /// `len` bytes, all free.
    pub(super) fn new(len: u64) -> Runs {
        Runs(BTreeMap::from([(0, len)]))
    }

    /// The first free run of `len` bytes.
    pub(super) fn take(&mut self, len: u64) -> Option<u64> {
        let (&at, &free) = self.0.iter().find(|e| *e.1 >= len)?;
        self.0.remove(&at);
        if free > len {
            self.0.insert(at + len, free - len);
        }
        Some(at)
    }

    /// `len` bytes at `at` free again, joined with the free runs beside them.
    pub(super) fn give(&mut self, at: u64, len: u64) {
        let (mut from, mut n) = (at, len);
        if let Some((&before, &l)) = self.0.range(..at).next_back()
            && before + l == at
        {
            self.0.remove(&before);
            from = before;
            n += l;
        }
        if let Some(l) = self.0.remove(&(at + len)) {
            n += l;
        }
        self.0.insert(from, n);
    }
}

/// The pool's ranges: free ones by offset, and what is in use (for the report).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) struct Pool {
    pub(super) size: u64,
    /// The pool's buffer where it is reserved.
    sparse: Option<Arc<Sparse>>,
    free: Runs,
    pub(super) used: u64,
    pub(super) most: u64,
    pub(super) copies: u64,
    pub(super) copy_bytes: u64,
    pub(super) triangles: u64,
    pub(super) arrays: u64,
    pub(super) array_bytes: u64,
}

impl Pool {
    fn new(size: u64, sparse: Option<Arc<Sparse>>) -> Pool {
        Pool {
            size,
            sparse,
            free: Runs::new(size),
            used: 0,
            most: 0,
            copies: 0,
            copy_bytes: 0,
            triangles: 0,
            arrays: 0,
            array_bytes: 0,
        }
    }

    /// The first free range of `len` bytes (a multiple of 16).
    fn take(&mut self, len: u64, triangles: u64, array: bool) -> Option<Range> {
        let at = self.free.take(len)?;
        self.used += len;
        self.most = self.most.max(self.used);
        if array {
            self.arrays += 1;
            self.array_bytes += len;
        } else {
            self.copies += 1;
            self.copy_bytes += len;
            self.triangles += triangles;
        }
        Some(Range { at, len, triangles, array, span: None })
    }

    /// `r`'s bytes free again, joined with the free ranges beside them.
    fn give(&mut self, r: &Range) {
        self.free.give(r.at, r.len);
        self.used -= r.len;
        if r.array {
            self.arrays -= 1;
            self.array_bytes -= r.len;
        } else {
            self.copies -= 1;
            self.copy_bytes -= r.len;
            self.triangles -= r.triangles;
        }
    }
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// The pool's ranges (taken inside [`map`]'s lock where both are held, never the reverse; the
/// reserved pool's lock, `crate::sparse`, is taken after this one, never before).
pub(super) fn ranges() -> std::sync::MutexGuard<'static, Option<Pool>> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A range of `len` bytes (on 16), or `None` when the pool has no room. In a reserved pool the
/// range takes the span of its bytes now (memory for its chunks that have none): where no heap
/// memory can be had it is refused as with no room.
pub(super) fn allocate(len: u64, triangles: u64, array: bool) -> Option<Arc<Range>> {
    let len = len.max(16).next_multiple_of(16);
    let (taken, sparse) = {
        let mut p = ranges();
        let p = p.as_mut()?;
        (p.take(len, triangles, array), p.sparse.clone())
    };
    // (a range refused here drops, outside the pool's lock, and gives its bytes back)
    let r = taken.and_then(|mut r| {
        if let Some(s) = &sparse {
            r.span = Some(s.span(r.at, r.len)?);
        }
        Some(Arc::new(r))
    });
    if r.is_none() {
        POS[if array { X_ARRAYS_REFUSED } else { X_REFUSED }].fetch_add(1, Ordering::Relaxed);
    }
    r
}

/// The triangles of a geometry as the host builds it (D3D12's primitive indices run below it).
pub(super) fn triangles_of(d: &D3D12_RAYTRACING_GEOMETRY_DESC) -> u32 {
    // SAFETY: triangle descriptions (`geometry` makes only those).
    let t = unsafe { d.Anonymous.Triangles };
    if t.VertexCount == 0 || t.VertexBuffer.StartAddress == 0 {
        0
    } else if t.IndexFormat == DXGI_FORMAT_UNKNOWN {
        t.VertexCount / 3
    } else {
        t.IndexCount / 3
    }
}

/// The writer initializes exactly this header and these triangles; the
/// allocation can be larger after an in-place rebuild. Keep payload identity
/// on the Structure generation, never infer it from Range::triangles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GeometryPayload {
    pub(super) bytes: u64,
    pub(super) triangles: u64,
}

impl GeometryPayload {
    pub(super) fn rounded(self, capacity: u64) -> Option<u64> {
        let rounded = self.bytes.max(16).checked_add(15)? & !15;
        (self.bytes != 0 && self.triangles != 0 && rounded <= capacity).then_some(rounded)
    }
}

pub(super) fn geometry_reusable(top: bool, array: bool, same_backing: bool, capacity: u64, need: u64) -> bool {
    !top && !array && same_backing && need <= capacity
}

#[cfg(test)]
#[test]
fn geometry_payload_excludes_stale_capacity_and_tlas_arrays() {
    let payload = GeometryPayload { bytes: 4 * (2 + 2) + 36 * 7, triangles: 7 };
    assert_eq!(payload.rounded(1024), Some(272));
    assert_eq!(payload.rounded(271), None);
    assert_eq!(GeometryPayload { bytes: u64::MAX, triangles: 1 }.rounded(u64::MAX), None);
    assert_eq!(GeometryPayload { bytes: 16, triangles: 0 }.rounded(1024), None);
    assert!(geometry_reusable(false, false, true, 1024, 272));
    assert!(!geometry_reusable(true, false, true, 1024, 272));
    assert!(!geometry_reusable(false, true, true, 1024, 272));
    assert!(!geometry_reusable(false, false, false, 1024, 272));
    assert!(!geometry_reusable(false, false, true, 271, 272));
}

/// The bytes of a copy of `geometries`, with their triangles.
pub(super) fn copy_len(geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> (u64, u64) {
    let triangles: u64 = geometries.iter().map(|g| u64::from(triangles_of(g))).sum();
    (4 * (geometries.len() as u64 + 2) + 36 * triangles, triangles)
}

/// Positions' counts ([`POS`]): copies written (and of them in their own range again), their
/// triangles, copies refused (no room), copies of a copy, instance arrays written, arrays
/// refused (no room: the top level gets no host structure), and (diagnostics builds, counted
/// on the CPU from the instance descriptions the call read) instances whose bottom level has a
/// copy and instances whose bottom level has a host structure without one.
pub(super) const X_WRITTEN: usize = 0;
pub(super) const X_IN_PLACE: usize = 1;
pub(super) const X_TRIANGLES: usize = 2;
pub(super) const X_REFUSED: usize = 3;
pub(super) const X_COPIED: usize = 4;
pub(super) const X_ARRAYS: usize = 5;
pub(super) const X_ARRAYS_REFUSED: usize = 6;
#[cfg(feature = "diagnostics")]
pub(super) const X_WITH: usize = 7;
#[cfg(feature = "diagnostics")]
pub(super) const X_WITHOUT: usize = 8;
/// Instance arrays made anew at another place for a top level that had one ([`instance_array`]).
#[cfg(feature = "diagnostics")]
pub(super) const X_ARRAYS_MOVED: usize = 9;
/// Capacity bytes not read or written by the compacted geometry copy.
pub(super) const X_COMPACT_BYTES_AVOIDED: usize = 10;
pub(super) static POS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// The empty top level, built on a list of ours and run now.
fn make_empty(host: &'static crate::host::Host, device: &ID3D12Device5) -> Option<ID3D12Resource> {
    let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        ..Default::default()
    };
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: plain inputs, no descriptions.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut info) };
    let structure = buffer(
        info.ResultDataMaxSizeInBytes,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        "ray tracing structure",
    )?;
    let scratch =
        buffer(info.ScratchDataSizeInBytes.max(256), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "ray tracing scratch")?;
    crate::host::name(&structure, || "host ray tracing: the empty top level".into());
    let list = host.new_list().ok()?;
    let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().ok()?;
    // SAFETY: an open list of ours and live buffers.
    unsafe {
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: structure.GetGPUVirtualAddress(),
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        l4.BuildRaytracingAccelerationStructure(&desc, None);
        #[cfg(feature = "diagnostics")]
        crate::replay::record::structure(&list.list, desc.DestAccelerationStructureData, info.ResultDataMaxSizeInBytes, true);
    }
    list.keep(&scratch);
    list.close();
    host.execute(&[&list]);
    Some(structure)
}

/// A device-local buffer that shaders may write, starting in `state`; `what` it is for, as
/// `crate::host::note_buffer` logs it. Counted as ray tracing's (`crate::hostmem`): every
/// caller is.
#[track_caller]
pub(super) fn buffer(size: u64, state: D3D12_RESOURCE_STATES, what: &'static str) -> Option<ID3D12Resource> {
    let host = host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(256).next_multiple_of(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // Some of these are made per build call, on the thread that records it (a list thread the
    // frame waits for): the flight record counts them and names one that takes 1 ms or more.
    crate::tally!("rt.buffers_made", size);
    let call = crate::freeze::call_from("CreateCommittedResource (a ray tracing buffer)", size, std::panic::Location::caller());
    // SAFETY: plain creation of a buffer.
    let r = unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
    };
    drop(call);
    match r {
        Ok(()) => made.inspect(|b| crate::host::name(b, || what.into())),
        Err(e) => {
            C[C_NO_MEMORY].fetch_add(1, Ordering::Relaxed);
            tracing::warn!(error = %e, size, "host ray tracing: no buffer");
            None
        }
    }
}
