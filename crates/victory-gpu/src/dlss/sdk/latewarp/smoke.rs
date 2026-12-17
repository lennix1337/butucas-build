//! Opt-in GPU test of the actual Rust backend and shared VIctory ProjectID.
//! No title, swapchain, present, frame generation, or automatic download.
use super::*;
use crate::fg_cam::IDENTITY;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_SAMPLE_DESC,
};

const W: u32 = 1280;
const H: u32 = 720;
const SIZE: [u32; 2] = [W, H];
const PITCH: u32 = W * 4; // 5120: exactly aligned to 256 bytes.
const BYTES: usize = (PITCH * H) as usize;
const SENTINEL: u32 = 0xfffe01fe;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const UAV: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const COPY_DST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;
const COPY_SRC: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;

struct Rig {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    serial: u64,
}

impl Rig {
    fn new(device: &ID3D12Device) -> Self {
        // SAFETY: all objects belong to the same actual host device.
        unsafe {
            let queue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
                .unwrap();
            let allocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .unwrap();
            list.Close().unwrap();
            Self {
                device: device.clone(),
                queue,
                allocator,
                list,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap(),
                serial: 0,
            }
        }
    }
    fn begin(&self) {
        // SAFETY: every previous execution ended in wait(), or the list was never submitted.
        unsafe {
            self.allocator.Reset().unwrap();
            self.list.Reset(&self.allocator, None).unwrap();
        }
    }
    fn submit_and_wait(&mut self) {
        self.submit();
        self.wait();
    }
    fn submit(&mut self) {
        // SAFETY: all recording owners are retained by the caller; no
        // failure may unwind while the card still references those objects.
        unsafe {
            self.list.Close().unwrap();
            self.queue
                .ExecuteCommandLists(&[Some(self.list.cast::<ID3D12CommandList>().unwrap())]);
            self.serial += 1;
            let signal = self.queue.Signal(&self.fence, self.serial);
            if signal.is_err() {
                eprintln!("latewarp GPU signal failure: {signal:?}");
                std::process::abort();
            }
        }
    }
    fn wait(&self) {
        // SAFETY: all GPU objects remain alive until exact completion.
        unsafe {
            let start = Instant::now();
            loop {
                let completed = self.fence.GetCompletedValue();
                let removed = self.device.GetDeviceRemovedReason();
                if removed.is_err()
                    || completed == u64::MAX
                    || start.elapsed() > Duration::from_secs(15)
                {
                    eprintln!(
                        "latewarp GPU failure: {removed:?}, fence={completed}/{}",
                        self.serial
                    );
                    std::process::abort();
                }
                if completed >= self.serial {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    fn submit_session(&mut self, session: &mut Session) {
        self.submit();
        // SAFETY: this exact list was executed once before our private signal.
        if let Err(e) = unsafe { session.submitted(&self.list, &self.fence, self.serial) } {
            eprintln!("latewarp session receipt failure: {e}");
            std::process::abort();
        }
        // Test the nonblocking transition; GPU may already have completed.
        if let Err(e) = session.poll() {
            eprintln!("latewarp session poll failure: {e}");
            std::process::abort();
        }
        self.wait();
        assert!(session.poll().expect("physical session completion"));
    }
    fn resource(
        &self,
        heap: D3D12_HEAP_TYPE,
        desc: &D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: heap,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let mut out = None;
        // SAFETY: matching heap/resource description and writable COM output.
        unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut out)
                .unwrap()
        };
        out.unwrap()
    }
    fn texture(&self, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
        self.texture_sized(format, flags, SIZE, COPY_DST)
    }
    fn texture_sized(
        &self,
        format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
        size: [u32; 2],
        state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        self.resource(
            D3D12_HEAP_TYPE_DEFAULT,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                Flags: flags,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            },
            state,
        )
    }
    fn buffer(&self, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        self.buffer_sized(heap, state, BYTES)
    }
    fn buffer_sized(
        &self,
        heap: D3D12_HEAP_TYPE,
        state: D3D12_RESOURCE_STATES,
        bytes: usize,
    ) -> ID3D12Resource {
        self.resource(
            heap,
            &D3D12_RESOURCE_DESC {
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
                ..Default::default()
            },
            state,
        )
    }
    fn upload(&self, words: &[u32]) -> ID3D12Resource {
        let buf = self.buffer_sized(
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            words.len() * 4,
        );
        // SAFETY: private mapped upload allocation, exact byte count.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            buf.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr))
                .unwrap();
            std::ptr::copy_nonoverlapping(words.as_ptr(), ptr.cast::<u32>(), words.len());
            buf.Unmap(0, None);
        }
        buf
    }
    fn transition(
        &self,
        tex: &ID3D12Resource,
        from: D3D12_RESOURCE_STATES,
        to: D3D12_RESOURCE_STATES,
    ) {
        // SAFETY: open list, caller knows the previous state.
        unsafe {
            self.list
                .ResourceBarrier(&[crate::host::transition(tex, from, to)])
        };
    }
    fn copy(&self, tex: &ID3D12Resource, buf: &ID3D12Resource, upload: bool) {
        // SAFETY: borrowed COM pointers in copy locations, held by caller;
        // both resources have exactly matching dimensions and byte count.
        unsafe {
            let desc = tex.GetDesc();
            assert!(matches!(
                desc.Format,
                DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R32_FLOAT
            ));
            let width = u32::try_from(desc.Width).unwrap();
            let pitch = width.checked_mul(4).unwrap();
            assert_eq!(pitch % 256, 0);
            assert_eq!(
                buf.GetDesc().Width,
                u64::from(pitch) * u64::from(desc.Height)
            );
            let t = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let b = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buf),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: desc.Format,
                            Width: width,
                            Height: desc.Height,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            let (dst, src) = if upload { (&t, &b) } else { (&b, &t) };
            self.list.CopyTextureRegion(dst, 0, 0, 0, src, None);
        }
    }
    fn readback(buf: &ID3D12Resource) -> Vec<u32> {
        // SAFETY: the caller has already received the exact GPU completion.
        unsafe {
            let bytes = usize::try_from(buf.GetDesc().Width).unwrap();
            assert_eq!(bytes % 4, 0);
            let mut ptr = std::ptr::null_mut();
            buf.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: bytes,
                }),
                Some(&mut ptr),
            )
            .unwrap();
            let words = std::slice::from_raw_parts(ptr.cast::<u32>(), bytes / 4).to_vec();
            buf.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            words
        }
    }
}

