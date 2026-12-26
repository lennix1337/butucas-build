//! The relay: lands flights in order. It fetches what shaders wrote from the
//! card, merges and hands it back to title memory (`RelayBack`), does the
//! read-backs, writes the values and signals the fences.
//! Runs on `victory-relay`. Guards rule 2: what we still owe title memory
//! is settled before the title is told. See docs/render/06-landing.md.
//! Neighbours: `line`, `settle`, `read_backs`, `land`.

use super::*;

#[derive(Debug, PartialEq, Eq)]
enum FenceWake {
    Complete,
    Pending,
    Removed,
    Failed,
}

/// A fence may signal its event on removal; an unrelated or stale event
/// may also wake the waiter. Only the actual non-sentinel fence value can
/// authorize reading, retiring or reusing what the card held.
fn fence_wake(status: windows::Win32::Foundation::WAIT_EVENT, completed: u64, target: u64) -> FenceWake {
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    if status != WAIT_OBJECT_0 && status != WAIT_TIMEOUT {
        FenceWake::Failed
    } else if completed == u64::MAX {
        FenceWake::Removed
    } else if completed >= target {
        FenceWake::Complete
    } else {
        FenceWake::Pending
    }
}

/// Wait on an already registered fence event. The one-second slices check
/// for removal even when the driver never wakes the event. A live slow GPU
/// keeps waiting; an actual wait failure never authorizes a landing.
pub(super) fn wait_registered_fence(
    device: &ID3D12Device, fence: &ID3D12Fence, event: HANDLE, target: u64, what: &str,
) -> windows::core::Result<()> {
    use windows::Win32::Foundation::E_FAIL;
    let mut warned = std::time::Instant::now();
    loop {
        // SAFETY: the caller owns the live registered event and fence.
        let (status, completed) = unsafe { (WaitForSingleObject(event, 1000), fence.GetCompletedValue()) };
        match fence_wake(status, completed, target) {
            FenceWake::Complete => return Ok(()),
            FenceWake::Removed => {
                // SAFETY: a plain query of the same live device.
                unsafe { device.GetDeviceRemovedReason() }?;
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
            FenceWake::Failed => {
                tracing::error!(what, status = status.0, target, completed, "host fence wait failed");
                // SAFETY: a plain query of the same live device.
                unsafe { device.GetDeviceRemovedReason() }?;
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
            FenceWake::Pending => {
                // SAFETY: a plain query of the same live device.
                unsafe { device.GetDeviceRemovedReason() }?;
                if warned.elapsed() >= std::time::Duration::from_secs(10) {
                    tracing::warn!(what, target, completed, id = "E-GPU-HOST-FENCE-PENDING", "host fence still pending");
                    warned = std::time::Instant::now();
                }
            }
        }
    }
}

/// `VICTORY_LAND_SHORT` (on; `=0` off, read once, live with `VICTORY_AB`): what
/// a landing does with our own objects ([`Host::put_away`]: the card plan, the
/// lists of ours, the descriptor tables the title's lists named) is done after
/// the last write and signal of the batch, not between them
/// ([`Host::relay_land`]).
///
/// Read from the records of 24/12 (not replayed, not run in the game): in the
/// landing before the title's end fence that work was 0.07-0.13 ms ahead of the
/// fence.
fn land_short() -> bool {
    crate::toggled!("VICTORY_LAND_SHORT")
}

/// What the thread that lands flights fetches card copies' pieces with
/// ([`relay`]): a list, a fence and an event of its own (the host's are
/// behind the submission lock), and the memory the pieces come down to.
pub(super) struct RelayFetch {
    pub(super) list: Prelude,
    /// With [`relay_copy`]: the card's copy queue, which `list` is for.
    pub(super) queue: Option<ID3D12CommandQueue>,
    pub(super) fence: ID3D12Fence,
    pub(super) event: HANDLE,
    /// The last value signalled on `fence`.
    pub(super) sent: u64,
    /// Buffer, mapping, bytes.
    pub(super) buffer: Option<(ID3D12Resource, usize, u64)>,
    pub(super) fetch_idle: fetch_cache::Idle,
    /// Pieces caught while a later flight was writing them.
    pub(super) suspects: torn::Suspects,
    /// What earlier fetches brought of flights not landed yet.
    pub(super) had: crate::land::Had,
    /// With [`stall::on`]: stamps around the fetch, for `queue` (or the
    /// drawing queue without it). Made the first time the switch is on;
    /// `Some(None)` when the queue has none.
    pub(super) stall: Option<Option<stall::Stamps>>,
}

/// The relay fetch's fence, and the last value signalled on it, for the
/// freeze catcher (`crate::freeze`), which reads both from a thread of its
/// own: a fence's completed value is read without waiting.
pub(super) static RELAY_FENCE: OnceLock<FenceRef> = OnceLock::new();
pub(super) static RELAY_SENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A fence that more than one thread may read.
pub(super) struct FenceRef(pub(super) ID3D12Fence);
// SAFETY: D3D12 fences are free-threaded; only `GetCompletedValue` is called.
unsafe impl Send for FenceRef {}
// SAFETY: as above.
unsafe impl Sync for FenceRef {}

/// The thread that lands flights ([`relay`]): as soon as the card has run
/// the first flights of the line it takes them, with what follows them,
/// and does what they left to do ([`Host::relay_land`]); else it waits for
/// the card, or for a flight. It takes neither the submission lock nor
/// anything a caller of [`Host::settle`] may hold: resetting the landed
/// lists and looking at what queues hold are left to [`late_helper`].
pub(super) fn relay_worker() {
    crate::cores::keep_on_fast_cores("victory-relay");
    crate::placement::place_relay("victory-relay");
    // VICTORY_CORE_SPLIT=2: the last core.
    crate::cores::place_split("victory-relay", 2);
    let Some(host) = host() else {
        return;
    };
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!("no event for the thread that lands submissions sent ahead (VICTORY_RELAY=1)"));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        fetch_cache::trim_relay(&mut fetch);
        let next = {
            let mut line = line();
            loop {
                if line.is_empty() {
                    if let Some(timeout) = fetch_cache::relay_timeout(&fetch) {
                        let (held, _) = RELAY_MOVED.wait_timeout(line, timeout).unwrap_or_else(|e| e.into_inner());
                        drop(held);
                        fetch_cache::trim_relay(&mut fetch);
                        line = self::line();
                    } else {
                        line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    }
                    continue;
                }
                let fences: Vec<Option<u64>> = line
                    .items()
                    .iter()
                    .map(|l| match l {
                        Late::Run(flight) => Some(flight.fence),
                        _ => None,
                    })
                    .collect();
                // SAFETY: a plain query.
                let completed = unsafe { host.fence.GetCompletedValue() };
                if completed == u64::MAX {
                    drop(line);
                    log_pending_relay_failure();
                    fail(format_args!("the host fence reported device removal before relay landing"));
                }
                let n = landable(&fences, completed);
                if n == 0 {
                    // The first thing is a flight the card has not run.
                    break Err(fences[0].unwrap_or(0));
                }
                break Ok(line.take_ready_for_relay(n, card_steps::stage() > 0));
            }
        };
        match next {
            Ok(items) => host.relay_land(items, &mut fetch),
            Err(target) => {
                let waiting = std::time::Instant::now();
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(Some(target));
                // SAFETY: the host's fence and this thread's event.
                let waited = unsafe {
                    host.fence.SetEventOnCompletion(target, event).map(|()| {
                        let _wait = crate::freeze::fence_wait("host", host.fence.as_raw() as usize, target);
                        wait_registered_fence(&host.device, &host.fence, event, target, "relay")
                    })
                };
                match waited {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        log_pending_relay_failure();
                        fail(format_args!("relay fence wait failed: {e}"));
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)),
                }
                RELAY_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// A failed fence can stop the relay before `relay_land` gets the lists.
/// Report the queued flights in order while the line still owns them. Never
/// wait for a lock on this path: another thread may be reporting removal too.
fn log_pending_relay_failure() {
    use std::fmt::Write;

    const LIST_LIMIT: usize = 128;
    const PIPE_LIMIT: usize = 8;
    let text = if let Ok(line) = LINE.try_lock() {
        let mut text = String::new();
        let mut flights = 0;
        let mut total = 0;
        let mut sampled = 0;
        for item in line.items() {
            let Late::Run(flight) = item else { continue };
            flights += 1;
            total += flight.order.len();
            if sampled >= LIST_LIMIT { continue; }
            let _ = write!(text, "\n  submission {} fence {} ({} lists):", flight.number, flight.fence, flight.order.len());
            for (occurrence, &index) in flight.order.iter().take(LIST_LIMIT - sampled).enumerate() {
                sampled += 1;
                let list = flight.lists[index].host();
                let _ = write!(text, "\n    occurrence {occurrence} list {index} host {:p}", list.list.raw());
                if let Ok(pipelines) = list.pipelines.try_lock() {
                    let names: Vec<&str> = pipelines.iter().take(PIPE_LIMIT).map(|name| name.as_ref()).collect();
                    // Sorted shader names can exhaust the ordinary sample
                    // before a single internal RT/copy marker is reached.
                    let layers: Vec<&str> = pipelines.iter().map(|name| name.as_ref()).filter(|name: &&str| name.starts_with("[layer:")).take(PIPE_LIMIT).collect();
                    let _ = write!(text, ": {} pipelines, sample {names:?}, layer sample {layers:?}", pipelines.len());
                } else {
                    text.push_str(": pipeline names unavailable (lock busy or poisoned)");
                }
            }
        }
        format!("{flights} queued flights, {total} lists ({sampled} sampled; not a proof of which command faulted){text}")
    } else {
        "pending line unavailable (lock busy or poisoned)".into()
    };
    tracing::error!(id = "E-GPU-HOST-RELAY-PENDING", "relay fence failure: {text}");
}

/// [`relay`]: what shaders wrote to the declared ranges `back` of copies
/// in the PC's memory goes into title memory. As [`hand_back`], each byte
/// once, the pieces that differ found on several threads; but the merge is
/// `Shadow::relay_merge`, which does not write the copy, and the ranges
/// are not done with here (each flight's are, afterwards). In two steps:
/// what is to be looked through and what of it differs ([`RelayBack::look`],
/// which needs nothing that the fetch from the card's memory brings), and
/// the merge.
pub(super) struct RelayBack {
    pub(super) work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    pub(super) found: Option<Vec<Vec<(usize, usize)>>>,
}

pub(super) fn relay_hand_back(back: &[Declared]) -> RelayBack {
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = Vec::new();
        join_ranges(&mut spans, declared.iter().copied());
        for &(from, to) in &spans {
            shadow.relay_compared(from, to - from);
        }
        work.extend(spans.into_iter().map(|(from, to)| (shadow.clone(), from, to)));
    }
    RelayBack { work, found: None }
}

impl RelayBack {
    /// Looks the ranges through, once; its time counts as `stat`.
    pub(super) fn look(&mut self, stat: usize) {
        if self.work.is_empty() || self.found.is_some() {
            return;
        }
        let scanning = std::time::Instant::now();
        // Looked through without a lock: a piece that changes meanwhile (a
        // later flight writing, the title's bytes going in) is found now or
        // by that flight's landing, and the merge looks again under the
        // lock.
        self.found = Some(crate::shadow::find_all(&self.work));
        crate::land::spent(stat, scanning);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackScanUs, scanning.elapsed().as_micros() as u64);
    }

    /// What differs goes into title memory.
    pub(super) fn merge(mut self) {
        use crate::land;
        self.look(land::stat::SCAN);
        let Some(found) = self.found else {
            return;
        };
        let merging = std::time::Instant::now();
        let mut written: Vec<u64> = Vec::new();
        if land::on() {
            // Pieces in the same block of title memory in one job, in order.
            let pieces: Vec<(usize, usize, usize)> =
                found.iter().enumerate().flat_map(|(i, found)| found.iter().map(move |&(at, n)| (i, at, n))).collect();
            let start = |i: usize| self.work[i].0.span().0 as usize;
            let mut order: Vec<usize> = (0..pieces.len()).collect();
            order.sort_by_key(|&p| (start(pieces[p].0) + pieces[p].1) / crate::land::BLOCK);
            let titles = order.iter().map(|&p| (start(pieces[p].0) + pieces[p].1, pieces[p].2));
            let jobs = if land::borrowed() {
                let jobs = land::jobs_from(titles);
                if !order.is_empty() {
                    land::count(land::stat::BORROWED_CUTS, 1);
                    land::count(land::stat::BORROWED_BACK_PIECES, order.len() as u64);
                }
                jobs
            } else {
                let cut: Vec<_> = titles.collect();
                land::jobs(&cut)
            };
            let put: Vec<std::sync::atomic::AtomicU64> = self.work.iter().map(|_| Default::default()).collect();
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                let mut notes = land::Notes::default();
                for &p in &order[jobs[j].clone()] {
                    let (i, at, n) = pieces[p];
                    put[i].fetch_add(self.work[i].0.land_back(at, n, &mut notes), Ordering::Relaxed);
                }
                notes.flush();
                land::spent(land::stat::BACK_ALL, working);
            });
            land::count(land::stat::JOBS, jobs.len() as u64);
            written.extend(put.iter().map(|p| p.load(Ordering::Relaxed)));
        } else {
            let (mut now, mut title) = (Vec::new(), Vec::new());
            for ((shadow, ..), found) in self.work.iter().zip(found) {
                let merge = |(at, n)| shadow.relay_merge(at, n, &mut now, &mut title) as u64;
                written.push(found.into_iter().map(merge).sum());
            }
        }
        land::spent(land::stat::BACK, merging);
        for ((_, from, to), written) in self.work.iter().zip(written) {
            COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written as usize);
            let _ = (from, to);
        }
    }
}

