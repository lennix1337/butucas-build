//! What the host's descriptor and list calls cost the CPU on this card, one
//! call at a time (the list threads of the layer make some 14,000 table slots
//! and a few thousand binds a frame, and a sampled profile has a fifth of their
//! time inside the runtime and the driver for them).
//!
//!     cargo run --release -p victory-gpu --example driver_call_bench
//!
//! Each line is the mean nanoseconds of one call over many calls, with the
//! slots cycled over a wide range so that the destination is not always in
//! cache (COLD=0 keeps one slot: the hot floor). Not the layer's own mix: it
//! says which call to remove first, and how much a call is worth.
#![allow(clippy::undocumented_unsafe_blocks)]
use std::time::Instant;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR, s};

const SRC: &str = r#"
#define RS "DescriptorTable(SRV(t0, numDescriptors=8), UAV(u0, numDescriptors=2)), RootConstants(num32BitConstants=8, b0), SRV(t8), CBV(b1)"
StructuredBuffer<float4> a[8] : register(t0);
RWStructuredBuffer<float4> o : register(u0);
[RootSignature(RS)] [numthreads(1, 1, 1)]
void one(uint3 id : SV_DispatchThreadID) { o[0] = a[0][0]; }
[RootSignature(RS)] [numthreads(1, 1, 1)]
void two(uint3 id : SV_DispatchThreadID) { o[0] = a[1][0]; }
"#;

fn compile(entry: PCSTR) -> Vec<u8> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    unsafe {
        let r = D3DCompile(SRC.as_ptr().cast(), SRC.len(), s!("bench"), None, None, entry, s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors));
        if r.is_err() {
            let e = errors.unwrap();
            panic!("{}", String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())));
        }
        let c = code.unwrap();
        std::slice::from_raw_parts(c.GetBufferPointer().cast::<u8>(), c.GetBufferSize()).to_vec()
    }
}

fn buffer(device: &ID3D12Device, bytes: u64) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r).unwrap() };
    r.unwrap()
}

fn heap(device: &ID3D12Device, n: u32, visible: bool) -> ID3D12DescriptorHeap {
    unsafe {
        device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: n,
                Flags: if visible { D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE } else { D3D12_DESCRIPTOR_HEAP_FLAG_NONE },
                NodeMask: 0,
            })
            .unwrap()
    }
}

fn time(name: &str, n: u32, mut f: impl FnMut(u32)) {
    for i in 0..n / 10 {
        f(i);
    }
    let t = Instant::now();
    for i in 0..n {
        f(i);
    }
    let ns = t.elapsed().as_nanos() as f64 / f64::from(n);
    println!("{name:<44} {ns:8.1} ns");
}

