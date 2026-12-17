//! `xg_xs.dll`: the console's texture layout library. Titles ask it which
//! swizzle mode a texture should use, how large it is, where each mip and
//! slice lies, and to copy linear data into tiled memory and back. Served
//! from `victory_formats::texture`.
//!
//! The title imports `XGCreateTextureComputer` and
//! `XGSuggestSwizzleMode` and calls these computer methods: Release (0x08),
//! the layout (0x10), copies into (0x40) and out of (0x48) a subresource,
//! and the 64 KiB tiling (0x50). The other slots log and fail.
#![allow(non_snake_case)]
// Title code passes pointers the real library would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicU32, Ordering};

use victory_formats::texture::{self, Ask, Dimension, Error, Layout, Swizzle, Texture, TextureDesc};
use victory_gpu::resource::console_swizzle;

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;

/// `D3D12_RESOURCE_DESC`, whose layout field carries `0x100 | swizzle
/// mode` on the console (1 row major, 0 "pick one").
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    pub layout: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<ResourceDesc>() == 0x38);

const SWIZZLED: u32 = 0x100;
const ROW_MAJOR: u32 = 1;
/// `XG_TEXTURE_LAYOUT` 2: 64 KiB with a swizzle left to the library, for
/// reserved and tiled resources.
const UNDEFINED_64KB: u32 = 2;
const TEXTURE_1D: u32 = 2;
const TEXTURE_3D: u32 = 4;
/// `XG_SUGGEST_SWIZZLE_MODE_FLAGS`: save memory rather than be fast.
const FOR_MEMORY: u32 = 2;
/// Depth without its HTILE plane (`DENY_DEPTH_STENCIL_HTILE`).
const NO_HTILE: u32 = 0x8000_0000;

fn dimension(desc: &ResourceDesc) -> Option<Dimension> {
    Some(match desc.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        3 => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    })
}

/// The library's pick for a description ([`console_swizzle`], the rule). The title's two callers pass flags 0
/// and layout 0, with render target, depth and UAV from its own texture
/// flags and DCC allowed on some; the layout field of the description is
/// read only for the 64 KiB undefined layout.
fn suggested(desc: &ResourceDesc, flags: u32) -> Option<Swizzle> {
    Some(console_swizzle(
        dimension(desc)?,
        u32::try_from(desc.width).unwrap_or(u32::MAX),
        desc.height,
        desc.format,
        desc.flags,
        Ask {
            tiled: desc.layout == UNDEFINED_64KB,
            small: flags & FOR_MEMORY != 0,
        },
    ))
}

/// `(desc, flags, out layout)`; the title passes flags 0 and puts the
/// result in the description's layout field.
pub extern "system" fn XGSuggestSwizzleMode(
    desc: *const ResourceDesc,
    flags: u32,
    out: *mut u32,
) -> HRESULT {
    // SAFETY: the title passes a description and room for the layout
    // (either may be null).
    match unsafe { (desc.as_ref(), out.as_mut()) } {
        (Some(desc), Some(out)) => match suggested(desc, flags) {
            Some(mode) => {
                *out = SWIZZLED | mode.0;
                S_OK
            }
            None => E_INVALIDARG,
        },
        _ => E_INVALIDARG,
    }
}

#[repr(C)]
pub struct Computer {
    vtable: &'static Vtable,
    refs: AtomicU32,
    desc: ResourceDesc,
    mips: u32,
    texture: Texture,
}

type This = *mut Computer;

fn computer<'a>(this: This) -> &'a Computer {
    // SAFETY: called from computer methods only.
    unsafe { &*this }
}

pub extern "system" fn XGCreateTextureComputer(
    desc: *const ResourceDesc,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description and room for a pointer.
    let (Some(&desc), false) = (unsafe { desc.as_ref() }, out.is_null()) else {
        return E_INVALIDARG;
    };
    let Some(texture) = texture(&desc) else {
        tracing::warn!(?desc, id = "E-HLE-XG-TEXTURE-LAYOUT", "no texture layout");
        return E_INVALIDARG;
    };
    tracing::debug!(
        width = desc.width,
        height = desc.height,
        format = desc.format,
        layout = format_args!("{:#x}", desc.layout),
        size = texture.size,
        "texture computer"
    );
    let mips = texture.planes[0].layout.mips.len() as u32;
    let computer = Box::new(Computer {
        vtable: &VTABLE,
        refs: AtomicU32::new(1),
        desc,
        mips,
        texture,
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(computer)) };
    S_OK
}

