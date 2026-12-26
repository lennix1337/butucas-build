//! Host ray-tracing structures, the only ones the title's structures are made as.
//!
//! The title builds its structures through `XboxBvhBuilder.dll` ([`crate::bvh`] hooks the
//! calls). The DLL's prebuild, build, rehydrate and copy are not called: the prebuild is
//! answered with the host device's, and each other call is recorded on the host list of the
//! title's list as host D3D12 work in its place:
//!
//! - **prebuild** ([`prebuild`]): the host's sizes of the same inputs, translated as the build
//!   translates them ([`header`], [`describe`]: levels, counts, formats, flags, which buffers
//!   are present; no buffer is read, as D3D12's prebuild reads none). Every size the title has
//!   for a structure and its scratch comes from this call, so its arena, budget and caps count
//!   the host's bytes. Inputs the layer does not build by their description (procedural, a
//!   format or layout it does not take) are answered 0, the title's own word for no
//!   structure: it allocates and builds nothing for them;
//! - **build**: a bottom level from the call's geometry descriptions (vertex and index
//!   buffers from their host copies, each geometry's 3x4 transform as the title's bytes at the
//!   call ([`Job::transforms`]); the console's packed index format 53, as 16-bit indices, and
//!   its quantised vertex format 16 decoded by passes of ours first), a top level from its
//!   instance descriptions with every prebuilt bottom level's title address replaced by its
//!   host structure's (a pass of ours; an instance naming no host structure gets mask 0 and no
//!   structure, and is counted). An update needs the structure it updates; without one it is
//!   a full build, counted. Its scratch is a buffer of the layer's own
//!   ([`Scratch`]);
//! - **rehydrate**: a full build from the call's geometry descriptions (the build does not
//!   read the dehydrated bytes; diagnostics builds count their leaves' opaque bits), with
//!   the same scratch;
//! - **copy**: a clone of the source's host structure, or a compaction of it (below).
//!
//! **The title's structure memory is the layer's buffers.** Every block of it the title asks
//! for (`xmem_alloc_wc_256_or_break`: its arena's block, each top level's, the cube's and the
//! quad's) is a host buffer in the structures' state (reserved, below), and the title is
//! given its card address ([`block`]); the title's own allocator hands out ranges of the
//! arena's block as offsets from that address. So a structure the title allocates is named
//! by its card address: a build's or a copy's destination is used as it is, inside the block
//! it lies in, and an update is in place. A build or copy is refused, and counted, when the host's size is
//! larger than the range the title gave it (the arena's size entry for a range it handed out,
//! the block's size for a block) or when the address is in no such range ([`range_at`]). The
//! title's free (`xmem_free_bvh`, [`freed`]) of an arena range ends the layer's record of the
//! structure there and lets the arena have it back; of a block, releases the buffer once the
//! submissions in flight have run, and every record in it ends. The title's order (the fills
//! it waits before a free, its barriers) keeps a range from being written while a list that
//! reads what was there may run, as on the console.
//!
//! **Prebuilt structures** (a rehydrate's: the console builder's output inside a drawable's
//! streamed resource) are the one kind named by a title address, an address of streamed
//! memory. Each lies in a range on 256 bytes of a buffer of the layer's that several share
//! ([`Slab`], [`Lease`]); a rehydrate at a mapped address builds into the same range when it
//! is large enough, else into a new one. One ends when the streamed memory its address lies
//! in is taken back ([`released`]), as on the console, where it is bytes of that memory; its
//! range is free again once no top level built while it was alive can name it ([`Lease`]).
//! No buffer of the layer's that holds structures has a card range that meets streamed
//! memory's address range ([`structure_buffer`]), so a name is one kind or the other.
//!
//! The layer's record of a structure ([`Structure`], [`MAP`], by its name) says what it built
//! there: its level and flags (an update and a compaction need them), where the card writes
//! its compacted size, its copy of positions, and the buffer it lies in (held by the lists that
//! use it). Lifetime: a buffer is released only when the title frees it (a block) or its last
//! range goes (a slab), and no top level built from it and no list that used it (until that
//! list is reset) holds it. A top level holds the buffers its bottom levels lie in ([`Holds`]):
//! the arena's block and the slabs.
//!
//! Translated programs that query a structure view (`victory_shader::emit::sites`) are bound
//! the host top level of the view's address ([`structure`]), or an empty top level of ours
//! when none was built there.
//!
//! The title's compacted-size asks are answered from the host structure's own post-build
//! information (emitted into a layer buffer at the build, copied into the title's destination
//! on the same list, which the layer puts back into title memory after the submission), and a
//! compaction copy compacts the host structure to the size in that layer buffer. Without host
//! ray tracing ([`ready`]: no hooks, or a device below tier 1.1) the calls make nothing, the
//! prebuild is the console library's own and the title's memory functions run as they were
//! ([`crate::bvh`]).
//!
//! Each host bottom level also has a copy of its triangles' positions in one pool buffer
//! ([`Range`]), written by a pass of ours ([`TRIANGLES`]) from the inputs its build reads, and
//! each host top level an array of one dword an instance: the pool offset of the copy of the
//! bottom level the instance names, or [`NONE`]. A replacement shader that declares them
//! (`shader_replace`, `positions` in its `.views`) reads both through root UAVs
//! ([`SLOT_POOL`], [`SLOT_INSTANCES`]).
//!
//! **Memory where it is used.** The blocks of the title's structure memory and the positions'
//! pool are named by addresses that must not change, and are used in a small part of their
//! size: each is a reserved buffer whose memory is mapped chunk by chunk where it is used
//! (`crate::sparse`), made whole where that cannot be. What names bytes of one holds the span
//! of those bytes for as long as it does, so a chunk is not unmapped under it: a structure's
//! record ([`Structure`]), the top levels built over it ([`Holds`]), every list that builds into
//! it, copies from or into it, or binds a top level (the list's holds, until its reset), and a
//! view-heap slot that shows a top level ([`Shown`]); a range of the pool, which its holders
//! hold ([`Range`]). A list recorded before a fill's builds and run behind them traces
//! structures it holds no span of ([`structure`] binds the record of the build before): such a
//! list is of the frame of that fill, and the title gives a structure's memory back two fills
//! after its last request at the earliest,
//! so by then it has been submitted, and an unmapping goes behind everything
//! submitted. A chunk mapped again holds anything: every taker writes its bytes before anything
//! reads them (a build, a structure copy, the passes that write a copy of positions or an
//! instance array).
//!
//! This file keeps the head above, the publication hooks and the two small
//! test modules; the code is in child modules, one responsibility each:
//! `pool`, `counters`, `structures`, `blocks`, `shown`, `calls`,
//! `describe`, `record`, `passes` and `census` (each file's head says what
//! it holds).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[path = "rt_publication.rs"]
mod publication;
pub(crate) use publication::{CopyObservation, observe_copy, register_buffer, retire_buffer};
pub use publication::{CopyWitness, copy_witness_status, take_copy_witness};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR, s};

