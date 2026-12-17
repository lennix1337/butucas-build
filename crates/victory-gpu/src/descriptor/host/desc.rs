//! Host view descriptions built from the title's words (`srv_desc`, `uav_desc`, `buffer_range`,
//! `view_address`, `buffer_copy`) and the switches that pick the list-hold and table paths.
//! Runs on the title's threads (view creation) and the list threads (`victory-list-*`).
//! Must not create resources; only descriptions and ranges are made here.
//! Neighbours: `view_words.rs`, `buffers.rs`, `make_views.rs`.

use super::*;

/// Bound dynamic raw views to their host buffer. Set VICTORY_RAW_VIEW_CLAMP=0
/// to use the requested range without querying the host width. From
/// fxceless/victory-fork pull request 1266 by lichenlang89 (dd5e8c9e), as
/// carried in CuteBooty/victory-8gb.
pub(super) fn raw_view_clamp() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAW_VIEW_CLAMP").is_none_or(|v| v != "0"))
}

/// Slots of this thread's own in heaps the card does not see, two of views
/// and two of samplers (`which` 0 or 1): descriptors are made there and
/// copied whole into the heaps it does see. Made in place they are seen half
/// written: an RX 7900 XTX saw a texture of no size in 4 % of its reads of
/// slots whose views a thread made over and over (the driver clears the
/// descriptor and fills it step by step), and none in 8,500 million with the
/// same descriptors copied, three times as fast
/// (`indirect::tests::descriptors_written_under_readers`). Title threads and
/// our passes rewrite slots while submissions run whose shaders pick them;
/// three device losses of 2026-11-25 (play-1125-0203, n02, n03) were reads of
/// memory no view names. `VICTORY_VIEW_COPY=0`: made in place, as before.
pub(super) fn staged(sampler: bool, which: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    /// Threads at a time that have slots; more make views in place.
    const THREADS: u32 = 4096;
    struct Stage {
        starts: [usize; 2],
        steps: [usize; 2],
        _heaps: [ID3D12DescriptorHeap; 2],
    }
    // SAFETY: descriptor heaps are free-threaded; each thread has slots of
    // its own.
    unsafe impl Send for Stage {}
    // SAFETY: as above.
    unsafe impl Sync for Stage {}
    static STAGE: std::sync::OnceLock<Option<Stage>> = std::sync::OnceLock::new();
    /// Places given back, and how many were ever given out.
    static PLACES: Mutex<(Vec<u32>, u32)> = Mutex::new((Vec::new(), 0));
    struct Place(Option<u32>);
    impl Drop for Place {
        fn drop(&mut self) {
            if let Some(place) = self.0 {
                PLACES.lock().unwrap_or_else(|e| e.into_inner()).0.push(place);
            }
        }
    }
    thread_local! {
        static PLACE: Place = {
            let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
            Place(places.0.pop().or_else(|| {
                (places.1 < THREADS).then(|| {
                    places.1 += 1;
                    places.1 - 1
                })
            }))
        };
    }
    let stage = STAGE
        .get_or_init(|| {
            if std::env::var_os("VICTORY_VIEW_COPY").is_some_and(|v| v == "0") {
                return None;
            }
            let host = host()?;
            let make = |kind: D3D12_DESCRIPTOR_HEAP_TYPE| -> Option<ID3D12DescriptorHeap> {
                // SAFETY: plain heap creation.
                unsafe {
                    host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: 2 * THREADS,
                        ..Default::default()
                    })
                }
                .inspect_err(|e| tracing::warn!(error = %e, id = "E-GPU-DESCRIPTOR-HOST-HEAP-MAKE-VIEWS-THEY", "no heap to make views in: they are made in place"))
                .ok()
            };
            let kinds = [D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER];
            let heaps = [make(kinds[0])?, make(kinds[1])?];
            // SAFETY: live heaps, plain queries.
            let (starts, steps) = unsafe {
                (
                    [0, 1].map(|i: usize| heaps[i].GetCPUDescriptorHandleForHeapStart().ptr),
                    kinds.map(|kind| host.device.GetDescriptorHandleIncrementSize(kind) as usize),
                )
            };
            Some(Stage { starts, steps, _heaps: heaps })
        })
        .as_ref()?;
    // (A thread that is ending has none any more.)
    let place = PLACE.try_with(|p| p.0).ok().flatten()?;
    let kind = usize::from(sampler);
    Some(D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: stage.starts[kind] + (2 * place + which) as usize * stage.steps[kind],
    })
}

