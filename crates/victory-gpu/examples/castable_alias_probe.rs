//! Isolated relaxed-format-casting hardware qualification. No title data.
//! Run only outside gameplay/builds:
//! cargo run -p victory-gpu --example castable_alias_probe --profile quick
//! Add -- --placed to also test a dedicated placed heap after committed.
//! No production switch is set. A capability/API/debug/readback failure is
//! a nonzero exit, not a successful qualification.
use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCSTR, s};

const SIDE: u32 = 64;
const N: u32 = SIDE * SIDE;
const BYTES: u64 = N as u64 * 2 * 2 * 16;
const CASTS: [DXGI_FORMAT; 2] = [DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R9G9B9E5_SHAREDEXP];
const SRC: &str = r#"
RWTexture2D<uint> dst : register(u0);
Texture2D<float4> src : register(t0);
RWByteAddressBuffer result : register(u1);
SamplerState point_clamp : register(s0);
cbuffer C : register(b0) { uint phase; };
[RootSignature("DescriptorTable(UAV(u0)), RootConstants(num32BitConstants=1,b0)")]
[numthreads(8,8,1)]
void fill(uint3 id : SV_DispatchThreadID) {
    uint i = id.x + 64 * id.y;
    uint e = (i + phase * 13) & 31;
    uint r = (i * 73 + phase * 199) & 511;
    uint g = (i * 191 + phase * 301) & 511;
    uint b = (i * 317 + phase * 71) & 511;
    uint v = r | (g << 9) | (b << 18) | (e << 27);
    if (i == 0) v = phase == 0 ? 0u : 0xffffffffu;
    if (i == 1) v = phase == 0 ? 0xffffffffu : 0u;
    if (i == 2) v = phase == 0 ? 0xf8000000u : 0x00040201u;
    dst[id.xy] = v;
}
[RootSignature("DescriptorTable(SRV(t0)), UAV(u1), RootConstants(num32BitConstants=1,b0), StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_POINT, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP, maxLOD=0)")]
[numthreads(8,8,1)]
void read_cast(uint3 id : SV_DispatchThreadID) {
    uint at = (phase * 4096 + id.x + 64 * id.y) * 32;
    result.Store4(at, asuint(src.Load(int3(id.xy, 0))));
    result.Store4(at + 16, asuint(src.SampleLevel(point_clamp, (float2(id.xy) + 0.5) / 64.0, 0)));
}
"#;

fn expected(i: u32, phase: u32) -> [u32; 4] {
    let word = match (i, phase) {
        (0, 0) | (1, 1) => 0,
        (1, 0) | (0, 1) => u32::MAX,
        (2, 0) => 0xf8000000,
        (2, 1) => 0x00040201,
        _ => {
            ((i * 73 + phase * 199) & 511)
                | (((i * 191 + phase * 301) & 511) << 9)
                | (((i * 317 + phase * 71) & 511) << 18)
                | (((i + phase * 13) & 31) << 27)
        }
    };
    // RGB9E5 is unsigned mantissa * 2^(shared exponent - 24).
    // All these values are exactly representable as binary32, including zero.
    let scale = 2.0_f32.powi((word >> 27) as i32 - 24);
    let channel = |shift: u32| (((word >> shift) & 511) as f32 * scale).to_bits();
    [channel(0), channel(9), channel(18), 1.0_f32.to_bits()]
}

fn compile(entry: PCSTR) -> Result<Vec<u8>> {
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    // SAFETY: static source and entry, valid output pointers; blob stays live while copied.
    unsafe {
        if let Err(e) = D3DCompile(
            SRC.as_ptr().cast(),
            SRC.len(),
            s!("castable_alias_probe"),
            None,
            None,
            entry,
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        ) {
            if let Some(errors) = errors {
                eprintln!(
                    "{}",
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        errors.GetBufferPointer().cast::<u8>(),
                        errors.GetBufferSize(),
                    ))
                );
            }
            return Err(e.into());
        }
        let code = code.context("compiler returned no blob")?;
        Ok(
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
                .to_vec(),
        )
    }
}

fn pipeline(
    device: &ID3D12Device,
    entry: PCSTR,
) -> Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    let code = compile(entry)?;
    // SAFETY: compiled code and root stay live throughout the synchronous PSO creation.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        })?;
        Ok((root, pso))
    }
}

fn props(kind: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: kind,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    }
}

