//! A constructed scene with ray tracing through the recorder and the replay, on the PC's own adapter (skipped without
//! ray tracing tier 1.1 or `dxc.exe`): bottom levels built before the frame, compacted and updated in it, top levels of
//! the layer's own instance pass (whose tables in upload memory hold card addresses) standing at the frame's start and
//! built in it, traced through a root view and through a view in a heap. The replay's results must be the frame's own,
//! byte for byte, after the originals were built over with other triangles: a replay that traced any recorded address
//! would read those.
//!
//! `VICTORY_TEST_D3D_DEBUG=1` runs it under the debug layer.
#![cfg(all(windows, feature = "diagnostics"))]
#![allow(clippy::undocumented_unsafe_blocks)]

use victory_gpu::replay::play::{Options, Player};
use victory_gpu::replay::record::{self, At, Settings};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

const RAYS: u32 = 8;
/// What one trace writes: hit, instance and distance of each ray, through both views.
const TRACE: u64 = RAYS as u64 * 24;

const QUERY: &str = r#"
RaytracingAccelerationStructure by_address : register(t0);
RaytracingAccelerationStructure by_view : register(t1);
RWByteAddressBuffer result : register(u0);
cbuffer C : register(b0) { uint base; };

uint3 trace(RaytracingAccelerationStructure scene, uint ray_index) {
    RayDesc ray;
    ray.Origin = float3(0.25 + 0.5 * ray_index, 0.2, 0);
    ray.Direction = float3(0, 0, 1);
    ray.TMin = 0.01;
    ray.TMax = 100;
    RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 255, ray);
    while (q.Proceed()) {}
    if (q.CommittedStatus() != COMMITTED_TRIANGLE_HIT) return uint3(0, 0, 0);
    return uint3(1, q.CommittedInstanceID(), asuint(q.CommittedRayT()));
}

[RootSignature("RootConstants(num32BitConstants=1, b0), SRV(t0), DescriptorTable(SRV(t1)), UAV(u0)")]
[numthreads(8, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint at = base + id.x * 24;
    result.Store3(at, trace(by_address, id.x));
    result.Store3(at + 12, trace(by_view, id.x));
}
"#;

fn dxc(source: &str) -> Option<Vec<u8>> {
    let kits = std::fs::read_dir("C:/Program Files (x86)/Windows Kits/10/bin").ok()?;
    let exe = kits.flatten().map(|e| e.path().join("x64/dxc.exe")).filter(|p| p.exists()).max()?;
    let dir = tempfile::tempdir().ok()?;
    let (from, to) = (dir.path().join("a.hlsl"), dir.path().join("a.dxil"));
    std::fs::write(&from, source).ok()?;
    let out = std::process::Command::new(exe).args(["-T", "cs_6_5", "-E", "main", "-Fo"]).arg(&to).arg(&from).output().ok()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::read(to).ok()
}

fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, bytes: u64, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let flags = if kind == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    unsafe {
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &desc,
                state,
                None,
                &mut made,
            )
            .unwrap();
    }
    made.unwrap()
}

/// A mapped upload buffer.
struct Upload(ID3D12Resource, *mut u8);

impl Upload {
    fn new(device: &ID3D12Device, bytes: u64) -> Upload {
        let r = buffer(device, D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut data = std::ptr::null_mut();
        unsafe { r.Map(0, None, Some(&mut data)).unwrap() };
        Upload(r, data.cast())
    }
    fn words(&self, at: u64, words: &[u32]) {
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), self.1.add(at as usize), words.len() * 4) };
    }
    fn va(&self) -> u64 {
        va(&self.0)
    }
}

fn va(r: &ID3D12Resource) -> u64 {
    unsafe { r.GetGPUVirtualAddress() }
}

fn uav() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
        ..Default::default()
    }
}

fn moved(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
        ..Default::default()
    }
}

// Structures' places in their buffer.
const STATIC: u64 = 0;
const MOVING: u64 = 1 << 16;
const COMPACT: u64 = 2 << 16;
const COMPACT_NEW: u64 = 3 << 16;
const TOP_OLD: u64 = 4 << 16;
const TOP_NEW: u64 = 5 << 16;
const ROOM: u64 = 1 << 16;
/// Title addresses of prebuilt structures: not card addresses, translated by the table.
const PREBUILT: u64 = 0x100;
const UNBUILT: u64 = 0x200;

