//! Mirroring the title's descriptor at a slot into a host view (`mirror`, `mirror_inner`,
//! `mirror_draw`): what the title wrote at slot `i` is read, and the slot is made from it.
//! Runs on the title's threads (view creation, descriptor copies) and on the list threads (`victory-list-*`).
//! Must not trust a slot read before the list was submitted; the submission looks again.
//! Neighbours: `listed.rs` (views named by a list), `make_views.rs`, `flip.rs`, `crate::descriptor::view_at`.

use super::*;
use crate::list::thin::census::{self as lc, Metric};

/// The exact title record consumed by a direct table entry. The speculative
/// translator must verify these same words, even if materialization falls
/// back to the ordinary mirror or the entry declares a UAV write.
#[derive(Clone, Copy)]
pub(crate) struct DrawRecord {
    handle: u64,
    words: [u32; 3],
}

impl DrawRecord {
    /// The handle has already been resolved to a slot of the title's heap.
    pub(crate) fn capture(handle: u64) -> Self {
        let words = RecordSource::Current(handle).words();
        crate::list::thin::looked_at(handle, words);
        Self { handle, words }
    }

    pub(crate) fn words(self) -> [u32; 3] {
        self.words
    }
}

/// Non-draw publication still reads the current title slot. A direct table
/// entry, however, carries the observation it already made through all paths.
#[derive(Clone, Copy)]
pub(super) enum RecordSource {
    Current(u64),
    Draw(DrawRecord),
    Remake(crate::rt::SlotPublication),
    /// The current record, made again though it has not changed: the host copy that
    /// answers for its memory has ([`HostHeap::follow_copy`]).
    Again(u64),
}

impl RecordSource {
    pub(super) fn handle(self) -> u64 {
        match self {
            Self::Current(handle) | Self::Again(handle) => handle,
            Self::Draw(record) => record.handle,
            Self::Remake(publication) => publication.handle,
        }
    }

    pub(super) fn words(self) -> [u32; 3] {
        match self {
            Self::Current(_) | Self::Remake(_) | Self::Again(_) => {
                // SAFETY: callers supply a descriptor slot in title memory.
                unsafe { (crate::native_r2::seen(self.handle()) as *const [u32; 3]).read_unaligned() }
            }
            Self::Draw(record) => record.words(),
        }
    }
}

/// A slot that waits to be made again ([`HostHeap::follow_copy`]).
#[derive(Clone, Copy)]
struct Follow {
    /// The host buffer it waits to show (its address).
    copy: usize,
    /// The frame a pass last asked about it.
    seen: u64,
    /// From this frame on, the lists recorded before are sent.
    sent: u64,
    /// The last submission begun or queued by then.
    until: Option<u64>,
    /// Made again and still not showing that copy.
    refused: bool,
}

