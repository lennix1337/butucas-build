//! Work a list defers to the submission: copies of title memory, constants,
//! fills, read-backs and refreshes, and `run_deferred` that carries them out
//! once the submission is joined.
//! Recorded on the list threads; run on the submit thread. Guards rule 1:
//! title memory is read at the submission, not at recording, and rule 3:
//! each byte moves once. Neighbours: `deferred_copy`, `refresh`, `prep`.

use super::*;

/// What a list does on the CPU when it is submitted: copies between host
/// memory regions (title buffers, upload buffers and buffer copies), and
/// the upload buffers its GPU commands read, kept until the list is reset.
#[derive(Default)]
pub(super) struct Deferred {
    /// Destination, source, bytes.
    pub(super) copies: Steps,
    /// Buffer, its mapping, its size ([`upload_class`]) and whether it is a
    /// shared buffer ([`Host::shared_buffer`]) and not an upload one.
    pub(super) uploads: Vec<(ID3D12Resource, usize, u64, bool)>,
    /// Standalone upload footprints kept through this list's fence (movie planes).
    pub(super) plane_uploads: Vec<(Chunk, u64)>,
    /// Title textures whose upload the list's prelude records if the check at
    /// submission finds it due (`crate::texture::prelude_uploads`).
    pub(super) prelude_uploads: Vec<crate::texture::PreludeUpload>,
    /// With `VICTORY_COPY_SKIP`: the host copies (by address) the list took
    /// to a state something writes in, as it recorded them.
    pub(super) wrote: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// With `VICTORY_COPY_SKIP`: the alias copies the prelude records if the
    /// stamps say they are due ([`crate::texture::alias`]).
    pub(super) aliases: Vec<crate::texture::AliasCopy>,
    /// The bytes of `uploads` (counted in [`ALIVE`] while they are held).
    pub(super) upload_bytes: u64,
    /// Host objects the list's commands name (pipelines, root signatures,
    /// descriptor heaps): the title may release its objects before it
    /// submits the list.
    pub(super) kept: Vec<windows::core::IUnknown>,
    pub(super) resource_kept: Option<Box<resource_keep::Cache>>,
    /// The photo's copy of the upscaler's output, if this list holds the
    /// upscaling and a photo asked for it ([`crate::photo`]); published once
    /// the list has run, in `read_backs`.
    pub(super) photo: Option<crate::photo::Scene>,
    /// Records of ours the list's commands name (ray tracing's structures), let go at its reset.
    pub(super) held: Vec<Box<dyn std::any::Any + Send>>,
    /// Bounded, separate namespace for exact position owners pinned in `held`.
    /// Never retained across a recording reset or allocated on the old path.
    pub(super) rt_position_ids: Option<Box<[usize; 16]>>,
    /// Accesses to the shared native acceleration structures and positions pool.
    pub(super) rt_read: bool,
    pub(super) rt_write: bool,
    /// Native BVH post-build producers, attached to this exact recording.
    pub(super) rt_posts: Vec<std::sync::Arc<crate::rt::PostBuild>>,
    /// Immutable TLAS producer occurrences in native command order.
    pub(super) rt_tops: Vec<std::sync::Arc<crate::rt::TopBuild>>,
    /// Immutable BLAS translation table upload pair, scoped to this exact
    /// recording. A weak identity prevents ABA without pinning old BLAS.
    /// Never move this field into reset_with_storage's recycled bookkeeping.
    pub(super) rt_live_upload: Option<(std::sync::Weak<crate::rt::Live>, (u64, u64))>,
    /// Ordinary CPU-copy witnesses, tied to the unjoined recording's step.
    pub(super) rt_copy_observations: Vec<(usize, crate::rt::CopyObservation)>,
    /// Private XeSS snapshots only: detached lists can relinquish these at
    /// their completed GPU flight, independently of allocator burial lag.
    pub(super) xess_snapshots: Vec<crate::streamline::XessListLease>,
    /// Native SR's temporal state must execute in its SDK recording order.
    pub(super) xess_sr: Vec<crate::xess::sr::Submission>,
    /// What [`HostList::first`] has seen since the reset.
    pub(super) kept_ids: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// The pipelines [`HostList::bind_pipeline`] kept, by address.
    pub(super) bound: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// Buffer ranges refreshed since the last title copy (host copy,
    /// address, bytes): refreshing them again would find the same bytes.
    pub(super) refreshed: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    /// Ranges declared written by shaders since the list last wrote title
    /// memory (host copy, address, bytes): declaring them again would
    /// change nothing.
    pub(super) gpu_written: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    /// With the store marks (`crate::marks`): of those, the ranges some draw declared that is not
    /// a marked one, for the life of the list (not cleared with the rest: a title write does not
    /// make a range's next declaration marked).
    pub(super) unmarked: std::collections::HashMap<(usize, usize, usize), std::sync::Arc<crate::shadow::Shadow>, std::hash::BuildHasherDefault<AddressHash>>,
    /// With the marks' census: first reason, or bounded distinct reasons for blocker auditing.
    pub(super) unmarked_why: std::collections::HashMap<(usize, usize, usize), marks_plan::Blockers, std::hash::BuildHasherDefault<AddressHash>>,
    /// With the marks' check: the copies (by address) and the hashes of the marked programs that
    /// declared ranges of them.
    pub(super) marked_by: Vec<(usize, String)>,
    /// With the marks' check: the views marked programs store through (copy by address, title
    /// address, bytes), to tell a piece nobody marked that lies in one from one that does not.
    pub(super) marked_views: Vec<(usize, u64, u64)>,
    /// Scratch memory [`HostList::fill_scratch`] fills since the list last
    /// wrote title memory (source, bytes): its host address.
    pub(super) filled: std::collections::HashMap<(usize, usize), u64, std::hash::BuildHasherDefault<AddressHash>>,
    /// Title memory the steps recorded so far write, in their order: what a
    /// table made afresh holds of constant buffers is as of its place among
    /// them ([`HostList::written_over`]).
    pub(super) written: Vec<(usize, usize)>,
    /// With `VICTORY_TABLES_INPLACE` (`host/inplace_notes.rs`): the constant buffers (address,
    /// end) the list's draws read in place, and whether a write recorded after one touched it.
    pub(super) inplace: Vec<(usize, usize)>,
    pub(super) inplace_hazard: bool,
    /// Textures whose contents the list brings up to date.
    pub(super) textures: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// Bottom-of-pipe writes, done once the list has run: address, what,
    /// bytes.
    pub(super) writes: Vec<(usize, crate::queue::Written, usize)>,
    /// Textures read back (texture to buffer copies), done once the list
    /// has run: the host buffer the list copies the texels into, the title
    /// memory they go to, the bytes of a row, the rows, the title's row
    /// pitch.
    pub(super) backs: Vec<(ID3D12Resource, usize, [usize; 3])>,
    /// GPU argument snapshots owned by this recording through its last use.
    #[cfg(feature = "diagnostics")]
    pub(super) indirect_trace: crate::indirect::trace::Recording,
    /// Title textures of the kinds copied back ([`crate::texback`]) that
    /// the list's shaders write, copied when the list closes.
    pub(super) back_wanted: Vec<crate::texback::Target>,
    /// Those copies, whose texels go to title memory once the list has run.
    pub(super) texture_backs: Vec<crate::texback::Back>,
    /// `VICTORY_COPYBACK` ([`crate::copyback`]): the host copies the list takes to a write state, by address, and the
    /// buffers its copies go into, held until it is reset.
    pub(super) card_written: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    pub(super) copy_back: crate::copyback::Held,
    /// Whether the indirect-work budget is zeroed for this recording (a
    /// step on the CPU, or in the list for the card's copy).
    pub(super) budget_zeroed: bool,
    /// The indirect scratch buffer (`HostList::indirect_args`, by its
    /// interface pointer) that a clamp in this recording left readable as
    /// indirect arguments; 0 if none. It stays readable until the next
    /// clamp into it ([`HostList::indirect_state`]).
    pub(super) indirect_readable: usize,
    /// What the submitting thread would work out from the steps above for
    /// each submission, made when the list closes (`VICTORY_LIST_SUMMARY`,
    /// [`summary`]). Reset with the rest.
    pub(super) summary: Option<std::sync::Arc<summary::Summary>>,
    /// Copies at their place in the list, in order (destination from, to,
    /// source), for fills behind them ([`place::forward`]); `usize::MAX` as
    /// the source: something else wrote there since.
    pub(super) forward: Vec<(usize, usize, usize)>,
    /// With `VICTORY_FILLS_AT_CLOSE`: the fills made when the list closed.
    pub(super) early: Option<fills_early::Early>,
}

