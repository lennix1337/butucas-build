//! The store marks' share of the compare's plan (`crate::marks`), kept out of `host.rs`: what the
//! marks do not vouch for, how the compare is split by them, and how their counts are read.

use super::*;
use std::sync::Arc;

impl CardPlan {
    /// The store marks' counts (`crate::marks`): the pieces compared by their marks that were
    /// found changed, and with the check those no program had marked.
    pub(super) fn marks_found(&self, differs: &[u32]) {
        use std::sync::atomic::Ordering::Relaxed;
        if !crate::marks::loaded() {
            return;
        }
        for r in self.ranges.iter().filter(|r| r.compared && r.span.mark != crate::marks::NONE && r.span.mark & crate::marks::WHOLE == 0) {
            for p in 0..r.span.pieces {
                let Some(&d) = differs.get((r.at + p) as usize) else { continue };
                if !torn::flagged(d) {
                    continue;
                }
                crate::marks::STATS[1].fetch_add(1, Relaxed);
                if crate::marks::check() && crate::marks::missed(d) {
                    if crate::marks::is_ours(&r.shadow, r.span.first + p) {
                        crate::marks::STATS[5].fetch_add(1, Relaxed);
                        continue;
                    }
                    crate::marks::STATS[3].fetch_add(1, Relaxed);
                    crate::tally!("store_marks.check_misses");
                    if crate::marks::STATS[3].load(Relaxed) <= 64 {
                        let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                        let programs: Vec<&str> = self.programs.iter().filter(|b| b.0 == copy).map(|b| b.1.as_str()).collect();
                        // Whether a marked program of the flight could have stored there (the piece
                        // lies in a view it stores through): if not, someone else wrote it.
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        let start = r.shadow.span().0;
                        let (lo, hi) = (start + lo as u64, start + hi as u64);
                        let in_view = self.views.iter().any(|v| v.0 == copy && v.1 < hi && lo < v.1 + v.2);
                        tracing::warn!(
                            copy = r.shadow.id(),
                            piece = r.span.first + p,
                            in_view,
                            ?programs,
                            id = "E-GPU-STORE-MARKS-MISS",
                            "a piece a shader changed was not marked by the marked programs of the flight"
                        );
                    }
                }
            }
        }
    }
}

const MAX_BLOCKERS: usize = 8;
const UNKNOWN: &str = "blocker attribution incomplete";

