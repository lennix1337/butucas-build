//! What a late list may not run past: scans of the writes in flight against
//! what a list reads, the blame counters for each refusal, and the stale
//! ranges under a flight.
//! Runs on the submit thread at preparation. Guards rule 1: a read is only
//! a guess until the submission, and rule 2 for what is still in the air.
//! Neighbours: `line`, `joins`, `stale_beside`, `torn`.

use super::*;

/// Whether `[from, to)` touches one of `ranges` (in order, joined).
pub(super) fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

/// Whether two sorted, disjoint range slices overlap anywhere (O(N+M) merge
/// or O(min log max) when sizes are skewed).
pub(super) fn ranges_meet(ranges: &[(usize, usize)], other: &[(usize, usize)]) -> bool {
    if ranges.is_empty() || other.is_empty() {
        return false;
    }
    let (a, b) = if ranges.len() <= other.len() { (ranges, other) } else { (other, ranges) };
    if a.len().saturating_mul(8) < b.len() {
        a.iter().any(|&(from, to)| touches(b, from, to))
    } else {
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i].1 <= b[j].0 {
                i += 1;
            } else if b[j].1 <= a[i].0 {
                j += 1;
            } else {
                return true;
            }
        }
        false
    }
}

/// `ranges` with `more`, in order, joined where they overlap or touch.
pub(super) fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    if ranges.windows(2).all(|w| w[0].1 < w[1].0) {
        return;
    }
    ranges.sort_unstable();
    if crate::toggled_off!("VICTORY_SUBMIT_SCRATCH") {
        // Joined in place: no second vector for each call (the planning of a
        // submission calls this once for each round, 1 % of the thread).
        let mut at = 0;
        for i in 1..ranges.len() {
            let (from, to) = ranges[i];
            if from <= ranges[at].1 {
                ranges[at].1 = ranges[at].1.max(to);
            } else {
                at += 1;
                ranges[at] = (from, to);
            }
        }
        ranges.truncate(if ranges.is_empty() { 0 } else { at + 1 });
        return;
    }
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    *ranges = out;
}

/// Whether anything is in the air.
pub(super) fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    // (With the relay: also while flights are being landed.)
    line.has_flying_runs()
}

/// With flights in the air ([`late`]): why `runs` cannot be prepared
/// before they are settled, if so. Preparing reads title memory on the
/// CPU (the title's buffer copies, fills of upload memory, textures) and
/// runs steps of ours that may read or write it anywhere; what the
/// flights' shaders write is not there yet.
pub(super) fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    let (written, copies) = {
        let line = line();
        if line.written().is_empty() {
            return None;
        }
        (line.written().to_vec(), card_steps::copies(&line))
    };
    blocked_by(&written, runs, true).or_else(|| card_steps::copied_read(&copies, runs).then_some(WHY_READ))
}

/// Whether a small fill of upload memory, or copy of a title buffer, goes on without waiting for
/// flights when the title itself wrote the memory since they were given it
/// (`VICTORY_FILL_TITLE=1`; off by default).
///
/// The title's 174 MB heap is declared written as a whole (a root view has
/// no size), and the title keeps a ring of constants in it: one fill of 480
/// bytes a frame, at a new place each time, waited for every flight's
/// copy-back, some 30 ms of a 130 ms frame (run blame1: 38 of the 40 waits
/// named). The title writes those bytes just before the draw that reads
/// them, which takes the block's guard off ([`crate::watch::written_since_taken`]).
///
/// Or no shader's write went into that page in the last 600 frames
/// ([`crate::watch::landed_lately`]): the first alone left two thirds of
/// the wait, for constants at the end of a 64 KiB page that the title wrote
/// before the page was taken.
///
/// What can go wrong: a constant a flight's shader really writes, in a
/// block that the title (or an earlier flight's copy-back) also wrote, or
/// for the first time, is read as it was before that flight.
pub(super) fn fill_is_titles(src: usize, len: usize) -> bool {
    const SMALL: usize = 64 << 10;
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("VICTORY_FILL_TITLE").is_some_and(|v| v == "1"));
    on && len <= SMALL && (crate::watch::written_since_taken(src, len) || !crate::watch::landed_lately(src, len, 600))
}

