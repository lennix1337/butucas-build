//! Isolated NVIDIA/debug gate for the real statistics recording machinery.
//! It uses synthetic HLSL and native PSOs, not title programs or guessed metadata.
//! Direct/immediate calls use HostList's production query primitives; held runs
//! additionally pass through flush_indirect -> record_held. State::prepare and
//! the title's shader/pipeline translator are outside this fixture's scope.
#![allow(clippy::undocumented_unsafe_blocks)]

use super::*;
use crate::host::{Host, transition};
use crate::indirect::merge;
use std::ffi::{CStr, c_void};
use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PCSTR;

const WIDTH: u32 = 16;
const HEIGHT: u32 = 16;
const PITCH: usize = 256;
const KIND: u32 = D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH.0 as u32;
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=2,b0), UAV(u0,flags=DATA_VOLATILE)"
cbuffer Controls : register(b0) { uint mode; uint reserved; }
RWByteAddressBuffer hits : register(u0);
struct Vertex { float4 position : SV_Position; };
struct Primitive { bool culled : SV_CullPrimitive; };
[RootSignature(RS)]
[outputtopology("triangle")]
[numthreads(32,1,1)]
void ms(uint lane : SV_GroupIndex,
        out vertices Vertex vertices[3], out indices uint3 indices[1],
        out primitives Primitive primitives[1]) {
    SetMeshOutputCounts(3,1);
    if (lane < 3) {
        float2 positions[3] = { float2(-1,-1), float2(-1,3), float2(3,-1) };
        vertices[lane].position = float4(positions[lane],0.5,1);
    }
    if (lane == 0) {
        indices[0] = mode == 1 ? uint3(0,0,0) : uint3(0,1,2);
        primitives[0].culled = mode == 2;
    }
}
[RootSignature(RS)]
float4 ps() : SV_Target {
    uint previous;
    hits.InterlockedAdd(0,1,previous);
    if (mode == 3) discard;
    return float4(1,0,0,1);
}
"#;

#[derive(Debug)]
pub(crate) struct Snapshot {
    pub calls: u64,
    pub queries: usize,
    pub groups: usize,
    pub slots: Vec<u32>,
    pub submitted: u64,
    pub reported: u64,
    pub readable: bool,
    pub values: Vec<[u64; 14]>,
    pub physical: Vec<u64>,
    pub merged: Vec<u64>,
    pub requested: Vec<u64>,
}

impl Recording {
    pub(crate) fn test_snapshot(&self) -> Snapshot {
        // SAFETY: the enclosing HostList helper holds Deferred. The fence is
        // retained by the recording, and MAX is rejected by releasable.
        let complete = self
            .fence
            .as_ref()
            .map_or(0, |f| unsafe { f.GetCompletedValue() });
        let readable =
            self.closed && self.progress.submitted != 0 && self.progress.releasable(complete);
        let values = if readable {
            self.read()
                .expect("completed statistics readback")
                .into_iter()
                .map(|v| v.words)
                .collect()
        } else {
            Vec::new()
        };
        Snapshot {
            calls: self.calls,
            queries: self.queries.len(),
            groups: self.groups.len(),
            slots: self.queries.iter().map(|q| q.slot).collect(),
            submitted: self.progress.submitted,
            reported: self.progress.reported,
            readable,
            values,
            physical: self.groups.iter().map(|g| g.calls.physical).collect(),
            merged: self.groups.iter().map(|g| g.calls.merged).collect(),
            requested: self
                .groups
                .iter()
                .map(|g| g.calls.requested_records)
                .collect(),
        }
    }
}

struct DebugCapture {
    queue: ID3D12InfoQueue1,
    cookie: Option<u32>,
}

static NOTES: Mutex<Vec<(i32, i32, String)>> = Mutex::new(Vec::new());

