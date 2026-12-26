//! What one call of a command list costs the processor on this card: the calls a list thread makes
//! thousands of times a frame while it translates the title's lists (pipeline and root binds, the
//! work calls, indirect executions of one record, barriers, copies, and a list's reset and close).
//!
//!     cargo run --profile quick -p victory-gpu --example list_call_bench
//!
//! Each line is the mean of one call over a list recorded anew each round into an allocator that has
//! grown to its size, on one thread and then on six at once (`THREADS`). The floor of the recording
//! path, not the layer's own mix.
#![allow(clippy::undocumented_unsafe_blocks)]
use std::time::Instant;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR, s};

const SRC: &str = r#"
#define CRS "RootConstants(num32BitConstants=16, b0), SRV(t0), SRV(t1), UAV(u0), DescriptorTable(SRV(t2, numDescriptors=4)), CBV(b1)"
#define GRS "RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT), RootConstants(num32BitConstants=16, b0), SRV(t0), SRV(t1), UAV(u1), DescriptorTable(SRV(t2, numDescriptors=4))"
cbuffer C : register(b0) { uint4 k[4]; };
ByteAddressBuffer a : register(t0);
RWByteAddressBuffer o : register(u0);
[RootSignature(CRS)] [numthreads(1, 1, 1)]
void cs(uint3 id : SV_DispatchThreadID) { o.Store(0, a.Load(k[0].x)); }
[RootSignature(GRS)]
float4 vs(float3 p : POSITION, uint i : SV_VertexID) : SV_Position { return float4(p + asfloat(a.Load(k[0].x + i * 4)), 1); }
[RootSignature(GRS)]
float4 ps() : SV_Target { return float4(1, 0, 0, 1); }
"#;

fn compile(entry: PCSTR, target: PCSTR, seed: u32) -> Vec<u8> {
    let src = SRC.replace("float4(1, 0, 0, 1)", &format!("float4({seed}, 0, 0, 1)")).replace("o.Store(0,", &format!("o.Store({},", seed * 4));
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    unsafe {
        let r = D3DCompile(src.as_ptr().cast(), src.len(), s!("bench"), None, None, entry, target, 0, 0, &mut code, Some(&mut errors));
        if r.is_err() {
            let e = errors.unwrap();
            panic!("{}", String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())));
        }
        let c = code.unwrap();
        std::slice::from_raw_parts(c.GetBufferPointer().cast::<u8>(), c.GetBufferSize()).to_vec()
    }
}

fn buffer(device: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if heap.Type == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r).unwrap() };
    r.unwrap()
}

/// Everything a thread records with.
struct Kit {
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
}

struct Shared {
    compute_root: ID3D12RootSignature,
    graphics_root: ID3D12RootSignature,
    compute: Vec<ID3D12PipelineState>,
    graphics: Vec<ID3D12PipelineState>,
    heap: ID3D12DescriptorHeap,
    rtv: ID3D12DescriptorHeap,
    target: ID3D12Resource,
    buf: ID3D12Resource,
    other: ID3D12Resource,
    args: ID3D12Resource,
    dispatch: ID3D12CommandSignature,
    draw: ID3D12CommandSignature,
}

// SAFETY: free-threaded D3D12 objects, only read by the threads.
unsafe impl Sync for Shared {}

