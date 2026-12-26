//! Joining submissions and copies: which lists may be prepared as one, the
//! cut points, the declared writes of a joined run and what is handed back.
//! Runs on the submit thread. Guards rules 1 and 3 (one preparation, one move
//! per byte). Neighbours: `blocked`, `batch`, `card_join`, `submit`.

use super::*;

/// How many parts of submissions, and lists, the line's thread gives to the
/// host as one (`VICTORY_JOIN_PARTS=<n>`; off by default, 1; `VICTORY_JOIN_LISTS`,
/// 48).
///
/// The idea is fxceless/victory-fork's, commit 39731795 (GPL-3.0-or-later, as
/// this): the title's lists wait for memory values, which cuts a frame into
/// some 29 parts, each prepared on its own: the write watch asked, the heaps'
/// records, the title's bytes under the flights' writes, a list that sends
/// what changed and one that compares. (Run submit-1, the dorm, 12 of 28 parts
/// joined, eight at most: the thread works 51.4 ms a frame instead of 54.8, the
/// frame is 0.6 to 3 ms shorter.) What differs here: the parts are taken
/// off one queue's entries of the line (`crate::queue`), still go to the queue
/// in calls of their own, and everything they refresh is brought up to date in
/// front of the first ([`refresh_front`], without which a later part's title
/// bytes under an earlier part's declared writes would go missing).
pub(crate) fn joins() -> (usize, usize) {
    if ahead_of_writes() { joins_asked() } else { (1, 1) }
}

pub(super) fn joins_asked() -> (usize, usize) {
    static MOST: OnceLock<(usize, usize)> = OnceLock::new();
    let of = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<usize>().ok());
    let (parts, lists) = *MOST.get_or_init(|| (of("VICTORY_JOIN_PARTS").unwrap_or(1).max(1), of("VICTORY_JOIN_LISTS").unwrap_or(48).max(1)));
    #[cfg(feature = "ab")]
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_PARTS") {
        return (if on { 8 } else { 1 }, lists);
    }
    // A/B runs only: `VICTORY_AB` naming `VICTORY_JOIN_MORE` joins up to 32
    // parts and 256 lists while it is on, the variables' counts while off
    // (the line held some 12 submissions when one came, 13 of 28 a frame
    // were joined at 8).
    #[cfg(feature = "ab")]
    if crate::ab::pick("VICTORY_JOIN_MORE") == Some(true) {
        return (parts.max(32), lists.max(256));
    }
    (parts, lists)
}

