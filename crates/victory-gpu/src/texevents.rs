//! The host textures of the card-only mip levels (`crate::mips`, `VICTORY_STREAM_PAGER`),
//! by handle. Ported from the fork CNF-Larp by recklessfish (its
//! `texevents`): the part its mip handles stand on. The fork's registry
//! also takes the textures the title places in memory and the texture
//! objects it fills, at the title's events (view creations, releases,
//! locks); here those stay this layer's (`crate::texture`: the staging
//! buffers and the write watch), and only the mip handles' textures are
//! the registry's.
//!
//! A mip handle's shown texture is an entry of the registry keyed by the
//! handle (no address is a handle). A texture given to a handle before any
//! drain sent its copies waits behind the entry until one does
//! ([`handle_shows`], [`handle_sent`]): until then a making of a slot that
//! shows the handle finds the texture before it, whose copies are ahead of
//! every list sent since.
//!
//! **The hold.** Where the fork keeps a slot on its old texture until the
//! new one's copies run before every list that can read it (its `hold`),
//! this layer's slots are made from what [`lookup`] finds: the entry's
//! texture once every submission sent before its first copy has finished
//! ([`Hosted::copied_before_any_reader`]), else the texture the entry
//! replaced, kept for that while ([`Entry::previous`]); a handle with none
//! reads null meanwhile (its first texture: the creation view the title
//! writes before any read lands is null in the fork too). The drain that
//! finds the new texture safe drops the previous one and makes the slots
//! that show the handle again ([`due`]). A slot keeps the texture it shows
//! (`crate::descriptor::host` `HostHeap::keep`) until it is made again, and
//! lets it go behind the submissions that may read it: a texture a handle
//! no longer shows lives while a slot shows it.
//!
//! The registry's host textures are made in the copy state and leave each
//! drain in their resting state ([`Hosted::rest`]: shader read). No barrier
//! of the title's is passed to them and no list moves them.
//!
//! The queue's lock protects the queue: upload memory is made with no lock
//! held and installed under the lock afterwards, what was decided before
//! decided again there ([`upload_then`]).

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;

/// Upload memory is cut from buffers of this size; a request over
/// [`OWN_UPLOAD`] gets a buffer of its own.
const ARENA: u64 = 32 << 20;
const OWN_UPLOAD: u64 = 8 << 20;
/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;
/// The host's shader-read state for textures.
const SHADER_READ: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0);

/// The address a placed view's description names (words 10 and 11).
fn address(desc: &[u32; 16]) -> u64 {
    u64::from(desc[10]) | u64::from(desc[11]) << 32
}

/// Whether `view` is the registry's: a shader view of a mip handle's
/// texture (`crate::mips`).
pub(crate) fn takes(view: &View) -> bool {
    handle_of(view).is_some()
}

/// The mip handle `view` is of, if it is the registry's ([`takes`]).
pub(crate) fn handle_of(view: &View) -> Option<u64> {
    match view {
        View::Placed(false, r, d) if r[0] != 1 && crate::mips::is_handle(address(d)) => Some(address(d)),
        _ => None,
    }
}

/// How the levels of a mip texture of one description, from one first
/// level, lie in its host texture.
pub(crate) struct Shape {
    /// The console layout of the full description, plane 0.
    layout: victory_formats::texture::Layout,
    /// The title level that is the host texture's level 0.
    base: u32,
    /// The first title level held.
    held: u32,
    /// The host texture's levels.
    levels: u32,
    /// The host texture's description (the title's from `base` on).
    desc: [u32; 14],
}

impl Shape {
    /// The console layout of the full description.
    pub(crate) fn layout(&self) -> &victory_formats::texture::Layout {
        &self.layout
    }

    /// The title level that is the host texture's level 0, and the first
    /// title level it holds.
    pub(crate) fn levels(&self) -> (u32, u32) {
        (self.base, self.held)
    }
}

/// The shape of a mip handle's texture of description `key` that holds the
/// levels from `first` on (`crate::mips`).
pub(crate) fn handle_shape(key: &[u32; 14], first: u32) -> Option<Arc<Shape>> {
    if let Some(s) = SHAPES.lock().unwrap_or_else(|e| e.into_inner()).get(&(*key, first)) {
        return s.clone();
    }
    let made = make_shape(key, first).map(Arc::new);
    SHAPES.lock().unwrap_or_else(|e| e.into_inner()).insert((*key, first), made.clone());
    made
}

/// Whether the host takes block-compressed textures whose top level is no
/// multiple of the block.
fn unaligned_blocks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let Some(host) = crate::host::host() else { return false };
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
        // SAFETY: a plain query into a struct of its size.
        let asked = unsafe {
            host.device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32)
        };
        asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool()
    })
}

/// Shapes by description key and first level held; `None`: the layout
/// library does not know the description.
type Shapes = HashMap<([u32; 14], u32), Option<Arc<Shape>>>;
static SHAPES: std::sync::LazyLock<Mutex<Shapes>> = std::sync::LazyLock::new(Default::default);

/// The shape of a mip handle's texture of description `key` that holds the
/// levels from `first` on, of every slice: its levels come from the
/// handle's reads and card copies, not from title memory.
fn make_shape(key: &[u32; 14], first: u32) -> Option<Shape> {
    make_shape_with(key, first, unaligned_blocks, coarser_base_on())
}

/// `VICTORY_MIPS_BC_BASE=1` (off): when the host cannot start at an
/// unaligned BC mip, omit unused finer levels up to an exactly scaled,
/// block-aligned base. The held title level and all its bytes stay the same.
/// Fixed for the process: SHAPES and live host textures retain this layout.
fn coarser_base_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_MIPS_BC_BASE").is_some_and(|v| v == "1");
        crate::flight::read("VICTORY_MIPS_BC_BASE", if on { "on" } else { "off" });
        on
    })
}

fn aligned_base(width: u32, height: u32, block: u32, held: u32) -> u32 {
    // Preserve the exact scale on both axes, including non-power-of-two
    // dimensions; a rounded-down top level is deliberately not selected.
    (1..=held.min(31)).rev().find(|&base| {
        let w = width >> base;
        let h = height >> base;
        w != 0 && h != 0 && w.is_multiple_of(block) && h.is_multiple_of(block)
            && (w << base) == width && (h << base) == height
    }).unwrap_or(0)
}

fn make_shape_with(key: &[u32; 14], first: u32, unaligned_ok: impl FnOnce() -> bool, coarser: bool) -> Option<Shape> {
    let layout = crate::resource::placed_layout(key)?;
    let mips = layout.desc.mips;
    if layout.desc.swizzle.xor() || mips == 0 {
        return None;
    }
    let held = if first > 0 && first < mips { first } else { 0 };
    let block = layout.desc.block.max(1);
    let top = |n: u32| (n >> held).max(1);
    let unaligned = block > 1 && (top(layout.desc.width) % block != 0 || top(layout.desc.height) % block != 0);
    let base = if held > 0 && unaligned && !unaligned_ok() {
        if coarser && layout.desc.dimension == victory_formats::texture::Dimension::Tex2d {
            aligned_base(layout.desc.width, layout.desc.height, block, held)
        } else {
            0
        }
    } else {
        held
    };
    let mut desc = crate::resource::placed_desc_from(key, base, mips);
    // The resource's low 16 bits of word 7 are depth for a 3D texture,
    // but array size for a 1D/2D texture. `placed_desc_from` rebases width,
    // height and mip count; the first host mip of a volume must also rebase
    // its depth. Never shrink an array's slice count here.
    if layout.desc.dimension == victory_formats::texture::Dimension::Tex3d {
        let depth = (layout.desc.depth >> base).max(1);
        desc[7] = (desc[7] & 0xffff_0000) | depth;
    }
    Some(Shape { base, held, levels: mips - base, desc, layout })
}

