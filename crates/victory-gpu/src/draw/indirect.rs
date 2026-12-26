//! Indirect draws and dispatches: naming the argument buffers, the proof that a record was not
//! written since (`proved_*`), clamping records in windows and batches, and the command signatures.
//! Runs on the list threads (`victory-list-*`).
//! Must not trust a record the title wrote after the clamp; arguments are looked at again at the submission.
//! Neighbours: `crate::indirect`, `dispatch.rs`, `calls.rs`.

use super::*;

/// A run of indirect records clamped in one pass ([`windows`]): the host
/// copy they came from (its number), their kind and stride, the offset of
/// the first in that copy, how many, and the list's scratch buffer that
/// holds them clamped, record `i` at `i * step`.
#[derive(Clone)]
pub(super) struct Window {
    copy: u64,
    kind: u32,
    stride: u32,
    /// How far apart the records are in the copy, and in the scratch
    /// buffer: what the title walks them by ([`windows`]).
    step: u32,
    base: u64,
    records: u32,
    scratch: ID3D12Resource,
}

/// The most records clamped in one pass ([`windows`]).
const WINDOW_MOST: u64 = 64;

/// Whether indirect draws that read record after record of one argument
/// buffer are clamped a window at a time (`VICTORY_INDIRECT_WINDOW=1`; off
/// by default).
///
/// The title issues its mesh draws one record per call, each from the next
/// slot of the same argument buffer: 3,460 a frame in gameplay, and before
/// each our clamp ran as a compute dispatch of its own between two waits,
/// so the card went from drawing to compute and back for every record. In
/// the timing run of the lit scene (run 79) a shadow draw of next to
/// nothing cost 14-16 microseconds, 4,126 records a frame.
///
/// With the switch, when a draw asks for a record a short step after the
/// one drawn before, the clamp takes that record and the ones that step
/// apart after it (16, then twice as many each time, [`WINDOW_MOST`] at
/// most, never past the buffer) into
/// the list's scratch buffer in one pass, and the draws that follow read
/// their record there with no pass of ours and no barrier (the scratch
/// buffer stays readable as arguments until the next clamp), until one of
/// these: a compute
/// dispatch, a direct draw, an indirect call with a count buffer or more
/// than one record, a draw whose shaders can store to buffers, a record
/// outside the window, another host list.
///
/// The step is the one the title is seen to take, not the stride its
/// command signature names: it draws one record a call, for which the
/// stride means nothing, and the title names 12 bytes (the three
/// words of a mesh dispatch) for records it keeps 32 bytes apart (2,173 of
/// a frame's 3,349 mesh records in run 87's listed frame; 283 are 16
/// apart, which ends a window). Walked by the named stride the window
/// never opened: run 87, with the switch, still clamped 5,068 records a
/// frame one at a time.
///
/// What it costs the guard against garbage records: nothing against a
/// hang (every record is bounded as before and charged to the list's
/// budget as before), but the budget is charged when a window is clamped,
/// so also for records of the window's tail that are never drawn. Those
/// hold garbage in this title (slots of all ones: run 93 spent lists'
/// budgets on them and emptied the draws after), so in a window a record
/// that asks for more than can run is left empty and charges nothing
/// (`crate::indirect::bound_ahead`); a tail record that looks real is
/// charged what it asks, a few thousand of 2^27. And arguments the title's CPU side changes are seen as
/// before, at the next submission.
fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_WINDOW").is_some_and(|v| v == "1"))
}

/// Whether indirect executions of one record are clamped in batches
/// (`crate::indirect::batch`; `VICTORY_INDIRECT_BATCH=0`: each on its own,
/// or in windows ([`windows`])).
///
/// A frame of gameplay has 4,809 indirect executions (a capture: 3,523 mesh
/// draws, 948 dispatches, 338 draws), and with the windows still 2,355
/// clamps: each a dispatch between two full waits, with the scratch buffer
/// moved twice. The replayed frame's 84.6 ms are 75.3 ms with the clamps in
/// 133 passes, and 77.7 ms in the 980 of this.
///
/// A batch is opened by the first execution after a point where arguments
/// may have changed, and all executions up to the next such point read
/// theirs from it, each exactly the record it asks for (windows guess which
/// are next, and clamp what they do not know). Arguments in buffers change
/// by dispatches and by draws whose shaders store to buffers; those end the
/// batch, so the record an execution reads is clamped after all that was
/// recorded before it, and the pass waits for all of it, exactly as the
/// clamp of its own did. Between two executions of a batch is no wait of
/// ours: there is nothing between them to wait for but draws that store to
/// no buffer, and executions that read the title's record where it lies
/// under the title's own wait ([`batch_kept`]).
///
/// `VICTORY_INDIRECT_BATCH=2`: a dispatch does not end the batch before the
/// title waits for it (a barrier, or a pipeline sync) or draws: what a
/// dispatch writes is not there for a later command without a wait, and
/// dispatches the title runs side by side (its tile classes, up to 92 at a
/// time) are not held up by waits of ours. Off: whether the title has ways
/// to wait that do not pass through its lists' methods is not known.
pub(super) fn batches() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_INDIRECT_BATCH").as_deref() {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    })
}

