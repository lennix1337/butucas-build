//! Descriptor tables of a draw or dispatch: the plan of which root tables a shader reads and writes
//! (`TablePlan`), how each table is made on the card, and the in-place and fresh-copy paths for constants.
//! Runs on the list threads (`victory-list-*`) while a title list is turned into a host list.
//! Must not translate shaders or create pipelines here; heap slots are made in `descriptor/host`.
//! Neighbours: `bind.rs` (calls `State::tables`), `descriptor/host*` (the slots), `cbv_tests.rs`.

use super::*;
use crate::list::thin::census::{self as lc, Metric};

/// Shader interface metadata shared by every pipeline variant and draw.
pub(crate) struct TablePlan {
    /// Identity of this translation, even if its storage is later reused.
    pub(super) identity: u64,
    /// Lazily classified immutable user-data mapping for this translation.
    pub(super) root_words: std::sync::OnceLock<Option<Box<RootWordsPlan>>>,
    pub(super) groups: Vec<TableGroup>,
    // Direct entries can interleave slots. Preserve their declaration order
    // when recording resource reads, writes, and transitions.
    direct: Vec<DirectEntry>,
}

/// Only the fields consumed by the direct mirror path. Keep them together
/// in declaration order instead of following two dependent vector indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectEntry {
    table_offset_dwords: u32,
    kind: ResourceType,
    slot: u8,
}

impl From<UsedResource> for DirectEntry {
    fn from(u: UsedResource) -> Self {
        Self { table_offset_dwords: u.table_offset_dwords, kind: u.kind, slot: u.slot }
    }
}

pub(super) struct TableGroup {
    pub(super) slot: u8,
    pub(super) has_cbv: bool,
    pub(super) has_uav: bool,
    pub(super) max_dword: u32,
    pub(super) entries: Vec<UsedResource>,
    pub(super) indexed: Vec<RootIndexedView>,
    // Descriptor number -> first declaration, matching the bind-time search.
    by_descriptor: Vec<(u32, usize)>,
    // The descriptors the code reads or its declarations name, a bit each; none when the code
    // computes which it reads, or when there are more than 64.
    pub(super) named: Option<u64>,
    // The descriptors (of the first 64) the declarations make constant buffers, a bit each.
    cbv_bits: u64,
}

/// `VICTORY_TABLE_NAMED=1` (off by default): of a table made afresh only the slots the
/// shader's code reads ([`victory_shader::resource::table_reads`]) are made, not all up to
/// the last one it declares; another shader that reads the same table of the list has those it
/// lacks added to it (a table of its own for each set of slots made the frame 18 ms longer,
/// s3-1129-1214). A frame of the title makes 12,700 such tables of 102,000 slots, of which
/// shaders name 69,000 (s1-1129-1158). A shader that computes a slot still gets the whole range.
fn table_named() -> bool {
    crate::toggled_off!("VICTORY_TABLE_NAMED")
}

/// See the key of a table in [`State::tables`]: only the slots a table is made of count
/// (`VICTORY_TABLE_KEY_WANTED=1`, off by default).
fn key_wanted() -> bool {
    crate::toggled_off!("VICTORY_TABLE_KEY_WANTED")
}

thread_local! {
    /// Set by the list thread while it translates a recording anew because a write after a
    /// draw touched a constant buffer that draw reads in place: the tables are made afresh then
    /// ([`tables_inplace`]).
    pub(super) static INPLACE_VETO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A constant buffer's slot made and brought up to date in a list at an epoch: nothing to do
    /// again for the same record while the stamp holds ([`State::constant_inplace`]).
    static INPLACE_SEEN: std::cell::RefCell<(ReadyStamp, ReadyMap<()>)> = std::cell::RefCell::new(((0, 0, 0, 0), Default::default()));
    /// Resolved GPU address for a promoted root-SRV constant `(handle, words)`
    /// (`VICTORY_ROOT_CBV=1`), valid while `ready_stamp(list)` holds.
    pub(super) static ROOT_CBV_SEEN: std::cell::RefCell<(ReadyStamp, ReadyMap<(u64, u32)>)> = std::cell::RefCell::new(((0, 0, 0, 0), Default::default()));
}

/// The translation that follows on this thread makes no table in place (see [`INPLACE_VETO`]).
pub(crate) fn set_inplace_veto(on: bool) {
    INPLACE_VETO.set(on);
}

/// `VICTORY_TABLES_INPLACE=1` (see [`crate::port_cbv::inplace_on`]): the tables that hold constant
/// buffers are the title's own, like those that hold none, where each constant buffer can be.
fn tables_inplace() -> bool {
    crate::port_cbv::inplace_on() && !INPLACE_VETO.get()
}

impl TablePlan {
    /// The plan of a table, excluding table CBVs promoted to direct root SRVs
    /// (`VICTORY_ROOT_CBV=1`) so tables with no remaining CBVs take the direct
    /// mirrored path without dynamic slot allocation or descriptor copying.
    pub(crate) fn new_with_root_cbvs(
        used: &[UsedResource],
        indexed: &[RootIndexedView],
        reads: &[TableRead],
        promoted_cbvs: &[(u8, u32)],
    ) -> Self {
        let mut slots: Vec<_> = used
            .iter()
            .filter(|u| {
                u.root == RootType::Table
                    && !(u.kind == ResourceType::Cbv
                        && promoted_cbvs.contains(&(u.slot, u.table_offset_dwords)))
            })
            .map(|u| u.slot)
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let mut groups: Vec<_> = slots
            .iter()
            .map(|&slot| TableGroup {
                slot,
                has_cbv: false,
                has_uav: false,
                max_dword: 0,
                entries: Vec::new(),
                by_descriptor: Vec::new(),
                named: None,
                cbv_bits: 0,
                indexed: indexed.iter().filter(|v| v.table_slot == slot).copied().collect(),
            })
            .collect();
        let mut direct = Vec::new();
        for &u in used.iter().filter(|u| {
            u.root == RootType::Table
                && !(u.kind == ResourceType::Cbv
                    && promoted_cbvs.contains(&(u.slot, u.table_offset_dwords)))
        }) {
            let i = slots
                .binary_search(&u.slot)
                .expect("table slot collected from these declarations");
            let group = &mut groups[i];
            group.has_cbv |= u.kind == ResourceType::Cbv;
            group.has_uav |= u.kind == ResourceType::Uav;
            if u.kind == ResourceType::Cbv && u.table_offset_dwords / 8 < 64 {
                group.cbv_bits |= 1 << (u.table_offset_dwords / 8);
            }
            group.max_dword = group.max_dword.max(u.table_offset_dwords);
            direct.push(DirectEntry::from(u));
            group
                .by_descriptor
                .push((u.table_offset_dwords / 8, group.entries.len()));
            group.entries.push(u);
        }
        for group in &mut groups {
            group.by_descriptor.sort_unstable();
            group.by_descriptor.dedup_by_key(|item| item.0);
            let mut of = reads.iter().filter(|r| r.table_slot == group.slot);
            if of.clone().all(|r| r.count != TableRead::ANY) {
                let last = group.max_dword / 8;
                let mut bits = 0u64;
                let mut name = |k: u32| {
                    if k <= last {
                        bits |= 1u64.checked_shl(k).unwrap_or(0);
                    }
                };
                group.by_descriptor.iter().for_each(|&(k, _)| name(k));
                of.by_ref().for_each(|r| (r.first..=last.min(r.first + (r.count - 1))).for_each(&mut name));
                group.named = (last < 64).then_some(bits);
            }
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self { identity: NEXT.fetch_add(1, Ordering::Relaxed), root_words: std::sync::OnceLock::new(), groups, direct }
    }
}

impl TableGroup {
    pub(super) fn entry(&self, descriptor: u32) -> Option<&UsedResource> {
        let i = self
            .by_descriptor
            .binary_search_by_key(&descriptor, |item| item.0)
            .ok()?;
        Some(&self.entries[self.by_descriptor[i].1])
    }

    /// The same first declaration as `entry`, for an ascending slot walk.
    /// Skipped slots (including unnamed slots) merely advance the cursor.
    pub(super) fn entry_ordered(&self, descriptor: u32, cursor: &mut usize) -> Option<&UsedResource> {
        while let Some(&(k, i)) = self.by_descriptor.get(*cursor) {
            if k >= descriptor {
                return (k == descriptor).then(|| &self.entries[i]);
            }
            *cursor += 1;
        }
        None
    }

    fn needs_snapshot(&self, heap: &crate::descriptor::Heap, host_count: u32, table: u64) -> bool {
        let index_at = |dword: u32| {
            table
                .checked_add(u64::from(dword) * 4)
                .and_then(|end| heap.index(end))
        };
        match index_at(self.max_dword) {
            Some(i) => i >= host_count,
            None => self
                .entries
                .iter()
                .any(|u| index_at(u.table_offset_dwords).is_some_and(|i| i >= host_count)),
        }
    }
}

/// Tables made afresh, their slots, and of them the ones the shader names.
#[cfg(feature = "ab")]
pub(crate) static TABLES_MADE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Of them: with a constant buffer; only past the host heap's slots; and (what they hold but
/// constant buffers) seen this frame, in the eight before, never; the constant buffers; with
/// entries picked by a constant.
#[cfg(feature = "ab")]
pub(crate) static TABLES_OF: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// What a table holds but constant buffers, noted in [`TABLES_OF`] (any list thread; a lock of 64).
#[cfg(all(feature = "ab", not(feature = "diagnostics")))]
fn table_seen(hash: u64, constants: usize, indexed: bool) {
    use std::sync::Mutex;
    static SEEN: [Mutex<Option<std::collections::HashMap<u64, u64>>>; 64] = [const { Mutex::new(None) }; 64];
    let frame = crate::frames::presents();
    let mut seen = SEEN[(hash >> 58) as usize].lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_default();
    if seen.len() > 4096 {
        seen.retain(|_, f| *f + 16 > frame);
    }
    let kind = match seen.insert(hash, frame) {
        Some(f) if f == frame => 0,
        Some(f) if f + 8 >= frame => 1,
        _ => 2,
    };
    TABLES_OF[2 + kind].fetch_add(1, Ordering::Relaxed);
    TABLES_OF[5].fetch_add(constants as u64, Ordering::Relaxed);
    TABLES_OF[6].fetch_add(u64::from(indexed), Ordering::Relaxed);
}

/// Whether a buffer range a shader names through an unordered access view
/// is given to shaders as written (snapshot before the submission, compare
/// and write back after) only if that shader's code can store to buffers.
/// The title binds buffers its shaders only read through such views, and
/// every range declared costs a snapshot and a compare of its bytes: 3.97
/// GB a frame in 31 submissions, 0.49 s of snapshots and 0.28 s of
/// comparing (run 28). On by default; `VICTORY_WRITE_SKIP=0` declares
/// every such range, as before.
pub(super) fn write_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WRITE_SKIP").is_none_or(|v| v != "0"))
}

/// A table made afresh in dynamic slots, in a list ([`State::tables`]).
pub(super) struct FreshTable {
    pub(super) first: u32,
    /// The slots made so far, a bit each (of the first 64).
    pub(super) made: u64,
    /// The list's readiness stamp ([`ready_stamp`]) at which all its entries that
    /// these readers (a stage's list of what it reads, whether it stores, the
    /// tested depth target) read were brought up to date, and whether that read the
    /// tested depth target.
    pub(super) stamp: ReadyStamp,
    pub(super) ready: Readers,
    /// The list's writes of title memory ([`HostList::writes_recorded`]) that
    /// its constant buffers' bytes are known to be as of.
    pub(super) written: usize,
}

