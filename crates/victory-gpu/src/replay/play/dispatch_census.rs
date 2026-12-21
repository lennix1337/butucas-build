//! Offline admission census; never creates a device or changes a command.
//! A matching captured binding is necessary, not sufficient, for fusion.
use super::*;

#[derive(Clone, Debug, PartialEq)]
enum Arg {
    Constants(BTreeMap<u32, u32>),
    View(u8, Va),
    Table(u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Param {
    Constants(u32),
    View(u8),
    Table,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub(super) params: Vec<Param>,
    pub(super) direct_resource: bool,
    pub(super) direct_sampler: bool,
}

pub(super) fn layout(blob: &[u8]) -> Option<Layout> {
    // SAFETY: the deserializer reads the supplied blob and owns its returned
    // description and parameter array until it is dropped. No device is made.
    unsafe {
        let mut d: Option<ID3D12VersionedRootSignatureDeserializer> = None;
        D3D12CreateVersionedRootSignatureDeserializer(
            blob.as_ptr().cast(),
            blob.len(),
            &<ID3D12VersionedRootSignatureDeserializer as Interface>::IID,
            std::ptr::from_mut(&mut d).cast(),
        )
        .ok()?;
        let d = d?;
        let desc = d
            .GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_1)
            .ok()?;
        let desc = &desc.as_ref()?.Anonymous.Desc_1_1;
        let n = desc.NumParameters as usize;
        if n > 64 || (n != 0 && desc.pParameters.is_null()) {
            return None;
        }
        let params = if n == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(desc.pParameters, n)
        };
        let params = params
            .iter()
            .map(|p| {
                Some(match p.ParameterType {
                    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                        Param::Constants(p.Anonymous.Constants.Num32BitValues)
                    }
                    D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => Param::Table,
                    D3D12_ROOT_PARAMETER_TYPE_CBV => Param::View(slot::CBV),
                    D3D12_ROOT_PARAMETER_TYPE_SRV => Param::View(slot::SRV),
                    D3D12_ROOT_PARAMETER_TYPE_UAV => Param::View(slot::UAV),
                    _ => return None,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Layout {
            params,
            direct_resource: (desc.Flags.0
                & D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED.0)
                != 0,
            direct_sampler: (desc.Flags.0
                & D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED.0)
                != 0,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Binding {
    pso: u32,
    root: u32,
    heaps: Vec<u32>,
    args: BTreeMap<u32, Arg>,
    invalid: bool,
}

impl Binding {
    // True only for calls that cannot themselves execute work or a barrier.
    // Everything else is a hard boundary. Indirect may mutate root arguments;
    // it must not leave apparently complete bindings behind.
    fn state_call(&mut self, c: &Cmd) -> bool {
        match c {
            Cmd::Pipeline { pso } => self.pso = *pso,
            Cmd::RootSignature {
                graphics: false,
                root,
            } => {
                if self.root != *root {
                    self.args.clear();
                    self.invalid = false;
                }
                self.root = *root;
            }
            Cmd::Heaps { heaps } => {
                if self.heaps != *heaps {
                    self.args.retain(|_, a| !matches!(a, Arg::Table(..)));
                }
                self.heaps.clone_from(heaps);
            }
            Cmd::RootView {
                graphics: false,
                kind,
                param,
                va,
            } => {
                self.args.insert(*param, Arg::View(*kind, va.clone()));
            }
            Cmd::Table {
                graphics: false,
                param,
                heap,
                slot,
            } => {
                self.args.insert(*param, Arg::Table(*heap, *slot));
            }
            Cmd::Constants {
                graphics: false,
                param,
                offset,
                values,
            } => {
                let entry = self
                    .args
                    .entry(*param)
                    .or_insert_with(|| Arg::Constants(BTreeMap::new()));
                if !matches!(entry, Arg::Constants(_)) {
                    *entry = Arg::Constants(BTreeMap::new());
                }
                if let Arg::Constants(words) = entry {
                    // A root signature has at most 64 dwords. Never invent
                    // zero values for unwritten offsets.
                    if values.len() > 64 || (*offset as usize).saturating_add(values.len()) > 64 {
                        self.invalid = true;
                    } else {
                        for (i, v) in values.iter().enumerate() {
                            words.insert(*offset + i as u32, *v);
                        }
                    }
                }
            }
            Cmd::Indirect { .. } => {
                self.args.clear();
                return false;
            }
            Cmd::Topology { .. }
            | Cmd::Viewports { .. }
            | Cmd::Scissors { .. }
            | Cmd::BlendFactor { .. }
            | Cmd::StencilRef { .. }
            | Cmd::DepthBounds { .. }
            | Cmd::RootSignature { graphics: true, .. }
            | Cmd::RootView { graphics: true, .. }
            | Cmd::Table { graphics: true, .. }
            | Cmd::Constants { graphics: true, .. }
            | Cmd::IndexBuffer { .. }
            | Cmd::VertexBuffers { .. }
            | Cmd::Targets { .. } => {}
            _ => return false,
        }
        true
    }

    fn complete(&self, l: &Layout, heaps: &HashMap<u32, &wire::DescriptorHeap>) -> bool {
        if self.invalid
            || self.pso == NONE
            || self.root == NONE
            || self.args.len() != l.params.len()
            || self.heaps.iter().any(|h| !heaps.contains_key(h))
        {
            return false;
        }
        let has_heap = |kind| self.heaps.iter().any(|h| heaps[h].kind == kind);
        if (l.direct_resource && !has_heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV.0))
            || (l.direct_sampler && !has_heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER.0))
        {
            return false;
        }
        l.params
            .iter()
            .enumerate()
            .all(|(i, p)| match (p, self.args.get(&(i as u32))) {
                (Param::Constants(n), Some(Arg::Constants(words))) => {
                    *n <= 64
                        && words.len() == *n as usize
                        && (0..*n).all(|w| words.contains_key(&w))
                }
                (Param::View(k), Some(Arg::View(v, Va::At { res, .. }))) => k == v && *res != NONE,
                (Param::Table, Some(Arg::Table(heap, at))) => {
                    self.heaps.contains(heap) && heaps.get(heap).is_some_and(|h| *at < h.count)
                }
                _ => false,
            })
    }
}

// The capture identifies resources, but not precise physical allocation
// footprints. All placed resources in one heap may alias. This intentionally
// overstates overlap; distinct resource IDs alone never prove independence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Alias {
    Resource(u32),
    Heap(u32),
}

#[derive(Clone, Debug, Default)]
struct Reach {
    // Counts keep a resource reachable until the last slot that names it
    // is replaced. The base runs can describe many slots at once.
    read: BTreeMap<Alias, u64>,
    write: BTreeMap<Alias, u64>,
    unknown: u64,
    broken: bool,
}

fn adjust(v: &mut u64, n: u64, remove: bool) -> bool {
    if let Some(next) = if remove {
        v.checked_sub(n)
    } else {
        v.checked_add(n)
    } {
        *v = next;
        true
    } else {
        false
    }
}

impl Reach {
    fn add(&mut self, res: u32, write: bool, aliases: &HashMap<u32, Alias>) {
        self.change(res, write, 1, false, aliases);
    }

    fn change(
        &mut self,
        res: u32,
        write: bool,
        n: u64,
        remove: bool,
        aliases: &HashMap<u32, Alias>,
    ) {
        if res == NONE {
            return;
        }
        let Some(&a) = aliases.get(&res) else {
            self.broken |= !adjust(&mut self.unknown, n, remove);
            return;
        };
        let map = if write {
            &mut self.write
        } else {
            &mut self.read
        };
        let v = map.entry(a).or_default();
        self.broken |= !adjust(v, n, remove);
        if *v == 0 {
            map.remove(&a);
        }
    }

    fn change_slot(&mut self, s: Slot, n: u64, remove: bool, aliases: &HashMap<u32, Alias>) {
        match s.kind {
            slot::UAV => {
                self.change(s.res, true, n, remove, aliases);
                self.change(s.counter, true, n, remove, aliases);
            }
            slot::SRV | slot::CBV => self.change(s.res, false, n, remove, aliases),
            slot::EMPTY | slot::SAMPLER => {}
            _ => self.broken |= !adjust(&mut self.unknown, n, remove),
        }
    }

    fn blind(&self) -> bool {
        self.broken || self.unknown != 0
    }

    fn meets(&self, other: &Self) -> bool {
        fn overlap(a: &BTreeMap<Alias, u64>, b: &BTreeMap<Alias, u64>) -> bool {
            let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
            small.keys().any(|k| large.contains_key(k))
        }
        overlap(&self.write, &other.read)
            || overlap(&self.write, &other.write)
            || overlap(&self.read, &other.write)
    }
}

// Exact current recorded descriptor-slot versions, not a union of retired
// views. The reach is still an upper bound: every slot in a bound heap is
// considered accessible, regardless of the shader's actual dynamic index.
struct RecordedHeap<'a> {
    base: &'a wire::DescriptorHeap,
    overrides: BTreeMap<u32, Slot>,
    reach: Reach,
    version: u64,
}

impl<'a> RecordedHeap<'a> {
    fn new(base: &'a wire::DescriptorHeap, aliases: &HashMap<u32, Alias>) -> Self {
        let mut reach = Reach::default();
        let mut end = 0;
        for &(first, n, s) in &base.runs {
            if n == 0 || first < end || first.checked_add(n).is_none_or(|to| to > base.count) {
                reach.broken = true;
                continue;
            }
            end = first + n;
            reach.change_slot(s, u64::from(n), false, aliases);
        }
        Self {
            base,
            overrides: BTreeMap::new(),
            reach,
            version: 0,
        }
    }

    fn replace(&mut self, at: u32, s: Slot, aliases: &HashMap<u32, Alias>) {
        if at >= self.base.count {
            self.reach.broken = true;
            return;
        }
        let old = self.overrides.insert(at, s).unwrap_or_else(|| {
            let after = self.base.runs.partition_point(|r| r.0 <= at);
            after
                .checked_sub(1)
                .and_then(|i| self.base.runs.get(i))
                .filter(|(first, n, _)| at.checked_sub(*first).is_some_and(|i| i < *n))
                .map_or(Slot::EMPTY, |(_, _, old)| *old)
        });
        self.reach.change_slot(old, 1, true, aliases);
        self.reach.change_slot(s, 1, false, aliases);
        self.version += 1;
    }
}

fn root_reach(b: &Binding, aliases: &HashMap<u32, Alias>) -> Reach {
    let mut r = Reach::default();
    for a in b.args.values() {
        match a {
            Arg::View(k, Va::At { res, .. }) => r.add(*res, *k == slot::UAV, aliases),
            Arg::View(..) => r.broken = true,
            _ => {}
        }
    }
    r
}

#[derive(Default)]
struct Between {
    barrier: bool,
    other: bool,
    state: u64,
}

#[derive(Clone)]
struct Dispatch {
    at: usize,
    groups: [u32; 3],
    binding: Binding,
    complete: bool,
}

#[derive(Default, Debug)]
struct Counts {
    dispatches: u64,
    indirect_dispatch_calls: u64,
    unknown_indirect_calls: u64,
    pairs: u64,
    barrier: u64,
    other: u64,
    pso_changed: u64,
    root_changed: u64,
    heaps_changed: u64,
    args_changed: u64,
    incomplete: u64,
    empty: u64,
    same_pso_no_work: u64,
    same_bindings_no_work: u64,
    root_overlap: u64,
    possible_heap_overlap: u64,
    unknown_reach: u64,
    no_visible_overlap: u64,
}

impl Counts {
    fn pair(&mut self, a: &Dispatch, b: &Dispatch, between: &Between) -> bool {
        self.pairs += 1;
        self.barrier += u64::from(between.barrier);
        self.other += u64::from(between.other);
        self.pso_changed += u64::from(a.binding.pso != b.binding.pso);
        self.root_changed += u64::from(a.binding.root != b.binding.root);
        self.heaps_changed += u64::from(a.binding.heaps != b.binding.heaps);
        self.args_changed += u64::from(a.binding.args != b.binding.args);
        let complete = a.complete && b.complete;
        self.incomplete += u64::from(!complete);
        let empty = a.groups.contains(&0) || b.groups.contains(&0);
        self.empty += u64::from(empty);
        if between.barrier
            || between.other
            || a.binding.pso == NONE
            || a.binding.pso != b.binding.pso
            || empty
        {
            return false;
        }
        self.same_pso_no_work += 1;
        self.same_bindings_no_work += u64::from(complete && a.binding == b.binding);
        true
    }
}

/// Count neighboring direct dispatch occurrences, including blocked pairs.
/// Same PSO/state alone never authorizes fusion: group IDs, memory scopes,
/// shader effects and dynamic descriptor reach still require a program proof.
/// No cross-list or cross-submission inference; report gaps explicitly.
pub fn run(folder: &Path, line: &mut dyn FnMut(&str)) -> Result<()> {
    let frame = Frame::read(&find(folder)?.join("frame.bin"))?;
    let heaps: HashMap<_, _> = frame.descriptor_heaps.iter().map(|h| (h.id, h)).collect();
    let aliases: HashMap<_, _> = frame
        .resources
        .iter()
        .map(|r| {
            (
                r.id,
                match &r.place {
                    Place::Placed { heap, .. } => Alias::Heap(*heap),
                    _ => Alias::Resource(r.id),
                },
            )
        })
        .collect();
    let layouts: HashMap<_, _> = frame
        .roots
        .iter()
        .filter_map(|(id, b)| layout(&b.0).map(|l| (*id, l)))
        .collect();
    let compute: HashMap<_, _> = frame.pipelines.iter().filter_map(|p| {
        p.parts.iter().any(|x| matches!(x, wire::Part::Code { kind, .. } if *kind == D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS.0))
            .then(|| p.parts.iter().find_map(|x| if let wire::Part::Root { root } = x { Some((p.id, *root)) } else { None })).flatten()
    }).collect();

    // A run-compressed initial snapshot and slot replacements at each
    // submission; no scan or clone of a million descriptors for each pair.
    let mut heap_reach: HashMap<_, _> = frame
        .descriptor_heaps
        .iter()
        .map(|h| (h.id, RecordedHeap::new(h, &aliases)))
        .collect();
    let signatures: HashMap<_, _> = frame.signatures.iter().map(|s| (s.id, s)).collect();
    let mut unknown_heap_updates = 0u64;
    let mut counts = Counts::default();
    let mut missing = 0u64;
    let mut occurrences = 0u64;
    let mut per_pso = BTreeMap::<u32, (u64, u64)>::new();
    let mut shown = 0u64;
    for (submit, s) in frame.submits.iter().enumerate() {
        for &(heap, at, slot) in &s.views {
            if let Some(h) = heap_reach.get_mut(&heap) {
                h.replace(at, slot, &aliases);
            } else {
                unknown_heap_updates += 1;
            }
        }
        for &l in &s.lists {
            occurrences += 1;
            if l == MISSING {
                missing += 1;
                continue;
            }
            let list = frame
                .lists
                .get(l as usize)
                .context("dispatch census: list id absent")?;
            let mut b = Binding::default();
            let mut previous: Option<Dispatch> = None;
            let mut between = Between::default();
            for (at, c) in Cmd::all(&list.commands.0)?.iter().enumerate() {
                if let Cmd::Dispatch { groups } = c {
                    counts.dispatches += 1;
                    let complete = compute.get(&b.pso) == Some(&b.root)
                        && layouts
                            .get(&b.root)
                            .is_some_and(|layout| b.complete(layout, &heaps));
                    let next = Dispatch {
                        at,
                        groups: *groups,
                        binding: b.clone(),
                        complete,
                    };
                    if let Some(a) = &previous
                        && counts.pair(a, &next, &between)
                    {
                        let one = root_reach(&a.binding, &aliases);
                        let two = root_reach(&next.binding, &aliases);
                        let root_overlap = one.meets(&two);
                        let mut all_one = vec![&one];
                        let mut all_two = vec![&two];
                        let mut unknown = !a.complete || !next.complete;
                        for (binding, reach) in
                            [(&a.binding, &mut all_one), (&next.binding, &mut all_two)]
                        {
                            for h in &binding.heaps {
                                if let Some(r) = heap_reach.get(h) {
                                    reach.push(&r.reach);
                                } else {
                                    unknown = true;
                                }
                            }
                        }
                        unknown |= all_one.iter().chain(&all_two).any(|r| r.blind());
                        let overlap = all_one
                            .iter()
                            .any(|r| all_two.iter().any(|other| r.meets(other)));
                        counts.root_overlap += u64::from(root_overlap);
                        counts.possible_heap_overlap += u64::from(overlap && !root_overlap);
                        counts.unknown_reach += u64::from(unknown);
                        counts.no_visible_overlap += u64::from(!overlap && !unknown);
                        let entry = per_pso.entry(b.pso).or_default();
                        entry.0 += 1;
                        entry.1 += u64::from(!overlap && !unknown);
                        if shown < 64 {
                            shown += 1;
                            let versions = |b: &Binding| {
                                b.heaps
                                    .iter()
                                    .map(|h| (*h, heap_reach.get(h).map(|r| r.version)))
                                    .collect::<Vec<_>>()
                            };
                            line(&format!(
                                "pair submit={submit} occurrence={occurrences} list={l} commands={}..{at} pso={} groups={:?}/{:?} state_calls={} roots={}/{} heap_versions={:?}/{:?} args_changed={} complete={} root_overlap={root_overlap} possible_overlap={overlap} unknown_reach={unknown} admitted=false",
                                a.at,
                                b.pso,
                                a.groups,
                                next.groups,
                                between.state,
                                a.binding.root,
                                b.root,
                                versions(&a.binding),
                                versions(&b),
                                a.binding.args != b.args,
                                a.complete && next.complete
                            ));
                        }
                    }
                    previous = Some(next);
                    between = Between::default();
                } else if b.state_call(c) {
                    between.state += 1;
                } else if c.is_barrier() {
                    between.barrier = true;
                } else {
                    between.other = true;
                    if let Cmd::Indirect { signature, .. } = c {
                        match signatures.get(signature) {
                            Some(s)
                                if s.args.iter().any(|a| {
                                    a[0] == D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32
                                }) =>
                            {
                                counts.indirect_dispatch_calls += 1;
                            }
                            None => counts.unknown_indirect_calls += 1,
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    line(&format!(
        "capture list_occurrences={occurrences} missing={missing} unknown_heap_updates={unknown_heap_updates} notes={} root_layouts={}/{} compute_psos={}",
        frame.notes.len(),
        layouts.len(),
        frame.roots.len(),
        compute.len()
    ));
    for note in &frame.notes {
        line(&format!("capture note: {note}"));
    }
    line(&format!(
        "dispatch census (nonexclusive refusal counts): {counts:?}"
    ));
    let mut top: Vec<_> = per_pso.into_iter().collect();
    top.sort_by_key(|(id, (n, _))| (std::cmp::Reverse(*n), *id));
    for (id, (n, clear)) in top.into_iter().take(20) {
        let name = frame
            .pipelines
            .iter()
            .find(|p| p.id == id)
            .map_or("", |p| p.name.as_str());
        line(&format!(
            "pso={id} name={name:?} same_pso_no_work_pairs={n} no_visible_overlap_pairs={clear}"
        ));
    }
    line(
        "admitted=0: whole-heap/alias upper bounds and captured bindings do not prove per-dispatch shader effects, group-id remapping or queue dependency completeness",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatch(b: Binding) -> Dispatch {
        Dispatch {
            at: 0,
            groups: [1, 1, 1],
            binding: b,
            complete: true,
        }
    }

    #[test]
    fn partial_constants_do_not_invent_zero_and_heap_change_invalidates_tables() {
        let mut b = Binding {
            pso: 1,
            root: 2,
            ..Default::default()
        };
        let l = Layout {
            params: vec![Param::Constants(2)],
            direct_resource: false,
            direct_sampler: false,
        };
        let heaps = HashMap::new();
        b.state_call(&Cmd::Constants {
            graphics: false,
            param: 0,
            offset: 1,
            values: vec![0],
        });
        assert!(!b.complete(&l, &heaps));
        b.state_call(&Cmd::Constants {
            graphics: false,
            param: 0,
            offset: 0,
            values: vec![7],
        });
        assert!(b.complete(&l, &heaps));
        b.state_call(&Cmd::Table {
            graphics: false,
            param: 1,
            heap: 4,
            slot: 0,
        });
        b.state_call(&Cmd::Heaps { heaps: vec![5] });
        assert!(!b.args.contains_key(&1));
        assert!(b.args.contains_key(&0));
        assert!(!b.state_call(&Cmd::Indirect {
            signature: 1,
            most: 1,
            args: 2,
            at: 0,
            count: NONE,
            count_at: 0
        }));
        assert!(b.args.is_empty());
    }

    #[test]
    fn pair_counts_barrier_and_other_work_without_admitting_them() {
        let b = Binding {
            pso: 1,
            root: 2,
            ..Default::default()
        };
        let a = dispatch(b.clone());
        let next = dispatch(b);
        let mut c = Counts::default();
        assert!(!c.pair(
            &a,
            &next,
            &Between {
                barrier: true,
                ..Default::default()
            }
        ));
        assert!(!c.pair(
            &a,
            &next,
            &Between {
                other: true,
                ..Default::default()
            }
        ));
        assert!(c.pair(&a, &next, &Between::default()));
        assert_eq!(
            (c.pairs, c.barrier, c.other, c.same_bindings_no_work),
            (3, 1, 1, 1)
        );
    }

    #[test]
    fn separate_placed_ids_and_uav_counter_can_alias() {
        let aliases = HashMap::from([
            (1, Alias::Heap(8)),
            (2, Alias::Heap(8)),
            (3, Alias::Resource(3)),
        ]);
        let mut a = Reach::default();
        let mut b = Reach::default();
        a.change_slot(
            Slot {
                kind: slot::UAV,
                res: 3,
                counter: 1,
                ..Slot::EMPTY
            },
            1,
            false,
            &aliases,
        );
        b.add(2, false, &aliases);
        assert!(a.meets(&b));
        b.add(99, false, &aliases);
        assert!(b.blind());
    }

    #[test]
    fn replacing_the_last_slot_removes_old_reach_not_before() {
        let aliases = HashMap::from([(1, Alias::Resource(1)), (2, Alias::Resource(2))]);
        let old = Slot {
            kind: slot::UAV,
            res: 1,
            ..Slot::EMPTY
        };
        let next = Slot {
            kind: slot::SRV,
            res: 2,
            ..Slot::EMPTY
        };
        let h = wire::DescriptorHeap {
            id: 3,
            kind: 0,
            count: 4,
            flags: 1,
            runs: vec![(1, 2, old)],
        };
        let mut h = RecordedHeap::new(&h, &aliases);
        h.replace(1, next, &aliases);
        assert_eq!(h.reach.write.get(&Alias::Resource(1)), Some(&1));
        h.replace(2, next, &aliases);
        assert!(h.reach.write.is_empty());
        assert_eq!(h.reach.read.get(&Alias::Resource(2)), Some(&2));
        h.replace(1, Slot::EMPTY, &aliases);
        assert_eq!(h.reach.read.get(&Alias::Resource(2)), Some(&1));
        assert!(!h.reach.blind());
        assert_eq!(h.version, 3);
    }
}
