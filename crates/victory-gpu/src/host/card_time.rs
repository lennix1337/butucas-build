//! The card's time per host list, cheaply (`VICTORY_GPU_TIMING_LISTS=1`,
//! read in [`on`]; diagnostics builds only, off by default, live through
//! `VICTORY_AB`; also on with `VICTORY_GPU_TIMING` or
//! `VICTORY_GPU_TIMING_LITE`). `ab` builds stamp the same way for
//! `VICTORY_AB_SHADERS` alone, which takes the queues' busy time of each
//! phase ([`phase_begin`], [`phase_busy_ms`]) and prints none of the lines here.
//! In a diagnostics build the preludes a send thread records
//! (`VICTORY_RECORD_BEHIND`) are not stamped, as that switch is then off; in an
//! `ab` build it stays as the player has it, and those preludes' time is in
//! neither arm's sum.
//!
//! `VICTORY_GPU_TIMING` runs and times each list on its own, which makes the
//! frame it measures another frame, and both it and the lite mode stamp and
//! name every command, which costs the recording threads a string and a
//! marker a command (some 36,000 a frame). What is asked here is coarser and
//! leaves the frame as it was: two timestamps in each host list (its first
//! and its last command) and two in the state prelude that runs ahead of it,
//! resolved by the list itself when it closes, read when the list has
//! landed, before its reset. No submission is split, waited for or flushed
//! for it: the reads ride on the landing that happens anyway
//! (`list::recycle`, and the submission's own wait when the late wait is
//! off).
//!
//! Where the bytes are: a query heap of four timestamps and a read-back
//! buffer of 32 bytes per host list, made the first time the list is
//! stamped and kept with it; the card writes the 32 bytes, the PC reads them
//! once per landing; nothing goes back to the card. A read-back buffer is a
//! committed resource, so each takes a 64 KiB block of PC memory: some
//! 600 lists alive is about 40 MB, a diagnostics cost only.
//!
//! Every host list is a direct or a compute list (`two_queues::Engine`),
//! and both queue types take timestamps; the layer's copy queues carry none
//! of these lists, so no copy-queue support needs asking.
//!
//! What the line says: per queue, the lists and preludes a frame, their sum
//! and the longest one (with the number of pipelines it drew with and the
//! first of them), and the time the queue was busy with them (the union of
//! their spans on the card's clock, so overlapping or back-to-back lists
//! count once) against the window's span. What the union does not see: the
//! other lists of a submission (card steps, handoffs, timeline stamps, the
//! card copies' passes), which are not host lists.
//!
//! The spans are not read in card order: with the late wait on, a landed
//! list is read only when `land` lets it go, `bury_lag()` submissions later,
//! while a list run through the synchronous `Host::execute` is read at once,
//! after everything before it has settled. So the window keeps every span it
//! read and the union is taken in `line`, sorted, not built as they come (a
//! running "latest end" would count nothing of the lagged lists read after
//! such a list). A window holds the spans read in it, not the spans the card
//! ran in it: the last `bury_lag()` submissions of one window are read in the
//! next, a few frames in five seconds; the first start and the last end come
//! from the same spans, so the percentage stays a share of what was counted.

use std::sync::Mutex;
use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::{HostList, async_compute, host, two_queues};

/// `VICTORY_GPU_TIMING_LISTS=1`, or either per-command timing: the stamps
/// above go into every host list recorded from then on.
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if crate::asked_for!("VICTORY_GPU_TIMING_LISTS") || super::timing() || super::stamps::pass_trace() {
        return true;
    }
    crate::pipeline::ab_shaders::on()
}

/// The list's start stamp is in its current recording.
const STARTED: u8 = 1;
/// The list's close resolved its two stamps.
const RESOLVED: u8 = 2;
/// The prelude's start stamp is in the prelude being recorded.
const PRELUDE_STARTED: u8 = 4;
/// The prelude's close resolved its two stamps.
const PRELUDE_RESOLVED: u8 = 8;
/// The prelude ran on the direct queue (a compute list's direct prelude).
const PRELUDE_DIRECT: u8 = 16;

/// The query heap's slots: the list's start and end, the prelude's.
const SLOTS: u32 = 4;

/// A heap of [`SLOTS`] timestamps and the read-back buffer they resolve into.
pub(super) type ListStamps = (ID3D12QueryHeap, ID3D12Resource);

