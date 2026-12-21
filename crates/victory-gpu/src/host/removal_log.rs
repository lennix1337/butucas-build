//! What is logged when the device is removed: the context text, the last
//! notes of the lists, the DRED switches, the fault address decoding and the
//! per-submission data of `Host::removal_data`.
//! Runs on the thread that saw the removal (usually the send or relay thread).
//! Debug aid only; it reads state kept by `flight_trail` and `lists`.

use super::*;

/// When a poll of the host device last found it alive ([`now_us`] plus one;
/// 0: none yet). Kept by the awake thread (`awake.rs`: it asks the device each
/// time a send it made has run, some 500 times a second while the title
/// submits), so that the first failure of a removal can be placed within a few
/// milliseconds. The passes that poll while they make views or textures
/// (`draw.rs`) notice a removal after it happened, wherever it was in the
/// frame: what they were doing is no sign of its cause.
pub(super) static LAST_ALIVE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A poll of the host device found it alive.
pub(crate) fn note_alive() {
    LAST_ALIVE_US.store(now_us() + 1, Ordering::Relaxed);
}

/// What the submitting thread was doing when the host device went, the
/// pipeline library's state, and the trail. Flights already sent may still
/// be on the card even when this thread is between submissions.
pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let alive = match LAST_ALIVE_US.load(Ordering::Relaxed) {
        0 => "no poll of the awake thread found the device alive".to_string(),
        at => format!("the device was last found alive {:.1} ms before this line (the awake thread's poll)", ms(at - 1)),
    };
    let phase = match SUBMITTING[0].load(Ordering::Relaxed) {
        0 => "between submissions",
        1 => "preparing a submission",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote",
    };
    let mut text = format!(
        "the submitting thread was {phase}, of {} lists, for {:.1} ms; {alive}; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::library_removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        STARTED.load(Ordering::Relaxed),
        FINISHED.load(Ordering::Relaxed),
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
    }
    let sweeps = SWEEP_TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if !sweeps.is_empty() {
        let _ = write!(text, "; the last {} idle sweeps, newest last:", sweeps.len());
        for (at, thread, what) in sweeps.iter() {
            let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
        }
    }
    text
}

/// Says [`removal_context`] in the log, once: called by whoever finds the
/// host device removed.
pub(crate) fn log_removal_context() {
    // Held to the end: a second thread that finds the device removed waits here until the first has said all,
    // so its own failure does not end the run with the data half said.
    static SAID: Mutex<bool> = Mutex::new(false);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if std::mem::replace(&mut *said, true) {
        return;
    }
    // The runtime's own data first and in every build: the context below reads the pipeline
    // library's file (up to 2 s of page-ins on a PC short of memory), and the run ends at the
    // first failure that reports (the removal of the 4th of December: its context line never
    // came out).
    if let Some(host) = host() {
        // SAFETY: a plain query.
        let reason = unsafe { host.device.GetDeviceRemovedReason() }.err().map_or(0, |e| e.code().0 as u32);
        let mut data = host.removal_data(&[]);
        // A removal the runtime calls "unknown" (no hang, no fault, no page fault) leaves no
        // faulting address: the card's memory as the system counted it is the one number that
        // tells a card that was full (the 4th of December removals ran at 9+ of 12 GB with the PC
        // short of memory) from a fault of ours. It is asked here, after the removal, which the
        // adapter still answers.
        if let Some([own, shared]) = host.video_memory_groups() {
            data.push_str(&format!(
                "; card memory in use {} of {} MB (PC's shared {} of {} MB)",
                own[1] >> 20,
                own[0] >> 20,
                shared[1] >> 20,
                shared[0] >> 20
            ));
        }
        tracing::error!(
            reason = format_args!("{reason:#x}"),
            id = "E-GPU-HOST-DEVICE-REMOVED-DATA",
            "device-removed data{}",
            if data.is_empty() { "; none" } else { &data }
        );
    }
    if trail_on() {
        tracing::error!(id = "E-GPU-HOST-WHEN-HOST-DEVICE-WENT", "when the host device went: {}", removal_context());
    }
}

