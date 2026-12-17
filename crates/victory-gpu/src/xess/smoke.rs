//! Opt-in, standalone hardware smoke. No title, host singleton, or game data.
//! Run in an isolated test process with VICTORY_XESS_FG=1 and an absolute
//! VICTORY_XESS_DIR. Run in separate processes with VICTORY_XESS_DEFER_TAG=0
//! and =1 (the switch is cached), exercising real title-compatible formats.
//! A real, visible window avoids DXGI occlusion.

use super::*;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const RENDER: [u32; 2] = [WIDTH / 2, HEIGHT / 2];
const OUTPUT: [u32; 2] = [WIDTH, HEIGHT];
const COLOR: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: this window is owned by the current test thread.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn window() -> windows::core::Result<Window> {
    // SAFETY: the predefined STATIC class needs no registration. The HWND
    // is owned and pumped by this test thread, and released after the proxy.
    unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("VIctory XeSS-FG smoke"),
            WS_POPUP | WS_VISIBLE, 32, 32, WIDTH as i32, HEIGHT as i32,
            None, None, None, None).map(Window)
    }
}

fn pump() {
    let mut msg = MSG::default();
    // SAFETY: only messages for this test thread; no other window is owned.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]), Height: size[1], DepthOrArraySize: 1, MipLevels: 1,
        Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags, ..Default::default()
    };
    let mut resource = None;
    // SAFETY: initialized descriptors and writable COM output.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource)? };
    Ok(resource.expect("successful resource creation returned null"))
}

