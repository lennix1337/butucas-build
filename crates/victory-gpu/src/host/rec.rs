//! A host list's D3D12 list, with barrier calls joined
//! (`VICTORY_JOIN_BARRIERS=1`; off by default; A/B-able with
//! `VICTORY_AB=<s>,VICTORY_JOIN_BARRIERS`).
//!
//! The state changes the host asks for (`crate::list::ensure_state`, the
//! aliasing before a texture's first upload) and the title's own barriers
//! wait here instead of going to the list at once; they go, in the order
//! they were asked for, in one call, at the next use of the list for
//! anything else. Every use goes through [`Rec`]'s `Deref`, so nothing is
//! recorded before a barrier asked for earlier. In a replay of capture
//! replay5 joining the calls that had no work between them saved 2.4 ms of
//! 79.5 (2,490 calls joined, 1,619 of them a texture's state change after
//! its upload followed by the next texture's aliasing).
//!
//! Commands that only set state (pipeline, root arguments, heaps, targets,
//! viewports) do nothing on the card, so [`Rec`] has methods of its own for
//! them that leave what is held where it is, and two changes of one
//! resource with no work between are made one, or none ([`join`]). In the
//! street frame of 19/12 that is 1,008 calls of 3,924 (two title frames).

use std::sync::Mutex;
use windows::core::{Interface, Param};
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering::{AcqRel, Acquire, Relaxed, Release}};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;

/// Where a pass of ours that records into a title's list, or into one of a
/// test's, asks for its barriers and records its work.
pub(crate) trait Waits {
    /// Records `barriers`, or holds them for the next work ([`Rec`]).
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    unsafe fn waits(&self, barriers: &[D3D12_RESOURCE_BARRIER]);
    /// The list to record work into, with every barrier asked for before it.
    fn works(&self) -> &ID3D12GraphicsCommandList;
}

impl Waits for Rec {
    unsafe fn waits(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        // SAFETY: the caller's.
        unsafe { self.barriers(barriers) };
    }

    fn works(&self) -> &ID3D12GraphicsCommandList {
        self
    }
}

impl Waits for ID3D12GraphicsCommandList {
    unsafe fn waits(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        // SAFETY: the caller's.
        unsafe { self.ResourceBarrier(barriers) };
    }

    fn works(&self) -> &ID3D12GraphicsCommandList {
        self
    }
}

/// Whether barriers are held now (`VICTORY_JOIN_BARRIERS=1`, or its phase
/// of `VICTORY_AB`).
pub(crate) fn on() -> bool {
    crate::toggled_off!("VICTORY_JOIN_BARRIERS")
}

/// Barriers held. Their resources are borrowed: the list's states hold the
/// textures (`HostList::transition`), and the title's barriers name what
/// the title keeps alive until the list has run. The table arena is held
/// without a reference of ours (`HostList::arena_common`): it is never
/// released, and must not be while a list can hold a barrier of it.
struct Held(Vec<D3D12_RESOURCE_BARRIER>);

// SAFETY: borrowed interface pointers of free-threaded objects.
unsafe impl Send for Held {}

/// Since the last frame-rate line: barrier calls asked for while held, and
/// calls made of them.
struct RecStats {
    asked: crate::sharded::Counter,
    made: crate::sharded::Counter,
}

static STATS: RecStats = RecStats { asked: crate::sharded::Counter::new(), made: crate::sharded::Counter::new() };

/// One D3D12 list of a host list: the first, or one a cut added.
struct Part {
    list: ID3D12GraphicsCommandList,
    /// The list and the allocator of its recording ([`super::allocators`]).
    pooled: std::sync::Arc<super::allocators::Pooled>,
    /// The list as an enhanced barrier list, if the device has them
    /// ([`Rec::buffer_barriers`]).
    enhanced: std::sync::OnceLock<Option<ID3D12GraphicsCommandList7>>,
    // A depth-bounds interface is independent of enhanced-barrier support.
    depth_bounds: std::sync::OnceLock<Option<ID3D12GraphicsCommandList1>>,
    // Mesh dispatch does not require enhanced barriers.
    mesh: std::sync::OnceLock<Option<ID3D12GraphicsCommandList6>>,
}

// SAFETY: free-threaded D3D12 objects; a list is recorded by one thread at a time.
unsafe impl Send for Part {}
// SAFETY: as above.
unsafe impl Sync for Part {}

impl Part {
    fn new(pooled: std::sync::Arc<super::allocators::Pooled>) -> Self {
        Self {
            list: pooled.list().clone(),
            pooled,
            enhanced: std::sync::OnceLock::new(),
            depth_bounds: std::sync::OnceLock::new(),
            mesh: std::sync::OnceLock::new(),
        }
    }
}

