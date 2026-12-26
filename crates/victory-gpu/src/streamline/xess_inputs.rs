//! Freeze successfully evaluated depth and motion at the upscaling dispatch.
//! A later list (or even the same list) may overwrite the title textures;
//! retaining their COM interfaces and reading their present-time state is
//! insufficient to preserve the contents. The copies stay on the card.

use super::{NEXT_ID, plan::Camera};
use crate::{host::HostList, object::This, resource::HostTexture};
use std::sync::{Arc, Mutex, atomic::{AtomicU64, Ordering::Relaxed}};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
use windows::core::Interface;

const MAX_NOTES: usize = 16;
const SLOTS: usize = 4;
const MAX_PAIR_BYTES: u64 = 48 * 1024 * 1024;
const COPY_DEST: u32 = D3D12_RESOURCE_STATE_COPY_DEST.0 as u32;
const SHADER_READ: u32 = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32;

// Counters are aggregated by the ordered presenter, including frames where
// no input was accepted. No per-frame log or GPU/CPU synchronization.
const NOTES_MADE: usize = 0;
const NO_VIEW: usize = 1;
const AMBIGUOUS_VIEW: usize = 2;
const BAD_QUEUE: usize = 3;
const BAD_IDENTITY: usize = 4;
const BAD_DESC: usize = 5;
const POOL_BUSY: usize = 6;
const ALLOC_FAILED: usize = 7;
const COPIED: usize = 8;
const SUBMITTED: usize = 9;
const MATCHED: usize = 10;
const PENDING: usize = 11;
const MISMATCH: usize = 12;
const REJECTED: usize = 13;
const REPEATED: usize = 14;
const EXPIRED: usize = 15;
const BAD_CAMERA: usize = 16;
static COUNTS: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
const FG_NOT_ORDERED: usize = 0;
const FG_MOTION_SIZE: usize = 1;
const FG_NO_COPY: usize = 2;
const FG_NO_STATE: usize = 3;
const FG_NOT_READ: usize = 4;
const FG_SAME_RES: usize = 5;
const FG_BAD_DESC: usize = 6;
const FG_POOL_BUSY: usize = 7;
const FG_ALLOC_FAILED: usize = 8;
static FG_REFUSED: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

fn fg_refuse(which: usize) -> Option<SnapshotLease> {
    FG_REFUSED[which].fetch_add(1, Relaxed);
    None
}

pub(super) fn take_fg_refused() -> [u64; 9] {
    FG_REFUSED.each_ref().map(|c| c.swap(0, Relaxed))
}

pub(super) fn fg_pool_summary() -> (u64, u64, u64, u64) {
    let (mut pending, mut direct_queue, mut reading, mut free_slots) = (0u64, 0u64, 0u64, 0u64);
    let slots = super::lock(&POOL);
    for slot in slots.iter() {
        let Slot::Ready { pair, .. } = slot else { continue };
        match &*super::lock(&pair.fg_read) {
            FgRead::Free => free_slots += 1,
            FgRead::Pending => pending += 1,
            FgRead::DirectQueue => direct_queue += 1,
            FgRead::Reading(fence, value) => {
                // SAFETY: the receipt owns its fence interface.
                let done = unsafe { fence.GetCompletedValue() };
                if done != u64::MAX && done >= *value {
                    free_slots += 1;
                } else {
                    reading += 1;
                }
            }
        }
    }
    (pending, direct_queue, reading, free_slots)
}

fn count(which: usize) { COUNTS[which].fetch_add(1, Relaxed); }

fn line(frame: u64) {
    if frame != 1 && !frame.is_multiple_of(120) { return; }
    let [notes, missing_view, ambiguous_view, wrong_queue, identity, descriptor, busy, allocation, snapshots,
        submitted, matched, pending, frame_mismatch, rejected, repeated, expired, camera_convention] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let (snapshot_allocation_bytes, snapshot_logical_bytes) = memory_bytes();
    tracing::info!(frame, notes, missing_view, ambiguous_view, wrong_queue, identity, descriptor, busy, allocation,
        snapshots, submitted, matched, pending, frame_mismatch, rejected, repeated, expired, camera_convention,
        snapshot_allocation_bytes, snapshot_logical_bytes,
        "XeSS-FG: NGX input snapshots and exact present-frame matching");
}

struct Note<T> {
    id: u64,
    frame: u64,
    inputs: T,
}

