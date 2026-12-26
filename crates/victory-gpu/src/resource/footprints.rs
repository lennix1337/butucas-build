//! Subresource footprints and allocation sizes the title asks the device for (`copyable_footprints`,
//! `allocation_info`, `allocation_info2`), the extended description (`ResourceDesc1`) and `place`.
//! Runs on the title's threads (the title's device methods).
//! Must not allocate; answers sizes only.
//! Neighbours: `layout.rs`, `create.rs`, `crate::texture`.

use super::*;

/// Mip levels, the full chain for 0.
pub(super) fn mip_count(desc: &ResourceDesc) -> u32 {
    let depth = if desc.dimension == TEXTURE_3D {
        u64::from(desc.depth_or_array_size)
    } else {
        1
    };
    match desc.mip_levels {
        0 => {
            64 - desc
                .width
                .max(u64::from(desc.height))
                .max(depth)
                .max(1)
                .leading_zeros()
        }
        n => u32::from(n),
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlacedFootprint {
    pub(crate) offset: u64,
    pub(super) format: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) depth: u32,
    pub(super) row_pitch: u32,
}

impl PlacedFootprint {
    /// The bytes it spans in a buffer: every row pitched but the last.
    pub(crate) fn bytes(&self) -> Option<u64> {
        let (element, block) = element(self.format)?;
        let lines = u64::from(self.height).div_ceil(block) * u64::from(self.depth);
        let last = u64::from(self.width).div_ceil(block) * element;
        Some(u64::from(self.row_pitch) * lines.saturating_sub(1) + last)
    }

    /// For a read back through a host buffer of ours: what a copy of `size`
    /// source blocks (width, height, depth) writes at `corner` (texels) of
    /// this footprint. Returns the footprint of our buffer (that region alone,
    /// at offset 0, rows pitched as the host wants them), the bytes that
    /// buffer needs, and the rows to land. `None`: an unknown format, an empty
    /// region, a corner inside a block, or a region outside the footprint.
    /// Every byte the rows name lies within [`Self::bytes`].
    pub(crate) fn host_rows(&self, corner: [u32; 3], size: [u32; 3]) -> Option<(PlacedFootprint, u64, ReadbackRows)> {
        let (element, block) = element(self.format)?;
        let [x, y, z] = corner.map(u64::from);
        let [w, h, d] = size.map(u64::from);
        let lines = u64::from(self.height).div_ceil(block);
        if w == 0 || h == 0 || d == 0 || !x.is_multiple_of(block) || !y.is_multiple_of(block)
            || x / block + w > u64::from(self.width).div_ceil(block)
            || y / block + h > lines
            || z + d > u64::from(self.depth)
        {
            return None;
        }
        let row = w * element;
        let pitch = row.next_multiple_of(256);
        let host = PlacedFootprint {
            offset: 0,
            width: u32::try_from(w * block).ok()?,
            height: u32::try_from(h * block).ok()?,
            depth: u32::try_from(d).ok()?,
            row_pitch: u32::try_from(pitch).ok()?,
            ..*self
        };
        let title_pitch = u64::from(self.row_pitch);
        let rows = ReadbackRows {
            row: row as usize,
            rows: h as usize,
            slices: d as usize,
            host_pitch: pitch as usize,
            first: ((z * lines + y / block) * title_pitch + x / block * element) as usize,
            title_pitch: title_pitch as usize,
            title_slice: (lines * title_pitch) as usize,
        };
        Some((host, pitch * h * d, rows))
    }
}

/// What a read back lands: the rows its copy wrote and no other byte of the
/// title's footprint, whose pitch and slice distance both stay the title's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadbackRows {
    /// Bytes of a row, rows of a slice, slices.
    pub(crate) row: usize,
    pub(crate) rows: usize,
    pub(crate) slices: usize,
    host_pitch: usize,
    /// From the footprint's start in title memory to the first byte written.
    first: usize,
    title_pitch: usize,
    title_slice: usize,
}

