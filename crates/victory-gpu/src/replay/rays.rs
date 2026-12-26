//! Ray tracing in a capture: the build and copy calls of a list, the structures that stand on the card, and their
//! serialized form at the frame's start (docs/replay.md, "Ray tracing").
//!
//! An acceleration structure cannot be copied as bytes. What stands at the start of the frame is taken with D3D12's own
//! serialize copy and put back in a replay with deserialize. To know what stands, the layer says where it builds
//! ([`super::record::structure`], on the list the build is recorded on) and the recorder keeps the set as the lists run:
//! a later build over the same bytes takes an entry out, and so does memory that goes (a buffer's end, a chunk
//! unmapped). Nothing else is done before the capture: no structure is read, and nothing on the title's threads.
//!
//! Card addresses are not kept by a replay. Commands and views are by buffer and offset, as everything else; the
//! serialized top levels name their bottom levels in a list made for patching; and the layer says where it wrote card
//! addresses of structures into upload memory ([`super::record::addresses`]).

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::os::windows::fs::FileExt;
use std::path::Path;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{Interface, Result as Hr};

use super::gpu::{self, Worker};
use super::record::{Recorder, lock, read};
use super::snap::{Fault, memory_for};
use super::states::{COMMON, COPY_SOURCE, UNORDERED_ACCESS};
use super::wire::{ALL, Cmd, NONE, RayBuild, RayGeometry, RayStructure, STRUCTURE_VIEW, Va};

const _: () = assert!(D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32 == STRUCTURE_VIEW);

/// How a note of the capture begins when some of the ray tracing is not in it: a replay refuses such a capture.
pub(super) const LOST: &str = "ray tracing is not in the capture: ";

/// The state structure buffers are made in and stay in.
pub(super) const STRUCTURES: u32 = D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;

/// `D3D12_SERIALIZED_RAYTRACING_ACCELERATION_STRUCTURE_HEADER`: the driver's identifier (32 bytes), the serialized
/// size, the deserialized size and the number of bottom-level pointers that follow.
pub(super) const HEADER: usize = 56;

/// The most serialized at once: one read-back buffer.
const BATCH: u64 = 256 << 20;

/// Says once that something of the ray tracing is not kept.
pub(super) fn refuse(r: &Recorder, why: &str) {
    let what = format!("{LOST}{why}");
    if r.count_problem(&what, 1) {
        tracing::warn!(id = "E-GPU-REPLAY-RECORD-RAYS", "frame recorder: {what}");
    }
}

/// The structures on the card, by address: where each ends and whether it is a top level.
#[derive(Default)]
pub(super) struct Standing(BTreeMap<u64, (u64, bool)>);

impl Standing {
    /// Takes out what has a byte in `[from, to)`. The entries do not overlap, so they end in the order they start.
    pub(super) fn forget(&mut self, from: u64, to: u64) {
        while let Some((&at, _)) = self.0.range(..to).next_back().filter(|(_, v)| v.0 > from) {
            self.0.remove(&at);
        }
    }

    /// A structure of `size` bytes was built at `at`.
    pub(super) fn built(&mut self, at: u64, size: u64, top: bool) {
        let end = at.saturating_add(size.max(1));
        self.forget(at, end);
        self.0.insert(at, (end, top));
    }
}

/// A GPU address a build names, `None` for one in no buffer the recorder knows.
fn known(r: &Recorder, address: u64) -> Option<Va> {
    match r.va(address) {
        Va::Unknown { .. } => None,
        va => Some(va),
    }
}

