//! The structures the heap's slots show to shaders (`Slots`, `show`, `heap_structures`) and the
//! walks that found a structure bound or unbuilt (`walks_bound`, `walks_unbuilt`).
//! Runs on the list threads (`victory-list-*`) while descriptors are mirrored.
//! Must not make a structure here: it shows what the calls in `calls.rs` made.
//! Neighbours: `structures.rs`, `counters.rs`, `crate::descriptor::host`.

use super::*;

// ---- heap slots ----
//
// Title view-heap slots that hold a structure view show, at the same host index, the host top
// level at that view's address: for programs that pick their structure from the heap by an
// index they read from memory. A top level's name is its card address and never changes, so
// a slot shows our empty top level until the first producer there has completed (once per
// top level), and that address from then on; a build afterwards is in place and changes only
// what the physical backing keeps, only after the actual producer completes. (Before the first build the address holds no
// structure D3D12 may trace; the title's window test leaves the view's address as it is.)

/// A top level, as a heap slot shows it and keeps it: its buffer, the span of its bytes in a
/// reserved block, and the bottom levels it holds.
#[derive(Clone)]
#[allow(dead_code)]
pub(super) struct Shown {
    resource: ID3D12Resource,
    gpu: u64,
    span: Option<Arc<Span>>,
    lease: Option<Arc<Lease>>,
    backing: Option<Arc<TopBacking>>,
    identity: Option<(u64, u64)>,
}

impl Shown {
    pub(super) fn from_structure(s: &Structure) -> Self {
        Self {
            resource: s.resource.clone(), gpu: s.gpu, span: s.span.clone(),
            lease: s.lease.clone(), backing: s.top_backing.clone(),
            identity: Some((s.incarnation, s.generation)),
        }
    }

    fn same_backing(&self, other: &Self) -> bool {
        self.backing.as_ref().zip(other.backing.as_ref()).is_some_and(|(a, b)| Arc::ptr_eq(a, b))
    }
}

/// The physical backing can be rewritten in place, even after a guest
/// release/reallocation at the same address. All slots and root readers of
/// that exact allocation keep its CURRENT dependencies, not only the ones
/// recorded when the reader was translated. A retained COM identity makes
/// the weak registry's key immune to resource-pointer reuse.
pub(super) struct TopBacking {
    key: (usize, u64),
    _resource: ID3D12Resource,
    state: Mutex<TopState>,
}

#[derive(Default)]
struct TopState {
    /// Last producer admitted at the actual ExecuteCommandLists call.
    /// Not proof of completion and never used to publish a descriptor.
    submitted: Option<(u64, (u64, u64))>,
    completed: Option<(u64, Arc<TopDependencies>)>,
}

#[allow(dead_code)]
struct TopDependencies {
    span: Option<Arc<Span>>,
    lease: Option<Arc<Lease>>,
    holds: Option<Arc<Holds>>,
    range: Option<Arc<Range>>,
    ranges: Option<Arc<Vec<Arc<Range>>>>,
}

// SAFETY: all retained D3D12 objects are free-threaded; mutable state is locked.
unsafe impl Send for TopBacking {}
// SAFETY: all retained D3D12 objects are free-threaded; mutable state is locked.
unsafe impl Sync for TopBacking {}

static TOP_BACKINGS: Mutex<Option<HashMap<(usize, u64), std::sync::Weak<TopBacking>>>> = Mutex::new(None);

impl TopBacking {
    pub(super) fn for_resource(resource: &ID3D12Resource, gpu: u64) -> Arc<Self> {
        let key = (resource.as_raw() as usize, gpu);
        let mut registry = TOP_BACKINGS.lock().unwrap_or_else(|e| e.into_inner());
        let registry = registry.get_or_insert_with(HashMap::new);
        if let Some(owner) = registry.get(&key).and_then(std::sync::Weak::upgrade) {
            return owner;
        }
        let owner = Arc::new(Self { key, _resource: resource.clone(), state: Mutex::default() });
        registry.insert(key, Arc::downgrade(&owner));
        owner
    }