impl ReadbackRows {
    /// Row by row: where it lies in our buffer, and where it goes from the
    /// title footprint's start.
    pub(crate) fn offsets(self) -> impl Iterator<Item = (usize, usize)> {
        (0..self.slices).flat_map(move |slice| {
            (0..self.rows).map(move |line| {
                ((slice * self.rows + line) * self.host_pitch, self.first + slice * self.title_slice + line * self.title_pitch)
            })
        })
    }

    /// The title range landing at the footprint `at` writes into, the gaps
    /// between its rows included (an order held over them is only stricter).
    pub(crate) fn range(self, at: usize) -> (usize, usize) {
        let from = at + self.first;
        (from, from + self.slices.saturating_sub(1) * self.title_slice + self.rows.saturating_sub(1) * self.title_pitch + self.row)
    }
}
const _: () = assert!(size_of::<PlacedFootprint>() == 32);

pub(super) const NO_FOOTPRINT: PlacedFootprint = PlacedFootprint {
    offset: u64::MAX,
    format: 0,
    width: 0,
    height: 0,
    depth: 0,
    row_pitch: 0,
};

/// One subresource's upload footprint (offset 0), row count and unpadded row size.
pub(super) fn subresource(desc: &ResourceDesc, index: u32) -> Option<(PlacedFootprint, u32, u64)> {
    const PITCH: u64 = 256;
    if desc.dimension == BUFFER {
        let footprint = PlacedFootprint {
            offset: 0,
            format: 0,
            width: u32::try_from(desc.width).ok()?,
            height: 1,
            depth: 1,
            row_pitch: u32::try_from(desc.width.next_multiple_of(PITCH)).ok()?,
        };
        return (index == 0).then_some((footprint, 1, desc.width));
    }
    let mips = mip_count(desc);
    let slices = if desc.dimension == TEXTURE_3D {
        1
    } else {
        u32::from(desc.depth_or_array_size).max(1)
    };
    let mip = index % mips;
    let plane = index / mips / slices;
    let depth_stencil = matches!(desc.format, 19..=22 | 44..=47);
    // Each plane contains all the mip levels and array slices. Depth and
    // stencil copies use separate formats and 512-byte row alignment.
    let (format, pitch_alignment) = match (depth_stencil, plane) {
        (true, 0) => (39, 512), // DXGI_FORMAT_R32_TYPELESS
        (true, 1) => (60, 512), // DXGI_FORMAT_R8_TYPELESS
        (false, 0) => (desc.format, PITCH),
        _ => return None,
    };
    let (element, block) = element(format)?;
    let width = (desc.width >> mip).max(1).next_multiple_of(block);
    let height = (u64::from(desc.height) >> mip)
        .max(1)
        .next_multiple_of(block);
    let depth = if desc.dimension == TEXTURE_3D {
        (u32::from(desc.depth_or_array_size) >> mip).max(1)
    } else {
        1
    };
    let row_size = width / block * element;
    let footprint = PlacedFootprint {
        offset: 0,
        format,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        depth,
        row_pitch: u32::try_from(row_size.next_multiple_of(pitch_alignment)).ok()?,
    };
    Some((footprint, u32::try_from(height / block).ok()?, row_size))
}