fn texture(desc: &ResourceDesc) -> Option<Texture> {
    let dimension = dimension(desc)?;
    // A description that leaves the mode open is placed without regard to
    // DCC (the library's create differs from its suggestion there), and
    // the library refuses the 64 KiB undefined layout for 3D.
    let open = ResourceDesc {
        flags: desc.flags & !texture::ALLOW_DCC,
        ..*desc
    };
    let swizzle = match desc.layout {
        0 => suggested(&open, 0)?,
        UNDEFINED_64KB if dimension != Dimension::Tex3d => suggested(&open, 0)?,
        ROW_MAJOR => Swizzle::LINEAR,
        l if l & !0xff == SWIZZLED => Swizzle(l & 0xff),
        _ => return None,
    };
    let wanted = TextureDesc {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array),
        mips: u32::from(desc.mips),
        format: desc.format,
        samples: desc.samples.max(1),
        swizzle,
    };
    // What the library refuses although a layout exists (MSAA or depth
    // outside their modes, tiled 1D...), it refuses here too.
    if !texture::accepts(&wanted, desc.flags, desc.layout == UNDEFINED_64KB) {
        return None;
    }
    let texture = Texture::new(&wanted).ok()?;
    // The layout struct has room for 15 mips.
    (texture.planes[0].layout.mips.len() <= MIPS).then_some(texture)
}

const MIPS: usize = 15;