/// Parts of cuts given back by [`Rec::recycle`], for the next cut: a list is not made at every one.
#[allow(clippy::vec_box)] // (a part keeps its address while a list holds it)
static SPARE: Mutex<Vec<Box<Part>>> = Mutex::new(Vec::new());

pub(crate) struct Rec {
    first: Part,
    /// The part being recorded: null for `first`, else one of `more`.
    cur: AtomicPtr<Part>,
    /// The parts cuts added ([`Rec::cut`]), in the order they are sent after `first`: for each cut the run's
    /// compute list, then the list its draws go on in.
    #[allow(clippy::vec_box)] // (`cur` and `compute` point into the boxes)
    more: Mutex<Vec<Box<Part>>>,
    /// The compute list open beside `cur`, one of `more`; null with no run open.
    compute: AtomicPtr<Part>,
    /// With a run open (`front_open`), the part recorded before it (null: `first`), left open until the run ends
    /// for the passes of ours that go ahead of the run ([`Rec::run_front`]).
    front: AtomicPtr<Part>,
    front_open: AtomicBool,
    /// Something that works, or a barrier, was recorded since [`Rec::settle`].
    worked: AtomicBool,
    any: AtomicBool,
    /// A wait for every earlier shader write was recorded and nothing but
    /// barriers has been recorded since ([`Rec::waited`], [`Rec::quiet`]).
    quiet: AtomicBool,
    /// The last thing recorded but barriers is a clamp of indirect
    /// arguments ([`Rec::clamped`], `VICTORY_BARRIER_PRECISE`).
    clamped: AtomicBool,
    held: Mutex<Held>,
}

impl Rec {
    pub(crate) fn new(pooled: super::allocators::Pooled) -> Self {
        Self {
            first: Part::new(std::sync::Arc::new(pooled)),
            cur: AtomicPtr::new(std::ptr::null_mut()),
            more: Mutex::new(Vec::new()),
            compute: AtomicPtr::new(std::ptr::null_mut()),
            front: AtomicPtr::new(std::ptr::null_mut()),
            front_open: AtomicBool::new(false),
            worked: AtomicBool::new(false),
            any: AtomicBool::new(false),
            quiet: AtomicBool::new(false),
            clamped: AtomicBool::new(false),
            held: Mutex::new(Held(Vec::new())),
        }
    }

    #[inline]
    fn part(&self) -> &Part {
        // SAFETY: null or a box of `more`, which only `recycle` takes out, when nothing records.
        unsafe { self.cur.load(Acquire).as_ref() }.unwrap_or(&self.first)
    }

    #[inline]
    fn work(&self) {
        if !self.worked.load(Relaxed) {
            self.worked.store(true, Relaxed);
        }
    }

