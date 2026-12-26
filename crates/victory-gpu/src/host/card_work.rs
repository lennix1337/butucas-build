//! The card's own work of a submission: the compare passes that tell which
//! pieces of a host copy changed, the plan and steps they make, and the
//! work structure the send thread fills.
//! Planned on the submit thread, recorded and sent by the send thread.
//! Guards rule 3: a byte goes to the card once and only if it changed.
//! Neighbours: `card_before`, `card_join`, `card_steps`, `shadow`.

use super::*;

/// What the host keeps for copies in the card's own memory
/// ([`crate::shadow::cards`]): three lists of ours and the compare.
pub(super) struct CardWork {
    /// Before a submission's lists: what changed on the copies' CPU side
    /// goes to their card side. Those not in use: a plan takes one and
    /// gives it back when its submission has run (`Host::card_done`), so
    /// that submissions sent ahead ([`late`]) each have their own.
    pub(super) sync: Vec<Prelude>,
    /// After them, in the same submission: the compare of the declared
    /// ranges with their bytes from before. As `sync`.
    pub(super) check: Vec<Prelude>,
    /// The same as compute lists, for a submission that ends in compute
    /// lists (`VICTORY_ASYNC_COMPUTE`).
    pub(super) check_compute: Vec<Prelude>,
    /// After it ran: the pieces that differ come down.
    pub(super) fetch: Prelude,
    pub(super) root: ID3D12RootSignature,
    pub(super) pso: ID3D12PipelineState,
    /// In diagnostics A/B, the second variant has a different root layout.
    pub(super) alternate: Option<(ID3D12RootSignature, ID3D12PipelineState)>,
    pub(super) primary_joined: bool,
    /// One dword per piece compared, odd where the piece differs: PC
    /// memory, mapped (buffer, mapping, bytes).
    pub(super) differs: (ID3D12Resource, usize, u64),
    /// Where the pieces that differ are fetched to: PC memory, mapped.
    pub(super) fetched: Option<(ID3D12Resource, usize, u64)>,
    pub(super) fetch_idle: fetch_cache::Idle,
    /// The dwords of `differs` taken by plans whose results were not read
    /// yet.
    pub(super) taken: u32,
    /// Plans made and not done with (`Host::card_done`).
    pub(super) out: u32,
    /// The stretches of `differs` (dwords) of plans not done with, by the
    /// plan's number, the oldest first ([`results_ring`]).
    pub(super) live: std::collections::BTreeMap<u64, (u32, u32)>,
    /// The last plan's number.
    pub(super) plans: u64,
}

/// `VICTORY_RESULTS_RING` (off by default, live with `VICTORY_AB`): the
/// compare's results go around the area behind those of the oldest plan
/// still in the air. Without it the area starts again only when no plan is
/// out, which does not happen while the card always has a flight ahead: each
/// time half of it is taken the submitting thread waits until everything
/// has landed (f60tr16: 33 such waits in 190 frames, all in the frames of
/// 24 ms and more, 2.6 ms of each; none in the others).
pub(super) fn results_ring() -> bool {
    crate::toggled_off!("VICTORY_RESULTS_RING")
}

impl CardWork {
    /// Dwords of the results area.
    pub(super) fn dwords(&self) -> u32 {
        (self.differs.2 / 4) as u32
    }

    /// Where the oldest results stand if the area was begun again in front
    /// of them: new ones end before that.
    pub(super) fn wrapped(&self) -> Option<u32> {
        self.live.first_key_value().map(|(_, r)| r.0).filter(|&from| from > self.taken)
    }

    /// Where new results end at most.
    pub(super) fn limit(&self) -> u32 {
        self.wrapped().map_or(self.dwords(), |from| from - 1)
    }

    /// With [`results_ring`]: begins the area again in front of the oldest
    /// results if there is more room than behind the newest.
    pub(super) fn turn(&mut self) {
        if results_ring()
            && self.wrapped().is_none()
            && let Some((_, &(from, _))) = self.live.first_key_value()
            && from > 1
            && from - 1 > self.dwords() - self.taken
        {
            self.taken = 0;
        }
    }