/// A host texture of the registry.
///
/// Described when a change of a handle opens; the texture itself is made
/// by the first that needs it ([`Hosted::texture`]): the drain that sends
/// its upload, or a making of a slot that shows it.
pub(crate) struct Hosted {
    /// The host's description of it.
    desc: D3D12_RESOURCE_DESC,
    /// The title's description it is made from ([`Shape`]'s).
    title: [u32; 14],
    /// The texture and its bytes on the card, once made; `None` inside:
    /// the host had no memory for it.
    made: OnceLock<Option<(ID3D12Resource, u64)>>,
    /// Serializes speculative creation with the normal demand creation.
    /// A successful early creation holds a bounded lease until its drain.
    early: Mutex<EarlyState<(ID3D12Resource, u64)>>,
    early_queued: AtomicBool,
    /// It has had a drain: it is in its resting state.
    ready: AtomicBool,
    /// The submission whose lists its first drain's copy went ahead of (0:
    /// not drained yet): a list of a submission before it may run before
    /// the copy ([`lookup`]).
    sent: AtomicU64,
    /// The state each drain leaves it in, where every slot showing it reads
    /// it: the shader-read state ([`SHADER_READ`]); a loaded handle's
    /// texture also the copy-source state ([`Hosted::for_loaded`]).
    rest: D3D12_RESOURCE_STATES,
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Hosted {}
// SAFETY: as above.
unsafe impl Sync for Hosted {}

/// Host textures of the registry alive, and their bytes; made and retired
/// since the start; not made for want of memory.
static ALIVE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static MADE: AtomicU64 = AtomicU64::new(0);
static RETIRED: AtomicU64 = AtomicU64::new(0);
static NOT_MADE: AtomicU64 = AtomicU64::new(0);
/// Those made with another description than the one their footprints were
/// worked out from (must be 0).
static MADE_UNLIKE: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_MIPS_MAKE_AHEAD=1` (off by default): create a mip handle's
/// texture on one worker before its upload is drained. Only existing pool
/// holes may be used. This does not upload or publish any texture earlier.
pub(crate) fn make_ahead_on() -> bool {
    // Fixed for the process: demand and the worker must always agree on
    // whether they share the creation lock.
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MIPS_MAKE_AHEAD").is_some_and(|v| v == "1"))
}

/// Bound speculative pool occupancy, including a creation in progress.
/// The estimate uses default alignment, which is no smaller than the
/// small-placement allocation the pool may actually use.
const EARLY_COUNT: u64 = 256;
const EARLY_BYTES: u64 = 64 << 20;
struct EarlyBudget(Mutex<(u64, u64)>);

impl EarlyBudget {
    const fn new() -> Self {
        Self(Mutex::new((0, 0)))
    }

    fn reserve(&self, bytes: u64) -> Option<EarlyLease<'_>> {
        let mut used = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if bytes == 0 || used.0 >= EARLY_COUNT || bytes > EARLY_BYTES.saturating_sub(used.1) {
            return None;
        }
        used.0 += 1;
        used.1 += bytes;
        Some(EarlyLease { budget: self, bytes })
    }
}

struct EarlyLease<'a> {
    budget: &'a EarlyBudget,
    bytes: u64,
}

/// Speculative creation is private until the normal demand consumes it.
/// In particular `Hosted::bytes` must not let the store keep a texture
/// that the original demand path would not yet have made.
struct EarlyState<T> {
    pending: Option<T>,
    lease: Option<EarlyLease<'static>>,
}

impl<T> EarlyState<T> {
    const fn new() -> Self {
        Self { pending: None, lease: None }
    }

    fn take_pending(&mut self) -> Option<T> {
        self.pending.take()
    }
}

impl Drop for EarlyLease<'_> {
    fn drop(&mut self) {
        let mut used = self.budget.0.lock().unwrap_or_else(|e| e.into_inner());
        used.0 -= 1;
        used.1 -= self.bytes;
    }
}

static EARLY_BUDGET: EarlyBudget = EarlyBudget::new();
static EARLY_MADE: AtomicU64 = AtomicU64::new(0);
static EARLY_WAIT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Who needed a registry texture first and so made it.
#[derive(Clone, Copy)]
pub(crate) enum Maker {
    /// A drain: its upload.
    Drain,
    /// A making of a slot, or of an object, that shows it.
    Slot,
}

impl Hosted {
    /// For the levels of `shape`: described, not made yet. `None`: the
    /// description is no texture's.
    fn make(shape: &Shape) -> Option<Hosted> {
        crate::host::host()?;
        Self::describe(shape)
    }

    fn describe(shape: &Shape) -> Option<Hosted> {
        let desc = crate::resource::placed_host_desc(&shape.desc)?;
        Some(Hosted {
            desc,
            title: shape.desc,
            made: OnceLock::new(),
            early: Mutex::new(EarlyState::new()),
            early_queued: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            rest: SHADER_READ,
        })
    }

    #[cfg(test)]
    pub(crate) fn test_described(shape: &Shape) -> Option<Arc<Hosted>> {
        Self::describe(shape).map(Arc::new)
    }

    /// For the levels of a mip handle's `shape` (`crate::mips`): described,
    /// not made yet. `None`: the description is no texture's.
    pub(crate) fn for_handle(shape: &Shape) -> Option<Arc<Hosted>> {
        Hosted::make(shape).map(Arc::new)
    }

    /// A same-shape copy destination for compaction, never a new heap.
    pub(crate) fn for_compaction(shape: &Shape, source: &ID3D12Resource, limit: u64) -> Option<Arc<Hosted>> {
        let h = Self::make(shape)?;
        let host = crate::host::host()?;
        // SAFETY: source is a live resource held by the caller.
        let original = unsafe { source.GetDesc() };
        let same_shape = |d: &D3D12_RESOURCE_DESC| {
            d.Dimension == original.Dimension && d.Width == original.Width
                && d.Height == original.Height && d.DepthOrArraySize == original.DepthOrArraySize
                && d.MipLevels == original.MipLevels && d.Format == original.Format
                && d.SampleDesc.Count == original.SampleDesc.Count
                && d.SampleDesc.Quality == original.SampleDesc.Quality
                && d.Layout == original.Layout && d.Flags == original.Flags
        };
        if !same_shape(&h.desc) { return None; }
        let texture = crate::pool::texture_fuller(&host.device, &h.desc, source, limit)?;
        // SAFETY: the placed destination is live and not yet exposed to readers.
        if !same_shape(&unsafe { texture.GetDesc() }) { return None; }
        let made = h.account_texture(host, texture, Some(limit))?;
        let _ = h.made.set(Some(made));
        Some(Arc::new(h))
    }

    /// For a loaded handle's texture of `shape` (`crate::mips`): as
    /// [`Hosted::for_handle`], resting in the shader-read and copy-source
    /// states together, which a view and a copy out of it both read with
    /// no move (`crate::mips::level_image`).
    pub(crate) fn for_loaded(shape: &Shape) -> Option<Arc<Hosted>> {
        let mut hosted = Hosted::make(shape)?;
        hosted.rest = D3D12_RESOURCE_STATES(SHADER_READ.0 | D3D12_RESOURCE_STATE_COPY_SOURCE.0);
        Some(Arc::new(hosted))
    }

    /// The state each drain leaves it in ([`Hosted::rest`]).
    pub(crate) fn rest(&self) -> D3D12_RESOURCE_STATES {
        self.rest
    }

    /// The host's description of it.
    pub(crate) fn desc(&self) -> &D3D12_RESOURCE_DESC {
        &self.desc
    }

    /// A drain moved it to its resting state, ahead of a submission that is
    /// not yet the one readers may rely on ([`Hosted::set_sent`] is told
    /// that one): a mip handle's texture between its first upload and the
    /// completion of its level set.
    pub(crate) fn drained(&self) {
        self.ready.store(true, Relaxed);
        if make_ahead_on() {
            drop(self.early.lock().unwrap_or_else(|e| e.into_inner()).lease.take());
        }
    }

    /// The texture, made now if none needed it before (`by`: who asks; one
    /// that asks while another makes it waits for that one's). `None`:
    /// the host had no memory for it, and has none at any later ask.
    pub(crate) fn texture(&self, _by: Maker) -> Option<&ID3D12Resource> {
        self.texture_demand(make_ahead_on())
    }

    fn texture_demand(&self, ahead: bool) -> Option<&ID3D12Resource> {
        if let Some(made) = self.made.get() {
            return made.as_ref().map(|(texture, _)| texture);
        }
        let mut early = ahead.then(|| match self.early.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = std::time::Instant::now();
                let guard = self.early.lock().unwrap_or_else(|e| e.into_inner());
                let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                EARLY_WAIT[0].fetch_add(1, Relaxed);
                EARLY_WAIT[1].fetch_add(ns, Relaxed);
                EARLY_WAIT[2].fetch_max(ns, Relaxed);
                guard
            }
        });
        self.made
            .get_or_init(|| {
                if let Some(made) = early.as_mut().and_then(|state| state.take_pending()) {
                    return Some(made);
                }
                let host = crate::host::host()?;
                let Some(texture) = crate::resource::placed_host_texture(&self.title) else {
                    NOT_MADE.fetch_add(1, Relaxed);
                    return None;
                };
                self.account_texture(host, texture, None)
            })
            .as_ref()
            .map(|(texture, _)| texture)
    }

    fn account_texture(
        &self,
        host: &crate::host::Host,
        texture: ID3D12Resource,
        early_limit: Option<u64>,
    ) -> Option<(ID3D12Resource, u64)> {
        // SAFETY: plain queries on a live resource and device.
        let (made, bytes) = unsafe {
            let made = texture.GetDesc();
            (made, host.device.GetResourceAllocationInfo(0, &[made]).SizeInBytes)
        };
        // A speculative allocation that exceeds its allowance was never
        // exposed to a list. Release it and let demand retry normally.
        if early_limit.is_some_and(|limit| bytes > limit) {
            return None;
        }
        // What the footprints go by (`crate::mips`).
        let d = &self.desc;
        let unlike = (made.Dimension, made.Width, made.Height, made.DepthOrArraySize, made.MipLevels)
            != (d.Dimension, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels)
            || (made.Format, made.SampleDesc.Count) != (d.Format, d.SampleDesc.Count);
        if unlike && MADE_UNLIKE.fetch_add(1, Relaxed) == 0 {
            tracing::error!(
                ?made,
                described = ?d,
                id = "E-GPU-TEXEVENTS-UNLIKE",
                "mips: a host texture was made with another description than the one its levels' footprints \
                 were worked out from (said once; counted)"
            );
        }
        ALIVE[0].fetch_add(1, Relaxed);
        ALIVE[1].fetch_add(bytes, Relaxed);
        MADE.fetch_add(1, Relaxed);
        Some((texture, bytes))
    }

    pub(crate) fn queue_early(&self) -> bool {
        self.made.get().is_none()
            && self.early_queued.compare_exchange(false, true, Relaxed, Relaxed).is_ok()
    }

    pub(crate) fn unqueue_early(&self) {
        self.early_queued.store(false, Relaxed);
    }

    /// Runs on the single mip maker. A failed attempt is deliberately not
    /// installed in `made`; the normal creator may still use the demand
    /// allocator. No title bytes move and the copy destination stays in
    /// COPY_DEST until the existing drain records its upload.
    pub(crate) fn make_early(&self) -> Option<()> {
        if !make_ahead_on() || crate::residency::pressured() || crate::residency::critical_commit() || !crate::resource::room_lately() {
            return None;
        }
        let mut early = self.early.lock().unwrap_or_else(|e| e.into_inner());
        if self.made.get().is_some() || self.ready() || early.pending.is_some() {
            return None;
        }
        let host = crate::host::host()?;
        // SAFETY: plain allocation-size query for this live device and description.
        let estimate = unsafe { host.device.GetResourceAllocationInfo(0, &[self.desc]).SizeInBytes };
        let lease = EARLY_BUDGET.reserve(estimate)?;
        // Demand mip allocations may grow beyond the card target; an early
        // one may only use a fitting free range of an existing pool block.
        let _holes = crate::pool::OnlyHoles;
        crate::pool::only_holes(true);
        // SAFETY: self.desc is the validated description used by the demand creator.
        let texture = unsafe { crate::pool::texture(&host.device, &self.desc, D3D12_RESOURCE_STATE_COPY_DEST) }?;
        crate::host::name(&texture, || format!("mip texture {}x{} f{} (texheap)", self.desc.Width, self.desc.Height, self.desc.Format.0));
        let made = self.account_texture(host, texture, Some(estimate))?;
        crate::cardmem::add(crate::cardmem::PLACED, 1);
        // Keep the resource private until normal demand publishes it in
        // `made`, so store membership and resource visibility are unchanged.
        early.lease = Some(lease);
        early.pending = Some(made);
        EARLY_MADE.fetch_add(1, Relaxed);
        Some(())
    }

    /// The texture, if something made it already (none is made here).
    pub(crate) fn made(&self) -> Option<&ID3D12Resource> {
        self.made.get()?.as_ref().map(|(texture, _)| texture)
    }

    /// Its bytes on the card, if it was made.
    pub(crate) fn bytes(&self) -> Option<u64> {
        self.made.get()?.as_ref().map(|(_, bytes)| *bytes)
    }

    /// The host had no memory for it (it never will).
    pub(crate) fn unmade(&self) -> bool {
        matches!(self.made.get(), Some(None))
    }

    /// Whether it has had a drain (it is in its resting state).
    pub(crate) fn ready(&self) -> bool {
        self.ready.load(Relaxed)
    }

    /// Its drain is recorded: its copy went ahead of submission `number`'s
    /// lists (the first such number is kept).
    pub(crate) fn set_sent(&self, number: u64) {
        let _ = self.sent.compare_exchange(0, number, Relaxed, Relaxed);
        self.drained();
    }

    /// Whether every list that reads a slot made now runs after its first
    /// copy: the submission that copy went ahead of has finished. (The fork
    /// takes the one before it: the direct queue runs the copy ahead of what
    /// is sent after it. Here a compute list of that submission may run on
    /// its own queue, `VICTORY_ASYNC_COMPUTE`, so the copy's own submission
    /// is waited for: one submission later.)
    pub(crate) fn copied_before_any_reader(&self) -> bool {
        let sent = self.sent.load(Relaxed);
        sent != 0 && crate::host::submissions().1 >= sent
    }
}

impl Drop for Hosted {
    fn drop(&mut self) {
        // (One no drain or slot needed was never made.)
        let early = self.early.get_mut().unwrap_or_else(|e| e.into_inner());
        let Some((texture, bytes)) = self.made.take().flatten().or_else(|| early.take_pending()) else { return };
        ALIVE[0].fetch_sub(1, Relaxed);
        ALIVE[1].fetch_sub(bytes, Relaxed);
        RETIRED.fetch_add(1, Relaxed);
        // A running submission may still read it.
        if let Some(lease) = early.lease.take() {
            // An early texture abandoned without a drain still occupies its
            // pool range until normal retirement; keep its budget lease too.
            crate::host::retire((texture, lease));
        } else {
            crate::host::retire_resource(texture);
        }
    }
}

/// A mip handle's texture in the registry.
struct Entry {
    key: [u32; 14],
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    /// The texture the entry showed before `hosted`, while not every list
    /// that can read a slot is ordered after `hosted`'s first copy
    /// ([`lookup`]); dropped by the drain that finds that over ([`due`]).
    previous: Option<(Arc<Shape>, Arc<Hosted>)>,
}

#[derive(Default)]
struct Registry {
    entries: HashMap<u64, Entry>,
    /// By mip handle, in the order exchanged: the entries that wait behind
    /// the handle's entry until a drain has sent their texture's copies
    /// ([`handle_shows`], [`handle_sent`]).
    waiting: HashMap<u64, Vec<Entry>>,
    /// The title slots a host slot was made in from a view of each handle
    /// (`crate::descriptor::host`, every making): made again when the
    /// handle's texture changes ([`due`]). A slot written with another view
    /// since is made from that one, as it would be at its next use.
    slots: HashMap<u64, BTreeSet<u64>>,
    /// Handles whose texture changed and whose slots wait to be made again
    /// ([`due`]); some hold a previous texture meanwhile ([`Entry::previous`]).
    holding: BTreeSet<u64>,
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn with_registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let mut g = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Registry::default))
}

/// Why the registry has no texture for a view.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Miss {
    /// A view of another description than the handle's entry.
    Other,
    /// A view of a mip handle with no texture yet, or whose first texture's
    /// copy may still be behind a list that can read the slot.
    Creation,
}

/// The host texture and view description for a view of a mip handle
/// (`View::Placed` at a handle): the entry's (module comment, "The hold"),
/// with the view's levels moved to the host texture's and clamped to the
/// levels it holds.
pub(crate) fn lookup(view: &View) -> Result<(Arc<Hosted>, [u32; 10]), Miss> {
    let View::Placed(false, resource, desc) = view else { return Err(Miss::Other) };
    let handle = address(desc);
    let key = crate::resource::placed_desc_key(resource);
    let (shape, hosted) = with_registry(|r| {
        let e = r.entries.get(&handle).ok_or(Miss::Creation)?;
        if e.key != key {
            return Err(Miss::Other);
        }
        if e.hosted.copied_before_any_reader() {
            return Ok((e.shape.clone(), e.hosted.clone()));
        }
        match &e.previous {
            Some((shape, hosted)) => Ok((shape.clone(), hosted.clone())),
            None => Err(Miss::Creation),
        }
    })
    .inspect_err(|_| add(LOOKUP_NULL, 1))?;
    let Ok(mut words) = <[u32; 10]>::try_from(&desc[..10]) else { return Err(Miss::Other) };
    if crate::resource::first_mip(desc) != shape.held {
        add(CLAMPED, 1);
    }
    if !from_level(&mut words, shape.base, shape.held, shape.levels) {
        return Err(Miss::Other);
    }
    Ok((hosted, words))
}

/// Moves a texture view's levels (description words) to a host texture
/// whose level 0 is the title's level `base`, which has `levels` levels and
/// was filled from title level `held` on: the most detailed level and the
/// level count, clamped to the levels filled, and the minimum level clamp.
/// False for a view that is not of a texture.
fn from_level(w: &mut [u32; 10], base: u32, held: u32, levels: u32) -> bool {
    // Where the minimum level clamp is, by view dimension (1D, 1D array,
    // 2D, 2D array, 3D, cube, cube array); the most detailed level and the
    // level count are words 4 and 5 in all of them.
    let clamp_at = match w[1] {
        2 | 8 | 9 => 6,
        3 | 10 => 8,
        4 => 7,
        5 => 9,
        _ => return false,
    };
    let levels = levels.max(1);
    let (first, count) = (w[4], w[5]);
    let host_first = first.max(held).saturating_sub(base).min(levels - 1);
    w[5] = if count == u32::MAX {
        u32::MAX
    } else {
        first.saturating_add(count).saturating_sub(base).saturating_sub(host_first).clamp(1, levels - host_first)
    };
    w[4] = host_first;
    let clamp = f32::from_bits(w[clamp_at]);
    w[clamp_at] = (clamp - base as f32).max(0.0).to_bits();
    true
}

/// A host slot behind the title slot `slot` is made from a view of mip
/// handle `handle` (`crate::descriptor::host` `HostHeap::mirror`): the
/// slot is made again when the handle's texture changes ([`due`]).
pub(crate) fn slot_written(handle: u64, slot: u64) {
    if slot != 0 {
        with_registry(|r| r.slots.entry(handle).or_default().insert(slot));
    }
}

/// The mip host textures alive and their bytes on the card. A texture only a descriptor slot still shows is not among
/// them (its [`Hosted`] is gone, the slot holds the resource): `crate::host` `owners`.
pub(crate) fn alive_now() -> [u64; 2] {
    std::array::from_fn(|i| ALIVE[i].load(Relaxed))
}

/// The mip handle `handle` was released (`crate::mips`): its entry
/// leaves, and those waiting behind it. The slots that show its texture
/// keep it until they are made again (module comment).
pub(crate) fn handle_released(handle: u64) {
    add(HANDLE_RELEASES, 1);
    with_registry(|r| {
        r.entries.remove(&handle);
        r.waiting.remove(&handle);
        r.slots.remove(&handle);
        r.holding.remove(&handle);
    });
}

/// The mip handle `handle` (`crate::mips`) shows `hosted`, of `shape`, of
/// description `key` from title level `first` on, from now on (its
/// exchange, queued behind the texture's copies under the ops queue's
/// lock). `hosted` may be the entry of other handles already, or one that
/// left the registry and is kept (`crate::mips`, the kept textures).
///
/// A texture no drain has sent ([`Hosted::set_sent`]) does not replace an
/// entry: it waits behind it, and makings go on showing the entry's
/// texture, whose copies are ahead of every list sent from here on, until
/// the drain that sends the new texture's copies makes it the entry
/// ([`handle_sent`]). A texture already sent (a kept one drained before)
/// replaces the entry at once, and those waiting before it are passed over;
/// so does any texture at a handle with no entry yet (its first).
pub(crate) fn handle_shows(handle: u64, key: [u32; 14], _first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>) {
    with_registry(|r| {
        let entry = Entry { key, shape, hosted, previous: None };
        if entry.hosted.sent.load(Relaxed) == 0 && r.entries.contains_key(&handle) {
            r.waiting.entry(handle).or_default().push(entry);
            add(HANDLE_WAITED, 1);
            return;
        }
        if let Some(passed) = r.waiting.remove(&handle) {
            add(HANDLE_PASSED, passed.len() as u64);
        }
        replace(r, handle, entry);
    });
}

/// `entry` is `handle`'s from now on; the texture it replaces is kept as
/// its previous one while the new one may be read before its copy.
///
/// The handle's slots are made again at the first drain that finds the new
/// texture safe to show ([`due`]), at once if it is already (a kept texture
/// drained long ago).
fn replace(r: &mut Registry, handle: u64, mut entry: Entry) {
    if let Some(old) = r.entries.remove(&handle) {
        // The texture slots show now: the old entry's, or what it held on to.
        entry.previous = if Arc::ptr_eq(&old.hosted, &entry.hosted) || !old.hosted.copied_before_any_reader() {
            old.previous
        } else {
            Some((old.shape, old.hosted))
        };
    }
    r.holding.insert(handle);
    r.entries.insert(handle, entry);
}

/// A drain sent `hosted`'s copies ahead of its submission's lists
/// (`crate::host` `mips_queue`, after [`Hosted::set_sent`]): if it waits
/// behind the handle's entry ([`handle_shows`]), it is the entry from now
/// on, and those that waited before it, exchanged earlier and never shown,
/// are passed over. One that waits behind it stays, for the drain that
/// sends it.
pub(crate) fn handle_sent(handle: u64, hosted: &Arc<Hosted>) {
    with_registry(|r| {
        let Some(waiting) = r.waiting.get_mut(&handle) else { return };
        let Some(at) = waiting.iter().position(|e| Arc::ptr_eq(&e.hosted, hosted)) else { return };
        let mut ahead: Vec<Entry> = waiting.drain(..=at).collect();
        if waiting.is_empty() {
            r.waiting.remove(&handle);
        }
        let Some(entry) = ahead.pop() else { return };
        add(HANDLE_PASSED, ahead.len() as u64);
        // (The handle's entry leaves only at its release, which takes those
        // waiting with it.)
        if r.entries.contains_key(&handle) {
            replace(r, handle, entry);
            add(HANDLE_SENT, 1);
        }
    });
}

/// At each drain: the handles whose texture every list that can read a
/// slot is now ordered after drop the texture they held on to, and the
/// title slots their views were written in, to be made again now.
pub(crate) fn due() -> Vec<u64> {
    with_registry(|r| {
        if r.holding.is_empty() {
            return Vec::new();
        }
        let mut slots = Vec::new();
        let Registry { entries, slots: by_handle, holding, .. } = r;
        holding.retain(|handle| {
            let Some(e) = entries.get_mut(handle) else { return false };
            if !e.hosted.copied_before_any_reader() {
                return true;
            }
            e.previous = None;
            if let Some(s) = by_handle.get(handle) {
                slots.extend(s.iter().copied());
            }
            false
        });
        add(SLOTS_REMADE, slots.len() as u64);
        slots
    })
}

/// A cut of upload memory. The COM reference alone does not keep a pooled
/// range reserved: both CPU readers and the recorded GPU copies must retain
/// the piece until they are done.
pub(crate) struct UploadCut {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) data: *mut u8,
    pub(crate) piece: Option<Arc<crate::pool::StagingPiece>>,
}

/// Opt-in until private memory and streaming latency are measured.
pub(crate) fn mip_staging_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MIPS_STAGING_POOL").is_some_and(|v| v == "1"))
}

// Cumulative allocation counts/bytes and timing, not physical memory saved.
static MIP_POOL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static MIP_UPLOAD_OVERWRITE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static MIP_UPLOAD_REFS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static MIP_ZERO_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// Separate qualification from ordinary texture staging. The mip caller
/// proves full active-row coverage and publishes only successful detiles.
pub(crate) fn mip_staging_no_zero() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    mip_staging_on() && *ON.get_or_init(|| crate::switch::on("VICTORY_MIPS_STAGING_NO_ZERO"))
}

/// `len` bytes of upload memory, with no mip/registry/ops lock held. A
/// refusal (including a smaller configured pool block) leaves the original
/// arena/own-buffer path available. Never skip a texture to save memory.
pub(crate) fn upload_memory(len: u64, leave: bool) -> Option<UploadCut> {
    if mip_staging_on() && (1..=OWN_UPLOAD).contains(&len) {
        let began = std::time::Instant::now();
        let pooled = crate::host::host().and_then(|host| crate::pool::staging(host, len, false, leave));
        let us = began.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        MIP_POOL[3].fetch_add(us, Relaxed);
        MIP_POOL[4].fetch_max(us, Relaxed);
        if let Some((piece, buffer, offset, data, again)) = pooled {
            MIP_POOL[0].fetch_add(1, Relaxed);
            MIP_POOL[1].fetch_add(len.next_multiple_of(PLACEMENT), Relaxed);
            if leave && again { MIP_ZERO_SKIPPED.fetch_add(len.next_multiple_of(PLACEMENT), Relaxed); }
            return Some(UploadCut { buffer, offset, data, piece: Some(Arc::new(piece)) });
        }
        MIP_POOL[2].fetch_add(1, Relaxed);
    }
    let (buffer, offset, data) = upload_then(len, |_, cut| cut)?;
    Some(UploadCut { buffer, offset, data, piece: None })
}

/// A batch of piece references was handed to the existing GPU retirement
/// boundary. This is not a count of blocks freed or bytes reclaimed.
pub(crate) fn mip_pool_retired(pieces: usize) {
    MIP_POOL[5].fetch_add(pieces as u64, Relaxed);
    MIP_POOL[6].fetch_add(1, Relaxed);
}

/// Count COM references at the drain, not unique resources across drains
/// or bytes freed. Called only by the opt-in resource deduplication path.
pub(crate) fn mip_upload_refs(before: usize, after: usize) {
    MIP_UPLOAD_REFS[0].fetch_add(before as u64, Relaxed);
    MIP_UPLOAD_REFS[1].fetch_add(after as u64, Relaxed);
}

/// Whole subresource copies considered and actually left out at recording.
pub(crate) fn mip_upload_overwrite_counts(checked: usize, omitted: usize) {
    MIP_UPLOAD_OVERWRITE[0].fetch_add(checked as u64, Relaxed);
    MIP_UPLOAD_OVERWRITE[1].fetch_add(omitted as u64, Relaxed);
}

pub(crate) fn mip_pool_line() {
    if mip_staging_on() {
        let c: [u64; 7] = std::array::from_fn(|i| MIP_POOL[i].load(Relaxed));
        tracing::info!(pooled_uploads = c[0], pooled_rounded_bytes = c[1], fallback_attempts = c[2],
            allocation_us_total = c[3], allocation_us_max = c[4], gpu_piece_refs_retired = c[5],
            gpu_retirement_batches = c[6], zero_bytes_skipped = MIP_ZERO_SKIPPED.load(Relaxed),
            "mip staging pool (cumulative logical counts, not OS reclaim)");
    }
    let before = MIP_UPLOAD_REFS[0].load(Relaxed);
    if before != 0 {
        tracing::info!(upload_refs_before = before, upload_refs_retired = MIP_UPLOAD_REFS[1].load(Relaxed),
            "mip upload retirement (cumulative COM references, not reclaimed bytes)");
    }
    let checked = MIP_UPLOAD_OVERWRITE[0].load(Relaxed);
    if checked != 0 {
        tracing::info!(checked, omitted = MIP_UPLOAD_OVERWRITE[1].load(Relaxed),
            "mip upload overwrite VICTORY_MIP_UPLOAD_OVERWRITE (cumulative whole subresource copy recordings, not GPU timing)");
    }
}

struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    used: u64,
}

#[derive(Default)]
struct Queue {
    arena: Option<Arena>,
}
// SAFETY: D3D12 objects are free-threaded; the arena's mapping is written
// only by the thread that cut the piece.
unsafe impl Send for Queue {}

/// Upload memory a cut lacks ([`Queue::cut`]): a buffer of its own of
/// that many bytes, or a new arena.
enum Want {
    Own(u64),
    Arena,
}

/// Upload memory made for a [`Want`], with no lock held ([`make_upload`]).
enum Made {
    Own(ID3D12Resource, *mut u8),
    Arena(Arena),
}

/// A cut of upload memory: the buffer, the offset in it, where the CPU
/// writes the bytes.
type Cut = (ID3D12Resource, u64, *mut u8);

/// The upload memory `want` asks for. Called with no lock held: a creation
/// is a driver call.
fn make_upload(want: Want) -> Option<Made> {
    let host = crate::host::host()?;
    Some(match want {
        Want::Own(len) => {
            let (buffer, data) = host.upload_buffer(len)?;
            Made::Own(buffer, data)
        }
        Want::Arena => {
            let (buffer, data) = host.upload_buffer(ARENA)?;
            crate::host::name(&buffer, || "mips' upload memory".into());
            Made::Arena(Arena { buffer, data, used: 0 })
        }
    })
}

impl Queue {
    /// `len` bytes of upload memory on [`PLACEMENT`], cut from the arena, or
    /// what must be made first. `made`, memory made for an earlier `Want` of
    /// the same `len`: a buffer of its own is taken; an arena replaces the
    /// current one only if that still lacks room. What is not used any more
    /// (the made arena, or the one it replaced) is handed back, to be let go
    /// after the lock: an upload cut from it holds its buffer.
    fn cut(&mut self, len: u64, made: Option<Made>) -> Result<(Cut, Option<Made>), Want> {
        if len > OWN_UPLOAD {
            return match made {
                Some(Made::Own(buffer, data)) => Ok(((buffer, 0, data), None)),
                _ => Err(Want::Own(len)),
            };
        }
        let len = len.next_multiple_of(PLACEMENT);
        let spare = if self.arena.as_ref().is_none_or(|a| a.used + len > ARENA) {
            match made {
                Some(Made::Arena(a)) => self.arena.replace(a).map(Made::Arena),
                _ => return Err(Want::Arena),
            }
        } else {
            made
        };
        let a = self.arena.as_mut().ok_or(Want::Arena)?;
        let at = a.used;
        a.used += len;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Ok(((a.buffer.clone(), at, unsafe { a.data.add(at as usize) }), spare))
    }
}

/// `len` bytes of upload memory cut under `QUEUE`, and `then` run on the
/// queue with the cut in the same lock section.
///
/// `QUEUE` protects the queue only: memory to be made (a new arena, or a
/// buffer of its own over [`OWN_UPLOAD`]) is made with the lock let go
/// ([`make_upload`]), so that the drains are not held up by a creation;
/// then the lock is taken again and the cut made with the new memory, which
/// replaces the arena only if it still lacks room (another cut may have
/// made one meanwhile; the spare is let go after the lock).
fn upload_then<R>(len: u64, then: impl FnOnce(&mut Queue, Cut) -> R) -> Option<R> {
    let want = {
        let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let q = g.get_or_insert_with(Queue::default);
        match q.cut(len, None) {
            Ok((cut, _)) => return Some(then(q, cut)),
            Err(want) => want,
        }
    };
    // VICTORY_UPLOAD_SINGLEFLIGHT=1 (off, live under AB): only arena misses
    // serialize creation. Recheck under QUEUE after obtaining the gate;
    // neither ordinary cuts nor own-buffer creations take it. QUEUE is
    // never held while waiting for the gate or calling the driver.
    let creation = if matches!(want, Want::Arena) && crate::asked_for!("VICTORY_UPLOAD_SINGLEFLIGHT") {
        #[cfg(feature = "diagnostics")]
        let before = std::time::Instant::now();
        let guard = CREATE_ARENA.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        {
            let us = before.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            add(ARENA_GATE, 1);
            add(ARENA_WAIT_US, us);
            COUNT[ARENA_WAIT_MAX].fetch_max(us, Relaxed);
        }
        let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let q = g.get_or_insert_with(Queue::default);
        if let Ok((cut, _)) = q.cut(len, None) {
            #[cfg(feature = "diagnostics")]
            add(ARENA_AVOIDED, 1);
            return Some(then(q, cut));
        }
        drop(g);
        Some(guard)
    } else {
        None
    };
    #[cfg(feature = "diagnostics")]
    let arena = matches!(want, Want::Arena);
    let made = make_upload(want)?;
    #[cfg(feature = "diagnostics")]
    if arena {
        add(ARENA_MADE, 1);
    }
    let mut g = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let q = g.get_or_insert_with(Queue::default);
    let (cut, spare) = q.cut(len, Some(made)).ok()?;
    drop(creation);
    let r = then(q, cut);
    drop(g);
    drop(spare);
    Some(r)
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);
static CREATE_ARENA: Mutex<()> = Mutex::new(());

// Counts since the start.
const LOOKUP_NULL: usize = 0;
const CLAMPED: usize = 1;
const HANDLE_RELEASES: usize = 2;
const HANDLE_WAITED: usize = 3;
const HANDLE_PASSED: usize = 4;
const HANDLE_SENT: usize = 5;
const SLOTS_REMADE: usize = 6;
#[cfg(feature = "diagnostics")]
const ARENA_GATE: usize = 7;
#[cfg(feature = "diagnostics")]
const ARENA_WAIT_US: usize = 8;
#[cfg(feature = "diagnostics")]
const ARENA_WAIT_MAX: usize = 9;
#[cfg(feature = "diagnostics")]
const ARENA_AVOIDED: usize = 10;
#[cfg(feature = "diagnostics")]
const ARENA_MADE: usize = 11;
const COUNTS: usize = 12;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

fn add(i: usize, n: u64) {
    COUNT[i].fetch_add(n, Relaxed);
}

/// The registry's part of the mip handles' line (`crate::mips::line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line() -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let (entries, waiting, holding) =
        with_registry(|r| (r.entries.len(), r.waiting.values().map(Vec::len).sum::<usize>(), r.holding.len()));
    let early = *EARLY_BUDGET.0.lock().unwrap_or_else(|e| e.into_inner());
    format!(
        "host textures alive {} ({} MB), made {}, retired {}, not made {}; entries {entries}, waiting for a drain \
         {waiting}, holding a previous texture {holding}; since the start: views read null {}, clamped to the levels \
         held {}, released {}, exchanges that waited {}, passed over {}, sent {}, slots made again {}; early made {}, \
         reserved {} textures ({} bytes), maker-lock waits {} ({} ns total, {} ns max); \
         upload arenas made {}, gate visits {}, avoided {}, gate wait {} us total, {} us max",
        ALIVE[0].load(Relaxed),
        ALIVE[1].load(Relaxed) >> 20,
        MADE.load(Relaxed),
        RETIRED.load(Relaxed),
        NOT_MADE.load(Relaxed),
        c[LOOKUP_NULL],
        c[CLAMPED],
        c[HANDLE_RELEASES],
        c[HANDLE_WAITED],
        c[HANDLE_PASSED],
        c[HANDLE_SENT],
        c[SLOTS_REMADE],
        EARLY_MADE.load(Relaxed),
        early.0,
        early.1,
        EARLY_WAIT[0].load(Relaxed),
        EARLY_WAIT[1].load(Relaxed),
        EARLY_WAIT[2].load(Relaxed),
        c[ARENA_MADE],
        c[ARENA_GATE],
        c[ARENA_AVOIDED],
        c[ARENA_WAIT_US],
        c[ARENA_WAIT_MAX],
    )
}

