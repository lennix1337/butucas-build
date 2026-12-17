//! Standalone, opt-in real D3D12 execution. No game or host singleton.
use super::*;
use crate::dlss::Flags;
use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_12_0, Dxgi::*};
use std::time::{Duration, Instant};

fn make_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: u64::from(size[0]), Height: size[1], DepthOrArraySize: 1, MipLevels: 1,
        Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: flags, ..Default::default()
    };
    let mut resource = None;
    // SAFETY: valid descriptor and writable output.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource).unwrap() };
    resource.unwrap()
}

#[test]
#[ignore = "isolated hardware GPU test; set VICTORY_XESS_DIR to SDK bin; --ignored --nocapture --test-threads=1"]
fn xess_sr_d3d12_smoke() {
    // SAFETY: the test owns every object; no resource/context is dropped or
    // allocator reset before its GPU work completes.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter = crate::host::chosen_adapter().unwrap_or_else(|| factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE).unwrap());
        let desc = adapter.GetDesc1().unwrap();
        assert_eq!(desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0, "hardware adapter required");
        println!("XeSS-SR adapter: {}", String::from_utf16_lossy(&desc.Description).trim_end_matches('\0'));
        let mut device = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
        let device: ID3D12Device = device.unwrap();
        let output_size = [1920, 1080];
        let probe = Context::new(&device).expect("XeSS-SR support");
        let requested = explicit_quality().unwrap().unwrap_or(Quality::Balanced);
        let range = probe.range(output_size, requested).expect("SDK optimal input resolution");
        let render = range.optimal;
        println!("SDK {requested:?}: {range:?}, output {output_size:?}");
        assert!(!range.contains([0, 0], output_size));
        drop(probe);
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let color = make_texture(&device, render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let motion = make_texture(&device, render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let depth = make_texture(&device, render, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        let output = make_texture(&device, output_size, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let rtvs: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 2, ..Default::default() }).unwrap();
        let dsvs: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() }).unwrap();
        let color_view = rtvs.GetCPUDescriptorHandleForHeapStart();
        let motion_view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: color_view.ptr + device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize };
        let depth_view = dsvs.GetCPUDescriptorHandleForHeapStart();
        device.CreateRenderTargetView(&color, None, color_view);
        device.CreateRenderTargetView(&motion, None, motion_view);
        device.CreateDepthStencilView(&depth, Some(&D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() }), depth_view);
        let create = Create { render, output: output_size, flags: Flags { hdr: true, low_res_motion: true, inverted_depth: true, auto_exposure: true, jittered_motion: false } };
        let feature = Feature::new(&list, create).expect("SDK init");
        let mut inputs = Inputs { color: &color, motion: &motion, depth: &depth, exposure: None, output: &output,
            jitter: [0.0; 2], motion_scale: [1.0; 2], render, reset: true, dispatch: 1, presents: 1, pre_exposure: 1.0, frame_ms: 33.333 };
        // Prove validation rejects an invalid dispatch without poisoning or
        // recording commands: an alternate SR may be chosen before Execute.
        inputs.render = [0, 0];
        assert!(feature.evaluate(&list, &inputs).is_err());
        assert!(!feature.poisoned());
        inputs.render = render;
        let trans = crate::host::transition;
        list.ClearRenderTargetView(color_view, &[0.25, 0.5, 0.75, 1.0], None);
        list.ClearRenderTargetView(motion_view, &[0.0; 4], None);
        list.ClearDepthStencilView(depth_view, D3D12_CLEAR_FLAG_DEPTH, 0.5, 0, None);
        list.ResourceBarrier(&[trans(&color, D3D12_RESOURCE_STATE_RENDER_TARGET, read), trans(&motion, D3D12_RESOURCE_STATE_RENDER_TARGET, read), trans(&depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, read)]);
        // Read one output pixel after the final dispatch. Placed footprint
        // needs 256-byte row pitch; copy an explicit 1x1 source box.
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
        let buffer_desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
        let mut buffer = None;
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer).unwrap();
        let buffer: ID3D12Resource = buffer.unwrap();
        for id in 1..=4u64 {
            if id != 1 {
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
            }
            inputs.dispatch = id;
            inputs.presents = id;
            inputs.reset = id == 1;
            feature.evaluate(&list, &inputs).expect("SDK Execute");
            // End with an output transition on each list, guaranteeing
            // UAV visibility for the following frame's output writes.
            list.ResourceBarrier(&[trans(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            if id == 4 {
                let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&output), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
                let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&buffer), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R16G16B16A16_FLOAT, Width: 1, Height: 1, Depth: 1, RowPitch: 256 } } } };
                let b = D3D12_BOX { left: 960, top: 540, front: 0, right: 961, bottom: 541, back: 1 };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&b));
            }
            list.ResourceBarrier(&[trans(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let signal = queue.Signal(&fence, id);
            let start = Instant::now();
            loop {
                let completed = fence.GetCompletedValue();
                let removed = device.GetDeviceRemovedReason();
                if signal.is_err() || removed.is_err() || completed == u64::MAX || start.elapsed() > Duration::from_secs(15) {
                    eprintln!("XeSS-SR GPU failure at {id}: {signal:?}, {removed:?}, fence={completed}/{id}");
                    std::process::abort();
                }
                if completed >= id { break; }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let mut data = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut data)).unwrap();
        let values = std::slice::from_raw_parts(data.cast::<u16>(), 4).to_vec();
        buffer.Unmap(0, None);
        println!("XeSS-SR output pixel fp16: {values:?}, actual quality {:?}", feature.quality());
        assert!(values[..3].iter().all(|&v| v != 0 && v & 0x7c00 != 0x7c00 && v & 0x8000 == 0), "nonzero finite positive RGB expected");
        assert_eq!(values[3], 0x3c00, "SDK sets alpha to 1");
        drop(list);
        drop(feature);
    }
}
