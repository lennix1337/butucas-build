//! Host descriptor heaps behind the title's shader-visible heaps (decision
//! 0007, step 3). Translated shaders index the heaps directly at the
//! title's descriptor positions, so each host heap keeps the title heap's
//! order: slot `i` is made from what the title wrote at slot `i`, when it
//! writes it (view creation and descriptor copies) and again when a draw
//! reads it through a table and finds the slot changed.
//!
//! This file keeps `HostHeap` itself and how it is made; the rest of its
//! methods and types are in the child modules, one responsibility each:
//! `slots`, `mirror`, `listed`, `flip`, `spans`, `queue`, `texture_slots`,
//! `view_words`, `desc`, `buffers`, `keep`, `nulls`, `make_views` and `tests`
//! (each file's head says what it holds).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{VIEW_TAG, View, view_at};
use crate::host::host;
mod kept;
use kept::KeptSlots;

/// Logs `what` the first time it happens.
macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

mod slots;
mod mirror;
mod listed;
mod flip;
mod behind;
mod spans;
mod queue;
mod texture_slots;
mod view_words;
mod desc;
mod buffers;
mod keep;
mod source_count;
pub(crate) use source_count::line as source_line;
mod nulls;
mod make_views;
mod window;
pub(crate) use slots::*;
pub(crate) use mirror::*;
pub(crate) use listed::*;
pub(crate) use flip::*;
pub(crate) use spans::*;
pub(crate) use queue::*;
pub(crate) use view_words::*;
pub(crate) use desc::*;
use buffers::*;
pub(crate) use keep::*;
use nulls::*;

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) struct HostHeap {
    /// Identity of this host heap instance, checked by [`release`] so a stale
    /// list resetting after a title heap was replaced at the same address does
    /// not free slots belonging to the new heap.
    id: u64,
    pub(crate) buffer_sweep: Mutex<crate::draw::BufferSweep>,
    pub(crate) buffer_frame: std::sync::atomic::AtomicU64,
    pub(crate) buffer_pass: crate::host::aside::FramePass,
    pub(crate) heap: ID3D12DescriptorHeap,
    cpu: usize,
    /// The shader-visible heap's start, read once (`VICTORY_DESCRIPTOR_FAST`
    /// uses it in [`HostHeap::gpu_handle`] instead of asking the heap).
    gpu: u64,
    step: u32,
    /// Slots mirroring the title's; view heaps have `dynamic` more.
    count: u32,
    /// Dynamic slots past `count`: [`DYNAMIC`] in view heaps, none in
    /// sampler heaps. (Upstream falls back to 2^16 on a capped host heap;
    /// ours keeps 2^18 there: 2^16 and 2^17 both ran out in this title.)
    dynamic: u32,
    sampler: bool,
    /// Where the raw twins of the title's slots start
    /// (`victory_shader::emit::raw_views`; 0: there are none), and which of
    /// them are not null.
    raw: u32,
    twins: Vec<std::sync::atomic::AtomicBool>,
    /// When each slot was written last (with `crate::book`; else empty).
    #[cfg(feature = "diagnostics")]
    written: Vec<std::sync::atomic::AtomicU32>,
    /// The made record and the quick publication key of each slot, with
    /// their existing slot locks.
    made: Made,
    /// Physical RT descriptors have separate ownership of their allocation
    /// spans and dependencies. Lazily allocate a bit per title slot so
    /// ordinary writes do not take the RT slot map lock.
    rt_slots: std::sync::OnceLock<Slots>,
    /// The physical heap can outlive this wrapper in recorded lists.
    rt_lifetime: std::sync::Arc<crate::rt::HeapLifetime>,
    /// The records of the title's heap as the pass over records copied in
    /// as bytes last saw them ([`Copied::changes`]). Made on first
    /// use.
    copied: Mutex<Vec<u8>>,
    /// New ones of them that wait for a draw ([`HostHeap::copied_wait`]),
    /// by the frame they were found in.
    waiting: Mutex<std::collections::VecDeque<(u64, Vec<u32>)>>,
    /// The slots made from a texture whose memory was found away, with what
    /// they were made from and when that was
    /// ([`HostHeap::texture_slot_gone`]).
    away: Mutex<std::collections::HashMap<u32, (u64, u64)>>,
    /// The host resource each slot views, held while the slot does: shaders
    /// index heaps directly, so a slot the title has not rewritten since it
    /// released the resource may still be read, and a freed host resource
    /// read there is a GPU page fault (the console reads stale memory).
    ///
    /// A lock for each slot: one for the heap was what the recording threads
    /// waited for most (5.6 % of their time, profile waits-1: each descriptor
    /// made for a draw takes it, and lets go of what the slot held under it).
    /// `VICTORY_HEAP_KEEP_SPARSE=1` allocates stable pages on demand; the
    /// slot's lock and resource retirement are otherwise unchanged.
    kept: KeptSlots<Mutex<Option<ID3D12Resource>>>,
    /// [`Self::kept`] without the locks (`VICTORY_HEAP_KEEP_FREE`, chosen
    /// when the heap is made): one atomic word a slot, empty (and `kept`
    /// full) with the switch off, and the other way round with it on.
    kept_free: KeptSlots<FreeSlot>,
    /// Whether a dynamic slot (index minus `count`) may own a resource in
    /// [`Self::kept`] (`VICTORY_LIST_HOLDS`): set under the slot's lock when
    /// it is given one, cleared when it is emptied through `keep_swap`
    /// or `KeptGuard::take`. A
    /// stale `true` is harmless (the slow path looks and clears it); a stale
    /// `false` cannot happen, because only the thread that owns a dynamic
    /// slot gives it a resource, and the sweep only takes resources out.
    /// Empty with `VICTORY_HEAP_KEEP_FREE`, whose slots show it themselves.
    owns: Box<[std::sync::atomic::AtomicBool]>,
    /// Held by whoever pins a free slot ([`KeptGuard`]): pinners are the
    /// diagnostics and the free-slot sweep, never the recording threads, and
    /// two of them at once on one slot could not tell their marks apart.
    kept_pins: Mutex<()>,
    /// Where the search for free dynamic slots starts, and which are taken
    /// (by lists not yet reset).
    next: Box<[Mutex<(u32, Taken)>]>,
    /// With `VICTORY_LT_DYNAMIC_STRIPES` more than one `next` (each with its own
    /// cursor and bitmap), the dynamic slots each covers; the last takes the rest.
    stripe: u32,
    /// How many dynamic slots are free (changed under `next`'s lock): with
    /// fewer than a table needs, the search is not made. Once the world
    /// had taken them all, every later table of the frame searched every
    /// slot before it was refused.
    free: std::sync::atomic::AtomicU32,
    /// The shortest table that found no run of free slots since slots were
    /// last given back (changed under `next`'s lock; `u32::MAX`: none).
    /// Until something is given back the free runs only shrink, so a table
    /// of that length or longer is refused without the search. Enough
    /// slots were free, but in pieces, and every such table walked the
    /// whole ring before it was refused: 0.33 ms each with 131,072 slots,
    /// 1.0 s of the recording threads in a frame that refused 3,143 (run
    /// 45), under the lock all of them need. (A free run that lies across
    /// the place the search starts from is seen by neither.)
    too_long: std::sync::atomic::AtomicU32,
    /// View heaps: the bytes per element of the buffer view at each title
    /// slot, for shaders that pick a buffer by an index they compute
    /// (`victory_shader::emit::SLOT_STRIDES`): an upload buffer of
    /// `SLOT_STRIDES_COUNT` dwords, its GPU address and its mapping.
    strides: Option<(ID3D12Resource, u64, usize)>,
    /// Title slots holding buffer views. Such a view gets its host slot
    /// (and its memory a host copy) only when something reads it: a draw
    /// through a table, or [`HostHeap::buffer_slots`] for shaders that pick
    /// buffers from the whole heap.
    buffers: Slots,
    /// Of those and of the slots that left the set: the ones written since
    /// [`HostHeap::buffer_changes`] last took them.
    changed: Slots,
    /// Title slots holding a view of a texture the title may fill itself (a
    /// placed texture, a texture object), with the frame from which they
    /// are due: such a texture is uploaded when a draw reads it through a
    /// table; one a shader picks by a computed index is brought up to date
    /// from here ([`HostHeap::texture_slots_due`]).
    textures: Mutex<TextureQueue>,
    /// Writes of `textures` that found its lock taken, waiting for whoever
    /// takes it next ([`Deferred`], `VICTORY_QUEUE_DEFER=1`).
    deferred: Deferred,
    /// The slots `textures` holds ([`TextureQueue::bits`]).
    queued: std::sync::Arc<Slots>,
    /// What `textures` holds, read without its lock ([`QueueMarks`]).
    marks: std::sync::Arc<QueueMarks>,
    /// The slots that may be in `placed` (set when a placed texture view
    /// is noted for one, cleared when a write finds none): [`HostHeap::note_fast`].
    spanned: Slots,
    /// Per title slot, the frame (plus one; 0: never) in which a draw last
    /// read it through a table, or made a table it lies in (with
    /// [`TABLED_READ`] set if the draw read it). The draw that
    /// reads such a slot brings its texture up to date itself and the slot
    /// then leaves `textures`; a write of a slot that was a table's within
    /// the last [`TABLED_FRAMES`] frames is due only [`TABLED_GRACE`]
    /// frames later, by when its draw has read it. A title that builds a
    /// table per draw writes thousands of texture views a frame into slots
    /// only tables read (the title: some 2,500 a frame in its
    /// opening cutscene, a few hundred textures over and over), and every
    /// one of them stood in the queue of textures picked by index, ahead
    /// of or behind the ones shaders do pick by index.
    tabled: Vec<std::sync::atomic::AtomicU32>,
    /// The title memory each placed texture view of this heap describes,
    /// by slot and by address ([`Spans`]): which slots a newer view of
    /// other memory there makes stale, and which to look at again when the
    /// runtime maps, unmaps or writes memory ([`remapped`]).
    placed: std::sync::Arc<Mutex<Spans>>,
}