/// Places subresources at 512-byte boundaries in an upload buffer.
/// Row pitch is aligned to 512 bytes for depth/stencil planes and 256 bytes
/// otherwise. Unknown sizes give the documented all-ones values.
pub(crate) extern "system" fn copyable_footprints(
    _: This,
    desc: *const ResourceDesc,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut PlacedFootprint,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    const PLACEMENT: u64 = 512;
    // SAFETY: the title passes a description (null is tolerated).
    let desc = unsafe { desc.as_ref() };
    let mut end = base;
    let mut known = desc.is_some();
    for i in 0..count {
        let one = desc.and_then(|d| subresource(d, first + i));
        let (layout, row_count, row_size) = match one {
            Some((mut footprint, row_count, row_size)) => {
                footprint.offset = end.next_multiple_of(PLACEMENT);
                let pitch = u64::from(footprint.row_pitch);
                let lines = u64::from(row_count) * u64::from(footprint.depth);
                end = footprint.offset + pitch * lines.saturating_sub(1) + row_size;
                (footprint, row_count, row_size)
            }
            None => {
                known = false;
                (NO_FOOTPRINT, u32::MAX, u64::MAX)
            }
        };
        let i = i as usize;
        // SAFETY: each output is null or holds `count` entries.
        unsafe {
            if !layouts.is_null() {
                layouts.add(i).write(layout);
            }
            if !rows.is_null() {
                rows.add(i).write(row_count);
            }
            if !row_sizes.is_null() {
                row_sizes.add(i).write(row_size);
            }
        }
    }
    if !known {
        tracing::warn!(?desc, id = "E-GPU-RESOURCE-FOOTPRINT-RESOURCE", "no footprint for this resource");
    }
    if !total.is_null() {
        // SAFETY: checked non-null.
        unsafe { total.write(if known { end - base } else { u64::MAX }) };
    }
}

/// Device method: the footprint of resources placed one after another.
/// Returns a 16-byte value, through a hidden first argument. Invalid input
/// gives the documented size `u64::MAX`.
pub(crate) extern "system" fn allocation_info(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        // SAFETY: the title passes `count` descriptions.
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    // SAFETY: the caller passes room for the value.
    unsafe { out.write(place(descs.iter().copied(), |_, _| ())) };
    out
}

/// The newer description has the same fields as the plain one, but the
/// mip region starts in its tail padding, not after the padded struct.
#[repr(C)]
pub(crate) struct ResourceDesc1 {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: u32,
    sample_count: u32,
    sample_quality: u32,
    layout: u32,
    flags: u32,
    mip_region: [u32; 3],
}
const _: () = {
    assert!(size_of::<ResourceDesc1>() == 64);
    assert!(std::mem::offset_of!(ResourceDesc1, mip_region) == 52);
    assert!(std::mem::offset_of!(ResourceDesc1, alignment) == 8);
    assert!(std::mem::offset_of!(ResourceDesc1, flags) == 48);
    use std::mem::offset_of;
    assert!(offset_of!(ResourceDesc1, dimension) == offset_of!(ResourceDesc, dimension));
    assert!(offset_of!(ResourceDesc1, alignment) == offset_of!(ResourceDesc, alignment));
    assert!(offset_of!(ResourceDesc1, width) == offset_of!(ResourceDesc, width));
    assert!(offset_of!(ResourceDesc1, height) == offset_of!(ResourceDesc, height));
    assert!(offset_of!(ResourceDesc1, depth_or_array_size) == offset_of!(ResourceDesc, depth_or_array_size));
    assert!(offset_of!(ResourceDesc1, mip_levels) == offset_of!(ResourceDesc, mip_levels));
    assert!(offset_of!(ResourceDesc1, format) == offset_of!(ResourceDesc, format));
    assert!(offset_of!(ResourceDesc1, sample_count) == offset_of!(ResourceDesc, sample_count));
    assert!(offset_of!(ResourceDesc1, sample_quality) == offset_of!(ResourceDesc, sample_quality));
    assert!(offset_of!(ResourceDesc1, layout) == offset_of!(ResourceDesc, layout));
    assert!(offset_of!(ResourceDesc1, flags) == offset_of!(ResourceDesc, flags));
};
#[cfg(windows)]
const _: () = {
    use std::mem::{align_of, offset_of};
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC1;
    assert!(size_of::<ResourceDesc1>() == size_of::<D3D12_RESOURCE_DESC1>());
    assert!(align_of::<ResourceDesc1>() == align_of::<D3D12_RESOURCE_DESC1>());
    assert!(offset_of!(ResourceDesc1, mip_region) == offset_of!(D3D12_RESOURCE_DESC1, SamplerFeedbackMipRegion));
};

