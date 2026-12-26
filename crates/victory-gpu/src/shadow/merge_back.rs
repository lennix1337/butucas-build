//! Merging what the card wrote back into a copy and title memory: the
//! per-piece merge, the changed runs, the echo of a refresh, and the lines of
//! the refresh split.
//! Runs on `victory-relay` and the wide workers. Guards rule 2: what is owed
//! to title memory is settled before the title is told. Neighbours: `land_pieces`,
//! `word_runs`, `card_side`.

use super::*;

/// What [`Shadow::copy_back`] does with a piece that differs from the
/// snapshot: `host` is the copy's bytes there, `old` the snapshot's. From
/// the first byte that differs to the last, title memory is read into
/// `title` (scratch, sized to that stretch) by `read` (the stretch's offset
/// in the piece, where to), the GPU's bytes are put in and `host` takes the
/// result. The stretch's offset in the piece and its length if that changed
/// title memory; none if nothing differs or title memory is not there.
/// `runs` takes the runs of the stretch (offsets into `title`, lengths)
/// whose bytes are the GPU's and differ from the title's as read: only
/// those are to be written, so a title write that lands between the read
/// and the write elsewhere in the stretch stays (upstream VIctory #2009).
/// `mask` is scratch.
pub(super) fn back_piece(
    host: &mut [u8],
    old: &[u8],
    title: &mut Vec<u8>,
    mask: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<(usize, usize)> {
    runs.clear();
    // From the first byte that differs to the last: title memory is read
    // and written there only (a shader that sets a few words of a piece
    // cost a read, a walk and a write of all 64 KiB of it).
    let first = first_difference(host, old)?;
    let last = last_difference(host, old).unwrap_or(first);
    let n = last + 1 - first;
    let (host, old) = (&mut host[first..=last], &old[first..=last]);
    title.clear();
    title.resize(n, 0);
    if !read(first, title) {
        return None;
    }
    // Title memory with the GPU's bytes put in; the copy takes the title's
    // bytes in turn.
    // Without a branch, so the loop runs many bytes at a time: the GPU's
    // byte where the copy's byte is not what it was before the submission
    // and the title left its byte as it was, else the title's. (With the
    // two searches above this was 44 ms a frame for 970 pieces.)
    // Where the shader and the title both changed a byte while the GPU ran,
    // the title's stays: the shader computed its byte from the copy's older
    // data (one cleared a bit of a record the title had already replaced,
    // and copying it back broke the title's object: an access violation
    // through 0xffffffff00000000; PalmVIDev e0b70476, VIctory f39c6c2).
    mask.clear();
    mask.resize(n, 0);
    let mut differs = 0u8;
    for (((t, h), o), m) in title.iter_mut().zip(host.iter_mut()).zip(old).zip(mask.iter_mut()) {
        let gpu = if (*h != *o) & (*t == *o) { 0xffu8 } else { 0 };
        let merged = (*t & !gpu) | (*h & gpu);
        *m = merged ^ *t;
        differs |= *m;
        *t = merged;
        *h = merged;
    }
    if differs == 0 {
        return None;
    }
    let mut i = 0;
    while i < n {
        while i < n && mask[i] == 0 {
            i += 1;
        }
        let start = i;
        while i < n && mask[i] != 0 {
            i += 1;
        }
        if i > start {
            runs.push((start, i - start));
        }
    }
    Some((first, n))
}

/// Since the last frame-rate line, of [`Shadow::merge_under_writes`]: [0]
/// pages compared, [1] changed runs put in, [2] their bytes, [3] bytes of
/// title memory read.
pub(super) static MERGED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Why [`Shadow::merge_under_writes`] last left the caller to wait.
pub(super) static STALE_WHY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(super) fn note_stale(why: usize) {
    STALE_WHY.store(why, Ordering::Relaxed);
}

/// [`STALE_WHY`] in words (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn stale_why() -> &'static str {
    const WHY: [&str; 4] = [
        "the memory is not watched",
        "the journal does not say what was written",
        "more changed runs than a submission sends up",
        "no snapshot",
    ];
    WHY[STALE_WHY.load(Ordering::Relaxed).min(3)]
}