/// The readers a table is up to date for, each with whether it read the tested depth target: the first in place,
/// the others (rare) in a vector. Nearly every table has one, and a vector for that one was an allocation and a
/// free for each of the 8,000 tables a frame.
#[derive(Default)]
pub(super) struct Readers {
    first: Option<(TableReader, bool)>,
    rest: Vec<(TableReader, bool)>,
}

impl Readers {
    /// The most readers kept.
    const MOST: usize = 16;

    fn clear(&mut self) {
        self.first = None;
        self.rest.clear();
    }

    pub(super) fn get(&self, reader: TableReader) -> Option<bool> {
        self.first.iter().chain(&self.rest).find(|(r, _)| *r == reader).map(|(_, depth)| *depth)
    }

    /// Those kept, the first one first.
    #[cfg(test)]
    pub(super) fn all(&self) -> Vec<(TableReader, bool)> {
        self.first.iter().chain(&self.rest).copied().collect()
    }

    fn set(&mut self, reader: TableReader, depth: bool) {
        if let Some((_, was)) = self.first.iter_mut().chain(&mut self.rest).find(|(r, _)| *r == reader) {
            *was = depth;
        } else if self.first.is_none() {
            self.first = Some((reader, depth));
        } else if self.rest.len() + 1 < Self::MOST {
            self.rest.push((reader, depth));
        }
    }
}

impl FreshTable {
    pub(super) fn remember_ready(&mut self, stamp: ReadyStamp, reader: TableReader, depth: bool) {
        if self.stamp != stamp {
            self.stamp = stamp;
            self.ready.clear();
        }
        self.ready.set(reader, depth);
    }

    /// Exactly the checks that would allow the existing fresh-table path
    /// to return after hashing. No new readiness or CBV snapshot authority.
    fn ring_ready(&self, n: u32, wanted: u64, stamp: ReadyStamp, reader: TableReader, written: usize) -> Option<(u32, bool)> {
        if !(1..=64).contains(&n) || self.stamp != stamp || self.written != written
            || wanted & !self.made & (u64::MAX >> (64 - n)) != 0
        {
            return None;
        }
        self.ready.get(reader).map(|depth| (self.first, depth))
    }
}

/// A mask of all bits means the whole table, including descriptors >=64.
pub(super) fn hash_slot(mask: u64, k: u32) -> bool {
    mask == u64::MAX || (k < 64 && mask >> k & 1 != 0)
}

/// Equal wanted masks alone do not identify the declarations that were
/// refreshed (for example CBV vs SRV, or two root slots using one table).
type TableReader = (u64, u8, bool, usize);

pub(super) fn table_reader(plan: &TablePlan, group: &TableGroup, stores: bool, tested: usize) -> TableReader {
    (plan.identity, group.slot, stores, tested)
}

/// VICTORY_FRESH_RING_KEYS=1 (off, read once): an allocation in the
/// producer's immutable ring names an already observed fresh-table key.
/// This removes the *whole* record hash/observation pass on a ready hit.
/// Normal misses still hash the records and execute all snapshot/readable
/// checks; the existing fresh_tables map owns the dynamic descriptors.
fn fresh_ring_keys_on() -> bool {
    crate::switch::fresh_ring_keys()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FreshRingIdentity {
    list: usize,
    table: u64,
    n: u32,
    host: u64,
    wanted: u64,
    hashed: u64,
    reader: TableReader,
    compute: bool,
    ring: (usize, usize),
    slab: usize,
    lap: u32,
    frame: u64,
    gone: u64,
    textures: u64,
}

impl FreshRingIdentity {
    fn current(&self, list: &HostList) -> bool {
        self.list == std::ptr::from_ref(list) as usize
            && self.frame == crate::frame::current()
            && self.gone == crate::descriptor::views_gone()
            && self.textures == crate::resource::host_textures_changed()
            && self.reader.3 == TESTED_DEPTH.get().0
            && self.reader.2 == STORES.get()
            && victory_core::r2gap::ring() == Some(self.ring)
            && victory_core::r2gap::lap(self.slab) == self.lap
            && crate::list::thin::observing_exact_records()
    }

    fn hash_records(&self) -> u64 {
        u64::from((self.hashed & (u64::MAX >> (64 - self.n))).count_ones())
    }
}

type FreshWordsKey = (u64, u32, u64);

/// Bounded allocation-to-key index in State, not a second table cache. A
/// collision, stale identity, missing primary entry or incomplete ready
/// receipt falls back to the old full hash. No new dynamic slots are held.
#[derive(Default)]
pub(super) struct FreshRingKeys {
    slots: Vec<Option<(FreshRingIdentity, FreshWordsKey)>>,
}

impl FreshRingKeys {
    const SLOTS: usize = 16;

    fn index(identity: &FreshRingIdentity) -> usize {
        let value = (identity.table >> 5) ^ identity.reader.0.rotate_left(17) ^ u64::from(identity.reader.1);
        (value.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - Self::SLOTS.trailing_zeros())) as usize
    }

    fn get(&self, identity: &FreshRingIdentity) -> Option<FreshWordsKey> {
        let (old, key) = self.slots.get(Self::index(identity))?.as_ref()?;
        (old == identity).then_some(*key)
    }

    fn remember(&mut self, identity: FreshRingIdentity, key: FreshWordsKey) {
        if self.slots.is_empty() {
            self.slots.resize(Self::SLOTS, None);
        }
        self.slots[Self::index(&identity)] = Some((identity, key));
    }

    pub(super) fn clear(&mut self) {
        self.slots.fill(None);
    }
}

fn fresh_ring_identity(
    list: &HostList, host: &crate::descriptor::host::HostHeap,
    table: u64, n: u32, masks: (u64, u64), reader: TableReader, compute: bool,
) -> Option<FreshRingIdentity> {
    let (wanted, hashed) = masks;
    if !(1..=64).contains(&n) || !table.is_multiple_of(32)
        || !crate::list::thin::observing_exact_records()
    {
        return None;
    }
    let ring = victory_core::r2gap::ring()?;
    // Certify the complete table range, not just its first descriptor.
    let slab = direct_ring_slab(ring.0, ring.1, table, u64::from(n) * 32)?;
    let identity = FreshRingIdentity {
        list: std::ptr::from_ref(list) as usize, table, n, host: host.id(),
        wanted, hashed, reader, compute, ring, slab, lap: victory_core::r2gap::lap(slab),
        frame: crate::frame::current(), gone: crate::descriptor::views_gone(),
        textures: crate::resource::host_textures_changed(),
    };
    identity.current(list).then_some(identity)
}


/// VICTORY_DIRECT_RING_READY=1 (off, read once): reuse a whole read-only
/// direct plan only when its producer tables belong to unchanged ring slabs,
/// its prior walk was entirely existing readiness hits, and the exact
/// speculative observations still belong to the recording being verified.
fn direct_ring_ready() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_DIRECT_RING_READY"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectRingRoot {
    table: u64,
    bytes: u64,
    host: u64,
    slot: u8,
    slab: usize,
    lap: u32,
}