#[cfg(test)]
mod early_budget_tests {
    use super::{EARLY_BYTES, EARLY_COUNT, EarlyBudget};

    #[test]
    fn early_budget_counts_pending_creation_and_releases_on_abandonment() {
        let budget = EarlyBudget::new();
        assert!(budget.reserve(0).is_none());
        assert!(budget.reserve(u64::MAX).is_none());
        let all = budget.reserve(EARLY_BYTES).expect("one complete byte allowance");
        assert!(budget.reserve(1).is_none());
        drop(all);
        let leases: Vec<_> = (0..EARLY_COUNT).map(|_| budget.reserve(1).unwrap()).collect();
        assert!(budget.reserve(1).is_none());
        drop(leases);
        assert_eq!(*budget.0.lock().unwrap(), (0, 0));
        assert!(budget.reserve(EARLY_BYTES).is_some());
    }

    #[test]
    fn a_draining_lease_frees_exactly_its_own_bytes() {
        let budget = EarlyBudget::new();
        let first = budget.reserve(EARLY_BYTES / 4).unwrap();
        let second = budget.reserve(EARLY_BYTES * 3 / 4).unwrap();
        assert!(budget.reserve(1).is_none());
        std::thread::scope(|scope| {
            scope.spawn(move || drop(first)).join().unwrap();
        });
        assert_eq!(*budget.0.lock().unwrap(), (1, EARLY_BYTES * 3 / 4));
        assert!(budget.reserve(EARLY_BYTES / 4).is_some());
        drop(second);
        assert_eq!(*budget.0.lock().unwrap(), (0, 0));
    }

