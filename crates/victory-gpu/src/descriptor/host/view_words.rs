//! Reading the ten words of a title view description: raw ranges and cuts, strides, element sizes,
//! view kinds, and the text of a slot (`describe_slots`, `shown_bytes`, `slot_story`).
//! Pure functions of the words and a view; called from any thread that reads a view.
//! Must not touch the card or take a heap lock.
//! Neighbours: `desc.rs` (builds the host descriptions from the same words), `buffers.rs`.

use super::*;

/// Whether `view` is of a texture the title may fill itself: a texture it
/// placed in memory, or a texture object.
pub(crate) fn is_texture_view(view: &View) -> bool {
    match view {
        // (A mip handle's view is made from its host texture as it is, with
        // no texture pass and no wait: `crate::texevents`.)
        View::Placed(false, resource, _) => resource[0] != 1 && !crate::texevents::takes(view),
        View::Shader(r, _) => crate::resource::buffer_bytes(*r as crate::object::This).is_none(),
        _ => false,
    }
}

/// FirstElement is a 64-bit dword index. Only NumElements can be shortened.
#[derive(Clone, Copy)]
pub(super) struct RawRange {
    pub(super) first: u64,
    pub(super) elements: u32,
}

/// Why a request lost part of its range, for the counters below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cut {
    /// The start is at a position with no complete dword left.
    Past,
    /// The buffer width or the 32-bit element count shortened the view.
    Length,
    /// The title named less than a dword: one element, as before this guard.
    Short,
    /// The start is not on the 16 bytes a raw view needs.
    Unaligned,
}

pub(super) fn raw_range(size: u64, offset: u64, len: u64) -> (Option<RawRange>, Option<Cut>) {
    let words = size / 4;
    if !offset.is_multiple_of(16) {
        return (None, Some(Cut::Unaligned));
    }
    let asked = offset / 4;
    if asked >= words {
        return (None, Some(Cut::Past));
    }
    let avail = words - asked;
    // A length under a dword made one element before this guard. The floor is
    // kept because nothing was gathered about why the title would ask for less
    // than a dword; the buffer's end still caps it.
    let want = (len / 4).max(1);
    let elements = want.min(avail).min(u64::from(u32::MAX));
    let cut = if elements < want {
        Some(Cut::Length)
    } else if len < 4 {
        Some(Cut::Short)
    } else {
        None
    };
    (
        Some(RawRange {
            first: asked,
            elements: elements as u32,
        }),
        cut,
    )
}

// Since launch, in Cut order: past the end, shortened, sub-dword, unaligned.
pub(super) static RAW_SRV_CUTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
pub(super) static RAW_UAV_CUTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn raw_view_counts() -> [[u64; 4]; 2] {
    [&RAW_SRV_CUTS, &RAW_UAV_CUTS].map(|cuts| cuts.each_ref().map(|n| n.load(Ordering::Relaxed)))
}

pub(super) fn raw_view_range(
    buffer: &ID3D12Resource,
    known: Option<u64>,
    offset: u64,
    len: u64,
    counts: &[AtomicU64; 4],
) -> Option<RawRange> {
    if !raw_view_clamp() {
        return Some(RawRange {
            first: offset / 4,
            elements: (len / 4).clamp(1, u64::from(u32::MAX)) as u32,
        });
    }
    // SAFETY: buffer is a live resource.
    let size = known.unwrap_or_else(|| unsafe { buffer.GetDesc() }.Width);
    let (range, cut) = raw_range(size, offset, len);
    if let Some(cut) = cut {
        counts[cut as usize].fetch_add(1, Ordering::Relaxed);
    }
    range
}