/// Whether an open batch ([`batches`]) stays open behind an execution that reads the title's record where it lies with
/// the title's own wait (`VICTORY_CLAMP_PROVED`, `VICTORY_CLAMP_GONE`; on unless `VICTORY_INDIRECT_BATCH_KEEP=0`).
/// That execution writes nothing and records nothing of ours, so what a later execution of the batch reads is what it
/// read before: everything that ends a batch still does (a draw or a copy that writes buffers, at once; a dispatch or
/// an indirect dispatch, at the title's next wait or draw).
///
/// Before, each such execution ended the batch, and the next clamped one recorded a pass of its own between two
/// changes of state of the scratch buffer. In the recorded turning frame with rays (24/12, replay, RTX 4070 SUPER) 46
/// of a title frame's 132 passes stood there, all 132 together reading 0.53 ms of the card with a stamp a command.
fn batch_kept() -> bool {
    crate::toggled!("VICTORY_INDIRECT_BATCH_KEEP")
}

/// One of the list's own scratch buffers, lent: no reference of its own, so none is counted.
pub(super) type Lent = std::mem::ManuallyDrop<ID3D12Resource>;

/// `buffer` lent to the execution being recorded. Only for a buffer the host list holds from its
/// making for as long as it records (`HostList::batch_place`, `HostList::indirect_scratch`): a
/// reference taken and let go at every clamped execution is two locked writes and two calls
/// through the driver, 4.9 % of the list threads' running samples in the list bench.
fn lent(buffer: &ID3D12Resource) -> Lent {
    // SAFETY: a copy of the interface's pointer that is never released; the list's reference
    // keeps the object while the copy is used.
    std::mem::ManuallyDrop::new(unsafe { std::mem::transmute_copy(buffer) })
}

/// The records clamped by the pass opened last ([`batches`]).
pub(super) struct Batch {
    table: crate::indirect::batch::Table,
    scratch: ID3D12Resource,
    /// Dispatches since, which may have written arguments
    /// (`VICTORY_INDIRECT_BATCH=2`).
    wrote: bool,
}

/// The host copies arguments were read from last: what a batch opens with,
/// as the executions after the first may read theirs from another one.
static ARGUMENT_COPIES: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`ARGUMENT_COPIES`] that live, and `first` put in front of them.
fn argument_copies(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = ARGUMENT_COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> = copies.iter().filter_map(std::sync::Weak::upgrade).filter(|s| s.id() != first.id()).collect();
    *copies = std::iter::once(first)
        .chain(&live)
        .take(crate::indirect::batch::SOURCES)
        .map(std::sync::Arc::downgrade)
        .collect();
    live.iter().map(|s| (s.id(), s.buffer.clone())).collect()
}

thread_local! {
    /// Why the last indirect execution of this thread did not run on the
    /// host (`State::execute_indirect`), for the line that names the first of
    /// each signature.
    static INDIRECT_WHY: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Clears the reason of a drop before an indirect execution is tried.
pub(crate) fn indirect_why_clear() {
    INDIRECT_WHY.with(|c| c.set(""));
}

/// The reason the last indirect execution of this thread was dropped ("" when
/// it never reached the host's checks).
pub(crate) fn indirect_why() -> &'static str {
    INDIRECT_WHY.with(|c| c.get())
}

/// Before something is recorded into `list` for an indirect execution (a
/// clamp pass, a binding): the execution held back is recorded first, and
/// the list's run is no longer one the next execution can join without
/// binding again ([`crate::indirect::merge`]).
fn unsettle_indirect(list: &HostList) {
    list.flush_indirect();
    if let Some((run, _)) = list.indirect_run().as_mut() {
        run.settled = false;
    }
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
pub(super) fn host_signature(kind: u32, stride: u32) -> Option<std::borrow::Cow<'static, ID3D12CommandSignature>> {
    host_signature_with(kind, stride, draw_bind_lean())
}

pub(super) fn host_signature_with(kind: u32, stride: u32, lean: bool) -> Option<std::borrow::Cow<'static, ID3D12CommandSignature>> {
    use std::borrow::Cow;
    // The four one-argument kinds, up to the maximum stride of a joined
    // window. Fixed process-wide storage, no allocation per recording thread.
    static FAST: [[std::sync::OnceLock<ID3D12CommandSignature>; 64]; 4] =
        [const { [const { std::sync::OnceLock::new() }; 64] }; 4];
    if lean && let Some((kind_index, stride_index)) = fast_signature_slot(kind, stride) {
        let cell = &FAST[kind_index][stride_index];
        if let Some(s) = cell.get() {
            return Some(Cow::Borrowed(s));
        }
        // The old cache still serializes creation. Never cache a failure.
        let signature = host_signature_made(kind, stride)?;
        return Some(Cow::Borrowed(cell.get_or_init(|| signature)));
    }
    host_signature_made(kind, stride).map(Cow::Owned)
}

pub(super) fn fast_signature_slot(kind: u32, stride: u32) -> Option<(usize, usize)> {
    let kind = match kind {
        0..=2 => kind as usize,
        10 => 3,
        _ => return None,
    };
    if stride == 0 || stride > 256 || !stride.is_multiple_of(4) {
        return None;
    }
    Some((kind, (stride / 4 - 1) as usize))
}

fn host_signature_made(kind: u32, stride: u32) -> Option<ID3D12CommandSignature> {
    static MADE: std::sync::Mutex<Vec<((u32, u32), ID3D12CommandSignature)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.clone());
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, id = "E-GPU-DRAW-HOST-COMMAND-SIGNATURE-REFUSED", "host command signature refused");
        return None;
    }
    let signature = signature?;
    made.push(((kind, stride), signature.clone()));
    Some(signature)
}

impl State {
    /// Shaders that can write buffers were recorded: arguments may be others
    /// from here on.
    pub(super) fn buffers_written(&mut self) {
        self.straight = None;
        self.proved_written();
        match &mut self.batch {
            Some(batch) if batches() == 2 => batch.wrote = true,
            batch => *batch = None,
        }
    }

