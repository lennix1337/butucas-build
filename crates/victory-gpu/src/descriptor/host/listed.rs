//! Views of a list as the thin list wrote them down (`Listed`, `ListViews`, `CopyBatch`): they are
//! made at the list's thread and kept while the list lives, then looked at again at the submission.
//! Runs on the list threads (`victory-list-*`); `views_gen` and `lists_hold` are read from the submit thread.
//! Must not hold the card's copy of a view past the list's retirement.
//! Neighbours: `mirror.rs`, `make_views.rs`, `list/thin.rs` (writes the words down).

use super::*;

/// Where the run of consecutive destination slots that starts at `entries[from]`
/// ends (the index past its last entry).
pub(super) fn run_end<T>(entries: &[(u32, T)], from: usize) -> usize {
    let first = entries[from].0;
    let mut end = from + 1;
    while end < entries.len() && entries[end].0 == first + (end - from) as u32 {
        end += 1;
    }
    end
}

/// Descriptor copies of a table gathered to be made as runs
/// ([`HostHeap::make_listed_with`], [`HostHeap::flush_copies`]): the slots
/// that show the view itself, and the raw twins, each `(destination slot,
/// source handle)` in the order they came. On the stack: a table is made on
/// one thread.
pub(crate) struct CopyBatch {
    main: [(u32, D3D12_CPU_DESCRIPTOR_HANDLE); Self::CAP],
    twins: [(u32, D3D12_CPU_DESCRIPTOR_HANDLE); Self::CAP],
    len: [usize; 2],
}

impl Default for CopyBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl CopyBatch {
    /// Most entries held before they are made (a run is made in one call, so
    /// this is also the longest).
    const CAP: usize = 64;

    pub(crate) fn new() -> CopyBatch {
        CopyBatch {
            main: [(0, D3D12_CPU_DESCRIPTOR_HANDLE::default()); Self::CAP],
            twins: [(0, D3D12_CPU_DESCRIPTOR_HANDLE::default()); Self::CAP],
            len: [0; 2],
        }
    }

    /// Nothing gathered (a batch kept between tables).
    pub(crate) fn clear(&mut self) {
        self.len = [0; 2];
    }

    fn push(&mut self, heap: &HostHeap, twin: bool, to: u32, from: D3D12_CPU_DESCRIPTOR_HANDLE) {
        let which = usize::from(twin);
        if self.len[which] == Self::CAP {
            self.make(heap, which);
        }
        let entries = if twin { &mut self.twins } else { &mut self.main };
        entries[self.len[which]] = (to, from);
        self.len[which] += 1;
    }

    fn make(&mut self, heap: &HostHeap, which: usize) {
        let entries = if which == 1 { &self.twins } else { &self.main };
        heap.copy_runs(&entries[..self.len[which]]);
        self.len[which] = 0;
    }

    fn flush(&mut self, heap: &HostHeap) {
        for which in 0..2 {
            if self.len[which] > 0 {
                self.make(heap, which);
            }
        }
    }
}

/// What is known of a record a list's tables hold, in that recording of the
/// list ([`HostHeap::make_listed`]).
#[derive(Clone, Copy)]
pub(crate) struct Listed {
    pub(crate) kind: Option<victory_shader::native::ResourceType>,
    pub(crate) texture: bool,
    /// Read at this epoch of the list ([`crate::host::HostList::epoch`]) with
    /// this depth target tested: up to date; and whether it is that target's.
    pub(crate) ready: (u64, usize, bool),
    /// The title's slot last noted for it, and whether the draw read it.
    pub(crate) tabled: Option<(u32, bool)>,
    /// Where the thread made its descriptor ([`Place`]).
    pub(crate) place: Place,
}

/// Where a thread's [`ListViews`] made the descriptor of a record: `views`
/// names the thread's heap as it stands (a number no other heap, and no
/// other state of the same heap, ever has; `ListViews::stamp`), `at` its slot
/// there (the twin's is the next), `stride_word` what `write_stride` gives a
/// slot that shows it. For `VICTORY_TABLE_REST` ([`HostHeap::listed_run_write`]).
#[derive(Clone, Copy, Default)]
pub(crate) struct Place {
    pub(crate) views: u64,
    pub(crate) at: u32,
    pub(crate) twin: bool,
    pub(crate) stride_word: u32,
    /// And the view's title address ([`entered_address`]).
    pub(crate) address: u64,
}