/// Only select a full, single-copy block in the legacy landing plan. The
/// mask belongs to the *union* of all its compares, not the final hash.
/// Partial or unverified coverage anywhere leaves the old request intact.
fn subpage_masks(
    pieces: &[torn::Landed],
    plans: &[(&CardPlan, u64)],
    differs: &[u32],
) -> std::collections::BTreeMap<(u64, u32), u16> {
    let block = |p: &torn::Landed| (p.0.span().0 as usize + p.1) / crate::land::BLOCK;
    let mut eligible = std::collections::BTreeMap::new();
    for group in pieces.chunk_by(|a, b| block(a) == block(b)) {
        let [(shadow, lo, hi, _)] = group else { continue };
        if hi - lo == crate::land::BLOCK && (shadow.span().0 as usize + lo).is_multiple_of(crate::land::BLOCK) {
            eligible.insert((shadow.id(), shadow.card_piece_of(*lo)), subpage::Evidence::default());
        }
    }
    for &(plan, _) in plans {
        for range in plan.ranges.iter().filter(|r| !r.picked) {
            let first = range.span.first;
            let end = first + range.span.pieces;
            let id = range.shadow.id();
            for (&(_, piece), evidence) in eligible.range_mut((id, first)..(id, end)) {
                let (lo, hi) = range.shadow.card_piece(&range.span, piece - first);
                let full = hi.saturating_sub(lo) == crate::land::BLOCK;
                let word = if range.compared { differs.get((range.at + (piece - first)) as usize).copied() } else { None };
                evidence.note(full, word);
            }
        }
    }
    eligible
        .into_iter()
        .filter_map(|(key, e)| {
            let mask = subpage::bounded(e.mask()?);
            (mask != u16::MAX).then_some((key, mask))
        })
        .collect()
}