    /// Ends what was recorded so far as a list of its own and opens two: a compute list and, after it in the
    /// order they are sent, the list recording goes on in (`VICTORY_MESH_COMPUTE`, `super::mesh_compute`).
    /// The new list has no state: the caller sets it again (`crate::draw::State::replay`). A run open before is
    /// ended. The list so far stays open until this run ends ([`Rec::run_front`]). `None`, with nothing cut, if no
    /// list could be made.
    ///
    /// Thread: the one that records the host list, between two of its calls.
    pub(crate) fn cut(&self, device: &ID3D12Device) -> Option<&ID3D12GraphicsCommandList> {
        let spare = || {
            let taken = SPARE.lock().unwrap_or_else(|e| e.into_inner()).pop();
            match taken {
                Some(part) => Some(part),
                None => super::allocators::Pooled::new(device, D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .ok()
                    .map(|p| Box::new(Part::new(std::sync::Arc::new(p)))),
            }
        };
        let (compute, next) = (spare()?, spare()?);
        self.end_compute();
        // (What is held goes to the list up to here, which this also begins.)
        let _: &ID3D12GraphicsCommandList = self;
        self.front.store(self.cur.load(Acquire), Release);
        self.front_open.store(true, Release);
        compute.pooled.begin();
        next.pooled.begin();
        let mut more = self.more.lock().unwrap_or_else(|e| e.into_inner());
        let c = std::ptr::from_ref(&*compute).cast_mut();
        let n = std::ptr::from_ref(&*next).cast_mut();
        more.push(compute);
        more.push(next);
        drop(more);
        self.compute.store(c, Release);
        self.cur.store(n, Release);
        self.quiet.store(false, Relaxed);
        self.clamped.store(false, Relaxed);
        self.worked.store(false, Relaxed);
        self.compute_list()
    }

    /// The compute list of the run that is open.
    pub(crate) fn compute_list(&self) -> Option<&ID3D12GraphicsCommandList> {
        // SAFETY: as in `part`.
        unsafe { self.compute.load(Acquire).as_ref() }.map(|p| &p.list)
    }

    /// Ends the run that is open, if one is: the wait for its dispatches' writes, and its compute list and the list
    /// before them closed.
    pub(crate) fn end_compute(&self) {
        // SAFETY: as in `part`.
        let Some(part) = (unsafe { self.compute.swap(std::ptr::null_mut(), AcqRel).as_ref() }) else {
            return;
        };
        super::mesh_compute::uav_wait(&part.list);
        if let Err(e) = part.pooled.close() {
            super::fail(format_args!("a mesh compute list did not close ({e}): a command recorded into it was invalid"));
        }
        if self.front_open.swap(false, AcqRel)
            && let Err(e) = self.front_part().pooled.close()
        {
            super::fail(format_args!("a host command list did not close ({e}): a command recorded into it was invalid"));
        }
    }

    fn front_part(&self) -> &Part {
        // SAFETY: as in `part`.
        unsafe { self.front.load(Acquire).as_ref() }.unwrap_or(&self.first)
    }

    /// The list before the open run, where a pass of ours that only reads what was there before the run may be
    /// recorded, to go ahead of the run's dispatches and draws: `None` with no run open, or once anything but state
    /// and the run's own draws is recorded in it (or a barrier is held), after which the pass stays where it is.
    ///
    /// Thread: the one that records the host list.
    pub(crate) fn run_front(&self) -> Option<&ID3D12GraphicsCommandList> {
        if self.compute_list().is_none() || self.worked() || self.holds_barriers() || !self.front_open.load(Acquire) {
            return None;
        }
        Some(&self.front_part().list)
    }

    /// Whether work or a barrier was recorded since [`Rec::settle`] (every use but a state setting one).
    pub(crate) fn worked(&self) -> bool {
        self.worked.load(Relaxed)
    }

    /// A barrier or pipeline sync of the title's has passed, what the list records for it already recorded
    /// (`VICTORY_MESH_COMPUTE`): marked as work, so that the open run ends behind it. Also where nothing was
    /// recorded (a render target or depth becoming a shader resource, say): a later draw of the run may read, by a
    /// number from memory, what the draws before the barrier wrote. The runs that only this ends are counted
    /// (some would have ended anyway, or had no converted draw left: the count is an upper bound of what it costs).
    pub(crate) fn title_ordered(&self) {
        if self.compute_list().is_some() && !self.worked() && !self.holds_barriers() {
            super::mesh_compute::silent_end();
        }
        self.work();
    }

    /// What was recorded up to here is the run's own.
    pub(crate) fn settle(&self) {
        self.worked.store(false, Relaxed);
    }

    /// Whether barriers are held, not yet on the list.
    pub(crate) fn holds_barriers(&self) -> bool {
        self.any.load(Relaxed)
    }

    /// The first list, the one a submission sends ahead of [`Rec::rest`]. Every other use of a `Rec` is the part
    /// being recorded, which after a cut is not this one.
    pub(crate) fn head(&self) -> &ID3D12GraphicsCommandList {
        let _: &ID3D12GraphicsCommandList = self;
        &self.first.list
    }

    /// The lists cuts added, closed, in the order they are sent after the first.
    pub(crate) fn rest(&self) -> Vec<Option<ID3D12CommandList>> {
        let more = self.more.lock().unwrap_or_else(|e| e.into_inner());
        more.iter().map(|p| p.list.cast().ok()).collect()
    }

    /// Closes the list, with what is held recorded first. A list nothing was
    /// recorded into is begun first: it may be submitted as it is.
    pub(crate) fn close(&self) -> windows::core::Result<()> {
        self.end_compute();
        let _: &ID3D12GraphicsCommandList = self;
        self.part().pooled.close()
    }

    /// Only when the card is done with the list: it holds nothing from here
    /// on, and is begun by the next use of it.
    pub(crate) fn recycle(&self) {
        if self.any.load(Relaxed) {
            self.flush();
        }
        self.compute.store(std::ptr::null_mut(), Release);
        self.front.store(std::ptr::null_mut(), Release);
        self.front_open.store(false, Release);
        self.cur.store(std::ptr::null_mut(), Release);
        self.first.pooled.recycle();
        let mut more = self.more.lock().unwrap_or_else(|e| e.into_inner());
        if !more.is_empty() {
            let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
            for part in more.drain(..) {
                part.pooled.recycle();
                if spare.len() < 128 {
                    spare.push(part);
                }
            }
        }
    }

    /// The list for a thread of ours that records its last commands and
    /// closes it ([`super::allocators::Pooled::close`]); what is held goes
    /// first.
    pub(crate) fn pooled(&self) -> std::sync::Arc<super::allocators::Pooled> {
        let _: &ID3D12GraphicsCommandList = self;
        self.part().pooled.clone()
    }

    /// A clamp of indirect arguments was just recorded. Until anything
    /// else is, the next clamp reads what the first one waited for
    /// ([`Rec::after_clamp`]).
    pub(crate) fn clamped(&self) {
        self.clamped.store(true, Relaxed);
    }

    /// Whether the last thing recorded but barriers is a clamp: no work of
    /// the title between, so what a clamp reads is what the clamp before
    /// it read (its wait for every earlier shader write stands). Like
    /// [`Rec::quiet`], every use of the list but [`Rec::barriers`] ends it.
    pub(crate) fn after_clamp(&self) -> bool {
        self.clamped.load(Relaxed)
    }

    /// Raw COM pointer for read-only identity checks (never flushes barriers
    /// or mutates `quiet`): of the first part, which names the list whatever cuts it had.
    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        windows::core::Interface::as_raw(&self.first.list)
    }

