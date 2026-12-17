//! Console-only formats and their stand-ins on the PC: what a texture, a view or a target uses
//! instead (`console_stand_in`, `target_format`, `widen_texels`), and the counts of what was seen.
//! Runs on the title's threads (creation) and the list threads (`victory-list-*`).
//! Must not change a format without the matching change in the shaders' view of it.
//! Neighbours: `layout.rs`, `twins.rs` (the second copy some formats need).

use super::*;

/// The console's colour formats with no PC number of their own: 116 and 117
/// (10-bit floats with 3 or 4 exponent bits, 2-bit alpha), 189 (signed
/// 10-bit colour, 2-bit alpha), 190 (two 4-bit channels), 191 (24 and 8
/// bits). As numbers the host reads them as undefined (116, 117) or as
/// other formats (189 and 190 sampler-feedback formats, 191 A4B4G4R4), so
/// without [`console_formats`] a texture in one of them is refused or has
/// another size than the title's.
pub(crate) const CONSOLE_ONLY: [u32; 5] = [116, 117, 189, 190, 191];

/// Where a [`CONSOLE_ONLY`] format was met, since the start, by format and
/// use: a texture made, a shader or unordered view of a texture, of a
/// buffer, a render target or depth view, an input element of a pipeline.
/// The views count descriptions turned into the host's (a view the title
/// writes once and the passes use often counts more than once).
pub(crate) static CONSOLE_SEEN: [[std::sync::atomic::AtomicU64; 5]; 5] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 5] }; 5];
pub(crate) const SEEN_TEXTURE: usize = 0;
pub(crate) const SEEN_TEXTURE_VIEW: usize = 1;
pub(crate) const SEEN_BUFFER_VIEW: usize = 2;
pub(crate) const SEEN_TARGET_VIEW: usize = 3;
pub(crate) const SEEN_INPUT: usize = 4;
const SEEN_USES: [&str; 5] = ["textures", "texture views", "buffer views", "target views", "input elements"];

/// Counts `format` in [`CONSOLE_SEEN`] if it is one of [`CONSOLE_ONLY`],
/// and says so the first time each format and use is met. One compare for
/// any other format.
pub(crate) fn note_console_format(format: u32, use_: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    if !matches!(format, 116 | 117 | 189..=191) {
        return;
    }
    let Some(i) = CONSOLE_ONLY.iter().position(|&f| f == format) else {
        return;
    };
    if CONSOLE_SEEN[use_][i].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            format,
            met_in = SEEN_USES[use_],
            stand_in = console_formats(),
            id = "E-GPU-RESOURCE-CONSOLE-ONLY-FORMAT-HOST",
            "a console-only format: the host has no format of that number"
        );
    }
}

/// The stats line of [`CONSOLE_SEEN`], `None` while nothing was met.
pub(crate) fn console_formats_line() -> Option<String> {
    use std::fmt::Write;
    use std::sync::atomic::Ordering::Relaxed;
    let mut line = String::new();
    for (use_, counts) in SEEN_USES.iter().zip(&CONSOLE_SEEN) {
        for (format, count) in CONSOLE_ONLY.iter().zip(counts) {
            let n = count.load(Relaxed);
            if n != 0 {
                let _ = write!(line, " {use_} f{format}: {n};");
            }
        }
    }
    (!line.is_empty()).then(|| {
        format!("console-only formats since the start (stand-ins {}):{line}", if console_formats() { "on" } else { "off" })
    })
}

/// `VICTORY_CONSOLE_FORMATS=1`: textures and views in a [`CONSOLE_ONLY`]
/// format get a host format standing in ([`console_stand_in`]), and their
/// texels are widened on upload ([`widen_texels`]). Off by default: then
/// such a texture is made, refused or viewed as before. Read once (a
/// texture made under one answer is viewed under the same), so it does not
/// take part in an in-run A/B.
pub(crate) fn console_formats() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("VICTORY_CONSOLE_FORMATS").is_ok_and(|v| v == "0"))
}

/// The host format standing in for a [`CONSOLE_ONLY`] format of a texture
/// or a texture view, with [`console_formats`]; `None` for any other format
/// or with the switch off.
/// - 116, 117: R16G16B16A16_FLOAT (10). Every 7e3 and 6e4 value is a half
///   float exactly; the texels double in size and are converted on upload.
///   R11G11B10_FLOAT would drop alpha and a mantissa bit of 7e3,
///   R10G10B10A2_UNORM the float range.
/// - 189: R16G16B16A16_SNORM (13), converted on upload, every 10-bit value
///   within 1/65534 of the console's.
/// - 190: R8G8_UNORM (49), each 4-bit level times 17 on upload: exact.
/// - 191: R24_UNORM_X8_TYPELESS (46) for views, its typeless family
///   (R24G8_TYPELESS, 44) for the texture: the same bits, no conversion.
///   Its views read the 24-bit channel; the 8-bit one reads 0 on the host
///   (its other view, X24_TYPELESS_G8_UINT, reads it as an integer, not
///   UNORM). The host renders to and writes neither, so a 191 texture the
///   title renders to or writes is made the old way ([`host_texture_as`]),
///   and the host view check refuses its shader views in the stand-in
///   (another family): they stay null.
pub(crate) fn console_stand_in(format: u32) -> Option<u32> {
    if !matches!(format, 116 | 117 | 189..=191) || !console_formats() {
        return None;
    }
    Some(match format {
        116 | 117 => 10,
        189 => 13,
        190 => 49,
        _ => 46,
    })
}

