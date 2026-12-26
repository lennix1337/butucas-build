//! Store marks, the host's side (`VICTORY_STORE_MARKS=1`; the translator's side is
//! `victory-shader`'s `lower/marks.rs`).
//!
//! Where the bytes are: a program that stores to a buffer view of a copy in the card's memory
//! writes one dword to a buffer of ours for each 64 KiB piece of the copy it stores to. The compare
//! that follows the submission (`host.rs`, `card_before`) hashes every piece a flight may have
//! written; with the marks it leaves out (does not read) the pieces no program marked, and the
//! rest is hashed as before, so what it flags, and everything downstream of the flags, is what it
//! was. Nothing else moves: the marks stay on the card, where the shaders wrote them and the
//! compare reads and clears them.
//!
//! Who says a piece may be left out: only ranges whose every declaration, in the submission, was
//! made by a marked program through a view it binds the marks' words for ([`covered`]). A range
//! any other source declared (a program without marks, a copy the card made into it, a fill, the
//! views programs pick from the heap by a computed index) is compared whole, as before:
//! [`Declared`](crate::host) of such ranges go through `HostList::defer_gpu_write`, which records
//! them as unmarked unless [`covered`] says the declaring draw is a marked one.
//!
//! The marks' space: the pieces of all the copies that marked programs have stored to are
//! numbered in one space of [`PIECES`] ([`base_of`]), a copy's first piece at its base. A piece
//! number past the space (or a copy that finds no room) leaves the copy to the old compare.
//!
//! Threads: the registry is under one short lock; a draw's thread asks for a base when it
//! declares and when it binds; the submitting thread reads the bases when it plans the compare.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::host::HostHeap;
use crate::shadow::Shadow;

/// Pieces of 64 KiB the marks' buffer has a dword for: 16 GiB of copies, 1 MiB of marks.
pub(crate) const PIECES: u32 = 1 << 18;

/// Of a result of the check's compare: whether the piece was found changed, with no mark, since
/// it was last read. Bit 31; the result's bit 0 is the flag and bits 1 to 30 the hash
/// (`torn::flagged`, `torn::folded`: bit 1 is a bit of the hash, which is what a test of bit 1 for
/// "missed" found in half of all the pieces that changed).
pub(crate) fn missed(result: u32) -> bool {
    result >> 31 != 0
}

/// A run of the compare's table that is not marked.
pub(crate) const NONE: u32 = u32::MAX;

/// With [`check`], bit 31 of a run's piece number: the run is hashed or compared whole, its
/// marks say nothing of it; it only keeps the hash last seen of each piece (the check's second
/// half of the buffer), which is what a miss is told from a piece changed by someone else.
pub(crate) const WHOLE: u32 = 1 << 31;

/// Whether programs were translated with marks (`VICTORY_STORE_MARKS=1`; the translations differ,
/// so it is fixed for the run).
///
/// Kept here: it is asked several times a stage of every draw, and the shader crate's answer also
/// notes the question for whatever recording of questions is open (a thread local looked at, 2 %
/// of the list threads' samples in the list bench). The layer's own asks are under no recording:
/// only a translation is recorded, and the translator asks for itself.
pub(crate) fn loaded() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(victory_shader::emit::store_marks)
}

/// Whether the compare leaves out the pieces nothing marked (`VICTORY_STORE_MARKS_USE`; on unless
/// `0`, only with the switch above; live with `VICTORY_AB` in `ab` builds). With it off the marks
/// are still written (the programs have them) and nothing reads them: the compare is as before.
pub(crate) fn using() -> bool {
    loaded() && crate::toggled!("VICTORY_STORE_MARKS_USE")
}