/// Whether the part `next` can be prepared together with `ahead`, which goes
/// before it and has not been sent: nothing done on the CPU for it reads what
/// those give their shaders, write back or write when they are done, and it
/// changes no title memory that they read ([`Step::Copy`], [`Step::Run`]).
/// If not, why: [`NOT_JOINED_STEPS`] (a step of `next` writes title memory)
/// or [`NOT_JOINED_READS`] (it reads what those before write).
///
/// With `VICTORY_JOIN_READS` ([`card_steps::in_group`]) a part whose only reads
/// of what those before write are fills, and none of those runs a step of
/// ours, is joinable too: [`Host::group_reads`] makes the final decision when
/// the group is prepared, and cuts the group where the card cannot do them.
///
/// Runs on the line's thread (`queue/behind.rs`), not on those that close the
/// lists. With `VICTORY_LIST_SUMMARY=1` it reads what each list's close made
/// ([`summary::Summary`]) and walks no steps, except for lists that have none.
pub(crate) fn joinable<'a>(ahead: impl Iterator<Item = &'a HostList>, next: &[&HostList]) -> Result<(), usize> {
    let _walk = lean::walking(lean::Walk::Joinable);
    if next.iter().any(|l| l.has_coming() || l.copy_or_run()) {
        return Err(NOT_JOINED_STEPS);
    }
    let mut joined = Vec::new();
    // With `VICTORY_JOIN_READS` the lists are kept for a second look below.
    let kept: Vec<&HostList>;
    if card_steps::in_group() {
        kept = ahead.collect();
        match plan_once::on().then(|| plan_once::written_by(&kept)).flatten() {
            Some(done) => joined = done,
            None => join_ranges(&mut joined, kept.iter().copied().flat_map(HostList::written_ranges)),
        }
    } else if summary::list_summary() {
        kept = Vec::new();
        // What each list before writes, from its summary when it has one
        // (`VICTORY_PLAN_ONCE`: the lists joined for the candidate before are
        // kept, as a group only grows).
        let ahead: Vec<&HostList> = ahead.collect();
        match plan_once::on().then(|| plan_once::written_by(&ahead)).flatten() {
            Some(done) => joined = done,
            None => join_ranges(&mut joined, ahead.iter().copied().flat_map(HostList::written_ranges)),
        }
    } else {
        kept = Vec::new();
        // As before the summaries: one walk and one union.
        let ahead: Vec<&HostList> = ahead.collect();
        let mut written: Vec<(usize, usize)> = hot::hazards(&declared_writes(&ahead));
        for list in &ahead {
            let deferred = list.deferred();
            written.extend(deferred.writes.iter().map(|&(at, _, bytes)| (at, at + bytes)));
            written.extend(deferred.backs.iter().map(|&(_, at, rows)| rows.range(at)));
        }
        join_ranges(&mut joined, written);
    }
    if blocked_by(&joined, next, false).is_some() {
        // `VICTORY_JOIN_READS`: a part that only fills read what the parts
        // before it write joins them, if none of those runs a step of ours;
        // the card does its fills in a list of ours in front of it, behind
        // the lists that write the bytes ([`Host::group_reads`], which makes
        // the final decision and cuts the group where it cannot).
        let fills = card_steps::in_group() && blocked_by_in(&joined, next, false, true).is_none() && !kept.iter().any(|l| runs_a_step(l));
        if !fills {
            return Err(NOT_JOINED_READS);
        }
    }
    Ok(())
}

/// `VICTORY_SEND_FIRST_PART` (on; `0`: a job of the line is prepared whole and sent once, as before): with the card about to
/// run dry, the first submissions of a joined job are prepared and sent before the rest is prepared
/// ([`Host::admit_submission`]).
pub(super) fn send_first_part() -> bool {
    crate::toggled!("VICTORY_SEND_FIRST_PART")
}

/// Where a job is cut so that its front goes to the card first: in front of the part that begins nearest the middle of its
/// lists (the front has to hold the card while the rest is prepared). `lists` are the identities of its host lists in the
/// order they run, `parts` the places where another part begins ([`joins`]). `None`: no part begins inside it (one
/// submission is not cut: such jobs hold next to none of the card's wait), or a list stands on both sides of the place,
/// which [`split`] refuses. `Some(Err(why))`: the rest may not be prepared behind the front (`apart`, which is asked about
/// the place: [`joinable`]).
pub(super) fn first_part_cut<T: PartialEq>(
    lists: &[T],
    parts: &[usize],
    apart: impl FnOnce(usize) -> Result<(), usize>,
) -> Option<Result<usize, usize>> {
    let inside = parts.iter().copied().filter(|&p| p > 0 && p < lists.len());
    let at = inside.min_by_key(|&p| (2 * p).abs_diff(lists.len()))?;
    let (front, rest) = lists.split_at(at);
    if rest.iter().any(|l| front.contains(l)) {
        return None;
    }
    Some(apart(at).map(|()| at))
}

/// The `parts` of a job cut at `cut`, of what is in front and of what is behind (counted from the cut).
pub(super) fn split_parts(parts: &[usize], cut: usize) -> [Vec<usize>; 2] {
    let front = parts.iter().copied().filter(|&p| p < cut).collect();
    let rest = parts.iter().filter(|&&p| p > cut).map(|p| p - cut).collect();
    [front, rest]
}

/// Since the last frame-rate line: jobs cut so that their front goes first, and jobs left whole because [`joinable`]
/// refused the rest, by why ([`NOT_JOINED_STEPS`], [`NOT_JOINED_READS`]).
static FIRST_PARTS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Counts what [`first_part_cut`] answered.
pub(super) fn first_part_counted(found: Result<usize, usize>) {
    let at = match found {
        Ok(_) => 0,
        Err(why) => 1 + usize::from(why == NOT_JOINED_READS),
    };
    FIRST_PARTS[at].fetch_add(1, Ordering::Relaxed);
}

