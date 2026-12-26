//! Buffer views on the card: `buffer_srv`, `buffer_uav`, constant buffer twins and the twinned
//! views (`make_twinned`), plus the buffer slots a heap pass notes (`note_buffer`).
//! Runs on the list threads (`victory-list-*`) and the aside thread (warm pass).
//! Must not copy the title's bytes: a buffer view names the host copy that is already kept.
//! Neighbours: `desc.rs`, `view_words.rs`, `crate::draw::heap_buffers` (the sweep that calls it).

use super::*;

/// `VICTORY_TYPED_VIEW_SLACK` (on by default, `=0` off; live with `VICTORY_AB`): bytes a typed buffer view
/// reaches past the last element the title gave it, within its host copy. The console does not stop a typed
/// access at the view's last element, the host does (a read past it gives zero, a write is dropped). The
/// fog's ray-tile pass appends 80 x 46 blocks to a two-class list of 80 x 45 entries a class (one R32 view of
/// 7200 elements) and the passes that read the list back go by group: when every block is one class (open
/// sky) 80 entries land past the view, were dropped, and the blocks they stood for kept the fog and clouds of
/// two frames before, as squares in the sky while the camera turns. The same fix is `e9ff69c1` of the
/// sibling tree (GPL-3.0-or-later). Raw and structured views are left as they were.
const VIEW_SLACK: u64 = 4096;

/// `count` elements of `element` bytes from element `first` of a host buffer of `width` bytes, and
/// [`VIEW_SLACK`] bytes more, never past the buffer's end and never fewer than the title's own count (a view
/// that is past the end already is refused by [`buffer_view_ok`] as before, and an empty one stays empty).
pub(super) fn with_slack(first: u64, count: u32, element: u64, width: u64) -> u32 {
    if element == 0 || count == 0 || !crate::toggled!("VICTORY_TYPED_VIEW_SLACK") {
        return count;
    }
    let wanted = count.saturating_add(u32::try_from(VIEW_SLACK / element).unwrap_or(0));
    let room = (width / element).saturating_sub(first);
    u32::try_from(room).map_or(wanted, |room| wanted.min(room)).max(count)
}