/// Whether the dynamic slots a list recording writes own what they show
/// (off) or the recording holds it once (on); see
/// [`HostHeap::listed_write`]. Off by default; `VICTORY_LIST_HOLDS=1`, live
/// (a slot made either way stays valid when it flips: an owning slot is
/// emptied the next time a holds write meets it).
pub(super) fn list_holds() -> bool {
    crate::toggled_off!("VICTORY_LIST_HOLDS")
}

/// Whether a list's slot writes take the cheaper forms (one lookup of the
/// record, a load before the twin flag's swap). Off by default;
/// `VICTORY_LISTED_LEAN=1`, live; the results are the same either way.
pub(super) fn listed_lean() -> bool {
    crate::toggled_off!("VICTORY_LISTED_LEAN") || table_lean()
}

/// `VICTORY_TABLE_LEAN=1` (off by default; live with `VICTORY_AB`): the tables of a list are
/// made with less work, the results the same: the lean forms of [`listed_lean`], a resource
/// held once for the list by its pointer ([`Holds`]), and the descriptor copies of a table
/// gathered as runs (`CopyBatch`, as `VICTORY_DESCRIPTOR_FAST` does for them) in
/// `State::tables`.
pub(crate) fn table_lean() -> bool {
    crate::toggled_off!("VICTORY_TABLE_LEAN")
}

/// Whether the locks slots are made under ([`Made`]) are taken by a hash of
/// the slot's index, not by its index modulo their number. Off by default;
/// `VICTORY_MADE_SPREAD=1` (changes inside a run with `VICTORY_AB`: for an
/// instant two threads may hold different locks of one slot, so a run
/// that flips it is for measuring only).
///
/// The pass over the buffer views looks at every sixteenth slot of the heap
/// in a round, in pieces of 256 slots that its threads take one after the
/// other: all of a round's slots fall on 32 of the 512 locks, and pieces
/// 512 slots apart on the same lock at the same step. Threads that went
/// together made each other wait for a slot's lock (the slow makes of the
/// pass: 18 of their 30 ms a frame, held by the pass's own makes).
pub(super) fn spread_locks() -> bool {
    crate::toggled_off!("VICTORY_MADE_SPREAD")
}

/// Whether a write or a make of a slot that is no texture's, and has no entry
/// in the queue of textures or the spans of placed textures, leaves those
/// two locks alone ([`HostHeap::note_buffer`]). Off by default;
/// `VICTORY_NOTE_FAST=1` (changes inside a run with `VICTORY_AB`). The two
/// locks are the heap's, taken for every slot written or made by the title's
/// threads and the passes, each with its slot's lock held: the slow makes of
/// the pass over the buffer views waited behind them.
pub(super) fn note_fast() -> bool {
    crate::toggled_off!("VICTORY_NOTE_FAST")
}

/// The format word of a shader or unordered view description as the host
/// has it: a buffer's as [`crate::resource::pc_format`] (its bytes are read
/// as they lie), a texture's as [`crate::resource::texel_format`] (a
/// console-only format names its host copy's stand-in).
fn view_format_word(words: &[u32; 10]) -> u32 {
    const BUFFER: u32 = 1; // the same for shader and unordered views
    if words[1] == BUFFER {
        crate::resource::note_console_format(words[0], crate::resource::SEEN_BUFFER_VIEW);
        crate::resource::pc_format(words[0])
    } else {
        crate::resource::note_console_format(words[0], crate::resource::SEEN_TEXTURE_VIEW);
        crate::resource::texel_format(words[0])
    }
}