unsafe extern "system" fn debug_note(
    category: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    id: D3D12_MESSAGE_ID,
    description: PCSTR,
    context: *mut c_void,
) {
    if severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0 {
        return;
    }
    let description = if description.0.is_null() {
        "<no description>".into()
    } else {
        // SAFETY: D3D12 owns this terminated text until the callback returns.
        unsafe { CStr::from_ptr(description.0.cast()) }
            .to_string_lossy()
            .into_owned()
    };
    // SAFETY: the callback is registered with the static NOTES mutex.
    let notes = unsafe { &*context.cast::<Mutex<Vec<(i32, i32, String)>>>() };
    notes.lock().unwrap_or_else(|e| e.into_inner()).push((
        severity.0,
        id.0,
        format!("id={} category={}: {description}", id.0, category.0),
    ));
}

impl DebugCapture {
    fn new(device: &ID3D12Device) -> Self {
        let queue: ID3D12InfoQueue1 = device.cast().expect("debug callback support is required");
        let mut cookie = 0;
        // SAFETY: exact SDK ABI; static context survives every callback and even
        // an unregister failure. IGNORE_FILTERS also captures suppressed errors.
        unsafe {
            queue.RegisterMessageCallback(
                Some(debug_note),
                D3D12_MESSAGE_CALLBACK_IGNORE_FILTERS,
                (&NOTES as *const Mutex<Vec<(i32, i32, String)>>)
                    .cast_mut()
                    .cast(),
                &mut cookie,
            )
        }
        .expect("register debug callback");
        Self {
            queue,
            cookie: Some(cookie),
        }
    }

    fn finish(mut self) {
        // SAFETY: our registration. No notes lock is held while unregistering.
        unsafe {
            self.queue
                .UnregisterMessageCallback(self.cookie.take().unwrap())
        }
        .expect("unregister debug callback");
        let notes = std::mem::take(&mut *NOTES.lock().unwrap_or_else(|e| e.into_inner()));
        for (_, _, text) in &notes {
            eprintln!("mesh stats debug: {text}");
        }
        // The intentional zero-group control produces this warning once with
        // queries and once without. All other warnings/errors still fail.
        let expected_empty = |note: &&(i32, i32, String)| {
            note.0 == D3D12_MESSAGE_SEVERITY_WARNING.0
                && note.1 == D3D12_MESSAGE_ID_EMPTY_DISPATCH.0
        };
        assert_eq!(notes.iter().filter(expected_empty).count(), 2);
        let unexpected: Vec<_> = notes.iter().filter(|note| !expected_empty(note)).collect();
        assert!(
            unexpected.is_empty(),
            "D3D12 warnings/errors: {unexpected:#?}"
        );
        eprintln!("mesh stats debug expected_empty_dispatch=2 unexpected=0");
        // SAFETY: live InfoQueue; discarded notes would make a clean gate unreliable.
        assert_eq!(
            unsafe { self.queue.GetNumMessagesDiscardedByMessageCountLimit() },
            0
        );
    }
}
impl Drop for DebugCapture {
    fn drop(&mut self) {
        if let Some(cookie) = self.cookie.take() {
            // SAFETY: cleanup for a failed assertion; context remains static.
            if let Err(error) = unsafe { self.queue.UnregisterMessageCallback(cookie) } {
                if std::thread::panicking() {
                    eprintln!("debug cleanup failed: {error}");
                } else {
                    panic!("debug cleanup failed: {error}");
                }
            }
        }
    }
}

