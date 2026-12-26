//! Binding a draw or dispatch: `State::prepare`/`bind` build the host root arguments from the title's
//! root state (root words, samplers, root views, SRV tables) once the pipeline is known.
//! Runs on the list threads (`victory-list-*`).
//! Must not create pipelines here: a missing host pipeline drops the draw (see `dispatch.rs`).
//! Neighbours: `tables.rs`, `marks.rs`, `heap_textures.rs`, `crate::pipeline::host`.

use super::*;

/// Only data derived from State's exact root arguments or the *current*
/// completed table offsets may reuse a payload. Never memoize host words
/// derived from resources, marks, memory directories, views or bias.
#[derive(Clone, Copy)]
pub(super) struct RootWordsPlan {
    dependencies: [u64; 4],
    tables: [u64; 4],
    visits: u64,
}

fn root_word_bit(mask: &mut [u64; 4], slot: u8) {
    mask[usize::from(slot / 64)] |= 1u64 << (slot % 64);
}

impl RootWordsPlan {
    fn from_words(words: &[victory_shader::emit::UserData]) -> Option<Self> {
        use victory_shader::emit::{USER_DISPATCH_THREADS_X, USER_ROOT_ADDRESS, USER_ZERO};
        let mut plan = Self { dependencies: [0; 4], tables: [0; 4], visits: words.len() as u64 };
        for word in words {
            match word.root {
                RootType::Constants => root_word_bit(&mut plan.dependencies, word.slot),
                RootType::Table => {
                    root_word_bit(&mut plan.dependencies, word.slot);
                    root_word_bit(&mut plan.tables, word.slot);
                }
                RootType::Other(kind) if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 =>
                    root_word_bit(&mut plan.dependencies, word.slot),
                RootType::Other(kind) if kind == USER_ZERO || kind == USER_DISPATCH_THREADS_X => {}
                _ => return None,
            }
        }
        (plan.visits != 0).then_some(plan)
    }

    /// Any table offset not returned by this draw's actual table translation
    /// would go through user_value's heap lookup instead. Do not cache it.
    fn table_words<'a>(&self, made: &'a [(u8, u32)]) -> Option<&'a [(u8, u32)]> {
        if self.tables == [0; 4] {
            return Some(&[]);
        }
        if made.len() > 16 {
            return None;
        }
        let mut found = [0; 4];
        for &(slot, _) in made {
            root_word_bit(&mut found, slot);
        }
        self.tables.iter().zip(found).all(|(&wanted, seen)| wanted & !seen == 0).then_some(made)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RootWordsKey {
    list: usize,
    plan: u64,
    param: u32,
    dwords: u32,
}

#[derive(Clone, Copy)]
struct RootWordsPayload {
    key: RootWordsKey,
    dependencies: [u64; 4],
    table_len: u8,
    tables: [(u8, u32); 16],
    values: [u32; 64],
}

const ROOT_WORD_RECEIPTS: usize = 4;

/// Fixed-size, recording-local index, allocated only after an admitted
/// payload. Invalidation by exact mutated root slot is O(1); unrelated
/// slots and the other graphics/compute side need not evict a payload.
/// There is no cache of resource readiness or physical host root state.
pub(super) struct RootWordsMemo {
    entries: [[Option<RootWordsPayload>; ROOT_WORD_RECEIPTS]; 2],
    invalidators: [[u8; 256]; 2],
    valid: [u8; 2],
}

impl Default for RootWordsMemo {
    fn default() -> Self {
        Self { entries: [[None; ROOT_WORD_RECEIPTS]; 2], invalidators: [[0; 256]; 2], valid: [0; 2] }
    }
}

impl RootWordsMemo {
    fn index(key: RootWordsKey) -> usize { key.param as usize % ROOT_WORD_RECEIPTS }

    pub(super) fn invalidate(&mut self, compute: bool, slot: u32) {
        let side = usize::from(compute);
        if let Some(&mask) = self.invalidators[side].get(slot as usize) {
            self.valid[side] &= !mask;
        }
    }

    fn lookup(&self, compute: bool, key: RootWordsKey, tables: &[(u8, u32)], out: &mut [u32]) -> bool {
        let side = usize::from(compute);
        let index = Self::index(key);
        if self.valid[side] & (1 << index) == 0 {
            return false;
        }
        let Some(entry) = &self.entries[side][index] else { return false };
        if entry.key != key || usize::from(entry.table_len) != tables.len()
            || entry.tables[..tables.len()] != *tables || out.len() != key.dwords as usize
        {
            return false;
        }
        out.copy_from_slice(&entry.values[..out.len()]);
        true
    }

    fn set_invalidators(&mut self, side: usize, index: usize, dependencies: [u64; 4], set: bool) {
        let bit = 1u8 << index;
        for (word, mut mask) in dependencies.into_iter().enumerate() {
            while mask != 0 {
                let slot = word * 64 + mask.trailing_zeros() as usize;
                mask &= mask - 1;
                if set {
                    self.invalidators[side][slot] |= bit;
                } else {
                    self.invalidators[side][slot] &= !bit;
                }
            }
        }
    }

    fn remember(&mut self, compute: bool, key: RootWordsKey, plan: RootWordsPlan, tables: &[(u8, u32)], values: &[u32]) {
        let side = usize::from(compute);
        let index = Self::index(key);
        if tables.len() > 16 || values.len() > 64 || values.len() != key.dwords as usize {
            return;
        }
        if let Some(old) = self.entries[side][index] {
            self.set_invalidators(side, index, old.dependencies, false);
        }
        let mut entry = RootWordsPayload { key, dependencies: plan.dependencies, table_len: tables.len() as u8, tables: [(0, 0); 16], values: [0; 64] };
        entry.tables[..tables.len()].copy_from_slice(tables);
        entry.values[..values.len()].copy_from_slice(values);
        self.set_invalidators(side, index, plan.dependencies, true);
        self.entries[side][index] = Some(entry);
        self.valid[side] |= 1 << index;
    }
}

#[cfg(test)]
#[test]
fn root_word_receipt_uses_exact_mutations_and_current_table_offsets() {
    use victory_shader::emit::{UserData, USER_VIEW_ADDRESS, USER_ZERO};
    let word = |index, slot, root| UserData { index, slot, root, dword: 0 };
    let plan = RootWordsPlan::from_words(&[
        word(0, 9, RootType::Constants),
        word(1, 200, RootType::Table),
        word(2, 0, RootType::Other(USER_ZERO)),
    ]).unwrap();
    assert!(RootWordsPlan::from_words(&[word(0, 9, RootType::Other(USER_VIEW_ADDRESS))]).is_none());
    assert!(plan.table_words(&[(1, 32)]).is_none());
    let tables = [(200, 4096), (1, 32)];
    assert_eq!(plan.table_words(&tables), Some(tables.as_slice()));
    let key = RootWordsKey { list: 1, plan: 2, param: 3, dwords: 4 };
    let values = [7, 4096, 0, 0];
    let mut memo = RootWordsMemo::default();
    let mut out = [0; 4];
    memo.remember(false, key, plan, &tables, &values);
    assert!(memo.lookup(false, key, &tables, &mut out));
    assert_eq!(out, values);
    assert!(!memo.lookup(true, key, &tables, &mut out));
    assert!(!memo.lookup(false, RootWordsKey { list: 4, ..key }, &tables, &mut out));
    assert!(!memo.lookup(false, RootWordsKey { plan: 4, ..key }, &tables, &mut out));
    assert!(!memo.lookup(false, RootWordsKey { dwords: 3, ..key }, &tables, &mut out));
    assert!(!memo.lookup(false, key, &[(200, 4097), (1, 32)], &mut out));
    assert!(!memo.lookup(false, key, &[(1, 32), (200, 4096)], &mut out));
    memo.invalidate(true, 9);
    memo.invalidate(false, 8);
    assert!(memo.lookup(false, key, &tables, &mut out));
    memo.invalidate(false, 9);
    assert!(!memo.lookup(false, key, &tables, &mut out));
    memo.remember(false, key, plan, &tables, &values);
    memo.invalidate(false, 200);
    assert!(!memo.lookup(false, key, &tables, &mut out));
    // Replacement in the same bounded slot must remove old invalidators.
    let next_plan = RootWordsPlan::from_words(&[word(0, 4, RootType::Constants)]).unwrap();
    let next_key = RootWordsKey { param: 7, ..key };
    memo.remember(false, next_key, next_plan, &[], &[19, 0, 0, 0]);
    memo.invalidate(false, 9);
    assert!(memo.lookup(false, next_key, &[], &mut out));
    assert_eq!(out, [19, 0, 0, 0]);
    memo.invalidate(false, 4);
    assert!(!memo.lookup(false, next_key, &[], &mut out));
}