    /// A draw with the pipeline `p` was recorded: it ends a batch from
    /// before dispatches, and its own buffer stores end the current one.
    pub(super) fn drew(&mut self, p: Option<&HostPipeline>) {
        self.synced();
        if p.is_none_or(|p| p.stages.iter().any(|stage| stage.translated().stores)) {
            self.batch = None;
            self.straight = None;
            self.proved_written();
        }
    }

    /// A copy into title memory `[address, address + len)` was recorded: what
    /// was clamped of it ahead is clamped anew, and of the copies noted as
    /// made visible to indirect reads (`VICTORY_CLAMP_GONE`) only the one
    /// copied into is forgotten.
    pub(crate) fn copied_into(&mut self, address: u64, len: u64) {
        self.window = None;
        self.batch = None;
        self.straight = None;
        // A note by range ends where something is copied into it.
        let end = address.saturating_add(len.max(1));
        self.proved.retain(|&(from, to, _)| to <= address || end <= from);
        self.named_ranges.retain(|&(from, to)| to <= address || end <= from);
        if self.named.is_empty() {
            return;
        }
        match crate::shadow::find_any(address, len.max(1)) {
            Some(copy) if self.named.remove(&copy.id()) => {
                self.cleared.insert(copy.id());
            }
            Some(_) => {}
            // Not told which: all are forgotten.
            None => self.cleared.extend(self.named.drain()),
        }
    }