    /// Snapshot before checking the compacted-size receipt. A repeated
    /// execution of the same recording is still a different occurrence.
    pub(super) fn copy_source(self: &Arc<Self>, identity: (u64, u64)) -> Option<TopSource> {
        let submitted = self.state.lock().unwrap_or_else(|e| e.into_inner()).submitted?;
        (submitted.1 == identity).then(|| (self.clone(), submitted))
    }
}

impl Drop for TopBacking {
    fn drop(&mut self) {
        let mut registry = TOP_BACKINGS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(registry) = registry.as_mut()
            && registry.get(&self.key).is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            registry.remove(&self.key);
        }
    }
}

/// Publication is permitted only for the still-live guest incarnation. The
/// physical dependencies themselves must advance even after guest release.
fn can_publish(completed: (u64, u64), current: Option<(u64, u64)>) -> bool {
    current.is_some_and(|c| c.0 == completed.0 && c.1 >= completed.1)
}

/// Only the actual execution serial orders physical writes. The returned
/// old owner is transferred to retirement, never released by the swap.
fn promote<T>(current: &mut Option<(u64, T)>, execution: u64, owner: T) -> Option<Option<(u64, T)>> {
    if current.as_ref().is_some_and(|(at, _)| *at >= execution) { return None; }
    Some(current.replace((execution, owner)))
}

fn source_matches(actual: Option<(u64, (u64, u64))>, expected: (u64, (u64, u64))) -> bool {
    actual == Some(expected)
}

#[cfg(test)]
#[test]
fn completed_top_publication_never_resurrects_released_guest_incarnation() {
    assert!(can_publish((10, 10), Some((10, 12))));
    assert!(can_publish((10, 12), Some((10, 12))));
    assert!(!can_publish((10, 10), None));
    assert!(!can_publish((10, 10), Some((20, 20))));
    assert!(!can_publish((10, 13), Some((10, 12))));
}

#[cfg(test)]
#[test]
fn physical_dependency_promotion_orders_execution_not_recording_and_keeps_old_owner() {
    let a = Arc::new(10u64);
    let b = Arc::new(20u64);
    let old = Arc::downgrade(&a);
    let newer = Arc::downgrade(&b);
    let mut current = Some((1, a));
    // Recording another producer is not a promotion.
    assert!(old.upgrade().is_some());
    let retired = promote(&mut current, 3, b).unwrap();
    assert!(old.upgrade().is_some());
    assert!(promote(&mut current, 2, Arc::new(30)).is_none());
    assert!(promote(&mut current, 3, Arc::new(40)).is_none());
    drop(retired);
    assert!(old.upgrade().is_none());
    assert!(newer.upgrade().is_some());
    // A replay of an older logical recording can be the latest physical write.
    assert!(promote(&mut current, 4, Arc::new(10)).is_some());
    assert_eq!(current.as_ref().map(|(seq, data)| (*seq, **data)), Some((4, 10)));
}

#[cfg(test)]
#[test]
fn compact_source_requires_exact_execution_even_when_generation_is_replayed() {
    let source = (7, (3, 9));
    assert!(source_matches(Some(source), source));
    assert!(!source_matches(Some((8, (3, 9))), source));
    assert!(!source_matches(Some((7, (4, 9))), source));
    assert!(!source_matches(None, source));
}

/// A physical slot, not a reusable address in title memory. A slot's owner
/// is changed only by the host writer of that exact heap instance and index.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct SlotKey { heap: u64, index: u32 }

struct SlotEntry<T> {
    handle: u64,
    title: u64,
    publication: u64,
    shown: Option<T>,
}

/// Exact publication identity: the same guest handle and structure address
/// can be reused, even on the same physical heap slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotPublication {
    pub(crate) heap: u64,
    pub(crate) index: u32,
    pub(crate) handle: u64,
    pub(crate) title: u64,
    publication: u64,
}

impl<T> SlotEntry<T> {
    fn publication(&self, key: SlotKey) -> SlotPublication {
        SlotPublication { heap: key.heap, index: key.index, handle: self.handle, title: self.title, publication: self.publication }
    }
}

fn publication_matches<T>(slots: &HashMap<SlotKey, SlotEntry<T>>, expected: SlotPublication) -> bool {
    let key = SlotKey { heap: expected.heap, index: expected.index };
    slots.get(&key).is_some_and(|entry| entry.publication(key) == expected)
}

