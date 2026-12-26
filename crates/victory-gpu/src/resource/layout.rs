//! Sizes and layouts of the title's textures: bounds checks, the console swizzle, `texture_layout`,
//! `footprint` and the console to PC format map of a resource description.
//! Pure functions of a `ResourceDesc`; called from the title's threads (resource creation) and the list threads.
//! Must not allocate card memory: only sizes are worked out here.
//! Neighbours: `formats.rs` (the format stand-ins), `footprints.rs` (copyable footprints), `crate::texture`.

use super::*;

pub(super) const BUFFER: u32 = 1;
pub(super) const TEXTURE_3D: u32 = 4;

/// D3D12 texture geometry limits (D3D12_REQ_TEXTURE*_DIMENSION). Array
/// slices do not count towards the mip chain; a volume's depth does.
/// Zero mip levels asks D3D12 for the full chain.
pub(super) fn texture_bounds_error(desc: &ResourceDesc) -> Option<&'static str> {
    let depth = u64::from(desc.depth_or_array_size);
    let height = u64::from(desc.height);
    let width = desc.width;
    match desc.dimension {
        BUFFER => return None,
        2 if height != 1 => return Some("1D texture height must be one"),
        2 | 3 if width > 16384 || height > 16384 || depth > 2048 => {
            return Some("1D/2D texture extent or array size exceeds D3D12 limits");
        }
        TEXTURE_3D if width > 2048 || height > 2048 || depth > 2048 => {
            return Some("3D texture extent exceeds D3D12 limits");
        }
        2 | 3 | TEXTURE_3D => {}
        _ => return Some("unknown resource dimension"),
    }
    if width == 0 || height == 0 || depth == 0 {
        return Some("zero texture extent or array size");
    }
    // The console layout treats zero as one, but must never size a texture
    // for more than the D3D12 maximum sample count.
    if desc.sample_count > 32 {
        return Some("sample count exceeds D3D12 limits");
    }
    let largest = width.max(height).max(if desc.dimension == TEXTURE_3D { depth } else { 1 });
    if u32::from(desc.mip_levels) > largest.ilog2() + 1 {
        return Some("mip count exceeds the full texture chain");
    }
    None
}

pub(super) fn check_texture_bounds(desc: &ResourceDesc) -> bool {
    report_texture_bounds(desc, texture_bounds_error(desc))
}

pub(super) fn report_texture_bounds(desc: &ResourceDesc, error: Option<&str>) -> bool {
    if let Some(reason) = error {
        tracing::warn!(?desc, reason, id = "E-GPU-RESOURCE-TEXTURE-BOUNDS", "invalid D3D12 texture geometry");
        return false;
    }
    true
}

/// The host description is checked after console flags and formats have
/// been translated. Device-specific format and MSAA support is still the
/// driver's decision. Console layout calculations may treat zero samples as
/// one, but a host D3D12 description cannot contain zero samples.
#[cfg(windows)]
pub(super) fn host_texture_sample_error(desc: &ResourceDesc) -> Option<&'static str> {
    if desc.sample_count == 0 || desc.sample_count > 32 {
        return Some("sample count outside D3D12 limits");
    }
    if desc.sample_count > 1 && (desc.dimension != 3 || desc.mip_levels != 1 || desc.flags & 3 == 0) {
        return Some("MSAA requires a 2D render or depth target with one mip");
    }
    None
}

/// Bytes per element and the element's width in texels (4 for block
/// compression), by DXGI format number. `None` for 1-bit and video
/// formats. The console adds 116/117 (10-bit float color), 118-120 (16-bit
/// depth with 8-bit stencil, two planes: 3 bytes per texel), 189 (signed
/// 10-bit color), 190 (two 4-bit channels) and 191 (24/8 color).
pub(crate) fn element(format: u32) -> Option<(u64, u64)> {
    Some(match format {
        1..=4 => (16, 1),
        5..=8 => (12, 1),
        9..=22 => (8, 1),
        23..=47 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1),
        118..=120 => (3, 1),
        48..=59 | 68 | 69 | 85 | 86 | 115 => (2, 1),
        60..=65 | 190 => (1, 1),
        70..=72 | 79..=81 => (8, 4),
        73..=78 | 82..=84 | 94..=99 => (16, 4),
        _ => return None,
    })
}