fn compile(entry: &str, target: &str) -> Vec<u8> {
    let dxc = std::env::var_os("VICTORY_PC_DXC")
        .map(PathBuf::from)
        .or_else(|| {
            victory_shader::emit::validator::Validator::default_path()
                .map(|p| p.with_file_name("dxc.exe"))
        })
        .expect("PC DXC path is required");
    assert!(dxc.is_file(), "PC DXC missing: {}", dxc.display());
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("mesh-statistics.hlsl");
    let output = directory.path().join("shader.dxil");
    std::fs::write(&input, SOURCE).unwrap();
    let result = std::process::Command::new(&dxc)
        .args(["-T", target, "-E", entry, "-Fo"])
        .arg(&output)
        .arg(&input)
        .output()
        .expect("run PC DXC for synthetic shader");
    assert!(
        result.status.success(),
        "DXC: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::read(output).unwrap()
}

fn pipeline(device: &ID3D12Device) -> (ID3D12RootSignature, ID3D12PipelineState) {
    let (ms, ps) = (compile("ms", "ms_6_5"), compile("ps", "ps_6_5"));
    // SAFETY: the compiled MS contains its root signature, as in indirect's
    // existing native pipeline fixtures. The blob outlives CreateRootSignature.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &ms) }.unwrap();
    #[repr(C, align(8))]
    struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);
    #[repr(C)]
    struct Stream {
        root: Sub<*mut c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
    }
    let mut blend = D3D12_BLEND_DESC::default();
    for target in &mut blend.RenderTarget {
        target.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    }
    let mut targets = D3D12_RT_FORMAT_ARRAY {
        NumRenderTargets: 1,
        ..Default::default()
    };
    targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    let bytecode = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
        pShaderBytecode: bytes.as_ptr().cast(),
        BytecodeLength: bytes.len(),
    };
    let mut stream = Stream {
        root: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
            root.as_raw(),
        ),
        ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, bytecode(&ms)),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, bytecode(&ps)),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
        raster: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
            D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
        ),
        depth: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
            D3D12_DEPTH_STENCIL_DESC::default(),
        ),
        targets: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
            targets,
        ),
        dsv: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
            DXGI_FORMAT_UNKNOWN,
        ),
        samples: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
            DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        ),
    };
    let description = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<Stream>(),
        pPipelineStateSubobjectStream: (&raw mut stream).cast(),
    };
    let device2: ID3D12Device2 = device.cast().unwrap();
    // SAFETY: stream subobjects are pointer-aligned, all bytecode and the root
    // survive the call; this is the same stream shape as emit::host's MS harness.
    let pso = unsafe { device2.CreatePipelineState(&description) }.unwrap();
    (root, pso)
}

fn buffer(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    bytes: usize,
    flags: D3D12_RESOURCE_FLAGS,
) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes as u64,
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
    let state = match heap {
        D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
        _ => D3D12_RESOURCE_STATE_COMMON,
    };
    let mut buffer = None;
    // SAFETY: valid buffer descriptor; default buffers start COMMON, and the
    // upload/readback heaps use their required immutable states.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut buffer,
        )
    }
    .unwrap();
    buffer.unwrap()
}

fn mapped_bytes(resource: &ID3D12Resource, bytes: usize) -> Vec<u8> {
    let mut data = std::ptr::null_mut();
    // SAFETY: caller has waited for all writers; resource is a READBACK buffer
    // containing at least bytes bytes, and is unmapped after copying.
    unsafe {
        resource
            .Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: bytes,
                }),
                Some(&mut data),
            )
            .unwrap();
        assert!(!data.is_null());
        let result = std::slice::from_raw_parts(data.cast::<u8>(), bytes).to_vec();
        resource.Unmap(0, Some(&D3D12_RANGE::default()));
        result
    }
}

#[derive(Clone, Copy, Debug)]
enum Route {
    Direct(u32),
    Twice,
    Indirect { records: u32, count: Option<u32> },
    Held,
}

