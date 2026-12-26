//! The cache of views already checked ready for a list (`ReadyViews`, `EntryOnce`) and the checks
//! `readable` / `readable_now` that a view named by a draw can be read at all.
//! Runs on the list threads; the caches are per thread or per list.
//! Must not hold a lock across a check of card state.
//! Neighbours: `marks.rs`, `describe.rs`, `bind.rs`.

use super::*;

/// Whether a table a list reads again, with nothing changed in the list
/// since, is left as it is (`VICTORY_READY_ONCE=0`: every entry is gone
/// through again at every draw).
pub(super) fn ready_once() -> bool {
    crate::toggled!("VICTORY_READY_ONCE")
}

/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
pub(super) struct RecordHash(pub(super) u64);

impl RecordHash {
    pub(super) fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

/// What a thread remembers of views and table entries it brought up to date
/// in a list: the list, its epoch, the count of host copies of buffers made
/// or let go, and of host textures made. Anything that moves one of them
/// makes the memory old.
pub(super) type ReadyStamp = (usize, u64, u64, u64);

pub(super) fn ready_stamp(list: &HostList) -> ReadyStamp {
    (
        std::ptr::from_ref(list) as usize,
        list.epoch(),
        crate::shadow::copies_mark(),
        crate::resource::host_textures_made(),
    )
}

/// The most answers a thread keeps for one epoch of a list.
pub(super) const READY_MOST: usize = 2048;

pub(super) type ReadyMap<T> = std::collections::HashMap<u64, T, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

/// Whether `prepare_inner` skips redundant `shadow::find_any`, `shadow.refresh`,
/// and `IASetVertexBuffers`/`IASetIndexBuffer` calls for consecutive draws with
/// unchanged vertex/index bindings, `p.slots`, `list.epoch()`, and `copies_mark()`
/// (`VICTORY_INPUT_READY_CACHE=1`, off by default; live with `VICTORY_AB`).
pub(super) fn input_ready_cache() -> bool {
    crate::toggled_off!("VICTORY_INPUT_READY_CACHE")
}

/// Whether `prepare_inner` skips redundant `ensure_state` and `twin_use` calls
/// for consecutive draws with unchanged targets, depth state, and list epoch
/// (`VICTORY_TARGETS_READY_CACHE=1`, off by default; live with `VICTORY_AB`).
pub(super) fn targets_ready_cache() -> bool {
    crate::toggled_off!("VICTORY_TARGETS_READY_CACHE")
}

/// [`readable`]'s answers for shader views (`VICTORY_READY_VIEWS`): a view
/// (by a hash of its words) that was brought up to date in this list at
/// this epoch, and whether that read the depth target the draw tests.
#[derive(Default)]
struct ReadyViews {
    stamp: ReadyStamp,
    tested: usize,
    seen: ReadyMap<bool>,
}

/// A destination slot brought up to date in a list at an epoch: host heap
/// incarnation (pointer for the legacy map), slot, kind, exact producer
/// record and tested depth target.
pub(super) type EntrySpot = (u64, u32, ResourceType, [u32; 3], usize);

type Receipt = (u64, EntrySpot, bool);

/// Two ways per bucket, indexed by destination rather than by the contents
/// of the record. A changed identity replaces the old receipt; collisions
/// can only cost another ordinary readiness check. No view/resource is held.
#[derive(Default)]
struct EntrySlots {
    rows: Vec<[Option<Receipt>; 2]>,
    generation: u64,
    victim: usize,
}

impl EntrySlots {
    const ROWS: usize = READY_MOST / 2;