/// The command of a build call, or why it cannot be kept.
///
/// # Safety
/// `desc` is the description of a build D3D12 was just given; `post` its `n` post-build asks.
pub(super) unsafe fn build(
    r: &Recorder,
    desc: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    n: u32,
    post: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
) -> Result<Cmd, &'static str> {
    const LOOSE: &str = "a build names an address in no buffer seen made";
    let at = |a: u64| known(r, a).ok_or(LOOSE);
    let inputs = &desc.Inputs;
    let top = match inputs.Type {
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL => true,
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL => false,
        _ => return Err("a build of a structure type that is not known"),
    };
    let mut build = RayBuild {
        dest: at(desc.DestAccelerationStructureData)?,
        source: at(desc.SourceAccelerationStructureData)?,
        scratch: at(desc.ScratchAccelerationStructureData)?,
        top,
        flags: inputs.Flags.0 as u32,
        count: inputs.NumDescs,
        instances: Va::Null {},
        geometries: Vec::new(),
        post: Vec::new(),
    };
    if top {
        if inputs.DescsLayout != D3D12_ELEMENTS_LAYOUT_ARRAY {
            return Err("instances given as an array of pointers");
        }
        // SAFETY: a top level's inputs hold the instance descriptions' address.
        build.instances = at(unsafe { inputs.Anonymous.InstanceDescs })?;
    } else {
        for i in 0..inputs.NumDescs as usize {
            // SAFETY: the call's `NumDescs` geometry descriptions, in the layout it says.
            let g = unsafe {
                if inputs.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY {
                    &*inputs.Anonymous.pGeometryDescs.add(i)
                } else {
                    &**inputs.Anonymous.ppGeometryDescs.add(i)
                }
            };
            if g.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                return Err("a geometry that is not triangles");
            }
            // SAFETY: a triangle geometry.
            let t = unsafe { &g.Anonymous.Triangles };
            build.geometries.push(RayGeometry {
                flags: g.Flags.0,
                transform: at(t.Transform3x4)?,
                index_format: t.IndexFormat.0,
                vertex_format: t.VertexFormat.0,
                index_count: t.IndexCount,
                vertex_count: t.VertexCount,
                index: at(t.IndexBuffer)?,
                vertex: at(t.VertexBuffer.StartAddress)?,
                stride: t.VertexBuffer.StrideInBytes,
            });
        }
    }
    for i in 0..n as usize {
        // SAFETY: `n` asks.
        let p = unsafe { &*post.add(i) };
        build.post.push((p.InfoType.0, at(p.DestBuffer)?));
    }
    Ok(Cmd::BuildRays { build })
}

/// The command of a copy call, or why it cannot be kept.
pub(super) fn copy(r: &Recorder, dest: u64, source: u64, mode: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE) -> Result<Cmd, &'static str> {
    if !matches!(mode, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT) {
        return Err("a structure copy that neither clones nor compacts");
    }
    match (known(r, dest), known(r, source)) {
        (Some(dest), Some(source)) => Ok(Cmd::CopyRays { dest, source, mode: mode.0 }),
        _ => Err("a structure copy names an address in no buffer seen made"),
    }
}