/// The format of a texture or texture view as the host has it: as
/// [`pc_format`], and a [`console_stand_in`] for the console-only colour
/// formats. Not for buffer views or vertex input, whose bytes are read as
/// they lie in title memory.
pub(crate) fn texel_format(format: u32) -> u32 {
    console_stand_in(format).unwrap_or_else(|| pc_format(format))
}

/// The format of a render target, depth view or pipeline target as the
/// host has it: [`target_format`] of [`texel_format`], except 191, which
/// the host does not render to (see [`console_stand_in`]).
pub(crate) fn target_texel_format(format: u32) -> u32 {
    if format == 191 {
        return target_format(pc_format(format));
    }
    target_format(texel_format(format))
}

/// Whether the host copy of the title texture `this` is in a
/// [`console_stand_in`] format: its texels are not laid out as the
/// title's, so copies from and to title-format bytes cannot be made.
#[cfg(windows)]
pub(crate) fn console_stands_in(this: This) -> bool {
    if !console_formats() || this.is_null() {
        return false;
    }
    let title = resource(this).desc.format;
    console_stand_in(title).is_some()
        && host_resource(this)
            // SAFETY: a live resource.
            .is_some_and(|host| unsafe { host.GetDesc() }.Format.0 as u32 != pc_format(title))
}

/// Whether the texture `this` is in a [`CONSOLE_ONLY`] format and its host
/// copy has that same number, no stand-in: on the host another format,
/// whose texels do not hold the title's.
#[cfg(windows)]
pub(crate) fn console_unconverted(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let title = resource(this).desc.format;
    CONSOLE_ONLY.contains(&title)
        && host_resource(this)
            // SAFETY: a live resource.
            .is_some_and(|host| unsafe { host.GetDesc() }.Format.0 as u32 == title)
}

/// The title's format of the texture `this` when its host copy is in a
/// console stand-in ([`console_stands_in`]), whose texels are widened on
/// upload ([`widen_texels`]); 0 otherwise.
#[cfg(windows)]
pub(crate) fn widened_format(this: This) -> u32 {
    if console_stands_in(this) { resource(this).desc.format } else { 0 }
}

/// Widens the rows of one subresource that the console's layout detiled
/// into `linear` (each row at `pitch`, its texels at the start as the
/// console's `format` has them: `rows` rows of `width` texels, `depth`
/// slices) in place into the texels of its [`console_stand_in`]. Nothing
/// for a format that needs no conversion. Each row goes from its end back,
/// so no texel is overwritten before it is read (a host texel is at least
/// as wide as the console's).
/// Layouts of the console's formats, in our words: the first-named channel
/// in the lowest bits, as in every DXGI format, which holds for 116 and 117 (x, y, z, w);
/// 7e3 is 3 exponent bits (bias 3) over 7 mantissa bits, 6e4 4 (bias 7)
/// over 6, neither with a sign. Guess: neither has infinity or NaN, their
/// largest exponent is an ordinary one (31.875 and 510 at most). Format 189
/// is the hardware pair "2_10_10_10, SNORM" for all four channels,
/// so its alpha is read as a signed 2-bit value (1, 0, -1, -1 for 1, 0, 2,
/// 3), whatever the name says.
pub(crate) fn widen_texels(format: u32, linear: &mut [u8], pitch: usize, width: usize, rows: usize, depth: usize) {
    let (from, to): (usize, usize) = match format {
        116 | 117 | 189 => (4, 8),
        190 => (1, 2),
        _ => return,
    };
    if width.checked_mul(to).is_none_or(|row| row > pitch) {
        return;
    }
    for line in 0..rows.saturating_mul(depth) {
        let start = line * pitch;
        let Some(row) = linear.get_mut(start..start + width * to) else {
            return;
        };
        for x in (0..width).rev() {
            let mut texel = [0u8; 8];
            texel[..from].copy_from_slice(&row[x * from..x * from + from]);
            let wide = widen_texel(format, u32::from_le_bytes([texel[0], texel[1], texel[2], texel[3]]));
            row[x * to..x * to + to].copy_from_slice(&wide.to_le_bytes()[..to]);
        }
    }
}

