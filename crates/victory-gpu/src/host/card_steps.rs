//! Steps of a submission that read title memory flights in the air may
//! still write, done on the card in the flights' order instead of on the
//! CPU after a wait for them (`VICTORY_CARD_STEPS`, see [`stage`]).

use std::sync::Arc;

use super::*;
use crate::shadow::Shadow;

/// The stage (`VICTORY_CARD_STEPS`; off by default): `1` constant buffers
/// of descriptor tables (`Step::Fill` with a slot of its own), `2` the
/// title's buffer copies (`Step::Copy`) too, with the steps of the same
/// submission that depend on them. Only with the relay's second stage
/// (`relay_exact`).
///
/// Why: eleven dispatches a frame (the skinning passes, in two early
/// submissions) write through a view of the title's whole 174 MB heap, at
/// places they read out of job records in buffers: no bound of what they
/// write is known before they ran (a frame capture: seven of the culling programs,
/// all through one view at offset 5920 of the title's bindless table). The
/// title's ring of constants lies in the same heap. One constant buffer of
/// 480 bytes and one copy of 20 KiB a frame, at a new place of the ring
/// each time, waited for these passes to land: 25-30 ms of a 105 ms frame,
/// the submitting thread standing (run record-1; with `VICTORY_FILL_TITLE=1`
/// in run relaycopy-1 the copy alone took over the wait).
///
/// What is done: a list of ours goes to the card in front of the
/// submission's lists, in the same call. It copies the bytes read from the
/// host copy that the flights write into a buffer of ours, and from there
/// to the destination's host copy (a copy), or the fill's descriptor slot
/// is pointed at that buffer (a fill; the slot is the fill's alone, the
/// root signatures say such descriptors are volatile, and the list that
/// names it has not gone to the card).
///
/// Why that is the value the CPU would have read after the wait. After the
/// wait title memory holds, for every byte read, what the title wrote, or
/// what the last of the flights that wrote it wrote (the landings put it
/// there, in order). The host copy on the card holds the same when our list
/// runs: every flight that may write one of these bytes writes this same
/// host copy ([`holder`]: a write through another host copy, a read-back
/// or a value written behind a flight there, and the old wait is taken),
/// they are all ahead of our list on the queue, and the title's own bytes
/// are brought up to date by a refresh step of our list, which is prepared
/// like any other list's (also under flights' declared writes:
/// `stale_under_flights`, which settles if it cannot). Nothing of this
/// submission writes these bytes earlier than our list: the steps are done
/// in front of all its lists in either case, and among themselves in the
/// order they stand in wherever one depends on another: [`plan`] takes
/// every copy and fill of the submission that writes what a taken one
/// reads or writes, or reads what a taken one writes. Every draw that
/// reads a buffer view of the heap relies on the same refresh and the same
/// order; what is new is only that a constant buffer and a copy do too.
/// Where a page is not mapped the host copy may hold other bytes than the
/// CPU's copy would have left: refused.
///
/// For a copy's destination our list declares a shader write, exactly the
/// bytes copied, after a refresh of them: from there on it is what any
/// shader's write is. The relay compares, and puts what changed into title
/// memory before the title is told anything of this flight (its
/// bottom-of-pipe writes and fences come after, in order); CPU steps of
/// later submissions that read it find it declared and wait, or are done
/// here. Refused: a step of the submission that cannot be taken (a texture,
/// vertices expanded, a fill of memory of another kind) reads the
/// destination behind the copy, or a refresh brings another host copy of it
/// up to date ([`plan`], [`elsewhere`]). While such a copy is in the air a
/// submission that refreshes another host copy of its destination, or
/// reads it in a step that is not checked otherwise, waits for it
/// ([`copied_read`]); with the copy done on the CPU it was there at once.
///
/// What stage 2 does not see: code of ours that reads title memory away
/// from a submission's steps (the pass over textures picked by index, while
/// a list is recorded). With the CPU's copy such a read of the destination
/// found the bytes at once; now it finds them when the flight has landed.
/// The landing tells the guards (`crate::watch::landing`), so a texture
/// made from older bytes is made again. This is why stage 2 is its own.
pub(super) fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("VICTORY_CARD_STEPS").ok().as_deref() {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    })
}

/// Whether a copy at its place in a list ([`place`]) is only in the way of
/// what is done on the card in front of the lists if that stands behind it in
/// them (on unless `VICTORY_PLACED_ORDER=0`; off: wherever it stands), and a
/// submission where it does is cut behind the copy's list ([`cut_for`]).
///
/// The fills of constant buffers read the title's ring (7,500 a frame in the
/// opening), and one copy of a few hundred bytes a frame writes into it at its
/// place in a list. Off, the whole submission was refused for it, and stood
/// until the flights had landed: 40 to 60 ms of a frame in run n19, and in
/// the player's own run with the relay (play-1126-1309) all of it: 109 of
/// 109 refusals the log names were this one, 11.8 s of the 14.2 s the
/// submitting thread stood for flights in those 140 s of play, so the CPU
/// prepared a frame only after the card had run the one before it. On, the
/// submission is cut behind that copy's list, and the part behind it is
/// prepared as any other submission (done on the card, or waited for only
/// where it truly reads what the copy writes).
fn placed_order() -> bool {
    crate::toggled!("VICTORY_PLACED_ORDER")
}

/// [`placed_order`] for the value of its variable: on unless it is `0`.
#[cfg(test)]
fn placed_order_from(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

/// What a submission's steps are prepared with again and again, kept from
/// one to the next (`VICTORY_STEPS_LEAN`): the tables and vectors of a
/// submission with thousands of fills were built and grown from nothing each
/// time, a few hundred places and pages each (the hash tables' growing was
/// 2.5% of the submitting thread).
fn lean() -> bool {
    crate::toggled_off!("VICTORY_STEPS_LEAN")
}

/// Whether the slots of a submission's fills are made in one go for each
/// thread, with one retirement for what they showed before
/// (`VICTORY_SLOT_BATCH`, see [`crate::descriptor::constant_slots`]).
fn slots_batched() -> bool {
    crate::toggled_off!("VICTORY_SLOT_BATCH")
}

/// Why [`plan`] refuses for [`place`].
const BEHIND_PLACED: &str = "a copy at its place in a list writes what it reads, or reads or writes what it writes";

#[cfg(feature = "ab")]
const PLACED_SAME_LIST: &str = "a step behind a placed copy needs its source or destination in the same list";
#[cfg(feature = "ab")]
const PLACED_LATER_LIST: &str = "a step behind a placed copy needs its source or destination in a later list";

/// The bytes of our buffer between reading and writing: what one submission
/// may do this way (each place read once, however many fills take it).
const BETWEEN: u64 = 4 << 20;

/// The most steps of a submission done this way.
const MOST: usize = 12288;

/// How a fill's bytes get where its list reads them, if the card brings
/// them.
#[derive(Clone)]
pub(super) enum FillTo {
    /// A descriptor slot that shows the fill's memory, and nothing else does
    /// (title heap, slot): it is made to show our buffer instead.
    Slot(usize, u32),
    /// A buffer the card can write, filled from its beginning.
    Buffer(ID3D12Resource),
    /// A constant buffer whose slot shows the bytes in a host copy in the
    /// card's memory itself ([`crate::port_cbv::card_on`]): no fill at all,
    /// unless [`views`] finds the submission in the way.
    View(Arc<Viewed>),
}

/// A table's constant buffer read by the card in a host copy in the card's
/// memory ([`FillTo::View`]).
pub(crate) struct Viewed {
    /// The slot (title heap, slot), the host copy it shows.
    pub(super) slot: (usize, u32),
    pub(super) shadow: Arc<Shadow>,
    /// The list's upload memory the fill goes to where it is not viewed, its
    /// address on the card, and the bytes.
    pub(super) scratch: (ID3D12Resource, u64, u32),
    /// Whether this submission reads the host copy ([`views`]).
    viewed: std::sync::atomic::AtomicBool,
    /// Whether it may ever ([`super::place::forward`]).
    may: bool,
}

// SAFETY: a D3D12 object (free-threaded) and plain values.
unsafe impl Send for Viewed {}
// SAFETY: a D3D12 object (free-threaded) and atomic/immutable values.
unsafe impl Sync for Viewed {}

impl Viewed {
    pub(super) fn new(slot: (usize, u32), shadow: Arc<Shadow>, scratch: (ID3D12Resource, u64, u32), may: bool) -> Viewed {
        Viewed { slot, shadow, scratch, viewed: Default::default(), may }
    }

    /// Whether the slot shows the host copy for this submission: no fill.
    pub(super) fn viewed(&self) -> bool {
        self.viewed.load(Ordering::Relaxed)
    }
}

/// Whether a fill's step is one the card does not need ([`Viewed::viewed`]).
pub(super) fn viewed(to: Option<&FillTo>) -> bool {
    matches!(to, Some(FillTo::View(v)) if v.viewed())
}

/// Since the last frame-rate line: constant buffers read in host copies in the
/// card's memory, and those filled after all, by what was in the way (a copy
/// or a step of ours in the submission, its shaders' writes, flights' writes
/// through another host copy).
static VIEWS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// At the start of a submission, under its lock: which of its constant buffers
/// ([`FillTo::View`]) the card reads in their host copy, and which are filled
/// as before. The host copy holds what the fill would have copied when the
/// draw reads it: the list refreshes that range, and what goes up to the card
/// side goes ahead of the submission's lists (`Host::card_before`), as it does
/// for every buffer view of the same copy. Filled instead where that is not
/// so: a title buffer copy, a copy at its place or a step of ours of the
/// submission writes the bytes (the card side holds the last of them for
/// every draw, the fill what stood before its list); shaders of the
/// submission are declared to write them; or flights in the air write them
/// through another host copy, or what no host copy holds ([`holder`]). Where
/// flights write them through this copy, they are ahead of the submission on
/// the queue, as for a fill done on the card.
pub(super) fn views(runs: &[&HostList]) {
    let mut views: Vec<(Arc<Viewed>, usize, usize)> = Vec::new();
    // `VICTORY_TABLES_INPLACE`: the constant buffers the submission's draws read where they lie
    // (a slot of the title's own shows them: nothing here can fill them instead).
    let mut inplace: Vec<(usize, usize)> = Vec::new();
    if crate::port_cbv::inplace_on() {
        for list in runs {
            inplace.extend(list.inplace_ranges());
        }
    }
    let mut written: Vec<(usize, usize)> = Vec::new();
    let mut declared: Vec<(usize, usize)> = Vec::new();
    let mut ran = false;
    for list in runs {
        for step in &list.deferred().copies {
            match step {
                &Step::Copy(dst, _, len) => written.push((dst, dst + len)),
                Step::Placed(p) => written.push((p.dst, p.dst + p.len)),
                Step::GpuWrite(shadow, at, len) => hot::may_write(shadow, *at, at + len, &mut declared),
                Step::Run(_) => ran = true,
                Step::Fill(_, src, len, Some(FillTo::View(v))) if v.may => views.push((v.clone(), *src, *len)),
                _ => {}
            }
        }
    }
    if views.is_empty() && inplace.is_empty() {
        return;
    }
    let (mut mine, mut theirs) = (Vec::new(), Vec::new());
    join_ranges(&mut mine, written);
    join_ranges(&mut theirs, declared);
    let (air, writers) = {
        let line = line();
        if line.written().is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let mut all = writers(line.items());
            all.extend(line.landing().iter().map(|w| Writer {
                shadow: w.shadow.clone(),
                ..*w
            }));
            (line.written().to_vec(), all)
        }
    };
    // What stands in the way of an in place constant buffer is counted by the same tests: a
    // write of the list is mended by translating it anew ([`crate::list::thin`]); what the
    // other lists of the submission, the shaders' declared writes and flights in the air do
    // is not, so the count is the proof the switch needs (it must read 0).
    let mut way = [0u64; 4];
    for &(from, to) in &inplace {
        // (A step of ours that runs says nothing of what it writes here: its range is in the
        // list's own writes, which [`HostList::note_inplace`] watches. Flights count whatever
        // copy they write through.)
        way[filled_why(false, [&mine, &theirs, &air], || true, from, to)] += 1;
    }
    crate::port_cbv::inplace_way(way);
    let mut counts = [0u64; 4];
    for (v, src, len) in views {
        let other = || !holder(&writers, src, src + len).is_ok_and(|s| Arc::ptr_eq(&s, &v.shadow));
        let why = filled_why(ran, [&mine, &theirs, &air], other, src, src + len);
        counts[why] += 1;
        v.viewed.store(why == 0, Ordering::Relaxed);
    }
    for (stat, n) in VIEWS.iter().zip(counts) {
        stat.fetch_add(n, Ordering::Relaxed);
    }
}

/// Why a constant buffer over `from..to` is filled after all ([`views`]), as
/// [`VIEWS`] counts it, 0 when the card reads it in its host copy. `ran`: a
/// step of ours is in the submission; `ranges`: what
/// copies of the submission write, what its shaders are declared to write,
/// what flights in the air write; `other`: whether those flights write it
/// through another host copy than the buffer's.
fn filled_why(ran: bool, ranges: [&[(usize, usize)]; 3], other: impl FnOnce() -> bool, from: usize, to: usize) -> usize {
    let [mine, theirs, air] = ranges;
    if ran || touches(mine, from, to) {
        1
    } else if touches(theirs, from, to) {
        2
    } else if touches(air, from, to) && other() {
        3
    } else {
        0
    }
}

/// [`VIEWS`], taken.
fn views_taken() -> [u64; 4] {
    std::array::from_fn(|i| VIEWS[i].swap(0, Ordering::Relaxed))
}

/// Title memory something in the air writes: the host copy it goes through
/// (`None`: none, the bytes reach title memory when the flight lands), from,
/// to, and whether it is the destination of a copy done here.
pub(super) struct Writer {
    shadow: Option<Arc<Shadow>>,
    from: usize,
    to: usize,
    copy: bool,
}

/// What `items` of the line write.
pub(super) fn writers(items: &[Late]) -> Vec<Writer> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Late::Run(flight) => {
                for (shadow, ranges) in &flight.back {
                    out.extend(ranges.iter().map(|&(from, to)| Writer {
                        shadow: Some(shadow.clone()),
                        from,
                        to,
                        copy: false,
                    }));
                }
                // These bytes are owed by the CPU landing, not by a
                // shadow the card can read. Include both read-back kinds.
                out.extend(flight.readback_ranges.iter().map(|&(from, to)| Writer {
                    shadow: None,
                    from,
                    to,
                    copy: false,
                }));
                out.extend(flight.own.iter().flat_map(Taken::copied));
            }
            Late::Write(at, _, bytes) => out.push(Writer {
                shadow: None,
                from: *at,
                to: *at + *bytes,
                copy: false,
            }),
            Late::Signal(..) => {}
        }
    }
    out
}

/// The destinations of copies done here that have not landed.
pub(super) fn copies(line: &Line) -> Vec<Writer> {
    if stage() < 2 {
        return Vec::new();
    }
    let flying = line.items().iter().flat_map(|l| -> &[Taken] {
        match l {
            Late::Run(flight) => &flight.own,
            _ => &[],
        }
    });
    let landing = line.landing().iter().filter(|w| w.copy).map(|w| Writer {
        shadow: w.shadow.clone(),
        ..*w
    });
    flying.flat_map(Taken::copied).chain(landing).collect()
}

/// Whether `runs` refresh another host copy of a destination in `copies`,
/// or read it in a step that flights are not waited for otherwise
/// (`Step::Host`): that reads title memory, where the copy is not yet.
pub(super) fn copied_read(copies: &[Writer], runs: &[&HostList]) -> bool {
    if copies.is_empty() {
        return false;
    }
    let _walk = lean::walking(lean::Walk::CopiedRead);
    // a set seen again in this call asks the same question as its first
    // occurrence, so it contributes nothing the second time.
    let mut once = sets::Once::default();
    for list in runs {
        for step in list.deferred().copies.iter() {
            let hit = match step {
                Step::Refresh(..) | Step::RefreshSet(_) => sets::refreshes(step, &mut once).any(|(shadow, at, len)| {
                    copies
                        .iter()
                        .any(|w| w.from < at + len && at < w.to && w.shadow.as_ref().is_none_or(|s| !Arc::ptr_eq(s, shadow)))
                }),
                Step::Host(_, (from, to)) => copies.iter().any(|w| w.from < *to && *from < w.to),
                Step::Plane((at, len), _) => copies.iter().any(|w| w.from < at.saturating_add(*len) && *at < w.to),
                _ => false,
            };
            if hit {
                return true;
            }
        }
    }
    false
}

