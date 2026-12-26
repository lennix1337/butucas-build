//! Submission refresh planning and execution (`Batch`), unifying the front
//! refresh pass (`Batch::refresh_front`) and mid-submission flushes
//! (`Batch::flush`) into one shared execution path.

use std::sync::Arc;
use std::sync::OnceLock;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use crate::shadow::Shadow;
use crate::texture::Staging;

use super::{ByCopy, HostList, PREPARING, Step, beside, copy_mapped, joins_asked, lean, sets, watch_lazy};
#[cfg(feature = "diagnostics")]
use super::SPLIT;

/// Since the last frame-rate line: flushes of refreshes, their refreshes,
/// those known to copy nothing, and those done on several threads.
#[cfg(feature = "diagnostics")]
pub(super) struct FlushStats {
    pub(super) flushes: AtomicU64,
    pub(super) spans: AtomicU64,
    pub(super) known_clean: AtomicU64,
    pub(super) wide_spans: AtomicU64,
}

#[cfg(feature = "diagnostics")]
impl FlushStats {
    const fn new() -> Self {
        Self {
            flushes: AtomicU64::new(0),
            spans: AtomicU64::new(0),
            known_clean: AtomicU64::new(0),
            wide_spans: AtomicU64::new(0),
        }
    }

    pub(super) fn take_per_frame(&self, frames: f64) -> [f64; 4] {
        [
            self.flushes.swap(0, Ordering::Relaxed) as f64 / frames,
            self.spans.swap(0, Ordering::Relaxed) as f64 / frames,
            self.known_clean.swap(0, Ordering::Relaxed) as f64 / frames,
            self.wide_spans.swap(0, Ordering::Relaxed) as f64 / frames,
        ]
    }
}

#[cfg(feature = "diagnostics")]
pub(super) static FLUSHES: FlushStats = FlushStats::new();

/// Diagnostics: where the refreshes of a frame's flushes go, summed over
/// every thread that does them, each thread counting on a line of its own.
#[cfg(feature = "diagnostics")]
pub(super) mod rstat {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
    pub(super) const KNOWN: usize = 0;
    pub(super) const NOT_KNOWN: usize = 1;
    pub(super) const UPDATE: usize = 2;
    pub(super) const WIDE: usize = 3;
    pub(super) const WIDES: usize = 4;
    pub(super) const ASK: usize = 5;
    pub(super) const SIEVE: usize = 6;
    pub(super) const SIEVED: usize = 7;
    pub(super) const UPDATES: usize = 8;
    pub(super) const WIDE_SPANS: usize = 9;
    pub(super) const MEMO_YES: usize = 10;
    pub(super) const MEMO_NO: usize = 11;
    pub(super) const FRAMES: usize = 12;
    pub(super) const EMPTY: usize = 13;
    pub(super) const EMPTIES: usize = 14;
    pub(super) const LONGEST: usize = 15;
    pub(super) const CHECKED: usize = 16;
    pub(super) const DIFFERED: usize = 17;
    pub(super) const BYTES: usize = 18;
    pub(super) const HOT: usize = 19;
    pub(super) const HOT_BYTES: usize = 20;
    pub(super) const FILLS: usize = 21;
    pub(super) const FILLS_MERGED: usize = 22;
    const N: usize = 24;

    #[repr(align(64))]
    struct Line([AtomicU64; N]);

    /// A line to a thread on each side of [`super::refresh_memo`]: one A/B
    /// run tells both.
    static LINES: [[Line; 32]; 2] = [const { [const { Line([const { AtomicU64::new(0) }; N]) }; 32] }; 2];
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static MINE: usize = NEXT.fetch_add(1, Relaxed) % 32;
    }

    pub(super) fn add(what: usize, n: u64) {
        let side = super::refresh_memo() as usize;
        MINE.with(|&i| LINES[side][i].0[what].fetch_add(n, Relaxed));
    }

    pub(super) fn most(what: usize, n: u64) {
        let side = super::refresh_memo() as usize;
        MINE.with(|&i| LINES[side][i].0[what].fetch_max(n, Relaxed));
    }

    pub(super) fn ns(what: usize, since: std::time::Instant) {
        add(what, since.elapsed().as_nanos() as u64);
    }

    pub(in crate::host) fn line(_frames: f64) {
        for (side, lines) in LINES.iter().enumerate() {
            let mut sum = [0u64; N];
            for line in lines {
                for (k, (s, n)) in sum.iter_mut().zip(&line.0).enumerate() {
                    let n = n.swap(0, Relaxed);
                    *s = if k == LONGEST { (*s).max(n) } else { *s + n };
                }
            }
            if sum[FRAMES] == 0 {
                continue;
            }
            let frames = sum[FRAMES] as f64;
            let ms = |i: usize| sum[i] as f64 / 1e6 / frames;
            let n = |i: usize| sum[i] as f64 / frames;
            tracing::info!(
                "refreshes per frame (VICTORY_REFRESH_MEMO {} over {frames:.0} frames), all threads: {:.2} ms telling spans known to copy nothing, {:.2} ms asking of those that were not, \
                 {:.2} ms in {:.0} refreshes; the submitting thread {:.2} ms in the threads' work given {:.0} times ({:.0} spans), \
                 {:.2} ms asking ahead, {:.2} ms asking {:.0} spans itself first; memo {:.0} told, {:.0} not; {:.2} ms in {:.0} \
                 refreshes that copied nothing, {:.1} MB copied, the longest refresh {:.2} ms; of the memo's told {:.1} asked again, {:.2} \
                 of them not found known; {:.1} spans started first as hot (VICTORY_REFRESH_HOT_FIRST), {:.1} MB they took last time;                  {:.0} fills noted, {:.0} of them joined to the one before (VICTORY_FILL_MERGE)",
                if side == 1 { "on" } else { "off" },
                ms(KNOWN),
                ms(NOT_KNOWN),
                ms(UPDATE),
                n(UPDATES),
                ms(WIDE),
                n(WIDES),
                n(WIDE_SPANS),
                ms(ASK),
                ms(SIEVE),
                n(SIEVED),
                n(MEMO_YES),
                n(MEMO_NO),
                ms(EMPTY),
                n(EMPTIES),
                n(BYTES) / 1e6,
                sum[LONGEST] as f64 / 1e6,
                n(CHECKED),
                n(DIFFERED),
                n(HOT),
                n(HOT_BYTES) / 1e6,
                n(FILLS),
                n(FILLS_MERGED),
            );
        }
    }
}

/// Diagnostics: the title's present is over (for the refreshes' line).
#[cfg(feature = "diagnostics")]
pub(crate) fn refresh_frame() {
    rstat::add(rstat::FRAMES, 1);
}

/// Whether a submission's refreshes of host copies run on several threads
/// (`VICTORY_WIDE_REFRESH=0` disables it; `=1` forces it).
pub(super) fn wide_refresh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wide_refresh_enabled(
            std::env::var("VICTORY_WIDE_REFRESH").ok().as_deref(),
            Some(crate::cpus::logical()),
        )
    })
}

fn wide_refresh_enabled(setting: Option<&str>, logical_cpus: Option<usize>) -> bool {
    match setting {
        Some("1") => true,
        Some("0") => false,
        _ => logical_cpus.is_some_and(|n| n >= 4),
    }
}

/// Whether the copies that a submission's shaders write are brought up to
/// date together, on several threads, ahead of its steps
/// (`VICTORY_REFRESH_AHEAD=0`: each before the step that gives it to them).
pub(super) fn ahead_of_writes() -> bool {
    crate::toggled!("VICTORY_REFRESH_AHEAD") && wide_refresh() && crate::watch::light()
}

/// Whether the spans a submission refreshes are asked about in runs, the
/// journal held once for a run (`VICTORY_FRONT_RUNS=1`; off by default).
fn front_runs() -> bool {
    crate::toggled_off!("VICTORY_FRONT_RUNS")
}

/// Whether a flush of refreshes tells the spans known to copy nothing from
/// what each copy's last question found (`VICTORY_REFRESH_MEMO=1`; off by
/// default).
fn refresh_memo() -> bool {
    crate::toggled_off!("VICTORY_REFRESH_MEMO")
}

/// Whether [`Batch::add`] remembers the last range of `ahead` that held a
/// refresh and answers the next refreshes of that copy from it
/// (`VICTORY_ADD_MEMO=0` probes the table every time, as before). Same answer
/// either way: the memo is a copy of one entry of the table, cleared by every
/// change of the table, and only the submitting thread touches either.
/// The walk over the steps makes some 20,000 such refreshes a frame, most of
/// them following another of the same copy.
fn add_memo() -> bool {
    crate::toggled!("VICTORY_ADD_MEMO")
}

/// Whether a flush decides which of its spans copy nothing cheaply
/// (`VICTORY_CLEAN_FAST=1`; off by default; read at every flush, so one run's
/// A/B flips it: `VICTORY_AB=<s>,VICTORY_CLEAN_FAST`).
///
/// What it was (profile of a 15 s walk in the world, 33 ms frames, 96 s of
/// CPU on all threads): `known_new` of each span, on the pool's threads or
/// the submitting thread, is 1.3 % of all samples, `watch::nothing_new` 0.8 %,
/// and the btree walks of the journal's notes (`Notes::each`) most of the
/// rest of it. A span asked costs the journal's shared lock (one atomic
/// write on a line every thread writes), the copy's `copied` and `pending`
/// locks and a walk of every note the journal holds for its pages, to hear in
/// 92 % of the cases (run memo-ab2) that nothing changed.
///
/// What it is: the answer a copy gave last time ([`Shadow::nothing_new_since`],
/// the memo `VICTORY_REFRESH_MEMO` made, whose threads' time fell from 9.0-9.5
/// ms a frame to 0.5 ms with it) is used first, in every flush of the front
/// on the threads in runs of 32 spans under one look at the journal, and in a
/// small flush on the submitting thread under one look for all its spans
/// where each took the journal's lock alone. Unlike the memo switch the
/// submitting thread is not made to ask the memo of a front's spans before the
/// threads are given them (which cost it 1.9 ms there), and the memo's
/// question is answered from one load per 256 KiB where the span is clean
/// ([`crate::watch::noted_since`], the groups table) instead of one per 4
/// KiB, for spans up to 4 GiB instead of 256 MiB.
///
/// No byte moves differently: a span is left out only where the copy said
/// last time that it is as the title's memory is and no page of it was noted
/// since; where the memo cannot tell, the question is asked as before.
fn clean_fast() -> bool {
    crate::toggled_off!("VICTORY_CLEAN_FAST")
}

/// Whether a flush gives the threads its long spans first, each a piece of
/// work of its own (`VICTORY_REFRESH_BIG_FIRST=1`; off by default).
fn big_first() -> bool {
    crate::toggled_off!("VICTORY_REFRESH_BIG_FIRST")
}

/// Whether everything a submission refreshes is brought up to date in one go,
/// on several threads, ahead of its steps (`VICTORY_REFRESH_FRONT=1`, and with
/// `VICTORY_JOIN_PARTS`).
pub(super) fn refresh_front() -> bool {
    ahead_of_writes() && (joins_asked().0 > 1 || crate::toggled_off!("VICTORY_REFRESH_FRONT"))
}

/// Whether the fills of a submission's upload memory are done together on
/// several threads (`VICTORY_WIDE_FILLS=0`: one after the other).
pub(super) fn wide_fills() -> bool {
    crate::toggled!("VICTORY_WIDE_FILLS") && wide_refresh()
}

/// Whether fills that follow each other in both memories are done as one
/// copy ([`Batch::note_fill`], `VICTORY_FILL_MERGE=1`, off by default, live).
fn fill_merge() -> bool {
    crate::toggled_off!("VICTORY_FILL_MERGE")
}

/// Whether a submission's textures are brought up to date on several threads
/// (`VICTORY_WIDE_TEXTURES=0`: one after the other).
pub(super) fn wide_textures() -> bool {
    crate::toggled!("VICTORY_WIDE_TEXTURES") && wide_refresh()
}

/// A flush of more spans than this tells those known to copy nothing on
/// the threads beside, with the copies to refresh.
const FEW_SPANS: usize = 256;

/// The most spans of a flush that [`drop_known`] looks at on the submitting
/// thread: [`FEW_SPANS`], or with `VICTORY_SIEVE_WIDE=1` (off by default;
/// read per call, so `VICTORY_AB=<s>,VICTORY_SIEVE_WIDE` flips it live and it
/// is safe to flip at any time) [`MANY_SPANS`].
///
/// A front of some 900 spans, 90 % of which copy nothing, was spread over
/// the helpers in runs of 32: a wake of each helper (the wakes were 5 % of
/// the submitting thread) and a join, for some 100 us of looks at the memo.
/// Looked at here, in one pass with the journal held once (the same
/// questions as the helpers ask, [`told_known`], after the same asking), what
/// is left is the few spans that copy, and `execute_refresh_batch` sees
/// that few. The question and the spans left are the same as before; only
/// which thread asks changes.
fn few_spans() -> usize {
    if crate::toggled_off!("VICTORY_SIEVE_WIDE") { MANY_SPANS } else { FEW_SPANS }
}