/// A buffer view whose bytes begin off a dword of the title's memory and whose
/// elements are dwords or wider: left null, and only noted at debug level. A
/// copy of its own bytes ([`crate::shadow::exact`]) is made for every view off
/// its elements on a dword, and refuses these on purpose (the title makes no
/// such view on purpose). In the logs of 28/11 (12 runs) every offset that
/// reached the warning was odd (1, 3, 7, 9, 11), none on a dword, so the
/// warning stays for the dword case, where a copy was due and failed.
pub(super) fn off_dwords(offset: u64, element: u64) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| tracing::debug!(offset, element, "buffer view off a dword of its host copy, left null"));
}

/// A view description from its words, with the format as the host has it.
pub(super) fn srv_desc(words: &[u32; 10]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut words = *words;
    words[0] = view_format_word(&words);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
            .read_unaligned()
    }
}

pub(super) fn uav_desc(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut words = *words;
    words[0] = view_format_word(&words);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
            .read_unaligned()
    }
}

/// A buffer view of title memory at `address` on its host copy: the first
/// element moves by the copy's offset.
/// Bytes per element of a buffer view.
pub(super) fn element_size(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> u64 {
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

/// The title memory a buffer shader or unordered access view reads: its
/// address and length.
pub(crate) fn buffer_range(view: &View) -> Option<(u64, u64)> {
    let (base, words): (u64, &[u32; 10]) = match view {
        View::Shader(r, Some(desc)) => (
            crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64,
            desc,
        ),
        View::Placed(false, resource, desc) if resource[0] == 1 => (
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            desc[..10].try_into().ok()?,
        ),
        View::Unordered(r, _, Some(desc)) => {
            let base = crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64;
            return unordered_range(base, desc);
        }
        View::Placed(true, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            return unordered_range(base, desc[..10].try_into().ok()?);
        }
        _ => return None,
    };
    let desc = srv_desc(words);
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The address a shader finds in a descriptor of title memory: where a
/// buffer view starts, or the ray-tracing structure of a structure's view
/// (no resource: the view's description holds the address, and the shader
/// walks the structure from there itself).
pub(crate) fn view_address(view: &View) -> Option<u64> {
    const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
    match view {
        View::Shader(_, Some(desc)) if desc[1] == STRUCTURE => {
            Some(u64::from(desc[4]) | u64::from(desc[5]) << 32)
        }
        _ => buffer_range(view).map(|range| range.0),
    }
}

/// The title memory the host slot of buffer view `view` is made on
/// (address, bytes): the whole buffer the view is of, which is what
/// [`make`] finds the host copy by. [`buffer_range`] is the part of it the
/// view reads.
pub(crate) fn buffer_extent(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Shader(r, Some(_)) | View::Unordered(r, _, Some(_)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            Some((data as u64, len))
        }
        View::Placed(_, resource, desc) if resource[0] == 1 => Some((
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            u64::from(resource[4]) | u64::from(resource[5]) << 32,
        )),
        _ => None,
    }
}

/// Whether a buffer view is brought up to date in the host copy its slot
/// shows ([`buffer_copy`]). On by default; `VICTORY_VIEW_EXTENT=0` looks the
/// copy up by the view's range alone, as before.
fn view_extent() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_EXTENT").is_none_or(|v| v != "0"))
}

/// The host copy buffer view `view` reads, and the title range (address,
/// bytes) it reads there; `None` for other views and empty ranges.
///
/// The copy is the one the view's slot shows: [`make`] finds it by the
/// whole buffer the view is of ([`buffer_extent`]). Looked up by the range
/// the view reads, as it was, the copy is another one wherever the two
/// lookups differ: for memory outside buffer objects, a view of a part of a
/// buffer that crosses a window line (the buffer's window is two cells, the
/// part's one), and for buffer objects, a part that also lies in a smaller
/// buffer object. The slot then showed a copy nothing brought up to date,
/// and what shaders wrote through it was looked for in the other copy.
pub(crate) fn buffer_copy(view: &View) -> Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> {
    let (address, len) = buffer_range(view)?;
    if len == 0 {
        return None;
    }
    if view_extent()
        && let Some((base, width)) = buffer_extent(view)
        // (The console is lax: a view may begin past its buffer's end.)
        && address >= base
        && address - base < width.max(1)
        && let Some(shadow) = crate::shadow::find(base, width)
    {
        return Some((view_home(shadow, address, len, view_elements(view)?), address, len));
    }
    let shadow = crate::shadow::find(address, len)?;
    Some((view_home(shadow, address, len, view_elements(view)?), address, len))
}

/// Check the normal raw/structured-to-raw construction against the resource
/// actually retained by that descriptor. Reject typed and counter views,
/// exact subview disagreement, nonaligned raw windows and aliases.
pub(super) fn decal_raw_input(view: &View, kept: &ID3D12Resource, input: crate::draw::decal_capture::Input) -> Option<crate::draw::decal_capture::Input> {
    use windows::core::Interface;
    match view {
        View::Unordered(_, 0, Some(d)) if d[1] == 1 => {},
        View::Placed(true, resource, d) if resource[0] == 1 && d[1] == 1 => {},
        _ => return None,
    }
    // Exact descriptor construction and normal refresh were compared at
    // their call sites; verify the materialized descriptor owns this buffer.
    if input.resource.as_raw() != kept.as_raw() {
        return None;
    }
    Some(input)
}

/// [`buffer_range`] of an unordered access view of memory at `base`.
fn unordered_range(base: u64, words: &[u32; 10]) -> Option<(u64, u64)> {
    let desc = uav_desc(words);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32)?.0
    };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The host resource a slot made by [`make`] views, if any.