    /// The results of plan `n` were read.
    pub(super) fn read(&mut self, n: u64) {
        self.live.remove(&n);
        self.out = self.out.saturating_sub(1);
        if !relay() || self.out == 0 {
            self.taken = 0;
            self.live.clear();
        } else if results_ring() && self.live.is_empty() {
            self.taken = 0;
        }
    }
    /// The pipeline for the submission's mode, held under CARD_WORK's lock.
    pub(super) fn pipeline(&self, joined: bool) -> (&ID3D12RootSignature, &ID3D12PipelineState) {
        if joined == self.primary_joined {
            (&self.root, &self.pso)
        } else {
            let alternate = self.alternate.as_ref().expect("A/B requested both card compare pipelines");
            (&alternate.0, &alternate.1)
        }
    }
}

// SAFETY: D3D12 objects (free-threaded) and persistent mappings, used only
// under the submission lock.
unsafe impl Send for CardWork {}

pub(super) static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);

/// `VICTORY_CARD_WORK_SIDE` (off by default, live with `VICTORY_AB` in the
/// `ab` build): the relay's landing thread does not wait behind the
/// submitting thread's planning for [`CARD_WORK`]. The planner holds that lock
/// from the start of the compare lists' recording to its end, and the landing
/// thread asked for it twice per flight (p4-1129-1516: `card_done` 938 ms and
/// 376 ms in `relay_card_back`, in 17 s, on the chain between the card
/// finishing and the title being told). With the switch: (1) the results
/// area's address and size are fixed when the work is made, and
/// [`Host::relay_card_back`] reads them from [`CARD_DIFFERS`] without the
/// lock; (2) [`Host::card_done`] tries the lock, and when the planner holds it
/// leaves its lists in [`RETURNED`] (the lists' type is asked before, outside
/// any lock), which the next plan takes in before it uses the pools or
/// `taken` ([`absorb_returned`]). Lock order: `RETURNED` is taken alone, or
/// inside `CARD_WORK` by the planner; nothing takes `CARD_WORK` inside it.
pub(super) fn card_work_side() -> bool {
    crate::toggled_off!("VICTORY_CARD_WORK_SIDE")
}

/// The compare's results area (mapping address, size in bytes), set once by
/// [`Host::card_ready`] when [`CARD_WORK`] is made; 0 until then. It never
/// changes after, so the relay's reads of it need no lock.
pub(super) static CARD_DIFFERS: (std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicU64) =
    (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicU64::new(0));

/// Lists of plans done with while the planner held [`CARD_WORK`]: the plans'
/// numbers, and the lists (compare list, compute
/// queue, list), one entry per list of a plan.
pub(super) static RETURNED: Mutex<(Vec<u64>, Vec<(bool, bool, Prelude)>)> = Mutex::new((Vec::new(), Vec::new()));
/// Nonzero while [`RETURNED`] holds something, so that a plan with nothing
/// returned pays one load.
pub(super) static RETURNED_N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Takes in what [`Host::card_done`] left aside, as it would have done: the
/// lists go back to their pools, and the plans are no longer out. With
/// [`CARD_WORK`]'s lock held, before the pools or `taken` are used.
pub(super) fn absorb_returned(work: &mut CardWork) {
    if RETURNED_N.load(Ordering::Acquire) == 0 {
        return;
    }
    let (plans, lists) = {
        let mut returned = RETURNED.lock().unwrap_or_else(|e| e.into_inner());
        RETURNED_N.store(0, Ordering::Release);
        (std::mem::take(&mut returned.0), std::mem::take(&mut returned.1))
    };
    return_lists(work, lists);
    for n in plans {
        work.read(n);
    }
}

/// The lists of a plan done with, back to the pools of `work`.
pub(super) fn return_lists(work: &mut CardWork, lists: impl IntoIterator<Item = (bool, bool, Prelude)>) {
    for (check, compute, list) in lists {
        match (check, compute) {
            (true, false) => work.check.push(list),
            (true, true) => work.check_compute.push(list),
            (false, _) => work.sync.push(list),
        }
    }
}

/// The hash [`CARD_COMPARE`] gives of a piece with its flag.
#[cfg(test)]
pub(crate) fn piece_hash(bytes: &[u8]) -> u32 {
    torn::hash(bytes)
}