/// The writer owns both the previous and prospective backing throughout the
/// physical descriptor write, then transfers the former to retirement.
/// Called under HEAP_SLOTS as well as the writer's MADE lock.
fn publish_physical<T>(slots: &mut HashMap<SlotKey, SlotEntry<T>>, key: SlotKey, entry: SlotEntry<T>,
                       write: impl FnOnce(bool)) -> Option<SlotEntry<T>> {
    write(entry.shown.is_some());
    slots.insert(key, entry)
}

/// Called under the physical slot's MADE lock before a delayed remake.
pub(crate) fn slot_publication_matches(expected: SlotPublication) -> bool {
    heap_slots().as_ref().is_some_and(|s| publication_matches(&s.by_slot, expected))
}

static NEXT_SLOT_PUBLICATION: AtomicU64 = AtomicU64::new(1);

/// An unready slot owns no structure yet, but still needs remaking when
/// Ready exists. Never erase entries by observing the guest's current words:
/// they may precede an actual host write or belong to a newer heap/record.
fn take_heap<T>(slots: &mut HashMap<SlotKey, SlotEntry<T>>, heap: u64) -> Vec<SlotEntry<T>> {
    let keys: Vec<_> = slots.keys().filter(|k| k.heap == heap).copied().collect();
    keys.into_iter().filter_map(|k| slots.remove(&k)).collect()
}

#[cfg(test)]
mod physical_slot_tests {
    use super::*;

    fn entry<T>(publication: u64, shown: Option<T>) -> SlotEntry<T> {
        SlotEntry { handle: 0x1234, title: 0x5678, publication, shown }
    }

    #[test]
    fn staged_publication_keeps_both_owners_until_actual_write_and_retirement() {
        let key = SlotKey { heap: 7, index: 3 };
        let mut slots = HashMap::new();
        let a = Arc::new(1u64);
        let b = Arc::new(2u64);
        let old = Arc::downgrade(&a);
        let next = Arc::downgrade(&b);
        assert!(publish_physical(&mut slots, key, entry(1, Some(a)), |_| {}).is_none());
        let retired = publish_physical(&mut slots, key, entry(2, Some(b)), |ready| {
            assert!(ready);
            assert!(old.upgrade().is_some());
            assert!(next.upgrade().is_some());
        });
        assert!(old.upgrade().is_some(), "owner passes to retirement, not dropped on publication");
        drop(retired);
        assert!(old.upgrade().is_none());
        assert!(next.upgrade().is_some());
        let retired = publish_physical(&mut slots, key, entry(3, None), |ready| {
            assert!(!ready);
            assert!(next.upgrade().is_some());
        });
        assert!(next.upgrade().is_some());
        drop(retired);
        assert!(next.upgrade().is_none());
        assert!(slots[&key].shown.is_none());
    }

    #[test]
    fn delayed_remake_rejects_slot_aba_and_reused_guest_heap_address() {
        let old_heap = SlotKey { heap: 7, index: 3 };
        let new_heap = SlotKey { heap: 8, index: 3 };
        let mut slots = HashMap::new();
        slots.insert(old_heap, entry(1, Some(11)));
        let old_publication = slots[&old_heap].publication(old_heap);
        assert!(publication_matches(&slots, old_publication));
        slots.insert(old_heap, entry(2, Some(22)));
        assert!(!publication_matches(&slots, old_publication));
        let current = slots[&old_heap].publication(old_heap);
        slots.insert(new_heap, entry(3, Some(33)));
        assert!(publication_matches(&slots, current));
        let retired = take_heap(&mut slots, old_heap.heap);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].shown, Some(22));
        assert_eq!(slots[&new_heap].shown, Some(33));
        assert!(!publication_matches(&slots, current));
    }

    #[test]
    fn stale_guest_observation_is_not_an_overwrite_and_null_has_identity() {
        let key = SlotKey { heap: 7, index: 3 };
        let mut slots = HashMap::new();
        let backing = Arc::new(12u64);
        let weak = Arc::downgrade(&backing);
        slots.insert(key, entry(1, Some(backing)));
        let current = slots[&key].publication(key);
        let guest_changed = SlotPublication { title: 0x9999, ..current };
        assert!(!publication_matches(&slots, guest_changed));
        assert!(weak.upgrade().is_some());
        let old = publish_physical(&mut slots, key, entry(2, None), |_| {});
        assert!(weak.upgrade().is_some());
        drop(old);
        assert!(weak.upgrade().is_none());
        assert!(!publication_matches(&slots, current));
        assert!(publication_matches(&slots, slots[&key].publication(key)));
    }
}