// Bound references retained by recordings that never submit, and by frames
// the title skips. Only the submission order determines the latest note for
// a frame; recording IDs can be allocated by different list workers.
struct Notes<T> {
    pending: Vec<Note<T>>,
    submitted: Vec<Note<T>>,
    poisoned: Vec<u64>,
    consumed: u64,
}

impl<T> Notes<T> {
    const fn new() -> Self {
        Self { pending: Vec::new(), submitted: Vec::new(), poisoned: Vec::new(), consumed: 0 }
    }

    fn note(&mut self, note: Note<T>) -> bool {
        if note.frame <= self.consumed {
            return false;
        }
        if self.pending.len() == MAX_NOTES {
            let evicted = self.pending.remove(0).frame;
            // An untracked later submission might replace a good snapshot
            // of the same frame. Treat that frame as unusable.
            self.poison(evicted);
        }
        if note.frame <= self.consumed { return false; }
        self.pending.push(note);
        true
    }

    fn submit(&mut self, id: u64) {
        let Some(at) = self.pending.iter().position(|note| note.id == id) else { return };
        let note = self.pending.remove(at);
        if note.frame <= self.consumed {
            return;
        }
        self.submitted.retain(|other| other.frame != note.frame);
        if self.submitted.len() == MAX_NOTES {
            self.submitted.remove(0);
        }
        self.submitted.push(note);
    }

    fn discard(&mut self, id: u64) {
        self.pending.retain(|note| note.id != id);
    }

    fn repeated(&mut self, id: u64) {
        let Some(at) = self.pending.iter().position(|n| n.id == id) else { return };
        let frame = self.pending.remove(at).frame;
        self.poison(frame);
    }

    fn poison(&mut self, frame: u64) {
        if self.poisoned.contains(&frame) { return; }
        if self.poisoned.len() == MAX_NOTES {
            // If the bound is ever reached, expire the oldest poisoned
            // frame and everything before it rather than admitting it.
            let first = *self.poisoned.iter().min().unwrap();
            self.consumed = self.consumed.max(first);
            self.pending.retain(|n| n.frame > self.consumed);
            self.submitted.retain(|n| n.frame > self.consumed);
            self.poisoned.retain(|f| *f > self.consumed);
        }
        if frame > self.consumed { self.poisoned.push(frame); }
    }