/// Return a slab only for a complete nonempty range in that slab. In
/// particular, the last 12-byte record cannot cross the slab boundary.
fn direct_ring_slab(lo: usize, slab_bytes: usize, table: u64, bytes: u64) -> Option<usize> {
    if slab_bytes == 0 || bytes == 0 {
        return None;
    }
    let first = table.checked_sub(lo as u64)?;
    let last = table.checked_add(bytes - 1)?.checked_sub(lo as u64)?;
    let slab = first / slab_bytes as u64;
    (slab < victory_core::r2gap::RING_SLABS as u64 && last / slab_bytes as u64 == slab).then_some(slab as usize)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirectPlanProof {
    pub(super) plan: u64,
    pub(super) compute: bool,
    pub(super) stamp: ReadyStamp,
    written: usize,
    frame: u64,
    gone: u64,
    textures: u64,
    tested: usize,
    stores: bool,
    ring: (usize, usize),
    roots: [Option<DirectRingRoot>; 8],
    entries: u64,
}

impl DirectPlanProof {
    fn current(&self, list: &HostList) -> bool {
        self.stamp == ready_stamp(list)
            && self.written == list.writes_recorded()
            && self.frame == crate::frame::current()
            && self.gone == crate::descriptor::views_gone()
            && self.textures == crate::resource::host_textures_changed()
            && self.tested == TESTED_DEPTH.get().0
            && self.stores == STORES.get()
            && victory_core::r2gap::ring() == Some(self.ring)
            && self.roots.iter().flatten().all(|root| victory_core::r2gap::lap(root.slab) == root.lap)
            && crate::list::thin::observing_exact_records()
    }
}

fn all_direct_ready(requested: u64, hits: u64, depth: bool) -> Option<bool> {
    (requested != 0 && requested == hits).then_some(depth)
}

impl State {
    /// Build one identity per selected root, never one per descriptor. The
    /// producer owns every byte of each admitted table until the slab's
    /// lists finish (r2gap::ready/take); the original exact observations
    /// made by the previous walk are still re-read at submission.
    fn direct_ring_proof(
        &self, list: &HostList, plan: &TablePlan, fresh: &[u64; 4],
        inplace: &[u64; 4], compute: bool,
    ) -> Option<DirectPlanProof> {
        if !direct_ring_ready() || !entry_once() || !entry_slots()
            || inplace.iter().any(|&mask| mask != 0)
            || !crate::list::thin::observing_exact_records()
        {
            return None;
        }
        let ring = victory_core::r2gap::ring()?;
        let mut proof = DirectPlanProof {
            plan: plan.identity, compute, stamp: ready_stamp(list),
            written: list.writes_recorded(), frame: crate::frame::current(),
            gone: crate::descriptor::views_gone(), textures: crate::resource::host_textures_changed(),
            tested: TESTED_DEPTH.get().0, stores: STORES.get(), ring,
            roots: [None; 8], entries: 0,
        };
        let mut count = 0;
        let roots = self.roots_ref(compute);
        for group in &plan.groups {
            let slot = group.slot;
            if fresh[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0 {
                continue;
            }
            // A UAV must still declare writes each draw; indexed readers and
            // constants have additional per-use work outside this proof.
            if group.has_cbv || group.has_uav || !group.indexed.is_empty() {
                return None;
            }
            let &Root::Table(table) = roots.get(usize::from(slot))? else {
                return None;
            };
            if table % 32 != 0 {
                return None;
            }
            let bytes = u64::from(group.max_dword) * 4 + 12;
            let slab = direct_ring_slab(ring.0, ring.1, table, bytes)?;
            let heap = self.heap_of(table)?;
            let host = heap.host()?;
            let last = table.checked_add(bytes - 12)?;
            if heap.samplers() || heap.index(table)? >= host.count() || heap.index(last)? >= host.count() {
                return None;
            }
            *proof.roots.get_mut(count)? = Some(DirectRingRoot {
                table, bytes, host: host.id(), slot, slab, lap: victory_core::r2gap::lap(slab),
            });
            proof.entries += group.entries.len() as u64;
            count += 1;
        }
        (proof.entries != 0 && proof.current(list)).then_some(proof)
    }
}

/// `VICTORY_CBV_SNAPSHOTS=0` (on by default; live with `VICTORY_AB`): as
/// before, a table made afresh in a list keeps the constant bytes of its first
/// use for the whole list, over the title's own copies between its readers and
/// over the cut of the list at a wait, where they lie in scratch memory of the
/// part before: that is given to another list once that part has run, which may
/// be before the part after it does (cbv_tests.rs shows both).
pub(crate) fn cbv_snapshots() -> bool {
    crate::toggled!("VICTORY_CBV_SNAPSHOTS")
}

/// Tables made again for a write of the list over their constant buffers, and
/// those let go at a cut of a list.
pub(crate) static CBV_SNAPSHOTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What a table made afresh in a list had in its slots but constant buffers
/// (`VICTORY_TABLE_REST`): the descriptors a thread made for them, as
/// [`crate::descriptor::host::HostHeap::listed_run_write`] takes them, and the
/// state of the list they were brought up to date in. Another table of the list that
/// holds the same records in those slots (its constant buffers are its own, and it lies
/// anywhere in the title's heap) takes them from there, when the list is at that epoch and
/// the same depth target is tested (the one thing readiness of a shader view depends on
/// besides the epoch).
pub(super) struct Rest {
    recording: u64,
    views: u64,
    epoch: u64,
    /// The depth target the draws test, which what a slot's readiness means depends on.
    tested: usize,
    n: u32,
    wanted: u64,
    depth: bool,
    mask: u64,
    /// Its slots, in [`State::rest_slots`].
    first: u32,
    len: u32,
}

/// `VICTORY_TABLE_REST=1` (off by default; live with `VICTORY_AB`; needs
/// `VICTORY_LIST_HOLDS` and `VICTORY_LIST_VIEWS`, and does nothing without them): a table made
/// afresh whose slots but the constant buffers hold what an earlier table of the list held (in
/// this recording, on this thread, with nothing the list reads changed since) copies the
/// descriptors that table's slots were made from in one go (no look at each record, no
/// readiness check: the slot was brought up to date at this epoch) and goes on with the
/// slots that are not so, the constant buffers first of them. Shader views of buffers and of
/// textures: for a texture the title's slot of the new table is told and made in place for
/// each (`texture_slot_tabled`, `mirror_after`), as a slot made a first time does; the key
/// does not hold the table's address (the first version's did, and met no table twice). The
/// harvest keeps its slots in the list's own scratch, so a table that nothing takes from costs
/// a hash and a push for each slot.
fn table_rest() -> bool {
    crate::toggled_off!("VICTORY_TABLE_REST")
}

/// Tables made by [`table_rest`] from an earlier one, and their slots.
pub(crate) static REST_USED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Experiments (`ab` builds, off by default, live with `VICTORY_AB`): everything of ours is done for
/// a title command but the command itself, so what is left of a frame without the card's work.
/// `VICTORY_NULL_GPU=1`: no draw and no indirect execution; `VICTORY_NULL_GPU_CS=1`: no dispatch.
pub(crate) fn null_gpu(draw: bool) -> bool {
    #[cfg(feature = "ab")]
    return if draw { crate::toggled_off!("VICTORY_NULL_GPU") } else { crate::toggled_off!("VICTORY_NULL_GPU_CS") };
    #[cfg(not(feature = "ab"))]
    {
        let _ = draw;
        false
    }
}

/// An experiment (`ab` builds, with `VICTORY_NATIVE_DRAW`, live with `VICTORY_AB`): the tables of
/// draws that write nothing through them (`VICTORY_NULL_TABLES=1`), and of such dispatches
/// (`VICTORY_NULL_TABLES_CS=1`), are null ones nobody makes: the most that tables the card reads
/// by itself can give.
pub(super) fn null_tables(compute: bool, plan: &TablePlan) -> bool {
    #[cfg(feature = "ab")]
    {
        let asked = if compute { crate::toggled_off!("VICTORY_NULL_TABLES_CS") } else { crate::toggled_off!("VICTORY_NULL_TABLES") };
        asked && plan.groups.iter().all(|g| !g.has_uav)
    }
    #[cfg(not(feature = "ab"))]
    {
        let _ = (compute, plan);
        false
    }
}

impl State {
    /// `VICTORY_TABLES_INPLACE`: whether the table of `group` at `table`, which holds constant
    /// buffers, is the title's own like a table without any, and its constant buffers are
    /// looked after (see [`State::constant_inplace`]). `false` (the table is made afresh as
    /// before): a shader that picks slots by a computed number, a table past the host heap's
    /// slots, or one of its constant buffers cannot be read where it lies.
    ///
    /// Bytes: a constant buffer stays where the title wrote it (title memory read in place,
    /// or the host copy in the card's memory, brought up to date at submission): no fill, no
    /// scratch, no copy of the slots' descriptors. Threads: a list thread, as `tables`.
    fn constants_inplace(&self, list: &HostList, group: &TableGroup, table: u64) -> bool {
        use crate::port_cbv::{count, inplace_count};
        // (Each way out is counted once: the census of what the tables made afresh were refused for.)
        let Some(heap) = self.heap_of(table) else {
            inplace_count(count::NO_HEAP);
            return false;
        };
        let Some(host) = heap.host() else {
            inplace_count(count::NO_HEAP);
            return false;
        };
        crate::port_cbv::slot_seen((table - heap.start) / 32, host.count());
        if heap.samplers() || !(table - heap.start).is_multiple_of(32) {
            inplace_count(count::SAMPLERS);
            return false;
        }
        if !group.indexed.is_empty() {
            inplace_count(count::INDEXED);
            return false;
        }
        if group.named.is_none() {
            inplace_count(count::UNNAMED);
            return false;
        }
        if group.needs_snapshot(heap, host.count(), table) {
            inplace_count(count::PAST_HOST);
            return false;
        }
        let kept = group.entries.iter().filter(|u| u.kind == ResourceType::Cbv).all(|u| {
            let handle = table + u64::from(u.table_offset_dwords) * 4;
            heap.index(handle).is_some_and(|index| Self::constant_inplace(list, host, index, handle))
        });
        if !kept {
            inplace_count(count::ENTRY);
        }
        kept
    }

    /// One constant buffer of a table kept in place: the title's slot `index` (its record at
    /// `handle`) is made as the raw twin of the buffer's bytes in their host copy (once per
    /// record: `HostHeap::mirror`), and the list brings those bytes up to date when it is
    /// submitted, as it does for the range of any buffer view. Where the bytes are, who reads
    /// them: title memory in place or the host copy's card side (written at submission, before
    /// the list runs), read by the shaders of the draw through the twin; one hop, as a buffer
    /// view's. The list notes the range ([`HostList::note_inplace`]): a later write of its own
    /// to it has the recording made anew without the switch.
    fn constant_inplace(list: &HostList, host: &crate::descriptor::host::HostHeap, index: u32, handle: u64) -> bool {
        use crate::port_cbv::{count, inplace_count};
        // SAFETY: a descriptor slot in title memory.
        let words = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
        // (`descriptor::view` below tells `thin` the record was read.)
        let key = {
            let mut h = RecordHash(std::ptr::from_ref(host) as u64);
            h.add([words[0], words[1], words[2] ^ index.rotate_left(20)]);
            h.0
        };
        let stamp = ready_stamp(list);
        if INPLACE_SEEN.with(|m| {
            let m = m.borrow();
            m.0 == stamp && m.1.contains_key(&key)
        }) {
            inplace_count(count::MEMO);
            inplace_count(count::CONSTANTS);
            return true;
        }
        // The record's view, looked at before the slot is made from it: a constant that cannot be
        // in place must not get the slot's own copy of its bytes ([`make`]'s `exact`).
        let Some(View::Constant(address, size)) = crate::descriptor::view(handle).filter(|v| matches!(v, View::Constant(_, s) if *s > 0)) else {
            inplace_count(count::NOT_VIEW);
            return false;
        };
        let Some(shadow) = crate::shadow::find(address, u64::from(size)) else {
            inplace_count(count::NOT_CARD);
            return false;
        };
        // What is read without a fill: title memory in place, or a copy in the card's memory
        // (not one in the PC's memory, which a view would read over the bus).
        if !(shadow.in_place() || shadow.carded()) {
            inplace_count(count::NOT_CARD);
            return false;
        }
        // What the shaders read: the slot's raw twin where the host has twins (made on 16 bytes
        // inside the copy), else the slot's constant buffer view, which starts on 256 bytes of
        // the copy and is read in whole 256s up to the copy's end.
        let raw = crate::port_cbv::on() && victory_shader::emit::raw_views() != 0;
        if !raw {
            if !shadow.gpu(address).is_multiple_of(256) || shadow.left(address) < u64::from(size).next_multiple_of(256) {
                inplace_count(count::UNALIGNED);
                return false;
            }
            inplace_count(count::ALIGNED_SEEN);
        }
        if host.mirror(index, handle, true).is_none() {
            inplace_count(count::NOT_VIEW);
            return false;
        }
        if raw && !host.twin_shown(index) {
            inplace_count(count::NO_TWIN);
            return false;
        }
        if !list.note_inplace(address as usize, size as usize) {
            inplace_count(count::WRITTEN);
            return false;
        }
        if !shadow.in_place() {
            crate::declare::constants_read(address as usize);
            shadow.refresh(list, address, u64::from(size));
        }
        host.slot_tabled(index);
        // (The stamp as it is now: what the refresh changed itself need not be done again.)
        let stamp = ready_stamp(list);
        INPLACE_SEEN.with(|m| {
            let mut m = m.borrow_mut();
            if m.0 != stamp {
                m.0 = stamp;
                m.1.clear();
            }
            if m.1.len() < READY_MOST {
                m.1.insert(key, ());
            }
        });
        inplace_count(count::CONSTANTS);
        true
    }

    fn table_entry(&self, list: &HostList, u: &DirectEntry, compute: bool) {
        lc::add(Metric::DirectEntry, 1);
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        // Verification, readiness and materialization must all consume the
        // same record. A second title read on a miss could see B while the
        // memo and submission verifier saw A (including an A->B->A change).
        let record = crate::descriptor::host::DrawRecord::capture(handle);
        // `VICTORY_TABLE_ENTRY_ONCE`: this entry, made and brought up to date
        // in this list at this epoch from the same record, is not gone
        // through again (see [`EntryOnce`]).
        let once = entry_once() && matches!(u.kind, ResourceType::Srv | ResourceType::Cbv);
        let tested = TESTED_DEPTH.get();
        let mut spot = None;
        if once {
            let spot_now = (entry_heap_id(host), index, u.kind, record.words(), tested.0);
            let stamp = ready_stamp(list);
            let hit = ENTRY_ONCE.with(|m| m.borrow_mut().probe(stamp, &spot_now));
            if let Some(depth) = hit {
                lc::add(Metric::EntryMemo, 1);
                if depth {
                    TESTED_DEPTH.set((tested.0, true));
                }
                return;
            }
            spot = Some(spot_now);
        } else if entry_slots() && entry_once() {
            ENTRY_ONCE.with(|m| m.borrow_mut().forget(host.id(), index));
        }
        let mirrored = host.mirror_draw(self.recording, index, record, victory_shader::emit::root_cbv());
        if let Some(view) = mirrored {
            let deferred_before = spot.is_some() && crate::residency::take_staging_deferred();
            if spot.is_some() {
                TESTED_DEPTH.set((tested.0, false));
            }
            readable(list, u.kind, &view);
            // Up to date by this draw: not the texture pass's to make.
            if crate::descriptor::host::is_texture_view(&view) {
                host.texture_slot_tabled(index, true);
            } else {
                host.slot_tabled(index);
            }
            if let Some(spot) = spot {
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((tested.0, tested.1 || depth));
                let deferred = crate::residency::take_staging_deferred();
                if deferred_before || deferred {
                    crate::residency::note_staging_deferred();
                } else {
                    // (The stamp as it is now: what this changed itself it
                    // need not do again.)
                    let stamp = ready_stamp(list);
                    ENTRY_ONCE.with(|m| m.borrow_mut().remember(stamp, spot, depth));
                }
            }
        }
    }

    /// `VICTORY_TABLE_STAGE=1` (off by default, live with `VICTORY_AB`):
    /// staged direct-table walk (Step A of `docs/design-list-translation.md`).
    /// Resolves `(table, heap, host)` once per root slot, captures title
    /// descriptor records for a batch in declaration order while prefetching
    /// `host.made.quick(index)`, and caches `ready_stamp(list)` across
    /// `ENTRY_ONCE` hits.
    fn tables_direct_staged<const PROOF: bool>(
        &self,
        list: &HostList,
        direct: &[DirectEntry],
        fresh: &[u64; 4],
        inplace: &[u64; 4],
        compute: bool,
    ) -> Option<bool> {
        const BATCH: usize = 32;
        let selected_slot = |mask: &[u64; 4], slot: u8| mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0;
        let roots = self.roots_ref(compute);
        let once_enabled = entry_once();
        let mut requested = 0u64;
        let mut hits = 0u64;
        let mut depth_hit = false;
        let direct_receipts = once_enabled && entry_slots();
        let listed = victory_shader::emit::root_cbv();
        let mut stamp = if once_enabled { ready_stamp(list) } else { (0, 0, 0, 0) };
        let mut last_slot: Option<(u8, u64, &crate::descriptor::Heap, &crate::descriptor::host::HostHeap)> = None;
        let mut staged: [Option<(&crate::descriptor::host::HostHeap, u32, ResourceType, crate::descriptor::host::DrawRecord)>; BATCH] = [None; BATCH];

        for chunk in direct.chunks(BATCH) {
            let mut count = 0usize;
            // Only the leading ready entries may bypass staging. Once an
            // entry needs work, the suffix retains its ordinary ordering.
            let mut ready_prefix = direct_receipts;
            if ready_prefix {
                stamp = ready_stamp(list);
            }
            for u in chunk {
                if selected_slot(fresh, u.slot) {
                    continue;
                }
                if u.kind == ResourceType::Cbv && selected_slot(inplace, u.slot) {
                    continue;
                }
                lc::add(Metric::DirectEntry, 1);
                if PROOF { requested += 1; }
                let (host, index, handle) = if let Some((slot, table, heap, host)) = last_slot
                    && slot == u.slot
                {
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(index) = heap.index(handle) {
                        (host, index, handle)
                    } else {
                        let Some(heap) = self.heap_of(handle) else { continue };
                        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else { continue };
                        (host, index, handle)
                    }
                } else {
                    let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                        continue;
                    };
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    let Some(heap) = self.heap_of(handle) else {
                        continue;
                    };
                    let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
                        continue;
                    };
                    last_slot = Some((u.slot, table, heap, host));
                    (host, index, handle)
                };
                let record = crate::descriptor::host::DrawRecord::capture(handle);
                if ready_prefix {
                    let tested = TESTED_DEPTH.get();
                    if matches!(u.kind, ResourceType::Srv | ResourceType::Cbv) {
                        let spot = (host.id(), index, u.kind, record.words(), tested.0);
                        if let Some(depth) = ENTRY_ONCE.with(|m| m.borrow_mut().probe(stamp, &spot)) {
                            lc::add(Metric::EntryMemo, 1);
                            if PROOF { hits += 1; depth_hit |= depth; }
                            if depth {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                            continue;
                        }
                    }
                    ready_prefix = false;
                }
                host.prefetch_quick(index);
                staged[count] = Some((host, index, u.kind, record));
                count += 1;
            }
            if count == 0 {
                continue;
            }
            // A destination observed twice in a pending chunk may be
            // rewritten between observations. In the receipt path finish it
            // in declaration order rather than publishing two pending views
            // of one slot together.
            let unique = !direct_receipts || staged[..count].iter().enumerate().all(|(i, item)| {
                let Some((host, index, _, _)) = item else { return true };
                staged[..i].iter().all(|prior| prior.as_ref().is_none_or(|(h, k, _, _)| {
                    !std::ptr::eq(*h, *host) || k != index
                }))
            });
            if listed && count >= 2 && unique && crate::descriptor::host::HostHeap::direct_copy_batch() {
                let tested = TESTED_DEPTH.get();
                let mut spots: [Option<EntrySpot>; BATCH] = [None; BATCH];
                let mut skip = [false; BATCH];
                let mut batch_host: Option<&crate::descriptor::host::HostHeap> = None;
                let mut same_host = true;
                let mut batch_in = [const { (0usize, 0u32, std::mem::MaybeUninit::<crate::descriptor::host::DrawRecord>::uninit()) }; BATCH];
                let mut n_in = 0usize;
                let mut any_depth = false;
                if once_enabled {
                    ENTRY_ONCE.with(|m| {
                        let mut m = m.borrow_mut();
                        for (i, item) in staged.iter().take(count).enumerate() {
                            let Some(&(host, index, kind, record)) = item.as_ref() else {
                                skip[i] = true;
                                continue;
                            };
                            if matches!(kind, ResourceType::Srv | ResourceType::Cbv) {
                                let spot_now = (entry_heap_id(host), index, kind, record.words(), tested.0);
                                if let Some(depth) = m.probe(stamp, &spot_now) {
                                    lc::add(Metric::EntryMemo, 1);
                            if PROOF { hits += 1; depth_hit |= depth; }
                                    any_depth |= depth;
                                    skip[i] = true;
                                    continue;
                                }
                                spots[i] = Some(spot_now);
                            } else if direct_receipts {
                                m.forget(host.id(), index);
                            }
                            match batch_host {
                                None => batch_host = Some(host),
                                Some(h) if !std::ptr::eq(h, host) => same_host = false,
                                _ => {}
                            }
                            batch_in[n_in] = (i, index, std::mem::MaybeUninit::new(record));
                            n_in += 1;
                        }
                    });
                    if any_depth {
                        TESTED_DEPTH.set((tested.0, true));
                    }
                } else {
                    for (i, item) in staged.iter().take(count).enumerate() {
                        let Some(&(host, index, _, record)) = item.as_ref() else {
                            skip[i] = true;
                            continue;
                        };
                        match batch_host {
                            None => batch_host = Some(host),
                            Some(h) if !std::ptr::eq(h, host) => same_host = false,
                            _ => {}
                        }
                        batch_in[n_in] = (i, index, std::mem::MaybeUninit::new(record));
                        n_in += 1;
                    }
                }
                let mut views_out: [Option<View>; BATCH] = [const { None }; BATCH];
                if let Some(host) = batch_host
                    && same_host
                    && n_in >= 2
                {
                    // SAFETY: `n_in >= 2`, so `batch_in[0]` was initialized above.
                    let mut slice_in = [(0usize, 0u32, unsafe { batch_in[0].2.assume_init() }); BATCH];
                    for k in 1..n_in {
                        // SAFETY: `batch_in[0..n_in]` were initialized above.
                        slice_in[k] = (batch_in[k].0, batch_in[k].1, unsafe { batch_in[k].2.assume_init() });
                    }
                    // SAFETY: `n_in >= 2`, so `batch_in[0]` was initialized above.
                    slice_in[0] = (batch_in[0].0, batch_in[0].1, unsafe { batch_in[0].2.assume_init() });
                    host.mirror_draw_batch(self.recording, &slice_in[..n_in], &mut views_out);
                } else {
                    for k in 0..n_in {
                        let (i, index) = (batch_in[k].0, batch_in[k].1);
                        // SAFETY: `batch_in[0..n_in]` were initialized above.
                        let record = unsafe { batch_in[k].2.assume_init() };
                        if let Some(&(host, _, _, _)) = staged[i].as_ref() {
                            views_out[i] = host.mirror_draw(self.recording, index, record, true);
                        }
                    }
                }
                let mut pending_memo: [Option<(EntrySpot, bool)>; BATCH] = [None; BATCH];
                let mut n_memo = 0usize;
                for i in 0..count {
                    if skip[i] {
                        staged[i] = None;
                        continue;
                    }
                    let Some((host, index, kind, _)) = staged[i].take() else {
                        continue;
                    };
                    let spot = spots[i];
                    if let Some(view) = views_out[i].take() {
                        let tested_now = TESTED_DEPTH.get();
                        let deferred_before = spot.is_some() && crate::residency::take_staging_deferred();
                        if spot.is_some() {
                            TESTED_DEPTH.set((tested_now.0, false));
                        }
                        readable(list, kind, &view);
                        if crate::descriptor::host::is_texture_view(&view) {
                            host.texture_slot_tabled(index, true);
                        } else {
                            host.slot_tabled(index);
                        }
                        if let Some(spot) = spot {
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested_now.0, tested_now.1 || depth));
                            let deferred = crate::residency::take_staging_deferred();
                            if deferred_before || deferred {
                                crate::residency::note_staging_deferred();
                            } else {
                                let now = ready_stamp(list);
                                if now != stamp {
                                    n_memo = 0;
                                    stamp = now;
                                }
                                pending_memo[n_memo] = Some((spot, depth));
                                n_memo += 1;
                            }
                        } else if once_enabled {
                            let now = ready_stamp(list);
                            if now != stamp {
                                n_memo = 0;
                                stamp = now;
                            }
                        }
                    }
                }
                if n_memo > 0 {
                    ENTRY_ONCE.with(|m| {
                        let mut m = m.borrow_mut();
                        for &(spot, depth) in pending_memo.iter().take(n_memo).flatten() {
                            m.remember(stamp, spot, depth);
                        }
                    });
                }
                continue;
            }
            for item in staged.iter_mut().take(count) {
                let Some((host, index, kind, record)) = item.take() else {
                    continue;
                };
                let once = once_enabled && matches!(kind, ResourceType::Srv | ResourceType::Cbv);
                let tested = TESTED_DEPTH.get();
                let mut spot = None;
                if once {
                    let spot_now = (entry_heap_id(host), index, kind, record.words(), tested.0);
                    let hit = ENTRY_ONCE.with(|m| m.borrow_mut().probe(stamp, &spot_now));
                    if let Some(depth) = hit {
                        lc::add(Metric::EntryMemo, 1);
                            if PROOF { hits += 1; depth_hit |= depth; }
                        if depth {
                            TESTED_DEPTH.set((tested.0, true));
                        }
                        continue;
                    }
                    spot = Some(spot_now);
                } else if direct_receipts {
                    ENTRY_ONCE.with(|m| m.borrow_mut().forget(host.id(), index));
                }
                let mirrored = host.mirror_draw(self.recording, index, record, listed);
                if let Some(view) = mirrored {
                    let deferred_before = spot.is_some() && crate::residency::take_staging_deferred();
                    if spot.is_some() {
                        TESTED_DEPTH.set((tested.0, false));
                    }
                    readable(list, kind, &view);
                    if crate::descriptor::host::is_texture_view(&view) {
                        host.texture_slot_tabled(index, true);
                    } else {
                        host.slot_tabled(index);
                    }
                    if let Some(spot) = spot {
                        let depth = TESTED_DEPTH.get().1;
                        TESTED_DEPTH.set((tested.0, tested.1 || depth));
                        let deferred = crate::residency::take_staging_deferred();
                        if deferred_before || deferred {
                            crate::residency::note_staging_deferred();
                        } else {
                            stamp = ready_stamp(list);
                            ENTRY_ONCE.with(|m| m.borrow_mut().remember(stamp, spot, depth));
                        }
                    } else if once_enabled {
                        // A non-memoized entry (e.g. UAV) may have advanced list.epoch() or copies_mark().
                        stamp = ready_stamp(list);
                    }
                }
            }
        }
        all_direct_ready(requested, hits, depth_hit)
    }

    /// The descriptors a shader reads through tables. Tables holding a
    /// constant buffer are made afresh for the draw in dynamic slots, with
    /// the constant data copied to upload memory when the list is
    /// submitted: the host wants constant buffers 256-byte aligned, the
    /// console only 16. Returns those tables' new byte offsets by root
    /// parameter; the other tables' slots are made from the title's.
    ///
    /// Within a list, the same table holding the same descriptors is made
    /// once: its constant data is copied at submission either way, and the
    /// big tables the world binds would otherwise take hundreds of slots per
    /// draw, wrapping the dynamic slots onto lists not yet submitted.
    pub(crate) fn tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
    ) -> Few<(u8, u32), 16> {
        let inplace_on = tables_inplace();
        let classification_time = lc::time(Metric::ClassifyNs);
        let (fresh, inplace) = self.classify_table_groups(list, plan, compute, inplace_on);
        drop(classification_time);
        let direct_time = lc::time(Metric::DirectNs);
        self.emit_direct_tables(list, plan, &fresh, &inplace, compute);
        drop(direct_time);
        let _fresh_time = lc::time(Metric::FreshNs);
        let mut made = Few::default();
        let ordered = crate::asked_for!("VICTORY_TABLE_ENTRY_CURSOR");
        for group in &plan.groups {
            if !selected_table_slot(&fresh, group.slot) {
                continue;
            }
            if let Some(offset) = self.emit_fresh_group(list, plan, group, compute, ordered) {
                made.push((group.slot, offset));
            }
        }
        made
    }

    fn classify_table_groups(
        &self,
        list: &HostList,
        plan: &TablePlan,
        compute: bool,
        inplace_on: bool,
    ) -> ([u64; 4], [u64; 4]) {
        let mut fresh = [0u64; 4];
        // `VICTORY_TABLES_INPLACE`: the tables with constant buffers that are the title's own.
        let mut inplace = [0u64; 4];
        for group in &plan.groups {
            let slot = group.slot;
            // A promoted CBV normally leaves its UAVs in the mutable title
            // table. For this selected capture-only dispatch, use the normal
            // dynamic table materialization and refresh instead. The sample
            // is an alternate binding, never evidence of direct-slot custody.
            let capture_table = compute && decal_capture::tracking(slot, 0);
            let kept = !capture_table && inplace_on
                && group.has_cbv
                && match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => self.constants_inplace(list, group, table),
                    _ => false,
                };
            if kept {
                inplace[usize::from(slot / 64)] |= 1u64 << (slot % 64);
                crate::port_cbv::inplace_count(crate::port_cbv::count::TABLES);
            } else if inplace_on && group.has_cbv {
                crate::port_cbv::inplace_count(crate::port_cbv::count::REFUSED_TABLES);
            }
            let needs_snapshot = capture_table || (group.has_cbv && !kept)
                || match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::Table(table)) => self.heap_of(table).is_some_and(|heap| {
                        heap.host()
                            .is_some_and(|host| group.needs_snapshot(heap, host.count(), table))
                    }),
                    _ => false,
                };
            if needs_snapshot {
                lc::add(Metric::FreshGroup, 1);
                fresh[usize::from(slot / 64)] |= 1u64 << (slot % 64);
            } else {
                lc::add(Metric::DirectGroup, 1);
            }
        }
        (fresh, inplace)
    }

    fn emit_direct_tables(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        fresh: &[u64; 4],
        inplace: &[u64; 4],
        compute: bool,
    ) {
        if !plan.direct.is_empty() && crate::toggled_off!("VICTORY_TABLE_STAGE") {
            let proof = self.direct_ring_proof(list, plan, fresh, inplace, compute);
            if let Some(proof) = &proof {
                lc::add(Metric::RingReadyCandidate, 1);
                lc::add(Metric::RingReadyCandidateEntries, proof.entries);
            }
            let hit = proof.as_ref().and_then(|p| {
                ENTRY_ONCE.with(|memo| memo.borrow().direct_ring_hit(p))
                    .filter(|_| p.current(list))
            });
            if let Some(depth) = hit {
                if depth {
                    TESTED_DEPTH.set((TESTED_DEPTH.get().0, true));
                }
                lc::add(Metric::RingReadyPlan, 1);
                lc::add(Metric::RingReadyEntries, proof.as_ref().unwrap().entries);
            } else {
                let all_ready = if proof.is_some() {
                    self.tables_direct_staged::<true>(list, &plan.direct, fresh, inplace, compute)
                } else {
                    self.tables_direct_staged::<false>(list, &plan.direct, fresh, inplace, compute)
                };
                if let (Some(proof), Some(depth)) = (proof, all_ready)
                    && proof.current(list)
                {
                    ENTRY_ONCE.with(|memo| memo.borrow_mut().remember_direct_ring(proof, depth));
                }
            }
        } else {
            for entry in &plan.direct {
                if !selected_table_slot(fresh, entry.slot) {
                    // (The constant buffers of a table kept in place were looked after already.)
                    if entry.kind == ResourceType::Cbv && selected_table_slot(inplace, entry.slot) {
                        continue;
                    }
                    self.table_entry(list, entry, compute);
                }
            }
        }
    }

    fn emit_fresh_group(
        &mut self,
        list: &HostList,
        plan: &TablePlan,
        group: &TableGroup,
        compute: bool,
        ordered: bool,
    ) -> Option<u32> {
            let slot = group.slot;
            let capture_table = compute && decal_capture::tracking(slot, 0);
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                return None;
            };
            let entries = &group.entries;
            let heap = self.heap_of(table)?;
            if heap.samplers() || (table - heap.start) % 32 != 0 {
                return None;
            }
            let host = heap.host()?;
            let mut selected: Vec<u32> = group
                .indexed
                .iter()
                .map(|index| {
                    let constant = self.user_value(
                        compute,
                        index.constant_slot,
                        RootType::Constants,
                        index.constant_dword,
                    );
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                })
                .collect();
            selected.sort_unstable();
            selected.dedup();
            let n = (group.max_dword / 8).max(selected.last().copied().unwrap_or(0)) + 1;
            let last = table.checked_add(u64::from(n - 1) * 32);
            if n > crate::descriptor::host::DYNAMIC
                || last.and_then(|handle| heap.index(handle)).is_none()
            {
                once!(slot, n, id = "E-GPU-DRAW-FRESH-DESCRIPTOR-TABLE-EXCEEDS", "fresh descriptor table exceeds the available span");
                return None;
            }
            // The table and what its entries hold (record words).
            let wanted = match group.named {
                Some(bits) if n <= 64 && table_named() => selected.iter().fold(bits, |bits, &k| bits | 1 << k),
                _ => u64::MAX,
            };
            // `VICTORY_TABLE_KEY_WANTED=1` (off by default; live with `VICTORY_AB`): with
            // `VICTORY_TABLE_NAMED` a table is made of the `wanted` slots only, so what the
            // other slots hold (stale records the title left in them, none of them read) cannot
            // change the table and is left out of its key: the same table seen again with
            // other words in a slot nothing reads is the table made already, not another range
            // of dynamic slots. Slots past 64, or a shader that computes its slots (`wanted`
            // all ones), are hashed whole as before.
            let key_slots = if wanted != u64::MAX && key_wanted() { wanted } else { u64::MAX };
            let ring_identity = if fresh_ring_keys_on()
                && cbv_snapshots() && ready_once() && !capture_table
                && !group.has_uav && selected.is_empty()
                && !victory_core::table_fill::on()
            {
                fresh_ring_identity(list, host, table, n, (wanted, key_slots),
                    table_reader(plan, group, STORES.get(), TESTED_DEPTH.get().0), compute)
            } else {
                None
            };
            if let Some(identity) = &ring_identity {
                lc::add(Metric::FreshRingCandidate, 1);
                lc::fresh_ring_candidate();
                let hit = self.fresh_ring_keys.get(identity)
                    .and_then(|key| self.fresh_tables.get(&key))
                    .and_then(|known| known.ring_ready(n, wanted, ready_stamp(list), identity.reader, list.writes_recorded()));
                if let Some((first, depth)) = hit
                    && identity.current(list)
                {
                    // The original exact observations remain in the recording
                    // until its normal records_match submission check.
                    // No readiness was inferred from the ring's immutability.
                    if depth {
                        TESTED_DEPTH.set((identity.reader.3, true));
                    }
                    lc::add(Metric::FreshReuse, 1);
                    lc::add(Metric::FreshRingHit, 1);
                    let removed = identity.hash_records();
                    lc::add(Metric::FreshRingHashRemoved, removed);
                    lc::fresh_ring_hit(removed);
                    return Some(first * 32);
                }
            }
            // `VICTORY_TABLE_WORDS_REUSE=1` (off by default, live with `VICTORY_AB`): keep the 12-byte
            // records read while hashing the table key (for slots < 64) so the slot loop avoids
            // re-reading title memory and skips `make_listed_with` for inline CBV records.
            let reuse_words = crate::toggled_off!("VICTORY_TABLE_WORDS_REUSE");
            let mut table_words = [const { std::mem::MaybeUninit::<[u32; 3]>::uninit() }; 64];
            let mut table_words_mask = 0u64;
            let key = {
                let mut h = RecordHash::default();
                if key_slots != u64::MAX {
                    h.add([key_slots as u32, (key_slots >> 32) as u32, 0]);
                }
                for k in (0..n).filter(|&k| hash_slot(key_slots, k)) {
                    lc::add(Metric::HashRecord, 1);
                    let at = table + u64::from(k) * 32;
                    // SAFETY: a descriptor slot in title memory.
                    let words = unsafe { (crate::native_r2::seen(at) as *const [u32; 3]).read_unaligned() };
                    if wanted >> k.min(63) & 1 != 0 {
                        crate::list::thin::looked_at(at, words);
                    }
                    if reuse_words && k < 64 {
                        table_words[k as usize].write(words);
                        table_words_mask |= 1u64 << k;
                    }
                    h.add(words);
                }
                (table, n, h.0)
            };
            // Only publish after the ordinary exact record observation
            // pass. A refused/evicted table has no primary map entry and
            // cannot later return through this index.
            if let Some(identity) = ring_identity
                && identity.current(list)
            {
                self.fresh_ring_keys.remember(identity, key);
            }
            // `VICTORY_TABLE_FILL=1`: what the title's fill said of this table against what
            // this pass reads of it (`crate::table_fill`).
            if victory_core::table_fill::on() {
                let named = entries.iter().map(|u| (u.table_offset_dwords / 8, Some(u.kind)));
                let picked = selected.iter().map(|&k| (k, None));
                crate::table_fill::census(table, named.chain(picked), self.fresh_tables.contains_key(&key));
            }
            // Who reads of it, and as what, as far as [`readable`] goes by it.
            let reader = table_reader(plan, group, STORES.get(), TESTED_DEPTH.get().0);
            // (The slots to make: all the reader wants, or those of them a table made already lacks.)
            let mut fill = wanted;
            let mut there = None;
            let written = if cbv_snapshots() { list.writes_recorded() } else { 0 };
            let view_for = |k: u32, handle: u64| -> Option<View> {
                if k < 64 && (table_words_mask >> k) & 1 != 0 {
                    // SAFETY: bit `k` in `table_words_mask` was set right after `table_words[k].write(words)`.
                    let words = unsafe { table_words[k as usize].assume_init() };
                    if words[0] != crate::descriptor::VIEW_TAG {
                        return None;
                    }
                    if let Some((address, size)) = crate::descriptor::inline_constant(words) {
                        return Some(View::Constant(address, size));
                    }
                    crate::descriptor::view_at(words[1], words[2])
                } else {
                    crate::descriptor::view(handle)
                }
            };
            // The title's copies recorded since may have written its constant
            // buffers: then this reader gets a table of its own, whose bytes are
            // taken after them.
            if !capture_table && let Some(known) = self.fresh_tables.get_mut(&key)
                && known.written != written
            {
                let made = known.made;
                let constants = (0..n).filter(|&k| k >= 64 || made >> k & 1 != 0).filter_map(|k| {
                    match view_for(k, table + u64::from(k) * 32) {
                        Some(View::Constant(address, size)) => Some((address as usize, size as usize)),
                        _ => None,
                    }
                });
                if list.written_over(known.written, constants) {
                    CBV_SNAPSHOTS[0].fetch_add(1, Ordering::Relaxed);
                    self.fresh_tables.remove(&key);
                } else {
                    known.written = written;
                }
            }
            if !capture_table && let Some(known) = self.fresh_tables.get_mut(&key) {
                lc::add(Metric::FreshReuse, 1);
                let first = known.first;
                fill = if n <= 64 { wanted & !known.made & (u64::MAX >> (64 - n)) } else { 0 };
                known.made |= fill;
                // This reader had it brought up to date, and nothing in the
                // list changed since: nothing to do again.
                let once = ready_once() && selected.is_empty() && !group.has_uav;
                if once
                    && fill == 0
                    && known.stamp == ready_stamp(list)
                    && let Some(depth) = known.ready.get(reader)
                {
                    if depth {
                        TESTED_DEPTH.set((reader.3, true));
                    }
                    return Some(first * 32);
                }
                let depth_before = TESTED_DEPTH.get();
                let deferred_before = once && crate::residency::take_staging_deferred();
                TESTED_DEPTH.set((depth_before.0, false));
                for u in entries.iter().filter(|u| u.kind != ResourceType::Cbv) {
                    let k = u.table_offset_dwords / 8;
                    let handle = table + u64::from(u.table_offset_dwords) * 4;
                    if let Some(view) = view_for(k, handle) {
                        readable(list, u.kind, &view);
                    }
                }
                for &k in &selected {
                    if group.entry(k).is_some() {
                        continue;
                    }
                    let handle = table + u64::from(k) * 32;
                    if let Some(view) = view_for(k, handle)
                        && let Some(kind) = view_kind(&view)
                    {
                        readable(list, kind, &view);
                    }
                }
                let depth = TESTED_DEPTH.get().1;
                TESTED_DEPTH.set((depth_before.0, depth_before.1 || depth));
                if once {
                    let deferred = crate::residency::take_staging_deferred();
                    if deferred_before || deferred {
                        crate::residency::note_staging_deferred();
                    } else if let Some(known) = self.fresh_tables.get_mut(&key) {
                        known.remember_ready(ready_stamp(list), reader, depth);
                    }
                }
                if fill == 0 {
                    return Some(first * 32);
                }
                there = Some(first);
            }
            // `VICTORY_LT_CENSUS=1` (off by default, was `VICTORY_LT_NO_CENSUS`, which
            // ran it by default; live with `VICTORY_AB`, `ab` builds only, the census
            // does not exist in the others): the census of the tables made (atomics on
            // lines every list thread writes, a hash of each table's records and a
            // mutex of 64 with a SipHash map in `table_seen`) is taken only when asked
            // for, so a measuring build pays what a release build pays (the sampled
            // profile of the six list threads, us5-1130-1202, had the map's insert and
            // the locks in `tables`). Nothing reads it but the stats line (its
            // "tables made" numbers read 0 without it); the tables made are the same.
            #[cfg(feature = "ab")]
            if crate::asked_for!("VICTORY_LT_CENSUS") {
                TABLES_MADE[0].fetch_add(u64::from(there.is_none()), Ordering::Relaxed);
                TABLES_MADE[1].fetch_add(if there.is_none() { u64::from(n) } else { 0 }, Ordering::Relaxed);
                let made = if n <= 64 { (fill & (u64::MAX >> (64 - n))).count_ones() } else { n };
                TABLES_MADE[2].fetch_add(u64::from(made), Ordering::Relaxed);
                if there.is_none() {
                    TABLES_OF[usize::from(!group.has_cbv)].fetch_add(1, Ordering::Relaxed);
                    let (mut h, mut constants) = (RecordHash::default(), 0);
                    for k in (0..n).filter(|&k| k >= 64 || group.named.unwrap_or(u64::MAX) >> k & 1 != 0) {
                        if group.entry(k).is_some_and(|u| u.kind == ResourceType::Cbv) {
                            constants += 1;
                            continue;
                        }
                        let at = table + u64::from(k) * 32;
                        // SAFETY: a descriptor slot in title memory.
                        h.add(unsafe { (crate::native_r2::seen(at) as *const [u32; 3]).read_unaligned() });
                    }
                    #[cfg(not(feature = "diagnostics"))]
                    table_seen(h.0 ^ u64::from(n), constants, !group.indexed.is_empty());
                    #[cfg(feature = "diagnostics")]
                    let _ = (h, constants);
                }
            }
            let first = match there {
                Some(first) => first,
                None => {
                    let Some(first) = host.dynamic_waiting(n) else {
                        // No room: the draw must not run with the title's own
                        // offsets (slots never made for it); `bind` drops it.
                        return Some(u32::MAX);
                    };
                    lc::add(Metric::FreshNew, 1);
                    if !capture_table {
                        self.fresh_tables.insert(key, FreshTable { first, made: wanted, stamp: (0, 0, 0, 0), ready: Readers::default(), written });
                    }
                    self.dynamic
                        .push((std::ptr::from_ref(heap) as usize, host.id(), first, n));
                    first
                }
            };
            if compute { decal_capture::producer_table(slot, there.is_none()); }
            // `VICTORY_TABLE_PREFETCH`: the state of the slots this table fills, asked for ahead.
            if crate::descriptor::host::table_prefetch() {
                host.warm_run(first, n);
            }
            // The title's own slots of this table: what the draw reads of
            // them it brings up to date here, in the dynamic slots.
            let title_first = heap.index(table).filter(|first| first + n <= host.count());
            // They are such a table's, whatever they hold. (Of a big one,
            // which may lie over slots shaders pick by index, only the ones
            // the shader names.)
            if let Some(title) = title_first {
                for k in (0..n).filter(|&k| n <= 64 || group.entry(k).is_some()) {
                    host.slot_tabled(title + k);
                }
            }
            // The normal uncached descriptor constructor supplies the raw
            // creation tap, and readable() supplies the same-shadow receipt.
            // Do not substitute a stale staging descriptor or rebuild from
            // a second title lookup after binding.
            let list_views = !capture_table && crate::descriptor::host::list_views();
            let mut owned_batch;
            if self.recording == 0 {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.recording = NEXT.fetch_add(1, Ordering::Relaxed);
            }
            let recording = self.recording;
            // `VICTORY_DESCRIPTOR_FAST`: the table's descriptor copies gather
            // in `batch` and go out as runs after the loop, and a constant
            // buffer view of a title copy is made from what the copy knows
            // of its buffer (idea from the RAZDA4A-XEN fork).
            let fast = crate::descriptor::host::descriptor_fast();
            // `VICTORY_TABLE_LEAN` gathers them too, in the batch the list keeps.
            let lean = crate::descriptor::host::table_lean();
            let mut batch = if fast || lean {
                if lean {
                    self.copies.clear();
                    Some(&mut self.copies)
                } else {
                    // (A batch of its own, as `VICTORY_DESCRIPTOR_FAST` alone has made it.)
                    owned_batch = crate::descriptor::host::CopyBatch::new();
                    Some(&mut owned_batch)
                }
            } else {
                None
            };
            // `VICTORY_CBV_FAST`, read once for the table (a flip never
            // splits it), and the scratch chunk's buffer its slots share.
            let cbv_fast = crate::descriptor::host::cbv_fast();
            let mut scratch_cache: Option<(ID3D12Resource, u64)> = None;
            // `VICTORY_TABLE_REST`: what this table holds but constant buffers, looked for among
            // the tables of the list made before (see [`Rest`]). The key says the table's size,
            // which slots are made and which of them are constant buffers, and what the others
            // hold: not where the table lies (the title gives each draw a ring of its own).
            let rest_key = (there.is_none()
                && fill == wanted
                && n <= 64
                && selected.is_empty()
                && !group.has_uav
                && list_views
                && table_rest()
                && crate::descriptor::host::lists_hold()
                && ready_once())
            .then(|| {
                let mut h = RecordHash::default();
                h.add([n, wanted as u32, (wanted >> 32) as u32]);
                h.add([group.cbv_bits as u32, (group.cbv_bits >> 32) as u32, 0]);
                for k in (0..n).filter(|&k| fill >> k & 1 != 0 && group.cbv_bits >> k & 1 == 0) {
                    // SAFETY: a descriptor slot in title memory.
                    h.add(unsafe { (crate::native_r2::seen(table + u64::from(k) * 32) as *const [u32; 3]).read_unaligned() });
                }
                h.0
            });
            let tested_now = TESTED_DEPTH.get().0;
            let mut rest_done = 0u64;
            if let Some(key) = &rest_key
                && let Some(r) = self.rests.get(key)
                && r.recording == recording
                && r.epoch == list.epoch()
                && r.tested == tested_now
                && r.n == n
                && r.wanted == wanted
                && let Some(run) = self.rest_slots.get(r.first as usize..(r.first + r.len) as usize)
                && host.listed_run_write(recording, r.views, run, first, batch.as_deref_mut())
            {
                rest_done = r.mask;
                // The title's slots of this table, one for each texture the run shows: told as the
                // table's, and made in place (what a slot does the first time it is made in a
                // list, `listed.tabled` below), since this table's slots are not the other's.
                if let Some(title) = title_first {
                    for s in run.iter().filter(|s| s.texture) {
                        host.texture_slot_tabled(title + u32::from(s.k), true);
                        host.mirror_after(list, title + u32::from(s.k), table + u64::from(s.k) * 32);
                    }
                }
                if r.depth {
                    TESTED_DEPTH.set((tested_now, true));
                }
                REST_USED[0].fetch_add(1, Ordering::Relaxed);
                REST_USED[1].fetch_add(u64::from(r.mask.count_ones()), Ordering::Relaxed);
            }
            // (Slots of a first such table that a later one may take: with the epoch they were
            // up to date at, in the list's scratch.)
            let harvesting = rest_key.is_some() && rest_done == 0;
            if harvesting {
                self.rest_harvest.clear();
            }
            let mut harvest_depth = false;
            let views_now = if harvesting { crate::descriptor::host::views_gen(recording) } else { 0 };
            // The whole range: a shader may index past the entries its
            // used-resource list names (descriptor arrays).
            let mut entry_cursor = 0;
            let mut recovered_null = false;
            for k in (0..n).filter(|&k| k >= 64 || fill >> k & 1 != 0) {
                if k < 64 && rest_done >> k & 1 != 0 {
                    continue;
                }
                lc::add(Metric::FillSlot, 1);
                let index = first + k;
                let used = if ordered { group.entry_ordered(k, &mut entry_cursor) } else { group.entry(k) };
                // SAFETY: `table_words_mask` bit `k` is set only after `table_words[k].write(words)`.
                let cached = (reuse_words && k < 64 && table_words_mask >> k & 1 != 0)
                    .then(|| unsafe { table_words[k as usize].assume_init() });
                let inline_cbv = cached.and_then(crate::descriptor::inline_constant);
                // A view this list has made before: its descriptor copied,
                // and nothing more if nothing changed in the list since.
                if compute && decal_capture::tracking(slot,k) { decal_capture::start_raw(slot,k); }
                let want_srv_ready = used.is_some_and(|u| u.kind == ResourceType::Srv);
                let epoch_now = list.epoch();
                let tested_slot = TESTED_DEPTH.get();
                let listed_words = if list_views && inline_cbv.is_none() {
                    match cached {
                        Some(w) => crate::descriptor::is_view_tag(w).then_some(w),
                        None => crate::descriptor::record_at(table + u64::from(k) * 32),
                    }
                } else {
                    None
                };
                // A raw view of bytes already in the card's memory (a draw's constants): made
                // from its record, with nothing to look up or bring up to date.
                if let Some(words) = listed_words
                    && used.is_none_or(|u| u.kind != ResourceType::Uav)
                    && !(compute && decal_capture::tracking(slot, k))
                    && host.window_at(index, words)
                {
                    continue;
                }
                if let Some(words) = listed_words
                    && let Some((mut listed, inline_view)) = host.make_listed_with_view(
                        recording,
                        words,
                        index,
                        batch.as_deref_mut(),
                        Some(&mut self.holds),
                        want_srv_ready,
                        epoch_now,
                        tested_slot.0,
                    )
                {
                    #[cfg(feature = "diagnostics")]
                    if let Some(probe) = super::interface::ui_probe_event() {
                        tracing::info!(probe, slot, entry = k, heap = host.id(), index, ?words,
                            "Frame Warp UI probe: listed descriptor source record and destination slot");
                    }
                    let kind = used
                        .map(|u| u.kind)
                        .or_else(|| selected.binary_search(&k).ok().and(listed.kind));
                    let was = (listed.ready, listed.tabled);
                    if let Some(kind) = kind {
                        let tested = tested_slot;
                        if kind == ResourceType::Srv && listed.ready.0 == epoch_now && listed.ready.1 == tested.0 {
                            if listed.ready.2 {
                                TESTED_DEPTH.set((tested.0, true));
                            }
                        } else if let Some(view) = inline_view.or_else(|| crate::descriptor::host::listed_view(recording, words)) {
                            let _ = crate::residency::take_staging_deferred();
                            TESTED_DEPTH.set((tested.0, false));
                            readable(list, kind, &view);
                            let depth = TESTED_DEPTH.get().1;
                            TESTED_DEPTH.set((tested.0, tested.1 || depth));
                            if kind == ResourceType::Srv && !crate::residency::take_staging_deferred() {
                                listed.ready = (list.epoch(), tested.0, depth);
                            }
                        }
                    }
                    if compute && decal_capture::tracking(slot, k) && kind == Some(ResourceType::Uav) {
                        let input = decal_capture::take_raw().and_then(|input| crate::descriptor::host::decal_listed_raw(recording, words, input));
                        decal_capture::uav(slot, k, &host.heap, first, input);
                    }
                    // (Told once per record and recording; with
                    // `VICTORY_TABLED_REREAD=1` also of a slot the queue
                    // holds again since: written after its first read.)
                    if let Some(title) = title_first
                        && listed.texture
                        && (listed.tabled != Some((title + k, kind.is_some()))
                            || (crate::descriptor::host::tabled_reread()
                                && kind.is_some()
                                && host.texture_slot_queued(title + k)))
                    {
                        listed.tabled = Some((title + k, kind.is_some()));
                        host.texture_slot_tabled(title + k, kind.is_some());
                        if kind.is_some() {
                            host.mirror_after(list, title + k, table + u64::from(k) * 32);
                        }
                    }
                    if was != (listed.ready, listed.tabled) {
                        crate::descriptor::host::note_listed(recording, words, listed);
                    }
                    if harvesting
                        && k < 64
                        && kind == Some(ResourceType::Srv)
                        && listed.ready.1 == tested_now
                        && listed.place.views == views_now
                        && views_now != 0
                    {
                        self.rest_harvest.push((
                            crate::descriptor::host::ListedSlot { k: k as u8, texture: listed.texture, place: listed.place },
                            listed.ready.0,
                        ));
                        harvest_depth |= listed.ready.2;
                    }
                    continue;
                }
                let resolved = match inline_cbv {
                    Some((address, size)) => Some(View::Constant(address, size)),
                    None => match cached {
                        Some(w) => crate::descriptor::is_view_tag(w)
                            .then(|| crate::descriptor::view_at(w[1], w[2]))
                            .flatten(),
                        None => crate::descriptor::view(table + u64::from(k) * 32),
                    },
                };
                #[cfg(feature = "diagnostics")]
                if let Some(probe) = super::interface::ui_probe_event() {
                    tracing::info!(probe, slot, entry = k, heap = host.id(), index, view = ?resolved,
                        "Frame Warp UI probe: resolved descriptor source (before materialization)");
                }
                match resolved {
                    Some(View::Constant(address, size)) => {
                        // A constant view of a piece (`crate::pieces`): the card reads its buffer. Off 256 bytes
                        // of it, bytes no program was declared to write are read from the system copy below,
                        // and written ones are moved on the card.
                        if crate::pieces::holds(address, u64::from(size))
                            && let Some(shadow) = crate::shadow::find(address, u64::from(size))
                        {
                            let gpu = shadow.gpu(address);
                            if gpu.is_multiple_of(256) && shadow.left(address) >= u64::from(size).next_multiple_of(256) {
                                shadow.refresh(list, address, u64::from(size));
                                host.constant_at(index, &shadow.buffer, gpu, size);
                                    decal_capture::cbv(slot, k, &host.heap, first, address, size, &shadow.buffer, gpu);
                                continue;
                            }
                            if crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants).is_none()
                                && let Some((buffer, gpu)) = list.card_fill_any(&shadow, address, u64::from(size))
                            {
                                host.constant_at(index, &buffer, gpu, size);
                                    decal_capture::cbv(slot, k, &host.heap, first, address, size, &buffer, gpu);
                                continue;
                            }
                        }
                        // Renderer port 5: title memory in place is the
                        // card's to read where it is; nothing is copied.
                        if crate::port_cbv::in_place_on() {
                            match crate::shadow::find(address, u64::from(size)).filter(|s| s.in_place()) {
                                Some(shadow) => {
                                    let known = if fast { shadow.view_known(address) } else { None };
                                    if host.constant_raw_at_known(index, &shadow.buffer, shadow.gpu(address), size, known) {
                                        crate::port_cbv::in_place(size);
                                        continue;
                                    }
                                    crate::port_cbv::copied(false);
                                }
                                None => crate::port_cbv::copied(true),
                            }
                        }
                        // Constants in the card's own memory (`crate::native_r2`)
                        // that the raw twin did not take (the port is off, or
                        // not on 16 bytes): moved on the card into a buffer of
                        // ours, not read on the CPU across the bus.
                        if let Some((buffer, gpu, base)) = list.card_fill_at_based(address, u64::from(size)) {
                            if crate::descriptor::host::card_held() {
                                host.constant_made_held(index, &buffer, gpu, size, base);
                            } else if let Some(old) = host.constant_made_from(index, &buffer, gpu, size, Some(base)) {
                                crate::host::retire_resource(old);
                            }
                            decal_capture::cbv(slot, k, &host.heap, first, address, size, &buffer, gpu);
                            continue;
                        }
                        // `VICTORY_CBV_FAST`: the chunk's buffer is the table's
                        // loop's, not cloned for each slot.
                        let owned;
                        let (buffer, gpu, to, base) = if cbv_fast {
                            let Some((gpu, to, base)) = list.scratch_cached(u64::from(size), &mut scratch_cache) else {
                                host.make_null(index);
                                continue;
                            };
                            let Some((buffer, _)) = scratch_cache.as_ref() else {
                                host.make_null(index);
                                continue;
                            };
                            (buffer, gpu, to, Some(base))
                        } else {
                            let Some((buffer, gpu, to, base)) = (if fast {
                                list.scratch_held_based(u64::from(size)).map(|(b, g, t, base)| (b, g, t, Some(base)))
                            } else {
                                list.scratch_held(u64::from(size)).map(|(b, g, t)| (b, g, t, None))
                            }) else {
                                host.make_null(index);
                                continue;
                            };
                            owned = buffer;
                            (&owned, gpu, to, base)
                        };
                        let slot = (std::ptr::from_ref(heap) as usize, index);
                        // Inside a title buffer whose host copy is in the
                        // card's memory: read there (`port_cbv::card_on`).
                        if crate::port_cbv::card_on()
                            && let Some(shadow) = crate::shadow::peek(address, u64::from(size)).filter(|s| s.carded())
                            && host.constant_raw_at_known(
                                index,
                                &shadow.buffer,
                                shadow.gpu(address),
                                size,
                                if fast { shadow.view_known(address) } else { None },
                            )
                        {
                            crate::declare::constants_read(address as usize);
                            shadow.refresh(list, address, u64::from(size));
                            list.defer_constants_viewed(to, address as *const u8, slot, shadow, (buffer.clone(), gpu, size));
                            continue;
                        }
                        list.defer_constants(to, address as *const u8, size as usize, slot);
                        match base {
                            Some(base) if cbv_fast => host.constant_made_held(index, buffer, gpu, size, base),
                            _ => {
                                if let Some(old) = host.constant_made_from(index, buffer, gpu, size, base) {
                                    crate::host::retire_resource(old);
                                }
                            }
                        }
                        // The slot may be redirected by card_steps at submission;
                        // the diagnostic consumes that slot on the GPU, not `gpu`.
                        if compute { decal_capture::producer_deferred_cbv(group.slot, k); }
                        decal_capture::cbv(group.slot, k, &host.heap, first, address, size, buffer, gpu);
                    }
                    Some(view) => {
                        if compute && decal_capture::tracking(slot,k) { decal_capture::start_raw(slot,k); }
                        let materialized = host.make_at(index, &view);
                        let kind = used.map(|u| u.kind).or_else(|| {
                            selected.binary_search(&k).ok().and_then(|_| view_kind(&view))
                        });
                        // A refused lazy texture may be made by readability or
                        // the title-slot mirror below. The dynamic slot already
                        // contains null; do not certify it as reusable if that
                        // exact backing becomes available after the failed make.
                        // No extra resource lookup on a successful construction.
                        let waiting = match &view {
                            View::Shader(resource, _) if !materialized
                                && kind == Some(ResourceType::Srv)
                                && crate::resource::host_waits(*resource as This) => Some(*resource as This),
                            _ => None,
                        };
                        if let Some(kind) = kind {
                            readable(list, kind, &view);
                        }
                        if compute && decal_capture::tracking(slot, k) && kind == Some(ResourceType::Uav) {
                            let input=decal_capture::take_raw().filter(|_|materialized).and_then(|input|host.decal_raw_at(index,&view,input));
                            decal_capture::uav(slot, k, &host.heap, first, input);
                        }
                        // The title's slot is a table's: out of the queue
                        // of textures picked by index if the draw read it
                        // (its texture is up to date now), and made in
                        // place as the texture pass would have made it,
                        // for a shader that picks it by index all the same.
                        if let Some(title) = title_first
                            && crate::descriptor::host::is_texture_view(&view)
                        {
                            host.texture_slot_tabled(title + k, kind.is_some());
                            if kind.is_some() {
                                host.mirror_after(list, title + k, table + u64::from(k) * 32);
                            }
                        }
                        recovered_null |= waiting.is_some_and(|resource| crate::resource::made_copy(resource).is_some());
                    }
                    None => {
                        host.make_null(index);
                        if used.is_some() {
                            once!(slot, id = "E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW", "a table entry without a view");
                            if missing_view_details_on() {
                                static SEEN: std::sync::Mutex<Vec<(usize, u8, u32)>> = std::sync::Mutex::new(Vec::new());
                                let first = {
                                    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                                    first_missing_view_detail(&mut seen, (self.pipeline, slot, k))
                                };
                                if first {
                                    let shaders = crate::pipeline::host_pipeline(self.pipeline as This)
                                        .map(|p| {
                                            p.stages
                                                .iter()
                                                .map(|s| format!("{}:{}", s.shader.stage, s.shader.hash))
                                                .collect::<Vec<_>>()
                                                .join(",")
                                        })
                                        .unwrap_or_else(|| "host pipeline unavailable".to_owned());
                                    tracing::warn!(
                                        id = "E-GPU-DRAW-MISSING-VIEW-DETAILS",
                                        frame = crate::frame::current(),
                                        pipeline = format_args!("{:#x}", self.pipeline),
                                        root_slot = slot,
                                        descriptor_offset = k,
                                        table = format_args!("{table:#x}"),
                                        source = if cached.is_some() { "cached words" } else { "title descriptor" },
                                        kind = ?used.map(|u| u.kind),
                                        shaders = %shaders,
                                        "a shader-declared descriptor was unresolved (host null view retained); diagnostic identity, not proof of a black-skin cause"
                                    );
                                }
                            }
                        }
                    }
                }
            }
            if let Some(batch) = batch {
                host.flush_copies(batch);
            }
            if let (Some(key), true) = (rest_key, harvesting) {
                // Only what was up to date at the epoch the list is at now.
                let epoch = list.epoch();
                if self.rests.len() < READY_MOST && self.rest_harvest.iter().any(|(_, ready)| *ready == epoch) {
                    let first = self.rest_slots.len() as u32;
                    let mut mask = 0u64;
                    for (s, ready) in &self.rest_harvest {
                        if *ready == epoch {
                            mask |= 1 << s.k;
                            self.rest_slots.push(*s);
                        }
                    }
                    let len = self.rest_slots.len() as u32 - first;
                    self.rests.insert(
                        key,
                        Rest { recording, views: views_now, epoch, tested: tested_now, n, wanted, depth: harvest_depth, mask, first, len },
                    );
                }
            }
            self.forget_recovered_null_table(key, recovered_null);
            Some(first * 32)
    }

    /// Discard only the reuse receipt. Never repair an existing dynamic run:
    /// a prior draw may already reference it. State::dynamic and Holds keep
    /// the old slots/resources until the usual submission retirement.
    fn forget_recovered_null_table(&mut self, key: (u64, u32, u64), recovered: bool) {
        if recovered {
            self.fresh_tables.remove(&key);
        }
    }
}