    fn row(spot: &EntrySpot) -> usize {
        let key = spot.0.wrapping_mul(0xd6e8_feb8_6659_fd93) ^ u64::from(spot.1);
        (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - Self::ROWS.trailing_zeros())) as usize
    }

    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.rows.fill([None; 2]);
        }
    }

    fn same_slot(a: &EntrySpot, b: &EntrySpot) -> bool {
        a.0 == b.0 && a.1 == b.1
    }

    fn probe(&mut self, spot: &EntrySpot) -> Option<bool> {
        let row = self.rows.get_mut(Self::row(spot))?;
        for cell in row {
            if let Some((generation, old, depth)) = *cell
                && generation == self.generation && Self::same_slot(&old, spot)
            {
                if old == *spot {
                    return Some(depth);
                }
                // A different record or reader of this destination is not
                // a receipt for the prior one, even if the slot later changes back.
                *cell = None;
                break;
            }
        }
        None
    }

    fn forget(&mut self, heap: u64, index: u32) {
        let spot = (heap, index, ResourceType::Srv, [0; 3], 0);
        if let Some(row) = self.rows.get_mut(Self::row(&spot)) {
            for cell in row {
                if cell.is_some_and(|(generation, old, _)| {
                    generation == self.generation && Self::same_slot(&old, &spot)
                }) {
                    *cell = None;
                }
            }
        }
    }

    fn remember(&mut self, spot: EntrySpot, depth: bool) {
        if self.rows.is_empty() {
            self.rows.resize(Self::ROWS, [None; 2]);
        }
        let row = &mut self.rows[Self::row(&spot)];
        let place = row.iter().position(|cell| cell.is_some_and(|(generation, old, _)| {
            generation == self.generation && Self::same_slot(&old, &spot)
        })).or_else(|| row.iter().position(|cell| {
            cell.is_none_or(|(generation, _, _)| generation != self.generation)
        })).unwrap_or_else(|| {
            self.victim ^= 1;
            self.victim
        });
        row[place] = Some((self.generation, spot, depth));
    }
}

/// VICTORY_DIRECT_READY_SLOTS=1 (off, read once): replace the existing
/// ENTRY_ONCE record hash map with bounded destination receipts. A list's
/// readiness stamp still gates every reuse and only the ordinary successful
/// readiness path can publish a receipt.
pub(super) fn entry_slots() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_DIRECT_READY_SLOTS"))
}

pub(super) fn entry_heap_id(host: &crate::descriptor::host::HostHeap) -> u64 {
    if entry_slots() { host.id() } else { std::ptr::from_ref(host) as u64 }
}

/// A single readiness store per thread, selected at construction.
pub(super) struct EntryOnce {
    stamp: ReadyStamp,
    seen: ReadyMap<(EntrySpot, bool)>,
    slots: Option<EntrySlots>,
    // Whole-plan proofs are derived from the live entries in this very
    // store. A mutation (even an eviction) retires all such proofs.
    ring_ready: Vec<(DirectPlanProof, bool)>,
}

impl Default for EntryOnce {
    fn default() -> Self {
        Self::new(entry_slots())
    }
}

impl EntryOnce {
    fn new(direct: bool) -> Self {
        Self { stamp: (0, 0, 0, 0), seen: ReadyMap::default(), slots: direct.then(EntrySlots::default), ring_ready: Vec::new() }
    }

    pub(super) fn probe(&mut self, stamp: ReadyStamp, spot: &EntrySpot) -> Option<bool> {
        if self.stamp != stamp {
            self.ring_ready.clear();
            return None;
        }
        let hit = if let Some(slots) = &mut self.slots {
            slots.probe(spot)
        } else {
            self.seen.get(&entry_key(spot)).filter(|(s, _)| s == spot).map(|(_, depth)| *depth)
        };
        if hit.is_none() {
            self.ring_ready.clear();
        }
        hit
    }

    pub(super) fn forget(&mut self, heap: u64, index: u32) {
        self.ring_ready.clear();
        if let Some(slots) = &mut self.slots {
            slots.forget(heap, index);
        }
    }

    pub(super) fn remember(&mut self, stamp: ReadyStamp, spot: EntrySpot, depth: bool) {
        self.ring_ready.clear();
        if self.stamp != stamp {
            self.stamp = stamp;
            if let Some(slots) = &mut self.slots {
                slots.clear();
            } else {
                self.seen.clear();
            }
        }
        if let Some(slots) = &mut self.slots {
            slots.remember(spot, depth);
        } else if self.seen.len() < READY_MOST {
            self.seen.insert(entry_key(&spot), (spot, depth));
        }
    }

    /// Same TLS store, same list/epoch and still the same per-entry receipts.
    pub(super) fn direct_ring_hit(&self, proof: &DirectPlanProof) -> Option<bool> {
        if self.stamp != proof.stamp {
            return None;
        }
        self.ring_ready.iter().find(|(old, _)| old == proof).map(|(_, depth)| *depth)
    }

    pub(super) fn remember_direct_ring(&mut self, proof: DirectPlanProof, depth: bool) {
        if self.stamp != proof.stamp {
            return;
        }
        if let Some(slot) = self.ring_ready.iter_mut().find(|(old, _)| old.plan == proof.plan && old.compute == proof.compute) {
            *slot = (proof, depth);
        } else if self.ring_ready.len() < 4 {
            self.ring_ready.push((proof, depth));
        }
    }
}