#[derive(Default)]
pub(super) struct Blockers {
    entries: Vec<(&'static str, String)>,
    overflow: bool,
}

impl Blockers {
    fn note(&mut self, why: &'static str, program: String) {
        if self.overflow || self.entries.iter().any(|(w, p)| *w == why && *p == program) {
            return;
        }
        if self.entries.len() == MAX_BLOCKERS {
            self.overflow = true;
        } else {
            self.entries.push((why, program));
        }
    }
}

/// What the store marks do not vouch for in `runs` (`crate::marks`): the ranges a draw that is
/// not a marked one declared, per copy, and with the check the marked programs by copy.
#[derive(Clone, Default)]
pub(super) struct Unmarked {
    pub(super) full: Vec<Declared>,
    pub(super) by: Vec<(usize, String)>,
    pub(super) views: Vec<(usize, u64, u64)>,
    /// With the census (`crate::marks::census`): per range of `full`, who declared it and why it
    /// is read whole (copy by address, first byte, end, why, hash of the declaring program).
    pub(super) why: Vec<(usize, usize, usize, &'static str, String)>,
}

pub(super) fn unmarked_writes(runs: &[&HostList]) -> Unmarked {
    let mut out = Unmarked::default();
    if !crate::marks::loaded() {
        return out;
    }
    let mut places: ByCopy<usize> = ByCopy::default();
    for list in runs {
        let deferred = list.deferred();
        for ((_, address, len), shadow) in &deferred.unmarked {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            let i = *places.entry(key).or_insert_with(|| {
                out.full.push((shadow.clone(), Vec::new()));
                out.full.len() - 1
            });
            out.full[i].1.push((*address, *address + *len));
            if crate::marks::blocker_audit() && !deferred.unmarked_why.contains_key(&(key, *address, *len)) {
                out.why.push((key, *address, *address + *len, UNKNOWN, String::new()));
            }
        }
        for (key, blockers) in &deferred.unmarked_why {
            for (why, program) in &blockers.entries {
                out.why.push((key.0, key.1, key.1 + key.2, *why, program.clone()));
            }
            if blockers.overflow {
                out.why.push((key.0, key.1, key.1 + key.2, UNKNOWN, String::new()));
            }
        }
        for by in &deferred.marked_by {
            if !out.by.contains(by) {
                out.by.push(by.clone());
            }
        }
        for view in &deferred.marked_views {
            if !out.views.contains(view) {
                out.views.push(*view);
            }
        }
    }
    out
}

/// The ranges the compare reads whole whatever the marks say, per copy, sorted and joined: what
/// draws that are not marked ones declared, and what `crate::picked` wrote.
pub(super) fn merged(unmarked: &Unmarked, picked: &crate::picked::Ranges) -> ByCopy<Vec<(usize, usize)>> {
    let mut all: ByCopy<Vec<(usize, usize)>> = ByCopy::default();
    for (shadow, ranges) in &unmarked.full {
        all.entry(std::sync::Arc::as_ptr(shadow) as usize).or_default().extend_from_slice(ranges);
    }
    for (shadow, at, len) in &picked.written {
        all.entry(std::sync::Arc::as_ptr(shadow) as usize).or_default().push((*at, at + len));
    }
    for ranges in all.values_mut() {
        ranges.sort_unstable();
        let mut joined: Vec<(usize, usize)> = Vec::new();
        for &(from, to) in ranges.iter() {
            match joined.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => joined.push((from, to)),
            }
        }
        *ranges = joined;
    }
    all
}

/// Pieces more than one of the sorted, apart `spans` of `shadow` lies in (see
/// `crate::marks::split`).
pub(super) fn shared(shadow: &Arc<crate::shadow::Shadow>, spans: &[(usize, usize)]) -> Vec<u32> {
    // (The ranges are sorted and apart, so a piece is shared with the ranges before.)
    let mut shared: Vec<u32> = Vec::new();
    let mut reached: Option<u32> = None;
    for &(from, to) in spans {
        let Some(span) = shadow.card_span(from, to) else { continue };
        let last = span.first + span.pieces - 1;
        if let Some(before) = reached.filter(|&before| before >= span.first) {
            shared.extend(span.first..=before.min(last));
        }
        reached = Some(reached.map_or(last, |before| before.max(last)));
    }
    shared
}

/// A UAV barrier over every resource: the marks the passes cleared are done with before a later
/// list's programs mark again.
pub(super) fn barrier(list: &ID3D12GraphicsCommandList) {
    // SAFETY: an open list; a barrier of no resource.
    unsafe {
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        }]);
    }
}

/// A draw declares `key` (copy, address, bytes) as written. The store marks: a range only a
/// marked draw declared is one whose compare may leave out the pieces nothing marked; any other
/// declaration of it says the compare is whole.
pub(super) fn declared(deferred: &mut Deferred, shadow: &Arc<crate::shadow::Shadow>, key: (usize, usize, usize)) {
    if !crate::marks::loaded() {
        return;
    }
    if !(crate::marks::covered() && (crate::marks::narrow() || crate::marks::covers(shadow)) && crate::marks::base_of(shadow).is_some()) {
        deferred.unmarked.entry(key).or_insert_with(|| shadow.clone());
        if crate::marks::census() {
            let why = if !crate::marks::covered() {
                crate::marks::why()
            } else if !crate::marks::covers(shadow) {
                "a view a marked draw declares and does not store through"
            } else {
                "the copy has no place in the marks' space"
            };
            let blockers = deferred.unmarked_why.entry(key).or_default();
            if blockers.entries.is_empty() || (crate::marks::blocker_audit() && !blockers.overflow) {
                blockers.note(why, crate::marks::program());
            }
        }
        return;
    }
    if crate::marks::check() {
        let (address, len) = (key.1, key.2);
        if crate::marks::trace_once(&crate::marks::program(), 255, address as u32, shadow.id() << 8 | (len as u64 & 0xff)) {
            tracing::info!(
                program = crate::marks::program(),
                copy = shadow.id(),
                address = format_args!("{address:#x}"),
                len,
                id = "E-GPU-STORE-MARKS-DECLARED",
                "a marked program declares a range"
            );
        }
        let by = (key.0, crate::marks::program());
        if !deferred.marked_by.contains(&by) {
            deferred.marked_by.push(by);
        }
    }
}