fn barrier_uav() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }) },
    }
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// The calls, each as one round of `n` on an open list with everything it needs set.
type Call = (&'static str, fn(&Shared, &ID3D12GraphicsCommandList, u32));

fn calls() -> Vec<Call> {
    fn va(s: &Shared, i: u32, step: u64) -> u64 {
        unsafe { s.buf.GetGPUVirtualAddress() + u64::from(i % 1024) * step }
    }
    fn table(s: &Shared, i: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let start = unsafe { s.heap.GetGPUDescriptorHandleForHeapStart() };
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: start.ptr + u64::from(i % 1024) * 32 }
    }
    vec![
        ("SetPipelineState same", |s, l, _| unsafe { l.SetPipelineState(&s.compute[0]) }),
        ("SetPipelineState of 2", |s, l, i| unsafe { l.SetPipelineState(&s.compute[(i & 1) as usize]) }),
        ("SetPipelineState of 512", |s, l, i| unsafe { l.SetPipelineState(&s.compute[(i * 37 % 512) as usize]) }),
        ("SetPipelineState graphics of 512", |s, l, i| unsafe { l.SetPipelineState(&s.graphics[(i * 37 % 512) as usize]) }),
        ("SetComputeRootSignature same", |s, l, _| unsafe { l.SetComputeRootSignature(&s.compute_root) }),
        ("SetGraphicsRootSignature same", |s, l, _| unsafe { l.SetGraphicsRootSignature(&s.graphics_root) }),
        ("SetComputeRoot32BitConstants x4", |_, l, i| unsafe { l.SetComputeRoot32BitConstants(0, 4, [i; 4].as_ptr().cast(), 0) }),
        ("SetComputeRoot32BitConstants x16", |_, l, i| unsafe { l.SetComputeRoot32BitConstants(0, 16, [i; 16].as_ptr().cast(), 0) }),
        ("SetGraphicsRoot32BitConstants x8", |_, l, i| unsafe { l.SetGraphicsRoot32BitConstants(0, 8, [i; 8].as_ptr().cast(), 0) }),
        ("SetComputeRootShaderResourceView", |s, l, i| unsafe { l.SetComputeRootShaderResourceView(1, va(s, i, 16)) }),
        ("SetGraphicsRootShaderResourceView", |s, l, i| unsafe { l.SetGraphicsRootShaderResourceView(1, va(s, i, 16)) }),
        ("SetComputeRootUnorderedAccessView", |s, l, i| unsafe { l.SetComputeRootUnorderedAccessView(3, va(s, i, 16)) }),
        ("SetComputeRootDescriptorTable", |s, l, i| unsafe { l.SetComputeRootDescriptorTable(4, table(s, i)) }),
        ("Dispatch", |_, l, _| unsafe { l.Dispatch(1, 1, 1) }),
        ("DrawInstanced", |_, l, _| unsafe { l.DrawInstanced(3, 1, 0, 0) }),
        ("DrawIndexedInstanced", |_, l, _| unsafe { l.DrawIndexedInstanced(3, 1, 0, 0, 0) }),
        ("ExecuteIndirect dispatch, 1 record", |s, l, i| unsafe { l.ExecuteIndirect(&s.dispatch, 1, &s.args, u64::from(i % 256) * 16, None, 0) }),
        ("ExecuteIndirect draw, 1 record", |s, l, i| unsafe { l.ExecuteIndirect(&s.draw, 1, &s.args, u64::from(i % 256) * 32, None, 0) }),
        ("ExecuteIndirect draw, 1 record, counted", |s, l, i| unsafe { l.ExecuteIndirect(&s.draw, 1, &s.args, u64::from(i % 256) * 32, &s.args, 8192) }),
        ("ExecuteIndirect draw, 16 records", |s, l, i| unsafe { l.ExecuteIndirect(&s.draw, 16, &s.args, u64::from(i % 128) * 32, None, 0) }),
        ("ResourceBarrier 1 global UAV", |_, l, _| unsafe { l.ResourceBarrier(&[barrier_uav()]) }),
        ("ResourceBarrier 2 transitions", |s, l, i| unsafe {
            let (a, b) = if i & 1 == 0 {
                (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)
            } else {
                (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)
            };
            l.ResourceBarrier(&[transition(&s.buf, a, b), transition(&s.other, a, b)])
        }),
        ("CopyBufferRegion 64 B", |s, l, i| unsafe { l.CopyBufferRegion(&s.other, u64::from(i % 1024) * 64, &s.args, 0, 64) }),
        ("IASetVertexBuffers 1", |s, l, i| unsafe {
            l.IASetVertexBuffers(0, Some(&[D3D12_VERTEX_BUFFER_VIEW { BufferLocation: va(s, i, 16), SizeInBytes: 4096, StrideInBytes: 12 }]))
        }),
        ("IASetIndexBuffer", |s, l, i| unsafe {
            l.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW { BufferLocation: va(s, i, 16), SizeInBytes: 4096, Format: DXGI_FORMAT_R16_UINT }))
        }),
        ("OMSetRenderTargets 1", |s, l, _| unsafe { l.OMSetRenderTargets(1, Some(&s.rtv.GetCPUDescriptorHandleForHeapStart()), false, None) }),
        ("RSSetViewports + Scissors", |_, l, _| unsafe {
            l.RSSetViewports(&[D3D12_VIEWPORT { Width: 64.0, Height: 64.0, MaxDepth: 1.0, ..Default::default() }]);
            l.RSSetScissorRects(&[RECT { left: 0, top: 0, right: 64, bottom: 64 }]);
        }),
        ("a draw: pso, 8 consts, 2 SRVs, indirect", |s, l, i| unsafe {
            l.SetPipelineState(&s.graphics[(i / 4 % 512) as usize]);
            l.SetGraphicsRoot32BitConstants(0, 8, [i; 8].as_ptr().cast(), 0);
            l.SetGraphicsRootShaderResourceView(1, va(s, i, 256));
            l.SetGraphicsRootShaderResourceView(2, va(s, i + 3, 256));
            l.ExecuteIndirect(&s.draw, 1, &s.args, u64::from(i % 256) * 32, None, 0)
        }),
    ]
}

