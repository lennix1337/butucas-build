//! The real batch/window/clamp selection, followed by ExecuteIndirect on
//! its returned records. These tests own a process with INDIRECT_BATCH=2.

use super::{State, batches, host_signature};
use crate::host::{Host, host, transition};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, s};

const WORKER: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), UAV(u0)"
cbuffer Work : register(b0) { uint at; };
RWByteAddressBuffer hits : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    uint before;
    hits.InterlockedAdd(at, 1, before);
}
"#;

const WRITER: &str = r#"
#define RS "UAV(u0)"
RWByteAddressBuffer arguments : register(u0);
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main() {
    arguments.Store3(32, uint3(7, 1, 1));
}
"#;

fn shader(host: &Host, source: &str) -> (ID3D12RootSignature, ID3D12PipelineState) {
    let code = crate::host::compile(source, s!("main"), s!("cs_5_1")).unwrap();
    // SAFETY: the code owns the embedded signature and lives through
    // creation; the pipeline description borrows the live root signature.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
        let pso = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        }).unwrap();
        (root, pso)
    }
}

#[derive(Clone, Copy)]
enum Boundary {
    Count,
    Multiple,
    Draw,
}

fn drawing(host: &Host) -> crate::pipeline::host::HostPipeline {
    const VERTEX: &str = r#"
[RootSignature("RootFlags(ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT)")]
float4 main(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 1.0 : -1.0, id == 2 ? 1.0 : -1.0, 0.0, 1.0);
}
"#;
    let code = crate::host::compile(VERTEX, s!("main"), s!("vs_5_1")).unwrap();
    // SAFETY: the shader and embedded signature are live through creation;
    // the pipeline description only borrows the root signature.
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
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }).unwrap();
        (root, pso)
    };
    crate::pipeline::host::HostPipeline {
        compute: false, mesh: false, mesh_compute: None, writes_buffers: false, stores_textures: false, pso, root, loaded: false, _pso_lease: None, workload_identity: None,
        // This synthetic VS has no resource accesses or buffer stores.
        stages: Vec::new(), slots: 0, inputs: Vec::new(), rects: false, over: false,
        packed_vertex: false,
        packed_proof: None,
        recovered_proof: 0,
        rect_inputs: Default::default(),
        recorded: Default::default(),
        name: "batch draw boundary".into(), state: "no targets or depth".into(),
        bake_shader: Default::default(), stamp: None,
    }
}