/// One mip in the layout the title reads (offsets 0x00, 0x08, 0x10 and
/// 0x1c are read by the title; the rest follow the library's
/// older public shape).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct MipOut {
    pub size: u64,
    pub offset: u64,
    pub slice_size: u64,
    pub pitch_texels: u32,
    pub pitch_bytes: u32,
    pub alignment: u32,
    /// Width, height in elements, depth or array size.
    pub padded: [u32; 3],
    pub elements: [u32; 2],
    pub texels: [u32; 2],
    pub depth_or_array: u32,
    pub samples: u32,
    pub swizzle: u32,
    pub bank_rotation: [u64; 2],
    pub slice_depth: u32,
    pub in_tail: u32,
    /// Where a tail mip starts in elements: x bits 0-10, y 11-21.
    pub tail_position: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PlaneOut {
    /// 1 data, 7 depth, 8 stencil (metadata planes are not made).
    pub usage: u32,
    pub size: u64,
    pub slice_size: u64,
    pub offset: u64,
    pub alignment: u64,
    pub element_bytes: u32,
    pub standard_mips: u32,
    pub tail_mips: u32,
    pub mips: [MipOut; MIPS],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LayoutOut {
    pub size: u64,
    pub alignment: u64,
    pub mips: u32,
    pub planes: u32,
    pub plane: [PlaneOut; 4],
    pub dimension: u32,
}
const _: () = assert!(size_of::<MipOut>() == 0x70);
const _: () = assert!(size_of::<PlaneOut>() == 0x6c8);
const _: () = assert!(size_of::<LayoutOut>() == 0x1b40);

/// Bank rotation the library reports for the 64 KiB XOR modes (`_X`): an
/// address bit mask and the bytes it turns by per slice, both 32 KiB, for
/// every mip and sample count;
/// 0 for every other mode.
fn bank_rotation(swizzle: Swizzle) -> [u64; 2] {
    if (24..=27).contains(&swizzle.0) {
        [0x8000; 2]
    } else {
        [0; 2]
    }
}

fn mip_out(desc: &ResourceDesc, l: &Layout, i: usize) -> MipOut {
    let m = &l.mips[i];
    let bpe = u64::from(l.desc.element_bytes);
    let block = l.desc.block;
    let three_d = desc.dimension == TEXTURE_3D;
    let array = u32::from(desc.depth_or_array).max(1);
    let mut out = MipOut {
        pitch_texels: m.pitch * block,
        pitch_bytes: m.pitch * l.desc.element_bytes,
        padded: [m.pitch, m.rows, if three_d { m.depth_pitch } else { array }],
        elements: [m.width, m.height],
        texels: [((desc.width >> i) as u32).max(1), (desc.height >> i).max(1)],
        depth_or_array: if three_d { m.depth } else { array },
        samples: l.desc.samples,
        slice_depth: l.block[2],
        // The texture's own mode for every mip, the tail's included.
        swizzle: l.desc.swizzle.0,
        bank_rotation: bank_rotation(l.desc.swizzle),
        ..MipOut::default()
    };
    let slice = u64::from(m.pitch) * u64::from(m.rows) * bpe;
    let depth = u64::from(if three_d { m.depth_pitch } else { 1 });
    match m.tail {
        None => {
            out.offset = m.offset;
            out.slice_size = slice * u64::from(l.desc.samples);
            out.size = out.slice_size * depth;
            out.alignment = l.alignment as u32;
        }
        Some(t) => {
            out.in_tail = 1;
            out.alignment = 256;
            // Where the mip starts in the tail, in elements; a 3D tail mip
            // (thick or thin) is placed by this alone and spans the tail
            // block, a 2D one also by its byte offset.
            out.tail_position = t.x | t.y << 11;
            if three_d {
                out.slice_size = l.alignment / u64::from(l.block[2]);
            } else {
                out.offset = u64::from(t.offset);
                out.slice_size = slice;
            }
            out.size = out.slice_size * depth;
        }
    }
    out
}

extern "system" fn add_ref(this: This) -> u32 {
    computer(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release(this: This) -> u32 {
    let left = computer(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: made by `Box::into_raw` in `XGCreateTextureComputer`; the
        // last reference is gone.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

extern "system" fn layout(this: This, out: *mut LayoutOut) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let c = computer(this);
    // SAFETY: the title passes room for the layout; every field is plain
    // data, so zeroes are a valid start.
    let out = unsafe {
        out.write_bytes(0, 1);
        &mut *out
    };
    out.size = c.texture.size;
    out.alignment = c.texture.alignment;
    out.mips = c.mips;
    out.planes = c.texture.planes.len() as u32;
    out.dimension = c.desc.dimension;
    // The library calls a depth plane "depth" only beside stencil or
    // without mips. A depth-stencil format not allowed as depth is two
    // planes it calls luma and chroma.
    let allowed = c.desc.flags & texture::ALLOW_DEPTH_STENCIL != 0;
    let depth = allowed && (c.texture.planes.len() > 1 || c.mips == 1);
    let planar = c.texture.planes.len() > 1 && !allowed;
    for (plane, p) in out.plane.iter_mut().zip(&c.texture.planes) {
        let l = &p.layout;
        plane.usage = match (p.stencil, depth, planar) {
            (true, _, true) => 6,
            (false, _, true) => 5,
            (true, _, false) => 8,
            (false, true, false) => 7,
            (false, false, false) => 1,
        };
        plane.size = l.size;
        plane.slice_size = l.slice_size;
        plane.offset = p.offset;
        plane.alignment = l.alignment;
        plane.element_bytes = l.desc.element_bytes;
        plane.standard_mips = l.first_tail_mip;
        plane.tail_mips = c.mips - l.first_tail_mip;
        for (i, mip) in plane.mips.iter_mut().take(l.mips.len()).enumerate() {
            *mip = mip_out(&c.desc, l, i);
        }
    }
    S_OK
}

/// The plane, its mip and array slice for a subresource index, and the
/// tiled bytes and the linear bytes the copy touches.
struct CopyArgs<'a> {
    layout: &'a Layout,
    mip: u32,
    slice: u32,
    tiled: usize,
    linear: usize,
}

fn copy_args(
    c: &Computer,
    plane: u32,
    subresource: u32,
    row: u32,
    depth: u32,
) -> Option<CopyArgs<'_>> {
    let p = c.texture.planes.get(plane as usize)?;
    let l = &p.layout;
    let (mip, slice) = (subresource % c.mips, subresource / c.mips);
    let m = l.mips.get(mip as usize)?;
    let bytes = m.width as usize * l.desc.element_bytes as usize;
    let depths = l.subresource_depth(mip) as usize;
    let linear = (depths - 1) * depth as usize + (m.height as usize - 1) * row as usize + bytes;
    Some(CopyArgs {
        layout: l,
        mip,
        slice,
        tiled: (p.offset + l.size) as usize,
        linear,
    })
}

fn result(r: Result<(), Error>) -> HRESULT {
    match r {
        Ok(()) => S_OK,
        Err(Error::Unsupported) => E_NOTIMPL,
        Err(_) => E_INVALIDARG,
    }
}

/// `(tiled base, plane, subresource, linear, row pitch, depth pitch)`.
extern "system" fn copy_into(
    this: This,
    tiled: *mut u8,
    plane: u32,
    subresource: u32,
    linear: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(this);
    let Some(a) = copy_args(c, plane, subresource, row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let offset = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the whole texture and its rows.
    let (tiled, linear) = unsafe {
        (
            std::slice::from_raw_parts_mut(tiled.add(offset), a.tiled - offset),
            std::slice::from_raw_parts(linear, a.linear),
        )
    };
    let r = a
        .layout
        .tile(tiled, a.mip, a.slice, linear, row as usize, depth as usize);
    if r.is_err() {
        tracing::warn!(?r, desc = ?c.desc, subresource, id = "E-HLE-XG-COPY-INTO-TEXTURE-FAILED", "copy into a texture failed");
    }
    result(r)
}

/// `(linear, plane, subresource, sample, tiled base, row pitch, depth
/// pitch)`.
#[allow(clippy::too_many_arguments)]
extern "system" fn copy_from(
    this: This,
    linear: *mut u8,
    plane: u32,
    subresource: u32,
    _sample: u32,
    tiled: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(this);
    let Some(a) = copy_args(c, plane, subresource, row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let offset = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the whole texture and its rows.
    let (tiled, linear) = unsafe {
        (
            std::slice::from_raw_parts(tiled.add(offset), a.tiled - offset),
            std::slice::from_raw_parts_mut(linear, a.linear),
        )
    };
    let r = a
        .layout
        .detile(tiled, a.mip, a.slice, linear, row as usize, depth as usize);
    if r.is_err() {
        tracing::warn!(?r, desc = ?c.desc, subresource, id = "E-HLE-XG-COPY-OUT-TEXTURE-FAILED", "copy out of a texture failed");
    }
    result(r)
}

#[repr(C)]
pub struct PackedMips {
    pub standard: u8,
    pub packed: u8,
    pub tiles: u32,
    pub start: u32,
}

#[repr(C)]
pub struct SubresourceTiling {
    pub width: u32,
    pub height: u16,
    pub depth: u16,
    pub start: u32,
}

const TILE: u64 = 64 << 10;

/// `(total tiles, packed mips, tile shape in texels, in: room / out:
/// count, first, subresource tilings)`, in 64 KiB tiles of plane 0, for 2D
/// 64 KiB modes only (others fail, as on the console: 1D and 3D as not
/// implemented, other block sizes and depth with its HTILE plane as a
/// plain failure). The mip tail is the packed part, tile 0 of each slice.
/// Tilings are by subresource (mips of slice 0, then slice 1...), the
/// packed mips zeroed; as the console's library does, the list holds as
/// many as there are standard mips in all slices, so with a tail it stops
/// short of the last slices (the title reads slice 0).
extern "system" fn tiling(
    this: This,
    tiles: *mut u32,
    packed: *mut PackedMips,
    shape: *mut [u32; 3],
    count: *mut u32,
    first: u32,
    out: *mut SubresourceTiling,
) -> HRESULT {
    let c = computer(this);
    let l = &c.texture.planes[0].layout;
    let htile =
        c.desc.flags & texture::ALLOW_DEPTH_STENCIL != 0 && c.desc.flags & NO_HTILE == 0;
    if l.alignment != TILE || htile {
        return E_FAIL;
    }
    if c.desc.dimension != 3 {
        return E_NOTIMPL;
    }
    let standard = l.first_tail_mip;
    let tail_tiles = match standard {
        0 => l.slice_size / TILE,
        s if s < c.mips => l.mips[s as usize - 1].offset / TILE,
        _ => 0,
    };
    let block = l.desc.block;
    // SAFETY: each output is null or room for its value; `out` has room
    // for `*count` entries.
    unsafe {
        if let Some(t) = tiles.as_mut() {
            *t = (l.size / TILE) as u32;
        }
        if let Some(p) = packed.as_mut() {
            *p = PackedMips {
                standard: standard as u8,
                packed: (c.mips - standard) as u8,
                tiles: tail_tiles as u32,
                start: 0,
            };
        }
        if let Some(s) = shape.as_mut() {
            *s = [l.block[0] * block, l.block[1] * block, l.block[2]];
        }
        if let Some(n) = count.as_mut() {
            let available = (standard * l.slices).saturating_sub(first);
            if out.is_null() {
                *n = available;
                return S_OK;
            }
            let wanted = available.min(*n);
            for i in 0..wanted {
                // Entry i is subresource first + i, packed mips included
                // (zeroed); only the count stops at the standard ones.
                let (slice, mip) = ((first + i) / c.mips, (first + i) % c.mips);
                let entry = if mip >= standard {
                    SubresourceTiling {
                        width: 0,
                        height: 0,
                        depth: 0,
                        start: 0,
                    }
                } else {
                    let m = &l.mips[mip as usize];
                    SubresourceTiling {
                        width: m.pitch / l.block[0],
                        height: (m.rows / l.block[1]) as u16,
                        depth: 1,
                        start: ((u64::from(slice) * l.slice_size + m.offset) / TILE) as u32,
                    }
                };
                out.add(i as usize).write(entry);
            }
            *n = wanted;
        }
    }
    S_OK
}

/// Slot 0x30 `(plane, mip, x, y, z or slice, sample, bit position)`: an
/// element's byte offset from the texture's start. The title reads
/// texels of a 128x4 `4KB_S` texture on the CPU through it;
/// an error returned as an offset made it read wild memory. 0 if outside.
extern "system" fn element_offset(
    this: This,
    plane: u32,
    mip: u32,
    x: u64,
    y: u32,
    z: u32,
    _sample: u32,
    bit: *mut u32,
) -> u64 {
    if !bit.is_null() {
        // SAFETY: the caller passes room for the bit position or null.
        unsafe { bit.write(0) };
    }
    let Some(p) = computer(this).texture.planes.get(plane as usize) else {
        return 0;
    };
    let x = u32::try_from(x).unwrap_or(u32::MAX);
    match p.layout.offset(mip, x, y, z) {
        Ok(at) => p.offset + at,
        Err(e) => {
            tracing::warn!(?e, mip, x, y, z, id = "E-HLE-XG-TEXEL-OUTSIDE-TEXTURE", "texel outside its texture");
            0
        }
    }
}

/// Slots the title does not call: size, alignment, offsets, coordinates,
/// view descriptor, tiled-resource query.
extern "system" fn unused(this: This) -> HRESULT {
    tracing::warn!(desc = ?computer(this).desc, id = "E-HLE-XG-UNIMPLEMENTED-TEXTURE-COMPUTER-METHOD", "unimplemented texture computer method");
    E_NOTIMPL
}

#[repr(C)]
struct Vtable([*const (); 13]);
// SAFETY: function addresses only.
unsafe impl Sync for Vtable {}

static VTABLE: Vtable = Vtable([
    add_ref as *const (),   // 0x00
    release as *const (),   // 0x08
    layout as *const (),    // 0x10
    unused as *const (),    // 0x18 size
    unused as *const (),    // 0x20 alignment
    unused as *const (),    // 0x28 mip offset
    element_offset as *const (), // 0x30
    unused as *const (),    // 0x38 element coordinate
    copy_into as *const (), // 0x40
    copy_from as *const (), // 0x48
    tiling as *const (),    // 0x50
    unused as *const (),    // 0x58 view descriptor
    unused as *const (),    // 0x60 tiled resource?
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xg",
        dlls: &["xg_xs.dll"],
        exports: vec![
            hle_export!(XGCreateTextureComputer),
            hle_export!(XGSuggestSwizzleMode),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(width: u64, height: u32, mips: u16, format: u32, layout: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array: 1,
            mips,
            format,
            samples: 1,
            quality: 0,
            layout,
            flags: 0,
        }
    }

    /// Method `index` of a computer, as the title calls it: ours or the
    /// console library's (the oracle test), both a method table first.
    fn slot<T: Copy>(c: This, index: usize) -> T {
        // SAFETY: the computer is live and starts with a pointer to its
        // method table; T is the slot's function type.
        unsafe { std::mem::transmute_copy(&*(*c.cast::<*const usize>()).add(index)) }
    }

    fn create(d: &ResourceDesc) -> This {
        let mut c = std::ptr::null_mut();
        assert_eq!(XGCreateTextureComputer(d, &mut c), S_OK);
        c
    }

    /// Element offsets: linear rows of 1 KiB (128 elements), 0 outside.
    #[test]
    fn element_offsets_follow_the_layout() {
        type Offset = extern "system" fn(This, u32, u32, u64, u32, u32, u32, *mut u32) -> u64;
        let c = create(&desc(128, 4, 1, 11, 0x100));
        let offset: Offset = slot(c, 6);
        let mut bit = 7;
        assert_eq!(offset(c, 0, 0, 3, 1, 0, 0, &mut bit), (128 + 3) * 8);
        assert_eq!(bit, 0);
        assert_eq!(offset(c, 0, 0, 128, 0, 0, 0, std::ptr::null_mut()), 0);
        slot::<extern "system" fn(This) -> u32>(c, 1)(c);
    }

    #[test]
    fn suggestions_follow_the_use() {
        let mut out = 0;
        let mut d = desc(256, 256, 1, 98, 0);
        assert_eq!(XGSuggestSwizzleMode(&d, 0, &mut out), S_OK);
        assert_eq!(out, 0x105);
        d.flags = texture::ALLOW_RENDER_TARGET;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x11b);
        // Asked to save memory, a render target is 4KB_S.
        XGSuggestSwizzleMode(&d, FOR_MEMORY, &mut out);
        assert_eq!(out, 0x105);
        // The 64 KiB undefined layout: 64KB_D, unless DCC is allowed.
        d.layout = UNDEFINED_64KB;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x10a);
        d.flags |= texture::ALLOW_DCC;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x11b);
        d.layout = 0;
        d.flags = texture::ALLOW_DEPTH_STENCIL;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x118);
        // A 3D render target stays 64KB_R_X.
        d.flags = texture::ALLOW_RENDER_TARGET;
        d.dimension = TEXTURE_3D;
        XGSuggestSwizzleMode(&d, FOR_MEMORY, &mut out);
        assert_eq!(out, 0x11b);
        // A 1D render target is linear; 1D depth is not.
        d.dimension = TEXTURE_1D;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x100);
        d.flags = texture::ALLOW_DEPTH_STENCIL;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x118);
        d.dimension = 9;
        assert_eq!(XGSuggestSwizzleMode(&d, 0, &mut out), E_INVALIDARG);
    }

    fn layout(c: This) -> Box<LayoutOut> {
        // SAFETY: plain data, filled by the call.
        let mut l: Box<LayoutOut> = Box::new(unsafe { std::mem::zeroed() });
        let get: extern "system" fn(This, *mut LayoutOut) -> HRESULT = slot(c, 2);
        assert_eq!(get(c, &mut *l), S_OK);
        l
    }

    type Tiling = extern "system" fn(
        This,
        *mut u32,
        *mut PackedMips,
        *mut [u32; 3],
        *mut u32,
        u32,
        *mut SubresourceTiling,
    ) -> HRESULT;

    /// `(result, total tiles, count, (width, height, depth, start) of each
    /// entry)` with room for 64 entries from the first.
    fn tilings(c: This) -> (HRESULT, u32, u32, Vec<(u32, u16, u16, u32)>) {
        let tiling: Tiling = slot(c, 10);
        let (mut tiles, mut shape, mut n) = (0, [0; 3], 64);
        let mut packed = PackedMips {
            standard: 0,
            packed: 0,
            tiles: 0,
            start: 0,
        };
        let mut subs: Vec<SubresourceTiling> = (0..64)
            .map(|_| SubresourceTiling {
                width: 0,
                height: 0,
                depth: 0,
                start: 0,
            })
            .collect();
        let hr = tiling(
            c,
            &mut tiles,
            &mut packed,
            &mut shape,
            &mut n,
            0,
            subs.as_mut_ptr(),
        );
        let entries = subs[..n.min(64) as usize]
            .iter()
            .map(|s| (s.width, s.height, s.depth, s.start))
            .collect();
        (hr, tiles, n, entries)
    }

    /// Fields of a 2D chain as the library reports them: every mip
    /// in the texture's own mode, tail mips by byte offset and position.
    #[test]
    fn tail_mips_report_offset_position_and_mode() {
        // 100x100 R8G8B8A8, 7 mips, 4KB_S: mips 3-6 in the tail.
        let c = create(&desc(100, 100, 7, 28, 0x105));
        let l = layout(c);
        let p = &l.plane[0];
        assert_eq!((p.standard_mips, p.tail_mips), (3, 4));
        let tail: Vec<_> = p.mips[3..7]
            .iter()
            .map(|m| (m.in_tail, m.swizzle, m.offset, m.tail_position))
            .collect();
        assert_eq!(
            tail,
            [
                (1, 5, 0x800, 16),
                (1, 5, 0x600, 8 | 16 << 11),
                (1, 5, 0x500, 24 << 11),
                (1, 5, 0x400, 16 << 11),
            ]
        );
        assert_eq!(p.mips[0].bank_rotation, [0, 0]);
        assert_eq!(release(c), 0);

        // 100x100 R16G16B16A16_FLOAT in 64KB_R_X: mip 0 after the tail
        // block, the rest in it, and a bank rotation on every mip.
        let c = create(&desc(100, 100, 7, 10, 0x11b));
        let l = layout(c);
        let p = &l.plane[0];
        assert_eq!((p.standard_mips, p.tail_mips), (1, 6));
        assert_eq!((p.mips[0].offset, p.mips[0].swizzle), (0x10000, 27));
        assert!(p.mips[..7].iter().all(|m| m.bank_rotation == [0x8000; 2]));
        assert!(p.mips[1..7].iter().all(|m| m.in_tail == 1 && m.swizzle == 27));
        assert_eq!(release(c), 0);
    }

    /// Tilings are listed by subresource, as many as standard mips in all
    /// slices, with the packed mips zeroed.
    #[test]
    fn tilings_are_listed_by_subresource() {
        // 65x65, 4 slices, 7 mips, R32G32B32A32 in 64KB_S: 2 standard mips
        // a slice, so 8 entries reach slice 1's first mip.
        let mut d = desc(65, 65, 7, 2, 0x109);
        d.depth_or_array = 4;
        let c = create(&d);
        let (hr, _, n, subs) = tilings(c);
        assert_eq!((hr, n), (S_OK, 8));
        assert_eq!(subs[0].0, 2);
        assert!(subs[2..7].iter().all(|&s| s == (0, 0, 0, 0)));
        assert_eq!(subs[7], (2, 2, 1, 8));
        assert_eq!(release(c), 0);

        // 512x512, 3 slices, 10 mips: 4 standard mips a slice of 86 tiles
        // (tail, then 1 + 4 + 16 + 64 from the smallest standard mip up).
        let mut d = desc(512, 512, 10, 2, 0x109);
        d.depth_or_array = 3;
        let c = create(&d);
        let (hr, tiles, n, subs) = tilings(c);
        assert_eq!((hr, tiles, n), (S_OK, 3 * 86, 12));
        assert_eq!((subs[10].3, subs[11].3), (108, 92));
        assert_eq!(release(c), 0);

        // 3D is not implemented; depth with its HTILE plane fails.
        let mut d = desc(64, 64, 1, 28, 0x109);
        d.dimension = TEXTURE_3D;
        d.depth_or_array = 4;
        let c = create(&d);
        assert_eq!(tilings(c).0, E_NOTIMPL);
        assert_eq!(release(c), 0);
        let mut d = desc(256, 256, 1, 40, 0x118);
        d.flags = texture::ALLOW_DEPTH_STENCIL;
        let c = create(&d);
        assert_eq!(tilings(c).0, E_FAIL);
        assert_eq!(release(c), 0);
        d.flags |= NO_HTILE;
        let c = create(&d);
        assert_eq!(tilings(c).0, S_OK);
        assert_eq!(release(c), 0);
    }

    /// What the console's library refuses to make, refused here too.
    #[test]
    fn refused_descriptions_fail() {
        let mut c = std::ptr::null_mut();
        let mut refused = |d: ResourceDesc| XGCreateTextureComputer(&d, &mut c) == E_INVALIDARG;
        assert!(refused(desc(256, 256, 1, 28, 0x117)));
        assert!(refused(desc(256, 256, 1, 2, 0x118)));
        let mut msaa = desc(256, 256, 1, 28, 0x109);
        msaa.samples = 4;
        assert!(refused(msaa));
        let mut line = desc(256, 1, 1, 28, 0x101);
        line.dimension = TEXTURE_1D;
        assert!(refused(line));
        line.layout = 0x100;
        assert!(!refused(line));
        assert_eq!(release(c), 0);
    }

    /// The title's calls: layout, then a copy in and out of each mip.
    #[test]
    fn layout_and_copies_through_the_object() {
        // 256x256 BC7, full chain, 64 KiB display mode.
        let c = create(&desc(256, 256, 0, 98, 0x10a));
        // SAFETY: plain data, filled by the call.
        let mut l: Box<LayoutOut> = Box::new(unsafe { std::mem::zeroed() });
        let get: extern "system" fn(This, *mut LayoutOut) -> HRESULT = slot(c, 2);
        assert_eq!(get(c, &mut *l), S_OK);
        assert_eq!(
            (l.size, l.alignment, l.mips, l.planes),
            (131072, 65536, 9, 1)
        );
        let p = &l.plane[0];
        assert_eq!((p.standard_mips, p.tail_mips, p.element_bytes), (1, 8, 16));
        assert_eq!((p.mips[0].offset, p.mips[0].pitch_bytes), (65536, 1024));
        assert_eq!((p.mips[1].offset, p.mips[1].in_tail), (32768, 1));

        type Into = extern "system" fn(This, *mut u8, u32, u32, *const u8, u32, u32) -> HRESULT;
        type From =
            extern "system" fn(This, *mut u8, u32, u32, u32, *const u8, u32, u32) -> HRESULT;
        let (into, from): (Into, From) = (slot(c, 8), slot(c, 9));
        let mut tiled = vec![0u8; l.size as usize];
        for mip in 0..9u32 {
            let m = &p.mips[mip as usize];
            let row = m.elements[0] * 16;
            let rows: Vec<u8> = (0..row * m.elements[1]).map(|i| (i ^ mip) as u8).collect();
            assert_eq!(
                into(c, tiled.as_mut_ptr(), 0, mip, rows.as_ptr(), row, 0),
                S_OK
            );
            let mut back = vec![0u8; rows.len()];
            assert_eq!(
                from(c, back.as_mut_ptr(), 0, mip, 0, tiled.as_ptr(), row, 0),
                S_OK
            );
            assert_eq!(back, rows, "mip {mip}");
        }
        // 0x50: one tile for the tail, one for mip 0.
        type Tiling = extern "system" fn(
            This,
            *mut u32,
            *mut PackedMips,
            *mut [u32; 3],
            *mut u32,
            u32,
            *mut SubresourceTiling,
        ) -> HRESULT;
        let tiling: Tiling = slot(c, 10);
        let (mut tiles, mut shape, mut n) = (0, [0; 3], 4);
        let mut packed = PackedMips {
            standard: 0,
            packed: 0,
            tiles: 0,
            start: 0,
        };
        let mut subs: Vec<SubresourceTiling> = (0..4)
            .map(|_| SubresourceTiling {
                width: 0,
                height: 0,
                depth: 0,
                start: 0,
            })
            .collect();
        assert_eq!(
            tiling(
                c,
                &mut tiles,
                &mut packed,
                &mut shape,
                &mut n,
                0,
                subs.as_mut_ptr()
            ),
            S_OK
        );
        assert_eq!(
            (tiles, packed.standard, packed.packed, packed.tiles),
            (2, 1, 8, 1)
        );
        assert_eq!((shape, n, subs[0].start), ([256, 256, 1], 1, 1));
        // A count-only query must not write through a null output pointer.
        for (first, expected) in [(0, 1), (1, 0), (u32::MAX, 0)] {
            for room in [0, 4] {
                let mut count = room;
                assert_eq!(
                    tiling(c, std::ptr::null_mut(), std::ptr::null_mut(),
                        std::ptr::null_mut(), &mut count, first, std::ptr::null_mut()),
                    S_OK
                );
                assert_eq!(count, expected);
            }
        }
        assert_eq!(release(c), 0);

        // 4 KiB modes have no 64 KiB tiling.
        let null = std::ptr::null_mut::<u8>();
        let c = create(&desc(256, 256, 0, 98, 0x105));
        assert_eq!(
            tiling(
                c,
                &mut tiles,
                null.cast(),
                null.cast(),
                null.cast(),
                0,
                null.cast()
            ),
            E_FAIL
        );
        assert_eq!(release(c), 0);
    }

    #[test]
    fn bad_descriptions_fail() {
        let mut c = std::ptr::null_mut();
        let bad = desc(256, 256, 1, 0, 0x10a);
        assert_eq!(XGCreateTextureComputer(&bad, &mut c), E_INVALIDARG);
        let bad = desc(256, 256, 1, 28, 0x103);
        assert_eq!(XGCreateTextureComputer(&bad, &mut c), E_INVALIDARG);
        assert!(module().exports.len() == 2);
    }
}