/// For the frame-rate line.
pub(super) fn first_part_log(frames: f64) {
    if !send_first_part() {
        return;
    }
    let n = FIRST_PARTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::info!(
        "jobs cut so that their front goes to a card about to run dry, per frame (VICTORY_SEND_FIRST_PART): {:.2} cuts, {:.2} \
         refused by joinable ({:.2} a step that writes title memory, {:.2} a read of what the front writes)",
        n[0],
        n[1] + n[2],
        n[1],
        n[2],
    );
}

/// Whether `list` has a step of ours that runs (`Step::Run`).
pub(super) fn runs_a_step(list: &HostList) -> bool {
    match list.summary() {
        Some(s) => s.reads.iter().any(|r| matches!(r, summary::Read::Run)),
        None => list.deferred().copies.iter().any(|s| matches!(s, Step::Run(_))),
    }
}

/// Why [`joinable`] said no.
pub(crate) const NOT_JOINED_STEPS: usize = 0;

/// Whether the wait for the heap pass's refreshes is at the submission and
/// not at the title's close of its list (`VICTORY_COMING_LATE`, off; ported
/// from maren-halv/VIctory-Fast 7da8eb5).
pub(super) fn coming_late() -> bool {
    crate::toggled_off!("VICTORY_COMING_LATE")
}
pub(crate) const NOT_JOINED_READS: usize = 1;

/// Whether a bottom-of-pipe write of `list` meets `wait`.
pub(crate) fn will_meet(list: &HostList, wait: &crate::list::ValueWait) -> bool {
    let (address, bytes) = wait.place();
    // The last write there says.
    let deferred = list.deferred();
    let last = deferred.writes.iter().rev().find(|(at, _, n)| *at < address + bytes && address < *at + *n);
    matches!(last, Some((at, crate::queue::Written::Value(v), n)) if *at == address && *n >= bytes && wait.holds_for(*v))
}

/// Lists and the order they run in.
pub(super) type Run<T> = (Vec<T>, Vec<usize>);

/// `order`'s first `cut` places and the rest, each with the lists they name;
/// as it was if a list is named on both sides.
pub(super) fn split<T>(lists: Vec<T>, order: Vec<usize>, cut: usize) -> Result<[Run<T>; 2], Run<T>> {
    let (first, second) = order.split_at(cut);
    if first.is_empty() || second.is_empty() || first.iter().any(|i| second.contains(i)) {
        return Err((lists, order));
    }
    let behind: Vec<bool> = (0..lists.len()).map(|i| second.contains(&i)).collect();
    let place = |i: usize| behind[..i].iter().filter(|&&b| b == behind[i]).count();
    let orders = [first, second].map(|half| half.iter().map(|&i| place(i)).collect::<Vec<_>>());
    let mut halves: [Vec<T>; 2] = [Vec::new(), Vec::new()];
    for (list, behind) in lists.into_iter().zip(&behind) {
        halves[usize::from(*behind)].push(list);
    }
    let [a, b] = halves;
    let [x, y] = orders;
    Ok([(a, x), (b, y)])
}

/// Whether a title buffer copy that continues the one recorded before it
/// in its list becomes one step with it (`VICTORY_JOIN_COPIES=1`; off by
/// default).
///
/// Each copy is done at submission through the kernel, which reports a
/// page that is not there instead of faulting (`copy_mapped`), tells the
/// write watch and the guards, and ends the refreshes gathered so far: a
/// call into the kernel for some 480 bytes, 14,042 times a frame in run 86
/// (6.8 MB; "moves 19 ms" with the refreshes' own reads). How many of them
/// continue the one before is counted either way and said on its own line
/// with the frame rate; the switch is worth that many kernel calls.
///
/// Joined, the same bytes move: [`continues`] joins only copies whose
/// ranges, taken together, do not overlap, and nothing is recorded between
/// two steps that follow each other. What differs: a page that is not
/// mapped now fails the joined copy as a whole (it then goes page by page,
/// zeros for what cannot be read, as a single copy does), where before
/// only the copy that held it did.
pub(super) fn join_copies() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_JOIN_COPIES").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line: title buffer copies recorded, and those
/// that continue the one before ([`join_copies`]).
pub(super) static COPIES_JOINED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether the copy `next` (destination, source, bytes) goes on exactly
/// where `last` ended, source and destination both, and the two as one do
/// not overlap (source over destination): then one copy of both moves the
/// bytes the two would move in turn.
pub(super) fn continues(last: (usize, usize, usize), next: (usize, usize, usize)) -> bool {
    let ((d, s, n), (dst, src, len)) = (last, next);
    let Some(all) = n.checked_add(len) else {
        return false;
    };
    d.checked_add(n) == Some(dst)
        && s.checked_add(n) == Some(src)
        && (d.checked_add(all).is_some_and(|end| end <= s) || s.checked_add(all).is_some_and(|end| end <= d))
}