/// Shared by the physical heap wrapper and every RT-heap-reading list that
/// binds it. A list retains the COM heap separately. No guest heap/address
/// is kept alive by this token and no obsolete wrapper is dereferenced.
pub(crate) struct HeapLifetime { heap: u64 }

impl HeapLifetime {
    pub(crate) fn new(heap: u64) -> Self { Self { heap } }
}

impl Drop for HeapLifetime {
    fn drop(&mut self) {
        let old = {
            let mut slots = heap_slots();
            let Some(s) = slots.as_mut() else { return };
            let old = take_heap(&mut s.by_slot, self.heap);
            if !old.is_empty() { bump_heap_structures_gen(); }
            old
        };
        if !old.is_empty() { crate::host::retire(old); }
    }
}

/// Non-RT host publication has actually overwritten this physical slot.
/// Caller holds its MADE shard lock, so an intervening RT publication cannot
/// be mistaken for the overwritten owner. No guest lookup is involved.
pub(crate) fn slot_overwritten(heap: u64, index: u32) {
    let old = {
        let mut slots = heap_slots();
        let old = slots.as_mut().and_then(|s| s.by_slot.remove(&SlotKey { heap, index }));
        if old.is_some() { bump_heap_structures_gen(); }
        old
    };
    if let Some(old) = old { crate::host::retire(old); }
}

/// Called after STARTED is incremented, before submitting RT-reading lists.
/// A slot owner removed before this acquisition was already physically
/// overwritten. A later removal is ordered after the admission number and
/// retires against it. List-held heap lifetime tokens also prevent dropping
/// the owners of a heap that is no longer registered in guest memory.
pub(crate) fn heap_submission_boundary() { drop(heap_slots()); }