fn buffer_srv(
    address: u64,
    len: u64,
    mut desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    private: bool,
) -> Option<Kept> {
    let mut shadow = crate::shadow::find(address, len)?;
    let mut offset = shadow.offset(address);
    let unit = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let own = unsafe { &mut desc.Anonymous.Buffer };
    let start = address.checked_add(own.FirstElement.checked_mul(unit)?)?;
    start.checked_add(u64::from(own.NumElements).checked_mul(unit)?)?;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let home = if srv_fast() {
        view_own(&shadow, start, u64::from(own.NumElements) * unit, kind)
    } else {
        Some(view_home(shadow.clone(), start, u64::from(own.NumElements) * unit, kind))
    };
    if let Some(home) = home
        && !std::sync::Arc::ptr_eq(&home, &shadow)
    {
        // Its own bytes: it begins where they do, after the copy's pad.
        offset = home.offset(start);
        shadow = home;
        own.FirstElement = 0;
    }
    // A structured view as a raw view of the same bytes (see `raw_window`).
    // SAFETY: a buffer view's union member.
    let structured = unsafe { desc.Anonymous.Buffer };
    let window = (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, structured.FirstElement, structured.NumElements, structured.StructureByteStride))
        .flatten();
    if let Some((first, count)) = window {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
        desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: first,
            NumElements: count,
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
    }
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    if window.is_none() {
        if element == 0 || offset % element != 0 {
            if offset.is_multiple_of(4) {
                once!(
                    offset,
                    element,
                    id = "E-DESC-SRV-OFF-ELEMENT",
                    "buffer view not on an element of its host copy"
                );
            } else {
                off_dwords(offset, element);
            }
            return None;
        }
        buffer.FirstElement = buffer.FirstElement.checked_add(offset / element)?;
        if buffer.StructureByteStride == 0 && buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 == 0 {
            buffer.NumElements = with_slack(buffer.FirstElement, buffer.NumElements, element, shadow.width());
        }
    }
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let width = shadow.width();
    if count == 0 {
        // An empty view already takes the caller's null descriptor path.
        static EMPTY: std::sync::Once = std::sync::Once::new();
        EMPTY.call_once(|| tracing::debug!(format = desc.Format.0, first, raw, width, "empty buffer view left null"));
        return None;
    }
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width) || !buffer_format_ok(desc.Format, stride, raw, false) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            id = "E-GPU-DESCRIPTOR-HOST-BUFFER-VIEW-HOST-WOULD",
            "buffer view the host would refuse left null"
        );
        return None;
    }
    // The console has no component mapping; one the host does not know is the default's.
    if desc.Shader4ComponentMapping != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING {
        desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    }
    let host = host()?;
    // SAFETY: a live buffer and a slot of our heap.
    unsafe {
        host.device
            .CreateShaderResourceView(&shadow.buffer, Some(&desc), at)
    };
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if twin_is_view(private, desc.Format, (first, count, stride, raw), window) {
            // The twin of a view that is raw already is that view again (same
            // bytes, same range): its descriptor is copied from the slot just
            // made, not made by a second driver call.
            // SAFETY: two slots of our heaps, the source one the card does not see.
            unsafe { host.device.CopyDescriptorsSimple(1, twin, at, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            TWINS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            };
            // SAFETY: a live buffer and a slot of our heap.
            unsafe {
                host.device
                    .CreateShaderResourceView(&shadow.buffer, Some(&desc), twin);
            }
            if by > 0 && !(staged(false, 1).is_some_and(|s| s.ptr == twin.ptr) && move_raw(twin, shadow.gpu_base() + first * 4, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    Some(Some(shadow.buffer.clone()))
}

/// An unordered access view of title buffer memory at `address` (`len`
/// bytes) on its host copy, as [`buffer_srv`]; false if the copy cannot be
/// written by shaders (upload memory).
/// shortcut: what shaders write stays in the host copy; title memory (and
/// so the CPU, and copies run on the CPU) does not see it.
fn buffer_uav(
    address: u64,
    len: u64,
    mut desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    private: bool,
) -> Option<Kept> {
    let mut shadow = crate::shadow::find(address, len)?;
    let unit = {
        // SAFETY: a buffer view's union member.
        let b = unsafe { desc.Anonymous.Buffer };
        if b.StructureByteStride > 0 {
            u64::from(b.StructureByteStride)
        } else if b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
            4
        } else {
            crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
        }
    };
    // SAFETY: a buffer view's union member.
    let own = unsafe { &mut desc.Anonymous.Buffer };
    let start = address.checked_add(own.FirstElement.checked_mul(unit)?)?;
    start.checked_add(u64::from(own.NumElements).checked_mul(unit)?)?;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let home = if srv_fast() {
        view_own(&shadow, start, u64::from(own.NumElements) * unit, kind)
    } else {
        Some(view_home(shadow.clone(), start, u64::from(own.NumElements) * unit, kind))
    };
    let mut address = address;
    if let Some(home) = home
        && !std::sync::Arc::ptr_eq(&home, &shadow)
    {
        // Its own bytes: it begins where they do.
        (shadow, address) = (home, start);
        own.FirstElement = 0;
    }
    if !shadow.allows_uav() {
        once!(id = "E-GPU-DESCRIPTOR-HOST-UNORDERED-ACCESS-BUFFER-WHOSE", "unordered access to a buffer whose host copy shaders cannot write");
        return None;
    }
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let offset = shadow.offset(address);
    // A structured view as a raw view of the same bytes (see `raw_window`).
    let window = (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride))
        .flatten();
    if let Some((first, count)) = window {
        buffer.FirstElement = first;
        buffer.NumElements = count;
        buffer.StructureByteStride = 0;
        buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    } else {
        if element == 0 || offset % element != 0 {
            if offset.is_multiple_of(4) {
                once!(offset, element, id = "E-DESC-UAV-OFF-ELEMENT", "unordered buffer view not on an element of its host copy");
            } else {
                off_dwords(offset, element);
            }
            return None;
        }
        buffer.FirstElement = buffer.FirstElement.checked_add(offset / element)?;
        if buffer.StructureByteStride == 0 && buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 == 0 {
            buffer.NumElements = with_slack(buffer.FirstElement, buffer.NumElements, element, shadow.width());
        }
    }
    buffer.CounterOffsetInBytes = 0;
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    if window.is_some() {
        // (Left out at first: every structured unordered access view was then
        // refused by `buffer_view_ok` and left null, runs 15 and 16.)
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
    }
    let width = shadow.width();
    if count == 0 {
        // The same null UAV as before: reads give zeros and writes are dropped.
        static EMPTY: std::sync::Once = std::sync::Once::new();
        EMPTY.call_once(|| tracing::debug!(format = desc.Format.0, first, raw, width, "empty unordered buffer view left null"));
        return None;
    }
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width) || !buffer_format_ok(desc.Format, stride, raw, true) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            id = "E-GPU-DESCRIPTOR-HOST-UNORDERED-BUFFER-VIEW-HOST",
            "unordered buffer view the host would refuse left null"
        );
        return None;
    }
    let host = host()?;
    // SAFETY: a live buffer and a slot of our heap.
    unsafe {
        host.device
            .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), at)
    };
    if raw && desc.Format == DXGI_FORMAT_R32_TYPELESS {
        crate::draw::decal_capture::built_raw(&shadow, start, first, count);
    }
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if twin_is_view(private, desc.Format, (first, count, stride, raw), window) {
            // As for [`buffer_srv`]: the raw twin of a raw view is its descriptor again.
            // SAFETY: two slots of our heaps, the source one the card does not see.
            unsafe { host.device.CopyDescriptorsSimple(1, twin, at, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            TWINS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_UAV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            };
            // SAFETY: a live buffer and a slot of our heap.
            unsafe {
                host.device
                    .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), twin);
            }
            if by > 0 && !(staged(false, 1).is_some_and(|s| s.ptr == twin.ptr) && move_raw(twin, shadow.gpu_base() + first * 4, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    Some(Some(shadow.buffer.clone()))
}

/// Whether the host can make a shader (or unordered access) view of
/// `texture` in `format` (none: the texture's own). The console allows any
/// view; the host refuses (and removes the device for) views without the
/// resource's permission, of typed depth, and in another format than a
/// typed resource's. A view of a typed texture in another format of its
/// family takes the texture's format.
/// shortcut: such a view (sRGB of UNORM, say) reads without its
/// conversion; cast with castable formats if colors come out wrong.
pub(super) fn fits(texture: &ID3D12Resource, format: Option<&mut DXGI_FORMAT>, unordered: bool) -> bool {
    fits_desc(texture, format, unordered).is_some()
}

fn fits_desc(texture: &ID3D12Resource, mut format: Option<&mut DXGI_FORMAT>, unordered: bool) -> Option<D3D12_RESOURCE_DESC> {
    use crate::resource::{DEPTH_FORMATS, family};
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    let allowed = if unordered {
        d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
    } else {
        d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
    };
    let own = d.Format.0 as u32;
    if !allowed || DEPTH_FORMATS.iter().any(|&(typed, _)| typed == own) {
        if unordered {
            crate::resource::DEPTH_UNORDERED[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        once!(
            unordered,
            format = own,
            flags = d.Flags.0,
            id = "E-GPU-DESCRIPTOR-HOST-VIEW-HOST-DOES-ALLOW",
            "view the host does not allow"
        );
        return None;
    }
    // Every family has more than one format, its typeless one first.
    let typeless = family(own) == own && family(own + 1) == own;
    if let Some(format) = format.as_deref_mut()
        && unordered
        && let Some(&(_, linear)) = crate::resource::SRGB
            .iter()
            .find(|&&(s, _)| s == format.0 as u32)
    {
        format.0 = linear as i32;
    }
    let view = format.as_ref().map_or(0, |f| f.0 as u32);
    if view == 0 {
        return (!typeless).then_some(d);
    }
    // A view of a target whose format the host refuses, in the title's
    // format: in the stand-in the host copy has.
    if view != own && crate::resource::target_format(view) == own {
        if let Some(format) = format {
            *format = d.Format;
        }
        return Some(d);
    }
    // (A texture made castable to the view's format: `crate::resource::cast_texture`.)
    if family(view) != family(own) && !unordered && view == 67 && own == 42 && crate::resource::is_cast(texture) {
        return Some(d);
    }
    if family(view) != family(own) {
        once!(view, own, id = "E-GPU-DESCRIPTOR-HOST-VIEW-FORMAT-ANOTHER-FAMILY", "view format of another family");
        return None;
    }
    if let Some(format) = format
        && !typeless
    {
        crate::resource::note_cast(
            if unordered { "unordered access" } else { "shader resource" },
            own,
            view,
        );
        *format = d.Format;
    }
    Some(d)
}

/// The title's unordered access view of a depth texture, as a view of the
/// texture's colour twin `twin` ([`crate::resource::Twin`]): the same mip
/// and slices, in the colour format of the twin's family for a depth or
/// typeless format (R16_UNORM for 16-bit depth, R32_FLOAT for 32-bit; the
/// bits are the same). Without a description: mip 0 of every slice.
/// The twin of a stencil plane (R8) stands for the views of that plane
/// only, which become R8_UINT views of its one plane; `None` for a view of
/// the depth plane, which the twin does not stand for. The depth plane has
/// a twin of its own, viewed as a depth texture's without stencil: a view
/// in the format of the depth plane of a depth-stencil format (21, 46)
/// takes the twin's colour format too.
fn twin_uav(
    twin: &ID3D12Resource,
    desc: Option<&D3D12_UNORDERED_ACCESS_VIEW_DESC>,
) -> Option<D3D12_UNORDERED_ACCESS_VIEW_DESC> {
    // SAFETY: a live resource.
    let d = unsafe { twin.GetDesc() };
    let mut desc = desc.cloned().unwrap_or_else(|| {
        let mut all = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        if d.DepthOrArraySize > 1 {
            all.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            all.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: u32::from(d.DepthOrArraySize),
                ..Default::default()
            };
        }
        all
    });
    // A stencil plane's twin (R8 typeless, 60): the title's view is of the
    // stencil plane if it names plane 1 or a stencil view format (22, 47).
    if d.Format.0 == 60 {
        let mut plane = 0;
        match desc.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE2D => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2D };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2D = view;
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2DArray };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2DArray = view;
            }
            _ => {}
        }
        if plane != 1 && !matches!(desc.Format.0, 22 | 47) {
            return None;
        }
        desc.Format.0 = 62;
        return Some(desc);
    }
    // None, typeless and depth formats (R16: 0, 53, 55; R32: 0, 39, 40),
    // and those of a depth-stencil format's depth plane (19 to 21, 44 to
    // 46), for the twin of such a plane.
    desc.Format.0 = match (desc.Format.0, d.Format.0) {
        (0 | 53 | 55 | 19..=21 | 44..=46, 53) => 56,
        (0 | 39 | 40 | 19..=21 | 44..=46, 39) => 41,
        (other, _) => other,
    };
    Some(desc)
}