/// The structures that stand, written to `structures.bin` in serialized form. The drawing queue stands still (the
/// capture's first submission): the card has built all that is in `standing`.
pub(super) fn serialize(r: &Recorder, worker: &mut Worker, folder: &Path) -> Result<Vec<RayStructure>, Fault> {
    let device: ID3D12Device = worker.device.clone();
    // (address, buffer, offset, top) of those whose buffer lives.
    let mut all: Vec<(u64, u32, u64, bool)> = Vec::new();
    let mut nowhere = false;
    {
        let standing = lock(&r.standing);
        let held = lock(&r.held);
        let resources = read(&r.resources);
        for (&va, &(_, top)) in &standing.0 {
            let Va::At { res, offset } = r.va(va) else {
                nowhere = true;
                continue;
            };
            // A buffer on its way out (gone from the map, or not taken hold of at the capture's start) has no holder
            // left: nothing the frame runs can trace what lies in it.
            let Some(buffer) = resources.get(&res) else { continue };
            if buffer.made_in as u32 != STRUCTURES {
                nowhere = true;
            } else if held.contains_key(&res) {
                all.push((va, res, offset, top));
            }
        }
    }
    if nowhere {
        refuse(r, "structures stand where no buffer of structures was seen made");
    }
    if all.is_empty() {
        return Ok(Vec::new());
    }
    // Each one's serialized size.
    let sizes = {
        let bytes = all.len() as u64 * 16;
        let (info, _) = gpu::buffer(&device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        let (back, data) = gpu::buffer(&device, D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_FLAG_NONE)?;
        let addresses: Vec<u64> = all.iter().map(|s| s.0).collect();
        let mut failed = Ok(());
        worker.run(|list| {
            let l4 = match list.cast::<ID3D12GraphicsCommandList4>() {
                Ok(l) => l,
                Err(e) => return failed = Err(e),
            };
            // SAFETY: an open list of ours; the structures' buffers are held; the answers fit the buffer.
            unsafe {
                list.ResourceBarrier(&[global_uav(), gpu::transition(&info, ALL, COMMON, UNORDERED_ACCESS)]);
                l4.EmitRaytracingAccelerationStructurePostbuildInfo(
                    &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                        DestBuffer: info.GetGPUVirtualAddress(),
                        InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_SERIALIZATION,
                    },
                    &addresses,
                );
                list.ResourceBarrier(&[gpu::transition(&info, ALL, UNORDERED_ACCESS, COPY_SOURCE)]);
                list.CopyBufferRegion(&back, 0, &info, 0, bytes);
            }
        })?;
        failed?;
        // SAFETY: the mapping of two qwords a structure; the copy into it has run.
        unsafe { std::slice::from_raw_parts(data.cast::<[u64; 2]>(), all.len()) }.to_vec()
    };
    let file = File::create(folder.join("structures.bin"))?;
    let mut out = Vec::with_capacity(all.len());
    let (mut at, mut first) = (0u64, 0);
    while first < all.len() {
        // As many as the batch holds, one at least.
        let (mut used, mut next, mut places) = (0u64, first, Vec::new());
        while next < all.len() {
            let size = sizes[next][0].next_multiple_of(u64::from(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT));
            if sizes[next][0] < HEADER as u64 || size > BATCH {
                refuse(r, "a structure's serialized size cannot be kept");
                return Ok(Vec::new());
            }
            if used + size > BATCH {
                break;
            }
            places.push(used);
            used += size;
            next += 1;
        }
        memory_for(used, "serialized structures")?;
        let (into, _) = gpu::buffer(&device, D3D12_HEAP_TYPE_DEFAULT, used, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
        let (back, data) = gpu::buffer(&device, D3D12_HEAP_TYPE_READBACK, used, D3D12_RESOURCE_FLAG_NONE)?;
        let mut failed = Ok(());
        worker.run(|list| {
            let l4 = match list.cast::<ID3D12GraphicsCommandList4>() {
                Ok(l) => l,
                Err(e) => return failed = Err(e),
            };
            // SAFETY: as above; each structure's serialized bytes have their own range of `into`.
            unsafe {
                list.ResourceBarrier(&[global_uav(), gpu::transition(&into, ALL, COMMON, UNORDERED_ACCESS)]);
                for (place, structure) in places.iter().zip(&all[first..next]) {
                    l4.CopyRaytracingAccelerationStructure(
                        into.GetGPUVirtualAddress() + place,
                        structure.0,
                        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_SERIALIZE,
                    );
                }
                list.ResourceBarrier(&[gpu::transition(&into, ALL, UNORDERED_ACCESS, COPY_SOURCE)]);
                list.CopyBufferRegion(&back, 0, &into, 0, used);
            }
        })?;
        failed?;
        for (k, &(_, res, offset, top)) in all[first..next].iter().enumerate() {
            // SAFETY: the structure's range of the mapping; the copy has run.
            let bytes = unsafe { std::slice::from_raw_parts(data.add(places[k] as usize), sizes[first + k][0] as usize) };
            write_all(&file, bytes, at)?;
            out.push(RayStructure { res, offset, top, at, len: bytes.len() as u64 });
            at += bytes.len() as u64;
        }
        first = next;
    }
    Ok(out)
}

fn write_all(file: &File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        let n = file.seek_write(bytes, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
        at += n as u64;
    }
    Ok(())
}

/// Everything written before is done with.
pub(super) fn global_uav() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    }
}

/// The card addresses of a capture's structure buffers, as recorded and as a replay has them.
#[derive(Default)]
pub(super) struct Moved(BTreeMap<u64, (u64, u64)>);

impl Moved {
    /// The buffer that was at `old` (`size` bytes) is at `new`.
    pub(super) fn add(&mut self, old: u64, size: u64, new: u64) {
        self.0.insert(old, (size, new));
    }

    /// Where a recorded address is now, `None` for one in no structure buffer.
    pub(super) fn to(&self, old: u64) -> Option<u64> {
        let (&at, &(size, new)) = self.0.range(..=old).next_back()?;
        (old - at < size).then(|| new + (old - at))
    }
}

/// The words of upload memory the lists say hold structure addresses, by buffer: offset and the recorded value.
pub(super) fn address_words(commands: &[Vec<Cmd>]) -> HashMap<u32, Vec<(u64, u64)>> {
    let mut out: HashMap<u32, Vec<(u64, u64)>> = HashMap::new();
    for c in commands.iter().flatten() {
        if let Cmd::Addresses { at: Va::At { res, offset }, stride, values } = c
            && *res != NONE
        {
            out.entry(*res).or_default().extend(
                values.iter().enumerate().filter(|(_, v)| **v != 0).map(|(i, v)| (offset + i as u64 * u64::from(*stride), *v)),
            );
        }
    }
    for words in out.values_mut() {
        words.sort_unstable();
        words.dedup();
    }
    out
}