/// `VICTORY_STORE_MARKS_NARROW=1` (with the marks; off by default; live with `VICTORY_AB` in `ab`
/// builds): the range a marked draw declares of a copy it stores through no view of (a unordered
/// access view its program binds and never stores through: every store of a marked program is
/// marked, through a view `Bound` names) is compared by the marks like the ranges of the views it
/// does store through, and no longer whole. A piece of it that someone else writes is still read
/// whole: an unmarked draw declares it as before. With the check it is the same test as for any
/// marked range: the compare reads every piece and counts a change no mark said.
pub(crate) fn narrow() -> bool {
    loaded() && crate::asked_for!("VICTORY_STORE_MARKS_NARROW")
}

/// `VICTORY_STORE_MARKS_CHECK=1`: the compare hashes every piece as before and counts the pieces
/// found changed that no program marked (`E-GPU-STORE-MARKS-MISS`).
pub(crate) fn check() -> bool {
    loaded() && crate::asked_for!("VICTORY_STORE_MARKS_CHECK")
}

/// `VICTORY_STORE_MARKS_CENSUS=1`: says, a frame at a time, why the pieces the compare reads whole
/// are read whole (the program that declared them, and the class of why it is not marked; a
/// piece two ranges lie in; the compare's own reasons), so that the marks can be widened where it
/// counts. Reads and counts only: the compare is as it was.
pub(crate) fn census() -> bool {
    loaded() && (crate::asked_for!("VICTORY_STORE_MARKS_CENSUS") || blocker_audit())
}

/// VICTORY_STORE_MARKS_BLOCKERS=1 also attributes planned whole compares to
/// all their observed blockers, without changing the compare or shader.
pub(crate) fn blocker_audit() -> bool {
    loaded() && crate::asked_for!("VICTORY_STORE_MARKS_BLOCKERS")
}

/// A view a marked program stores through, as the draw that records it resolved it: root slot and
/// dword of the binding, the copy (by address of its `Arc`), the title address and bytes of the
/// view, the two words the program is given ([`words`]) and, for a typed view, the bytes of one
/// element ([`bound_element`]; 0 for another view).
#[derive(Clone)]
pub(crate) struct Bound {
    pub(crate) slot: u8,
    pub(crate) dword: u32,
    pub(crate) shadow: usize,
    pub(crate) address: u64,
    pub(crate) len: u64,
    pub(crate) words: [u32; 2],
    pub(crate) element: u32,
}

thread_local! {
    /// The draw this thread records binds the marks for every view its program stores through.
    static COVERED: Cell<bool> = const { Cell::new(false) };
    /// With [`COVERED`]: every view the program stores through, resolved (a draw one of whose views
    /// is not found is not a covered one). What a draw declares counts as marked only for these
    /// copies, and the program's words are these.
    static BOUND: std::cell::RefCell<Vec<Bound>> = const { std::cell::RefCell::new(Vec::new()) };
    /// With [`check`]: the hash of that draw's program.
    static PROGRAM: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// With [`census`]: why what this thread declares now is not a marked draw's.
    static WHY: Cell<&'static str> = const { Cell::new(NOT_A_DRAW) };
}

/// [`WHY`] of a declaration made outside any draw (a copy, a fill, a clear, a resolve).
const NOT_A_DRAW: &str = "not a draw (a copy, a fill, a clear)";

/// With [`census`]: why the declarations this thread makes now are not a marked draw's.
pub(crate) fn why() -> &'static str {
    WHY.get()
}

/// Whether the draw being recorded is a marked one ([`Covered`]).
pub(crate) fn covered() -> bool {
    COVERED.get()
}

/// Whether the marked draw being recorded stores through a view of `shadow`: only then may a range
/// of it that the draw declares be left to the marks. A copy it declares (a view it binds and
/// does not store through, a copy of another source of bytes) is compared whole as before.
pub(crate) fn covers(shadow: &std::sync::Arc<Shadow>) -> bool {
    let at = std::sync::Arc::as_ptr(shadow) as usize;
    BOUND.with(|b| b.borrow().iter().any(|v| v.shadow == at))
}