fn make() -> Option<ListStamps> {
    let device = &host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(SLOTS) * 8,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation on our device.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: SLOTS, NodeMask: 0 },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
    }
    Some((heap?, back?))
}

impl HostList {
    /// The list's heap and buffer, made the first time it is stamped; none
    /// with the switch off.
    fn list_stamps(&self) -> Option<&ListStamps> {
        // (Not before the host is: a `None` made then would stay.)
        if !on() || host().is_none() {
            return None;
        }
        self.list_stamps.get_or_init(make).as_ref()
    }

    /// The list was made or reset (`reset`: it was; `false`: it was left
    /// open, empty, and its start stamp, if it has one, still stands): the
    /// stamp before its first command.
    pub(super) fn stamp_start(&self, reset: bool) {
        if reset {
            self.list_stamped.store(0, Ordering::Release);
        } else {
            self.list_stamped.fetch_and(STARTED, Ordering::AcqRel);
            return;
        }
        if let Some((heap, _)) = self.list_stamps() {
            // the switch is on here: start making `card_split`'s stamp lists
            #[cfg(feature = "diagnostics")]
            super::card_split::prepare();
            // SAFETY: an open, empty list and our heap.
            unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0) };
            self.list_stamped.fetch_or(STARTED, Ordering::AcqRel);
        }
    }

    /// The list is about to close: the stamp after its last command, and the
    /// two resolved. Only if its start was stamped: a list begun with the
    /// switch off (a live flip) has nothing to measure from.
    pub(super) fn stamp_end(&self) {
        #[cfg(feature = "diagnostics")]
        if self.marked.swap(false, Ordering::AcqRel) {
            // SAFETY: an open list with an event of `VICTORY_MARKS` open.
            unsafe { self.list.EndEvent() };
        }
        if self.list_stamped.load(Ordering::Acquire) & STARTED == 0 {
            return;
        }
        let Some((heap, back)) = self.list_stamps.get().and_then(Option::as_ref) else { return };
        // SAFETY: an open list, our heap and read-back buffer.
        unsafe {
            self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            self.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, back, 0);
        }
        self.list_stamped.fetch_or(RESOLVED, Ordering::AcqRel);
    }

    /// The list's prelude `list` was just reset (`end` false) or is about to
    /// close (`end` true); `direct`: it runs on the direct queue.
    ///
    /// # Safety
    ///
    /// `list` is open and not executing.
    pub(super) unsafe fn stamp_prelude(&self, list: &ID3D12GraphicsCommandList, end: bool, direct: bool) {
        if !end {
            self.list_stamped.fetch_and(!(PRELUDE_STARTED | PRELUDE_RESOLVED | PRELUDE_DIRECT), Ordering::AcqRel);
            if let Some((heap, _)) = self.list_stamps() {
                // SAFETY: the caller's open list, our heap.
                unsafe { list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 2) };
                self.list_stamped.fetch_or(PRELUDE_STARTED, Ordering::AcqRel);
            }
            return;
        }
        if self.list_stamped.load(Ordering::Acquire) & PRELUDE_STARTED == 0 {
            return;
        }
        let Some((heap, back)) = self.list_stamps.get().and_then(Option::as_ref) else { return };
        // SAFETY: the caller's open list, our heap and read-back buffer
        // (bytes 16..32, which the list's own resolve does not write).
        unsafe {
            list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, 3);
            list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 2, 2, back, 16);
        }
        let direct = if direct { PRELUDE_DIRECT } else { 0 };
        self.list_stamped.fetch_or(PRELUDE_RESOLVED | direct, Ordering::AcqRel);
    }

    /// Adds the list's and its prelude's card times to the sums (after the
    /// list ran, before its reset).
    pub(crate) fn report_list_time(&self) {
        let bits = self.list_stamped.load(Ordering::Acquire);
        if bits & (RESOLVED | PRELUDE_RESOLVED) == 0 {
            return;
        }
        let Some((_, back)) = self.list_stamps.get().and_then(Option::as_ref) else { return };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: SLOTS as usize * 8 };
        // SAFETY: a read-back buffer of four ticks the landed list resolved into.
        let ticks: [u64; 4] = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return;
            }
            let t = std::ptr::read_unaligned(data.cast::<[u64; 4]>());
            back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            t
        };
        let queue = self.engine as usize;
        if bits & PRELUDE_RESOLVED != 0 {
            let on = if bits & PRELUDE_DIRECT != 0 { 0 } else { queue };
            ran(on, true, ticks[2], ticks[3], String::new);
        }
        if bits & RESOLVED != 0 {
            ran(queue, false, ticks[0], ticks[1], || {
                let pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                let first: Vec<&str> = pipelines.iter().take(2).map(|p| &p[..p.len().min(80)]).collect();
                format!("{} pipelines: {}", pipelines.len(), first.join(", "))
            });
        }
    }
}