/// What a step of a submission does to title memory, as the plan sees it.
/// `asked`: flights in the air stop it from being done on the CPU now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Does {
    Copy { dst: usize, src: usize, len: usize, asked: bool },
    /// `to`: its memory can be given the bytes on the card.
    Fill { src: usize, len: usize, asked: bool, to: bool },
    /// Another read on the CPU (a texture, vertices expanded).
    Read { from: usize, to: usize, asked: bool },
    /// A refresh of a host copy (named by its address).
    Refresh { shadow: usize, from: usize, to: usize },
    /// A copy that its list does on the card ([`place`]).
    Placed { dst: usize, src: usize, len: usize },
    /// Anything, anywhere.
    Run,
}

fn meet(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The bytes `d` reads and writes as a copy or a fill (empty ranges for
/// what it does not).
fn reads_writes(d: &Does) -> Option<((usize, usize), (usize, usize))> {
    match *d {
        Does::Copy { dst, src, len, .. } => Some(((src, src + len), (dst, dst + len))),
        Does::Fill { src, len, .. } => Some(((src, src + len), (0, 0))),
        _ => None,
    }
}

fn touched(ranges: &[(usize, usize)], r: (usize, usize)) -> bool {
    touches(ranges, r.0, r.1)
}

/// The steps of `does` (by place) to be done on the card, in order, each
/// with its level; or why not. All that are asked for, and every copy and
/// fill that is in the way of one that is done there: it writes what that
/// one reads or writes, or reads what it writes, whichever comes first. So
/// what is left on the CPU writes none of their bytes, and reads of them
/// only what a taken copy has not been told to write yet: bytes a step
/// ahead of it reads, in title memory as it is.
///
/// `behind`: for [`BEHIND_PLACED`], the copy at its place and the first step
/// behind it that is in its way.
///
/// Steps of a level are done together, every read before every write; a
/// step that writes what an earlier one reads or writes, or reads what it
/// writes, is of a higher level. Our list does them level by level.
fn plan(does: &[Does], stage: u32, by_order: bool, behind: &mut Option<(usize, usize)>) -> Result<Vec<(usize, u32)>, &'static str> {
    let takes = |d: &Does| match *d {
        Does::Copy { .. } if stage < 2 => Err("a buffer copy (VICTORY_CARD_STEPS=2 does it on the card)"),
        Does::Fill { to: false, .. } => Err("a fill of memory the card cannot be given the bytes of"),
        _ => Ok(()),
    };
    if crate::declare::census() {
        for d in does {
            if let Does::Fill { src, len, .. } = *d {
                crate::declare::fill_source(src, len);
            }
        }
    }
    let mut taken = vec![false; does.len()];
    let (mut read, mut written) = (Vec::new(), Vec::new());
    let mut more = Vec::new();
    for (i, d) in does.iter().enumerate() {
        match *d {
            Does::Run => return Err("a step of ours runs"),
            Does::Read { asked: true, .. } => return Err("a texture reads it"),
            Does::Copy { asked: true, .. } | Does::Fill { asked: true, .. } => more.push(i),
            _ => {}
        }
    }
    while !more.is_empty() {
        // (Joined once for the round: one by one the 2,800 fills of a frame
        // sorted the ranges each time, 16 ms of the submitting thread.)
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        for i in std::mem::take(&mut more) {
            takes(&does[i])?;
            taken[i] = true;
            if let Some((r, w)) = reads_writes(&does[i]) {
                if w.0 < w.1 && meet(r, w) {
                    return Err("a copy onto itself");
                }
                reads.push(r);
                writes.push(w);
            }
        }
        join_ranges(&mut read, reads);
        if writes.iter().any(|w| w.0 < w.1) {
            join_ranges(&mut written, writes);
        }
        if taken.iter().filter(|t| **t).count() > MOST {
            return Err("too many steps depend on it");
        }
        for (i, d) in does.iter().enumerate() {
            // A fill that cannot be taken is looked at below.
            if taken[i] || matches!(d, Does::Fill { to: false, .. }) {
                continue;
            }
            if let Some((r, w)) = reads_writes(d)
                && (touched(&written, r) || touched(&written, w) || touched(&read, w))
            {
                more.push(i);
            }
        }
    }
    // A copy at its place in a list comes after what is done in front of all
    // of them: as it should after the steps ahead of it, but not after those
    // behind it that read or write its bytes.
    for (p, d) in does.iter().enumerate() {
        if let Does::Placed { dst, src, len } = *d
            && (touched(&read, (dst, dst + len)) || touched(&written, (dst, dst + len)) || touched(&written, (src, src + len)))
        {
            let (to, from) = ((dst, dst + len), (src, src + len));
            let in_the_way = |i: usize| {
                reads_writes(&does[i]).is_some_and(|(r, w)| meet(r, to) || w.0 < w.1 && (meet(w, to) || meet(w, from)))
            };
            let found = (p + 1..does.len()).find(|&i| taken[i] && in_the_way(i));
            *behind = found.map(|i| (p, i));
            // The helper list runs before the lists with placed copies. A
            // dependent step behind the copy must wait for its bytes.
            if !by_order || found.is_some() {
                return Err(BEHIND_PLACED);
            }
        }
    }
    let order: Vec<usize> = (0..does.len()).filter(|&i| taken[i]).collect();
    // What stays on the CPU and reads what an earlier taken copy writes
    // would read it too early.
    let mut behind: Vec<(usize, usize)> = Vec::new();
    for (i, d) in does.iter().enumerate() {
        if taken[i] {
            if let Some((_, w)) = reads_writes(d)
                && w.0 < w.1
            {
                join_ranges(&mut behind, [w]);
            }
            continue;
        }
        match *d {
            Does::Read { from, to, .. } if touched(&behind, (from, to)) => {
                return Err("a texture or expanded vertices read what it writes");
            }
            Does::Fill { src, len, .. } if touched(&behind, (src, src + len)) => {
                return Err("a fill of memory the card cannot be given the bytes of reads what it writes");
            }
            _ => {}
        }
    }
    let mut out: Vec<(usize, u32)> = Vec::with_capacity(order.len());
    // The copies among them, which alone put others behind them or have to
    // stand behind others.
    let mut copies: Vec<usize> = Vec::new();
    for &i in &order {
        let Some((r, w)) = reads_writes(&does[i]) else {
            continue;
        };
        let writes = w.0 < w.1;
        let mut level = 0;
        // Behind what writes what this reads or writes, and, if this
        // writes, behind what reads it.
        // (Without a box for the iterator: it was one allocation for each of
        // the 2,800 fills of a frame.)
        let mut ahead = |k: usize| {
            let (j, at): (usize, u32) = out[k];
            let Some((jr, jw)) = reads_writes(&does[j]) else {
                return;
            };
            if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                level = at + 1;
            }
        };
        if writes {
            (0..out.len()).for_each(&mut ahead);
        } else {
            copies.iter().copied().for_each(&mut ahead);
        }
        if writes {
            copies.push(out.len());
        }
        out.push((i, level));
    }
    Ok(out)
}

/// Whether a refresh of `does` brings a host copy other than `shadow` up to
/// date in `[from, to)`.
fn elsewhere(does: &[Does], shadow: usize, from: usize, to: usize) -> bool {
    does.iter().any(|d| match *d {
        Does::Refresh { shadow: s, from: a, to: b } => s != shadow && meet((a, b), (from, to)),
        _ => false,
    })
}

/// The host copy that holds `[from, to)` on the card once what `writers`
/// write is there: the one they all write it through, or without any the
/// one shaders would be given.
fn holder(writers: &[Writer], from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    holder_of(writers.iter().filter(|w| meet((w.from, w.to), (from, to))), from, to)
}

/// `VICTORY_STEPS_SPLIT_REFRESH` (off by default; live): the refreshes of
/// host copies stand in a list of their own while the steps are collected,
/// not among the steps. They are most of what [`does_of`] finds (some 10,000
/// a frame against 2,800 fills, 92 % of them empty): in the steps' vector
/// every pass of [`plan`] walked them, and each cost three pushes. Only
/// [`elsewhere`] reads them, and it gets them from the list.
fn split_refreshes() -> bool {
    crate::toggled_off!("VICTORY_STEPS_SPLIT_REFRESH")
}

/// [`elsewhere`] over refreshes kept apart from the steps.
fn elsewhere_in(refreshes: &[(usize, usize, usize)], shadow: usize, from: usize, to: usize) -> bool {
    refreshes.iter().any(|&(s, a, b)| s != shadow && meet((a, b), (from, to)))
}

/// `VICTORY_STEPS_INDEX` (off by default; live): [`Host::take_steps`] finds
/// what holds a read, and whether another host copy is refreshed over a
/// write, by a search in sorted ranges, not by a walk over every flight's
/// range and every refresh for each place and copy. The answers are the
/// same sets of ranges.
fn indexed() -> bool {
    crate::toggled_off!("VICTORY_STEPS_INDEX")
}

/// Ranges sorted by their start, with the greatest end of all up to each:
/// what meets `[from, to)` lies among the entries that start before `to`,
/// from the first one whose running greatest end is past `from`.
struct Sorted {
    /// (start, end, place in the list it was made from).
    by_start: Vec<(usize, usize, usize)>,
    /// `reach[i]`: the greatest end of `by_start[..=i]`.
    reach: Vec<usize>,
}

impl Sorted {
    fn new(ranges: impl Iterator<Item = (usize, usize)>) -> Sorted {
        let mut by_start: Vec<(usize, usize, usize)> = ranges.enumerate().map(|(i, (a, b))| (a, b, i)).collect();
        by_start.sort_unstable();
        let mut top = 0;
        let reach = by_start
            .iter()
            .map(|r| {
                top = top.max(r.1);
                top
            })
            .collect();
        Sorted { by_start, reach }
    }

    /// The entries that meet `[from, to)`, as [`meet`] says it (empty ones
    /// too), by their place in the list the ranges came from.
    fn meeting(&self, from: usize, to: usize) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        let hi = self.by_start.partition_point(|r| r.0 < to);
        let lo = self.reach.partition_point(|&m| m <= from).min(hi);
        self.by_start[lo..hi].iter().copied().filter(move |r| r.1 > from)
    }
}

/// [`Sorted`] refreshes: the host copies' addresses and their ranges.
struct Refreshed {
    sorted: Sorted,
    copies: Vec<usize>,
}

impl Refreshed {
    fn new(refreshes: impl Iterator<Item = (usize, usize, usize)>) -> Refreshed {
        let (mut copies, mut ranges) = (Vec::new(), Vec::new());
        for (s, a, b) in refreshes {
            copies.push(s);
            ranges.push((a, b));
        }
        Refreshed { sorted: Sorted::new(ranges.into_iter()), copies }
    }

    fn elsewhere(&self, shadow: usize, from: usize, to: usize) -> bool {
        self.sorted.meeting(from, to).any(|(_, _, i)| self.copies[i] != shadow)
    }
}

/// The writers as they stood when the collecting began, [`Sorted`]; those
/// pushed since (the copies done here) are looked at in the list itself.
struct Held {
    sorted: Sorted,
    seen: usize,
    found: Vec<usize>,
}

impl Held {
    fn new(writers: &[Writer]) -> Held {
        Held { sorted: Sorted::new(writers.iter().map(|w| (w.from, w.to))), seen: writers.len(), found: Vec::new() }
    }

    /// [`holder`] with the writers that meet `[from, to)` found by search and
    /// given in the order they stand in (the answer, or the reason for none,
    /// depends on that order).
    fn holder(&mut self, writers: &[Writer], from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
        self.found.clear();
        self.found.extend(self.sorted.meeting(from, to).map(|r| r.2));
        self.found.sort_unstable();
        self.found.extend((self.seen..writers.len()).filter(|&i| meet((writers[i].from, writers[i].to), (from, to))));
        holder_of(self.found.iter().map(|&i| &writers[i]), from, to)
    }
}

/// [`holder`] over the writers that meet `[from, to)`.
fn holder_of<'a>(meeting: impl Iterator<Item = &'a Writer>, from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    let mut found: Option<&Arc<Shadow>> = None;
    for w in meeting {
        match (&w.shadow, found) {
            (None, _) => return Err("a read-back or a value behind a flight is written there"),
            (Some(s), Some(f)) if !Arc::ptr_eq(s, f) => return Err("flights write it through two host copies"),
            (Some(s), _) => found = Some(s),
        }
    }
    let shadow = match found {
        Some(s) => s.clone(),
        None => crate::shadow::find(from as u64, (to - from) as u64).ok_or("no host copy of it")?,
    };
    let (start, len) = shadow.span();
    if shadow.in_place() || (from as u64) < start || to as u64 > start + len {
        return Err("no host copy holds all of it");
    }
    Ok(shadow)
}

/// What the steps of `runs` do, and which step each is (its list by address,
/// its place in it). `written`: what flights may write.
pub(super) fn does_of(
    written: &[(usize, usize)],
    runs: &[&HostList],
    want_to: bool,
    apart: Option<&mut Vec<(usize, usize, usize)>>,
) -> (Vec<Does>, Vec<(usize, usize)>, Vec<Option<FillTo>>) {
    collect_does(written, runs, want_to, apart.is_some(), apart)
}

// A split walk may omit refreshes without collecting them: fills do not
// need the list; a chosen copy asks for it before checking other host copies.
fn collect_does(
    written: &[(usize, usize)],
    runs: &[&HostList],
    want_to: bool,
    split: bool,
    mut apart: Option<&mut Vec<(usize, usize, usize)>>,
) -> (Vec<Does>, Vec<(usize, usize)>, Vec<Option<FillTo>>) {
    let _walk = lean::walking(lean::Walk::DoesOf);
    // a set stands in a submission many times; its refreshes are the same
    // every time, so only its first occurrence adds entries.
    let mut once = sets::Once::default();
    // Which step each is. One list's lock at a time: a submission may
    // name a list twice.
    let (mut does, mut steps) = (Vec::new(), Vec::new());
    // Where each fill's bytes go (for `want_to`; one for each step).
    let mut tos: Vec<Option<FillTo>> = Vec::new();
    if lean() {
        // (Grown from nothing, thousands of steps were a copy of the whole
        // some dozen times.)
        let all: usize = runs.iter().map(|l| l.deferred().copies.len()).sum();
        does.reserve(all);
        steps.reserve(all);
    }
    if crate::toggled_off!("VICTORY_SUBMIT_SCRATCH") {
        // A set stands for all its members, so the sum of the lists' steps is
        // far short of what is pushed (`realloc` was 1.4 % of the submitting
        // thread in f-prof-1129-1107): start at what the last call made.
        let high = DOES_HIGH.with(std::cell::Cell::get);
        does.reserve(high.saturating_sub(does.len()));
        steps.reserve(high.saturating_sub(steps.len()));
    }
    for list in runs {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            if let Step::RefreshSet(set) = step {
                if split && apart.is_none() {
                    continue;
                }
                if once.first(set) {
                    for m in set.members() {
                        // (`apart`, with `VICTORY_STEPS_SPLIT_REFRESH`: the
                        // refreshes go to a list of their own, not among the
                        // steps.)
                        if let Some(apart) = apart.as_mut() {
                            apart.push((Arc::as_ptr(&m.shadow) as usize, m.at, m.at + m.len));
                            continue;
                        }
                        does.push(Does::Refresh {
                            shadow: Arc::as_ptr(&m.shadow) as usize,
                            from: m.at,
                            to: m.at + m.len,
                        });
                        steps.push((std::ptr::from_ref::<HostList>(list) as usize, i));
                        if want_to {
                            tos.push(None);
                        }
                    }
                }
                continue;
            }
            does.push(match step {
                &Step::Copy(dst, src, len) => Does::Copy {
                    dst,
                    src,
                    len,
                    asked: copy_blocked(written, dst, src, len).is_some(),
                },
                Step::Fill(_, _, _, to) if viewed(to.as_ref()) => continue,
                Step::Fill(_, src, len, to) => Does::Fill {
                    src: *src,
                    len: *len,
                    asked: read_blocked(written, *src, *len),
                    to: to.is_some(),
                },
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    Does::Read {
                        from: at,
                        to: at + len,
                        asked: touches(written, at, at + len),
                    }
                }
                &Step::Plane((at, len), _) => Does::Read {
                    from: at,
                    to: at.saturating_add(len),
                    asked: touches(written, at, at.saturating_add(len)),
                },
                // (`asked` only with `VICTORY_HOST_READ_WAIT`; off, as before.)
                &Step::Host(_, (from, to)) if from < to => Does::Read { from, to, asked: host_read_wait() && touches(written, from, to) },
                Step::Refresh(shadow, at, len) if split => {
                    if let Some(apart) = apart.as_mut() {
                        apart.push((Arc::as_ptr(shadow) as usize, *at, *at + *len));
                    }
                    continue;
                }
                Step::Refresh(shadow, at, len) => Does::Refresh {
                    shadow: Arc::as_ptr(shadow) as usize,
                    from: *at,
                    to: *at + *len,
                },
                Step::Run(_) => Does::Run,
                Step::Placed(p) => Does::Placed { dst: p.dst, src: p.src, len: p.len },
                Step::RefreshSet(_) | Step::GpuWrite(..) | Step::Host(..) => continue,
            });
            steps.push((std::ptr::from_ref::<HostList>(list) as usize, i));
            if want_to {
                tos.push(match step {
                    // (Filled after all: the card points the slot at its bytes.)
                    Step::Fill(_, _, _, Some(FillTo::View(v))) => Some(FillTo::Slot(v.slot.0, v.slot.1)),
                    Step::Fill(_, _, _, to) => to.clone(),
                    _ => None,
                });
            }
        }
    }
    if crate::toggled_off!("VICTORY_SUBMIT_SCRATCH") {
        // (A bound, so one odd submission does not keep a huge start.)
        DOES_HIGH.with(|h| h.set(does.len().min(1 << 20)));
    }
    (does, steps, tos)
}