/// Diagnostics: the waits for flights, by what waited, why it was not done
/// on the card ([`card_steps`]), its bytes, and the declared write it lies
/// in (start, bytes).
#[cfg(feature = "ab")]
pub(super) type Blamed = (&'static str, &'static str, usize, usize, usize);
/// How often and how long, and the address the last one read.
#[cfg(feature = "ab")]
pub(super) static BLAME: Mutex<Option<std::collections::HashMap<Blamed, (u64, u64, usize)>>> = Mutex::new(None);
/// What the wait that comes next is for, and why not on the card.
#[cfg(feature = "ab")]
pub(super) static BLAMED: Mutex<(Option<(Blamed, usize)>, &'static str)> = Mutex::new((None, ""));

/// Diagnostics: shader writes declared over a megabyte or more: the range
/// (from, to) and what declares it ([`wide_write`]): how often, and its
/// shaders.
#[cfg(feature = "diagnostics")]
pub(super) static WIDE_WRITES: Mutex<Option<std::collections::HashMap<(usize, usize, usize), (u64, String)>>> = Mutex::new(None);

/// Diagnostics: a draw or dispatch declares that it writes `len` bytes at
/// `address`, through a root view of `pipeline`, a view in a table (0) or a
/// raw address (1).
#[cfg(feature = "diagnostics")]
pub(crate) fn wide_write(address: u64, len: u64, pipeline: usize) {
    if len < 1 << 20 {
        return;
    }
    let mut all = WIDE_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let e = all
        .get_or_insert_with(Default::default)
        .entry((address as usize, (address + len) as usize, pipeline))
        .or_insert_with(|| {
            let shaders = match pipeline {
                0 => "a view in a table".into(),
                1 => "a raw address".into(),
                p => crate::pipeline::host_pipeline(p as crate::object::This).map_or_else(String::new, |p| {
                    p.stages.iter().map(|s| s.shader.hash.to_string()).collect::<Vec<_>>().join("+")
                }),
            };
            (0, shaders)
        });
    e.0 += 1;
}

#[cfg(feature = "ab")]
pub(super) fn blame(kind: &'static str, written: &[(usize, usize)], at: usize, len: usize) {
    let i = written.partition_point(|r| r.1 <= at);
    let (from, to) = written.get(i).copied().unwrap_or((0, 0));
    let mut blamed = BLAMED.lock().unwrap_or_else(|e| e.into_inner());
    let why = blamed.1;
    blamed.0 = Some(((kind, why, len, from, to - from), at));
}

/// Why [`card_steps`] left the submission to the wait that comes next.
#[cfg(feature = "ab")]
pub(super) fn refused(why: &'static str) {
    *BLAMED.lock().unwrap_or_else(|e| e.into_inner()) = (None, why);
}

/// The wait that comes next is for these ranges ([`stale_under_flights`]).
#[cfg(feature = "diagnostics")]
pub(super) fn blame_stale(stale: &[(std::sync::Arc<crate::shadow::Shadow>, usize, usize)]) {
    if let Some((shadow, from, _)) = stale.first() {
        let (start, len) = shadow.span();
        let key = ("title memory changed under shader writes", crate::shadow::stale_why(), 0, start as usize, len as usize);
        BLAMED.lock().unwrap_or_else(|e| e.into_inner()).0 = Some((key, *from));
    }
}

/// The wait for what [`blame`] last named, or a wait of another reason than
/// title memory read, took `us`.
#[cfg(feature = "ab")]
pub(super) fn blamed(why: usize, us: u64) {
    let (named, refused) = std::mem::take(&mut *BLAMED.lock().unwrap_or_else(|e| e.into_inner()));
    let (key, at) = match (why, named) {
        (WHY_READ | WHY_STALE, Some(named)) => named,
        (WHY_READ, None) => (("a host copy of what a copy done on the card wrote", refused, 0, 0, 0), 0),
        _ => {
            let kind = match why {
                WHY_SYNC => "a synchronous submission, a present or the sweep",
                WHY_VALUE => "a memory value",
                WHY_STALE => "title memory changed under shader writes",
                WHY_RUN => "a step of ours",
                WHY_MOST => "lists in the air",
                WHY_FENCE => "a blocking fence wait",
                _ => "another reason",
            };
            ((kind, "", 0, 0, 0), 0)
        }
    };
    let mut all = BLAME.lock().unwrap_or_else(|e| e.into_inner());
    let e = all.get_or_insert_with(Default::default).entry(key).or_default();
    *e = (e.0 + 1, e.1 + us, at);
}

/// For the frame-rate line: the five that waited longest.
#[cfg(feature = "ab")]
pub(super) fn log_blame(frames: f64) {
    let all = BLAME.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    #[cfg(feature = "diagnostics")]
    let wide = WIDE_WRITES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    #[cfg(not(feature = "diagnostics"))]
    let wide: std::collections::HashMap<(usize, usize, usize), (u64, String)> = Default::default();
    let forwarded = place::FORWARDED.swap(0, Ordering::Relaxed);
    if forwarded > 0 {
        tracing::info!(target: "victory_gpu::frames", "fills that read a copy at its place from its source (VICTORY_PLACED_FORWARD): {:.1} a frame", forwarded as f64 / frames);
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_unstable_by_key(|(_, (_, us, _))| std::cmp::Reverse(*us));
    for ((kind, why, len, from, size), (n, us, at)) in all.into_iter().take(if cfg!(feature = "diagnostics") { 5 } else { 12 }) {
        // The passes that declare it written, the ones that do so most.
        let mut passes: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
        for ((a, b, _), (n, shaders)) in &wide {
            if *a < at + len && at < *b {
                *passes.entry(shaders).or_default() += n;
            }
        }
        let mut passes: Vec<(&str, u64)> = passes.into_iter().collect();
        passes.sort_unstable_by_key(|p| std::cmp::Reverse(p.1));
        let passes: Vec<String> =
            passes.into_iter().take(5).map(|(shaders, n)| format!("{shaders} {:.1}x", n as f64 / frames)).collect();
        tracing::info!(target: "victory_gpu::frames",
            "waited for flights, per frame: {:.1} ms in {:.2} waits for {kind} +{len:#x} (last at {at:#x}), in shader writes declared \
             over {from:#x}+{size:#x} (declared per frame over a megabyte or more there, by shader: {}){}{why}",
            us as f64 / 1e3 / frames,
            n as f64 / frames,
            passes.join(", "),
            match (why.is_empty(), kind) {
                (true, _) => "",
                (_, "title memory changed under shader writes") => "; not put in under them: ",
                _ => "; not done on the card: ",
            },
        );
    }
}

/// Whether flights that write `written` stop a read of `len` bytes at `src`.
pub(super) fn read_blocked(written: &[(usize, usize)], src: usize, len: usize) -> bool {
    touches(written, src, src + len) && !fill_is_titles(src, len)
}

/// Whether they stop a title buffer copy, and if so whether by its source.
pub(super) fn copy_blocked(written: &[(usize, usize)], dst: usize, src: usize, len: usize) -> Option<bool> {
    let read = read_blocked(written, src, len);
    (read || touches(written, dst, dst + len)).then_some(read)
}

/// [`late_blocked`] against `written`, the title memory flights' shaders
/// may write (in order, joined); `count` whether the kind of read is
/// counted for the frame line.
pub(super) fn blocked_by(written: &[(usize, usize)], runs: &[&HostList], count: bool) -> Option<usize> {
    blocked_by_in(written, runs, count, false)
}

/// [`blocked_by`], with `fills_ok` leaving the fills out: what is left stops
/// the lists as it does there, so `None` says that nothing but fills (which
/// the card can do, [`card_steps`]) reads `written`.
pub(super) fn blocked_by_in(written: &[(usize, usize)], runs: &[&HostList], count: bool, fills_ok: bool) -> Option<usize> {
    let _walk = lean::walking(lean::Walk::BlockedBy);
    if written.is_empty() {
        return None;
    }
    // Destinations of copies at their place, if a step reads them.
    let mut placed: Vec<(usize, usize)> = Vec::new();
    for list in runs {
        // With `VICTORY_LIST_SUMMARY`, the reads the list made when it closed
        // (not for a list with steps at their place or a view's fill, whose
        // answers change with `written` or the submission).
        if let Some(sum) = list.summary()
            && sum.reads_exact
        {
            // `VICTORY_PLAN_ONCE`: a list whose reads all lie clear of what
            // flights write is told with one compare, not a search per read.
            if plan_once::on() && plan_once::apart(written, sum.bounds) {
                if plan_once::check() && reads_stop_in(written, &sum.reads, false, fills_ok).is_some() {
                    plan_once::differs("a list's reads against what flights write");
                }
                continue;
            }
            if let Some(why) = reads_stop_in(written, &sum.reads, count, fills_ok) {
                return Some(why);
            }
            continue;
        }
        if let Some(why) = steps_stop_in(written, &list.deferred().copies, count, &mut placed, fills_ok) {
            return Some(why);
        }
    }
    (!placed.is_empty() && place::read_by(runs, placed)).then_some(WHY_READ)
}

/// [`blocked_by`] for the reads a list's summary holds.
#[cfg(test)]
pub(super) fn reads_stop(written: &[(usize, usize)], reads: &[summary::Read], count: bool) -> Option<usize> {
    reads_stop_in(written, reads, count, false)
}

pub(super) fn reads_stop_in(written: &[(usize, usize)], reads: &[summary::Read], count: bool, fills_ok: bool) -> Option<usize> {
    for read in reads {
        let read = match read {
            summary::Read::Copy(dst, src, len) => ReadOf::Copy(*dst, *src, *len),
            summary::Read::Fill(..) if fills_ok => continue,
            summary::Read::Fill(src, len) => ReadOf::Fill(*src, *len),
            summary::Read::Texture(at, len) => ReadOf::Texture(*at, *len),
            summary::Read::Plane(at, len) => ReadOf::Plane(*at, *len),
            summary::Read::Run => ReadOf::Run,
            summary::Read::Host(from, to) => {
                // (recorded in every summary, so the switch is looked at here
                // and the summary is right whichever way it is flipped.)
                if !host_read_wait() {
                    continue;
                }
                ReadOf::Host(*from, *to)
            }
        };
        if let Some(why) = read_stops(written, read, count) {
            return Some(why);
        }
    }
    None
}

/// [`blocked_by`] for one list's steps; `placed` gets the destinations of
/// copies at their place that a step reads.
#[cfg(test)]
pub(super) fn steps_stop(written: &[(usize, usize)], steps: &[Step], count: bool, placed: &mut Vec<(usize, usize)>) -> Option<usize> {
    steps_stop_in(written, steps, count, placed, false)
}

pub(super) fn steps_stop_in(written: &[(usize, usize)], steps: &[Step], count: bool, placed: &mut Vec<(usize, usize)>, fills_ok: bool) -> Option<usize> {
    {
        for step in steps {
            let read = match step {
                &Step::Copy(dst, src, len) => ReadOf::Copy(dst, src, len),
                &Step::Fill(_, src, len, ref to) => {
                    if fills_ok || card_steps::viewed(to.as_ref()) {
                        continue;
                    }
                    ReadOf::Fill(src, len)
                }
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    ReadOf::Texture(at, len)
                }
                &Step::Plane((at, len), _) => ReadOf::Plane(at, len),
                Step::Run(_) => ReadOf::Run,
                &Step::Host(_, (from, to)) if from < to && host_read_wait() => ReadOf::Host(from, to),
                Step::Placed(p) => {
                    match p.waits(written) {
                        place::Waits::No => {}
                        place::Waits::ForReaders => placed.push((p.dst, p.dst + p.len)),
                        place::Waits::Yes => {
                            if count {
                                LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                                #[cfg(feature = "ab")]
                                blame("a buffer copy at its place", written, p.src, p.len);
                            }
                            return Some(WHY_READ);
                        }
                    }
                    continue;
                }
                Step::Refresh(..) | Step::RefreshSet(_) | Step::GpuWrite(..) | Step::Host(..) => continue,
            };
            if let Some(why) = read_stops(written, read, count) {
                return Some(why);
            }
        }
    }
    None
}

/// A step's read of title memory ([`blocked_by`]), as the step and its
/// summary (`summary::Read`) both give it.
pub(super) enum ReadOf {
    Copy(usize, usize, usize),
    Fill(usize, usize),
    /// A texture's staging memory: address, bytes.
    Texture(usize, usize),
    Plane(usize, usize),
    /// Title memory a step of ours reads on the CPU (`Step::Host`), with
    /// `VICTORY_HOST_READ_WAIT`.
    Host(usize, usize),
    Run,
}

/// Why flights that write `written` stop `read`, if they do.
pub(super) fn read_stops(written: &[(usize, usize)], read: ReadOf, count: bool) -> Option<usize> {
    match read {
        ReadOf::Copy(dst, src, len) => {
            let _read = copy_blocked(written, dst, src, len)?;
            if count {
                LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                if _read {
                    blame("a buffer copy's source", written, src, len);
                } else {
                    blame("a buffer copy's destination", written, dst, len);
                }
            }
            Some(WHY_READ)
        }
        ReadOf::Fill(src, len) => {
            if !read_blocked(written, src, len) {
                return None;
            }
            if count {
                LATE_STATS[16].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                blame("a fill of upload memory", written, src, len);
            }
            Some(WHY_READ)
        }
        ReadOf::Texture(at, len) => {
            if !touches(written, at, at + len) {
                return None;
            }
            if count {
                LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                blame("a texture", written, at, len);
            }
            Some(WHY_READ)
        }
        ReadOf::Plane(at, len) => {
            if !touches(written, at, at.saturating_add(len)) {
                return None;
            }
            if count {
                LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "ab")]
                blame("a movie plane", written, at, len);
            }
            Some(WHY_READ)
        }
        ReadOf::Host(from, to) => {
            if !touches(written, from, to) {
                return None;
            }
            if count {
                HOST_READ[0].fetch_add(1, Ordering::Relaxed);
                HOST_READ_HIT.with(|h| h.set(true));
                #[cfg(feature = "ab")]
                blame("a host read of title memory", written, from, to - from);
            }
            Some(WHY_READ)
        }
        ReadOf::Run => Some(WHY_RUN),
    }
}