/// Time spent in submissions since the last frame-rate line, in
/// microseconds: preparing them on the CPU (title memory copies, texture
/// detiling), then waiting for the GPU.
pub(super) static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// After submissions: shader-written ranges compared and copied back into
/// title memory (microseconds, bytes that differed), since the last
/// frame-rate line.
pub(super) static COPY_BACK: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(0), std::sync::atomic::AtomicU64::new(0)];

/// The card's clock, for the frame line of every run, in microseconds since
/// the last one: how long the card had nothing of ours queued; how much of
/// that while the thread that holds the submission lock was working (the
/// card idle behind us: preparing and copying back are done with the card
/// standing); and how long that thread stood waiting for the card.
///
/// Every send of lists to the queue is followed by a signal on a fence of
/// the clock's own ([`Host::card_sent`]). A thread of the clock waits for
/// the newest signal and notes the moment the card reached it with nothing
/// newer sent; the next send ends that idle stretch.
pub(super) static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the thread that holds the submission lock: the microseconds it has
/// worked so far (preparing, copying back; not its waits for the card), and
/// since when it works now ([`now_us`] plus one; 0: it does not).
pub(super) static WORKING: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The thread that holds the submission lock starts (`on`) or stops
/// working; whether it worked until now.
pub(super) fn working(on: bool) -> bool {
    let now = now_us() + 1;
    let since = WORKING[1].swap(if on { now } else { 0 }, Ordering::Relaxed);
    if since != 0 {
        WORKING[0].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
    since != 0
}

/// [`WORKING`] as of now: microseconds worked so far.
pub(super) fn worked() -> u64 {
    let since = WORKING[1].load(Ordering::Relaxed);
    let now = if since != 0 { (now_us() + 1).saturating_sub(since) } else { 0 };
    WORKING[0].load(Ordering::Relaxed) + now
}

/// The last value the host queue's fence was told to reach (a signal is sent
/// right after the flight's lists; the value is noted just before it, so it
/// may be one the card is still to be given). What a landing that runs on a
/// queue of its own waits for ([`signalled`]).
pub(super) static LAST_SIGNALLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The host queue's fence and the last value signalled on it: a queue that
/// waits for it runs after every flight submitted so far (flights not yet
/// recorded into the host queue are not in it).
pub(crate) fn signalled() -> Option<(ID3D12Fence, u64)> {
    let host = host()?;
    Some((host.fence.clone(), LAST_SIGNALLED.load(Ordering::Acquire)))
}

/// The thread that holds the submission lock stood waiting for the card
/// from `since` until now ([`CARD_CLOCK_US`]).
pub(super) fn stood(since: std::time::Instant) {
    CARD_CLOCK_US[2].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// Whether device-removed data is on (`VICTORY_D3D12_DRED`, diagnostics
/// builds).
pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_DRED") && !dred_faults() && !dred_light())
}

/// `VICTORY_D3D12_DRED=light` (off unless exactly `light`, read once, every build):
/// automatic breadcrumbs and the faulting address, without per-command marker texts or the
/// debug layer. The runtime's counters still cost work; this is for a diagnostic run. List
/// names are set once at creation, so a report from another thread can identify them too.
pub(crate) fn dred_light() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_D3D12_DRED").is_some_and(|v| v == "light"))
}

/// The faulting address of a removed device, asked for in every build: a removal the driver does
/// not log (no timeout event, no driver line) names itself only through this and the device's
/// state. Page-fault data keeps the recent allocations' names and ranges, no breadcrumbs, so it
/// costs next to nothing (`VICTORY_D3D12_DRED=faults` of a diagnostics build was kept on while
/// the title played). `VICTORY_D3D12_DRED=0` leaves it off.
pub(crate) fn dred_page_faults() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_D3D12_DRED").is_none_or(|v| v != "0"))
}

/// Any of the three.
pub(crate) fn dred_any() -> bool {
    dred_on() || dred_light() || dred_faults()
}

/// Whether only the faulting address of a removed device is kept
/// (`VICTORY_D3D12_DRED=faults`): no breadcrumbs, no markers and no texts, so
/// it costs next to nothing and can stay on while the title is played.
pub(crate) fn dred_faults() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("VICTORY_D3D12_DRED").is_some_and(|v| v == "faults")
    })
}