/// The bytes of the host's constant buffer view for a title's of `size`:
/// whole 256s, and at most the 64 KiB a shader can index. The host removes
/// the device for a larger view, and the title's heap holds such sizes in
/// slots it does not use.
pub(super) fn constant_bytes(size: u32) -> u32 {
    const LARGEST: u32 = 64 << 10;
    size.min(LARGEST).next_multiple_of(256)
}

/// Renderer port 5 ([`crate::port_cbv`]): the constant buffer of `size` bytes
/// at `gpu` of `buffer` as a constant buffer view at `at` where it can be (on
/// 256 bytes; else a null one) and a raw view of its bytes at `twin`, which
/// translated shaders read. `false` (nothing made): not on 16 bytes.
fn constant_twinned(
    buffer: &ID3D12Resource,
    base: u64,
    width: u64,
    gpu: u64,
    size: u32,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> bool {
    let Some(host) = host() else { return false };
    let Some(offset) = gpu.checked_sub(base).filter(|&o| o < width && crate::port_cbv::raw_ok(o)) else {
        return false;
    };
    let room = width - offset;
    let cbv = if gpu.is_multiple_of(256) && room >= 256 {
        D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: gpu,
            SizeInBytes: constant_bytes(size).min((room & !255) as u32),
        }
    } else {
        D3D12_CONSTANT_BUFFER_VIEW_DESC::default()
    };
    let bytes = u64::from(constant_bytes(size)).min(room) & !3;
    // SAFETY: slots of our heaps; the ranges lie in the live buffer.
    unsafe {
        host.device.CreateConstantBufferView(Some(&cbv), at);
        if let Some(twin) = twin {
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: offset / 4,
                        NumElements: (bytes / 4) as u32,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            if bytes == 0 {
                null_buffer_view(twin);
            } else {
                host.device.CreateShaderResourceView(buffer, Some(&raw), twin);
            }
            crate::port_cbv::twinned();
        }
    }
    true
}