/// Whether a step that reads title memory on the CPU (`Step::Host`, today
/// the rect list expansion of `draw.rs`) waits for the flights whose shaders
/// may write the bytes it reads (`VICTORY_HOST_READ_WAIT=1`; off: such a step
/// is not waited for, as before; live-flippable with `VICTORY_AB` in
/// diagnostics builds; not yet measured in game). Without the wait the step
/// reads what the title or an earlier landing left, and a flight's newer
/// bytes arrive a submission late or never. With it, the submission waits
/// for the flights' copy-back like for a buffer copy's source (`WHY_READ`).
/// Note the sense: on only with exactly `1`, unlike other trees where a
/// switch of this name may default on. With it on, one touched host read also
/// drops the card-step plan of that submission and can refuse joining.
pub(super) fn host_read_wait() -> bool {
    crate::asked_for!("VICTORY_HOST_READ_WAIT")
}

/// Per frame-rate line: host reads that had to wait for flights, and the
/// microseconds the submitting thread then waited (the whole wait, which may
/// have other reasons beside the host read).
pub(super) static HOST_READ: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

thread_local! {
    /// Set by [`read_stops`] on the submitting thread when a host read is
    /// what stopped a submission; taken where it then waits.
    pub(super) static HOST_READ_HIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Since the last frame-rate line, ns of [`stale_under_flights`] looking
/// through the lists' refreshes for copies shaders may be writing.
pub(super) static UNDER_SCAN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the title's bytes go in under flights' writes on several threads,
/// a copy to a thread (`VICTORY_UNDER_SPREAD=1`; off: one copy after another
/// on the submitting thread, each spreading only its own pages; not yet
/// measured in game, so off unless set, and in-run A/B as
/// `VICTORY_UNDER_SPREAD=1 VICTORY_AB=2,VICTORY_UNDER_SPREAD`). Of some 200
/// calls a frame almost every one had a page or two, too few to spread: the
/// asking, the finding and the compare (3.5 ms a frame) were all on one
/// thread. The copies are others, each with its own locks, and share the
/// budget of changed runs; which of them run out of it first differs, and
/// those are settled for as before.
pub(super) fn under_spread() -> bool {
    crate::toggled_off!("VICTORY_UNDER_SPREAD")
}

/// With flights in the air, after the submission's write-watch asking:
/// whether `runs` refresh a range of a host copy that a flight's shaders
/// may write and that the title wrote since it was last copied. The
/// refresh leaves ranges shaders are writing alone (`Shadow::update`), so
/// the title's bytes there would reach the card a submission late.
pub(super) fn stale_under_flights(runs: &[&HostList]) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    use std::sync::Arc;
    let _walk = lean::walking(lean::Walk::StaleUnderFlights);
    // A set that comes again adds nothing to the spans.
    let mut once = sets::Once::default();
    // Per copy, the span of what is refreshed (a flush brings that much
    // up to date at most).
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    // Where each copy is in it, if shaders may be writing it (none begins to
    // while this runs): a frame has 20,000 refreshes of some 4,500 copies.
    let mut places: ByCopy<Option<usize>> = ByCopy::default();
    let scanning = std::time::Instant::now();
    // The copies that may have such a range, if the list of them is used: a
    // refresh of any other is passed by without asking it.
    let listed = crate::shadow::pending_copies();
    let mut take = |shadow: &Arc<crate::shadow::Shadow>, from: usize, to: usize| {
        if let Some(listed) = &listed
            && listed.binary_search(&(Arc::as_ptr(shadow) as usize)).is_err()
        {
            return;
        }
        let place = places.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| {
            shadow.writes_pending().then(|| {
                spans.push((shadow.clone(), from, to));
                spans.len() - 1
            })
        });
        if let Some(i) = *place {
            let s = &mut spans[i];
            (s.1, s.2) = (s.1.min(from), s.2.max(to));
        }
    };
    for list in runs {
        // With `VICTORY_LIST_SUMMARY`: the spans per copy the list made when
        // it closed, which the walk below would make again (the same spans
        // of the same copies in the same order: a span is the union of the
        // refreshes of a copy).
        if let Some(sum) = list.summary() {
            sum.spans.visit(&sum.front, &mut once, &mut take);
            continue;
        }
        for step in &list.deferred().copies {
            for (shadow, address, len) in sets::refreshes(step, &mut once) {
                take(shadow, address, address + len);
            }
        }
    }
    stale_of(spans, scanning)
}