/// Slots of exact host heap instances; `None` means an unready null view.
#[derive(Default)]
pub(super) struct Slots {
    by_slot: HashMap<SlotKey, SlotEntry<Shown>>,
    /// By title address, the newest top level whose build has finished: what a slot shows.
    pub(super) built: HashMap<u64, Shown>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Slots {}

static HEAP_SLOTS: Mutex<Option<Slots>> = Mutex::new(None);

pub(super) fn heap_slots() -> std::sync::MutexGuard<'static, Option<Slots>> {
    HEAP_SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Called under MAP. Existing descriptor slots keep their own backing.
pub(super) fn forget_shown(dest: u64, incarnation: u64) {
    let old = {
        let mut slots = heap_slots();
        slots.as_mut().and_then(|s| {
            if s.built.get(&dest).and_then(|b| b.identity).is_some_and(|id| id.0 == incarnation) {
                s.built.remove(&dest)
            } else {
                None
            }
        })
    };
    if let Some(old) = old {
        bump_heap_structures_gen();
        crate::host::retire(old);
    }
}

/// Counts: remakes retired (at a build's submission), remakes run (when it finished), slots made
/// while the host side was not ready, dispatches of programs that read heap structures, those
/// dispatched while no slot showed a structure.
const H_RETIRED: usize = 0;
const H_RUN: usize = 1;
#[allow(dead_code)]
const H_UNREADY: usize = 2;
#[allow(dead_code)]
const H_DISPATCHES: usize = 3;
#[allow(dead_code)]
const H_NONE_SHOWN: usize = 4;
static H: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Monotonic generation bumped whenever `HEAP_SLOTS` or `MAP` changes, so
/// [`heap_structures_cached`] skips repeat `Vec` allocations and lock churn
/// within the same command list (ported from larpcity/larp#4230).
static HEAP_STRUCTURES_GEN: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(super) fn bump_heap_structures_gen() {
    HEAP_STRUCTURES_GEN.fetch_add(1, Ordering::Release);
}

/// Makes the host slot at `at` for the title slot `handle`, which holds a structure view of the
/// top level at `title`: a structure view of the newest top level built there, else of our empty
/// one. What the slot keeps; `None` before [`Ready`] is made (the slot is made null, and made
/// again at the first bind of a program that reads it).
pub(crate) fn show(heap: u64, index: u32, handle: u64, title: u64, at: D3D12_CPU_DESCRIPTOR_HANDLE,
                   put: impl FnOnce(bool)) -> Option<ID3D12Resource> {
    let host = host()?;
    let mut slots = heap_slots();
    let s = slots.get_or_insert_with(Slots::default);
    let shown = s.built.get(&title).cloned().or_else(|| {
        made().map(|r| Shown {
            resource: r.empty.clone(),
            // SAFETY: a live buffer.
            gpu: unsafe { r.empty.GetGPUVirtualAddress() },
            span: None,
            lease: None,
            backing: None,
            identity: None,
        })
    });
    if let Some(shown) = &shown {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV { Location: shown.gpu },
            },
        };
        // SAFETY: a slot of our heap; a structure view names no resource.
        unsafe { host.device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
    } else {
        H[H_UNREADY].fetch_add(1, Ordering::Relaxed);
    }
    // `at` may be CPU staging. The caller's actual physical copy (or the
    // null write) must finish while both the old and new owners are alive,
    // and before the slot can be observed as showing the new owner.
    let resource = shown.as_ref().map(|shown| shown.resource.clone());
    let publication = NEXT_SLOT_PUBLICATION.fetch_add(1, Ordering::Relaxed);
    let old = publish_physical(&mut s.by_slot, SlotKey { heap, index }, SlotEntry { handle, title, publication, shown }, put);
    bump_heap_structures_gen();
    // `retire` never runs while the slot map's lock is held.
    drop(slots);
    if let Some(old) = old { crate::host::retire(old); }
    resource
}

/// Immutable producer attached to one native list recording, in command
/// order. Merely recording (or abandoning) it cannot change physical state.
pub(crate) struct TopBuild {
    dest: u64,
    shown: Shown,
    deps: Arc<TopDependencies>,
    /// Compaction is valid only for the exact source generation for which
    /// the destination's compacted extent was certified.
    source: Option<TopSource>,
}

pub(super) type TopSource = (Arc<TopBacking>, (u64, (u64, u64)));

// SAFETY: immutable D3D12 objects and shared locked backing state.
unsafe impl Send for TopBuild {}
// SAFETY: immutable D3D12 objects and shared locked backing state.
unsafe impl Sync for TopBuild {}

impl TopBuild {
    pub(super) fn new(dest: u64, s: &Structure, source: Option<TopSource>) -> Arc<Self> {
        Arc::new(Self { dest, shown: Shown::from_structure(s), source,
            deps: Arc::new(TopDependencies { span: s.span.clone(), lease: s.lease.clone(),
                holds: s.holds.clone(), range: s.range.clone(), ranges: s.ranges.clone() }) })
    }

    /// Actual send order, not recording-generation order. A replay can
    /// physically write older data into the same address again.
    fn prepare(&self) -> u64 {
        if let Some((source, expected)) = &self.source {
            let actual = source.state.lock().unwrap_or_else(|e| e.into_inner()).submitted;
            if !source_matches(actual, *expected) {
                crate::host::fail(format_args!("RT compact copy source was superseded before execution (expected {expected:?}, submitted {actual:?})"));
            }
        }
        let backing = self.shown.backing.as_ref().expect("top producer has backing");
        static NEXT_EXECUTION: AtomicU64 = AtomicU64::new(1);
        let execution = NEXT_EXECUTION.fetch_add(1, Ordering::Relaxed);
        backing.state.lock().unwrap_or_else(|e| e.into_inner()).submitted = self.shown.identity.map(|id| (execution, id));
        execution
    }