fn entry_key(spot: &EntrySpot) -> u64 {
    let (heap, index, _, [a, b, c], tested) = *spot;
    let mut h = RecordHash(heap ^ (tested as u64).rotate_left(17));
    h.add([a, b, c ^ index.rotate_left(20)]);
    h.0
}

thread_local! {
    static READY_VIEWS: std::cell::RefCell<ReadyViews> = std::cell::RefCell::new(ReadyViews::default());
    pub(super) static ENTRY_ONCE: std::cell::RefCell<EntryOnce> = std::cell::RefCell::new(EntryOnce::default());
}

/// Whether a shader view this thread brought up to date in this list, with
/// nothing changed in the list since, is left as it is (`VICTORY_READY_VIEWS`,
/// off; live). The rule a table's ([`ready_once`]) and a listed slot's
/// readings already follow, kept per view for the views the draws name
/// again and again outside such tables. Only shader views of resources and
/// of buffers the title placed: what a placed texture view finds by its
/// address (`placed_texture`) can change without anything in the list
/// changing, and unordered access views declare what shaders write at every
/// draw.
fn ready_views() -> bool {
    crate::toggled_off!("VICTORY_READY_VIEWS")
}

/// Whether a table entry is not gone through again in a list at the same
/// epoch from the same record (`VICTORY_TABLE_ENTRY_ONCE`, off; live): not
/// made again, not brought up to date again, not told to be tabled again
/// (that is once a slot and a frame, and the frame is not part of the
/// epoch, so a list that lives over a frame boundary reads the entry again
/// once the epoch moves). Only shader and constant buffer entries: a draw's
/// unordered access declares its writes every time.
pub(super) fn entry_once() -> bool {
    crate::toggled_off!("VICTORY_TABLE_ENTRY_ONCE")
}

/// A hash of the words that name a shader view, `None` for the views
/// [`ready_views`] leaves out.
fn ready_view_key(view: &View) -> Option<u64> {
    const BUFFER: u32 = 1;
    let mut h = RecordHash::default();
    match view {
        View::Shader(resource, desc) => {
            h.add([*resource as u32, (*resource >> 32) as u32, u32::from(desc.is_some())]);
            if let Some(d) = desc {
                for w in d.chunks(3) {
                    h.add([w[0], w.get(1).copied().unwrap_or(0), w.get(2).copied().unwrap_or(0)]);
                }
            }
        }
        View::Placed(false, resource, desc) if resource[0] == BUFFER => {
            h.add([resource[4], resource[5], resource[0]]);
            for w in desc.chunks(3) {
                h.add([w[0], w.get(1).copied().unwrap_or(0), w.get(2).copied().unwrap_or(0)]);
            }
        }
        _ => return None,
    }
    Some(h.0)
}

/// Brings what a draw reads through `view` up to date in the list: a buffer's
/// range copied at submission, a texture's texels sent and its state set,
/// what a shader writes through unordered access declared. With
/// `VICTORY_READY_VIEWS` a shader view brought up to date at this epoch of
/// the list is not brought up to date again.
pub(super) fn readable(list: &HostList, kind: ResourceType, view: &View) {
    if kind != ResourceType::Srv || !ready_views() {
        return readable_now(list, kind, view);
    }
    let Some(key) = ready_view_key(view) else {
        return readable_now(list, kind, view);
    };
    let tested = TESTED_DEPTH.get();
    let stamp = ready_stamp(list);
    let hit = READY_VIEWS.with(|m| {
        let m = m.borrow();
        (m.stamp == stamp && m.tested == tested.0).then(|| m.seen.get(&key).copied()).flatten()
    });
    if let Some(depth) = hit {
        if depth {
            TESTED_DEPTH.set((tested.0, true));
        }
        return;
    }
    // (A deferral the caller has not taken yet stays, and one this view's own
    // upload makes is told to the caller too: the view is not kept then.)
    let deferred_before = crate::residency::take_staging_deferred();
    TESTED_DEPTH.set((tested.0, false));
    readable_now(list, kind, view);
    let depth = TESTED_DEPTH.get().1;
    TESTED_DEPTH.set((tested.0, tested.1 || depth));
    let deferred = crate::residency::take_staging_deferred();
    if deferred_before || deferred {
        crate::residency::note_staging_deferred();
        return;
    }
    // (The stamp as it is now: what this changed itself it need not do again.)
    let stamp = ready_stamp(list);
    READY_VIEWS.with(|m| {
        let mut m = m.borrow_mut();
        if m.stamp != stamp || m.tested != tested.0 {
            m.stamp = stamp;
            m.tested = tested.0;
            m.seen.clear();
        }
        if m.seen.len() < READY_MOST {
            m.seen.insert(key, depth);
        }
    });
}