fn buffer(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut result = None;
    // SAFETY: complete buffer description and writable output.
    unsafe {
        device.CreateCommittedResource(
            &props(heap),
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut result,
        )?;
    }
    result.context("buffer creation returned no resource")
}

fn debug_clean(info: &ID3D12InfoQueue, stage: &str) -> Result<()> {
    // SAFETY: query sizes first; usize storage provides the message struct's alignment.
    unsafe {
        let mut bad = 0;
        for i in 0..info.GetNumStoredMessages() {
            let mut bytes = 0;
            info.GetMessage(i, None, &mut bytes)?;
            ensure!(bytes >= size_of::<D3D12_MESSAGE>(), "short debug message");
            let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let ptr = storage.as_mut_ptr().cast::<D3D12_MESSAGE>();
            info.GetMessage(i, Some(ptr), &mut bytes)?;
            let m = &*ptr;
            if matches!(
                m.Severity,
                D3D12_MESSAGE_SEVERITY_CORRUPTION
                    | D3D12_MESSAGE_SEVERITY_ERROR
                    | D3D12_MESSAGE_SEVERITY_WARNING
            ) {
                bad += 1;
                eprintln!(
                    "{stage}: {:?} {:?}: {}",
                    m.Severity,
                    m.ID,
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        m.pDescription,
                        m.DescriptionByteLength
                    ),)
                );
            }
        }
        ensure!(
            info.GetNumMessagesDiscardedByMessageCountLimit() == 0,
            "{stage}: debug messages discarded"
        );
        ensure!(bad == 0, "{stage}: {bad} debug warnings/errors");
        info.ClearStoredMessages();
    }
    Ok(())
}

fn check_format(
    device: &ID3D12Device,
    format: DXGI_FORMAT,
    s1: D3D12_FORMAT_SUPPORT1,
    s2: D3D12_FORMAT_SUPPORT2,
) -> Result<()> {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: format,
        ..Default::default()
    };
    // SAFETY: plain feature query into the corresponding structure.
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            (&raw mut support).cast(),
            size_of_val(&support) as u32,
        )?;
    }
    println!(
        "format {:?}: support1={:#x} support2={:#x}",
        format, support.Support1.0, support.Support2.0
    );
    ensure!(
        support.Support1.0 & s1.0 == s1.0 && support.Support2.0 & s2.0 == s2.0,
        "required format support missing for {:?}",
        format
    );
    Ok(())
}

fn make_castable(
    device: &ID3D12Device10,
    placed: bool,
) -> Result<(Option<ID3D12Heap>, ID3D12Resource)> {
    // A 2D, one mip, one slice, single-sample UAV-capable texture. No RT/DS,
    // simultaneous access, clear value, or unlisted views are tested here.
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(SIDE),
        Height: SIDE,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32_UINT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut texture = None;
    // SAFETY: the cast list and description live through the calls. Dedicated
    // placed heap uses the cast-aware allocation query, never a legacy guess.
    unsafe {
        let heap = if placed {
            let device12: ID3D12Device12 = device
                .cast()
                .context("placed arm needs Device12 cast-aware allocation info")?;
            let count = CASTS.len() as u32;
            let formats = CASTS.as_ptr();
            let a = device12.GetResourceAllocationInfo3(
                1,
                1,
                &desc,
                Some(&count),
                Some(&formats),
                None,
            );
            ensure!(
                a.SizeInBytes != u64::MAX
                    && a.SizeInBytes != 0
                    && a.Alignment.is_power_of_two()
                    && a.SizeInBytes.is_multiple_of(a.Alignment),
                "invalid cast-aware allocation info: {:?}",
                a
            );
            println!(
                "placed allocation: {} bytes, alignment {}",
                a.SizeInBytes, a.Alignment
            );
            let mut heap: Option<ID3D12Heap> = None;
            device.CreateHeap(
                &D3D12_HEAP_DESC {
                    SizeInBytes: a.SizeInBytes,
                    Properties: props(D3D12_HEAP_TYPE_DEFAULT),
                    Alignment: a.Alignment,
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
                },
                &mut heap,
            )?;
            let heap = heap.context("placed heap missing")?;
            device
                .CreatePlacedResource2(
                    &heap,
                    0,
                    &desc,
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    Some(&CASTS),
                    &mut texture,
                )
                .context("CreatePlacedResource2 cast list")?;
            Some(heap)
        } else {
            device
                .CreateCommittedResource3(
                    &props(D3D12_HEAP_TYPE_DEFAULT),
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    None::<&ID3D12ProtectedResourceSession>,
                    Some(&CASTS),
                    &mut texture,
                )
                .context("CreateCommittedResource3 cast list")?;
            None
        };
        Ok((heap, texture.context("castable resource missing")?))
    }
}