/// By host heap and slot.
static FOLLOWING: std::sync::Mutex<std::collections::BTreeMap<(u64, u32), Follow>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Frames for a list recorded now to be sent (the swap chain's buffers).
const FOLLOW_FRAMES: u64 = 3;
/// Frames after which a wait no pass asked about is over.
const FOLLOW_FORGET: u64 = 8;
/// Waits kept before the old ones are dropped.
const FOLLOWING_MOST: usize = 4096;

/// Slots made again since the start because their memory had another host copy.
pub(crate) static HEAP_SLOTS_FOLLOWED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl HostHeap {
    /// `VICTORY_DIRECT_COPY_BATCH=1` (off by default, read once): batch `mirror_listed`
    /// descriptor staging lookups and `CopyDescriptors` across a draw's direct-table chunk
    /// (`BATCH = 32`) instead of taking `self.made` and calling `CopyDescriptorsSimple(1)`
    /// one slot at a time.
    pub(crate) fn direct_copy_batch() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| crate::switch::on("VICTORY_DIRECT_COPY_BATCH"))
    }

    /// Makes a direct-table slot from the exact record captured by the draw.
    pub(crate) fn mirror_draw(&self, recording: u64, index: u32, record: DrawRecord, listed: bool) -> Option<View> {
        lc::add(Metric::MirrorCall, 1);
        if listed {
            self.mirror_listed(recording, index, record)
        } else {
            self.mirror_inner(index, RecordSource::Draw(record), true, true)
        }
    }

    /// Batched fast path for `tables_direct_staged` (`VICTORY_DIRECT_COPY_BATCH=1`, `listed == true`):
    /// resolves up to 32 entries on the same non-sampler `HostHeap` in one `LIST_VIEWS` borrow,
    /// acquires the unique `self.made` shard locks in strictly ascending shard order, copies all
    /// uncached descriptors in a single `CopyDescriptors` call, and publishes them.
    pub(crate) fn mirror_draw_batch(
        &self,
        recording: u64,
        entries: &[(usize, u32, DrawRecord)],
        out: &mut [Option<View>],
    ) {
        if self.sampler || entries.len() < 2 {
            for &(out_idx, index, record) in entries {
                out[out_idx] = self.mirror_draw(recording, index, record, true);
            }
            return;
        }
        struct Ready {
            out_idx: usize,
            index: u32,
            key: u64,
            src: D3D12_CPU_DESCRIPTOR_HANDLE,
            twin_src: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
            stride: u32,
            address: u64,
            kept: Option<ID3D12Resource>,
            view: View,
        }
        let mut ready: [Option<Ready>; 32] = [const { None }; 32];
        let mut n_ready = 0usize;
        let mut fallbacks: [Option<(usize, u32, DrawRecord)>; 32] = [const { None }; 32];
        let mut n_fallbacks = 0usize;
        let mut need_list: [Option<(usize, u32, u64, DrawRecord)>; 32] = [const { None }; 32];
        let mut n_need = 0usize;
        // VICTORY_DIRECT_IDENTITY=1 (off, read once): a direct chunk resolves
        // already published producer identities under one registry read
        // guard instead of acquiring a shard for each quick-mirror hit.
        static DIRECT_IDENTITY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let direct_identity = *DIRECT_IDENTITY.get_or_init(|| crate::switch::on("VICTORY_DIRECT_IDENTITY"));
        let mut quick_words = [None; 32];

        // 1. Lock-free quick-mirror check for every entry in the chunk.
        for &(out_idx, index, record) in entries {
            lc::add(Metric::MirrorCall, 1);
            if index >= self.count {
                fallbacks[n_fallbacks] = Some((out_idx, index, record));
                n_fallbacks += 1;
                continue;
            }
            let words = record.words();
            if words[0] != VIEW_TAG {
                fallbacks[n_fallbacks] = Some((out_idx, index, record));
                n_fallbacks += 1;
                continue;
            }
            let key = u64::from(words[2]) << 32 | u64::from(words[1]);
            if self.made_from(index, key) {
                if direct_identity {
                    quick_words[n_need] = Some(words);
                } else if let Some(view) = view_at(words[1], words[2]) {
                    lc::add(Metric::MirrorQuick, 1);
                    out[out_idx] = Some(view);
                    continue;
                }
            }
            need_list[n_need] = Some((out_idx, index, key, record));
            n_need += 1;
        }

        if direct_identity && n_need != 0 {
            let mut quick_views = [const { None }; 32];
            super::super::views_at_direct(&quick_words[..n_need], &mut quick_views[..n_need]);
            for (slot, view) in need_list[..n_need].iter_mut().zip(quick_views) {
                if let Some(view) = view
                    && let Some((out_idx, _, _, _)) = slot.take()
                {
                    lc::add(Metric::MirrorQuick, 1);
                    out[out_idx] = Some(view);
                }
            }
        }

        // 2. Single TLS `LIST_VIEWS` borrow for all misses in the chunk.
        if if direct_identity { need_list[..n_need].iter().any(Option::is_some) } else { n_need > 0 } {
            let want_twin = !self.twins.is_empty() || !crate::toggled_off!("VICTORY_NO_DEAD_TWINS");
            LIST_VIEWS.with(|views| {
                let mut views = views.borrow_mut();
                if views.is_none() {
                    *views = ListViews::new();
                }
                let Some(views) = views.as_mut() else {
                    for slot in need_list.iter_mut().take(n_need) {
                        if let Some((out_idx, index, _, record)) = slot.take() {
                            fallbacks[n_fallbacks] = Some((out_idx, index, record));
                            n_fallbacks += 1;
                        }
                    }
                    return;
                };
                let persist = views_persist();
                if views.recording != recording {
                    views.recording = recording;
                    if persist {
                        views.sweep(recording);
                    } else {
                        views.reset();
                    }
                }
                let stamp = if persist { persist_stamp() } else { (0, 0) };
                for slot in need_list.iter_mut().take(n_need) {
                    let Some((out_idx, index, key, record)) = slot.take() else { continue };
                    let words = record.words();
                    // A view carried from an earlier recording is taken only if it still stands, as on the
                    // lists' path (`ListViews::persisted`).
                    if persist && matches!(views.persisted(&words, recording, stamp), Persisted::Stale(_)) {
                        views.drop_entry(&words);
                    }
                    if let Some(made) = views.made.get(&words) {
                        ready[n_ready] = Some(Ready {
                            out_idx,
                            index,
                            key,
                            src: views.slot(made.at),
                            twin_src: made.twin.then(|| views.slot(made.at + 1)),
                            stride: made.stride_word,
                            address: made.listed.place.address,
                            kept: made.kept.clone(),
                            view: made.view.clone(),
                        });
                        n_ready += 1;
                        continue;
                    }
                    let Some(at) = views.alloc(recording) else {
                        fallbacks[n_fallbacks] = Some((out_idx, index, record));
                        n_fallbacks += 1;
                        continue;
                    };
                    lc::add(Metric::StageBuild, 1);
                    let Some(made) = views.build(&words, at, recording, stamp, persist, want_twin) else {
                        views.release(at);
                        fallbacks[n_fallbacks] = Some((out_idx, index, record));
                        n_fallbacks += 1;
                        continue;
                    };
                    let item = Ready {
                        out_idx,
                        index,
                        key,
                        src: views.slot(made.at),
                        twin_src: made.twin.then(|| views.slot(made.at + 1)),
                        stride: made.stride_word,
                        address: made.listed.place.address,
                        kept: made.kept.clone(),
                        view: made.view.clone(),
                    };
                    views.made.insert(words, made);
                    ready[n_ready] = Some(item);
                    n_ready += 1;
                }
            });
        }

        // 3. Acquire unique `self.made` shard locks in strictly ascending order, batch CopyDescriptors, publish.
        if n_ready > 0 {
            let mut shards = [0usize; 32];
            let mut n_shards = 0usize;
            for r in ready.iter().take(n_ready).flatten() {
                let s = self.made.shard(r.index);
                if !shards[..n_shards].contains(&s) {
                    shards[n_shards] = s;
                    n_shards += 1;
                }
            }
            shards[..n_shards].sort_unstable();
            let mut guards: [Option<std::sync::MutexGuard<'_, ()>>; 32] = [const { None }; 32];
            for (gi, &s) in shards[..n_shards].iter().enumerate() {
                guards[gi] = Some(self.made.lock_shard(s));
            }
            let mut dst_slots = [0u32; 32];
            let mut srcs = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 32];
            let mut n_copy = 0usize;
            let mut twin_dsts = [0u32; 32];
            let mut twin_srcs = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 32];
            let mut n_twin = 0usize;
            let mut updated = [0usize; 32];
            let mut n_upd = 0usize;

            for (ri, slot) in ready.iter().take(n_ready).enumerate() {
                let Some(r) = slot.as_ref() else { continue };
                if self.made.get(r.index) != Some(r.key) && !dst_slots[..n_copy].contains(&r.index) {
                    lc::add(Metric::StageCopy, 1);
                    dst_slots[n_copy] = r.index;
                    srcs[n_copy] = r.src;
                    n_copy += 1;
                    if let Some(ts) = r.twin_src
                        && self.twins.get(r.index as usize).is_some()
                    {
                        twin_dsts[n_twin] = self.raw + r.index;
                        twin_srcs[n_twin] = ts;
                        n_twin += 1;
                    }
                    updated[n_upd] = ri;
                    n_upd += 1;
                }
            }
            if n_copy > 0 {
                self.copy_scattered(&dst_slots[..n_copy], &srcs[..n_copy]);
            }
            if n_twin > 0 {
                self.copy_scattered(&twin_dsts[..n_twin], &twin_srcs[..n_twin]);
            }
            for &ri in &updated[..n_upd] {
                if let Some(r) = ready[ri].as_ref() {
                    if r.twin_src.is_some() && self.twins.get(r.index as usize).is_some() {
                        self.twins[r.index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
                    } else {
                        self.clear_twin(r.index);
                    }
                    self.write_stride(r.index, r.stride, r.address);
                    self.keep_ref(r.index, r.kept.as_ref());
                    self.made.publish(r.index, r.key);
                }
            }
            drop(guards);
            for slot in ready.iter_mut().take(n_ready) {
                if let Some(r) = slot.take() {
                    out[r.out_idx] = Some(r.view);
                }
            }
        }

        // 4. Fallback entries use the ordinary mirror path.
        for slot in fallbacks.iter_mut().take(n_fallbacks) {
            if let Some((out_idx, index, record)) = slot.take() {
                lc::add(Metric::MirrorFallback, 1);
                out[out_idx] = self.mirror_inner(index, RecordSource::Draw(record), true, true);
            }
        }
    }

    /// Fast path for [`draw::State::table_entry`] on direct tables
    /// (`VICTORY_ROOT_CBV=1`): looks up or builds a non-texture descriptor in
    /// the thread-local `LIST_VIEWS` staging heap without holding `self.made`,
    /// then copies the 32-byte descriptor into title slot `index` under a brief
    /// `MADE_LOCK` instead of calling `CreateShaderResourceView` directly on
    /// the write-combined shader-visible heap. Fallback uses the same record
    /// to preserve `show_after` and `keep_shown`.
    fn mirror_listed(&self, recording: u64, index: u32, record: DrawRecord) -> Option<View> {
        let fallback = || {
            lc::add(Metric::MirrorFallback, 1);
            self.mirror_inner(index, RecordSource::Draw(record), true, true)
        };
        if self.sampler || index >= self.count {
            return fallback();
        }
        let words = record.words();
        if words[0] != VIEW_TAG {
            return fallback();
        }
        let key = u64::from(words[2]) << 32 | u64::from(words[1]);
        if self.made_from(index, key)
            && let Some(view) = view_at(words[1], words[2])
        {
            lc::add(Metric::MirrorQuick, 1);
            return Some(view);
        }
        let copied = LIST_VIEWS.with(|views| {
            let mut views = views.borrow_mut();
            if views.is_none() {
                *views = Some(ListViews::new()?);
            }
            let views = views.as_mut()?;
            let persist = views_persist();
            if views.recording != recording {
                views.recording = recording;
                if persist {
                    views.sweep(recording);
                } else {
                    views.reset();
                }
            }
            let want_twin = !self.twins.is_empty() || !crate::toggled_off!("VICTORY_NO_DEAD_TWINS");
            let stamp = if persist { persist_stamp() } else { (0, 0) };
            if persist && matches!(views.persisted(&words, recording, stamp), Persisted::Stale(_)) {
                views.drop_entry(&words);
            }
            if let Some(made) = views.made.get(&words) {
                let src = views.slot(made.at);
                let twin_src = made.twin.then(|| views.slot(made.at + 1));
                let stride = made.stride_word;
                let address = made.listed.place.address;
                let kept = made.kept.clone();
                let view = made.view.clone();
                return Some((src, twin_src, stride, address, kept, view));
            }
            let at = views.alloc(recording)?;
            lc::add(Metric::StageBuild, 1);
            let Some(made) = views.build(&words, at, recording, stamp, persist, want_twin) else {
                views.release(at);
                return None;
            };
            let src = views.slot(made.at);
            let twin_src = made.twin.then(|| views.slot(made.at + 1));
            let stride = made.stride_word;
            let address = made.listed.place.address;
            let kept = made.kept.clone();
            let view = made.view.clone();
            views.made.insert(words, made);
            Some((src, twin_src, stride, address, kept, view))
        });
        let Some((src, twin_src, stride, address, kept, view)) = copied else {
            return fallback();
        };
        let _held = crate::slowmake::timed(crate::slowmake::MADE_LOCK, || self.made.lock_as(0, index));
        if self.made.get(index) != Some(key) {
            lc::add(Metric::StageCopy, 1);
            self.copy_from(index, src);
            if let Some(twin_src) = twin_src
                && self.twins.get(index as usize).is_some()
            {
                self.copy_from(self.raw + index, twin_src);
                self.twins[index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
            } else {
                self.clear_twin(index);
            }
            self.write_stride(index, stride, address);
            self.keep_ref(index, kept.as_ref());
            self.made.publish(index, key);
        }
        Some(view)
    }

    /// data: a host copy of a buffer is made on first use.
    pub(crate) fn mirror(&self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        self.mirror_inner(index, RecordSource::Current(handle), for_draw, true)
    }

    /// `descriptor::make_waiting` called because the host texture actually
    /// came into existence. A previous draw may have recorded this record's
    /// key even though creating its host SRV/UAV failed and the slot was
    /// left null. Re-arm *only* that null slot; changing its generation or
    /// re-making an already retained view could violate in-flight lists.
    pub(super) fn rearm_missing_for_created_texture(&self, index: u32, handle: u64) {
        if index >= self.count {
            return;
        }
        if let Some(key) = Self::record_key(handle) {
            let _made = self.made.lock_as(1, index);
            if self.made.get(index) == Some(key) && !self.kept_present(index) {
                self.quick_is(index, 0);
                self.made.set(index, 0);
            }
        }
    }

    pub(crate) fn mirror_texture_created(&self, index: u32, handle: u64) {
        if index >= self.count {
            return;
        }
        self.rearm_missing_for_created_texture(index, handle);
        // A different generation is resolved from its current title record;
        // no stale descriptor from the notification is ever installed.
        self.mirror(index, handle, true);
    }

    /// The key `mirror` names a record by (its entry and generation), if the
    /// words at `handle` are a view's.
    pub(crate) fn record_key(handle: u64) -> Option<u64> {
        // SAFETY: the handle is a descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
        (tag == VIEW_TAG).then(|| u64::from(generation) << 32 | u64::from(i))
    }

    /// Whether host slot `index` was made from the record of key `key` and
    /// nothing has made it again since: the test `mirror` answers a record
    /// it made already by.
    pub(crate) fn made_from(&self, index: u32, key: u64) -> bool {
        quick_mirror() && self.made.quick(index) == Some(key)
    }

    /// Prefetch the cache line holding slot `index`'s quick-mirror key.
    #[inline]
    pub(crate) fn prefetch_quick(&self, index: u32) {
        if quick_mirror() {
            self.made.prefetch_quick(index);
        }
    }

    /// Makes host slot `index` again from the record at `handle` even if it
    /// was made from that record already: a mip handle's slot whose texture
    /// changed under the same record (`crate::texevents::due`).
    pub(crate) fn remake(&self, index: u32, handle: u64) {
        if index >= self.count {
            return;
        }
        {
            let _made = self.made.lock_as(1, index);
            self.quick_is(index, 0);
            self.made.set(index, 0);
        }
        self.mirror(index, handle, false);
    }

    /// [`HostHeap::mirror`] with `for_draw`, for `heap_buffer_pass`: with
    /// `quiet` a slot the pass itself makes is not put among the changes
    /// again (`VICTORY_HEAP_QUIET`, and always in the warm pass).
    pub(crate) fn mirror_heap_pass_as(&self, index: u32, handle: u64, quiet: bool) -> Option<View> {
        self.mirror_inner(index, RecordSource::Current(handle), true, !quiet)
    }

    /// Makes host slot `index` from the record at `handle` again though the record has not
    /// changed: a structure view, whose host structure has (`crate::rt`).
    pub(crate) fn remake_structure(&self, publication: crate::rt::SlotPublication) {
        if publication.index >= self.count || publication.heap != self.id {
            return;
        }
        self.mirror_inner(publication.index, RecordSource::Remake(publication), false, true);
    }

    fn mirror_inner(&self, index: u32, source: RecordSource, for_draw: bool, record_change: bool) -> Option<View> {
        if index >= self.count {
            // Diagnostic (NVIDIA heap cap): the highest title slot past the
            // host heap seen so far.
            static HIGHEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if HIGHEST.fetch_max(index, std::sync::atomic::Ordering::Relaxed) < index {
                tracing::warn!(
                    index,
                    count = self.count,
                    for_draw,
                    id = "E-GPU-DESCRIPTOR-HOST-TITLE-SLOT-PAST-HOST",
                    "title slot past the host heap"
                );
            }
            return None;
        }
        let handle = source.handle();
        let [mut tag, mut i, mut generation] = source.words();
        let force = matches!(source, RecordSource::Remake(_) | RecordSource::Again(_));
        // Generations start at 1, so a made slot's key is never 0.
        let mut key = u64::from(generation) << 32 | u64::from(i);
        // Made from this record, and nothing has changed it: most of the
        // asks, from five recording threads, behind one lock while another
        // held it to make a descriptor (15 % of a recording thread's time in
        // the opening, profile cpu-1).
        if !force && tag == VIEW_TAG
            && quick_mirror()
            && self.made.quick(index) == Some(key)
            && let Some(view) = view_at(i, generation)
            && view_heap_matches(&view, self.sampler)
        {
            if matches!(source, RecordSource::Draw(_)) { lc::add(Metric::MirrorQuick, 1); }
            return Some(view);
        }
        let held = crate::slowmake::timed(crate::slowmake::MADE_LOCK, || self.made.lock_as(if for_draw { 0 } else { 1 }, index));
        if let RecordSource::Remake(expected) = source {
            // An asynchronous remake must not invalidate or replace a newer
            // physical publication, even if the guest handle/title were reused.
            if !crate::rt::slot_publication_matches(expected) { return None; }
            [tag, i, generation] = source.words();
            key = u64::from(generation) << 32 | u64::from(i);
        }
        let shown = self.made.get(index).unwrap_or(0);
        let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten()
            .filter(|view| view_heap_matches(view, self.sampler));
        if let RecordSource::Remake(expected) = source
            && view.as_ref().and_then(crate::bvh::structure_view) != Some(expected.title)
        {
            return None;
        }
        if let Some(mip) = view.as_ref().and_then(crate::texevents::handle_of) {
            crate::texevents::slot_written(mip, handle);
        }
        let Some(view) = view else {
            if matches!(source, RecordSource::Draw(_)) { lc::add(Metric::MirrorNull, 1); }
            // Not a view of ours (never written, or of a resource the
            // title released): nothing to read.
            if shown != 0 {
                self.quick_is(index, 0);
                self.made.set(index, 0);
                self.make_null(index);
                let _ = self.note_buffer_inner(index, None, false, record_change);
            } else if for_draw {
                // Left for later and stale since: out of the sets and the stride table.
                let _ = self.note_buffer_inner(index, None, false, record_change);
            }
            return None;
        };
        if force || shown != key {
            if matches!(source, RecordSource::Draw(_)) { lc::add(Metric::MirrorRemake, 1); }
            // Views of other textures in the memory this one describes
            // are stale: their host slots read nothing from here on, and
            // let go of the host copies they held.
            // (When this slot's lock is let go: a lock at a time.)
            let stale = crate::slowmake::timed(crate::slowmake::NOTE, || self.note_buffer_inner(index, Some(&view), for_draw, record_change));
            // A view of a texture object that has no host copy yet waits
            // for it, as buffer views wait for a draw: the slot is made
            // when the texture is first used (`super::super::make_waiting`), or
            // here when a draw reads the slot through a table.
            let waiting = if for_draw { None } else { view.waiting_texture() };
            if let Some(texture) = waiting {
                super::super::wait_for(texture, handle);
            }
            let later = !for_draw && (view.is_buffer() || waiting.is_some());
            // Another view of the placed texture the slot shows already (a
            // title that streams a texture in writes its view again with
            // more mips each time some arrive): the slot goes on showing
            // the old view until a draw or the texture pass makes the new
            // one and uploads what it shows. Made null here, the texture
            // read as nothing for as long as it waited in the queue, every
            // time it got sharper.
            if later
                && keep_views()
                && let Some(old) = view_at(shown as u32, (shown >> 32) as u32)
            {
                let kin = kin(&old, &view);
                if kin == Kin::Same {
                    KEPT_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    drop(held);
                    self.unmake_stale(index, stale);
                    return Some(view);
                }
                // And of another texture that can stand for it
                // ([`keep_shown`]): black, then grey for a frame or two is
                // what popped.
                if is_texture_view(&old) {
                    let kept = kin.kept_for(keep_shown(), &old, &view);
                    rewritten(kin, kept);
                    note_keep3(kin, &old, &view);
                    if kept {
                        drop(held);
                        self.unmake_stale(index, stale);
                        return Some(view);
                    }
                }
            }
            // A texture made while lists sent before it may still run: those
            // read this slot by index, and must not find it ([`show_new_later`]).
            // The slot shows what it showed (or the neutral texture), and the
            // new view when they have all run.
            if !later
                && !self.sampler
                && show_new_later()
                && is_texture_view(&view)
                && let Some(after) = begun_before(&view)
            {
                // Asked again (each draw that reads the slot, each pass)
                // while it waits: nothing more to do.
                let own = (std::ptr::from_ref(self) as usize, index, key);
                if !NEW_PENDING.lock().unwrap_or_else(|e| e.into_inner()).insert(own) {
                    drop(held);
                    self.unmake_stale(index, stale);
                    return Some(view);
                }
                let old = view_at(shown as u32, (shown >> 32) as u32);
                let kept = old.is_some_and(|old| match kin(&old, &view) {
                    Kin::Same => true,
                    kin => kin.kept_for(keep_shown(), &old, &view),
                });
                if shown == 0 || !kept {
                    #[cfg(feature = "diagnostics")]
                    note_before(index, shown, "neutral, new texture");
                    self.quick_is(index, 0);
                    self.made.set(index, 0);
                    let kept = neutral_for(&view, self.at(index));
                    self.put(index);
                    self.clear_twin(index);
                    self.keep(index, kept);
                }
                let late = Some(crate::frame::current());
                let flip = Flip { after, heap: std::ptr::from_ref(self) as usize, index, handle, key, late };
                FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
                NEW_LATER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                drop(held);
                self.unmake_stale(index, stale);
                return Some(view);
            }
            #[cfg(feature = "diagnostics")]
            if !self.sampler && is_texture_view(&view) {
                note_before(index, shown, if later { "null, waits" } else { "at once" });
            }
            // Host ray tracing: a structure view shows our top level at its address (programs
            // that pick structures from the heap), made at once, whoever asks.
            let structure = if self.sampler { None } else { crate::bvh::structure_view(&view) };
            let later = later && structure.is_none();
            self.quick_is(index, 0);
            self.made.set(index, if later { 0 } else { key });
            let kept = if later {
                None
            } else if let Some(title) = structure {
                crate::rt::show(self.id, index, handle, title, self.at(index), |made| {
                    // RT records have no resource and dimension 11; the
                    // ordinary null_for/null_like fallback is this same null.
                    if !made { null_view(self.at(index)); }
                    self.put_rt(index);
                    // (after the descriptor: no slot has the mark before it shows one; whatever
                    // the slot shows next takes its own word before its descriptor is written)
                    if made { self.write_stride(index, STRUCTURE_WORD, 0); }
                }).map(Some)
            } else {
                crate::slowmake::timed(crate::slowmake::MAKE, || make_twinned(&view, self.at(index), self.twin(index), false, self.sampler))
            };
            if for_draw && kept.is_none() && let Some(texture) = view.waiting_texture() {
                // This draw had no host copy to view, but records the key
                // below so later draws take the cheap cache hit. Without a
                // waiting entry, creating the texture elsewhere would never
                // repair its null descriptor. No allocation is forced here.
                super::super::wait_after_failed_draw(texture, handle);
            }
            if structure.is_none() && kept.is_none() && !self.sampler {
                null_for(&view, self.at(index));
            }
            if structure.is_none() && (kept.is_some() || !self.sampler) {
                crate::slowmake::timed(crate::slowmake::PUT, || self.put(index));
            }
            self.twin_made(index, kept.is_some() && twinned(&view));
            self.keep(index, kept.flatten());
            self.quick_is(index, if later { 0 } else { key });
            drop(held);
            self.unmake_stale(index, stale);
        }
        Some(view)
    }

    /// Whether slot `index` was made from no record: what [`HostHeap::mirror`]
    /// would find before it did nothing for one that holds no view.
    pub(crate) fn shows_none(&self, index: u32) -> bool {
        self.made.get(index).unwrap_or(0) == 0
    }

    /// Slot `index` is made from record `key` and stays so (0: not). Under
    /// the lock of `made`.
    pub(super) fn quick_is(&self, index: u32, key: u64) {
        self.made.set_quick(index, key);
    }

    /// Whether slot `index` is backed by a made host descriptor (tests).
    #[cfg(test)]
    pub(crate) fn made(&self, index: u32) -> bool {
        self.made.get(index).is_some_and(|key| key != 0)
    }

    /// The heap pass found that `copy` answers for the memory of the buffer view slot `index`
    /// was made from (the record at `handle`). A slot is made once for each record the title
    /// writes, and the copy can change under a record that stands: a buffer registered or
    /// released over the memory, a window cut again. The slot then went on showing the old
    /// copy, with the bytes of that moment (or nothing), until the title wrote the record again.
    ///
    /// Such a slot is made again, once no list can still run that was recorded before the pass
    /// that found the new copy brought it up to date: a few frames for the lists recorded to be
    /// sent, then every submission begun or queued by then. True while it waits: the slot is
    /// among the changes then, so the next pass asks again. `VICTORY_HEAP_SLOT_FOLLOW=0`
    /// leaves such slots as they are. (Constant buffer views picked by index are not followed,
    /// and bytes only the card wrote into the old copy are not carried over.)
    ///
    /// The idea is `recompdev/tequila` e50b3a2's.
    pub(crate) fn follow_copy(&self, index: u32, handle: u64, copy: &ID3D12Resource) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if self.shows(index, copy) == Some(true)
            || !*ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SLOT_FOLLOW").is_none_or(|v| v != "0"))
        {
            return false;
        }
        let frame = crate::frame::current();
        let (started, finished) = crate::host::submissions();
        let wanted = windows::core::Interface::as_raw(copy) as usize;
        let key = (self.id, index);
        let mut following = FOLLOWING.lock().unwrap_or_else(|e| e.into_inner());
        if following.len() >= FOLLOWING_MOST {
            following.retain(|_, f| frame.saturating_sub(f.seen) <= FOLLOW_FORGET);
        }
        let anew = Follow { copy: wanted, seen: frame, sent: frame + FOLLOW_FRAMES, until: None, refused: false };
        let wait = following.entry(key).or_insert(anew);
        // (Another copy, or a wait nobody asked about since: it starts anew.)
        if wait.copy != wanted || frame.saturating_sub(wait.seen) > FOLLOW_FORGET {
            *wait = anew;
        }
        wait.seen = frame;
        if wait.refused {
            return false;
        }
        if frame < wait.sent || *wait.until.get_or_insert_with(|| started + crate::queue::queued()) > finished {
            self.changed.put(index);
            return true;
        }
        drop(following);
        self.mirror_inner(index, RecordSource::Again(handle), true, true);
        let shown = self.shows(index, copy) == Some(true);
        let mut following = FOLLOWING.lock().unwrap_or_else(|e| e.into_inner());
        if shown {
            following.remove(&key);
            let n = HEAP_SLOTS_FOLLOWED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::info!(n, slot = index, "heap views: a slot made again, its memory had another host copy (said at 1, 2, 4, 8 ...)");
            }
        } else if let Some(wait) = following.get_mut(&key) {
            // (A view the host refuses: not made again and again.)
            wait.refused = true;
        }
        false
    }

    /// Whether host slot `index` shows `buffer`; `None` if it shows no
    /// resource (a buffer view's slot must show the host copy that is
    /// brought up to date for it).
    pub(crate) fn shows(&self, index: u32, buffer: &ID3D12Resource) -> Option<bool> {
        let shown = self.kept_in(index)?;
        Some(windows::core::Interface::as_raw(&shown) == windows::core::Interface::as_raw(buffer))
    }

    /// What the queue of textures picked by index knows of title slot
    /// `index` at `frame`, in a few words (diagnostics).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn texture_slot_state(&self, index: u32, frame: u64) -> String {
        let textures = self.queue(super::super::queue_site::OTHER);
        match textures.slots.get(&index) {
            None => "not queued".into(),
            Some(w) => format!(
                "queued due={} written@{} looks={} part_mapped={} recheck={}",
                if w.due <= frame { "now".to_string() } else { format!("@{}", w.due) },
                w.written,
                w.looks,
                w.mapped,
                w.checked.2 != 0
            ),
        }
    }

    /// The title's bytes the buffer view at host slot `index` names: address and length.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn slot_range(&self, index: u32) -> Option<(u64, u64)> {
        let key = self.made.get(index).filter(|&key| key != 0)?;
        buffer_range(&view_at(key as u32, (key >> 32) as u32)?)
    }

    /// The view host slot `index` was made from, in a few words, with the
    /// title and host addresses of a buffer view (diagnostics). "null" for
    /// a slot never made or left null.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_slot(&self, index: u32) -> Option<String> {
        let key = self.made.get(index)?;
        if key == 0 {
            return Some("null".into());
        }
        let view = view_at(key as u32, (key >> 32) as u32)?;
        let mut text: String = format!("{view:?}").chars().take(120).collect();
        if let Some((address, len)) = buffer_range(&view) {
            let host = crate::shadow::find(address, len.max(1)).map(|s| s.gpu(address));
            text.push_str(&format!(" title {address:#x}+{len:#x} host {host:#x?}"));
        }
        Some(text)
    }
}