/// One pass of [`CARD_COMPARE`] over a span's pieces, into `differs` from
/// dword `at` on (`mode` as the shader's `compare`): a group per piece, in
/// parts a dispatch can hold.
///
/// # Safety
/// The list is open with the compare's root signature, pipeline and buffers
/// set, and the pieces lie in the buffer.
pub(super) unsafe fn card_pass(list: &ID3D12GraphicsCommandList, span: &crate::shadow::CardSpan, size: u32, at: u32, mode: u32) {
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut done = 0;
    while done < span.pieces {
        let n = (span.pieces - done).min(MOST);
        let constants = [span.first + done, span.skew, size, n, (at + done) * 4, mode];
        // SAFETY: the caller's.
        unsafe {
            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            list.Dispatch(n, 1, 1);
        }
        done += n;
    }
}

/// Whether the pieces hashed again after ranges were sent up to a copy in
/// the card's memory are hashed in runs of pieces that touch, each piece
/// once (`VICTORY_CARD_REHASH_RUNS=1`; off by default), and not in a pass
/// per range sent up.
///
/// These passes are ours, they run on the card before every submission's
/// lists: a pass takes the time of one piece however few its pieces are.
/// Run 102 sent up 514 ranges a frame: 514 such passes. The same pieces are hashed either way;
/// a piece hashed when it need not be, or not hashed when it should, costs
/// a fetch that finds nothing and loses no shader write.
pub(super) fn rehash_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_REHASH_RUNS").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line, of our own passes over copies in the
/// card's memory: hash passes after ranges were sent up, the pieces they
/// hashed, and compare passes after the lists.
pub(super) static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether what shaders wrote to copies in the card's memory is merged
/// into title memory on several threads (`VICTORY_WIDE_MERGE=1`; off by
/// default). The pieces the card's compare found differing come down in
/// one fetch and were then merged one after the other on the thread that
/// settles: about 630 pieces and 40 MB a frame (run 104), each compared
/// with the copy's CPU side byte by byte and put into title memory through
/// the kernel. A piece is its own bytes of its copy and of title memory,
/// so eight threads take an eighth of them each. (Not with [`relay`], whose
/// landings do not come here: `crate::land` has threads of its own.)
pub(super) fn wide_merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WIDE_MERGE").is_some_and(|v| v == "1"))
}

/// Opt-in receipt counts: aliased piece slots and wholly omitted runs
/// (planned), and actual groups passed to the compare dispatcher (recorded).
pub(super) static SHARED_COMPARE: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub(super) fn compare_share_census() -> bool {
    crate::switch::card_compare_share() || crate::switch::card_compare_share_census()
}

/// Allocate the result slots for a sorted disjoint span. The preceding
/// span, if supplied, is a compared range of the exact same live copy,
/// in this plan, using the same mode-2 whole-piece compare. Only the
/// boundary piece may be shared. The bytes declared by each range are
/// retained; no hole is turned into a declaration. Returns (slot, number
/// of leading groups already represented, exclusive end of allocation).
pub(super) fn compare_slots(
    previous: Option<(crate::shadow::CardSpan, u32)>,
    span: crate::shadow::CardSpan,
    at: u32,
    limit: u32,
) -> Option<(u32, u32, u32)> {
    if span.pieces == 0 {
        return None;
    }
    let share = u32::from(previous.is_some_and(|(p, slot)| {
        p.pieces != 0
            && p.mark == crate::marks::NONE
            && span.mark == crate::marks::NONE
            && p.skew == span.skew
            && p.to <= span.from
            && p.first.checked_add(p.pieces).is_some_and(|end| end.checked_sub(1) == Some(span.first))
            && slot.checked_add(p.pieces) == Some(at)
    }));
    let slot = at.checked_sub(share)?;
    let end = at.checked_add(span.pieces - share)?;
    (end <= limit).then_some((slot, share, end))
}