    #[test]
    fn early_texture_is_invisible_to_the_store_until_normal_demand() {
        use super::{EarlyState, Hosted, SHADER_READ};
        use std::sync::{Mutex, OnceLock, atomic::{AtomicBool, AtomicU64}};
        use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_11_0, Direct3D12::*, Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC}};
        let Ok(adapter) = crate::host::warp_adapter() else { return };
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: create test-owned WARP objects using complete descriptions.
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }.unwrap();
        let device = device.unwrap();
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 4,
            Height: 4,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and a test-owned output pointer.
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut texture) }.unwrap();
        let texture = texture.unwrap();
        // SAFETY: plain query of the live device and resource description.
        let bytes = unsafe { device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes };
        let mut hosted = Hosted {
            desc,
            title: [0; 14],
            made: OnceLock::new(),
            early: Mutex::new(EarlyState { pending: Some((texture, bytes)), lease: None }),
            early_queued: AtomicBool::new(true),
            ready: AtomicBool::new(false),
            sent: AtomicU64::new(0),
            rest: SHADER_READ,
        };
        // Store::release uses bytes() to decide if the texture may be kept.
        assert!(hosted.bytes().is_none());
        assert!(hosted.made().is_none());
        assert!(!hosted.unmade());
        assert!(hosted.texture_demand(true).is_some());
        assert_eq!(hosted.bytes(), Some(bytes));
        assert!(!hosted.ready());
        // This fixture did not increment production ALIVE counters, so take
        // its resource out before Hosted's normal accounting/retirement drop.
        drop(hosted.made.take());
    }
}