/// Writes the replay's addresses over the recorded ones in `bytes`, which go to `from` of a buffer whose words with
/// addresses are `words`. A word is changed only where the bytes are the recorded ones (upload memory is used again for
/// other things), and also where `bytes` hold only a part of it.
pub(super) fn patch(words: &[(u64, u64)], moved: &Moved, from: u64, bytes: &mut [u8]) {
    let to = from + bytes.len() as u64;
    let first = words.partition_point(|w| w.0 + 8 <= from);
    // All are compared with the bytes as recorded before any is written: an offset used again has several recorded
    // values, and the replay's address of one may be the recorded value of another.
    let mut found = Vec::new();
    for values in words[first..].chunk_by(|a, b| a.0 == b.0).take_while(|values| values[0].0 < to) {
        let at = values[0].0;
        let (lo, hi) = (at.max(from), (at + 8).min(to));
        let here = (lo - from) as usize..(hi - from) as usize;
        let part = (lo - at) as usize..(hi - at) as usize;
        let new = values.iter().find_map(|&(_, old)| {
            (bytes[here.clone()] == old.to_le_bytes()[part.clone()]).then(|| moved.to(old)).flatten()
        });
        if let Some(new) = new {
            found.push((here, part, new.to_le_bytes()));
        }
    }
    for (here, part, new) in found {
        bytes[here].copy_from_slice(&new[part]);
    }
}

/// The build flag of an update.
pub(super) const UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;

/// Records the build of a capture, `va` giving the replay's addresses.
///
/// # Safety
/// An open list; the addresses are of live buffers that hold what the build names.
pub(super) unsafe fn issue_build(list: &ID3D12GraphicsCommandList, b: &RayBuild, va: impl Fn(&Va) -> u64) -> Hr<()> {
    let l4: ID3D12GraphicsCommandList4 = list.cast()?;
    let geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC> = b
        .geometries
        .iter()
        .map(|g| D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAGS(g.flags),
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: va(&g.transform),
                    IndexFormat: DXGI_FORMAT(g.index_format),
                    VertexFormat: DXGI_FORMAT(g.vertex_format),
                    IndexCount: g.index_count,
                    VertexCount: g.vertex_count,
                    IndexBuffer: va(&g.index),
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: va(&g.vertex), StrideInBytes: g.stride },
                },
            },
        })
        .collect();
    let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
        DestAccelerationStructureData: va(&b.dest),
        Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: if b.top {
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL
            } else {
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL
            },
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(b.flags as i32),
            NumDescs: b.count,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: if b.top {
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: va(&b.instances) }
            } else {
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geometries.as_ptr() }
            },
        },
        SourceAccelerationStructureData: va(&b.source),
        ScratchAccelerationStructureData: va(&b.scratch),
    };
    let post: Vec<D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC> = b
        .post
        .iter()
        .map(|(kind, at)| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
            DestBuffer: va(at),
            InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_TYPE(*kind),
        })
        .collect();
    // SAFETY: the caller's; the descriptions live through the call.
    unsafe { l4.BuildRaytracingAccelerationStructure(&desc, (!post.is_empty()).then_some(post.as_slice())) };
    Ok(())
}

/// What a replay keeps to put the structures of the frame's start back.
pub(super) struct Restore {
    /// The serialized structures in the card's memory, patched.
    _data: ID3D12Resource,
    /// (destination, source, top), bottom levels first.
    copies: Vec<(u64, u64, bool)>,
    pub(super) bytes: u64,
}