impl Drop for HostHeap {
    fn drop(&mut self) {
        GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner()).retire(self.id);
    }
}

/// The host's limit for shader-visible view heaps on resource binding
/// tiers 1 and 2; tier 3 hardware may take more.
const PORTABLE_VIEWS: u32 = 1_000_000;

/// The size of every host view heap on a host that takes more than
/// [`PORTABLE_VIEWS`] (AMD): the title's heap (a little over 1,000,000
/// views in the retail game) plus [`DYNAMIC`] fits with room to spare, and
/// the last slot is the null slot every view index at or past it reads.
const UNCAPPED_VIEWS: u32 = 1 << 21;

/// Where the raw twins of the title's slots start in a heap that has them
/// ([`raw_twins`]): past every slot a title's heap and the dynamic ones take.
const RAW_TWINS: u32 = 1 << 21;

/// Whether view heaps keep a raw twin of every buffer view of the title's
/// slots, which shaders read that pick buffers by an index they compute
/// (`victory_shader::emit::raw_views` says why; `VICTORY_RAW_VIEWS=0`: they
/// read the title's slots themselves, as before). Needs a host that takes
/// heaps of 2^22 views.
fn raw_twins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAW_VIEWS").is_none_or(|v| v != "0"))
}

fn view_heap_layout(reported: u32, want_twins: bool, mut fits: impl FnMut(u32) -> bool) -> (u32, bool) {
    // An older runtime cannot certify a larger heap. Keep its portable
    // limit instead of asking the driver to accept an out-of-contract size.
    let limit = if reported == 0 { PORTABLE_VIEWS } else { reported };
    if want_twins && limit >= 2 * RAW_TWINS && fits(2 * RAW_TWINS) {
        return (RAW_TWINS, true);
    }
    let larger = limit.min(UNCAPPED_VIEWS);
    let views = if larger > PORTABLE_VIEWS && fits(larger) { larger } else { limit.min(PORTABLE_VIEWS) };
    (views, false)
}