use crate::host::{HostList, host, transition};
use crate::sparse::{Class, Span, Sparse};

mod pool;
mod hardware;
mod counters;
mod structures;
mod blocks;
mod shown;
mod calls;
mod describe;
mod record;
mod spare;
mod passes;
mod census;
mod instance_index;
mod marks;
mod prebuild_cache;
pub(crate) use pool::*;
use counters::*;
pub(crate) use structures::*;
pub(crate) use blocks::*;
pub(crate) use shown::*;
pub(crate) use calls::*;
pub(crate) use describe::*;
use record::*;
use passes::*;
pub(crate) use census::*;
#[cfg(feature = "diagnostics")]
pub(crate) use passes::instance_pass;

/// The sweep's look at the spare buffers of builds ([`spare`]).
pub(crate) use spare::trim as trim_spares;

#[cfg(test)]
mod indexed_tables_tests {
    use super::next_indexed;

    #[test]
    fn cursor_matches_linear_lookup_for_sparse_job_indices() {
        for jobs in 0..=64 {
            for step in 1..=9 {
                let tables: Vec<_> = (0..jobs).filter(|k| k % step == step - 1).map(|k| (k, k * 3)).collect();
                let mut cursor = 0;
                for k in 0..jobs + 2 {
                    assert_eq!(next_indexed(&tables, &mut cursor, k, |t| t.0), tables.iter().find(|t| t.0 == k));
                }
                assert_eq!(cursor, tables.len());
            }
        }
        // A consumer can skip jobs, including ones that did have tables.
        let tables = [(1, 10), (2, 20), (5, 50), (7, 70)];
        let mut cursor = 0;
        for k in [0, 2, 4, 7, 10] {
            assert_eq!(next_indexed(&tables, &mut cursor, k, |t| t.0), tables.iter().find(|t| t.0 == k));
        }
    }
}