fn rgb_diff(a: &[u32], b: &[u32]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .filter(|(x, y)| (*x ^ *y) & 0x00ff_ffff != 0)
        .count()
}

fn start_session() -> (&'static Ready, Session, &'static crate::host::Host) {
    assert!(crate::switch::on("VICTORY_D3D12_DEBUG"));
    assert!(!crate::switch::on("VICTORY_D3D12_WARP"));
    assert!(!crate::switch::on("VICTORY_RESIDENT_ASYNC"));
    if std::env::var_os(RUNTIME_ENV).is_some() {
        assert!(crate::dlss::latewarp_startup_from_env().expect("explicit native startup"));
    } else {
        // Backward compatible isolated test-only path.
        let path = PathBuf::from(
            std::env::var_os("VICTORY_LATEWARP_TEST_DIR")
                .expect("explicit qualified runtime directory"),
        );
        // SAFETY: this ignored test runs alone, without other SDK owners.
        let ready = unsafe { prepare(&path) }.expect("native NGX latewarp startup and provenance");
        assert!(STARTUP.set(Ok(ready)).is_ok(), "fresh startup required");
    }
    let ready = STARTUP.get().unwrap().as_ref().unwrap();
    let session = Session::new().expect("exclusive session after startup");
    assert!(
        Session::new().is_none(),
        "cannot create a competing session"
    );
    println!(
        "NGX project: {:?}; selection log: {}",
        PROJECT,
        ready.data.display()
    );
    crate::dlss::available().expect("shared native DLSS SR capability on the same NGX startup");
    let host = crate::host::host().expect("actual host GPU");
    let device = &host.device;
    assert!(
        device.cast::<ID3D12InfoQueue>().is_ok(),
        "debug layer required"
    );
    // SAFETY: plain query on actual host device.
    let luid = unsafe { device.GetAdapterLuid() };
    println!(
        "host adapter LUID {:08x}:{:08x}",
        luid.HighPart, luid.LowPart
    );
    (ready, session, host)
}

