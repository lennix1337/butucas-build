//! The split of a submission's time into parts (`CardPart`, `Split`) and
//! the lines that print them with the periodic stats.
//! Written on the submit and send threads; printed by the stats line.
//! Measures only. Neighbours: `submit`, `card_time`, `fps`.

use super::*;

/// Since the last frame-rate line, nanoseconds of the submitting thread's
/// preparing: the write-watch asking for a submission; the title's bytes put
/// in under flights' writes; the lists' steps, the refreshes among them; the
/// snapshots; what goes to copies in the card's memory; the lists sent; and
/// of the steps: the refreshes, and the copies and fills (those with the
/// refreshes a copy of title memory flushes). Of the asking, which ranges it
/// is of. Of the refreshes, those before ranges are given to shaders, one
/// copy at a time: nanoseconds, and how many. Ahead of all that: the wait for
/// the submission lock, the steps done on the card planned ([`card_steps`]),
/// the flights waited for, the heaps' records and what is swept; and, at the
/// end, the wait for the heaps' records. In every build: some forty clock
/// reads a submission, for the frame line's split of the submitting thread
/// ([`submit_split_line`]).
pub(super) static SPLIT: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

/// Named timing buckets for card-side copy and step breakdown diagnostics.
#[repr(usize)]
#[derive(Clone, Copy)]
pub(crate) enum CardPart {
    DeclaredAndPicked = 0,
    WhatChanged = 1,
    BytesFromBefore = 2,
    LayingOutSends = 3,
    Pairs = 4,
    RunsCopied = 5,
    ListThatSends = 6,
    Compare = 7,
    PlacedCopies = 8,
    StepsInAir = 9,
    StepsCollect = 10,
    StepsPlan = 11,
    StepsHolders = 12,
    StepsSlots = 13,
    SendReset = 14,
    SendSends = 15,
    SendStates = 16,
    SendHashes = 17,
    SendClose = 18,
    StepsListTake = 19,
    StepsListRefreshes = 20,
    StepsListCopies = 21,
    StepsListClose = 22,
}

pub(super) const CARD_PARTS_COUNT: usize = 23;

pub(super) static CARD_PARTS: [std::sync::atomic::AtomicU64; CARD_PARTS_COUNT] =
    [const { std::sync::atomic::AtomicU64::new(0) }; CARD_PARTS_COUNT];

/// Adds the time since `since` to `part`; returns `now`.
pub(crate) fn card_part(part: CardPart, since: std::time::Instant) -> std::time::Instant {
    let now = std::time::Instant::now();
    CARD_PARTS[part as usize].fetch_add((now - since).as_nanos() as u64, Ordering::Relaxed);
    now
}

#[cfg(feature = "diagnostics")]
pub(super) fn card_parts_line(frames: f64) {
    let ms = |part: CardPart| CARD_PARTS[part as usize].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
    let take = ms(CardPart::StepsListTake);
    let refreshes = ms(CardPart::StepsListRefreshes);
    let copies = ms(CardPart::StepsListCopies);
    let close = ms(CardPart::StepsListClose);
    tracing::info!(
        "of copies in the card's memory, ms a frame: {:.2} the declared and picked ranges, {:.2} what changed, {:.2} bytes \
         from before, {:.2} laying out the sends, {:.2} the pairs, {:.2} the runs copied, {:.2} the list that sends, {:.2} the \
         compare, {:.2} the copies at their place (of the list: {:.2} resetting it, {:.2} the sends, {:.2} the copies' states, {:.2} \
         the hash passes, {:.2} closing and sending it); of steps on the card: {:.2} what is in the air, {:.2} the steps, {:.2} the \
         plan, {:.2} what holds their bytes, {:.2} the list ({:.2} taking it, {:.2} the refreshes, {:.2} the copies, {:.2} closing it), \
         {:.2} the slots",
        ms(CardPart::DeclaredAndPicked),
        ms(CardPart::WhatChanged),
        ms(CardPart::BytesFromBefore),
        ms(CardPart::LayingOutSends),
        ms(CardPart::Pairs),
        ms(CardPart::RunsCopied),
        ms(CardPart::ListThatSends),
        ms(CardPart::Compare),
        ms(CardPart::PlacedCopies),
        ms(CardPart::SendReset),
        ms(CardPart::SendSends),
        ms(CardPart::SendStates),
        ms(CardPart::SendHashes),
        ms(CardPart::SendClose),
        ms(CardPart::StepsInAir),
        ms(CardPart::StepsCollect),
        ms(CardPart::StepsPlan),
        ms(CardPart::StepsHolders),
        take + refreshes + copies + close,
        take,
        refreshes,
        copies,
        close,
        ms(CardPart::StepsSlots),
    );
}