/// The word [`words`] gave the binding (`slot`, `dword`) of the draw being recorded.
pub(crate) fn bound_words(slot: u8, dword: u32) -> [u32; 2] {
    BOUND.with(|b| b.borrow().iter().find(|v| (v.slot, v.dword) == (slot, dword)).map_or(AWAY, |v| v.words))
}

/// The element bytes [`Bound`] has for the binding (`slot`, `dword`) of the draw being recorded.
pub(crate) fn bound_element(slot: u8, dword: u32) -> u32 {
    BOUND.with(|b| b.borrow().iter().find(|v| (v.slot, v.dword) == (slot, dword)).map_or(0, |v| v.element))
}

/// The marked program's hash, with [`check`] or [`census`].
pub(crate) fn program() -> String {
    PROGRAM.with(|p| p.borrow().clone())
}

/// Held while a draw's views are declared and bound: what is declared meanwhile is a marked
/// draw's.
pub(crate) struct Covered(bool, &'static str);

impl Covered {
    /// `bound`: the views of the draw's program ([`Bound`]); `on` says the draw is a covered one
    /// (the program is marked, the marks' view is in its heap and every view it stores through
    /// was found). `why` (with [`census`]): if it is not, why.
    pub(crate) fn new(on: bool, program: &str, bound: Vec<Bound>, why: &'static str) -> Self {
        BOUND.with(|b| *b.borrow_mut() = if on { bound } else { Vec::new() });
        let was = COVERED.replace(on);
        let was_why = WHY.replace(why);
        if census() || on && check() {
            PROGRAM.with(|p| {
                let mut p = p.borrow_mut();
                p.clear();
                p.push_str(program);
            });
        }
        Self(was, was_why)
    }
}

impl Drop for Covered {
    fn drop(&mut self) {
        COVERED.set(self.0);
        WHY.set(self.1);
        if census() {
            PROGRAM.with(|p| p.borrow_mut().clear());
        }
        BOUND.with(|b| b.borrow_mut().clear());
    }
}

/// Held where a covered draw declares or does what no mark vouches for (title memory by address,
/// whose copies are written by programs that are not marked): what is declared meanwhile is
/// not a marked draw's.
pub(crate) struct Outside(bool, &'static str);

impl Outside {
    pub(crate) fn new() -> Self {
        Self(COVERED.replace(false), WHY.replace("title memory by address (arena copies)"))
    }
}

impl Drop for Outside {
    fn drop(&mut self) {
        COVERED.set(self.0);
        WHY.set(self.1);
    }
}

/// The space of piece numbers: pieces handed out, and the runs given back (start, length).
struct Space {
    top: u32,
    free: Vec<(u32, u32)>,
}

static SPACE: Mutex<Space> = Mutex::new(Space { top: 1, free: Vec::new() });

/// A copy's marks: 0 not asked for yet, [`NONE`] no room, else its base + 1 (piece 0 is the
/// dummy the unmarked words of a draw name). Kept in [`crate::host::hot::Pieces`].
#[derive(Default)]
pub(crate) struct Base(std::sync::atomic::AtomicU32, std::sync::atomic::AtomicU32);

impl Base {
    fn give_back(&self) {
        let (base, len) = (self.0.load(Relaxed), self.1.load(Relaxed));
        if base == 0 || base == NONE || len == 0 {
            return;
        }
        let mut space = SPACE.lock().unwrap_or_else(|e| e.into_inner());
        space.free.push((base - 1, len));
    }
}

impl Drop for Base {
    fn drop(&mut self) {
        self.give_back();
    }
}

/// The number of the copy's first piece in the marks' space, `None` for a copy the card does not
/// compare, or when the space is full.
pub(crate) fn base_of(shadow: &Shadow) -> Option<u32> {
    if !shadow.carded() {
        return None;
    }
    let base = &shadow.hot_pieces.marks;
    match base.0.load(Acquire) {
        0 => {}
        NONE => return None,
        n => return Some(n - 1),
    }
    let whole = shadow.card_run(0, usize::MAX);
    let pieces = whole.first + whole.pieces;
    let mut space = SPACE.lock().unwrap_or_else(|e| e.into_inner());
    // (Another thread may have given it a base while this one waited.)
    match base.0.load(Acquire) {
        0 => {}
        NONE => return None,
        n => return Some(n - 1),
    }
    let found = space
        .free
        .iter()
        .position(|&(_, len)| len >= pieces)
        .map(|i| {
            let (start, len) = space.free[i];
            if len == pieces {
                space.free.swap_remove(i);
            } else {
                space.free[i] = (start + pieces, len - pieces);
            }
            start
        })
        .or_else(|| {
            let start = space.top;
            (u64::from(start) + u64::from(pieces) <= u64::from(PIECES)).then(|| {
                space.top += pieces;
                start
            })
        });
    match found {
        Some(start) => {
            base.1.store(pieces, Relaxed);
            base.0.store(start + 1, Release);
            Some(start)
        }
        None => {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(pieces, id = "E-GPU-STORE-MARKS-NO-ROOM", "the store marks' space is full: copies that find no room are compared whole"));
            base.0.store(NONE, Relaxed);
            None
        }
    }
}

/// The words of a view that is nowhere in the marks' space: a program's marks through it go past
/// the end of the buffer, where the card drops them.
pub(crate) const AWAY: [u32; 2] = [PIECES, 0];

/// The two words a marked program is given for the view that starts at byte `at` of the copy (its
/// offset from the copy's first byte of title memory, not from its buffer's: the pieces are cut
/// by title memory, see `Shadow::card_span`) (`USER_MARK_ORIGIN`, `+ 1`): the piece it starts in,
/// in the marks' space, and where in that piece. `None`: nothing to mark there; the words then send a program's marks past the end
/// of the buffer, where the card drops them.
pub(crate) fn words(shadow: &Shadow, at: i64) -> [u32; 2] {
    let Some(base) = base_of(shadow) else {
        return AWAY;
    };
    let skew = i64::from(shadow.card_run(0, 1).skew);
    let Some(from) = at.checked_add(skew).filter(|&n| n >= 0) else {
        return AWAY;
    };
    match u32::try_from(from >> 16).ok().and_then(|piece| base.checked_add(piece)) {
        Some(origin) => [origin, (from & 0xFFFF) as u32],
        None => AWAY,
    }
}

/// Validate a copy's input streams once, not once per declared span.
pub(crate) struct SplitInputs<'a> {
    full: &'a [(usize, usize)],
    shared: &'a [u32],
    intervals: bool,
}

