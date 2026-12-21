//! A photo: the picture as presented, as a full-size PNG, and with
//! `VICTORY_PHOTO_EXR` / `VICTORY_PHOTO_TIFF` also the colour before tone
//! mapping (the upscaler's output, in linear HDR) as a 32-bit float OpenEXR
//! and an auto-metered 16-bit TIFF, in the data folder's `photos`.
//!
//! Asked for by the title's own photo mode (its screenshot call,
//! `victory_hle::modules::display`) or by F12 / the F1 menu (`host/menu.rs`).
//! Both switches are off by default (the files are large) and are read when a
//! photo is asked for, so the F1 menu changes them at once. With them off, and
//! when no photo is asked for, a frame costs one relaxed load at the present
//! and one at each upscaling; nothing is kept between photos.
//!
//! Where the bytes are, and who moves them:
//! * the PNG's source is the frame at the present, before our panel and menu
//!   are drawn: composed back buffer or the title's plane, copied by the card
//!   into a read-back buffer made for this photo (`read_back`), in the
//!   present's own list, which is waited for (`Host::execute`) because a photo
//!   frame is not sent ahead;
//! * the HDR colour is the upscaler's output, copied by the card into a second
//!   read-back buffer inside the title's list that holds the upscaling
//!   (`Work::photo_scene`, on the thread that records the list). The copy has
//!   run only when that list is landed (`host/read_backs.rs` calls
//!   [`landed`]); a recording that is discarded or recorded again drops its
//!   buffer there without publishing it;
//! * the encoders read the mapped buffers once, row by row, on a thread of
//!   their own; the buffers are released when the files are written.
//!
//! The scene copy and the PNG are of the nearest frames the present could pair
//! (the scene lands, the next present claims it); in photo mode, where the
//! camera stands still, they are the same picture. Without a scene (no
//! upscaler running, or its colour not in HDR) only the PNG is written, and the
//! log says so.

mod exr;

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// Presents a photo waits for its scene to land before it settles for the PNG alone.
const SCENE_PRESENTS: u32 = 40;

/// A photo is waiting for a present.
static ARMED: AtomicBool = AtomicBool::new(false);
/// The next upscaling copies its output (`Work::photo_scene`).
static SCENE_ARMED: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);
/// The number of the photo asked for last (0: none); a scene of another is stale.
static CURRENT: AtomicU64 = AtomicU64::new(0);
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static READY: Mutex<Option<Scene>> = Mutex::new(None);

struct Pending {
    stem: String,
    exr: bool,
    tiff: bool,
    waited: u32,
}

/// The upscaler's output of one frame, copied into a read-back buffer.
pub(crate) struct Scene {
    request: u64,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    /// What turns the colour the upscaler saw into scene light.
    inv_exposure: f32,
}

/// What a present takes for the photo it writes: the files wanted and the
/// scene, if one landed.
pub(crate) struct Claimed {
    stem: String,
    exr: bool,
    tiff: bool,
    scene: Option<Scene>,
}

/// Whether the variable is set and not `0`, read now (the F1 menu changes it while the title runs).
fn wanted(var: &str) -> bool {
    crate::switch::on(var)
}

/// Asks for a photo of the next frame presented; the name (without extension)
/// its files will have. Does not wait: the files are written a frame or two
/// later, by the photo thread. Errs when another photo still waits.
pub fn request() -> Result<String, &'static str> {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if pending.is_some() {
        return Err("a photo is already waiting for a frame");
    }
    let id = NEXT.fetch_add(1, Relaxed);
    let (exr, tiff) = (wanted("VICTORY_PHOTO_EXR"), wanted("VICTORY_PHOTO_TIFF"));
    let stem = format!("photo-{}-{id}", local_time());
    CURRENT.store(id, Relaxed);
    // (a scene of an earlier photo that landed late is not this one's)
    drop(READY.lock().unwrap_or_else(|e| e.into_inner()).take());
    SCENE_ARMED.store(exr || tiff, Relaxed);
    *pending = Some(Pending { stem: stem.clone(), exr, tiff, waited: 0 });
    ARMED.store(true, Relaxed);
    Ok(stem)
}