/// The sums of one kind on one queue since the last line.
#[derive(Default)]
struct Kind {
    count: u64,
    ticks: u64,
    longest: u64,
    /// What the longest list drew with.
    longest_what: String,
}

/// Per queue since the last line.
#[derive(Default)]
struct Queue {
    /// Host lists, then preludes.
    kinds: [Kind; 2],
    /// Every span read in the window, (start, end) in card ticks, in the
    /// order read (not the card's order, see the module comment). Some
    /// hundreds a frame, a few tens of thousands of 16 bytes a window.
    spans: Vec<(u64, u64)>,
    /// Individual lists for the opt-in QPC report; the normal union above
    /// remains complete even when only the longest lists are printed.
    trace: Vec<(u64, u64, bool)>,
}

/// Direct, then compute (`two_queues::Engine as usize`).
static SUMS: Mutex<[Queue; 2]> = Mutex::new([const { Queue::new() }; 2]);

impl Queue {
    const fn new() -> Self {
        const NONE: Kind = Kind { count: 0, ticks: 0, longest: 0, longest_what: String::new() };
        Queue { kinds: [NONE, NONE], spans: Vec::new(), trace: Vec::new() }
    }

    /// The union of the spans in ticks (overlapping and back-to-back spans
    /// count once), with the earliest start and the latest end; sorts the
    /// spans. Called on a window already taken out of [`SUMS`].
    fn union(&mut self) -> (u64, u64, u64) {
        self.spans.sort_unstable();
        let Some(&(first, _)) = self.spans.first() else { return (0, 0, 0) };
        let mut busy = 0;
        // The run being merged; sorted by start, its end is also the latest
        // end so far.
        let (mut run_start, mut run_end) = self.spans[0];
        for &(start, end) in &self.spans[1..] {
            if start <= run_end {
                run_end = run_end.max(end);
            } else {
                busy += run_end - run_start;
                (run_start, run_end) = (start, end);
            }
        }
        busy += run_end - run_start;
        (busy, first, run_end)
    }
}

/// The lengths, in microseconds, the gaps between lists are told by.
const GAPS: [u32; 8] = [0, 2, 5, 10, 20, 50, 200, 1000];

impl Queue {
    /// The gaps of [`Queue::union`] (which sorted the spans), by [`GAPS`]: how many, microseconds.
    fn gaps(&self, us: impl Fn(u64) -> f64) -> [(f64, f64); 8] {
        let mut out = [(0.0, 0.0); 8];
        let Some(&(_, mut end)) = self.spans.first() else { return out };
        for &(start, to) in &self.spans[1..] {
            if start > end {
                let gap = us(start - end);
                let k = GAPS.iter().rposition(|&from| gap >= f64::from(from)).unwrap_or(0);
                out[k].0 += 1.0;
                out[k].1 += gap;
            }
            end = end.max(to);
        }
        out
    }
}

/// A list (`prelude` false) or prelude ran on `queue` from `start` to `end`
/// (card ticks); `what` names it if it is the longest of the window.
fn ran(queue: usize, prelude: bool, start: u64, end: u64, what: impl FnOnce() -> String) {
    // A stamp the card never wrote reads 0 or a value before the start.
    if start == 0 || end < start || queue > 1 {
        return;
    }
    if let Some(spans) = PHASE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        spans[queue].push((start, end));
    }
    // (only a diagnostics build prints the sums, and drains them by it)
    if !cfg!(feature = "diagnostics") {
        return;
    }
    let ticks = end - start;
    let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let q = &mut sums[queue];
    let k = &mut q.kinds[usize::from(prelude)];
    k.count += 1;
    k.ticks += ticks;
    if ticks > k.longest {
        k.longest = ticks;
        k.longest_what = what();
    }
    q.spans.push((start, end));
    if super::stamps::pass_trace() {
        q.trace.push((start, end, prelude));
    }
}