/// With the census: the ranges read whole of one copy, by first byte, with the largest end up to
/// each (to find those that touch a piece quickly).
pub(super) struct Whys {
    ranges: Vec<(usize, usize, &'static str, String)>,
    reach: Vec<usize>,
}

impl Whys {
    /// `unmarked.why` and `picked.written` of one copy.
    pub(super) fn new(shadow: &Arc<crate::shadow::Shadow>, unmarked: &Unmarked, picked: &crate::picked::Ranges) -> Self {
        let copy = Arc::as_ptr(shadow) as usize;
        let mut ranges: Vec<(usize, usize, &'static str, String)> =
            unmarked.why.iter().filter(|w| w.0 == copy).map(|w| (w.1, w.2, w.3, w.4.clone())).collect();
        for (s, at, len) in &picked.written {
            if Arc::as_ptr(s) as usize == copy {
                ranges.push((*at, at + len, "written by a pass of ours (crate::picked)", String::new()));
            }
        }
        ranges.sort_unstable();
        ranges.dedup();
        let mut top = 0;
        let reach = ranges.iter().map(|r| { top = top.max(r.1); top }).collect();
        Self { ranges, reach }
    }
}

const MAX_PIECES: u64 = 8192;
const MAX_HITS: usize = 64;
const MAX_PROGRAMS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Blocker<'a> {
    Single(&'static str, &'a str),
    Multiple,
    Shared,
    NonProgram,
    Unknown,
}

impl Whys {
    fn blocker(&self, lo: usize, hi: usize, shared: bool) -> Blocker<'_> {
        if shared {
            return Blocker::Shared;
        }
        let from = self.reach.partition_point(|&r| r <= lo);
        let mut found = None;
        let mut multiple = false;
        let mut nonprogram = false;
        for (n, r) in self.ranges[from..].iter().take_while(|r| r.0 < hi).enumerate() {
            if n >= MAX_HITS || r.2 == UNKNOWN && r.1 > lo {
                return Blocker::Unknown;
            }
            if r.1 <= lo {
                continue;
            }
            if r.3.is_empty() {
                nonprogram = true;
                continue;
            }
            let item = (r.2, r.3.as_str());
            if let Some(previous) = found {
                multiple |= previous != item;
            } else {
                found = Some(item);
            }
        }
        if nonprogram { Blocker::NonProgram }
        else if multiple { Blocker::Multiple }
        else if let Some((why, program)) = found { Blocker::Single(why, program) }
        else { Blocker::Unknown }
    }
}

#[derive(Clone, Copy, Default)]
struct Count {
    pieces: u64,
    bytes: u64,
}

impl Count {
    fn add(&mut self, other: Self) {
        self.pieces = self.pieces.saturating_add(other.pieces);
        self.bytes = self.bytes.saturating_add(other.bytes);
    }
}

/// Only planned whole groups from a successful split and results admission.
/// Counts hash-read bytes per group occurrence, not unique memory or bus bytes.
#[derive(Default)]
pub(super) struct BlockerAudit {
    counts: [Count; 5],
    by: std::collections::BTreeMap<(&'static str, String), Count>,
    unranked: Count,
    examined: u64,
    truncated: u64,
}

impl BlockerAudit {
    fn rank(&mut self, why: &'static str, program: &str, count: Count) {
        let key = (why, program.to_owned());
        if let Some(n) = self.by.get_mut(&key) {
            n.add(count);
        } else if self.by.len() < MAX_PROGRAMS {
            self.by.insert(key, count);
        } else {
            self.unranked.add(count);
        }
    }

    pub(super) fn observe(&mut self, shadow: &Arc<crate::shadow::Shadow>, span: &crate::shadow::CardSpan, whys: &Whys, shared: &[u32]) {
        let n = u64::from(span.pieces).min(MAX_PIECES.saturating_sub(self.examined));
        self.examined += n;
        self.truncated += u64::from(span.pieces) - n;
        let start = shadow.span().0 as usize;
        for i in 0..n as u32 {
            let piece = span.first + i;
            let (lo, hi) = shadow.card_piece(span, i);
            let (read_lo, read_hi) = shadow.card_hashed(piece);
            let count = Count { pieces: 1, bytes: read_hi.saturating_sub(read_lo) as u64 };
            let index = match whys.blocker(start + lo, start + hi, shared.binary_search(&piece).is_ok()) {
                Blocker::Single(why, program) => {
                    self.rank(why, program, count);
                    0
                }
                Blocker::Multiple => 1,
                Blocker::Shared => 2,
                Blocker::NonProgram => 3,
                Blocker::Unknown => 4,
            };
            self.counts[index].add(count);
        }
    }