/// The swizzle mode the console's layout library picks for a texture:
/// what `XGSuggestSwizzleMode` answers (`victory-hle`'s `xg`) and what a
/// description that leaves the mode open gets (layout 0, or 2 with `tiled`).
/// The rule is [`texture::suggest`], matched against the library itself;
/// a description that leaves the mode open is placed as if it did not
/// allow DCC (the library's create and suggest differ there), so creators
/// pass `flags` without it and the suggestion passes them whole.
///
/// `VICTORY_XG_SUGGEST_UAV=1` (read once, off by default): a texture whose
/// only use is UAV gets the console's pick, an XOR mode (`4KB_S_X`, or
/// `64KB_R_X` past 64 KiB of elements or with DCC allowed). Off it keeps
/// `4KB_S` (linear in 1D), as before the rule was matched. The `xg` computer
/// and the read-back of water maps address the XOR modes of 2D textures, but
/// the upload from title memory does not (`texture` `staging`), so a title
/// that fills such a texture from the CPU would lose its contents; on,
/// sizes, offsets and the tiling match the console's. Render targets and
/// depth were XOR modes already.
pub fn console_swizzle(
    dimension: texture::Dimension,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
    ask: texture::Ask,
) -> texture::Swizzle {
    static UAV_XOR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let pick = texture::suggest(dimension, width, height, format, flags, ask);
    let uav_only = flags & (texture::ALLOW_RENDER_TARGET | texture::ALLOW_DEPTH_STENCIL) == 0;
    let uav_xor = || {
        *UAV_XOR.get_or_init(|| std::env::var_os("VICTORY_XG_SUGGEST_UAV").is_some_and(|v| v == "1"))
    };
    if !pick.xor() || !uav_only || uav_xor() {
        pick
    } else if dimension == texture::Dimension::Tex1d {
        texture::Swizzle::LINEAR
    } else {
        texture::Swizzle::SW_4KB_S
    }
}

/// A texture's layout in console memory, as the console's layout library
/// gives it (`victory-hle`'s `xg` serves the same): the description's
/// layout field is `0x100 | swizzle mode`, 1 linear, 0 (or 2, 64 KiB
/// undefined) the library's pick, [`console_swizzle`].
pub(crate) fn texture_layout(desc: &ResourceDesc) -> Option<texture::Texture> {
    use texture::{Dimension, Swizzle, TextureDesc};
    const TEXTURE_1D: u32 = 2;
    const TEXTURE_2D: u32 = 3;
    let dimension = match desc.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        TEXTURE_2D => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let pick = |tiled| {
        console_swizzle(
            dimension,
            u32::try_from(desc.width).unwrap_or(u32::MAX),
            desc.height,
            desc.format,
            desc.flags & !texture::ALLOW_DCC,
            texture::Ask {
                tiled,
                small: false,
            },
        )
    };
    let swizzle = match desc.layout {
        0 => pick(false),
        1 => Swizzle::LINEAR,
        // 64 KiB undefined swizzle (reserved and tiled resources); the
        // library refuses it for 3D.
        2 if dimension != Dimension::Tex3d => pick(true),
        l if l & !0xff == 0x100 => Swizzle(l & 0xff),
        _ => return None,
    };
    texture::Texture::new(&TextureDesc {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array_size),
        mips: u32::from(desc.mip_levels),
        format: desc.format,
        samples: desc.sample_count.max(1),
        swizzle,
    })
    .ok()
}

/// Bytes and alignment a resource takes: buffers their width (64 KiB
/// aligned), textures their console layout (formats it does not know:
/// every mip of every array slice and sample, packed, 64 KiB aligned),
/// rounded up to the alignment.
///
/// Answered from a table of the calling thread when the description was asked
/// before (`VICTORY_FOOTPRINT_CACHE=0` turns that off, read once). The answer
/// is a pure function of the fields of [`FootprintKey`], so a hit is exact.
/// No bytes of the title or the card move here: this is arithmetic on the
/// 56-byte description the title passes, which `placed_bytes` asks for every
/// texture view the title writes into a slot (`HostHeap::note_buffer_inner`,
/// on the title's thread). Each ask built the whole layout (two vectors, the
/// swizzle pick, every mip) and dropped it for its size alone. Predicted from
/// the code, not measured: about 1 us an ask against about 10 ns, times the
/// placed texture views written a frame (`PLACED_TEXTURE_SLOTS`).
pub(super) fn footprint(desc: &ResourceDesc) -> Option<AllocationInfo> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_FOOTPRINT_CACHE").is_none_or(|v| v != "0")) {
        return footprint_of(desc);
    }
    let key = FootprintKey::of(desc);
    FOOTPRINTS.with(|table| {
        let mut table = table.borrow_mut();
        let slots = table.get_or_insert_with(|| vec![None; FOOTPRINT_SLOTS].into_boxed_slice());
        let slot = &mut slots[key.slot()];
        match slot {
            Some((known, answer)) if *known == key => *answer,
            _ => {
                let answer = footprint_of(desc);
                *slot = Some((key, answer));
                answer
            }
        }
    })
}