/// A slot (`k`th of a table) of a run of descriptors a list made from one thread's
/// [`ListViews`], for [`HostHeap::listed_run_write`].
#[derive(Clone, Copy)]
pub(crate) struct ListedSlot {
    pub(crate) k: u8,
    /// A view of a texture: the title's slot of the table that holds it is told
    /// (`texture_slot_tabled`, `mirror_after`) for each table that takes the slot.
    pub(crate) texture: bool,
    pub(crate) place: Place,
}

/// The resources a list's dynamic slots show, held once for the list in place of each slot
/// owning one (`VICTORY_LIST_HOLDS`, [`HostHeap::listed_write`]).
///
/// With `VICTORY_TABLE_LEAN` a resource is held once, by its pointer, however many views of
/// it the list's records make (the views of one big buffer are many): the clone is an atomic
/// add on a line every list thread touches, and the release when the list lets go another.
#[derive(Default)]
pub(crate) struct Holds {
    list: Vec<ID3D12Resource>,
    seen: std::collections::HashSet<usize, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
}

impl Holds {
    fn hold(&mut self, kept: &ID3D12Resource) {
        use windows::core::Interface;
        // (A pointer in `seen` is held by this list, so it names the same resource still.)
        if table_lean() && !self.seen.insert(kept.as_raw() as usize) {
            return;
        }
        self.list.push(kept.clone());
    }

    /// What the list held, to be let go; the list holds nothing after.
    pub(crate) fn take(&mut self) -> std::vec::Drain<'_, ID3D12Resource> {
        self.seen.clear();
        self.list.drain(..)
    }
}

/// A number no earlier call returned.
fn next_stamp() -> u64 {
    static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// A hash for the words of a record ([`ListViews::made`], asked 40,000 times a frame): the
/// bytes go in eight at a time, one multiply each. ([`crate::host::AddressHash`] takes a
/// byte at a time.) Nothing depends on the order a table iterates in.
#[derive(Default)]
pub(crate) struct WordsHash(u64);

impl WordsHash {
    fn fold(&mut self, x: u64) {
        let p = u128::from(self.0 ^ x) * 0x9E37_79B9_7F4A_7C15_u128;
        self.0 = p as u64 ^ (p >> 64) as u64;
    }
}

impl std::hash::Hasher for WordsHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            self.fold(u64::from_le_bytes(*c));
        }
        if !rest.is_empty() {
            let mut last = [0u8; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.fold(u64::from_le_bytes(last));
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.fold(n as u64);
    }
}

pub(super) struct ListView {
    pub(super) view: View,
    /// Its descriptor's slot in [`ListViews`]; its raw twin's is the next.
    pub(super) at: u32,
    pub(super) twin: bool,
    pub(super) stride_word: u32,
    pub(super) kept: Kept,
    /// Whether this recording's `holds` hold [`Self::kept`] already
    /// (`VICTORY_LIST_HOLDS`); the cache is cleared with the recording.
    held: std::cell::Cell<bool>,
    pub(super) listed: Listed,
    /// `VICTORY_VIEWS_PERSIST`: the recording `listed` and `held` are of; the
    /// copies mark and views-gone count the descriptor was made at; the last
    /// recording that used it; whether it may outlive its recording (a
    /// buffer shader view only, see [`lasts`]).
    rec: u64,
    mark: u64,
    gone: u64,
    used: u64,
    lasting: bool,
}

/// The descriptors a thread made for one recording of a list, by the record
/// they were made from, in a heap the card does not see.
///
/// The title's culling and lighting dispatches each bind a table of their own
/// that differs in one constant buffer, and the same thirty views beside it:
/// each was found, checked, made and brought up to date anew for every
/// dispatch, some 2,500 indirect dispatches in the one recording job the
/// frame waits for last (timeline waits-2: 24 of 65 ms). Here a list makes a
/// view once, as it makes a table once (`crate::draw::State::tables`), and
/// copies its descriptor.
pub(super) struct ListViews {
    pub(super) recording: u64,
    heap: ID3D12DescriptorHeap,
    step: usize,
    start: usize,
    pub(super) made: std::collections::HashMap<[u32; 3], ListView, std::hash::BuildHasherDefault<WordsHash>>,
    /// The next pair of slots never given out, and the pairs given back.
    /// Without `VICTORY_VIEWS_PERSIST` [`ListViews::reset`] gives them all
    /// back for each recording, so a pair is `2 * entries made`, as before.
    next: u32,
    free: Vec<u32>,
    /// `VICTORY_VIEWS_PERSIST`: the recording and the time (ms) of the last
    /// sweep.
    swept: (u64, u64),
    /// A number that is new whenever a slot of `heap` may be given to another
    /// record, or the heap is made ([`next_stamp`]): a descriptor named by it
    /// (`Place::views`) is where it was made while it stands.
    stamp: u64,
}