impl Restore {
    /// Reads `structures.bin` for `structures` (with the replay's address of each), points the top levels at the
    /// replay's bottom levels and uploads it. `Err` says why the replay cannot use it. The second answer: for each top
    /// level that names bottom levels the capture has not, its place in `structures` and how many such names (those
    /// instances are inactive).
    pub(super) fn load(
        device: &ID3D12Device,
        worker: &mut Worker,
        folder: &Path,
        structures: &[(RayStructure, u64)],
        moved: &Moved,
    ) -> anyhow::Result<(Restore, Vec<(usize, u64)>)> {
        use anyhow::Context;
        let device5: ID3D12Device5 = device.cast().context("a capture with ray tracing needs a device that has it")?;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a feature structure of its size.
        unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut options).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32,
            )?;
        }
        anyhow::ensure!(options.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0, "a capture with ray tracing needs tier 1.1");
        let file = File::open(folder.join("structures.bin")).context("the capture's structures")?;
        let align = u64::from(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT);
        let places: Vec<u64> = structures
            .iter()
            .scan(0u64, |end, (s, _)| {
                let at = *end;
                *end = (at + s.len).next_multiple_of(align);
                Some(at)
            })
            .collect();
        let bytes = structures.last().zip(places.last()).map_or(0, |((s, _), at)| at + s.len);
        let (upload, map) = gpu::buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_FLAG_NONE)?;
        let mut all = vec![0u8; bytes as usize];
        for ((s, _), at) in structures.iter().zip(&places) {
            let to = &mut all[*at as usize..][..s.len as usize];
            let mut done = 0;
            while done < to.len() {
                let n = file.seek_read(&mut to[done..], s.at + done as u64).context("the capture's structures")?;
                anyhow::ensure!(n > 0, "structures.bin ends too early");
                done += n;
            }
        }
        let bottoms: std::collections::HashSet<u64> =
            structures.iter().filter(|(s, _)| !s.top).map(|(_, va)| *va).collect();
        let mut holes = Vec::new();
        for (i, ((s, _), at)) in structures.iter().zip(&places).enumerate() {
            let blob = &mut all[*at as usize..][..s.len as usize];
            anyhow::ensure!(blob.len() >= HEADER, "a serialized structure shorter than its header");
            let mut id = D3D12_SERIALIZED_DATA_DRIVER_MATCHING_IDENTIFIER::default();
            // SAFETY: the header starts with the 32 bytes of the identifier, plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), (&raw mut id).cast(), size_of::<D3D12_SERIALIZED_DATA_DRIVER_MATCHING_IDENTIFIER>());
                anyhow::ensure!(
                    device5.CheckDriverMatchingIdentifier(D3D12_SERIALIZED_DATA_RAYTRACING_ACCELERATION_STRUCTURE, &id)
                        == D3D12_DRIVER_MATCHING_IDENTIFIER_COMPATIBLE_WITH_DEVICE,
                    "the capture's structures are another driver's: record the frame again with this one"
                );
            }
            let n = u64::from_le_bytes(blob[48..HEADER].try_into()?) as usize;
            anyhow::ensure!(n <= (blob.len() - HEADER) / 8, "a serialized structure with more pointers than bytes");
            let mut gone = 0;
            for pointer in blob[HEADER..HEADER + n * 8].as_chunks_mut::<8>().0 {
                let old = u64::from_le_bytes(*pointer);
                if old == 0 {
                    continue;
                }
                let new = moved.to(old).filter(|va| bottoms.contains(va));
                gone += u64::from(new.is_none());
                *pointer = new.unwrap_or(0).to_le_bytes();
            }
            if gone > 0 {
                holes.push((i, gone));
            }
        }
        // SAFETY: the upload buffer's mapping of `bytes`.
        unsafe { std::ptr::copy_nonoverlapping(all.as_ptr(), map, all.len()) };
        let (data, _) = gpu::buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE)?;
        // SAFETY: an open list; two buffers of ours of `bytes`.
        worker.run(|list| unsafe { list.CopyBufferRegion(&data, 0, &upload, 0, bytes) })?;
        // SAFETY: a live buffer. It decays to the common state, from which a read promotes it.
        let base = unsafe { data.GetGPUVirtualAddress() };
        let mut copies: Vec<(u64, u64, bool)> =
            structures.iter().zip(&places).map(|((s, va), at)| (*va, base + at, s.top)).collect();
        copies.sort_by_key(|c| c.2);
        Ok((Restore { _data: data, copies, bytes }, holes))
    }

    /// Deserializes all of them: the bottom levels, then the top levels over them.
    pub(super) fn run(&self, worker: &mut Worker) -> Hr<()> {
        let mut failed = Ok(());
        worker.run(|list| {
            let l4 = match list.cast::<ID3D12GraphicsCommandList4>() {
                Ok(l) => l,
                Err(e) => return failed = Err(e),
            };
            // SAFETY: an open list; every destination has its structure's room in a buffer in the structures' state.
            unsafe {
                list.ResourceBarrier(&[global_uav()]);
                let mut top = false;
                for &(to, from, is_top) in &self.copies {
                    if is_top != top {
                        top = is_top;
                        list.ResourceBarrier(&[global_uav()]);
                    }
                    l4.CopyRaytracingAccelerationStructure(to, from, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_DESERIALIZE);
                }
                list.ResourceBarrier(&[global_uav()]);
            }
        })?;
        failed
    }
}