    fn take(&mut self, frame: u64) -> Option<T> {
        if frame <= self.consumed {
            return None;
        }
        self.consumed = frame;
        let poisoned = self.poisoned.contains(&frame);
        let matching = self.submitted.iter().position(|note| note.frame == frame)
            .map(|at| self.submitted.remove(at).inputs);
        self.pending.retain(|note| note.frame > frame);
        self.submitted.retain(|note| note.frame > frame);
        self.poisoned.retain(|f| *f > frame);
        if poisoned { None } else { matching }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    size: [u32; 2],
    formats: [i32; 2],
    flags: [i32; 2],
}

impl Shape {
    fn from_desc(depth: D3D12_RESOURCE_DESC, motion: D3D12_RESOURCE_DESC, render: [u32; 2]) -> Option<Self> {
        // These are the actual NGX host formats seen in the retained
        // capture: R32G8X24_TYPELESS depth and R16G16_FLOAT motion. No guessed
        // conversion or crop is performed. Preserve resource flags, including
        // ALLOW_DEPTH_STENCIL, and copy the entire single subresource.
        let allowed = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let plain = |d: &D3D12_RESOURCE_DESC| d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && d.DepthOrArraySize == 1 && d.MipLevels == 1 && d.SampleDesc.Count == 1 && d.SampleDesc.Quality == 0
            && d.Layout == D3D12_TEXTURE_LAYOUT_UNKNOWN && d.Flags.0 & !allowed == 0;
        if !plain(&depth) || !plain(&motion) || depth.Format != DXGI_FORMAT_R32G8X24_TYPELESS
            || motion.Format != DXGI_FORMAT_R16G16_FLOAT || depth.Width != motion.Width || depth.Height != motion.Height
            || render.contains(&0) || u64::from(render[0]) > depth.Width || render[1] > depth.Height
            || depth.Width.checked_mul(u64::from(depth.Height))?.checked_mul(12)? > MAX_PAIR_BYTES {
            return None;
        }
        Some(Self { size: [u32::try_from(depth.Width).ok()?, depth.Height], formats: [depth.Format.0, motion.Format.0], flags: [depth.Flags.0, motion.Flags.0] })
    }
}

struct Pair {
    shape: Shape,
    textures: [ID3D12Resource; 2],
    state: u32,
    allocation_bytes: u64,
    // Streamline's SDK can read after Present returns. The pool retains
    // an unproven tag even when the recording and present owners are gone.
    fg_read: Mutex<FgRead>,
}

#[derive(Default)]
enum FgRead {
    #[default]
    Free,
    Pending,
    // Successful Present on the D3D12 presenting queue, but no SDK fence
    // was supplied. That queue orders future copies after its FG work;
    // the allocation itself must stay alive until a real receipt exists.
    DirectQueue,
    Reading(ID3D12Fence, u64),
}

impl FgRead {
    fn complete(&self) -> bool {
        match self {
            Self::Free => true,
            Self::Pending | Self::DirectQueue => false,
            Self::Reading(fence, value) => {
                // SAFETY: the receipt owns its fence interface.
                let done = unsafe { fence.GetCompletedValue() };
                done != u64::MAX && done >= *value
            }
        }
    }
}

fn free(pair: &Arc<Pair>) -> bool {
    Arc::strong_count(pair) == 1 && super::lock(&pair.fg_read).complete()
}

fn reusable(pair: &Arc<Pair>) -> bool {
    if Arc::strong_count(pair) != 1 { return false; }
    let read = super::lock(&pair.fg_read);
    matches!(*read, FgRead::DirectQueue) || read.complete()
}

static MEMORY: Mutex<(u64, u64)> = Mutex::new((0, 0));

impl Shape {
    fn logical_bytes(self) -> u64 {
        u64::from(self.size[0]) * u64::from(self.size[1]) * 12
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        let mut bytes = super::lock(&MEMORY);
        bytes.0 -= self.allocation_bytes;
        bytes.1 -= self.shape.logical_bytes();
    }
}

/// Driver-reported allocation sizes (not physical residency) and unpadded
/// texel bytes, read together under a lock taken only on allocation/free.
pub(crate) fn memory_bytes() -> (u64, u64) {
    *super::lock(&MEMORY)
}

enum Slot {
    Empty,
    Building,
    Ready { pair: Arc<Pair>, idle: Option<Instant> },
}

static POOL: Mutex<[Slot; SLOTS]> = Mutex::new([const { Slot::Empty }; SLOTS]);

// Deferred tags add a distinct owner beyond the normal recording/present
// pipeline: the preceding present's inputs stay until a later queue fence.
// With one present queued, its predecessor's fence can still be in flight
// while the title records the next frame. Keep one additional pair for this
// legal overlap only in deferred mode; never recycle an occupied pair.
const fn slot_limit(deferred: bool) -> usize {
    if deferred { SLOTS } else { SLOTS - 1 }
}

fn snapshot_state() -> u32 {
    if crate::xess::defer_tag() { SHADER_READ } else { COPY_DEST }
}

fn make_pair(device: &ID3D12Device, shape: Shape, state: u32) -> Option<Arc<Pair>> {
    let texture = |i: usize| super::texture(device, shape.size, DXGI_FORMAT(shape.formats[i]), D3D12_RESOURCE_FLAGS(shape.flags[i]), state).ok();
    let textures = [texture(0)?, texture(1)?];
    // The two independent committed allocations must be queried individually;
    // an aggregate footprint or a pixel count cannot describe their padding.
    let bytes = |r: &ID3D12Resource| {
        // SAFETY: live device and resource; plain allocation-info query.
        let n = unsafe { device.GetResourceAllocationInfo(0, &[r.GetDesc()]).SizeInBytes };
        (n != 0 && n != u64::MAX).then_some(n)
    };
    let allocation_bytes = bytes(&textures[0])?.checked_add(bytes(&textures[1])?)?;
    {
        let mut bytes = super::lock(&MEMORY);
        bytes.0 += allocation_bytes;
        bytes.1 += shape.logical_bytes();
    }
    Some(Arc::new(Pair { shape, textures, state, allocation_bytes, fg_read: Mutex::new(FgRead::Free) }))
}

fn pool(shape: Shape, state: u32, deferred: bool) -> Option<Arc<Pair>> {
    pool_reason(shape, state, deferred).ok()
}

fn pool_reason(shape: Shape, state: u32, deferred: bool) -> Result<Arc<Pair>, usize> {
    let (at, old) = {
        let mut pool = super::lock(&POOL);
        let slots = &mut pool[..slot_limit(deferred)];
        if let Some(pair) = slots.iter_mut().find_map(|slot| match slot {
            Slot::Ready { pair, idle } if reusable(pair) && pair.shape == shape && pair.state == state => {
                *idle = None;
                Some(pair.clone())
            }
            _ => None,
        }) { return Ok(pair); }
        let at = slots.iter().position(|s| matches!(s, Slot::Empty))
            .or_else(|| slots.iter().position(|s| matches!(s, Slot::Ready { pair, .. } if free(pair))));
        let Some(at) = at else { count(POOL_BUSY); return Err(FG_POOL_BUSY) };
        // Never allocate with a lock needed by another recording thread.
        (at, std::mem::replace(&mut slots[at], Slot::Building))
    };
    drop(old);
    let made = crate::host::host().and_then(|host| make_pair(&host.device, shape, state));
    super::lock(&POOL)[at] = made.as_ref().map_or(Slot::Empty, |pair| Slot::Ready { pair: pair.clone(), idle: None });
    made.ok_or_else(|| {
        count(ALLOC_FAILED);
        FG_ALLOC_FAILED
    })
}

fn cold(idle: &mut Option<Instant>, free: bool, now: Instant, pressure: bool, teardown: bool) -> bool {
    if !free { *idle = None; return false; }
    let since = *idle.get_or_insert(now);
    teardown || (pressure && now.saturating_duration_since(since) >= Duration::from_secs(10))
}

/// Only the pool's sole Arc can be removed. Recording, submission, present
/// and deferred SDK leases are all other strong owners. Count idle time
/// from the first observed fence-safe release, not from the last recording.
pub(crate) fn trim(pressure: bool, teardown: bool) {
    let now = Instant::now();
    let mut released = [const { Slot::Empty }; SLOTS];
    {
        let mut slots = super::lock(&POOL);
        for (slot, out) in slots.iter_mut().zip(&mut released) {
            if let Slot::Ready { pair, idle } = slot
                && cold(idle, free(pair), now, pressure, teardown)
            {
                *out = std::mem::replace(slot, Slot::Empty);
            }
        }
    }
    let bytes: u64 = released.iter().map(|s| match s { Slot::Ready { pair, .. } => pair.allocation_bytes, _ => 0 }).sum();
    drop(released);
    if bytes != 0 {
        let (allocation, logical) = memory_bytes();
        tracing::info!(released_allocation_bytes = bytes, allocation, logical, pressure, teardown, "XeSS-FG: released idle private snapshots");
    }
}

/// This type cannot be fabricated from arbitrary title resources. It pins the
/// private committed allocation even if the frame ledger or host list retires.
#[derive(Clone)]
pub(crate) struct SnapshotLease(Arc<Pair>);

impl SnapshotLease {
    pub(crate) fn retain_for_list(&self, list: &HostList) {
        list.hold_xess_snapshot(XessListLease { id: None, _pair: Some(self.0.clone()), hudless: None });
    }