/// Below this a title address cannot be memory (the first 64 KiB of a
/// Windows process are never mapped).
const LOWEST_MAPPED: u64 = 0x1_0000;

/// Makes the host descriptor for `view` at `at`: the host resource it
/// views, or `None` if it cannot.
pub(super) fn make(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<Kept> {
    make_twinned(view, at, None, false, false)
}

pub(super) fn view_heap_matches(view: &View, sampler_heap: bool) -> bool {
    sampler_heap == matches!(view, View::Sampler(_) | View::ConsoleSampler(_))
}

/// [`make`]; `twin`: where the raw twin of a buffer view goes
/// ([`raw_twins`]; a constant buffer's is the same view again, other views
/// have none).
pub(super) fn make_twinned(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    private: bool,
    sampler_heap: bool,
) -> Option<Kept> {
    // A sampler record left in reused title memory must never reach
    // CreateSampler on a CBV/SRV/UAV heap, including ListViews' staging heap.
    // The caller either installs a null view or refuses the staged entry.
    if !view_heap_matches(view, sampler_heap) {
        return None;
    }
    let host = host()?;
    let device = &host.device;
    if crate::texevents::takes(view) {
        return mip_view(view, at);
    }
    match view {
        &View::Constant(address, size) => {
            // The lowest page of a process is never mapped, so a constant buffer
            // view there (the title leaves small sentinel values in unused
            // slots; cause not proven) has no bytes to read: it is a null view,
            // not a copy of memory that is not there.
            if address < LOWEST_MAPPED {
                return None;
            }
            let shadow = crate::shadow::find(address, u64::from(size))?;
            let gpu = shadow.gpu(address);
            if crate::port_cbv::on() {
                // Renderer port 5: shaders read constant buffers as raw bytes
                // through the twin; a constant buffer view there would be read
                // raw, with no end on AMD.
                return constant_twinned(&shadow.buffer, shadow.gpu_base(), shadow.width(), gpu, size, at, twin)
                    .then(|| Some(shadow.buffer.clone()));
            }
            // A constant buffer view must sit on 256 bytes of the host's buffer, and the
            // title's constant buffers lie on 16 (the console's rule), so the host copy
            // that has one at its address rarely puts it on 256 (the warning came once in
            // every run of 28/11). The view then gets a copy of its own bytes, which begins
            // on the start of its own buffer ([`crate::shadow::exact`], as a buffer view off
            // its elements does, `view_home`); `VICTORY_VIEW_BYTES=0` leaves it null as
            // before. Bytes in a copy: title memory -> this copy (refreshed with the lists
            // that show its slot) -> the card's read of it; no hop added to a view that
            // worked, since the view that took this branch was null.
            // A piece's address is not memory (`crate::pieces`): the own copy is of its system copy's bytes, where no
            // program was declared to write the piece.
            let bytes_at = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants)
                .unwrap_or(address);
            let (shadow, gpu) = if gpu % 256 != 0 && view_bytes() {
                match crate::shadow::exact(bytes_at, u64::from(size)) {
                    Some(own) => {
                        let gpu = own.gpu(bytes_at);
                        (own, gpu)
                    }
                    None => (shadow, gpu),
                }
            } else {
                (shadow, gpu)
            };
            if gpu % 256 != 0 {
                // What remains after the own copy: an address off the console's
                // 16 bytes for constant buffers (the two seen ended in 6 and
                // 0x1c5), which no buffer of the title lies on; like the
                // sentinels below the lowest page it is a null view, and
                // [`crate::shadow::exact`] takes dword-aligned starts only.
                // Only an address that could be a real buffer is warned of.
                // (Nor when the host device is gone: the copy that would have been made failed
                // with it, as the lines of the removal say.)
                if address % 16 != 0 || device_removed().is_some() {
                    return None;
                }
                once!(
                    address = format_args!("{address:#x}"),
                    id = "E-DESC-CBV-UNALIGNED",
                    "constant buffer not 256-byte aligned on the host"
                );
                return None;
            }
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: gpu,
                SizeInBytes: constant_bytes(size),
            };
            // SAFETY: slots of our heap; the range lies in the host copy.
            unsafe {
                device.CreateConstantBufferView(Some(&desc), at);
                if let Some(twin) = twin {
                    device.CreateConstantBufferView(Some(&desc), twin);
                }
            }
            Some(Some(shadow.buffer.clone()))
        }
        View::Shader(resource, desc) => {
            let resource = *resource as crate::object::This;
            if let Some(copy) = crate::resource::host_copy(resource) {
                let texture = &copy.texture;
                // The title's views of textures with a stencil plane, as it
                // describes them (format, dimension, component mapping, a
                // pad, then first level, levels, plane): each distinct one
                // once. They say how its shaders read the stencil plane
                // (the lighting takes each pixel's material class and its
                // "inside a room" bit from it).
                #[cfg(feature = "diagnostics")]
                {
                    // SAFETY: a live resource.
                    let own = unsafe { texture.GetDesc() }.Format.0;
                    if matches!(own, 19..=22 | 44..=47) {
                        static SEEN: Mutex<Vec<(i32, Option<[u32; 10]>)>> = Mutex::new(Vec::new());
                        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                        if seen.len() < 64 && !seen.contains(&(own, *desc)) {
                            seen.push((own, *desc));
                            tracing::info!(
                                ?resource,
                                texture_format = own,
                                view = ?desc,
                                "shader view of a depth-stencil texture"
                            );
                        }
                    }
                }
                let mut desc = desc.as_ref().map(srv_desc);
                let own = fits_desc(texture, desc.as_mut().map(|d| &mut d.Format), false)?;
                // Levels on demand (`crate::tiles`): a texture made level by
                // level is shown from the first level that is the title's
                // and has memory, if the title's view starts before it (a
                // level without memory reads zeros: a black texture). The
                // title's own view mostly starts there already.
                if let Some(first) = crate::resource::first_shown(resource)
                    && first > 0
                {
                    // The texture's own view (the title gave none): all of it.
                    let whole = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: own.Format,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: 5768,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV {
                                MostDetailedMip: 0,
                                MipLevels: u32::MAX,
                                PlaneSlice: 0,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    };
                    crate::tiles::show_from(desc.get_or_insert(whole), first, u32::from(own.MipLevels));
                }
                if copy.base > 0
                    && let Some(desc) = &mut desc
                {
                    from_base(desc, copy.base, u32::from(own.MipLevels));
                }
                // SAFETY: a live texture and a slot of our heap.
                unsafe {
                    device.CreateShaderResourceView(
                        texture,
                        desc.as_ref().map(std::ptr::from_ref),
                        at,
                    )
                };
                Some(Some(texture.clone()))
            } else if let (Some((data, len)), Some(desc)) =
                (crate::resource::buffer_bytes(resource), desc)
            {
                buffer_srv(data as u64, len, srv_desc(desc), at, twin, private)
            } else {
                None
            }
        }
        View::Unordered(resource, _counter, desc) => {
            let resource = *resource as crate::object::This;
            let Some(texture) = crate::resource::host_resource(resource) else {
                return match (crate::resource::buffer_bytes(resource), desc) {
                    (Some((data, len)), Some(desc)) => {
                        buffer_uav(data as u64, len, uav_desc(desc), at, twin, private)
                    }
                    _ => None,
                };
            };
            // The first such views of depth textures are logged as the
            // title describes them (format, dimension, then mip, slices and
            // plane): they say which planes shaders write, and as what.
            if crate::resource::depth_and_unordered(resource) {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 512 {
                    tracing::info!(
                        ?resource,
                        view = ?desc,
                        "unordered access view of a depth texture"
                    );
                }
            }
            let mut desc = desc.as_ref().map(uav_desc);
            // A depth texture's unordered access is its colour twin's: the
            // host gives a depth texture none.
            let twin = crate::resource::twin_resource(resource)
                .and_then(|twin| Some((twin, twin_uav(twin, desc.as_ref())?)))
                // A view of the depth plane of a texture with a stencil
                // plane: of that plane's own twin.
                .or_else(|| {
                    let twin = crate::resource::twin_plane_resource(resource)?;
                    Some((twin, twin_uav(twin, desc.as_ref())?))
                });
            let texture = match twin {
                Some((twin, view)) => {
                    desc = Some(view);
                    twin
                }
                None => texture,
            };
            if !fits(texture, desc.as_mut().map(|d| &mut d.Format), true) {
                return None;
            }
            // SAFETY: a live texture and a slot of our heap.
            unsafe {
                device.CreateUnorderedAccessView(
                    texture,
                    None::<&ID3D12Resource>,
                    desc.as_ref().map(std::ptr::from_ref),
                    at,
                )
            };
            Some(Some(texture.clone()))
        }
        View::Sampler(words) => {
            // SAFETY: 13 words in the host's layout.
            let desc = unsafe {
                std::ptr::from_ref(words)
                    .cast::<D3D12_SAMPLER_DESC>()
                    .read_unaligned()
            };
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::ConsoleSampler(words) => {
            let desc = crate::sampler::console(words, crate::sampler::aniso_point_mip(device));
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::Placed(unordered, resource, desc) => {
            if let Some(view) = placed_texture(view) {
                return make(&view, at);
            }
            const BUFFER: u32 = 1;
            if resource[0] != BUFFER {
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                if *unordered || at != 0 {
                    // shortcut: unordered access to a texture the title placed
                    // itself is not mirrored; give it a resource as shader
                    // views of such textures get when a dispatch writes one.
                    // Each texture is said once (the first 64), with how many times
                    // such a view was asked for so far: what shaders write through
                    // them is lost.
                    static SAID: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());
                    static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                    let times = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
                    if (said.len() < 64 && said.insert(at)) || times.is_power_of_two() {
                        tracing::warn!(
                            address = format_args!("{at:#x}"),
                            unordered = *unordered,
                            times,
                            id = "E-GPU-DESCRIPTOR-HOST-PLACED-TEXTURE-VIEW-MIRRORED",
                            "placed texture view not mirrored (null): resource {resource:?}, view {:?}",
                            &desc[..10]
                        );
                    }
                }
                return None;
            }
            // The resource description's width, after the alignment.
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            // An empty title buffer: nothing to view, and no host copy to
            // look for (#70: such views were in flight at device removals).
            if len == 0 {
                return None;
            }
            if *unordered {
                buffer_uav(address, len, uav_desc(words), at, twin, private)
            } else {
                buffer_srv(address, len, srv_desc(words), at, twin, private)
            }
        }
    }
}