    /// A wait for every earlier shader write was just asked for here
    /// ([`Rec::barriers`]). Until anything else is recorded, another is a
    /// wait for nothing.
    pub(crate) fn waited(&self) {
        self.quiet.store(true, Relaxed);
    }

    /// Whether the last wait for every earlier shader write ([`Rec::waited`])
    /// is the last thing recorded but barriers: no work between it and now,
    /// so a second wait here has nothing to wait for. Every use of the list
    /// that is not [`Rec::barriers`] goes through `Deref`, which ends this:
    /// a state it sets is no work, but is not told from one.
    pub(crate) fn quiet(&self) -> bool {
        self.quiet.load(Relaxed)
    }

    /// Records `barriers` now, or holds them for the next use of the list.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    pub(crate) unsafe fn barriers(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        if barriers.is_empty() {
            return;
        }
        self.work();
        self.part().pooled.begin();
        if !on() {
            // (What was held while it was on goes first.)
            if self.any.load(Relaxed) {
                self.flush();
            }
            // SAFETY: the caller's.
            unsafe { self.part().list.ResourceBarrier(barriers) };
            return;
        }
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        for barrier in barriers {
            // SAFETY: a plain copy of the description; nothing is released
            // through it (its pointers are borrowed, `ManuallyDrop`).
            let barrier = unsafe { std::ptr::read(barrier) };
            if let Err(barrier) = join(&mut held.0, barrier) {
                // Not one change with what is held: what is held goes first.
                // SAFETY: as in `flush`.
                unsafe { self.part().list.ResourceBarrier(&held.0) };
                held.0.clear();
                STATS.made.fetch_add(1, Relaxed);
                held.0.push(barrier);
            }
        }
        STATS.asked.fetch_add(1, Relaxed);
        self.any.store(true, Relaxed);
    }

    /// Records a barrier on each of `buffers` with the scopes `[sync before,
    /// sync after, access before, access after]` the title's buffer barrier
    /// had (`VICTORY_BARRIER_PRECISE`): an enhanced buffer barrier where the
    /// device has them, else an unordered access barrier on the resource.
    /// What is held goes first. This is no wait for every earlier shader
    /// write: [`Rec::quiet`] is left as it is.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list, live resources.
    pub(crate) unsafe fn buffer_barriers(&self, buffers: &[(&ID3D12Resource, [u32; 4])]) {
        if buffers.is_empty() {
            return;
        }
        self.work();
        self.part().pooled.begin();
        if self.any.load(Relaxed) {
            self.flush();
        }
        let enhanced = self.enhanced_list();
        // The barrier structures hold a reference each (`ManuallyDrop`),
        // released by hand after the call.
        if let Some(list) = enhanced {
            let all: Vec<D3D12_BUFFER_BARRIER> = buffers
                .iter()
                .map(|&(resource, [sb, sa, ab, aa])| D3D12_BUFFER_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC(sb as i32),
                    // (`VICTORY_MESH_COMPUTE`: what a mesh stage reads, a compute pass may read in its place.)
                    SyncAfter: if super::mesh_compute::on()
                        && sa as i32 & (D3D12_BARRIER_SYNC_DRAW.0 | D3D12_BARRIER_SYNC_VERTEX_SHADING.0) != 0
                    {
                        D3D12_BARRIER_SYNC(sa as i32 | D3D12_BARRIER_SYNC_COMPUTE_SHADING.0)
                    } else {
                        D3D12_BARRIER_SYNC(sa as i32)
                    },
                    AccessBefore: D3D12_BARRIER_ACCESS(ab as i32),
                    AccessAfter: D3D12_BARRIER_ACCESS(aa as i32),
                    pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                    Offset: 0,
                    Size: u64::MAX,
                })
                .collect();
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: all.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: all.as_ptr() },
            };
            // SAFETY: an open list; live buffers (the caller's).
            unsafe { list.Barrier(&[group]) };
            for barrier in all {
                drop(std::mem::ManuallyDrop::into_inner(barrier.pResource));
            }
            return;
        }
        let all: Vec<D3D12_RESOURCE_BARRIER> = buffers
            .iter()
            .map(|&(resource, _)| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                    }),
                },
            })
            .collect();
        // SAFETY: an open list; live buffers (the caller's).
        unsafe { self.part().list.ResourceBarrier(&all) };
        for barrier in all {
            // SAFETY: the member is the one `Type` says; each is taken once.
            let uav = std::mem::ManuallyDrop::into_inner(unsafe { barrier.Anonymous.UAV });
            drop(std::mem::ManuallyDrop::into_inner(uav.pResource));
        }
    }

    /// The list as an enhanced barrier list, if the device has them.
    fn enhanced_list(&self) -> Option<&ID3D12GraphicsCommandList7> {
        let part = self.part();
        part.enhanced.get_or_init(|| {
            let supported = crate::host::host().is_some_and(|host| {
                let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
                // SAFETY: a feature structure of its size.
                unsafe {
                    host.device.CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS12,
                        (&raw mut o).cast(),
                        size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
                    )
                }
                .is_ok()
                    && o.EnhancedBarriersSupported.as_bool()
            });
            if supported { part.list.cast::<ID3D12GraphicsCommandList7>().ok() } else { None }
        })
        .as_ref()
    }

    /// Cached COM interface of this same list, not of its allocator. Every
    /// use still begins the recording and flushes barriers through Deref.
    pub(crate) fn depth_bounds_list(&self) -> Option<&ID3D12GraphicsCommandList1> {
        let list = std::ops::Deref::deref(self);
        self.part().depth_bounds.get_or_init(|| list.cast().ok()).as_ref()
    }

    /// Like the depth-bounds interface, this belongs to the list, not its
    /// recording. From VODKA's recording hot-path optimization (354bac4).
    pub(crate) fn mesh_list(&self) -> Option<&ID3D12GraphicsCommandList6> {
        let list = std::ops::Deref::deref(self);
        self.part().mesh.get_or_init(|| list.cast().ok()).as_ref()
    }

    /// One global barrier that makes every earlier write of shaders and copies
    /// visible to reads as indirect arguments, with every earlier work
    /// finished (`VICTORY_CLAMP_GONE`: a title barrier that names indirect
    /// reads and could not be made a buffer barrier). Where the device has no
    /// enhanced barriers, nothing is recorded: the caller has checked.
    ///
    /// # Safety
    /// As `ResourceBarrier`'s: an open list.
    pub(crate) unsafe fn global_indirect_barrier(&self) {
        self.work();
        self.part().pooled.begin();
        if self.any.load(Relaxed) {
            self.flush();
        }
        let Some(list) = self.enhanced_list() else { return };
        let barrier = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_COPY_DEST,
            AccessAfter: D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
        };
        // SAFETY: an open list; the barrier lives through the call.
        unsafe { list.Barrier(&[group]) };
        self.quiet.store(true, Relaxed);
    }

    /// The list for state-setting commands (`SetPipelineState`, `Set*Root*`,
    /// `SetDescriptorHeaps`, `IASet*`, `OMSet*`, `RSSet*`): they make the
    /// card do nothing, so what is held stays held ([`Rec::unworked`]).
    /// Unlike [`Deref`], under `VICTORY_REC_STATE_QUIET=1` this does not
    /// clear `quiet` or `clamped` either, because such a command does not
    /// invalidate a prior global UAV barrier or clamp wait. Only for those
    /// commands: anything recorded through it that works would run ahead of
    /// a held barrier.
    #[inline]
    pub(crate) fn state(&self) -> &ID3D12GraphicsCommandList {
        if crate::toggled_off!("VICTORY_REC_STATE_QUIET") {
            let part = self.part();
            part.pooled.begin();
            &part.list
        } else {
            self.unworked()
        }
    }

    /// As [`Deref`], but what is held stays held: for a state-setting command.
    #[inline]
    fn unworked(&self) -> &ID3D12GraphicsCommandList {
        let part = self.part();
        part.pooled.begin();
        if self.quiet.load(Relaxed) {
            self.quiet.store(false, Relaxed);
        }
        if self.clamped.load(Relaxed) {
            self.clamped.store(false, Relaxed);
        }
        &part.list
    }

    /// What is held goes to the list, in one call.
    fn flush(&self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.any.store(false, Relaxed);
        if held.0.is_empty() {
            return;
        }
        // SAFETY: the barriers were asked for on this open list, in order;
        // their resources are alive (`Held`).
        unsafe { self.part().list.ResourceBarrier(&held.0) };
        held.0.clear();
        STATS.made.fetch_add(1, Relaxed);
    }
}