fn transition_cast(
    list: &ID3D12GraphicsCommandList7,
    texture: &ID3D12Resource,
    from: D3D12_BARRIER_LAYOUT,
    to: D3D12_BARRIER_LAYOUT,
    before: D3D12_BARRIER_ACCESS,
    after: D3D12_BARRIER_ACCESS,
) {
    let init = from == D3D12_BARRIER_LAYOUT_UNDEFINED;
    // SAFETY: borrowed COM pointer in a ManuallyDrop field; the caller keeps the
    // resource alive through the fence, and the barrier is consumed synchronously.
    unsafe {
        let barrier = D3D12_TEXTURE_BARRIER {
            SyncBefore: if init {
                D3D12_BARRIER_SYNC_NONE
            } else {
                D3D12_BARRIER_SYNC_COMPUTE_SHADING
            },
            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            AccessBefore: before,
            AccessAfter: after,
            LayoutBefore: from,
            LayoutAfter: to,
            pResource: std::mem::transmute_copy(texture),
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
                IndexOrFirstMipLevel: 0,
                ..Default::default()
            },
            Flags: if init {
                D3D12_TEXTURE_BARRIER_FLAG_DISCARD
            } else {
                D3D12_TEXTURE_BARRIER_FLAG_NONE
            },
        };
        list.Barrier(&[D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 {
                pTextureBarriers: &barrier,
            },
        }]);
    }
}