// Isolated real DXR fixture; does not enable the title's native interposition.
#[cfg(all(test, feature = "diagnostics"))]
#[allow(clippy::undocumented_unsafe_blocks)]
mod rt_gpu_receipt_tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const QUERY: &str = r#"
RaytracingAccelerationStructure scene : register(t0);
RWByteAddressBuffer result : register(u0);
[RootSignature("SRV(t0), UAV(u0)")]
[numthreads(4,1,1)]
void main(uint3 thread : SV_DispatchThreadID) {
    uint id = thread.x;
    float2 points[4] = {float2(.2,.2), float2(.8,.6), float2(2.2,.2), float2(2.8,.6)};
    RayDesc ray;
    ray.Origin = float3(points[id], 0);
    ray.Direction = float3(0,0,1);
    ray.TMin = 0.01;
    ray.TMax = 10;
    RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 255, ray);
    while(q.Proceed()) {}
    bool hit = q.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
    result.Store2(id * 8, uint2(hit ? 1 : 0, hit ? asuint(q.CommittedRayT()) : 0));
}
"#;

    fn upload_words(h: &crate::host::Host, words: &[u32]) -> ID3D12Resource {
        let bytes = std::mem::size_of_val(words);
        let (resource, data) = h.upload_buffer(bytes as u64).unwrap();
        // SAFETY: fresh upload allocation, exact byte count, no GPU use yet.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), data, bytes) };
        resource
    }

    fn wait(fence: &ID3D12Fence) {
        // SAFETY: a live private fence and event; a timeout is a test failure.
        unsafe {
            let event = CreateEventW(None, false, false, None).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            let done = WaitForSingleObject(event, 10_000);
            CloseHandle(event).unwrap();
            assert_eq!(done, WAIT_OBJECT_0);
            assert_eq!(fence.GetCompletedValue(), 1, "not device removal or a later value");
        }
    }

    fn submit(h: &crate::host::Host, list: &HostList, post: Option<&Arc<PostBuild>>, block: bool) {
        list.close();
        // SAFETY: fresh test-only fences and a live direct queue/list. The
        // CPU signals only the artificial blocker, never the receipt fence.
        unsafe {
            let gate: ID3D12Fence = h.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let end: ID3D12Fence = h.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            if block {
                h.queue().Wait(&gate, 1).unwrap();
            }
            if let Some(p) = post {
                p.reserve();
            }
            h.queue().ExecuteCommandLists(&[Some(list.list.cast::<ID3D12CommandList>().unwrap())]);
            if let Some(p) = post {
                issue_post_builds(&h.device, h.queue(), std::slice::from_ref(p));
            }
            // Collect observations before releasing the queue, but assert
            // only after release so a failed assertion cannot strand it.
            let before_land = post.is_none_or(|p| p.completed_size(0).is_none());
            let blocked = !block || post.is_some_and(|p| {
                let r = p.receipt.lock().unwrap();
                r.state == PostState::Issued && r.fence.as_ref().is_some_and(|f| f.GetCompletedValue() == 0)
            });
            if block {
                gate.Signal(1).unwrap();
            }
            h.queue().Signal(&end, 1).unwrap();
            wait(&end);
            assert!(before_land && blocked);
            if let Some(p) = post {
                assert!(p.completed_size(0).is_none(), "GPU completion alone is not host landing");
                let private = p.receipt.lock().unwrap().fence.clone().expect("issued private receipt");
                assert_ne!(private.as_raw(), end.as_raw());
                assert_eq!(private.GetCompletedValue(), 1);
                p.land();
                assert_eq!(p.completed_size(1), Some(0), "unused qword stays zero");
                assert_eq!(p.completed_size(2), None, "outside allocation");
            }
        }
        assert_eq!(h.log_messages(), None, "DXR debug-layer errors");
    }

    #[test]
    #[ignore = "isolated D3D12 hardware decode differential; VICTORY_D3D12_DEBUG=1, VICTORY_RESIDENT_ASYNC=0"]
    fn packed_index_decode_bounds_gpu() {
        assert!(!crate::asked_for!("VICTORY_RESIDENT_ASYNC"));
        let h = host().expect("host GPU");
        let _debug = h.device.cast::<ID3D12InfoQueue>().expect("enable D3D12 debug layer");
        let decode = pass(&h.device, "test packed indices", DECODE, &DECODE_ROOT).expect("decode PSO");
        // A four-byte bias, one block, two triangle words, and six u16 indices.
        let valid = [0xcccccccc, 1, 2, 0, 0, 0, 0, 0,
            1 << 7 | 2 << 14, 3 | 4 << 7 | 5 << 14,
            2 | 3 << 16, 4 | 5 << 16, 6 | 7 << 16];
        let run = |words: &[u32], bytes: u32, vertices: u32, swap: bool| -> [u32; 3] {
            let input = upload_words(h, words);
            let (out, data) = h.shared_buffer(256).unwrap();
            let list = h.new_list().unwrap();
            // SAFETY: independent test buffers and open direct list, held until submit waits.
            unsafe {
                std::ptr::write_bytes(data, 0xcc, 12);
                list.list.ResourceBarrier(&[transition(&out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                decode.bind(&list);
                let constants = [2u32, u32::from(swap), 4, vertices, bytes];
                list.list.SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                list.list.SetComputeRootShaderResourceView(1, input.GetGPUVirtualAddress());
                list.list.SetComputeRootUnorderedAccessView(2, out.GetGPUVirtualAddress());
                list.list.Dispatch(1, 1, 1);
                list.list.ResourceBarrier(&[uav_barrier()]);
            }
            submit(h, &list, None, false);
            // SAFETY: submit completed the exact fence; twelve mapped output bytes.
            std::array::from_fn(|i| unsafe { data.cast::<u32>().add(i).read_volatile() })
        };
        assert_eq!(run(&valid, 48, 8, false), [2 | 3 << 16, 4 | 5 << 16, 6 | 7 << 16]);
        assert_eq!(run(&valid, 48, 8, true), [4 | 3 << 16, 2 | 7 << 16, 6 | 5 << 16]);
        assert_eq!(run(&valid, 48, 5, false), [2 | 3 << 16, 4, 0]);
        assert_eq!(run(&valid, 8, 8, false), [0; 3]);
        assert_eq!(run(&valid, 40, 8, false), [0; 3]);
        let mut malformed = valid;
        malformed[8] |= 1 << 21; // block index beyond the header's one block
        assert_eq!(run(&malformed, 48, 8, false), [0, 5 << 16, 6 | 7 << 16]);
        malformed = valid;
        malformed[2] = u32::MAX; // word count would overflow byte arithmetic
        assert_eq!(run(&malformed, 48, 8, false), [0; 3]);
        malformed = valid;
        malformed[8] |= 127; // one corner beyond the retained index stream
        assert_eq!(run(&malformed, 48, 8, false), [0, 5 << 16, 6 | 7 << 16]);
    }

    fn triangle(h: &crate::host::Host, x: f32, z: f32) -> (ID3D12Resource, D3D12_RAYTRACING_GEOMETRY_DESC) {
        let vertices = [x, 0., z, x + 1., 0., z, x, 1., z];
        let upload = upload_words(h, &vertices.map(f32::to_bits));
        let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    VertexCount: 3,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: unsafe { upload.GetGPUVirtualAddress() },
                        StrideInBytes: 12,
                    },
                    ..Default::default()
                },
            },
        };
        (upload, geometry)
    }

    fn sizes(d: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
        let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe { d.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
        assert!(info.ResultDataMaxSizeInBytes > 0);
        info
    }

    fn as_buffer(bytes: u64) -> ID3D12Resource {
        buffer(bytes, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE, "test DXR structure").unwrap()
    }

    fn record_build(list: &HostList, inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS, dest: &ID3D12Resource, scratch: &ID3D12Resource, update: bool, post: Option<&Arc<PostBuild>>) {
        let l4 = list.list.cast::<ID3D12GraphicsCommandList4>().unwrap();
        // SAFETY: open direct list, valid input descriptions, resources held
        // by the fixture through the exact fence; one qword written to slot 0.
        unsafe {
            if let Some(p) = post {
                l4.ResourceBarrier(&[transition(&p.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            }
            let gpu = dest.GetGPUVirtualAddress();
            let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: gpu,
                Inputs: inputs,
                SourceAccelerationStructureData: if update { gpu } else { 0 },
                ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
            };
            let query = post.map(|p| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: p.resource.GetGPUVirtualAddress(),
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
            });
            l4.BuildRaytracingAccelerationStructure(&desc, query.as_ref().map(std::slice::from_ref));
            l4.ResourceBarrier(&[uav_barrier()]);
        }
    }

    fn check_rays(h: &crate::host::Host, d: &ID3D12Device5, root: &ID3D12RootSignature, pso: &ID3D12PipelineState, blas: &ID3D12Resource, x: f32, z: f32) {
        // D3D12_INSTANCE_DESC's fixed 64-byte ABI: identity 3x4, instance
        // mask 255, contribution/flags zero, exact BLAS GPU address.
        let gpu = unsafe { blas.GetGPUVirtualAddress() };
        let one = 1f32.to_bits();
        let instances = upload_words(h, &[one,0,0,0, 0,one,0,0, 0,0,one,0, 0xff00_0000,0,gpu as u32,(gpu >> 32) as u32]);
        let inputs = host_inputs(true, 0, 1, &[], unsafe { instances.GetGPUVirtualAddress() });
        let info = sizes(d, &inputs);
        let top = as_buffer(info.ResultDataMaxSizeInBytes);
        let scratch = buffer(info.ScratchDataSizeInBytes, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "test TLAS scratch").unwrap();
        let (result, data) = h.shared_buffer(32).unwrap();
        let list = h.new_list().unwrap();
        record_build(&list, inputs, &top, &scratch, false, None);
        unsafe {
            std::ptr::write_bytes(data, 0xcc, 32);
            list.list.ResourceBarrier(&[transition(&result, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.list.SetComputeRootSignature(root);
            list.list.SetPipelineState(pso);
            list.list.SetComputeRootShaderResourceView(0, top.GetGPUVirtualAddress());
            list.list.SetComputeRootUnorderedAccessView(1, result.GetGPUVirtualAddress());
            list.list.Dispatch(1, 1, 1);
            list.list.ResourceBarrier(&[uav_barrier()]);
        }
        submit(h, &list, None, false);
        // Independent CPU intersection for a +Z ray and the explicit
        // right triangle in XY: barycentric interior and distance z.
        for (i, (px, py)) in [(0.2,0.2), (0.8,0.6), (2.2,0.2), (2.8,0.6)].into_iter().enumerate() {
            let u = px - x;
            let hit = u >= 0. && py >= 0. && u + py <= 1. && (0.01..=10.).contains(&z);
            let actual = unsafe { data.cast::<u32>().add(i * 2).read_volatile() };
            let t = unsafe { data.cast::<u32>().add(i * 2 + 1).read_volatile() };
            assert_eq!(actual, u32::from(hit), "ray {i}, triangle x={x}, z={z}");
            if hit {
                assert!((f32::from_bits(t) - z).abs() <= 1e-5, "ray {i} distance");
            } else {
                assert_eq!(t, 0);
            }
        }
    }

    #[test]
    #[ignore = "isolated D3D12 hardware differential; VICTORY_D3D12_DEBUG=1, VICTORY_RESIDENT_ASYNC=0, VICTORY_RT_HOST=0, PC dxc.exe"]
    fn private_postbuild_compact_update_rebuild_gpu() {
        assert!(!crate::bvh::on(), "do not enable title native RT");
        assert!(!crate::asked_for!("VICTORY_RESIDENT_ASYNC"));
        let h = host().expect("host GPU");
        let _debug = h.device.cast::<ID3D12InfoQueue>().expect("enable D3D12 debug layer");
        let d = h.device.cast::<ID3D12Device5>().expect("DXR device interface");
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        unsafe { h.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut options).cast(), size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32).unwrap() };
        if options.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            eprintln!("SKIP: DXR tier 1.1 required for inline queries");
            return;
        }
        let dxc = std::env::var_os("VICTORY_PC_DXC").map(std::path::PathBuf::from)
            .or_else(|| victory_shader::emit::validator::Validator::default_path().map(|p| p.with_file_name("dxc.exe")))
            .expect("PC dxc.exe path");
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("query.hlsl");
        let out = dir.path().join("query.dxil");
        std::fs::write(&source, QUERY).unwrap();
        assert!(std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_5", "-E", "main", "-Fo"]).arg(&out).arg(&source).status().unwrap().success());
        let code = std::fs::read(out).unwrap();
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = h.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = h.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).unwrap();
            (root, pso)
        };
        let flags = (D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION).0 as u32;
        let (_vertices, geom) = triangle(h, 0., 2.);
        let geoms = [geom];
        let inputs = host_inputs(false, flags, 1, &geoms, 0);
        let info = sizes(&d, &inputs);
        let original = as_buffer(info.ResultDataMaxSizeInBytes);
        let scratch = buffer(info.ScratchDataSizeInBytes.max(info.UpdateScratchDataSizeInBytes), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "test BLAS scratch").unwrap();
        let post = post_build(2).unwrap();
        let list = h.new_list().unwrap();
        record_build(&list, inputs, &original, &scratch, false, Some(&post));
        submit(h, &list, Some(&post), true);
        let bytes = post.completed_size(0).expect("exact landed size");
        assert!(bytes > 0 && bytes <= info.ResultDataMaxSizeInBytes);
        eprintln!("DXR compact size: {bytes} bytes (prebuild maximum {})", info.ResultDataMaxSizeInBytes);
        check_rays(h, &d, &root, &pso, &original, 0., 2.);
        let compact = as_buffer(bytes);
        let copy = h.new_list().unwrap();
        let l4 = copy.list.cast::<ID3D12GraphicsCommandList4>().unwrap();
        unsafe {
            l4.CopyRaytracingAccelerationStructure(compact.GetGPUVirtualAddress(), original.GetGPUVirtualAddress(), D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
            l4.ResourceBarrier(&[uav_barrier()]);
        }
        submit(h, &copy, None, false);
        check_rays(h, &d, &root, &pso, &compact, 0., 2.);
        let (_moved, geom) = triangle(h, 2., 3.);
        let moved = [geom];
        let updated = h.new_list().unwrap();
        let update_inputs = host_inputs(false, flags | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32, 1, &moved, 0);
        record_build(&updated, update_inputs, &compact, &scratch, true, None);
        submit(h, &updated, None, false);
        check_rays(h, &d, &root, &pso, &compact, 2., 3.);
        // Native rehydrate reconstructs from geometry, not console packed
        // bytes. Compare a separate fresh rebuild, not an unsupported claim
        // of testing the title DLL or its guest address/slot publication.
        let rebuilt = as_buffer(info.ResultDataMaxSizeInBytes);
        let rehydrate = h.new_list().unwrap();
        let new_post = post_build(2).unwrap();
        record_build(&rehydrate, host_inputs(false, flags, 1, &moved, 0), &rebuilt, &scratch, false, Some(&new_post));
        submit(h, &rehydrate, Some(&new_post), false);
        assert!(new_post.completed_size(0).is_some_and(|n| n > 0 && n <= info.ResultDataMaxSizeInBytes));
        check_rays(h, &d, &root, &pso, &rebuilt, 2., 3.);
        // A nonzero mapped qword or unrelated completed fence cannot certify
        // a producer that never executed. Re-reservation revokes a real one.
        let absent = post_build(1).unwrap();
        unsafe { absent.data.cast::<u64>().write_volatile(bytes) };
        absent.reserve();
        absent.land();
        assert_eq!(absent.completed_size(0), None);
        post.reserve();
        assert_eq!(post.completed_size(0), None);
        post.land();
        assert_eq!(post.completed_size(0), None);
        eprintln!("PASS: private receipt, compacted BLAS, update, fresh rebuild, independent ray oracle");
    }
}