fn after_dispatch_write(boundary: Boundary) {
    let counted = matches!(boundary, Boundary::Count);
    assert_eq!(batches(), 2, "run in a fresh process with VICTORY_INDIRECT_BATCH=2");
    assert!(!crate::asked_for!("VICTORY_RESIDENT_ASYNC"), "the test submits directly; disable async residency");
    let host = host().expect("a host GPU is required");
    let _messages = host.device.cast::<ID3D12InfoQueue>().expect("enable the D3D12 debug layer");
    assert_eq!(host.log_messages(), None, "device setup");
    let worker = shader(host, WORKER);
    let writer = shader(host, WRITER);
    let draw = matches!(boundary, Boundary::Draw).then(|| drawing(host));
    let list = host.new_list().unwrap();

    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    const LEN: usize = 1 << 20;
    const WRITE_WATCH: u32 = 0x20_0000;
    // SAFETY: a private test mapping, retained until this process exits.
    let base = unsafe {
        VirtualAlloc(std::ptr::null(), LEN, MEM_COMMIT | MEM_RESERVE | WRITE_WATCH, PAGE_READWRITE)
    };
    assert!(!base.is_null());
    let start = base as u64;
    crate::shadow::register(0x9800 + boundary as usize, start, LEN as u64);
    let source = crate::shadow::find(start, 128).expect("the title argument copy");
    assert!(source.carded(), "use VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_CARD_BUFFERS_MIN_KB=64");
    assert_eq!(source.offset(start), 0, "this fixture uses a dedicated copy");
    for address in [start, start + 4, start + 15, start + 127] {
        assert_eq!(super::draw_buffer_offset_with(&source, address, true),
            super::draw_buffer_offset_with(&source, address, false));
    }

    let mut words = [0u32; 32];
    words[0..3].copy_from_slice(&[1, 1, 1]);
    words[8..11].copy_from_slice(&[1, 1, 1]);
    words[16..19].copy_from_slice(&[0, 1, 1]);
    words[24] = 1; // The counted call's count.
    let (upload, upload_data) = host.upload_buffer(128).unwrap();
    let (hits, hits_data) = host.shared_buffer(64).unwrap();
    let (observed, observed_data) = host.shared_buffer(12).unwrap();
    // The count is in the source too: it must be readable by the clamp and
    // ExecuteIndirect. Every clamp leaves the source in this read state.
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
    // SAFETY: all mappings have the stated sizes, no work is in flight,
    // and the open list owns these live buffers through its fence.
    unsafe {
        std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), base.cast::<u8>(), 128);
        std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), upload_data, 128);
        std::ptr::write_bytes(hits_data, 0, 64);
        list.list.CopyBufferRegion(&source.buffer, 0, &upload, 0, 128);
        list.list.ResourceBarrier(&[transition(&source.buffer, D3D12_RESOURCE_STATE_COPY_DEST, read)]);
    }
    // Refresh requests use the production path; this fixture initialized
    // the host copy explicitly and submits its GPU commands directly.
    let mut state = State::default();
    let consume = |selected: &(Option<super::indirect::Lent>, u64, u32, bool), max: u32, count: bool, slot: u32| {
        let signature = host_signature(2, selected.2).unwrap();
        // SAFETY: the signature matches the returned record stride; every
        // resource and the worker pipeline live through the submission.
        unsafe {
            list.list.SetComputeRootSignature(&worker.0);
            list.list.SetPipelineState(&worker.1);
            list.list.SetComputeRoot32BitConstant(0, slot * 4, 0);
            list.list.SetComputeRootUnorderedAccessView(1, hits.GetGPUVirtualAddress());
            list.list.ExecuteIndirect(
                signature.as_ref(), max, selected.0.as_deref().unwrap_or(&source.buffer), selected.1,
                count.then_some(&source.buffer), if count { 96 } else { 0 },
            );
        }
    };
    let first = state.indirect_arguments(&list, (2, 32, 1), &source, start, None, || false).unwrap();
    consume(&first, 1, false, 0);
    state.buffers_written();

    // Change roots before making an old clamp SRV writable. The next clamp
    // rebinds that source after its write, satisfying STATIC_WHILE_SET.
    // SAFETY: an open list, live shader/resources, and a 12-byte write at
    // byte 32 inside the dedicated argument buffer.
    unsafe {
        list.list.SetComputeRootSignature(&writer.0);
        list.list.SetPipelineState(&writer.1);
        list.list.ResourceBarrier(&[transition(&source.buffer, read, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.list.SetComputeRootUnorderedAccessView(0, source.buffer.GetGPUVirtualAddress());
        list.list.Dispatch(1, 1, 1);
        list.list.ResourceBarrier(&[transition(&source.buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, read)]);
    }
    state.buffers_written();
    if let Some(p) = &draw {
        // Exercise the callback every actual direct draw uses, after a
        // real DrawInstanced. This does not run State::prepare/bind.
        // SAFETY: the resource-free VS, root and list live through the
        // fence; no input, target or depth resource is needed.
        unsafe {
            list.list.SetGraphicsRootSignature(&p.root);
            list.list.SetPipelineState(&p.pso);
            list.list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: 1.0, Height: 1.0, MaxDepth: 1.0, ..Default::default()
            }]);
            list.list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: 1, bottom: 1 }]);
            list.list.DrawInstanced(3, 1, 0, 0);
        }
        state.drew(Some(p));
    } else {
        let counter = (source.clone(), start + 96);
        let max = if counted { 1 } else { 2 };
        let middle = state.indirect_arguments(
            &list, (2, 32, max), &source, start + 32, counted.then_some(&counter), || false,
        ).unwrap();
        consume(&middle, max, counted, 1);
        state.buffers_written();
    }
    let last = state.indirect_arguments(&list, (2, 32, 1), &source, start + 32, None, || false).unwrap();
    consume(&last, 1, false, 2);
    state.buffers_written();

    // SAFETY: these barriers/copies follow all consumers; they cannot
    // repair a stale batch. The source is restored for any later use.
    unsafe {
        list.list.ResourceBarrier(&[transition(&source.buffer, read, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.list.CopyBufferRegion(&observed, 0, &source.buffer, 32, 12);
        list.list.ResourceBarrier(&[transition(&source.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, read)]);
    }
    list.close();
    // SAFETY: the closed list, all resources and pipelines stay alive
    // until the fence; async residency was explicitly excluded above.
    unsafe {
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        host.queue().ExecuteCommandLists(&[Some(list.list.cast::<ID3D12CommandList>().unwrap())]);
        host.queue().Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        let done = WaitForSingleObject(event, 10_000);
        CloseHandle(event).unwrap();
        assert_eq!(done, WAIT_OBJECT_0, "argument consumption fence");
    }
    assert_eq!(host.log_messages(), None, "argument producer/clamp/consumer states");
    // SAFETY: the completed fence precedes these reads of mapped dwords.
    let (written, executions) = unsafe {
        (
            std::array::from_fn::<_, 3, _>(|i| observed_data.cast::<u32>().add(i).read_volatile()),
            std::array::from_fn::<_, 3, _>(|i| hits_data.cast::<u32>().add(i).read_volatile()),
        )
    };
    assert_eq!(written, [7, 1, 1], "the GPU writer changed the argument record");
    assert_eq!(executions[0], 1, "the first batch executes its original record");
    assert_eq!(executions[1], if draw.is_some() { 0 } else { 7 }, "the individual clamp observes the GPU writer");
    assert_eq!(executions[2], 7, "the later simple dispatch must not reuse the batch from before the write");
}

#[test]
#[ignore = "wants diagnostics, VICTORY_D3D12_DEBUG=1 VICTORY_INDIRECT_BATCH=2 VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_CARD_BUFFERS_MIN_KB=64 VICTORY_RESIDENT_ASYNC=0 and a process of its own"]
fn counted_clamp_ends_batch_after_dispatch_write() {
    after_dispatch_write(Boundary::Count);
}

#[test]
#[ignore = "wants diagnostics, VICTORY_D3D12_DEBUG=1 VICTORY_INDIRECT_BATCH=2 VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_CARD_BUFFERS_MIN_KB=64 VICTORY_RESIDENT_ASYNC=0 and a process of its own"]
fn multi_record_clamp_ends_batch_after_dispatch_write() {
    after_dispatch_write(Boundary::Multiple);
}

#[test]
#[ignore = "wants diagnostics, VICTORY_D3D12_DEBUG=1 VICTORY_INDIRECT_BATCH=2 VICTORY_RELAY=2 VICTORY_RELAY_COPY=1 VICTORY_CARD_BUFFERS_MIN_KB=64 VICTORY_RESIDENT_ASYNC=0 and a process of its own"]
fn direct_draw_ends_batch_after_dispatch_write() {
    after_dispatch_write(Boundary::Draw);
}