impl<'a> SplitInputs<'a> {
    pub(crate) fn new(full: &'a [(usize, usize)], shared: &'a [u32]) -> Self {
        Self::checked(full, shared, crate::toggled_off!("VICTORY_MARKS_INTERVAL_SPLIT"))
    }

    fn checked(full: &'a [(usize, usize)], shared: &'a [u32], enabled: bool) -> Self {
        let intervals = enabled
            && full.iter().all(|&(a, b)| a < b)
            && full.windows(2).all(|w| w[0].1 <= w[1].0)
            && shared.windows(2).all(|w| w[0] <= w[1]);
        Self { full, shared, intervals }
    }
}

/// Project exact intersecting byte ranges to piece intervals, merging with
/// the sorted shared-piece stream. No per-piece lookup or mode test is needed
/// inside either a marked gap or a whole run. The inputs come from
/// marks_plan::merged/shared; malformed ranges retain the original walk.
fn split_intervals(
    start: usize,
    span: &crate::shadow::CardSpan,
    inputs: &SplitInputs<'_>,
    mut emit: impl FnMut(u32, u32, bool) -> Option<()>,
) -> Option<bool> {
    const PIECE: usize = 1 << 16;
    let SplitInputs { full, shared, intervals } = *inputs;
    // False is a refusal before emitting anything; None is an emitter error.
    let (Some(lo), Some(hi), Some(end)) = (
        start.checked_add(span.from as usize),
        start.checked_add(span.to as usize),
        span.first.checked_add(span.pieces),
    ) else { return Some(false) };
    let base = start / PIECE;
    let first = span.first;
    if !intervals || lo >= hi || span.pieces == 0
        || lo / PIECE - base != first as usize
        || (hi - 1) / PIECE - base + 1 != end as usize
    {
        return Some(false);
    }
    let mut byte_ranges = full[full.partition_point(|r| r.1 <= lo)..]
        .iter()
        .take_while(|r| r.0 < hi)
        .map(|&(a, b)| {
            // Clipped to a validated span, so these indices fit in u32.
            ((a.max(lo) / PIECE - base) as u32, ((b.min(hi) - 1) / PIECE - base + 1) as u32)
        })
        .peekable();
    let mut shared_ranges = shared[shared.partition_point(|&p| p < first)..]
        .iter().copied().take_while(|&p| p < end)
        .map(|p| (p, p + 1)).peekable();
    let mut at = first;
    let mut whole: Option<(u32, u32)> = None;
    let mut flush = |a, b| -> Option<()> {
        if at < a {
            emit(at, a, false)?;
        }
        emit(a, b, true)?;
        at = b;
        Some(())
    };
    loop {
        let next = match (byte_ranges.peek(), shared_ranges.peek()) {
            (Some(a), Some(b)) if a.0 <= b.0 => byte_ranges.next(),
            (Some(_), Some(_)) => shared_ranges.next(),
            (Some(_), None) => byte_ranges.next(),
            (None, Some(_)) => shared_ranges.next(),
            (None, None) => break,
        };
        let (a, b) = next.expect("one stream is nonempty");
        match whole {
            Some((from, to)) if a <= to => whole = Some((from, to.max(b))),
            Some((from, to)) => {
                flush(from, to)?;
                whole = Some((a, b));
            }
            None => whole = Some((a, b)),
        }
    }
    if let Some((a, b)) = whole {
        flush(a, b)?;
    }
    if at < end {
        emit(at, end, false)?;
    }
    Some(true)
}