/// The resource a state change or aliasing names (its interface pointer).
fn named(b: &D3D12_RESOURCE_BARRIER) -> Option<usize> {
    // SAFETY: the union's member is the one `Type` says; a pointer read.
    unsafe {
        let p: Option<&ID3D12Resource> = match b.Type {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => b.Anonymous.Transition.pResource.as_ref(),
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => b.Anonymous.Aliasing.pResourceAfter.as_ref(),
            _ => None,
        };
        p.map(|r| windows::core::Interface::as_raw(r) as usize)
    }
}

/// The state-setting commands, under the names the list has them: an
/// inherent method is found before one of [`Rec`]'s `Deref`, so every caller
/// gets these. Each records on the list without what is held ([`Rec::unworked`]).
macro_rules! sets_state {
    ($($name:ident($($arg:ident: $type:ty),*);)*) => {
        #[allow(non_snake_case, clippy::too_many_arguments)]
        impl Rec {
            $(
                /// # Safety
                /// As the list's method of this name.
                #[inline]
                pub(crate) unsafe fn $name(&self, $($arg: $type),*) {
                    // SAFETY: the caller's.
                    unsafe { self.unworked().$name($($arg),*) }
                }
            )*
        }
    };
}

sets_state! {
    SetDescriptorHeaps(heaps: &[Option<ID3D12DescriptorHeap>]);
    SetComputeRootDescriptorTable(at: u32, table: D3D12_GPU_DESCRIPTOR_HANDLE);
    SetGraphicsRootDescriptorTable(at: u32, table: D3D12_GPU_DESCRIPTOR_HANDLE);
    SetComputeRoot32BitConstant(at: u32, value: u32, word: u32);
    SetComputeRoot32BitConstants(at: u32, count: u32, values: *const core::ffi::c_void, word: u32);
    SetGraphicsRoot32BitConstants(at: u32, count: u32, values: *const core::ffi::c_void, word: u32);
    SetComputeRootShaderResourceView(at: u32, address: u64);
    SetComputeRootUnorderedAccessView(at: u32, address: u64);
    SetGraphicsRootUnorderedAccessView(at: u32, address: u64);
    IASetPrimitiveTopology(topology: D3D_PRIMITIVE_TOPOLOGY);
    IASetIndexBuffer(view: Option<*const D3D12_INDEX_BUFFER_VIEW>);
    IASetVertexBuffers(slot: u32, views: Option<&[D3D12_VERTEX_BUFFER_VIEW]>);
    RSSetViewports(viewports: &[D3D12_VIEWPORT]);
    RSSetScissorRects(rects: &[RECT]);
    OMSetBlendFactor(factor: Option<&[f32; 4]>);
    OMSetStencilRef(reference: u32);
    OMSetRenderTargets(count: u32, targets: Option<*const D3D12_CPU_DESCRIPTOR_HANDLE>, one_range: bool, depth: Option<*const D3D12_CPU_DESCRIPTOR_HANDLE>);
}