fn apart_refreshes(runs: &[&HostList]) -> Vec<(usize, usize, usize)> {
    let mut once = sets::Once::default();
    let mut apart = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            apart.extend(sets::refreshes(step, &mut once).map(|(shadow, at, len)| (Arc::as_ptr(shadow) as usize, at, at + len)));
        }
    }
    apart
}

thread_local! {
    /// How many steps the last [`does_of`] on this thread found, with
    /// `VICTORY_SUBMIT_SCRATCH`: the next one reserves that many.
    static DOES_HIGH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The refreshes of host copies in `runs` as (copy address, from, to),
/// sorted and without repeats. `sets::begin` compares this between the set
/// form and the naive expansion in check mode.
pub(super) fn refresh_does(runs: &[&HostList]) -> Vec<(usize, usize, usize)> {
    refreshes_of(does_of(&[], runs, false, None).0)
}

/// The sorted, deduplicated refreshes among `does`.
fn refreshes_of(does: Vec<Does>) -> Vec<(usize, usize, usize)> {
    let mut out: Vec<_> = does
        .into_iter()
        .filter_map(|d| match d {
            Does::Refresh { shadow, from, to } => Some((shadow, from, to)),
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// With flights in the air: before which of `runs` the submission is cut so
/// that what reads or writes the bytes of a copy at its place in an earlier
/// list ([`BEHIND_PLACED`]) is done on the card in front of a submission of
/// its own, behind that copy.
pub(super) fn cut_for(runs: &[&HostList]) -> Option<usize> {
    if stage() == 0 || !relay_exact() || !placed_order() || runs.len() < 2 {
        return None;
    }
    // `VICTORY_STEPS_LEAN` (off by default; live with `VICTORY_AB`): a walk
    // that only compares ranges says first whether any copy or fill of a list
    // behind a copy at its place touches that copy's bytes; if none does,
    // `plan` cannot answer `BEHIND_PLACED` and so the answer is `None` as
    // below, without the table of `does_of` (a lookup of `written` for each
    // of some 10,000 steps) and the rounds of `plan` (cut_for was 4.3 % of
    // the submitting thread in p7-1129-1823).
    if crate::toggled_off!("VICTORY_STEPS_LEAN") && !placed_may_be_touched(runs) {
        return None;
    }
    // (Most submissions have none.)
    let first = runs.iter().position(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Placed(_))))?;
    if first + 1 == runs.len() {
        return None;
    }
    let written = line().written().to_vec();
    blocked_by(&written, runs, false)?;
    // `VICTORY_CUT_FOR_APART` (off by default; live with `VICTORY_AB`): the
    // refreshes of host copies (some 10,000 a frame) are put aside, as
    // `VICTORY_STEPS_SPLIT_REFRESH` does for the steps. `plan` reads no
    // refresh, so its answer and the places of the steps in `steps` are the
    // same; `does_of` makes no entry and no step for them, and `plan` walks
    // none of them in each of its rounds (cut_for was 3.9 % of the
    // submitting thread in p5-1129-1709). The side list is this thread's, kept.
    thread_local! {
        static ASIDE: std::cell::RefCell<Vec<(usize, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let (does, steps, _) = if crate::toggled_off!("VICTORY_CUT_FOR_APART") {
        ASIDE.with_borrow_mut(|aside| {
            aside.clear();
            does_of(&written, runs, false, Some(aside))
        })
    } else {
        does_of(&written, runs, false, None)
    };
    let mut behind = None;
    if plan(&does, stage(), true, &mut behind) != Err(BEHIND_PLACED) {
        return None;
    }
    let (placed, reader) = behind?;
    let place = |i: usize| runs.iter().position(|l| std::ptr::from_ref::<HostList>(l) as usize == steps[i].0);
    let cut = place(placed)? + 1;
    (place(reader)? >= cut).then_some(cut)
}

/// Whether some copy or fill in a list of `runs` may touch the bytes of a
/// copy at its place ([`Step::Placed`]) in a list before it: a necessary
/// condition of `plan` answering [`BEHIND_PLACED`] for a reader in a later
/// list (what it reads or writes meets the place's destination, or what it
/// writes meets its source). Lists are visited in order; the places' ranges
/// of the lists before are kept joined. A place or a step with no bytes is
/// answered yes, as `meet` would not rule it out.
fn placed_may_be_touched(runs: &[&HostList]) -> bool {
    let (mut dsts, mut srcs): (Vec<(usize, usize)>, Vec<(usize, usize)>) = (Vec::new(), Vec::new());
    for list in runs {
        let deferred = list.deferred();
        let mut dst_new: Vec<(usize, usize)> = Vec::new();
        let mut src_new: Vec<(usize, usize)> = Vec::new();
        let behind = !dsts.is_empty();
        for step in &deferred.copies {
            match step {
                &Step::Copy(dst, src, len) if behind => {
                    if len == 0 || touches(&dsts, src, src + len) || touches(&dsts, dst, dst + len) || touches(&srcs, dst, dst + len) {
                        return true;
                    }
                }
                Step::Fill(_, src, len, _) if behind => {
                    if *len == 0 || touches(&dsts, *src, *src + *len) {
                        return true;
                    }
                }
                Step::Placed(p) => {
                    if p.len == 0 {
                        return true;
                    }
                    dst_new.push((p.dst, p.dst + p.len));
                    src_new.push((p.src, p.src + p.len));
                }
                _ => {}
            }
        }
        if !dst_new.is_empty() {
            join_ranges(&mut dsts, dst_new);
            join_ranges(&mut srcs, src_new);
        }
    }
    false
}

/// Whether every page of `[from, to)` can be read (through the kernel:
/// asking Windows walks the page tables, milliseconds in the title's heap).
/// `known`: pages that could be, of the same submission: its fills' places
/// lie eight to a page, and each was read whole to find out. With
/// `VICTORY_MAPPED_CACHE=1` what was found readable is kept from one
/// submission to the next instead ([`mapped_kept`]).
fn mapped(from: usize, to: usize, known: &mut HashMap<usize, ()>) -> bool {
    if mapped_cache() {
        return mapped_kept(from, to, known);
    }
    mapped_plain(from, to, known)
}

/// [`mapped`] as it was: the pages found readable are known to this
/// submission alone.
fn mapped_plain(from: usize, to: usize, known: &mut HashMap<usize, ()>) -> bool {
    const PAGE: usize = 4096;
    (from / PAGE..to.div_ceil(PAGE)).all(|page| {
        known.contains_key(&page) || {
            let there = read_into((page * PAGE).max(from) as *const u8, &mut [0]);
            if there {
                known.insert(page, ());
            }
            there
        }
    })
}

/// Whether what was found readable is kept from one submission to the next
/// (`VICTORY_MAPPED_CACHE=0` turns it off; on by default, read once; in diagnostics
/// builds a switch named in `VICTORY_AB` is read per call and can be flipped
/// while the title runs). Only lookups follow the switch: invalidations keep
/// running once anything was ever kept ([`EVER_KEPT`]), so a flip back on
/// never meets a span that a free or remap took away while it was off. Idea from the RAZDA4A-XEN fork, which kept the answers of
/// `VirtualQuery` this way: 12.6 ms a frame in 36 calls down to nothing on
/// its card (an RX 9060 XT). Here the question is a kernel read of a byte a
/// page ([`mapped_plain`]); the answers kept are the same, and go when the
/// pages do: every place that unmaps, frees or remaps title memory tells
/// [`invalidate_mapped_range`] (see [`mapped_kept`] for the places).
fn mapped_cache() -> bool {
    crate::toggled!("VICTORY_MAPPED_CACHE")
}

/// Set (and never cleared) by the first lookup that uses [`KEPT`], before it
/// reads its generation. Invalidations and [`mapped_cache_on`] go by this, not
/// by the live switch: with the switch never on it stays false and they cost
/// one load; once set they keep [`KEPT`] true to the title's memory while the
/// switch is off, so turning it on again cannot see stale runs. A lookup that
/// sets it after an invalidation was skipped read its pages after that
/// invalidation too, so nothing stale is noted.
static EVER_KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs of pages found readable, in order, apart and not touching: a lookup
/// is a binary search, and a heap of hundreds of megabytes is one entry.
/// Page numbers of the title's address space, 4 KiB each, `[first, end)`.
#[derive(Default)]
struct Spans {
    runs: Vec<(usize, usize)>,
    /// Bumped by every invalidation: whoever found pages readable before it
    /// may not note them after it (they may be the ones it took away).
    generation: u64,
}

impl Spans {
    /// More runs than this and the table starts again (a title's heaps are
    /// a few dozen; this only bounds a bad run).
    const MAX: usize = 4096;

    /// Whether every page of `[first, end)` is in a run.
    fn covers(&self, first: usize, end: usize) -> bool {
        let at = self.runs.partition_point(|&(_, to)| to <= first);
        self.runs.get(at).is_some_and(|&(from, to)| from <= first && end <= to)
    }

    /// The pages of `[first, end)` that are in no run, as runs.
    fn gaps(&self, first: usize, end: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut next = first;
        let mut at = self.runs.partition_point(|&(_, to)| to <= first);
        while next < end {
            match self.runs.get(at) {
                Some(&(from, to)) if from <= next => {
                    next = to;
                    at += 1;
                }
                Some(&(from, _)) if from < end => {
                    out.push((next, from));
                    next = from;
                }
                _ => {
                    out.push((next, end));
                    break;
                }
            }
        }
        out
    }

    /// Notes `[first, end)` as readable, joined with the runs it touches.
    fn insert(&mut self, first: usize, end: usize) {
        if first >= end {
            return;
        }
        if self.runs.len() >= Self::MAX {
            self.runs.clear();
        }
        let from = self.runs.partition_point(|&(_, to)| to < first);
        let mut to = from;
        let (mut lo, mut hi) = (first, end);
        while let Some(&(a, b)) = self.runs.get(to) {
            if a > end {
                break;
            }
            lo = lo.min(a);
            hi = hi.max(b);
            to += 1;
        }
        self.runs.splice(from..to, [(lo, hi)]);
    }

    /// Takes `[first, end)` out; whether anything was in it.
    fn remove(&mut self, first: usize, end: usize) -> bool {
        self.generation += 1;
        if first >= end {
            return false;
        }
        let from = self.runs.partition_point(|&(_, to)| to <= first);
        let mut to = from;
        while self.runs.get(to).is_some_and(|&(a, _)| a < end) {
            to += 1;
        }
        if from == to {
            return false;
        }
        let (lo, hi) = (self.runs[from].0, self.runs[to - 1].1);
        let mut keep = [None, None];
        if lo < first {
            keep[0] = Some((lo, first));
        }
        if end < hi {
            keep[1] = Some((end, hi));
        }
        self.runs.splice(from..to, keep.into_iter().flatten());
        true
    }
}

/// What [`mapped_kept`] keeps. Taken for a lookup or a note, never across a
/// read of title memory.
static KEPT: Mutex<Spans> = Mutex::new(Spans { runs: Vec::new(), generation: 0 });

/// For the periodic line: lookups answered from [`KEPT`], lookups that had
/// to read pages, invalidations that took runs out, notes not made because
/// an invalidation came while the pages were read, and lookups made while
/// the runtime changed a mapping (nothing kept or noted for them).
static KEPT_COUNT: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

fn kept_count(what: usize) {
    KEPT_COUNT[what].fetch_add(1, Ordering::Relaxed);
}

const PAGE_SIZE: usize = 4096;

/// [`mapped`] with the pages found readable kept across submissions
/// (`VICTORY_MAPPED_CACHE=1`).
///
/// Where the bytes are: the title's own memory; none is copied here, one
/// byte a page is read to see whether the page is there. Who reads the
/// answer: the submission, to decide if it may do its steps on the card.
///
/// Why a kept answer is as good as a fresh one: a page found readable stays
/// so until the runtime unmaps, frees or remaps it, and each of those tells
/// [`invalidate_mapped_range`] (through `crate::watch::title_memory_unmapping`,
/// `_remapped` and `_freed`, which the runtime's mapping and unmapping of
/// physical pages, its lazy views and the title's own `VirtualFree` call;
/// `XMemFreeDefault` calls it itself). A mapping change of the runtime holds
/// `crate::watch::title_memory_remapping` for all of it, and a lookup that
/// notes pages holds the reading side of the same lock from the read to the
/// note, so it never notes pages a change is taking away; while a change is
/// under way the lookup is made as before and nothing is kept. A free is not
/// under that lock: the generation of [`Spans`] stops a note made after the
/// invalidation by a lookup that read the pages before it, and the title's
/// `VirtualFree` invalidates again after the call.
///
/// What is not told: a `VirtualProtect` of the title's to no access (only
/// hooked with `VICTORY_SOFT_VIEWS`) and a decommit or unmapping the title
/// makes through a call that is not hooked. A stale yes then sends a step to
/// the card whose title memory is not there; the copy back of its result
/// leaves pages that are not mapped alone (`write_mapped`), as it does for
/// memory that goes between the question and the write.
fn mapped_kept(from: usize, to: usize, known: &mut HashMap<usize, ()>) -> bool {
    let (first, end) = (from / PAGE_SIZE, to.div_ceil(PAGE_SIZE));
    if first >= end {
        return true;
    }
    EVER_KEPT.store(true, Ordering::SeqCst);
    let Some(_reading) = crate::watch::title_memory_reading_now() else {
        kept_count(4);
        return mapped_plain(from, to, known);
    };
    let (gaps, generation) = {
        let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if kept.covers(first, end) {
            kept_count(0);
            return true;
        }
        (kept.gaps(first, end), kept.generation)
    };
    kept_count(1);
    let mut found: Vec<(usize, usize)> = Vec::new();
    let mut all = true;
    'gaps: for (a, b) in gaps {
        for page in a..b {
            if !read_into((page * PAGE_SIZE).max(from) as *const u8, &mut [0]) {
                all = false;
                break 'gaps;
            }
            match found.last_mut() {
                Some((_, last)) if *last == page => *last = page + 1,
                _ => found.push((page, page + 1)),
            }
        }
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if kept.generation == generation {
        for (a, b) in found {
            kept.insert(a, b);
        }
    } else {
        kept_count(3);
    }
    all
}

/// Title memory `[at, at + len)` is, or is about to be, unmapped, freed or
/// remapped: what was found readable there is forgotten. Called from any
/// thread by the places in `crate::watch` that are told of such changes, and
/// by the title's `VirtualFree` and `XMemFreeDefault` once more after the
/// call (a lookup that read the pages before it may be about to note them).
/// `len == 0` is no page. No-op until the cache was used once
/// (`VICTORY_MAPPED_CACHE=1`); after that it runs whatever the switch reads,
/// since the switch may be flipped while the title runs.
pub(crate) fn invalidate_mapped_range(at: usize, len: usize) {
    invalidate_mapped_ranges(&[(at, len)]);
}

/// Batched [`invalidate_mapped_range`]: acquires `KEPT` once for all non-empty `ranges`.
pub(crate) fn invalidate_mapped_ranges(ranges: &[(usize, usize)]) {
    if !EVER_KEPT.load(Ordering::SeqCst) || !ranges.iter().any(|&(_, len)| len != 0) {
        return;
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    for &(at, len) in ranges {
        if len != 0 && kept.remove(at / PAGE_SIZE, at.saturating_add(len).div_ceil(PAGE_SIZE)) {
            kept_count(2);
        }
    }
}

/// Whether the cache is on or has been (it may be flipped off and on), for
/// the callers that would do work only for it (the length of an allocation
/// about to be freed). A flip on between this call and the free it belongs to
/// is the one window left; the title's own `VirtualFree` invalidates again
/// with a length after the call, which closes it for that path.
pub(crate) fn mapped_cache_on() -> bool {
    mapped_cache() || EVER_KEPT.load(Ordering::SeqCst)
}

/// The counts for the periodic line, per frame, and the runs held.
fn kept_log(frames: f64) {
    if !mapped_cache() {
        return;
    }
    let v: Vec<f64> = KEPT_COUNT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let held = KEPT.lock().unwrap_or_else(|e| e.into_inner()).runs.len();
    tracing::info!(
        "readable title memory kept across submissions per frame (VICTORY_MAPPED_CACHE): {:.1} lookups answered from it, {:.1} that read pages, {:.2} invalidations that took runs out, {:.2} notes dropped by one, {:.2} lookups while a mapping changed; {held} runs held",
        v[0],
        v[1],
        v[2],
        v[3],
        v[4],
    );
}

/// A table by addresses and numbers of ours.
type HashMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<AddressHash>>;

/// Whether the steps' commands are coalesced and done by the gather kernel
/// (`VICTORY_FILL_BATCH=1`; off by default, read once; in diagnostics builds a
/// switch named in `VICTORY_AB` is read per call and can be flipped while the
/// title runs).
///
/// The fills and copies of a submission's steps ([`Host::take_steps`]) are
/// some 4,600 `CopyBufferRegion`s a frame in a street (one apiece in, one out
/// for the copies), each recorded by the submitting thread and run one after
/// the other by the card's front end. With the switch: (1) the reads of a
/// level are put in the order of their source and those that touch (source
/// and place in `between` both) are one read; the writes that touch in the
/// order they stand in are one write (no read or write is moved over another
/// that shares a byte with it, so the bytes are those of the commands asked
/// for); (2) what is left goes through the gather pass ([`gather`], as with
/// `VICTORY_CARD_GATHER=1`): one table of `(source, destination, bytes)`
/// written into upload memory (12 bytes an entry, read once by the card) and
/// one dispatch for all the entries of a buffer. Where the bytes are: on the
/// card in `between`, as before; the table is the only addition, and it is
/// smaller than the commands it replaces. Not measured in a run yet: the
/// stats line "fills batched" gives the commands before and after, the ms of
/// the coalescing, and the ms of `take_steps` as a whole.
fn fill_batch() -> bool {
    crate::asked_for!("VICTORY_FILL_BATCH")
}

/// Whether the gather pass records the levels' copies.
fn gathering() -> bool {
    gather::on() || fill_batch()
}

/// Since the last frame-rate line, for [`fill_batch`]: reads and writes
/// before and after the coalescing, nanoseconds spent in it, nanoseconds of
/// `take_steps`, submissions that took steps.
static BATCH: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// `specs` (buffer, offset in it, offset in between, bytes) with those that
/// touch made one: the next starts where the last one ends in both the
/// buffer and `between`. With `sort` the specs are first put in the order of
/// (`key` of the buffer, offset), which is only right where their order is
/// of no consequence (reads, whose places in `between` are all different);
/// without it only neighbours are joined, so a later write over an earlier
/// stays the later.
fn coalesced<T: Copy>(specs: &[(T, u64, u64, u64)], key: impl Fn(&T) -> usize, sort: bool) -> Vec<(T, u64, u64, u64)> {
    let mut all = specs.to_vec();
    if sort {
        all.sort_by_key(|s| (key(&s.0), s.1));
    }
    let mut out: Vec<(T, u64, u64, u64)> = Vec::with_capacity(all.len());
    for s in all {
        if let Some(last) = out.last_mut()
            && key(&last.0) == key(&s.0)
            && last.1 + last.3 == s.1
            && last.2 + last.3 == s.2
        {
            last.3 += s.3;
            continue;
        }
        out.push(s);
    }
    out
}

/// [`coalesced`] for a level's reads or writes, counted for the stats line
/// (`counts`: the places of "before" and "after" in [`BATCH`]).
fn batched(specs: Vec<(&ID3D12Resource, u64, u64, u64)>, sort: bool, counts: (usize, usize)) -> Vec<(&ID3D12Resource, u64, u64, u64)> {
    let clock = std::time::Instant::now();
    let out = coalesced(&specs, |b| b.as_raw() as usize, sort);
    BATCH[counts.0].fetch_add(specs.len() as u64, Ordering::Relaxed);
    BATCH[counts.1].fetch_add(out.len() as u64, Ordering::Relaxed);
    BATCH[4].fetch_add(clock.elapsed().as_nanos() as u64, Ordering::Relaxed);
    out
}

/// `VICTORY_STEPS_JOIN_READS` (off by default; live): the reads into the
/// buffer between are laid out so that places that lie near each other in
/// the host copy lie the same distance apart in `between`, and one
/// `CopyBufferRegion` brings them all (see [`join_layout`]). The constants of
/// a frame sit in the title's ring a few hundred bytes apart, 256 aligned, and
/// each was a command of its own (some 4,600 a frame in a street).
fn join_reads() -> bool {
    crate::toggled_off!("VICTORY_STEPS_JOIN_READS")
}

/// The most that one joined read carries between two places (bytes of the
/// host copy nobody asked for).
const JOIN_GAP: usize = 512;

/// Lays out `pulls` (whose `at` is, for now, their number in the list; the
/// `at` of every op is the number of its place) in `between`, and makes of
/// them one read for each run of places of one host copy and level that lie
/// within [`JOIN_GAP`] of one another, a whole number of 256 bytes apart. The
/// ops get their places' final `at`; returns where the used part of
/// `between` ends.
///
/// Why the bytes are right. A place `p` of a run that starts at `g` is put at
/// `g.at + (p.src - g.src)`: the run is one copy of `[g.src, end)` to
/// `g.at`, so the bytes of `p` land where its `at` says, and are those of the
/// host copy at the time of the level, as when copied alone (the level's reads
/// all come before its writes, in the same buffer, whose state does not change
/// among them). The bytes between two places are read too and lie where no
/// place is (the run owns that part of `between`: nothing is laid out after
/// it until the run is over), so nothing reads them. They are inside the host
/// copy: they lie between two ranges that [`holder`] found inside its span.
/// A place stays 256 aligned (the distance to the run's first is a multiple of
/// 256), as a constant buffer view needs.
fn join_layout(pulls: &mut Vec<Read>, ops: &mut [Op]) -> Result<u64, &'static str> {
    let mut order: Vec<usize> = (0..pulls.len()).collect();
    order.sort_unstable_by_key(|&i| (pulls[i].level, Arc::as_ptr(&pulls[i].from) as usize, pulls[i].src, pulls[i].len));
    let mut place = vec![0u64; pulls.len()];
    let mut runs: Vec<Read> = Vec::new();
    let mut end = 0u64;
    for &i in &order {
        let p = &pulls[i];
        if let Some(run) = runs.last_mut()
            && run.level == p.level
            && Arc::ptr_eq(&run.from, &p.from)
            && p.src - run.src <= usize::MAX / 2
            && (p.src - run.src).is_multiple_of(256)
            && p.src <= run.src + run.len + JOIN_GAP
        {
            let far = p.src - run.src;
            let len = run.len.max(far + p.len);
            if run.at + len as u64 > BETWEEN {
                return Err("too much at once");
            }
            run.len = len;
            place[i] = run.at + far as u64;
            end = (run.at + len as u64).next_multiple_of(256);
            continue;
        }
        if end + p.len as u64 > BETWEEN {
            return Err("too much at once");
        }
        place[i] = end;
        runs.push(Read { from: p.from.clone(), src: p.src, len: p.len, level: p.level, at: end });
        end = (end + p.len as u64).next_multiple_of(256);
    }
    for op in ops {
        op.at = place[op.at as usize];
    }
    *pulls = runs;
    Ok(end)
}

/// A step done on the card.
struct Op {
    from: (Arc<Shadow>, usize),
    len: usize,
    /// Its place in the buffer between.
    at: u64,
    level: u32,
    to: To,
}

/// One read of the card's into the buffer between: from `src` of the host
/// copy, `len` bytes, to `at`, in the steps of `level`.
struct Read {
    from: Arc<Shadow>,
    src: usize,
    len: usize,
    level: u32,
    at: u64,
}

/// What [`Host::take_steps`] works in, kept from one submission to the next
/// ([`lean`]): the tables and vectors it fills, empty between uses.
#[derive(Default)]
struct Scratch {
    /// The places read (host copy, address, bytes, level): where in the buffer
    /// between their bytes are.
    places: HashMap<(usize, usize, usize, u32), u64>,
    /// Some 2,800 fills a frame, of a few hundred places: what holds each
    /// is looked for once, as long as no copy is added to the writers.
    held: HashMap<(usize, usize), Arc<Shadow>>,
    /// Pages known to be mapped.
    room: HashMap<usize, ()>,
    reads: Vec<Read>,
    ops: Vec<Op>,
}

thread_local! {
    static SCRATCH: std::cell::RefCell<Option<Scratch>> = const { std::cell::RefCell::new(None) };
}

/// A [`Scratch`] in use; emptied and kept for the next one when it goes.
struct Using(Scratch, bool);

impl Using {
    fn new() -> Using {
        if lean() {
            let kept = SCRATCH.with(|s| s.borrow_mut().take());
            return Using(kept.unwrap_or_else(|| Scratch {
                places: HashMap::with_capacity_and_hasher(1024, Default::default()),
                held: HashMap::with_capacity_and_hasher(1024, Default::default()),
                room: HashMap::with_capacity_and_hasher(1024, Default::default()),
                reads: Vec::with_capacity(1024),
                ops: Vec::with_capacity(4096),
            }), true);
        }
        Using(Scratch::default(), false)
    }
}

impl Drop for Using {
    fn drop(&mut self) {
        if self.1 {
            let mut scratch = std::mem::take(&mut self.0);
            // (Their host copies and buffers are let go now.)
            scratch.places.clear();
            scratch.held.clear();
            scratch.room.clear();
            scratch.reads.clear();
            scratch.ops.clear();
            let _ = SCRATCH.try_with(|s| *s.borrow_mut() = Some(scratch));
        }
    }
}

enum To {
    /// A host copy, and the title address.
    Copy(Arc<Shadow>, usize),
    /// A descriptor slot (title heap, slot).
    Slot(usize, u32),
    /// A buffer's beginning.
    Buffer(ID3D12Resource),
}

/// Records a level of what [`stage`] describes into `list` (open): `reads`
/// are copied into `between` (source, offset in it, offset in `between`,
/// bytes), then `writes` out of it (destination, offset in it, offset in
/// `between`, bytes). `between` is left readable as constants (and must be
/// so, unless this is the `first` level), the others in the common state,
/// as the submission's lists expect them.
fn record(
    first: bool,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[(&ID3D12Resource, u64, u64, u64)],
    writes: &[(&ID3D12Resource, u64, u64, u64)],
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    let mut sources: Vec<&ID3D12Resource> = Vec::new();
    let mut dests: Vec<&ID3D12Resource> = Vec::new();
    let mut dest_set: Option<ByCopy<()>> = None;
    for (is_dest, all, list) in [(false, reads, &mut sources), (true, writes, &mut dests)] {
        let mut seen = (all.len() > 8).then(|| ByCopy::<()>::with_capacity_and_hasher(all.len(), Default::default()));
        for &(buffer, ..) in all {
            let fresh = match &mut seen {
                Some(set) => set.insert(buffer.as_raw() as usize, ()).is_none(),
                None => !list.iter().any(|b| b.as_raw() == buffer.as_raw()),
            };
            if fresh {
                list.push(buffer);
            }
        }
        if is_dest {
            dest_set = seen;
        }
    }
    let both = |b: &ID3D12Resource| match &dest_set {
        Some(set) => set.contains_key(&(b.as_raw() as usize)),
        None => dests.iter().any(|d| d.as_raw() == b.as_raw()),
    };
    let constants = source | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let mut barriers = vec![transition(between, dest, constants)];
    barriers.extend(sources.iter().map(|b| transition(b, source, if both(b) { dest } else { common })));
    let done: Vec<D3D12_RESOURCE_BARRIER> = dests.iter().map(|b| transition(b, dest, common)).collect();
    let uav_sources: Vec<D3D12_RESOURCE_BARRIER> = if first {
        sources
            .iter()
            .map(|b| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        // SAFETY: a borrowed COM pointer; the barrier does not release it.
                        pResource: unsafe { std::mem::transmute_copy(*b) },
                    }),
                },
            })
            .collect()
    } else {
        Vec::new()
    };
    // SAFETY: an open list; live buffers, and the callers' ranges lie in
    // them. The buffers start in the common state (the list is the first of
    // its call) and are promoted by their first use.
    unsafe {
        if first {
            // What earlier lists' shaders wrote to the source buffers, first
            // (scoped per-resource instead of a global GPU UAV drain).
            if !uav_sources.is_empty() {
                list.ResourceBarrier(&uav_sources);
            }
        } else {
            list.ResourceBarrier(&[transition(between, constants, dest)]);
        }
        for &(buffer, offset, at, len) in reads {
            list.CopyBufferRegion(between, at, buffer, offset, len);
        }
        list.ResourceBarrier(&barriers);
        for &(buffer, offset, at, len) in writes {
            list.CopyBufferRegion(buffer, offset, between, at, len);
        }
        if !done.is_empty() {
            list.ResourceBarrier(&done);
        }
    }
}