fn wait_gpu(queue: &ID3D12CommandQueue, fence: &ID3D12Fence, device: &ID3D12Device, value: u64) {
    // SAFETY: direct queue and fence outlive all submitted command lists.
    let signal = unsafe { queue.Signal(fence, value) };
    let start = Instant::now();
    loop {
        // SAFETY: the owned device/fence are valid throughout the wait.
        let (completed, removed) = unsafe { (fence.GetCompletedValue(), device.GetDeviceRemovedReason()) };
        if signal.is_err() || removed.is_err() || completed == u64::MAX || start.elapsed().as_secs() >= 10 {
            // The isolated process must not unwind through resources which
            // may still be in use on the GPU. Report the actual reason first.
            eprintln!("XeSS smoke GPU failure: signal={signal:?}, removed={removed:?}, fence={completed}/{value}");
            std::process::abort();
        }
        if completed >= value { break; }
        pump();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
#[ignore = "isolated real GPU/window test; VICTORY_XESS_FG=1, VICTORY_XESS_DIR=<absolute SDK bin>; --ignored --nocapture --test-threads=1"]
fn xess_d3d12_smoke() {
    assert!(asked(), "enable VICTORY_XESS_FG=1 before starting the isolated test");
    let window = window().expect("visible test window");
    // SAFETY: hardware objects, window, lists and texture resources are owned
    // by this test; each submitted list is fenced before reset/drop.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter = crate::host::chosen_adapter().unwrap_or_else(|| factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).unwrap());
        let adapter_desc = adapter.GetDesc1().unwrap();
        assert_eq!(adapter_desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0, "requires hardware GPU");
        println!("XeSS smoke adapter: {} (vendor {:#x})", String::from_utf16_lossy(&adapter_desc.Description).trim_end_matches('\0'), adapter_desc.VendorId);
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
        let device = device.unwrap();
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let factory2: IDXGIFactory2 = factory.cast().unwrap();
        let desc = DXGI_SWAP_CHAIN_DESC1 { Width: WIDTH, Height: HEIGHT, Format: COLOR,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferCount: 2,
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD, ..Default::default() };
        // Declare session first so that chain is released first even on error.
        let (mut session, chain);
        (chain, session) = create_swapchain(&device, &queue, &factory2, window.0, &desc)
            .expect("XeSS proxy creation failed (SDK/device/driver); native fallback is not a passing smoke test");
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
        list.Close().unwrap();
        let depth = texture(&device, RENDER, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, READ).unwrap();
        let motion = texture(&device, RENDER, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, READ).unwrap();
        let color = texture(&device, OUTPUT, COLOR, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE).unwrap();
        let hudless = texture(&device, OUTPUT, COLOR, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST).unwrap();
        let rtvs: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 2, ..Default::default()
        }).unwrap();
        let dsvs: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default()
        }).unwrap();
        let motion_rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
        let color_rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: motion_rtv.ptr + device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize };
        let depth_dsv = dsvs.GetCPUDescriptorHandleForHeapStart();
        device.CreateRenderTargetView(&motion, None, motion_rtv);
        device.CreateRenderTargetView(&color, None, color_rtv);
        let depth_view = D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default()
        };
        device.CreateDepthStencilView(&depth, Some(&depth_view), depth_dsv);
        let mut generated = 0;
        let mut disabled = 0;
        let mut errors = Vec::new();
        let identity = crate::fg_cam::IDENTITY;
        let mut last_frame = Instant::now();
        for id in 1..=16u32 {
            pump();
            // Keep frame pace near 30 Hz, ahead of XeLL's own sleep.
            let left = std::time::Duration::from_millis(33).saturating_sub(last_frame.elapsed());
            std::thread::sleep(left);
            let frame_ms = last_frame.elapsed().as_secs_f32() * 1000.0;
            last_frame = Instant::now();
            // Exercise XeLL's simulation/submit markers from a different
            // thread than the present, without inventing simulation timing.
            let begun = std::thread::scope(|scope| scope.spawn(|| {
                sleep(id) && marker(id, 0) && marker(id, 6) && marker(id, 1)
            }).join().unwrap());
            assert!(begun && marker(id, 2), "XeLL simulation/submit start failed at {id}");
            allocator.Reset().unwrap();
            list.Reset(&allocator, None).unwrap();
            let back: ID3D12Resource = chain.GetBuffer(chain.GetCurrentBackBufferIndex()).unwrap();
            let trans = crate::host::transition;
            list.ResourceBarrier(&[
                trans(&depth, READ, D3D12_RESOURCE_STATE_DEPTH_WRITE),
                trans(&motion, READ, D3D12_RESOURCE_STATE_RENDER_TARGET),
                trans(&color, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET),
                trans(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.ClearDepthStencilView(depth_dsv, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, 0.5, 0, None);
            list.ClearRenderTargetView(motion_rtv, &[0.0; 4], None);
            list.ClearRenderTargetView(color_rtv, &[0.08, 0.12, 0.22, 1.0], None);
            // A static high-contrast scene with zero motion is consistent
            // across frames; no shader compiler or artificial title data.
            let rect = RECT { left: 160, top: 120, right: 960, bottom: 580 };
            list.ClearRenderTargetView(color_rtv, &[0.8, 0.6, 0.1, 1.0], Some(&[rect]));
            list.ResourceBarrier(&[
                trans(&depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, READ),
                trans(&motion, D3D12_RESOURCE_STATE_RENDER_TARGET, READ),
                trans(&color, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.CopyResource(&back, &color);
            // Exercise the production HUD-less COPY_DEST -> COPY_SOURCE tag
            // bracket; the next frame writes the same slot in COPY_DEST.
            list.CopyResource(&hudless, &color);
            list.ResourceBarrier(&[trans(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)]);
            let camera = Camera { jitter: [0.0; 2], motion_scale: [1.0; 2], render: RENDER, output: OUTPUT,
                near: 0.1, far: 100.0, fov_y: 1.0, reset: false,
                flags: crate::streamline::plan::FFX_DEPTH_INVERTED,
                view: Some(crate::fg_cam::Views { current: identity, previous: identity, told_apart: true }), dispatch_view: None };
            let expected = id != 6;
            // Frame 4 deliberately uses non-private resources. Even in
            // the deferred configuration their tags must be ONLY_NOW.
            let private = expected && id != 4;
            let snapshot = private.then(|| SnapshotLease::smoke_copy(&device, &list, &depth, &motion, RENDER)
                .expect("private title-format snapshots"));
            if id == 1 {
                let (allocated, logical) = crate::streamline::xess_snapshot_bytes();
                assert_eq!(logical, u64::from(RENDER[0]) * u64::from(RENDER[1]) * 12);
                assert!(allocated >= logical, "allocation info must cover both private textures");
                println!("XeSS private snapshot allocation={allocated} bytes, logical={logical} bytes");
            }
            let [depth_input, motion_input] = snapshot.as_ref().map(SnapshotLease::resources)
                .unwrap_or([(&depth, READ.0 as u32), (&motion, READ.0 as u32)]);
            let inputs = expected.then_some(FrameInputs { depth: depth_input, motion: motion_input,
                snapshot: snapshot.clone(), camera, frame_ms });
            let planes = Planes { base: (&color, D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32), overlay: None, size: OUTPUT, hdr_blend: false };
            let tagged = session.tag_frame(u64::from(id), id, &list, inputs, planes,
                Some((&hudless, D3D12_RESOURCE_STATE_COPY_DEST.0 as u32)), COLOR);
            let deferred = session.deferred.is_some();
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let submitted = marker(id, 3);
            let ready = session.present_begins(id, tagged && submitted);
            let marked = ready && marker(id, 4);
            // Frame 11 exercises late-disable with an otherwise valid ID.
            let ready = ready && ((marked && id != 11) || session.disable_for_present(id));
            let result = ready.then(|| chain.Present(0, DXGI_PRESENT(0)));
            let ended = !marked || marker(id, 5);
            let presented = result.is_some_and(|hr| hr.0 == 0);
            session.present_ends(id, presented);
            wait_gpu(&queue, &fence, &device, u64::from(id));
            // This standalone test waited on a fence AFTER Present. The
            // host instead retains the pair in its next ordered list.
            if presented && !session.failed() {
                session.previous_retained = session.previous_deferred.is_some();
            }
            drop(back);
            let mut status = abi::PresentStatus::default();
            let status_code = if presented { (session.api.last_status)(session.handle, &mut status) } else { -1 };
            println!("XeSS frame {id}: tags={tagged}, deferred={deferred}, present={result:?}, status={status_code}, interpolation={}, enabled={}, frames={}",
                status.fg_result, status.fg_enabled, status.frames_presented);
            if !ready || !presented || !submitted || !marked || !ended || tagged != expected || deferred != (defer_tag() && private)
                || status_code < 0 || status_code == 5 || !(1..=2).contains(&status.frames_presented)
                || status.fg_result < 0 || session.failed() {
                errors.push(format!("frame {id}: tags={tagged}, expected={expected}, submitted={submitted}, marked={marked}, ended={ended}, present={result:?}, status={status_code}, fg_result={}", status.fg_result));
                break;
            }
            if id == 6 || id == 11 {
                disabled += 1;
                if status.fg_enabled != 0 || status.frames_presented != 1 {
                    errors.push(format!("frame {id}: pass-through not confirmed"));
                }
            } else if status.fg_enabled != 0 && status.frames_presented == 2 {
                generated += 1;
            }
            if id == 8 {
                assert!(session.resizing(), "FG disable before resize");
                chain.ResizeBuffers(2, WIDTH, HEIGHT, COLOR, DXGI_SWAP_CHAIN_FLAG(0)).expect("proxy resize");
            }
        }
        let off = session.resizing();
        wait_gpu(&queue, &fence, &device, 17);
        drop(list);
        drop(allocator);
        drop(chain);
        drop(session);
        assert!(!BROKEN.load(Ordering::Acquire), "proxy shutdown or control transition failed");
        assert!(off && errors.is_empty(), "XeSS smoke errors: {errors:?}");
        assert_eq!(disabled, 2, "both pass-through cases must be tested");
        assert!(generated >= 2, "SDK did not generate frames: {generated}/16");
        assert_eq!(crate::streamline::xess_snapshot_bytes(), (0, 0), "private smoke allocations must retire after GPU idle and proxy destroy");
        println!("XeSS smoke passed: deferred={}, {generated} generated-frame presents, {disabled} explicit pass-through presents", defer_tag());
    }
}
