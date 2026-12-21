//! What the submitting thread used to recompute from a list's steps at every
//! submission, worked out once when the list closes (`VICTORY_LIST_SUMMARY=1`).
//!
//! Where the bytes are: nothing here moves bytes. A [`Summary`] is a fold of
//! the list's own steps (which hold `Arc`s of host copies and the title
//! addresses they name), kept beside them in [`Deferred`]. Who reads it: the
//! submitting thread, in `refresh_front`, `copy_spans`, `stale_under_flights`,
//! `joinable`, `blocked_by` and the census of `run_deferred`, each of which
//! walked the same steps again for every submission.
//!
//! Threads: [`HostList::summarize`] runs where the list is closed, which is
//! one of the list-translating threads (`list/thin.rs`) or, without
//! `VICTORY_THIN`, the title's. [`HostList::summary`] runs on the submitting
//! thread and the line's thread; it only computes when no summary is held
//! (the switch was flipped on after the list closed) or the steps changed
//! since (see [`Sig`]), which is the old cost once.

use super::*;
use std::sync::Arc;

mod front_plan;
pub(super) use front_plan::join_prepared;

/// What a summary was made from: the steps' mutation epoch ([`Steps`]: it
/// moves on every push, splice and `last_mut`, so a copy that grew in place
/// shows too), their number, and the numbers of bottom-of-pipe writes and
/// read-backs (which are only ever pushed).
///
/// The invariant: nothing records into a closed list. After the close only
/// [`HostList::take_coming`] changes the steps, and that moves the epoch, so a
/// summary whose signature still matches is of the list as it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Sig {
    epoch: u64,
    steps: usize,
    writes: usize,
    backs: usize,
}

impl Sig {
    pub(super) fn of(d: &Deferred) -> Sig {
        Sig { epoch: d.copies.epoch, steps: d.copies.len(), writes: d.writes.len(), backs: d.backs.len() }
    }
}

