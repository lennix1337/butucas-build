//! `Host::card_before` and its completion: the card work run before the
//! title's lists (compares, copies of changed pieces) and the done step that
//! hands the plan back.
//! Runs on the send thread; its plans come from the submit thread.
//! Guards rule 3. Neighbours: `card_work`, `card_steps`, `send_thread`.

use super::*;

impl Host {
    /// Before a submission's lists run, for copies in the card's memory
    /// ([`crate::shadow::cards`]; `taken`: what changed, taken already by the
    /// submitting thread, [`send_thread::card_behind`]): what changed on their CPU side since
    /// the last submission goes to their card side (a list of ours, run
    /// now; the submission's lists follow it on the queue), and the ranges
    /// this submission's shaders may write get a compare to run after its
    /// lists. `None` if there is nothing to do.
    ///
    /// `flown`: the submission is sent ahead with [`relay`]. Its compare
    /// then stores the hashes it makes (see [`flagged_pieces`] and
    /// `relay`).
    /// `picked`: ranges that may be written too, and ranges to look at
    /// (`crate::picked`).
    ///
    /// `compute`: the submission has compute lists (`VICTORY_ASYNC_COMPUTE`),
    /// which wait for the list that sends; `tail`: its last list is one, and
    /// the compare behind it is a compute list too, run on the compute queue.
    // Keep the two submission paths' state and ownership explicit.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn card_before(
        &self,
        declared: &[Declared],
        unmarked: &Unmarked,
        picked: &crate::picked::Ranges,
        flown: bool,
        compute: bool,
        tail: bool,
        taken: Option<CardTaken>,
        later: &mut send_thread::Later,
    ) -> Option<CardPlan> {
        use std::sync::Arc;
        if !crate::shadow::cards() {
            return None;
        }
        // The ranges this submission's shaders may write, per copy.
        let declared: Vec<Declared> = declared.iter().filter(|(shadow, _)| shadow.carded()).cloned().collect();
        let declared = if crate::picked::lands() { crate::picked::with(declared, &picked.written) } else { declared };
        // (Of a copy with a declared range here, that says it.)
        let looked: Vec<&crate::picked::Range> = if picked.looked.is_empty() {
            Vec::new()
        } else if declared.len() > 8 {
            let mut declared_set: ByCopy<()> = ByCopy::with_capacity_and_hasher(declared.len(), Default::default());
            for (s, _) in &declared {
                declared_set.insert(Arc::as_ptr(s) as usize, ());
            }
            picked
                .looked
                .iter()
                .filter(|l| !declared_set.contains_key(&(Arc::as_ptr(&l.0) as usize)))
                .collect()
        } else {
            picked.looked.iter().filter(|l| !declared.iter().any(|(s, _)| Arc::ptr_eq(s, &l.0))).collect()
        };
        // With the relay: the order of the queue is held from here until
        // what is taken is on the queue, and the taking is numbered.
        let (order, (sent_as, mut dirty)) = match taken {
            Some(taken) => (None, taken),
            None => {
                let mut order = relay().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
                let taken = card_taken(order.as_deref_mut());
                (order, taken)
            }
        };
        let clock = std::time::Instant::now();
        if declared.is_empty() && dirty.is_empty() && looked.is_empty() {
            return None;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let work = work.as_mut()?;
        absorb_returned(work);
        // The hash and compare within this submission must use the same
        // root layout, even when the diagnostics A/B phase changes at Present.
        let card_joined = pass_join();
        // With the store marks (`crate::marks`): the compare reads what the marks say of the
        // pieces only marked programs declared. Not with a compute queue's compare, nor with
        // `VICTORY_FETCH_CHECK` (which reads the hashes the compare gives of pieces it did not
        // read), nor without the compare's joined shader.
        let marks_at = (card_joined && crate::marks::loaded()).then(|| match crate::marks::address() {
            // SAFETY: a live buffer. (Without the marks' buffer the root view is a dummy.)
            0 => unsafe { work.differs.0.GetGPUVirtualAddress() },
            at => at,
        });
        let marking = card_joined
            && !compute
            && !tail
            && !torn::on()
            // (Lists of the compute queue, or of another queue, run beside the lists this compare
            // follows: their marks could be read and cleared while they are set.)
            && !async_compute::on()
            && !two_queues::on()
            && (crate::marks::using() || crate::marks::check())
            && crate::marks::address() != 0;
        let full_of = if marking { marks_plan::merged(unmarked, picked) } else { ByCopy::default() };
        // With the marks' census: the reasons of the pieces read whole, by copy.
        let census = crate::marks::census();
        let mut whys: ByCopy<marks_plan::Whys> = ByCopy::default();
        // A copy whose shader writes are declared for the first time gets
        // its bytes from before, whole.
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        let mut whole_set: ByCopy<()> = ByCopy::default();
        let mut dirty_set: Option<ByCopy<()>> = None;
        for shadow in declared.iter().map(|d| &d.0).chain(looked.iter().map(|l| &l.0)) {
            if shadow.card_make_before(|size| {
                let bytes = crate::shadow::card_hash_bytes(size);
                // With `VICTORY_UAV_POOL`: a piece of a block (`uav_pool`).
                let before = if uav_pool() { self.hash_buffer(bytes)? } else { self.uav_buffer_queued(bytes)? };
                name(&before, || "title buffer on the card, hashes of its pieces".into());
                Some(before)
            }) {
                let ptr = Arc::as_ptr(shadow) as usize;
                whole.push(shadow.clone());
                whole_set.insert(ptr, ());
                let present = if dirty.len() > 8 || dirty_set.is_some() {
                    let set = dirty_set.get_or_insert_with(|| {
                        let mut s = ByCopy::with_capacity_and_hasher(dirty.len() + 4, Default::default());
                        for (d, _) in &dirty {
                            s.insert(Arc::as_ptr(d) as usize, ());
                        }
                        s
                    });
                    set.insert(ptr, ()).is_some()
                } else {
                    dirty.iter().any(|(s, _)| Arc::ptr_eq(s, shadow))
                };
                if !present {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        card_part(CardPart::BytesFromBefore, clock);
        let mut used: Vec<(bool, Prelude)> = Vec::new();
        let mut looks = None;
        let mut up = None;
        // The value of `ld` behind the list that sends, for compute lists.
        let mut sent_ld: Option<u64> = None;
        // The bytes as they are now, whatever later submissions put there.
        let taking = crate::timeline::span("copies in the card's memory: taken");
        let began = std::time::Instant::now();
        if crate::marks::check() {
            for (shadow, ranges) in &dirty {
                for &(a, b) in ranges {
                    crate::marks::ours(shadow, shadow.card_run(a, b));
                }
            }
        }
        let mut own = if send::own() { send::take(self, &dirty) } else { None };
        lean::card_part(lean::CardPart::Take, began);
        if send_thread::placed_behind() {
            send_thread::took();
        }
        // Its memory, once the sends are the send thread's to record.
        let mut own_memory = None;
        taking.end();
        let clock = std::time::Instant::now();
        if !dirty.is_empty() {
            let Some(sync) = work.sync.pop().or_else(|| self.make_prelude()) else {
                fail(format_args!("no host list to bring host copies in the card's memory up to date"));
            };
            let _recording = crate::timeline::span("copies in the card's memory: the list");
            let (allocator, list) = &sync;
            // The pieces of a copy that are hashed behind its sends
            // (`joins`: those that touch as one).
            let hash_runs = |shadow: &Arc<crate::shadow::Shadow>, ranges: &[(usize, usize)], joins: bool| {
                let runs: Vec<crate::shadow::CardSpan> = if !whole_set.is_empty() && whole_set.contains_key(&(Arc::as_ptr(shadow) as usize)) {
                    vec![shadow.card_run(0, usize::MAX)]
                } else {
                    // (In order: the next of the same piece, of the
                    // tens of thousands there are, says nothing.)
                    let mut runs: Vec<crate::shadow::CardSpan> = Vec::new();
                    for run in ranges.iter().map(|&(a, b)| shadow.card_run(a, b)) {
                        match runs.last_mut() {
                            Some(last) if joins && (last.first, last.pieces) == (run.first, run.pieces) => last.to = last.to.max(run.to),
                            _ => runs.push(run),
                        }
                    }
                    runs
                };
                // The same pieces in fewer passes (`rehash_runs`).
                let runs = if joins { crate::shadow::joined_piece_runs(runs) } else { runs };
                CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                CARD_PASSES[1].fetch_add(runs.iter().map(|r| u64::from(r.pieces)).sum::<u64>(), Ordering::Relaxed);
                // (With the marks' check, the hash each piece has after it was sent up is kept
                // too, for a change someone else made not to be taken for a miss.)
                let base = crate::marks::check().then(|| crate::marks::base_of(shadow)).flatten();
                runs.into_iter()
                    .map(|mut run| {
                        if let Some(base) = base {
                            run.mark = (base + run.first) | crate::marks::WHOLE;
                        }
                        (run, 0)
                    })
                    .collect::<Vec<_>>()
            };
            // `VICTORY_SENDS_BEHIND`: recorded and sent by the send thread.
            let aside = later.is_behind() && send_thread::sends_behind() && !compute && !upcheck::on();
            let taken = if aside { own.take() } else { None };
            let recorded = if let Some(own) = taken {
                let recording = std::time::Instant::now();
                if upq::on() && own.needs_upload_bounce() {
                    let (memory, used) = own.source();
                    // SAFETY: as the sends below: live buffers, held until the
                    // submission has run.
                    up = unsafe { upq::send(self, &[(memory, 0, memory, used)], |_, _, _| {}) };
                }
                let (sends, memory) = own.apart(up.as_ref().and_then(upq::Slot::bounce).cloned());
                own_memory = Some(memory);
                // (View, hashes, size, spans.)
                type Pass = (u64, u64, u32, Vec<(crate::shadow::CardSpan, u32)>);
                let mut passes: Vec<Pass> = Vec::new();
                for (shadow, ranges) in &dirty {
                    let Some((_, before, _)) = shadow.card_sides() else {
                        continue;
                    };
                    let bytes: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                    crate::shadow::CARD_STATS[0].fetch_add(bytes, Ordering::Relaxed);
                    crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    traffic::moved(traffic::UP, shadow.span(), ranges.iter().copied());
                    if let Some(before) = before {
                        let runs = hash_runs(shadow, ranges, true);
                        if !runs.is_empty() {
                            // SAFETY: live buffers.
                            let (view, hashes) = unsafe { (shadow.buffer.GetGPUVirtualAddress(), before.GetGPUVirtualAddress()) };
                            passes.push((view, hashes, shadow.card_hash_size() as u32, runs));
                        }
                    }
                }
                let shadows: Vec<Arc<crate::shadow::Shadow>> = dirty.iter().map(|(shadow, _)| shadow.clone()).collect();
                let (root, pso) = work.pipeline(card_joined);
                let (root, pso) = (root.clone(), pso.clone());
                // SAFETY: a live buffer.
                let results = unsafe { work.differs.0.GetGPUVirtualAddress() };
                let wait = up.as_ref().map(upq::Slot::consumer);
                let (allocator, list) = (allocator.clone(), list.clone());
                later.push(move |host| {
                    // SAFETY: the list's last run finished (it came back to
                    // its pool after that); the copies, the memory they come
                    // from and the hashes are held until the submission this
                    // is ahead of has landed.
                    let sent = unsafe {
                        (|| -> windows::core::Result<()> {
                            allocator.Reset()?;
                            list.Reset(&allocator, None)?;
                            let mut probe = stamps::probe(&list);
                            sends.record(host, &list, &shadows, &mut probe);
                            list.SetComputeRootSignature(&root);
                            list.SetPipelineState(&pso);
                            list.SetComputeRootUnorderedAccessView(3, results);
                            if let Some(marks) = marks_at {
                                list.SetComputeRootUnorderedAccessView(4, marks);
                            }
                            for (view, hashes, size, runs) in &passes {
                                list.SetComputeRootShaderResourceView(1, *view);
                                list.SetComputeRootUnorderedAccessView(2, *hashes);
                                card_passes(&list, runs, *size, 0, card_joined);
                            }
                            stamps::mark(&mut probe, &list, crate::flight::P_SEND_HASHES);
                            stamps::finish(probe, &list);
                            list.Close()?;
                            if let Some((fence, value)) = &wait {
                                upq::wait_before(&host.queue, fence, *value);
                            }
                            paged_before(&host.queue, &HOST_PAGED);
                            stamps::sends(&host.queue, &[Some(list.cast()?)]);
                            Ok(())
                        })()
                    };
                    if let Err(e) = sent {
                        fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
                    }
                });
                lean::card_part(lean::CardPart::RecordSync, recording);
                Ok(())
            } else {
            // SAFETY: the list's last run finished (it ran ahead of a
            // submission that was waited for, and came back after that);
            // live buffers, and the ranges lie in them.
            unsafe {
                (|| -> windows::core::Result<()> {
                    let recording = std::time::Instant::now();
                    let clock = std::time::Instant::now();
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    let clock = card_part(CardPart::SendReset, clock);
                    if upcheck::on() {
                        looks = upcheck::record(self, list, &dirty);
                    }
                    // Every copy first, then one barrier call, then every
                    // pass: a wait between each copy and its pass had the
                    // card do them one after the other.
                    let mut sent = Vec::new();
                    let mut transitioned = Vec::new();
                    let mut probe = stamps::probe(list);
                    if let Some(own) = &own {
                        // With `upq`: the submission's own memory (the PC's)
                        // comes whole into a buffer of ours in the card's on
                        // the copy queue; the sends come from there.
                        if looks.is_none() && upq::on() && own.needs_upload_bounce() {
                            let (memory, used) = own.source();
                            up = upq::send(self, &[(memory, 0, memory, used)], |_, _, _| {});
                        }
                        let from = up.as_ref().and_then(upq::Slot::bounce);
                        own.record(self, list, &dirty, |shadow| looks.as_ref().is_some_and(|l| l.hold(shadow)), from, &mut probe);
                    }
                    let clock = card_part(CardPart::SendSends, clock);
                    // With `upq`: the PC's bytes come into a buffer of ours
                    // on the copy queue, and this list copies them from
                    // there (the card's memory), after a wait for that.
                    if own.is_none() && looks.is_none() && upq::on() {
                        let sides: Vec<_> = dirty.iter().map(|(shadow, _)| shadow.card_sides()).collect();
                        let mut ranges: Vec<upq::Range<'_>> = Vec::new();
                        for ((shadow, rs), side) in dirty.iter().zip(&sides) {
                            if let Some((Some(staging), _, _)) = side {
                                ranges.extend(rs.iter().map(|&(a, b)| (&shadow.buffer, a as u64, *staging, (b - a) as u64)));
                            }
                        }
                        up = upq::send(self, &ranges, |i, bounce, at| {
                            let (card, offset, _, bytes) = ranges[i];
                            list.CopyBufferRegion(card, offset, bounce, at, bytes);
                        });
                    }
                    for (shadow, ranges) in &dirty {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        if own.is_none() && up.is_none()
                            && let Some(staging) = staging
                        {
                            for &(a, b) in ranges {
                                list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64);
                            }
                        }
                        let bytes: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                        if own.is_none() && staging.is_some() {
                            crate::shadow::backing_audit::record(shadow, crate::shadow::backing_audit::Use::StagingPlan, bytes as usize);
                        }
                        crate::shadow::CARD_STATS[0].fetch_add(bytes, Ordering::Relaxed);
                        crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        traffic::moved(traffic::UP, shadow.span(), ranges.iter().copied());
                        if own.is_none() && before.is_some() && !ranges.is_empty() {
                            let raw = shadow.buffer.as_raw();
                            if !transitioned.contains(&raw) {
                                transitioned.push(raw);
                                sent.push(transition(
                                    &shadow.buffer,
                                    D3D12_RESOURCE_STATE_COPY_DEST,
                                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                                ));
                            }
                        }
                    }
                    if !sent.is_empty() {
                        list.ResourceBarrier(&sent);
                    }
                    let clock = card_part(CardPart::SendStates, clock);
                    let (root, pso) = work.pipeline(card_joined);
                    list.SetComputeRootSignature(root);
                    list.SetPipelineState(pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    if let Some(marks) = marks_at {
                        list.SetComputeRootUnorderedAccessView(4, marks);
                    }
                    #[cfg(feature = "diagnostics")]
                    let hashing = card_split::begin(list, card_split::PassSite::Hash, true);
                    for (shadow, ranges) in &dirty {
                        let (Some((_, Some(before), _)), size) = (shadow.card_sides(), shadow.card_hash_size()) else {
                            continue;
                        };
                        // No twin (it cost the card the copy's size again,
                        // 399 MB in run 75): `before` holds a 128-bit hash
                        // of each 64 KiB piece. The pieces just sent up are
                        // hashed again, all of them the first time; the
                        // compare after the lists hashes the declared
                        // pieces and flags those whose hash is another.
                        list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                        list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                        let runs = hash_runs(shadow, ranges, rehash_runs() || own.is_some());
                        card_passes(list, &runs, size as u32, 0, card_joined);
                    }
                    stamps::mark(&mut probe, list, crate::flight::P_SEND_HASHES);
                    stamps::finish(probe, list);
                    #[cfg(feature = "diagnostics")]
                    card_split::end(list, hashing);
                    let clock = card_part(CardPart::SendHashes, clock);
                    list.Close()?;
                    lean::card_part(lean::CardPart::RecordSync, recording);
                    // The previous submission's lists may still be on the way
                    // to the queue on the send thread (`VICTORY_SEND_THREAD`),
                    // and this list must come after them, as it always did:
                    // its bytes are newer than what they were prepared from.
                    // Nothing else puts lists on the host queue between
                    // submissions (the synchronous paths settle first, the
                    // relay's fetch runs after its flight's fence completed).
                    // This waits for the send thread only, and that thread
                    // never takes `QUEUE_ORDER`, so holding it here cannot
                    // deadlock.
                    send_thread::wait_idle();
                    if let Some(slot) = &up {
                        slot.before_consumer(&self.queue);
                    }
                    // With `VICTORY_ASYNC_COMPUTE`: it renews the hashes the
                    // compare of an earlier submission, on the compute queue,
                    // reads and writes, so it comes behind that one.
                    async_compute::before_sends(self, &dirty, &whole);
                    let executing = std::time::Instant::now();
                    // A hash buffer made just now (`VICTORY_RESIDENT_ASYNC`):
                    // the queue waits for its residency first.
                    paged_before(&self.queue, &HOST_PAGED);
                    stamps::sends(&self.queue, &[Some(list.cast()?)]);
                    if compute {
                        sent_ld = async_compute::signal_after(self);
                    }
                    lean::card_part(lean::CardPart::ExecuteSync, executing);
                    card_part(CardPart::SendClose, clock);
                    Ok(())
                })()
            }
            };
            if let Err(e) = recorded {
                fail(format_args!("host copies in the card's memory could not be brought up to date ({e})"));
            }
            used.push((false, sync));
        }
        drop(order);
        let clock = card_part(CardPart::ListThatSends, clock);
        if hot::rare() {
            for (shadow, ranges) in &dirty {
                for &(a, b) in ranges {
                    let run = shadow.card_run(a, b);
                    hot::sent(shadow, run.first, run.pieces);
                }
            }
        }
        let mut plan = CardPlan {
            ranges: Vec::new(),
            unread: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).collect(),
            lists: used,
            sent_as,
            looks,
            sends: own.map(send::Own::memory).or(own_memory),
            up,
            sent_ld,
            programs: if crate::marks::check() { unmarked.by.clone() } else { Vec::new() },
            views: if crate::marks::check() { unmarked.views.clone() } else { Vec::new() },
            results: 0,
        };
        work.plans += 1;
        plan.results = work.plans;
        work.turn();
        let begun = work.taken;
        let limit = work.limit();
        // Each byte once, as the copy-back joins the declared ranges. The
        // results go behind those of plans still in the air.
        let mut at = work.taken;
        // One physical whole-piece hash per copy per relay plan. Mode 2
        // updates the baseline; the relay already unions flags for all
        // partial declarations of a piece. No separate queue, picked
        // range, check, torn hash consumer or alternate hash layout.
        let share_compares = crate::switch::card_compare_share()
            && flown && relay()
            && !compute && !tail && !async_compute::on() && !two_queues::on()
            && picked.written.is_empty() && picked.looked.is_empty()
            && !crate::marks::check() && !torn::on() && subpage::mode() == subpage::Mode::Off;
        // What no processor code can read is not compared (`lazy::unread`):
        // only where the relay lands the flight, which looks at it again.
        let leave_unread = flown && relay() && !crate::marks::check() && !torn::on()
            && !async_compute::on() && !two_queues::on();
        let audit_on = crate::marks::blocker_audit();
        let mut blocker_audit = marks_plan::BlockerAudit::default();
        for (shadow, ranges) in &declared {
            let mut sorted = ranges.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            // Pieces more than one range of the copy lies in (see `crate::marks::split`).
            let shared = if marking && twin { marks_plan::shared(shadow, &spans) } else { Vec::new() };
            let mark_inputs = (marking && twin).then(|| {
                let full = full_of.get(&(std::sync::Arc::as_ptr(shadow) as usize)).map_or(&[][..], |v| &v[..]);
                crate::marks::SplitInputs::new(full, &shared)
            });
            let before = plan.unread.len();
            let parts: Vec<(usize, usize, bool)> = spans
                .into_iter()
                .flat_map(|(from, to)| crate::lazy::unread::parts(shadow, from, to, leave_unread, &mut plan.unread))
                .collect();
            // No compare will say what shaders write there: theirs, for the
            // learned declarations.
            for (copy, run) in plan.unread[before..].iter().map(|u| u.pieces()) {
                hot::assumed(copy, run);
            }
            for (from, to, fetch) in parts {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                hot::declared(shadow, span.pieces);
                let start = shadow.span().0 as usize;
                let mut take = |span: crate::shadow::CardSpan| {
                    let previous = if share_compares {
                        plan.ranges.last().filter(|p| p.compared && !p.picked && Arc::ptr_eq(&p.shadow, shadow))
                            .map(|p| (p.span, p.at))
                    } else { None };
                    let allocation = if twin && !fetch { card_work::compare_slots(previous, span, at, limit) } else { None };
                    let compared = allocation.is_some();
                    let (slot, shared, end) = allocation.unwrap_or((at, 0, at));
                    #[cfg(feature = "diagnostics")]
                    crate::origin::compared(compared, start + span.from as usize, span.pieces as usize);
                    plan.ranges.push(CardRange {
                        shadow: shadow.clone(),
                        declared: (start + span.from as usize, start + span.to as usize),
                        span,
                        at: slot,
                        compared,
                        shared_compare_prefix: shared,
                        picked: false,
                    });
                    at = end;
                    if shared != 0 {
                        card_work::SHARED_COMPARE[0].fetch_add(u64::from(shared), Ordering::Relaxed);
                        if shared == span.pieces {
                            card_work::SHARED_COMPARE[1].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    compared
                };
                // The pieces only marked programs declared are compared by their marks.
                if let Some(inputs) = &mark_inputs {
                    if let Some(parts) = crate::marks::split(shadow, &span, inputs) {
                        if census {
                            let whys = whys.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert_with(|| marks_plan::Whys::new(shadow, unmarked, picked));
                            marks_plan::census(shadow, &span, whys, &shared);
                        }
                        for part in parts {
                            let compared = take(part);
                            if audit_on && compared && (part.mark == crate::marks::NONE || part.mark & crate::marks::WHOLE != 0) {
                                let whys = whys.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert_with(|| marks_plan::Whys::new(shadow, unmarked, picked));
                                blocker_audit.observe(shadow, &part, whys, &shared);
                            }
                        }
                        continue;
                    }
                    if census {
                        crate::marks::count_whole("the copy has no place in the marks' space", "", shadow.id(), u64::from(span.pieces));
                    }
                } else if census && twin && crate::marks::loaded() {
                    crate::marks::count_whole(
                        "the submission does not read marks (a compute list, the tail, torn, async compute or two queues, or the use switched off)",
                        "",
                        shadow.id(),
                        u64::from(span.pieces),
                    );
                }
                let Some(runs) = hot::due(shadow, span.first, span.pieces).filter(|_| twin) else {
                    take(span);
                    continue;
                };
                for (first, n) in runs {
                    let (lo, _) = shadow.card_piece(&span, first - span.first);
                    let (_, hi) = shadow.card_piece(&span, first + n - 1 - span.first);
                    if let Some(part) = shadow.card_span(start + lo, start + hi) {
                        take(part);
                    }
                }
            }
        }
        for (shadow, from, len) in looked {
            let twin = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(span) = shadow.card_span(*from, from + len)
                && twin
                && at.saturating_add(span.pieces) <= limit
            {
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (*from, from + len),
                    span,
                    at,
                    compared: true,
                    shared_compare_prefix: 0,
                    picked: true,
                });
                at += span.pieces;
            }
        }
        if audit_on {
            blocker_audit.publish();
        }
        work.taken = at;
        if at > begun {
            work.live.insert(plan.results, (begun, at));
        }
        if plan.ranges.iter().any(|r| r.compared) {
            let comparing = std::time::Instant::now();
            // (Run behind the lists, so on their queue: a compute list for a
            // submission that ends in compute lists.)
            let (pool, engine) = if tail {
                (&mut work.check_compute, two_queues::Engine::Compute)
            } else {
                (&mut work.check, two_queues::Engine::Direct)
            };
            let Some(check) = pool.pop().or_else(|| self.make_prelude_of(engine)) else {
                fail(format_args!("no host list for the compare of host copies in the card's memory"));
            };
            let (allocator, list) = &check;
            // SAFETY: the list's last run finished (its submission was
            // waited for, and it came back after that); live buffers; the
            // compare's own root signature.
            let recorded = if later.is_behind() && !tail {
                // `VICTORY_RECORD_BEHIND`: what the passes name (view
                // addresses, hashes' addresses, spans, modes) is gathered
                // here, from the copies; the send thread records them and
                // closes the list. The copies stay in the plan until it has
                // landed, so the addresses stay valid.
                let mode_of = |r: &CardRange| if flown && !r.picked { 2 } else { 1 };
                // (View, hashes, size, mode, spans with their results.)
                type Pass = (u64, u64, u32, u32, Vec<(crate::shadow::CardSpan, u32)>);
                let mut passes: Vec<Pass> = Vec::new();
                let aimed = |r: &CardRange| -> Option<(u64, u64, u32)> {
                    let (Some((_, Some(before), _)), size) = (r.shadow.card_sides(), r.shadow.card_hash_size()) else {
                        return None;
                    };
                    // SAFETY: live buffers.
                    unsafe { Some((r.shadow.buffer.GetGPUVirtualAddress(), before.GetGPUVirtualAddress(), size as u32)) }
                };
                if card_joined {
                    let mut groups: Vec<(&CardRange, u32, Vec<(crate::shadow::CardSpan, u32)>)> = Vec::new();
                    for (r, physical) in plan.ranges.iter().filter_map(|r| r.physical_compare().map(|p| (r, p))) {
                        let mode = mode_of(r);
                        match groups.iter_mut().find(|(first, m, _)| Arc::ptr_eq(&first.shadow, &r.shadow) && *m == mode) {
                            Some((_, _, spans)) => spans.push(physical),
                            None => groups.push((r, mode, vec![physical])),
                        }
                    }
                    for (r, mode, spans) in groups {
                        let Some((view, hashes, size)) = aimed(r) else { continue };
                        CARD_PASSES[2].fetch_add(spans.len() as u64, Ordering::Relaxed);
                        passes.push((view, hashes, size, mode, spans));
                    }
                } else {
                    for (r, physical) in plan.ranges.iter().filter_map(|r| r.physical_compare().map(|p| (r, p))) {
                        let Some((view, hashes, size)) = aimed(r) else { continue };
                        CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                        passes.push((view, hashes, size, mode_of(r), vec![physical]));
                    }
                }
                let (root, pso) = work.pipeline(card_joined);
                let (root, pso) = (root.clone(), pso.clone());
                // SAFETY: a live buffer.
                let results = unsafe { work.differs.0.GetGPUVirtualAddress() };
                let (allocator, list) = (allocator.clone(), list.clone());
                let sent = list.cast::<ID3D12CommandList>();
                later.push(move |_| {
                    // SAFETY: the list's last run finished (it came back to
                    // its pool after that); the buffers are the plan's.
                    let recorded = unsafe {
                        allocator.Reset().and_then(|()| {
                            list.Reset(&allocator, None)?;
                            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                        pResource: std::mem::ManuallyDrop::new(None),
                                    }),
                                },
                            }]);
                            list.SetComputeRootSignature(&root);
                            list.SetPipelineState(&pso);
                            list.SetComputeRootUnorderedAccessView(3, results);
                            if let Some(marks) = marks_at {
                                list.SetComputeRootUnorderedAccessView(4, marks);
                            }
                            for (view, hashes, size, mode, spans) in &passes {
                                list.SetComputeRootShaderResourceView(1, *view);
                                list.SetComputeRootUnorderedAccessView(2, *hashes);
                                card_passes(&list, spans, *size, *mode, card_joined);
                            }
                            // (The marks the passes cleared are done with before a later list's
                            // programs mark again.)
                            if marks_at.is_some() {
                                marks_plan::barrier(&list);
                            }
                            list.Close()
                        })
                    };
                    if let Err(e) = recorded {
                        fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})"));
                    }
                });
                sent
            } else {
                // SAFETY: exclusive allocator/list reset after completion; live buffers and cached
                // compare pipeline with valid GPU virtual addresses.
                unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    // What the submission's shaders wrote, first.
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                pResource: std::mem::ManuallyDrop::new(None),
                            }),
                        },
                    }]);
                    let (root, pso) = work.pipeline(card_joined);
                    list.SetComputeRootSignature(root);
                    list.SetPipelineState(pso);
                    list.SetComputeRootUnorderedAccessView(3, work.differs.0.GetGPUVirtualAddress());
                    if let Some(marks) = marks_at {
                        list.SetComputeRootUnorderedAccessView(4, marks);
                    }
                    #[cfg(feature = "diagnostics")]
                    let comparing_on = card_split::begin(list, card_split::PassSite::Compare, !tail);
                    // (What is only looked at keeps its hashes: what
                    // changed there is the next declared range's to land.)
                    let mode_of = |r: &CardRange| if flown && !r.picked { 2 } else { 1 };
                    if card_joined {
                        // The ranges of one copy and one mode together, in
                        // the order each first appears (the results are
                        // told apart by their dwords, not by the order).
                        let mut groups: Vec<(&CardRange, u32, Vec<(crate::shadow::CardSpan, u32)>)> = Vec::new();
                        for (r, physical) in plan.ranges.iter().filter_map(|r| r.physical_compare().map(|p| (r, p))) {
                            let mode = mode_of(r);
                            match groups.iter_mut().find(|(first, m, _)| Arc::ptr_eq(&first.shadow, &r.shadow) && *m == mode) {
                                Some((_, _, spans)) => spans.push(physical),
                                None => groups.push((r, mode, vec![physical])),
                            }
                        }
                        for (r, mode, spans) in &groups {
                            let (Some((_, Some(before), _)), size) = (r.shadow.card_sides(), r.shadow.card_hash_size()) else {
                                continue;
                            };
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                            card_passes(list, spans, size as u32, *mode, card_joined);
                            CARD_PASSES[2].fetch_add(spans.len() as u64, Ordering::Relaxed);
                        }
                    } else {
                        for (r, physical) in plan.ranges.iter().filter_map(|r| r.physical_compare().map(|p| (r, p))) {
                            let (Some((_, Some(before), _)), size) = (r.shadow.card_sides(), r.shadow.card_hash_size()) else {
                                continue;
                            };
                            list.SetComputeRootShaderResourceView(1, r.shadow.buffer.GetGPUVirtualAddress());
                            list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                            card_passes(list, &[physical], size as u32, mode_of(r), card_joined);
                            CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    #[cfg(feature = "diagnostics")]
                    card_split::end(list, comparing_on);
                    if marks_at.is_some() {
                        marks_plan::barrier(list);
                    }
                    list.Close()?;
                    list.cast()
                })()
                }
            };
            lean::card_part(lean::CardPart::RecordCompare, comparing);
            match recorded {
                Ok(list) => plan.check = Some(list),
                Err(e) => fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})")),
            }
            plan.lists.push((true, check));
        }
        work.out += 1;
        card_part(CardPart::Compare, clock);
        Some(plan)
    }

    /// With [`relay`]: whether the compare's result area is half taken by
    /// plans in the air. It starts from the beginning only when no plan is
    /// out, so the caller lets the flights land first.
    pub(super) fn card_results_low(&self) -> bool {
        CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| {
                if !results_ring() {
                    return work.wrapped().is_some() || u64::from(work.taken) * 8 > work.differs.2;
                }
                // Room for a submission's results at one of the two places.
                let behind = work.limit() - work.taken;
                let front = match work.wrapped() {
                    None => work.live.first_key_value().map_or(0, |(_, r)| r.0.saturating_sub(1)),
                    Some(_) => 0,
                };
                behind.max(front) < work.dwords() / 8
            })
    }

    /// The plan's submission has run and its results were read
    /// ([`Host::card_back`]): its lists are free for the next plan. Called
    /// when nothing of ours is on the card, so the compare's results start
    /// from the beginning again.
    pub(super) fn card_done(&self, plan: CardPlan) {
        if let Some(looks) = plan.looks {
            looks.read();
        }
        if let Some(memory) = plan.sends {
            send::give_back(memory);
        }
        if let Some(slot) = plan.up {
            upq::give_back(slot);
        }
        if card_work_side() {
            // The type is asked outside any lock (`VICTORY_CARD_WORK_SIDE`).
            let lists: Vec<(bool, bool, Prelude)> = plan
                .lists
                .into_iter()
                // SAFETY: a plain query of a list's type.
                .map(|(check, list)| (check, unsafe { list.1.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE, list))
                .collect();
            let mut work = match CARD_WORK.try_lock() {
                Ok(work) => work,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    // The planner is at it: it takes these in when it is done.
                    let mut returned = RETURNED.lock().unwrap_or_else(|e| e.into_inner());
                    returned.0.push(plan.results);
                    returned.1.extend(lists);
                    RETURNED_N.fetch_add(1, Ordering::Release);
                    return;
                }
            };
            let Some(work) = work.as_mut() else {
                return;
            };
            absorb_returned(work);
            return_lists(work, lists);
            work.read(plan.results);
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (check, list) in plan.lists {
            // SAFETY: a plain query of a list's type.
            let compute = unsafe { list.1.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE;
            match (check, compute) {
                (true, false) => work.check.push(list),
                (true, true) => work.check_compute.push(list),
                (false, _) => work.sync.push(list),
            }
        }
        // With the relay other plans may be on the card, their results not
        // read yet: the area starts again only when none is out, or goes
        // around behind them ([`results_ring`]).
        work.read(plan.results);
    }
}