/// [`few_spans`] with `VICTORY_SIEVE_WIDE`.
const MANY_SPANS: usize = 4096;

/// With [`refresh_memo`], of a flush of [`few_spans`] spans or fewer: those
/// its memo tells to copy nothing are let go from `spans` on the submitting
/// thread.
fn drop_known(spans: &mut Vec<(Arc<Shadow>, usize, usize)>) {
    if spans.is_empty() || spans.len() > few_spans() || !crate::watch::light() || !refresh_memo() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let (began, all) = (std::time::Instant::now(), spans.len());
    // (Asked with the journal held, and let go after it: a copy whose last
    // holder this is may take the journal as it goes.)
    let keep: Vec<bool> = {
        let look = crate::watch::look();
        spans.iter().map(|(shadow, from, to)| !told_known(&look, shadow, *from, *to)).collect()
    };
    let mut keep = keep.into_iter();
    spans.retain(|_| keep.next().unwrap_or(true));
    #[cfg(feature = "diagnostics")]
    {
        rstat::ns(rstat::SIEVE, began);
        rstat::add(rstat::SIEVED, all as u64);
        FLUSHES.known_clean.fetch_add((all - spans.len()) as u64, Ordering::Relaxed);
    }
}

/// With [`refresh_memo`] (`false` without): whether the memo of `shadow`
/// tells `[from, to)` known to copy nothing.
fn told_known(look: &crate::watch::Look, shadow: &Shadow, from: usize, to: usize) -> bool {
    if !(refresh_memo() || clean_fast()) {
        return false;
    }
    let told = shadow.nothing_new_since(look, from, to - from);
    crate::native_r2::refresh_looked(from, told);
    #[cfg(feature = "diagnostics")]
    {
        rstat::add(if told { rstat::MEMO_YES } else { rstat::MEMO_NO }, 1);
        static NTH: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if told && NTH.fetch_add(1, Ordering::Relaxed).is_multiple_of(64) {
            rstat::add(rstat::CHECKED, 1);
            if !shadow.nothing_new_in(look, from, to - from) {
                rstat::add(rstat::DIFFERED, 1);
            }
        }
    }
    told
}

/// With [`big_first`]: the spans of 1 MiB or more put first, in one pass;
/// how many they are (0 without).
fn longest_first(spans: &mut [(Arc<Shadow>, usize, usize)]) -> usize {
    const BIG: usize = 1 << 20;
    if !big_first() {
        return 0;
    }
    let mut big = 0;
    for i in 0..spans.len() {
        if spans[i].2 - spans[i].1 >= BIG {
            spans.swap(big, i);
            big += 1;
        }
    }
    big
}

/// Whether a flush starts the spans of copies that took the most bytes at
/// their last refresh before the others (`VICTORY_REFRESH_HOT_FIRST=1`; off by
/// default; one run's A/B with `VICTORY_AB=2,VICTORY_REFRESH_HOT_FIRST`).
///
/// The threads take spans in the order given, one at a time, and the submitting
/// thread waits for the last. 92% of a front's spans copy nothing and cost a
/// microsecond; the few that copy (500 a frame, 57 MB) cost 30 us to ms each,
/// and one taken last stands alone while the others have finished. The order by
/// span length (`VICTORY_REFRESH_BIG_FIRST`, within noise) does not tell them:
/// the span of the title's big heap is long and mostly clean. What a copy took
/// at its last refresh is a better guess of what it takes now, for a load of one
/// word a span, no clock and no lock. No byte moves differently: only the order
/// of independent refreshes (a copy is once in a flush) changes.
fn hot_first_on() -> bool {
    crate::toggled_off!("VICTORY_REFRESH_HOT_FIRST")
}

/// Bytes at the last refresh from which a copy's span goes first.
const HOT_FROM: usize = 64 << 10;

/// With [`hot_first_on`]: the spans whose copy took [`HOT_FROM`] bytes or more
/// at its last refresh go first, the most first (only those are sorted, some
/// thirty of 600); how many they are (0 without the switch).
fn hot_first(spans: &mut [(Arc<Shadow>, usize, usize)]) -> usize {
    if !hot_first_on() {
        return 0;
    }
    let hot = partition_hot(spans, |s| s.0.heat());
    spans[..hot].sort_unstable_by_key(|s| std::cmp::Reverse(s.0.heat()));
    #[cfg(feature = "diagnostics")]
    {
        rstat::add(rstat::HOT, hot as u64);
        rstat::add(rstat::HOT_BYTES, spans[..hot].iter().map(|s| s.0.heat() as u64).sum());
    }
    hot
}

/// Moves the items whose `heat` is [`HOT_FROM`] or more to the front in one
/// pass; how many there are.
fn partition_hot<T>(items: &mut [T], heat: impl Fn(&T) -> usize) -> usize {
    let mut hot = 0;
    for i in 0..items.len() {
        if heat(&items[i]) >= HOT_FROM {
            items.swap(hot, i);
            hot += 1;
        }
    }
    hot
}

/// `Shadow::nothing_new`, timed for the frame line.
fn known_new(shadow: &Shadow, from: usize, to: usize) -> bool {
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let known = shadow.nothing_new(from, to - from);
    #[cfg(feature = "diagnostics")]
    rstat::ns(if known { rstat::KNOWN } else { rstat::NOT_KNOWN }, began);
    known
}

/// `shadow::wide_each` of a flush's refreshes, timed for the frame line.
/// `small`: a flush the probe is for (`VICTORY_REFRESH_PROBE_US`, off by
/// default: all of it goes to the threads, as `wide_each` does).
fn wide_refreshes(n: usize, spans: usize, small: bool, solo: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    if super::group_pass::on() {
        super::group_pass::each(super::group_pass::Site::Spans, n, solo, work);
    } else {
        lean::spread(n, small, solo, work);
    }
    #[cfg(feature = "diagnostics")]
    {
        rstat::ns(rstat::WIDE, began);
        rstat::add(rstat::WIDES, 1);
        rstat::add(rstat::WIDE_SPANS, spans as u64);
    }
    let _ = spans;
}

/// Fills done together when at least this many are noted.
const FILL_FEW: usize = 96;
/// Fills in one job of a pass.
const FILL_PART: usize = 64;

/// Job `k` of the fills: [`FILL_PART`] of them.
fn fill_job(fills: &[(usize, usize, usize)], k: usize) {
    for &(dst, src, len) in fills.iter().skip(k * FILL_PART).take(FILL_PART) {
        copy_mapped(dst as *mut u8, src as *const u8, len, false);
    }
}

/// The fills noted are done: a few on this thread, many on the helpers.
fn fill_now(fills: Vec<(usize, usize, usize)>) {
    if fills.is_empty() {
        return;
    }
    let started = std::time::Instant::now();
    if fills.len() < FILL_FEW {
        for (dst, src, len) in fills {
            copy_mapped(dst as *mut u8, src as *const u8, len, false);
        }
    } else {
        let jobs = fills.len().div_ceil(FILL_PART);
        let work = move |k: usize| fill_job(&fills, k);
        if super::group_pass::on() {
            super::group_pass::each(super::group_pass::Site::Fills, jobs, jobs, work);
        } else {
            crate::shadow::wide_each(jobs, work);
        }
    }
    let took = started.elapsed();
    PREPARING[0].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    SPLIT[7].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
}

/// What a step is to the copies' refreshes.
pub(super) enum Touch {
    /// A refresh of a copy (by address), from, to.
    Refresh(usize, usize, usize),
    /// The copy is given to shaders.
    Write(usize),
    /// Title memory is written.
    Title,
    Nothing,
    /// Another part of the submission begins.
    Part,
}

/// Per copy what is refreshed in front of a submission's steps, up to the
/// copy's first write by shaders in each part of the submission.
pub(super) fn front_spans(steps: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    let mut given: Vec<u32> = Vec::new();
    let (mut part, mut last) = (1, usize::MAX);
    for step in steps {
        match step {
            Touch::Refresh(copy, from, to) => {
                let i = if spans.get(last).is_some_and(|s| s.0 == copy) {
                    last
                } else {
                    *at.entry(copy).or_insert_with(|| {
                        spans.push((copy, usize::MAX, 0));
                        given.push(0);
                        spans.len() - 1
                    })
                };
                last = i;
                if given[i] != part {
                    let span = &mut spans[i];
                    (span.1, span.2) = (span.1.min(from), span.2.max(to));
                }
            }
            Touch::Write(copy) => {
                let i = *at.entry(copy).or_insert_with(|| {
                    spans.push((copy, usize::MAX, 0));
                    given.push(0);
                    spans.len() - 1
                });
                given[i] = part;
            }
            Touch::Part => part += 1,
            Touch::Title | Touch::Nothing => {}
        }
    }
    spans.retain(|s| s.1 < s.2);
    spans
}

/// Steps of a submission's lists from which [`Batch::refresh_front`] makes
/// each list's part beside the submitting thread (renderer port #6).
const WIDE_PLAN_STEPS: usize = 4096;

/// Only the legacy fallback needs the step count. Stop taking list locks
/// as soon as the original threshold is met; the lengths are nonnegative.
pub(super) fn wide_plan_needed(summarized: bool, enabled: impl FnOnce() -> bool, lists: usize, lengths: impl Iterator<Item = usize>) -> bool {
    if summarized || !enabled() || lists < 2 {
        return false;
    }
    let mut remaining = WIDE_PLAN_STEPS;
    for len in lengths {
        if len >= remaining {
            return true;
        }
        remaining -= len;
    }
    false
}

/// One list's part of [`front_spans`] (renderer port #6, [`list_front`]).
#[derive(Default)]
pub(super) struct ListFront {
    copies: Vec<(usize, usize, usize, bool)>,
    shadows: Vec<(usize, Arc<Shadow>)>,
    pub(super) textures: Vec<Arc<Staging>>,
}

impl ListFront {
    /// The folds: copy, from, to, whether the list's shaders are given it.
    pub(super) fn copies(&self) -> &[(usize, usize, usize, bool)] {
        &self.copies
    }

    pub(super) fn shadows(&self) -> &[(usize, Arc<Shadow>)] {
        &self.shadows
    }

    /// Whether `other` is the same fold (the debug check of a held summary).
    #[cfg(debug_assertions)]
    pub(super) fn same_as(&self, other: &ListFront) -> bool {
        self.copies == other.copies
            && self.shadows.len() == other.shadows.len()
            && self.shadows.iter().zip(&other.shadows).all(|(a, b)| a.0 == b.0)
            && self.textures.len() == other.textures.len()
            && self.textures.iter().zip(&other.textures).all(|(a, b)| Arc::ptr_eq(a, b))
    }
}

/// A list's steps folded per copy ([`ListFront`]).
pub(super) fn list_front(steps: &[Step], textures: bool) -> ListFront {
    let mut shadows: Vec<(usize, Arc<Shadow>)> = Vec::new();
    let mut staged: Vec<Arc<Staging>> = Vec::new();
    let mut refreshed: ByCopy<()> = ByCopy::default();
    let touches = steps.iter().filter_map(|step| match step {
        Step::Refresh(shadow, from, len) => {
            let key = Arc::as_ptr(shadow) as usize;
            if refreshed.insert(key, ()).is_none() {
                shadows.push((key, shadow.clone()));
            }
            Some(Touch::Refresh(key, *from, *from + *len))
        }
        Step::GpuWrite(shadow, ..) => Some(Touch::Write(Arc::as_ptr(shadow) as usize)),
        Step::Texture(staging) if textures => {
            staged.push(staging.clone());
            None
        }
        _ => None,
    });
    let copies = fold_touches(touches);
    ListFront { copies, shadows, textures: staged }
}

/// Close-time front fold with the owner indices already bound. The first
/// touch orders `copies`, while the first refresh (even after a write)
/// orders `shadows`, exactly as `list_front`. Keep the two orderings separate.
/// One lookup on a new touch replaces both the refreshed and fold maps;
/// repeated adjacent touches reuse the last index. Oversized lists use the
/// legacy fold, without retaining unbounded plan metadata.
pub(super) fn list_front_bound(steps: &[Step], textures: bool, limit: usize) -> Option<(ListFront, Vec<u16>)> {
    let (front, indices, _) = list_front_fold(steps, textures, limit, false)?;
    Some((front, indices))
}

