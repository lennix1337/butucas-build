//! The photo's file writers: a 32-bit float OpenEXR and an auto-metered
//! 16-bit TIFF, written by hand (no crate) straight from the rows of the
//! read-back buffer, one row at a time, so that a 4K photo never needs a
//! second picture in float in memory (the PC runs near its commit limit).
//!
//! Format after the upstream fork's EXR/TIFF writers (VODKA PR 4272, by
//! vodka-custom): scanline OpenEXR 2.0 without compression, channels B, G, R in
//! float; baseline TIFF 6.0, chunky RGB, one strip, 16 bits. Runs on the
//! photo worker, never on the title's, the list or the send thread.

use std::io::{self, Write};

use windows::Win32::Graphics::Dxgi::Common::*;

/// Bytes a texel of `format` takes, if the photo can read it as scene colour.
/// Typeless forms are listed: the title allocates its aliased targets typeless
/// and binds typed views over them.
pub(super) fn scene_pixel_size(format: DXGI_FORMAT) -> Option<usize> {
    match format {
        DXGI_FORMAT_R11G11B10_FLOAT => Some(4),
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => Some(16),
        _ => None,
    }
}

/// A half float to f32 (subnormals, infinities and NaN as the format has them).
pub(super) fn half_to_f32(h: u16) -> f32 {
    let sign = if h >> 15 == 1 { -1.0 } else { 1.0 };
    let (exp, man) = (i32::from((h >> 10) & 0x1f), f32::from(h & 0x3ff));
    sign * match exp {
        0 => man * 2f32.powi(-24),
        31 if man == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    }
}

/// An unsigned float with a 5-bit exponent (the 11- and 10-bit parts of R11G11B10).
fn small_float(bits: u32, mantissa: u32) -> f32 {
    let (exp, man) = ((bits >> mantissa) & 0x1f, (bits & ((1 << mantissa) - 1)) as f32);
    match exp {
        0 => man / (1 << mantissa) as f32 * 2f32.powi(-14),
        // infinity and NaN never go into a file a photo editor opens
        31 => 0.0,
        e => (1.0 + man / (1 << mantissa) as f32) * 2f32.powi(e as i32 - 15),
    }
}

/// A value fit for a file: finite and not below zero.
fn clean(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// One row of read-back texels as linear RGB. `scale` undoes the exposure the
/// title's colour carries into the upscaler (its pre-exposure).
pub(super) fn decode_row(format: DXGI_FORMAT, row: &[u8], scale: f32, out: &mut [[f32; 3]]) {
    let size = scene_pixel_size(format).unwrap_or(8);
    for (p, rgb) in row.chunks_exact(size).zip(out.iter_mut()) {
        *rgb = match format {
            DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => {
                [0, 4, 8].map(|i| clean(f32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]) * scale))
            }
            DXGI_FORMAT_R11G11B10_FLOAT => {
                let word = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                [small_float(word & 0x7ff, 6), small_float((word >> 11) & 0x7ff, 6), small_float(word >> 22, 5)]
                    .map(|c| clean(c * scale))
            }
            _ => [0, 2, 4].map(|i| clean(half_to_f32(u16::from_le_bytes([p[i], p[i + 1]])) * scale)),
        };
    }
}

fn attribute(buf: &mut Vec<u8>, name: &str, kind: &str, value: &[u8]) {
    buf.extend_from_slice(name.as_bytes());
    buf.push(0);
    buf.extend_from_slice(kind.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&(value.len() as u32).to_le_bytes());
    buf.extend_from_slice(value);
}

/// Writes the picture as an OpenEXR file of 32-bit float channels, no
/// compression. `row(y, out)` fills row `y` with linear RGB.
pub(super) fn write_exr(
    out: &mut impl Write,
    width: u32,
    height: u32,
    mut row: impl FnMut(usize, &mut [[f32; 3]]),
) -> io::Result<()> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty picture"));
    }
    // magic, version 2 (one part, scanlines)
    let mut head = vec![0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0];
    let mut channels = Vec::new();
    for name in [b"B\0", b"G\0", b"R\0"] {
        channels.extend_from_slice(name);
        channels.extend_from_slice(&2i32.to_le_bytes()); // pixel type FLOAT
        channels.extend_from_slice(&[0; 4]); // pLinear and three reserved bytes
        channels.extend_from_slice(&1i32.to_le_bytes()); // x sampling
        channels.extend_from_slice(&1i32.to_le_bytes()); // y sampling
    }
    channels.push(0);
    attribute(&mut head, "channels", "chlist", &channels);
    attribute(&mut head, "compression", "compression", &[0]);
    let mut window = [0u8; 16];
    window[8..12].copy_from_slice(&(width as i32 - 1).to_le_bytes());
    window[12..16].copy_from_slice(&(height as i32 - 1).to_le_bytes());
    attribute(&mut head, "dataWindow", "box2i", &window);
    attribute(&mut head, "displayWindow", "box2i", &window);
    attribute(&mut head, "lineOrder", "lineOrder", &[0]);
    attribute(&mut head, "pixelAspectRatio", "float", &1f32.to_le_bytes());
    attribute(&mut head, "screenWindowCenter", "v2f", &[0; 8]);
    attribute(&mut head, "screenWindowWidth", "float", &1f32.to_le_bytes());
    head.push(0);
    // the offset table: where each line's chunk starts
    let data = w * 12;
    let chunk = 8 + data;
    let first = (head.len() + h * 8) as u64;
    for y in 0..h {
        head.extend_from_slice(&(first + (y * chunk) as u64).to_le_bytes());
    }
    out.write_all(&head)?;
    drop(head);

    let mut rgb = vec![[0f32; 3]; w];
    let mut line = vec![0u8; chunk];
    for y in 0..h {
        row(y, &mut rgb);
        line[..4].copy_from_slice(&(y as i32).to_le_bytes());
        line[4..8].copy_from_slice(&(data as i32).to_le_bytes());
        // planar, in the channels' order: B, G, R
        for (plane, channel) in [2usize, 1, 0].into_iter().enumerate() {
            for (x, p) in rgb.iter().enumerate() {
                let at = 8 + plane * w * 4 + x * 4;
                line[at..at + 4].copy_from_slice(&p[channel].to_le_bytes());
            }
        }
        out.write_all(&line)?;
    }
    Ok(())
}