/// What [`ListViews::persisted`] found of a record.
pub(super) enum Persisted {
    /// Made, and good for this recording.
    Hit,
    /// Not made by this thread (or let go).
    Absent,
    /// Made, but not good any more: to be made again in its slots (the
    /// first of the pair).
    Stale(u32),
}

/// Whether the view of a record is made once and kept past its recording
/// (`VICTORY_VIEWS_PERSIST`): a shader view of a buffer, whose descriptor
/// depends on the view (named by the record, which a generation pins) and on
/// the host copy found for its bytes (`crate::shadow::copies_mark`). A
/// texture view depends on more (levels shown, the base level, residency)
/// that no mark tells, so it is made for each recording as before.
///
/// `VICTORY_TABLES_FAST` adds a shader view of a texture (`textures`): its
/// descriptor depends on the host copy of the texture (its identity, its first
/// level, the levels shown), and [`persist_stamp`] carries the count that moves
/// whenever one of those does.
fn lasts(view: &View, textures: bool) -> bool {
    match view {
        View::Shader(resource, _) => textures || crate::resource::buffer_bytes(*resource as crate::object::This).is_some(),
        View::Placed(false, resource, _) => resource[0] == 1,
        _ => false,
    }
}

/// Entries unused for this many recordings (the title's, all threads: some
/// 200 a frame) are let go, and with them the resources they show.
const PERSIST_AGE: u64 = 1024;
/// How many recordings between sweeps.
const PERSIST_SWEEP: u64 = 128;
/// A thread that had no recording for this long (ms) lets everything go.
const PERSIST_IDLE_MS: u64 = 1000;

impl ListViews {
    const SLOTS: u32 = 8192;

    /// A pair of slots (the view's and its raw twin's) for a new entry. With
    /// `VICTORY_VIEWS_PERSIST` a full heap first lets go of the entries no
    /// table of this recording shows.
    pub(super) fn alloc(&mut self, recording: u64) -> Option<u32> {
        if let Some(at) = self.free.pop() {
            return Some(at);
        }
        if self.next + 2 <= Self::SLOTS {
            self.next += 2;
            return Some(self.next - 2);
        }
        if views_persist() {
            self.retain_entries(|e| e.rec == recording);
            return self.free.pop();
        }
        None
    }

    pub(super) fn release(&mut self, at: u32) {
        self.free.push(at);
    }

    /// Everything of the recording before goes (the way without
    /// `VICTORY_VIEWS_PERSIST`).
    pub(super) fn reset(&mut self) {
        self.stamp = next_stamp();
        self.made.clear();
        self.next = 0;
        self.free.clear();
    }

    pub(super) fn drop_entry(&mut self, words: &[u32; 3]) {
        self.stamp = next_stamp();
        if let Some(old) = self.made.remove(words) {
            self.free.push(old.at);
        }
    }

    fn retain_entries(&mut self, keep: impl Fn(&ListView) -> bool) {
        self.stamp = next_stamp();
        let free = &mut self.free;
        self.made.retain(|_, e| {
            let keep = keep(e);
            if !keep {
                free.push(e.at);
            }
            keep
        });
    }

    /// At the start of a recording with `VICTORY_VIEWS_PERSIST`: entries not
    /// used for [`PERSIST_AGE`] recordings go (they hold the resources they
    /// show, which would otherwise outlive what the title lets go of), and
    /// all of them after [`PERSIST_IDLE_MS`] without a recording on this
    /// thread. Only entries of earlier recordings can go: a table's copies
    /// are gathered and flushed inside one recording, so nothing a copy
    /// still to be made names is touched.
    pub(super) fn sweep(&mut self, recording: u64) {
        let now = crate::host::coarse_ms();
        let idle = now.saturating_sub(self.swept.1) > PERSIST_IDLE_MS;
        if !idle && recording.saturating_sub(self.swept.0) < PERSIST_SWEEP {
            return;
        }
        self.swept = (recording, now);
        if idle {
            self.reset();
        } else {
            self.retain_entries(|e| e.lasting && recording.saturating_sub(e.used) <= PERSIST_AGE);
        }
    }