/// On lists without refresh sets, the same owner index also names the
/// full refresh envelope (including refreshes after the first write).
/// This is independent of the front's before-write envelope.
pub(super) fn list_front_fold(steps: &[Step], textures: bool, limit: usize, full_spans: bool) -> Option<(ListFront, Vec<u16>, Vec<super::summary::Span>)> {
    let limit = limit.min(u16::MAX as usize);
    let mut front = ListFront::default();
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut indices = Vec::new();
    let mut spans = Vec::new();
    let mut last = usize::MAX;
    for step in steps {
        let (key, refresh) = match step {
            Step::Refresh(shadow, from, len) => (Arc::as_ptr(shadow) as usize, Some((shadow, *from, *from + *len))),
            Step::GpuWrite(shadow, ..) => (Arc::as_ptr(shadow) as usize, None),
            Step::Texture(staging) if textures => {
                front.textures.push(staging.clone());
                continue;
            }
            Step::RefreshSet(_) if full_spans => return None,
            _ => continue,
        };
        let i = if front.copies.get(last).is_some_and(|c| c.0 == key) {
            last
        } else {
            *at.entry(key).or_insert_with(|| {
                front.copies.push((key, usize::MAX, 0, false));
                indices.push(u16::MAX);
                front.copies.len() - 1
            })
        };
        if front.copies.len() > limit {
            return None;
        }
        last = i;
        let c = &mut front.copies[i];
        if let Some((shadow, from, to)) = refresh {
            if indices[i] == u16::MAX {
                indices[i] = u16::try_from(front.shadows.len()).ok()?;
                front.shadows.push((key, shadow.clone()));
                if full_spans {
                    spans.push((super::summary::Owner::Front(u32::from(indices[i])), from, to));
                }
            }
            if full_spans {
                let s = &mut spans[usize::from(indices[i])];
                (s.1, s.2) = (s.1.min(from), s.2.max(to));
            }
            if !c.3 {
                (c.1, c.2) = (c.1.min(from), c.2.max(to));
            }
        } else {
            c.3 = true;
        }
    }
    Some((front, indices, spans))
}

/// Touches of one list, per copy in the order of their first touch: the span
/// of its refreshes before its first write, and whether it is written.
fn fold_touches(touches: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize, bool)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut copies: Vec<(usize, usize, usize, bool)> = Vec::new();
    let mut last = usize::MAX;
    for touch in touches {
        let (key, range) = match touch {
            Touch::Refresh(key, from, to) => (key, Some((from, to))),
            Touch::Write(key) => (key, None),
            _ => continue,
        };
        let i = if copies.get(last).is_some_and(|c| c.0 == key) {
            last
        } else {
            *at.entry(key).or_insert_with(|| {
                copies.push((key, usize::MAX, 0, false));
                copies.len() - 1
            })
        };
        last = i;
        let c = &mut copies[i];
        match range {
            Some((from, to)) if !c.3 => (c.1, c.2) = (c.1.min(from), c.2.max(to)),
            Some(_) => {}
            None => c.3 = true,
        }
    }
    copies
}

/// [`front_spans`] of the lists whose parts are `lists` ([`fold_touches`]), a
/// new part of the submission beginning at each of `parts`.
fn join_keys<'a>(lists: impl Iterator<Item = &'a [(usize, usize, usize, bool)]>, parts: &[usize]) -> Vec<(usize, usize, usize)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    let mut given: Vec<u32> = Vec::new();
    let mut part = 1;
    for (n, copies) in lists.enumerate() {
        if parts.contains(&n) {
            part += 1;
        }
        for &(key, from, to, written) in copies {
            let i = *at.entry(key).or_insert_with(|| {
                spans.push((key, usize::MAX, 0));
                given.push(0);
                spans.len() - 1
            });
            if given[i] != part && from < to {
                (spans[i].1, spans[i].2) = (spans[i].1.min(from), spans[i].2.max(to));
            }
            if written {
                given[i] = part;
            }
        }
    }
    spans.retain(|s| s.1 < s.2);
    spans
}

/// [`join_keys`] of the lists' parts, with their copies.
pub(super) fn join_fronts(fronts: &[&ListFront], parts: &[usize]) -> Vec<(Arc<Shadow>, usize, usize)> {
    if join_flat() {
        return join_fronts_flat(fronts, parts);
    }
    let mut shadows: ByCopy<Arc<Shadow>> = ByCopy::default();
    for front in fronts {
        for (key, shadow) in &front.shadows {
            shadows.entry(*key).or_insert_with(|| shadow.clone());
        }
    }
    join_keys(fronts.iter().map(|f| f.copies.as_slice()), parts)
        .into_iter()
        .filter_map(|(key, from, to)| Some((shadows.remove(&key)?, from, to)))
        .collect()
}

/// Whether [`join_fronts`] makes its spans in one pass over one table, sized
/// before it is filled (`VICTORY_JOIN_FLAT=1`, off by default; read per call,
/// so `VICTORY_AB=<s>,VICTORY_JOIN_FLAT` flips it live).
///
/// Off: a table of the copies' `Arc`s (grown by rehash as it fills), a table
/// of the spans' places in `join_keys` and a vector of spans, then a remove
/// from the first table per span (3.8 % of the submitting thread in
/// f-prof-1129-1107, 0.6 % of it rehashing). On: one table from key to place,
/// sized for all the lists' copies, with the span, the part it was last
/// given to shaders in and the `Arc` kept in the place itself; the same
/// spans in the same order (that of each copy's first touch), made by the
/// same rule, with no remove and no table of `Arc`s.
fn join_flat() -> bool {
    crate::toggled_off!("VICTORY_JOIN_FLAT")
}

/// A place of [`join_fronts_flat`]: one copy's span so far.
struct Place {
    from: usize,
    to: usize,
    given: u32,
    shadow: Option<Arc<Shadow>>,
}

thread_local! {
    /// The table and the places of the last [`join_fronts_flat`] on this
    /// thread, emptied, with the room they grew to: each group's join made
    /// them anew for some 1,700 touches (9 groups a frame), into memory that
    /// was cold each time. Taken out while in use, so a call inside a call
    /// finds none and makes its own.
    static JOIN_ROOM: std::cell::Cell<Option<(ByCopy<usize>, Vec<Place>)>> = const { std::cell::Cell::new(None) };
}

/// The most places [`JOIN_ROOM`] keeps room for; past it the room is let go
/// (one odd submission does not hold a huge table).
const JOIN_ROOM_MOST: usize = 1 << 14;

/// [`join_fronts`] under [`join_flat`].
fn join_fronts_flat(fronts: &[&ListFront], parts: &[usize]) -> Vec<(Arc<Shadow>, usize, usize)> {
    let touched: usize = fronts.iter().map(|f| f.copies.len()).sum();
    let (mut at, mut places) = JOIN_ROOM.take().unwrap_or_default();
    at.reserve(touched);
    places.reserve(touched);
    let mut part = 1;
    for (n, front) in fronts.iter().enumerate() {
        if parts.contains(&n) {
            part += 1;
        }
        // (The copies of a list are one place each, so its shadows, all of
        // them among its copies, find theirs from the table.)
        for &(key, from, to, written) in &front.copies {
            let i = *at.entry(key).or_insert_with(|| {
                places.push(Place { from: usize::MAX, to: 0, given: 0, shadow: None });
                places.len() - 1
            });
            let p = &mut places[i];
            if p.given != part && from < to {
                (p.from, p.to) = (p.from.min(from), p.to.max(to));
            }
            if written {
                p.given = part;
            }
        }
        for (key, shadow) in &front.shadows {
            if let Some(&i) = at.get(key) {
                places[i].shadow.get_or_insert_with(|| shadow.clone());
            }
        }
    }
    let spans = places.drain(..).filter_map(|p| (p.from < p.to).then_some(()).and(p.shadow).map(|s| (s, p.from, p.to))).collect();
    at.clear();
    if at.capacity() <= JOIN_ROOM_MOST {
        JOIN_ROOM.set(Some((at, places)));
    }
    spans
}

/// The already-owned full-span index is also an owner index for the front.
struct IndexedFrontPlace {
    owner: usize,
    from: usize,
    to: usize,
    given: u32,
}

thread_local! {
    // Only transient indices, never Arc owners, generations or freshness.
    static INDEXED_FRONT_ROOM: std::cell::Cell<Option<(Vec<usize>, Vec<IndexedFrontPlace>)>> = const { std::cell::Cell::new(None) };
}

/// Fold current front touches using the already-built full-refresh owner
/// index. The dense places are appended in FIRST TOUCH order, not the
/// full-span index's first-refresh order. A missing write-only key can
/// never emit a span; a missing key with any valid range makes the caller
/// redo the unchanged legacy fold. Do not publish any result on failure.
fn indexed_front_fold<'a, T>(
    lists: impl Iterator<Item = &'a [(usize, usize, usize, bool)]>,
    parts: &[usize],
    owners: usize,
    mut index: impl FnMut(usize) -> Option<usize>,
    mut emit: impl FnMut(usize, usize, usize) -> T,
) -> Option<Vec<T>> {
    let (mut positions, mut places) = INDEXED_FRONT_ROOM.take().unwrap_or_default();
    positions.resize(owners, usize::MAX);
    let mut part = 1u32;
    for (n, copies) in lists.enumerate() {
        if parts.contains(&n) {
            part += 1;
        }
        for &(key, from, to, written) in copies {
            let Some(owner) = index(key) else {
                if from < to {
                    return None;
                }
                continue;
            };
            let pos = positions.get_mut(owner)?;
            if *pos == usize::MAX {
                *pos = places.len();
                places.push(IndexedFrontPlace { owner, from: usize::MAX, to: 0, given: 0 });
            }
            let p = &mut places[*pos];
            if p.given != part && from < to {
                (p.from, p.to) = (p.from.min(from), p.to.max(to));
            }
            if written {
                p.given = part;
            }
        }
    }
    let out = places.drain(..).filter(|p| p.from < p.to).map(|p| emit(p.owner, p.from, p.to)).collect();
    positions.clear();
    if positions.capacity() <= JOIN_ROOM_MOST && places.capacity() <= JOIN_ROOM_MOST {
        INDEXED_FRONT_ROOM.set(Some((positions, places)));
    }
    Some(out)
}

/// The current ListFront's nonempty ranges have a matching owner in its
/// shadows, by list_front/list_front_fold construction. Batch::copy_spans
/// independently holds the same Arc allocation by pointer. Reusing that
/// owner does not use its older range, watch state or summary generation.
/// Every current touch still participates in the original part/write fold.
pub(super) fn join_fronts_from_spans(
    summaries: &[Arc<super::summary::Summary>],
    parts: &[usize],
    owners: &[(Arc<Shadow>, usize, usize)],
    at: &ByCopy<usize>,
) -> Option<Vec<(Arc<Shadow>, usize, usize)>> {
    indexed_front_fold(
        summaries.iter().map(|s| s.front.copies()),
        parts,
        owners.len(),
        |key| at.get(&key).copied(),
        |i, from, to| (owners[i].0.clone(), from, to),
    )
}

/// [`join_fronts_flat`] of summaries whose refreshes were partly done ahead
/// ([`super::front_ahead`]): the spans still to do, and those done (copy,
/// from, to). A span is done if every list's part of it is.
#[allow(clippy::type_complexity)]
fn join_fronts_early(
    summaries: &[Arc<super::summary::Summary>],
    parts: &[usize],
) -> (Vec<(Arc<Shadow>, usize, usize)>, Vec<(usize, usize, usize)>) {
    struct Place {
        key: usize,
        from: usize,
        to: usize,
        given: u32,
        early: bool,
        shadow: Option<Arc<Shadow>>,
    }
    let touched: usize = summaries.iter().map(|s| s.front.copies.len()).sum();
    let mut at: ByCopy<usize> = ByCopy::default();
    at.reserve(touched);
    let mut places: Vec<Place> = Vec::with_capacity(touched);
    let mut part = 1;
    for (n, sum) in summaries.iter().enumerate() {
        if parts.contains(&n) {
            part += 1;
        }
        for (k, &(key, from, to, written)) in sum.front.copies.iter().enumerate() {
            let i = *at.entry(key).or_insert_with(|| {
                places.push(Place { key, from: usize::MAX, to: 0, given: 0, early: true, shadow: None });
                places.len() - 1
            });
            let p = &mut places[i];
            if p.given != part && from < to {
                (p.from, p.to) = (p.from.min(from), p.to.max(to));
                p.early &= sum.early.done(k);
            }
            if written {
                p.given = part;
            }
        }
        for (key, shadow) in &sum.front.shadows {
            if let Some(&i) = at.get(key)
                && !places[i].early
            {
                places[i].shadow.get_or_insert_with(|| shadow.clone());
            }
        }
    }
    // (A copy early in the lists so far and not in a later one has its `Arc`
    // from that one, which refreshes it too.)
    let (mut todo, mut done) = (Vec::new(), Vec::new());
    for p in places {
        if p.from >= p.to {
            continue;
        }
        match (p.early, p.shadow) {
            (true, _) => done.push((p.key, p.from, p.to)),
            (false, Some(shadow)) => todo.push((shadow, p.from, p.to)),
            (false, None) => {}
        }
    }
    (todo, done)
}