/// Of `spans` (a copy shaders may be writing, and the span of what a
/// submission refreshes of it), those [`stale_under_flights`] answers.
pub(crate) fn stale_of(
    spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    scanning: std::time::Instant,
) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    // A pass that takes long says what it was made of in the flight record.
    let began = crate::flight::span_begin();
    let before = crate::shadow::under_now();
    let (copies, started) = (spans.len(), std::time::Instant::now());
    let stale = stale_spans(spans, scanning);
    if began.tsc != 0 && started.elapsed() >= LONG_PASS {
        stale_parts(copies, before, crate::shadow::under_now());
    }
    stale
}

/// A stale pass this long is told apart in the flight record (median 0.8 ms,
/// one in a hundred over 9; records of 20/12).
const LONG_PASS: std::time::Duration = std::time::Duration::from_millis(2);

/// What [`crate::shadow::UNDER_NS`] grew by in a pass of `copies` copies, as
/// numbers in this thread's flight ring, behind the pass. Times are in us;
/// those of the pool's threads are summed, so they may be more than the pass.
fn stale_parts(copies: usize, before: [u64; 10], after: [u64; 10]) {
    let grew = |i: usize| after[i].saturating_sub(before[i]);
    crate::flight::value("stale pass: copies", copies as u64);
    for (i, name) in [
        (9, "stale pass: calls with a range under writes"),
        (7, "stale pass: pieces left on the card, not read"),
        (8, "stale pass: stale pages"),
    ] {
        crate::flight::value(name, grew(i));
    }
    for (i, name) in [
        (0, "stale pass: us asking what was written"),
        (1, "stale pass: us finding the pages"),
        (2, "stale pass: us waiting for the locks"),
        (3, "stale pass: us in the page loops"),
        (5, "stale pass: us reading title memory"),
        (6, "stale pass: us comparing and putting in"),
        (4, "stale pass: us noting the runs"),
    ] {
        crate::flight::value(name, grew(i) / 1000);
    }
}