/// GPU-only span: the original range is still used by landing. A shared
/// result prefix is never dispatched again; the result lives in the same
/// plan's ring allocation as the preceding range.
fn physical_compare_span(
    mut span: crate::shadow::CardSpan,
    at: u32,
    shared: u32,
) -> Option<(crate::shadow::CardSpan, u32)> {
    if shared >= span.pieces {
        return None;
    }
    if shared != 0 {
        debug_assert_eq!(span.mark, crate::marks::NONE);
        span.first += shared;
        span.pieces -= shared;
        // card_passes uses piece indices, skew and mark; leave the
        // original title byte limits intact in the logical CardRange.
    }
    Some((span, at + shared))
}

/// One declared range of a copy in the card's memory, in a submission.
pub(super) struct CardRange {
    pub(super) shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// As declared (title addresses), for the statistics.
    pub(super) declared: (usize, usize),
    pub(super) span: crate::shadow::CardSpan,
    /// Its first piece's dword in the compare's results.
    pub(super) at: u32,
    /// Whether the card compares it; else every piece is fetched.
    pub(super) compared: bool,
    /// Leading result already emitted by the preceding range of this copy.
    pub(super) shared_compare_prefix: u32,
    /// Looked at by `crate::picked`, and not declared: what is found changed
    /// there was written through a view nobody declared. Not landed.
    pub(super) picked: bool,
}

impl CardRange {
    pub(super) fn physical_compare(&self) -> Option<(crate::shadow::CardSpan, u32)> {
        self.compared.then(|| physical_compare_span(self.span, self.at, self.shared_compare_prefix)).flatten()
    }
}

#[cfg(test)]
mod shared_compare_tests {
    use super::*;
    fn span(from: u32, to: u32, first: u32, pieces: u32) -> crate::shadow::CardSpan {
        crate::shadow::CardSpan { from, to, first, pieces, skew: 0, mark: crate::marks::NONE }
    }

    #[test]
    fn disjoint_ranges_share_one_boundary_without_declaring_the_hole() {
        let a = span(4, 16, 0, 1);
        let b = span(48, 64, 0, 1);
        let c = span(128, 65540, 0, 2);
        let (a_at, a_skip, end) = compare_slots(None, a, 9, 11).unwrap();
        assert_eq!((a_at, a_skip, end), (9, 0, 10));
        let (b_at, b_skip, end) = compare_slots(Some((a, a_at)), b, end, 11).unwrap();
        assert_eq!((b_at, b_skip, end), (9, 1, 10));
        assert_eq!(physical_compare_span(b, b_at, b_skip), None);
        let (c_at, c_skip, end) = compare_slots(Some((b, b_at)), c, end, 11).unwrap();
        assert_eq!((c_at, c_skip, end), (9, 1, 11));
        let (physical, at) = physical_compare_span(c, c_at, c_skip).unwrap();
        assert_eq!((physical.first, physical.pieces, at), (1, 1, 10));
        assert_eq!((a.from, a.to, b.from, b.to, c.from, c.to), (4, 16, 48, 64, 128, 65540));
        // Both earlier partial ranges refer to the same result. The
        // physical groups and ring allocation cover each piece once.
        let flags = [(1, a.first, true), (1, b.first, true), (1, c.first, true), (1, c.first + 1, false)];
        assert_eq!(crate::host::flagged_pieces(flags), vec![(1, 0)]);
    }

    #[test]
    fn refuses_marks_overlap_skew_noncontiguous_or_missing_previous_and_overflow() {
        let a = span(4, 16, 0, 1);
        let b = span(32, 48, 0, 1);
        let mut marked = b;
        marked.mark = 7;
        let mut skewed = b;
        skewed.skew = 4;
        for next in [marked, skewed, span(8, 48, 0, 1), span(65536, 65540, 1, 1)] {
            assert_eq!(compare_slots(Some((a, 9)), next, 10, 11), Some((10, 0, 11)));
        }
        assert_eq!(compare_slots(Some((a, 7)), b, 10, 11), Some((10, 0, 11)));
        assert_eq!(compare_slots(None, b, 10, 11), Some((10, 0, 11)));
        assert_eq!(compare_slots(None, b, 10, 10), None);
        assert_eq!(compare_slots(Some((a, 9)), span(32, 65540, 0, 2), 10, 10), None);
        assert_eq!(compare_slots(None, b, u32::MAX, u32::MAX), None);
        assert_eq!(compare_slots(Some((a, 9)), b, 10, 10), Some((9, 1, 10)));
    }
}