impl ResourceDesc1 {
    #[cfg(any(windows, test))]
    pub(super) fn from_desc(d: ResourceDesc) -> Self {
        Self {
            dimension: d.dimension,
            alignment: d.alignment,
            width: d.width,
            height: d.height,
            depth_or_array_size: d.depth_or_array_size,
            mip_levels: d.mip_levels,
            format: d.format,
            sample_count: d.sample_count,
            sample_quality: d.sample_quality,
            layout: d.layout,
            flags: d.flags,
            mip_region: [0; 3],
        }
    }

    /// The title's format numbers are console numbers: 189 and 190 are
    /// colour formats here, not the host's sampler-feedback formats.
    /// Only read the common fields, including when the tail is unused.
    pub(super) unsafe fn read_desc(at: *const Self) -> ResourceDesc {
        // SAFETY: the caller supplies a readable description; the common
        // fields have identical offsets and the overlapping tail is padding.
        unsafe { at.cast::<ResourceDesc>().read_unaligned() }
    }
}

/// The canonical words of a description, without reading Rust padding.
#[cfg(windows)]
pub(super) fn resource_words(d: &ResourceDesc) -> [u32; 14] {
    [
        d.dimension, 0, d.alignment as u32, (d.alignment >> 32) as u32,
        d.width as u32, (d.width >> 32) as u32, d.height,
        u32::from(d.depth_or_array_size) | (u32::from(d.mip_levels) << 16),
        d.format, d.sample_count, d.sample_quality, d.layout, d.flags, 0,
    ]
}

/// Where one resource goes in [`allocation_info2`]'s placement.
#[repr(C)]
pub(crate) struct AllocationInfo1 {
    pub(super) offset: u64,
    pub(super) alignment: u64,
    pub(super) size: u64,
}

/// Device method 0x360 (`ID3D12Device8`): [`allocation_info`] for newer
/// descriptions, also telling where each resource goes.
pub(crate) extern "system" fn allocation_info2(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc1,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    let count = if descs.is_null() { 0 } else { count as usize };
    let descriptions = (0..count).map(|i| {
        // SAFETY: the title passes count contiguous 64-byte descriptions.
        unsafe { ResourceDesc1::read_desc(descs.add(i)) }
    });
    let total = place(descriptions, |i, info| {
        if !each.is_null() {
            // SAFETY: the title passes room for `count` entries.
            unsafe { each.add(i).write(info) };
        }
    });
    // SAFETY: the caller passes room for the value.
    unsafe { out.write(total) };
    out
}

/// Resources placed one after another: the whole footprint, telling `each`
/// where every resource goes. Unknown sizes give the documented `u64::MAX`.
fn place(
    descs: impl Iterator<Item = ResourceDesc>,
    mut each: impl FnMut(usize, AllocationInfo1),
) -> AllocationInfo {
    let mut total = AllocationInfo {
        size: 0,
        alignment: KIB_64,
    };
    for (i, desc) in descs.enumerate() {
        let Some(one) = footprint(&desc) else {
            tracing::warn!(?desc, id = "E-GPU-RESOURCE-SIZE-RESOURCE", "no size for this resource");
            each(
                i,
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size: u64::MAX,
                },
            );
            return AllocationInfo {
                size: u64::MAX,
                alignment: 0,
            };
        };
        tracing::debug!(?desc, ?one, "allocation info");
        let offset = total.size.next_multiple_of(one.alignment);
        each(
            i,
            AllocationInfo1 {
                offset,
                alignment: one.alignment,
                size: one.size,
            },
        );
        total.size = offset + one.size;
        total.alignment = total.alignment.max(one.alignment);
    }
    total
}