/// [`stale_of`], untimed.
fn stale_spans(
    mut spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    scanning: std::time::Instant,
) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    if late_exact() {
        // The title's bytes are put in beside the flights' writes; a
        // settle is still due where that could not be done. At most this
        // many changed runs go up to copies in the card's memory, each a
        // copy of its own there. With [`card_steps`] the pages of the
        // title's ring of constants come here too, which were waited for
        // before: hundreds of short runs each, at about 1.5 us a run.
        let runs_left = if card_steps::stage() > 0 { 4096 } else { 512 };
        UNDER_SCAN.fetch_add(scanning.elapsed().as_nanos() as u64, Ordering::Relaxed);
        let left = std::sync::atomic::AtomicI64::new(runs_left);
        if spans.len() > 1 && under_spread() {
            let stale: Vec<std::sync::atomic::AtomicBool> = spans.iter().map(|_| Default::default()).collect();
            group_pass::each_borrowed(group_pass::Site::Stale, spans.len(), &|i| {
                let (shadow, from, to) = &spans[i];
                stale[i].store(shadow.merge_under_writes_with(*from, *to - *from, &left, false), Ordering::Relaxed);
            });
            let mut stale = stale.into_iter();
            spans.retain(|_| stale.next().is_some_and(std::sync::atomic::AtomicBool::into_inner));
            return spans;
        }
        spans.retain(|(shadow, from, to)| shadow.merge_under_writes_with(*from, *to - *from, &left, true));
        return spans;
    }
    spans.retain(|(shadow, from, to)| shadow.stale_under_writes(*from, *to - *from));
    spans
}