    /// The entry of `words` for `recording`, if one stands.
    ///
    /// An entry of this recording is as it was made. One of an earlier
    /// recording stands if it is `lasting` and nothing it was made from
    /// moved: no host copy was made, let go or replaced since (`mark`), and
    /// its record still names the view it did (`gone` moves when any record
    /// goes; then the record itself is looked at, far less than making the
    /// view). What is of a recording alone (what the list brought up to date,
    /// what the title's slot was told, whether the recording holds the
    /// resource) starts anew.
    ///
    /// The stamp is read once by the caller, before the look: a copy made
    /// after the read is met by the next call. The resource an entry shows
    /// is kept by the entry (`kept`), so a descriptor of a copy let go is a
    /// live resource still, and is remade the first time it is used after.
    pub(super) fn persisted(&mut self, words: &[u32; 3], recording: u64, (mark, gone): (u64, u64)) -> Persisted {
        let Some(e) = self.made.get_mut(words) else {
            return Persisted::Absent;
        };
        if e.rec == recording {
            view_tally(0);
            return Persisted::Hit;
        }
        let good = e.lasting && e.mark == mark && (e.gone == gone || super::super::view_at(words[1], words[2]).is_some());
        if !good {
            view_tally(2);
            return Persisted::Stale(e.at);
        }
        view_tally(1);
        e.gone = gone;
        e.rec = recording;
        e.used = recording;
        e.listed.ready = (0, 0, false);
        e.listed.tabled = None;
        e.held.set(false);
        Persisted::Hit
    }

    /// The entry for the record `words`, its descriptor (and twin) made in
    /// the pair of slots `at`; `None` if the record is no view that is kept
    /// (a constant buffer's bytes are copied for each draw) or the host
    /// cannot make it.
    pub(super) fn build(
        &self,
        words: &[u32; 3],
        at: u32,
        recording: u64,
        (mark, gone): (u64, u64),
        persist: bool,
        want_twin: bool,
    ) -> Option<ListView> {
        let view = super::super::view_at(words[1], words[2])?;
        if matches!(view, View::Constant(..)) || crate::bvh::structure_view(&view).is_some() {
            return None;
        }
        let twin = want_twin && twinned(&view);
        let kept = make_twinned(&view, self.slot(at), twin.then(|| self.slot(at + 1)), true, false)?;
        super::source_count::made(*words, &view);
        let stride_word = view_stride_word(&view);
        let listed = Listed {
            kind: crate::draw::view_kind(&view),
            texture: is_texture_view(&view),
            ready: (0, 0, false),
            tabled: None,
            place: Place { views: self.stamp, at, twin, stride_word, address: entered_address(&view) },
        };
        let lasting = persist && lasts(&view, tables_fast());
        Some(ListView {
            view,
            at,
            twin,
            stride_word,
            kept,
            held: std::cell::Cell::new(false),
            listed,
            rec: recording,
            mark,
            gone,
            used: recording,
            lasting,
        })
    }

    pub(super) fn new() -> Option<ListViews> {
        let host = host()?;
        // SAFETY: plain object creation.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: Self::SLOTS,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(ListViews { recording: 0, heap, step, start, made: Default::default(), next: 0, free: Vec::new(), swept: (0, 0), stamp: next_stamp() })
        }
    }

    pub(super) fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i < Self::SLOTS && !windows::core::Interface::as_raw(&self.heap).is_null());
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

thread_local! {
    pub(super) static LIST_VIEWS: std::cell::RefCell<Option<ListViews>> = const { std::cell::RefCell::new(None) };
}

/// The number that names this thread's [`ListViews`] as it stands for
/// `recording` ([`Place::views`]); 0 if it is not that recording's.
pub(crate) fn views_gen(recording: u64) -> u64 {
    LIST_VIEWS.with(|v| v.borrow().as_ref().filter(|v| v.recording == recording).map_or(0, |v| v.stamp))
}