/// Splits the declared `span` of `shadow` into runs of pieces to compare whole (a range of `full`,
/// sorted and apart, touches them) and runs to compare by their marks (`CardSpan::mark` set), in
/// order; `None` when the copy has no place in the marks' space. `shared` (sorted): pieces more than
/// one declared range of the copy lies in. The compare hashes a whole piece for each range and
/// clears the piece's mark as it reads it, so the second range would find no mark: those pieces
/// are compared whole, and their marks stay for a later read.
pub(crate) fn split(
    shadow: &Shadow,
    span: &crate::shadow::CardSpan,
    inputs: &SplitInputs<'_>,
) -> Option<Vec<crate::shadow::CardSpan>> {
    let SplitInputs { full, shared, .. } = *inputs;
    let base = base_of(shadow)?;
    let start = shadow.span().0 as usize;
    let touched = |lo: usize, hi: usize| {
        let at = full.partition_point(|r| r.1 <= lo);
        full.get(at).is_some_and(|r| r.0 < hi)
    };
    // (First piece of the run, its first and last byte in title memory, whether it is whole.)
    let mut open: Option<(usize, usize, bool)> = None;
    let mut parts = Vec::new();
    let mut close = |run: Option<(usize, usize, bool)>| -> Option<()> {
        let Some((lo, hi, whole)) = run else { return Some(()) };
        let mut part = shadow.card_span(lo, hi)?;
        if whole {
            STATS[2].fetch_add(u64::from(part.pieces), Relaxed);
            crate::tally!("store_marks.pieces_whole", part.pieces);
            if check() {
                part.mark = (base + part.first) | WHOLE;
            }
        } else {
            part.mark = base + part.first;
            STATS[0].fetch_add(u64::from(part.pieces), Relaxed);
            crate::tally!("store_marks.pieces_by_mark", part.pieces);
        }
        parts.push(part);
        Some(())
    };
    if inputs.intervals {
        let used = split_intervals(start, span, inputs, |from, to, whole| {
            let (lo, _) = shadow.card_piece(span, from - span.first);
            let (_, hi) = shadow.card_piece(span, to - 1 - span.first);
            close(Some((start + lo, start + hi, whole)))
        })?;
        if used {
            return Some(parts);
        }
    }
    for i in 0..span.pieces {
        let (lo, hi) = shadow.card_piece(span, i);
        let (lo, hi) = (start + lo, start + hi);
        let whole = touched(lo, hi) || shared.binary_search(&(span.first + i)).is_ok();
        match &mut open {
            Some((_, end, was)) if *was == whole => *end = hi,
            _ => {
                close(open.take())?;
                open = Some((lo, hi, whole));
            }
        }
    }
    close(open.take())?;
    Some(parts)
}

