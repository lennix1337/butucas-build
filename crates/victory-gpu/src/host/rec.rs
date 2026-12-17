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

use std::sync::Mutex;
use windows::core::Interface;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// Whether barriers are held now (`VICTORY_JOIN_BARRIERS=1`, or its phase
/// of `VICTORY_AB`).
pub(crate) fn on() -> bool {
    crate::toggled_off!("VICTORY_JOIN_BARRIERS")
}

/// Barriers held. Their resources are borrowed: the list's states hold the
/// textures (`HostList::transition`), and the title's barriers name what
/// the title keeps alive until the list has run.
struct Held(Vec<D3D12_RESOURCE_BARRIER>);

// SAFETY: borrowed interface pointers of free-threaded objects.
unsafe impl Send for Held {}

/// Since the last frame-rate line: barrier calls asked for while held, and
/// calls made of them.
struct RecStats {
    asked: std::sync::atomic::AtomicU64,
    made: std::sync::atomic::AtomicU64,
}

static STATS: RecStats = RecStats {
    asked: std::sync::atomic::AtomicU64::new(0),
    made: std::sync::atomic::AtomicU64::new(0),
};

pub(crate) struct Rec {
    list: ID3D12GraphicsCommandList,
    /// The list and the allocator of its recording ([`super::allocators`]).
    pooled: std::sync::Arc<super::allocators::Pooled>,
    any: AtomicBool,
    /// A wait for every earlier shader write was recorded and nothing but
    /// barriers has been recorded since ([`Rec::waited`], [`Rec::quiet`]).
    quiet: AtomicBool,
    /// The last thing recorded but barriers is a clamp of indirect
    /// arguments ([`Rec::clamped`], `VICTORY_BARRIER_PRECISE`).
    clamped: AtomicBool,
    /// The list as an enhanced barrier list, if the device has them
    /// ([`Rec::buffer_barriers`]).
    enhanced: std::sync::OnceLock<Option<ID3D12GraphicsCommandList7>>,
    // A depth-bounds interface is independent of enhanced-barrier support.
    depth_bounds: std::sync::OnceLock<Option<ID3D12GraphicsCommandList1>>,
    // Mesh dispatch does not require enhanced barriers.
    mesh: std::sync::OnceLock<Option<ID3D12GraphicsCommandList6>>,
    held: Mutex<Held>,
}

impl Rec {
    pub(crate) fn new(pooled: super::allocators::Pooled) -> Self {
        Self {
            list: pooled.list().clone(),
            pooled: std::sync::Arc::new(pooled),
            any: AtomicBool::new(false),
            quiet: AtomicBool::new(false),
            clamped: AtomicBool::new(false),
            enhanced: std::sync::OnceLock::new(),
            depth_bounds: std::sync::OnceLock::new(),
            mesh: std::sync::OnceLock::new(),
            held: Mutex::new(Held(Vec::new())),
        }
    }

    /// Closes the list, with what is held recorded first. A list nothing was
    /// recorded into is begun first: it may be submitted as it is.
    pub(crate) fn close(&self) -> windows::core::Result<()> {
        let _: &ID3D12GraphicsCommandList = self;
        self.pooled.close()
    }

    /// Only when the card is done with the list: it holds nothing from here
    /// on, and is begun by the next use of it.
    pub(crate) fn recycle(&self) {
        if self.any.load(Relaxed) {
            self.flush();
        }
        self.pooled.recycle();
    }