fn run(
    device: &ID3D12Device,
    device10: &ID3D12Device10,
    info: &ID3D12InfoQueue,
    placed: bool,
) -> Result<()> {
    let kind = if placed { "placed" } else { "committed" };
    println!("arm={kind} cast_list={CASTS:?}");
    let (_heap, texture) = make_castable(device10, placed)?;
    let (fill_root, fill_pso) = pipeline(device, s!("fill"))?;
    let (read_root, read_pso) = pipeline(device, s!("read_cast"))?;
    let out = buffer(
        device,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    )?;
    let back = buffer(
        device,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    // SAFETY: all resources, descriptors, PSOs, allocator and heap are private to
    // this arm; they stay live until the explicit direct-queue completion.
    unsafe {
        let heap: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let gpu = heap.GetGPUDescriptorHandleForHeapStart();
        let stride =
            device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        let read_cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu.ptr + stride as usize,
        };
        let read_gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: gpu.ptr + u64::from(stride),
        };
        // Both descriptors name the SAME native resource, not a copy or two aliased resources.
        device.CreateUnorderedAccessView(
            &texture,
            None::<&ID3D12Resource>,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV::default(),
                },
            }),
            cpu,
        );
        device.CreateShaderResourceView(
            &texture,
            Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            }),
            read_cpu,
        );
        debug_clean(info, "creation/views")?;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })?;
        let alloc: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList7 =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        // A default buffer starts in COMMON even on the legacy creation API
        // when enhanced barriers are supported. Name that state explicitly.
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(&out),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COMMON,
                    StateAfter: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                }),
            },
            ..Default::default()
        }]);
        transition_cast(
            &list,
            &texture,
            D3D12_BARRIER_LAYOUT_UNDEFINED,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_NO_ACCESS,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        for phase in 0..2 {
            if phase != 0 {
                transition_cast(
                    &list,
                    &texture,
                    D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
                    D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                    D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                    D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                );
            }
            list.SetComputeRootSignature(&fill_root);
            list.SetPipelineState(&fill_pso);
            list.SetComputeRootDescriptorTable(0, gpu);
            list.SetComputeRoot32BitConstant(1, phase, 0);
            list.Dispatch(SIDE / 8, SIDE / 8, 1);
            transition_cast(
                &list,
                &texture,
                D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            );
            list.SetComputeRootSignature(&read_root);
            list.SetPipelineState(&read_pso);
            list.SetComputeRootDescriptorTable(0, read_gpu);
            list.SetComputeRootUnorderedAccessView(1, out.GetGPUVirtualAddress());
            list.SetComputeRoot32BitConstant(2, phase, 0);
            list.Dispatch(SIDE / 8, SIDE / 8, 1);
        }
        // Separate output buffer uses legacy barriers; the castable texture uses
        // enhanced layouts only. Two probe dispatches write disjoint output ranges.
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(&out),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
            ..Default::default()
        };
        list.ResourceBarrier(&[barrier]);
        list.CopyBufferRegion(&back, 0, &out, 0, BYTES);
        list.Close()?;
        debug_clean(info, "recording")?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let submitted: ID3D12CommandList = list.cast()?;
        queue.ExecuteCommandLists(&[Some(submitted)]);
        if let Err(e) = queue
            .Signal(&fence, 1)
            .and_then(|()| fence.SetEventOnCompletion(1, event))
        {
            eprintln!(
                "submission/completion failed: {e}; device {:?}",
                device.GetDeviceRemovedReason()
            );
            std::process::exit(1);
        }
        let wait = WaitForSingleObject(event, 15_000);
        CloseHandle(event)?;
        if wait != WAIT_OBJECT_0 || fence.GetCompletedValue() != 1 {
            eprintln!(
                "{kind}: fence failed/timed out ({wait:?}), device {:?}",
                device.GetDeviceRemovedReason()
            );
            std::process::exit(1);
        }
        device.GetDeviceRemovedReason()?;
        debug_clean(info, "execution")?;
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE {
            Begin: 0,
            End: BYTES as usize,
        };
        back.Map(0, Some(&range), Some(&mut data))?;
        ensure!(!data.is_null(), "null readback");
        let words = std::slice::from_raw_parts(data.cast::<[u32; 4]>(), N as usize * 4);
        let mut mismatches = 0;
        for phase in 0..2 {
            for i in 0..N {
                let want = expected(i, phase);
                for mode in 0..2 {
                    let got = words[((phase * N + i) * 2 + mode) as usize];
                    if got != want {
                        if mismatches < 8 {
                            eprintln!(
                                "{kind}: phase={phase} texel={i} mode={mode} got={got:08x?} expected={want:08x?}"
                            );
                        }
                        mismatches += 1;
                    }
                }
            }
        }
        back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        ensure!(
            mismatches == 0,
            "{kind}: {mismatches}/{} decoded values differ",
            N * 4
        );
        debug_clean(info, "readback")?;
        println!(
            "PASS {kind}: {}/{} float4 values bit-exact, both writes, Load and point sample, completed fence",
            N * 4,
            N * 4
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    ensure!(
        args.is_empty() || args == ["--placed"],
        "usage: castable_alias_probe [--placed]"
    );
    // SAFETY: debug layer enabled before creating a private device. All feature
    // queries and resource creation calls use the corresponding SDK structures.
    unsafe {
        let mut debug: Option<ID3D12Debug> = None;
        D3D12GetDebugInterface(&mut debug)
            .context("D3D12 debug layer required for qualification")?;
        debug.context("debug layer missing")?.EnableDebugLayer();
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter1 =
            factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?;
        let desc = adapter.GetDesc1()?;
        ensure!(
            desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0,
            "software adapter refused"
        );
        println!(
            "adapter={} vendor={:#x} device={:#x} luid={:?}",
            String::from_utf16_lossy(&desc.Description).trim_end_matches('\0'),
            desc.VendorId,
            desc.DeviceId,
            desc.AdapterLuid
        );
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.context("device missing")?;
        let info: ID3D12InfoQueue = device.cast().context("debug info queue required")?;
        let mut opt = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS12,
            (&raw mut opt).cast(),
            size_of_val(&opt) as u32,
        )?;
        println!(
            "enhanced={} relaxed_casting={}",
            opt.EnhancedBarriersSupported.as_bool(),
            opt.RelaxedFormatCastingSupported.as_bool()
        );
        ensure!(
            opt.EnhancedBarriersSupported.as_bool() && opt.RelaxedFormatCastingSupported.as_bool(),
            "required options12 unsupported"
        );
        let device10: ID3D12Device10 = device.cast().context("Device10 unavailable")?;
        check_format(
            &device,
            CASTS[0],
            D3D12_FORMAT_SUPPORT1_TEXTURE2D | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW,
            D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE,
        )?;
        check_format(
            &device,
            CASTS[1],
            D3D12_FORMAT_SUPPORT1_TEXTURE2D
                | D3D12_FORMAT_SUPPORT1_SHADER_LOAD
                | D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE,
            D3D12_FORMAT_SUPPORT2(0),
        )?;
        debug_clean(&info, "capability checks")?;
        run(&device, &device10, &info, false)?;
        if !args.is_empty() {
            run(&device, &device10, &info, true)?;
        }
    }
    Ok(())
}