    pub(super) fn resource(&self, i: usize) -> (&ID3D12Resource, u32) {
        (&self.0.textures[i], self.0.state)
    }

    pub(super) fn fg_tagged(&self) {
        *super::lock(&self.0.fg_read) = FgRead::Pending;
    }

    pub(super) fn fg_completed(&self, fence: Option<ID3D12Fence>, value: u64) {
        let mut stuck = false;
        let has_fence = fence.is_some();
        {
            let mut read = super::lock(&self.0.fg_read);
            if matches!(*read, FgRead::Pending) {
                *read = match fence {
                    Some(fence) if value != 0 && value != u64::MAX => FgRead::Reading(fence, value),
                    _ if value == 0 => FgRead::DirectQueue,
                    _ => {
                        stuck = true;
                        FgRead::Pending
                    }
                };
            }
        }
        if stuck {
            static LOGGED: AtomicU64 = AtomicU64::new(0);
            let n = LOGGED.fetch_add(1, Relaxed);
            if n < 4 || n.is_multiple_of(64) {
                tracing::warn!(has_fence, value, count = n + 1, "DLSS Frame Generation: snapshot completion receipt missing; pool slot stays Pending");
            }
        }
    }

    pub(crate) fn matches(&self, depth: (&ID3D12Resource, u32), motion: (&ID3D12Resource, u32)) -> bool {
        depth.0.as_raw() == self.0.textures[0].as_raw() && motion.0.as_raw() == self.0.textures[1].as_raw()
            && depth.1 == SHADER_READ && motion.1 == SHADER_READ && self.0.state == SHADER_READ
    }