/// Since the last frame-rate line, where [`Shadow::merge_under_writes`]'s
/// time went, in ns: 0 asking which pages were written, 1 finding the
/// stale ones, 2 waiting for the locks, 3 the pages compared (the wall
/// time), 4 noting the runs; summed over threads: 5 reading title memory,
/// 6 comparing and putting in. Then 7 pieces left on the card that were not
/// read ([`Shadow::merge_under_writes`] leaves them), 8 stale pages, 9 calls.
pub(crate) static UNDER_NS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

pub(super) fn under_ns(i: usize, since: std::time::Instant) -> std::time::Instant {
    let now = std::time::Instant::now();
    UNDER_NS[i].fetch_add((now - since).as_nanos() as u64, Ordering::Relaxed);
    now
}

/// [`UNDER_NS`] as it stands: what a pass added is the difference of two of
/// these (the frame-rate line takes them once a second, and a pass across
/// that reads short).
pub(crate) fn under_now() -> [u64; 10] {
    std::array::from_fn(|i| UNDER_NS[i].load(Ordering::Relaxed))
}

/// [`UNDER_NS`], taken.
pub(crate) fn under_stats() -> [u64; 10] {
    std::array::from_fn(|i| UNDER_NS[i].swap(0, Ordering::Relaxed))
}

/// [`MERGED`], taken.
pub(crate) fn merged_stats() -> [u64; 4] {
    std::array::from_fn(|i| MERGED[i].swap(0, Ordering::Relaxed))
}

/// Adds the time since it was made to [`UNDER_NS`]`[6]` when dropped.
pub(super) struct Compared(pub(super) std::time::Instant);

impl Drop for Compared {
    fn drop(&mut self) {
        under_ns(6, self.0);
    }
}