struct Rig {
    host: &'static Host,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    signature: ID3D12CommandSignature,
    fence: ID3D12Fence,
    gate: ID3D12Fence,
    event: HANDLE,
    next: u64,
}
impl Rig {
    fn new(host: &'static Host) -> Self {
        let (root, pso) = pipeline(&host.device);
        let arg = D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH,
            ..Default::default()
        };
        let description = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: 12,
            NumArgumentDescs: 1,
            pArgumentDescs: &arg,
            NodeMask: 0,
        };
        // SAFETY: a standalone DispatchMesh signature uses no root arguments.
        let mut signature = None;
        let (fence, gate, event) = unsafe {
            host.device
                .CreateCommandSignature(&description, None, &mut signature)
                .unwrap();
            (
                host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(),
                host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(),
                CreateEventW(None, false, false, None).unwrap(),
            )
        };
        Self {
            host,
            root,
            pso,
            signature: signature.unwrap(),
            fence,
            gate,
            event,
            next: 0,
        }
    }
    fn identity(&self) -> Identity {
        Identity {
            pso: self.pso.as_raw() as usize,
            name: "synthetic native mesh statistics".into(),
            shaders: "synthetic HLSL MS6.5 and PS6.5".into(),
            truncated: false,
        }
    }
    fn submit(&mut self, case: &Case) -> u64 {
        self.next += 1;
        case.list.mesh_stats_test_submitted(self.next, &self.fence);
        let command: ID3D12CommandList = case.list.list.cast().unwrap();
        // SAFETY: the closed list, allocator and all resources remain in Case.
        // The test uses only the host Direct queue and signals behind its work.
        unsafe {
            self.host.queue().ExecuteCommandLists(&[Some(command)]);
            self.host.queue().Signal(&self.fence, self.next).unwrap();
        }
        self.next
    }
    fn wait(&self, value: u64) {
        // SAFETY: test-owned fence/event. A finite timeout fails the gate instead
        // of treating a hang or device removal as a valid zero-valued result.
        unsafe {
            self.fence.SetEventOnCompletion(value, self.event).unwrap();
            assert_eq!(
                WaitForSingleObject(self.event, 10_000),
                WAIT_OBJECT_0,
                "GPU fence timeout"
            );
            let complete = self.fence.GetCompletedValue();
            assert_ne!(complete, u64::MAX, "device removed");
            assert!(complete >= value);
        }
    }
    fn finish(&mut self, case: &Case) {
        let value = self.submit(case);
        self.wait(value);
        case.list.mesh_stats_test_land(&self.fence);
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        // SAFETY: the test has waited for its final submission before success.
        unsafe { CloseHandle(self.event) }.unwrap();
    }
}