/// Of `steps`, up to the first that writes title memory: the copies given to
/// shaders, each with the range its refreshes before that cover.
fn written_spans(steps: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize)> {
    let mut spans: ByCopy<(usize, usize, bool)> = ByCopy::default();
    for step in steps {
        match step {
            Touch::Refresh(copy, from, to) => {
                let span = spans.entry(copy).or_insert((from, to, false));
                if !span.2 {
                    (span.0, span.1) = (span.0.min(from), span.1.max(to));
                }
            }
            Touch::Write(copy) => {
                if let Some(span) = spans.get_mut(&copy) {
                    span.2 = true;
                }
            }
            Touch::Title => break,
            Touch::Nothing | Touch::Part => {}
        }
    }
    spans.into_iter().filter(|(_, s)| s.2).map(|(copy, (from, to, _))| (copy, from, to)).collect()
}

/// A submission's refreshes not done yet, merged per buffer copy into the
/// range that covers them, plus pending textures, placed copies, and fills.
#[derive(Default)]
pub(super) struct Batch {
    refreshes: Vec<(Arc<Shadow>, usize, usize)>,
    index: ByCopy<usize>,
    textures: std::collections::HashSet<usize, std::hash::BuildHasherDefault<super::AddressHash>>,
    pub(super) due: Vec<Arc<Staging>>,
    pub(super) placed: Vec<(Arc<Shadow>, usize, Vec<u8>)>,
    /// Placed copies of the submission so far that title memory has not taken: it takes them if a step reads or writes
    /// where one of them writes (`host/deferred_work.rs`, `VICTORY_PLACED_OWED`).
    pub(super) owed: Vec<super::place::Placed>,
    pub(super) fills: Vec<(usize, usize, usize)>,
    ahead: ByCopy<(usize, usize)>,
    /// The last entry of `ahead` that [`Batch::add`] found to hold a refresh
    /// (copy, from, to; copy 0: none), so that the next refresh of the same
    /// copy, which most are (a list reads the title's big heaps through many
    /// ranges one after another), is answered without a probe of the table
    /// (`VICTORY_ADD_MEMO`). Every place that changes `ahead` clears it
    /// ([`Batch::ahead_changed`]), so it is never older than the table.
    hit: (usize, usize, usize),
    front: bool,
    /// With [`super::front_ahead`]: the spans [`Batch::refresh_front`] is
    /// still to do, known before the asking ([`Batch::plan_front`]).
    planned: Option<Vec<(Arc<Shadow>, usize, usize)>>,
    /// The submission's stamp and its pass's ([`crate::fresh`]); `(0, 0)`: none.
    pub(super) marks: (u64, u64),
    /// Per copy the submission refreshes, the span of all its refreshes, in
    /// the order the copies first come ([`Batch::copy_spans`]); where each
    /// copy (by address) is in it.
    pub(super) spans: Vec<(Arc<Shadow>, usize, usize)>,
    spans_at: ByCopy<usize>,
    /// Raw union is recoverable for this submission: no lazy-watch fold
    /// and any marked widening has its original bounds saved below.
    raw_retry_spans: bool,
    /// Only indices actually widened by the marked front plan. The Arc
    /// owner, index and first-touch order in spans never change.
    raw_retry_bounds: ByCopy<(usize, usize)>,
    raw_retry_marked: bool,
    /// Room for the submission's one asking's ranges.
    pub(super) ranges: Vec<(usize, usize)>,
    /// With `VICTORY_WATCH_LAZY` ([`watch_lazy`]): per copy whose span has
    /// holes in it, the pieces its lists read; the copy is asked about and
    /// refreshed by these.
    lazy: watch_lazy::Pieces,
    /// Ranges shaders write, declared to their copies since the submission
    /// last wrote title memory ([`lean::declare_across`]).
    pub(super) declared: lean::Declared,
    /// What the submission has done of each copy set, and what happened to
    /// its copies since (`VICTORY_REFRESH_SET`, host/sets.rs).
    sets: sets::Seen,
    /// With `VICTORY_TITLE_WRITE_RANGE_CHECK=1`: the refreshes a title write
    /// left standing in `ahead` (copy, from, to), and whether each had
    /// nothing new before the write ([`Batch::kept_checked`]).
    kept: Vec<(Arc<Shadow>, usize, usize, bool)>,
    /// The check above found a refresh that a title write should have
    /// dropped: for the rest of the submission every title write clears
    /// everything, as before.
    range_off: bool,
    /// Fills and refreshes handed to the kept threads (`host/beside.rs`).
    beside: beside::Beside,
}

impl Drop for Batch {
    fn drop(&mut self) {
        // (A job in the air writes memory of lists: never leave it behind.)
        self.beside.wait_all();
    }
}

thread_local! {
    /// The last submission's [`Batch`] on this thread, emptied, with the
    /// room its tables and lists grew to: some 28 submissions a frame
    /// each made them anew, grown from nothing (hash tables rehashed as
    /// they grew, about 2% of the submitting thread in profile-y-prof60).
    static SPARE_BATCH: std::cell::Cell<Option<Batch>> = const { std::cell::Cell::new(None) };
}

/// Drops the entries of `ahead` whose range overlaps one of `ranges` (a title
/// write's pages), and says how many it dropped: the others are still as
/// they were refreshed.
fn keep_outside(ahead: &mut ByCopy<(usize, usize)>, ranges: &[(usize, usize)]) -> usize {
    let before = ahead.len();
    if ranges.is_empty() || before == 0 {
        return 0;
    }
    if ranges.len() > 8 {
        let mut sorted: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(a, b)| a < b).collect();
        if sorted.is_empty() {
            return 0;
        }
        sorted.sort_unstable();
        let mut w = 0usize;
        for i in 0..sorted.len() {
            let (a, b) = sorted[i];
            if w > 0 && a <= sorted[w - 1].1 {
                sorted[w - 1].1 = sorted[w - 1].1.max(b);
            } else {
                sorted[w] = (a, b);
                w += 1;
            }
        }
        sorted.truncate(w);
        ahead.retain(|_, &mut (from, to)| !super::touches(&sorted, from, to));
    } else {
        ahead.retain(|_, &mut (from, to)| !ranges.iter().any(|&(a, b)| from < b && a < to));
    }
    before - ahead.len()
}

// Bound the extra metadata even for unusually large submissions. If the
// cap is crossed, discard the journal and fall back to the original walk.
const RETRY_BOUNDS_MOST: usize = 1024;

fn widen_retry_bounds(
    raw: &mut ByCopy<(usize, usize)>,
    recoverable: &mut bool,
    index: usize,
    old: (usize, usize),
    extra: (usize, usize),
) -> (usize, usize) {
    let widened = (old.0.min(extra.0), old.1.max(extra.1));
    if *recoverable && widened != old && !raw.contains_key(&index) {
        if raw.len() >= RETRY_BOUNDS_MOST {
            *recoverable = false;
            raw.clear();
        } else {
            raw.insert(index, old);
        }
    }
    widened
}

impl Batch {
    /// This thread's last one, emptied ([`SPARE_BATCH`]), or a new one.
    pub(super) fn reused() -> Batch {
        SPARE_BATCH.take().unwrap_or_default()
    }

    /// Emptied (the room kept) for the thread's next submission.
    pub(super) fn give_back(mut self) {
        self.refreshes.clear();
        self.index.clear();
        self.textures.clear();
        self.due.clear();
        self.placed.clear();
        self.owed.clear();
        self.fills.clear();
        self.ahead.clear();
        self.ahead_changed();
        self.front = false;
        self.planned = None;
        self.marks = (0, 0);
        self.spans.clear();
        self.spans_at.clear();
        self.raw_retry_spans = false;
        self.raw_retry_bounds.clear();
        self.raw_retry_marked = false;
        self.ranges.clear();
        self.lazy.clear();
        self.declared.clear();
        self.sets.clear();
        self.kept.clear();
        self.range_off = false;
        self.beside.wait_all();
        SPARE_BATCH.set(Some(self));
    }

    /// Per copy that `runs` refresh, the span of all its refreshes, into
    /// [`Batch::spans`]: the submission's one asking asks about those
    /// ([`crate::watch::ask_once`]), and behind flights those of copies
    /// shaders may be writing are looked at ([`Batch::stale_under_flights`]).
    /// One walk over the steps for both, where there were two, each with a
    /// table of its own.
    pub(super) fn copy_spans(&mut self, runs: &[&HostList]) {
        let _walk = lean::walking(lean::Walk::CopySpans);
        self.spans.clear();
        self.spans_at.clear();
        self.lazy.clear();
        // With `VICTORY_WATCH_LAZY`: what each copy's lists read, as well.
        let lazy = watch_lazy::on();
        self.raw_retry_spans = !lazy;
        self.raw_retry_bounds.clear();
        self.raw_retry_marked = false;
        // A set that comes again adds nothing to the spans.
        let mut once = sets::Once::default();
        // (Most come several times on end.)
        let mut last = (0, 0);
        for list in runs {
            // With `VICTORY_LIST_SUMMARY`: the list's own spans per copy,
            // made when it closed; their union is what the walk makes.
            if let Some(sum) = list.summary() {
                let mut take = |shadow: &Arc<Shadow>, from: usize, to: usize| {
                    let key = Arc::as_ptr(shadow) as usize;
                    if lazy {
                        self.lazy.entry(key).or_default().push((from, to));
                    }
                    let at = match self.spans_at.entry(key) {
                        std::collections::hash_map::Entry::Occupied(at) => *at.get(),
                        std::collections::hash_map::Entry::Vacant(place) => {
                            place.insert(self.spans.len());
                            self.spans.push((shadow.clone(), from, to));
                            self.spans.len() - 1
                        }
                    };
                    let span = &mut self.spans[at];
                    (span.1, span.2) = (span.1.min(from), span.2.max(to));
                };
                if lazy {
                    sum.spans.visit_list(&sum.front, take);
                } else {
                    sum.spans.visit(&sum.front, &mut once, &mut take);
                }
                last = (0, 0);
                continue;
            }
            for step in &list.deferred().copies {
                for (shadow, address, len) in sets::refreshes(step, &mut once) {
                    let (from, to) = (address, address + len);
                    let key = Arc::as_ptr(shadow) as usize;
                    if lazy {
                        self.lazy.entry(key).or_default().push((from, to));
                    }
                    let at = if last.0 == key && key != 0 {
                        last.1
                    } else {
                        match self.spans_at.entry(key) {
                            std::collections::hash_map::Entry::Occupied(at) => *at.get(),
                            std::collections::hash_map::Entry::Vacant(place) => {
                                place.insert(self.spans.len());
                                self.spans.push((shadow.clone(), from, to));
                                self.spans.len() - 1
                            }
                        }
                    };
                    last = (key, at);
                    let span = &mut self.spans[at];
                    (span.1, span.2) = (span.1.min(from), span.2.max(to));
                }
            }
        }
        if lazy {
            self.lazy_plan();
        }
    }

    /// With `VICTORY_WATCH_LAZY`: keeps, of what the lists read ([`Batch::lazy`]
    /// as [`Batch::copy_spans`] left it, raw), the pieces of the copies whose
    /// span has holes; the others are dropped from it.
    fn lazy_plan(&mut self) {
        let raw = std::mem::take(&mut self.lazy);
        for (key, reads) in raw {
            let Some(&at) = self.spans_at.get(&key) else {
                continue;
            };
            let (shadow, from, to) = &self.spans[at];
            if shadow.unwatched() {
                continue;
            }
            if let Some(pieces) = watch_lazy::plan(reads, *from, *to) {
                self.lazy.insert(key, pieces);
            }
        }
    }

    /// Whether this submission asks and refreshes by pieces: the switch, with
    /// nothing that stamps or refreshes a copy by its span ahead of the
    /// asking ([`watch_lazy`]).
    fn lazy_active(&self) -> bool {
        !self.lazy.is_empty()
            && watch_lazy::on()
            && self.marks.1 == 0
            && !super::front_ahead::early_on()
            && !super::ask_line::on()
    }

    /// The pieces for [`Batch::execute_refresh_batch`], if this submission goes by them.
    fn lazy_table(&self) -> Option<Arc<watch_lazy::Pieces>> {
        self.lazy_active().then(|| Arc::new(self.lazy.clone()))
    }

    /// [`super::stale_under_flights`] from the spans [`Batch::copy_spans`]
    /// made in this submission (`VICTORY_STALE_FROM_SPANS`, off by default;
    /// live with `VICTORY_AB`). Those spans are the same per-copy unions in the
    /// same first-touch order that the walk of `stale_under_flights` makes, so
    /// the walk over some 20,000 refreshes a frame, its table and a search
    /// in the list of copies per refresh are not repeated: with the list of
    /// copies that may have such a range (small), each is looked up in
    /// `spans_at`, and the hits are taken in span order.
    pub(super) fn stale_from_spans(&self) -> Vec<(Arc<Shadow>, usize, usize)> {
        let scanning = std::time::Instant::now();
        super::stale_of(self.stale_candidates(), scanning)
    }