    #[cfg(test)]
    #[allow(clippy::undocumented_unsafe_blocks)]
    pub(crate) fn smoke_copy(device: &ID3D12Device, list: &ID3D12GraphicsCommandList, depth: &ID3D12Resource, motion: &ID3D12Resource, size: [u32; 2]) -> Option<Self> {
        let shape = Shape::from_desc(unsafe { depth.GetDesc() }, unsafe { motion.GetDesc() }, size)?;
        let pair = make_pair(device, shape, snapshot_state())?;
        record_copy(list, [depth, motion], &pair);
        Some(Self(pair))
    }

    #[cfg(test)]
    pub(crate) fn resources(&self) -> [(&ID3D12Resource, u32); 2] {
        self.0.textures.each_ref().map(|r| (r, self.0.state))
    }
}

pub(crate) struct XessSources {
    pair: Arc<Pair>,
    generation: u64,
    camera: Camera,
    frame_ms: f32,
}

impl XessSources {
    pub(crate) fn inputs(&self) -> crate::xess::FrameInputs<'_> {
        crate::xess::FrameInputs {
            depth: (&self.pair.textures[0], self.pair.state),
            motion: (&self.pair.textures[1], self.pair.state),
            snapshot: crate::xess::defer_tag().then(|| SnapshotLease(self.pair.clone())),
            camera: self.camera,
            frame_ms: self.frame_ms,
        }
    }
}

static NOTES: Mutex<Notes<Option<XessSources>>> = Mutex::new(Notes::new());

pub(crate) fn teardown() {
    // Retire stale ledger references; abandoned recordings still own their
    // snapshots until the host list retires. Preserve the consumed watermark.
    {
        let mut notes = super::lock(&NOTES);
        notes.pending.clear();
        notes.submitted.clear();
        notes.poisoned.clear();
    }
    trim(false, true);
}

// A recording may be discarded without ever submitting its marker. The
// host list already has the exact lifetime we need; remove only that note.
pub(crate) struct XessListLease {
    id: Option<u64>,
    // Even if no note survives, the list's recorded writes still need the
    // private textures until the last submission of this list retires.
    _pair: Option<Arc<Pair>>,
    hudless: Option<u64>,
}

impl XessListLease {
    pub(super) fn hudless(id: u64) -> Self {
        Self { id: None, _pair: None, hudless: Some(id) }
    }
}

impl Drop for XessListLease {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            super::lock(&NOTES).discard(id);
        }
        if let Some(id) = self.hudless {
            super::hudless_discarded(id);
        }
    }
}

fn ordered(list: &HostList) -> bool {
    crate::queue::line_on() && list.engine == crate::host::two_queues::Engine::Direct
        && !crate::host::async_compute::tracking()
}

fn snapshot(list: &HostList, depth: (This, &ID3D12Resource), motion: (This, &ID3D12Resource), camera: Camera, frame_ms: f32) -> Option<XessSources> {
    let generation = crate::xess::latency_generation()?;
    if camera.dispatch_view.is_none() {
        match camera.view {
            None => { count(NO_VIEW); return None; }
            Some(view) if !view.told_apart => { count(AMBIGUOUS_VIEW); return None; }
            _ => {}
        }
    }
    if !ordered(list) { count(BAD_QUEUE); return None; }
    // Reject unsupported camera conventions before paying for the copies.
    // The SDK validates the full projection and view at tag time as well.
    if !camera.depth_inverted() || camera.motion_size() != camera.render
        || camera.flags & super::plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0
        || !camera.jitter.iter().all(|v| v.is_finite() && v.abs() <= 0.5)
        || !camera.motion_scale.iter().all(|v| v.is_finite() && *v != 0.0) {
        count(BAD_CAMERA);
        return None;
    }
    let owned = |(title, actual): (This, &ID3D12Resource)| -> Option<Arc<HostTexture>> {
        let copy = crate::resource::made_copy(title)?;
        // Work::texture has already moved this exact resource to NON_PIXEL.
        // A fixed rest-state resource may instead have a wider read state.
        (copy.texture.as_raw() == actual.as_raw() && copy.rest.is_none_or(|s| s == SHADER_READ)).then_some(copy)
    };
    let (Some(depth), Some(motion)) = (owned(depth), owned(motion)) else { count(BAD_IDENTITY); return None };
    if depth.texture.as_raw() == motion.texture.as_raw() { count(BAD_IDENTITY); return None; }
    // SAFETY: both host-copy owners are retained, and this queries descriptors only.
    let (d, m) = unsafe { (depth.texture.GetDesc(), motion.texture.GetDesc()) };
    let Some(shape) = Shape::from_desc(d, m, camera.render) else {
        count(BAD_DESC);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(depth_format = d.Format.0, depth_size = ?[d.Width, u64::from(d.Height)], depth_flags = d.Flags.0,
            motion_format = m.Format.0, motion_size = ?[m.Width, u64::from(m.Height)], motion_flags = m.Flags.0, render = ?camera.render,
            "XeSS-FG: rejected an unsupported depth/motion snapshot descriptor"));
        return None;
    };
    let pair = pool(shape, snapshot_state(), crate::xess::defer_tag())?;
    record_copy(&list.list, [&depth.texture, &motion.texture], &pair);
    count(COPIED);
    Some(XessSources { pair, generation, camera, frame_ms })
}