struct Case {
    list: HostList,
    image: ID3D12Resource,
    counter_back: ID3D12Resource,
    _target: ID3D12Resource,
    _counter: ID3D12Resource,
    _input: ID3D12Resource,
    _rtvs: ID3D12DescriptorHeap,
    initial_counter: Vec<u8>,
}
impl Case {
    fn new(rig: &Rig, route: Route, mode: u32, queried: bool) -> Self {
        let device = &rig.host.device;
        let list = rig.host.new_list().unwrap();
        let image = buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            PITCH * HEIGHT as usize,
            D3D12_RESOURCE_FLAG_NONE,
        );
        let counter_back = buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            64,
            D3D12_RESOURCE_FLAG_NONE,
        );
        let counter = buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            64,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        );
        let input = buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            128,
            D3D12_RESOURCE_FLAG_NONE,
        );
        let mut bytes = [0xa5; 128];
        bytes[..4].fill(0);
        for (index, word) in [1u32, 1, 1, 1, 1, 1].into_iter().enumerate() {
            bytes[16 + index * 4..20 + index * 4].copy_from_slice(&word.to_le_bytes());
        }
        let count = match route {
            Route::Indirect {
                count: Some(count), ..
            } => count,
            _ => 2,
        };
        bytes[64..68].copy_from_slice(&count.to_le_bytes());
        let mut target = None;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(WIDTH),
            Height: HEIGHT,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        // SAFETY: resource creation and initialization happen before submission;
        // the upload pointer is writable for all 128 initialized bytes.
        let (target, rtvs, rtv) = unsafe {
            let mut pointer = std::ptr::null_mut();
            input
                .Map(0, Some(&D3D12_RANGE::default()), Some(&mut pointer))
                .unwrap();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast::<u8>(), bytes.len());
            input.Unmap(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: bytes.len(),
                }),
            );
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    Some(&D3D12_CLEAR_VALUE {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
                    }),
                    &mut target,
                )
                .unwrap();
            let target: ID3D12Resource = target.unwrap();
            let rtvs: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&target, None, rtv);
            (target, rtvs, rtv)
        };
        // SAFETY: all native bindings and barriers are explicit. The argument
        // upload stays GENERIC_READ; counter and target return to COMMON at end
        // so replaying this same closed recording has identical state contracts.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(
                    &target,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                ),
                transition(
                    &counter,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ),
            ]);
            list.list.CopyBufferRegion(&counter, 0, &input, 0, 64);
            list.list.ResourceBarrier(&[transition(
                &counter,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            list.list.ClearRenderTargetView(rtv, &[0.0; 4], None);
            list.list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: WIDTH as f32,
                Height: HEIGHT as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            list.list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: WIDTH as i32,
                bottom: HEIGHT as i32,
            }]);
            list.list.SetPipelineState(&rig.pso);
            list.list.SetGraphicsRootSignature(&rig.root);
            list.list
                .SetGraphicsRoot32BitConstants(0, 2, [mode, 0].as_ptr().cast(), 0);
            list.list
                .SetGraphicsRootUnorderedAccessView(1, counter.GetGPUVirtualAddress());
        }
        let begin = |operation| {
            queried
                .then(|| {
                    list.begin_mesh_stats(
                        rig.pso.as_raw() as usize,
                        || rig.identity(),
                        operation,
                        crate::queue::presented() + 1,
                    )
                })
                .flatten()
        };
        let native: ID3D12GraphicsCommandList6 = list.list.cast().unwrap();
        match route {
            Route::Direct(groups) => {
                let ticket = begin(Operation::Direct(groups));
                // SAFETY: real native mesh PSO/root/RTV/UAV are bound above.
                unsafe { native.DispatchMesh(groups, 1, 1) };
                list.end_mesh_stats(ticket);
            }
            Route::Twice => {
                for _ in 0..2 {
                    let ticket = begin(Operation::Direct(1));
                    // SAFETY: same complete native binding, no state changes.
                    unsafe { native.DispatchMesh(1, 1, 1) };
                    list.end_mesh_stats(ticket);
                }
            }
            Route::Indirect { records, count } => {
                let ticket = begin(Operation::Indirect {
                    records,
                    counted: count.is_some(),
                    merged: false,
                });
                // SAFETY: 12-byte records at 16 and 28, optional count at 64;
                // all are in the retained GENERIC_READ upload and in bounds.
                unsafe {
                    list.list.ExecuteIndirect(
                        &rig.signature,
                        records,
                        &input,
                        16,
                        count.map(|_| &input),
                        if count.is_some() { 64 } else { 0 },
                    )
                };
                list.end_mesh_stats(ticket);
            }
            Route::Held => {
                let first = merge::Call {
                    calls: 0,
                    rebinds: [0, 0],
                    kind: KIND,
                    pipeline: rig.pso.as_raw() as usize,
                    single: true,
                    alone: false,
                    clamped: false,
                    epoch: list.epoch(),
                    buffer: input.as_raw() as usize,
                    at: 16,
                    step: 12,
                };
                let mut run = merge::Run::of(&first, list.epoch());
                let second = merge::Call { at: 28, ..first };
                assert_eq!(merge::verdict(Some(&run), &second), merge::Verdict::Joins);
                run.join(&second, list.epoch());
                *list.indirect_run() = Some((
                    run,
                    Some(merge::Held {
                        signature: rig.signature.clone(),
                        buffer: input.clone(),
                        straight_backing: true,
                        workload_owner: None, workload_stride: 0,
                        stats: queried.then(|| rig.identity()),
                    }),
                ));
                list.hold_indirect();
                list.flush_indirect(); // production record_held owns Begin/End
            }
        }
        // SAFETY: transitions order all PS UAV writes and rendering before the
        // copies. The buffer-copy and texture-copy targets are READBACK/COPY_DEST.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(
                    &counter,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ),
                transition(
                    &target,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ),
            ]);
            list.list
                .CopyBufferRegion(&counter_back, 0, &counter, 0, 64);
            let destination = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&image),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: WIDTH,
                            Height: HEIGHT,
                            Depth: 1,
                            RowPitch: PITCH as u32,
                        },
                    },
                },
            };
            let source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&target),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.list
                .CopyTextureRegion(&destination, 0, 0, 0, &source, None);
            list.list.ResourceBarrier(&[
                transition(
                    &counter,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
                transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
            ]);
        }
        list.close(); // real close_bookkeeping resolves only completed queries
        Self {
            list,
            image,
            counter_back,
            _target: target,
            _counter: counter,
            _input: input,
            _rtvs: rtvs,
            initial_counter: bytes[..64].to_vec(),
        }
    }

    fn output(&self) -> (Vec<u8>, u32) {
        let rows = mapped_bytes(&self.image, PITCH * HEIGHT as usize);
        let pixels = rows
            .as_chunks::<PITCH>()
            .0
            .iter()
            .flat_map(|row| row[..WIDTH as usize * 4].iter().copied())
            .collect();
        let counter = mapped_bytes(&self.counter_back, 64);
        assert_eq!(
            &counter[4..],
            &self.initial_counter[4..],
            "PS counter guard bytes"
        );
        (pixels, u32::from_le_bytes(counter[..4].try_into().unwrap()))
    }
}