pub(super) fn readable_now(list: &HostList, kind: ResourceType, view: &View) {
    const UNORDERED_ACCESS: u32 = 0x8;
    let placed = crate::descriptor::host::placed_texture(view);
    let view = placed.as_ref().unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
        #[cfg(feature = "diagnostics")]
        {
            crate::census::view(kind, &shadow, len);
            crate::origin::bound(address as usize, len as usize, kind == ResourceType::Uav);
        }
        shadow.refresh(list, address, len);
        if kind == ResourceType::Uav {
            decal_capture::refreshed(&shadow, address, len);
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() || !write_skip() {
                if STORES.get() { decal_capture::observe_uav(&shadow, address, len); }
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(address, len, 0);
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let aliased = crate::resource::alias_of(*resource as This)
                .is_some_and(|source| crate::texture::alias(list, *resource as This, source));
            let hosted = crate::resource::host_copy_and_twin(*resource as This);
            if !aliased
                && let Some((ref t, _)) = hosted
                && t.flags() & 0x7 == 0
            {
                // (A texture the title writes: no target, depth or unordered
                // access, `crate::texture::title_written`.)
                // Of a texture the title placed, the levels the view shows.
                let first = match (&placed, view) {
                    (Some(_), View::Shader(_, Some(desc))) => crate::resource::first_mip(desc),
                    _ => 0,
                };
                crate::texture::upload_from(list, *resource as This, first);
            }
            // A depth texture shaders also write: what they wrote, first.
            if hosted.as_ref().is_some_and(|(_, has_twin)| *has_twin) {
                list.twin_use(*resource as This, false, false);
            }
            // The depth target the draw only tests is read in both ways at
            // once: both read states, which its preparation asks for too.
            let (tested, _) = TESTED_DEPTH.get();
            let state = if tested != 0 && tested == *resource {
                TESTED_DEPTH.set((tested, true));
                DEPTH_READ | SHADER_RESOURCE
            } else {
                SHADER_RESOURCE
            };
            if let Some((copy, _)) = hosted {
                crate::list::ensure_state_copy(list, copy, state);
            } else {
                crate::list::ensure_state(list, *resource as This, state);
            }
            #[cfg(feature = "diagnostics")]
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some(t) = crate::resource::host_resource(*resource as This)
            {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                if d.Flags.0 & 7 == 0 {
                    tracing::debug!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // the compute-written textures of the pass being logged (VICTORY_RR_TARGETS), kept ungated for the release build
            crate::streamline::targets::unordered(*resource as This);
            // Some compute-written textures are also read by the title CPU.
            list.texture_written(*resource as This);
            // Unordered access to a depth texture is its colour twin's.
            if !list.twin_use(*resource as This, true, true) {
                crate::list::ensure_state(list, *resource as This, UNORDERED_ACCESS);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::{Few, RecordHash};

    #[test]
    fn destination_receipts_are_exact_and_epoch_scoped() {
        use super::{EntryOnce, EntrySlots, ResourceType};
        let stamp = (1, 2, 3, 4);
        let a = (41, 17, ResourceType::Srv, [5, 6, 7], 9);
        let mut b = a;
        b.3[2] += 1;
        let mut memo = EntryOnce::new(true);
        memo.remember(stamp, a, true);
        assert_eq!(memo.probe(stamp, &a), Some(true));
        assert_eq!(memo.probe(stamp, &b), None);
        assert_eq!(memo.probe(stamp, &a), None, "A->B->A must recheck");
        memo.remember(stamp, b, false);
        let mut other_reader = b;
        other_reader.2 = ResourceType::Cbv;
        assert_eq!(memo.probe(stamp, &other_reader), None);
        memo.remember(stamp, b, false);
        other_reader = b;
        other_reader.4 += 1;
        assert_eq!(memo.probe(stamp, &other_reader), None);
        memo.remember(stamp, b, true);
        memo.forget(b.0, b.1);
        assert_eq!(memo.probe(stamp, &b), None);
        memo.remember(stamp, a, true);
        let mut other_heap = a;
        other_heap.0 += 1;
        assert_eq!(memo.probe(stamp, &other_heap), None);
        assert_eq!(memo.probe(stamp, &a), Some(true));
        for next in [(2, 2, 3, 4), (1, 3, 3, 4), (1, 2, 4, 4), (1, 2, 3, 5)] {
            assert_eq!(memo.probe(next, &a), None);
            memo.remember(next, b, false);
            assert_eq!(memo.probe(next, &b), Some(false));
            assert_eq!(memo.probe(next, &a), None);
            assert_eq!(memo.probe(next, &b), None, "a changed record invalidates this destination");
            memo.remember(stamp, a, true);
        }
        // A full bucket can evict only its own entries; a collision
        // never supplies readiness for a different producer slot.
        let mut slots = EntrySlots::default();
        let colliders: Vec<_> = (0..u32::MAX).map(|i| (a.0, i, a.2, a.3, a.4))
            .filter(|spot| EntrySlots::row(spot) == EntrySlots::row(&a))
            .take(3).collect();
        for spot in &colliders {
            slots.remember(*spot, true);
        }
        assert_eq!(colliders.iter().filter(|spot| slots.probe(spot).is_some()).count(), 2);
        assert_eq!(slots.rows.len() * 2, super::READY_MOST);
        slots.generation = u64::MAX;
        slots.clear();
        assert!(colliders.iter().all(|spot| slots.probe(spot).is_none()));
    }

    #[test]
    fn all_slots_hash_even_past_the_first_mask_word() {
        assert!((0..256).all(|k| super::hash_slot(u64::MAX, k)));
        let mask = 1 | 1 << 31 | 1 << 63;
        let named: Vec<_> = (0..256).filter(|&k| super::hash_slot(mask, k)).collect();
        assert_eq!(named, [0, 31, 63]);
    }

    #[test]
    fn ordered_entries_match_binary_lookup_and_readers_are_distinct() {
        use super::{ResourceType, RootType, TablePlan, UsedResource};
        let entry = |slot, descriptor, kind| UsedResource {
            kind, root: RootType::Table, table_offset_dwords: descriptor * 8,
            lower_bound: descriptor, stride: 16, dwords: 4, user_data: 0, slot,
        };
        let used = [entry(0, 70, ResourceType::Srv), entry(0, 3, ResourceType::Cbv),
            entry(0, 3, ResourceType::Srv), entry(0, 0, ResourceType::Srv),
            entry(1, 70, ResourceType::Srv)];
        let plan = TablePlan::new_with_root_cbvs(&used, &[], &[], &[]);
        let other = TablePlan::new_with_root_cbvs(&used, &[], &[], &[]);
        let group = &plan.groups[0];
        for slots in [vec![0, 1, 2, 3, 4, 70, 71], vec![3, 62, 70, 72], (0..100).collect()] {
            let mut cursor = 0;
            for k in slots {
                assert_eq!(group.entry_ordered(k, &mut cursor).map(std::ptr::from_ref),
                    group.entry(k).map(std::ptr::from_ref));
            }
        }
        let reader = super::table_reader(&plan, group, false, 0);
        assert_ne!(reader, super::table_reader(&plan, &plan.groups[1], false, 0));
        assert_ne!(reader, super::table_reader(&other, &other.groups[0], false, 0));
        assert_ne!(reader, super::table_reader(&plan, group, true, 0));
        assert_ne!(reader, super::table_reader(&plan, group, false, 1));
    }

    #[test]
    fn fresh_reader_stamp_invalidates_both_resource_generations_and_bounds_entries() {
        let mut table = super::FreshTable { first: 0, made: 0, stamp: (0, 0, 0, 0), ready: Default::default(), written: 0 };
        let stamp = (1, 1, 1, 1);
        for i in 0..32 {
            table.remember_ready(stamp, (i, 0, false, 0), false);
        }
        assert_eq!(table.ready.all().len(), 16);
        let reader = (0, 0, false, 0);
        table.remember_ready(stamp, reader, true);
        assert_eq!(table.ready.all()[0], (reader, true));
        for next in [(1, 1, 2, 1), (1, 1, 2, 2), (1, 2, 2, 2), (2, 2, 2, 2)] {
            table.remember_ready(next, reader, false);
            assert_eq!(table.stamp, next);
            assert_eq!(table.ready.all(), [(reader, false)]);
        }
    }

    #[test]
    fn a_few_things_are_kept_in_order_however_many() {
        for n in 0..10u32 {
            let mut few: Few<u32, 4> = Few::default();
            (0..n).for_each(|i| few.push(n - i));
            assert_eq!(few.to_vec(), (0..n).map(|i| n - i).collect::<Vec<_>>());
            few.sort_unstable();
            assert_eq!(few.to_vec(), (1..=n).collect::<Vec<_>>());
        }
    }

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}