/// `VICTORY_CARD_HELD=1` (off by default, read live with `VICTORY_AB`): a constant buffer view made over a chunk
/// of the list's card fills (`HostList::card_fill_at`, 10,000 a frame) does not make its slot own the chunk, as
/// the views over the list's scratch chunks already do (`VICTORY_CBV_FAST`). Owning costs, per slot, a lock of the
/// slot's state (a line last written by whichever thread had the slot a frame ago), a reference taken on the chunk,
/// and later a lock again and a release through the retire queue when the next table takes the slot
/// (`constant_made_with` and `listed_write` are 3 % of the list threads' samples in uswide-1203-1334, the owning
/// ones most). Lifetime: the list keeps the chunk (`HostList::keep` in `card_fill`) until it is reset, after
/// every submission of it has run, and a slot of a table the list took is read only while those run: the argument
/// of `constant_made_held`. Where the bytes are: the same, the card's own copy of the title's constants; only
/// the slot's bookkeeping in PC memory changes, and the descriptor written is the same, so the picture is the
/// same by construction.
pub(crate) fn card_held() -> bool {
    crate::toggled_off!("VICTORY_CARD_HELD")
}

/// Whether a list's dynamic slots do not own the resources they show
/// (`VICTORY_LIST_HOLDS`).
pub(crate) fn lists_hold() -> bool {
    list_holds()
}

/// The view the record `words` names, as this thread made it for `recording`.
pub(crate) fn listed_view(recording: u64, words: [u32; 3]) -> Option<View> {
    LIST_VIEWS.with(|views| {
        let views = views.borrow();
        let views = views.as_ref().filter(|v| v.recording == recording)?;
        views.made.get(&words).map(|m| m.view.clone())
    })
}

/// The exact retained descriptor of this normal listed-table construction.
pub(crate) fn decal_listed_raw(recording: u64, words: [u32; 3], input: crate::draw::decal_capture::Input) -> Option<crate::draw::decal_capture::Input> {
    LIST_VIEWS.with(|views| {
        let views = views.borrow();
        let made = views.as_ref().filter(|v| v.recording == recording)?.made.get(&words)?;
        decal_raw_input(&made.view, made.kept.as_ref()?, input)
    })
}

/// Notes what is known of the record `words` in `recording`.
pub(crate) fn note_listed(recording: u64, words: [u32; 3], listed: Listed) {
    LIST_VIEWS.with(|views| {
        if let Some(views) = views.borrow_mut().as_mut().filter(|v| v.recording == recording)
            && let Some(made) = views.made.get_mut(&words)
        {
            made.listed = listed;
        }
    });
}

/// Whether what a thread made of the views of one recording stands for the
/// ones after it (checked, see [`ListViews::persisted`]);
/// `VICTORY_VIEWS_PERSIST=1`, live, off by default. Off, each recording makes
/// its views again, as before. A flip is safe at any time: what was made with
/// it on is let go when the next recording meets it off, and what was made
/// with it off is an entry that is not `lasting`, made again by the first
/// recording that uses it after.
pub(crate) fn views_persist() -> bool {
    crate::toggled_off!("VICTORY_VIEWS_PERSIST") || tables_fast()
}

/// `VICTORY_TABLES_FAST=1` (off by default, read live with `VICTORY_AB`): the
/// list threads make less of what the tables of a list hold.
///
/// 1. [`views_persist`] is on, and a shader view of a texture lasts too (see
///    [`lasts`]): the 15 % of the list threads' time that `ListViews::build`
///    took, for views a thread had made for the recording before. The
///    descriptor of a texture view stands while no host copy of any texture
///    was made, replaced or let go, no level was given to a texture made
///    without memory, no host copy of a buffer changed, and no record went
///    ([`persist_stamp`]); what is of the recording alone (what the list
///    brought up to date, what the slot was told, the hold) starts anew for
///    each recording ([`ListViews::persisted`]), so every draw still brings
///    its texture up to date (`crate::draw::readable`) and holds it.
/// 2. A recording handed to the translating threads wakes one only if one is
///    waiting (`VICTORY_THIN_WAKE_IDLE`'s rule, see `list/thin.rs`).
///
/// A flip is safe at any time: an entry made under the other setting has a
/// stamp that does not match (the texture count is part of it only with this
/// on) and is made again by its first use.
pub(crate) fn tables_fast() -> bool {
    crate::toggled_off!("VICTORY_TABLES_FAST")
}