/// Whether this run's view heaps on `device` are the ones the replacement programs' sources are written
/// for: the portable size (their null slot) and no raw twins. [`probe_view_limit`]'s answer, asked of a
/// device before the host side is there.
pub(crate) fn portable_heaps(device: &ID3D12Device) -> bool {
    view_heap_layout(reported_views(device), raw_twins(), |_| true) == (PORTABLE_VIEWS, false)
}

/// The largest shader-visible view heap `device` says it takes, 0 where the runtime does not say.
fn reported_views(device: &ID3D12Device) -> u32 {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
    // SAFETY: the feature query writes the structure of the given size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS19, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    if asked.is_ok() { options.MaxViewDescriptorHeapSize } else { 0 }
}

/// Picks, once, the null slot at the end of every host view heap and tells
/// the translator now (`set_view_heap_limit`) instead of when the title's
/// heap is made: a shader keeps the limit it was translated with, and the
/// title makes 25 pipelines (their shaders translated at once) before it
/// makes its view heap. Called before a shader is translated and before a
/// view heap is made.
///
/// Every host clamps. A host that caps view heaps at [`PORTABLE_VIEWS`]
/// (NVIDIA) hung on a view index past the heap; one that does not (AMD
/// RDNA3, RX 7900 XT) took a page fault and removed the device on entering
/// the world: a compute program read view slot 16,777,088 (0xffff80) of a
/// heap of 1,507,328, past its end. Unclamped, that index is undefined on
/// any host.
pub(crate) fn probe_view_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(host) = host() else { return };
        let reported = reported_views(&host.device);
        let fits = |count: u32| {
            // SAFETY: plain heap creation; the heap is released at once.
            let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            };
            made.is_ok()
        };
        let (views, twins) = view_heap_layout(reported, raw_twins(), fits);
        if twins {
            victory_shader::emit::set_raw_views(RAW_TWINS);
        }
        tracing::info!(
            views,
            reported,
            raw_twins = twins,
            "host view heaps hold {views} views; view indices are clamped to the null slot at the end from the first shader on"
        );
        victory_shader::emit::set_view_heap_limit(views - 1);
        victory_shader::emit::set_index_tables(crate::draw::native::slot());
    });
}