#[allow(non_snake_case)]
impl Rec {
    /// # Safety
    /// As the list's method of this name.
    #[inline]
    pub(crate) unsafe fn SetPipelineState(&self, pipeline: impl Param<ID3D12PipelineState>) {
        // SAFETY: the caller's.
        unsafe { self.unworked().SetPipelineState(pipeline) }
    }

    /// # Safety
    /// As the list's method of this name.
    #[inline]
    pub(crate) unsafe fn SetComputeRootSignature(&self, root: impl Param<ID3D12RootSignature>) {
        // SAFETY: the caller's.
        unsafe { self.unworked().SetComputeRootSignature(root) }
    }

    /// # Safety
    /// As the list's method of this name.
    #[inline]
    pub(crate) unsafe fn SetGraphicsRootSignature(&self, root: impl Param<ID3D12RootSignature>) {
        // SAFETY: the caller's.
        unsafe { self.unworked().SetGraphicsRootSignature(root) }
    }
}

/// Adds `barrier` to what is held, made one change with a held one where the
/// two are of one resource with no work between: a second unordered-access
/// wait is left out, A to B then B to C is A to C, and A to B then back is
/// nothing (from unordered access, a wait for its writes; a round trip of a
/// copy's or a resolve's destination stays two calls, as the two writes
/// around it are not ordered otherwise). `Err` with the barrier: what is
/// held must be recorded first, because it changes a part or in a way that
/// one call should not hold twice.
fn join(held: &mut Vec<D3D12_RESOURCE_BARRIER>, barrier: D3D12_RESOURCE_BARRIER) -> Result<(), D3D12_RESOURCE_BARRIER> {
    if barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV {
        let waits_for = waited_for(&barrier);
        if held.iter().any(|h| h.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV && waited_for(h).is_none_or(|r| waits_for == Some(r))) {
            return Ok(());
        }
        if waits_for.is_none() {
            held.retain(|h| h.Type != D3D12_RESOURCE_BARRIER_TYPE_UAV);
        }
        held.push(barrier);
        return Ok(());
    }
    let Some(resource) = named(&barrier) else {
        held.push(barrier);
        return Ok(());
    };
    let Some(at) = held.iter().rposition(|h| named(h) == Some(resource)) else {
        held.push(barrier);
        return Ok(());
    };
    let (Some(first), Some(then)) = (change(&held[at]), change(&barrier)) else {
        return Err(barrier);
    };
    if first.0 != then.0 || first.2 != then.1 {
        return Err(barrier);
    }
    let (before, after) = (first.1, then.2);
    if before != after {
        // SAFETY: `change` said the member is the transition.
        unsafe { (*held[at].Anonymous.Transition).StateAfter = after };
    } else if before == D3D12_RESOURCE_STATE_COPY_DEST || before == D3D12_RESOURCE_STATE_RESOLVE_DEST {
        return Err(barrier);
    } else {
        held.remove(at);
        if before == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
            // SAFETY: the pointer of the transition just removed, borrowed
            // as it was there.
            let resource = unsafe { std::ptr::read(&barrier.Anonymous.Transition.pResource) };
            let wait = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: resource }),
                },
            };
            return join(held, wait);
        }
    }
    Ok(())
}