/// What a persisted entry was made at (`mark`, `gone`): the host copies of
/// buffers made or let go, plus, with [`tables_fast`], the host textures made,
/// replaced or let go and the levels shown (both only grow, so the sum moves
/// when either does), and the records gone.
pub(super) fn persist_stamp() -> (u64, u64) {
    let textures = if tables_fast() { crate::resource::host_textures_changed() } else { 0 };
    (crate::shadow::copies_mark().wrapping_add(textures), crate::descriptor::views_gone())
}

/// Whether a list makes a view its tables hold once (`VICTORY_LIST_VIEWS=0`:
/// for every table).
pub(crate) fn list_views() -> bool {
    crate::toggled!("VICTORY_LIST_VIEWS")
}

impl HostHeap {
    /// Makes slot `index` (a dynamic one) the view the record `words` names,
    /// from this thread's descriptor of it if the recording `recording` has
    /// made one, else as [`HostHeap::make_at`] does, and keeps that
    /// ([`ListViews`]). What is known of the record in this recording;
    /// `None` (the slot is not made): not a view kept so.
    #[cfg(test)]
    pub(crate) fn make_listed(&self, recording: u64, words: [u32; 3], index: u32) -> Option<Listed> {
        self.make_listed_with_view(recording, words, index, None, None, true, 0, 0).map(|(l, _)| l)
    }