impl Deferred {
    /// Where a fill of `len` bytes at `src` reads them ([`place::forward`]).
    pub(super) fn forwarded(&self, src: usize, len: usize) -> usize {
        if len == 0 {
            return src;
        }
        match self.forward.iter().rev().find(|f| f.0 < src + len && src < f.1) {
            Some(&(from, to, at)) if at != usize::MAX && from <= src && src + len <= to => {
                place::FORWARDED.fetch_add(1, Ordering::Relaxed);
                at + (src - from)
            }
            _ => src,
        }
    }

    /// The list writes `[from, to)` from here on otherwise than by a copy at
    /// its place: fills behind this read nothing in its stead there.
    pub(super) fn unforward(&mut self, from: usize, to: usize) {
        if self.forward.is_empty() {
            return;
        }
        let len = |f: &(usize, usize, usize)| f.1 - f.0;
        for f in &mut self.forward {
            if f.2 != usize::MAX && f.2 < to && from < f.2 + len(f) {
                f.2 = usize::MAX;
            }
        }
        if self.forward.iter().any(|f| f.0 < to && from < f.1) {
            self.forward.push((from, to, usize::MAX));
        }
    }
}

// SAFETY: `Deferred` holds free-threaded D3D12 COM objects kept alive until the
// list resets, and is only accessed behind `HostList::deferred`'s `Mutex`.
unsafe impl Send for Deferred {}