/// Since the last frame line: summaries made at a list's close, made on use
/// (none held, or the signature moved), and used.
static MADE: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`MADE`], for the frame-rate line.
pub(super) fn line(frames: f64) {
    front_plan::line(frames);
    let [close, late, used] = [0, 1, 2].map(|i| MADE[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    if close + late + used > 0.0 {
        tracing::info!(
            "list summaries per frame (VICTORY_LIST_SUMMARY): {close:.1} made at the close, {late:.1} made on use on the submitting thread \
             (a late one is the old walk's cost, once), {used:.1} used"
        );
    }
}

/// A step whose read of title memory can hold a submission behind flights
/// that write it ([`blocked_by`]), in the order of the steps.
pub(super) enum Read {
    /// A title buffer copy: destination, source, bytes.
    Copy(usize, usize, usize),
    /// A fill of upload memory: source, bytes (one that a constant buffer's
    /// view may do without is not summarized, see [`Summary::reads_exact`]).
    Fill(usize, usize),
    /// A texture's staging memory: address, bytes (`Staging::memory`, fixed when the
    /// staging is made). The staging itself is held once, by [`ListFront::textures`].
    Texture(usize, usize),
    /// A movie plane: address, bytes.
    Plane(usize, usize),
    /// A step of ours that reads title memory on the CPU: address, end
    /// (`Step::Host` with a range). Waited for only with
    /// `VICTORY_HOST_READ_WAIT`, which the consumer looks at.
    Host(usize, usize),
    /// A step of ours that may write anywhere.
    Run,
}

/// The facts of one closed list. Lists with refreshes still to come are not
/// summarized ([`HostList::summary`]).
pub(super) struct Summary {
    pub(super) sig: Sig,
    /// Steps of each kind ([`lean::census`]).
    pub(super) kinds: [u64; lean::KINDS],
    workload: Option<Box<workload_receipt::Declared>>,
    /// Some step is a title buffer copy or a step that may write title
    /// memory ([`joinable`]).
    pub(super) copy_or_run: bool,
    /// The list's steps folded per copy, as the wide refresh plan does
    /// (`refresh::list_front`; textures always kept, the caller decides).
    pub(super) front: refresh::ListFront,
    /// Close-time binding of ordered front touches to their existing owners.
    /// Never contains a freshness or early-completion decision.
    front_plan: Option<front_plan::FrontPlan>,
    /// Which of `front`'s copies were brought up to date ahead of the list's
    /// submission ([`front_ahead`]).
    pub(super) early: front_ahead::Early,
    /// Per copy the list refreshes, in the order they first come, the span
    /// of its refreshes: [`Batch::copy_spans`] and [`stale_under_flights`]
    /// take the union of these over the submission's lists. A copy the list
    /// refreshes by a step of its own is held by `front` alone and named here
    /// by its place among `front`'s shadows, so walk it with `front`.
    pub(super) spans: SpanPlan,
    /// What the list's own shaders and bottom-of-pipe writes and read-backs
    /// write of title memory (declared GpuWrite ranges, `writes`, `backs`),
    /// in order and joined where they touch ([`joinable`]).
    pub(super) written: Vec<(usize, usize)>,
    /// The reads that can be blocked, in step order; only used if
    /// `reads_exact`.
    pub(super) reads: Vec<Read>,
    /// The span of the title memory all `reads` name (lowest address, end of
    /// the highest), `(MAX, 0)` with none; `None` if one is not an address
    /// range (a texture's place is asked when looked at, a step of ours may
    /// write anywhere). A list whose span lies clear of what flights write
    /// is stopped by none of its reads (`VICTORY_PLAN_ONCE`).
    pub(super) bounds: Option<(usize, usize)>,
    /// False for a list with a step at its place (`Step::Placed`: its wait
    /// depends on what is written) or a fill that a view may do without
    /// (`FillTo::View`, which changes during a submission's start): those
    /// lists are walked as before.
    pub(super) reads_exact: bool,
}

impl Summary {
    /// Whether `other` says the same (the debug check of [`held`]).
    #[cfg(debug_assertions)]
    fn same_as(&self, other: &Summary) -> bool {
        let same_read = |a: &Read, b: &Read| match (a, b) {
            (Read::Copy(a, b, c), Read::Copy(d, e, f)) => (a, b, c) == (d, e, f),
            (Read::Fill(a, b), Read::Fill(c, d)) | (Read::Plane(a, b), Read::Plane(c, d)) => (a, b) == (c, d),
            (Read::Texture(a, b), Read::Texture(c, d)) => (a, b) == (c, d),
            (Read::Host(a, b), Read::Host(c, d)) => (a, b) == (c, d),
            (Read::Run, Read::Run) => true,
            _ => false,
        };
        self.sig == other.sig
            && self.kinds == other.kinds
            && self.workload == other.workload
            && self.copy_or_run == other.copy_or_run
            && self.reads_exact == other.reads_exact
            && self.bounds == other.bounds
            && self.written == other.written
            && self.spans.same_as(&self.front, &other.spans, &other.front)
            && self.reads.len() == other.reads.len()
            && self.reads.iter().zip(&other.reads).all(|(a, b)| same_read(a, b))
            && self.front.same_as(&other.front)
            && self.front_plan.as_ref().is_none_or(|plan| plan.valid_for(&self.front))
    }

    /// The facts of `d`, which is closed and has nothing coming.
    pub(super) fn of(d: &Deferred) -> Summary {
        Self::of_with_plan(d, false)
    }

    /// The bound fold runs only at a thin-list close, not on a late summary.
    fn of_with_plan(d: &Deferred, prepare: bool) -> Summary {
        let steps: &[Step] = &d.copies;
        let mut kinds = [0u64; lean::KINDS];
        let mut workload = workload_receipt::enabled().then(|| Box::new(workload_receipt::Declared::default()));
        let mut copy_or_run = false;
        let mut reads_exact = true;
        let mut has_refresh_set = false;
        // The working vectors and set of this thread's last summary, empty: a summary used to grow each of them
        // from nothing at every list (some 8 reallocations of `reads` alone). `reads` is handed on exact below.
        let mut scratch = take_scratch();
        let Scratch { reads: scratch_reads, written: scratch_written, seen } = &mut *scratch;
        // Dispatches declare the same ranges thousands of times a frame.
        let written = scratch_written;
        for step in steps {
            kinds[step.kind() as usize] += 1;
            if let Some(w) = &mut workload { w.step(step); }
            match step {
                &Step::Copy(dst, src, len) => {
                    copy_or_run = true;
                    scratch_reads.push(Read::Copy(dst, src, len));
                }
                Step::Run(_) => {
                    copy_or_run = true;
                    scratch_reads.push(Read::Run);
                }
                &Step::Fill(_, src, len, ref to) => {
                    if matches!(to, Some(card_steps::FillTo::View(_))) {
                        reads_exact = false;
                    } else {
                        scratch_reads.push(Read::Fill(src, len));
                    }
                }
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    scratch_reads.push(Read::Texture(at, len));
                }
                &Step::Plane((at, len), _) => scratch_reads.push(Read::Plane(at, len)),
                Step::Placed(_) => reads_exact = false,
                Step::GpuWrite(shadow, address, len) => {
                    if seen.insert((Arc::as_ptr(shadow) as usize, *address, *len)) {
                        hot::may_write(shadow, *address, *address + *len, written);
                    }
                }
                &Step::Host(_, (from, to)) => {
                    if from < to {
                        scratch_reads.push(Read::Host(from, to));
                    }
                }
                Step::RefreshSet(_) => has_refresh_set = true,
                Step::Refresh(..) => {}
            }
        }
        written.extend(d.writes.iter().map(|&(at, _, bytes)| (at, at + bytes)));
        written.extend(d.backs.iter().map(|&(_, at, [row, rows, pitch])| (at, at + rows.saturating_sub(1) * pitch + row)));
        // Joined in the scratch vector (`more` empty: `join_ranges` keeps the order and the result of joining a
        // vector extended from the same ranges), then taken out at its exact length.
        written.retain(|r| r.0 < r.1);
        join_ranges(written, std::iter::empty());
        let joined = written.to_vec();
        let mut reads = Vec::with_capacity(scratch_reads.len());
        reads.append(scratch_reads);
        let fused = !has_refresh_set && crate::toggled_off!("VICTORY_SUMMARY_FUSED_SPANS");
        let (front, front_plan, fused_spans) = if let Some((front, indices, spans)) =
            fused.then(|| refresh::list_front_fold(steps, true, front_plan::MOST_LIST, true)).flatten()
        {
            let plan = if prepare { front_plan::FrontPlan::from_indices(&front, indices) } else { None };
            (front, plan, Some(SpanPlan::Flat(spans)))
        } else if prepare {
            match refresh::list_front_bound(steps, true, front_plan::MOST_LIST) {
                Some((front, indices)) => {
                    let plan = front_plan::FrontPlan::from_indices(&front, indices);
                    (front, plan, None)
                }
                None => (refresh::list_front(steps, true), None, None),
            }
        } else {
            (refresh::list_front(steps, true), None, None)
        };
        let bounds = reads_span(&reads);
        let spans = fused_spans.unwrap_or_else(|| SpanPlan::of(steps, has_refresh_set && compressed_spans(), &front));
        if let Some(w) = &mut workload { w.finish(d); }
        Summary {
            sig: Sig::of(d),
            kinds,
            workload,
            copy_or_run,
            early: front_ahead::Early::new(front.copies().len()),
            front,
            front_plan,
            spans,
            written: joined,
            reads,
            bounds,
            reads_exact,
        }
    }
}

/// What one summary works in, kept on its thread between summaries (the six list threads make one a list; the
/// submit thread makes the late ones). Held empty: `reads` is drained and `written` and `seen` cleared when it
/// goes back. Capacities above these bounds are let go instead (about 128 KiB, 64 KiB and 100 KiB a thread at most:
/// a list of a few hundred steps stays far under them), so a freak list does not leave its memory on the thread.
struct Scratch {
    reads: Vec<Read>,
    written: Vec<(usize, usize)>,
    seen: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
}

const SCRATCH_READS: usize = 4096;
const SCRATCH_WRITTEN: usize = 4096;
const SCRATCH_SEEN: usize = 4096;

thread_local! {
    static SCRATCH: std::cell::Cell<Option<Box<Scratch>>> = const { std::cell::Cell::new(None) };
}

/// The thread's scratch, or a new one; it goes back on drop. (Taken out of the cell, so a summary made while
/// another is being made on the same thread would get a scratch of its own, not the same one twice.)
struct Held(Option<Box<Scratch>>);

fn take_scratch() -> Held {
    let kept = SCRATCH.try_with(|cell| cell.take()).ok().flatten();
    Held(Some(kept.unwrap_or_else(|| {
        Box::new(Scratch { reads: Vec::new(), written: Vec::new(), seen: Default::default() })
    })))
}

impl std::ops::Deref for Held {
    type Target = Scratch;
    fn deref(&self) -> &Scratch {
        self.0.as_ref().expect("scratch is held until drop")
    }
}

impl std::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut Scratch {
        self.0.as_mut().expect("scratch is held until drop")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let Some(mut scratch) = self.0.take() else { return };
        scratch.reads.clear();
        scratch.written.clear();
        scratch.seen.clear();
        if scratch.reads.capacity() > SCRATCH_READS {
            scratch.reads = Vec::new();
        }
        if scratch.written.capacity() > SCRATCH_WRITTEN {
            scratch.written = Vec::new();
        }
        if scratch.seen.capacity() > SCRATCH_SEEN {
            scratch.seen = Default::default();
        }
        let _ = SCRATCH.try_with(|cell| cell.set(Some(scratch)));
    }
}