impl CardPlan {
    /// `crate::picked` is told where what it looked at changed, by the
    /// compare's results.
    pub(super) fn picked_found(&self, differs: &[u32]) {
        for r in self.ranges.iter().filter(|r| r.picked) {
            let changed = (0..r.span.pieces).find(|p| differs.get((r.at + p) as usize).is_some_and(|&d| torn::flagged(d)));
            if let Some(p) = changed {
                crate::picked::found(&r.shadow, r.shadow.card_piece(&r.span, p).0);
            }
        }
    }
}

/// What changed of the CPU sides of copies in the card's memory, and the
/// number of the send it goes up with ([`QUEUE_ORDER`]).
pub(super) type CardTaken = (u64, Vec<(std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)>);

/// Whether this is the thread that sends submissions ([`send_thread`]).
pub(crate) fn on_send_thread() -> bool {
    send_thread::here()
}

/// Takes them, numbered by `order` (with [`relay`]).
pub(super) fn card_taken(order: Option<&mut u64>) -> CardTaken {
    let sent_as = order.map_or(0, |order| {
        *order += 1;
        *order
    });
    let gathering = crate::timeline::span("copies in the card's memory: what changed");
    let clock = std::time::Instant::now();
    let dirty = crate::shadow::card_dirty(sent_as);
    lean::card_part(lean::CardPart::Dirty, clock);
    card_part(CardPart::WhatChanged, clock);
    gathering.end();
    (sent_as, dirty)
}

/// A place for the card plan of a flight the send thread prepares the rest of
/// ([`send_thread::card_behind`]).
pub(super) type CardLate = std::sync::Arc<Mutex<Option<CardPlan>>>;