struct Scene {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    value: u64,
    lists: Vec<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)>,
    structures: ID3D12Resource,
    scratch: ID3D12Resource,
    vertices: Upload,
    indices: Upload,
    descriptions: Upload,
    tables: Upload,
    instances_out: ID3D12Resource,
    misses: ID3D12Resource,
    array: ID3D12Resource,
    marks: ID3D12Resource,
    result: ID3D12Resource,
    back: (ID3D12Resource, *mut u8),
    heap: ID3D12DescriptorHeap,
    pass: (ID3D12RootSignature, ID3D12PipelineState),
    query: (ID3D12RootSignature, ID3D12PipelineState),
    picture: ID3D12Resource,
    /// The entries of the table: title address, host address.
    table: Vec<(u64, u64)>,
}

impl Scene {
    fn new(device: &ID3D12Device, code: &[u8]) -> Scene {
        let structures = buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            6 * ROOM,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        );
        let result = buffer(device, D3D12_HEAP_TYPE_DEFAULT, 2 * TRACE, D3D12_RESOURCE_STATE_COMMON);
        record::name(&result, "result");
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, 2 * TRACE, D3D12_RESOURCE_STATE_COPY_DEST);
        let mut data = std::ptr::null_mut();
        unsafe { back.Map(0, None, Some(&mut data)).unwrap() };
        let base = va(&structures);
        // Sorted by title address, as the pass searches it.
        let table = vec![
            (PREBUILT, base + STATIC),
            (UNBUILT, base + MOVING),
            (base + MOVING, base + MOVING),
            (base + COMPACT, base + COMPACT),
            (base + COMPACT_NEW, base + COMPACT_NEW),
        ];
        assert!(table.windows(2).all(|w| w[0].0 < w[1].0));
        let heap: ID3D12DescriptorHeap = unsafe {
            device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 4,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap()
        };
        unsafe {
            device.CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_UNKNOWN,
                    ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                            Location: base + TOP_OLD,
                        },
                    },
                }),
                heap.GetCPUDescriptorHandleForHeapStart(),
            );
        }
        let query = unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, code).unwrap();
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
                .unwrap();
            (root, pso)
        };
        let picture = {
            let mut made: Option<ID3D12Resource> = None;
            unsafe {
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: 4,
                            Height: 4,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut made,
                    )
                    .unwrap();
            }
            made.unwrap()
        };
        let queue: ID3D12CommandQueue = unsafe {
            device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap()
        };
        let lists = (0..2)
            .map(|_| unsafe {
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                list.Close().unwrap();
                (allocator, list)
            })
            .collect();
        let device_buffer = |bytes| buffer(device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_STATE_COMMON);
        let scene = Scene {
            device: device.clone(),
            queue,
            fence: unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap() },
            value: 0,
            lists,
            scratch: device_buffer(1 << 20),
            vertices: Upload::new(device, 4096),
            indices: Upload::new(device, 4096),
            descriptions: Upload::new(device, 4096),
            tables: Upload::new(device, 4096),
            instances_out: device_buffer(4096),
            misses: device_buffer(256),
            array: device_buffer(256),
            marks: device_buffer(256),
            result,
            back: (back, data.cast()),
            heap,
            pass: record::instance_pass(device).expect("the layer's instance pass"),
            query,
            picture,
            structures,
            table,
        };
        scene.indices.words(0, &[1 << 16, 2]);
        // The identity, as the static geometry's transform (at 256, on 16 bytes).
        let one = 1f32.to_bits();
        scene.indices.words(256, &[one, 0, 0, 0, 0, one, 0, 0, 0, 0, one, 0]);
        scene.write_tables();
        scene
    }

    /// The table, then the offsets (no copies) and the marks of the pass.
    fn write_tables(&self) {
        let words: Vec<u32> = self
            .table
            .iter()
            .flat_map(|&(k, v)| [k as u32, (k >> 32) as u32, v as u32, (v >> 32) as u32])
            .collect();
        self.tables.words(0, &words);
        let entries = self.table.len();
        self.tables.words(1024, &vec![u32::MAX; entries]);
        // The second entry's structure is not built (its mark's stamp is not there): the pass takes the one that stood
        // before it, the static one, by the address in the mark.
        let mut marks = vec![0u32; 8 * entries];
        let before = self.table[0].1;
        marks[8..16].copy_from_slice(&[1, 7, 2, 9, before as u32, (before >> 32) as u32, u32::MAX, 0]);
        self.tables.words(1024 + 4 * entries as u64, &marks);
    }

    /// One triangle of the geometry at `at`: from (x, 0, z), one wide and high.
    fn triangle(&self, at: u64, x: f32, z: f32) {
        let v = [x, 0., z, x + 1., 0., z, x, 1., z].map(f32::to_bits);
        self.vertices.words(at, &v);
    }

    /// Instance descriptions at `at`: (title address, id, x of the instance).
    fn describe(&self, at: u64, all: &[(u64, u32, f32)]) {
        for (i, &(address, id, x)) in all.iter().enumerate() {
            let one = 1f32.to_bits();
            let words = [
                one, 0, 0, x.to_bits(), 0, one, 0, 0, 0, 0, one, 0, id | 0xff00_0000, 0, address as u32, (address >> 32) as u32,
            ];
            self.descriptions.words(at + 64 * i as u64, &words);
        }
    }

    fn open(&self, i: usize) -> ID3D12GraphicsCommandList {
        let (allocator, list) = &self.lists[i];
        unsafe {
            allocator.Reset().unwrap();
            list.Reset(allocator, None).unwrap();
        }
        list.clone()
    }

    fn send(&mut self, l: &ID3D12GraphicsCommandList) {
        unsafe {
            l.Close().unwrap();
            self.queue.ExecuteCommandLists(&[Some(l.cast::<ID3D12CommandList>().unwrap())]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value).unwrap();
            let event: HANDLE = CreateEventW(None, false, false, None).unwrap();
            self.fence.SetEventOnCompletion(self.value, event).unwrap();
            WaitForSingleObject(event, INFINITE);
            windows::Win32::Foundation::CloseHandle(event).unwrap();
            self.device.GetDeviceRemovedReason().unwrap();
        }
    }

    /// A bottom level of one indexed triangle of the vertices at `vertex`, built (or updated) at `dest`.
    fn bottom(&self, l: &ID3D12GraphicsCommandList, dest: u64, vertex: u64, flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS) {
        let geometry = [D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: self.indices.va() + 256,
                    IndexFormat: DXGI_FORMAT_R16_UINT,
                    VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: 3,
                    VertexCount: 3,
                    IndexBuffer: self.indices.va(),
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: self.vertices.va() + vertex,
                        StrideInBytes: 12,
                    },
                },
            },
        }];
        let update = flags.0 & D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 != 0;
        let at = va(&self.structures) + dest;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: at,
            Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                Flags: flags,
                NumDescs: 1,
                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geometry.as_ptr() },
            },
            SourceAccelerationStructureData: if update { at } else { 0 },
            ScratchAccelerationStructureData: va(&self.scratch),
        };
        unsafe {
            l.cast::<ID3D12GraphicsCommandList4>().unwrap().BuildRaytracingAccelerationStructure(&desc, None);
            l.ResourceBarrier(&[uav()]);
        }
        record::structure(l, at, ROOM, false);
    }

    fn compact(&self, l: &ID3D12GraphicsCommandList, dest: u64) {
        let base = va(&self.structures);
        unsafe {
            l.cast::<ID3D12GraphicsCommandList4>().unwrap().CopyRaytracingAccelerationStructure(
                base + dest,
                base + STATIC,
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
            );
            l.ResourceBarrier(&[uav()]);
        }
        record::structure(l, base + dest, ROOM, false);
    }

    /// The layer's instance pass over `count` descriptions at `at`, then a top level of them at `dest`.
    fn top(&self, l: &ID3D12GraphicsCommandList, at: u64, count: u32, dest: u64) {
        let entries = self.table.len() as u32;
        let (table, offsets) = (self.tables.va(), self.tables.va() + 1024);
        unsafe {
            l.SetComputeRootSignature(&self.pass.0);
            l.SetPipelineState(&self.pass.1);
            let constants = [count, entries, 0u32, 0];
            l.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
            l.SetComputeRootShaderResourceView(1, self.descriptions.va() + at);
            l.SetComputeRootShaderResourceView(2, table);
            l.SetComputeRootShaderResourceView(3, offsets);
            l.SetComputeRootShaderResourceView(4, va(&self.marks));
            l.SetComputeRootUnorderedAccessView(5, va(&self.instances_out));
            l.SetComputeRootUnorderedAccessView(6, va(&self.misses));
            l.SetComputeRootUnorderedAccessView(7, va(&self.array));
            l.ResourceBarrier(&[uav()]);
            l.Dispatch(1, 1, 1);
            l.ResourceBarrier(&[
                uav(),
                moved(&self.instances_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
        }
        record::addresses(l, table + 8, 16, || self.table.iter().map(|e| e.1).collect());
        record::addresses(l, offsets + 4 * u64::from(entries) + 16, 32, || {
            (0..entries).map(|i| if i == 1 { self.table[0].1 } else { 0 }).collect()
        });
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
            NumDescs: count,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: va(&self.instances_out) },
            ..Default::default()
        };
        let dest = va(&self.structures) + dest;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: dest,
            Inputs: inputs,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: va(&self.scratch),
        };
        unsafe {
            l.cast::<ID3D12GraphicsCommandList4>().unwrap().BuildRaytracingAccelerationStructure(&desc, None);
            l.ResourceBarrier(&[
                uav(),
                moved(&self.instances_out, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
        }
        record::structure(l, dest, ROOM, true);
    }

    fn trace(&self, l: &ID3D12GraphicsCommandList, top: u64, base: u32) {
        unsafe {
            l.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            l.SetComputeRootSignature(&self.query.0);
            l.SetPipelineState(&self.query.1);
            l.SetComputeRoot32BitConstant(0, base, 0);
            l.SetComputeRootShaderResourceView(1, va(&self.structures) + top);
            l.SetComputeRootDescriptorTable(2, self.heap.GetGPUDescriptorHandleForHeapStart());
            l.SetComputeRootUnorderedAccessView(3, va(&self.result));
            l.Dispatch(1, 1, 1);
            l.ResourceBarrier(&[uav()]);
        }
    }

    /// The structures that stand before any frame.
    fn setup(&mut self) {
        let base = va(&self.structures);
        self.triangle(0, 0., 2.);
        self.triangle(64, 2., 3.);
        self.describe(0, &[(PREBUILT, 0, 0.), (base + COMPACT, 2, 1.), (UNBUILT, 3, 3.)]);
        let l = self.open(0);
        unsafe {
            // The stamp the pass finds for the structure that stood before.
            l.cast::<ID3D12GraphicsCommandList2>().unwrap().WriteBufferImmediate(
                1,
                &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: va(&self.marks) + 8, Value: 9 },
                None,
            );
        }
        let flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION;
        self.bottom(&l, STATIC, 0, flags);
        self.bottom(&l, MOVING, 64, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE);
        self.compact(&l, COMPACT);
        self.compact(&l, COMPACT_NEW);
        self.top(&l, 0, 3, TOP_OLD);
        self.send(&l);
    }

    /// A frame: the standing top level is traced, the CPU moves the moving triangle between the two lists, the second
    /// compacts again, updates, builds a top level and traces it.
    fn frame(&mut self, n: u32) -> Vec<u8> {
        let base = va(&self.structures);
        self.describe(1024, &[(PREBUILT, 0, 0.), (base + MOVING, 1, 0.), (base + COMPACT_NEW, 2, 1.), (UNBUILT, 3, 3.)]);
        let l = self.open(0);
        self.trace(&l, TOP_OLD, 0);
        self.send(&l);
        self.triangle(64, 2., 4. + n as f32 * 0.125);
        let l = self.open(1);
        self.compact(&l, COMPACT_NEW);
        let update = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE
            | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE;
        self.bottom(&l, MOVING, 64, update);
        self.top(&l, 1024, 4, TOP_NEW);
        self.trace(&l, TOP_NEW, TRACE as u32);
        unsafe {
            l.ResourceBarrier(&[moved(&self.result, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            l.CopyResource(&self.back.0, &self.result);
        }
        self.send(&l);
        unsafe { std::slice::from_raw_parts(self.back.1, 2 * TRACE as usize).to_vec() }
    }

    /// Other triangles where the recorded ones lay, so that an address of the recording finds those.
    fn spoil(&mut self) {
        self.triangle(0, 100., 2.);
        self.triangle(64, 100., 3.);
        let l = self.open(0);
        let flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION;
        self.bottom(&l, STATIC, 0, flags);
        self.bottom(&l, MOVING, 64, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE);
        self.compact(&l, COMPACT);
        self.compact(&l, COMPACT_NEW);
        self.send(&l);
    }
}

/// (hit, instance) of each ray through the root view of the first and of the second trace.
fn hits(result: &[u8]) -> [Vec<(u32, u32)>; 2] {
    let word = |at: usize| u32::from_le_bytes(result[at..at + 4].try_into().unwrap());
    [0, TRACE as usize].map(|base| (0..RAYS as usize).map(|r| (word(base + r * 24), word(base + r * 24 + 4))).collect())
}

fn errors(device: &ID3D12Device) -> Vec<String> {
    let Ok(queue) = device.cast::<ID3D12InfoQueue>() else { return Vec::new() };
    let mut out = Vec::new();
    unsafe {
        for i in 0..queue.GetNumStoredMessages() {
            let mut n = 0;
            if queue.GetMessage(i, None, &mut n).is_err() {
                continue;
            }
            let mut bytes = vec![0u64; n.div_ceil(8)];
            let message = bytes.as_mut_ptr().cast::<D3D12_MESSAGE>();
            if queue.GetMessage(i, Some(message), &mut n).is_err() {
                continue;
            }
            let m = &*message;
            if m.Severity == D3D12_MESSAGE_SEVERITY_ERROR || m.Severity == D3D12_MESSAGE_SEVERITY_CORRUPTION {
                out.push(String::from_utf8_lossy(std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength)).into_owned());
            }
        }
    }
    out
}

#[test]
fn a_frame_with_ray_tracing_is_recorded_and_replayed() {
    let debug = std::env::var_os("VICTORY_TEST_D3D_DEBUG").is_some();
    let mut device: Option<ID3D12Device> = None;
    unsafe {
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            D3D12GetDebugInterface(&mut layer).unwrap();
            layer.unwrap().EnableDebugLayer();
        }
        let adapter = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByGpuPreference::<IDXGIAdapter>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE))
            .and_then(|a| a.cast::<windows::core::IUnknown>())
            .ok();
        let _ = D3D12CreateDevice(adapter.as_ref(), D3D_FEATURE_LEVEL_12_0, &mut device);
    }
    let Some(device) = device else {
        eprintln!("no adapter: skipped");
        return;
    };
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut options).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32,
            )
            .unwrap();
    }
    if options.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
        eprintln!("no ray tracing tier 1.1: skipped");
        return;
    }
    let Some(code) = dxc(QUERY) else {
        eprintln!("no dxc: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        folder: dir.path().to_owned(),
        at: At::Trigger,
        frames: 1,
        always: false,
        stream: std::env::var_os("VICTORY_RECORD_STREAM").is_some_and(|v| v == "1"),
    };
    let folder = record::start(settings, &device).unwrap();
    let mut scene = Scene::new(&device, &code);
    scene.setup();
    // Frames before the capture: the structures' history is kept while nothing is recorded.
    scene.frame(0);
    record::present(&scene.picture, D3D12_RESOURCE_STATE_COMMON);
    std::fs::write(dir.path().join("go"), b"").unwrap();
    let mut captured = None;
    for n in 1..20 {
        let result = scene.frame(n);
        record::present(&scene.picture, D3D12_RESOURCE_STATE_COMMON);
        if record::finished().is_some() {
            captured = Some(result);
            break;
        }
    }
    let captured = captured.expect("a frame was captured");
    let notes = std::fs::read_to_string(folder.join("notes.txt")).unwrap();
    println!("{notes}");
    assert!(!notes.contains("ray tracing is not in the capture"), "{notes}");
    assert!(notes.contains("ray tracing: 2 top levels and 4 bottom levels stood"), "{notes}");
    // The scene says something: the static triangle, its compacted copy moved by one, the structure that stood before
    // (moved by three), and in the second trace the moving one too.
    let (none, hit) = ((0, 0), |id| (1, id));
    let expected = [
        vec![hit(0), hit(0), hit(2), hit(2), none, none, hit(3), hit(3)],
        vec![hit(0), hit(0), hit(2), hit(2), hit(1), hit(1), hit(3), hit(3)],
    ];
    assert_eq!(hits(&captured), expected);
    scene.spoil();
    assert!(!debug || device.cast::<ID3D12InfoQueue>().is_ok(), "the debug layer is not on");
    let errors_recording = errors(&device);
    assert!(errors_recording.is_empty(), "{errors_recording:#?}");
    record::unhook(&device);

    let options = Options { loops: 3, debug, detailed: true, ..Default::default() };
    let mut player = Player::load(&folder, &options).unwrap();
    let report = player.run(&options).unwrap();
    println!("{}", report.text("with rays"));
    assert!(!report.notes.iter().any(|n| n.starts_with("debug layer:")), "{:?}", report.notes);
    let id = player.named("result").unwrap();
    let replayed = player.contents(id).unwrap().unwrap();
    assert_eq!(hits(&replayed), hits(&captured));
    assert_eq!(replayed, captured, "the written bytes");
    assert!(report.text("").contains("ray tracing top levels"));
}