fn setup() -> (&'static Host, DebugCapture) {
    assert!(
        crate::host::made_host().is_none(),
        "run this gate alone in a new process"
    );
    assert!(
        !crate::switch::on("VICTORY_D3D12_WARP"),
        "NVIDIA hardware is required"
    );
    assert!(
        enabled(),
        "set VICTORY_MESH_STATS=1 and VICTORY_INDIRECT_TRACE"
    );
    let directory = PathBuf::from(std::env::var_os("VICTORY_INDIRECT_TRACE").unwrap());
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("go"), b"synthetic hardware gate\n").unwrap();
    assert!(super::super::trace::stats_active(
        crate::queue::presented() + 1
    ));
    // SAFETY: no host device exists yet; the debug layer must be enabled first.
    unsafe {
        let mut debug: Option<ID3D12Debug> = None;
        D3D12GetDebugInterface(&mut debug).expect("debug layer is required");
        debug.unwrap().EnableDebugLayer();
    }
    let host = host().expect("hardware host device required");
    assert_eq!(
        host.log_messages(),
        None,
        "device setup must have no debug errors"
    );
    let debug = DebugCapture::new(&host.device);
    // SAFETY: adapter/feature queries use live objects and correctly sized structures.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByLuid(host.device.GetAdapterLuid())
            .unwrap();
        let description = adapter.GetDesc1().unwrap();
        assert_eq!(
            description.VendorId, 0x10de,
            "this gate requires the NVIDIA adapter"
        );
        assert_eq!(description.Flags & 2, 0, "software adapter");
        eprintln!(
            "mesh stats adapter {:04x}:{:04x}",
            description.VendorId, description.DeviceId
        );
        let mut options7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        host.device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS7,
                (&raw mut options7).cast(),
                size_of_val(&options7) as u32,
            )
            .unwrap();
        assert_ne!(
            options7.MeshShaderTier,
            D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
        );
    }
    assert_eq!(
        size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>(),
        RESULT_BYTES
    );
    assert!(
        backing().is_some(),
        "OPTIONS9 and the full 32768-slot native backing are required"
    );
    (host, debug)
}