/// With the check: whether this binding of a program to a copy was not said yet.
pub(crate) fn trace_once(program: &str, slot: u8, dword: u32, copy: u64) -> bool {
    static SEEN: Mutex<Option<std::collections::HashSet<(String, u8, u32, u64)>>> = Mutex::new(None);
    SEEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Default::default)
        .insert((program.to_owned(), slot, dword, copy))
}

/// The marks' buffer: [`PIECES`] dwords, raw, unordered access, zero.
fn buffer() -> Option<&'static ID3D12Resource> {
    static BUFFER: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    BUFFER
        .get_or_init(|| {
            // (With the check, a second half: the hash last seen of each piece.)
            let buffer = crate::host::host()?.uav_buffer(u64::from(PIECES) * if check() { 8 } else { 4 });
            if buffer.is_none() {
                tracing::warn!(id = "E-GPU-STORE-MARKS-NO-BUFFER", "no buffer for the store marks: marked programs mark nowhere");
            }
            buffer
        })
        .as_ref()
}

/// The marks' buffer's address, 0 until there is one.
pub(crate) fn address() -> u64 {
    // SAFETY: a live buffer.
    buffer().map_or(0, |b| unsafe { b.GetGPUVirtualAddress() })
}

/// The slots of the marks' views, by view heap: a null raw view at the first, the marks' at the
/// next.
static SLOTS: RwLock<Option<HashMap<u64, u32>>> = RwLock::new(None);

/// The slot of `heap` that holds the raw view of the marks' buffer, made once for the heap's life
/// (`None`: no slot, or no buffer). The slot before it is a null view, which an unmarked draw of a
/// marked program is pointed at.
pub(crate) fn slot(heap: &HostHeap) -> Option<u32> {
    // (By the heap's own number, never reused: a heap made at the address of one gone is another.)
    let key = heap.id();
    if let Some(&slot) = SLOTS.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key)) {
        return Some(slot);
    }
    let buffer = buffer()?;
    let mut all = SLOTS.write().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(HashMap::new);
    if let Some(&slot) = all.get(&key) {
        return Some(slot);
    }
    // Held for the heap's life, as memory.rs's run is.
    let first = heap.dynamic(2)?;
    heap.null_raw_uav_at(first);
    heap.raw_uav_at(first + 1, buffer, 0, u64::from(PIECES) * 4);
    all.insert(key, first + 1);
    Some(first + 1)
}

/// The null view next to [`slot`]'s: what a draw that cannot mark points its program at.
pub(crate) fn null_slot(heap: &HostHeap) -> u32 {
    slot(heap).map_or(u32::MAX, |s| s - 1)
}