impl Host {
    /// The relay's own list, fence, event for [`Host::relay_card_back`].
    pub(super) fn make_relay_fetch(&self) -> Option<RelayFetch> {
        // SAFETY: plain object creation.
        let copying = relay_copy().then(|| unsafe {
            (|| -> windows::core::Result<(Prelude, ID3D12CommandQueue)> {
                let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                let list: ID3D12GraphicsCommandList =
                    self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                list.Close()?;
                let queue: ID3D12CommandQueue = self.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COPY,
                    Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                    ..Default::default()
                })?;
                Ok(((allocator, list), queue))
            })()
        });
        let (list, queue) = match copying {
            Some(Ok((list, queue))) => (list, Some(queue)),
            Some(Err(e)) => {
                tracing::warn!(error = %e, id = "E-GPU-HOST-COPY-QUEUE-WHAT-SHADERS", "no copy queue: what shaders wrote to the card's memory is fetched on the drawing queue");
                (self.make_prelude()?, None)
            }
            None => (self.make_prelude()?, None),
        };
        // SAFETY: plain objects of our own.
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            // For the freeze catcher's look at the queues (`Host::queue_fences`).
            let _ = RELAY_FENCE.set(FenceRef(fence.clone()));
            Some(RelayFetch {
                list,
                queue,
                fence,
                event,
                sent: 0,
                buffer: None,
                fetch_idle: Default::default(),
                suspects: torn::Suspects::default(),
                had: crate::land::Had::default(),
                stall: None,
            })
        }
    }

    /// [`relay`], on the thread that lands flights: for the plans of the
    /// flights being landed (the card has run them), the pieces their
    /// compares flagged are fetched, once each, with a list and a wait of
    /// this thread's own, and what shaders wrote in them goes into title
    /// memory (`Shadow::card_merge_relay`). As [`Host::card_back`], but:
    /// no submission lock; a piece flagged under one range of a plan is
    /// fetched under all ([`flagged_pieces`]); the fetch runs behind
    /// whatever was sent meanwhile, so it may bring a later flight's
    /// bytes, which that flight's landing then finds merged already; and
    /// nothing is sent back up. `plans` come with the value signalled behind
    /// their flight. `meanwhile` is called while the fetch is on its way, if
    /// there is one.
    pub(super) fn relay_card_back(&self, plans: &[(&CardPlan, u64)], fetch: &mut Option<RelayFetch>, meanwhile: &mut dyn FnMut()) {
        use crate::land;
        let gathering = std::time::Instant::now();
        let fixed = (CARD_DIFFERS.0.load(Ordering::Acquire), CARD_DIFFERS.1.load(Ordering::Acquire));
        let differs = if card_work_side() && fixed.0 != 0 {
            // Fixed when the work was made: no lock (`VICTORY_CARD_WORK_SIDE`).
            Some((fixed.0, (fixed.1 / 4) as usize))
        } else {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            work.as_ref().map(|work| (work.differs.1, (work.differs.2 / 4) as usize))
        };
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        if let (Some(fetch), Some(first)) = (fetch.as_mut(), plans.iter().map(|p| p.1).min()) {
            fetch.had.landing(first);
        }
        // SAFETY: the mapping of the results. The compares of these plans
        // have run, and their dwords are given to no other plan before these
        // are done with (`card_done`).
        let differs = differs.map(|(differs, dwords)| unsafe { std::slice::from_raw_parts(differs as *const u32, dwords) });
        if let Some(differs) = differs {
            // Pieces caught while a later flight was at them (`torn`).
            let suspects = fetch.as_ref().map(|f| &f.suspects);
            let mut seen = std::collections::HashSet::new();
            for &(plan, behind) in plans {
                plan.picked_found(differs);
                plan.marks_found(differs);
                let flags = plan
                    .ranges
                    .iter()
                    .filter(|r| !r.picked)
                    .flat_map(|r| {
                        (0..r.span.pieces).map(move |p| {
                            let flagged = !r.compared || differs.get((r.at + p) as usize).is_none_or(|&d| torn::flagged(d));
                            let wanted = suspects.map_or(flagged, |s| s.wanted((r.shadow.id(), r.span.first + p), flagged));
                            (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p, wanted)
                        })
                    });
                // VICTORY_RELAY_FLAG_KEYS (on, `=0` off, read once): retain only
                // positive keys instead of allocating a vector of every range's
                // flags first (a flag for every 64 KiB piece of every declared
                // range, a few thousand a frame, of which a few hundred are
                // wanted). Keep the union across ranges: a later partial
                // range can have an unflagged compare of the same piece.
                let fetched = if crate::toggled!("VICTORY_RELAY_FLAG_KEYS") {
                    flagged_pieces(flags)
                } else {
                    flagged_pieces(flags.collect::<Vec<_>>())
                };
                for r in plan.ranges.iter().filter(|r| !r.picked) {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    if upcheck::on() {
                        upcheck::declared(r.shadow.id(), r.span.from as usize, r.span.to as usize);
                    }
                    for p in flagged_in_range(&fetched, copy, r.span.first, r.span.pieces) {
                        hot::changed(&r.shadow, r.span.first + p);
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && !seen.contains(&(copy, lo, hi)) {
                            let key = (r.shadow.id(), r.shadow.span().0 as usize + lo, hi - lo);
                            if fetch.as_ref().is_some_and(|f| f.had.holds(behind, key)) {
                                land::count(land::stat::HAD, 1);
                                land::count(land::stat::HAD_BYTES, (hi - lo) as u64);
                                if land::skip_on() {
                                    continue;
                                }
                            }
                            if upcheck::on() {
                                upcheck::fetched(r.shadow.id(), lo);
                            }
                            seen.insert((copy, lo, hi));
                            pieces.push((r.shadow.clone(), lo, hi, total));
                            total += (hi - lo) as u64;
                        }
                    }
                    crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
                }
            }
        }
        // What was left out of a compare and has been committed since.
        for &(plan, _) in plans {
            for (shadow, lo, hi) in crate::lazy::unread::owed(&plan.unread) {
                let copy = std::sync::Arc::as_ptr(&shadow) as usize;
                if pieces.iter().any(|p| std::sync::Arc::as_ptr(&p.0) as usize == copy && p.1 == lo && p.2 == hi) {
                    continue;
                }
                pieces.push((shadow, lo, hi, total));
                total += (hi - lo) as u64;
            }
        }
        // What the CPU has not touched may stay on the card (`crate::lazy`).
        if crate::lazy::on() {
            crate::lazy::fetching(&mut pieces, |p| (p.0.clone(), p.1, p.2));
            total = 0;
            for piece in &mut pieces {
                piece.3 = total;
                total += (piece.2 - piece.1) as u64;
            }
        }
        if land::on() {
            // In the order they are landed, each byte of a copy once.
            let keys: Vec<land::Piece> =
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.id(), shadow.span().0 as usize + lo, hi - lo)).collect();
            total = 0;
            pieces = land::ordered(&keys)
                .into_iter()
                .map(|(i, title, len)| {
                    let shadow = &pieces[i].0;
                    let lo = title - shadow.span().0 as usize;
                    let at = total;
                    total += len as u64;
                    (shadow.clone(), lo, lo + len, at)
                })
                .collect();
        }
        // Filter only *after* the old lazy-landing decision and coalescing.
        // Those mechanisms still see and keep their original 64 KiB units.
        let masks = if land::on() && subpage::mode() != subpage::Mode::Off {
            differs.map_or_else(Default::default, |differs| subpage_masks(&pieces, plans, differs))
        } else {
            Default::default()
        };
        let policy = subpage::fetch_policy(!masks.is_empty());
        let cut_pages = policy == subpage::Fetch::Cut;
        if !masks.is_empty() {
            let full = total;
            let saved: u64 = masks.values().map(|mask| (16 - mask.count_ones()) as u64 * subpage::PAGE as u64).sum();
            subpage::budget(full, full - saved, cut_pages);
            if cut_pages {
                let mut retained = Vec::with_capacity(pieces.len());
                total = 0;
                for (shadow, lo, hi, _) in pieces {
                    let key = (shadow.id(), shadow.card_piece_of(lo));
                    if let Some(&mask) = masks.get(&key) {
                        for (first, end) in subpage::runs(mask) {
                            retained.push((shadow.clone(), lo + first, lo + end, total));
                            total += (end - first) as u64;
                        }
                    } else {
                        retained.push((shadow, lo, hi, total));
                        total += (hi - lo) as u64;
                    }
                }
                debug_assert_eq!(total, full - saved);
                pieces = retained;
            }
        }
        land::spent(land::stat::GATHER, gathering);
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        // On the copy queue a later flight may be at a piece while it is
        // fetched: the pieces come down whole, to be hashed.
        let check = (torn::on() && fetch.as_ref().is_some_and(|f| f.queue.is_some()))
            .then(|| torn::Check::new(plans.iter().map(|p| p.0), differs.unwrap_or_default(), &mut pieces));
        if let Some(check) = &check {
            total = check.total;
        }
        #[cfg(feature = "diagnostics")]
        for (shadow, lo, hi, _) in &pieces {
            traffic::moved(traffic::FETCHED, shadow.span(), std::iter::once((*lo, *hi)));
        }
        // The sends these flights ran behind, all a fetch on the copy queue
        // is known to have run behind.
        let behind = plans.iter().map(|p| p.0.sent_as).max().unwrap_or(0);
        if pieces.is_empty() {
            // Nothing to fetch: every send so far is older than the next
            // fetch, if that goes to the queue the sends went to.
            let after = match fetch.as_ref().is_some_and(|f| f.queue.is_some()) {
                true => behind,
                false => *QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()),
            };
            crate::shadow::relay_fetched(after);
            return;
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!("no list, fence or event to fetch what shaders wrote to the card's memory (VICTORY_RELAY=1)"));
        };
        f.fetch_idle.prepare(fetch_cache::Path::Relay, &mut f.buffer, total, &f.fence);
        if f.buffer.as_ref().is_none_or(|b| b.2 < total) {
            let size = total.next_multiple_of(16 << 20);
            f.buffer = self.shared_buffer(size).map(|(buffer, data)| (buffer, data as usize, size));
        }
        let Some((buffer, data, _)) = f.buffer.clone() else {
            fail(format_args!("no memory to fetch what shaders wrote to the card's memory ({total} bytes, VICTORY_RELAY=1)"));
        };
        f.sent += 1;
        RELAY_SENT.store(f.sent, Ordering::Release);
        let ((allocator, list), fence, event, sent) = (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let copy_queue = f.queue.clone();
        // With `VICTORY_CARD_STALL_TIME`: stamps at the fetch's first and
        // last copy, to tell a queue the card did not start from a slow copy
        // (`stall`). Off, the list is the one it was.
        let stamps = match stall::on() {
            true => f
                .stall
                .get_or_insert_with(|| match &copy_queue {
                    Some(queue) => stall::Stamps::make(&self.device, queue, D3D12_COMMAND_LIST_TYPE_COPY, 1),
                    None => stall::Stamps::make(&self.device, &self.queue, D3D12_COMMAND_LIST_TYPE_DIRECT, 1),
                })
                .clone(),
            false => None,
        };
        // With the stamps: when the list went to the queue, and when the
        // thread's own work beside the wait (`meanwhile`) was done.
        let submitted = std::cell::Cell::new(0u64);
        let free = std::cell::Cell::new(0u64);
        let waiting = std::time::Instant::now();
        // The flights the fetch runs behind: those in the line by now have
        // been given to the queue. On the copy queue, those landed here.
        // A flight enters the line when it is handed to the send thread, not
        // when that has put it on the queue, so on the host queue the target
        // is read first and the thread waited for after: every flight at or
        // below it was handed over before, and is on the queue by then. Read
        // the other way round, the fetch could claim to have run behind a
        // flight it overtook (and a landing would skip what that writes).
        let ahead = match copy_queue {
            Some(_) => 0,
            None => {
                let target = line().target();
                send_thread::wait_idle();
                target
            }
        };
        // SAFETY: the list's last run was waited for by this thread; live
        // buffers (the copies are held by the plans); the fence and the
        // event are this thread's.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                if let Some(stamps) = &stamps {
                    stamps.begin(&list, 0);
                }
                // VICTORY_FETCH_JOIN (on, `=0` off, read once): pieces of one copy
                // that touch in the copy and in the fetch buffer (`land::ordered`
                // numbers `at` as the running total, so pieces that touch in
                // title memory do) are one `CopyBufferRegion`: the same bytes
                // to the same places, a command and its recording less for each
                // piece that follows another.
                let join = crate::toggled!("VICTORY_FETCH_JOIN");
                let mut open: Option<(&std::sync::Arc<crate::shadow::Shadow>, u64, usize, usize)> = None;
                for (shadow, lo, hi, at) in check.as_ref().map_or(&pieces, |c| &c.copies) {
                    if join {
                        if let Some((was, to, from, n)) = &mut open
                            && std::sync::Arc::ptr_eq(was, shadow)
                            && *from + *n == *lo
                            && *to + *n as u64 == *at
                        {
                            *n += *hi - *lo;
                            continue;
                        }
                        if let Some((was, to, from, n)) = open.take() {
                            list.CopyBufferRegion(&buffer, to, &was.buffer, from as u64, n as u64);
                        }
                        open = Some((shadow, *at, *lo, *hi - *lo));
                    } else {
                        list.CopyBufferRegion(&buffer, *at, &shadow.buffer, *lo as u64, (*hi - *lo) as u64);
                    }
                }
                if let Some((was, to, from, n)) = open.take() {
                    list.CopyBufferRegion(&buffer, to, &was.buffer, from as u64, n as u64);
                }
                if let Some(stamps) = &stamps {
                    stamps.end(&list, 0);
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                let _fetching = crate::timeline::span("landing: fetching pieces");
                if let Some(queue) = &copy_queue {
                    if stamps.is_some() {
                        submitted.set(stall::now());
                    }
                    {
                        let _call = crate::freeze::call("ExecuteCommandLists (the relay's fetch, copy queue)", 0);
                        queue.ExecuteCommandLists(&lists);
                        queue.Signal(&fence, sent)?;
                    }
                    meanwhile();
                    if stamps.is_some() {
                        free.set(stall::now());
                    }
                    fence.SetEventOnCompletion(sent, event)?;
                    #[cfg(feature = "diagnostics")]
                    let _card = crate::timeline::card_wait(None);
                    let _phase = crate::freeze::enter("waiting for the card: a landing's fetch (copy queue)");
                    let _wait = crate::freeze::fence_wait("relay-fetch-copy", fence.as_raw() as usize, sent);
                    wait_registered_fence(&self.device, &fence, event, sent, "relay copy fetch")?;
                    return Ok(behind);
                }
                // In the order of the queue: the sends of title bytes so
                // far are ahead of this fetch, every later one behind it.
                // With `VICTORY_ASYNC_COMPUTE`: a flight up to `ahead` may still
                // run on the compute queue; the fetch waits for it.
                async_compute::before_fetch(self, ahead);
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                if stamps.is_some() {
                    submitted.set(stall::now());
                }
                {
                    let _call = crate::freeze::call("ExecuteCommandLists (the relay's fetch)", 0);
                    stamps::fetch(&self.queue, &lists);
                }
                let after = *order;
                drop(order);
                self.card_sent();
                {
                    let _call = crate::freeze::call("Signal (the relay's fetch)", 0);
                    self.queue.Signal(&fence, sent)?;
                }
                meanwhile();
                if stamps.is_some() {
                    free.set(stall::now());
                }
                fence.SetEventOnCompletion(sent, event)?;
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(None);
                let _phase = crate::freeze::enter("waiting for the card: a landing's fetch");
                let _wait = crate::freeze::fence_wait("relay-fetch-direct", fence.as_raw() as usize, sent);
                wait_registered_fence(&self.device, &fence, event, sent, "relay direct fetch")?;
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!("what shaders wrote to the card's memory could not be fetched ({e}, VICTORY_RELAY=1)")),
        };
        if let Some(stamps) = &stamps {
            // From the sending to the wake. What the thread did beside the
            // wait (`meanwhile`, with `land::on` a look through copies) after
            // the copy was done is its own part, not a late wake-up.
            stall::waited(stall::FETCH, submitted.get(), free.get(), stall::now(), stamps.ran(0));
        }
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            use crate::shadow::CARD_STATS;
            CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
            CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
            CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
            CARD_STATS[6].fetch_add(us, Ordering::Relaxed);
        }
        if snapshot_probe::on() {
            // SAFETY: this is the same mapped fetch buffer and the same
            // physical copy layout used by the following landing. The probe
            // independently checks completion and bounds before reading.
            unsafe {
                snapshot_probe::record(data, total, f.buffer.as_ref().map_or(0, |b| b.2), fence.GetCompletedValue(), sent,
                    check.as_ref().map_or(&pieces, |c| &c.copies));
            }
        }
        let merging = std::time::Instant::now();
        let _merging = crate::timeline::span("landing: merging fetched pieces");
        let mut written = 0;
        if land::on() {
            let borrowed = land::borrowed();
            let titles = pieces.iter().map(|(shadow, lo, hi, _)| (shadow.span().0 as usize + lo, hi - lo));
            let jobs = if borrowed {
                let jobs = land::jobs_from(titles);
                if !pieces.is_empty() {
                    land::count(land::stat::BORROWED_TITLES, 1);
                    land::count(land::stat::BORROWED_CARD_PIECES, pieces.len() as u64);
                    land::count(land::stat::BORROWED_CARD_JOBS, jobs.len() as u64);
                }
                jobs
            } else {
                let titles: Vec<_> = titles.collect();
                land::jobs(&titles)
            };
            let put = std::sync::atomic::AtomicU64::new(0);
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                if let Some(check) = &check {
                    for i in jobs[j].clone() {
                        // SAFETY: as below.
                        unsafe { check.look(i, data) };
                    }
                }
                let mut notes = land::Notes::default();
                let mut job_written = 0;
                let mut runs = 0;
                for run in pieces[jobs[j].clone()].chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0)) {
                    let addressed = run.iter().map(|(_, lo, hi, at)| (*lo, *hi, data + *at as usize));
                    let shadow = &run[0].0;
                    let audit = |lo| masks.get(&(shadow.id(), shadow.card_piece_of(lo))).copied();
                    let audit = (policy == subpage::Fetch::Audit)
                        .then_some(&audit as &dyn Fn(usize) -> Option<u16>);
                    if borrowed {
                        // SAFETY: the immutable run and the completed fetch
                        // stay owned by the relay until `land::each` joins.
                        // Both iterator passes give the same addresses.
                        job_written += unsafe { shadow.land_card_from(addressed, after, &mut notes, audit) };
                        runs += 1;
                    } else {
                        let addressed: Vec<_> = addressed.collect();
                        // SAFETY: the mapping of the fetched bytes, `total` of
                        // them; the copy into it has run, and the next waits
                        // for this call.
                        put.fetch_add(unsafe { shadow.land_card(&addressed, after, &mut notes, audit) }, Ordering::Relaxed);
                    }
                }
                if borrowed {
                    put.fetch_add(job_written, Ordering::Relaxed);
                    land::count(land::stat::BORROWED_RUNS, runs);
                }
                notes.flush();
                land::spent(land::stat::CARD_ALL, working);
            });
            land::count(land::stat::JOBS, jobs.len() as u64);
            written = put.into_inner();
        } else {
            let mut title = Vec::new();
            for (i, (shadow, lo, hi, at)) in pieces.iter().enumerate() {
                if let Some(check) = &check {
                    // SAFETY: as below.
                    unsafe { check.look(i, data) };
                }
                // SAFETY: the mapping of the fetched bytes, `total` of them;
                // the copy into it has run.
                let gpu = unsafe { std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo) };
                let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
                shadow.walls_merged(gpu.len(), merged);
                written += merged as u64;
            }
        }
        land::spent(land::stat::CARD, merging);
        COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
        if let Some(f) = fetch.as_mut() {
            if let Some(check) = &check {
                check.done(&mut f.suspects);
            }
            f.had.fetched(
                ahead,
                pieces.iter().map(|(shadow, lo, hi, _)| (shadow.id(), shadow.span().0 as usize + lo, hi - lo)),
            );
            let bytes = f.buffer.as_ref().map_or(0, |b| b.2);
            f.fetch_idle.finish(fetch_cache::Path::Relay, bytes, sent);
        }
        // Sends up to `after` are of no use to any later merge.
        crate::shadow::relay_fetched(after);
    }

    /// What landing a flight does with our own objects, its lists having run
    /// and its read-backs being made: the card plan's lists and results go
    /// back to the planner, the lists of ours to their pool, and the
    /// descriptor slots the title's lists named are free. Nothing here writes
    /// title memory and nothing the title is told hangs on it, so it may come
    /// after the telling ([`land_short`]).
    fn put_away(
        &self,
        card: Option<CardPlan>,
        own: Vec<card_steps::Taken>,
        lists: &mut [crate::list::Detached],
        stage: &mut dyn FnMut(&'static str),
    ) {
        stage("landing: read-backs, the card plan's work lock");
        if let Some(card) = card {
            self.card_done(card);
        }
        stage("landing: read-backs, the lists' own pools");
        for own in own {
            own.landed();
        }
        stage("landing: read-backs, releasing the lists' tables");
        for detached in lists {
            detached.release_tables();
        }
    }

    /// [`relay`], on the thread that lands flights: `items` are the first
    /// things of the line, flights the card has run and what follows them.
    /// What their shaders wrote goes into title memory (copies in the
    /// card's memory first, then the others, each byte once whichever
    /// flights declared it); then every flight's ranges are done with;
    /// then, in the line's order, each flight's read-backs, its
    /// bottom-of-pipe writes and the fence signals behind it. Title memory
    /// is complete before the title is told anything.
    pub(super) fn relay_land(&self, mut items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        resolve_cards(&mut items);
        #[cfg(feature = "ab")]
        crate::burn::spin(crate::toggled_off!("VICTORY_BURN_LAND"), 1);
        let landing = std::time::Instant::now();
        let mut early_at: Option<std::time::Instant> = None;
        let mut stage = crate::timeline::span("landing: what is to be looked through");
        // (`early_clean.rs`: the signals and writes in front of the first owing flight.)
        let early_stop = early_clean::tell(&items, landing, |name| stage.next(name));
        {
            let flights: Vec<&Flight> = items
                .iter()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight.as_ref()),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = flights.iter().flat_map(|f| f.order.iter().map(|&i| f.lists[i].host())).collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead (VICTORY_RELAY={}) of {} lists{}{}",
                        flights.len(),
                        if relay_exact() { 2 } else { 1 },
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                if workload_receipt::enabled() {
                    for flight in &flights { workload_receipt::observed(self, flight.fence, "relay"); }
                }
                let plans: Vec<(&CardPlan, u64)> = flights.iter().filter_map(|f| Some((f.card.as_ref()?, f.fence))).collect();
                // (Each byte once: the ranges are joined.)
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
                    for (shadow, ranges) in flight.back.iter().filter(|(shadow, _)| !shadow.carded()) {
                        match back.iter_mut().find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow)) {
                            Some((_, all)) => all.extend_from_slice(ranges),
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                let mut hand_back = relay_hand_back(&back);
                stage.next("landing: copies in the card's memory");
                self.relay_card_back(&plans, fetch, &mut || {
                    if crate::land::on() {
                        let _looking = crate::timeline::span("landing: looking through copies, beside the fetch");
                        hand_back.look(crate::land::stat::SCAN_BESIDE);
                    }
                });
                stage.next("landing: copies in the PC's memory");
                hand_back.merge();
                stage.next("landing: ranges done with");
                let finishing = std::time::Instant::now();
                // Only now, and flight by flight: a range another flight
                // in the air declared too stays closed to refreshes.
                for flight in &flights {
                    hot::landed(&flight.back);
                    for (shadow, ranges) in &flight.back {
                        shadow.copy_back_done(ranges);
                    }
                }
                crate::land::spent(crate::land::stat::DONE, finishing);
                if land_early() {
                    publish_land_early(&flights);
                    early_at = Some(std::time::Instant::now());
                }
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        // In the order given: what tells the title the card is done.
        stage.next("landing: read-backs, telling the title");
        let mut last = 0;
        let mut landed = Vec::new();
        // [`land_short`]: what of each flight is our own, put away when
        // everything has been told.
        let mut later = land_short().then(Vec::new);
        let mut telling = std::time::Instant::now();
        for (k, item) in items.into_iter().enumerate() {
            // Told before the merges ([`early_clean`] above).
            if k < early_stop && !matches!(item, Late::Run(_)) {
                continue;
            }
            telling = match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    // Named apart, so that a freeze says which of them stood
                    // (the freeze catcher names the innermost phase).
                    stage.next("landing: read-backs, texture and buffer copies into title memory");
                    for &i in &flight.order {
                        let list = flight.lists[i].host();
                        read_backs(list);
                        if packed_draw_proof::enabled() { list.packed_draw_landed(flight.fence, &self.fence, &self.device); }
                    }
                    if crate::fresh::armed() {
                        crate::fresh::own(&flight.readback_ranges, 0);
                    }
                    let ours = (flight.card.take(), std::mem::take(&mut flight.own));
                    match &mut later {
                        Some(later) => later.push(ours),
                        None => self.put_away(ours.0, ours.1, &mut flight.lists, &mut |name| stage.next(name)),
                    }
                    stage.next("landing: read-backs, telling the title");
                    landed.push((flight.lists, flight.order));
                    crate::land::spent(crate::land::stat::READ_BACKS, telling)
                }
                Late::Write(at, what, bytes) => {
                    stage.next("landing: telling the title, a bottom-of-pipe write");
                    publish_relay_write(&LINE, || {
                        what.write(at as *mut u8, bytes);
                        crate::fresh::own(&[(at, at + bytes)], 0);
                    });
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
                Late::Signal(fence, value) => {
                    stage.next("landing: telling the title, a fence signal");
                    crate::fence::set(fence.as_this(), value);
                    #[cfg(feature = "diagnostics")]
                    signal_age::set(fence.addr(), value, landing);
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
            };
        }
        // Texels held back while a mapping changed (`VICTORY_REMAP_LAND_LATER`):
        // one load when there are none.
        crate::texback::land_pending();
        // Everything is told ([`land_short`]). Before `FINISHED` and `bury`,
        // which take these for done with.
        if let Some(later) = later {
            telling = crate::land::spent(crate::land::stat::REST, telling);
            for ((card, own), (lists, _)) in later.into_iter().zip(&mut landed) {
                self.put_away(card, own, lists, &mut |name| stage.next(name));
            }
            telling = crate::land::spent(crate::land::stat::READ_BACKS, telling);
        }
        if last > 0 {
            FINISHED.fetch_max(last, Ordering::AcqRel);
            bury(last);
        }
        stage.next("landing: the rest");
        self.log_messages();
        crate::land::spent(crate::land::stat::REST, telling);
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
        {
            let mut line = line();
            if let Some(at) = early_at {
                LAND_EARLY_OUT.store(false, Ordering::Relaxed);
                let waiters = LAND_EARLY[3].swap(0, Ordering::Relaxed);
                LAND_EARLY[2].fetch_add(waiters * at.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            line.finish_relay_landing(landed);
        }
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
    }
}

#[cfg(test)]
mod fence_wake_tests {
    use super::{fence_wake, FenceWake};
    use windows::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};

    #[test]
    fn a_wait_is_not_a_completion_receipt() {
        assert_eq!(fence_wake(WAIT_OBJECT_0, 7, 8), FenceWake::Pending);
        assert_eq!(fence_wake(WAIT_TIMEOUT, 7, 8), FenceWake::Pending);
        assert_eq!(fence_wake(WAIT_OBJECT_0, 8, 8), FenceWake::Complete);
        assert_eq!(fence_wake(WAIT_TIMEOUT, 9, 8), FenceWake::Complete);
        assert_eq!(fence_wake(WAIT_OBJECT_0, u64::MAX, 8), FenceWake::Removed);
        assert_eq!(fence_wake(WAIT_FAILED, 9, 8), FenceWake::Failed);
    }
}