/// `YYYYMMDD-HHMMSS`, local time.
fn local_time() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: a plain query into a zeroed structure of the right type.
    let t = unsafe {
        let mut t: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Whether the next upscaling should copy its output. One relaxed load: what
/// every upscaling of every frame costs when no photo wants a scene.
pub(crate) fn scene_armed() -> bool {
    SCENE_ARMED.load(Relaxed)
}

/// In the title's list that holds the upscaling, after DLSS wrote `output`
/// (in the unordered access state, which it is left in): copies it into a
/// read-back buffer made now. Runs on the thread that records the list (the
/// buffer is one allocation of the picture's size, once per photo).
pub(crate) fn record_scene(list: &ID3D12GraphicsCommandList, output: &ID3D12Resource, pre_exposure: f32) -> Option<Scene> {
    if !SCENE_ARMED.swap(false, Relaxed) {
        return None;
    }
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a plain query of a live resource.
    unsafe { output.GetDevice(&mut device) }.ok()?;
    let device = device?;
    // SAFETY: a plain query of a live resource.
    let format = unsafe { output.GetDesc() }.Format;
    if exr::scene_pixel_size(format).is_none() {
        tracing::warn!(format = format.0, id = "E-GPU-PHOTO-SCENE-FORMAT", "photo: the upscaler's output is not a float format, no HDR files");
        return None;
    }
    let uav = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(output) },
            }),
        },
    };
    let to = |before, after| crate::host::transition(output, before, after);
    // SAFETY: an open list, and a live texture in the unordered access state,
    // which it is in again after the copy: the list's states stay true.
    let copy = unsafe {
        list.ResourceBarrier(&[uav, to(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let copy = read_back(&device, list, output);
        list.ResourceBarrier(&[to(D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        copy
    };
    let Some((buffer, footprint)) = copy else {
        tracing::warn!(id = "E-GPU-PHOTO-SCENE-BUFFER", "photo: the read-back buffer of the upscaler's output could not be made, no HDR files");
        return None;
    };
    let inv_exposure = if pre_exposure.is_finite() && pre_exposure > 0.0 { 1.0 / pre_exposure } else { 1.0 };
    Some(Scene { request: CURRENT.load(Relaxed), buffer, footprint, inv_exposure })
}

/// The list that copied `scene` has run: a present may take it.
pub(crate) fn landed(scene: Scene) {
    if scene.request == CURRENT.load(Relaxed) {
        *READY.lock().unwrap_or_else(|e| e.into_inner()) = Some(scene);
    }
}

/// At a present, before the list is made: the photo that waits, if it is time
/// for it. One relaxed load when none waits.
pub(crate) fn claim() -> Option<Claimed> {
    if !ARMED.load(Relaxed) {
        return None;
    }
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(wait) = pending.as_mut() else {
        ARMED.store(false, Relaxed);
        return None;
    };
    let mut scene = None;
    if wait.exr || wait.tiff {
        scene = READY.lock().unwrap_or_else(|e| e.into_inner()).take();
        if scene.is_none() && wait.waited < SCENE_PRESENTS {
            wait.waited += 1;
            return None;
        }
        if scene.is_none() {
            SCENE_ARMED.store(false, Relaxed);
            tracing::warn!(id = "E-GPU-PHOTO-NO-SCENE", "photo: no HDR colour came from the upscaler (is DLSS on, with the title's colour in HDR?): PNG only");
        }
    }
    ARMED.store(false, Relaxed);
    let Pending { stem, exr, tiff, .. } = pending.take()?;
    Some(Claimed { stem, exr, tiff, scene })
}

/// A copy of `texture` (in the copy-source state) into a read-back buffer made
/// for it; the copy is recorded into `list`.
pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: a live texture; outputs for one subresource.
    unsafe {
        let desc = texture.GetDesc();
        device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
    }
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer)
            .ok()?;
        let buffer = buffer?;
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        Some((buffer, footprint))
    }
}

/// The photo's frame has been copied and its list has run (the present waits
/// for it): the files are written on a thread of their own. `hdr` is the
/// swap chain's PQ paper white in nits, when the output is HDR10.
pub(crate) fn finish(claimed: Claimed, frame: Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>, hdr: Option<f32>) {
    let stem = claimed.stem.clone();
    let job = move || write_files(claimed, frame, hdr);
    if let Err(e) = std::thread::Builder::new().name("victory-photo".into()).spawn(job) {
        tracing::warn!(error = %e, %stem, id = "E-GPU-PHOTO-THREAD", "photo: no thread to write the files");
    }
}

fn write_files(claimed: Claimed, frame: Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>, hdr: Option<f32>) {
    let started = std::time::Instant::now();
    let folder = match victory_core::config::Config::load().and_then(|c| c.data_subdir("photos")) {
        Ok(folder) => folder,
        Err(e) => {
            tracing::warn!(error = %e, id = "E-GPU-PHOTO-FOLDER", "photo: no folder in the data directory, not saved");
            return;
        }
    };
    let mut saved = Vec::new();
    match frame {
        Some((buffer, footprint)) => {
            let path = folder.join(format!("{}.png", claimed.stem));
            match write(&path, |out| write_png(out, &buffer, &footprint, hdr)) {
                Ok(bytes) => saved.push(("png", bytes)),
                Err(e) => tracing::warn!(error = %e, path = %path.display(), id = "E-GPU-PHOTO-PNG", "photo: PNG not saved"),
            }
        }
        None => tracing::warn!(id = "E-GPU-PHOTO-FRAME-BUFFER", "photo: the frame's read-back buffer could not be made, no PNG"),
    }
    if let Some(scene) = &claimed.scene {
        let format = scene.footprint.Footprint.Format;
        for (on, ext, tiff) in [(claimed.exr, "exr", false), (claimed.tiff, "tif", true)] {
            if !on {
                continue;
            }
            let path = folder.join(format!("{}.{ext}", claimed.stem));
            let made = write(&path, |out| {
                with_rows(&scene.buffer, &scene.footprint, exr::scene_pixel_size(format).unwrap_or(8), |w, h, pitch, rows| {
                    let size = exr::scene_pixel_size(format).unwrap_or(8);
                    let row = |y: usize, out: &mut [[f32; 3]]| exr::decode_row(format, &rows[y * pitch..][..w * size], scene.inv_exposure, out);
                    if tiff { exr::write_tiff16(out, w as u32, h as u32, row) } else { exr::write_exr(out, w as u32, h as u32, row) }
                })
            });
            match made {
                Ok(bytes) => saved.push((ext, bytes)),
                Err(e) => tracing::warn!(error = %e, path = %path.display(), id = "E-GPU-PHOTO-HDR-FILE", "photo: file not saved"),
            }
        }
    }
    tracing::info!(stem = %claimed.stem, folder = %folder.display(), files = ?saved, ms = started.elapsed().as_millis() as u64, "photo saved");
    // (the read-back buffers go with `claimed` and `frame`, here)
}

/// Creates `path` (never over another file), fills it, and removes it if that fails; its size.
fn write(path: &Path, fill: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>) -> std::io::Result<u64> {
    use std::io::Write;
    victory_core::policy::ensure_outside_repo(path).map_err(std::io::Error::other)?;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
    let done = fill(&mut out).and_then(|()| out.flush()).and_then(|()| out.get_ref().metadata().map(|m| m.len()));
    if done.is_err() {
        drop(out);
        let _ = std::fs::remove_file(path);
    }
    done
}

/// The rows of a read-back buffer the card has finished writing, mapped for
/// `f(width, height, pitch, rows)`.
fn with_rows<R>(
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pixel: usize,
    f: impl FnOnce(usize, usize, usize, &[u8]) -> std::io::Result<R>,
) -> std::io::Result<R> {
    let invalid = |why| std::io::Error::new(std::io::ErrorKind::InvalidData, why);
    let f_ = footprint.Footprint;
    let (w, h, pitch) = (f_.Width as usize, f_.Height as usize, f_.RowPitch as usize);
    let need = h
        .checked_sub(1)
        .and_then(|rows| rows.checked_mul(pitch))
        .and_then(|n| n.checked_add(w.checked_mul(pixel)?))
        .and_then(|n| n.checked_add(usize::try_from(footprint.Offset).ok()?))
        .filter(|_| w > 0 && pitch >= w * pixel)
        .ok_or_else(|| invalid("the read-back footprint is not a picture"))?;
    // SAFETY: a plain query of a live buffer.
    let size = unsafe { buffer.GetDesc() }.Width;
    if need as u64 > size {
        return Err(invalid("the read-back footprint is larger than its buffer"));
    }
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy into this buffer has run (see the module's text); the
    // mapping spans the buffer, and the rows are inside it (checked above).
    unsafe {
        buffer.Map(0, None, Some(&mut data)).map_err(std::io::Error::other)?;
        let rows = std::slice::from_raw_parts(data.cast::<u8>().add(footprint.Offset as usize), need - footprint.Offset as usize);
        let result = f(w, h, pitch, rows);
        buffer.Unmap(0, None);
        result
    }
}

/// Bytes a texel of the presented frame takes, if the PNG can show its format.
fn frame_pixel_size(format: DXGI_FORMAT) -> Option<usize> {
    match format {
        DXGI_FORMAT_R8G8B8A8_TYPELESS
        | DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        | DXGI_FORMAT_B8G8R8A8_TYPELESS
        | DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        | DXGI_FORMAT_R10G10B10A2_TYPELESS
        | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

fn write_png(
    out: &mut impl std::io::Write,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    hdr: Option<f32>,
) -> std::io::Result<()> {
    let format = footprint.Footprint.Format;
    let pixel = frame_pixel_size(format)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Unsupported, format!("the frame's format ({}) is not one a PNG shows", format.0)))?;
    // the PQ code to the light it stands for, in units of the paper white
    let pq = hdr.map(pq_table);
    let (width, height, raw) = with_rows(buffer, footprint, pixel, |w, h, pitch, rows| {
        let mut raw = Vec::with_capacity((w * 3 + 1) * h);
        for y in 0..h {
            raw.push(0);
            for p in rows[y * pitch..][..w * pixel].chunks_exact(pixel) {
                raw.extend(frame_rgb(format, p, pq.as_ref()));
            }
        }
        Ok((w as u32, h as u32, raw))
    })?;
    out.write_all(&encode_png(width, height, &raw))
}

/// A texel of the presented frame as 8-bit sRGB.
fn frame_rgb(format: DXGI_FORMAT, p: &[u8], pq: Option<&Vec<f32>>) -> [u8; 3] {
    match format {
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => {
            let word = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            let code = [word & 1023, (word >> 10) & 1023, (word >> 20) & 1023];
            match pq {
                Some(pq) => rec2020_to_srgb(code.map(|c| pq[c as usize])),
                None => code.map(|c| ((c * 255 + 511) / 1023) as u8),
            }
        }
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => {
            [0, 2, 4].map(|i| encode_srgb(exr::half_to_f32(u16::from_le_bytes([p[i], p[i + 1]]))))
        }
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => [p[2], p[1], p[0]],
        _ => [p[0], p[1], p[2]],
    }
}

/// ST 2084 (PQ): the light of each 10-bit code, in units of `paper_white` nits.
fn pq_table(paper_white: f32) -> Vec<f32> {
    (0..1024)
        .map(|i| {
            let p = (i as f32 / 1023.0).powf(1.0 / 78.84375);
            ((p - 0.8359375).max(0.0) / (18.851_563 - 18.6875 * p)).powf(1.0 / 0.159_301_76) * (10_000.0 / paper_white)
        })
        .collect()
}

/// Linear Rec.2020 (1.0: the paper white) to 8-bit sRGB: to Rec.709 primaries,
/// the peak rolled off above a knee, then the transfer curve.
fn rec2020_to_srgb([r, g, b]: [f32; 3]) -> [u8; 3] {
    let rgb = [
        1.660_491 * r - 0.587_641 * g - 0.072_850 * b,
        -0.124_550 * r + 1.132_9 * g - 0.008_349 * b,
        -0.018_151 * r - 0.100_579 * g + 1.118_73 * b,
    ];
    let peak = rgb[0].max(rgb[1]).max(rgb[2]);
    const KNEE: f32 = 0.75;
    let scale = if peak > KNEE { (1.0 - (1.0 - KNEE).powi(2) / (peak + 1.0 - 2.0 * KNEE)) / peak } else { 1.0 };
    rgb.map(|c| encode_srgb(c * scale))
}

fn encode_srgb(linear: f32) -> u8 {
    let c = if linear.is_finite() { linear.clamp(0.0, 1.0) } else { 0.0 };
    let s = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round() as u8
}

/// A PNG of 8-bit RGB rows, each behind its filter byte (0).
fn encode_png(width: u32, height: u32, raw: &[u8]) -> Vec<u8> {
    fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        png.extend((data.len() as u32).to_be_bytes());
        let start = png.len();
        png.extend(kind);
        png.extend(data);
        let crc = zlib_rs::crc32::crc32(0, &png[start..]);
        png.extend(crc.to_be_bytes());
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]); // 8-bit RGB
    chunk(&mut png, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, _) = zlib_rs::compress_slice(&mut compressed, raw, zlib_rs::DeflateConfig::new(3));
    chunk(&mut png, b"IDAT", idat);
    chunk(&mut png, b"IEND", &[]);
    png
}