#[test]
#[ignore = "NVIDIA mesh statistics + PC DXC + debug callback; run alone by exact name with diagnostics and probe env"]
fn native_mesh_statistics_cover_outputs_physical_runs_and_replay() {
    let (host, debug) = setup();
    let mut rig = Rig::new(host);
    let initial_live = POOL.lock().unwrap_or_else(|e| e.into_inner()).slots.live;
    let scenarios = [
        ("visible_direct", Route::Direct(1), 0),
        ("visible_two_groups", Route::Direct(2), 0),
        ("same_pso_twice", Route::Twice, 0),
        (
            "immediate",
            Route::Indirect {
                records: 1,
                count: None,
            },
            0,
        ),
        (
            "counted_one",
            Route::Indirect {
                records: 2,
                count: Some(1),
            },
            0,
        ),
        (
            "counted_two",
            Route::Indirect {
                records: 2,
                count: Some(2),
            },
            0,
        ),
        ("held_merged", Route::Held, 0),
        ("dispatch_zero", Route::Direct(0), 0),
        ("degenerate", Route::Direct(1), 1),
        ("primitive_cull", Route::Direct(1), 2),
        ("pixel_discard", Route::Direct(1), 3),
    ];
    let mut observed = Vec::new();
    for (name, route, mode) in scenarios {
        let baseline = Case::new(&rig, route, mode, false);
        rig.finish(&baseline);
        let expected = baseline.output();
        let queried = Case::new(&rig, route, mode, true);
        rig.finish(&queried);
        assert_eq!(queried.output(), expected, "query insertion changed {name}");
        let state = queried.list.mesh_stats_test_snapshot();
        assert!(state.readable);
        assert_eq!(state.groups, 1);
        let physical = if matches!(route, Route::Twice) { 2 } else { 1 };
        assert_eq!(state.calls, physical);
        assert_eq!(state.queries, physical as usize);
        assert_eq!(state.physical, vec![physical]);
        assert_eq!((state.submitted, state.reported), (1, 1));
        if matches!(route, Route::Held) {
            assert_eq!(state.merged, vec![1]);
            assert_eq!(state.requested, vec![2]);
        }
        let words = state.values[0];
        let pixels = &expected.0;
        if name == "dispatch_zero" || mode != 0 {
            assert!(
                pixels.iter().all(|&byte| byte == 0),
                "{name} must leave the cleared target"
            );
        } else {
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|&pixel| pixel == [255, 0, 0, 255]),
                "{name} visible triangle"
            );
        }
        if name == "dispatch_zero" || mode == 1 || mode == 2 {
            assert_eq!(expected.1, 0, "{name} PS side effects");
            assert_eq!(words[7], 0, "{name} PS invocations");
        } else {
            let groups = match route {
                Route::Direct(groups) => groups,
                Route::Twice | Route::Held => 2,
                Route::Indirect { records, count } => {
                    count.map_or(records, |count| count.min(records))
                }
            };
            assert_eq!(
                expected.1,
                WIDTH * HEIGHT * groups,
                "{name} full-viewport PS UAV writes"
            );
            assert!(words[7] > 0, "{name} PS invocations");
        }
        if name == "dispatch_zero" {
            assert_eq!(words, [0; 14]);
        } else {
            assert!(words[12] > 0, "{name} MS activity");
        }
        eprintln!(
            "mesh stats {name}: raw14={words:?}, ps_hits={}, query_count={}, physical_calls={}",
            expected.1, state.queries, state.calls
        );
        observed.push((name, words));
        drop(queried);
        drop(baseline);
        assert_eq!(
            POOL.lock().unwrap_or_else(|e| e.into_inner()).slots.live,
            initial_live
        );
    }
    let one = observed[0].1;
    let two = observed[1].1;
    assert_eq!(
        one[13], 1,
        "one visible emitted primitive, without view instancing"
    );
    assert_eq!(
        two[12],
        one[12] * 2,
        "empirical MS counter scale for two known groups"
    );
    assert_eq!(
        two[13],
        one[13] * 2,
        "primitive scale without culling or view instancing"
    );
    for index in [2usize, 5, 6] {
        assert_eq!(
            observed[index].1, two,
            "two physical-equivalent groups: {}",
            observed[index].0
        );
    }
    for index in [3usize, 4] {
        assert_eq!(
            observed[index].1, one,
            "one physical-equivalent group: {}",
            observed[index].0
        );
    }
    match backing().unwrap().culled {
        "true" => assert_eq!(
            observed[9].1[13], one[13],
            "OPTIONS12 includes the culled primitive"
        ),
        "false" => assert_eq!(
            observed[9].1[13], 0,
            "OPTIONS12 excludes the culled primitive"
        ),
        _ => eprintln!(
            "MSPrimitives culled-primitive accounting is UNKNOWN; raw value {}",
            observed[9].1[13]
        ),
    }
    eprintln!(
        "mesh stats empirical unit: one known 32-thread group produced MSInvocations={}, MSPrimitives={}",
        one[12], one[13]
    );

    // A and B use one closed recording. B is queued behind a test gate so A is
    // complete while B is definitely not; production landing must not Map A.
    let replay = Case::new(&rig, Route::Held, 0, true);
    let a = rig.submit(&replay);
    rig.wait(a);
    // SAFETY: gate is test-owned and is signalled below before any assertion.
    unsafe { host.queue().Wait(&rig.gate, 1) }.unwrap();
    let b = rig.submit(&replay);
    replay.list.mesh_stats_test_land(&rig.fence);
    let waiting = replay.list.mesh_stats_test_snapshot();
    // SAFETY: release the queued B before assertions can unwind resources.
    unsafe { rig.gate.Signal(1) }.unwrap();
    rig.wait(b);
    replay.list.mesh_stats_test_land(&rig.fence);
    let landed = replay.list.mesh_stats_test_snapshot();
    assert_eq!(
        (waiting.submitted, waiting.reported, waiting.readable),
        (2, 0, false)
    );
    assert!(waiting.values.is_empty());
    assert_eq!((landed.submitted, landed.reported), (2, 2));
    assert_eq!(
        landed.queries, 1,
        "one physical merged run in the recording"
    );
    assert_eq!(
        landed.values,
        vec![two],
        "last result must not be multiplied by two submissions"
    );
    replay.list.reset();
    assert_eq!(replay.list.mesh_stats_test_snapshot().queries, 0);
    assert_eq!(
        POOL.lock().unwrap_or_else(|e| e.into_inner()).slots.live,
        initial_live
    );
    drop(replay);

    // Discard only diagnostic ownership while B is pending. The D3D12 command
    // list, allocator and every fixture resource stay alive, so this deliberately
    // tests quarantine without performing an illegal in-flight allocator Reset.
    let abandoned = Case::new(&rig, Route::Direct(1), 0, true);
    let old_slots = abandoned.list.mesh_stats_test_snapshot().slots;
    let a = rig.submit(&abandoned);
    rig.wait(a);
    // SAFETY: second gate point, released below before assertions.
    unsafe { host.queue().Wait(&rig.gate, 2) }.unwrap();
    let b = rig.submit(&abandoned);
    abandoned.list.mesh_stats_test_discard();
    let held_live = POOL.lock().unwrap_or_else(|e| e.into_inner()).slots.live;
    let reserve_before = prepare(two_queues::Engine::Direct);
    let before_slot = reserve_before.reservation.as_ref().and_then(|r| r.slot);
    drop(reserve_before);
    // SAFETY: release B and retain every native object through its fence.
    unsafe { rig.gate.Signal(2) }.unwrap();
    rig.wait(b);
    let reserve_after = prepare(two_queues::Engine::Direct); // production reap
    let after_slot = reserve_after.reservation.as_ref().and_then(|r| r.slot);
    drop(reserve_after);
    assert_eq!(held_live, initial_live + old_slots.len() as u32);
    assert!(before_slot.is_some_and(|slot| !old_slots.contains(&slot)));
    assert!(after_slot.is_some_and(|slot| old_slots.contains(&slot)));
    abandoned.list.reset();
    drop(abandoned);
    assert_eq!(
        POOL.lock().unwrap_or_else(|e| e.into_inner()).slots.live,
        initial_live
    );
    debug.finish();
}