/// For adapters without device-removed data (the software one): the pipelines
/// bound in the failed submission's lists, plus the last commands noted in
/// diagnostics builds (`VICTORY_D3D12_DRED`).
pub(super) fn last_notes(runs: &[&HostList]) -> String {
    let mut text = String::new();
    let mut pipes = std::collections::BTreeSet::new();
    for r in runs {
        let guard = r.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        for p in guard.iter() {
            if !pipes.contains(p) {
                pipes.insert(p.clone());
            }
        }
    }
    if !pipes.is_empty() {
        let shown: Vec<&str> = pipes.iter().take(16).map(|name| name.as_ref()).collect();
        text.push_str(&format!(
            "; pipelines in failed lists ({} unique of {} lists): {}",
            pipes.len(),
            runs.len(),
            shown.join(", ")
        ));
    }
    #[cfg(feature = "diagnostics")]
    {
        for (i, r) in runs.iter().enumerate() {
            let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
            for (n, _) in notes.iter().rev().take(6).rev() {
                text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
            }
        }
    }
    text
}

/// Some runtimes (Intel #2484) return DRED's GPU VA cut to 48 bits.
/// Normalize only the diagnostic lookup; retain the reported raw address.
pub(super) fn sign_extended_fault(va: u64) -> Option<u64> {
    (va >> 47 == 1).then_some(va | 0xffff_0000_0000_0000)
}

#[cfg(test)]
#[test]
pub(super) fn dred_fault_address_sign_extension() {
    assert_eq!(sign_extended_fault(0xb802_1004_0000), Some(0xffff_b802_1004_0000));
    assert_eq!(sign_extended_fault(0x8000_0000_0000), Some(0xffff_8000_0000_0000));
    assert_eq!(sign_extended_fault(0xffff_ffff_ffff), Some(u64::MAX));
    for va in [0, 0x7fff_ffff_ffff, 0xffff_b802_1004_0000, 0x1_8000_0000_0000] {
        assert_eq!(sign_extended_fault(va), None);
    }
    #[cfg(feature = "diagnostics")]
    assert_eq!(fault_in(0xffff_b802_1004_0000, (0xffff_b802_1000_0000, 0x10_0000)), " (fault at source +0x40000)");
}

/// Where the faulting address `va` lies against a range `(start, bytes)` a
/// command reads (diagnostics).
#[cfg(feature = "diagnostics")]
pub(super) fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    match va.checked_sub(start) {
        None => format!(" (fault {:#x} below its source)", start - va),
        Some(offset) if offset < bytes => format!(" (fault at source +{offset:#x})"),
        Some(offset) => format!(" (fault {:#x} past its source's end)", offset - bytes),
    }
}

/// The commands that may have been running where a list stopped at
/// command `done`: those between the barriers around it (work between
/// barriers overlaps on the GPU), by kind, and what the markers just
/// before them say (`HostList::note_op`: diagnostics builds with
/// device-removed data on).
/// For a list that stopped at command `done`: what the indirect executions
/// there ran, from the one before it to the next barrier (four at most), and
/// what the heap slots their user data names hold now.
#[cfg(feature = "diagnostics")]
pub(super) fn indirects_around(history: &[D3D12_AUTO_BREADCRUMB_OP], done: usize, all: &indirects::Shared) -> String {
    let indirect = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT;
    let all = all.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    let mut shown = 0;
    let mesh = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_DISPATCHMESH;
    for (at, op) in history.iter().enumerate().skip(done.saturating_sub(1)) {
        if shown == 4 || (at > done && *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER) {
            break;
        }
        if !indirect(op) && !mesh(op) {
            continue;
        }
        shown += 1;
        let direct = mesh(op);
        let nth = if direct { indirects::before(history, at, mesh) } else { indirects::before(history, at, indirect) };
        let Some((what, words)) = all.nth(nth, direct) else {
            continue;
        };
        text.push_str(&format!("; command {at} ran {what}"));
        for (word, slot, what) in crate::descriptor::host::describe_slots(words) {
            text.push_str(&format!(", word {word} slot {slot}: {what}"));
        }
    }
    text
}

pub(super) fn in_flight(history: &[D3D12_AUTO_BREADCRUMB_OP], markers: &[(u32, String)], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    // From just before the command the GPU had not finished: the first
    // twelve after the barrier named draws long done when a list of 79
    // mesh draws stopped at its 45th (run 41).
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or("no marker", |(_, s)| s.as_str());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
    }
    text
}