    /// The retry may reuse the closed lists' ranges, never their old
    /// freshness, pending-writer or merge results. The caller re-asks
    /// after each landing; stale_from_spans takes a new pending snapshot.
    pub(super) fn retry_stale(&self, runs: &[&HostList]) -> Vec<(Arc<Shadow>, usize, usize)> {
        if self.can_retry_spans(crate::toggled_off!("VICTORY_STALE_RETRY_SPANS")) {
            #[cfg(feature = "diagnostics")]
            let _span = crate::timeline::span("stale retry: indexed recheck");
            let scanning = std::time::Instant::now();
            let candidates = self.stale_candidates_for(true);
            let receipt = crate::flight::on().then(|| (candidates.len(), candidates.iter().filter(|(shadow, _, _)| {
                self.spans_at.get(&(Arc::as_ptr(shadow) as usize)).is_some_and(|i| self.raw_retry_bounds.contains_key(i))
            }).count()));
            let stale = super::stale_of(candidates, scanning);
            // Receipt only after the real recheck has returned. Never a
            // freshness claim, nor a claim that a fence was skipped.
            if let Some((count, restored)) = receipt {
                crate::tally!("stale_retry.indexed_completed", 1);
                crate::tally!("stale_retry.marked_completed", usize::from(self.raw_retry_marked));
                crate::tally!("stale_retry.candidates", count);
                crate::tally!("stale_retry.original_bounds_used", restored);
                crate::tally!("stale_retry.still_stale", stale.len());
            }
            stale
        } else {
            #[cfg(feature = "diagnostics")]
            let _span = crate::timeline::span("stale retry: list recheck");
            let stale = super::stale_under_flights(runs);
            crate::tally!("stale_retry.list_completed", 1);
            stale
        }
    }

    fn can_retry_spans(&self, enabled: bool) -> bool {
        enabled && self.raw_retry_spans && self.marks.1 == 0
    }

    /// The spans of [`Batch::stale_from_spans`] before `stale_of` looks at
    /// them: those of the copies that have a declared range, in span order.
    /// On the submitting thread; a few dozen copies at most.
    pub(super) fn stale_candidates(&self) -> Vec<(Arc<Shadow>, usize, usize)> {
        self.stale_candidates_for(false)
    }

    fn stale_candidates_for(&self, retry: bool) -> Vec<(Arc<Shadow>, usize, usize)> {
        debug_assert!(!retry || self.can_retry_spans(true));
        let mut kept: Vec<usize> = match crate::shadow::pending_copies() {
            Some(listed) => listed.iter().filter_map(|key| self.spans_at.get(key).copied()).collect(),
            None => (0..self.spans.len()).collect(),
        };
        kept.sort_unstable();
        kept.dedup();
        if self.marks.1 != 0 {
            let (mark, pass) = self.marks;
            let all = kept.len();
            let look = crate::fresh::look();
            kept.retain(|&i| {
                let (shadow, from, to) = &self.spans[i];
                look.fresh(&shadow.taken, shadow.id(), mark, *from, *to).is_none_or(|s| s == pass)
            });
            crate::fresh::count(crate::fresh::UNDER_LEFT, (all - kept.len()) as u64);
            crate::fresh::count(crate::fresh::UNDER, kept.len() as u64);
        }
        kept.into_iter().filter(|&i| self.spans[i].0.writes_pending()).map(|i| {
            let (shadow, from, to) = &self.spans[i];
            let (from, to) = if retry && !self.raw_retry_bounds.is_empty() {
                self.raw_retry_bounds.get(&i).copied().unwrap_or((*from, *to))
            } else { (*from, *to) };
            (shadow.clone(), from, to)
        }).collect()
    }

    /// `ahead` was, or is about to be, changed: what [`Batch::hit`] holds is
    /// not known to be in it any more.
    fn ahead_changed(&mut self) {
        self.hit.0 = 0;
    }

    /// Notes a fill of upload memory to be done with the others
    /// ([`Batch::fills`]).
    ///
    /// With `VICTORY_FILL_MERGE=1` (off by default; live with `VICTORY_AB`,
    /// safe to flip at any time: it only changes how the noted fills are cut
    /// into copies) a fill that goes on where the last one noted ended, in
    /// destination and in source both, is made part of it: one copy of the
    /// bytes where there were two. Where the bytes are: title memory (source)
    /// to upload memory (destination), once either way; the hops are the
    /// same, the calls to the fault-safe copy are fewer (13,000 fills a frame
    /// on the helpers' time).
    ///
    /// Same bytes in the same places as the two copies one after the other,
    /// when the joined destination and the joined source do not overlap: a
    /// fill whose destination meets the next one's source would read what the
    /// first wrote, and one copy of both would not. Those are not joined. The
    /// fills noted before and after keep their order, since only the last
    /// one is ever extended. A step that reads or writes the range of the
    /// joined fill finds the whole of it (`fill_before` asks by overlap, and
    /// the joined range is exactly the union of the two).
    pub(super) fn note_fill(&mut self, dst: usize, src: usize, len: usize) {
        #[cfg(feature = "diagnostics")]
        rstat::add(rstat::FILLS, 1);
        if fill_merge()
            && let Some(last) = self.fills.last_mut()
        {
            let (d, s, n) = *last;
            let whole = n.checked_add(len);
            if let Some(whole) = whole
                && d.checked_add(n) == Some(dst)
                && s.checked_add(n) == Some(src)
                && (d.saturating_add(whole) <= s || s.saturating_add(whole) <= d)
            {
                last.2 = whole;
                #[cfg(feature = "diagnostics")]
                rstat::add(rstat::FILLS_MERGED, 1);
                return;
            }
        }
        self.fills.push((dst, src, len));
    }

    pub(super) fn add(&mut self, shadow: &Arc<Shadow>, address: usize, len: usize) {
        let end = address + len;
        let key = Arc::as_ptr(shadow) as usize;
        // By pieces ([`watch_lazy`]): a range the pieces do not hold (the
        // steps made one the lists' summaries did not show) is added to them,
        // and what was refreshed ahead by them is not taken as done for it.
        if !self.lazy.is_empty()
            && let Some(pieces) = self.lazy.get_mut(&key)
            && watch_lazy::add_cover(pieces, address, end)
        {
            self.ahead.remove(&key);
            self.ahead_changed();
        }
        // (Kept in step with `ahead`: the same answer as its table gives, for
        // the copy refreshed last.)
        let memo = add_memo();
        if memo && self.hit.0 == key && self.hit.1 <= address && end <= self.hit.2 {
            return;
        }
        if let Some(&(from, to)) = self.ahead.get(&key)
            && from <= address
            && end <= to
        {
            if memo {
                self.hit = (key, from, to);
            }
            return;
        }
        if self.marks.1 != 0 && crate::fresh::look().fresh(&shadow.taken, shadow.id(), self.marks.0, address, end).is_some() {
            crate::fresh::count(crate::fresh::LATE_LEFT, 1);
            return;
        }
        match self.index.get(&key) {
            Some(&at) => {
                let r = &mut self.refreshes[at];
                (r.1, r.2) = (r.1.min(address), r.2.max(end));
            }
            None => {
                self.index.insert(key, self.refreshes.len());
                self.refreshes.push((shadow.clone(), address, end));
            }
        }
    }

    /// The members of `set` that are due again in this submission
    /// ([`sets::Seen::due`]) are added, as the refreshes of each would have
    /// been. With `VICTORY_REFRESH_SET_CHECK=1` every member left out is
    /// also looked at: one that would still copy something means the set
    /// left out what the plain refreshes would have done; it is added after
    /// all, and counted.
    pub(super) fn add_set(&mut self, set: &Arc<sets::CopySet>) {
        let due = self.sets.due(set);
        let members = set.members();
        if sets::check() && !sets::naive() {
            let mut done = vec![false; members.len()];
            for &i in &due {
                if let Some(d) = done.get_mut(i) {
                    *d = true;
                }
            }
            for (i, m) in members.iter().enumerate() {
                if !done[i] && self.would_copy(m) {
                    sets::mismatch("a refresh set left out a member that was not done");
                    self.add(&m.shadow, m.at, m.len);
                }
            }
        }
        for i in due {
            let Some(m) = members.get(i) else {
                continue;
            };
            self.add(&m.shadow, m.at, m.len);
        }
    }

    /// Whether the submission already brings the member's range up to date:
    /// `ahead` holds a range around it, or a pending refresh does.
    fn covered(&self, m: &sets::Member) -> bool {
        let key = Arc::as_ptr(&m.shadow) as usize;
        let end = m.at + m.len;
        if self.ahead.get(&key).is_some_and(|&(from, to)| from <= m.at && end <= to) {
            return true;
        }
        self.index.get(&key).is_some_and(|&at| self.refreshes.get(at).is_some_and(|r| r.1 <= m.at && end <= r.2))
    }

    /// Whether adding the member again would find something to copy, which
    /// is what the plain refresh of it would have found. A copy that is not
    /// write-watched copies whole every time, and one under shaders' writes
    /// is refreshed around them: neither is judged here.
    fn would_copy(&self, m: &sets::Member) -> bool {
        !m.shadow.unwatched()
            && !m.shadow.writes_pending_in(m.at, m.at + m.len)
            && !self.covered(m)
            && !m.shadow.nothing_new(m.at, m.len)
    }