fn record_copy(list: &ID3D12GraphicsCommandList, sources: [&ID3D12Resource; 2], pair: &Pair) {
    record_copy_states(list, sources, [SHADER_READ; 2], pair);
}

fn record_copy_states(list: &ID3D12GraphicsCommandList, sources: [&ID3D12Resource; 2], states: [u32; 2], pair: &Pair) {
    let before = [0, 1].map(|i| crate::host::transition(sources[i], D3D12_RESOURCE_STATES(states[i] as i32), D3D12_RESOURCE_STATE_COPY_SOURCE));
    let after = [0, 1].map(|i| crate::host::transition(sources[i], D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATES(states[i] as i32)));
    // SAFETY: direct list, exact compatible dimensions/format, one sample,
    // all subresources, private destinations in COPY_DEST. Work's state is
    // restored before any later command sees it. The Rec deref flushes its
    // queued barriers before the explicit copies.
    unsafe {
        list.ResourceBarrier(&before);
        if pair.state != COPY_DEST {
            list.ResourceBarrier(&pair.textures.each_ref().map(|r| crate::host::transition(r, D3D12_RESOURCE_STATES(pair.state as i32), D3D12_RESOURCE_STATE_COPY_DEST)));
        }
        list.CopyResource(&pair.textures[0], sources[0]);
        list.CopyResource(&pair.textures[1], sources[1]);
        if pair.state != COPY_DEST {
            list.ResourceBarrier(&pair.textures.each_ref().map(|r| crate::host::transition(r, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATES(pair.state as i32))));
        }
        list.ResourceBarrier(&after);
    }
}

/// DLSS-G is a distinct consumer of the same exact private snapshots. Do
/// not use an inferred source state or copy a different resource incarnation.
/// The recorded barriers restore the list's actual state, including a wider
/// read state retained by VICTORY_TEX_READ_SUPERSET.
pub(super) fn snapshot_fg(list: &HostList, depth: (This, &ID3D12Resource), motion: (This, &ID3D12Resource), camera: Camera) -> Option<SnapshotLease> {
    let _snapshot = crate::timeline::span("frame generation: the inputs' snapshot");
    if !ordered(list) { return fg_refuse(FG_NOT_ORDERED); }
    if camera.motion_size() != camera.render { return fg_refuse(FG_MOTION_SIZE); }
    let exact = |(title, actual): (This, &ID3D12Resource)| -> Result<_, usize> {
        let copy = crate::resource::made_copy(title).ok_or(FG_NO_COPY)?;
        if copy.texture.as_raw() != actual.as_raw() { return Err(FG_NO_COPY); }
        let state = list.recorded_texture_state(&copy).ok_or(FG_NO_STATE)?;
        if state & 0xc0 == 0 { return Err(FG_NOT_READ); }
        Ok((copy, state))
    };
    let (depth, depth_state) = match exact(depth) { Ok(v) => v, Err(why) => return fg_refuse(why) };
    let (motion, motion_state) = match exact(motion) { Ok(v) => v, Err(why) => return fg_refuse(why) };
    if depth.texture.as_raw() == motion.texture.as_raw() { return fg_refuse(FG_SAME_RES); }
    // SAFETY: exact retained host resources; descriptor queries only.
    let (d, m) = unsafe { (depth.texture.GetDesc(), motion.texture.GetDesc()) };
    let Some(shape) = Shape::from_desc(d, m, camera.render) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(depth_format = d.Format.0, depth_size = ?[d.Width, u64::from(d.Height)], motion_format = m.Format.0,
            motion_size = ?[m.Width, u64::from(m.Height)], render = ?camera.render,
            "DLSS Frame Generation: unsupported exact depth/motion snapshot descriptor"));
        return fg_refuse(FG_BAD_DESC);
    };
    let pair = match pool_reason(shape, SHADER_READ, false) {
        Ok(pair) => pair,
        Err(why) => return fg_refuse(why),
    };
    record_copy_states(&list.list, [&depth.texture, &motion.texture], [depth_state, motion_state], &pair);
    let lease = SnapshotLease(pair);
    lease.retain_for_list(list);
    Some(lease)
}