/// [`Summary::bounds`] of `reads`.
fn reads_span(reads: &[Read]) -> Option<(usize, usize)> {
    let mut span = (usize::MAX, 0usize);
    let mut add = |from: usize, to: usize| {
        if from < to {
            span = (span.0.min(from), span.1.max(to));
        }
    };
    for read in reads {
        match *read {
            Read::Copy(dst, src, len) => {
                add(dst, dst.saturating_add(len));
                add(src, src.saturating_add(len));
            }
            Read::Fill(src, len) | Read::Plane(src, len) => add(src, src.saturating_add(len)),
            Read::Host(from, to) => add(from, to),
            Read::Texture(..) | Read::Run => return None,
        }
    }
    Some(span)
}

/// Whose `Arc` a span's copy is. One refcount a copy a list: a copy the list refreshes by a step of its
/// own is already held by the list's front (the folded shadows of [`refresh::ListFront`], in the order of
/// first refresh), so the span names it by its place there; only a copy reached through a set's members
/// is held here.
pub(super) enum Owner {
    Front(u32),
    Own(Arc<crate::shadow::Shadow>),
}

impl Owner {
    fn shadow<'a>(&'a self, front: &'a refresh::ListFront) -> &'a Arc<crate::shadow::Shadow> {
        match self {
            Owner::Front(i) => &front.shadows()[*i as usize].1,
            Owner::Own(shadow) => shadow,
        }
    }

    /// The owner for `shadow`, which `front` (if there is one) holds as its `n`th shadow if it holds it.
    fn of(shadow: &Arc<crate::shadow::Shadow>, n: usize, front: Option<&refresh::ListFront>) -> Owner {
        let key = Arc::as_ptr(shadow) as usize;
        match (u32::try_from(n), front) {
            (Ok(i), Some(front)) if front.shadows().get(n).is_some_and(|s| s.0 == key) => Owner::Front(i),
            _ => Owner::Own(shadow.clone()),
        }
    }
}

pub(super) type Span = (Owner, usize, usize);

/// Immutable refresh metadata only. A shared set is kept as one Arc, rather
/// than expanding every member into every closed list. Explicit ranges are
/// folded by copy at their first occurrence, interleaved with set tokens.
/// No freshness, write-watch result or pending-write decision is cached here.
/// Its copies are named through the `front` of the same summary ([`Owner`]).
pub(super) enum SpanPlan {
    Flat(Vec<Span>),
    Shared(Vec<SpanItem>),
}

pub(super) enum SpanItem {
    Range(Span),
    Set(Arc<sets::CopySet>),
}

fn compressed_spans() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SUMMARY_SHARED_SPANS"))
        && !sets::check() && !watch_lazy::on()
}

impl SpanPlan {
    /// The plan of `steps`, whose fold is `front` (`list_front` of the same steps).
    fn of(steps: &[Step], shared: bool, front: &refresh::ListFront) -> Self {
        if !shared {
            return Self::Flat(refresh_spans(steps, Some(front)));
        }
        let mut items = Vec::new();
        let mut at: ByCopy<usize> = ByCopy::default();
        let mut once = sets::Once::default();
        for step in steps {
            match step {
                Step::Refresh(shadow, from, len) => {
                    let key = Arc::as_ptr(shadow) as usize;
                    // (Every copy here is met first by its refresh, so its place among front's shadows is the count so far.)
                    let n = at.len();
                    let i = *at.entry(key).or_insert_with(|| {
                        items.push(SpanItem::Range((Owner::of(shadow, n, Some(front)), *from, *from + *len)));
                        items.len() - 1
                    });
                    if let SpanItem::Range(span) = &mut items[i] {
                        span.1 = span.1.min(*from);
                        span.2 = span.2.max(*from + *len);
                    }
                }
                Step::RefreshSet(set) if once.first(set) => items.push(SpanItem::Set(set.clone())),
                _ => {}
            }
        }
        Self::Shared(items)
    }

    /// Contributions to an ordered union over lists. Repeated immutable set
    /// identities add no new copy or range once visited in this walk. The
    /// caller owns `once`, never shared across submissions or mutable passes.
    pub(super) fn visit(&self, front: &refresh::ListFront, once: &mut sets::Once, mut each: impl FnMut(&Arc<crate::shadow::Shadow>, usize, usize)) {
        self.visit_ref(front, once, &mut each);
    }

    /// The original per-list envelope, for WATCH_LAZY (including a live
    /// switch change) and consumers that make a dynamic decision per copy.
    pub(super) fn visit_list(&self, front: &refresh::ListFront, mut each: impl FnMut(&Arc<crate::shadow::Shadow>, usize, usize)) {
        match self {
            Self::Flat(spans) => {
                for (owner, from, to) in spans { each(owner.shadow(front), *from, *to); }
            }
            Self::Shared(_) => {
                // (Borrowed from the plan, its front and its sets, which outlive the walk.)
                let mut spans: Vec<(&Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
                let mut at: ByCopy<usize> = ByCopy::default();
                self.visit_ref(front, &mut sets::Once::default(), &mut |shadow, from, to| {
                    let i = *at.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| {
                        spans.push((shadow, from, to));
                        spans.len() - 1
                    });
                    spans[i].1 = spans[i].1.min(from);
                    spans[i].2 = spans[i].2.max(to);
                });
                for (shadow, from, to) in spans { each(shadow, from, to); }
            }
        }
    }

    /// [`SpanPlan::visit`] with the copies handed out for as long as the plan and its front live.
    fn visit_ref<'a>(&'a self, front: &'a refresh::ListFront, once: &mut sets::Once, each: &mut impl FnMut(&'a Arc<crate::shadow::Shadow>, usize, usize)) {
        match self {
            Self::Flat(spans) => {
                for (owner, from, to) in spans { each(owner.shadow(front), *from, *to); }
            }
            Self::Shared(items) => {
                for item in items {
                    match item {
                        SpanItem::Range((owner, from, to)) => each(owner.shadow(front), *from, *to),
                        SpanItem::Set(set) if once.first(set) => {
                            for m in set.members() { each(&m.shadow, m.at, m.at + m.len); }
                        }
                        SpanItem::Set(_) => {}
                    }
                }
            }
        }
    }

    #[cfg(debug_assertions)]
    fn same_as(&self, front: &refresh::ListFront, other: &Self, other_front: &refresh::ListFront) -> bool {
        let flat = |plan: &Self, front: &refresh::ListFront| {
            let mut spans = Vec::new();
            plan.visit_list(front, |shadow, from, to| spans.push((Arc::as_ptr(shadow) as usize, from, to)));
            spans
        };
        flat(self, front) == flat(other, other_front)
    }
}