#[test]
#[ignore = "isolated native NGX GPU test; explicit VICTORY_FRAME_WARP_RUNTIME_DIR or VICTORY_LATEWARP_TEST_DIR, diagnostics, VICTORY_D3D12_DEBUG=1, no FG/SL; run alone"]
fn latewarp_d3d12_smoke() {
    let (ready, mut session, host) = start_session();
    let device = &host.device;
    let mut rig = Rig::new(device);
    let color = rig.texture(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE);
    let depth = rig.texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
    let output = rig.texture(
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    );
    let pattern: Vec<u32> = (0..H)
        .flat_map(|y| {
            (0..W).map(move |x| {
                0xff00_0000
                    | ((x * 7 + y * 3) & 255)
                    | (if (x / 16 + y / 16) % 2 == 0 { 40 } else { 200 } << 8)
                    | (((y * 5) & 255) << 16)
            })
        })
        .collect();
    let sentinel = vec![SENTINEL; BYTES / 4];
    let color_upload = rig.upload(&pattern);
    let depth_upload = rig.upload(&vec![0.5f32.to_bits(); BYTES / 4]);
    let sentinel_upload = rig.upload(&sentinel);
    let readback = rig.buffer(D3D12_HEAP_TYPE_READBACK, COPY_DST);
    rig.begin();
    rig.copy(&color, &color_upload, true);
    rig.copy(&depth, &depth_upload, true);
    rig.transition(&color, COPY_DST, READ);
    rig.transition(&depth, COPY_DST, READ);
    rig.submit_and_wait();
    rig.begin();
    // SAFETY: exact open direct list and qualified runtime, no other owner.
    assert!(unsafe { session.record_create(&rig.list, SIZE) }.expect("record feature creation"));
    assert!(
        !session.poll().unwrap(),
        "unsubmitted recording cannot retire"
    );
    if let Err(e) = session.recording_status().unwrap() {
        // SAFETY: this list was never submitted and is never used again.
        let _ = unsafe { session.discarded(&rig.list) };
        panic!("feature creation refused: {e}");
    }
    rig.submit_session(&mut session);
    assert!(session.ready_for(SIZE));
    let (projection, _) = crate::fg::projection(
        std::f32::consts::FRAC_PI_4,
        W as f32 / H as f32,
        0.1,
        100.0,
        false,
        false,
    );
    let mut results = Vec::new();
    for (i, yaw) in [0.0f32, 0.05, 0.0].into_iter().enumerate() {
        let (s, c) = yaw.sin_cos();
        let target_view = [
            [c, 0.0, -s, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [s, 0.0, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        rig.begin();
        if i != 0 {
            rig.transition(&output, UAV, COPY_DST);
        }
        rig.copy(&output, &sentinel_upload, true);
        rig.transition(&output, COPY_DST, UAV);
        let inputs = Inputs {
            hudless: &color,
            depth: &depth,
            output: &output,
            cameras: Cameras {
                rendered_view: IDENTITY,
                rendered_projection: projection,
                target_view,
                target_projection: projection,
            },
            depth_inverted: false,
            frame_id: i as u32 + 1,
        };
        // SAFETY: resources and producer identity are independently synthetic
        // and known; current list owns a distinct output and exact states.
        unsafe { session.record(&rig.list, &inputs) }.expect("record native warp");
        if let Err(e) = session.recording_status().unwrap() {
            // SAFETY: this failed recording will never be submitted or replayed.
            let _ = unsafe { session.discarded(&rig.list) };
            panic!("native evaluate refused: {e}");
        }
        rig.transition(&output, UAV, COPY_SRC);
        rig.copy(&output, &readback, false);
        rig.transition(&output, COPY_SRC, UAV);
        rig.submit_session(&mut session);
        results.push(Rig::readback(&readback));
    }
    let (identity, rotated, identity_again) = (&results[0], &results[1], &results[2]);
    let changed = rgb_diff(identity, rotated);
    let untouched = rotated.len() - rgb_diff(rotated, &sentinel);
    println!(
        "identity={} rotation={changed}/{} identity_again={} sentinel={untouched}",
        rgb_diff(identity, &pattern),
        rotated.len(),
        rgb_diff(identity_again, &pattern)
    );
    assert_eq!(rgb_diff(identity, &pattern), 0);
    assert!(changed > rotated.len() / 20);
    assert_eq!(untouched, 0);
    assert_eq!(rgb_diff(identity_again, &pattern), 0);
    drop(session);
    ready
        .runtime
        .check_selected(ready.data)
        .expect("final selected-snippet receipt");
    assert!(host.log_messages().is_none(), "D3D12 error/corruption");
}

// Independent analytic pure-yaw reprojection in camera coordinates, not
// the backend's matrix pair implementation. Tolerate one source texel
// of raster rounding, and do not assess revealed borders.
fn central_yaw_matches(
    pattern: &[u32],
    actual: &[u32],
    size: [u32; 2],
    projection: &Mat,
    yaw: f32,
) -> (usize, usize) {
    let [w, h] = size;
    let (s, c) = yaw.sin_cos();
    let (px, py) = (projection[0][0], projection[1][1]);
    let (mut matches, mut total) = (0, 0);
    for y in (h / 4..h * 3 / 4).step_by(8) {
        for x in (w / 4..w * 3 / 4).step_by(8) {
            let ray_x = ((x as f32 + 0.5) * 2.0 / w as f32 - 1.0) / px;
            let ray_y = (1.0 - (y as f32 + 0.5) * 2.0 / h as f32) / py;
            let rz = ray_x * s + c;
            if rz <= 0.0 || !rz.is_finite() {
                continue;
            }
            let sx = (((ray_x * c - s) / rz * px + 1.0) * 0.5 * w as f32) as i32;
            let sy = ((1.0 - ray_y / rz * py) * 0.5 * h as f32) as i32;
            if sx < 1 || sy < 1 || sx >= w as i32 - 1 || sy >= h as i32 - 1 {
                continue;
            }
            let got = actual[(y * w + x) as usize];
            let found = (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    let sample = pattern[((sy + dy) * w as i32 + sx + dx) as usize];
                    (sample ^ got) & 0x00ff_ffff == 0
                })
            });
            total += 1;
            matches += usize::from(found);
        }
    }
    (matches, total)
}