/// Places in a thread's table of [`footprint`] answers: direct-mapped, 128
/// entries of about 80 bytes, made at the thread's first ask.
const FOOTPRINT_SLOTS: usize = 128;

type FootprintTable = std::cell::RefCell<Option<Box<[Option<(FootprintKey, Option<AllocationInfo>)>]>>>;

thread_local! {
    static FOOTPRINTS: FootprintTable = const { std::cell::RefCell::new(None) };
}

/// The fields [`footprint_of`] reads and nothing else: the description's
/// padding holds whatever the title's stack had, and `sample_quality` is not
/// read, so neither may tell two asks apart.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FootprintKey {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: u32,
    sample_count: u32,
    layout: u32,
    flags: u32,
}

impl FootprintKey {
    fn of(d: &ResourceDesc) -> Self {
        Self {
            dimension: d.dimension,
            alignment: d.alignment,
            width: d.width,
            height: d.height,
            depth_or_array_size: d.depth_or_array_size,
            mip_levels: d.mip_levels,
            format: d.format,
            sample_count: d.sample_count,
            layout: d.layout,
            flags: d.flags,
        }
    }

    fn slot(&self) -> usize {
        let mut h = u64::from(self.format) | u64::from(self.dimension) << 32;
        for part in [self.width, u64::from(self.height), u64::from(self.mip_levels), self.alignment, u64::from(self.flags) | u64::from(self.layout) << 32] {
            h = (h ^ part).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
        }
        h ^= u64::from(self.depth_or_array_size) | u64::from(self.sample_count) << 16;
        (h.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - FOOTPRINT_SLOTS.trailing_zeros())) as usize
    }
}

fn footprint_of(desc: &ResourceDesc) -> Option<AllocationInfo> {
    if texture_bounds_error(desc).is_some() {
        return None;
    }
    if desc.dimension != BUFFER
        && let Some(t) = texture_layout(desc)
    {
        // As the console: the layout's own alignment unless more is asked
        // (4 KiB for 4 KiB modes, where PC says 64 KiB).
        // The title keeps these sizes in its texture tables, and its streaming
        // asserts when they disagree with the streamed layout.
        let alignment = desc.alignment.max(t.alignment);
        if !alignment.is_power_of_two() {
            return None;
        }
        return Some(AllocationInfo {
            size: t.size.checked_next_multiple_of(alignment)?,
            alignment,
        });
    }
    let bytes = if desc.dimension == BUFFER {
        desc.width
    } else {
        let (element, block) = element(desc.format)?;
        let (depth, slices) = if desc.dimension == TEXTURE_3D {
            (u64::from(desc.depth_or_array_size), 1)
        } else {
            (1, u64::from(desc.depth_or_array_size))
        };
        let height = u64::from(desc.height);
        let mips = mip_count(desc);
        let mut chain = 0u64;
        for mip in 0..mips.min(64) {
            let w = (desc.width >> mip).max(1).div_ceil(block);
            let h = (height >> mip).max(1).div_ceil(block);
            let d = (depth >> mip).max(1);
            chain = chain.checked_add(w.checked_mul(h)?.checked_mul(d)?.checked_mul(element)?)?;
        }
        chain
            .checked_mul(slices)?
            .checked_mul(u64::from(desc.sample_count.max(1)))?
    };
    if bytes == 0 {
        return None;
    }
    let minimum = if desc.sample_count > 1 { MIB_4 } else { KIB_64 };
    let alignment = desc.alignment.max(minimum);
    if !alignment.is_power_of_two() {
        return None;
    }
    Some(AllocationInfo {
        size: bytes.checked_next_multiple_of(KIB_64)?,
        alignment,
    })
}

/// The console's D16_UNORM_S8_UINT.
pub(crate) const DEPTH16_STENCIL8: u32 = 118;

/// A format as the host has it. The console's 16-bit depth with stencil
/// (and its typeless views) has no PC format: the 24-bit ones stand in.
pub(crate) fn pc_format(format: u32) -> u32 {
    match format {
        DEPTH16_STENCIL8 => 45,
        119 => 46,
        120 => 47,
        other => other,
    }
}