impl Deferred {
    /// Holds `buffer` (`size` bytes of upload memory) until the list is
    /// reset.
    pub(super) fn hold_upload(&mut self, buffer: ID3D12Resource, data: *mut u8, size: u64, shared: bool) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push((buffer, data as usize, size, shared));
    }

    /// The step recorded last writes title memory from `at` to `end`: what
    /// was brought up to date before it is not any more.
    pub(super) fn title_written(&mut self, at: usize, end: usize) {
        self.written.push((at, end));
        if !self.inplace.is_empty() && self.inplace.iter().any(|&(from, to)| from < end && at < to) {
            self.inplace_hazard = true;
        }
        self.refreshed.clear();
        self.gpu_written.clear();
        self.filled.clear();
    }
}

impl Drop for Deferred {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.plane_uploads));
        let held = self.uploads.len() as u64;
        // A card step's fill names its upload buffer (`FillTo::Buffer`), so
        // with the steps still held every buffer counted two references and
        // was freed, not kept: 100 of 20,000 taken from the pool (up1-1128-0440).
        if upload_pool() {
            drop(std::mem::take(&mut self.copies));
        }
        give_uploads(std::mem::take(&mut self.uploads));
        ALIVE[6].fetch_sub(held, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
        // The list has run (or never will): its read-back buffers go to the
        // pool (see `give_read_backs` for which thread, after which fence).
        if readback_pool() {
            let backs = std::mem::take(&mut self.backs).into_iter().map(|(buffer, _, _)| buffer);
            let textures = std::mem::take(&mut self.texture_backs).into_iter().map(crate::texback::Back::into_buffer);
            give_read_backs(backs.chain(textures));
        }
    }
}

impl HostList {
    pub(super) fn deferred_mutex(&self) -> &crate::light::Light<Deferred> {
        &self.deferred
    }

