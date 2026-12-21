//! Host work recorded into a title's command list in place of a console
//! library's (NVIDIA DLSS in place of the title's FidelityFX upscaler, see
//! `victory_hle::modules::fidelityfx`): the host device, and a way to record
//! at the place in the title's list where the library was called.
//!
//! With `VICTORY_THIN=1` the title's list calls are only written down and
//! translated later by threads of ours (`crate::list::thin`): the work is
//! written down too, as a closure, and runs there in its turn, on the list
//! of ours the recording goes to. Without it the work runs at once on the
//! title list's host list. Either way it sees the host list as the title's
//! commands before it left it, and what it binds (heaps, root signatures,
//! pipeline) is set again before the list's next draw or dispatch.

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};

use crate::host::HostList;
use crate::object::This;

/// What host work gets: the host list, and title textures' host copies in
/// the states it needs.
pub struct Work<'a> {
    list: &'a HostList,
}

/// A host texture, as [`Work::texture`] gives it.
pub type Texture = ID3D12Resource;

/// Host work for a title list: runs once, on the thread that records it.
pub type Job = Box<dyn FnOnce(&Work) + Send>;

/// Host resource states (`D3D12_RESOURCE_STATES`).
pub const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
pub const UNORDERED_ACCESS: u32 = 0x8;

impl<'a> Work<'a> {
    pub(crate) fn new(list: &'a HostList) -> Self {
        Work { list }
    }

    /// The host list, open for recording.
    pub fn list(&self) -> &ID3D12GraphicsCommandList {
        &self.list.list
    }

    /// The host copy of title texture `resource` (its address), brought up
    /// to date as a compute shader's view of it would be (title memory, an
    /// alias, a depth texture's colour twin), then moved to `state`. `None`
    /// for a buffer, or if the host copy cannot take that state.
    pub fn texture(&self, resource: usize, state: u32) -> Option<ID3D12Resource> {
        let resource = resource as This;
        let texture = crate::resource::host_resource(resource)?.clone();
        let aliased = crate::resource::alias_of(resource)
            .is_some_and(|source| crate::texture::alias(self.list, resource, source));
        if !aliased && crate::texture::title_written(&texture) {
            crate::texture::upload_from(self.list, resource, 0);
        }
        self.list.twin_use(resource, false, state == UNORDERED_ACCESS);
        if crate::host::legal_state(&texture, state) != state {
            return None;
        }
        crate::list::ensure_state(self.list, resource, state);
        self.list.keep(&texture);
        Some(texture)
    }

    /// Moves title texture `resource` to host state `state` (back where the
    /// title's next commands expect it).
    pub fn put(&self, resource: usize, state: u32) {
        crate::list::ensure_state(self.list, resource as This, state);
    }

    /// The work wrote title texture `resource` on the card: its contents are
    /// the host copy's, not title memory's.
    pub fn written(&self, resource: usize) {
        crate::texture::host_written(resource as This);
    }

    /// Diagnostic join only: the successful SR recording's observation and
    /// exact existing output allocation, not its eventual displayed content.
    pub fn note_warp_recording(&self, serial: u64, claim: Option<&std::sync::Arc<crate::fg_cam::WarpRecordingClaim>>, resource: usize, output: &Texture) {
        if serial == 0 || !self.ordered_direct() {
            if let Some(claim) = claim { claim.poison(); }
            return;
        }
        use windows::core::Interface;
        let Some(copy) = crate::resource::made_copy(resource as This).filter(|c| c.texture.as_raw() == output.as_raw()) else {
            if let Some(claim) = claim { claim.poison(); }
            return;
        };
        if let Some(claim) = claim { self.list.mark_warp_recording(claim.clone(), serial, copy.serial); }
        if !crate::fg_cam::warp_provenance_enabled() { return; }
        let Some(recording) = self.list.warp_workload_recording() else { return; };
        if crate::fg_cam::warp_provenance_row() {
            tracing::info!(serial, recording, output_copy = copy.serial, "warp diagnostic SR recorded (join V2 recording, not present)");
        }
    }

    /// Keep a library's temporal context alive until this recording is
    /// discarded or its GPU work has retired, including detached lists.
    pub fn hold(&self, context: Box<dyn std::any::Any + Send>) {
        self.list.hold(context);
    }

    /// With a photo asked for (`crate::photo`, `VICTORY_PHOTO_EXR` / `VICTORY_PHOTO_TIFF`):
    /// right after the upscaling wrote `output` (in unordered access, and left
    /// there), the card copies it, the colour before tone mapping, into a
    /// read-back buffer. Nothing is done, and nothing recorded, when no photo
    /// wants it: one relaxed load. The photo takes the copy when this list
    /// has run, and not if the recording is discarded.
    pub fn photo_scene(&self, output: &Texture, pre_exposure: f32) {
        if !crate::photo::scene_armed() || self.list.engine != crate::host::two_queues::Engine::Direct {
            return;
        }
        if let Some(scene) = crate::photo::record_scene(self.list(), output, pre_exposure) {
            self.list.keep_photo(scene);
        }
    }

    pub fn ordered_direct(&self) -> bool {
        crate::queue::line_on() && self.list.engine == crate::host::two_queues::Engine::Direct
            && !crate::host::async_compute::tracking()
    }