    fn completed(&self, execution: u64) {
        let shown = &self.shown;
        let backing = shown.backing.as_ref().expect("top producer has backing");
        let (old_deps, old_shown, handles) = {
            let m = map();
            let current = m.as_ref().and_then(|m| m.get(&self.dest))
                .filter(|s| s.top).map(|s| (s.incarnation, s.generation));
            let mut slots = heap_slots();
            let s = slots.get_or_insert_with(Slots::default);
            let mut state = backing.state.lock().unwrap_or_else(|e| e.into_inner());
            // Completion callbacks can arrive late. Only the later actual
            // physical execution may supersede the currently owned bytes.
            let Some(old_deps) = promote(&mut state.completed, execution, self.deps.clone()) else { return; };
            drop(state);
            H[H_RUN].fetch_add(1, Ordering::Relaxed);
            // A descriptor that still names this physical address shares
            // `backing`, including old guest incarnations and root readers.
            // Do not resurrect a released guest mapping in the built table.
            let live = shown.identity.is_some_and(|id| can_publish(id, current));
            let old_shown = live.then(|| s.built.insert(self.dest, shown.clone())).flatten();
            let mut handles = Vec::new();
            if live {
                for (&key, entry) in &s.by_slot {
                    if entry.title == self.dest && !entry.shown.as_ref().is_some_and(|n| n.same_backing(shown)) {
                        handles.push(entry.publication(key));
                    }
                }
            }
            bump_heap_structures_gen();
            (old_deps, old_shown, handles)
        };
        // Do not run arbitrary destructors under MAP, HEAP_SLOTS or the
        // backing lock. Later readers still use the normal retirement gate.
        if let Some(old) = old_deps { crate::host::retire(old); }
        if let Some(old) = old_shown { crate::host::retire(old); }
        for publication in handles {
            crate::descriptor::remake_structure(publication);
        }
    }
}

/// Exact native-list occurrences of a submission, including repeated
/// recordings. Matching by native command-list identity prevents an omitted
/// or reordered producer from being certified by unrelated queue work.
pub(crate) struct TopExecution {
    number: u64,
    expected: Vec<(usize, Vec<Arc<TopBuild>>)>,
    next: usize,
    executed: Vec<(u64, Arc<TopBuild>)>,
}

impl TopExecution {
    pub(crate) fn new(number: u64, expected: Vec<(usize, Vec<Arc<TopBuild>>)>) -> Option<Self> {
        (!expected.is_empty()).then(|| Self { number, expected, next: 0, executed: Vec::new() })
    }

    /// Immediately before the corresponding real ExecuteCommandLists call.
    /// The send path is serialized; a panic/failed send terminates the run.
    pub(crate) fn prepare(&mut self, lists: &[Option<ID3D12CommandList>]) {
        for list in lists.iter().flatten() {
            let key = list.as_raw() as usize;
            if !self.expected.iter().any(|(native, _)| *native == key) { continue; }
            let Some((native, events)) = self.expected.get(self.next) else {
                crate::host::fail(format_args!("unexpected repeated RT native-list occurrence"));
            };
            if *native != key { crate::host::fail(format_args!("RT native-list occurrences reached queue out of order")); }
            for event in events { self.executed.push((event.prepare(), event.clone())); }
            self.next += 1;
        }
    }

    fn receipt(&mut self, proof: Option<(ID3D12Fence, u64)>) {
        if self.next != self.expected.len() || self.executed.is_empty() {
            crate::host::fail(format_args!("RT producer submission omitted a native-list occurrence"));
        }
        H[H_RETIRED].fetch_add(self.executed.len() as u64, Ordering::Relaxed);
        crate::host::retire_completed(self.number, TopCompletion {
            number: self.number, proof, events: std::mem::take(&mut self.executed),
        });
    }

    /// After all real ExecuteCommandLists calls, on the direct queue or on
    /// the existing retire queue behind its successful direct/compute joins.
    /// An independent, persistent fence cannot be advanced by a host rescue.
    pub(crate) fn issue(&mut self, device: &ID3D12Device, queue: &ID3D12CommandQueue) {
        self.receipt(Some(top_fence(device, queue)));
    }

    /// The synchronous route already waited for every exact group and
    /// checked device health. It needs no additional GPU signal.
    pub(crate) fn waited(&mut self) { self.receipt(None); }
}