/// The list in front of a submission's, and its buffer ([`BETWEEN`] bytes).
struct Own {
    list: HostList,
    between: ID3D12Resource,
    /// The table of the gathered copies ([`gather`]), made at the first use
    /// with `VICTORY_CARD_GATHER` and kept with the list.
    table: Option<gather::Table>,
    /// The list was reset when its submission landed (`VICTORY_RESET_AT_LAND`), so
    /// the next use need not.
    reset_done: bool,
}

// SAFETY: D3D12 objects are free-threaded, and the list is touched by one
// thread at a time (the submitting one until it is sent, then the one that
// lands it, then nobody until it is taken out of `POOL`).
unsafe impl Send for Own {}

/// Those that have landed: closed, their steps dropped.
static POOL: Mutex<idle_scratch::ColdSpare<Own>> = Mutex::new(idle_scratch::ColdSpare::new());

/// `VICTORY_CARD_STEPS_IDLE_TRIM=1`: under host or local-memory pressure,
/// release cold excess private card-step buffers instead of retaining the
/// peak in-flight count forever. Keep two newest entries for normal reuse.
fn idle_trim_on() -> bool {
    crate::asked_for!("VICTORY_CARD_STEPS_IDLE_TRIM")
}

fn return_own(own: Own) {
    let mut pool = lock(&POOL);
    pool.give(own, if idle_trim_on() { coarse_ms() } else { 0 });
}

/// The relay returns these only after the exact flight completed. The
/// buffer may also be retained by free dynamic descriptor slots until their
/// sweep/overwrite; do not discard its reusable pool owner while those refs
/// remain. No title allocation, command, or fence is changed.
pub(super) fn trim_idle(pressure: bool) {
    if !pressure || !idle_trim_on() { return; }
    let gone = {
        let mut pool = lock(&POOL);
        pool.cold_where(coarse_ms(), true, 2, |own| references(&own.between) == 1)
    };
    if !gone.is_empty() {
        let count = gone.len();
        drop(gone);
        tracing::info!(count, private_buffer_mib = count as u64 * (BETWEEN >> 20), "idle card-step pool backing detached (VICTORY_CARD_STEPS_IDLE_TRIM)");
    }
}

/// Since the last frame-rate line: fills and copies done on the card, their
/// bytes, and submissions that waited instead, refused by a check.
static DONE: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Every reason [`plan`], [`holder`], [`take_steps`] and [`Host::card_steps`]
/// give for leaving a submission to the wait, in the words they return them
/// in. Each refusal is counted under its own place here, so the periodic
/// line says what keeps the card from taking the steps (a test keeps this
/// list and the places that refuse in step). The last place of [`WHY`] is
/// for a reason that is not listed.
const REASONS: [&str; 20] = [
    "a buffer copy (VICTORY_CARD_STEPS=2 does it on the card)",
    "a fill of memory the card cannot be given the bytes of",
    "a step of ours runs",
    "a texture reads it",
    "a copy onto itself",
    "too many steps depend on it",
    BEHIND_PLACED,
    "a texture or expanded vertices read what it writes",
    "a fill of memory the card cannot be given the bytes of reads what it writes",
    "a read-back or a value behind a flight is written there",
    "flights write it through two host copies",
    "no host copy of it",
    "no host copy holds all of it",
    "a copy done on the card is read through another host copy",
    "nothing to read",
    "too much at once",
    "not all of what it reads is mapped",
    "another host copy of what it writes is read",
    "not all of what it writes is mapped",
    "no host list or buffer for it",
];