/// Since the last frame-rate line, nanoseconds of the submitting thread
/// around its submissions ([`Host::send_late`]): after one is sent, its
/// flight noted in the line, what settled meanwhile and the landed lists
/// reset and given back.
pub(super) static AFTER_SEND: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a submission sent ahead begins the round of the heaps' records
/// (`crate::descriptor::begin_sync_heaps`) as soon as it holds the
/// submission lock, before the steps done on the card are planned and
/// flights are looked at (`VICTORY_HEAP_SYNC_FIRST=1`; off by default: after
/// them, as before).
///
/// The submitting thread waited for those rounds at the end of its
/// preparing, 2.7-5.8 ms a frame in the release run 233354 ("ms waited for"
/// on the heaps' records line, 5% of its samples in profile-y-prof60), while
/// the planning ahead of the round's start took 2-4 ms a frame. What
/// changes: the round reads the heaps' pages earlier, by that planning's
/// time. A record the title writes for this submission after submitting it
/// (which the console's card could miss as well) is left to the next round;
/// a submission that waited for flights to land begins another round after
/// the wait, as the round began there saw what they landed.
pub(super) fn heap_sync_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_SYNC_FIRST"))
}

/// Since the last frame line, with [`heap_sync_first`]: submissions whose
/// round of the heaps' records was begun first, and those that began
/// another after a wait for flights.
pub(super) static HEAP_SYNC_FIRST: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Counts into [`SPLIT`].
pub(super) struct Split(pub(super) std::cell::Cell<std::time::Instant>);

impl Split {
    pub(super) fn begin() -> Split {
        Split(std::cell::Cell::new(std::time::Instant::now()))
    }

    /// Nanoseconds since the last part.
    pub(super) fn so_far(&self) -> u64 {
        self.0.get().elapsed().as_nanos() as u64
    }

    /// What came since the last part was part `i`.
    pub(super) fn part(&self, i: usize) {
        let now = std::time::Instant::now();
        SPLIT[i].fetch_add((now - self.0.replace(now)).as_nanos() as u64, Ordering::Relaxed);
    }
}