/// Flights that have run: their plans, where the send thread made them.
pub(super) fn resolve_cards(items: &mut [Late]) {
    for item in items {
        if let Late::Run(flight) = item
            && let Some(late) = flight.card_late.take()
        {
            flight.card = late.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}

/// What a submission does for copies in the card's memory.
pub(super) struct CardPlan {
    pub(super) ranges: Vec<CardRange>,
    /// Declared pieces left out of the compare, their memory never committed
    /// ([`crate::lazy::unread`]); looked at again at the landing.
    pub(super) unread: Vec<crate::lazy::unread::Unread>,
    /// The compare, run after the submission's lists.
    pub(super) check: Option<ID3D12CommandList>,
    /// The copies whose card side was brought up to date, alive until the
    /// submission has run.
    pub(super) _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    /// The lists of ours the plan recorded (whether the compare, the
    /// list), given back by `Host::card_done`.
    pub(super) lists: Vec<(bool, Prelude)>,
    /// With [`relay`]: the number of the send to copies in the card's memory
    /// that the submission ran behind ([`QUEUE_ORDER`]).
    pub(super) sent_as: u64,
    /// With [`upcheck`]: the look at what it sent up.
    pub(super) looks: Option<upcheck::Looks>,
    /// With [`send`]: the memory its sends come from.
    pub(super) sends: Option<send::Memory>,
    /// With [`upq`]: the copy list and buffer what went up came through.
    pub(super) up: Option<upq::Slot>,
    /// With `VICTORY_ASYNC_COMPUTE`: the value of its fence between the
    /// queues behind the list that sends; the compute lists wait for it.
    pub(super) sent_ld: Option<u64>,
    /// With the store marks' check: the marked programs' hashes by the copy (address) whose
    /// ranges they declared.
    pub(super) programs: Vec<(usize, String)>,
    /// With the store marks' check: the views marked programs store through ([`Deferred::marked_views`]).
    pub(super) views: Vec<(usize, u64, u64)>,
    /// Its number in [`CardWork::live`].
    pub(super) results: u64,
}

/// One piece of submission-time work, in recorded order.
pub(super) enum Step {
    /// A copy into title memory (destination, source, bytes): the title's
    /// buffer copies, which later refreshes must see.
    Copy(usize, usize, usize),
    /// A copy of title memory into the list's own upload memory, and how
    /// the card could bring the bytes instead.
    Fill(usize, usize, usize, Option<card_steps::FillTo>),
    /// Brings a range (address, bytes) of a buffer's host copy up to date:
    /// once per submission, whichever lists ask, until a `Copy` or `Run`
    /// intervenes.
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Work that may write title memory.
    Run(Box<dyn Fn() + Send>),
    /// Work that writes host memory only, and the title memory it reads
    /// (from, to; empty for none).
    Host(Box<dyn Fn() + Send>, (usize, usize)),
    /// Shaders write a range (address, bytes) of a buffer's host copy.
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Brings a texture's staging buffer up to date: once per submission,
    /// whichever lists sample it, until a `Copy` or `Run` intervenes.
    Texture(std::sync::Arc<crate::texture::Staging>),
    /// Reads a CPU-written linear movie plane into a per-list upload buffer.
    Plane((usize, usize), Box<dyn Fn() + Send>),
    /// A title buffer copy that the list does on the card ([`place`]): what
    /// is done on the CPU for it.
    Placed(place::Placed),
    /// The refreshes of every member of the set, as `Step::Refresh(shadow,
    /// at, len)` for each in member order would have been
    /// (`VICTORY_REFRESH_SET`, host/sets.rs).
    RefreshSet(std::sync::Arc<sets::CopySet>),
}

impl Step {
    /// The kind of step, for the census of a submission's steps
    /// ([`lean::census`]).
    pub(super) fn kind(&self) -> lean::Kind {
        match self {
            Step::Copy(..) => lean::Kind::Copy,
            Step::Fill(..) => lean::Kind::Fill,
            Step::Refresh(..) => lean::Kind::Refresh,
            Step::RefreshSet(_) => lean::Kind::RefreshSet,
            Step::Run(_) => lean::Kind::Run,
            Step::Host(..) => lean::Kind::Host,
            Step::GpuWrite(..) => lean::Kind::GpuWrite,
            Step::Texture(_) => lean::Kind::Texture,
            Step::Plane(..) => lean::Kind::Plane,
            Step::Placed(_) => lean::Kind::Placed,
        }
    }
}

/// A list's steps. Reading is as a `Vec`'s; every way of changing them
/// ([`Steps::push`], [`Steps::last_mut`], [`Steps::splice`]) moves `epoch`, so
/// that what was worked out from them (`summary::Summary`) can tell they
/// changed even when their number did not (a copy that grows in place).
///
/// The invariant the summary relies on: nothing records into a closed list;
/// after the close only [`HostList::take_coming`] adds steps (with
/// `VICTORY_COMING_LATE`), and it goes through here.
#[derive(Default)]
pub(super) struct Steps {
    pub(super) steps: Vec<Step>,
    pub(super) epoch: u64,
    /// A deferred insertion at this position prevents merging a later
    /// title copy into a step preceding that insertion.
    pub(super) merge_floor: usize,
}

impl Steps {
    pub(super) fn push(&mut self, step: Step) {
        self.epoch += 1;
        self.steps.push(step);
    }

    pub(super) fn last_mut(&mut self) -> Option<&mut Step> {
        self.epoch += 1;
        self.steps.last_mut()
    }

    pub(super) fn splice(&mut self, at: usize, found: impl IntoIterator<Item = Step>) {
        self.epoch += 1;
        self.steps.splice(at..at, found);
    }
}

impl std::ops::Deref for Steps {
    type Target = Vec<Step>;
    fn deref(&self) -> &Vec<Step> {
        &self.steps
    }
}

impl<'a> IntoIterator for &'a Steps {
    type Item = &'a Step;
    type IntoIter = std::slice::Iter<'a, Step>;
    fn into_iter(self) -> Self::IntoIter {
        self.steps.iter()
    }
}

impl Host {
    /// The card's clock ([`CARD_CLOCK_US`]), made at the first send.
    pub(super) fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                // SAFETY: a plain fence on our device.
                let fence = unsafe { self.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
                Some(CardClock {
                    fence,
                    state: Mutex::new((0, None)),
                    sent: std::sync::Condvar::new(),
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("victory-card-clock".into()).spawn(move || card_clock_watch(clock)) {
                tracing::warn!(error = %e, id = "E-GPU-HOST-THREAD-CARD-S-CLOCK", "no thread for the card's clock: the frame line's idle times stay 0");
            }
        });
        Some(clock)
    }

    /// Lists of ours just went to the queue: the clock's signal goes
    /// behind them, and an idle stretch of the card, if one was under way,
    /// ends here ([`CARD_CLOCK_US`]).
    pub(super) fn card_sent(&self) {
        let Some(clock) = self.card_clock() else {
            return;
        };
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        // SAFETY: our queue and the clock's fence.
        let _ = unsafe { self.queue.Signal(&clock.fence, state.0) };
        if let Some((since, worked_then)) = state.1.take() {
            CARD_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
            CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
        }
        drop(state);
        clock.sent.notify_one();
    }

    /// Whether the host has what copies in the card's memory need (three
    /// lists and the compare); made at the first ask. A copy goes to the
    /// card's memory only if it has.
    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| match self.make_card_work() {
            Ok(work) => {
                CARD_DIFFERS.1.store(work.differs.2, Ordering::Release);
                CARD_DIFFERS.0.store(work.differs.1, Ordering::Release);
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-HOST-COPIES-CARD-S", "no host copies in the card's memory: the compare could not be made");
                false
            }
        })
    }

    pub(super) fn make_card_work(&self) -> windows::core::Result<CardWork> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let make_pipeline = |joined: bool| -> windows::core::Result<(ID3D12RootSignature, ID3D12PipelineState)> {
            // (With the store marks, the joined compare also reads and clears them.)
            let marked;
            let source: &str = if joined && crate::marks::loaded() {
                marked = card_join::compare_runs_marked(crate::marks::check());
                &marked
            } else if joined {
                CARD_COMPARE_RUNS
            } else {
                CARD_COMPARE
            };
            let pages;
            let source = if subpage::mode() != subpage::Mode::Off {
                pages = subpage::source(source, joined && crate::marks::loaded());
                pages.as_str()
            } else {
                source
            };
            let mut code: Option<ID3DBlob> = None;
            // SAFETY: source and names are valid for the call; the out
            // pointer owns the compiled blob until pipeline creation ends.
            unsafe {
                D3DCompile(
                    source.as_ptr().cast(), source.len(), windows::core::s!("card compare"),
                    None, None, windows::core::s!("main"), windows::core::s!("cs_5_1"),
                    0, 0, &mut code, None,
                )?;
            }
            let code = code.ok_or_else(windows::core::Error::empty)?;
            // SAFETY: bytes belong to the compiled blob and remain live
            // until CreateComputePipelineState returns.
            unsafe {
                let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
                let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes)?;
                let pso: ID3D12PipelineState = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: bytes.as_ptr().cast(),
                        BytecodeLength: bytes.len(),
                    },
                    ..Default::default()
                })?;
                #[cfg(feature = "ab")]
                name(&pso, || crate::replay::COMPARE.into());
                Ok((root, pso))
            }
        };
        let primary_joined = pass_join();
        let (root, pso) = make_pipeline(primary_joined)?;
        #[cfg(feature = "ab")]
        let alternate = if crate::ab::bit("VICTORY_CARD_PASS_JOIN").is_some() {
            Some(make_pipeline(!primary_joined)?)
        } else {
            None
        };
        #[cfg(not(feature = "ab"))]
        let alternate = None;
        let list = || self.make_prelude().ok_or_else(windows::core::Error::empty);
        // A megabyte of results: 262,144 pieces, 16 GB of declared ranges
        // in one submission.
        const RESULTS: u64 = 1 << 20;
        let (differs, data) = self.shared_buffer(RESULTS).ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        Ok(CardWork {
                sync: vec![list()?],
                check: vec![list()?],
                check_compute: Vec::new(),
                fetch: list()?,
                root,
                pso,
                alternate,
                primary_joined,
                differs: (differs, data as usize, RESULTS),
                fetched: None,
                fetch_idle: Default::default(),
                taken: 0,
                out: 0,
                live: Default::default(),
                plans: 0,
        })
    }
}