    /// The list for a thread of ours that records its last commands and
    /// closes it ([`super::allocators::Pooled::close`]); what is held goes
    /// first.
    pub(crate) fn pooled(&self) -> std::sync::Arc<super::allocators::Pooled> {
        let _: &ID3D12GraphicsCommandList = self;
        self.pooled.clone()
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
    /// or mutates `quiet`).
    pub(crate) fn raw(&self) -> *mut std::ffi::c_void {
        windows::core::Interface::as_raw(&self.list)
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
        self.pooled.begin();
        if !on() {
            // (What was held while it was on goes first.)
            if self.any.load(Relaxed) {
                self.flush();
            }
            // SAFETY: the caller's.
            unsafe { self.list.ResourceBarrier(barriers) };
            return;
        }
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        // A resource whose state changes again: what is held goes first, so
        // that no call holds two changes of one resource.
        if barriers.iter().filter_map(named).any(|r| held.0.iter().filter_map(named).any(|h| h == r)) {
            // SAFETY: as in `flush`.
            unsafe { self.list.ResourceBarrier(&held.0) };
            held.0.clear();
            STATS.made.fetch_add(1, Relaxed);
        }
        // SAFETY: a plain copy of the descriptions; nothing is released
        // through them (their pointers are borrowed, `ManuallyDrop`).
        held.0.extend(barriers.iter().map(|b| unsafe { std::ptr::read(b) }));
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
        self.pooled.begin();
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
                    SyncAfter: D3D12_BARRIER_SYNC(sa as i32),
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
        unsafe { self.list.ResourceBarrier(&all) };
        for barrier in all {
            // SAFETY: the member is the one `Type` says; each is taken once.
            let uav = std::mem::ManuallyDrop::into_inner(unsafe { barrier.Anonymous.UAV });
            drop(std::mem::ManuallyDrop::into_inner(uav.pResource));
        }
    }

    /// The list as an enhanced barrier list, if the device has them.
    fn enhanced_list(&self) -> Option<&ID3D12GraphicsCommandList7> {
        self.enhanced.get_or_init(|| {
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
            if supported { self.list.cast::<ID3D12GraphicsCommandList7>().ok() } else { None }
        })
        .as_ref()
    }

    /// Cached COM interface of this same list, not of its allocator. Every
    /// use still begins the recording and flushes barriers through Deref.
    pub(crate) fn depth_bounds_list(&self) -> Option<&ID3D12GraphicsCommandList1> {
        let list = std::ops::Deref::deref(self);
        self.depth_bounds.get_or_init(|| list.cast().ok()).as_ref()
    }

    /// Like the depth-bounds interface, this belongs to the list, not its
    /// recording. From VODKA's recording hot-path optimization (354bac4).
    pub(crate) fn mesh_list(&self) -> Option<&ID3D12GraphicsCommandList6> {
        let list = std::ops::Deref::deref(self);
        self.mesh.get_or_init(|| list.cast().ok()).as_ref()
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
        self.pooled.begin();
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

    /// What is held goes to the list, in one call.
    /// The list for state-setting commands (`SetPipelineState`, `Set*Root*`,
    /// `SetDescriptorHeaps`, `IASet*`, `OMSet*`, `RSSet*`): unlike [`Deref`],
    /// under `VICTORY_REC_STATE_QUIET=1` this does not clear `quiet` or
    /// `clamped`, because state-setting commands execute no GPU shader work
    /// and do not invalidate a prior global UAV barrier or clamp wait.
    #[inline]
    pub(crate) fn state(&self) -> &ID3D12GraphicsCommandList {
        if crate::toggled_off!("VICTORY_REC_STATE_QUIET") {
            self.pooled.begin();
            if self.any.load(Relaxed) {
                self.flush();
            }
            &self.list
        } else {
            self
        }
    }

    fn flush(&self) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.any.store(false, Relaxed);
        if held.0.is_empty() {
            return;
        }
        // SAFETY: the barriers were asked for on this open list, in order;
        // their resources are alive (`Held`).
        unsafe { self.list.ResourceBarrier(&held.0) };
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

impl std::ops::Deref for Rec {
    type Target = ID3D12GraphicsCommandList;

    /// The list, with what is held recorded first.
    fn deref(&self) -> &ID3D12GraphicsCommandList {
        self.pooled.begin();
        if self.quiet.load(Relaxed) {
            self.quiet.store(false, Relaxed);
        }
        if self.clamped.load(Relaxed) {
            self.clamped.store(false, Relaxed);
        }
        if self.any.load(Relaxed) {
            self.flush();
        }
        &self.list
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
    let asked = STATS.asked.swap(0, Relaxed) as f64 / frames;
    let made = STATS.made.swap(0, Relaxed) as f64 / frames;
    if asked > 0.0 {
        tracing::info!(
            "barrier calls per frame (VICTORY_JOIN_BARRIERS): {asked:.0} asked for, {made:.0} made of them"
        );
    }
}

#[cfg(test)]
mod tests {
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