fn selected_table_slot(mask: &[u64; 4], slot: u8) -> bool {
    mask[usize::from(slot / 64)] & (1u64 << (slot % 64)) != 0
}

#[cfg(test)]
#[test]
fn direct_ring_whole_receipt_requires_every_hit_and_exact_producer() {
    let slab = 1024;
    assert_eq!(direct_ring_slab(4096, slab, 4096, 12), Some(0));
    assert_eq!(direct_ring_slab(4096, slab, 4096 + 1012, 12), Some(0));
    assert_eq!(direct_ring_slab(4096, slab, 4096 + 1012, 13), None);
    assert_eq!(direct_ring_slab(4096, slab, 4095, 12), None);
    assert_eq!(direct_ring_slab(4096, slab, u64::MAX, 12), None);
    assert_eq!(direct_ring_slab(4096, slab, 4096, 0), None);
    assert_eq!(direct_ring_slab(4096, slab, 4096 + slab as u64 * victory_core::r2gap::RING_SLABS as u64, 12), None);
    assert_eq!(all_direct_ready(0, 0, true), None);
    assert_eq!(all_direct_ready(8, 7, true), None);
    assert_eq!(all_direct_ready(8, 8, false), Some(false));
    assert_eq!(all_direct_ready(8, 8, true), Some(true));

    let stamp = (1, 2, 3, 4);
    let root = DirectRingRoot { table: 4096, bytes: 76, host: 5, slot: 2, slab: 0, lap: u32::MAX };
    let proof = DirectPlanProof {
        plan: 7, compute: true, stamp, written: 9, frame: 10, gone: 11,
        textures: 12, tested: 13, stores: false, ring: (4096, slab),
        roots: [Some(root), None, None, None, None, None, None, None], entries: 3,
    };
    let mut memo = EntryOnce::default();
    let spot = (5, 7, ResourceType::Srv, [1, 2, 3], 13);
    memo.remember(stamp, spot, true);
    memo.remember_direct_ring(proof.clone(), true);
    assert_eq!(memo.direct_ring_hit(&proof), Some(true));
    assert_eq!(memo.probe(stamp, &spot), Some(true));
    assert_eq!(memo.direct_ring_hit(&proof), Some(true));

    let mut changed = proof.clone();
    changed.roots[0].as_mut().unwrap().lap = 0; // wrap at the same address
    assert_eq!(memo.direct_ring_hit(&changed), None);
    changed = proof.clone();
    changed.roots[0].as_mut().unwrap().host += 1; // reused title heap address
    assert_eq!(memo.direct_ring_hit(&changed), None);
    changed = proof.clone();
    changed.roots[0].as_mut().unwrap().bytes += 32;
    assert_eq!(memo.direct_ring_hit(&changed), None);
    changed = proof.clone();
    changed.written += 1;
    assert_eq!(memo.direct_ring_hit(&changed), None);
    changed = proof.clone();
    changed.stamp.1 += 1;
    assert_eq!(memo.direct_ring_hit(&changed), None);
    changed = proof.clone();
    changed.tested += 1;
    assert_eq!(memo.direct_ring_hit(&changed), None);

    // Any mutation/miss in the authority store removes the aggregate proof.
    let different = (5, 7, ResourceType::Srv, [1, 2, 4], 13);
    assert_eq!(memo.probe(stamp, &different), None);
    assert_eq!(memo.direct_ring_hit(&proof), None);
    memo.remember(stamp, spot, true);
    memo.remember_direct_ring(proof.clone(), true);
    memo.forget(spot.0, spot.1);
    assert_eq!(memo.direct_ring_hit(&proof), None);
    memo.remember(stamp, spot, true);
    memo.remember_direct_ring(proof.clone(), true);
    memo.remember(stamp, spot, true);
    assert_eq!(memo.direct_ring_hit(&proof), None);
}