pub(super) type Kept = Option<ID3D12Resource>;

/// A structured buffer view (`first`, `count` elements of `stride` bytes,
/// `offset` bytes into its host copy) as a raw view of the same bytes:
/// its first dword and its dwords. Translated shaders read untyped buffers
/// as raw bytes at `element * stride + offset` (the stride from the
/// used-resource entry, or from the table by heap slot for a buffer picked
/// by index), and a raw read through a structured view gives zeros on
/// NVIDIA (reported upstream with PR #193; structured reads through raw
/// views were right there). So the host's view is raw whenever it can be:
/// the bytes must start on 16 (the host's raw view alignment) and be whole
/// dwords. A view that cannot stays structured.
pub(super) fn raw_window(offset: u64, first: u64, count: u32, stride: u32) -> Option<(u64, u32)> {
    if stride == 0 {
        return None;
    }
    let start = first.checked_mul(u64::from(stride))?.checked_add(offset)?;
    let bytes = u64::from(count) * u64::from(stride);
    (start % 16 == 0 && bytes % 4 == 0)
        .then(|| u32::try_from(bytes / 4).ok().map(|dwords| (start / 4, dwords)))
        .flatten()
}

/// Whether the host accepts a buffer view with these fields of a buffer of
/// `width` bytes. It removes the device for one it does not (view creation
/// returns nothing), and the console is laxer: the title's heap holds
/// views past their memory's end, of no elements, of typeless formats
/// without the raw flag, with strides the host has no structured buffers
/// for. Since every buffer view of the heap is made for shaders that pick
/// them by index, one such view ended the run (2026-11-24, run 10).
pub(super) fn buffer_view_ok(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64) -> bool {
    use crate::resource::family;
    let f = format.0 as u32;
    let element = if raw {
        // raw: R32 typeless, counted in dwords, starting on 16 bytes
        if format != DXGI_FORMAT_R32_TYPELESS || stride != 0 || !first.is_multiple_of(4) {
            return false;
        }
        4
    } else if stride > 0 {
        // structured: no format, a stride the host takes
        if format != DXGI_FORMAT_UNKNOWN || stride > 2048 || !stride.is_multiple_of(4) {
            return false;
        }
        u64::from(stride)
    } else {
        // typed: a format with a size that is not typeless
        let typeless = family(f) == f && f.checked_add(1).is_some_and(|next| family(next) == f);
        match crate::resource::element(f) {
            Some((bytes, 1)) if f != 0 && !typeless && bytes > 0 => bytes,
            _ => return false,
        }
    };
    count > 0
        && first
            .checked_add(u64::from(count))
            .and_then(|end| end.checked_mul(element))
            .is_some_and(|end| end <= width)
}