impl Host {
    /// With `VICTORY_D3D12_DRED`: the faulting address and the allocations
    /// it lies in (by the names we give them) or the title memory copy just
    /// below it; for each list that did not finish, the command it stopped
    /// at and what the draws and dispatches in flight there run (or, in
    /// lists that never started, the pipelines they bind).
    pub(super) fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            return String::new();
        };
        let mut text = String::new();
        // What the runtime says the removal was (hung, faulted, page fault), when it knows: the
        // device's own reason is the same HRESULT whichever it was.
        if let Ok(two) = self.device.cast::<ID3D12DeviceRemovedExtendedData2>() {
            // SAFETY: a plain query.
            let state = unsafe { two.GetDeviceState() };
            text.push_str(&format!("; device state {}", match state.0 {
                1 => "hung",
                2 => "fault",
                3 => "page fault",
                _ => "unknown",
            }));
        }
        let mut fault_va = None;
        // SAFETY: the outputs are the runtime's, valid while the device
        // lives; nodes are walked as linked, histories have their counts.
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
                && fault.PageFaultVA != 0
            {
                let raw = fault.PageFaultVA;
                let va = sign_extended_fault(raw).unwrap_or(raw);
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {raw:#x}"));
                if va != raw {
                    text.push_str(&format!(" (read as {va:#x}: the runtime gave the address without its sign-extended top 16 bits)"));
                }
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
                #[cfg(feature = "diagnostics")]
                text.push_str(&crate::book::at_loss(va));
            }
            // The plain output: the extended one (with marker texts) came
            // back without stopped lists on this host.
            if !(dred_on() || dred_light()) {
                return text;
            }
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            // Every list's progress (done/count), in the runtime's order.
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.list.raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.list.raw()) == list);
                    let named = [
                        (!p.pCommandListDebugNameW.is_null()).then(|| p.pCommandListDebugNameW.to_string().unwrap_or_default()),
                        (!p.pCommandListDebugNameA.is_null()).then(|| {
                            std::ffi::CStr::from_ptr(p.pCommandListDebugNameA.cast()).to_string_lossy().into_owned()
                        }),
                    ]
                    .into_iter()
                    .flatten()
                    .next()
                    .unwrap_or_default();
                    text.push_str(&format!(" of \"{named}\""));
                    // Not one of the caller's: by the name.
                    #[cfg(feature = "diagnostics")]
                    let by_name = list_number(&named).and_then(|n| {
                        let all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                        all.get(&n).map(|(notes, pipelines, _)| (notes.upgrade(), pipelines.upgrade()))
                    });
                    #[cfg(feature = "diagnostics")]
                    let indirects = run.map(|r| r.indirects.clone()).or_else(|| {
                        let n = list_number(&named)?;
                        LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner()).get(&n)?.2.upgrade()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    #[allow(clippy::type_complexity)]
                    let by_name: Option<(Option<()>, Option<std::sync::Arc<Mutex<std::collections::BTreeSet<std::sync::Arc<str>>>>>)> = None;
                    #[cfg(feature = "diagnostics")]
                    let noted = run.map(|r| r.notes.clone()).or_else(|| by_name.as_ref().and_then(|b| b.0.clone()));
                    let bound = run.map(|r| r.pipelines.clone()).or_else(|| by_name.as_ref().and_then(|b| b.1.clone()));
                    // The k-th marker command is the k-th note.
                    #[cfg(feature = "diagnostics")]
                    let markers: Vec<(u32, String)> = noted.map_or_else(Vec::new, |notes| {
                        let notes = notes.lock().unwrap_or_else(|e| e.into_inner());
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    let markers: Vec<(u32, String)> = Vec::new();
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = fault_va;
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    }
                    #[cfg(feature = "diagnostics")]
                    if let Some(indirects) = indirects {
                        text.push_str(&indirects_around(history, done as usize, &indirects));
                        text.push_str(&crate::rt::card_counts());
                    }
                    // (Without markers a list that stopped midway says what
                    // it may have been at only by what it binds.)
                    if (done == 0 || markers.is_empty())
                        && let Some(bound) = bound
                    {
                        let pipelines = bound.lock().unwrap_or_else(|e| e.into_inner());
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        #[cfg(feature = "diagnostics")]
        text.push_str(&crate::indirect::trace::last());
        text
    }
}