/// Per copy that `steps` refresh, the span of all its refreshes, in the order
/// the copies first come: what [`Batch::copy_spans`] walks for each list. `front`
/// is the fold of the same steps, if the caller has one: a copy refreshed by a step of its own is
/// then named by its place among its shadows and not held again ([`Owner`]).
pub(super) fn refresh_spans(steps: &[Step], front: Option<&refresh::ListFront>) -> Vec<Span> {
    let mut once = sets::Once::default();
    let mut spans: Vec<Span> = Vec::new();
    // Per copy: its span, and whether a step of its own refreshed it yet (front counts those, in this order).
    let mut at: ByCopy<(usize, bool)> = ByCopy::default();
    let mut explicit = 0usize;
    let mut last = (0, 0, false);
    for step in steps {
        let own = matches!(step, Step::Refresh(..));
        for (shadow, address, len) in sets::refreshes(step, &mut once) {
            let (from, to) = (address, address + len);
            let key = Arc::as_ptr(shadow) as usize;
            let i = if last.0 == key && key != 0 && (last.2 || !own) {
                last.1
            } else {
                let entry = at.entry(key).or_insert_with(|| {
                    let owner = if own { Owner::of(shadow, explicit, front) } else { Owner::Own(shadow.clone()) };
                    spans.push((owner, from, to));
                    (spans.len() - 1, false)
                });
                if own && !entry.1 {
                    entry.1 = true;
                    explicit += 1;
                }
                last.2 = entry.1;
                entry.0
            };
            last = (key, i, last.2);
            let span = &mut spans[i];
            (span.1, span.2) = (span.1.min(from), span.2.max(to));
        }
    }
    spans
}

impl HostList {
    /// Worked out when the list closes, off the submitting thread, if
    /// `VICTORY_LIST_SUMMARY` is on then (a list closed while it was off
    /// gets its summary on first use, [`HostList::summary`]). Not with
    /// refreshes still to come: those lists are looked at as before.
    pub(super) fn summarize(&self) {
        // Only where the close is on a thread of ours: without
        // `VICTORY_THIN` it is the title's thread, which must not pay for
        // this; the summary is then made on first use.
        if list_summary() && crate::list::thin::wanted() && !self.has_coming() {
            let mut d = self.deferred();
            // Do not move a second metadata build onto the submit lane when
            // a summary is late or invalidated: the legacy join remains there.
            let made = Arc::new(Summary::of_with_plan(&d, front_plan::on()));
            d.summary = Some(made.clone());
            drop(d);
            MADE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            front_ahead::warm_post(made);
            if super::fills_early::on() {
                self.fills_at_close();
            }
        }
    }

    /// The list's summary: none with the switch off, with refreshes still to
    /// come, or (the caller walks the steps as before) never; one made at the
    /// close or, if there is none or the steps changed since, made now.
    pub(super) fn summary(&self) -> Option<Arc<Summary>> {
        if !wanted(list_summary(), self.has_coming()) {
            return None;
        }
        Some(held(&mut self.deferred()))
    }

    /// Whether some step is a title buffer copy or a step of ours that may
    /// write title memory.
    pub(super) fn copy_or_run(&self) -> bool {
        match self.summary() {
            Some(s) => s.copy_or_run,
            None => self.deferred().copies.iter().any(|s| matches!(s, Step::Copy(..) | Step::Run(_))),
        }
    }

    /// The title memory the list's own work writes, joined ([`Summary::written`]),
    /// as the walk over its steps, writes and read-backs makes it.
    pub(super) fn written_ranges(&self) -> Vec<(usize, usize)> {
        if let Some(s) = self.summary() {
            return s.written.clone();
        }
        let mut written: Vec<(usize, usize)> = hot::hazards(&declared_writes(&[self]));
        let d = self.deferred();
        written.extend(d.writes.iter().map(|&(at, _, bytes)| (at, at + bytes)));
        written.extend(d.backs.iter().map(|&(_, at, [row, rows, pitch])| (at, at + rows.saturating_sub(1) * pitch + row)));
        let mut joined = Vec::new();
        join_ranges(&mut joined, written);
        joined
    }
}

/// Whether a list's summary is used: the switch is on and no refreshes are
/// still to come (their steps are not among its steps yet).
fn wanted(on: bool, coming: bool) -> bool {
    on && !coming
}

/// Exact declared quantities from the matching close-time fold. With list
/// summaries off/stale, a narrow diagnostic-only fold; never build a front plan.
pub(super) fn workload_declared(d: &Deferred) -> workload_receipt::Declared {
    if let Some(w) = d.summary.as_ref().filter(|s| s.sig == Sig::of(d)).and_then(|s| s.workload.as_deref()) { return *w; }
    let mut w = workload_receipt::Declared::default();
    for step in d.copies.iter() { w.step(step); }
    w.finish(d);
    w
}