/// A typed format needs buffer support in addition to a valid byte range.
/// Raw and structured views have their own format rules above.
pub(super) fn buffer_format_ok(format: DXGI_FORMAT, stride: u32, raw: bool, uav: bool) -> bool {
    if raw || stride != 0 {
        return true;
    }
    static SUPPORT: [std::sync::OnceLock<D3D12_FORMAT_SUPPORT1>; 256] = [const { std::sync::OnceLock::new() }; 256];
    let Some(slot) = SUPPORT.get(format.0 as usize) else { return false };
    let Some(host) = host() else { return false };
    let support = *slot.get_or_init(|| {
        let mut data = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
        // SAFETY: a plain feature query into an initialized local structure.
        if unsafe { host.device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut data).cast(), size_of_val(&data) as u32) }.is_ok() {
            data.Support1
        } else {
            D3D12_FORMAT_SUPPORT1_NONE
        }
    });
    // VKD3D-Proton's typed UAV bit describes storage images, not necessarily
    // storage texel buffers; on native Windows both bits must be supported.
    static WINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let wine = *WINE.get_or_init(|| {
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        // SAFETY: queries an already loaded module without calling the export.
        unsafe { GetModuleHandleW(windows::core::w!("ntdll.dll")).is_ok_and(|m| GetProcAddress(m, windows::core::s!("wine_get_version")).is_some()) }
    });
    typed_buffer_support(support, uav && !wine)
}

pub(super) fn typed_buffer_support(support: D3D12_FORMAT_SUPPORT1, typed_uav: bool) -> bool {
    let required = if typed_uav {
        D3D12_FORMAT_SUPPORT1_BUFFER | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW
    } else {
        D3D12_FORMAT_SUPPORT1_BUFFER
    };
    support.0 & required.0 == required.0
}

/// How the views of lists' tables were found since the last frame line: in
/// the recording already, carried from an earlier recording (`VICTORY_VIEWS_PERSIST`),
/// stale and made again, made new. Summed per thread and put in the shared
/// counts now and then.
static VIEW_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

thread_local! {
    static VIEW_TALLY: std::cell::Cell<[u32; 4]> = const { std::cell::Cell::new([0; 4]) };
}

pub(super) fn view_tally(kind: usize) {
    VIEW_TALLY.with(|t| {
        let mut n = t.get();
        n[kind] += 1;
        if n.iter().sum::<u32>() >= 1024 {
            for (i, c) in n.iter().enumerate() {
                VIEW_STATS[i].fetch_add(u64::from(*c), std::sync::atomic::Ordering::Relaxed);
            }
            n = [0; 4];
        }
        t.set(n);
    });
}