/// The split of the preparing, per frame, for the frame-rate line.
#[cfg(feature = "diagnostics")]
pub(super) fn split_line(frames: f64) {
    let ms: Vec<f64> = SPLIT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames).collect();
    let f = FLUSHES.take_per_frame(frames);
    let e: Vec<f64> = crate::watch::early_asks().iter().map(|&n| n as f64 / frames).collect();
    let a: Vec<f64> = crate::watch::asks().iter().map(|&n| n as f64 / frames).collect();
    let h: Vec<f64> = crate::draw::HEAP_SPLIT.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames).collect();
    let s: Vec<f64> = crate::shadow::send_stats().iter().map(|&n| n as f64 / frames).collect();
    crate::slowmake::line(frames);
    tracing::info!(
        "preparing per frame, the submitting thread: {:.1} ms asking the write watch ({:.1} of them finding what to ask), {:.1} putting the title's bytes under flights' \
         writes, {:.1} in the lists' steps (refreshes {:.1} in {:.0} flushes of {:.0}, {:.0} of them known to copy nothing, {:.0} on \
         several threads, {:.1} one at a time in {:.0} before shader writes; copies and fills {:.1}, the refreshes before copies among them), {:.1} snapshots, {:.1} for copies in the \
         card's memory, {:.1} sending the lists (VICTORY_LIGHT_REFRESH is {}); ahead of these {:.1} waiting for the submission lock, {:.1} \
         planning steps done on the card, {:.1} waiting for flights, {:.1} the heaps' records and what is swept; at the end {:.1} waiting \
         for the heaps' records; asked early by a thread of its own {:.0} pieces of 2 MiB, {:.1} ms (VICTORY_ASK_EARLY)",
        ms[0],
        ms[8],
        ms[1],
        ms[2],
        ms[6],
        f[0],
        f[1],
        f[2],
        f[3],
        ms[9],
        ms[10] * 1e6,
        ms[7],
        ms[3],
        ms[4],
        ms[5],
        if crate::watch::light() { "on" } else { "off" },
        ms[11],
        ms[12],
        ms[13],
        ms[14],
        ms[15],
        e[0],
        e[1] / 1e3,
    );
    tracing::info!(
        "asking about title memory per frame, all threads: {:.0} kernel askings over {:.0} MB ({:.1} ms, {:.0} pages of 4 KiB found \
         written, {:.0} askings refused); {:.0} questions about holes; view ranges: {:.0} answered by their \
         bits, {:.0} by the guards whole, {:.0} block by block; {:.0} blocks made read-only, {:.0} opened by ourselves; {:.1} ms \
         waiting for the guards, {:.1} ms changing protections in {:.0} calls ({:.0} blocks opened by the calls that open: VICTORY_OPEN_RUNS joins runs); pages taken for the card: {:.1} MB compared, {:.1} MB of them \
         as they were, {:.1} MB to go up in {:.0} runs (VICTORY_SEND_CHANGED)",
        a[0],
        a[1] / 1024.0,
        a[11] / 1e6,
        a[12],
        a[10],
        a[9],
        a[2],
        a[3],
        a[4],
        a[5],
        a[6],
        a[7] / 1e6,
        a[8] / 1e6,
        a[13],
        a[14],
        s[0] / 1048576.0,
        s[1] / 1048576.0,
        s[2] / 1048576.0,
        s[3],
    );
    let inc = crate::draw::HEAP_INC.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::info!(
        "the pass over the heap's views per frame: {:.1} ms looking at slots, {:.1} their copies' spans and refreshes, {:.1} textures; the \
         first two beside the recording (VICTORY_HEAP_PASS_ASIDE), {:.1} ms waited for at the lists' close{}",
        h[0],
        h[1],
        h[2],
        aside::WAITED.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames,
        if inc[3] > 0.0 {
            format!(
                "; VICTORY_HEAP_INCREMENTAL: {:.0} slots looked at in full, {:.0} skipped by their marks ({:.1} of them looked at in full \
                 after all), {:.2} passes of which {:.2} gave the last pass's refreshes again, {:.1} ms in the passes",
                inc[0],
                inc[1],
                inc[2],
                inc[3],
                inc[4],
                inc[5] / 1e6,
            )
        } else {
            String::new()
        },
    );
    crate::watch::union_line(frames);
    crate::shadow::upd_line(frames);
    crate::cores::burn_line(frames);
    burn::line(frames);
    crate::declare::line(frames);
    crate::watch::writes_line(frames);
    crate::heapfeed::line(frames);
}

/// The lines of the features that came with the merge of the fork, per
/// frame, for the frame-rate line (every build; each says nothing unless its
/// switch is on or counts something).
pub(super) fn submit_split_line(frames: f64) {
    lean::line(frames);
    crate::shadow::refresh_split_line(frames);
    lean::walks_line(frames);
    sets::line(frames);
    ask_line::line(frames);
    watch_lazy::line(frames);
    fills_early::line(frames);
    send_thread::line(frames);
    crate::shadow::wide_line(frames);
    beside::line(frames);
    crate::job_times::line(frames);
    let [first, again] = [0, 1].map(|i| HEAP_SYNC_FIRST[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if first + again > 0.0 {
        tracing::info!(
            "the heaps' records begun as a submission took the lock, per frame (VICTORY_HEAP_SYNC_FIRST=1): {first:.1}, and \
             {again:.1} begun again after a wait for flights"
        );
    }
}