impl HostHeap {
    pub(crate) fn new(sampler: bool, count: u32) -> Option<Self> {
        Self::new_with_kept_mode(sampler, count, keep_free(), crate::asked_for!("VICTORY_HEAP_KEEP_SPARSE"))
    }

    /// Storage choices are fixed for this heap's lifetime.
    fn new_with_kept_mode(sampler: bool, count: u32, keep_free: bool, sparse: bool) -> Option<Self> {
        let host = host()?;
        let kind = if sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        let make = |count: u32| -> windows::core::Result<ID3D12DescriptorHeap> {
            // SAFETY: plain heap creation.
            unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            }
        };
        // A view heap ends at the null slot shaders clamp view indices to
        // (`probe_view_limit`), whatever the title's own count: the title's
        // slots, then the dynamic ones, then null up to and with that slot.
        if !sampler {
            probe_view_limit();
        }
        let null = if sampler {
            0
        } else {
            victory_shader::emit::view_heap_limit()
        };
        let raw = if sampler { 0 } else { victory_shader::emit::raw_views() };
        // (With `VICTORY_NATIVE_DRAW` the slot before the null one shows the index buffer.)
        let native = if sampler { 0 } else { crate::draw::native::slot() };
        let null_slots = if native == 0 { null } else { native };
        // The slots `VICTORY_NATIVE_R2=2` added to the title's count for its table ring (32 bytes each, 0 without) are
        // not room taken from ours: only the top chunk slots of R2 are clipped, as without the ring.
        let ring = (victory_core::r2gap::grown() / 32) as u32;
        let extra = if sampler { 0 } else { dynamic_slots(count.saturating_sub(ring), null_slots) };
        let (heap, count, size) = if null == 0 {
            // a sampler heap gets room after the title's slots for the tables the pipeline
            // layer writes there (`pipeline::host::sampler_tail`, 0 unless
            // VICTORY_PIPELINE_SAMPLER_TABLE is on). those slots are not view slots: `dynamic`
            // stays 0 for a sampler heap and only the heap's size grows. a heap too big for the
            // card is made again without the tail, and a draw that needs a table is then dropped
            // and counted by the pipeline layer.
            let tail = if sampler { crate::pipeline::host::sampler_tail() } else { 0 };
            match make(count + extra + tail) {
                Ok(heap) => (heap, count, count + extra + tail),
                Err(e) if tail != 0 => {
                    tracing::warn!(error = %e, count, tail, id = "E-GPU-DESCRIPTOR-HOST-SAMPLER-HEAP-TABLE-TAIL", "sampler heap with a table tail failed; made without it");
                    match make(count) {
                        Ok(heap) => (heap, count, count),
                        Err(e) => {
                            tracing::warn!(error = %e, count, sampler, id = "E-GPU-DESCRIPTOR-HOST-HOST-DESCRIPTOR-HEAP", "no host descriptor heap");
                            return None;
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, id = "E-GPU-DESCRIPTOR-HOST-HOST-DESCRIPTOR-HEAP", "no host descriptor heap");
                    return None;
                }
            }
        } else {
            let size = if raw == 0 { null + 1 } else { 2 * raw };
            let fitted = if count + extra <= null_slots {
                count
            } else {
                // descriptors past the host's limit are left out; they read the null slot. that is
                // a fault only when a draw reaches one, and `mirror_inner` warns then
                // (E-GPU-DESCRIPTOR-HOST-TITLE-SLOT-PAST-HOST), so the cap itself is only said here.
                tracing::info!(count, id = "E-DESC-VIEW-HEAP-CAPPED", "host view heap capped at {size}; title slots past {} read a null slot", null_slots - extra);
                null_slots - extra
            };
            match make(size) {
                Ok(heap) => (heap, fitted, size),
                Err(e) => {
                    tracing::warn!(error = %e, count, size, id = "E-GPU-DESCRIPTOR-HOST-HOST-VIEW-HEAP", "no host view heap");
                    return None;
                }
            }
        };
        // SAFETY: a live heap.
        let (cpu, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                host.device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        tracing::debug!(count, sampler, "host descriptor heap");
        // SAFETY: a live shader-visible heap.
        let gpu = unsafe { heap.GetGPUDescriptorHandleForHeapStart().ptr };
        let strides = (!sampler)
            .then(|| {
                // The strides, then the views' title addresses.
                let bytes = u64::from(victory_shader::emit::SLOT_STRIDES_BYTES);
                let (buffer, data) = host.upload_buffer(bytes)?;
                // SAFETY: the buffer's whole mapping; a live buffer.
                let gpu = unsafe {
                    std::ptr::write_bytes(data, 0, bytes as usize);
                    // (no slot shows a constant buffer view before one is made there:
                    // `fill_null`'s null views must not be read as one)
                    std::slice::from_raw_parts_mut(data.cast::<u32>(), victory_shader::emit::SLOT_STRIDES_COUNT as usize)
                        .fill(victory_shader::emit::VIEW_NOT_CONSTANT);
                    buffer.GetGPUVirtualAddress()
                };
                crate::host::name(&buffer, || "element strides by view heap slot".to_owned());
                Some((buffer, gpu, data as usize))
            })
            .flatten();
        let queued = std::sync::Arc::new(Slots::new(count as usize));
        let marks = std::sync::Arc::new(QueueMarks::new(if sampler { 0 } else { count as usize }));
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let h = HostHeap {
            id,
            buffer_sweep: Mutex::default(),
            buffer_frame: std::sync::atomic::AtomicU64::new(u64::MAX),
            buffer_pass: Default::default(),
            heap,
            cpu,
            gpu,
            step,
            count,
            dynamic: extra,
            sampler,
            raw,
            twins: (0..if raw == 0 { 0 } else { count + extra }).map(|_| std::sync::atomic::AtomicBool::new(false)).collect(),
            #[cfg(feature = "diagnostics")]
            written: (0..if sampler || !crate::book::on() { 0 } else { size })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            made: Made::new(count as usize, {
                // Representation and shard mapping must not be toggled on a live heap.
                static COMPACT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                *COMPACT.get_or_init(|| std::env::var_os("VICTORY_DESCRIPTOR_KEY_COMPACT").is_some_and(|v| v == "1"))
            }),
            rt_slots: std::sync::OnceLock::new(),
            rt_lifetime: std::sync::Arc::new(crate::rt::HeapLifetime::new(id)),
            copied: Mutex::new(Vec::new()),
            waiting: Mutex::default(),
            away: Mutex::default(),
            kept: KeptSlots::new(if keep_free { 0 } else { (count + extra) as usize }, sparse),
            kept_free: KeptSlots::new(if keep_free { (count + extra) as usize } else { 0 }, sparse),
            owns: (0..if keep_free { 0 } else { extra }).map(|_| std::sync::atomic::AtomicBool::new(false)).collect(),
            kept_pins: Mutex::new(()),
            next: (0..stripes_of(extra))
                .map(|s| {
                    let (from, to) = stripe_range(extra, stripes_of(extra), s);
                    Mutex::new((0, Taken::new((to - from) as usize, descriptor_fast())))
                })
                .collect(),
            stripe: extra / stripes_of(extra) as u32,
            free: std::sync::atomic::AtomicU32::new(extra),
            too_long: std::sync::atomic::AtomicU32::new(u32::MAX),
            strides,
            buffers: Slots::new(count as usize),
            changed: Slots::new(count as usize),
            textures: Mutex::new(TextureQueue { bits: queued.clone(), marks: marks.clone(), ..Default::default() }),
            deferred: Deferred::default(),
            queued,
            marks,
            spanned: Slots::new(count as usize),
            tabled: (0..if sampler { 0 } else { count })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            placed: {
                let spans = std::sync::Arc::<Mutex<Spans>>::default();
                if !sampler {
                    register_spans(&mut PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner()), &spans);
                }
                spans
            },
        };
        GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner()).live.push((
            h.id,
            gpu,
            u64::from(size) * u64::from(step),
            u64::from(step),
            sampler,
        ));
        // A slot never written is undefined: shaders reading one (a slot
        // the title wrote in a way we do not know, or a table entry no
        // used-resource entry names) read a wild address. Every slot starts
        // null instead.
        let started = std::time::Instant::now();
        if let Err(e) = h.fill_null(kind, size) {
            tracing::warn!(error = %e, id = "E-GPU-DESCRIPTOR-HOST-HOST-DESCRIPTOR-HEAP-MADE", "host descriptor heap not made null");
        }
        tracing::debug!(ms = started.elapsed().as_millis(), "host descriptor heap made null");
        if native != 0
            && let Some((buffer, bytes)) = crate::draw::native::index_buffer()
        {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: (bytes / 4) as u32,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: a live buffer and a slot of this heap no table or title slot has.
            unsafe { host.device.CreateShaderResourceView(buffer, Some(&desc), h.cpu(native)) };
        }
        Some(h)
    }

    /// Makes the first `total` slots null: one null slot in a CPU-side heap,
    /// doubled by copies to a block, the block copied over the heap.
    fn fill_null(&self, kind: D3D12_DESCRIPTOR_HEAP_TYPE, total: u32) -> windows::core::Result<()> {
        let block_size = total.min(1 << 16);
        if block_size == 0 { return Ok(()); }
        let Some(host) = host() else { return Ok(()) };
        // SAFETY: plain heap creation and copies inside live heaps.
        unsafe {
            let block: ID3D12DescriptorHeap =
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: block_size,
                    ..Default::default()
                })?;
            let start = block.GetCPUDescriptorHandleForHeapStart();
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + (i * self.step) as usize,
            };
            // (The twins are null buffer views.)
            let ends = if self.raw == 0 { [total, total] } else { [self.raw.min(total), total] };
            let mut done = 0;
            for (twin, end) in ends.into_iter().enumerate() {
                if done == end {
                    continue;
                }
                if self.sampler {
                    null_sampler(start);
                } else if twin == 1 {
                    null_buffer_view(start);
                } else {
                    null_view(start);
                }
                let mut filled = 1;
                while filled < block_size {
                    let n = filled.min(block_size - filled);
                    host.device.CopyDescriptorsSimple(n, at(filled), start, kind);
                    filled += n;
                }
                while done < end {
                    let n = block_size.min(end - done);
                    host.device.CopyDescriptorsSimple(n, self.cpu(done), start, kind);
                    done += n;
                }
            }
        }
        Ok(())
    }

    /// A plain point sampler at slot `index`, for sampler slots without a
    /// view.
    fn null_sampler(&self, index: u32) {
        null_sampler(self.at(index));
        self.put(index);
    }
}

impl HostHeap {

    /// The title slots this heap has host slots for; fewer than the title's
    /// when the host caps its size.
    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    /// The GPU address of the table of element strides by title slot (view
    /// heaps).
    pub(crate) fn strides_gpu(&self) -> Option<u64> {
        self.strides.as_ref().map(|s| s.1)
    }

    /// The table's buffer, for a list to hold.
    pub(crate) fn strides_buffer(&self) -> Option<&ID3D12Resource> {
        self.strides.as_ref().map(|s| &s.0)
    }
}

#[cfg(test)]
mod tests;