    /// Before shaders are given a range of `shadow`'s copy: its pending
    /// refresh is done, the others stay pending.
    pub(super) fn flush_one(&mut self, shadow: &Arc<Shadow>) {
        // With `VICTORY_WRITES_BESIDE`: the refreshes the threads make for
        // this copy are done before the lane looks at it.
        self.beside.wait_writes_for(Arc::as_ptr(shadow) as usize);
        self.ahead_changed();
        if !self.front {
            self.ahead.remove(&(Arc::as_ptr(shadow) as usize));
        }
        // What the shaders write makes every later occurrence of a set add
        // this copy again, as the plain refreshes did, and anything that
        // overlaps it.
        let (s, l) = shadow.span();
        self.sets.dropped(s as usize, (s + l) as usize);
        let Some(at) = self.index.remove(&(Arc::as_ptr(shadow) as usize)) else {
            return;
        };
        let (shadow, from, to) = self.refreshes.swap_remove(at);
        if let Some(moved) = self.refreshes.get(at) {
            self.index.insert(Arc::as_ptr(&moved.0) as usize, at);
        }
        let one = std::time::Instant::now();
        if !(crate::watch::light() && shadow.nothing_new(from, to - from)) {
            Self::update(&shadow, from, to);
            beside::count(8, 1);
            beside::count(9, one.elapsed().as_nanos() as u64);
        }
        #[cfg(feature = "diagnostics")]
        let started = one;
        #[cfg(feature = "diagnostics")]
        {
            let ns = started.elapsed().as_nanos() as u64;
            SPLIT[6].fetch_add(ns, Ordering::Relaxed);
            SPLIT[9].fetch_add(ns, Ordering::Relaxed);
            SPLIT[10].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Brings `[from, to)` of a copy up to date, timed.
    fn update(shadow: &Shadow, from: usize, to: usize) -> usize {
        let started = std::time::Instant::now();
        let _one = crate::timeline::span("a copy's refresh");
        #[cfg(feature = "diagnostics")]
        crate::origin::updating(true);
        let copied = shadow.update(from, to - from);
        #[cfg(feature = "diagnostics")]
        {
            crate::origin::updating(false);
            crate::origin::updated(from, copied, started.elapsed().as_nanos() as u64);
        }
        // (What the next flush's order is told from: [`hot_first`].)
        shadow.note_heat(copied);
        let us = started.elapsed().as_micros() as u64;
        // Which copy (our own number) and how many bytes, for each refresh long enough to have a span: the record
        // then says whether a long frame's refreshes are of more copies, of one copy more often or of more bytes.
        if us >= 5 {
            crate::flight::value("a copy's refresh: copy << 32 | bytes", shadow.id() << 32 | (copied as u64).min(u64::from(u32::MAX)));
        }
        #[cfg(feature = "diagnostics")]
        {
            let ns = started.elapsed().as_nanos() as u64;
            rstat::add(rstat::UPDATE, ns);
            rstat::add(rstat::UPDATES, 1);
            rstat::add(rstat::BYTES, copied as u64);
            rstat::most(rstat::LONGEST, ns);
            if copied == 0 {
                rstat::add(rstat::EMPTY, ns);
                rstat::add(rstat::EMPTIES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::range(from, to - from, us, 0);
        PREPARING[0].fetch_add(us, Ordering::Relaxed);
        PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
        copied
    }

    /// [`Batch::update`] of a span, by the pieces of its copy if the submission
    /// goes by them ([`watch_lazy::refresh`]).
    fn refresh_one(lazy: &Option<Arc<watch_lazy::Pieces>>, shadow: &Shadow, from: usize, to: usize) {
        let key = shadow as *const Shadow as usize;
        match lazy.as_ref().and_then(|l| l.get(&key)) {
            Some(pieces) => watch_lazy::refresh(key, pieces, from, to, |a, b| Self::update(shadow, a, b)),
            None => {
                Self::update(shadow, from, to);
            }
        }
    }

    /// Whether `staging` is still to be refreshed in this submission (and
    /// notes it refreshed).
    pub(super) fn texture_due<T>(&mut self, staging: &Arc<T>) -> bool {
        self.textures.insert(Arc::as_ptr(staging) as *const () as usize)
    }

    /// Before a step that writes title memory: pending refreshes are done
    /// first, and textures are checked again after it.
    ///
    /// The title bytes of an entry of `ahead` are as refreshed while no write
    /// of ours touches their pages, so with `VICTORY_TITLE_WRITE_RANGE` a write
    /// that says what it writes (`over`) drops only the entries that overlap
    /// it. A `Step::Run` may write anywhere and passes `None`: everything goes.
    pub(super) fn title_written(&mut self, by: lean::Cause, over: Option<&[(usize, usize)]>) {
        // (`flush` waits for the refreshes the threads make.)
        self.flush(by);
        self.ahead_changed();
        match over {
            Some(ranges) if lean::title_write_range() && !self.range_off => {
                let dropped = keep_outside(&mut self.ahead, ranges);
                lean::retained(self.ahead.len(), dropped);
                if lean::title_write_check() {
                    // Remember what stays, and whether it had nothing new:
                    // after the write ([`Batch::kept_checked`]) it must still
                    // have none.
                    self.kept.clear();
                    for (&key, &(from, to)) in &self.ahead {
                        if let Some(&at) = self.spans_at.get(&key)
                            && let Some(s) = self.spans.get(at)
                        {
                            let before = s.0.nothing_new(from, to - from);
                            self.kept.push((s.0.clone(), from, to, before));
                        }
                    }
                }
                // What the write touches is not as the sets left it.
                for &(a, b) in ranges {
                    self.sets.dropped(a, b);
                }
            }
            _ => {
                self.ahead.clear();
                self.sets.dropped_all();
            }
        }
        self.textures.clear();
        self.declared.clear();
    }

    /// After the title write that [`Batch::title_written`] noted what it kept
    /// for (`VICTORY_TITLE_WRITE_RANGE_CHECK=1`): a refresh that had nothing
    /// new before it and has some now was written to by the write, so keeping
    /// it was wrong. It is dropped, and every later title write of this
    /// submission clears everything, as before.
    pub(super) fn kept_checked(&mut self) {
        if !lean::title_write_check() {
            return;
        }
        for (shadow, from, to, before) in self.kept.drain(..) {
            // (Plain `nothing_new`, so the counters stay the walks'.)
            if !before || shadow.nothing_new(from, to - from) {
                continue;
            }
            lean::retained_violation();
            static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(
                    id = "E-GPU-HOST-REFRESH-REFRESH-COPY-OVER-KEPT",
                    "a refresh of copy {} over {from:#x}..{to:#x} was kept by a title write and the write then noted pages of it (VICTORY_TITLE_WRITE_RANGE_CHECK=1, {n} so far); the old clear is used for the rest of the submission",
                    shadow.id()
                );
            }
            self.ahead.remove(&(Arc::as_ptr(&shadow) as usize));
            self.hit.0 = 0;
            self.sets.dropped(from, to);
            self.range_off = true;
        }
    }

    /// Before the asking, with [`super::front_ahead`]: takes the lists over
    /// from its threads, and what they brought up to date is in `ahead`, the
    /// rest is planned for [`Batch::refresh_front`]. Without summaries of all
    /// the lists nothing was done ahead that can be told.
    pub(super) fn plan_front(&mut self, runs: &[&HostList], parts: &[usize]) {
        self.ahead_changed();
        let early = super::front_ahead::early_on();
        let marked = self.marks.1 != 0;
        // A marked plan can widen spans before marks are voided. Preserve
        // only changed bounds if the opt-in retry extension is enabled.
        // Sample the switches before the plan; otherwise keep old fallback.
        if marked {
            self.raw_retry_marked = true;
            self.raw_retry_spans &= crate::toggled_off!("VICTORY_STALE_RETRY_SPANS")
                && crate::toggled_off!("VICTORY_STALE_RETRY_MARKS");
        }
        if !(early || marked) || !refresh_front() {
            return;
        }
        let Some(summaries) = runs.iter().map(|list| list.summary()).collect::<Option<Vec<_>>>() else {
            return;
        };
        let mut todo = if early {
            summaries.iter().for_each(|s| s.early.close());
            let (todo, done) = super::summary::join_prepared(&summaries, parts, true)
                .unwrap_or_else(|| join_fronts_early(&summaries, parts));
            summaries.iter().for_each(|s| s.early.forget());
            super::front_ahead::found(done.len(), todo.len());
            for (key, from, to) in done {
                self.ahead.insert(key, (from, to));
            }
            todo
        } else {
            super::summary::join_prepared(&summaries, parts, false).map(|(todo, _)| todo).unwrap_or_else(|| {
                let fronts: Vec<&ListFront> = summaries.iter().map(|s| &s.front).collect();
                join_fronts(&fronts, parts)
            })
        };
        if marked {
            // The copies a pass took after the title made these calls are left
            // out; the others are this pass's from here on (nothing looks
            // before it is done but the pass under flights, which leaves what
            // has this stamp alone: [`Batch::stale_from_spans`]).
            let (mark, pass) = self.marks;
            let all = todo.len();
            let look = crate::fresh::look();
            let (ahead, at, spans) = (&mut self.ahead, &self.spans_at, &mut self.spans);
            let (raw, recoverable) = (&mut self.raw_retry_bounds, &mut self.raw_retry_spans);
            todo.retain_mut(|(shadow, from, to)| {
                if look.fresh(&shadow.taken, shadow.id(), mark, *from, *to).is_some() {
                    ahead.insert(Arc::as_ptr(shadow) as usize, (*from, *to));
                    return false;
                }
                // What the groups before took of it too, so that the next one's
                // span, which is now this and now that part of it, lies in this
                // pass's. (Not of memory the kernel is asked about by range.)
                if let Some((a, b)) = shadow.taken.span()
                    && !shadow.asked_ahead()
                    && let Some(&i) = at.get(&(Arc::as_ptr(shadow) as usize))
                    && let Some(span) = spans.get_mut(i)
                {
                    (*from, *to) = ((*from).min(a), (*to).max(b));
                    (span.1, span.2) = widen_retry_bounds(raw, recoverable, i, (span.1, span.2), (*from, *to));
                }
                shadow.taken.set(pass, *from, *to);
                true
            });
            crate::fresh::count(crate::fresh::LEFT, (all - todo.len()) as u64);
            crate::fresh::count(crate::fresh::TOOK, todo.len() as u64);
        }
        self.planned = Some(todo);
    }

    /// The ranges of the submission's one asking: those of its spans the
    /// kernel knows and that were not brought up to date already.
    pub(super) fn gather_ranges(&mut self) {
        let lazy = self.lazy_active();
        let Batch { spans, ranges, ahead, planned, lazy: pieces, .. } = self;
        ranges.clear();
        let known = |key: usize, from: usize, to: usize| {
            planned.is_some() && ahead.get(&key).is_some_and(|&(a, b)| a <= from && to <= b)
        };
        // A span of the title's heap that crosses a card-memory arena is asked in the parts outside it: the
        // kernel refuses a range that holds the arena (it is not write-watched), and the asking then halves
        // the range until the parts answer, many refused calls for each span.
        let push_outside = |ranges: &mut Vec<(usize, usize)>, from: usize, to: usize| {
            for (at, len) in crate::native_r2::outside(from, to.saturating_sub(from)) {
                if len > 0 {
                    ranges.push((at, at + len));
                }
            }
        };
        let mut split = false;
        for s in spans.iter() {
            let key = Arc::as_ptr(&s.0) as usize;
            // (By pieces, the holes of a copy's span are not asked about: the
            // lists of this submission read none of them.)
            let mine = if lazy { pieces.get(&key) } else { None };
            if let Some(mine) = mine {
                watch_lazy::asked(key, mine, s.1, s.2);
                split = true;
                if s.0.asked_ahead() && !known(key, s.1, s.2) {
                    for (from, to) in watch_lazy::clip(mine, s.1, s.2) {
                        push_outside(ranges, from, to);
                    }
                }
            } else if s.0.asked_ahead() && !known(key, s.1, s.2) {
                push_outside(ranges, s.1, s.2);
            }
        }
        if split {
            watch_lazy::submission();
        }
    }

    /// Before the steps of `runs` ([`refresh_front`]), a new part of the
    /// submission beginning at each of `parts`.
    pub(super) fn refresh_front(&mut self, runs: &[&HostList], parts: &[usize]) {
        let _walk = lean::walking(lean::Walk::RefreshFront);
        let mut planning = crate::timeline::span("refreshes in front: the steps gathered");
        let mut due = Vec::new();
        // With `VICTORY_LIST_SUMMARY`, the lists' folds made when they closed
        // (all of them, or the walk below): the same spans the serial walk
        // makes, for any number of steps. Runs on the submitting thread.
        let summaries: Option<Vec<_>> = runs.iter().map(|list| list.summary()).collect();
        let wide_plan = wide_plan_needed(
            summaries.is_some(),
            crate::watch::port_guard_plan,
            runs.len(),
            runs.iter().map(|list| list.deferred().copies.len()),
        );
        let spans = if let Some(summaries) = summaries {
            let textures = wide_textures();
            if textures {
                for sum in &summaries {
                    for staging in &sum.front.textures {
                        if self.texture_due(staging) {
                            due.push(staging.clone());
                        }
                    }
                }
            }
            planning.next("refreshes in front: the spans");
            match self.planned.take() {
                Some(todo) => todo,
                None => {
                    super::summary::join_prepared(&summaries, parts, false)
                        .map(|(todo, _)| todo)
                        .or_else(|| {
                            if !crate::toggled_off!("VICTORY_FRONT_SPAN_INDEX") || !join_flat() || self.spans.is_empty() {
                                return None;
                            }
                            let joined = join_fronts_from_spans(&summaries, parts, &self.spans, &self.spans_at);
                            if joined.is_some() {
                                crate::tally!("front_span_index.joins", 1);
                                crate::tally!("front_span_index.owner_walks_omitted", summaries.iter().map(|s| s.front.shadows().len()).sum::<usize>());
                            } else {
                                crate::tally!("front_span_index.fallback", 1);
                            }
                            joined
                        })
                        .unwrap_or_else(|| {
                            let fronts: Vec<&ListFront> = summaries.iter().map(|s| &s.front).collect();
                            join_fronts(&fronts, parts)
                        })
                }
            }
        } else if wide_plan {
            let textures = wide_textures();
            let deferred: Vec<_> = runs.iter().map(|list| list.deferred_mutex()).collect();
            let fronts = crate::shadow::wide_map(deferred.len(), |n| {
                list_front(&deferred[n].lock().unwrap_or_else(|e| e.into_inner()).copies, textures)
            });
            planning.next("refreshes in front: the spans");
            for front in &fronts {
                for staging in &front.textures {
                    if self.texture_due(staging) {
                        due.push(staging.clone());
                    }
                }
            }
            let fronts: Vec<&ListFront> = fronts.iter().collect();
            join_fronts(&fronts, parts)
        } else {
            let mut copies: ByCopy<Arc<Shadow>> = ByCopy::default();
            let mut touches = Vec::new();
            for (n, list) in runs.iter().enumerate() {
                if parts.contains(&n) {
                    touches.push(Touch::Part);
                }
                let mut last = 0;
                for step in &list.deferred().copies {
                    match step {
                        Step::Refresh(shadow, at, len) => {
                            let key = Arc::as_ptr(shadow) as usize;
                            if key != last {
                                copies.entry(key).or_insert_with(|| shadow.clone());
                                last = key;
                            }
                            touches.push(Touch::Refresh(key, *at, *at + *len));
                        }
                        Step::GpuWrite(shadow, ..) => touches.push(Touch::Write(Arc::as_ptr(shadow) as usize)),
                        Step::Texture(staging) if wide_textures() && self.texture_due(staging) => {
                            due.push(staging.clone());
                        }
                        _ => {}
                    }
                }
            }
            planning.next("refreshes in front: the spans");
            front_spans(touches.into_iter())
                .into_iter()
                .filter_map(|(key, from, to)| Some((copies.remove(&key)?, from, to)))
                .collect()
        };
        planning.end();
        self.front = true;
        self.ahead_changed();
        for (shadow, from, to) in &spans {
            self.ahead.insert(Arc::as_ptr(shadow) as usize, (*from, *to));
        }
        let lazy = self.lazy_table();
        Self::execute_refresh_batch(spans, due, Vec::new(), true, lazy);
        if beside::writes_on() {
            let todo = beside::post_write_refreshes(runs, &self.ahead);
            self.beside.hand_writes(todo);
        }
    }

    /// Unified refresh execution used by both [`Batch::refresh_front`] and
    /// [`Batch::flush`]. Avoids duplicate lock acquisitions per span and keeps
    /// diagnostics accounting identical across both paths.
    ///
    /// `fills` (`VICTORY_GROUP_PASS`, see `group_pass`): fills of upload memory
    /// done in the same pass, after the spans and textures in the job list.
    fn execute_refresh_batch(
        mut spans: Vec<(Arc<Shadow>, usize, usize)>,
        due: Vec<Arc<Staging>>,
        fills: Vec<(usize, usize, usize)>,
        front_mode: bool,
        lazy: Option<Arc<watch_lazy::Pieces>>,
    ) {
        if spans.is_empty() && due.is_empty() {
            fill_now(fills);
            return;
        }
        let fills = Arc::new(fills);
        let fill_jobs = fills.len().div_ceil(FILL_PART);
        #[cfg(feature = "diagnostics")]
        {
            FLUSHES.flushes.fetch_add(1, Ordering::Relaxed);
            FLUSHES.spans.fetch_add(spans.len() as u64, Ordering::Relaxed);
        }
        if front_mode {
            lean::flushed(lean::Cause::Front, spans.len());
        }
        let _flush = crate::timeline::span("refreshes of copies");
        let started = std::time::Instant::now();
        let before = [0, 2].map(|i| PREPARING[i].load(Ordering::Relaxed));

        let light = crate::watch::light();
        drop_known(&mut spans);

        let big_fills = if wide_fills() && fills.len() >= FILL_FEW { fill_jobs } else { 0 };
        let wide_eligible = front_mode || (wide_refresh() && spans.len() + due.len() + big_fills >= 4);
        let many = light
            && (spans.len() > FEW_SPANS || (crate::watch::port_guard_plan() && wide_eligible && spans.len() + due.len() >= 4));
        if light && !many && !spans.is_empty() {
            let _known = crate::timeline::span("refreshes in front: those known to copy nothing");
            #[cfg(feature = "diagnostics")]
            let all = spans.len();
            if clean_fast() {
                // One look at the journal for all the spans, the memo first
                // (`clean_fast`). (Asked with the journal held, and let go
                // after it: a copy whose last holder this is may take the
                // journal as it goes.)
                let keep: Vec<bool> = {
                    let look = crate::watch::look();
                    spans
                        .iter()
                        .map(|(shadow, from, to)| {
                            !(told_known(&look, shadow, *from, *to) || shadow.nothing_new_in(&look, *from, *to - *from))
                        })
                        .collect()
                };
                let mut keep = keep.into_iter();
                spans.retain(|_| keep.next().unwrap_or(true));
            } else {
                spans.retain(|(shadow, from, to)| !known_new(shadow, *from, *to));
            }
            #[cfg(feature = "diagnostics")]
            FLUSHES.known_clean.fetch_add((all - spans.len()) as u64, Ordering::Relaxed);
        }

        let ahead = spans.len() > 1;
        if ahead && !crate::watch::ask_stands() {
            #[cfg(feature = "diagnostics")]
            let asking = std::time::Instant::now();
            let ranges: Vec<(usize, usize)> = spans.iter().filter(|r| r.0.asked_ahead()).map(|r| (r.1, r.2)).collect();
            crate::watch::ask_ahead(&ranges);
            #[cfg(feature = "diagnostics")]
            rstat::ns(rstat::ASK, asking);
        }

        let go_wide = front_mode || (wide_refresh() && spans.len() + due.len() + big_fills >= 4);
        if go_wide {
            #[cfg(feature = "diagnostics")]
            FLUSHES.wide_spans.fetch_add(spans.len() as u64, Ordering::Relaxed);
            if light {
                const RUN: usize = 32;
                let big = longest_first(&mut spans);
                if many && (front_runs() || refresh_memo() || clean_fast()) {
                    let runs = big + (spans.len() - big).div_ceil(RUN);
                    let n = spans.len();
                    let base = runs + due.len();
                    let fills = fills.clone();
                    wide_refreshes(base + fill_jobs, n, false, usize::MAX, move |i| {
                        if i >= base {
                            fill_job(&fills, i - base);
                            return;
                        }
                        let Some(r) = i.checked_sub(due.len()) else {
                            due[i].refresh();
                            return;
                        };
                        let run = if r < big {
                            &spans[r..r + 1]
                        } else {
                            &spans[big + (r - big) * RUN..(big + (r - big + 1) * RUN).min(spans.len())]
                        };
                        let mut copies = [false; RUN];
                        {
                            let look = crate::watch::look();
                            for (k, (shadow, from, to)) in run.iter().enumerate() {
                                copies[k] = !told_known(&look, shadow, *from, *to)
                                    && !shadow.nothing_new_in(&look, *from, *to - *from);
                            }
                        }
                        for (k, (shadow, from, to)) in run.iter().enumerate() {
                            if copies[k] {
                                Self::refresh_one(&lazy, shadow, *from, *to);
                            } else {
                                #[cfg(feature = "diagnostics")]
                                FLUSHES.known_clean.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                } else {
                    // (A run of the branch above holds 32 spans of any heat:
                    // the order is for this one, a job to a span. Behind the
                    // spans `longest_first` put first.)
                    let hot = hot_first(&mut spans[big..]);
                    let n = spans.len();
                    // A few copies, and no texture or only small ones (the
                    // latter with `VICTORY_REFRESH_PROBE_TEXTURES`).
                    let small = !many && fill_jobs == 0 && (due.is_empty() || lean::textures_small(&due, n));
                    // (The textures and the spans put first go one at a time.)
                    let solo = due.len() + big + hot;
                    let base = spans.len() + due.len();
                    let fills = fills.clone();
                    wide_refreshes(base + fill_jobs, n, small, solo, move |i| {
                        if i >= base {
                            fill_job(&fills, i - base);
                            return;
                        }
                        let Some(i) = i.checked_sub(due.len()) else {
                            due[i].refresh();
                            return;
                        };
                        let (shadow, from, to) = &spans[i];
                        if many && known_new(shadow, *from, *to) {
                            #[cfg(feature = "diagnostics")]
                            FLUSHES.known_clean.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        Self::refresh_one(&lazy, shadow, *from, *to);
                    });
                }
            } else {
                let mut jobs: Vec<Box<dyn FnOnce() + Send>> = Vec::with_capacity(due.len() + spans.len());
                for staging in due {
                    jobs.push(Box::new(move || staging.refresh()));
                }
                for (shadow, from, to) in spans {
                    let lazy = lazy.clone();
                    jobs.push(Box::new(move || Self::refresh_one(&lazy, &shadow, from, to)));
                }
                for k in 0..fill_jobs {
                    let fills = fills.clone();
                    jobs.push(Box::new(move || fill_job(&fills, k)));
                }
                crate::shadow::wide_run(jobs);
            }
        } else {
            for staging in due {
                staging.refresh();
            }
            for (shadow, from, to) in spans {
                Self::refresh_one(&lazy, &shadow, from, to);
            }
            (0..fill_jobs).for_each(|k| fill_job(&fills, k));
        }

        if ahead {
            #[cfg(feature = "diagnostics")]
            let asking = std::time::Instant::now();
            crate::watch::ask_ahead_done();
            #[cfg(feature = "diagnostics")]
            rstat::ns(rstat::ASK, asking);
        }

        // The time counted is wall-clock elapsed, not the sum across worker threads.
        let took = started.elapsed().as_micros() as u64;
        let summed = [0, 2]
            .map(|i| PREPARING[i].load(Ordering::Relaxed))
            .iter()
            .zip(before)
            .map(|(now, was)| now.saturating_sub(was))
            .collect::<Vec<_>>();
        PREPARING[2].fetch_sub(summed[1], Ordering::Relaxed);
        PREPARING[0].fetch_sub(summed[0], Ordering::Relaxed);
        PREPARING[0].fetch_add(took, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        SPLIT[6].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    /// Before the steps of `runs` ([`ahead_of_writes`]); copies and fills
    /// that `taken` names are not done on the CPU.
    pub(super) fn refresh_ahead(&mut self, runs: &[&HostList], taken: impl Fn(&HostList, usize) -> bool) {
        let _walk = lean::walking(lean::Walk::RefreshAhead);
        let mut copies: ByCopy<Arc<Shadow>> = ByCopy::default();
        let mut touches = Vec::new();
        'steps: for list in runs {
            for (i, step) in list.deferred().copies.iter().enumerate() {
                touches.push(match step {
                    Step::Refresh(shadow, at, len) => {
                        let key = Arc::as_ptr(shadow) as usize;
                        copies.entry(key).or_insert_with(|| shadow.clone());
                        Touch::Refresh(key, *at, *at + *len)
                    }
                    Step::GpuWrite(shadow, ..) => Touch::Write(Arc::as_ptr(shadow) as usize),
                    Step::Copy(..) if taken(list, i) => Touch::Nothing,
                    Step::Copy(..) | Step::Run(_) | Step::Placed(_) => {
                        touches.push(Touch::Title);
                        break 'steps;
                    }
                    _ => Touch::Nothing,
                });
            }
        }
        let due: Vec<_> = written_spans(touches.into_iter())
            .into_iter()
            .filter_map(|(key, from, to)| Some((copies.get(&key)?.clone(), from, to)))
            .collect();
        self.ahead_changed();
        for (shadow, from, to) in &due {
            self.ahead.insert(Arc::as_ptr(shadow) as usize, (*from, *to));
        }
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        let started = std::time::Instant::now();
        let before = PREPARING[0].load(Ordering::Relaxed);
        let n = due.len();
        super::group_pass::each(super::group_pass::Site::Ahead, n, n, move |i| {
            let (shadow, from, to) = &due[i];
            if !shadow.nothing_new(*from, *to - *from) {
                Self::update(shadow, *from, *to);
            }
        });
        let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
        PREPARING[0].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            let ns = began.elapsed().as_nanos() as u64;
            SPLIT[6].fetch_add(ns, Ordering::Relaxed);
            SPLIT[9].fetch_add(ns, Ordering::Relaxed);
        }
    }

    /// The fills noted are done.
    pub(super) fn fill(&mut self) {
        self.fill_unhanded();
        self.beside.wait_fills();
    }

    /// The fills noted and not handed to the threads are done here.
    pub(super) fn fill_unhanded(&mut self) {
        if self.fills.is_empty() {
            return;
        }
        fill_now(std::mem::take(&mut self.fills));
    }

    /// `VICTORY_FILLS_BESIDE`: a fill was noted; with [`beside::HAND_AT`] of
    /// them noted they go to the threads, and the lane goes on.
    pub(super) fn hand_fills(&mut self) {
        if self.fills.len() >= beside::HAND_AT {
            let fills = std::mem::take(&mut self.fills);
            self.beside.hand_fills(fills);
        }
    }

    /// `VICTORY_FILLS_BESIDE`, in place of [`Batch::fill`] in front of a step
    /// that writes `write` and reads `read` (address, length) of title
    /// memory: only the fills that read what it writes, or write what it
    /// reads or writes, are done first (those noted and not handed over, here,
    /// as before; those handed over, waited for). The others stay in the air
    /// or noted: their bytes are not touched by the step.
    pub(super) fn fill_before(&mut self, write: (usize, usize), read: (usize, usize)) {
        let hit = |at: usize, len: usize, b: (usize, usize)| len > 0 && b.1 > 0 && at < b.0 + b.1 && b.0 < at + len;
        if self.fills.iter().any(|&(dst, src, len)| hit(src, len, write) || hit(dst, len, write) || hit(dst, len, read)) {
            self.fill_unhanded();
        }
        self.beside.wait_fills_for(write, read);
    }

    /// Before a step that may read what refreshes handed to the threads write
    /// (a copy's CPU side).
    pub(super) fn wait_writes(&mut self) {
        self.beside.wait_writes();
    }

    /// The end of the group: what was handed to the threads is done.
    pub(super) fn wait_beside(&mut self) {
        self.beside.wait_all();
    }

    /// The textures due are brought up to date.
    pub(super) fn refresh_textures(&mut self) {
        if self.due.len() < 2 || !wide_textures() {
            self.due.drain(..).for_each(|staging| staging.refresh());
            return;
        }
        let _textures = crate::timeline::span("textures brought up to date");
        let started = std::time::Instant::now();
        let before = PREPARING[2].load(Ordering::Relaxed);
        let due = std::mem::take(&mut self.due);
        let n = due.len();
        super::group_pass::each(super::group_pass::Site::Textures, n, n, move |i| due[i].refresh());
        let summed = PREPARING[2].load(Ordering::Relaxed).saturating_sub(before);
        PREPARING[2].fetch_sub(summed.saturating_sub(started.elapsed().as_micros() as u64), Ordering::Relaxed);
    }

    pub(super) fn flush(&mut self, by: lean::Cause) {
        self.flush_with(by, Vec::new());
    }

    /// [`Batch::flush`] with the fills noted done in the same pass
    /// (`VICTORY_GROUP_PASS`).
    pub(super) fn flush_with_fills(&mut self, by: lean::Cause) {
        let fills = std::mem::take(&mut self.fills);
        self.flush_with(by, fills);
    }

    fn flush_with(&mut self, by: lean::Cause, fills: Vec<(usize, usize, usize)>) {
        self.beside.wait_writes();
        self.index.clear();
        if self.refreshes.is_empty() {
            if fills.is_empty() || !wide_textures() {
                self.refresh_textures();
                fill_now(fills);
            } else {
                let due = std::mem::take(&mut self.due);
                Self::execute_refresh_batch(Vec::new(), due, fills, false, None);
            }
            return;
        }
        lean::flushed(by, self.refreshes.len());
        let spans = std::mem::take(&mut self.refreshes);
        let due = if wide_textures() {
            std::mem::take(&mut self.due)
        } else {
            self.refresh_textures();
            Vec::new()
        };
        let lazy = self.lazy_table();
        Self::execute_refresh_batch(spans, due, fills, false, lazy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::split;

    #[test]
    fn retry_requires_unmodified_raw_spans_and_no_marks() {
        let mut batch = Batch::default();
        assert!(!batch.can_retry_spans(true));
        batch.raw_retry_spans = true;
        assert!(batch.can_retry_spans(true));
        assert!(!batch.can_retry_spans(false));
        batch.marks = (1, 2);
        assert!(!batch.can_retry_spans(true));
        // If originals were not retained, voiding marks is insufficient.
        batch.raw_retry_spans = false;
        batch.marks = (0, 0);
        assert!(!batch.can_retry_spans(true));
    }

    #[test]
    fn marked_retry_preserves_first_raw_bounds_until_cap_or_fallback() {
        let mut batch = Batch::default();
        batch.raw_retry_spans = true;
        batch.raw_retry_marked = true;
        batch.marks = (1, 2);
        let raw = &mut batch.raw_retry_bounds;
        let ok = &mut batch.raw_retry_spans;
        assert_eq!(widen_retry_bounds(raw, ok, 3, (100, 200), (120, 180)), (100, 200));
        assert!(raw.is_empty());
        assert_eq!(widen_retry_bounds(raw, ok, 3, (100, 200), (90, 210)), (90, 210));
        assert_eq!(widen_retry_bounds(raw, ok, 3, (90, 210), (80, 220)), (80, 220));
        assert_eq!(raw.get(&3), Some(&(100, 200)));
        assert_eq!(widen_retry_bounds(raw, ok, 7, (300, 400), (250, 350)), (250, 400));
        assert_eq!(raw.get(&7), Some(&(300, 400)));
        assert!(!batch.can_retry_spans(true));
        batch.marks = (0, 0);
        assert!(batch.can_retry_spans(true));
        let raw = &mut batch.raw_retry_bounds;
        let ok = &mut batch.raw_retry_spans;
        for i in 10..10 + RETRY_BOUNDS_MOST {
            widen_retry_bounds(raw, ok, i, (100, 200), (90, 210));
        }
        assert!(!*ok && raw.is_empty());
        assert!(!batch.can_retry_spans(true));
    }

    #[test]
    fn parallel_refresh_is_default_on_multicore_and_can_be_overridden() {
        assert!(wide_refresh_enabled(None, Some(4)));
        assert!(wide_refresh_enabled(None, Some(16)));
        assert!(!wide_refresh_enabled(None, Some(2)));
        assert!(!wide_refresh_enabled(None, None));
        assert!(wide_refresh_enabled(Some("1"), Some(1)));
        assert!(!wide_refresh_enabled(Some("0"), Some(16)));
        assert!(wide_refresh_enabled(Some("auto"), Some(4)));
    }

    #[test]
    fn legacy_wide_plan_only_reads_lengths_until_needed() {
        let lengths = [0, WIDE_PLAN_STEPS - 1, 1, usize::MAX];
        let calls = std::cell::Cell::new(0);
        let counted = || lengths.iter().copied().inspect(|_| calls.set(calls.get() + 1));
        assert!(!wide_plan_needed(true, || panic!("summaries already available"), lengths.len(), counted()));
        assert!(!wide_plan_needed(false, || false, lengths.len(), counted()));
        assert!(!wide_plan_needed(false, || true, 0, counted()));
        assert!(!wide_plan_needed(false, || true, 1, counted()));
        assert_eq!(calls.get(), 0);
        assert!(wide_plan_needed(false, || true, lengths.len(), counted()));
        assert_eq!(calls.get(), 3);
        assert!(!wide_plan_needed(false, || true, 2, [0, WIDE_PLAN_STEPS - 1].into_iter()));
        assert!(wide_plan_needed(false, || true, 2, [WIDE_PLAN_STEPS, 0].into_iter()));
        assert!(wide_plan_needed(false, || true, 2, [usize::MAX, usize::MAX].into_iter()));
        for a in [0, 1, WIDE_PLAN_STEPS - 1, WIDE_PLAN_STEPS, WIDE_PLAN_STEPS + 1] {
            for b in [0, 1, WIDE_PLAN_STEPS - 1, WIDE_PLAN_STEPS, WIDE_PLAN_STEPS + 1] {
                assert_eq!(wide_plan_needed(false, || true, 2, [a, b].into_iter()), a + b >= WIDE_PLAN_STEPS);
            }
        }
    }

    #[test]
    fn lists_folded_apart_and_joined_give_the_submissions_spans() {
        let mut seed = 0x9e37_79b9_u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..3000 {
            let lists = 1 + next(8);
            let copies = 1 + next(6);
            let mut parts = Vec::new();
            let mut whole: Vec<Touch> = Vec::new();
            let mut folds = Vec::new();
            for n in 0..lists {
                if n > 0 && next(4) == 0 {
                    parts.push(n);
                    whole.push(Touch::Part);
                }
                let mut mine: Vec<Touch> = Vec::new();
                for _ in 0..next(12) {
                    let key = 0x1000 * (1 + next(copies));
                    if next(5) == 0 {
                        mine.push(Touch::Write(key));
                        whole.push(Touch::Write(key));
                    } else {
                        let from = next(100);
                        let to = from + 1 + next(50);
                        mine.push(Touch::Refresh(key, from, to));
                        whole.push(Touch::Refresh(key, from, to));
                    }
                }
                folds.push(fold_touches(mine.into_iter()));
            }
            let want = front_spans(whole.into_iter());
            let got = join_keys(folds.iter().map(|f| f.as_slice()), &parts);
            assert_eq!(got, want, "parts {parts:?}");
        }
    }

    #[test]
    fn indexed_front_fold_keeps_first_touch_not_owner_order_and_rejects_missing_range() {
        let folds = [
            vec![(20, usize::MAX, 0, true), (90, usize::MAX, 0, true), (10, 30, 40, false)],
            vec![(20, 100, 110, false), (10, 20, 35, false)],
            vec![(20, 200, 210, true), (10, 50, 60, false)],
            vec![(20, 190, 220, false), (10, 0, 12, false)],
        ];
        // Full-span order is reversed from the front's first-touch order.
        let keys = [10, 20, 30];
        let run = |keys: &[usize]| indexed_front_fold(
            folds.iter().map(Vec::as_slice), &[2], keys.len(),
            |key| keys.iter().position(|&k| k == key),
            |i, from, to| (keys[i], from, to),
        );
        assert_eq!(run(&keys).unwrap(), join_keys(folds.iter().map(Vec::as_slice), &[2]));
        assert_eq!(run(&keys).unwrap(), vec![(20, 200, 210), (10, 0, 60)]);
        assert!(run(&[10, 30]).is_none());
        // Failed fold must not contaminate reused scratch.
        assert_eq!(run(&keys).unwrap(), vec![(20, 200, 210), (10, 0, 60)]);
    }

    #[test]
    fn everything_is_refreshed_in_front_but_what_a_part_gave_its_shaders() {
        use Touch::{Nothing, Part, Refresh, Title, Write};
        let found = front_spans(
            [
                Refresh(1, 10, 20),
                Refresh(1, 12, 25),
                Refresh(2, 0, 5),
                Nothing,
                Write(1),
                Refresh(1, 0, 100),
                Write(3),
                Refresh(3, 1, 2),
                Title,
                Refresh(4, 7, 9),
                Part,
                Refresh(1, 30, 40),
                Write(4),
                Refresh(4, 0, 9),
            ]
            .into_iter(),
        );
        assert_eq!(found, [(1, 10, 40), (2, 0, 5), (4, 7, 9)]);
    }

    #[test]
    fn a_submission_is_cut_between_its_lists() {
        let Ok([first, second]) = split(vec!['a', 'b', 'c', 'd', 'e'], vec![1, 3, 0], 1) else {
            panic!("no list is named twice");
        };
        let run = |(lists, order): &(Vec<char>, Vec<usize>)| order.iter().map(|&i| lists[i]).collect::<String>();
        assert_eq!((run(&first), run(&second)), ("b".into(), "da".into()));
        assert_eq!(first.0.len() + second.0.len(), 5);
        assert!(split(vec!['a', 'b'], vec![0, 1, 0], 2).is_err());
        assert!(split(vec!['a', 'b'], vec![0, 1], 0).is_err());
    }

    #[test]
    fn what_is_written_is_refreshed_ahead_up_to_its_write_and_to_title_writes() {
        use Touch::{Nothing, Refresh, Title, Write};
        let mut found = written_spans(
            [
                Refresh(1, 10, 20),
                Refresh(2, 0, 5),
                Nothing,
                Refresh(1, 30, 40),
                Write(1),
                Refresh(1, 0, 100),
                Write(3),
                Refresh(3, 1, 2),
                Refresh(4, 7, 9),
                Write(4),
                Title,
                Write(2),
            ]
            .into_iter(),
        );
        found.sort_unstable();
        assert_eq!(found, [(1, 10, 40), (4, 7, 9)]);
    }

    #[test]
    fn hot_items_go_first_and_the_rest_keep_their_places_among_themselves() {
        let mut items: Vec<usize> = vec![0, 70 << 10, 1, 64 << 10, 2, (64 << 10) - 1, 1 << 20, 3];
        let hot = partition_hot(&mut items, |&h| h);
        assert_eq!(hot, 3);
        let mut first = items[..hot].to_vec();
        first.sort_unstable();
        assert_eq!(first, [64 << 10, 70 << 10, 1 << 20]);
        assert!(items[hot..].iter().all(|&h| h < HOT_FROM));
        assert_eq!(partition_hot(&mut [] as &mut [usize], |&h| h), 0);
        assert_eq!(partition_hot(&mut [1usize, 2], |&h| h), 0);
    }

    #[test]
    fn heat_counts_whole_4_kib_and_saturates() {
        use crate::shadow::heat_units;
        assert_eq!(heat_units(0), 0);
        assert_eq!(heat_units(1), 1);
        assert_eq!(heat_units(4096), 1);
        assert_eq!(heat_units(4097), 2);
        assert_eq!(heat_units(usize::MAX), u32::MAX);
        // 64 KiB is where a span goes first.
        assert_eq!(heat_units(HOT_FROM) as usize * 4096, HOT_FROM);
    }

    #[test]
    fn wide_map_returns_indexed_results_without_locks() {
        let items: Vec<usize> = (0..64).map(|i| i * 3 + 1).collect();
        let got = crate::shadow::wide_map(items.len(), |i| items[i] * 2);
        let want: Vec<usize> = items.iter().map(|&v| v * 2).collect();
        assert_eq!(got, want);
    }
}

#[cfg(test)]
mod keep_tests {
    use super::{ByCopy, keep_outside};

    /// Three entries (by number): 100..200, 300..400 and 500..600.
    fn entries() -> ByCopy<(usize, usize)> {
        [(1, (100, 200)), (2, (300, 400)), (3, (500, 600))].into_iter().collect()
    }

    #[test]
    fn entries_clear_of_the_ranges_are_kept_and_the_rest_dropped() {
        let mut ahead = entries();
        // Inside the second, across the end of the third's start.
        let dropped = keep_outside(&mut ahead, &[(350, 360), (450, 520)]);
        assert_eq!(dropped, 2);
        assert_eq!(ahead.keys().copied().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn an_entry_that_only_touches_a_ranges_end_is_kept() {
        let mut ahead = entries();
        // Ends where the first begins; begins where the first ends.
        assert_eq!(keep_outside(&mut ahead, &[(50, 100), (200, 250)]), 0);
        assert_eq!(ahead.len(), 3);
    }

    #[test]
    fn a_range_over_everything_drops_everything() {
        let mut ahead = entries();
        assert_eq!(keep_outside(&mut ahead, &[(0, 1000)]), 3);
        assert!(ahead.is_empty());
    }

    #[test]
    fn no_ranges_drop_nothing() {
        let mut ahead = entries();
        assert_eq!(keep_outside(&mut ahead, &[]), 0);
        assert_eq!(ahead.len(), 3);
    }
}