fn main() -> windows::core::Result<()> {
    let cold = std::env::var("COLD").map_or(true, |v| v != "0");
    let wrap = |i: u32, n: u32| if cold { i % n } else { 0 };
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
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        const SLOTS: u32 = 8192;
        let own = heap(&device, SLOTS, false);
        let seen = heap(&device, SLOTS, true);
        let (own0, seen0) = (own.GetCPUDescriptorHandleForHeapStart().ptr, seen.GetCPUDescriptorHandleForHeapStart().ptr);
        let at = |base: usize, i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + i as usize * step };
        let buf = buffer(&device, 1 << 20);
        let tex = {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 256,
                Height: 256,
                DepthOrArraySize: 1,
                MipLevels: 9,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r)?;
            r.unwrap()
        };
        // A raw view made twice and a raw view copied: the same descriptor bytes?
        // (The layer copies the descriptor of a raw buffer view for its raw twin
        // when the twin is that view again, `VICTORY_TWIN_COPY`.)
        {
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 64, NumElements: 1000, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
            };
            device.CreateShaderResourceView(&buf, Some(&raw), at(own0, 0));
            device.CreateShaderResourceView(&buf, Some(&raw), at(own0, 1));
            device.CopyDescriptorsSimple(1, at(own0, 2), at(own0, 0), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let bytes = |i: u32| std::slice::from_raw_parts(at(own0, i).ptr as *const u8, step).to_vec();
            let (a, b, c) = (bytes(0), bytes(1), bytes(2));
            println!("descriptor of {step} bytes: made twice equal {}, copied equals made {}", a == b, a == c);
            assert!(a == b && a == c, "copying a raw view gives another descriptor than making it again");
            // And not by chance: another range gives another descriptor.
            let other = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 64, NumElements: 999, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
                ..raw
            };
            device.CreateShaderResourceView(&buf, Some(&other), at(own0, 3));
            println!("another range gives another descriptor: {}", bytes(3) != a);
        }
        let n = 400_000;
        // Views, into a heap the card does not see (the layer's per-list views).
        let structured = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 1024, StructureByteStride: 16, Flags: D3D12_BUFFER_SRV_FLAG_NONE } },
        };
        let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 4096, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
        };
        let typed = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 4096, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_NONE } },
        };
        let tex_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 9, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } },
        };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 1024, StructureByteStride: 16, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_NONE } },
        };
        let va = buf.GetGPUVirtualAddress();
        time("CreateSRV buffer structured (own heap)", n, |i| device.CreateShaderResourceView(&buf, Some(&structured), at(own0, wrap(i, SLOTS))));
        time("CreateSRV buffer raw (own heap)", n, |i| device.CreateShaderResourceView(&buf, Some(&raw), at(own0, wrap(i, SLOTS))));
        time("CreateSRV buffer typed (own heap)", n, |i| device.CreateShaderResourceView(&buf, Some(&typed), at(own0, wrap(i, SLOTS))));
        time("CreateSRV texture2D 9 mips (own heap)", n, |i| device.CreateShaderResourceView(&tex, Some(&tex_srv), at(own0, wrap(i, SLOTS))));
        time("CreateSRV null (own heap)", n, |i| device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&typed), at(own0, wrap(i, SLOTS))));
        time("CreateUAV buffer structured (own heap)", n, |i| device.CreateUnorderedAccessView(&buf, None::<&ID3D12Resource>, Some(&uav), at(own0, wrap(i, SLOTS))));
        time("CreateCBV (own heap)", n, |i| {
            device.CreateConstantBufferView(Some(&D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: va + 256 * u64::from(i % 1024), SizeInBytes: 256 }), at(own0, wrap(i, SLOTS)))
        });
        time("CreateSRV buffer structured (visible heap)", n, |i| device.CreateShaderResourceView(&buf, Some(&structured), at(seen0, wrap(i, SLOTS))));
        time("CreateCBV (visible heap)", n, |i| {
            device.CreateConstantBufferView(Some(&D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: va + 256 * u64::from(i % 1024), SizeInBytes: 256 }), at(seen0, wrap(i, SLOTS)))
        });
        // Copies from the own heap into the visible one.
        for k in [1u32, 2, 4, 8, 16, 32] {
            time(&format!("CopyDescriptorsSimple x{k} (one call)"), n / k.min(8), |i| {
                let to = wrap(i * k, SLOTS - 64);
                device.CopyDescriptorsSimple(k, at(seen0, to), at(own0, wrap(i * 7, SLOTS - 64)), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            });
        }
        time("CopyDescriptorsSimple x1, 8 calls", n / 8, |i| {
            for j in 0..8 {
                device.CopyDescriptorsSimple(1, at(seen0, wrap(i * 8 + j, SLOTS)), at(own0, wrap(i * 8 + j, SLOTS)), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            }
        });
        time("CopyDescriptors 8 runs of 1 (one call)", n / 8, |i| {
            let dst: [D3D12_CPU_DESCRIPTOR_HANDLE; 8] = std::array::from_fn(|j| at(seen0, wrap(i * 8 + j as u32, SLOTS)));
            let src: [D3D12_CPU_DESCRIPTOR_HANDLE; 8] = std::array::from_fn(|j| at(own0, wrap(i * 8 + j as u32, SLOTS)));
            device.CopyDescriptors(8, dst.as_ptr(), None, 8, src.as_ptr(), None, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
        });
        time("CopyDescriptors 8 runs, sizes 1 (one call)", n / 8, |i| {
            let dst: [D3D12_CPU_DESCRIPTOR_HANDLE; 8] = std::array::from_fn(|j| at(seen0, wrap(i * 8 + j as u32 * 3, SLOTS - 8)));
            let src: [D3D12_CPU_DESCRIPTOR_HANDLE; 8] = std::array::from_fn(|j| at(own0, wrap(i * 8 + j as u32 * 5, SLOTS - 8)));
            let sizes = [1u32; 8];
            device.CopyDescriptors(8, dst.as_ptr(), Some(sizes.as_ptr()), 8, src.as_ptr(), Some(sizes.as_ptr()), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
        });
        time("CopyDescriptorsSimple visible->own x1", n, |i| device.CopyDescriptorsSimple(1, at(own0, wrap(i, SLOTS)), at(seen0, wrap(i * 7, SLOTS)), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV));
        // Cheap questions the layer asks of an object.
        time("Resource::GetDesc", n, |_| {
            std::hint::black_box(buf.GetDesc());
        });
        time("Resource::GetGPUVirtualAddress", n, |_| {
            std::hint::black_box(buf.GetGPUVirtualAddress());
        });
        // Many threads at once, as the layer's six list threads: a view of one
        // shared buffer, of a buffer each, and a copy into one shared heap.
        for threads in [1usize, 2, 4, 6] {
            for (name, shared) in [("same buffer", true), ("own buffer", false)] {
                let bufs: Vec<ID3D12Resource> = (0..threads).map(|_| buffer(&device, 1 << 20)).collect();
                let per = 300_000u32;
                let t = Instant::now();
                std::thread::scope(|s| {
                    for k in 0..threads {
                        let (device, buf, own_ptr) = (&device, if shared { &buf } else { &bufs[k] }, own0 + k * 1024 * step);
                        let structured = &structured;
                        s.spawn(move || {
                            for i in 0..per {
                                device.CreateShaderResourceView(buf, Some(structured), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: own_ptr + (i % 1024) as usize * step });
                            }
                        });
                    }
                });
                let ns = t.elapsed().as_nanos() as f64 / f64::from(per);
                println!("{threads} threads CreateSRV {name:<12} {ns:8.1} ns per call per thread");
            }
            let per = 1_000_000u32;
            let t = Instant::now();
            std::thread::scope(|s| {
                for k in 0..threads {
                    let device = &device;
                    s.spawn(move || {
                        for i in 0..per {
                            let j = (i % 512) as usize + k * 1024;
                            device.CopyDescriptorsSimple(1, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: seen0 + j * step }, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: own0 + j * step }, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                        }
                    });
                }
            });
            println!("{threads} threads CopyDescriptorsSimple x1        {:8.1} ns per call per thread", t.elapsed().as_nanos() as f64 / f64::from(per));
            let t = Instant::now();
            std::thread::scope(|s| {
                for k in 0..threads {
                    let device = &device;
                    s.spawn(move || {
                        for i in 0..per {
                            let j = (i % 512) as usize + k * 1024;
                            device.CreateConstantBufferView(Some(&D3D12_CONSTANT_BUFFER_VIEW_DESC { BufferLocation: va + 256 * u64::from(i % 1024), SizeInBytes: 256 }), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: own0 + j * step });
                        }
                    });
                }
            });
            println!("{threads} threads CreateCBV                       {:8.1} ns per call per thread", t.elapsed().as_nanos() as f64 / f64::from(per));
        }
        // List calls.
        let (one, two) = (compile(s!("one")), compile(s!("two")));
        let root_a: ID3D12RootSignature = device.CreateRootSignature(0, &one)?;
        let root_b: ID3D12RootSignature = device.CreateRootSignature(0, &two)?;
        let pso = |code: &[u8], root: &ID3D12RootSignature| -> windows::core::Result<ID3D12PipelineState> {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        };
        let (pso_a, pso_b) = (pso(&one, &root_a)?, pso(&two, &root_a)?);
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
        list.Close()?;
        let table = seen.GetGPUDescriptorHandleForHeapStart();
        let per = 20_000u32;
        let run = |name: &str, f: &dyn Fn(u32)| {
            for round in 0..2 {
                let mut spent = std::time::Duration::ZERO;
                let mut calls = 0u32;
                for _ in 0..10 {
                    alloc.Reset().unwrap();
                    list.Reset(&alloc, None).unwrap();
                    list.SetDescriptorHeaps(&[Some(seen.clone())]);
                    list.SetComputeRootSignature(&root_a);
                    list.SetPipelineState(&pso_a);
                    let t = Instant::now();
                    for i in 0..per {
                        f(i);
                    }
                    spent += t.elapsed();
                    calls += per;
                    list.Close().unwrap();
                }
                if round == 1 {
                    println!("{name:<44} {:8.1} ns", spent.as_nanos() as f64 / f64::from(calls));
                }
            }
        };
        run("list: SetPipelineState alternating", &|i| list.SetPipelineState(if i % 2 == 0 { &pso_a } else { &pso_b }));
        run("list: SetPipelineState same", &|_| list.SetPipelineState(&pso_a));
        run("list: SetComputeRootSignature same", &|_| list.SetComputeRootSignature(&root_a));
        run("list: SetComputeRootSignature alternating", &|i| list.SetComputeRootSignature(if i % 2 == 0 { &root_a } else { &root_b }));
        run("list: SetComputeRootDescriptorTable", &|i| list.SetComputeRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table.ptr + u64::from(i % 1024) * step as u64 }));
        run("list: SetComputeRoot32BitConstants x8", &|i| {
            let v = [i; 8];
            list.SetComputeRoot32BitConstants(1, 8, v.as_ptr().cast(), 0)
        });
        run("list: SetComputeRootShaderResourceView", &|i| list.SetComputeRootShaderResourceView(2, va + u64::from(i % 1024) * 16));
        run("list: SetComputeRootConstantBufferView", &|i| list.SetComputeRootConstantBufferView(3, va + u64::from(i % 1024) * 256));
        run("list: Dispatch(1,1,1)", &|_| list.Dispatch(1, 1, 1));
        run("list: ResourceBarrier UAV", &|_| {
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::transmute_copy(&buf) }) },
            }])
        });
        run("list: Dispatch + 1 table + 8 consts + pso", &|i| {
            list.SetPipelineState(if i % 2 == 0 { &pso_a } else { &pso_b });
            list.SetComputeRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table.ptr + u64::from(i % 1024) * step as u64 });
            let v = [i; 8];
            list.SetComputeRoot32BitConstants(1, 8, v.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1)
        });
        let _ = Interface::as_raw(&list);
        // An upload buffer of the size the pieces' bytes are cut from: made, mapped and let go, all three in the time.
        // One filled again costs none of it (`victory_gpu::pieces`, `UPLOAD_KEPT`).
        time("CreateCommittedResource upload 32 MiB + Map + Release", 50, |_| {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 32 << 20,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut r).unwrap();
            let mut data = std::ptr::null_mut();
            r.unwrap().Map(0, None, Some(&mut data)).unwrap();
        });
    }
    Ok(())
}