#[cfg(test)]
mod level_view_tests {
    use super::{aligned_base, from_level, make_shape, make_shape_with};

    #[test]
    fn bc_base_omits_only_unheld_mips_at_exact_scale() {
        assert_eq!(aligned_base(256, 256, 4, 8), 6);
        assert_eq!(aligned_base(256, 16, 4, 4), 2);
        assert_eq!(aligned_base(36, 36, 4, 4), 0);
        assert_eq!(aligned_base(6, 6, 4, 40), 0);
        assert_eq!(aligned_base(96, 48, 4, 5), 2);
    }

    #[test]
    fn bc_shape_preserves_held_mip_dimensions_and_srv_range() {
        let mut key = [0u32; 14];
        key[0] = 3; // 2D
        key[4] = 256;
        key[6] = 256;
        key[7] = 6 | (9 << 16); // six array slices, nine levels
        key[8] = 71; // BC1 UNORM
        key[9] = 1;
        key[11] = 1;
        let old = make_shape_with(&key, 8, || false, false).expect("valid BC layout");
        let new = make_shape_with(&key, 8, || false, true).expect("valid BC layout");
        let unaligned = make_shape_with(&key, 8, || true, true).expect("valid BC layout");
        assert_eq!((old.base, new.base, unaligned.base), (0, 6, 8));
        assert_eq!((new.held, new.levels), (8, 3));
        assert_eq!((new.desc[4], new.desc[6], new.desc[7] & 0xffff), (4, 4, 6));
        assert_eq!(old.desc[4] >> old.held, new.desc[4] >> (new.held - new.base));
        let mut view = [0u32; 10];
        view[1] = 5; // 2D array
        view[4] = 0;
        view[5] = 9;
        let mut other = view;
        assert!(from_level(&mut view, old.base, old.held, old.levels));
        assert!(from_level(&mut other, new.base, new.held, new.levels));
        assert_eq!(view[4] + old.base, other[4] + new.base);
        assert_eq!(view[5], other[5]);
    }