struct FenceDomain { _queue: ID3D12CommandQueue, fence: ID3D12Fence, next: u64 }
// SAFETY: immutable free-threaded D3D12 interfaces, serialized signals.
unsafe impl Send for FenceDomain {}
static TOP_FENCES: Mutex<Option<HashMap<usize, FenceDomain>>> = Mutex::new(None);

fn top_fence(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> (ID3D12Fence, u64) {
    let mut domains = TOP_FENCES.lock().unwrap_or_else(|e| e.into_inner());
    let domains = domains.get_or_insert_with(HashMap::new);
    let domain = domains.entry(queue.as_raw() as usize).or_insert_with(|| {
        // SAFETY: live device; private fence never signalled by the CPU.
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .unwrap_or_else(|e| crate::host::fail(format_args!("RT producer fence creation failed: {e}")));
        FenceDomain { _queue: queue.clone(), fence, next: 0 }
    });
    domain.next = domain.next.checked_add(1).expect("RT fence counter exhausted");
    // SAFETY: exact queue, retained fence, strictly increasing values.
    if let Err(e) = unsafe { queue.Signal(&domain.fence, domain.next) } {
        crate::host::fail(format_args!("RT producer fence signal failed: {e}"));
    }
    (domain.fence.clone(), domain.next)
}

struct TopCompletion {
    number: u64,
    proof: Option<(ID3D12Fence, u64)>,
    events: Vec<(u64, Arc<TopBuild>)>,
}

impl Drop for TopCompletion {
    fn drop(&mut self) {
        if let Some((fence, target)) = &self.proof {
            // SAFETY: the private fence is retained by the receipt.
            let value = unsafe { fence.GetCompletedValue() };
            if value == u64::MAX { crate::host::fail(format_args!("RT producer fence reports device loss")); }
            if value < *target {
                // Even a later unrelated host fence cannot retire the
                // dependencies. Keep the entire receipt until real proof.
                crate::host::retire_completed(self.number, Self {
                    number: self.number, proof: self.proof.take(), events: std::mem::take(&mut self.events),
                });
                return;
            }
        }
        for (execution, event) in std::mem::take(&mut self.events) { event.completed(execution); }
    }
}

/// At a bind of a program that picks structures from the view heap (`pipeline::replace`, a
/// `.views` file's `heap` line) on `list`: the slots made before the host side was ready are
/// made, and the list keeps what every slot shows and the structure at its title address now
/// (an in-place rebuild changes what a top level holds). False before [`Ready`] is made: the
/// dispatch is dropped (counted for `hash`).
pub(crate) fn heap_structures(list: &HostList, heap: u64, hash: &str) -> bool {
    if made().is_none() {
        count(hash, P_DROPPED);
        return false;
    }
    list.note_rt_read();
    H[H_DISPATCHES].fetch_add(1, Ordering::Relaxed);
    // Only actual host publication removes an owner. Guest writes alone
    // cannot prove a descriptor stopped referring to its old backing.
    let unmade: Vec<SlotPublication> = heap_slots().as_ref().map(|s| {
        s.by_slot.iter().filter(|(key, entry)| key.heap == heap && entry.shown.is_none()).map(|(&key, entry)| entry.publication(key)).collect()
    }).unwrap_or_default();
    for publication in unmade {
        crate::descriptor::remake_structure(publication);
    }
    let mut titles: Vec<u64> = Vec::new();
    let mut shown = 0usize;
    // Snapshot owners under the slot lock, then let it go before taking the
    // list's Deferred lock (list reset can drop a HeapLifetime token).
    let entries: Vec<_> = heap_slots().as_ref().map(|s| {
        s.by_slot.iter().filter(|(key, _)| key.heap == heap).map(|(_, entry)| (entry.title, entry.shown.clone())).collect()
    }).unwrap_or_default();
    for (title, now) in entries {
        if let Some(now) = now {
            shown += 1;
            list.keep(&now.resource);
            keep_span(list, &now.span);
            keep_lease(list, &now.lease);
            if let Some(backing) = &now.backing { list.hold_arc_once(backing); }
        }
        if !titles.contains(&title) {
            titles.push(title);
        }
    }
    if let Some(m) = map().as_ref() {
        for title in &titles {
            if let Some(s) = m.get(title).filter(|s| s.top) {
                list.keep(&s.resource);
                keep_span(list, &s.span);
                keep_lease(list, &s.lease);
                if let Some(holds) = &s.holds {
                    keep_holds(list, holds);
                }
                if let Some(backing) = &s.top_backing { list.hold_arc_once(backing); }
            }
        }
    }
    if shown == 0 {
        H[H_NONE_SHOWN].fetch_add(1, Ordering::Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                hash,
                "host ray tracing: a program that picks structures from the view heap is dispatched while no heap slot \
                 shows a structure: a slot its records name holds no structure view of the layer's"
            );
        });
    }
    true
}