/// Since the last frame-rate line: submissions refused, by [`REASONS`]' place
/// (a fixed table, so the counting is bounded), and the last place for a
/// reason that is not in it. Counted in release, beside `DONE[3]`.
static WHY: [std::sync::atomic::AtomicU64; REASONS.len() + 1] = [const { std::sync::atomic::AtomicU64::new(0) }; REASONS.len() + 1];

/// Counts one refusal for `why`.
fn count_refusal(why: &str) {
    #[cfg(feature = "ab")]
    let why = match why {
        PLACED_SAME_LIST | PLACED_LATER_LIST => BEHIND_PLACED,
        _ => why,
    };
    let at = REASONS.iter().position(|r| *r == why).unwrap_or(REASONS.len());
    WHY[at].fetch_add(1, Ordering::Relaxed);
}

/// The detailed placed-copy refusal carried to the flight wait's timing
/// line. An unordered plan can refuse without a step behind the copy.
#[cfg(feature = "ab")]
fn placed_wait_reason(behind: Option<(usize, usize)>, steps: &[(usize, usize)]) -> &'static str {
    match behind {
        Some((copy, dependent)) if steps[copy].0 == steps[dependent].0 => PLACED_SAME_LIST,
        Some(_) => PLACED_LATER_LIST,
        None => BEHIND_PLACED,
    }
}

/// What [`Host::card_steps`] took off a submission: the list that does it,
/// for the submission to run first, and the steps the CPU leaves out (their
/// list by address, their place in it).
pub(super) struct Taken {
    own: Own,
    steps: std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
    /// The lists (by address) that `steps` name, sorted and once each: a list
    /// not among them has no step taken, so `takes` need not look it up.
    lists: Vec<usize>,
    copied: Vec<(Arc<Shadow>, usize, usize)>,
}

impl Taken {
    pub(super) fn list(&self) -> &HostList {
        &self.own.list
    }

    /// Whether some step of `list` may be done by this (`false`: none is, and
    /// `takes` of any of its steps is `false` too). One compare for a list
    /// where `takes` is a table lookup for each of its steps (13,000 copies
    /// and fills a frame, of which a few hundred are taken).
    pub(super) fn has_list(&self, list: &HostList) -> bool {
        self.lists.binary_search(&(std::ptr::from_ref(list) as usize)).is_ok()
    }

    /// Whether step `i` of `list` is done by this.
    pub(super) fn takes(&self, list: &HostList, i: usize) -> bool {
        self.steps.contains(&(std::ptr::from_ref(list) as usize, i))
    }

    fn copied(&self) -> impl Iterator<Item = Writer> {
        self.copied.iter().map(|(shadow, from, to)| Writer {
            shadow: Some(shadow.clone()),
            from: *from,
            to: *to,
            copy: true,
        })
    }

    /// Whether this does a copy whose destination is title memory (the
    /// ranges [`Taken::copied`] names): what a landing is then owed.
    pub(super) fn writes_copies(&self) -> bool {
        !self.copied.is_empty()
    }

    /// The submission has run and landed: the list and its buffer are free.
    pub(super) fn landed(mut self) {
        // The host copies its steps held go; its commands stay until the
        // next use resets it.
        drop(std::mem::take(&mut *self.own.list.deferred()));
        // `VICTORY_RESET_AT_LAND` (off by default; live with `VICTORY_AB`): the
        // reset of the list (its command allocator and the list, 1 % of the
        // submitting thread in `own_list` in p5-1129-1709) is done here, where
        // the submission has run and landed (the thread that lands it), not by
        // the next submission that takes the list. The same reset, at a point
        // where nothing runs the list any more; `reset_done` tells `own_list`.
        if crate::toggled_off!("VICTORY_RESET_AT_LAND") {
            self.own.list.reset();
            self.own.reset_done = true;
        }
        return_own(self.own);
    }
}

/// A writer of title memory that is neither in the air nor a title's: in an
/// earlier part of the group being prepared. The host copy it writes through
/// (none: it is not written through one the plan can name), from, to.
pub(super) type Behind = (Option<Arc<Shadow>>, usize, usize);

/// `VICTORY_JOIN_READS` (off by default; live with `VICTORY_AB`; only with
/// `VICTORY_CARD_STEPS` and the relay's second stage): a part of a group of
/// submissions (`VICTORY_JOIN_PARTS`) whose only reads of what the parts
/// before it write are fills joins the group, and the card does those fills.
///
/// Why: 9.8 of 13.3 groups a frame ended because the next part read what the
/// parts before it write (run of 29/11), and each group has a fixed cost
/// (the write watch asked, the stale pass under flights, hand-overs to the
/// wide threads, a plan of card steps, the copies sent): some 1.8 ms.
///
/// What is done: the fills read host copies on the card, where the bytes
/// shaders write are. For flights the fills are done by a list of ours in
/// front of the whole submission, behind every flight ([`stage`]). In a group
/// the bytes are written by lists of the group itself, so a list of ours goes
/// in front of that part's lists, behind those of the parts before it, as the
/// first list of the part's call (its buffers start in the common state, as
/// [`record`] needs). Everything [`Host::take_steps`] checks for flights it
/// checks here for the writers in the group ([`Behind`], by their host copy:
/// the declared writes of the lists before; their bottom-of-pipe writes,
/// read-backs and the destinations of title buffer copies and copies at
/// their place, which the plan cannot name a host copy for and so refuses
/// when a fill reads them), and a part for which any check refuses is not
/// joined: the group is cut in front of it ([`Host::group_reads`]) and the
/// part is prepared as the first of the next group, where the lists before
/// it are flights and the old path does what it does.
///
/// Fills only, because a part that is joined never has a title buffer copy
/// or a step of ours that runs (`joinable`), and the other reads (a texture,
/// a plane, vertices expanded) cannot be done on the card at all. The group
/// is cut too where a list before the part runs a step of ours (the title's
/// memory may have changed under what the card holds).
///
/// Not seen: bytes written through views picked by index, which are known
/// for the group as a whole only when it is declared (`crate::picked`).
/// Flights know them, the lists of a group do not yet; a fill that reads such
/// bytes is not asked for here, as a group has always left it to the CPU.
///
/// With it unset a group is formed as before and nothing here runs, except
/// in builds with `ab`, where a group formed while it was on is still looked
/// at when it has been flipped off before the group is prepared.
pub(super) fn in_group() -> bool {
    crate::toggled_off!("VICTORY_JOIN_READS") && stage() > 0 && relay_exact()
}

/// Whether [`Host::group_reads`] looks at a group (see [`in_group`]).
pub(super) fn group_checked() -> bool {
    cfg!(feature = "ab") || in_group()
}

/// A part of a group whose fills are done on the card in front of its lists.
pub(super) struct GroupPart {
    /// Where its lists begin and end among the group's lists.
    pub(super) first: usize,
    end: usize,
    /// What may be written when its steps are prepared: flights, and the
    /// parts before it.
    written: Vec<(usize, usize)>,
    before: Vec<Behind>,
}

impl GroupPart {
    /// Whether the list at `i` among the group's is one of its part's.
    pub(super) fn contains(&self, i: usize) -> bool {
        (self.first..self.end).contains(&i)
    }
}

/// Since the last frame-rate line: parts of groups prepared with a list of
/// ours in front of them, and (third) groups cut in front of a part that
/// could not be.
static GROUPED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// What `runs` write that [`Behind`] names, and the ranges their texture
/// read-backs write.
fn behind_writers(runs: &[&HostList]) -> (Vec<Behind>, Vec<(usize, usize)>) {
    let mut out: Vec<Behind> = Vec::new();
    let mut textures = Vec::new();
    for (shadow, ranges) in declared_writes(runs) {
        out.extend(ranges.into_iter().map(|(from, to)| (Some(shadow.clone()), from, to)));
    }
    for list in runs {
        let d = list.deferred();
        out.extend(d.writes.iter().map(|&(at, _, bytes)| (None, at, at + bytes)));
        out.extend(d.backs.iter().map(|&(_, at, rows)| {
            let (from, to) = rows.range(at);
            (None, from, to)
        }));
        textures.extend(d.texture_backs.iter().map(crate::texback::Back::range));
        for step in &d.copies {
            match step {
                &Step::Copy(dst, _, len) => out.push((None, dst, dst + len)),
                Step::Placed(p) => out.push((None, p.dst, p.dst + p.len)),
                _ => {}
            }
        }
    }
    out.extend(textures.iter().map(|&(from, to)| (None, from, to)));
    (out, textures)
}

impl Host {
    /// A group of submissions' parts (`parts`: where each after the first
    /// begins among `runs`) joined under [`in_group`]: for each part that
    /// reads, with fills only, what the parts before it write, decides
    /// whether the card can do them in front of it (all the checks of
    /// [`Host::take_steps`], made in the end without making anything) and if
    /// so gives what it needs; if not, `Err` with the place in `runs` where
    /// the group is to be cut (in front of the part).
    ///
    /// Under the submission lock, before anything of the submission is done:
    /// a cut sends what is in front of it as it is.
    pub(super) fn group_reads(&self, runs: &[&HostList], parts: &[usize]) -> Result<Vec<GroupPart>, usize> {
        let mut found = Vec::new();
        let mut joined: Vec<(usize, usize)> = Vec::new();
        let mut ran = false;
        let starts: Vec<usize> = std::iter::once(0).chain(parts.iter().copied()).collect();
        for k in 1..starts.len() {
            let (from, start) = (starts[k - 1], starts[k]);
            let end = starts.get(k + 1).copied().unwrap_or(runs.len());
            let ahead = &runs[from..start];
            join_ranges(&mut joined, ahead.iter().flat_map(|l| l.written_ranges()));
            ran |= ahead.iter().any(|l| runs_a_step(l));
            let part = &runs[start..end];
            if blocked_by(&joined, part, false).is_none() {
                continue;
            }
            let cut = |why: &'static str| {
                GROUPED[2].fetch_add(1, Ordering::Relaxed);
                count_refusal(why);
                start
            };
            if stage() == 0 || !relay_exact() || ran || blocked_by_in(&joined, part, false, true).is_some() {
                return Err(cut("a part reads what the parts before it write"));
            }
            let (mut written, copies) = {
                let line = line();
                (line.written().to_vec(), copies(&line))
            };
            if copied_read(&copies, part) {
                return Err(cut("a copy done on the card is read through another host copy"));
            }
            let (before, textures) = behind_writers(&runs[..start]);
            join_ranges(&mut written, joined.iter().copied().chain(textures));
            let mut took = false;
            let mut dry = send_thread::Later::new(false);
            self.take_steps(&written, part, &before, std::time::Instant::now(), &mut dry, Some(&mut took)).map_err(cut)?;
            if !took {
                return Err(cut("nothing to read"));
            }
            found.push(GroupPart { first: start, end, written, before });
        }
        Ok(found)
    }

    /// What [`Host::group_reads`] found, made: the lists of ours that do the
    /// fills, by where the part's lists begin. Under the submission lock,
    /// right after the decision (a refusal now is the state having changed
    /// under it, and is said).
    pub(super) fn group_steps(&self, runs: &[&HostList], found: &[GroupPart], later: &mut send_thread::Later) -> Vec<(usize, Taken)> {
        let mut out = Vec::new();
        for g in found {
            match self.take_steps(&g.written, &runs[g.first..g.end], &g.before, std::time::Instant::now(), later, None) {
                Ok(Some(taken)) => {
                    GROUPED[0].fetch_add(1, Ordering::Relaxed);
                    out.push((g.first, taken));
                }
                other => {
                    count_refusal(other.err().unwrap_or("nothing to read"));
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            id = "E-GPU-HOST-CARD-STEPS-JOIN-READS-CHANGED",
                            "a part of a group had its fills decided for the card and the plan then refused: they are read on the CPU (VICTORY_JOIN_READS)"
                        )
                    });
                }
            }
        }
        out
    }
}

impl Host {
    /// With flights in the air: if what keeps `runs` from being prepared
    /// now is reads of title memory that can all be done on the card
    /// ([`stage`]), the list that does them. `None` if nothing is in the
    /// way or the old wait is due. Under the submission lock.
    pub(super) fn card_steps(&self, runs: &[&HostList], later: &mut send_thread::Later) -> Option<Taken> {
        if stage() == 0 || !relay_exact() {
            return None;
        }
        let clock = std::time::Instant::now();
        let (written, copies) = {
            let line = line();
            if line.written().is_empty() {
                return None;
            }
            (line.written().to_vec(), copies(&line))
        };
        let blocked = blocked_by(&written, runs, false);
        let clock = card_part(super::CardPart::StepsInAir, clock);
        blocked?;
        let taken = if copied_read(&copies, runs) {
            Err("a copy done on the card is read through another host copy")
        } else {
            let began = std::time::Instant::now();
            let taken = self.take_steps(&written, runs, &[], clock, later, None);
            if fill_batch() && matches!(taken, Ok(Some(_))) {
                BATCH[5].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
                BATCH[6].fetch_add(1, Ordering::Relaxed);
            }
            taken
        };
        match taken {
            Ok(taken) => taken,
            Err(why) => {
                DONE[3].fetch_add(1, Ordering::Relaxed);
                count_refusal(why);
                #[cfg(feature = "ab")]
                refused(why);
                let _ = why;
                None
            }
        }
    }