/// With the frame line: how the views of lists' tables were found, per frame
/// over `frames`. Each one a record names is looked for once for each slot of
/// a table that holds it; a made view is a driver call (two with its raw twin).
pub(crate) fn view_line(frames: f64) {
    let [same, carried, stale, made] = [0, 1, 2, 3].map(|i| VIEW_STATS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    if same + carried + stale + made == 0 {
        return;
    }
    tracing::info!(
        "views of lists' tables per frame (VICTORY_VIEWS_PERSIST={}): {:.0} found made for the recording, {:.0} carried over from an earlier one, {:.0} stale and made again, {:.0} made new",
        u8::from(views_persist()),
        same as f64 / frames,
        carried as f64 / frames,
        stale as f64 / frames,
        made as f64 / frames
    );
}

/// Raw twins ([`raw_twins`]) made since the last frame line, and those of them that
/// do not begin on 16 bytes, as a raw view must ([`move_raw`]), and those of
/// these that could not be moved there (null).
pub(crate) static TWINS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Whether the raw twin of a buffer view `(first, count, stride, raw)` made
/// in `format` is that view's own descriptor, so that it can be copied from
/// the slot the view was just made in instead of made again
/// (`VICTORY_TWIN_COPY=1`, off by default, live with `VICTORY_AB`): the view
/// is raw already (R32 typeless, no stride, the raw flag) and the twin's window
/// ([`twin_window`]) is its range exactly, with no bytes to move. The
/// descriptor a device makes for the same resource and the same view
/// description is the same, so the card reads the same bytes either way; what
/// it saves is a view-making call into the driver (a buffer view costs some
/// 62 ns hot against 3 ns for a copy, example `driver_call_bench`; the list
/// threads made 12,000 twins a frame, 4 % of their samples under `buffer_srv`).
/// `private`: the slot the view went to is in a heap the card does not see
/// (a shader-visible heap is not read by the CPU: write-combined memory).
pub(super) fn twin_is_view(private: bool, format: DXGI_FORMAT, (first, count, stride, raw): (u64, u32, u32, bool), window: Option<(u64, u32, u32)>) -> bool {
    private
        && crate::toggled_off!("VICTORY_TWIN_COPY")
        && raw
        && stride == 0
        && format == DXGI_FORMAT_R32_TYPELESS
        && window == Some((first, count, 0))
}

/// Moves the raw view at `at`, a slot of our heaps the card does not see,
/// which shows `bytes` from `start` on (GPU address), `by` bytes on: for a
/// twin whose view begins between two multiples of 16, where the host makes
/// no raw view. An AMD descriptor of a raw buffer is its address (48 bits),
/// its bytes and flags; only one that says just that is changed, and only
/// where what the handle points at is the descriptor. False: not moved.
pub(crate) fn move_raw(at: D3D12_CPU_DESCRIPTOR_HANDLE, start: u64, bytes: u32, by: u32) -> bool {
    // (Off dwords too, as the typed view it stands for begins there: a view
    // of 16 bit values at an odd one.)
    if by >= bytes {
        return false;
    }
    let mut words = [0u8; 16];
    if !crate::host::read_into(at.ptr as *const u8, &mut words) {
        return false;
    }
    let word = |i: usize| u32::from_le_bytes([words[4 * i], words[4 * i + 1], words[4 * i + 2], words[4 * i + 3]]);
    let address = u64::from(word(0)) | u64::from(word(1)) << 32;
    if address != start || word(2) != bytes || start >> 48 != 0 {
        return false;
    }
    let moved = start + u64::from(by);
    // SAFETY: this thread's own slot (it has slots of its own: the caller
    // asks only for those), read just now.
    unsafe {
        let words = at.ptr as *mut u32;
        words.write(moved as u32);
        words.add(1).write((moved >> 32) as u32);
        words.add(2).write(bytes - by);
    }
    true
}

/// The bytes a buffer view the host takes ([`buffer_view_ok`]) shows as a raw
/// view (first dword, dwords, and the bytes past that dword it begins: a raw
/// view begins on 16 bytes); of a buffer of `width` bytes.
pub(super) fn twin_window(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64) -> Option<(u64, u32, u32)> {
    use std::sync::atomic::Ordering::Relaxed;
    TWINS[0].fetch_add(1, Relaxed);
    let element = if raw {
        4
    } else if stride > 0 {
        u64::from(stride)
    } else {
        crate::resource::element(format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let (start, end) = (first * element, ((first + u64::from(count)) * element).next_multiple_of(4));
    let end = end.min(width & !3);
    let from = start & !15;
    if end <= start {
        return None;
    }
    let dwords = u32::try_from((end - from) / 4).ok()?;
    if from != start {
        TWINS[1].fetch_add(1, Relaxed);
    }
    Some((from / 4, dwords, (start - from) as u32))
}