/// Linear light to a 16-bit sRGB code.
fn srgb16(c: f32) -> u16 {
    if c <= 0.0 {
        return 0;
    }
    if c >= 1.0 {
        return u16::MAX;
    }
    let c = f64::from(c);
    let s = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (s * 65535.0).round().clamp(0.0, 65535.0) as u16
}

/// Writes the picture as an uncompressed 16-bit RGB TIFF. The picture is
/// metered first, as a camera would: the geometric mean of the luminance goes
/// to middle grey (0.18), and what is then above 0.65 is rolled off by a soft
/// shoulder on the brightest channel (hue kept), so that several stops of the
/// scene's highlights stay inside the 16 bits. `row(y, out)` fills row `y`
/// with linear RGB; it is called twice per row (meter, then write).
pub(super) fn write_tiff16(
    out: &mut impl Write,
    width: u32,
    height: u32,
    mut row: impl FnMut(usize, &mut [[f32; 3]]),
) -> io::Result<()> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty picture"));
    }
    let mut rgb = vec![[0f32; 3]; w];
    let (mut log_sum, mut counted) = (0f64, 0u64);
    for y in 0..h {
        row(y, &mut rgb);
        for p in &rgb {
            let luminance = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
            if luminance > 1e-5 {
                log_sum += f64::from(luminance).ln();
                counted += 1;
            }
        }
    }
    let mean = if counted > 0 { (log_sum / counted as f64).exp() } else { 0.18 };
    let gain = (0.18 / mean.max(1e-5)) as f32;

    const KNEE: f32 = 0.65;
    const HEADROOM: f32 = 1.0 - KNEE;
    const ENTRIES: u16 = 11;
    let pixel_bytes = (w * h * 6) as u32;
    let bits_at = 8 + 2 + u32::from(ENTRIES) * 12 + 4;
    let format_at = bits_at + 6;
    let pixels_at = (format_at + 6 + 15) & !15;
    let mut head = Vec::with_capacity(pixels_at as usize);
    head.extend_from_slice(b"II");
    head.extend_from_slice(&42u16.to_le_bytes());
    head.extend_from_slice(&8u32.to_le_bytes());
    head.extend_from_slice(&ENTRIES.to_le_bytes());
    let mut tag = |tag: u16, kind: u16, count: u32, value: u32| {
        head.extend_from_slice(&tag.to_le_bytes());
        head.extend_from_slice(&kind.to_le_bytes());
        head.extend_from_slice(&count.to_le_bytes());
        head.extend_from_slice(&value.to_le_bytes());
    };
    tag(256, 4, 1, width); // ImageWidth
    tag(257, 4, 1, height); // ImageLength
    tag(258, 3, 3, bits_at); // BitsPerSample: 16, 16, 16
    tag(259, 3, 1, 1); // Compression: none
    tag(262, 3, 1, 2); // PhotometricInterpretation: RGB
    tag(273, 4, 1, pixels_at); // StripOffsets
    tag(277, 3, 1, 3); // SamplesPerPixel
    tag(278, 4, 1, height); // RowsPerStrip
    tag(279, 4, 1, pixel_bytes); // StripByteCounts
    tag(284, 3, 1, 1); // PlanarConfiguration: chunky
    tag(339, 3, 3, format_at); // SampleFormat: unsigned integer
    head.extend_from_slice(&0u32.to_le_bytes()); // no next image
    for _ in 0..3 {
        head.extend_from_slice(&16u16.to_le_bytes());
    }
    for _ in 0..3 {
        head.extend_from_slice(&1u16.to_le_bytes());
    }
    head.resize(pixels_at as usize, 0);
    out.write_all(&head)?;
    drop(head);

    let mut line = vec![0u8; w * 6];
    for y in 0..h {
        row(y, &mut rgb);
        for (p, bytes) in rgb.iter().zip(line.as_chunks_mut::<6>().0) {
            let mut c = p.map(|v| v * gain);
            let peak = c[0].max(c[1]).max(c[2]);
            if peak > KNEE {
                let over = peak - KNEE;
                let scale = (KNEE + HEADROOM * (over / (over + HEADROOM * 2.5))) / peak;
                c = c.map(|v| v * scale);
            }
            for (code, b) in c.iter().zip(bytes.as_chunks_mut::<2>().0) {
                *b = srgb16(*code).to_le_bytes();
            }
        }
        out.write_all(&line)?;
    }
    Ok(())
}