pub(crate) fn note(list: &HostList, presents: u64, depth: (This, &ID3D12Resource),
    motion: (This, &ID3D12Resource), camera: Camera, frame_ms: f32) {
    let Some(frame) = presents.checked_add(1) else { return };
    count(NOTES_MADE);
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    let inputs = snapshot(list, depth, motion, camera, frame_ms);
    let pair = inputs.as_ref().map(|s| s.pair.clone());
    // Publish a rejection too: the last submitted upscale for this frame
    // may be invalid, and an earlier valid snapshot must not replace it.
    let noted = super::lock(&NOTES).note(Note { id, frame, inputs });
    list.hold_xess_snapshot(XessListLease { id: Some(id), _pair: pair, hudless: None });
    if noted {
        list.mark_upscale(id);
    } else { count(EXPIRED); }
}

pub(super) fn submitted(id: u64) {
    count(SUBMITTED);
    super::lock(&NOTES).submit(id);
}

pub(crate) fn repeated(id: u64) {
    count(REPEATED);
    super::lock(&NOTES).repeated(id);
}

pub(crate) fn take(frame: u64, list: &HostList) -> Option<XessSources> {
    let found = {
        let mut notes = super::lock(&NOTES);
        let pending = notes.pending.iter().any(|n| n.frame == frame);
        let found = notes.take(frame);
        if found.is_none() { count(if pending { PENDING } else { MISMATCH }); }
        found
    };
    if matches!(found, Some(None)) { count(REJECTED); }
    let inputs = found.flatten();
    let result = inputs.filter(|inputs| {
        if !ordered(list) { count(BAD_QUEUE); return false; }
        if crate::xess::latency_generation() != Some(inputs.generation) { count(EXPIRED); return false; }
        count(MATCHED);
        true
    });
    if let Some(inputs) = &result {
        // For ONLY_NOW, the tag list fence protects its copy. Deferred
        // tags additionally carry a private lease into the proxy session.
        list.hold_xess_snapshot(XessListLease { id: None, _pair: Some(inputs.pair.clone()), hudless: None });
    }
    line(frame);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_order_cannot_replace_submission_order_or_other_frames() {
        let mut n = Notes::new();
        n.note(Note { id: 1, frame: 4, inputs: 10 });
        n.note(Note { id: 2, frame: 4, inputs: 20 });
        n.note(Note { id: 3, frame: 5, inputs: 30 });
        n.submit(2);
        n.submit(3);
        n.submit(1);
        assert_eq!(n.take(4), Some(10));
        assert_eq!(n.take(4), None);
        assert_eq!(n.take(5), Some(30));
    }

    #[test]
    fn missing_and_skipped_frames_never_reuse_an_older_recording() {
        let mut n = Notes::new();
        n.note(Note { id: 1, frame: 1, inputs: 10 });
        n.note(Note { id: 2, frame: 2, inputs: 20 });
        n.submit(1);
        assert_eq!(n.take(2), None); // frame 2 only recorded, not submitted
        n.submit(2);
        assert_eq!(n.take(3), None);
        assert!(!n.note(Note { id: 3, frame: 3, inputs: 30 }));
    }

    #[test]
    fn abandoned_recordings_have_a_bounded_lifetime() {
        let mut n = Notes::new();
        for id in 1..=MAX_NOTES as u64 + 1 {
            n.note(Note { id, frame: id, inputs: id });
        }
        assert_eq!(n.pending.len(), MAX_NOTES);
        n.submit(1);
        assert_eq!(n.take(1), None);
        n.submit(2);
        assert_eq!(n.take(2), Some(2));
    }

    #[test]
    fn list_reset_discards_only_its_unsubmitted_note() {
        let mut n = Notes::new();
        n.note(Note { id: 1, frame: 1, inputs: 10 });
        n.note(Note { id: 2, frame: 2, inputs: 20 });
        n.submit(1);
        n.discard(1);
        n.discard(2);
        n.submit(2);
        assert_eq!(n.take(1), Some(10));
        assert_eq!(n.take(2), None);
    }

    #[test]
    fn early_recording_retirement_preserves_submitted_and_present_owners() {
        let pool = Arc::new(());
        let recording = pool.clone();
        let mut n = Notes::new();
        n.note(Note { id: 1, frame: 1, inputs: pool.clone() });
        n.submit(1);
        // The detached recording's completed fence may release its owner.
        // It must neither remove a submitted note nor make the pair reusable.
        n.discard(1);
        drop(recording);
        assert_eq!(Arc::strong_count(&pool), 2);
        let present = n.take(1).unwrap();
        let sdk = present.clone();
        drop(present);
        assert_eq!(Arc::strong_count(&pool), 2);
        drop(sdk);
        assert_eq!(Arc::strong_count(&pool), 1);
    }

    #[test]
    fn deferred_overlap_needs_one_extra_pair_without_reusing_live_inputs() {
        // The prior GPU fence may still be pending when Present returns.
        // The following Present may be queued while the next frame records.
        let pairs = [Arc::new(()), Arc::new(()), Arc::new(()), Arc::new(())];
        let prior_fence = pairs[0].clone();
        let sdk_previous = pairs[1].clone();
        let queued_frame = pairs[2].clone();
        assert!(pairs[..slot_limit(false)].iter().all(|p| Arc::strong_count(p) > 1));
        let next_recording = pairs[..slot_limit(true)].iter().find(|p| Arc::strong_count(p) == 1).unwrap().clone();
        assert!(Arc::ptr_eq(&next_recording, &pairs[3]));
        assert!(pairs.iter().all(|p| Arc::strong_count(p) > 1));
        drop(prior_fence);
        assert_eq!(Arc::strong_count(&pairs[0]), 1);
        assert!(pairs[1..].iter().all(|p| Arc::strong_count(p) > 1));
        drop((sdk_previous, queued_frame, next_recording));
    }

    #[test]
    fn latest_rejected_submission_cannot_reuse_an_earlier_good_snapshot() {
        let mut n = Notes::new();
        n.note(Note { id: 1, frame: 1, inputs: Some(10) });
        n.note(Note { id: 2, frame: 1, inputs: None });
        n.submit(1);
        n.submit(2);
        assert_eq!(n.take(1), Some(None));
    }

    #[test]
    fn repeated_execution_poisons_only_that_frame_even_after_another_note() {
        let mut n = Notes::new();
        n.note(Note { id: 1, frame: 1, inputs: 10 });
        n.note(Note { id: 2, frame: 1, inputs: 20 });
        n.note(Note { id: 3, frame: 2, inputs: 30 });
        n.repeated(1);
        n.submit(2);
        n.submit(3);
        assert_eq!(n.take(1), None);
        assert_eq!(n.take(2), Some(30));
    }

    #[test]
    fn snapshots_accept_observed_compatible_formats_and_reject_unproven_shapes() {
        let desc = |format, flags| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1280,
            Height: 720,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
            ..Default::default()
        };
        let depth = desc(DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let motion = desc(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        let good = Shape::from_desc(depth, motion, [1280, 720]).unwrap();
        assert_eq!(good.size, [1280, 720]);
        assert_eq!(good.logical_bytes(), 11_059_200);
        assert_eq!(good.flags[0], D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0);
        assert!(Shape::from_desc(depth, motion, [1281, 720]).is_none());
        assert!(Shape::from_desc(depth, D3D12_RESOURCE_DESC { Width: 640, ..motion }, [640, 720]).is_none());
        assert!(Shape::from_desc(depth, D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 2, Quality: 0 }, ..motion }, [1280, 720]).is_none());
        assert!(Shape::from_desc(D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, ..depth }, motion, [1280, 720]).is_none());
        assert!(Shape::from_desc(D3D12_RESOURCE_DESC { Width: 3840, Height: 2160, ..depth }, D3D12_RESOURCE_DESC { Width: 3840, Height: 2160, ..motion }, [3840, 2160]).is_none());
    }

    #[test]
    fn idle_trim_starts_when_the_final_lease_is_gone_and_requires_pressure() {
        let start = Instant::now();
        let mut idle = None;
        assert!(!cold(&mut idle, false, start, true, true));
        assert!(!cold(&mut idle, true, start, true, false));
        assert!(!cold(&mut idle, true, start + Duration::from_secs(9), true, false));
        assert!(!cold(&mut idle, true, start + Duration::from_secs(20), false, false));
        assert!(cold(&mut idle, true, start + Duration::from_secs(20), true, false));
        assert!(!cold(&mut idle, false, start + Duration::from_secs(21), true, true));
        assert_eq!(idle, None);
        assert!(!cold(&mut idle, true, start + Duration::from_secs(22), true, false));
        assert!(cold(&mut idle, true, start + Duration::from_secs(22), false, true));
    }
}