    /// A barrier of the title's on the copy `id` was recorded as a buffer
    /// barrier: it is now (`indirect`) or no longer visible to indirect reads
    /// without a barrier of ours (`VICTORY_CLAMP_GONE`).
    pub(crate) fn name_indirect(&mut self, list: &HostList, id: u64, indirect: bool) {
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.named_ranges.clear();
        }
        if indirect {
            self.named.insert(id);
            self.cleared.remove(&id);
            crate::indirect::straight::ever_named(id, true);
        } else if self.named.remove(&id) {
            self.cleared.insert(id);
        }
    }

    /// A barrier of the title's on the title buffer `[from, to)`, which no single host copy covers, was
    /// made one global barrier for the front end: it is now (`indirect`) or no longer visible to indirect
    /// reads for the records that lie in it (`VICTORY_CLAMP_RANGE`).
    pub(crate) fn name_range(&mut self, list: &HostList, from: u64, to: u64, indirect: bool) {
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.named_ranges.clear();
            self.global_named = false;
        }
        if indirect {
            if !self.named_ranges.iter().any(|&(f, t)| f <= from && to <= t) {
                self.named_ranges.push((from, to));
            }
            crate::indirect::straight::ever_range(from, to, true);
        } else {
            self.named_ranges.retain(|&(f, t)| t <= from || to <= f);
        }
    }

    /// Whether the copy `id` was made visible to indirect reads by a barrier
    /// of the title's earlier in this list ([`State::name_indirect`]), or
    /// the `len` bytes at the title address `at` lie in a range one made
    /// visible ([`State::name_range`]).
    /// If not, why (`indirect::straight::NEVER` and the others).
    fn indirect_named(&mut self, list: &HostList, id: u64, at: u64, len: u64) -> Option<usize> {
        use crate::indirect::straight::{CLEARED, NEVER, OTHER_LIST};
        if crate::indirect::straight::proved() {
            return self.proved_named(list, at, len);
        }
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.cleared.clear();
            self.named_ranges.clear();
            self.global_named = false;
        }
        if self.named.contains(&id) {
            None
        } else if crate::indirect::straight::range_on() && {
            let to = at.saturating_add(len.max(1));
            self.named_ranges.iter().any(|&(f, t)| f <= at && to <= t)
        } {
            crate::indirect::straight::ranged();
            None
        } else if self.cleared.contains(&id) {
            Some(CLEARED)
        } else if crate::indirect::straight::carry()
            && (crate::indirect::straight::ever_named(id, false)
                || (crate::indirect::straight::range_on()
                    && crate::indirect::straight::ever_range(at, at.saturating_add(len.max(1)), false)))
        {
            // The title names this copy for indirect reads somewhere (another
            // list, an earlier frame): where it wrote it by a shader, a barrier
            // of its own sits between the write and the read in the queue's
            // order, and was made a barrier that publishes (`list::gone_words`);
            // a write in an earlier submission was finished and flushed by
            // its ExecuteCommandLists (D3D12EnhancedBarriers.md: "D3D12
            // requires a full finish and flush of all GPU work at
            // ExecuteCommandLists completion"). Not for a list of the compute
            // queue, whose order with the direct queue's is by fences.
            if list.engine == crate::host::two_queues::Engine::Direct {
                crate::indirect::straight::carried();
                None
            } else {
                Some(OTHER_LIST)
            }
        } else {
            if self.global_named {
                crate::indirect::straight::after_global();
            }
            Some(NEVER)
        }
    }

    /// Called at every use of the notes of `VICTORY_CLAMP_PROVED`: a host list that is new (or reset) starts with none.
    fn proved_sync(&mut self, list: &HostList) {
        if list.first_use(usize::MAX - 0x7c) {
            self.proved.clear();
            self.proved_ended.clear();
        }
    }

    /// A barrier of the title's on the title buffer `[from, to)` (whole: the title's barriers have offset 0 and the
    /// size of all) was recorded. `how` is `Some(false)` if it publishes to the front end and leaves the buffer
    /// readable only, `Some(true)` if it publishes and leaves it writable too, `None` if it does not publish.
    /// Every barrier ends the notes it overlaps: leaving a state is how the title opens a write, and an overlap is
    /// how another buffer writes the same bytes. Then it makes its own.
    pub(crate) fn proved_barrier(&mut self, list: &HostList, from: u64, to: u64, how: Option<bool>) {
        self.proved_sync(list);
        self.proved.retain(|&(f, t, _)| t <= from || to <= f);
        self.proved_ended.retain(|&(f, t)| t <= from || to <= f);
        if let Some(volatile) = how {
            self.proved.push((from, to, volatile));
        }
    }

    /// Every note of this list ends (a barrier of the title's whose buffer is not known, or a call not read).
    pub(crate) fn proved_forget_all(&mut self, list: &HostList) {
        self.proved_sync(list);
        self.proved.clear();
        self.proved_ended.clear();
    }

    /// A shader may write buffers from here (a dispatch, a draw that stores, an indirect execution): the notes of
    /// buffers the title left writable end.
    pub(super) fn proved_written(&mut self) {
        if self.proved.iter().any(|r| r.2) {
            for &(from, to, volatile) in &self.proved {
                if volatile && self.proved_ended.len() < 64 {
                    self.proved_ended.push((from, to));
                }
            }
            self.proved.retain(|r| !r.2);
        }
    }

    /// [`State::indirect_named`] with `VICTORY_CLAMP_PROVED`: the record `[at, at + len)` is read where it lies if a
    /// note of this list covers it.
    fn proved_named(&mut self, list: &HostList, at: u64, len: u64) -> Option<usize> {
        use crate::indirect::straight::{CLEARED, NEVER};
        self.proved_sync(list);
        let to = at.saturating_add(len.max(1));
        if let Some(&(_, _, volatile)) = self.proved.iter().find(|&&(f, t, _)| f <= at && to <= t) {
            crate::indirect::straight::proved_candidate(volatile);
            return None;
        }
        if self.proved_ended.iter().any(|&(f, t)| f <= at && to <= t) {
            return Some(CLEARED);
        }
        Some(NEVER)
    }

    /// A global group of the title's names indirect reads in this list (counted: [`crate::indirect::straight::after_global`]).
    pub(crate) fn name_global(&mut self, list: &HostList) {
        if list.first_use(usize::MAX - 0x7a) {
            self.named.clear();
            self.named_ranges.clear();
        }
        self.global_named = true;
    }

    /// Earlier writes cross a wait or draw boundary: arguments from before
    /// those writes must not be reused after it.
    pub(crate) fn synced(&mut self) {
        if self.batch.as_ref().is_some_and(|b| b.wrote) {
            self.batch = None;
        }
    }

    /// Where the clamped record of `kind` at `arguments` of the copy `args`
    /// is, from the open batch or a new one ([`batches`]): the scratch
    /// buffer, the offset, the step between records there (a slot), and
    /// whether the pass of a new batch was recorded for it. `None` if it
    /// cannot be clamped in one.
    fn batched(
        &mut self,
        list: &HostList,
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        kind: u32,
    ) -> Option<(Lent, u64, u32, bool)> {
        const SLOT: u32 = crate::indirect::batch::SLOT;
        const BATCH_USE: usize = usize::MAX - 0x78;
        const DISPATCH: u32 = 2;
        // Another host list, or this one after its reset ([`windows`]).
        if list.first_use(BATCH_USE) {
            self.batch = None;
        }
        // A draw after dispatches waits for them.
        if kind != DISPATCH {
            self.synced();
        }
        let (id, offset) = (args.id(), args.offset(arguments));
        if let Some(b) = &mut self.batch
            && let Some(at) = b.table.place(id, offset, kind)
        {
            return Some((lent(&b.scratch), at, SLOT, false));
        }
        self.batch = None;
        // An impossible first job must not record an empty clamp and
        // allocate scratch/budget before the ordinary fallback takes over.
        crate::indirect::batch::record_offset(offset, kind)?;
        // What is held back runs before the new batch's pass.
        unsettle_indirect(list);
        let (mut table, scratch) = crate::indirect::open_batch(list, (id, &args.buffer), &argument_copies(args))?;
        self.host_pipeline = 0;
        self.forget_roots(Some(1));
        let at = table.place(id, offset, kind)?;
        let records = lent(&scratch);
        self.batch = Some(Batch { table, scratch, wrote: false });
        Some((records, at, SLOT, true))
    }

    /// Prepares the argument records an indirect execution will read,
    /// using the current batch, a window, or a clamp of this call's own.
    /// The buffer they are in (`None`: the title's own copy, `args`; else a
    /// scratch buffer of the list's: both lent, not cloned, as an interface's
    /// count is a locked write at every execution), their offset and step
    /// there, and whether a clamp was recorded.
    pub(super) fn indirect_arguments(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        args: &std::sync::Arc<crate::shadow::Shadow>,
        arguments: u64,
        counter: Option<&(std::sync::Arc<crate::shadow::Shadow>, u64)>,
        stores: impl FnOnce() -> bool,
    ) -> Option<(Option<Lent>, u64, u32, bool)> {
        const DISPATCH: u32 = 2;
        let len = u64::from(stride) * u64::from(max.max(1));
        // VICTORY_CLAMP_SKIP: the record is read where it lies (`indirect::straight`).
        if crate::indirect::straight::on() {
            let at = args.offset(arguments);
            let gone = crate::indirect::straight::gone();
            let mut unnamed = if gone { self.indirect_named(list, args.id(), arguments, len) } else { None };
            // A copy no shader can write holds what the title's CPU wrote: the
            // clamp guards nothing there, and nothing of a producer is to be
            // waited for (`Shadow::shaders_cannot_write`).
            let mut clean = false;
            if unnamed.is_some() {
                if args.shaders_cannot_write() && crate::host::copies_arrive_fenced() {
                    unnamed = None;
                    clean = true;
                } else if !args.shaders_cannot_write() {
                    crate::indirect::straight::writable(args.shaders_wrote());
                }
            }
            if crate::indirect::straight::take((kind, stride, max), at, counter.is_some(), args.carded(), unnamed) {
                if clean {
                    crate::indirect::straight::unwritable();
                }
                args.refresh(list, arguments, len);
                // What a window holds was copied before this call: left behind.
                self.window = None;
                // An open batch stays with the title's own wait ([`batch_kept`]). With ours (below), it is left.
                if !(gone && batch_kept()) {
                    self.batch = None;
                }
                if gone {
                    // The title's own barrier made it visible: nothing of ours to record.
                    return Some((None, at, stride, false));
                }
                // Another list, or this one after its reset, knows nothing of what was waited for.
                if list.first_use(usize::MAX - 0x79) {
                    self.straight = None;
                }
                if self.straight != Some(args.id()) {
                    unsettle_indirect(list);
                    crate::indirect::straight::wait(list, &args.buffer);
                    self.straight = Some(args.id());
                }
                return Some((None, at, stride, false));
            }
        }
        // One record without a count: clamped in a batch (`batches`).
        let batch = if batches() > 0 && max == 1 && counter.is_none() {
            args.refresh(list, arguments, len);
            self.batched(list, args, arguments, kind)
        } else {
            None
        };
        // A successful batch already holds the selected record; the window
        // was discarded, so its eligibility, shader-store scan and first-use
        // lookup cannot affect this selection or a later window.
        if batch.is_some() {
            self.window = None;
            // VICTORY_INDIRECT_BATCH_FAST_RETURN=1 (off): measure the
            // avoided window bookkeeping independently of clamp admission.
            if crate::asked_for!("VICTORY_INDIRECT_BATCH_FAST_RETURN") {
                return batch.map(|(scratch, at, step, clamped)| (Some(scratch), at, step, clamped));
            }
        }
        // A window of records clamped in one pass (`windows`): for single
        // records without a count buffer, drawn by shaders that store to no
        // buffer. Anything else ends the window: it uses the scratch buffer
        // or may write the arguments.
        const WINDOW_USE: usize = usize::MAX - 0x77;
        let offset = args.offset(arguments);
        let windowed = windows()
            && kind != DISPATCH
            && max == 1
            && counter.is_none()
            && !stores();
        // Another host list (a new one after a cut, or this one after its
        // reset) has another scratch buffer, or this one's with old bytes.
        if !windowed || list.first_use(WINDOW_USE) {
            self.window = None;
        }
        let same = |w: &Window| w.copy == args.id() && w.kind == kind && w.stride == stride;
        let hit = self
            .window
            .as_ref()
            .filter(|w| same(w) && offset >= w.base)
            .filter(|w| (offset - w.base).is_multiple_of(u64::from(w.step)) && (offset - w.base) / u64::from(w.step) < u64::from(w.records))
            .map(|w| (lent(&w.scratch), offset - w.base, w.step, false));
        // The scratch buffer, the record's offset there, the step to the
        // next record there, and whether a clamp pass was recorded for it.
        let (bounded, at, step, clamped) = match batch.or(hit) {
            Some(hit) => hit,
            None => {
                // A record a short step after the last window's last one
                // (the same step as that window's, if it had one): the
                // title walks the buffer, so the ones that step apart
                // after it are clamped with it.
                let (step, records) = match &self.window {
                    Some(w) if windowed && same(w) => {
                        let last = w.base + u64::from(w.records - 1) * u64::from(w.step);
                        let step = offset.saturating_sub(last);
                        let walks = step >= u64::from(stride)
                            && step <= 256
                            && step % 4 == 0
                            && (w.records == 1 || step == u64::from(w.step));
                        if walks {
                            let fit = (args.left(arguments) / step).min(WINDOW_MOST) as u32;
                            (step as u32, (if w.records == 1 { 16 } else { w.records * 2 }).min(fit).max(1))
                        } else {
                            (stride, max)
                        }
                    }
                    _ => (stride, max),
                };
                args.refresh(list, arguments, len.max(u64::from(step) * u64::from(records)));
                if let Some((s, at)) = counter {
                    s.refresh(list, *at, 4);
                }
                // Bounded first: the clamp binds a compute pipeline of its
                // own and copies clamped active records into a scratch
                // buffer at offset 0. What is held back runs before it.
                // Its wait also ends a batch from before dispatch writes,
                // including calls with a count buffer or multiple records.
                self.synced();
                unsettle_indirect(list);
                let count_arg = counter.map(|(s, at)| (&s.buffer, s.offset(*at)));
                // More than the record asked for: a window clamped ahead,
                // whose unfilled slots must not spend the list's budget.
                let bounded = if windowed && records > 1 {
                    crate::indirect::bound_ahead(list, (&args.buffer, offset), (kind, step, records))
                } else {
                    crate::indirect::bound(list, (&args.buffer, offset), count_arg, (kind, step, records))
                };
                let Some(bounded) = bounded else {
                    self.window = None;
                    return None;
                };
                self.host_pipeline = 0;
                self.forget_roots(Some(1));
                let out = lent(&bounded);
                self.window = windowed.then(|| Window {
                    copy: args.id(),
                    kind,
                    stride,
                    step,
                    base: offset,
                    records,
                    scratch: bounded,
                });
                (out, 0, step, true)
            }
        };
        Some((Some(bounded), at, step, clamped))
    }

    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        if kind <= 1 {
            crate::pipeline::note_packed_demand(self.pipeline as This, 2 + kind as usize, max, 0);
        }
        if decal_capture::target(self.pipeline as This).0 {
            decal_capture::suppressed("indirect selected dispatch unsupported");
            return false;
        }
        let exact_producer = decal_capture::producer_requested(self.pipeline as This, true);
        // Skip before the argument clamp can mutate the indirect buffer.
        #[cfg(feature = "diagnostics")]
        if crate::pipeline::is_skipped(self.pipeline as This) {
            decal_capture::producer_outcome(exact_producer, "indirect producer skipped before binding");
            crate::pipeline::note_drop(self.pipeline as This);
            if kind == DISPATCH {
                self.list_dropped_roots(list, None);
            }
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) && !crate::pipeline::builder_runs() {
            decal_capture::producer_outcome(exact_producer, "indirect producer builder gate refused");
            INDIRECT_WHY.with(|c| c.set("a stage of the ray-tracing structure builder, which is off"));
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // The reason of a drop is kept for the first line of the signature
        // (`list::execute_indirect`): a cell write on the failure path only.
        let why = |what: &'static str| {
            decal_capture::producer_outcome(exact_producer, what);
            INDIRECT_WHY.with(|c| c.set(what));
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            {
                crate::pipeline::note_drop(self.pipeline as This);
                if kind == DISPATCH {
                    self.list_dropped_roots(list, None);
                }
            }
            if exact_producer && crate::pipeline::is_lost(self.pipeline as This) {
                decal_capture::producer_outcome(true, "indirect producer host pipeline refused or never queued");
            }
            why("the pipeline has no host pipeline (not made yet, or refused)");
            return false;
        };
        let p = p.as_ref();
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!(id = "E-GPU-DRAW-INDIRECT-RECTANGLES-WITHOUT-VERTEX", "indirect rectangles without vertex inputs drawn as their first triangle");
        }
        if !packed_rectangle_compatible(p.packed_vertex, self.topology == RECTANGLES, p.rects) {
            why("packed rectangle needs its matching VS-output geometry stage");
            return false;
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            // Once per pipeline: what tells an indexed rectangle draw whose
            // pipeline lost its geometry stage (the host refused it, see the
            // warning in `pipeline::host`) from a stale pipeline binding.
            // Indexed rectangles cannot be expanded here: their indices and
            // count are in the argument buffer, which only the card reads.
            // Failure path only, nothing is added to a draw that runs.
            static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
            if let Ok(mut seen) = SEEN.lock()
                && !seen.contains(&self.pipeline)
                && seen.len() < 32
            {
                seen.push(self.pipeline);
                tracing::info!(
                    pipeline = %p.name,
                    kind,
                    stride,
                    max,
                    counted = count.is_some(),
                    topology = self.topology,
                    rects_stage = p.rects,
                    vertex_buffers = p.inputs.iter().filter(|e| !e.per_instance).count(),
                    id = "E-GPU-DRAW-INDIRECT-DRAW-DROPPED-PIPELINE",
                    "indirect draw dropped: pipeline does not match the command"
                );
            }
            why("pipeline does not match the command's kind (compute, mesh or topology)");
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        #[cfg(feature = "diagnostics")]
        crate::origin::args(arguments as usize, len as usize);
        let Some(args) = crate::shadow::find_any(arguments, len) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match crate::shadow::find_any(at, 4) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let Some(signature) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
            .then(|| host_signature(kind, stride))
            .flatten()
        else {
            why("no host signature");
            return false;
        };
        if kind == MESH && (mesh_test() == 1 || !mesh_kept(self.pipeline)) {
            why("mesh draws are switched off (VICTORY_MESH_TEST=skip)");
            return false;
        }
        let Some((records, at, step, clamped)) = self.indirect_arguments(
            list, (kind, stride, max), &args, arguments, counter.as_ref(),
            || p.stages.iter().any(|stage| stage.translated().stores),
        ) else {
            why("not bounded (no clamp, or arguments not 4-byte aligned)");
            return false;
        };
        // Resource identity distinguishes the title backing from both newly
        // clamped and reused scratch records. The clamped flag means only
        // that this selection opened a pass.
        let bounded: &ID3D12Resource = records.as_deref().unwrap_or(&args.buffer);
        let straight_backing = bounded.as_raw() == args.buffer.as_raw();
        // Joined to the run before it, or weighed for the frame line
        // (`crate::indirect::merge`).
        use crate::indirect::merge;
        let call = merge::Call {
            calls: list.title_calls(),
            rebinds: self.rebinds(),
            kind,
            pipeline: p.pso.as_raw() as usize,
            single: max == 1 && count.is_none(),
            // The recovered packed owner must remain leased through the
            // physical ExecuteIndirect; do not move it into a held run.
            alone: p.packed_vertex
                || crate::pipeline::is_builder(self.pipeline as This)
                || kind == MESH && (mesh_test() == 2 || p.mesh_compute.is_some()),
            clamped,
            epoch: list.epoch(),
            buffer: bounded.as_raw() as usize,
            at,
            step,
        };
        #[cfg(feature = "diagnostics")]
        let mut trace = crate::indirect::trace::Request::new(
            list, p, (kind, stride, max), (&args.buffer, args.offset(arguments), arguments),
            counter.as_ref().map(|(s, address)| (&s.buffer, s.offset(*address), *address)),
            at, clamped,
        );
        #[cfg(feature = "diagnostics")]
        if let Some(trace) = trace.as_mut() {
            trace.inputs = crate::indirect::trace::inputs(list, &self.user);
        }
        // With joining off the run is only counted for the frame line of `ab` builds: a
        // player's build holds nothing, so it keeps no run.
        let joining = merge::on();
        let weighed = joining || cfg!(feature = "ab");
        let mut verdict = merge::Verdict::First;
        let joined = weighed && {
            let mut run = list.indirect_run();
            verdict = merge::verdict(run.as_ref().map(|(r, _)| r), &call);
            // One record more for the execution held back, recorded with a
            // signature of the run's step; this one's binding would be the
            // same as the run's.
            let joined = verdict == merge::Verdict::Joins
                && joining
                && match run.as_mut() {
                    Some((r, Some(held))) => match host_signature(kind, r.step) {
                        Some(signature) => {
                            held.signature = signature.into_owned();
                            if crate::host::workload_receipt::enabled() {
                                let id = crate::host::workload_receipt::owner(Some(p), self.host_pipeline);
                                if held.workload_owner != id { held.workload_owner = None; }
                                held.workload_stride = r.step;
                            }
                            r.join(&call, call.epoch);
                            #[cfg(feature = "diagnostics")]
                            if let Some(trace) = trace.take() {
                                list.hold_indirect_trace(trace);
                            }
                            true
                        }
                        None => false,
                    },
                    _ => false,
                };
            if !joined {
                // What is held back runs before this binding; a binding
                // that fails halfway leaves the list as no run's.
                list.record_held(&mut run);
                if let Some((r, _)) = run.as_mut() {
                    r.settled = false;
                }
            }
            joined
        };
        if weighed {
            merge::count(verdict, joined);
        }
        if joined { decal_capture::producer_outcome(exact_producer, "indirect producer joined an existing held run; no post-state receipt"); }
        if !joined {
            let immediate = !(joining && call.single && !call.alone);
            let producer_command = decal_capture::ProducerCommand::Indirect { max, stride, counted: counter.is_some() };
            let producer = if kind == DISPATCH && immediate && !null_gpu(true) {
                decal_capture::begin_producer(list, p, exact_producer, producer_command)
            } else { None };
            // (After the clamp of the arguments, which has its own pipeline.)
            if kind == DISPATCH {
                self.march(list, p);
            }
            let observe = if kind == DISPATCH && immediate { decal_capture::observe() } else { None };
            // The normal non-lean path may resolve the pipeline again. Hold
            // that exact lease and require it to match the earlier owner;
            // do not change which owner the ordinary path chooses.
            let mut recovered_owner = None;
            if p.mesh_compute.is_some() {
                self.mesh_note_start();
            }
            let ran = match kind {
                DRAW | INDEXED | MESH if p.packed_vertex || draw_bind_lean() => {
                    // The kind and diagnostics skip were checked above, before the clamp.
                    self.prepare_with(list, p, kind == INDEXED)
                }
                DRAW | INDEXED if p.recovered_proof != 0 => {
                    recovered_owner = self.prepare_owner(list, kind == INDEXED, false);
                    recovered_owner.is_some()
                }
                DRAW | INDEXED => self.prepare(list, kind == INDEXED),
                MESH => self.prepare_for(list, false, true),
                DISPATCH => self.bind(list, p, true),
                _ => false,
            };
            // `VICTORY_MESH_COMPUTE`: the draw's work by a dispatch of its own record, which the run's
            // compute list holds. A draw of a count or of more records keeps it in its mesh program.
            let dispatch = p.mesh_compute.as_ref().and_then(|_| host_signature(DISPATCH, stride));
            let ran = ran && {
                use super::mesh_compute::Groups;
                let groups = match dispatch.as_deref() {
                    Some(signature) if max == 1 && counter.is_none() => Groups::Indirect { signature, records: bounded, at },
                    _ => Groups::Body,
                };
                self.mesh_compute(list, p, groups)
            };
            if !ran {
                #[cfg(feature = "diagnostics")]
                if let Some(trace) = trace.take() {
                    trace.not_executed("prepare_failed");
                }
                why("prepare failed");
                return false;
            }
            #[cfg(feature = "diagnostics")]
            list.note_op(|| {
                self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
            });
            let epoch = list.epoch();
            if joining && call.single && !call.alone {
                decal_capture::producer_outcome(exact_producer, "indirect producer held for possible merge; no post-state receipt");
                // Held back for the next ones to join.
                *list.indirect_run() = Some((
                    merge::Run::of(&call, epoch),
                    Some(merge::Held {
                        signature: signature.into_owned(), buffer: bounded.clone(),
                        straight_backing,
                        workload_owner: crate::host::workload_receipt::owner(Some(p), self.host_pipeline), workload_stride: stride,
                        #[cfg(feature = "diagnostics")]
                        stats: crate::indirect::stats::held(p, kind),
                    }),
                ));
                #[cfg(feature = "diagnostics")]
                if let Some(trace) = trace.take() {
                    list.hold_indirect_trace(trace);
                }
                list.hold_indirect();
            } else {
                if kind == MESH {
                    self.mesh_scissor(list, true);
                }
                #[cfg(feature = "diagnostics")]
                if let Some(trace) = trace.take() {
                    trace.record(list, bounded, (at, stride, max));
                }
                #[cfg(feature = "diagnostics")]
                let stats = if kind == MESH {
                    crate::indirect::stats::begin(list, p, crate::indirect::stats::Operation::Indirect {
                        records: max, counted: counter.is_some(), merged: false,
                    })
                } else { None };
                // SAFETY: an open list with everything set; the scratch buffer and
                // host copies are kept alive by the list, and the signature is cached.
                if !null_gpu(true) {
                let eligible = p.packed_proof.is_some() && self.host_pipeline == p.pso.as_raw() as usize
                    && max != 0 && self.packed_proof_bounds[0] != 0
                    && (kind == DRAW || kind == INDEXED && self.packed_proof_bounds[1] != 0);
                let sampled = eligible.then(|| list.begin_packed_draw(p)).flatten();
                if kind <= INDEXED {
                    crate::pipeline::note_packed_physical(self.pipeline as This, p, 2 + kind as usize,
                        self.packed_proof_bounds, (self.host_pipeline, self.topology), eligible, sampled.as_ref().map(|s| s.ticket()));
                }
                let recovered = (p.recovered_proof != 0 && !made_rects && max != 0
                    && matches!(kind, DRAW | INDEXED | DISPATCH)
                    && recovered_owner.as_deref().is_none_or(|actual| std::ptr::eq(actual, p)))
                    .then(|| list.begin_recovered(p, self.host_pipeline)).flatten();
                // (`VICTORY_MESH_COMPUTE`: a draw that writes no buffer does not end the run.)
                let holds = kind != DISPATCH && self.mesh_run_holds(list, Some(p));
                // SAFETY: open list with pipeline/state set; argument and counter buffers are
                // kept alive by the list, and `signature` is cached for this indirect kind.
                unsafe {
                    list.list.ExecuteIndirect(
                        signature.as_ref(),
                        max,
                        bounded,
                        at,
                        counter.as_ref().map(|(s, _)| &s.buffer),
                        counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                    )
                };
                    self.mesh_run_held(list, holds);
                    #[cfg(feature = "diagnostics")]
                    if matches!(kind, DRAW | INDEXED | MESH) {
                        self.ui_writer_recorded(list, p, "indirect graphics", &[kind, max, stride, step, u32::from(counter.is_some())]);
                    }
                    crate::indirect::straight::recorded(straight_backing, max);
                    let workload_link = if crate::host::workload_receipt::enabled() {
                        use crate::host::workload_receipt as w;
                        list.workload_indirect(w::owner(Some(p), self.host_pipeline),
                            &[kind as u64, max as u64, stride as u64, step as u64, at,
                                u64::from(counter.is_some()), counter.as_ref().map_or(0, |(s, at)| s.offset(*at))], max as u64)
                    } else { None };
                    if let Some(sample) = recovered {
                        sample.link_indirect_workload(p, workload_link);
                        let shape = match kind {
                            DRAW => "indirect", INDEXED => "indirect-indexed", _ => "indirect-dispatch",
                        };
                        list.recovered_recorded(p, sample, shape,
                            [max.into(), stride.into(), step.into(), u64::from(counter.is_some()), u64::from(clamped), 0]);
                    }
                    if let Some(sample) = sampled {
                        sample.link_indirect_workload(p, workload_link);
                        // Statistics can establish actual VS work, but cannot
                        // identify every GPU-produced argument or index.
                        list.packed_indirect_recorded(p, sample, (kind, max, stride, step),
                            (arguments, bounded.as_raw() as usize, at),
                            count, clamped);
                    }
                    decal_capture::producer_recorded(exact_producer, producer_command);
                    if let Some(observe) = observe { observe.recorded(p, true); }
                } else {
                    decal_capture::producer_outcome(exact_producer, "indirect producer null GPU (command not recorded)");
                }
                #[cfg(feature = "diagnostics")]
                list.end_mesh_stats(stats);
                if kind == MESH {
                    self.mesh_scissor(list, false);
                }
                if p.mesh_compute.is_some() {
                    self.mesh_drawn(list, p);
                }
                if weighed {
                    let mut run = list.indirect_run();
                    match run.as_mut() {
                        Some((r, _)) if verdict == merge::Verdict::Joins => r.join(&call, epoch),
                        _ => *run = Some((merge::Run::of(&call, epoch), None)),
                    }
                }
                if let Some(active) = producer
                    && active.capture_producer(list, producer_command, self) {
                    self.host_pipeline = 0;
                    self.forget_roots(Some(1));
                    // The diagnostic replaces the compute root state;
                    // subsequent commands must bind again, not join it.
                    unsettle_indirect(list);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        list.ran_indirect(p.pso.as_raw() as usize, &p.name, kind, max, &self.user);
        if kind == DISPATCH {
            self.buffers_written();
        } else {
            self.drew(Some(p));
        }
        // The stand-in for reflections after the program that gives rays
        // that found nothing the sky (`crate::ambient`, `Role::Miss`): the
        // execution held back is recorded first. (Not after one joined to
        // the run before: the tables noted are another program's.)
        if kind == DISPATCH
            && !joined
            && let Some(role @ crate::ambient::Role::Miss) = p.stages.first().and_then(|s| s.shader.role())
            && crate::ambient::on()
        {
            unsettle_indirect(list);
            if self.ambient(list, p, role) {
                self.host_pipeline = 0;
                self.forget_roots(Some(1));
            }
        }
        // The scratch buffer stays readable as arguments: the next draw of
        // the window reads it with no barrier, and the next clamp moves it
        // back (`crate::indirect`).
        if kind == DISPATCH {
            DISPATCHED.fetch_add(1, Ordering::Relaxed);
        } else {
            DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}