/// The view `desc` of a texture, of a host copy of its levels from `base`
/// on (`crate::resource::held_only`), which has `own` levels (0: not
/// known). What it shows of larger ones, if any, is left out, and so are
/// levels past the copy's own: a view of an array was left as it was, its
/// levels counted from the title's first, and showed the wrong ones.
pub(super) fn from_base(desc: &mut D3D12_SHADER_RESOURCE_VIEW_DESC, base: u32, own: u32) {
    let rebase = |most: &mut u32, levels: &mut u32, clamp: &mut f32| {
        let lost = base.saturating_sub(*most);
        *most = most.saturating_sub(base);
        if own > 0 {
            *most = (*most).min(own - 1);
        }
        if *levels != u32::MAX {
            *levels = levels.saturating_sub(lost).max(1);
            if own > 0 {
                *levels = (*levels).min(own - *most).max(1);
            }
        }
        *clamp = (*clamp - base as f32).max(0.0);
    };
    match desc.ViewDimension {
        D3D12_SRV_DIMENSION_TEXTURE2D => {
            // SAFETY: the member its dimension says.
            let t = unsafe { &mut desc.Anonymous.Texture2D };
            rebase(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
            // SAFETY: the member its dimension says.
            let t = unsafe { &mut desc.Anonymous.Texture2DArray };
            rebase(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        _ => {}
    }
}

impl HostHeap {
    /// The title slots that hold buffer views.
    pub(crate) fn buffer_slots(&self) -> Vec<u32> {
        self.buffers.all(|_| true)
    }

    /// Of [`HostHeap::buffer_slots`], those of one of `parts` parts: every
    /// slot is in the same part each time.
    pub(crate) fn buffer_slots_of(&self, part: u32, parts: u32) -> Vec<u32> {
        if 64 % parts == 0 {
            self.buffers.part(part, parts)
        } else {
            self.buffers.all(|slot| slot % parts == part)
        }
    }

    /// Whether title slot `index` holds a buffer view ([`HostHeap::buffer_slots`]).
    pub(crate) fn is_buffer_slot(&self, index: u32) -> bool {
        index < self.count && self.buffers.has(index)
    }

    /// The title slots whose buffer view was written, or went, since the
    /// last call.
    pub(crate) fn buffer_changes(&self) -> Vec<u32> {
        self.changed.take()
    }

    /// Records what title slot `index` now holds for shaders that pick
    /// buffers from the heap: its element stride in the table, and whether
    /// it is a buffer view at all.
    /// `seen`: the slot was not written now, a draw or a pass made its
    /// host slot from what it held.
    /// Returns the title slots whose placed texture view the write made
    /// stale ([`Spans`]), each with the record its host slot is made from:
    /// out of the queue of textures already, their host slots are the
    /// caller's to make null when it has let go of its own slot's lock
    /// ([`HostHeap::unmake_stale`]).
    pub(super) fn note_buffer(&self, index: u32, view: Option<&View>, seen: bool) -> Vec<(u32, u64)> {
        self.note_buffer_inner(index, view, seen, true)
    }

    /// [`HostHeap::note_buffer`]; `record_change` false: the slot is not put
    /// in the changes a pass takes (the pass that made it does not queue it
    /// again for the next one: `VICTORY_HEAP_QUIET`, ported from
    /// maren-halv/VIctory-Fast 7da8eb5).
    pub(super) fn note_buffer_inner(&self, index: u32, view: Option<&View>, seen: bool, record_change: bool) -> Vec<(u32, u64)> {
        if self.sampler {
            return Vec::new();
        }
        // A mip handle's view describes no title memory (`crate::mips`):
        // no span, no texture pass; noted as a slot of no buffer.
        let view = view.filter(|v| !crate::texevents::takes(v));
        // Measured for the texture side of the same gap (textures a shader
        // picks by a computed index are neither made, if placed, nor
        // uploaded): slots written with a placed texture view, and with a
        // view of a texture object.
        let texture = match view {
            Some(View::Placed(false, resource, _)) if resource[0] != 1 => {
                PLACED_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                true
            }
            Some(View::Shader(r, _)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
                OBJECT_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // A texture the host renders to or writes: nothing for the
                // pass to bring up to date ([`queue_host_textures`]).
                queue_host_textures() || crate::resource::title_fills(*r as crate::object::This) || {
                    host_texture_left_out();
                    false
                }
            }
            _ => false,
        };
        self.queue_texture(index, texture, seen, crate::frame::current());
        // The memory a placed texture view describes. Not for a slot
        // tables read (thousands of writes a frame, each read by its
        // draw): no pass looks at it, and the same texture's view in a
        // slot shaders pick by index says what it says.
        let placed_view = match view {
            Some(View::Placed(false, resource, desc))
                if resource[0] != 1 && !self.tabled_lately(index, crate::frame::current()) =>
            {
                // (And the level the view starts at: word 4 of a texture
                // view's description, after format, dimension, mapping
                // and a pad.)
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let held = crate::resource::placed_bytes_from(resource, crate::resource::first_mip(desc));
                Some((resource, at, desc[4], held.map_or(u64::MAX, |held| at.saturating_add(held))))
            }
            _ => None,
        };
        let stale = if placed_view.is_none() && note_fast() && !self.spanned.has(index) {
            // No placed texture view, and none noted for this slot: nothing
            // to forget, and no need for the spans' lock.
            Vec::new()
        } else {
            use std::sync::atomic::Ordering::Relaxed;
            let mut placed = crate::slowmake::timed(crate::slowmake::PLACED_LOCK, || self.placed.lock().unwrap_or_else(|e| e.into_inner()));
            let span = placed_view.and_then(|(resource, start, first, held)| {
                Some((start, start.saturating_add(placed.bytes(resource)?), first, held))
            });
            match span {
                Some((start, end, first, held)) => {
                    SPANNED[0].fetch_min(start, Relaxed);
                    SPANNED[1].fetch_max(end, Relaxed);
                    placed.rule = stale_rule();
                    self.spanned.put(index);
                    let stale = placed.note(index, start, end, !seen);
                    placed.shows(index, first, held);
                    // (Under the lock of `placed`: a later write of one of
                    // them comes by here before it makes the slot.)
                    stale.into_iter().map(|slot| (slot, self.made.get(slot).unwrap_or(0))).collect()
                }
                None => {
                    placed.forget(index);
                    self.spanned.remove(index);
                    Vec::new()
                }
            }
        };
        if !stale.is_empty() {
            STALE[0].fetch_add(stale.len() as u64, std::sync::atomic::Ordering::Relaxed);
            // Only the ones the queue may hold.
            let queued: Vec<u32> = stale.iter().map(|&(slot, _)| slot).filter(|&slot| self.queued(slot) != Some(false)).collect();
            if queued.is_empty() {
                not_taken(super::super::queue_site::STALE);
            } else {
                let mut textures = self.queue(super::super::queue_site::STALE);
                for slot in queued {
                    textures.remove(slot);
                }
            }
        }
        let stride = view.and_then(|view| view_stride_and_kind(view).0);
        let word = view.map_or(victory_shader::emit::VIEW_NOT_CONSTANT, view_stride_word);
        self.write_stride(index, word, view.map_or(0, entered_address));
        let was = if stride.is_some() {
            self.buffers.put(index);
            true
        } else {
            self.buffers.remove(index)
        };
        if was && record_change {
            self.changed.put(index);
        }
        stale
    }

    /// Writes `word` ([`view_stride_word`]'s, or [`STRUCTURE_WORD`]) for view-heap slot `index` into
    /// the host's [`victory_shader::emit::SLOT_STRIDES`] table, and `address`
    /// ([`entered_address`]) into the view addresses after it.
    #[inline]
    pub(super) fn write_stride(&self, index: u32, word: u32, address: u64) {
        use victory_shader::emit::VIEW_ADDRESSES;
        if let Some((_, _, data)) = &self.strides
            && index < victory_shader::emit::SLOT_STRIDES_COUNT
        {
            if addresses_entered() || rt_marks_entered() {
                let at = (*data + VIEW_ADDRESSES as usize) as *mut u64;
                // SAFETY: inside the mapping (`SLOT_STRIDES_BYTES`), aligned to 8 bytes;
                // shaders read it while we write, as below.
                unsafe { at.add(index as usize).write_volatile(address) };
            }
            // SAFETY: inside the mapping; shaders read it while we write (a
            // single aligned dword: either value is one the slot had, and
            // dynamic slots are exclusively owned until submission finishes).
            unsafe { (*data as *mut u32).add(index as usize).write_volatile(word) };
        }
    }

    /// Identity of this host heap instance (see [`release`]).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}