#[cfg(test)]
#[test]
fn compact_direct_plan_preserves_interleaved_declarations() {
    let make = |slot, table_offset_dwords, kind, root| UsedResource {
        slot, table_offset_dwords, kind, root,
        lower_bound: 7, stride: 16, dwords: 8, user_data: 3,
    };
    let used = [
        make(65, 8, ResourceType::Srv, RootType::Table),
        make(2, 0, ResourceType::Cbv, RootType::Table),
        make(65, 8, ResourceType::Uav, RootType::Table),
        make(2, 8, ResourceType::Srv, RootType::Table),
        make(65, 0, ResourceType::Cbv, RootType::Table),
        make(2, 8, ResourceType::Srv, RootType::Table),
        make(7, 0, ResourceType::Srv, RootType::Constants),
        make(255, 0, ResourceType::Srv, RootType::Table),
    ];
    let promoted = [(2, 0)];
    let plan = TablePlan::new_with_root_cbvs(&used, &[], &[], &promoted);
    let expected = [used[0], used[2], used[3], used[4], used[5], used[7]];
    assert_eq!(plan.direct, expected.map(DirectEntry::from));
    // Grouped entries and first-entry lookup still describe the same tables.
    assert_eq!(plan.groups.iter().map(|g| g.slot).collect::<Vec<_>>(), [2, 65, 255]);
    assert_eq!(plan.groups[0].entries, [used[3], used[5]]);
    assert_eq!(plan.groups[1].entries, [used[0], used[2], used[4]]);
    assert_eq!(plan.groups[2].entries, [used[7]]);
    assert!(std::mem::size_of::<DirectEntry>() < std::mem::size_of::<(usize, usize)>());
}