    pub fn mark_xess_sr(&self, ticket: crate::xess::sr::Submission) {
        self.list.mark_xess_sr(ticket);
    }

    /// Opt-in GPU timestamps around the actual SR Execute recording, not
    /// texture preparation, output restoration or FG. The caller owns the
    /// direct list until the synchronous SDK call returns. Off on the
    /// ordinary player path; reuse the flight recorder's bounded query pool.
    pub fn time_xess_sr<T>(&self, evaluate: impl FnOnce() -> T) -> T {
        let mut probe = if crate::host::stamps::pass_trace() && self.ordered_direct() {
            crate::host::stamps::probe(self.list())
        } else { None };
        let result = evaluate();
        crate::host::stamps::mark(&mut probe, self.list(), crate::flight::P_XESS_SR);
        crate::host::stamps::finish(probe, self.list());
        result
    }

    /// The replacement library may have recorded a partial dispatch. It is
    /// unsafe to submit this list or silently present an unwritten output.
    pub fn fail_xess_sr(&self, why: &str) -> ! {
        crate::host::fail(format_args!("XeSS-SR failed: {why}; select DLSS SR and report the log"))
    }

    /// Publish the successfully evaluated NGX inputs with their host list;
    /// frame generation may use them only after that list is submitted.
    pub fn note_xess(&self, presents: u64, depth: (usize, &Texture), motion: (usize, &Texture),
        camera: crate::streamline::plan::Camera, frame_ms: f32) {
        crate::streamline::note_xess(self.list, presents, (depth.0 as This, depth.1), (motion.0 as This, motion.1), camera, frame_ms);
    }
}

/// The host D3D12 device, made on first use; `None` without a host GPU.
pub fn host_device() -> Option<ID3D12Device> {
    crate::host::host().map(|h| h.device.clone())
}

/// Records `job` into title list `list` (its address) where the title's
/// commands stand now; false if it has none to record into.
pub fn record(list: usize, job: Job) -> bool {
    record_warp(list, None, job)
}

/// Carries the same exact observation claim into the immutable title
/// recording and the native SR closure. Non-thin routes refuse the claim.
pub fn record_warp(list: usize, claim: Option<std::sync::Arc<crate::fg_cam::WarpRecordingClaim>>, job: Job) -> bool {
    crate::list::external_warp(
        list as This,
        Box::new(move |host| {
            job(&Work::new(host));
            true
        }),
        claim,
    )
}

/// A title texture's host copy, prepared for `state`, and its actual state
/// at this point in `list`. A wider read state or a fixed rest state may
/// have been retained. SDK barriers must use that actual state and restore
/// it. The list holds this exact copy until reset. `None` for a buffer.
pub(crate) fn host_texture(list: &HostList, resource: This, state: u32) -> Option<(ID3D12Resource, u32)> {
    let copy = crate::resource::host_copy(resource)?;
    crate::list::ensure_state_copy(list, copy.clone(), state);
    let actual = list.recorded_texture_state(&copy)?;
    Some((copy.texture.clone(), actual))
}

/// A requested read can use a retained read superset, but a write or COMMON
/// must match exactly. The SDK still receives the actual state, not the
/// subset. Limit supersets to the texture read states we can identify.
pub(crate) const fn state_covers(actual: u32, wanted: u32) -> bool {
    const TEXTURE_READS: u32 = 0x20 | 0x40 | 0x80 | 0x800 | 0x2000;
    actual == wanted || (wanted != 0 && actual & !TEXTURE_READS == 0 && wanted & !actual == 0)
}

/// Prepares a title-authored input with the alias, upload and depth twin
/// rules a compute shader's resource view has in the renderer.
pub(crate) fn prepare_input(list: &HostList, resource: This) -> Option<()> {
    let texture = crate::resource::host_resource(resource)?;
    let aliased = crate::resource::alias_of(resource).is_some_and(|source| crate::texture::alias(list, resource, source));
    if !aliased && crate::texture::title_written(texture) {
        crate::texture::upload_from(list, resource, 0);
    }
    list.twin_use(resource, false, false);
    Some(())
}

/// The library wrote `resource` on the host: its contents are there, not in
/// title memory.
pub(crate) fn output_written(resource: This) {
    crate::texture::host_written(resource);
}

/// Sends what the title submitted (the line of submissions first) and
/// settles it, before a library lets go of resources the GPU may still use.
pub fn finish_submitted() {
    crate::queue::before_sync();
    crate::host::settle_for_fence();
}

#[cfg(test)]
mod tests {
    use super::state_covers;

    #[test]
    fn sdk_state_covers_only_exact_or_known_texture_read_supersets() {
        assert!(state_covers(0xc0, 0x40));
        assert!(state_covers(0xc0, 0x80));
        assert!(state_covers(0x8e0, 0x40));
        assert!(state_covers(0x8, 0x8));
        assert!(state_covers(0, 0));
        assert!(!state_covers(0x40, 0xc0));
        assert!(!state_covers(0, 0x40));
        assert!(!state_covers(0xc0, 0));
        assert!(!state_covers(0x48, 0x8));
        assert!(!state_covers(0x48, 0x40));
        assert!(!state_covers(0x440, 0x40));
        assert!(!state_covers(0x80000040, 0x40));
    }
}