    /// [`HostHeap::make_listed_with`], also returning a clone of `made.view` when
    /// `!(want_srv_ready && listed.ready.0 == epoch && listed.ready.1 == tested)` so the
    /// caller avoids a second `LIST_VIEWS` TLS borrow and `HashMap` lookup in `listed_view`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn make_listed_with_view(
        &self,
        recording: u64,
        words: [u32; 3],
        index: u32,
        batch: Option<&mut CopyBatch>,
        holds: Option<&mut Holds>,
        want_srv_ready: bool,
        epoch: u64,
        tested: usize,
    ) -> Option<(Listed, Option<View>)> {
        if self.sampler || index < self.count {
            return None;
        }
        LIST_VIEWS.with(|views| {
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
            let view_for = |made: &ListView, listed: &Listed| -> Option<View> {
                if want_srv_ready && listed.ready.0 == epoch && listed.ready.1 == tested {
                    None
                } else {
                    Some(made.view.clone())
                }
            };
            if persist {
                let stamp = persist_stamp();
                match views.persisted(&words, recording, stamp) {
                    Persisted::Hit => {}
                    Persisted::Stale(at) => {
                        let Some(made) = views.build(&words, at, recording, stamp, true, want_twin) else {
                            views.drop_entry(&words);
                            return None;
                        };
                        views.made.insert(words, made);
                    }
                    Persisted::Absent => {
                        view_tally(3);
                        let at = views.alloc(recording)?;
                        let Some(made) = views.build(&words, at, recording, stamp, true, want_twin) else {
                            views.release(at);
                            return None;
                        };
                        views.made.insert(words, made);
                    }
                }
                let made = &views.made[&words];
                let listed = self.listed_write(views, made, index, batch, holds);
                return Some((listed, view_for(made, &listed)));
            }
            if let Some(made) = views.made.get(&words) {
                view_tally(0);
                let listed = self.listed_write(views, made, index, batch, holds);
                return Some((listed, view_for(made, &listed)));
            }
            view_tally(3);
            let at = views.alloc(recording)?;
            let Some(made) = views.build(&words, at, recording, (0, 0), false, want_twin) else {
                views.release(at);
                return None;
            };
            let listed = self.listed_write(views, &made, index, batch, holds);
            let view = view_for(&made, &listed);
            views.made.insert(words, made);
            Some((listed, view))
        })
    }

    /// The writes of [`HostHeap::make_listed_with`] for a record this thread
    /// has made for the recording: the descriptor copy, the raw twin, the
    /// stride, and what the slot owns.
    ///
    /// `VICTORY_LIST_HOLDS` (live): a dynamic slot written here does not own
    /// the resource it shows. Today each of them swaps it into its slot
    /// (a lock, an AddRef and a Release of a resource all list threads share,
    /// and a `retire_resource` under a global lock, for each of the 14,000
    /// tables' slots a frame). With the switch the recording's own `holds`
    /// keep it, once for each distinct record of the recording.
    ///
    /// Lifetime: the slot is one of the dynamic slots of a table the list
    /// took (`State::dynamic`), exclusively this list's until
    /// `State::tables_done` gives them back, and a shader reads it only
    /// while the list's submission runs. `holds` is that same `State`'s and
    /// is let go in `tables_done` after the slots are given back (or when
    /// the `State` goes), through the retire queue, so a submission that
    /// still reads the resource finishes first. The hold is therefore alive
    /// for as long as the slot can be read through this list, and a
    /// resource is held before the slot's descriptor is read by anything.
    /// A free slot shows nothing in `kept`, so the sweep
    /// (`let_go_free_slots`) skips it: the resource stays until the list
    /// lets it go, the end of the very window the slot was taken for.
    /// A list the title runs again after `tables_done` reads slots others
    /// may have taken (see there); holds do not change that.
    ///
    /// A slot that owns something from before (made with the switch off, or
    /// by another path) is emptied the ordinary way (`keep_ref(None)`: the
    /// old resource goes through the retire queue), so it is never left
    /// holding what the list now holds, and never loses it early. Only
    /// diagnostics and the sweep look at what a dynamic slot holds (the
    /// per-descriptor check, `kept_present`, is for title slots).
    fn listed_write(
        &self,
        views: &ListViews,
        made: &ListView,
        index: u32,
        mut batch: Option<&mut CopyBatch>,
        holds: Option<&mut Holds>,
    ) -> Listed {
        let twins = self.twins.get(index as usize).is_some();
        match batch.as_deref_mut() {
            Some(batch) => batch.push(self, false, index, views.slot(made.at)),
            None => self.copy_from(index, views.slot(made.at)),
        }
        if made.twin && twins {
            match batch {
                Some(batch) => batch.push(self, true, self.raw + index, views.slot(made.at + 1)),
                None => self.copy_from(self.raw + index, views.slot(made.at + 1)),
            }
            self.twins[index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.clear_twin(index);
        }
        self.write_stride(index, made.stride_word, made.listed.place.address);
        match holds {
            Some(holds) if list_holds() && index >= self.count => {
                if self.dynamic_owns(index) {
                    self.keep_ref(index, None);
                }
                if !made.held.get()
                    && let Some(kept) = &made.kept
                {
                    holds.hold(kept);
                    made.held.set(true);
                }
            }
            _ => {
                if descriptor_fast() || crate::host::retire_batch() {
                    // (The same resource again: not cloned, not let go; `VICTORY_RETIRE_BATCH` too, which does not take the clone the owned `keep` makes first.)
                    self.keep_ref(index, made.kept.as_ref());
                } else {
                    self.keep(index, made.kept.clone());
                }
            }
        }
        made.listed
    }

    /// `VICTORY_TABLE_REST`: the slots `first + k` of a table are made as
    /// [`HostHeap::make_listed_with`] with `VICTORY_LIST_HOLDS` on made the
    /// same records in another table of this list before, from the
    /// descriptors this thread made then, with no look at the records: the
    /// descriptor copy (gathered in `batch` if there is one), the raw twin,
    /// the stride, and the slot's own resource let go. False, nothing
    /// written, if this is not the thread and the state of its [`ListViews`]
    /// the run was taken from (`views`), or `first` is not a dynamic slot;
    /// the caller then makes the slots one by one.
    ///
    /// The resource each slot shows is held by the list already: the run was
    /// taken from slots `make_listed_with` wrote with holds on, which kept it
    /// for the list, once for each record.
    pub(crate) fn listed_run_write(
        &self,
        recording: u64,
        views: u64,
        run: &[ListedSlot],
        first: u32,
        mut batch: Option<&mut CopyBatch>,
    ) -> bool {
        if self.sampler || first < self.count {
            return false;
        }
        LIST_VIEWS.with(|v| {
            let v = v.borrow();
            let Some(v) = v.as_ref().filter(|v| v.recording == recording && v.stamp == views) else {
                return false;
            };
            for s in run {
                let index = first + u32::from(s.k);
                let twins = self.twins.get(index as usize).is_some();
                match batch.as_deref_mut() {
                    Some(batch) => batch.push(self, false, index, v.slot(s.place.at)),
                    None => self.copy_from(index, v.slot(s.place.at)),
                }
                if s.place.twin && twins {
                    match batch.as_deref_mut() {
                        Some(batch) => batch.push(self, true, self.raw + index, v.slot(s.place.at + 1)),
                        None => self.copy_from(self.raw + index, v.slot(s.place.at + 1)),
                    }
                    self.twins[index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
                } else {
                    self.clear_twin(index);
                }
                self.write_stride(index, s.place.stride_word, s.place.address);
                if self.dynamic_owns(index) {
                    self.keep_ref(index, None);
                }
            }
            true
        })
    }

    /// As [`HostHeap::copy_to`], from the slot `from`, which the card does not
    /// see.
    pub(super) fn copy_from(&self, to: u32, from: D3D12_CPU_DESCRIPTOR_HANDLE) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        let Some(host) = host() else { return };
        // SAFETY: a slot of our heap, and one of this thread's heap.
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        self.rt_overwritten(to);
    }

    /// Copies up to 32 scattered `(to, from)` single-descriptor pairs into this heap in one
    /// `ID3D12Device::CopyDescriptors` call (`VICTORY_DIRECT_COPY_BATCH=1`).
    pub(super) fn copy_scattered(&self, dst_slots: &[u32], srcs: &[D3D12_CPU_DESCRIPTOR_HANDLE]) {
        debug_assert_eq!(dst_slots.len(), srcs.len());
        let n = dst_slots.len();
        if n == 0 {
            return;
        }
        if n == 1 {
            self.copy_from(dst_slots[0], srcs[0]);
            return;
        }
        #[cfg(feature = "diagnostics")]
        {
            let now = crate::host::coarse_ms() as u32;
            for &to in dst_slots {
                if let Some(written) = self.written.get(to as usize) {
                    written.store(now, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        let Some(host) = host() else { return };
        let mut dsts = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 32];
        for (k, &to) in dst_slots.iter().enumerate() {
            dsts[k] = self.cpu(to);
        }
        let count = n as u32;
        // SAFETY: `count` valid single-slot destination handles in our heap and `count` valid
        // single-slot source handles in this thread's non-shader-visible staging heap; `None`
        // range sizes mean each range has size 1.
        unsafe {
            host.device.CopyDescriptors(
                count,
                dsts.as_ptr(),
                None,
                count,
                srcs.as_ptr(),
                None,
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            );
        }
        for &to in dst_slots { self.rt_overwritten(to); }
    }

    /// The copies gathered in `batch`, made: one `CopyDescriptors` for each
    /// run of consecutive destination slots (a single slot as
    /// [`HostHeap::copy_from`] would).
    pub(crate) fn flush_copies(&self, batch: &mut CopyBatch) {
        batch.flush(self);
    }

    /// Copies `entries` (destination slot, source handle in a heap the card
    /// does not see), one call for each run of consecutive destinations.
    fn copy_runs(&self, entries: &[(u32, D3D12_CPU_DESCRIPTOR_HANDLE)]) {
        let Some(host) = host() else { return };
        #[cfg(feature = "diagnostics")]
        for &(to, _) in entries {
            if let Some(written) = self.written.get(to as usize) {
                written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let mut i = 0;
        while i < entries.len() {
            let first = entries[i].0;
            let end = run_end(entries, i);
            let run = end - i;
            if run == 1 {
                // SAFETY: a slot of our heap, and one of this thread's heap.
                unsafe {
                    host.device.CopyDescriptorsSimple(1, self.cpu(first), entries[i].1, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                };
            } else {
                let mut sources = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); CopyBatch::CAP];
                for (k, &(_, from)) in entries[i..end].iter().enumerate() {
                    sources[k] = from;
                }
                let (to, count) = (self.cpu(first), run as u32);
                // SAFETY: `count` consecutive slots of our heap from `to`, and
                // `count` valid handles (a size of one each) in this thread's
                // heap that the card does not see.
                unsafe {
                    host.device.CopyDescriptors(
                        1,
                        &to,
                        Some(&count),
                        count,
                        sources.as_ptr(),
                        None,
                        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    )
                };
            }
            // CopyBatch is exclusively for dynamic slots and their twins.
            debug_assert!(entries[i..end].iter().all(|&(to, _)| to >= self.count));
            i = end;
        }
    }
}