#[cfg(test)]
#[test]
fn recovered_null_table_is_not_reused_or_released() {
    let mut state = State::default();
    let key = (0x1000, 1, 7);
    let other = (0x2000, 1, 8);
    let entry = |first| FreshTable {
        first, made: 1, stamp: (0, 0, 0, 0), ready: Readers::default(), written: 0,
    };
    state.fresh_tables.insert(key, entry(11));
    state.fresh_tables.insert(other, entry(12));
    state.dynamic.push((0, 0, 11, 1));
    // Permanent refusal or unchanged backing is not an eviction.
    state.forget_recovered_null_table(key, false);
    assert_eq!(state.fresh_tables[&key].first, 11);
    // The same resource became available after writing null.
    state.forget_recovered_null_table(key, true);
    assert!(!state.fresh_tables.contains_key(&key));
    assert_eq!(state.fresh_tables[&other].first, 12);
    // The old run remains leased; a subsequent fill takes its own run.
    assert_eq!(state.dynamic, [(0, 0, 11, 1)]);
    state.fresh_tables.insert(key, entry(13));
    assert_eq!(state.fresh_tables[&key].first, 13);
    // Synthetic owner; do not pass it to the real heap release in Drop.
    state.dynamic.clear();
}

#[cfg(test)]
#[test]
fn fresh_ring_identity_removes_only_complete_ready_table_hash() {
    let stamp = (1, 2, 3, 4);
    let reader = (7, 2, false, 11);
    let identity = FreshRingIdentity {
        list: 1, table: 4096, n: 8, host: 13, wanted: 0b101, hashed: u64::MAX,
        reader, compute: false, ring: (4096, 1024), slab: 0, lap: u32::MAX,
        frame: 15, gone: 16, textures: 17,
    };
    let key = (identity.table, identity.n, 99);
    let mut index = FreshRingKeys::default();
    index.remember(identity, key);
    assert_eq!(index.get(&identity), Some(key));
    assert_eq!(identity.hash_records(), 8);
    let mut other = identity;
    other.hashed = 0b101;
    assert_eq!(other.hash_records(), 2);
    assert_eq!(index.get(&other), None);
    for changed in [
        FreshRingIdentity { lap: 0, ..identity }, // same address after wrap
        FreshRingIdentity { host: 14, ..identity },
        FreshRingIdentity { list: 2, ..identity },
        FreshRingIdentity { n: 9, ..identity },
        FreshRingIdentity { wanted: 0b111, ..identity },
        FreshRingIdentity { reader: (7, 2, false, 12), ..identity },
        FreshRingIdentity { compute: true, ..identity },
        FreshRingIdentity { gone: 18, ..identity },
        FreshRingIdentity { textures: 18, ..identity },
        FreshRingIdentity { frame: 16, ..identity },
    ] {
        assert_eq!(index.get(&changed), None);
    }
    let mut table = FreshTable { first: 42, made: 0b001, stamp, ready: Readers::default(), written: 19 };
    assert_eq!(table.ring_ready(8, identity.wanted, stamp, reader, 19), None);
    table.remember_ready(stamp, reader, true);
    assert_eq!(table.ring_ready(8, identity.wanted, stamp, reader, 19), None, "partial fill");
    table.made |= 0b100;
    assert_eq!(table.ring_ready(8, identity.wanted, stamp, reader, 19), Some((42, true)));
    assert_eq!(table.ring_ready(8, identity.wanted, stamp, reader, 20), None, "CBV write requires ordinary path");
    assert_eq!(table.ring_ready(8, identity.wanted, (1, 3, 3, 4), reader, 19), None);
    assert_eq!(table.ring_ready(8, identity.wanted, stamp, (7, 2, true, 11), 19), None);
    assert_eq!(table.ring_ready(0, identity.wanted, stamp, reader, 19), None);
    assert_eq!(table.ring_ready(65, identity.wanted, stamp, reader, 19), None);
    // An index collision can never select another allocation.
    let collision = FreshRingIdentity { lap: 0, ..identity };
    index.remember(collision, key);
    assert_eq!(index.get(&identity), None);
    assert_eq!(index.get(&collision), Some(key));
    index.clear();
    assert_eq!(index.get(&collision), None);
    assert_eq!(index.slots.len(), FreshRingKeys::SLOTS);
}