    pub(super) fn publish(self) {
        if self.examined == 0 && self.truncated == 0 { return; }
        let Ok(mut totals) = BLOCKER_TOTALS.try_lock() else {
            BLOCKER_LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        };
        let totals = totals.get_or_insert_with(Self::default);
        for (total, part) in totals.counts.iter_mut().zip(self.counts) {
            total.add(part);
        }
        totals.truncated = totals.truncated.saturating_add(self.truncated);
        totals.unranked.add(self.unranked);
        for ((why, program), count) in self.by {
            totals.rank(why, &program, count);
        }
    }
}

static BLOCKER_TOTALS: std::sync::Mutex<Option<BlockerAudit>> = std::sync::Mutex::new(None);
static BLOCKER_LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn blocker_line(frames: f64) -> Option<String> {
    if !crate::marks::blocker_audit() { return None; }
    let total = BLOCKER_TOTALS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let lost = BLOCKER_LOST.swap(0, std::sync::atomic::Ordering::Relaxed);
    let mut by: Vec<_> = total.by.into_iter().collect();
    by.sort_unstable_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then_with(|| a.0.cmp(&b.0)));
    let fmt = |c: Count| format!("{:.1} groups/{:.2} MB", c.pieces as f64 / frames, c.bytes as f64 / frames / 1e6);
    let top = by.iter().take(8).map(|((why, program), c)| format!("{} [{}] {}", fmt(*c), why, program)).collect::<Vec<_>>();
    Some(format!("store marks blocker audit: planned whole groups/frame (potential read bound, not savings): sole={} multiple={} shared={} nonprogram={} unknown={} truncated={} lost_plans={} unranked={}; top retained: {}",
        fmt(total.counts[0]), fmt(total.counts[1]), fmt(total.counts[2]),
        fmt(total.counts[3]), fmt(total.counts[4]), total.truncated, lost,
        fmt(total.unranked), top.join("; ")))
}

/// Counts, for the census, the pieces of `span` of `shadow` that `crate::marks::split` reads whole,
/// by why: the range that touches the piece (of those, the first by why), else a piece more than
/// one declared range lies in (`shared`).
pub(super) fn census(shadow: &Arc<crate::shadow::Shadow>, span: &crate::shadow::CardSpan, whys: &Whys, shared: &[u32]) {
    let start = shadow.span().0 as usize;
    for i in 0..span.pieces {
        let (lo, hi) = shadow.card_piece(span, i);
        let (lo, hi) = (start + lo, start + hi);
        let from = whys.reach.partition_point(|&r| r <= lo);
        let hit = whys.ranges[from..]
            .iter()
            .take_while(|r| r.0 < hi)
            .filter(|r| r.1 > lo)
            .min_by_key(|r| (r.2, r.3.as_str()));
        match hit {
            Some(r) => crate::marks::count_whole(r.2, &r.3, shadow.id(), 1),
            None if shared.binary_search(&(span.first + i)).is_ok() => {
                crate::marks::count_whole("a piece more than one declared range of the copy lies in", "", shadow.id(), 1)
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod blocker_tests {
    use super::*;

    fn whys(mut ranges: Vec<(usize, usize, &'static str, String)>) -> Whys {
        ranges.sort_unstable();
        let mut end = 0;
        let reach = ranges.iter().map(|r| { end = end.max(r.1); end }).collect();
        Whys { ranges, reach }
    }

    #[test]
    fn sole_blocker_requires_every_overlapping_declaration() {
        let row = |a, b, why, program: &str| (a, b, why, program.to_owned());
        let one = whys(vec![row(0, 8, "typed", "a"), row(4, 16, "typed", "a"), row(16, 24, "typed", "b")]);
        assert_eq!(one.blocker(4, 16, false), Blocker::Single("typed", "a"));
        assert_eq!(one.blocker(4, 17, false), Blocker::Multiple);
        assert_eq!(one.blocker(4, 16, true), Blocker::Shared);
        assert_eq!(one.blocker(24, 32, false), Blocker::Unknown);
        let other = whys(vec![row(0, 8, "typed", "a"), row(0, 8, "copy", "")]);
        assert_eq!(other.blocker(0, 8, false), Blocker::NonProgram);
        let incomplete = whys(vec![row(0, 8, "typed", "a"), row(0, 8, UNKNOWN, "")]);
        assert_eq!(incomplete.blocker(0, 8, false), Blocker::Unknown);
    }

    #[test]
    fn bounded_range_overflow_is_not_a_sole_blocker() {
        let mut blockers = Blockers::default();
        blockers.note("typed", "a".into());
        blockers.note("typed", "a".into());
        assert_eq!(blockers.entries.len(), 1);
        for n in 0..MAX_BLOCKERS { blockers.note("typed", n.to_string()); }
        assert!(blockers.overflow);
        assert_eq!(blockers.entries.len(), MAX_BLOCKERS);
    }
}