/// One console texel (its low bytes) as the bytes of its stand-in, little
/// end first ([`widen_texels`]).
pub(super) fn widen_texel(format: u32, t: u32) -> u64 {
    let channel = |i: u32| (t >> (10 * i)) & 0x3ff;
    let alpha = t >> 30;
    match format {
        116 | 117 => {
            let (exponent_bits, bias): (u32, i32) = if format == 116 { (3, 3) } else { (4, 7) };
            let mantissa_bits = 10 - exponent_bits;
            let half = |v: u32| -> u64 {
                let e = v >> mantissa_bits;
                let m = v & ((1 << mantissa_bits) - 1);
                // As a half float: 5 exponent bits (bias 15), 10 mantissa.
                // A denormal of the small float is a normal half.
                let bits = if e == 0 {
                    if m == 0 {
                        return 0;
                    }
                    // m * 2^(1 - bias - mantissa_bits), normalised.
                    let lead = 31 - m.leading_zeros();
                    let exponent = lead as i32 + 1 - bias - mantissa_bits as i32 + 15;
                    (exponent as u32) << 10 | ((m << (10 - lead)) & 0x3ff)
                } else {
                    (e + 15 - bias as u32) << 10 | m << (10 - mantissa_bits)
                };
                u64::from(bits)
            };
            let one_third = [0x0000u64, 0x3555, 0x3955, 0x3c00]; // 0, 1/3, 2/3, 1 as halves
            half(channel(0)) | half(channel(1)) << 16 | half(channel(2)) << 32 | one_third[alpha as usize] << 48
        }
        189 => {
            let snorm = |v: u32, bits: u32, max: f32| -> u64 {
                // Sign-extended, then as the 16-bit SNORM nearest.
                let s = ((v << (32 - bits)) as i32) >> (32 - bits);
                let x = (s as f32 / max).max(-1.0);
                u64::from((x * 32767.0).round() as i16 as u16)
            };
            snorm(channel(0), 10, 511.0)
                | snorm(channel(1), 10, 511.0) << 16
                | snorm(channel(2), 10, 511.0) << 32
                | snorm(alpha, 2, 1.0) << 48
        }
        190 => u64::from((t & 0xf) * 17) | u64::from((t >> 4 & 0xf) * 17) << 8,
        _ => u64::from(t),
    }
}

/// The format of a texture the host GPU renders to or writes as unordered
/// access, for the title's `format`. The console's GPU does both with the
/// 16-bit colour formats B5G5R5A1 (86) and B4G4R4A4 (115), and
/// the title has full-screen targets in both; a host that refuses either use
/// (NVIDIA) refused the whole texture, so every pass that wrote it drew
/// nothing. There 8-bit RGBA stands in: the same channels in the same
/// order, every 4-bit level exact and every 5-bit level within 1/510.
/// The title also renders to R9G9B9E5 (67), which no PC GPU does: 16-bit
/// float RGBA stands in, with at least R9G9B9E5's precision and range.
/// The title's pipelines and views of such targets name the stand-in too
/// ([`view_format`], the host view checks).
/// shortcut: copies between such a target and a texture the title fills
/// itself in the 16-bit format are skipped ([`stands_in`]); convert them
/// if a pass turns out to need one.
pub(crate) fn target_format(format: u32) -> u32 {
    const STAND_INS: [(u32, u32); 3] = [(86, 28), (115, 28), (67, 10)];
    let Some(i) = STAND_INS.iter().position(|&(f, _)| f == format) else {
        return format;
    };
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::*;
        static REFUSED: std::sync::OnceLock<[bool; 3]> = std::sync::OnceLock::new();
        let refused = REFUSED.get_or_init(|| {
            STAND_INS.map(|(f, to)| {
                let Some(host) = crate::host::host() else {
                    return false;
                };
                let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32),
                    ..Default::default()
                };
                // SAFETY: a plain query into our own structure.
                let asked = unsafe {
                    host.device.CheckFeatureSupport(
                        D3D12_FEATURE_FORMAT_SUPPORT,
                        (&raw mut support).cast(),
                        size_of_val(&support) as u32,
                    )
                };
                let both = D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0
                    | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0;
                let refused = asked.is_err() || support.Support1.0 & both != both;
                if refused {
                    tracing::info!(format = f, stand_in = to, "the host does not render to this format: a stand-in is used");
                }
                refused
            })
        });
        if refused[i] {
            return STAND_INS[i].1;
        }
    }
    format
}

/// Whether the host copy of the title texture `this` is in a stand-in
/// format ([`target_format`], [`console_stand_in`]): its texels are not
/// laid out as the title's.
#[cfg(windows)]
pub(crate) fn stands_in(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let own = pc_format(resource(this).desc.format);
    (target_format(own) != own
        && host_resource(this)
            // SAFETY: a live resource.
            .is_some_and(|host| unsafe { host.GetDesc() }.Format.0 as u32 == target_format(own)))
        || console_stands_in(this)
}

/// Depth textures the title also asks unordered access for (the console
/// allows both; the host copy loses the unordered access): how many were
/// made, and how often such a texture was bound as the depth target,
/// cleared as depth, and asked for an unordered access view the host could
/// not give. Measured to decide what such textures need (a colour twin, or
/// to be colour textures altogether).
pub(crate) static DEPTH_UNORDERED: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Whether the title asked for both depth and unordered access for `this`.
#[cfg(windows)]
pub(crate) fn depth_and_unordered(this: This) -> bool {
    !this.is_null() && resource(this).desc.flags & 6 == 6
}