/// Since the last frame line: pieces the compare takes by their marks (it reads those marked),
/// those of them found changed, pieces it compares whole, and (with [`check`]) pieces found
/// changed that nothing had marked.
pub(crate) static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// With [`census`]: pieces the compare reads whole since the last frame line, by why, the hash of
/// the program that declared them ("" for none) and the copy.
static WHOLE_BY: Mutex<Option<HashMap<(&'static str, String, u64), u64>>> = Mutex::new(None);

/// With [`census`]: `pieces` of copy `copy` are read whole because of `why`, declared by `program`.
pub(crate) fn count_whole(why: &'static str, program: &str, copy: u64, pieces: u64) {
    let mut all = WHOLE_BY.lock().unwrap_or_else(|e| e.into_inner());
    *all.get_or_insert_with(HashMap::new).entry((why, program.to_owned(), copy)).or_default() += pieces;
}

/// With [`census`]: the frame's second line, the pieces read whole by why and the biggest
/// (why, program, copy) of them.
pub(crate) fn census_line(frames: f64) -> Option<String> {
    let all = WHOLE_BY.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    let mut by_why: HashMap<&str, u64> = HashMap::new();
    for ((why, _, _), n) in &all {
        *by_why.entry(why).or_default() += n;
    }
    let mut why: Vec<_> = by_why.into_iter().collect();
    why.sort_by_key(|&(w, n)| (std::cmp::Reverse(n), w));
    let mut top: Vec<_> = all.into_iter().collect();
    top.sort_by_key(|((w, p, c), n)| (std::cmp::Reverse(*n), *w, p.clone(), *c));
    let why: Vec<String> = why.iter().map(|(w, n)| format!("{:.0} {w}", *n as f64 / frames)).collect();
    let top: Vec<String> = top
        .iter()
        .take(12)
        .map(|((w, p, c), n)| format!("{:.0} [{w}] program {} copy {c}", *n as f64 / frames, if p.is_empty() { "-" } else { p }))
        .collect();
    Some(format!(
        "store marks census, pieces a frame compared whole, by why: {}. Biggest: {}",
        why.join("; "),
        top.join("; ")
    ))
}

/// With the check: pieces our own writes changed (a send, a copy of a card step), by copy and
/// piece, and the frame; a change found in them is not a shader's.
static OURS: Mutex<Option<HashMap<(usize, u32), u64>>> = Mutex::new(None);

/// With the check: the pieces of `span` of `shadow` were written by us in this frame.
pub(crate) fn ours(shadow: &std::sync::Arc<Shadow>, span: crate::shadow::CardSpan) {
    if !check() {
        return;
    }
    let (key, now) = (std::sync::Arc::as_ptr(shadow) as usize, crate::frame::current());
    let mut all = OURS.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(HashMap::new);
    for piece in span.first..span.first + span.pieces {
        all.insert((key, piece), now);
    }
}

/// With the check: whether we wrote the piece in the last frames.
pub(crate) fn is_ours(shadow: &std::sync::Arc<Shadow>, piece: u32) -> bool {
    let key = (std::sync::Arc::as_ptr(shadow) as usize, piece);
    let now = crate::frame::current();
    OURS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&key)).is_some_and(|&at| at + 4 >= now)
}

/// The frame line's text about the marks, `None` when they are not in use.
pub(crate) fn line(frames: f64) -> Option<String> {
    let [marked, found, whole, missed, left, ours] = STATS.each_ref().map(|a| a.swap(0, Relaxed) as f64);
    if !loaded() || marked + found + whole + missed + left + ours == 0.0 {
        return None;
    }
    Some(format!(
        "store marks per frame (VICTORY_STORE_MARKS_USE: now {}): {:.0} pieces compared by their mark (read only if marked), {:.0} of them found changed, {:.0} compared whole, {:.1} draws of marked programs left whole (a view they store through was not found){}",
        if using() { "on" } else { "off" },
        marked / frames,
        found / frames,
        whole / frames,
        left / frames,
        if check() { format!("; CHECK: {:.2} pieces a frame changed since last read with no mark (pieces the marks would have left unread: must be 0; and {:.2} more that our own sends or card copies had changed)", missed / frames, ours / frames) } else { String::new() },
    ))
}