    #[test]
    fn bc_rebased_held_subresources_have_identical_warp_footprints() {
        use super::*;
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        for (width, height, held, mips) in [(256, 16, 4, 9), (256, 256, 7, 9), (96, 48, 4, 7)] {
            for format in [71, 77, 83, 98] {
                let mut key = [0u32; 14];
                key[0] = 3;
                key[4] = width;
                key[6] = height;
                key[7] = 6 | (mips << 16);
                key[8] = format;
                key[9] = 1;
                key[11] = 1;
                let old = make_shape_with(&key, held, || false, false).unwrap();
                let new = make_shape_with(&key, held, || false, true).unwrap();
                assert!(new.base > old.base);
                let footprint = |shape: &Shape, level, slice| {
                    let desc = crate::resource::placed_host_desc(&shape.desc).unwrap();
                    let sub = slice * shape.levels + level - shape.base;
                    let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                    let (mut rows, mut row_bytes, mut bytes) = (0, 0, 0);
                    // SAFETY: one valid subresource, sized local outputs.
                    unsafe { device.GetCopyableFootprints(&desc, sub, 1, 0, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes)) };
                    assert!(bytes != u64::MAX && bytes > 0);
                    (f.Footprint.Format.0, f.Footprint.Width, f.Footprint.Height,
                        f.Footprint.Depth, f.Footprint.RowPitch, rows, row_bytes, bytes)
                };
                for slice in 0..6 {
                    for level in held..mips {
                        assert_eq!(footprint(&old, level, slice), footprint(&new, level, slice));
                    }
                }
            }
        }
    }

    #[test]
    fn streamed_volume_rebases_depth_but_array_keeps_its_slice_count() {
        // ResourceDesc: dimension word 0, width words 4-5, height word 6,
        // depth/array size low half of word 7, mip count high half of word 7,
        // DXGI format word 8, sample count word 9, linear layout word 11.
        // This uses the actual make_shape -> placed_desc_from path, without
        // a title image, GPU device, or host allocation.
        let mut key = [0u32; 14];
        key[0] = 4; // D3D12_RESOURCE_DIMENSION_TEXTURE3D
        key[4] = 16;
        key[6] = 8;
        key[7] = 8 | (5 << 16); // depth 8, five mips
        key[8] = 26; // DXGI_FORMAT_R11G11B10_FLOAT (uncompressed)
        key[9] = 1; // one sample
        key[11] = 1; // linear layout
        let volume = make_shape(&key, 2).expect("valid synthetic 3D layout");
        assert_eq!((volume.base, volume.held, volume.levels), (2, 2, 3));
        assert_eq!((volume.desc[4], volume.desc[6]), (4, 2));
        assert_eq!((volume.desc[7] & 0xffff, volume.desc[7] >> 16), (2, 3));

        // A 2D array uses the same low 16 bits as an array count, which
        // must not be halved when its mip resolution is reduced.
        key[0] = 3; // D3D12_RESOURCE_DIMENSION_TEXTURE2D
        let array = make_shape(&key, 2).expect("valid synthetic 2D-array layout");
        assert_eq!((array.base, array.held, array.levels), (2, 2, 3));
        assert_eq!((array.desc[4], array.desc[6]), (4, 2));
        assert_eq!((array.desc[7] & 0xffff, array.desc[7] >> 16), (8, 3));
    }

    #[test]
    fn streamed_2d_view_remaps_level_bounds_and_only_2d_clamp() {
        // D3D12 SRV dimension 4 (Texture2D): MostDetailedMip=4,
        // MipLevels=5, ResourceMinLODClamp=7, NOT word 9.
        let mut view = [0u32; 10];
        view[1] = 4;
        view[4] = 0;
        view[5] = u32::MAX; // all remaining levels stays unbounded
        view[7] = 0.25f32.to_bits();
        view[9] = 7.5f32.to_bits(); // sentinel: a 2D-array clamp must not change
        assert!(from_level(&mut view, 1, 2, 3));
        assert_eq!(view[4], 1); // max(first, held) - base
        assert_eq!(view[5], u32::MAX);
        assert_eq!(f32::from_bits(view[7]), 0.0); // saturates at zero
        assert_eq!(view[9], 7.5f32.to_bits());

        // Finite ranges cannot cross the host texture's last level.
        view[4] = 99;
        view[5] = 99;
        view[7] = 4.0f32.to_bits();
        assert!(from_level(&mut view, 1, 2, 3));
        assert_eq!(view[4], 2);
        assert_eq!(view[5], 1);
        assert_eq!(f32::from_bits(view[7]), 3.0);
    }

    #[test]
    fn streamed_2d_array_view_remaps_finite_range_and_only_array_clamp() {
        // D3D12 SRV dimension 5 (Texture2DArray): clamp is word 9;
        // words 6-8 hold the array's slice/size/plane fields, unchanged.
        let mut view = [0u32; 10];
        view[1] = 5;
        view[4] = 1;
        view[5] = 5;
        view[6] = 2; // FirstArraySlice
        view[7] = 9; // ArraySize
        view[8] = 1; // PlaneSlice
        view[9] = 2.5f32.to_bits();
        assert!(from_level(&mut view, 2, 3, 4));
        assert_eq!(view[4], 1);
        assert_eq!(view[5], 3);
        assert_eq!((view[6], view[7], view[8]), (2, 9, 1));
        assert_eq!(f32::from_bits(view[9]), 0.5);

        // Zero advertised host levels is treated as one; a zero-sized
        // guest mip range is clamped to one instead of underflowing.
        view[4] = 0;
        view[5] = 0;
        view[9] = 0.0f32.to_bits();
        assert!(from_level(&mut view, 4, 7, 0));
        assert_eq!(view[4], 0);
        assert_eq!(view[5], 1);
        assert_eq!(view[9], 0.0f32.to_bits());
    }

    #[test]
    fn streamed_3d_view_remaps_mips_and_only_3d_clamp() {
        // D3D12 SRV dimension 8 (Texture3D): MinLODClamp is word 6;
        // words 7 and 9 are not fields of its Texture3D SRV description.
        let mut view = [0u32; 10];
        view[1] = 8;
        view[4] = 1;
        view[5] = 5;
        view[6] = 2.5f32.to_bits();
        view[7] = 7.0f32.to_bits();
        view[9] = 9.0f32.to_bits();
        assert!(from_level(&mut view, 2, 3, 4));
        assert_eq!(view[4], 1); // max(1, held=3) - base=2
        assert_eq!(view[5], 3); // finite guest levels, within host bounds
        assert_eq!(f32::from_bits(view[6]), 0.5);
        assert_eq!(view[7], 7.0f32.to_bits());
        assert_eq!(view[9], 9.0f32.to_bits());

        // Hold only the final available mip: never address past that level.
        view[4] = 99;
        view[5] = 4;
        view[6] = 0.5f32.to_bits();
        assert!(from_level(&mut view, 2, 3, 4));
        assert_eq!(view[4], 3);
        assert_eq!(view[5], 1);
        assert_eq!(view[6], 0.0f32.to_bits());
    }

    #[test]
    fn unsupported_view_dimension_fails_without_mutating_words() {
        for dimension in [0, 1, 6, 7, 11, u32::MAX] {
            let mut view = [0xDEAD_BEEFu32; 10];
            view[1] = dimension;
            let original = view;
            assert!(!from_level(&mut view, 2, 3, 4));
            assert_eq!(view, original, "dimension {dimension}");
        }
    }
}