/// Counts only the steps in the already-locked Deferred being walked.
/// Unlike a planning summary, pending refreshes do not matter: they are
/// not in this walk. A splice changes the signature before the next walk.
/// Missing/stale summaries need no construction for this consumer.
pub(super) fn walk_kinds(d: &Deferred, on: bool) -> Option<[u64; lean::KINDS]> {
    if !on {
        return None;
    }
    let s = d.summary.as_ref().filter(|s| s.sig == Sig::of(d))?;
    #[cfg(debug_assertions)]
    {
        let mut actual = [0u64; lean::KINDS];
        for step in d.copies.iter() {
            actual[step.kind() as usize] += 1;
        }
        debug_assert_eq!(s.kinds, actual);
    }
    MADE[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(s.kinds)
}

/// The summary held in `d` if it is of `d` as it is, else a new one, held.
fn held(d: &mut Deferred) -> Arc<Summary> {
    let sig = Sig::of(d);
    if let Some(s) = &d.summary
        && s.sig == sig
    {
        // In debug builds the held one is checked against a fresh one: a
        // way of changing a closed list that does not move the signature
        // would show here.
        #[cfg(debug_assertions)]
        assert!(s.same_as(&Summary::of(d)), "a list's summary is not of the list as it is");
        MADE[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return s.clone();
    }
    let s = Arc::new(Summary::of(d));
    d.summary = Some(s.clone());
    MADE[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    MADE[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    s
}

/// Whether the facts of a list are worked out once, when it closes
/// (`VICTORY_LIST_SUMMARY=0` disables it; in diagnostics builds it can be
/// flipped while the title runs with `VICTORY_AB=2,VICTORY_LIST_SUMMARY`).
/// Made at the close only with `VICTORY_THIN=1` (the close is then on a
/// translator thread); without it the close is on the title's thread and the
/// summary is made on first use, on the submitting thread, which costs what
/// the old walk did, once per list.
///
/// Each submission walked the steps of its lists again for the touch fold of
/// the front refresh, the spans of its refreshes (the asking, the stale pass
/// behind flights), the join test (what the earlier lists write, what the
/// next reads) and the census: some 28 submissions a frame, a few ms on the
/// submitting thread (design: submit-thread-design.md, step 1). All of those
/// are functions of the closed list alone, so they are made where the list
/// closes, on the threads that translate lists. Off, every one of those walks
/// is the old one; flipping is safe because a list without a summary (closed
/// while the switch was off) gets one on first use.
pub(super) fn list_summary() -> bool {
    crate::toggled!("VICTORY_LIST_SUMMARY")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow::Shadow;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    const BLOCK: usize = 4096;

    fn copy(n: usize) -> Arc<Shadow> {
        // SAFETY: a plain allocation of test memory, never given back.
        let data: *mut u8 = unsafe { VirtualAlloc(std::ptr::null(), BLOCK, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast() };
        Shadow::unbacked((0x1000_0000 + n * BLOCK) as u64, data, BLOCK as u64, false)
    }

    fn refresh(s: &Arc<Shadow>, at: usize, len: usize) -> Step {
        Step::Refresh(s.clone(), at, len)
    }

    // (`Deferred` has a `Drop`, so no `..Default::default()`.)
    #[allow(clippy::field_reassign_with_default)]
    fn deferred(steps: Vec<Step>) -> Deferred {
        let mut d = Deferred::default();
        d.copies = Steps { steps, ..Default::default() };
        d
    }

    /// The spans a submission's walk makes over `lists`, as `Batch::copy_spans`
    /// makes them (kept here as the reference for the merge of summaries).
    fn old_spans(lists: &[&[Step]]) -> Vec<(usize, usize, usize)> {
        let mut once = sets::Once::default();
        let mut spans: Vec<(usize, usize, usize)> = Vec::new();
        for steps in lists {
            for step in *steps {
                for (shadow, address, len) in sets::refreshes(step, &mut once) {
                    let key = Arc::as_ptr(shadow) as usize;
                    match spans.iter_mut().find(|s| s.0 == key) {
                        Some(s) => (s.1, s.2) = (s.1.min(address), s.2.max(address + len)),
                        None => spans.push((key, address, address + len)),
                    }
                }
            }
        }
        spans
    }

    /// The same from the lists' summaries, merged as the consumers do.
    fn merged_spans(sums: &[Summary]) -> Vec<(usize, usize, usize)> {
        let mut spans: Vec<(usize, usize, usize)> = Vec::new();
        let mut once = sets::Once::default();
        for s in sums {
            s.spans.visit(&s.front, &mut once, |shadow, from, to| {
                let key = Arc::as_ptr(shadow) as usize;
                match spans.iter_mut().find(|s| s.0 == key) {
                    Some(s) => (s.1, s.2) = (s.1.min(from), s.2.max(to)),
                    None => spans.push((key, from, to)),
                }
            });
        }
        spans
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n
        }
    }

    /// Constructed lists of refreshes and shader writes over a few copies.
    fn lists(random: &mut Random, copies: &[Arc<Shadow>]) -> Vec<Vec<Step>> {
        (0..1 + random.below(5))
            .map(|_| {
                (0..random.below(30))
                    .map(|_| {
                        let s = &copies[random.below(copies.len())];
                        let at = 0x1000_0000 + random.below(BLOCK / 2);
                        match random.below(4) {
                            0 => Step::GpuWrite(s.clone(), at, 1 + random.below(64)),
                            _ => refresh(s, at, 1 + random.below(512)),
                        }
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn spans_of_summaries_equal_the_walk_over_the_steps() {
        let copies: Vec<_> = (0..4).map(copy).collect();
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for _ in 0..200 {
            let lists = lists(&mut random, &copies);
            let sums: Vec<_> = lists.iter().map(|steps| Summary::of(&deferred(steps.clone_steps()))).collect();
            let steps: Vec<&[Step]> = lists.iter().map(Vec::as_slice).collect();
            assert_eq!(merged_spans(&sums), old_spans(&steps));
        }
    }

    #[test]
    fn front_index_reuses_actual_summary_owners_and_preserves_join_order() {
        let copies: Vec<_> = (0..5).map(copy).collect();
        let set = Arc::new(sets::CopySet::new(copies.len(), copies.iter().map(|s| sets::Member {
            shadow: s.clone(), at: 0x1000_0000, len: 64,
        }).collect()));
        let mut random = Random(0x18a4_1937_d9bb_1234);
        for _ in 0..300 {
            let lists = mixed_lists(&mut random, &copies, &set);
            let summaries: Vec<_> = lists.iter().map(|steps| Arc::new(Summary::of(&deferred(steps.clone_steps())))).collect();
            let mut owners = Vec::<(Arc<Shadow>, usize, usize)>::new();
            let mut at: ByCopy<usize> = ByCopy::default();
            let mut once = sets::Once::default();
            for sum in &summaries {
                sum.spans.visit(&sum.front, &mut once, |s, a, b| {
                    let key = Arc::as_ptr(s) as usize;
                    let i = *at.entry(key).or_insert_with(|| {
                        owners.push((s.clone(), a, b));
                        owners.len() - 1
                    });
                    owners[i].1 = owners[i].1.min(a);
                    owners[i].2 = owners[i].2.max(b);
                });
            }
            let parts: Vec<_> = (0..lists.len()).filter(|_| random.below(3) == 0).collect();
            let fronts: Vec<_> = summaries.iter().map(|s| &s.front).collect();
            let old = refresh::join_fronts(&fronts, &parts);
            let new = refresh::join_fronts_from_spans(&summaries, &parts, &owners, &at).unwrap();
            assert_eq!(old.len(), new.len());
            for ((a, f, t), (b, g, u)) in old.iter().zip(&new) {
                assert!(Arc::ptr_eq(a, b));
                assert_eq!((f, t), (g, u));
            }
            // Missing current owner cannot be silently skipped. Even if
            // the old summary's span index lacked it, legacy join sees it.
            if let Some((s, _, _)) = old.first() {
                at.remove(&(Arc::as_ptr(s) as usize));
                assert!(refresh::join_fronts_from_spans(&summaries, &parts, &owners, &at).is_none());
            }
        }
    }

    #[test]
    fn bound_front_fold_preserves_first_touch_and_first_refresh_order() {
        let copies: Vec<_> = (0..8).map(copy).collect();
        let check = |steps: &[Step]| {
            let old = refresh::list_front(steps, true);
            let (new, indices, fused) = refresh::list_front_fold(steps, true, 4096, true).unwrap();
            let mut actual = Vec::new();
            SpanPlan::Flat(fused).visit_list(&new, |s, a, b| actual.push((Arc::as_ptr(s) as usize, a, b)));
            assert_eq!(actual, old_spans(&[steps]));
            // The new full envelope never changes the legacy front plan.
            let (legacy_bound, legacy_indices) = refresh::list_front_bound(steps, true, 4096).unwrap();
            assert_eq!(legacy_bound.copies(), new.copies());
            assert_eq!(legacy_indices, indices);
            assert_eq!(old.copies(), new.copies());
            assert_eq!(old.shadows().len(), new.shadows().len());
            for ((ka, a), (kb, b)) in old.shadows().iter().zip(new.shadows()) {
                assert_eq!(ka, kb);
                assert!(Arc::ptr_eq(a, b));
            }
            assert_eq!(new.copies().len(), indices.len());
            for (&(key, _, _, _), i) in new.copies().iter().zip(indices.iter().copied()) {
                assert_eq!(new.shadows().iter().position(|(k, _)| *k == key), (i != u16::MAX).then_some(i as usize));
            }
            assert!(front_plan::FrontPlan::from_indices(&new, indices).is_some());
        };
        let write_first = vec![Step::GpuWrite(copies[0].clone(), 100, 4), refresh(&copies[1], 200, 8), refresh(&copies[0], 100, 4), Step::GpuWrite(copies[2].clone(), 300, 4), refresh(&copies[3], 400, 0)];
        check(&write_first);
        let after_write = vec![refresh(&copies[0], 100, 4), Step::GpuWrite(copies[0].clone(), 100, 4), refresh(&copies[0], 800, 8), refresh(&copies[1], 1, 0)];
        check(&after_write);
        assert!(refresh::list_front_fold(&after_write, true, 1, true).is_none());
        assert!(refresh::list_front_bound(&write_first, true, 3).is_none());
        assert!(refresh::list_front_bound(&write_first, true, 4).is_some());
        assert!(refresh::list_front_bound(&[], true, 0).is_some());
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        for _ in 0..200 {
            for steps in lists(&mut random, &copies) {
                check(&steps);
                let d = deferred(steps);
                let old = Summary::of(&d);
                let new = Summary::of_with_plan(&d, true);
                assert!(new.front_plan.is_some());
                assert_eq!(old.front.copies(), new.front.copies());
                #[cfg(debug_assertions)]
                assert!(old.same_as(&new) && new.same_as(&old));
            }
        }
    }

    #[test]
    fn shared_span_plans_keep_order_and_exact_union_across_lists() {
        let copies: Vec<_> = (0..5).map(copy).collect();
        // Two distinct Shadows can name overlapping title addresses. Keep
        // their pointer identities, not just the address ranges.
        let make_set = |members: &[(usize, usize, usize)]| {
            Arc::new(sets::CopySet::new(copies.len(), members.iter().map(|&(i, at, len)| {
                sets::Member { shadow: copies[i].clone(), at, len }
            }).collect()))
        };
        let a = make_set(&[(2, 0x1000_0040, 16), (0, 0x1000_0000, 64), (2, 0x1000_0020, 32), (1, 0x1000_0000, 64)]);
        let b = make_set(&[(3, 0x1000_0000, 16), (2, 0x1000_0050, 32), (0, 0x1000_0080, 16)]);
        // Even a set with the same members but a different Arc is a distinct
        // token, and its members are independently visited.
        let c = make_set(&[(2, 0x1000_0040, 16), (0, 0x1000_0000, 64), (2, 0x1000_0020, 32), (1, 0x1000_0000, 64)]);
        let lists = [
            vec![refresh(&copies[4], 0x1000_0010, 8), Step::RefreshSet(a.clone()), refresh(&copies[0], 0x1000_0090, 8), Step::RefreshSet(a.clone()), refresh(&copies[4], 0x1000_0020, 8)],
            vec![Step::RefreshSet(a.clone()), refresh(&copies[1], 0x1000_00a0, 8), Step::RefreshSet(b.clone()), Step::RefreshSet(c.clone())],
            vec![refresh(&copies[3], 0x1000_00b0, 8), Step::RefreshSet(b.clone()), Step::RefreshSet(a.clone())],
        ];
        for order in [[0, 1, 2], [2, 0, 1], [1, 2, 0], [2, 2, 0]] {
            let steps: Vec<&[Step]> = order.iter().map(|&i| lists[i].as_slice()).collect();
            let expected = old_spans(&steps);
            for mask in 0..8 {
                let mut got = Vec::<(usize, usize, usize)>::new();
                let mut once = sets::Once::default();
                for (i, list) in steps.iter().enumerate() {
                    let front = refresh::list_front(list, true);
                    let plan = SpanPlan::of(list, mask & (1 << i) != 0, &front);
                    // Per-list fallback must preserve the exact old envelope.
                    let mut flat = Vec::new();
                    plan.visit_list(&front, |s, a, b| flat.push((Arc::as_ptr(s) as usize, a, b)));
                    assert_eq!(flat, old_spans(&[*list]));
                    plan.visit(&front, &mut once, |s, a, b| {
                        let key = Arc::as_ptr(s) as usize;
                        match got.iter_mut().find(|s| s.0 == key) {
                            Some(s) => (s.1, s.2) = (s.1.min(a), s.2.max(b)),
                            None => got.push((key, a, b)),
                        }
                    });
                }
                assert_eq!(got, expected);
            }
        }
        let mut once = sets::Once::default();
        let only_sets = [Step::RefreshSet(a.clone()), Step::RefreshSet(a), Step::RefreshSet(c)];
        let front = refresh::list_front(&only_sets, true);
        let plan = SpanPlan::of(&only_sets, true, &front);
        assert!(matches!(&plan, SpanPlan::Shared(items) if items.len() == 2));
        let mut visits = 0;
        plan.visit(&front, &mut once, |_, _, _| visits += 1);
        assert_eq!(visits, 8);
        plan.visit(&front, &mut once, |_, _, _| visits += 1);
        assert_eq!(visits, 8);
    }

    #[test]
    fn shared_span_plan_randomized_matches_original_ordered_union() {
        let copies: Vec<_> = (0..5).map(copy).collect();
        let mut random = Random(0x2b7d_9c10_7a8e_4315);
        let sets: Vec<_> = (0..4).map(|_| {
            Arc::new(sets::CopySet::new(copies.len(), (0..12).map(|_| {
                sets::Member { shadow: copies[random.below(copies.len())].clone(), at: 0x1000_0000 + random.below(BLOCK), len: 1 + random.below(128) }
            }).collect()))
        }).collect();
        for _ in 0..400 {
            let lists: Vec<Vec<Step>> = (0..1 + random.below(8)).map(|_| {
                (0..random.below(32)).map(|_| match random.below(4) {
                    0 => Step::RefreshSet(sets[random.below(sets.len())].clone()),
                    1 => Step::GpuWrite(copies[random.below(copies.len())].clone(), 0x1000_0000, 32),
                    _ => refresh(&copies[random.below(copies.len())], 0x1000_0000 + random.below(BLOCK), 1 + random.below(128)),
                }).collect()
            }).collect();
            let steps: Vec<&[Step]> = lists.iter().map(Vec::as_slice).collect();
            let mut once = sets::Once::default();
            let mut got = Vec::<(usize, usize, usize)>::new();
            for list in &steps {
                let front = refresh::list_front(list, true);
                let plan = SpanPlan::of(list, random.below(2) == 0, &front);
                plan.visit(&front, &mut once, |s, a, b| {
                    let key = Arc::as_ptr(s) as usize;
                    match got.iter_mut().find(|s| s.0 == key) {
                        Some(s) => (s.1, s.2) = (s.1.min(a), s.2.max(b)),
                        None => got.push((key, a, b)),
                    }
                });
            }
            assert_eq!(got, old_spans(&steps));
        }
    }

    #[test]
    fn fronts_of_summaries_equal_the_serial_touch_walk() {
        let copies: Vec<_> = (0..4).map(copy).collect();
        let mut random = Random(0x1234_5678_9abc_def1);
        for _ in 0..200 {
            let lists = lists(&mut random, &copies);
            let parts: Vec<usize> = (1..lists.len()).filter(|_| random.below(2) == 0).collect();
            let sums: Vec<_> = lists.iter().map(|steps| Summary::of(&deferred(steps.clone_steps()))).collect();
            let fronts: Vec<&refresh::ListFront> = sums.iter().map(|s| &s.front).collect();
            let got: Vec<(usize, usize, usize)> =
                refresh::join_fronts(&fronts, &parts).into_iter().map(|(s, a, b)| (Arc::as_ptr(&s) as usize, a, b)).collect();
            // The serial walk of `Batch::refresh_front`.
            let mut touches = Vec::new();
            for (n, steps) in lists.iter().enumerate() {
                if parts.contains(&n) {
                    touches.push(refresh::Touch::Part);
                }
                for step in steps {
                    match step {
                        Step::Refresh(s, at, len) => touches.push(refresh::Touch::Refresh(Arc::as_ptr(s) as usize, *at, *at + *len)),
                        Step::GpuWrite(s, ..) => touches.push(refresh::Touch::Write(Arc::as_ptr(s) as usize)),
                        _ => {}
                    }
                }
            }
            assert_eq!(got, refresh::front_spans(touches.into_iter()));
        }
    }

    fn prepared(steps: Vec<Step>) -> Arc<Summary> {
        let mut sum = Summary::of(&deferred(steps));
        sum.front_plan = Some(front_plan::FrontPlan::of(&sum.front).unwrap());
        Arc::new(sum)
    }

    #[test]
    fn prepared_fronts_match_ordered_join_for_randomized_parts() {
        let copies: Vec<_> = (0..4).map(copy).collect();
        let mut random = Random(0x61ee_79b9_1234_f001);
        for _ in 0..200 {
            let lists = lists(&mut random, &copies);
            let parts: Vec<_> = (0..lists.len()).filter(|_| random.below(2) == 0).collect();
            let sums: Vec<_> = lists.into_iter().map(prepared).collect();
            let fronts: Vec<_> = sums.iter().map(|s| &s.front).collect();
            let old = refresh::join_fronts(&fronts, &parts);
            let (got, done) = front_plan::join(&sums, &parts, false, |_, _| panic!("non-early join reads no early bits")).unwrap();
            let keys = |v: Vec<(Arc<Shadow>, usize, usize)>| v.into_iter().map(|(s,a,b)| (Arc::as_ptr(&s) as usize,a,b)).collect::<Vec<_>>();
            assert_eq!(keys(got), keys(old));
            assert!(done.is_empty());
        }
    }

    #[test]
    fn prepared_fronts_read_early_only_for_admitted_ranges() {
        let a = copy(0);
        let b = copy(1);
        let key = Arc::as_ptr(&a) as usize;
        let bkey = Arc::as_ptr(&b) as usize;
        let base = 0x1000_0000;
        let sums = [
            prepared(vec![Step::GpuWrite(a.clone(), base, 4), refresh(&b, base+16, 8)]),
            prepared(vec![refresh(&a, base+32, 8), refresh(&b, base+40, 8)]),
        ];
        let mut called = Vec::new();
        let (todo, done) = front_plan::join(&sums, &[], true, |n,k| { called.push((n,k)); n == 0 }).unwrap();
        assert_eq!(called, [(0,1), (1,1)]);
        assert!(done.is_empty());
        assert_eq!(todo.iter().map(|(s,a,b)| (Arc::as_ptr(s) as usize,*a,*b)).collect::<Vec<_>>(), [(bkey, base+16, base+48)]);
        // Reset at a part: the write-only first touch of a still determines its order.
        let (todo, done) = front_plan::join(&sums, &[1], true, |n,k| n == 0 || k == 0).unwrap();
        assert_eq!(done, [(key,base+32,base+40)]);
        assert_eq!(todo.len(), 1);
        // The very same immutable plan sees a different live early answer.
        let (todo, done) = front_plan::join(&sums, &[1], true, |_,_| false).unwrap();
        assert!(done.is_empty());
        assert_eq!(todo.iter().map(|(s,_,_)| Arc::as_ptr(s) as usize).collect::<Vec<_>>(), [key,bkey]);
    }

    #[test]
    fn prepared_fronts_refuse_missing_plan_before_reading_early_bits() {
        let a = copy(0);
        let good = prepared(vec![refresh(&a, 0x1000_0000, 16)]);
        let mut missing = Summary::of(&deferred(vec![refresh(&a, 0x1000_0020, 16)]));
        missing.front_plan = None;
        assert!(front_plan::join(&[good, Arc::new(missing)], &[], true, |_,_| panic!("fallback must not consume early state")).is_none());
    }

    #[test]
    fn written_ranges_and_flags_equal_the_walk() {
        let copies: Vec<_> = (0..3).map(copy).collect();
        let mut random = Random(0xdead_beef_cafe_f00d);
        for _ in 0..100 {
            let lists = lists(&mut random, &copies);
            for steps in &lists {
                let mut d = deferred(steps.clone_steps());
                d.writes.push((0x1000_0100, crate::queue::Written::Value(1), 8));
                let s = Summary::of(&d);
                let mut by_hand: Vec<(usize, usize)> = steps
                    .iter()
                    .filter_map(|st| match st {
                        Step::GpuWrite(_, at, len) => Some((*at, *at + *len)),
                        _ => None,
                    })
                    .collect();
                by_hand.push((0x1000_0100, 0x1000_0108));
                let mut joined = Vec::new();
                join_ranges(&mut joined, by_hand);
                assert_eq!(s.written, joined);
                assert!(!s.copy_or_run);
                assert!(s.reads_exact && s.reads.is_empty());
                assert_eq!(s.kinds.iter().sum::<u64>() as usize, steps.len());
            }
        }
        // A copy and a run are flagged, and read in step order.
        let d = deferred(vec![Step::Copy(8, 16, 4), Step::Run(Box::new(|| {}))]);
        let s = Summary::of(&d);
        assert!(s.copy_or_run && s.reads_exact);
        assert!(matches!(s.reads[..], [Read::Copy(8, 16, 4), Read::Run]));
    }

    /// A host read with a range is a read of the summary; one without is not.
    #[test]
    fn a_host_read_with_a_range_is_summarized() {
        let d = deferred(vec![Step::Host(Box::new(|| {}), (0x100, 0x180)), Step::Host(Box::new(|| {}), (0, 0))]);
        let s = Summary::of(&d);
        assert!(s.reads_exact && !s.copy_or_run);
        assert!(matches!(s.reads[..], [Read::Host(0x100, 0x180)]));
    }

    /// Lists of every step `blocked_by` looks at, and refresh sets.
    fn mixed_lists(random: &mut Random, copies: &[Arc<Shadow>], set: &Arc<sets::CopySet>) -> Vec<Vec<Step>> {
        (0..1 + random.below(4))
            .map(|_| {
                (0..random.below(12))
                    .map(|_| {
                        let s = &copies[random.below(copies.len())];
                        let at = 0x1000_0000 + random.below(BLOCK);
                        let len = 1 + random.below(256);
                        let other = 0x1000_0000 + random.below(BLOCK);
                        match random.below(7) {
                            0 => Step::Copy(at, other, len),
                            1 => Step::Fill(at, other, len, None),
                            2 => Step::Plane((at, len), Box::new(|| {})),
                            3 => Step::Run(Box::new(|| {})),
                            4 => Step::RefreshSet(set.clone()),
                            5 => Step::GpuWrite(s.clone(), at, len),
                            _ => refresh(s, at, len),
                        }
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn blocked_by_of_summaries_equals_the_walk_over_the_steps() {
        let copies: Vec<_> = (0..3).map(copy).collect();
        let members = copies.iter().map(|c| sets::Member { shadow: c.clone(), at: 0x1000_0000, len: 64 }).collect();
        let set = Arc::new(sets::CopySet::new(copies.len(), members));
        let mut random = Random(0x0bad_cafe_1234_5678);
        let (mut blocked, mut free) = (0, 0);
        for _ in 0..400 {
            let lists = mixed_lists(&mut random, &copies, &set);
            let mut written = Vec::new();
            join_ranges(
                &mut written,
                (0..random.below(4)).map(|_| {
                    let at = 0x1000_0000 + random.below(BLOCK);
                    (at, at + 1 + random.below(64))
                }),
            );
            for steps in &lists {
                let old = steps_stop(&written, steps, false, &mut Vec::new());
                let sum = Summary::of(&deferred(steps.clone_steps()));
                assert!(sum.reads_exact);
                assert_eq!(reads_stop(&written, &sum.reads, false), old);
                if old.is_some() { blocked += 1 } else { free += 1 }
            }
        }
        // Both answers were met.
        assert!(blocked > 20 && free > 20, "{blocked} {free}");
    }

    #[test]
    fn lists_with_refreshes_coming_are_walked_as_before() {
        assert!(wanted(true, false));
        assert!(!wanted(true, true));
        assert!(!wanted(false, false));
    }

    #[test]
    fn deferred_walk_reuses_only_the_matching_counts_without_building() {
        let c = copy(0);
        let mut d = deferred(vec![refresh(&c, 0x1000_0000, 16), Step::Copy(8, 16, 4)]);
        let actual = |d: &Deferred| {
            let mut kinds = [0u64; lean::KINDS];
            for step in d.copies.iter() {
                kinds[step.kind() as usize] += 1;
            }
            kinds
        };
        assert_eq!(walk_kinds(&d, true), None);
        assert!(d.summary.is_none());
        let old = held(&mut d);
        assert_eq!(walk_kinds(&d, false), None);
        assert_eq!(walk_kinds(&d, true), Some(actual(&d)));
        let strong = Arc::strong_count(&old);
        assert_eq!(walk_kinds(&d, true), Some(actual(&d)));
        assert_eq!(Arc::strong_count(&old), strong);
        d.copies.push(refresh(&c, 0x1000_0040, 16));
        assert_eq!(walk_kinds(&d, true), None);
        assert!(Arc::ptr_eq(d.summary.as_ref().unwrap(), &old));
        assert_ne!(actual(&d), old.kinds);
        let rebuilt = held(&mut d);
        assert_eq!(walk_kinds(&d, true), Some(rebuilt.kinds));
    }

    #[test]
    fn front_fallback_skips_length_reads_after_valid_or_rebuilt_summary() {
        let c = copy(0);
        let mut d = deferred(vec![refresh(&c, 0x1000_0000, 16)]);
        let a = held(&mut d);
        let no_length = || std::iter::once_with(|| panic!("summary already supplies front"));
        assert_eq!(a.sig, Sig::of(&d));
        assert!(!refresh::wide_plan_needed(true, || panic!("guard not needed"), 2, no_length()));
        d.copies.push(refresh(&c, 0x1000_0020, 16));
        assert_ne!(a.sig, Sig::of(&d));
        let b = held(&mut d);
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(b.sig, Sig::of(&d));
        assert!(!refresh::wide_plan_needed(true, || panic!("guard not needed"), 2, no_length()));
        // A list with refreshes still to come does not supply a summary.
        assert!(!wanted(true, true));
        assert!(refresh::wide_plan_needed(false, || true, 2, [usize::MAX, 0].into_iter()));
    }

    #[test]
    fn a_held_summary_is_kept_until_the_steps_change() {
        let c = copy(0);
        let mut d = deferred(vec![refresh(&c, 0x1000_0000, 16)]);
        let a = held(&mut d);
        assert!(Arc::ptr_eq(&a, &held(&mut d)));
        d.copies.push(refresh(&c, 0x1000_0020, 16));
        let b = held(&mut d);
        assert!(!Arc::ptr_eq(&a, &b));
        let mut spans = Vec::new();
        b.spans.visit_list(&b.front, |_, from, to| spans.push((from, to)));
        assert_eq!(spans, vec![(0x1000_0000, 0x1000_0030)]);
    }

    #[test]
    fn a_copy_that_grew_in_place_is_not_the_one_summarized() {
        let mut d = deferred(vec![Step::Copy(8, 16, 4)]);
        let a = held(&mut d);
        if let Some(Step::Copy(_, _, n)) = d.copies.last_mut() {
            *n += 4;
        }
        assert!(!Arc::ptr_eq(&a, &held(&mut d)));
        assert!(matches!(held(&mut d).reads[..], [Read::Copy(8, 16, 8)]));
    }

    #[test]
    fn a_changed_list_is_not_the_one_summarized() {
        let c = copy(0);
        let mut d = deferred(vec![refresh(&c, 0x1000_0000, 16)]);
        let s = Summary::of(&d);
        assert_eq!(s.sig, Sig::of(&d));
        // The heap pass's refreshes spliced in later change the steps.
        d.copies.push(refresh(&c, 0x1000_0020, 16));
        assert_ne!(s.sig, Sig::of(&d));
        d.writes.push((0, crate::queue::Written::Value(0), 4));
        assert_eq!(Sig::of(&d).writes, 1);
    }

    /// A trait to copy test steps (steps are not `Clone`: only the kinds the
    /// tests make).
    trait CloneSteps {
        fn clone_steps(&self) -> Vec<Step>;
    }

    impl CloneSteps for Vec<Step> {
        fn clone_steps(&self) -> Vec<Step> {
            self.iter()
                .map(|s| match s {
                    Step::Refresh(c, at, len) => Step::Refresh(c.clone(), *at, *len),
                    Step::GpuWrite(c, at, len) => Step::GpuWrite(c.clone(), *at, *len),
                    Step::Copy(d, s, n) => Step::Copy(*d, *s, *n),
                    Step::Fill(d, s, n, _) => Step::Fill(*d, *s, *n, None),
                    Step::Plane(r, _) => Step::Plane(*r, Box::new(|| {})),
                    Step::Run(_) => Step::Run(Box::new(|| {})),
                    Step::RefreshSet(set) => Step::RefreshSet(set.clone()),
                    _ => unreachable!("the tests make only the steps above"),
                })
                .collect()
        }
    }
}