/// See [`HostList::defer_gpu_write`].
pub(super) fn declare_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_DECLARE_ONCE").map_or(true, |v| v != "0"))
}

/// The ranges the shaders of `runs` may write, per host copy, as declared.
/// One list's lock at a time: a submission may name a list twice.
pub(super) fn declared_writes(runs: &[&HostList]) -> Vec<Declared> {
    let mut back: Vec<Declared> = Vec::new();
    // Where each copy is in it, and the ranges seen: dispatches declare the
    // same ranges thousands of times a frame.
    let mut places: ByCopy<usize> = ByCopy::default();
    let mut seen = std::collections::HashSet::<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>::default();
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                let key = std::sync::Arc::as_ptr(shadow) as usize;
                if !seen.insert((key, *address, *len)) {
                    continue;
                }
                let i = *places.entry(key).or_insert_with(|| {
                    back.push((shadow.clone(), Vec::new()));
                    back.len() - 1
                });
                back[i].1.push((*address, *address + *len));
            }
        }
    }
    back
}

/// The walls trace (`VICTORY_WALLS_TRACE=1` or `2`; off by default): log
/// lines that say what the title's CPU was given while it decided whether
/// the camera is in a room. The values of the small read-backs
/// ([`read_backs`]), the frame's main pass by scissor rectangle with its
/// culling dispatches (`draw.rs`, `walls_census`), the shader-written
/// buffers merged into title memory (`shadow.rs`, `walls_merged`), host
/// copies found stale after their refresh (`shadow.rs`; only with
/// `VICTORY_REFRESH_CHECK=1` as well: it costs about 100 ms a frame), and, in the
/// runtime, the read requests that fail (with 2: every request).
pub(crate) fn walls_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WALLS_TRACE").is_some_and(|v| v == "1" || v == "2"))
}

/// After the card ran what declared `back`: what shaders wrote there goes
/// into title memory, and the ranges are done with.
pub(super) fn hand_back(back: &[Declared]) {
    if crate::shadow::wide_back() {
        // Every range first (the pieces that differ, found on several
        // threads), then the merges, in order, as below.
        let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
        for (shadow, declared) in back {
            if shadow.carded() {
                continue;
            }
            let mut sorted = declared.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
        }
        #[cfg(feature = "diagnostics")]
        let scanning = std::time::Instant::now();
        let found = crate::shadow::find_all(&work);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
        for ((shadow, from, to), found) in work.iter().zip(found) {
            let written = shadow.copy_back_with(*from, to - from, Some(found));
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written);
        }
        for (shadow, declared) in back {
            shadow.copy_back_done(declared);
        }
        return;
    }
    for (shadow, declared) in back {
        if shadow.carded() {
            // Done before (`Host::card_back`).
            shadow.copy_back_done(declared);
            continue;
        }
        // Each byte compared once: the world declares dozens of views
        // of its 174 MB heap that overlap almost entirely, and comparing
        // every one whole was gigabytes a frame (0.3-0.5 s) for the few
        // MB shaders wrote. Only ranges that overlap or touch are
        // joined: what lies between two was not given to shaders (the
        // snapshot does not hold it).
        let mut sorted = declared.clone();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        for (from, to) in spans {
            let written = shadow.copy_back(from, to - from);
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
        }
        shadow.copy_back_done(declared);
    }
}