#[cfg(test)]
#[test]
fn root_word_receipt_follows_real_root_setters() {
    use victory_shader::emit::{UserData, USER_ROOT_ADDRESS, USER_ZERO};
    let plan = RootWordsPlan::from_words(&[
        UserData { index: 0, slot: 3, root: RootType::Constants, dword: 1 },
        UserData { index: 1, slot: 5, root: RootType::Other(USER_ROOT_ADDRESS), dword: 0 },
        UserData { index: 2, slot: 5, root: RootType::Other(USER_ROOT_ADDRESS + 1), dword: 0 },
        UserData { index: 3, slot: 0, root: RootType::Other(USER_ZERO), dword: 0 },
    ]).unwrap();
    let key = RootWordsKey { list: 1, plan: 2, param: 0, dwords: 4 };
    let mut state = State::default();
    state.set_constants(false, 3, &[19, 21], 0);
    state.set_view(false, 5, 0x1234_5678_9abc_def0);
    let values = [state.user_value(false, 3, RootType::Constants, 1),
        state.host_word(false, USER_ROOT_ADDRESS, 5, 0, None),
        state.host_word(false, USER_ROOT_ADDRESS + 1, 5, 0, None),
        state.host_word(false, USER_ZERO, 0, 0, None)];
    assert_eq!(values, [21, 0x9abc_def0, 0x1234_5678, 0]);
    state.root_words.get_or_insert_with(Box::default).remember(false, key, plan, &[], &values);
    let mut out = [0; 4];
    state.set_constants(true, 3, &[99], 1);
    state.set_constants(false, 3, &[21], 1);
    state.set_table(false, 7, 123);
    assert!(state.root_words.as_ref().unwrap().lookup(false, key, &[], &mut out));
    assert_eq!(out, values);
    state.set_constants(false, 3, &[22], 1);
    assert!(!state.root_words.as_ref().unwrap().lookup(false, key, &[], &mut out));
    state.root_words.as_mut().unwrap().remember(false, key, plan, &[], &[22, values[1], values[2], 0]);
    state.set_table(false, 5, 456);
    assert!(!state.root_words.as_ref().unwrap().lookup(false, key, &[], &mut out));
}

fn packed_vertex_bound(p: &HostPipeline, view: impl Fn(u32) -> Option<dedupe::VertexKey>) -> u64 {
    p.inputs.iter().filter(|e| e.format == 24 && !e.per_instance).map(|e| {
        let Some((address, size, stride)) = view(e.slot) else { return 0 };
        let end = u64::from(e.offset) + 4;
        if address == 0 || stride == 0 || u64::from(stride) < end || u64::from(size) < end {
            0
        } else {
            1 + (u64::from(size) - end) / u64::from(stride)
        }
    }).min().unwrap_or(0)
}

fn packed_index_bound((address, size, format): dedupe::IndexKey) -> u64 {
    if address == 0 { return 0; }
    match format { 57 => u64::from(size) / 2, 42 => u64::from(size) / 4, _ => 0 }
}

/// What a render target or depth view of the host is made from: the host
/// texture, and [`crate::descriptor::RtvRecord::key`].
pub(super) type TargetKey = (usize, (usize, [u32; 7]));

/// The host address of a root view: its buffer's host copy, or for a
/// constant buffer not 256-byte aligned there (the console needs 16) a
/// copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end), other views as all that is left of their
/// buffer. (They were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
/// streams of a cutscene frame reach further, and what lay past the first
/// megabyte was never brought up to date - meshes without bodies, exploded
/// triangles. `VICTORY_ROOT_VIEW_MB` sets a limit again.)
/// 64 KiB of zeros for missing root CBVs, including promoted table CBVs.
/// Retry allocation on a later frame rather than caching a failure forever.
fn zero_root_cbv_gpu() -> Option<u64> {
    static ZERO: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static LAST: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);
    if let Some(&gpu) = ZERO.get() {
        return Some(gpu);
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&gpu) = ZERO.get() {
        return Some(gpu);
    }
    let frame = crate::frame::current();
    if *last == Some(frame) {
        return None;
    }
    *last = Some(frame);
    let host = crate::host::host()?;
    let (buffer, data) = host.shared_buffer(65536)?;
    // SAFETY: `shared_buffer` maps 65,536 writable bytes.
    unsafe { std::ptr::write_bytes(data, 0, 65536) };
    // SAFETY: a live buffer kept for the process.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    std::mem::forget(buffer);
    let _ = ZERO.set(gpu);
    Some(gpu)
}

/// An unbounded root SRV cannot safely use the finite CBV zero buffer.
fn root_read_address(resolved: Option<u64>, srv: bool, zero: impl FnOnce() -> Option<u64>) -> Option<u64> {
    resolved.or_else(|| if srv { None } else { zero() })
}

#[cfg(test)]
#[test]
fn missing_root_cbvs_use_zeros_but_unbounded_srvs_do_not() {
    assert_eq!(root_read_address(Some(256), false, || panic!("already resolved")), Some(256));
    assert_eq!(root_read_address(Some(512), true, || panic!("already resolved")), Some(512));
    assert_eq!(root_read_address(None, false, || Some(768)), Some(768));
    assert_eq!(root_read_address(None, false, || None), None);
    assert_eq!(root_read_address(None, true, || panic!("unbounded SRV")), None);
}

/// In [`State::root_srv_slots`], the key of the view of a whole copy: this and
/// the copy's number (title addresses stay below it).
const COPY_VIEW: u64 = 1 << 62;

/// The key of a root SRV's entry there. A view for a program that adds a word
/// (`biased`) is another than one for a program that does not (title addresses
/// stay below bit 62).
fn root_srv_key(heap: usize, address: Option<u64>, biased: bool) -> (usize, u64) {
    (heap, address.unwrap_or(0) | u64::from(biased) << 63)
}

/// The word for an address `offset` bytes into a host buffer with `left` bytes
/// of its copy from there on, if one view of the buffer from its first byte to
/// the copy's end reads for it what a view at the address reads: the address on
/// 16 bytes (the view at one that is not is null, and stays so), a dword or more
/// left (with less, the view at the address is one dword, past the copy's end)
/// and the end within `GEOMETRY_VIEW_END`. None: a view at the address.
fn copy_view_word(offset: u64, left: u64) -> Option<u32> {
    let end = offset.checked_add(left)?;
    (offset.is_multiple_of(16) && left >= 4 && end <= u64::from(victory_shader::emit::GEOMETRY_VIEW_END))
        .then_some(offset as u32)
}

fn root_view(list: &HostList, address: u64, srv: bool) -> Option<u64> {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        std::env::var("VICTORY_ROOT_VIEW_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(u64::MAX, |mb| mb << 20)
    });
    let shadow = crate::shadow::find(address, 1)?;
    let len = shadow
        .left(address)
        .min(if srv { limit } else { 1 << 16 });
    let gpu = shadow.gpu(address);
    if srv || gpu % 256 == 0 {
        shadow.refresh(list, address, len);
        #[cfg(feature = "diagnostics")]
        crate::book::root(gpu, len);
        return Some(gpu);
    }
    list.fill_scratch(address as *const u8, len)
}