/// Buffer views left null because the host would refuse them
/// ([`buffer_view_ok`]), since the start.
pub(crate) static REFUSED_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the host device is gone, and why (the first time it is asked
/// after that): for passes that make many views, to name the one that did
/// it.
pub(crate) fn device_removed() -> Option<String> {
    let host = host()?;
    // SAFETY: a plain query.
    let reason = unsafe { host.device.GetDeviceRemovedReason() };
    reason.err().map(|e| e.to_string())
}

/// Writes of title view-heap slots with a placed texture view and with a
/// view of a texture object, since the start (diagnostic counts).
pub(crate) static PLACED_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static OBJECT_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bytes per element and typed integer format bits of a buffer view, decoded
/// in a single pass over the view descriptor; `(None, 0)` if not a buffer view.
pub(super) fn view_stride_and_kind(view: &View) -> (Option<u32>, u32) {
    use victory_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
    let Some((stride, raw, format)) = view_elements(view) else {
        return (None, 0);
    };
    let bytes = if stride > 0 {
        stride
    } else if raw {
        1
    } else {
        crate::resource::element(format).map_or(0, |(bytes, _)| bytes as u32)
    };
    let kind = if stride == 0 && !raw {
        match format {
            3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => VIEW_INTEGER,
            4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => VIEW_INTEGER | VIEW_SIGNED,
            _ => 0,
        }
    } else {
        0
    };
    (Some(bytes), kind)
}

/// The bytes of one element of a buffer view (the store marks' typed stores): the size of the
/// format of a typed view, the stride of a structured one, 1 for a raw one; 0 if `view` is no
/// buffer view or its format has no size.
pub(crate) fn view_element_bytes(view: &View) -> u32 {
    view_stride_and_kind(view).0.unwrap_or(0)
}

/// Whether the views' title addresses are entered beside their strides
/// (`victory_shader::emit::VIEW_ADDRESSES`): only with the title's structure
/// builder, whose structures the programs that read them walk. Without it the
/// table reads zeros and the slots' writes cost what they did.
pub(super) fn addresses_entered() -> bool {
    crate::pipeline::builder_asked()
}

/// Whether per-slot store-mark `(origin + 1, skew)` words are written into
/// the `VIEW_ADDRESSES` half of `SLOT_STRIDES` for host-RT replacement shaders.
/// Mutually exclusive with `addresses_entered()` (`VICTORY_BVH_BUILDER=1`).
pub(super) fn rt_marks_entered() -> bool {
    crate::bvh::on() && crate::marks::loaded() && !addresses_entered()
}

/// Packed `[origin + 1, skew]` word for a buffer UAV (0 when not marked).
fn rt_marks_word(view: &View) -> u64 {
    if !matches!(view, View::Unordered(_, _, _)) {
        return 0;
    }
    let Some((shadow, address, _)) = crate::descriptor::host::buffer_copy(view) else {
        return 0;
    };
    let Some(at) = address.checked_sub(shadow.span().0) else {
        return 0;
    };
    let [origin, skew] = crate::marks::words(&shadow, at as i64);
    if origin >= crate::marks::PIECES {
        return 0;
    }
    u64::from(origin + 1) | (u64::from(skew) << 32)
}

/// What [`HostHeap::write_stride`] enters into `VIEW_ADDRESSES` for `view`:
/// the title address under `VICTORY_BVH_BUILDER=1`, the packed store-mark word
/// under `VICTORY_RT_HOST=1` + `VICTORY_STORE_MARKS=1`, or 0 otherwise.
pub(super) fn entered_address(view: &View) -> u64 {
    if addresses_entered() {
        view_address(view).unwrap_or(0)
    } else if rt_marks_entered() {
        rt_marks_word(view)
    } else {
        0
    }
}

/// The [`victory_shader::emit::SLOT_STRIDES`] word of a slot that shows a host ray-tracing structure,
/// and of no other (larger than any element). A replacement that picks a structure from the view heap
/// by a slot it reads from memory (a light record's) traces only such a slot: any other descriptor
/// read as a structure is undefined, and the walk takes its bytes for an address. Written down in
/// `scripts/compile-replace-shaders.py`. After VODKA's `SHIFT_STRUCTURE` (GPL-3.0-or-later).
pub(super) const STRUCTURE_WORD: u32 = 1 << 29;

/// Packed [`victory_shader::emit::SLOT_STRIDES`] word for `view`: a buffer
/// view's stride and kind, 0 for a constant buffer view and for nothing else
/// ([`victory_shader::emit::VIEW_NOT_CONSTANT`]).
pub(super) fn view_stride_word(view: &View) -> u32 {
    let (stride, kind) = view_stride_and_kind(view);
    match stride.unwrap_or(0) | kind {
        0 if !matches!(view, View::Constant(..)) => victory_shader::emit::VIEW_NOT_CONSTANT,
        word => word,
    }
}

#[cfg(test)]
pub(super) fn view_stride(view: &View) -> Option<u32> {
    view_stride_and_kind(view).0
}

#[cfg(test)]
pub(super) fn view_kind(view: &View) -> u32 {
    view_stride_and_kind(view).1
}

/// A buffer view's structure stride, whether it is raw, and its format;
/// `None` if `view` is not a buffer view.
pub(super) fn view_elements(view: &View) -> Option<(u32, bool, u32)> {
    const BUFFER: u32 = 1;
    let (words, unordered): (&[u32; 10], bool) = match view {
        View::Shader(_, Some(d)) if d[1] == BUFFER => (d, false),
        View::Unordered(_, _, Some(d)) if d[1] == BUFFER => (d, true),
        View::Placed(unordered, resource, d) if resource[0] == BUFFER => {
            (d[..10].try_into().ok()?, *unordered)
        }
        _ => return None,
    };
    // SAFETY: buffer views' union members.
    Some(unsafe {
        if unordered {
            let d = uav_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        } else {
            let d = srv_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        }
    })
}

/// Whether a buffer view that begins `offset` bytes into its host copy begins
/// where no host view can: raw views begin on 16 bytes, others on a multiple
/// of their elements (`stride` of a structured one, which is made raw where it
/// can be, `element` of a typed one). The console's begin on any dword, and
/// the title puts parameter blocks at ring positions: a raw view of 128 bytes
/// at 8 (the colour table bakes'), structured ones of elements that are no
/// divisor of their place (the culling's 456-byte constants). Such a view gets
/// a copy of its own bytes ([`crate::shadow::exact`]). (A typed view of
/// 12-byte elements at a multiple of 16 that is none of 12 is one of them: it
/// was passed over, and stayed null.)
pub(super) fn off_elements(offset: u64, stride: u32, raw: bool, element: u64) -> bool {
    if raw {
        !offset.is_multiple_of(16)
    } else if stride > 0 {
        !offset.is_multiple_of(16) && !offset.is_multiple_of(u64::from(stride))
    } else {
        element > 0 && !offset.is_multiple_of(element)
    }
}

/// Whether `view` has a raw twin when its host slot is made ([`raw_twins`]):
/// a buffer view or a constant buffer's.
pub(super) fn twinned(view: &View) -> bool {
    matches!(view, View::Constant(..)) || view_elements(view).is_some()
}

/// Whether views off their copy's elements get a copy of their own bytes. On by
/// default; `VICTORY_VIEW_BYTES=0` leaves them null, as before.
pub(super) fn view_bytes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_BYTES").is_none_or(|v| v != "0"))
}