/// A whole transition's part and states before and after.
fn change(b: &D3D12_RESOURCE_BARRIER) -> Option<(u32, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)> {
    if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION || b.Flags != D3D12_RESOURCE_BARRIER_FLAG_NONE {
        return None;
    }
    // SAFETY: the union's member is the one `Type` says.
    let t = unsafe { &*b.Anonymous.Transition };
    Some((t.Subresource, t.StateBefore, t.StateAfter))
}

/// The resource an unordered-access barrier waits for; `None`: every one.
fn waited_for(b: &D3D12_RESOURCE_BARRIER) -> Option<usize> {
    // SAFETY: the caller says it is one; a pointer read.
    unsafe {
        let p: Option<&ID3D12Resource> = b.Anonymous.UAV.pResource.as_ref();
        p.map(|r| windows::core::Interface::as_raw(r) as usize)
    }
}

impl std::ops::Deref for Rec {
    type Target = ID3D12GraphicsCommandList;

    /// The list, with what is held recorded first.
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        self.work();
        let part = self.part();
        part.pooled.begin();
        if self.quiet.load(Relaxed) {
            self.quiet.store(false, Relaxed);
        }
        if self.clamped.load(Relaxed) {
            self.clamped.store(false, Relaxed);
        }
        if self.any.load(Relaxed) {
            self.flush();
        }
        &part.list
    }
}