fn prepare(s: &Shared, list: &ID3D12GraphicsCommandList) {
    unsafe {
        list.SetDescriptorHeaps(&[Some(s.heap.clone())]);
        list.SetComputeRootSignature(&s.compute_root);
        list.SetGraphicsRootSignature(&s.graphics_root);
        list.SetPipelineState(&s.graphics[0]);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list.IASetVertexBuffers(0, Some(&[D3D12_VERTEX_BUFFER_VIEW { BufferLocation: s.buf.GetGPUVirtualAddress(), SizeInBytes: 4096, StrideInBytes: 12 }]));
        list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW { BufferLocation: s.buf.GetGPUVirtualAddress(), SizeInBytes: 4096, Format: DXGI_FORMAT_R16_UINT }));
        list.OMSetRenderTargets(1, Some(&s.rtv.GetCPUDescriptorHandleForHeapStart()), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT { Width: 64.0, Height: 64.0, MaxDepth: 1.0, ..Default::default() }]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: 64, bottom: 64 }]);
        let _ = &s.target;
    }
}

/// Runs `f` on a list of its own on each of `threads` threads at once; the mean ns a call.
fn run(s: &Shared, kits: &[Kit], threads: usize, per: u32, f: fn(&Shared, &ID3D12GraphicsCommandList, u32)) -> f64 {
    let total = std::sync::atomic::AtomicU64::new(0);
    let barrier = std::sync::Barrier::new(threads);
    std::thread::scope(|scope| {
        for kit in &kits[..threads] {
            let (total, barrier, alloc, list) = (&total, &barrier, SendRef(&kit.alloc), SendRef(&kit.list));
            scope.spawn(move || {
                let (alloc, list) = (alloc, list);
                let (alloc, list) = (alloc.0, list.0);
                barrier.wait();
                for round in 0..6u32 {
                    unsafe {
                        alloc.Reset().unwrap();
                        list.Reset(alloc, None).unwrap();
                    }
                    prepare(s, list);
                    let t = Instant::now();
                    for i in 0..per {
                        f(s, list, i);
                    }
                    let spent = t.elapsed();
                    // (The first round grows the allocator.)
                    if round > 0 {
                        total.fetch_add(spent.as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                    }
                    unsafe { list.Close().unwrap() };
                }
            });
        }
    });
    total.load(std::sync::atomic::Ordering::Relaxed) as f64 / (threads as f64 * 5.0 * f64::from(per))
}

struct SendRef<'a, T>(&'a T);
// SAFETY: each thread uses its own allocator and list.
unsafe impl<T> Send for SendRef<'_, T> {}