/// The spans read since [`phase_begin`], direct then compute; `None` while no phase is counted.
static PHASE: Mutex<Option<[Vec<(u64, u64)>; 2]>> = Mutex::new(None);

/// A counted phase of a comparison of shader sets begins (`VICTORY_AB_SHADERS`).
pub(crate) fn phase_begin() {
    *PHASE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Default::default());
}

/// No phase is counted (a comparison is held): nothing is kept.
pub(crate) fn phase_drop() {
    *PHASE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Each queue's busy ms (the union of its spans) in what was read since [`phase_begin`]; `None` if
/// no span was. A list is read when it lands, so the first and last of a phase are some frames off,
/// the same at both ends.
pub(crate) fn phase_busy_ms() -> Option<[f64; 2]> {
    let spans = PHASE.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    if spans.iter().all(Vec::is_empty) {
        return None;
    }
    let mut queue = 0;
    Some(spans.map(|spans| {
        let mut q = Queue { spans, ..Queue::new() };
        let ms = frequency(queue).map_or(0.0, |rate| q.union().0 as f64 * 1e3 / rate as f64);
        queue += 1;
        ms
    }))
}

/// The ticks a second of `queue`'s timestamps (the queues may differ).
fn frequency(queue: usize) -> Option<u64> {
    static RATE: [std::sync::OnceLock<Option<u64>>; 2] = [const { std::sync::OnceLock::new() }; 2];
    *RATE[queue].get_or_init(|| {
        // SAFETY: plain queries on live queues.
        unsafe {
            if queue == two_queues::Engine::Compute as usize {
                async_compute::state()?.queue.GetTimestampFrequency().ok()
            } else {
                host()?.queue.GetTimestampFrequency().ok()
            }
        }
        .filter(|&f| f > 0)
    })
}

/// The periodic line (every five seconds, beside the copies' line), and the
/// sums begun again. Nothing is printed with nothing stamped.
pub(crate) fn line(frames: f64) {
    let mut taken = {
        let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
        // The next window starts with room for as many spans as this one
        // had, so the pushes under the lock rarely grow the vector.
        let next = sums.each_ref().map(|q| Queue {
            spans: Vec::with_capacity(q.spans.len()),
            trace: Vec::with_capacity(q.trace.len()),
            ..Queue::new()
        });
        std::mem::replace(&mut *sums, next)
    };
    let frames = frames.max(1.0);
    // The direct queue's lists' union and span in ms, for `card_split`.
    let mut direct = None;
    for (i, q) in taken.iter_mut().enumerate() {
        if q.kinds.iter().all(|k| k.count == 0) {
            continue;
        }
        let Some(rate) = frequency(i) else { continue };
        let ms = |ticks: u64| ticks as f64 * 1e3 / rate as f64;
        // Sorted and merged here, outside the lock.
        let (busy, first_start, last_end) = q.union();
        let span = last_end.saturating_sub(first_start);
        if i == 0 {
            direct = Some((ms(busy), ms(span)));
        }
        let gaps = q.gaps(|ticks| ms(ticks) * 1e3);
        let gaps: Vec<String> = GAPS
            .iter()
            .enumerate()
            .map(|(k, from)| format!("from {from} us {:.1} of {:.2} ms", gaps[k].0 / frames, gaps[k].1 / 1e3 / frames))
            .collect();
        tracing::info!("between the lists of that queue the card had none of them to do, per frame, by how long: {}", gaps.join(", "));
        let kind = |k: &Kind| {
            format!(
                "{:.1} a frame, {:.2} ms a frame, the longest {:.2} ms",
                k.count as f64 / frames,
                ms(k.ticks) / frames,
                ms(k.longest)
            )
        };
        tracing::info!(
            "the card's time by host list (VICTORY_GPU_TIMING_LISTS), {} queue: busy {:.2} ms a frame, {:.0} % of the {:.0} ms between the first start and the last end; lists {} ({}); preludes {}",
            if i == 0 { "direct" } else { "compute" },
            ms(busy) / frames,
            if span > 0 { 100.0 * busy as f64 / span as f64 } else { 0.0 },
            ms(span),
            kind(&q.kinds[0]),
            q.kinds[0].longest_what,
            kind(&q.kinds[1])
        );
        if super::stamps::pass_trace() {
            // One calibration every report window; projecting earlier GPU
            // ticks assumes a stable queue frequency over that window.
            let mut gpu = 0;
            let mut pc = 0;
            let calibrated = if i == two_queues::Engine::Compute as usize {
                async_compute::state().is_some_and(|s| {
                    // SAFETY: queries the same compute queue that ran these lists.
                    unsafe { s.queue.GetClockCalibration(&mut gpu, &mut pc) }.is_ok()
                })
            } else {
                host().is_some_and(|h| {
                    // SAFETY: queries the same direct queue that ran these lists.
                    unsafe { h.queue.GetClockCalibration(&mut gpu, &mut pc) }.is_ok()
                })
            };
            if calibrated {
                let qpc_hz = super::stamps::qpc_hz();
                q.trace.sort_unstable_by_key(|&(from, to, _)| std::cmp::Reverse(to.saturating_sub(from)));
                let count = q.trace.len();
                for &(from, to, prelude) in q.trace.iter().take(32) {
                    let first = super::stamps::gpu_qpc(from, (gpu, pc), (gpu, pc), (qpc_hz, rate));
                    let last = super::stamps::gpu_qpc(to, (gpu, pc), (gpu, pc), (qpc_hz, rate));
                    if let (Some(start_qpc), Some(end_qpc)) = (first, last) {
                        tracing::info!(target: "victory_gpu::gpu_pass",
                            "gpu pass v1 kind=list queue={} frame_hint=0 label={} start_qpc={start_qpc} end_qpc={end_qpc} qpc_hz={qpc_hz} selected=longest_32_of_{count}",
                            if i == 0 { "direct" } else { "compute" }, if prelude { "prelude" } else { "title_list" });
                    }
                }
                // Inter-list gaps can hold other layer GPU work. Report them
                // as uncovered intervals, never as proven engine idle time.
                let mut gaps = Vec::new();
                let mut previous = 0;
                for &(from, to) in &q.spans {
                    if previous != 0 && from > previous {
                        gaps.push((previous, from));
                    }
                    previous = previous.max(to);
                }
                gaps.sort_unstable_by_key(|&(from, to)| std::cmp::Reverse(to - from));
                for (from, to) in gaps.into_iter().take(8) {
                    let first = super::stamps::gpu_qpc(from, (gpu, pc), (gpu, pc), (qpc_hz, rate));
                    let last = super::stamps::gpu_qpc(to, (gpu, pc), (gpu, pc), (qpc_hz, rate));
                    if let (Some(start_qpc), Some(end_qpc)) = (first, last) {
                        tracing::info!(target: "victory_gpu::gpu_pass",
                            "gpu pass v1 kind=gap queue={} frame_hint=0 label=host_list_uncovered start_qpc={start_qpc} end_qpc={end_qpc} qpc_hz={qpc_hz} selected=longest_8_uncovered",
                            if i == 0 { "direct" } else { "compute" });
                    }
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    super::card_split::line(frames, direct);
    #[cfg(not(feature = "diagnostics"))]
    let _ = direct;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The union counts back-to-back and overlapping spans once.
    #[test]
    fn busy_is_the_union() {
        let mut q = Queue::new();
        q.spans = vec![(100, 200), (150, 250), (250, 260), (300, 400), (120, 180)];
        assert_eq!(q.union(), (260, 100, 400));
    }

    /// A span read after later ones (a synchronous list read at once while
    /// the landed lists before it wait out the bury lag) still counts whole.
    #[test]
    fn spans_read_out_of_order_count_whole() {
        let mut q = Queue::new();
        // The synchronous list, read first, ran last on the card.
        q.spans = vec![(1000, 1100), (100, 200), (300, 400), (500, 600)];
        assert_eq!(q.union(), (400, 100, 1100));
    }

    /// A span inside an earlier, longer one does not end the run early.
    #[test]
    fn a_contained_span_keeps_the_longer_end() {
        let mut q = Queue::new();
        q.spans = vec![(100, 500), (150, 200), (450, 600)];
        assert_eq!(q.union(), (500, 100, 600));
        let mut empty = Queue::new();
        assert_eq!(empty.union(), (0, 0, 0));
    }
}