#[test]
#[ignore = "isolated native NGX 1440p/720p reversed-Z D32S8 matrix-buffer GPU qualification; explicit VICTORY_FRAME_WARP_RUNTIME_DIR or VICTORY_LATEWARP_TEST_DIR; diagnostics; run alone"]
fn latewarp_d3d12_late_matrix_smoke() {
    let (ready, mut session, host) = start_session();
    let device = &host.device;
    let size = [2560, 1440];
    let [w, h] = size;
    let pixels = (w * h) as usize;
    let mut rig = Rig::new(device);
    let color = rig.texture_sized(
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_NONE,
        size,
        COPY_DST,
    );
    let output = rig.texture_sized(
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        size,
        COPY_DST,
    );
    let depth = rig.texture_sized(
        DXGI_FORMAT_R32G8X24_TYPELESS,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        [1280, 720],
        D3D12_RESOURCE_STATE_DEPTH_WRITE,
    );
    // SAFETY: a private one-slot DSV heap, exact compatible typed view.
    let (dsvs, dsv) = unsafe {
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: 1,
                ..Default::default()
            })
            .unwrap();
        let handle = heap.GetCPUDescriptorHandleForHeapStart();
        device.CreateDepthStencilView(
            &depth,
            Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
                ..Default::default()
            }),
            handle,
        );
        (heap, handle)
    };
    let pattern: Vec<u32> = (0..h)
        .flat_map(|y| {
            (0..w).map(move |x| {
                0xff00_0000
                    | ((x * 7 + y * 3) & 255)
                    | (if (x / 16 + y / 16) % 2 == 0 { 40 } else { 200 } << 8)
                    | (((y * 5) & 255) << 16)
            })
        })
        .collect();
    let sentinel = vec![SENTINEL; pixels];
    let color_upload = rig.upload(&pattern);
    let sentinel_upload = rig.upload(&sentinel);
    let readback = rig.buffer_sized(D3D12_HEAP_TYPE_READBACK, COPY_DST, pixels * 4);
    rig.begin();
    rig.copy(&color, &color_upload, true);
    rig.transition(&color, COPY_DST, READ);
    // SAFETY: exact depth-write state, both real depth/stencil planes initialized.
    unsafe {
        rig.list.ClearDepthStencilView(
            dsv,
            D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
            0.5,
            37,
            None,
        );
    }
    rig.transition(&depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, READ);
    rig.copy(&output, &sentinel_upload, true);
    rig.transition(&output, COPY_DST, UAV);
    rig.submit_and_wait();
    drop(dsvs);
    rig.begin();
    // SAFETY: private open direct list; same startup and device.
    assert!(unsafe { session.record_create(&rig.list, size) }.unwrap());
    session
        .recording_status()
        .unwrap()
        .expect("NGX creation status");
    rig.submit_session(&mut session);
    assert!(session.ready_for(size));
    let (projection, _) = crate::fg::projection(
        std::f32::consts::FRAC_PI_4,
        w as f32 / h as f32,
        0.1,
        100.0,
        true,
        false,
    );
    let mut results = Vec::new();
    // CPU reference, real buffer identity, real post-record buffer yaw.
    for (id, yaw, late) in [(1, 0.01f32, false), (2, 0.0, true), (3, 0.01, true)] {
        let (s, c) = yaw.sin_cos();
        let target = [
            [c, 0.0, -s, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [s, 0.0, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        rig.begin();
        rig.transition(&output, UAV, COPY_DST);
        rig.copy(&output, &sentinel_upload, true);
        rig.transition(&output, COPY_DST, UAV);
        let inputs = Inputs {
            hudless: &color,
            depth: &depth,
            output: &output,
            cameras: Cameras {
                rendered_view: IDENTITY,
                rendered_projection: projection,
                target_view: if late { IDENTITY } else { target },
                target_projection: projection,
            },
            depth_inverted: true,
            frame_id: id,
        };
        // SAFETY: exact independently synthetic source/depth/view identities,
        // open direct list, no concurrent submit and distinct private output.
        unsafe {
            if late {
                session.record_late(&rig.list, &inputs).unwrap();
                assert!(
                    session.recording_status().unwrap().is_err(),
                    "cannot submit before actual latch"
                );
                session.latch(&rig.list, target).unwrap();
                assert!(
                    session.latch(&rig.list, target).is_err(),
                    "latch is immutable once set"
                );
            } else {
                session.record(&rig.list, &inputs).unwrap();
            }
        }
        session
            .recording_status()
            .unwrap()
            .expect("actual NGX recording");
        rig.transition(&output, UAV, COPY_SRC);
        rig.copy(&output, &readback, false);
        rig.transition(&output, COPY_SRC, UAV);
        rig.submit_session(&mut session);
        results.push(Rig::readback(&readback));
    }
    let [cpu, identity, late] = &results[..] else {
        unreachable!()
    };
    assert_eq!(rgb_diff(identity, &pattern), 0);
    for result in [cpu, late] {
        let changed = rgb_diff(result, &pattern);
        let untouched = pixels - rgb_diff(result, &sentinel);
        let (matched, total) = central_yaw_matches(&pattern, result, size, &projection, 0.01);
        println!(
            "1440p reversed-Z D32S8: changed={changed}/{pixels} sentinel={untouched}, central analytic={matched}/{total}"
        );
        assert!(changed > pixels / 20);
        assert_eq!(untouched, 0);
        assert!(total > 0 && matched * 100 >= total * 95);
    }
    // A recorded but unlatched matrix must never be used. Permanently
    // discard it, and prove the session can create a new idle incarnation.
    rig.begin();
    let discard = Inputs {
        hudless: &color,
        depth: &depth,
        output: &output,
        cameras: Cameras {
            rendered_view: IDENTITY,
            rendered_projection: projection,
            target_view: IDENTITY,
            target_projection: projection,
        },
        depth_inverted: true,
        frame_id: 4,
    };
    // SAFETY: exact private unsubmitted list, never executed in this arm.
    unsafe {
        session.record_late(&rig.list, &discard).unwrap();
        assert!(session.recording_status().unwrap().is_err());
        rig.list.Close().unwrap();
        session.discarded(&rig.list).unwrap();
    }
    assert!(session.poll().unwrap());
    assert!(!session.ready_for(size));
    rig.begin(); // reset discards the previous recording permanently.
    // SAFETY: private open direct list, previous work was never submitted.
    assert!(unsafe { session.record_create(&rig.list, size) }.unwrap());
    session.recording_status().unwrap().unwrap();
    rig.submit_session(&mut session);
    assert!(session.ready_for(size));
    drop(session);
    ready
        .runtime
        .check_selected(ready.data)
        .expect("final selected-snippet receipt");
    assert!(host.log_messages().is_none(), "D3D12 error/corruption");
}