/// The runs of bytes where `now` differs from `was` (of one length), as
/// (offset, bytes) in order: every differing byte is in a run and no equal
/// byte is.
pub(super) fn changed_runs(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let n = now.len().min(was.len());
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        // Equal bytes, many at a time while they last (a page looked at
        // under a flight's writes hardly ever differs at all).
        while i + 512 <= n && now[i..i + 512] == was[i..i + 512] {
            i += 512;
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

/// The kernel's page.
pub(super) const KERNEL_PAGE: usize = 4096;

/// Whether a refresh looks if what counts as written is only what a landing
/// put there, and then sends nothing of it up (`VICTORY_LAND_ECHO=0`: it copies
/// and sends it, as before).
///
/// What shaders wrote comes down, goes into title memory and into the CPU's
/// side of the copy alike. In memory the kernel watches that is a write like
/// any other (it cannot be told as the guards' blocks can, `crate::land`), and
/// the next refresh of it copied the pages and sent them up again: in the dorm
/// 14.4 MB a frame of one copy of 90 MB whose 263 pieces were all fetched and
/// all sent, 28 of 72 MB over the bus in all (run submit-2). Only pages a
/// landing was noted in are compared, 4 KiB at a time: a page that is not the
/// same goes up whole, as before, and so does every other.
pub(super) fn land_echo() -> bool {
    crate::toggled!("VICTORY_LAND_ECHO")
}

/// Since the last frame-rate line: bytes found to be a landing's alone, and
/// bytes a landing was noted in that were the title's too.
pub(crate) static ECHO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Diagnostics: refreshes that asked about a range: nanoseconds asking, nanoseconds in
/// the copying of its pages, how many, the bytes of their ranges, how many copied
/// something, the bytes copied; the longest one's total, its asking, its range and
/// its bytes copied.
#[cfg(feature = "diagnostics")]
pub(super) static UPD: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
// (UPD [11..16], `VICTORY_ASK_PRUNE`: askings made with a floor, the notes they
// returned; askings made whole, the notes they returned; floors given up.)

/// Diagnostics: what [`Shadow::take`] copied from title memory, by the kind
/// of copy ([`Shadow::taken_class`]): [0..4] bytes and [4..8] nanoseconds, all
/// threads together, of windows, of copies in the card's memory no shader
/// writes, of those shaders write, and of copies with no side on the card;
/// [8] bytes of runs the copy held before left as they were with
/// [`pull_bound`].
#[cfg(feature = "diagnostics")]
pub(super) static TAKEN: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// `VICTORY_PULL_BOUND=1` (diagnostics builds; off by default, joins
/// `VICTORY_AB`): a probe, never a setting to play with. The runs of a copy in
/// the card's memory that no shader was declared to write, and that the copy
/// held before, are not taken at all: neither read from title memory nor sent
/// to the card. The image then shows what such buffers held when first taken
/// (stale constants, wrong skinning, flicker), and that is expected. What it
/// measures is the frame time those refreshes cost the CPU, the most that
/// moving them onto the card (the card pulling the pages itself) could win:
/// an in-run A/B against it is that upper bound. The bytes left out are in
/// [`upd_line`]'s second line.
///
/// A run left out is not marked taken ([`Shadow::copy_stale`]): its pages
/// keep their last real copy's asking, the range is not noted as taken whole,
/// and the copy's memo is cleared. So the pages stay stale while the switch is
/// on, and the first refresh after it goes off takes them as written since
/// that copy, and the B phases are the layer as before. Two things follow for
/// reading the A/B. The A side still asks the write watch for those pages at
/// every refresh (they never become current), so the bound covers copying and
/// sending, not asking. And the first refreshes of each B phase take
/// everything the A phase left out, which makes the B side a little slower at
/// the start of its phases and the bound a little larger than it is.
///
/// Risk to the run (plausible, not verified): these copies hold index,
/// vertex, constant and indirect-argument buffers on the card. If the title
/// rewrites or reuses that memory while the card keeps the old bytes, a stale
/// count, offset or address (root descriptors are not bounds-checked, and raw
/// 40-bit addresses go through arenas) can name memory that no longer holds
/// what it names, and the card can fault or be removed rather than only show
/// a wrong image. Make the first run with it a short one.
#[cfg(feature = "diagnostics")]
pub(super) fn pull_bound() -> bool {
    crate::asked_for!("VICTORY_PULL_BOUND")
}

/// [`UPD`], taken, for the frame line.
#[cfg(feature = "diagnostics")]
pub(crate) fn upd_line(frames: f64) {
    let n: Vec<f64> = UPD.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64).collect();
    tracing::info!(
        "refreshes that asked per frame, all threads: {:.2} ms asking (journal, kernel, guards), {:.2} ms copying pages, {:.0} of them over {:.0} MB of range,          {:.0} copied {:.1} MB, {:.2} ms getting the copy's pages lock; the longest {:.2} ms ({:.2} asking) over {:.1} MB range, {:.2} MB copied",
        n[0] / 1e6 / frames,
        n[1] / 1e6 / frames,
        n[2] / frames,
        n[3] / 1e6 / frames,
        n[4] / frames,
        n[5] / 1e6 / frames,
        n[10] / 1e6 / frames,
        n[6] / 1e6,
        n[7] / 1e6,
        n[8] / 1e6,
        n[9] / 1e6,
    );
    tracing::info!(
        "refreshes' askings per frame (VICTORY_ASK_PRUNE): {:.1} with a floor returned {:.0} notes ({:.0} a call), {:.1} whole returned {:.0} notes ({:.0} a call), {:.2} floors given up for a page taken lower",
        n[11] / frames,
        n[12] / frames,
        n[12] / n[11].max(1.0),
        n[13] / frames,
        n[14] / frames,
        n[14] / n[13].max(1.0),
        n[15] / frames,
    );
    let t: [f64; 9] = std::array::from_fn(|i| TAKEN[i].swap(0, Ordering::Relaxed) as f64 / frames.max(1.0));
    tracing::info!(
        "runs taken into host copies per frame, all threads, by kind: windows {:.1} MB in {:.2} ms; card copies no shader writes          {:.1} MB in {:.2} ms; card copies shaders write {:.1} MB in {:.2} ms; copies with no card side {:.1} MB in {:.2} ms;          left as they were (VICTORY_PULL_BOUND) {:.1} MB",
        t[0] / 1e6,
        t[4] / 1e6,
        t[1] / 1e6,
        t[5] / 1e6,
        t[2] / 1e6,
        t[6] / 1e6,
        t[3] / 1e6,
        t[7] / 1e6,
        t[8] / 1e6,
    );
}

/// Whether `VICTORY_REFRESH_SPLIT=1`: it answers which of the ~60 MB a frame
/// copied into CPU sides truly changed and where the no-op checks' time goes.
/// Stats only; with it unset nothing below takes a clock, reads title or
/// CPU-side memory, or touches a counter.
pub(crate) fn refresh_split() -> bool {
    crate::asked_for!("VICTORY_REFRESH_SPLIT")
}

/// Since the last line: [0] calls of `Shadow::nothing_new`, [1] nanoseconds in
/// them (all threads together), [2] bytes copied of pages never taken before,
/// [3] bytes copied of pages taken before and written since, [4] runs taken,
/// [5] rewritten pages sampled, [6] sampled pages equal to title memory in
/// all three probes.
pub(crate) static REFRESH_SPLIT: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Where in a sampled page the three probes lie, and how long each is.
pub(super) const PROBES: [usize; 3] = [0, 2048, PAGE - 16];

/// Whether the three 16-byte probes of title memory and of the copy's CPU
/// side are equal: a difference proves the page changed, equality only says
/// it may not have.
pub(super) fn probes_equal(title: &[[u8; 16]; 3], held: &[[u8; 16]; 3]) -> bool {
    title == held
}

/// Which of each 64 pages [`sample_rewrites`] takes; moves on at every call so
/// the samples do not lie on the same addresses every frame.
pub(super) static SAMPLE_PHASE: AtomicUsize = AtomicUsize::new(0);

/// Samples one page in 64 of a rewritten run `[from, to)` against title
/// memory, before the copy overwrites the CPU side. Sparse on purpose: the
/// CPU side may be write-combined memory, which is slow to read. Only the
/// runs `take` copies (not the ones `take_landed` does) are sampled.
pub(super) fn sample_rewrites(data: *const u8, start: usize, from: usize, to: usize) {
    if data.is_null() {
        return;
    }
    let first = from.div_ceil(PAGE).max(start.div_ceil(PAGE));
    // the first page at or after `first` that is the phase's one in 64
    let phase = SAMPLE_PHASE.fetch_add(7, Ordering::Relaxed) % 64;
    let mut page = first + (phase + 64 - first % 64) % 64;
    while (page + 1) * PAGE <= to {
        let p = page * PAGE;
        let (mut title, mut held) = ([[0u8; 16]; 3], [[0u8; 16]; 3]);
        let mut read = true;
        for (i, off) in PROBES.iter().enumerate() {
            read &= crate::host::read_into((p + off) as *const u8, &mut title[i]);
            // SAFETY: inside the mapping, and this range is one `update` hands to take only after leaving pending ranges alone, so no shader range holds it.
            held[i] = unsafe { std::ptr::read_unaligned(data.add(p + off - start) as *const [u8; 16]) };
        }
        // A page that could not be read tells nothing.
        if read {
            REFRESH_SPLIT[5].fetch_add(1, Ordering::Relaxed);
            if probes_equal(&title, &held) {
                REFRESH_SPLIT[6].fetch_add(1, Ordering::Relaxed);
            }
        }
        page += 64;
    }
}

/// Logs and clears [`REFRESH_SPLIT`], per frame; nothing if the switch is off
/// or nothing was counted.
pub(crate) fn refresh_split_line(frames: f64) {
    fanout::line(frames);
    backing_audit::line();
    if !refresh_split() {
        return;
    }
    let c: [f64; 7] = std::array::from_fn(|i| REFRESH_SPLIT[i].swap(0, Ordering::Relaxed) as f64);
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    let frames = frames.max(1.0);
    let (checks, ms) = (c[0] / frames, c[1] / 1e6 / frames);
    let (a, b) = (c[2] / 1e6 / frames, c[3] / 1e6 / frames);
    let runs = c[4] / frames;
    let avg_kb = if c[4] > 0.0 { (c[2] + c[3]) / 1e3 / c[4] } else { 0.0 };
    let (s, e) = (c[5] / frames, c[6] / frames);
    let pct = if c[5] > 0.0 { 100.0 * (c[5] - c[6]) / c[5] } else { 0.0 };
    tracing::info!(
        "host copies' refreshes, per frame (VICTORY_REFRESH_SPLIT=1): {checks:.0} checks of 'nothing new' taking {ms:.2} ms on all threads together; {a:.1} MB copied of pages never taken before, {b:.1} MB of pages taken before and written since, in {runs:.0} runs ({avg_kb:.1} KB a run); of {s:.0} sampled rewritten pages {e:.0} matched title memory in all three probes, so at least {pct:.0} % of them truly changed"
    );
}