/// The copy the buffer view of `[start, start + len)` is made on: `shadow`, the one
/// its buffer has, or one of the view's own bytes ([`off_elements`]).
pub(super) fn view_home(
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    start: u64,
    len: u64,
    kind: (u32, bool, u32),
) -> std::sync::Arc<crate::shadow::Shadow> {
    view_own(&shadow, start, len, kind).unwrap_or(shadow)
}

/// [`view_home`] by reference: the copy of the view's own bytes if it needs
/// one, `None` if `shadow` is its home (no clone of `shadow` to compare).
pub(super) fn view_own(
    shadow: &std::sync::Arc<crate::shadow::Shadow>,
    start: u64,
    len: u64,
    (stride, raw, format): (u32, bool, u32),
) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
    let offset = shadow.offset_in(start).map(|_| shadow.offset(start))?;
    if !view_bytes() {
        return None;
    }
    let element = crate::resource::element(format).map_or(0, |(bytes, _)| bytes);
    if !off_elements(offset, stride, raw, element) {
        return None;
    }
    crate::slowmake::timed(crate::slowmake::OWN_BYTES, || crate::shadow::exact(start, len))
}

/// Whether a constant buffer slot of a table is made over the list's scratch
/// chunk without owning it, and without a clone of the chunk's buffer or a
/// call for its address ([`HostHeap::constant_made_held`]); `VICTORY_CBV_FAST=1`,
/// live, off by default.
pub(crate) fn cbv_fast() -> bool {
    crate::toggled_off!("VICTORY_CBV_FAST")
}