    pub(super) fn deferred(&self) -> crate::light::LightGuard<'_, Deferred> {
        self.deferred.guard()
    }

    /// Copies `len` bytes from `src` to `dst` when the list is submitted.
    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize) {
        self.defer_copy_observed(dst, src, len, None);
    }

    pub(crate) fn defer_copy_observed(&self, dst: *mut u8, src: *const u8, len: usize, observation: Option<crate::rt::CopyObservation>) {
        // (A copy to a piece is made on the card, [`HostList::pieces_copy`]; a source there is read from its system copy.)
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as *const u8;
        let mut deferred = self.deferred();
        COPIES_JOINED[0].fetch_add(1, Ordering::Relaxed);
        let index = deferred.copies.len();
        let joined = deferred.record_copy(dst as usize, src as usize, len, join_copies());
        if !joined && let Some(observation) = observation {
            deferred.rt_copy_observations.push((index, observation));
        }
        self.changed_something();
    }

    /// Copies `len` bytes of title memory at `src` into the list's upload
    /// memory at `dst` when the list is submitted.
    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize) {
        let mut deferred = self.deferred();
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Fill) as usize;
        let src = deferred.forwarded(src, len);
        deferred.copies.push(Step::Fill(dst as usize, src, len, None));
    }

    /// As [`HostList::defer_fill`], for upload memory that only `slot` (a
    /// title heap's address, and the slot) shows.
    pub(crate) fn defer_constants(&self, dst: *mut u8, src: *const u8, len: usize, slot: (usize, u32)) {
        let mut deferred = self.deferred();
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Constants) as usize;
        let src = deferred.forwarded(src, len);
        deferred
            .copies
            .push(Step::Fill(dst as usize, src, len, Some(card_steps::FillTo::Slot(slot.0, slot.1))));
    }

    /// As [`HostList::defer_constants`] for a constant buffer whose `slot`
    /// shows its bytes in `shadow`, a host copy in the card's memory
    /// ([`crate::port_cbv::card_on`]): filled into `scratch` (its memory at
    /// `dst`, its address on the card, the bytes) only where the submission
    /// is in the way ([`card_steps::views`]).
    pub(crate) fn defer_constants_viewed(
        &self,
        dst: *mut u8,
        src: *const u8,
        slot: (usize, u32),
        shadow: std::sync::Arc<crate::shadow::Shadow>,
        scratch: (ID3D12Resource, u64, u32),
    ) {
        let len = scratch.2 as usize;
        let mut deferred = self.deferred();
        let src = crate::pieces::readable(src as u64, len as u64, crate::pieces::Reader::Constants) as *const u8;
        let at = deferred.forwarded(src as usize, len);
        // (A forwarded one is always filled: the host copy it would show
        // holds another's bytes.)
        let view = std::sync::Arc::new(card_steps::Viewed::new(slot, shadow, scratch, at == src as usize));
        deferred.copies.push(Step::Fill(dst as usize, at, len, Some(card_steps::FillTo::View(view))));
    }

    /// As [`HostList::defer_fill`], for the beginning of a buffer
    /// [`HostList::upload`] made.
    pub(crate) fn defer_fill_buffer(&self, buffer: &ID3D12Resource, dst: *mut u8, src: *const u8, len: usize) {
        let to = (card_steps::stage() > 1).then(|| card_steps::FillTo::Buffer(buffer.clone()));
        let mut deferred = self.deferred();
        let src = deferred.forwarded(src as usize, len);
        deferred.copies.push(Step::Fill(dst as usize, src, len, to));
    }

    /// Brings `[address, address + len)` of a buffer's host copy up to date
    /// when the list is submitted (once per range until a title copy
    /// intervenes), keeping the copy alive until the list is reset.
    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if deferred.refreshed.insert(key) {
            deferred
                .copies
                .push(Step::Refresh(shadow.clone(), address, len));
        }
    }

    /// Brings every member of `set` up to date when the list is submitted
    /// ([`Step::RefreshSet`], `VICTORY_REFRESH_SET`). Not noted in
    /// `Deferred::refreshed`: the set is pushed once per list and count of
    /// copies, and a plain refresh of one of its ranges that someone else
    /// pushes only repeats what the set does, which a refresh tolerates.
    pub(crate) fn defer_refresh_set(&self, set: &std::sync::Arc<sets::CopySet>) {
        if set.members().is_empty() {
            return;
        }
        self.deferred().copies.push(Step::RefreshSet(set.clone()));
    }

    /// With the store marks' check: a covered draw stores through these views.
    pub(crate) fn note_marked_views(&self, views: &[crate::marks::Bound]) {
        let mut deferred = self.deferred();
        for v in views {
            let view = (v.shadow, v.address, v.len);
            if !deferred.marked_views.contains(&view) {
                deferred.marked_views.push(view);
            }
        }
    }

    /// Shaders of the list write `[address, address + len)` of a buffer's
    /// host copy: copied back into title memory once the list has run.
    /// Declared once until the list next writes title memory (but with
    /// `VICTORY_DECLARE_ONCE=0`): the dispatches of a frame declared the
    /// same ranges thousands of times, each a step of its own.
    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        // The store marks: a range only a marked draw declared is one whose compare may leave
        // out the pieces nothing marked; any other declaration of it says the compare is whole.
        marks_plan::declared(&mut deferred, shadow, key);
        if deferred.gpu_written.insert(key) || !declare_once() {
            deferred.copies.push(Step::GpuWrite(shadow.clone(), address, len));
        }
        // (A shader may write over what a copy at its place put there.)
        if deferred.forward.iter().any(|f| f.0 < address + len && address < f.1) {
            deferred.forward.push((address, address + len, usize::MAX));
        }
    }

    /// A read back: once the list has run, `rows` rows of `row` bytes go
    /// from `buffer` (rows 256-byte pitched, see `PlacedFootprint::host_rows`)
    /// to title memory at `dst`, pitched `pitch`. The buffer lives until
    /// the list is reset.
    pub(crate) fn defer_read_back(&self, buffer: ID3D12Resource, dst: *mut u8, [row, rows, pitch]: [usize; 3]) {
        self.deferred().backs.push((buffer, dst as usize, [row, rows, pitch]));
    }

    /// Stores `what` (`bytes` of it) at `dst` once the list has run.
    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        // At a piece's address (`crate::pieces`): not memory; refused (counted).
        if crate::pieces::holds(dst as u64, bytes as u64) {
            crate::pieces::refused(crate::pieces::Refused::ListWrite, dst as u64, bytes as u64);
            return;
        }
        self.deferred().writes.push((dst as usize, what, bytes));
    }
}