    /// With `later` behind (`VICTORY_RECORD_BEHIND`) the commands of the
    /// steps' list, its close and the constant slots of the fills are queued
    /// for the send thread, which does them at the start of the job that
    /// sends this list. They only use what is decided here: nothing on the
    /// submitting thread reads the list or the slots again before the job
    /// ran (the list is sent, not read; the slots are read by the card, by
    /// lists that execute after this work in the same job).
    ///
    /// `before`: writers of title memory that are not in the air but in the
    /// parts before `runs` in the same group ([`Host::group_reads`]), as
    /// the host copy they write it through (none: no host copy holds them)
    /// and their place. `dry`: only decide, down to the last check that can
    /// refuse, and leave no list, no slot and no work behind; set when the
    /// answer is that steps are taken.
    fn take_steps(
        &self,
        written: &[(usize, usize)],
        runs: &[&HostList],
        before: &[Behind],
        clock: std::time::Instant,
        later: &mut send_thread::Later,
        dry: Option<&mut bool>,
    ) -> Result<Option<Taken>, &'static str> {
        let mut spent = crate::timeline::span("steps on the card: chosen");
        // (`VICTORY_STEPS_SPLIT_REFRESH`: the refreshes of host copies are
        // kept apart from the steps; `VICTORY_STEPS_INDEX`: the searches below
        // go through sorted ranges. Both read once here, so a flip in the
        // middle of a submission changes nothing in it.)
        let split = split_refreshes();
        let by_search = indexed();
        let joined = join_reads();
        // VICTORY_STEPS_APART_LAZY=1 defers the split refresh walk until a
        // selected copy needs its aliases. Off by default; live with VICTORY_AB.
        let lazy = crate::asked_for!("VICTORY_STEPS_APART_LAZY");
        let mut apart = (split && !lazy).then(Vec::new);
        let (does, steps, mut tos) = if lazy {
            collect_does(written, runs, true, split, None)
        } else {
            does_of(written, runs, true, apart.as_mut())
        };
        let clock = card_part(super::CardPart::StepsCollect, clock);
        let mut behind = None;
        let chosen = plan(&does, stage(), placed_order(), &mut behind);
        let clock = card_part(super::CardPart::StepsPlan, clock);
        // VICTORY_PLACED_WAIT_CENSUS=1 splits the measured flight waits by
        // whether cutting between lists can address the dependency.
        #[cfg(feature = "ab")]
        let chosen = chosen.map_err(|why| {
            if why == BEHIND_PLACED
                && crate::asked_for!("VICTORY_PLACED_WAIT_CENSUS")
                && let Some((p, i)) = behind
            {
                let of = |s: (usize, usize)| runs.iter().find(|l| std::ptr::from_ref::<HostList>(l) as usize == s.0);
                let part = |s: (usize, usize)| runs.iter().position(|l| std::ptr::from_ref::<HostList>(l) as usize == s.0);
                let mut from = None;
                if let Some(list) = of(steps[p])
                    && let Some(Step::Placed(c)) = list.deferred().copies.get(steps[p].1)
                {
                    from = Some((c.reads_cpu(), touches(written, c.src, c.src + c.len)));
                }
                let n = DONE[3].load(Ordering::Relaxed);
                if n.is_multiple_of(16) {
                    let near: Vec<String> = (p.saturating_sub(2)..(i + 2).min(does.len()))
                        .filter(|&k| k <= p + 12 || k + 3 >= i)
                        .map(|k| format!("{k}:{:x?}@{:?}", does[k], part(steps[k])))
                        .collect();
                    tracing::info!(target: "victory_gpu::frames", "placed census: cpu source, source in the air {from:?}; {} lists, copy step {p}, dependent {i}: {}", runs.len(), near.join(" | "));
                }
            }
            if why == BEHIND_PLACED && crate::asked_for!("VICTORY_PLACED_WAIT_CENSUS") {
                placed_wait_reason(behind, &steps)
            } else {
                why
            }
        });
        let chosen = chosen?;
        if chosen.is_empty() {
            return Ok(None);
        }
        spent.next("steps on the card: what holds their bytes");
        let mut writers = {
            let line = line();
            let mut all = writers(line.items());
            all.extend(line.landing().iter().map(|w| Writer {
                shadow: w.shadow.clone(),
                ..*w
            }));
            all.extend(before.iter().map(|(shadow, from, to)| Writer { shadow: shadow.clone(), from: *from, to: *to, copy: false }));
            all
        };
        let mut using = Using::new();
        let Scratch { places, held, room, reads: pulls, ops } = &mut using.0;
        let mut end = 0u64;
        // (Few writers: a walk is quicker than sorting them.)
        let mut writers_at: Option<Held> = None;
        let mut refreshed: Option<Refreshed> = None;
        for &(i, level) in &chosen {
            let Some(((src, _), (dst, _))) = reads_writes(&does[i]) else {
                continue;
            };
            let (Does::Copy { len, .. } | Does::Fill { len, .. }) = does[i] else {
                continue;
            };
            if len == 0 {
                return Err("nothing to read");
            }
            let from = match held.get(&(src, len)) {
                Some(from) => from.clone(),
                None => {
                    let from = match &mut writers_at {
                        Some(at) => at.holder(&writers, src, src + len)?,
                        None if by_search && writers.len() > 64 => writers_at.insert(Held::new(&writers)).holder(&writers, src, src + len)?,
                        None => holder(&writers, src, src + len)?,
                    };
                    held.insert((src, len), from.clone());
                    from
                }
            };
            let key = (Arc::as_ptr(&from) as usize, src, len, level);
            let at = match places.get(&key) {
                Some(&at) => at,
                None => {
                    // (Joined: where in the buffer they go is laid out after
                    // the last step, by [`join_layout`]; `at` is the place's
                    // number until then.)
                    if !joined && end + len as u64 > BETWEEN {
                        return Err("too much at once");
                    }
                    if !mapped(src, src + len, room) {
                        return Err("not all of what it reads is mapped");
                    }
                    let at = if joined {
                        pulls.len() as u64
                    } else {
                        let at = end;
                        end = (end + len as u64).next_multiple_of(256);
                        at
                    };
                    places.insert(key, at);
                    pulls.push(Read {
                        from: from.clone(),
                        src,
                        len,
                        level,
                        at,
                    });
                    at
                }
            };
            let to = match does[i] {
                Does::Copy { .. } => {
                    let to = match &mut writers_at {
                        Some(at) => at.holder(&writers, dst, dst + len)?,
                        None if by_search && writers.len() > 64 => writers_at.insert(Held::new(&writers)).holder(&writers, dst, dst + len)?,
                        None => holder(&writers, dst, dst + len)?,
                    };
                    let copy = Arc::as_ptr(&to) as usize;
                    let refreshed_over = if by_search {
                        refreshed
                            .get_or_insert_with(|| {
                                if split {
                                    Refreshed::new(apart.get_or_insert_with(|| apart_refreshes(runs)).iter().copied())
                                } else {
                                    Refreshed::new(does.iter().filter_map(|d| match *d {
                                        Does::Refresh { shadow, from, to } => Some((shadow, from, to)),
                                        _ => None,
                                    }))
                                }
                            })
                            .elsewhere(copy, dst, dst + len)
                    } else if split {
                        elsewhere_in(apart.get_or_insert_with(|| apart_refreshes(runs)), copy, dst, dst + len)
                    } else {
                        elsewhere(&does, copy, dst, dst + len)
                    };
                    if refreshed_over {
                        return Err("another host copy of what it writes is read");
                    }
                    if !mapped(dst, dst + len, room) {
                        return Err("not all of what it writes is mapped");
                    }
                    // What the steps behind it read of it is in that host
                    // copy, or nowhere.
                    writers.push(Writer {
                        shadow: Some(to.clone()),
                        from: dst,
                        to: dst + len,
                        copy: true,
                    });
                    held.clear();
                    To::Copy(to, dst)
                }
                _ => match tos[i].take() {
                    Some(FillTo::Slot(heap, index)) => To::Slot(heap, index),
                    Some(FillTo::Buffer(buffer)) => To::Buffer(buffer),
                    // (`does_of` gives a view's slot.)
                    Some(FillTo::View(_)) | None => continue,
                },
            };
            ops.push(Op {
                from: (from, src),
                len,
                at,
                level,
                to,
            });
        }
        if joined {
            // (`end` is read only by the diagnostics line.)
            let laid = join_layout(pulls, ops)?;
            #[cfg(feature = "diagnostics")]
            {
                end = laid;
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = laid;
        }
        if let Some(dry) = dry {
            // (Nothing below can refuse but the list's own making.)
            *dry = true;
            return Ok(None);
        }
        spent.next("steps on the card: the list");
        let clock = card_part(super::CardPart::StepsHolders, clock);
        let Some(mut own) = self.own_list() else {
            return Err("no host list or buffer for it");
        };
        let clock = card_part(super::CardPart::StepsListTake, clock);
        // First every refresh, then the writes: the bytes compared with are
        // the title's. (One step for each host copy, over all that is read of
        // it: a flush brings a copy up to date from the first range asked for
        // to the last, whatever the steps.)
        let mut spans: ByCopy<(Arc<Shadow>, usize, usize)> = ByCopy::default();
        for op in ops.iter() {
            let to = match &op.to {
                To::Copy(to, dst) => Some((to, *dst)),
                _ => None,
            };
            for (shadow, at) in std::iter::once((&op.from.0, op.from.1)).chain(to) {
                let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| (shadow.clone(), at, at + op.len));
                (span.1, span.2) = (span.1.min(at), span.2.max(at + op.len));
            }
        }
        for (shadow, from, to) in spans.into_values() {
            shadow.refresh(&own.list, from as u64, (to - from) as u64);
        }
        let clock = card_part(super::CardPart::StepsListRefreshes, clock);
        let mut copied = Vec::new();
        for op in ops.iter() {
            if let To::Copy(to, dst) = &op.to {
                #[cfg(feature = "diagnostics")]
                crate::origin::copied_to(*dst, op.len);
                to.gpu_writes(&own.list, *dst as u64, op.len as u64);
                copied.push((to.clone(), *dst, *dst + op.len));
                if crate::marks::check()
                    && let Some(span) = to.card_span(*dst, *dst + op.len)
                {
                    crate::marks::ours(to, span);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        own.list.note_op(|| format!("{} copies of title memory done on the card, {end} bytes (VICTORY_CARD_STEPS)", ops.len()));
        let levels = ops.iter().map(|op| op.level).max().unwrap_or(0);
        // With `VICTORY_CARD_GATHER` the reads and writes of a level that
        // share a buffer go as the table of one dispatch ([`gather`]); the
        // table has room for every read and write of the submission. Without
        // the pass or the table the level is recorded as copies, as before.
        let mut table = None;
        let mut with = None;
        if gathering()
            && let Some(pass) = gather::pass(self)
        {
            table = gather::Table::made(self, own.table.take(), pulls.len() + ops.len());
            with = table.as_mut().map(|table| gather::With { pass, table, min: gather::min_entries() });
        }
        // Recorded by the send thread (`VICTORY_RECORD_BEHIND`) unless the
        // gather pass does it, which keeps its table in this thread's hands.
        let behind = later.is_behind() && !gathering();
        // Per level, the reads and writes with their buffers held (the work
        // outlives the borrows of this function).
        type Spec = (ID3D12Resource, u64, u64, u64);
        let mut queued: Vec<(Vec<Spec>, Vec<Spec>)> = Vec::new();
        for level in 0..=levels {
            let mut reads = Vec::new();
            let mut writes = Vec::new();
            // (Each place once.)
            for pull in pulls.iter().filter(|p| p.level == level) {
                reads.push((&pull.from.buffer, pull.from.offset(pull.src as u64), pull.at, pull.len as u64));
            }
            for op in ops.iter().filter(|op| op.level == level) {
                let len = op.len as u64;
                match &op.to {
                    To::Copy(to, dst) => writes.push((&to.buffer, to.offset(*dst as u64), op.at, len)),
                    To::Buffer(buffer) => writes.push((buffer, 0, op.at, len)),
                    To::Slot(..) => {}
                }
            }
            if fill_batch() {
                reads = batched(reads, true, (0, 1));
                writes = batched(writes, false, (2, 3));
            }
            if behind {
                let owned = |all: Vec<(&ID3D12Resource, u64, u64, u64)>| -> Vec<Spec> {
                    all.into_iter().map(|(buffer, a, b, c)| (buffer.clone(), a, b, c)).collect()
                };
                queued.push((owned(reads), owned(writes)));
                continue;
            }
            match with.as_mut() {
                Some(with) => gather::record(level == 0, &own.list.list, &own.between, &reads, &writes, with),
                None => record(level == 0, &own.list.list, &own.between, &reads, &writes),
            }
        }
        own.table = table;
        let clock = card_part(super::CardPart::StepsListCopies, clock);
        if behind {
            // What `close` also does (steps' summary and the like) stays
            // here, where the submission reads it next; the list holds no
            // draws, so none of those records a command. The commands and
            // the D3D12 close are the send thread's, in this order.
            own.list.close_bookkeeping();
            let (pooled, between) = (own.list.list.pooled(), own.between.clone());
            later.then(self, move |_| {
                for (level, (reads, writes)) in queued.iter().enumerate() {
                    let reads: Vec<_> = reads.iter().map(|(b, a, c, d)| (b, *a, *c, *d)).collect();
                    let writes: Vec<_> = writes.iter().map(|(b, a, c, d)| (b, *a, *c, *d)).collect();
                    record(level == 0, pooled.begin(), &between, &reads, &writes);
                }
                if let Err(e) = pooled.close() {
                    fail(format_args!("a host command list did not close ({e}): a command recorded into it was invalid"));
                }
            });
        } else {
            own.list.close();
        }
        let clock = card_part(super::CardPart::StepsListClose, clock);
        // SAFETY: a live buffer.
        let gpu = unsafe { own.between.GetGPUVirtualAddress() };
        spent.next("steps on the card: the slots");
        // (11,000 slots a frame in a street, two descriptors each: on
        // several threads, a slot always on the same one, in the steps'
        // order.)
        let parts = if ops.len() < 256 { 1 } else { 8 };
        let batch = slots_batched();
        let ops = &*ops;
        if behind {
            // The slots are written at the start of the job, before the
            // lists that read them go to the queue, and by the same
            // partition. Nothing on this thread reads them before that: the
            // heaps' records and `make_waiting` work on other slots, and a
            // dynamic slot is given back only when its flight has landed.
            let slots: Vec<(usize, u32, u64, u32)> = ops
                .iter()
                .filter_map(|op| match &op.to {
                    To::Slot(heap, index) => Some((*heap, *index, gpu + op.at, op.len as u32)),
                    _ => None,
                })
                .collect();
            if !slots.is_empty() {
                let between = own.between.clone();
                later.then(self, move |_| {
                    crate::land::each_under(parts, &|part| {
                        let mine: Vec<_> = slots.iter().copied().filter(|s| s.1 as usize / 4 % parts == part).collect();
                        if batch {
                            crate::descriptor::constant_slots(&between, &mine);
                        } else {
                            for (heap, index, at, len) in mine {
                                crate::descriptor::constant_slot(heap, index, &between, at, len);
                            }
                        }
                    });
                });
            }
        } else {
            crate::land::each_under(parts, &|part| {
                let mut mine = Vec::new();
                for op in ops {
                    if let To::Slot(heap, index) = &op.to
                        && *index as usize / 4 % parts == part
                    {
                        if batch {
                            mine.push((*heap, *index, gpu + op.at, op.len as u32));
                        } else {
                            // (A heap that is gone: nothing can read the slot.)
                            crate::descriptor::constant_slot(*heap, *index, &own.between, gpu + op.at, op.len as u32);
                        }
                    }
                }
                if batch {
                    crate::descriptor::constant_slots(&own.between, &mine);
                }
            });
        }
        let copies = ops.iter().filter(|op| matches!(op.to, To::Copy(..))).count();
        DONE[0].fetch_add((ops.len() - copies) as u64, Ordering::Relaxed);
        DONE[1].fetch_add(copies as u64, Ordering::Relaxed);
        DONE[2].fetch_add(ops.iter().map(|op| op.len as u64).sum(), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        noted(ops);
        card_part(super::CardPart::StepsSlots, clock);
        spent.end();
        let steps: std::collections::HashSet<_, _> = chosen.iter().map(|&(i, _)| steps[i]).collect();
        let mut lists: Vec<usize> = steps.iter().map(|&(list, _)| list).collect();
        lists.sort_unstable();
        lists.dedup();
        Ok(Some(Taken { own, steps, lists, copied }))
    }

    /// A list of ours open for recording, and its buffer.
    fn own_list(&self) -> Option<Own> {
        let pooled = lock(&POOL).take();
        if let Some(mut own) = pooled {
            if !std::mem::take(&mut own.reset_done) {
                own.list.reset();
            }
            return Some(own);
        }
        let between = self.uav_buffer(BETWEEN)?;
        name(&between, || "copies of title memory on the card".into());
        let list = self.new_list().ok()?;
        Some(Own { list, between, table: None, reset_done: false })
    }
}

/// Diagnostics: the copies and fills done on the card since the last
/// frame-rate line, by bytes, host copy read and host copy written (start
/// and length; zeros for a fill): how many, and the last title addresses.
#[cfg(feature = "diagnostics")]
type Noted = std::collections::HashMap<(usize, (u64, u64), (u64, u64)), (u64, usize, usize)>;
#[cfg(feature = "diagnostics")]
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn noted(ops: &[Op]) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Default::default);
    for op in ops {
        let (to, dst) = match &op.to {
            To::Copy(to, dst) => (to.span(), *dst),
            To::Slot(..) | To::Buffer(_) => ((0, 0), 0),
        };
        let e = noted.entry((op.len, op.from.0.span(), to)).or_default();
        *e = (e.0 + 1, op.from.1, dst);
    }
}

/// For the frame-rate line.
pub(super) fn log(frames: f64) {
    if crate::port_cbv::card_on() {
        let v = views_taken().map(|n| n as f64 / frames);
        tracing::info!(
            "constant buffers read in host copies in the card's memory per frame (VICTORY_PORT_CBV_CARD): {:.0}; filled after all:              {:.0} for a copy or a step of the submission, {:.0} for its shaders' writes, {:.0} for flights' writes elsewhere",
            v[0],
            v[1],
            v[2],
            v[3],
        );
    }
    if stage() == 0 {
        return;
    }
    kept_log(frames);
    let d: Vec<f64> = DONE.iter().map(|d| d.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "steps done on the card instead of waiting for flights, per frame (VICTORY_CARD_STEPS={}): {:.2} fills, {:.2} buffer \
         copies, {:.1} KB; {:.2} submissions refused and waited",
        stage(),
        d[0],
        d[1],
        d[2] / 1024.0,
        d[3],
    );
    if group_checked() {
        let g: Vec<f64> = GROUPED.iter().map(|g| g.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        if g.iter().any(|&n| n > 0.0) {
            tracing::info!(
                "parts of groups with a list of ours in front of them, per frame (VICTORY_JOIN_READS): {:.2} made, {:.2} groups cut in front of a part that the card could not do the fills of",
                g[0],
                g[2],
            );
        }
    }
    if fill_batch() {
        let b: Vec<f64> = BATCH.iter().map(|b| b.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "fills batched per frame (VICTORY_FILL_BATCH): reads {:.0} -> {:.0}, writes {:.0} -> {:.0}; {:.2} ms coalescing, \
             {:.2} ms in the steps' planning and list over {:.2} submissions",
            b[0],
            b[1],
            b[2],
            b[3],
            b[4] / 1e6,
            b[5] / 1e6,
            b[6],
        );
    }
    if gathering() {
        let g: Vec<f64> = gather::STATS.iter().map(|g| g.swap(0, Ordering::Relaxed) as f64 / frames).collect();
        tracing::info!(
            "copies of the card's steps gathered, per frame (VICTORY_CARD_GATHER, at least {} entries): {:.1} dispatches \
             copied {:.0} entries; {:.0} entries of groups left as copies",
            gather::min_entries(),
            g[0],
            g[1],
            g[2],
        );
    }
    // The refusals by reason, most often first (release too): what keeps
    // the rest of the steps from being done on the card.
    let mut why: Vec<(f64, &str)> = WHY
        .iter()
        .enumerate()
        .map(|(i, n)| (n.swap(0, Ordering::Relaxed) as f64 / frames, REASONS.get(i).copied().unwrap_or("another reason")))
        .filter(|(n, _)| *n > 0.0)
        .collect();
    why.sort_by(|a, b| b.0.total_cmp(&a.0));
    if !why.is_empty() {
        let said: Vec<String> = why.iter().take(6).map(|(n, r)| format!("{n:.2} {r}")).collect();
        tracing::info!(id = "E-GPU-HOST-CARD-STEPS-SUBMISSIONS-REFUSED-CARD-S", "submissions refused by the card's steps, per frame, by reason: {}", said.join("; "));
    }
    #[cfg(feature = "diagnostics")]
    {
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut noted: Vec<_> = noted.into_iter().collect();
        noted.sort_unstable_by_key(|(_, e)| std::cmp::Reverse(e.0));
        for ((len, from, to), (n, src, dst)) in noted.into_iter().take(5) {
            let n = n as f64 / frames;
            if to.1 == 0 {
                tracing::info!("done on the card, per frame: {n:.2} fills of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x})", from.0, from.1);
            } else {
                tracing::info!(
                    "done on the card, per frame: {n:.2} copies of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x}) \
                     to that of {:#x}+{:#x} (last {dst:#x})",
                    from.0,
                    from.1,
                    to.0,
                    to.1
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// Reads that touch in the buffer and in `between` are one, in whatever
    /// order they were asked; those with a gap on either side are not.
    #[test]
    fn reads_that_touch_are_one_read() {
        let key = |b: &usize| *b;
        let specs = [(1usize, 512, 512, 256), (1, 0, 0, 256), (1, 256, 256, 256), (1, 1024, 768, 256), (2, 768, 1024, 256)];
        let out = super::coalesced(&specs, key, true);
        assert_eq!(out, vec![(1, 0, 0, 768), (1, 1024, 768, 256), (2, 768, 1024, 256)]);
    }

    /// Writes are joined only with the one before: a later write over an
    /// earlier is not moved, and different buffers are not mixed.
    #[test]
    fn writes_join_neighbours_only() {
        let key = |b: &usize| *b;
        let specs = [(1usize, 0, 0, 16), (1, 16, 16, 16), (2, 32, 32, 16), (1, 0, 48, 16), (1, 16, 64, 8)];
        let out = super::coalesced(&specs, key, false);
        assert_eq!(out, vec![(1, 0, 0, 32), (2, 32, 32, 16), (1, 0, 48, 24)]);
        // Same bytes where it matters: the total is what was asked for.
        assert_eq!(out.iter().map(|s| s.3).sum::<u64>(), specs.iter().map(|s| s.3).sum::<u64>());
        assert!(super::coalesced::<usize>(&[], key, true).is_empty());
    }

    use super::*;

    fn copy(dst: usize, src: usize, len: usize, asked: bool) -> Does {
        Does::Copy { dst, src, len, asked }
    }

    /// Only refreshes come out, in order, once each.
    #[test]
    fn refresh_list_is_sorted_and_deduplicated() {
        let does = vec![
            Does::Refresh { shadow: 9, from: 10, to: 20 },
            copy(1, 2, 3, false),
            Does::Refresh { shadow: 3, from: 50, to: 60 },
            fill(5, 6, true),
            Does::Run,
            Does::Refresh { shadow: 9, from: 10, to: 20 },
            Does::Refresh { shadow: 3, from: 0, to: 5 },
        ];
        assert_eq!(refreshes_of(does), vec![(3, 0, 5), (3, 50, 60), (9, 10, 20)]);
        assert!(refreshes_of(vec![Does::Run, copy(1, 2, 3, true)]).is_empty());
    }

    fn fill(src: usize, len: usize, asked: bool) -> Does {
        Does::Fill { src, len, asked, to: true }
    }

    fn stuck(src: usize, len: usize) -> Does {
        Does::Fill { src, len, asked: false, to: false }
    }

    /// What is done on the card, as (place, level), in stage 2.
    fn planned(does: &[Does]) -> Vec<(usize, u32)> {
        plan(does, 2, true, &mut None).unwrap()
    }

    /// A constant buffer is read in its host copy only when nothing of the
    /// submission or in the air writes its bytes through another way; the
    /// bytes next to it do not count.
    #[test]
    fn a_constant_buffer_written_in_the_submission_is_filled() {
        let (mine, theirs, air) = ([(100, 200)], [(300, 400)], [(500, 600)]);
        let why = |ran, other, from, to| filled_why(ran, [&mine, &theirs, &air], || other, from, to);
        assert_eq!(why(false, true, 0, 100), 0);
        assert_eq!(why(false, true, 200, 300), 0);
        assert_eq!(why(false, true, 400, 500), 0);
        assert_eq!(why(true, true, 0, 100), 1);
        assert_eq!(why(false, true, 150, 160), 1);
        assert_eq!(why(false, true, 50, 101), 1);
        assert_eq!(why(false, true, 399, 450), 2);
        assert_eq!(why(false, true, 550, 700), 3);
        assert_eq!(why(false, false, 550, 700), 0);
    }

    /// The player's run sets nothing for it: the submission is cut behind a
    /// copy at its place unless `VICTORY_PLACED_ORDER=0` says not.
    #[test]
    fn a_copy_at_its_place_cuts_the_submission_unless_switched_off() {
        use std::ffi::OsStr;
        assert!(placed_order_from(None));
        assert!(placed_order_from(Some(OsStr::new("1"))));
        assert!(!placed_order_from(Some(OsStr::new("0"))));
    }

    /// Only what is asked for is taken, all of it, and a step that stands
    /// in none of their ways stays where it is.
    /// Every reason this file refuses with has a place in [`REASONS`], and
    /// a refusal is counted at it, or in the last place if it is unknown.
    #[test]
    fn refusals_are_counted_by_reason() {
        let source = include_str!("card_steps.rs");
        let code = source.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
        let mut found = 0;
        for key in ["Err(\"", "ok_or(\""] {
            for part in code.split(key).skip(1) {
                let Some(text) = part.split('"').next() else {
                    continue;
                };
                found += 1;
                assert!(REASONS.contains(&text), "not in REASONS: {text}");
            }
        }
        assert!(found >= REASONS.len() - 1, "{found}");
        assert!(REASONS.contains(&BEHIND_PLACED));
        let (first, last) = (WHY[0].load(Ordering::Relaxed), WHY[REASONS.len()].load(Ordering::Relaxed));
        count_refusal(REASONS[0]);
        count_refusal("a reason nobody listed");
        assert!(WHY[0].load(Ordering::Relaxed) > first);
        assert!(WHY[REASONS.len()].load(Ordering::Relaxed) > last);
    }

    /// Runs of readable pages join when they touch, are found by binary
    /// search, and give back the pages an invalidation does not take.
    #[test]
    fn spans_join_cover_and_split() {
        let mut s = Spans::default();
        s.insert(10, 20);
        s.insert(30, 40);
        s.insert(20, 30);
        assert_eq!(s.runs, [(10, 40)]);
        assert!(s.covers(10, 40) && s.covers(15, 16) && s.covers(39, 40));
        assert!(!s.covers(9, 11) && !s.covers(39, 41) && !s.covers(40, 41));
        // Inside the run: it splits in two.
        assert!(s.remove(20, 25));
        assert_eq!(s.runs, [(10, 20), (25, 40)]);
        assert!(!s.covers(15, 30) && s.covers(25, 40));
        // An edge, and a range over a whole run and into the next.
        assert!(s.remove(5, 12));
        assert_eq!(s.runs, [(12, 20), (25, 40)]);
        assert!(s.remove(19, 26));
        assert_eq!(s.runs, [(12, 19), (26, 40)]);
        // Nothing there, nothing empty: the answer is false.
        assert!(!s.remove(19, 26));
        assert!(!s.remove(50, 60));
        assert!(!s.remove(30, 30));
        assert_eq!(s.runs, [(12, 19), (26, 40)]);
        // A new run over several swallows them.
        s.insert(0, 100);
        assert_eq!(s.runs, [(0, 100)]);
        // Overlap at one end only.
        s.insert(90, 120);
        assert_eq!(s.runs, [(0, 120)]);
        s.insert(5, 5);
        assert_eq!(s.runs, [(0, 120)]);
    }

    /// What a lookup has to read is what no run holds.
    #[test]
    fn gaps_are_what_no_run_holds() {
        let mut s = Spans::default();
        assert_eq!(s.gaps(5, 9), [(5, 9)]);
        s.insert(10, 20);
        s.insert(30, 40);
        assert_eq!(s.gaps(0, 50), [(0, 10), (20, 30), (40, 50)]);
        assert_eq!(s.gaps(12, 18), []);
        assert_eq!(s.gaps(15, 35), [(20, 30)]);
        assert_eq!(s.gaps(5, 12), [(5, 10)]);
        assert_eq!(s.gaps(38, 45), [(40, 45)]);
        assert_eq!(s.gaps(20, 30), [(20, 30)]);
    }

    /// Every invalidation moves the generation on, found something or not:
    /// a lookup that read pages before it does not note them after it.
    #[test]
    fn a_removal_moves_the_generation_on() {
        let mut s = Spans::default();
        let before = s.generation;
        s.remove(1, 2);
        assert!(s.generation > before);
        let before = s.generation;
        s.remove(3, 3);
        assert!(s.generation > before);
    }

    /// A table that has too many runs starts again, and still answers.
    #[test]
    fn the_table_is_bounded() {
        let mut s = Spans::default();
        for i in 0..Spans::MAX + 5 {
            s.insert(i * 10, i * 10 + 1);
        }
        assert!(s.runs.len() <= Spans::MAX);
        let last = (Spans::MAX + 4) * 10;
        assert!(s.covers(last, last + 1));
    }

    /// Hit and miss: the first lookup of memory of ours reads its pages and
    /// notes them, the second is answered from the table, an invalidation of
    /// a page in the middle makes only that range read again, and memory
    /// that is not mapped is never noted.
    #[test]
    fn lookups_hit_after_a_miss_and_miss_after_an_invalidation() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        // The table is the process's: this test is the only one that uses it
        // (the switch is not set in the other tests, which call `mapped_plain`).
        let page = PAGE_SIZE;
        // SAFETY: a reservation of our own, six pages, the first four committed.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 6 * page, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(!unsafe { VirtualAlloc(base as _, 4 * page, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        let mut known = HashMap::default();
        let (first, end) = (base / page, base / page + 4);
        let run = |from: usize, to: usize| {
            let s = KEPT.lock().unwrap();
            s.gaps(from, to)
        };
        // Not in the table yet: read, and noted by hand as `mapped_kept` does.
        assert!(run(first, end) == [(first, end)]);
        assert!(mapped_plain(base, base + 4 * page, &mut known));
        KEPT.lock().unwrap().insert(first, end);
        assert!(KEPT.lock().unwrap().covers(first, end));
        // A page that is not committed is not readable, and is not noted.
        let mut known = HashMap::default();
        assert!(!mapped_plain(base + 4 * page, base + 5 * page, &mut known));
        assert_eq!(run(first, end + 1), [(end, end + 1)]);
        // Invalidating one page in the middle: two runs left, three pages read again.
        KEPT.lock().unwrap().remove(first + 1, first + 2);
        assert_eq!(run(first, end), [(first + 1, first + 2)]);
        assert!(KEPT.lock().unwrap().covers(first + 2, end));
        KEPT.lock().unwrap().remove(first, end);
        // SAFETY: ours.
        unsafe { VirtualFree(base as _, 0, MEM_RELEASE) };
    }

    #[test]
    fn steps_apart_from_one_another_are_taken() {
        let does = [
            copy(1000, 5000, 100, false),
            fill(2000, 64, true),
            Does::Refresh { shadow: 1, from: 0, to: 9000 },
            copy(3000, 6000, 100, true),
            fill(1000, 64, false),
            Does::Read { from: 3100, to: 4000, asked: false },
            stuck(3100, 5),
        ];
        assert_eq!(planned(&does), [(1, 0), (3, 0)]);
        // Two fills of the same bytes.
        assert_eq!(plan(&[fill(0, 64, true), fill(32, 64, true)], 1, true, &mut None), Ok(vec![(0, 0), (1, 0)]));
        assert_eq!(plan(&[fill(0, 64, false)], 1, true, &mut None), Ok(vec![]));
        // Ends that touch are apart.
        let does = [
            copy(1000, 5000, 100, true),
            copy(900, 9000, 100, false),
            copy(1100, 9000, 5, false),
            copy(4900, 9000, 100, false),
        ];
        assert_eq!(planned(&does), [(0, 0)]);
    }

    /// What depends on a taken step, or it on it, is taken too, on the level
    /// the order of the steps asks for.
    #[test]
    fn steps_that_depend_on_one_another_are_taken_in_order() {
        let taken = copy(1000, 5000, 100, true);
        // Reads what it writes, behind and ahead of it.
        assert_eq!(planned(&[taken, fill(1099, 64, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[fill(1099, 64, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(7000, 1050, 10, false)]), [(0, 0), (1, 1)]);
        // Writes what it reads, and what it writes.
        assert_eq!(planned(&[copy(5099, 9000, 1, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(5099, 9000, 1, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(999, 9000, 2, false)]), [(0, 0), (1, 1)]);
        // The same list twice.
        assert_eq!(planned(&[taken, taken]), [(0, 0), (1, 1)]);
        // A chain, with steps apart from it in between, and two fills of one
        // copy on one level.
        let does = [
            copy(8000, 7000, 50, false),
            taken,
            copy(2000, 1010, 20, false),
            fill(90_000, 10, false),
            fill(2000, 20, false),
            fill(2010, 20, true),
            copy(1000, 2005, 5, false),
            fill(1000, 100, false),
        ];
        assert_eq!(planned(&does), [(1, 0), (2, 1), (4, 2), (5, 2), (6, 2), (7, 3)]);
        // A fill is in nobody's way.
        assert_eq!(planned(&[taken, fill(5000, 100, false)]), [(0, 0)]);
        // A copy ahead that a taken one only shares its source with.
        assert_eq!(planned(&[copy(7000, 5000, 10, false), taken]), [(1, 0)]);
    }

    /// A copy at its place in a list is in the way of what reads or writes its
    /// bytes behind it, not of what did ahead of it.
    #[test]
    fn copies_at_their_place_stand_in_the_way_of_what_is_behind_them() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        let behind = |does: &[Does]| {
            let mut found = None;
            let refused = plan(does, 2, true, &mut found);
            if found.is_some() {
                assert_eq!(refused, Err(BEHIND_PLACED));
            } else {
                assert!(refused.is_ok());
            }
            assert_eq!(plan(does, 2, false, &mut None).is_err(), !matches!(does, [_, Does::Fill { src: 5000, .. }]));
            found
        };
        assert_eq!(behind(&[fill(2032, 64, true), placed]), None);
        assert_eq!(behind(&[placed, fill(2032, 64, true)]), Some((0, 1)));
        assert_eq!(behind(&[placed, fill(5000, 64, true)]), None);
        assert_eq!(behind(&[fill(2000, 8, true), placed, fill(2000, 8, true)]), Some((1, 2)));
        // One that writes what it copies from, and one that writes over it.
        assert_eq!(behind(&[copy(3000, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(3000, 5000, 8, true)]), Some((0, 1)));
        assert_eq!(behind(&[copy(2060, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(2060, 5000, 8, true)]), Some((0, 1)));
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn placed_waits_distinguish_dependencies_between_lists() {
        let steps = [(10, 0), (10, 1), (20, 0)];
        assert_eq!(placed_wait_reason(Some((0, 1)), &steps), PLACED_SAME_LIST);
        assert_eq!(placed_wait_reason(Some((0, 2)), &steps), PLACED_LATER_LIST);
        assert_eq!(placed_wait_reason(None, &steps), BEHIND_PLACED);
    }

    /// Whatever the steps, done level by level (in a level every read
    /// before every write) they read and leave what they read and leave one
    /// after the other, the CPU's steps ahead of all of them.
    #[test]
    fn levels_do_what_the_order_does() {
        let mut seed = 12345u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let (mut done, mut refused) = (0, 0);
        for _ in 0..4000 {
            let does: Vec<Does> = (0..2 + random(9))
                .map(|_| {
                    let (at, other, len) = (random(60) as usize, random(60) as usize, 1 + random(8) as usize);
                    let asked = random(4) == 0;
                    match random(8) {
                        0..4 => copy(at, other, len, asked),
                        4..6 => fill(at, len, asked),
                        6 => stuck(at, len),
                        _ => Does::Read { from: at, to: at + len, asked: false },
                    }
                })
                .collect();
            let Ok(chosen) = plan(&does, 2, true, &mut None) else {
                refused += 1;
                continue;
            };
            done += 1;
            let start: Vec<u32> = (0..80).collect();
            // One after the other: what each reads, and what is left.
            let mut memory = start.clone();
            let mut wanted = Vec::new();
            for d in &does {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                wanted.push(memory[from..to].to_vec());
                if let Does::Copy { dst, src, len, .. } = *d {
                    memory.copy_within(src..src + len, dst);
                }
            }
            // The CPU's, then the card's.
            let mut cpu = start.clone();
            let taken = |i: usize| chosen.iter().any(|c| c.0 == i);
            for (i, d) in does.iter().enumerate().filter(|&(i, _)| !taken(i)) {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                assert_eq!(cpu[from..to], wanted[i][..], "step {i} of {does:?}");
                if let Does::Copy { dst, src, len, .. } = *d {
                    cpu.copy_within(src..src + len, dst);
                }
            }
            let mut card = cpu.clone();
            for level in 0..=chosen.iter().map(|c| c.1).max().unwrap_or(0) {
                let of: Vec<usize> = chosen.iter().filter(|c| c.1 == level).map(|c| c.0).collect();
                let before = card.clone();
                for i in of {
                    let ((from, to), (dst, _)) = reads_writes(&does[i]).unwrap();
                    assert_eq!(before[from..to], wanted[i][..], "step {i} of {does:?}: {chosen:?}");
                    if matches!(does[i], Does::Copy { .. }) {
                        card[dst..dst + to - from].copy_from_slice(&before[from..to]);
                    }
                }
            }
            assert_eq!(card, memory, "{does:?}: {chosen:?}");
        }
        assert!(done > 500 && refused > 100, "{done} {refused}");
    }

    /// What cannot be done on the card refuses the lot, where it stands in
    /// the way.
    #[test]
    fn steps_in_the_way_are_refused() {
        let taken = copy(1000, 5000, 100, true);
        assert!(plan(&[taken, Does::Run], 2, true, &mut None).is_err());
        // A texture that itself waits for flights; a fill that cannot be
        // taken but waits.
        assert!(plan(&[taken, Does::Read { from: 1, to: 2, asked: true }], 2, true, &mut None).is_err());
        assert!(plan(&[Does::Fill { src: 1, len: 1, asked: true, to: false }], 2, true, &mut None).is_err());
        // Reads on the CPU of what it writes: behind it, not ahead of it.
        for read in [Does::Read { from: 900, to: 1001, asked: false }, stuck(1050, 3)] {
            assert!(plan(&[taken, read], 2, true, &mut None).is_err(), "{read:?} behind");
            assert_eq!(planned(&[read, taken]), [(1, 0)], "{read:?} ahead");
        }
        // Also of what is taken along.
        assert!(plan(&[taken, copy(3000, 1000, 10, false), stuck(3005, 1)], 2, true, &mut None).is_err());
        // Into itself, and copies without stage 2.
        assert!(plan(&[copy(1000, 1050, 100, true)], 2, true, &mut None).is_err());
        assert!(plan(&[taken], 1, true, &mut None).is_err());
        assert!(plan(&[fill(1000, 4, true), copy(1000, 5000, 100, false)], 1, true, &mut None).is_err());
    }

    #[test]
    fn a_refresh_of_another_host_copy_is_seen() {
        let does = [Does::Refresh { shadow: 7, from: 100, to: 200 }];
        assert!(!elsewhere(&does, 7, 100, 200));
        assert!(elsewhere(&does, 8, 199, 300));
        assert!(!elsewhere(&does, 8, 200, 300));
    }

    /// A value written behind a flight, or a read-back, is in no host copy
    /// before it lands.
    #[test]
    fn what_no_host_copy_holds_is_refused() {
        let writers = [Writer { shadow: None, from: 100, to: 108, copy: false }];
        assert!(holder(&writers, 104, 120).is_err());
    }

    #[test]
    fn flight_readbacks_are_not_card_sources() {
        let flight = Flight {
            number: 1, fence: 1, lists: Vec::new(), order: Vec::new(),
            card: None, card_late: None, back: Vec::new(), own: Vec::new(),
            _xess_snapshots: Vec::new(),
            readback_ranges: vec![(100, 108), (200, 216)],
        };
        let writes = writers(&[Late::Run(Box::new(flight))]);
        assert_eq!(writes.len(), 2);
        assert_eq!(holder(&writes, 104, 108).err(), Some("a read-back or a value behind a flight is written there"));
        assert_eq!(holder(&writes, 208, 216).err(), Some("a read-back or a value behind a flight is written there"));
        assert!(writes.iter().all(|w| w.shadow.is_none() && !w.copy));
    }

    /// Reads are all before writes, between two buffers and within one, and
    /// the buffers are usable in the lists that follow in the same call.
    #[test]
    fn the_card_copies_what_is_recorded() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mappings of 64 KiB.
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let was = a_bytes.to_vec();
        let own = host.own_list().unwrap();
        // Within `a` (there and back), from `a` to `b`, and a read alone.
        record(
            true,
            &own.list.list,
            &own.between,
            &[(&a, 33, 0, 100), (&a, 2000, 256, 100), (&a, 5001, 512, 7), (&a, 9, 1024, 4)],
            &[(&a, 2000, 0, 100), (&a, 33, 256, 100), (&b, 77, 512, 7)],
        );
        // A level behind it, of what it wrote.
        record(false, &own.list.list, &own.between, &[(&b, 77, 2048, 7)], &[(&b, 1077, 2048, 7)]);
        own.list.close();
        // A list behind it that uses the buffers in other ways.
        let next = host.new_list().unwrap();
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: an open list; live buffers.
        unsafe {
            next.list.CopyBufferRegion(&out, 0, &own.between, 1024, 4);
            next.list.CopyBufferRegion(&b, 4096, &a, 33, 100);
        }
        next.close();
        host.execute(&[&own.list, &next]);
        // With the debug layer (`VICTORY_D3D12_DEBUG=1`, diagnostics).
        assert_eq!(host.log_messages(), None);
        assert_eq!(a_bytes[2000..2100], was[33..133]);
        assert_eq!(a_bytes[33..133], was[2000..2100]);
        assert_eq!(b_bytes[77..84], was[5001..5008]);
        assert_eq!(b_bytes[1077..1084], was[5001..5008]);
        assert_eq!(b_bytes[4096..4196], was[2000..2100]);
        // SAFETY: a mapping of 64 KiB.
        assert_eq!(unsafe { std::slice::from_raw_parts(out_data, 4) }, &was[9..13]);
        assert!(b_bytes[..77].iter().all(|&x| x == 0xee));
        a_bytes[2000..2100].copy_from_slice(&was[2000..2100]);
        a_bytes[33..133].copy_from_slice(&was[33..133]);
        assert_eq!(a_bytes, &was[..]);
        // As the landing does: its next use records anew.
        return_own(own);
        let own = host.own_list().unwrap();
        own.list.close();
    }

    /// The same recorded through the gather kernel ([`gather::record`]) leaves
    /// the bytes the copies would: parts of words at both ends, a group
    /// whose entries overlap (the later wins), a buffer that is read and
    /// written, and a level behind it.
    #[test]
    fn the_card_gathers_what_is_recorded() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let Some(pass) = gather::pass(host) else {
            return;
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mappings of 64 KiB.
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let (a_was, b_was) = (a_bytes.to_vec(), b_bytes.to_vec());
        let own = host.own_list().unwrap();
        let mut table = gather::Table::made(host, None, 64).unwrap();
        let mut with = gather::With { pass, table: &mut table, min: 1 };
        let reads = [(&a, 32, 0, 100), (&a, 2000, 256, 102), (&a, 5004, 512, 8), (&a, 8, 1024, 4)];
        let writes = [(&a, 2000, 0, 100), (&a, 32, 256, 102), (&b, 100, 0, 40), (&b, 120, 256, 40), (&b, 4000, 512, 8)];
        gather::record(true, &own.list.list, &own.between, &reads, &writes, &mut with);
        gather::record(false, &own.list.list, &own.between, &[(&b, 4000, 2048, 8)], &[(&b, 5000, 2048, 8)], &mut with);
        own.list.close();
        host.execute(&[&own.list]);
        assert_eq!(host.log_messages(), None);
        // What the copies leave, by hand.
        let mut between = vec![0u8; 4096];
        let mut a_now = a_was.clone();
        let mut b_now = b_was.clone();
        for &(_, src, at, len) in &reads {
            between[at as usize..(at + len) as usize].copy_from_slice(&a_was[src as usize..(src + len) as usize]);
        }
        for &(buffer, dst, at, len) in &writes {
            let target = if buffer.as_raw() == a.as_raw() { &mut a_now } else { &mut b_now };
            target[dst as usize..(dst + len) as usize].copy_from_slice(&between[at as usize..(at + len) as usize]);
        }
        b_now.copy_within(4000..4008, 5000);
        assert_eq!(a_bytes, &a_now[..]);
        assert_eq!(b_bytes, &b_now[..]);
    }

    /// The whole way, in a process of its own with the relay on:
    /// `VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 cargo test -p victory-gpu --lib
    /// card_steps -- --ignored --test-threads=1`. A flight's list writes
    /// part of what the next submission's copy reads, the title wrote the
    /// rest; the copy is done on the card behind the flight, and a second
    /// one reads what the first wrote. Title memory ends as on the CPU.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 and a process of its own"]
    fn a_copy_behind_a_flight_reads_what_the_flight_wrote() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 4 << 20;
        // Without it (`TEST_UNWATCHED=1`) the title's bytes cannot be put in
        // under a flight's writes: the flights that declared them are waited
        // for.
        let write_watch = if std::env::var_os("TEST_UNWATCHED").is_some() { 0 } else { 0x20_0000 };
        let Some(host) = host() else {
            return;
        };
        assert!(relay_exact() && stage() == 2, "set VICTORY_RELAY=2 VICTORY_CARD_STEPS=2");
        // Two title buffers: in the first a copy within it, from it into the
        // second, and back.
        let (title, start) = {
            // SAFETY: memory of our own, never freed.
            let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | write_watch, PAGE_READWRITE) }.cast::<u8>();
            assert!(!base.is_null());
            // SAFETY: `LEN` bytes just committed.
            (unsafe { std::slice::from_raw_parts_mut(base, LEN) }, base as usize)
        };
        const HALF: usize = LEN / 2;
        crate::shadow::register(0x1111, start as u64, HALF as u64);
        crate::shadow::register(0x2222, (start + HALF) as u64, HALF as u64);
        let first = crate::shadow::find(start as u64, 64).unwrap();
        let (slow_from, slow_to) = (host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap());
        let before = DONE[1].load(Ordering::Relaxed);
        let mut lists = Vec::new();
        for round in 0..8usize {
            // The title writes; then a "shader" of a flight writes 300 bytes
            // of what the copy reads, behind some work.
            let seed = |i: usize| (i * 7 + round * 13 + i / 251) as u8;
            for (i, b) in title[4000..6000].iter_mut().enumerate() {
                *b = seed(i);
            }
            let (upload, data) = host.upload_buffer(4096).unwrap();
            for i in 0..300 {
                // SAFETY: inside the mapping.
                unsafe { data.add(i).write(0x80 | (round * 31 + i) as u8) };
            }
            let a = host.new_list().unwrap();
            first.refresh(&a, start as u64, HALF as u64);
            first.gpu_writes(&a, start as u64, HALF as u64);
            // SAFETY: an open list; live buffers.
            unsafe {
                for _ in 0..24 {
                    a.list.CopyBufferRegion(&slow_to, 0, &slow_from, 0, 64 << 20);
                }
                a.list.CopyBufferRegion(&first.buffer, 4500, &upload, 0, 300);
                a.list
                    .ResourceBarrier(&[transition(&first.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
            a.close();
            host.execute_own(&a);
            // With the flight in the air, beside what it writes.
            for (i, b) in title[5300..5400].iter_mut().enumerate() {
                *b = seed(1300 + i) ^ 0x5c;
            }
            // Thousands of runs of bytes of its own.
            for b in title[1_700_000..1_708_000].iter_mut().step_by(2) {
                *b = 1 + round as u8;
            }
            // Into the second buffer, and within the first.
            let b = host.new_list().unwrap();
            b.defer_copy((start + HALF + 100) as *mut u8, (start + 4001) as *const u8, 1500);
            b.defer_copy((start + 900_001) as *mut u8, (start + 4400) as *const u8, 777);
            b.defer_copy((start + HALF + 10_000) as *mut u8, (start + 1_700_000) as *const u8, 8000);
            // What depends on them: a copy of the first copy, upload memory
            // filled from that, and the first one's bytes copied over.
            b.defer_copy((start + 1_500_000) as *mut u8, (start + HALF + 600) as *const u8, 700);
            let (staging, staged) = b.upload(host, 4096).unwrap();
            b.defer_fill_buffer(&staging, staged, (start + 1_500_100) as *const u8, 500);
            b.defer_copy((start + HALF + 300) as *mut u8, (start + 8000) as *const u8, 64);
            b.close();
            host.execute_own(&b);
            // What the first wrote, read by the next submission.
            let c = host.new_list().unwrap();
            c.defer_copy((start + 1_200_000) as *mut u8, (start + HALF + 100) as *const u8, 1500);
            c.close();
            let number = host.execute_own(&c);
            settle_now(WHY_SYNC);
            assert!(FINISHED.load(Ordering::Acquire) >= number);
            let wanted: Vec<u8> = (0..2000)
                .map(|i| match i {
                    500..800 => 0x80 | (round * 31 + i - 500) as u8,
                    1300..1400 => seed(i) ^ 0x5c,
                    _ => seed(i),
                })
                .collect();
            assert!(title[4000..6000] == wanted[..], "what the flight wrote, round {round}");
            // (The copy over the first one's bytes came last.)
            let mut over = wanted[1..1501].to_vec();
            over[200..264].fill(0);
            assert!(title[HALF + 100..HALF + 1600] == over[..], "the copy to the other buffer, round {round}");
            assert!(title[1_500_000..1_500_700] == wanted[501..1201], "the copy behind a copy, round {round}");
            // SAFETY: the mapping, which the flight wrote and has landed.
            let staged = unsafe { std::slice::from_raw_parts(staged, 500) };
            assert!(staged == &wanted[601..1101], "the fill behind it, round {round}");
            assert!(title[900_001..900_778] == wanted[400..1177], "the copy within the buffer, round {round}");
            assert!(title[1_200_000..1_201_500] == over[..], "the copy of the copy, round {round}");
            assert!(title[HALF..HALF + 100].iter().all(|&x| x == 0));
            assert!(title[HALF + 1600..HALF + 10_000].iter().all(|&x| x == 0));
            assert!(title[HALF + 18_000..].iter().all(|&x| x == 0));
            let runs = &title[HALF + 10_000..HALF + 18_000];
            assert!(runs.chunks(2).all(|b| b == [1 + round as u8, 0]), "the runs, round {round}");
            a.keep(&upload);
            lists.extend([a, b, c]);
        }
        assert_eq!(host.log_messages(), None);
        let done = DONE[1].load(Ordering::Relaxed) - before;
        eprintln!("{done} of 48 copies were done on the card, {} submissions waited", DONE[3].load(Ordering::Relaxed));
        eprintln!("settles for title memory under shader writes: {}", LATE_STATS[WHY_STALE].load(Ordering::Relaxed));
        assert!(done >= 20, "only {done} copies were done on the card");
    }
}