/// Whether [`buffer_srv`] takes the cheaper forms (no clone of the host copy
/// to compare it with its home); `VICTORY_SRV_FAST=1`, live, off by default.
/// The descriptors made are the same either way.
pub(super) fn srv_fast() -> bool {
    crate::toggled_off!("VICTORY_SRV_FAST")
}

/// For device-removed reports: what the slots of the title's view heap that
/// the words of user data may name hold now ([`crate::host::indirects`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe_slots(words: &[u32]) -> Vec<(usize, u32, String)> {
    super::super::with_view_heap(|host| {
        crate::host::indirects::slots(words, host.count, 6)
            .into_iter()
            .take(24)
            .map(|(word, slot)| (word, slot, host.describe_slot(slot).unwrap_or_default()))
            .collect()
    })
    .unwrap_or_default()
}

/// The title's bytes the buffer view at `slot` of the view heap names: address and length.
#[cfg(feature = "diagnostics")]
pub(crate) fn slot_range(slot: u32) -> Option<(u64, u64)> {
    super::super::with_view_heap(|host| host.slot_range(slot))?
}

/// For `crate::book`: the bytes of up to `n` descriptors of the view heap from
/// slot `at` on (from the first twin on, where `at` lies before it and past
/// the others), as the card's heap has them: the first slot, the bytes, and
/// the slot behind the last one worth reading.
#[cfg(feature = "diagnostics")]
pub(crate) fn shown_bytes(at: u32, n: u32) -> Option<(u32, Vec<u8>, u32)> {
    super::super::with_view_heap(|host| {
        let own = host.count + host.dynamic;
        let end = if host.raw == 0 { own } else { host.raw + own };
        let at = if at >= own && at < host.raw { host.raw } else { at };
        let stop = if at < own { own } else { end };
        let n = n.min(stop.saturating_sub(at));
        if n == 0 || host.step != 32 {
            return None;
        }
        let mut bytes = vec![0u8; n as usize * 32];
        crate::host::read_into(host.cpu(at).ptr as *const u8, &mut bytes).then_some((at, bytes, end))
    })?
}

/// For `crate::book`: what our books say of a slot of the view heap.
#[cfg(feature = "diagnostics")]
pub(crate) fn slot_story(slot: u32) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::core::Interface;
    super::super::with_view_heap(|host| {
        let (index, twin) = if host.raw != 0 && slot >= host.raw { (slot - host.raw, true) } else { (slot, false) };
        let mut text = if index < host.count {
            format!("title slot {index}, made from {}", host.describe_slot(index).unwrap_or_default())
        } else {
            let at = index - host.count;
            let (s, base) = host.stripe_of(at);
            let taken = host.next[s].lock().unwrap_or_else(|e| e.into_inner()).1.get((at - base) as usize);
            format!("dynamic slot {} (taken {taken:?})", index - host.count)
        };
        if twin {
            let made = host.twins.get(index as usize).map(|t| t.load(Relaxed));
            text.push_str(&format!(", its raw twin (made {made:?})"));
        }
        if let Some(at) = host.written.get(slot as usize) {
            text.push_str(&format!(", written last at {:.1} s", f64::from(at.load(Relaxed)) / 1e3));
        }
        let before = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).get(&index).copied();
        if let Some((was, at, (started, finished), by)) = before {
            let what = match view_at(was as u32, (was >> 32) as u32) {
                _ if was == 0 => "nothing (or the neutral texture)".into(),
                None => "a view that is gone".into(),
                Some(view) => format!("{view:?}").chars().take(160).collect::<String>(),
            };
            text.push_str(&format!(
                ", changed ({by}) at {:.3} s with submissions {started} begun and {finished} finished, showed before: {what}",
                at as f64 / 1e3
            ));
        }
        let kept = host.kept_in(index);
        match kept {
            None => text.push_str(", holds nothing"),
            Some(resource) => {
                // SAFETY: a resource the slot holds.
                let d = unsafe { resource.GetDesc() };
                let gpu = if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
                    // SAFETY: as above.
                    unsafe { resource.GetGPUVirtualAddress() }
                } else {
                    0
                };
                text.push_str(&format!(
                    ", holds {:#x}: dimension {} {}x{}x{} levels {} f{} at {gpu:#x}, {} references",
                    resource.as_raw() as usize,
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::references(&resource)
                ));
            }
        }
        text
    })
    .unwrap_or_default()
}