/// `VICTORY_BARRIER_PRECISE`, since the last frame-rate line: the title's
/// barrier calls that waited and were made buffer barriers, those that kept
/// the global barrier, and the waits of clamps left out after another clamp.
pub(crate) static PRECISE: [std::sync::atomic::AtomicU64; 3] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];
pub(crate) const MADE_PRECISE: usize = 0;
pub(crate) const KEPT_GLOBAL: usize = 1;
pub(crate) const CLAMP_WAITS_SAVED: usize = 2;

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if crate::list::enhanced::precise() {
        let [precise, global, clamps] = [0, 1, 2].map(|i| PRECISE[i].swap(0, Relaxed) as f64 / frames);
        tracing::info!(
            "barrier calls per frame (VICTORY_BARRIER_PRECISE): {precise:.0} made precise (buffer barriers), {global:.0} kept global, {clamps:.0} clamp waits saved"
        );
    }
    let asked = STATS.asked.take() as f64 / frames;
    let made = STATS.made.take() as f64 / frames;
    if asked > 0.0 {
        tracing::info!(
            "barrier calls per frame (VICTORY_JOIN_BARRIERS): {asked:.0} asked for, {made:.0} made of them"
        );
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    /// Changes of one resource held together: what is left of them, or that
    /// they cannot share a call. (No replay runs this code: its
    /// `--merge-barriers` is the bound, this is what records.)
    #[test]
    fn held_changes_of_one_resource_are_one_or_none() {
        // Resources that are only names: nothing is called on them.
        // SAFETY: never released (`ManuallyDrop`) and never called.
        let resource = |at: usize| std::mem::ManuallyDrop::new(unsafe { ID3D12Resource::from_raw(at as *mut _) });
        let (a, b) = (resource(0x1000), resource(0x2000));
        let turn = |r: &ID3D12Resource, from, to| crate::host::transition(r, from, to);
        let wait = |r: Option<&ID3D12Resource>| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    // SAFETY: a borrowed name, a pointer or null.
                    pResource: unsafe {
                        std::mem::transmute::<*mut std::ffi::c_void, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(
                            r.map_or(std::ptr::null_mut(), Interface::as_raw),
                        )
                    },
                }),
            },
        };
        let left = |all: &[D3D12_RESOURCE_BARRIER]| {
            let mut held = Vec::new();
            for barrier in all {
                // SAFETY: a plain copy of borrowed pointers.
                super::join(&mut held, unsafe { std::ptr::read(barrier) }).ok()?;
            }
            Some(held.iter().map(|h| (super::named(h), super::change(h).map(|c| (c.1.0, c.2.0)))).collect::<Vec<_>>())
        };
        let [common, uav, depth, read, indirect, copy] = [
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_COPY_DEST,
        ];
        let a_at = Some(0x1000);
        // There and back with nothing between: nothing.
        assert_eq!(left(&[turn(&a, depth, read), turn(&a, read, depth)]), Some(vec![]));
        // From unordered access and back: the writes are still waited for.
        assert_eq!(left(&[turn(&a, uav, read), turn(&a, read, uav)]), Some(vec![(None, None)]));
        // Two steps are one; another resource's stays as it is.
        assert_eq!(
            left(&[turn(&a, common, uav), turn(&b, uav, read), turn(&a, uav, indirect)]),
            Some(vec![(a_at, Some((common.0, indirect.0))), (Some(0x2000), Some((uav.0, read.0)))])
        );
        // Two writes of copies around a round trip stay ordered by it.
        assert_eq!(left(&[turn(&a, copy, common), turn(&a, common, copy)]), None);
        // A change that does not continue the held one.
        assert_eq!(left(&[turn(&a, common, uav), turn(&a, read, depth)]), None);
        // One wait for every write covers those of single resources.
        assert_eq!(left(&[wait(Some(&a)), wait(Some(&a)), wait(None), wait(Some(&b))]), Some(vec![(None, None)]));
    }

    #[test]
    fn mesh_interface_is_cached_and_access_ends_quiet_state() {
        let Some(host) = crate::host::host() else { return };
        let list = host.new_list().unwrap();
        let Some(first) = list.list.mesh_list() else { return };
        list.list.waited();
        list.list.clamped();
        let second = list.list.mesh_list().unwrap();
        assert!(std::ptr::eq(first, second));
        assert!(!list.list.quiet());
        assert!(!list.list.after_clamp());
        list.close();
    }

    #[test]
    fn depth_bounds_interface_is_cached_but_each_access_begins_recording() {
        let Some(host) = crate::host::host() else { return };
        if !host.depth_bounds() { return }
        let list = host.new_list().unwrap();
        let first = list.list.depth_bounds_list().expect("depth bounds interface");
        // SAFETY: the method opened this list and the device supports depth bounds.
        unsafe { first.OMSetDepthBounds(0.0, 1.0) };
        list.list.waited();
        let second = list.list.depth_bounds_list().unwrap();
        assert!(std::ptr::eq(first, second));
        assert!(!list.list.quiet());
        // SAFETY: the same open list, with the preceding state restored.
        unsafe { second.OMSetDepthBounds(0.25, 0.75) };
        list.close();
    }
}