impl HostList {
    /// Runs `work` when the list is submitted, in order with its copies.
    /// `work` may write `len` bytes of title memory at `to` (refreshes after
    /// it copy again).
    pub(crate) fn defer(&self, to: usize, len: usize, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.title_written(to, to.saturating_add(len));
        drop(deferred);
        self.changed_something();
    }

    /// How many writes of title memory the list's steps make so far.
    pub(crate) fn writes_recorded(&self) -> usize {
        self.deferred().written.len()
    }

    /// Whether a write of the list's steps after its first `since` touches
    /// one of `ranges` (address, bytes).
    pub(crate) fn written_over(&self, since: usize, mut ranges: impl Iterator<Item = (usize, usize)>) -> bool {
        let deferred = self.deferred();
        let new = deferred.written.get(since..).unwrap_or_default();
        !new.is_empty() && ranges.any(|(at, len)| new.iter().any(|&(from, to)| from < at + len && at < to))
    }

    /// As [`HostList::defer`], for work that writes only host memory.
    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work), (0, 0)));
    }

    /// As [`HostList::defer_host`], for work that reads `len` bytes of title
    /// memory at `from`.
    pub(crate) fn defer_host_read(&self, from: usize, len: usize, work: impl Fn() + Send + 'static) {
        self.deferred().copies.push(Step::Host(Box::new(work), (from, from + len)));
    }

    /// Brings a texture's staging buffer up to date when the list is
    /// submitted, keeping it alive until the list is reset.
    pub(crate) fn defer_texture(&self, staging: std::sync::Arc<crate::texture::Staging>) {
        self.deferred().copies.push(Step::Texture(staging));
    }

    /// [`HostList::defer_texture`] of a texture whose upload the list's
    /// prelude records if the check finds it due
    /// (`crate::texture::prelude_uploads`; [`HostList::prelude_uploads`]).
    pub(crate) fn defer_prelude_upload(&self, upload: crate::texture::PreludeUpload) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Texture(upload.staging()));
        deferred.prelude_uploads.push(upload);
    }

    /// At submission, after the list's steps: the textures whose upload its
    /// prelude records, each with whether it is the first upload into its
    /// host copy. Their staging buffers are refreshed first (those the
    /// submission's steps left pending). Ported from
    /// Belobug/VIctory-Belobug-AMD 5d6bd84.
    pub(super) fn prelude_uploads(&self, batch: &mut Batch) -> Vec<(crate::texture::PreludeUpload, bool)> {
        let waiting = self.deferred().prelude_uploads.clone();
        if waiting.is_empty() {
            return Vec::new();
        }
        batch.refresh_textures();
        waiting
            .into_iter()
            .filter_map(|upload| upload.finish_refresh().map(|first| (upload, first)))
            .collect()
    }

    /// A copy source owned exclusively by this list until reset after its
    /// last execution. A different list can prepare its movie plane concurrently.
    pub(crate) fn plane_upload(
        &self,
        size: u64,
        read: (usize, usize),
        fill: impl Fn(usize) + Send + 'static,
    ) -> Option<ID3D12Resource> {
        let chunk = take_chunk(host()?, size, None)?;
        let source = chunk.buffer.clone();
        let destination = chunk.data;
        let mut deferred = self.deferred();
        deferred.plane_uploads.push((chunk, size));
        deferred.copies.push(Step::Plane(read, Box::new(move || fill(destination))));
        Some(source)
    }

    /// Runs the list's submission-time steps; refreshes go into `batch`
    /// (the title's big buffers, a 174 MB one among them, are read by most
    /// lists of a submission, through many ranges). Copies and fills that
    /// `taken` names (by their place) are left out: they are done on the
    /// card ([`card_steps`]).
    pub(super) fn run_deferred(&self, batch: &mut Batch, air: &[(usize, usize)], taken: impl Fn(usize) -> bool) -> workload_receipt::Cpu {
        let mut workload = workload_receipt::Cpu::default();
        let workload_on = workload_receipt::enabled();
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        // Includes the steps' own work.
        let _walk = lean::walking(lean::Walk::RunDeferred);
        // How many steps of each kind the list has, counted once at the end.
        let mut kinds = [0u64; lean::KINDS];
        // `VICTORY_FILLS_AT_CLOSE`: the fills made at the close that the journal says stand.
        let early = if fills_early::on() { self.fills_standing() } else { Vec::new() };
        // The time and the bytes of the copies and fills, some 13,000 a
        // frame between 20,000 refreshes: summed here and added once.
        let (mut us, mut bytes) = (std::time::Duration::ZERO, 0u64);
        #[cfg(feature = "diagnostics")]
        let (mut copies, mut refreshes, mut refreshed) = (0u64, 0u64, 0u64);
        // `VICTORY_FILLS_BESIDE` (see `beside::fills_on`): read once a list.
        let beside = beside::fills_on() && wide_fills();
        let deferred = self.deferred();
        // The walk already owns the steps. Borrow their matching summary
        // under this guard; do not acquire the list a second time or build
        // a front/span plan merely to count the very steps we walk here.
        let counted = summary::walk_kinds(&deferred, summary::list_summary());
        for (i, step) in deferred.copies.iter().enumerate() {
            if counted.is_none() {
                kinds[step.kind() as usize] += 1;
            }
            if matches!(step, Step::Copy(..) | Step::Fill(..)) && taken(i) {
                if workload_on {
                    match step { Step::Copy(_, _, n) | Step::Fill(_, _, n, _) => workload.note(3, *n), _ => {} }
                }
                if let Some((_, observation)) = deferred.rt_copy_observations.iter().find(|(index, _)| *index == i) {
                    observation.refuse();
                }
                continue;
            }
            let (started, copied) = match step {
                &Step::Copy(dst, src, len) => {
                    send_thread::wait_taken_of(dst, dst + len);
                    let started = std::time::Instant::now();
                    #[cfg(feature = "diagnostics")]
                    {
                        copies += 1;
                    }
                    if beside {
                        batch.fill_before((dst, len), (src, len));
                    } else {
                        batch.fill();
                    }
                    // The pages the copy will write: what a refresh kept
                    // ahead of it keeps if they are not among them.
                    let over = lean::title_write_range().then(|| crate::watch::written_ranges(dst, len));
                    batch.title_written(lean::Cause::Copy, over.as_deref());
                    crate::port::copied(dst, src, len);
                    // Renderer port #7: into a heap's records, the rounds
                    // asked earlier did not see it.
                    if crate::descriptor::in_shader_heap(dst, len) {
                        crate::port_journal::prep_wrote();
                    }
                    let observed = deferred.rt_copy_observations.iter().find(|(index, _)| *index == i)
                        .and_then(|(_, o)| o.begin(dst, src, len).map(|mapping| (o, mapping)));
                    let whole = copy_mapped(dst as *mut u8, src as *const u8, len, true);
                    if workload_on { workload.note(if whole { 0 } else { 2 }, len); }
                    if whole && let Some((observation, mapping)) = observed {
                        observation.finish(mapping);
                    }
                    // With the submission's one asking: the journal learns it.
                    crate::watch::wrote(dst, len);
                    batch.kept_checked();
                    // What the card holds there may be another value although
                    // ours did not change.
                    if send::own() {
                        crate::shadow::send_copied(dst, len);
                    }
                    (started, len)
                }
                &Step::Fill(dst, src, len, ref to) => {
                    if let Some(card_steps::FillTo::View(v)) = to {
                        if v.viewed() {
                            if workload_on { workload.note(4, len); }
                            continue;
                        }
                        // Filled after all: the slot shows the fill's memory.
                        let (buffer, gpu, size) = &v.scratch;
                        crate::descriptor::constant_slot(v.slot.0, v.slot.1, buffer, *gpu, *size);
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        copies += 1;
                        crate::origin::filled(src, len);
                    }
                    if matches!(to, Some(card_steps::FillTo::Slot(..))) && crate::draw::native_census::on() {
                        crate::draw::native_census::again(2, src as u64, len as u32);
                    }
                    crate::port::filled(src, len);
                    if !early.is_empty() && early.binary_search(&i).is_ok() {
                        if workload_on { workload.note(5, len); }
                        bytes += len as u64;
                        continue;
                    }
                    if wide_fills() {
                        if workload_on { workload.note(6, len); }
                        batch.note_fill(dst, src, len);
                        bytes += len as u64;
                        if beside {
                            batch.hand_fills();
                        }
                        continue;
                    }
                    let started = std::time::Instant::now();
                    let whole = copy_mapped(dst as *mut u8, src as *const u8, len, false);
                    if workload_on { workload.note(if whole { 1 } else { 2 }, len); }
                    (started, len)
                }
                Step::Placed(p) => {
                    send_thread::wait_taken_of(p.dst, p.dst + p.len);
                    let started = std::time::Instant::now();
                    if crate::descriptor::in_shader_heap(p.dst, p.len) {
                        crate::port_journal::prep_wrote();
                    }
                    // `VICTORY_PLACED_NO_BAR_READ=1` (off by default, live with `VICTORY_AB`): a placed copy
                    // whose source lies in `native_r2`'s card memory (`p.from.is_none()`) already ran on the
                    // card and declared `p.dst` as GPU-written (`place.rs:550`). Skip reading `p.src` back
                    // over the BAR on the submitting thread (`native_r2::stream_read`, ~5.9% of submit).
                    let skip_bar = p.on_card_source()
                        && crate::toggled_off!("VICTORY_PLACED_NO_BAR_READ");
                    let free = !skip_bar && !touches(air, p.src, p.src + p.len) && !touches(air, p.dst, p.dst + p.len);
                    if beside {
                        batch.fill_before((p.dst, p.len), (p.src, p.len));
                    } else {
                        batch.fill();
                    }
                    // (The copies the threads refresh are theirs until here.)
                    batch.wait_writes();
                    if free {
                        let over = lean::title_write_range().then(|| crate::watch::written_ranges(p.dst, p.len));
                        batch.title_written(lean::Cause::Placed, over.as_deref());
                    }
                    if let Some(bytes) = p.prepare(free) {
                        batch.placed.push((p.shadow.clone(), p.dst, bytes));
                    }
                    if free {
                        batch.kept_checked();
                    }
                    (started, p.len)
                }
                Step::Refresh(shadow, address, len) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        refreshes += 1;
                        refreshed += *len as u64;
                    }
                    batch.add(shadow, *address, *len);
                    continue;
                }
                Step::RefreshSet(set) => {
                    batch.add_set(set);
                    continue;
                }
                Step::Run(work) | Step::Host(work, _) => {
                    batch.fill();
                    batch.wait_writes();
                    #[cfg(feature = "diagnostics")]
                    let started = std::time::Instant::now();
                    if matches!(step, Step::Run(_)) {
                        send_thread::wait_taken();
                        batch.title_written(lean::Cause::Run, None);
                        // (It may write anywhere, a heap's records too.)
                        crate::port_journal::prep_wrote();
                    }
                    let _step = crate::timeline::span("a step of ours");
                    // (Counted for the lists' steps line: the part of them
                    // that is neither refreshes nor copies, which was one
                    // number with the walk over the steps.)
                    let ours = lean::counting().then(std::time::Instant::now);
                    work();
                    if let Some(ours) = ours {
                        lean::ours(ours.elapsed());
                    }
                    // It wrote title memory, where is not known here: the
                    // submission's one asking ends, later refreshes ask anew.
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                        ask_line::end();
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, started.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    // The shaders start from the title's data: this copy's
                    // pending refresh first. The other copies' wait for
                    // the next flush of all (flushing all of them at every
                    // range a dispatch writes made thousands of write-watch
                    // askings a frame).
                    batch.flush_one(shadow);
                    // With [`lean::declare_across`]: a range an earlier list
                    // of this submission declared to the copy is not
                    // declared again, unless title memory was written since.
                    let repeat = lean::declare_across() && !batch.declared.first(std::sync::Arc::as_ptr(shadow) as usize, *address, *len);
                    if lean::declare_across() {
                        lean::declared(repeat);
                    }
                    #[cfg(feature = "diagnostics")]
                    let snapshot = std::time::Instant::now();
                    if !repeat {
                        shadow.writing(*address, *len);
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::GpuWrites, 1);
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::Texture(staging) => {
                    if batch.texture_due(staging) {
                        batch.due.push(staging.clone());
                        if !wide_textures() {
                            batch.refresh_textures();
                        }
                    }
                    continue;
                }
                Step::Plane((_, len), fill) => {
                    let started = std::time::Instant::now();
                    fill();
                    PREPARING[2].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                    PREPARING[3].fetch_add(*len as u64, Ordering::Relaxed);
                    continue;
                }
            };
            us += started.elapsed();
            bytes += copied as u64;
        }
        drop(deferred);
        lean::census(counted.as_ref().unwrap_or(&kinds));
        PREPARING[0].fetch_add(us.as_micros() as u64, Ordering::Relaxed);
        PREPARING[1].fetch_add(bytes, Ordering::Relaxed);
        SPLIT[7].fetch_add(us.as_nanos() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            add(C::Copies, copies);
            add(C::CopyBytes, bytes);
            add(C::Refreshes, refreshes);
            add(C::RefreshBytes, refreshed);
        }
        workload
    }
}