impl State {
    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    pub(super) fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            // (A table no plan made: the entries that are null.)
            (Some(Root::Table(handle)), RootType::Table)
                if native::on() && self.heap_of(*handle).is_none_or(|h| !h.samplers()) =>
            {
                0
            }
            (Some(Root::Table(handle)), RootType::Table) => match self.heap_of(*handle) {
                Some(heap) => (handle - heap.start) as u32,
                None => {
                    once!(
                        handle = format_args!("{handle:#x}"),
                        id = "E-GPU-DRAW-DESCRIPTOR-TABLE-OUTSIDE-BOUND",
                        "descriptor table outside the bound heaps"
                    );
                    0
                }
            },
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    id = "E-GPU-DRAW-SHADER-READS-ROOT-ARGUMENT",
                    "a shader reads a root argument the title did not set"
                );
                0
            }
        }
    }

    /// A user-data dword the host computes for a translated shader
    /// (`victory_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    pub(super) fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use victory_shader::emit::{
            USER_MARK_ELEMENT, USER_MARK_ORIGIN, USER_MARK_SLOT, USER_MEMORY_BASE, USER_ROOT_ADDRESS, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
        };
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_MARK_ORIGIN || kind == USER_MARK_ORIGIN + 1 {
            // (Resolved once for the draw, [`Self::resolve_marks`]; a draw that is not a covered one
            // has no words, and its program's marks go to the null view.)
            return crate::marks::bound_words(slot, dword)[(kind - USER_MARK_ORIGIN) as usize];
        }
        if kind == USER_MARK_ELEMENT {
            // (Resolved with the words, [`Self::resolve_marks`].)
            return crate::marks::bound_element(slot, dword);
        }
        if kind == USER_MARK_SLOT {
            return self.mark_slot();
        }
        // All of every group, unless the dispatch says otherwise.
        if kind == victory_shader::emit::USER_DISPATCH_THREADS_X {
            return 0;
        }
        // NVIDIA graphics user-data row dependency: the translator's
        // runtime zero is explicitly bound on every draw.
        if kind == victory_shader::emit::USER_ZERO {
            return 0;
        }
        if kind == USER_ROOT_ADDRESS || kind == USER_ROOT_ADDRESS + 1 {
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) if kind == USER_ROOT_ADDRESS => address as u32,
                Some(&Root::View(address)) => (address >> 32) as u32,
                _ => 0,
            };
        }
        if kind == USER_VIEW_BIAS {
            // The view begins on 16 bytes of the copy the address finds
            // (`root_uav`, and a root SRV bound as a descriptor; a root SRV's
            // table: [`Self::root_srv_word`]).
            // shortcut: found again here, not taken from the list's slot.
            return match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::View(address)) => crate::shadow::find(address, 1)
                    .map_or(0, |s| (draw_buffer_offset(&s, address) & 15) as u32),
                _ => 0,
            };
        }
        if kind.wrapping_sub(victory_shader::emit::sites::USER_RTAS) < u32::from(victory_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader does
            // not read the dword.
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, id = "E-GPU-DRAW-SHADER-READS-HOST-VALUE", "a shader reads a host value this build does not know");
            return 0;
        }
        let mut address = self.view_address(compute, slot, dword);
        if address == 0 {
            // A ray-tracing structure view: the passes that walk structures take its address
            // dwords as numbers.
            address = self.structure_view_address(compute, slot, dword).unwrap_or(0);
        }
        if address == 0 {
            // The first few say what lies there instead.
            static SAID: AtomicU64 = AtomicU64::new(0);
            let view = match self.roots_ref(compute).get(usize::from(slot)) {
                Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
                _ => None,
            };
            // (A null descriptor, a view of no resource, is the title's own
            // way to bind nothing: 0 is what it reads as.)
            let null = matches!(view, Some(crate::descriptor::View::Shader(0, Some(_)) | crate::descriptor::View::Unordered(0, _, Some(_))));
            if !null && SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(slot, dword, ?view, id = "E-GPU-DRAW-SHADER-TAKES-ADDRESS-BUFFER", "a shader takes the address of a buffer view that is not there: it reads 0");
            }
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    pub(super) fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    pub(super) fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        self.prepare_owner(list, indexed, mesh).is_some()
    }

    /// Keep this exact owner leased through the physical draw call.
    pub(super) fn prepare_owner<'a>(&mut self, list: &HostList, indexed: bool, mesh: bool)
        -> Option<crate::pipeline::Lease<'a, HostPipeline>>
    {
        self.prepare_owner_inner(list, indexed, mesh)
    }

    fn prepare_owner_inner<'a>(&mut self, list: &HostList, indexed: bool, mesh: bool)
        -> Option<crate::pipeline::Lease<'a, HostPipeline>>
    {
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if p.compute || p.mesh != mesh {
            once!(mesh, id = "E-GPU-DRAW-DRAW-MESH-DISPATCH-ANOTHER", "a draw or mesh dispatch with another kind of pipeline");
            return None;
        }
        self.prepare_with(list, &p, indexed).then_some(p)
    }

    /// The already resolved and kind-checked pipeline, also used by indirect draws.
    pub(super) fn prepare_with(&mut self, list: &HostList, p: &HostPipeline, indexed: bool) -> bool {
        if p.packed_proof.is_some() {
            self.packed_proof_bounds = [0; 2];
        }
        let rectangle = self.topology == RECTANGLES;
        if !packed_rectangle_compatible(p.packed_vertex, rectangle, p.rects) {
            once!(id = "E-GPU-PACKED-RECT-TOPOLOGY", "packed rectangle needs its matching VS-output geometry stage");
            return false;
        }
        if indexed && rectangle && !p.rects {
            once!(id = "E-GPU-DRAW-INDEXED-RECTANGLES-DRAWN", "indexed rectangles not drawn");
            return false;
        }
        if p.rects && !rectangle {
            // Its geometry stage would turn each triangle into a rectangle.
            once!(id = "E-GPU-DRAW-RECTANGLE-PIPELINE-DRAWN-ANOTHER", "a rectangle pipeline drawn with another topology");
        }
        if !self.bind(list, p, false) {
            return false;
        }
        let l = list.list.state();
        let input_cache = input_ready_cache() && self.dedupe_on();
        let list_ptr = std::ptr::from_ref(list) as usize;
        let copies_mark = if input_cache { crate::shadow::copies_mark() } else { 0 };
        let vertex_key = (list_ptr, list.epoch(), copies_mark, p.slots);
        if !input_cache || self.vertex_ready != Some(vertex_key) {
            // Vertex buffers the input layout reads.
            let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 32];
            let mut count = 0;
            for (slot, (view, &v)) in views.iter_mut().zip(&self.vertex).enumerate() {
                if p.slots & 1 << slot == 0 {
                    continue;
                }
                count = slot + 1;
                if v.address == 0 || v.size == 0 {
                    continue;
                }
                let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                    continue;
                };
                shadow.refresh(list, v.address, u64::from(v.size));
                *view = D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                    StrideInBytes: v.stride,
                };
            }
            if p.packed_proof.is_some() {
                self.packed_proof_bounds[0] = packed_vertex_bound(p, |slot| {
                    let v = views[slot as usize];
                    Some((v.BufferLocation, v.SizeInBytes, v.StrideInBytes))
                });
            }
            // the views as the host list has them once recorded: the same ones
            // again are left out (`VICTORY_ROOT_DEDUPE=1`)
            let same = count > 0 && self.dedupe_on() && {
                let keys: [dedupe::VertexKey; 32] =
                    std::array::from_fn(|i| (views[i].BufferLocation, views[i].SizeInBytes, views[i].StrideInBytes));
                let d = self.dedupe.get_or_insert_with(Default::default);
                let hit = d.input.vertex_hit(&keys[..count]);
                d.count(1, hit)
            };
            // SAFETY: an open list; the views name live host buffers.
            unsafe {
                if count > 0 && !same {
                    l.IASetVertexBuffers(0, Some(&views[..count]));
                    if crate::host::workload_receipt::enabled() {
                        let bytes: u64 = views[..count].iter().map(|v| v.SizeInBytes as u64).sum();
                        list.workload_op(crate::host::workload_receipt::VERTEX_VIEW, None, &[0, count as u64, bytes], Some(bytes));
                    }
                }
            }
            if input_cache {
                self.vertex_ready = Some((list_ptr, list.epoch(), copies_mark, p.slots));
            }
        } else if p.packed_proof.is_some() && let Some(d) = &self.dedupe {
            // The exact ready key matched, and the dedupe record identifies
            // the actual host views. Recompute for this VS's layout even
            // when a different VS bound the same slots first.
            self.packed_proof_bounds[0] = packed_vertex_bound(p, |slot| d.input.vertex_view(slot));
        }
        if indexed {
            let index_key = (list_ptr, list.epoch(), copies_mark);
            if !input_cache || self.index_ready != Some(index_key) {
                let v = self.index;
                let Some(shadow) = crate::shadow::find_any(v.address, u64::from(v.size)) else {
                    return false;
                };
                shadow.refresh(list, v.address, u64::from(v.size));
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: shadow.gpu(v.address),
                    SizeInBytes: v.size.min(u32::try_from(shadow.left(v.address)).unwrap_or(u32::MAX)),
                    Format: DXGI_FORMAT(v.format as i32),
                };
                if p.packed_proof.is_some() {
                    self.packed_proof_bounds[1] = packed_index_bound((view.BufferLocation, view.SizeInBytes, view.Format.0));
                }
                let same = self.dedupe_on() && {
                    let d = self.dedupe.get_or_insert_with(Default::default);
                    let hit = d.input.index_hit((view.BufferLocation, view.SizeInBytes, view.Format.0));
                    d.count(1, hit)
                };
                if !same {
                    // SAFETY: an open list; the view names a live host buffer.
                    unsafe { l.IASetIndexBuffer(Some(&view)) };
                    list.workload_op(crate::host::workload_receipt::INDEX_VIEW, None,
                        &[view.SizeInBytes as u64, view.Format.0 as u64], Some(view.SizeInBytes as u64));
                }
                if input_cache {
                    self.index_ready = Some((list_ptr, list.epoch(), copies_mark));
                }
            } else if p.packed_proof.is_some() && let Some(d) = &self.dedupe {
                self.packed_proof_bounds[1] = d.input.index_view().map_or(0, packed_index_bound);
            }
        }
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth != 0 {
            if self.depth_state == DEPTH_READ {
                let (tested, read) = TESTED_DEPTH.get();
                if read && tested == self.depth {
                    DEPTH_READ | SHADER_RESOURCE
                } else {
                    DEPTH_READ
                }
            } else {
                DEPTH_WRITE
            }
        } else {
            0
        };
        let cache_key = (targets_ready_cache() && self.targets.len() <= 8).then(|| {
            let mut rts = [0usize; 8];
            for (dst, &src) in rts.iter_mut().zip(&self.targets) {
                *dst = src;
            }
            (
                std::ptr::from_ref(list) as usize,
                list.epoch(),
                rts,
                self.targets.len() as u8,
                self.depth,
                depth_state,
            )
        });
        if cache_key.is_none() || self.targets_ready != cache_key {
            for &t in &self.targets {
                crate::list::ensure_state(list, t as This, RENDER_TARGET);
            }
            if self.depth != 0 {
                // A depth texture shaders also write: what they wrote, first.
                // With `VICTORY_COPY_SKIP` a view read-only in every plane is
                // not a write: the twin is then not behind afterwards, and its
                // next use copies nothing.
                list.twin_use(self.depth as This, false, crate::copyskip::depth_use_writes(self.depth_state == DEPTH_READ));
                // A view that writes neither plane keeps the texture readable:
                // the depth read state, together with the shader read states
                // if this draw's shaders read the same texture (the write state
                // put it out of the state those views need, and a move to it
                // and back for every such draw).
                crate::list::ensure_state(list, self.depth as This, depth_state);
            }
            self.targets_ready = cache_key.map(|(ptr, _, rts, n, depth, ds)| (ptr, list.epoch(), rts, n, depth, ds));
        }
        true
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        self.stage_live.begin();
        self.bind_inner(list, p, compute)
    }

    fn bind_inner(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        let l = list.list.state();
        // the pass the next views belong to, for the diagnostics that name the title's render targets (VICTORY_RR_TARGETS)
        crate::streamline::targets::pass(list, p, compute, self.depth, &self.targets);
        // Textures picked by index, before anything asks for them.
        self.early_textures(list, p, compute);
        if crate::host::walls_trace() {
            self.walls_census(p, compute);
        }
        // A list without a view heap: one of the title's for the views the
        // host itself puts into heap slots.
        if self.heaps[0] == 0
            && p.stages.iter().any(|s| !s.root_uavs.is_empty() || !s.root_srvs.is_empty())
            && let Some(heap) = crate::descriptor::lent_heap()
        {
            once!(id = "E-GPU-DRAW-DISPATCH-WITHOUT-VIEW-HEAP", "a dispatch without a view heap that needs one gets the title's");
            self.heaps[0] = heap;
        }
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them, with both a view heap and a sampler heap bound.
        if !self.host_heaps_set || self.host_heaps != self.heaps {
            let mut view_heap: Option<ID3D12DescriptorHeap> = None;
            let mut sampler_heap: Option<ID3D12DescriptorHeap> = None;
            self.rt_heap_bound = 0;
            // Where the title's slots end in the sampler heap bound, for the
            // tables of the pipelines' samplers.
            let mut tail_from = 0;
            for &h in &self.heaps {
                if h == 0 {
                    continue;
                }
                let title_heap = crate::descriptor::heap(h as This);
                if let Some(host_heap) = title_heap.host() {
                    if title_heap.samplers() {
                        sampler_heap = Some(host_heap.heap.clone());
                        tail_from = host_heap.count();
                    } else {
                        view_heap = Some(host_heap.heap.clone());
                        self.rt_heap_bound = host_heap.id();
                        // Pin the physical heap's RT owners at the actual
                        // native binding, not by re-resolving a guest pointer
                        // on a later dispatch. The COM heap is retained below.
                        host_heap.keep_rt_lifetime(list);
                    }
                }
            }
            if view_heap.is_none() {
                view_heap = crate::host::host().and_then(|h| h.fallback_view_heap().cloned());
            }
            if sampler_heap.is_none() && crate::pipeline::host::sampler_table() {
                // Our own long heap, so that the tables have a place.
                sampler_heap = crate::pipeline::host::table_heap().cloned();
            }
            if sampler_heap.is_none() {
                sampler_heap = crate::host::host().and_then(|h| h.fallback_sampler_heap().cloned());
            }
            self.sampler_tail = sampler_heap
                .as_ref()
                .filter(|_| crate::pipeline::host::sampler_table())
                .and_then(|h| crate::pipeline::host::SamplerTail::new(h, tail_from));
            self.sampler_seen = 0;
            self.mesh_note_heaps(view_heap.as_ref(), sampler_heap.as_ref());
            let mut heaps: Vec<Option<ID3D12DescriptorHeap>> = Vec::with_capacity(2);
            if let Some(h) = view_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if let Some(h) = sampler_heap {
                list.keep(&h);
                heaps.push(Some(h));
            }
            if !heaps.is_empty() {
                // SAFETY: an open list and shader-visible heaps.
                unsafe { l.SetDescriptorHeaps(&heaps) };
                if crate::host::workload_receipt::enabled() {
                    list.workload_op(crate::host::workload_receipt::HEAPS, None, &[heaps.len() as u64], Some(heaps.len() as u64));
                }
            }
            self.host_heaps = self.heaps;
            self.host_heaps_set = true;
            // (Descriptor tables are not defined after other heaps are set.)
            self.forget_roots(None);
        }
        // The depth target a draw only tests, for the views of it that the
        // draw's shaders read (`readable`).
        let tested = if !compute && self.depth_state == DEPTH_READ {
            self.depth
        } else {
            0
        };
        TESTED_DEPTH.set((tested, false));
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            if crate::host::workload_receipt::enabled() {
                list.workload_op(crate::host::workload_receipt::ROOT, p.workload_identity.as_ref().map(|i| i.root), &[u64::from(compute)], Some(1));
            }
            self.host_roots[usize::from(compute)] = root;
            // A root signature set leaves the arguments of its side
            // undefined: nothing of what was set before is there.
            if let Some(d) = self.dedupe.as_mut() {
                d.roots_set(usize::from(compute));
            }
        }
        // `VICTORY_AB_SHADERS`: in the set's arm, the PSO of the set's code under the same root.
        #[cfg(feature = "ab")]
        let swapped = crate::pipeline::ab_shaders::pick(self.pipeline as This);
        #[cfg(feature = "ab")]
        let pso = swapped.as_ref().unwrap_or(&p.pso);
        #[cfg(not(feature = "ab"))]
        let pso = &p.pso;
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(pso) };
            p.recorded.note();
            self.host_pipeline = pso.as_raw() as usize;
            if crate::host::workload_receipt::enabled() {
                list.workload_op(crate::host::workload_receipt::PSO, p.workload_identity.as_ref().map(|i| i.pso), &[], Some(1));
            }
            // The title may release the pipeline before it submits the list.
            list.bind_pipeline(&p.name, pso, &p.root);
        }
        for stage in &p.stages {
            let t = stage.translated();
            // Host ray tracing (all false with it off).
            #[cfg(feature = "diagnostics")]
            if compute && crate::bvh::on() && t.host.root_srvs.iter().any(|&s| {
                s == victory_shader::emit::SLOT_MEMORY || victory_shader::emit::sites::is_rtas_slot(s)
            }) {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures
                && !crate::rt::heap_structures_cached(list, self.rt_heap_bound, &stage.shader.hash, &mut self.rt_heap_ok)
            {
                return false;
            }
            if stage.walks_unbuilt {
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            STORES.set(t.stores);
            // With the store marks: what this draw declares is declared by a marked program,
            // and the program has its marks' words (`host_word`).
            let bound = (t.marked && crate::marks::loaded() && self.marks_ready()).then(|| self.resolve_marks(compute, t));
            if let Some(Err((slot, dword, why))) = &bound {
                crate::marks::STATS[4].fetch_add(1, Ordering::Relaxed);
                // (Said once for a binding: the next run need not guess which one it is.)
                if crate::marks::census() && crate::marks::trace_once(&stage.shader.hash.to_string(), *slot, *dword, why.len() as u64) {
                    tracing::info!(program = %stage.shader.hash, slot, dword, why, id = "E-GPU-STORE-MARKS-UNRESOLVED", "a marked program's binding is not resolved: the draw is not a covered one");
                }
            }
            // (With the census: why this draw is not a covered one, if it is not.)
            let why = match &bound {
                Some(Ok(_)) => "",
                Some(Err((_, _, why))) => *why,
                None if !t.marked => if t.why.is_empty() { "unmarked program (no class kept: swapped by VICTORY_NATIVE_PASSES, or not translated here)" } else { t.why },
                None => "the marks' view is not in the draw's heap",
            };
            let bound = bound.and_then(Result::ok);
            if let Some(views) = bound.as_ref().filter(|_| crate::marks::check()) {
                list.note_marked_views(views);
            }
            let _marked = crate::marks::Covered::new(
                bound.is_some(),
                &if crate::marks::check() || crate::marks::census() { stage.shader.hash.to_string() } else { String::new() },
                bound.unwrap_or_default(),
                why,
            );
            if crate::marks::covered() && crate::marks::check() {
                self.mark_trace(compute, t, &stage.shader.hash.to_string());
            }
            if t.stores && crate::picked::on() && crate::picked::picks(&stage.shader, &t.picks) {
                crate::picked::runs_in(list);
            }
            #[cfg(feature = "diagnostics")]
            crate::census::set_stage(stage.shader.stage);
            let made = if native::on() && null_tables(compute, &t.tables) {
                let mut none = Few::default();
                for group in &t.tables.groups {
                    none.push((group.slot, 0));
                }
                none
            } else if native::on() {
                self.native.note = stage.shader.role().is_some();
                self.tables_native(list, &t.tables, compute)
            } else {
                self.tables(list, &t.tables, compute)
            };
            #[cfg(feature = "diagnostics")]
            if !compute && let Some(probe) = super::interface::ui_probe_event() {
                let declarations: Vec<_> = t.used.iter().map(|u| (u.slot, u.table_offset_dwords, u.root, u.kind)).collect();
                tracing::info!(probe, shader = %stage.shader.hash, stage = stage.shader.stage,
                    tables = ?&made[..], ?declarations, sampler_block = ?stage.samplers,
                    translated_samplers = ?t.host.static_samplers,
                    "Frame Warp UI probe: resolved table offsets and declarations (not contents)");
            }
            #[cfg(feature = "diagnostics")]
            crate::census::set_stage("");
            STORES.set(true);
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(id = "E-GPU-DRAW-DRAW-WHOSE-DESCRIPTOR-TABLE", "a draw whose descriptor table found no free slots is dropped");
                return false;
            }
            if !self.sampler_table(list, stage, compute) {
                return false;
            }
            if stage.shader.role().is_some() {
                self.ambient_tables.clear();
                self.ambient_tables.extend(made.iter().copied());
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = (t.stores || !write_skip())
                && !crate::pipeline::builder_quarantined(self.pipeline as This);
            // Title memory by address: what the shader finds it by.
            let memory = if t.host.root_srvs.contains(&victory_shader::emit::SLOT_MEMORY) {
                // Only through a store by address: what it stores through
                // views is declared with them.
                let use_ = if crate::pipeline::is_builder(self.pipeline as This) || writes && t.stores_by_address {
                    crate::memory::Use::Builds { back: writes }
                } else {
                    crate::memory::Use::Reads
                };
                let Some(ready) = self.memory_ready(list, t, compute, use_) else {
                    once!(id = "E-GPU-DRAW-SHADER-READS-TITLE-MEMORY", "a shader that reads title memory by address without a view heap to hold its views: the draw is dropped");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if let Some((param, dwords)) = stage.user_data {
                // (A root signature holds 64 dwords.)
                let mut room = [0u32; 64];
                let mut more = Vec::new();
                let values: &mut [u32] = match room.get_mut(..dwords as usize) {
                    Some(values) => values,
                    None => {
                        more.resize(dwords as usize, 0);
                        &mut more
                    }
                };
                let reusable = if crate::switch::root_word_payloads() && (1..=64).contains(&dwords) {
                    t.tables.root_words.get_or_init(|| RootWordsPlan::from_words(&t.host.user_data).map(Box::new))
                        .as_deref().and_then(|plan| plan.table_words(&made).map(|tables| (*plan, tables)))
                } else {
                    None
                };
                let key = RootWordsKey { list: std::ptr::from_ref(list) as usize, plan: t.tables.identity, param, dwords };
                let hit = reusable.is_some_and(|(_, tables)| self.root_words.as_ref()
                    .is_some_and(|memo| memo.lookup(compute, key, tables, values)));
                if !hit {
                    for u in &t.host.user_data {
                        if let RootType::Other(kind) = u.root {
                            // A root SRV's word says where the address lies in
                            // the view the list shows it by: made here, so that
                            // the word and the view are of one copy.
                            values[u.index as usize] = if kind == victory_shader::emit::USER_VIEW_BIAS
                                && stage.root_srvs.iter().any(|&(slot, _)| slot == u.slot)
                                && crate::pipeline::host::bounded_root_srvs()
                            {
                                let Some(word) = self.root_srv_word(compute, u.slot) else {
                                    return false;
                                };
                                word
                            } else {
                                self.host_word(compute, kind, u.slot, u.dword, memory.as_ref())
                            };
                            continue;
                        }
                        let fresh = if draw_bind_lean() {
                            if u.root == RootType::Table {
                                made.iter().find(|m| m.0 == u.slot)
                            } else {
                                None
                            }
                        } else {
                            made.iter().find(|m| m.0 == u.slot && u.root == RootType::Table)
                        };
                        values[u.index as usize] = match fresh {
                            Some(&(_, offset)) => offset,
                            None => self.user_value(compute, u.slot, u.root, u.dword),
                        };
                    }
                    if let Some((plan, tables)) = reusable {
                        self.root_words.get_or_insert_with(Box::default).remember(compute, key, plan, tables, values);
                    }
                }
                if let Some((plan, _)) = reusable {
                    crate::list::thin::census::root_word_payload(hit, plan.visits);
                }
                #[cfg(feature = "diagnostics")]
                {
                    self.user.clear();
                    self.user.extend_from_slice(values);
                }
                if compute { decal_capture::user_data(t, values); }
                if !self.consts_hit(compute, param, values) {
                    // SAFETY: an open list; `values` covers the parameter.
                    unsafe {
                        if compute {
                            l.SetComputeRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                            list.workload_op(crate::host::workload_receipt::ROOT_CONSTANTS, None, &[1, param as u64, dwords as u64, 0], Some(dwords as u64));
                        } else {
                            l.SetGraphicsRoot32BitConstants(param, dwords, values.as_ptr().cast(), 0);
                            list.workload_op(crate::host::workload_receipt::ROOT_CONSTANTS, None, &[0, param as u64, dwords as u64, 0], Some(dwords as u64));
                        }
                    }
                }
            }
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays = [None; victory_shader::emit::sites::RTAS_VIEWS as usize];
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == victory_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory
                            && !self.root_hit(compute, param, dedupe::SRV, m.directory)
                        {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, m.directory);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 1], Some(1));
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, m.directory);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 1], Some(1));
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_ARENA {
                        // Ours: uniform root SRV of the unified reserved arena
                        // (`copy == 1`), or the directory when not active.
                        if let Some(m) = &memory {
                            let gpu = if m.arena != 0 { m.arena } else { m.directory };
                            if !self.root_hit(compute, param, dedupe::SRV, gpu) {
                                // SAFETY: an open list; the arena/directory lives
                                // for the process lifetime.
                                unsafe {
                                    if compute {
                                        l.SetComputeRootShaderResourceView(param, gpu);
                                        list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 1], Some(1));
                                    } else {
                                        l.SetGraphicsRootShaderResourceView(param, gpu);
                                        list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 1], Some(1));
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if srv && victory_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's query
                        // traces (`crate::rt`).
                        let k = u32::from(slot - victory_shader::emit::sites::SLOT_RTAS);
                        let title = t
                            .host
                            .user_data
                            .iter()
                            .find(|u| u.root == RootType::Other(victory_shader::emit::sites::USER_RTAS + k))
                            .and_then(|u| self.structure_view_address(compute, u.slot, u.dword));
                        // (without host ray tracing the dispatch is dropped: a query of no
                        // structure is undefined)
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays[k as usize] = Some(array);
                        if !self.root_hit(compute, param, dedupe::SRV, gpu) {
                            // SAFETY: an open list; the structure lives while the list holds it.
                            unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 1], Some(1));
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 1], Some(1));
                                }
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) if !self.root_hit(compute, param, dedupe::SRV, gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 1], Some(1));
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 1], Some(1));
                                }
                            },
                            Some(_) => {}
                            None => {
                                once!(id = "E-GPU-DRAW-SHADER-PICKS-BUFFERS-VIEW", "a shader picks buffers from a view heap that is not set");
                                return false;
                            }
                        }
                        continue;
                    }
                    if srv && slot == victory_shader::emit::SLOT_TABLE_STRIDES {
                        // Ours: the shader inspects typed view kinds for its
                        // descriptor tables only (already mirrored by `tables`),
                        // so bind the strides buffer without sweeping the heap.
                        match self.heap_strides(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) if !self.root_hit(compute, param, dedupe::SRV, gpu) => unsafe {
                                if compute {
                                    l.SetComputeRootShaderResourceView(param, gpu);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 1], Some(1));
                                } else {
                                    l.SetGraphicsRootShaderResourceView(param, gpu);
                                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 1], Some(1));
                                }
                            },
                            Some(_) => {}
                            None => {
                                once!(id = "E-GPU-DRAW-SHADER-INSPECTS-TABLE-VIEW", "a shader inspects table view kinds without a view heap set");
                                return false;
                            }
                        }
                        continue;
                    }
                    let tabled = srv && crate::pipeline::host::bounded_root_srvs();
                    let address = match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address)) if address != 0 => Some(address),
                        _ => {
                            once!(slot, id = "E-GPU-DRAW-SHADER-READS-ROOT-VIEW", "a shader reads a root view the title did not set");
                            None
                        }
                    };
                    // The shader adds the bytes a raw view begins early by.
                    let biased = address.is_some() && srv
                        && t.host.user_data.iter().any(|u| {
                            u.slot == slot
                                && u.root == RootType::Other(victory_shader::emit::USER_VIEW_BIAS)
                        });
                    if tabled {
                        if !self.root_srv_table(list, address, param, compute, biased) {
                            return false;
                        }
                        continue;
                    }
                    let resolved = address.and_then(|address| root_view(list, address, srv));
                    let Some(mut gpu) = root_read_address(resolved, srv, zero_root_cbv_gpu) else {
                        return false;
                    };
                    if biased {
                        gpu -= u64::from(self.host_word(
                            compute,
                            victory_shader::emit::USER_VIEW_BIAS,
                            slot,
                            0,
                            None,
                        ));
                    }
                    if self.root_hit(compute, param, if srv { dedupe::SRV } else { dedupe::CBV }, gpu) {
                        continue;
                    }
                    // SAFETY: an open list; the address is in live memory.
                    unsafe {
                        match (compute, srv) {
                            (false, false) => l.SetGraphicsRootConstantBufferView(param, gpu),
                            (false, true) => l.SetGraphicsRootShaderResourceView(param, gpu),
                            (true, false) => l.SetComputeRootConstantBufferView(param, gpu),
                            (true, true) => l.SetComputeRootShaderResourceView(param, gpu),
                        }
                    }
                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None,
                        &[u64::from(compute), param as u64, u64::from(srv)], Some(1));
                }
            }
            for &(slot, offset_dwords, param, end) in &stage.table_cbvs {
                let gpu = self
                    .roots_ref(compute)
                    .get(usize::from(slot))
                    .and_then(|r| match r {
                        &Root::Table(table) => Some(table),
                        _ => None,
                    })
                    .and_then(|table| {
                        let handle = table + u64::from(offset_dwords) * 4;
                        // SAFETY: a descriptor slot in title memory.
                        let words = unsafe { (crate::native_r2::seen(handle) as *const [u32; 3]).read_unaligned() };
                        crate::list::thin::looked_at(handle, words);
                        let stamp = ready_stamp(list);
                        let key = {
                            let mut h = RecordHash(handle);
                            h.add(words);
                            h.0
                        };
                        // The selected diagnostic needs the actual backing,
                        // not an address-only memo from another binding.
                        // (With the bytes the address is good for: a view's size, or what a copy
                        // with zeros after it holds.)
                        if !(compute && decal_capture::tracking(slot, offset_dwords / 8))
                            && let Some((gpu, good)) = ROOT_CBV_SEEN.with(|m| {
                            let m = m.borrow();
                            (m.0 == stamp).then(|| m.1.get(&key).copied()).flatten()
                        })
                            && end <= good
                        {
                            return Some(gpu);
                        }
                        // Mark the title slot as table-owned so `victory-heap-sync` does not
                        // waste CPU mirroring promoted CBV slots into the shader-visible heap.
                        if let Some(heap) = self.heap_of(handle)
                            && let (Some(host), Some(index)) = (heap.host(), heap.index(handle))
                        {
                            host.slot_tabled(index);
                        }
                        let resolved = crate::descriptor::inline_constant(words)
                            .map(|(address, size)| View::Constant(address, size))
                            .or_else(|| {
                                crate::descriptor::is_view_tag(words)
                                    .then(|| crate::descriptor::view_at(words[1], words[2]))
                                    .flatten()
                            });
                        let (gpu, good) = match resolved {
                            // (Not a piece shaders wrote: its bytes are the card's alone, and the
                            // copy with zeros is made from memory.)
                            Some(View::Constant(address, size))
                                if size > 0
                                    && end > size
                                    && crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants).is_some() =>
                            {
                                list.constants_ended(address, size, end)
                            }
                            Some(View::Constant(address, size)) if size > 0 => {
                                let len = u64::from(size).next_multiple_of(16);
                                let shadow = crate::shadow::find(address, len);
                                let direct = (!INPLACE_VETO.get())
                                    .then_some(shadow.as_ref())
                                    .flatten()
                                    .filter(|s| s.left(address) >= len.max(65536))
                                    .and_then(|shadow| {
                                        if !list.note_inplace(address as usize, size as usize) {
                                            return None;
                                        }
                                        list.keep_resource(&shadow.buffer);
                                        if !shadow.in_place() {
                                            crate::declare::constants_read(address as usize);
                                            shadow.refresh(list, address, len);
                                        }
                                        let gpu=shadow.gpu(address);
                                        if compute { decal_capture::root_source(slot,offset_dwords,address,size,&shadow.buffer,gpu); }
                                        Some(gpu)
                                    });
                                direct
                                    .or_else(|| {
                                        // Snapshot any existing host copy on the GPU (`card_fill`)
                                        // instead of stalling `victory-submit` waiting for a CPU
                                        // readback of shader-written memory (`FillTo::None`).
                                        let shadow = shadow.as_ref()?;
                                        if !shadow.in_place() {
                                            crate::declare::constants_read(address as usize);
                                            shadow.refresh(list, address, len);
                                        }
                                        list.card_fill_any(shadow, address, len).map(|(buffer, gpu)| {
                                            if compute { decal_capture::root_source(slot,offset_dwords,address,size,&buffer,gpu); }
                                            gpu
                                        })
                                    })
                                    .or_else(|| list.fill_scratch(address as *const u8, len))
                                    .map(|gpu| (gpu, size))
                            }
                            _ => None,
                        }?;
                        let stamp = ready_stamp(list);
                        ROOT_CBV_SEEN.with(|m| {
                            let mut m = m.borrow_mut();
                            if m.0 != stamp {
                                m.0 = stamp;
                                m.1.clear();
                            }
                            if m.1.len() < READY_MOST {
                                m.1.insert(key, (gpu, good));
                            }
                        });
                        Some(gpu)
                    })
                    .or_else(zero_root_cbv_gpu);
                let Some(gpu) = gpu else {
                    return false;
                };
                if compute { decal_capture::root_bound(slot,offset_dwords,gpu); }
                if self.root_hit(compute, param, dedupe::SRV, gpu) {
                    continue;
                }
                // SAFETY: an open list; the address is in live card/scratch/zero memory held by `list`.
                unsafe {
                    if compute {
                        l.SetComputeRootShaderResourceView(param, gpu);
                        list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 1], Some(1));
                    } else {
                        l.SetGraphicsRootShaderResourceView(param, gpu);
                        list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 1], Some(1));
                    }
                }
            }
            for &(slot, param) in &stage.root_uavs {
                // Ours: the positions' pool, the instance array of the top level bound to
                // structure view k, and the sites' counters (`crate::rt`).
                if crate::rt::is_positions_slot(slot) || slot == victory_shader::emit::sites::SLOT_RT_COUNTS {
                    let gpu = if slot == victory_shader::emit::sites::SLOT_RT_COUNTS {
                        crate::rt::counters()
                    } else if let Some(k) = crate::rt::instances_view(slot) {
                        arrays[k]
                    } else {
                        crate::rt::pool()
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, id = "E-GPU-DRAW-RAY-TRACING-SLOT", "a shader reads a ray tracing buffer the host side does not have: the draw is dropped");
                        return false;
                    };
                    if !self.root_hit(compute, param, dedupe::UAV, gpu) {
                        // SAFETY: an open list; the pool and counters live as long as the
                        // process, the array while the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, gpu);
                                list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 2], Some(1));
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, gpu);
                                list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 2], Some(1));
                            }
                        }
                    }
                    continue;
                }
                if slot == victory_shader::emit::SLOT_RT_MARKS {
                    let marks = crate::marks::address();
                    if marks != 0 && !self.root_hit(compute, param, dedupe::UAV, marks) {
                        // SAFETY: an open list; the marks buffer lives as long as the process.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, marks);
                                list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 2], Some(1));
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, marks);
                                list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 2], Some(1));
                            }
                        }
                    }
                    continue;
                }
                if slot == victory_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty. (A program with the
                    // slot and no title memory is one the watch of `VICTORY_LEGACY_MUL_WATCH`
                    // gave it: bound to the watch's stand-in, never left unset.)
                    let faults = memory.as_ref().map(|m| m.faults).or_else(crate::memory::watch_only_buffer);
                    if let Some(faults) = faults
                        && !self.root_hit(compute, param, dedupe::UAV, faults)
                    {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe {
                            if compute {
                                l.SetComputeRootUnorderedAccessView(param, faults);
                                list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 2], Some(1));
                            } else {
                                l.SetGraphicsRootUnorderedAccessView(param, faults);
                                list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 2], Some(1));
                            }
                        }
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address)) => Some(address),
                    _ => {
                        once!(slot, id = "E-GPU-DRAW-SHADER-WRITES-THROUGH-ROOT", "a shader writes through a root view the title did not set");
                        None
                    }
                };
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
            }
        }
        // Depth textures it writes through unordered access: their colour
        // twins hold what they lack from here on.
        list.twins_written();
        true
    }

    /// Binds the table of a stage's immediate samplers
    /// (`VICTORY_PIPELINE_SAMPLER_TABLE`): the blocks not yet written into
    /// the bound sampler heap are written, once per heap, and the table
    /// parameter points at the stage's block in its tail. True if the stage
    /// has none. False, counted, if the heap has no room for the block (a
    /// sampler heap made without the tail): the draw is dropped, never
    /// drawn through other samplers.
    fn sampler_table(&mut self, list: &HostList, stage: &crate::pipeline::host::Stage, compute: bool) -> bool {
        let Some((param, offset, n)) = stage.samplers else { return true };
        let handle = self.sampler_tail.as_ref().and_then(|tail| {
            if self.sampler_seen < crate::pipeline::host::sampler_blocks() {
                self.sampler_seen = tail.fill();
            }
            tail.handle(offset, n)
        });
        let Some(handle) = handle else {
            crate::pipeline::host::sampler_refused();
            once!(id = "E-GPU-DRAW-DRAW-WHOSE-SAMPLER-TABLE", "a draw whose sampler table has no room in the sampler heap bound is dropped");
            return false;
        };
        if self.root_hit(compute, param, dedupe::TABLE, handle) {
            return true;
        }
        // SAFETY: an open list; the block is in the tail of the bound sampler
        // heap, written above.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: handle });
                list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[1, param as u64], Some(1));
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: handle });
                list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[0, param as u64], Some(1));
            }
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes), or as a root descriptor with
    /// `VICTORY_ROOT_SRV_DIRECT=1` (the dispatch is dropped then if there
    /// is nothing to bind). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer
    /// (`VICTORY_ROOT_UAV_MB` sets a limit for all three).
    fn root_uav(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        writes: bool,
    ) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let limit = *LIMIT.get_or_init(|| {
            std::env::var("VICTORY_ROOT_UAV_MB")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(u64::MAX, |mb| mb << 20)
        });
        let find = |a: u64| {
            let s = crate::shadow::find(a, 1)?;
            // SAFETY: a live buffer.
            let flags = unsafe { s.buffer.GetDesc() }.Flags;
            if flags.0 & UNORDERED == 0 {
                once!(id = "E-GPU-DRAW-ROOT-UAV-BUFFER-WHOSE", "a root UAV of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a).min(limit);
            s.refresh(list, a, len);
            if writes {
                #[cfg(feature = "diagnostics")]
                crate::host::wide_write(a, len, self.pipeline);
                s.gpu_writes(list, a, len);
            }
        };
        if !crate::pipeline::host::bounded_root_srvs() {
            let Some((a, s)) = address.and_then(|a| Some((a, find(a)?))) else {
                once!(id = "E-GPU-DRAW-ROOT-UAV-NOTHING-BIND", "a root UAV with nothing to bind: the draw is dropped");
                return false;
            };
            ready(a, &s);
            // From the 16 bytes below: the shader adds the rest.
            let gpu = s.gpu(a) - (draw_buffer_offset(&s, a) & 15);
            if self.root_hit(compute, param, dedupe::UAV, gpu) {
                return true;
            }
            // SAFETY: an open list; the address is in a live buffer.
            unsafe {
                if compute {
                    list.list.SetComputeRootUnorderedAccessView(param, gpu);
                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[1, param as u64, 2], Some(1));
                } else {
                    list.list.SetGraphicsRootUnorderedAccessView(param, gpu);
                    list.workload_op(crate::host::workload_receipt::ROOT_VIEW, None, &[0, param as u64, 2], Some(1));
                }
            }
            return true;
        }
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!(id = "E-GPU-DRAW-ROOT-UAV-WITHOUT-BOUND", "a root UAV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0));
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic_waiting(1) else {
                    return false;
                };
                self.dynamic.push((key.0, host.id(), index, 1));
                if let Some((a, s)) = &shadow {
                    let offset = draw_buffer_offset(s, *a);
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`victory_shader::emit::USER_VIEW_BIAS`). (An address
                    // not on 16 bytes got a null view at first: the
                    // builder's counters are at such addresses.)
                    let bias = offset & 15;
                    host.raw_uav_at(index, &s.buffer, offset - bias, s.left(*a).min(limit) + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        if self.root_hit(compute, param, dedupe::TABLE, handle.ptr) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
                list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[1, param as u64], Some(1));
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
                list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[0, param as u64], Some(1));
            }
        }
        true
    }

    /// The title's view heap bound in the list, with its number as the key of
    /// the slots made in it.
    fn root_view_heap<'a>(&self) -> Option<(usize, &'a crate::descriptor::host::HostHeap)> {
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        heap.and_then(|h| Some((std::ptr::from_ref(h) as usize, h.host()?)))
    }

    /// The word the shader adds for the root SRV of root parameter `slot`
    /// (`VICTORY_GEOMETRY_VIEW`), its view made if the list has none yet. None
    /// if no slot could be had: the draw is dropped.
    fn root_srv_word(&mut self, compute: bool, slot: u8) -> Option<u32> {
        let address = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::View(address)) if address != 0 => address,
            _ => return Some(0),
        };
        // (Without a view heap [`Self::root_srv_table`] drops the draw.)
        let Some((heap, host)) = self.root_view_heap() else {
            return Some(0);
        };
        self.root_srv_slot(heap, host, Some(address), true).map(|s| s.2)
    }

    /// The dynamic slot that shows the root SRV at `address` in this list, made
    /// if the list has none yet, with the host copy it shows and the word its
    /// shader adds. `biased`: the program adds one, so one view of the whole
    /// copy serves every address it can ([`copy_view_word`]). None if no slot
    /// could be had.
    fn root_srv_slot(
        &mut self,
        heap: usize,
        host: &crate::descriptor::host::HostHeap,
        address: Option<u64>,
        biased: bool,
    ) -> Option<SrvSlot> {
        let key = root_srv_key(heap, address, biased);
        if let Some((index, shadow, word)) = self.root_srv_slots.get(&key) {
            return Some((*index, shadow.clone(), *word));
        }
        let shadow = address.and_then(|a| crate::shadow::find(a, 1).map(|s| (a, s)));
        if biased
            && let Some((a, s)) = &shadow
            && let Some(word) = copy_view_word(draw_buffer_offset(s, *a), s.left(*a))
        {
            let copy = (heap, COPY_VIEW | s.id());
            let index = match self.root_srv_slots.get(&copy) {
                Some(&(index, ..)) => index,
                None => {
                    let index = host.dynamic_waiting(1)?;
                    self.dynamic.push((heap, host.id(), index, 1));
                    // From the buffer's first byte to the copy's end, which is
                    // where a view at any of its addresses ends.
                    host.raw_at_sized(index, &s.buffer, Some(s.width()), 0, u64::from(word) + s.left(*a));
                    self.root_srv_slots.insert(copy, (index, Some(s.clone()), 0));
                    index
                }
            };
            let entry = (index, Some(s.clone()), word);
            self.root_srv_slots.insert(key, entry.clone());
            return Some(entry);
        }
        let index = host.dynamic_waiting(1)?;
        self.dynamic.push((heap, host.id(), index, 1));
        match &shadow {
            Some((a, s)) => {
                let offset = draw_buffer_offset(s, *a);
                if offset.is_multiple_of(16) {
                    host.raw_at_sized(index, &s.buffer, Some(s.width()), offset, s.left(*a));
                } else {
                    // Raw views start on 16 bytes; one from the
                    // aligned start would shift every read.
                    once!(
                        address = format_args!("{a:#x}"),
                        id = "E-GPU-DRAW-ROOT-SRV-16-BYTES",
                        "a root SRV not on 16 bytes reads zeros"
                    );
                    host.null_raw_at(index);
                }
            }
            None => host.null_raw_at(index),
        }
        let entry = (index, shadow.map(|(_, s)| s), 0);
        self.root_srv_slots.insert(key, entry.clone());
        Some(entry)
    }

    /// Binds a root SRV as a one-view table
    /// ([`crate::pipeline::host::bounded_root_srvs`]): a raw view of the
    /// title buffer's host copy from `address` to the copy's end, or a null
    /// view (no address, no host copy, or an address not on 16 bytes). One
    /// dynamic slot per address per list, or per host copy where the shader
    /// adds the address's place in it ([`Self::root_srv_slot`]), given back
    /// with the list's others. False if no slot could be had or no view heap
    /// is bound.
    fn root_srv_table(
        &mut self,
        list: &HostList,
        address: Option<u64>,
        param: u32,
        compute: bool,
        biased: bool,
    ) -> bool {
        let Some((heap, host)) = self.root_view_heap() else {
            once!(id = "E-GPU-DRAW-ROOT-SRV-WITHOUT-BOUND", "a root SRV without a bound view heap: the draw is dropped");
            return false;
        };
        let key = root_srv_key(heap, address, biased);
        // `VICTORY_ROOT_SRV_FAST` (off, live): a slot this list made already
        // is found without cloning and dropping the copy's `Arc` (two
        // atomics on a count all the threads share): the copy is brought up
        // to date through the reference the map holds. A biased slot is always
        // found so: [`Self::root_srv_word`] made it for this draw.
        if (biased || crate::toggled_off!("VICTORY_ROOT_SRV_FAST"))
            && let Some((index, shadow, _)) = self.root_srv_slots.get(&key)
        {
            if let (Some(a), Some(s)) = (address, shadow) {
                s.refresh(list, a, s.left(a));
            }
            let handle = host.gpu_handle(*index);
            if self.root_hit(compute, param, dedupe::TABLE, handle.ptr) {
                return true;
            }
            // SAFETY: an open list; the slot is in the bound view heap.
            unsafe {
                if compute {
                    list.list.SetComputeRootDescriptorTable(param, handle);
                    list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[1, param as u64], Some(1));
                } else {
                    list.list.SetGraphicsRootDescriptorTable(param, handle);
                    list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[0, param as u64], Some(1));
                }
            }
            return true;
        }
        let Some((index, shadow, _)) = self.root_srv_slot(heap, host, address, biased) else {
            return false;
        };
        // As for root descriptors (`root_view`): all that is left of the
        // buffer is brought up to date. The first 1 MiB only left what lay
        // past it stale (most mesh vertex streams reach further).
        if let Some((a, s)) = address.zip(shadow) {
            s.refresh(list, a, s.left(a));
        }
        let handle = host.gpu_handle(index);
        if self.root_hit(compute, param, dedupe::TABLE, handle.ptr) {
            return true;
        }
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe {
            if compute {
                list.list.SetComputeRootDescriptorTable(param, handle);
                list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[1, param as u64], Some(1));
            } else {
                list.list.SetGraphicsRootDescriptorTable(param, handle);
                list.workload_op(crate::host::workload_receipt::ROOT_TABLE, None, &[0, param as u64], Some(1));
            }
        }
        true
    }
}