fn main() -> windows::core::Result<()> {
    let threads: usize = std::env::var("THREADS").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
    let per: u32 = std::env::var("PER").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut device: Option<ID3D12Device> = None;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            let desc = adapter.GetDesc1()?;
            let name = String::from_utf16_lossy(&desc.Description);
            if name.contains("NVIDIA") {
                println!("adapter {}", name.trim_end_matches('\0'));
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?;
                break;
            }
        }
        let device = device.expect("an NVIDIA adapter");
        let compute_root: ID3D12RootSignature = device.CreateRootSignature(0, &compile(s!("cs"), s!("cs_5_1"), 0))?;
        let graphics_root: ID3D12RootSignature = device.CreateRootSignature(0, &compile(s!("vs"), s!("vs_5_1"), 0))?;
        let compute: Vec<ID3D12PipelineState> = (0..512)
            .map(|k| {
                let code = compile(s!("cs"), s!("cs_5_1"), k);
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&compute_root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            })
            .collect::<windows::core::Result<_>>()?;
        let elements = [D3D12_INPUT_ELEMENT_DESC {
            SemanticName: s!("POSITION"),
            SemanticIndex: 0,
            Format: DXGI_FORMAT_R32G32B32_FLOAT,
            InputSlot: 0,
            AlignedByteOffset: 0,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        }];
        let vs = compile(s!("vs"), s!("vs_5_1"), 0);
        let graphics: Vec<ID3D12PipelineState> = (0..512)
            .map(|k| {
                let ps = compile(s!("ps"), s!("ps_5_1"), k);
                let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&graphics_root),
                    VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                    PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
                    SampleMask: u32::MAX,
                    RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
                    InputLayout: D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: elements.as_ptr(), NumElements: 1 },
                    PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    NumRenderTargets: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                };
                desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
                desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 0xf;
                device.CreateGraphicsPipelineState(&desc)
            })
            .collect::<windows::core::Result<_>>()?;
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 8192,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        let rtv: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })?;
        let target = {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut r)?;
            r.unwrap()
        };
        device.CreateRenderTargetView(&target, None, rtv.GetCPUDescriptorHandleForHeapStart());
        let signature = |kind: D3D12_INDIRECT_ARGUMENT_TYPE, stride: u32| -> windows::core::Result<ID3D12CommandSignature> {
            let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
            let mut out: Option<ID3D12CommandSignature> = None;
            device.CreateCommandSignature(
                &D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 },
                None::<&ID3D12RootSignature>,
                &mut out,
            )?;
            Ok(out.unwrap())
        };
        let shared = Shared {
            compute_root,
            graphics_root,
            compute,
            graphics,
            heap,
            rtv,
            target,
            buf: buffer(&device, 1 << 20, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON),
            other: buffer(&device, 1 << 20, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON),
            args: buffer(&device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ),
            dispatch: signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 16)?,
            draw: signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 32)?,
        };
        let kits: Vec<Kit> = (0..threads)
            .map(|_| {
                let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
                list.Close().unwrap();
                Kit { alloc, list }
            })
            .collect();
        println!("{:<44} {:>9} {:>12}", "call (ns)", "1 thread", format!("{threads} at once"));
        for (name, f) in calls() {
            let one = run(&shared, &kits, 1, per, f);
            let many = run(&shared, &kits, threads, per, f);
            println!("{name:<44} {one:9.1} {many:12.1}");
        }
        // A list's own: its reset (allocator and list), its close with `n` draws recorded, the barrier
        // on an enhanced list.
        let kit = &kits[0];
        for n in [0u32, 1, 40, 250] {
            let (mut reset, mut close) = (0u64, 0u64);
            const ROUNDS: u64 = 400;
            for round in 0..ROUNDS + 1 {
                let t = Instant::now();
                kit.alloc.Reset()?;
                kit.list.Reset(&kit.alloc, None)?;
                let r = t.elapsed().as_nanos() as u64;
                if n > 0 {
                    prepare(&shared, &kit.list);
                    for i in 0..n {
                        kit.list.SetGraphicsRoot32BitConstants(0, 8, [i; 8].as_ptr().cast(), 0);
                        kit.list.ExecuteIndirect(&shared.draw, 1, &shared.args, u64::from(i % 256) * 32, None, 0);
                    }
                }
                let t = Instant::now();
                kit.list.Close()?;
                let c = t.elapsed().as_nanos() as u64;
                if round > 0 {
                    reset += r;
                    close += c;
                }
            }
            println!("a list of {n:3} draws: reset (allocator and list) {:8.0} ns, close {:8.0} ns", reset as f64 / ROUNDS as f64, close as f64 / ROUNDS as f64);
        }
        if let Ok(list7) = kit.list.cast::<ID3D12GraphicsCommandList7>() {
            kit.alloc.Reset()?;
            kit.list.Reset(&kit.alloc, None)?;
            let global = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING,
                SyncAfter: D3D12_BARRIER_SYNC_ALL_SHADING,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            };
            let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global } };
            let t = Instant::now();
            for _ in 0..per {
                list7.Barrier(&[group]);
            }
            println!("enhanced Barrier, 1 global               {:8.1} ns", t.elapsed().as_nanos() as f64 / f64::from(per));
            kit.list.Close()?;
        }
    }
    Ok(())
}