/// Cached per-list wrapper around [`heap_structures`] (larpcity/larp#4230).
pub(crate) fn heap_structures_cached(list: &HostList, heap: u64, hash: &str, cache: &mut (usize, u64, u64)) -> bool {
    let list_key = list as *const HostList as usize;
    let epoch = HEAP_STRUCTURES_GEN.load(Ordering::Acquire);
    if *cache == (list_key, heap, epoch) {
        H[H_DISPATCHES].fetch_add(1, Ordering::Relaxed);
        return true;
    }
    let ok = heap_structures(list, heap, hash);
    if ok {
        let after = HEAP_STRUCTURES_GEN.load(Ordering::Acquire);
        if after == epoch {
            *cache = (list_key, heap, epoch);
        }
    }
    ok
}

/// The slots showing a host top level and the empty one, and the [`H`] counts.
#[cfg(feature = "diagnostics")]
pub(super) fn heap_counts() -> [u64; 7] {
    let (mut host, mut empty) = (0u64, 0u64);
    let empty_gpu = made().map(|r| {
        // SAFETY: a live buffer.
        unsafe { r.empty.GetGPUVirtualAddress() }
    });
    if let Some(s) = heap_slots().as_ref() {
        for entry in s.by_slot.values() {
            match &entry.shown {
                Some(n) if Some(n.gpu) == empty_gpu => empty += 1,
                Some(_) => host += 1,
                None => {}
            }
        }
    }
    let h = |i: usize| H[i].load(Ordering::Relaxed);
    [host, empty, h(H_RETIRED), h(H_RUN), h(H_UNREADY), h(H_DISPATCHES), h(H_NONE_SHOWN)]
}

/// The pool's address ([`SLOT_POOL`]); `None` before [`Ready`] is made.
pub(crate) fn pool() -> Option<u64> {
    Some(made()?.copies.gpu)
}

/// The host address of the sites' counters (`victory_shader::emit::sites::SLOT_RT_COUNTS`).
pub(crate) fn counters() -> Option<u64> {
    // SAFETY: a live buffer.
    made().map(|r| unsafe { r.counts.GetGPUVirtualAddress() })
}

/// A listed program bound with its walks (its translation without queries).
pub(crate) fn walks_bound(hash: &str) {
    count(hash, P_WALKS_BOUND);
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|h| h == hash) {
        said.push(hash.to_owned());
        tracing::warn!(hash, "host ray tracing: a program with query sites runs with its walks (its translation says why)");
    }
}

/// A program that reads title memory by address and traces no host structure is bound for a
/// dispatch: one of the title's programs with a node test that is neither in the site table
/// nor replaced, whose walks read title memory where nothing
/// builds a structure. The first of each program is said once; diagnostics builds count the
/// dispatches by program for the report.
pub(crate) fn walks_unbuilt(hash: &str) {
    {
        static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.iter().any(|h| h == hash) {
            said.push(hash.to_owned());
            tracing::warn!(
                hash,
                "host ray tracing: a program runs with its walks of the console's structures, which nothing builds"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let mut u = UNBUILT.lock().unwrap_or_else(|e| e.into_inner());
        match u.iter_mut().find(|e| e.0 == hash) {
            Some(e) => e.1 += 1,
            None => u.push((hash.to_owned(), 1)),
        }
    }
}

/// [`walks_unbuilt`]'s dispatches since the last report: program, count.
#[cfg(feature = "diagnostics")]
pub(super) static UNBUILT: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