#[cfg(test)]
mod interval_tests {
    use super::*;
    use crate::shadow::CardSpan;

    const P: usize = 1 << 16;

    fn check(start: usize, from: usize, to: usize, full: &[(usize, usize)], shared: &[u32]) {
        let lo = start + from;
        let hi = start + to;
        let first = (lo / P - start / P) as u32;
        let end = ((hi - 1) / P - start / P + 1) as u32;
        let span = CardSpan { from: from as u32, to: to as u32, first, pieces: end - first, skew: (start % P) as u32, mark: NONE };
        let mut expected: Vec<(u32, u32, bool)> = Vec::new();
        for p in first..end {
            let a = lo.max((start / P + p as usize) * P);
            let b = hi.min((start / P + p as usize + 1) * P);
            let at = full.partition_point(|r| r.1 <= a);
            let whole = full.get(at).is_some_and(|r| r.0 < b) || shared.binary_search(&p).is_ok();
            match expected.last_mut() {
                Some(last) if last.2 == whole => last.1 = p + 1,
                _ => expected.push((p, p + 1, whole)),
            }
        }
        let mut actual = Vec::new();
        assert_eq!(split_intervals(start, &span, &SplitInputs::checked(full, shared, true), |a, b, whole| {
            actual.push((a, b, whole));
            Some(())
        }), Some(true));
        assert_eq!(actual, expected);
    }

    #[test]
    fn malformed_inputs_refuse_before_emitting_any_run() {
        let span = CardSpan { from: 0, to: P as u32, first: 0, pieces: 1, skew: 0, mark: NONE };
        for full in [vec![(4, 4)], vec![(4, 12), (8, 16)], vec![(8, 16), (0, 4)]] {
            assert_eq!(split_intervals(0, &span, &SplitInputs::checked(&full, &[], true), |_, _, _| panic!("partial output")), Some(false));
        }
        assert_eq!(split_intervals(0, &span, &SplitInputs::checked(&[], &[2, 1], true), |_, _, _| panic!("partial output")), Some(false));
        assert_eq!(split_intervals(0, &span, &SplitInputs::checked(&[], &[], false), |_, _, _| panic!("disabled emitted")), Some(false));
        assert_eq!(split_intervals(0, &span, &SplitInputs::checked(&[], &[], true), |_, _, _| None), None);
    }

    #[test]
    fn intervals_match_every_piece_with_skew_partial_edges_and_duplicate_shared() {
        let start = 17 * P + 97;
        for from in [0, 17, P - 100, P, 3 * P + 9] {
            for len in [1, 31, P, 7 * P + 29, 30 * P] {
                let to = from + len;
                check(start, from, to, &[], &[]);
                check(start, from, to, &[(start + from - 1, start + to + 1)], &[]);
                check(start, from, to, &[(start, start + 3), (start + P - 98, start + P - 97), (start + 3 * P, start + 8 * P), (start + 20 * P, start + 21 * P)], &[0, 2, 2, 3, 8, 19, 21, 100]);
                check(start, from, to, &[(start + from - 1, start + from), (start + to, start + to + 1)], &[]);
            }
        }
        let mut rng = 0x123abcdeu64;
        let mut next = || { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; rng as usize };
        for _ in 0..1000 {
            let start = 32 * P + next() % P;
            let from = next() % (4 * P);
            let to = from + 1 + next() % (64 * P);
            let mut full = Vec::new();
            let mut at = start - P;
            for _ in 0..next() % 30 {
                at += next() % (3 * P);
                let end = at + 1 + next() % (5 * P);
                full.push((at, end));
                at = end;
            }
            let mut shared: Vec<u32> = (0..next() % 50).map(|_| (next() % 80) as u32).collect();
            shared.sort_unstable();
            check(start, from, to, &full, &shared);
        }
    }
}
