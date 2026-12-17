//! Submission: `Host::execute*` entry points, `send_late` and the long
//! `submit_cut` that prepares a joined run (host copies refreshed, constants,
//! card work) and hands it to the send thread as a flight.
//! Runs on `victory-submit` (docs/render/05-submission.md). Guards rules 1
//! and 3 at the submission. Neighbours: `joins`, `blocked`, `send_thread`,
//! `prep`, `refresh`, `line`.

use super::*;

impl Host {
    /// Runs closed lists and waits for them, and with [`late`] for
    /// everything sent to the card before them, which is settled first.
    pub(crate) fn execute(&self, runs: &[&HostList]) {
        // Behind what the title's queues were given before it.
        crate::queue::before_sync();
        let _ = self.submit(runs, &[], false);
    }

    /// Runs a closed internal upload-only host list synchronously without
    /// draining title queues (`queue::before_sync`), so it is deadlock-safe
    /// when invoked from `VICTORY_THIN=1` worker threads. Settles in-flight
    /// GPU work and waits for the upload list's fence before returning.
    pub(crate) fn execute_sync_internal(&self, list: &HostList) {
        let _ = self.submit(&[list], &[], false);
    }

    /// A queue's submission with [`late`]: the host lists `lists`, taken
    /// from the title's, go to the card in `order` and are not waited for.
    /// They join the line of flights and are settled, with the others in
    /// the air, at the next point where what they do can be observed
    /// ([`late`] lists those points); their host lists are reset and kept
    /// for reuse then, as a queue does for the lists it ran.
    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>) {
        self.execute_parts(lists, order, &[]);
    }

    /// [`Host::execute_late`] of parts of submissions in one: another begins
    /// at each place of `order` in `parts` ([`joins`]).
    pub(crate) fn execute_parts(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, parts: &[usize]) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        late_threads();
        if let Some(cut) = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            card_steps::cut_for(&runs)
        } {
            match split(lists, order, cut) {
                Ok([(lists, order), (more, behind)]) => {
                    let first: Vec<usize> = parts.iter().copied().filter(|&p| p < cut).collect();
                    let second: Vec<usize> = parts.iter().filter(|&&p| p > cut).map(|p| p - cut).collect();
                    self.execute_parts(lists, order, &first);
                    self.execute_parts(more, behind, &second);
                }
                Err((lists, order)) => self.send_late(lists, order, parts),
            }
            return;
        }
        self.send_late(lists, order, parts);
    }

    pub(super) fn send_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, parts: &[usize]) {
        let mut cut = None;
        let sent = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            self.submit_cut(&runs, parts, true, &mut cut, false)
        };
        if let Some(cut) = cut {
            // A part whose fills the card cannot do, behind the parts before
            // it (`VICTORY_JOIN_READS`): they go first, it begins the next.
            // (It begins a part, so no list is named on both sides.)
            match split(lists, order, cut) {
                Ok([(lists, order), (more, behind)]) => {
                    let first: Vec<usize> = parts.iter().copied().filter(|&p| p < cut).collect();
                    let second: Vec<usize> = parts.iter().filter(|&&p| p > cut).map(|p| p - cut).collect();
                    self.execute_parts(lists, order, &first);
                    self.execute_parts(more, behind, &second);
                }
                Err(_) => fail(format_args!("a group of submissions could not be cut where a part reads what the parts before it write")),
            }
            return;
        }
        let Some((mut submitted, sent)) = sent else {
            // (Not reached: a submission sent ahead always comes back.)
            crate::list::recycle(lists, &order);
            return;
        };
        let after = std::time::Instant::now();
        let told = !sent.writes.is_empty();
        let sizes = crate::memory::asked_sizes(order.iter().map(|&i| lists[i].host()));
        let most = {
            let mut line = line();
            let Line { line: items, written, lists: flying, target, .. } = &mut *line;
            join_ranges(
                written,
                pending_write_ranges(&sent.back, &sent.readback_ranges),
            );
            *flying += order.len();
            *target = *submitted;
            items.push(Late::Run(Box::new(Flight {
                number: sent.number,
                fence: *target,
                lists,
                order,
                card: sent.card,
                card_late: sent.card_late,
                back: sent.back,
                own: sent.own,
                _xess_snapshots: Vec::new(),
                readback_ranges: sent.readback_ranges,
            })));
            tell_writes(items, sent.writes);
            *flying >= late_most()
        };
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        if told && !late_writes() {
            self.settle(&mut submitted, WHY_WRITES);
        } else if sizes {
            self.settle(&mut submitted, WHY_READ);
        } else if most && relay_exact() {
            // Until there are fewer, not until there are none.
            relay_wait(WHY_MOST, |line| line.lists < late_most());
        } else if most {
            self.settle(&mut submitted, WHY_MOST);
        } else {
            wake_late_helper();
        }
        drop(submitted);
        // The landed lists are reset by the helper thread ([`late_helper`]):
        // here it held up the next submission while the card stood idle
        // (some 3 ms a frame of the card's idle time, run tl-main).
        late_poke::after_send();
        AFTER_SEND.fetch_add(after.elapsed().as_nanos() as u64, Ordering::Relaxed);
        prep::commit(after.elapsed());
    }

    /// Sends `list`, a closed list of ours (the present's copy), as a
    /// flight ([`late_free_present`]): not waited for, settled with the
    /// others. The caller keeps the list and does not reset it before the
    /// submission whose number comes back has finished ([`FINISHED`]); 0 if
    /// it ran and was waited for after all.
    pub(super) fn execute_own(&self, list: &HostList) -> u64 {
        late_threads();
        let Some((submitted, sent)) = self.submit(&[list], &[], true) else {
            if crate::xess::asked() {
                list.release_xess_snapshots();
            }
            return 0;
        };
        // The caller retains its closed list until the returned flight is
        // finished, but does not submit it again before reset. Transfer the
        // private snapshot leases to that exact flight instead of waiting
        // for a possibly much later reuse of the presenter slot.
        let snapshots = if crate::xess::asked() { list.take_xess_snapshots() } else { Vec::new() };
        let number = sent.number;
        let after = std::time::Instant::now();
        {
            let mut line = line();
            let Line { line: items, written, lists: flying, target, .. } = &mut *line;
            join_ranges(
                written,
                pending_write_ranges(&sent.back, &sent.readback_ranges),
            );
            *flying += 1;
            *target = *submitted;
            items.push(Late::Run(Box::new(Flight {
                number,
                fence: *target,
                lists: Vec::new(),
                order: Vec::new(),
                card: sent.card,
                card_late: sent.card_late,
                back: sent.back,
                own: sent.own,
                _xess_snapshots: snapshots,
                readback_ranges: sent.readback_ranges,
            })));
            tell_writes(items, sent.writes);
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        wake_late_helper();
        RELAY_MOVED.notify_one();
        drop(submitted);
        prep::commit(after.elapsed());
        number
    }
}

impl Host {
    /// [`Host::execute`], or with `late` the first half of
    /// [`Host::execute_late`]: the lists are prepared and sent, and what is
    /// to be done once they have run comes back with the submission lock
    /// still held.
    ///
    /// `parts`: the lists of `runs` at which another part begins
    /// ([`joins`]): those go to the queue in calls of their own, one after the
    /// other, as they would have.
    pub(super) fn submit<'a>(&'a self, runs: &[&HostList], parts: &[usize], late: bool) -> Option<(Held<'a>, Sent)> {
        self.submit_cut(runs, parts, late, &mut None, true)
    }

    /// [`Host::submit`] of a group of parts that may have to be cut
    /// (`VICTORY_JOIN_READS`): then nothing is done, `cut` is where among
    /// `runs` it is to be, and the caller prepares what is in front of it and
    /// what is behind it as submissions of their own.
    pub(super) fn submit_cut<'a>(&'a self, runs: &[&HostList], parts: &[usize], late: bool, cut: &mut Option<usize>, ours: bool) -> Option<(Held<'a>, Sent)> {
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        #[cfg(feature = "ab")]
        crate::burn::spin(late && crate::toggled_off!("VICTORY_BURN_SUBMIT"), 1);
        // (The priority its helpers are raised to: `VICTORY_HELPER_PRIORITY`.)
        crate::cores::note_submitter();
        // One submission at a time from preparation to copy-back: snapshots
        // and the ranges shaders write are per host copy, not per submission.
        let mut stage = crate::timeline::span("submit: the submission lock");
        let mut submitted = self.hold(HOLD_SUBMIT);
        // The preceding span measures acquisition only. Admission below is
        // work by the owner, not time waiting for another owner.
        stage.next("submit: admission under the submission lock");
        // `VICTORY_JOIN_READS`: parts that read, with fills, what the parts
        // before them write have the card do the fills in front of them; a
        // part that cannot is where the group is cut. Before anything of the
        // submission is done, so that a cut leaves nothing to undo.
        let mut in_group = Vec::new();
        if late && !parts.is_empty() && card_steps::group_checked() {
            match self.group_reads(runs, parts) {
                Ok(found) => in_group = found,
                Err(at) => {
                    *cut = Some(at);
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::submission_ends(0);
                    return None;
                }
            }
        }
        // Only after the cut decision, under the submission lock, and
        // before handing any work to the send thread. Do not take tickets
        // out of the list: repeating a recording is invalid as well.
        if crate::xess::sr::asked() {
            for run in runs {
                let valid = run.deferred().xess_sr.iter().all(|ticket| ticket.accept());
                if !valid {
                    fail(format_args!("XeSS-SR temporal list submitted out of recording order or repeated; use DLSS SR or report the log"));
                }
            }
        }
        // `VICTORY_PREP_MODEL` / `VICTORY_PREP_WORKERS` (`prep`): the group's
        // sections timed and judged for admission beside the group before
        // it; its tickets in the chains of sections. Neither, as default.
        // Both are taken only now, with the submission lock held: submit is
        // called from several threads (title threads, the lane, the present
        // thread), and a ticket taken before the lock would be numbered in the
        // order calls began, not the order the lock is won: a later number
        // that won the lock would wait at a gate for an earlier one that waits
        // for the lock. Numbered under the lock, ticket order is lock order,
        // and the model's "group before" is the real one.
        // Recording left to the send thread (`VICTORY_RECORD_BEHIND`): work
        // queued here goes in front of this submission's lists in its job.
        let mut later = send_thread::Later::new(late && send_thread::behind());
        let mut model = if late { prep::Timer::begin(runs) } else { None };
        let mut tickets = if late { prep::group() } else { None };
        let beside = late && tickets.is_some();
        // The heap pass's refreshes still to come, put among the steps now
        // when the title's close left them (`VICTORY_COMING_LATE`). (After
        // the model's verdict, which asks `has_coming`.)
        for run in runs {
            run.take_coming();
        }
        // What the copy sets of these lists are, before the card steps' list
        // is put in front (`VICTORY_REFRESH_SET`).
        sets::begin(runs, parts);
        // Upscalings these lists recorded, in submission order: the next
        // present tags the latest (frame generation).
        for run in runs {
            let id = if crate::xess::asked() { run.take_upscale() } else { run.upscale_id() };
            if id != 0 {
                // A reused list would overwrite its private XeSS snapshot
                // more than once. Never publish that ambiguous frame.
                if crate::xess::asked() && runs.iter().filter(|r| std::ptr::eq(**r, *run)).take(2).count() > 1 {
                    crate::streamline::xess_repeated(id);
                } else {
                    crate::streamline::submitted(id);
                }
            }
        }
        let hudless_submissions = |fence| {
            for (order, run) in runs.iter().enumerate() {
                let id = run.hudless();
                if id != 0 {
                    crate::streamline::hudless_submitted(id, fence, order);
                }
            }
        };
        let was_working = working(true);
        submitting(1, runs.len());
        // The round of the heaps' records asked for when the title submitted
        // these lists, if that is known (`crate::port_journal`, 0: not).
        let heaps_mark = if late { crate::port_journal::needed() } else { 0 };
        // Else with [`heap_sync_first`]: the heaps' records begun now, beside
        // the planning of steps done on the card and the look at flights.
        let first_heaps = (late && heaps_mark == 0 && heap_sync_first()).then(crate::descriptor::begin_sync_heaps);
        let ahead = Split::begin();
        SPLIT[11].fetch_add(called.elapsed().as_nanos() as u64, Ordering::Relaxed);
        stage.next("submit: steps given to the card");
        card_steps::views(runs);
        // Flights in the air ([`late`]): a submission that is waited for
        // settles them first, one sent ahead only if preparing it reads
        // what they write.
        // Or the reads are done on the card, behind the flights.
        // What the parts that have the card do their fills (`in_group`) leave to
        // flights is looked at with the others; their lists are not.
        let front: Vec<&HostList>;
        let flights: &[&HostList] = if in_group.is_empty() {
            runs
        } else {
            front = runs
                .iter()
                .enumerate()
                .filter(|&(i, _)| !in_group.iter().any(|g| g.contains(i)))
                .map(|(_, l)| *l)
                .collect();
            &front
        };
        let (own, group) = if late {
            let _turn = prep::enter(&mut tickets, prep::Section::Plan);
            let own = self.card_steps(flights, &mut later);
            let group = if in_group.is_empty() { Vec::new() } else { self.group_steps(runs, &in_group, &mut later) };
            (own, group)
        } else {
            (None, Vec::new())
        };
        let has_own = own.is_some() || !group.is_empty();
        ahead.part(12);
        stage.next("submit: waiting for flights it reads from");
        let mut waited_for_flights = false;
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if own.is_none()
            && let Some(why) = late_blocked(flights)
        {
            waited_for_flights = true;
            let host_wait = HOST_READ_HIT.with(|h| h.take()).then(std::time::Instant::now);
            if relay_exact() && why == WHY_READ {
                // Only until the flights that may write what is read have
                // landed: their copy-back's end, not the card's other work.
                relay_wait(why, |line| {
                    blocked_by(&line.written, flights, false).is_none() && !card_steps::copied_read(&card_steps::copies(line), flights)
                });
            } else {
                self.settle(&mut submitted, why);
            }
            if let Some(since) = host_wait {
                HOST_READ[1].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
        ahead.part(13);
        // Descriptors the title copied into placed heaps directly, before
        // command lists that index those slots are submitted.
        // Renderer port #7 (from renderer patch #4): the round asked for when
        // the title submitted it, if that is known (`crate::port_journal`).
        // (Begun first with [`heap_sync_first`]: again after a wait for
        // flights, whose landings wrote title memory, as the round began
        // there saw them; the first is not waited for.)
        let heaps_on = crate::port_journal::on();
        let heaps_synced = match first_heaps {
            Some(first) if !waited_for_flights => {
                HEAP_SYNC_FIRST[0].fetch_add(1, Ordering::Relaxed);
                first
            }
            first => {
                if let Some(first) = first {
                    HEAP_SYNC_FIRST[1].fetch_add(1, Ordering::Relaxed);
                    std::mem::forget(first);
                }
                match crate::port_journal::needed() {
                    0 => crate::descriptor::begin_sync_heaps(),
                    mark => crate::descriptor::begin_sync_heaps_after(mark),
                }
            }
        };
        // That list runs first, and is one of the submission's from here on.
        // (The lists of parts that have the card do their fills go in front of
        // the part, as the first of its call.)
        let with: Vec<&HostList>;
        let (runs, parts): (&[&HostList], Vec<usize>) = if !has_own {
            (runs, parts.to_vec())
        } else {
            let mut all: Vec<&HostList> = Vec::with_capacity(runs.len() + 1 + group.len());
            let mut at = Vec::with_capacity(parts.len());
            all.extend(own.iter().map(card_steps::Taken::list));
            let mut first = 0;
            for (n, end) in parts.iter().copied().chain([runs.len()]).enumerate() {
                if n > 0 {
                    at.push(all.len());
                }
                if let Some((_, taken)) = group.iter().find(|(f, _)| *f == first) {
                    all.push(taken.list());
                }
                all.extend_from_slice(&runs[first..end]);
                first = end;
            }
            with = all;
            (&with[..], at)
        };
        let taken_by_own = |list: &HostList, i: usize| own.iter().chain(group.iter().map(|(_, t)| t)).any(|t| t.takes(list, i));
        // The plan for two queues: the textures' states before the preludes
        // move them.
        let probe = two_queues::on().then(|| two_queues::probe(runs));
        stage.next("submit: the sweep");
        let behind = late && flying();
        // Before this submission counts as started: what the sweep lets go
        // of is named by no list, and nothing runs now (behind flights the
        // sweep waits for a submission that finds none in the air: there is
        // one at every present).
        /// `VICTORY_SWEEP_NO_SETTLE=1` (off by default, read once): when
        /// `VICTORY_SWEEP_WORKER=1` can post the once-a-second sweep to
        /// `victory-sweep` (and `relocate_line == 0`, `!upcheck::on()`), do not
        /// drain every flight in the air (`self.settle(..., WHY_SYNC)`) every
        /// 1.5 s just to call `sweep_worker::post()`.
        fn sweep_no_settle() -> bool {
            static ON: OnceLock<bool> = OnceLock::new();
            *ON.get_or_init(|| std::env::var_os("VICTORY_SWEEP_NO_SETTLE").is_some_and(|v| v == "1"))
        }
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let off_line = sweep_worker::can_post()
            && !upcheck::on()
            && !crate::toggled_off!("VICTORY_SWEEP_SPREAD")
            && crate::inplace::probe_level() == 0
            && sweep_no_settle();
        if !behind || off_line {
            if !behind && upcheck::on() {
                upcheck::at_rest(self);
            }
            if !sweep(behind && off_line) {
                // The worker was unavailable while there were flights in the
                // air. Settle before touching idle resources on this thread.
                self.settle(&mut submitted, WHY_SYNC);
                let _ = sweep(false);
            }
            SWEPT.store(now_ms(), Ordering::Relaxed);
        } else if late_free_present() && now_ms() > SWEPT.load(Ordering::Relaxed) + 1500 {
            // With the present sent ahead nothing else brings a moment
            // with nothing in the air: one is made for the sweep.
            self.settle(&mut submitted, WHY_SYNC);
            if upcheck::on() {
                upcheck::at_rest(self);
            }
            let _ = sweep(false);
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
        let behind = late && flying();
        stage.next("submit: gathering what to ask about");
        let this_submission = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
        let rt_order = runs.iter().any(|run| { let d = run.deferred(); d.rt_read || d.rt_write });
        if rt_order {
            crate::rt::heap_submission_boundary();
        }
        let gather_probe = crate::flight::gather_probe_on();
        let gather_started = if gather_probe { crate::flight::span_begin() } else { 0 };
        crate::flight::gather_clock_anchor(gather_probe);
        // The ranges shaders write are counted for it (with the relay).
        crate::flight::gather_phase(gather_probe, this_submission, "gather: shadow preparing", || {
            crate::shadow::preparing(this_submission);
        });
        // `VICTORY_PIECES`: the mappings and the pieces' bytes ahead of everything of this submission.
        let pieces_at = crate::flight::gather_phase(gather_probe, this_submission, "gather: pieces send", || {
            pieces_queue::send(self, this_submission)
        });
        // `VICTORY_STREAM_PAGER`: the mip handles' copies, first among this submission's lists.
        let mips_list = crate::flight::gather_phase(gather_probe, this_submission, "gather: mips send", || {
            mips_queue::send(self, this_submission)
        });
        // With more than one worker (`prep`): this preparing's number and
        // snapshots are its own, and its asking of the write watch stands
        // beside the others'. Still one thread at a time here (the
        // dispatcher is not written), so the answers are the serial run's.
        let _prep = crate::flight::gather_phase(gather_probe, this_submission, "gather: prep guard", || {
            beside.then(|| crate::shadow::Prep::new(this_submission).enter())
        });
        let _asking = crate::flight::gather_phase(gather_probe, this_submission, "gather: watch guard", || {
            beside.then(crate::watch::alongside)
        });
        let started = std::time::Instant::now();
        ahead.part(14);
        prep::cut(&mut model, prep::SEC_HEAD);
        #[cfg(feature = "diagnostics")]
        let lock = (started - called).as_micros() as u64;
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        // Populated only with native BVH enabled. Each entry corresponds to
        // the actual run's host command list, not a title address or a fence
        // reservation that might be rescued without executing the list.
        let mut rt_post_runs = Vec::new();
        let mut rt_top_runs = Vec::new();
        let mut packed_draws = Vec::new();
        let mut workload = workload_receipt::Batch::default();
        #[cfg(feature = "diagnostics")]
        let mut decal_runs = Vec::new();
        // Where each run's lists start in `lists`.
        let mut firsts = Vec::with_capacity(runs.len());
        let mut batch = crate::flight::gather_phase(gather_probe, this_submission, "gather: batch reuse", Batch::reused);
        let split = Split::begin();
        // The time a settle of flights takes inside this preparing: the
        // wait for the card and the copy-back have their own places on the
        // frame line (run 92 showed them twice, "preparing" 250 ms for 135).
        let mut settled = std::time::Duration::ZERO;
        // T-C of `prep`: held from the stale pass to its end.
        let mut stale_turn = None;
        // The stale pass out on its own thread (`VICTORY_STALE_BESIDE`).
        let mut beside = None;
        // One write-watch asking for everything the submission refreshes
        // (`VICTORY_ASK_ONCE`): per copy, the span of its refreshed ranges.
        let ask_once = crate::watch::once();
        // Without ask-once, there is no copy-range planning in this phase.
        // Close the opt-in gather span before the unrelated stale-flight test.
        if !ask_once {
            crate::flight::span_end_with_arg("gather: total", gather_started, this_submission);
        }
        if ask_once {
            crate::flight::gather_phase(gather_probe, this_submission, "gather: copy spans", || batch.copy_spans(runs));
            // `VICTORY_MARKS`: the pass's stamp, before anything is asked.
            if crate::fresh::on() && late && relay() {
                crate::flight::gather_phase(gather_probe, this_submission, "gather: fresh marks", || {
                    batch.marks = (crate::fresh::mark(), crate::fresh::stamp());
                    crate::fresh::pass(batch.marks.0, batch.marks.1);
                });
            }
            crate::flight::gather_phase(gather_probe, this_submission, "gather: plan front", || batch.plan_front(runs, &parts));
            crate::flight::gather_phase(gather_probe, this_submission, "gather: gather ranges", || batch.gather_ranges());
            SPLIT[8].fetch_add(split.so_far(), Ordering::Relaxed);
            crate::flight::span_end_with_arg("gather: total", gather_started, this_submission);
            stage.next("submit: asking the write watch");
            // `VICTORY_ASK_LINE`: answered by an asking made for this and the lists behind it
            // in the line, if every list of this was in the line when it began (host/ask_line.rs).
            if tickets.is_none() && ask_line::on() {
                ask_line::ask(runs, &batch.ranges);
            } else {
                crate::watch::ask_once(&batch.ranges);
            }
            split.part(0);
            prep::cut(&mut model, prep::SEC_ASK);
            stale_turn = prep::enter(&mut tickets, prep::Section::Stale);
            stage.next("submit: title bytes under flights' writes");
            placed_wait::wait_for(&batch.spans);
            // Behind flights: the title wrote memory that a flight's shaders
            // may write too, and this submission refreshes it. The flights
            // are settled, and the asking made again: the copy-back wrote
            // title memory, which other copies of it must see.
            if upcheck::on() {
                upcheck::order(runs);
                if behind {
                    upcheck::reads(runs);
                }
            }
            let stale = if !behind {
                Vec::new()
            } else if crate::toggled_off!("VICTORY_STALE_FROM_SPANS") {
                if stale_beside::possible(refresh_front(), tickets.is_none()) {
                    // `VICTORY_STALE_BESIDE`: the pass runs on a thread of its own
                    // while the lane refreshes; joined below, before the steps.
                    match stale_beside::start(batch.stale_candidates()) {
                        Ok(started) => {
                            beside = Some(started);
                            Vec::new()
                        }
                        Err(candidates) => stale_of(candidates, std::time::Instant::now()),
                    }
                } else {
                    batch.stale_from_spans()
                }
            } else {
                stale_under_flights(runs)
            };
            if !stale.is_empty() {
                let settling = std::time::Instant::now();
                crate::fresh::void(batch.marks.1);
                batch.marks = (0, 0);
                self.settle_stale(&mut submitted, runs, stale, &batch);
                settled += settling.elapsed();
            }
        } else if behind && {
            stale_turn = prep::enter(&mut tickets, prep::Section::Stale);
            send_thread::wait_placed();
            !stale_under_flights(runs).is_empty()
        } {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_STALE);
            settled += settling.elapsed();
        }
        drop(stale_turn);
        split.part(1);
        prep::cut(&mut model, prep::SEC_STALE);
        // What flights in the air may write.
        let mut air = line().written.clone();
        stage.next("submit: refreshes ahead of writes");
        if refresh_front() {
            batch.refresh_front(runs, &parts);
        } else if ahead_of_writes() {
            batch.refresh_ahead(runs, taken_by_own);
        }
        if let Some(started) = beside.take() {
            // The pass's answer, before the steps declare new ranges. What it
            // found stale is settled as before, and its spans, which the
            // refreshes left out as pending, are brought up to date after the
            // settle, with the ranges that were pending when it began and are
            // not now (stale_beside.rs says why this is the same).
            stage.next("submit: waiting for the title bytes under flights' writes");
            let (stale, gone) = started.join();
            let mut again = gone;
            if !stale.is_empty() {
                let settling = std::time::Instant::now();
                again.extend(stale.iter().map(|(shadow, from, to)| (shadow.clone(), *from, *to)));
                crate::fresh::void(batch.marks.1);
                batch.marks = (0, 0);
                self.settle_stale(&mut submitted, runs, stale, &batch);
                settled += settling.elapsed();
            }
            for (shadow, from, to) in again {
                shadow.update(from, to - from);
            }
            air = line().written.clone();
        }
        prep::cut(&mut model, prep::SEC_REFRESH);
        stage.next("submit: the lists' steps");
        // T-B of `prep`: the steps declare the ranges shaders write
        // (`Shadow::writing`), in group order; held to the end of the
        // picked declares below.
        let declare_turn = prep::enter(&mut tickets, prep::Section::Declare);
        // With `VICTORY_ASYNC_COMPUTE`: the moves of textures out of states a
        // compute queue cannot leave, of the compute lists, which run first on
        // the direct queue ([`HostList::prelude`]).
        let mut handoffs: Vec<Option<ID3D12CommandList>> = Vec::new();
        for list in runs {
            // (A list none of the taken steps is in has none taken: the lookup
            // per copy and fill is left out for it.)
            let some_taken = own.iter().chain(group.iter().map(|(_, t)| t)).any(|t| t.has_list(list));
            let workload_cpu = list.run_deferred(&mut batch, &air, |i| some_taken && taken_by_own(list, i));
            firsts.push(lists.len());
            // (None unless `VICTORY_PRELUDE_UPLOADS=1`.)
            let uploads = list.prelude_uploads(&mut batch);
            let (handoff, prelude) = list.prelude(&uploads, &mut later);
            handoffs.extend(handoff.map(Some));
            if let Some(prelude) = prelude {
                lists.push(Some(prelude));
            }
            // The copies of the card's own memory (`HostList::card_fill`) go in front of the list that reads them.
            if let Some(copies) = list.card_copies() {
                lists.push(Some(copies));
            }
            let actual = list.list.cast().ok();
            workload.capture(list, actual.as_ref(), workload_cpu);
            if packed_draw_proof::enabled() && let Some(actual) = actual.as_ref() {
                list.packed_draw_receipts(actual, &mut packed_draws);
            }
            #[cfg(feature = "diagnostics")]
            if crate::draw::decal_capture::enabled() {
                let captures = list.deferred().indirect_trace.decal.clone();
                for capture in &captures { capture.reserve(); }
                decal_runs.push(if actual.is_some() && list.engine == two_queues::Engine::Direct { captures } else { Vec::new() });
            }
            if crate::bvh::on() {
                let posts = list.deferred().rt_posts.clone();
                for post in &posts {
                    post.reserve();
                }
                rt_post_runs.push(if actual.is_some() && list.engine == two_queues::Engine::Direct { posts } else { Vec::new() });
            }
            {
                let d = list.deferred();
                if !d.rt_tops.is_empty() {
                    let Some(native) = &actual else { fail(format_args!("recorded RT producer has no native command list")); };
                    rt_top_runs.push((native.as_raw() as usize, d.rt_tops.clone()));
                }
            }
            lists.push(actual);
        }
        let mut rt_tops = crate::rt::TopExecution::new(this_submission, rt_top_runs);
        if let Some(mips) = mips_list {
            handoffs.insert(0, Some(mips));
        }
        if !handoffs.is_empty() {
            let n = handoffs.len();
            lists.splice(0..0, handoffs);
            firsts.iter_mut().for_each(|first| *first += n);
        }
        stage.next("submit: the last refreshes");
        if group_pass::on() {
            // The fills go in the one pass of the last refreshes.
            batch.flush_with_fills(lean::Cause::End);
        } else {
            batch.fill_unhanded();
            batch.flush(lean::Cause::End);
        }
        // `VICTORY_FILLS_BESIDE`, `VICTORY_WRITES_BESIDE`: what the threads
        // were handed is done before the lists are sent (nothing in the air
        // with both off).
        batch.wait_beside();
        // What by-address memory stored into its arenas and directory at
        // this submission's steps, after the refresh in front of them, goes
        // into the CPU side now, before the sends take it from there
        // (`VICTORY_MEMORY_LAND_SENT=1`; empty without it). Bytes go title
        // memory -> arena -> CPU side -> send memory -> card: no hop is
        // added, the next submission's refresh of these pages moves here.
        // Without refreshes in front the flush above did it already.
        let landed = crate::memory::landed();
        if refresh_front() {
            for (shadow, from, to) in landed {
                if crate::watch::light() && lean::polled(lean::Poll::Landed, &shadow, from, to - from) {
                    continue;
                }
                let started = std::time::Instant::now();
                let copied = shadow.update(from, to - from);
                PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
                crate::memory::landed_read(copied);
            }
        }
        crate::watch::ask_once_end();
        split.part(2);
        prep::cut(&mut model, prep::SEC_STEPS);
        stage.next("submit: snapshots");
        // The snapshots of the ranges shaders may write, if they were left
        // for now (`crate::shadow::wide_back`): the refreshes are done, the
        // lists have not gone to the card.
        {
            #[cfg(feature = "diagnostics")]
            let snapshots = std::time::Instant::now();
            crate::shadow::take_snapshots();
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::SnapshotUs, snapshots.elapsed().as_micros() as u64);
        }
        split.part(3);
        stage.next("submit: copies in the card's memory");
        // Copies in the card's memory: what changed on their CPU side goes
        // up ahead of the lists, and a compare of what the shaders may
        // write follows them in the same submission.
        let flown = late && relay();
        if flown && self.card_results_low() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            settled += settling.elapsed();
        }
        // What shaders may write through views they pick: last, so that no
        // refresh of this submission leaves it alone.
        let clock = std::time::Instant::now();
        let picked = crate::picked::declare(runs);
        for (shadow, at, len) in &picked.written {
            shadow.writing(*at, *len);
        }
        let declared = declared_writes(runs);
        let unmarked = unmarked_writes(runs);
        card_part(CardPart::DeclaredAndPicked, clock);
        drop(declare_turn);
        prep::cut(&mut model, prep::SEC_DECLARE);
        // T-D of `prep`: from the sync list to the send. (The flight goes in
        // the line in `send_late` after this returns: before a group is
        // prepared beside another that must come under this ticket too.)
        let send_turn = prep::enter(&mut tickets, prep::Section::Send);
        // With `VICTORY_ASYNC_COMPUTE`: what the compute queue was given may use
        // the old mappings; and the compute lists wait for the new ones.
        let any_compute = runs.iter().any(|r| r.engine == two_queues::Engine::Compute);
        let tail_compute = runs.last().is_some_and(|r| r.engine == two_queues::Engine::Compute);
        let mut tiles_ld = None;
        crate::sparse::send(self);
        if crate::memory::tile_maps_pending() {
            async_compute::before_tiles(self);
            crate::memory::flush_tile_maps(&self.queue);
            // Signalled for a submission without a compute part too: a
            // compute submission after it waits for the mappings once
            // ([`async_compute::note_tiles`]); `before_tiles` made the jobs
            // of earlier submissions go first, so the value follows theirs.
            if any_compute || async_compute::tracking() {
                tiles_ld = async_compute::signal_after(self);
                if let Some(v) = tiles_ld {
                    async_compute::note_tiles(v);
                }
            }
        }
        // With `VICTORY_CARD_BEHIND` the send thread does it ([`send_thread::Tail`]).
        let behind_it = flown
            && later.is_behind()
            && send_thread::card_behind()
            && (batch.placed.is_empty() || send_thread::placed_behind())
            && !any_compute
            && probe.is_none()
            && model.is_none()
            && !upcheck::on()
            && crate::shadow::cards();
        let mut tail = None;
        let mut card_late: Option<CardLate> = None;
        let card = if behind_it {
            let mut order = relay().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
            let taken = card_taken(order.as_deref_mut());
            drop(order);
            let (declared, written, looked, unmarked) = (declared.clone(), picked.written.clone(), picked.looked.clone(), unmarked.clone());
            let late_card: CardLate = Default::default();
            card_late = Some(late_card.clone());
            // What a tail takes of the CPU sides must be the bytes from before
            // the copies in the lists; of a copy no tail takes anything of, the
            // reference has its bytes now.
            let mut takes = Vec::new();
            join_ranges(
                &mut takes,
                taken.1.iter().flat_map(|(shadow, ranges)| {
                    let start = shadow.span().0 as usize;
                    ranges.iter().map(move |&(from, to)| (start + from, start + to))
                }),
            );
            send_thread::tail_takes(takes);
            let (late, now): (Vec<_>, Vec<_>) =
                std::mem::take(&mut batch.placed).into_iter().partition(|p| send_thread::takes_pending(p.1, p.1 + p.2.len()));
            for (shadow, at, bytes) in &now {
                shadow.placed_copy(*at, bytes);
            }
            let placed = (!late.is_empty()).then(|| send_thread::PlacedBehind::new(late));
            let what = send_thread::Tail::new(move |host| {
                let picked = crate::picked::Ranges { written, looked };
                let mut later = send_thread::Later::new(true);
                send_thread::put_when_taken(placed);
                let card = host.card_before(&declared, &unmarked, &picked, flown, false, false, Some(taken), &mut later)?;
                later.run(host);
                let check = card.check.clone();
                *late_card.lock().unwrap_or_else(|e| e.into_inner()) = Some(card);
                check
            });
            tail = Some((what, lists.len()));
            None
        } else {
            send_thread::wait_taken_at(2);
            self.card_before(&declared, &unmarked, &picked, flown, any_compute, tail_compute, None, &mut later)
        };
        if let Some(probe) = &probe {
            let finished = FINISHED.load(Ordering::Acquire);
            two_queues::place(probe, this_submission, card.is_some(), has_own, runs.len(), finished);
        }
        let clock = std::time::Instant::now();
        // The sends are taken: from here on the references hold what the
        // copies in the lists put.
        for (shadow, at, bytes) in batch.placed.drain(..) {
            shadow.placed_copy(at, &bytes);
        }
        card_part(CardPart::PlacedCopies, clock);
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            lists.push(Some(check));
        }
        split.part(4);
        stage.next("submit: waiting for the heaps' records");
        let heaps_began = std::time::Instant::now();
        let heaps_round = if late && heaps_on_card() {
            heaps_synced.on_card(&self.device)
        } else {
            drop(heaps_synced);
            None
        };
        crate::port_journal::heaps_waited(heaps_began.elapsed().as_nanos() as u64, heaps_on);
        // The slots that waited for a texture's host copy, before the
        // lists that may read them run.
        crate::descriptor::make_waiting();
        split.part(15);
        let prepared = std::time::Instant::now();
        stage.next("submit: sending");
        // When it runs on the card (flight recorder, timeline).
        let stamp = lists.iter().any(Option::is_some).then(|| stamps::take(stamps::kind(ours))).flatten();
        if let Some((ahead, behind)) = stamp.and_then(stamps::lists) {
            if let Some(ahead) = ahead {
                lists.insert(0, Some(ahead));
                firsts.iter_mut().for_each(|first| *first += 1);
                tail.iter_mut().for_each(|t| t.1 += 1);
            }
            lists.push(Some(behind));
        }
        #[cfg(feature = "diagnostics")]
        let sending = crate::timeline::ticks();
        #[cfg(not(feature = "diagnostics"))]
        let sending = crate::flight::now();
        if late {
            *submitted += 1;
            hudless_submissions(*submitted);
            #[cfg(feature = "diagnostics")]
            if let Some([front, behind]) = self.span_lists() {
                lists.insert(0, Some(front));
                lists.push(Some(behind));
                firsts.iter_mut().for_each(|first| *first += 1);
                tail.iter_mut().for_each(|t| t.1 += 1);
            }
            let cuts: Vec<usize> = parts.iter().filter_map(|&n| firsts.get(n).copied()).collect();
            // The heaps' records not made yet: the card waits for them
            // ([`heaps_on_card`]); if it cannot be told to, this thread does.
            if let Some((fence, round)) = heaps_round
                && later.is_behind()
            {
                // `VICTORY_RECORD_BEHIND`: the wait is put on the queue by
                // the send thread, in this job, behind the work queued
                // before it and ahead of the lists: after the lists of earlier
                // jobs, as `wait_idle` made it here.
                let fence = fence.clone();
                later.push(move |host| {
                    // SAFETY: our queue; the fence is the records thread's.
                    if let Err(e) = unsafe { queue_wait(&host.queue, WaitSite::Heaps, &fence, round) } {
                        tracing::warn!(error = %e, id = "E-GPU-HOST-CARD-TOLD-WAIT-HEAPS", "the card was not told to wait for the heaps' records: waited for here");
                        crate::descriptor::wait_round(round);
                    }
                });
            } else if let Some((fence, round)) = heaps_round {
                // (After the lists an earlier job still has to send.)
                send_thread::wait_idle();
                // SAFETY: our queue; the fence is the records thread's.
                if let Err(e) = unsafe { queue_wait(&self.queue, WaitSite::Heaps, fence, round) } {
                    tracing::warn!(error = %e, id = "E-GPU-HOST-CARD-TOLD-WAIT-HEAPS", "the card was not told to wait for the heaps' records: waited for here");
                    crate::descriptor::wait_round(round);
                }
            }
            // The lists go to the queue, and the fence is signalled behind
            // them, in `Job::run` (the same calls in the same order as they
            // were made here). With `VICTORY_SEND_THREAD=1` the send thread
            // does it while this one goes on to the flight's bookkeeping. The
            // flight still goes into the line from `send_late` and
            // `execute_own` after this returns, with the submission lock
            // held, so it is in the line before the next submission looks;
            // its fence value is not completed until the send thread has
            // signalled it, and every wait goes by completion.
            let fence = *submitted;
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() {
                for list in runs {
                    list.deferred().indirect_trace.submitted(fence, &self.fence);
                }
            }
            // With `VICTORY_ASYNC_COMPUTE`: the calls to the two queues, and
            // the waits between them; none for a submission that goes as before.
            let calls = [
                runs.iter().filter(|r| r.engine == two_queues::Engine::Compute).map(|r| r.title_calls()).sum::<u64>(),
                runs.iter().map(|r| r.title_calls()).sum::<u64>(),
            ];
            let flown = match &probe {
                Some(probe) if async_compute::tracking() && !lists.is_empty() => async_compute::flight(async_compute::Sending {
                    number: this_submission,
                    fence,
                    lists: &lists,
                    cuts: &cuts,
                    probe,
                    steps: has_own,
                    card: card.is_some(),
                    sent_ld: card.as_ref().and_then(|c| c.sent_ld).max(tiles_ld),
                    heaps: heaps_round.map(|(fence, round)| (fence.clone(), round)),
                    finished: FINISHED.load(Ordering::Acquire),
                    calls,
                    spans: async_compute::plan_spans(card.iter().flat_map(|c| c.ranges.iter().map(|r| (&r.shadow, r.span.first, r.span.pieces)))),
                }),
                _ => None,
            };
            let mut job = send_thread::Job::new(lists, cuts, fence, card.as_ref().map_or(0, |c| c.sent_as)).with_before(later.take()).with_tail(tail).with_pieces(pieces_at)
                .with_rt_posts(rt_post_runs.into_iter().flatten().collect())
                .with_rt_tops(rt_tops, rt_order)
                .with_packed_draws(packed_draws).with_workload(workload);
            #[cfg(feature = "diagnostics")]
            { job = job.with_decal_captures(decal_runs.into_iter().flatten().collect()); }
            if let Some(flown) = flown {
                job = job.with_ops(flown.ops);
            }
            let job = job.timed(sending, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
            let signalled = if send_thread::on() {
                match send_thread::hand_over(job) {
                    Ok(()) => Ok(()),
                    // The thread is gone: sent here, as without it.
                    Err(mut job) => job.run(self),
                }
            } else {
                let mut job = job;
                job.run(self)
            };
            stage.next("submit: noting what is in the air");
            if let Err(e) = signalled {
                fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
            }
            split.part(5);
            drop(send_turn);
            if let Some(model) = model.take() {
                model.finish();
            }
            let back = crate::picked::with(declared, &picked.written);
            let mut readback_ranges = Vec::new();
            let mut writes = Vec::new();
            for list in runs {
                let d = list.deferred();
                readback_ranges.extend(d.texture_backs.iter().map(crate::texback::Back::range));
                readback_ranges.extend(d.backs.iter().map(|&(_, at, shape)| readback_range(at, shape)));
                writes.extend(d.writes.iter().cloned());
            }
            SUBMISSION_US[0].fetch_add((prepared - started).saturating_sub(settled).as_micros() as u64, Ordering::Relaxed);
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock);
            let sent = Sent {
                number: this_submission,
                card,
                card_late,
                back,
                own: own.into_iter().chain(group.into_iter().map(|(_, t)| t)).collect(),
                readback_ranges,
                writes,
            };
            batch.give_back();
            working(was_working);
            return Some((submitted, sent));
        }
        // Diagnostics: each list on its own, timed (`VICTORY_GPU_TIMING`).
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if timing_full() {
            firsts
                .iter()
                .zip(firsts.iter().skip(1).chain([&lists.len()]))
                .map(|(&a, &b)| &lists[a..b])
                .collect()
        } else {
            vec![&lists[..]]
        };
        #[cfg(not(feature = "diagnostics"))]
        let groups = [&lists[..]];
        submitting(2, runs.len());
        for (i, group) in groups.iter().enumerate() {
            let rt_posts: Vec<_> = if rt_post_runs.is_empty() {
                Vec::new()
            } else if groups.len() == 1 {
                rt_post_runs.iter().flatten().cloned().collect()
            } else {
                rt_post_runs[i].clone()
            };
            #[cfg(feature = "diagnostics")]
            let decal_captures: Vec<_> = if decal_runs.is_empty() { Vec::new() }
                else if groups.len() == 1 { decal_runs.iter().flatten().cloned().collect() }
                else { decal_runs[i].clone() };
            *submitted += 1;
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() {
                for list in if timing_full() { &runs[i..=i] } else { runs } {
                    list.deferred().indirect_trace.submitted(*submitted, &self.fence);
                }
            }
            let started = std::time::Instant::now();
            // SAFETY: closed lists; the fence and event are ours.
            unsafe {
                {
                    let _phase = crate::freeze::enter("ExecuteCommandLists (the host queue)");
                    // New buffers of the lists, enqueued to be made resident
                    // (`VICTORY_RESIDENT_ASYNC`): the queue waits for them first.
                    paged_before(&self.queue, &HOST_PAGED);
                    pieces_queue::behind(&self.queue, pieces_at);
                    // A list runs only on a queue of its type: a compute list
                    // here removes the device (`async_compute::on` keeps the
                    // title's compute lists off this path).
                    debug_assert!(
                        group.iter().flatten().all(|l| l.GetType() != D3D12_COMMAND_LIST_TYPE_COMPUTE),
                        "a compute list reached the direct host queue"
                    );
                    packed_draw_proof::reserve(&packed_draws, group, &self.fence, *submitted);
                    if let Some(tops) = &mut rt_tops { tops.prepare(group); }
                    let workload_start = workload_receipt::begin();
                    self.queue.ExecuteCommandLists(group);
                    workload_receipt::submitted(&mut workload, group, workload_start, *submitted, self);
                    packed_draw_proof::executed(&packed_draws, group, &self.fence, *submitted);
                }
                crate::rt::issue_post_builds(&self.device, &self.queue, &rt_posts);
                #[cfg(feature = "diagnostics")]
                for capture in &decal_captures { capture.issue(&self.queue, *submitted); }
                self.card_sent();
                LAST_SIGNALLED.fetch_max(*submitted, Ordering::Release);
                let signal = self.queue.Signal(&self.fence, *submitted);
                if signal.is_err() {
                    for post in &rt_posts { post.revoke(); }
                }
                workload_receipt::normal_signal(self, *submitted, signal.is_ok());
                workload.warp_signalled(*submitted, signal.is_ok());
                if signal.is_ok() {
                    packed_draw_proof::signalled(&packed_draws, &self.fence, *submitted, &self.device);
                }
                let waited = signal.and_then(|()| self.fence.SetEventOnCompletion(*submitted, self.event));
                crate::timeline::sent(sending, *submitted, stamp, two_queues::title_kind() == Some(two_queues::COMPUTE));
                match waited {
                    Ok(()) => {
                        working(false);
                        #[cfg(feature = "diagnostics")]
                        let _card = crate::timeline::card_wait(Some(*submitted));
                        let _phase = crate::freeze::enter("waiting for the card: a submission");
                        {
                            let _wait = crate::freeze::fence_wait("host", self.fence.as_raw() as usize, *submitted);
                            if let Err(e) = relay::wait_registered_fence(&self.device, &self.fence, self.event, *submitted, "synchronous submission") {
                                fail(format_args!("a host submission could not be waited for: {e}"));
                            }
                        }
                        stood(started);
                        working(true);
                    }
                    // As above: not waited for is not finished.
                    Err(e) => {
                        tracing::error!(error = %e, id = "E-GPU-HOST-HOST-SUBMISSION-WAITED", "host submission not waited for");
                        fail(format_args!("a host submission could not be waited for: {e}"));
                    }
                }
            }
            workload_receipt::observed(self, *submitted, "sync");
            packed_draw_proof::settled_group(&packed_draws, group, &self.fence, *submitted, &self.device);
            // With timing on each group is one of `runs` (and the compare
            // of copies in the card's memory, with the last): every
            // command's time on the card goes to the sums by pipeline.
            #[cfg(feature = "diagnostics")]
            if timing() {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                // Lite does not split the submission: its lists ran as one
                // group, and each one's times are read now.
                let ran = if timing_full() { &runs[i..=i] } else { runs };
                for list in ran {
                    for (ms, op) in list.slowest(frequency, usize::MAX) {
                        crate::copystat::command_took(&op, ms);
                    }
                }
            }
            // The lists' own times (`card_time`), read where they landed:
            // the group was waited for above, without the late wait.
            #[cfg(feature = "diagnostics")]
            {
                let ran = if timing_full() { &runs[i..=i] } else { runs };
                for list in ran {
                    list.report_list_time();
                }
            }
            // A submission of one list was never named here (`groups.len()
            // > 1` was the test): the two 50 ms lists of the gameplay
            // frame, each a submission of its own, printed nothing.
            #[cfg(feature = "diagnostics")]
            if timing_full() && started.elapsed() > std::time::Duration::from_millis(50) {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i].notes.lock().unwrap_or_else(|e| e.into_inner()).len();
                tracing::warn!(ms = started.elapsed().as_millis(), commands, id = "E-GPU-HOST-SLOW-HOST-LIST", "slow host list");
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::warn!(id = "E-GPU-HOST-SLOW-LIST-COMMAND-MS", "slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        if workload.remaining() { workload_receipt::gap("unmatched-title-list", *submitted); }
        hudless_submissions(*submitted);
        let _ = &firsts;
        if let Some(tops) = &mut rt_tops {
            if unsafe { self.device.GetDeviceRemovedReason() }.is_err() { fail(format_args!("device removed after RT producer execution")); }
            tops.waited();
        }
        FINISHED.fetch_max(this_submission, Ordering::AcqRel);
        bury(this_submission);
        let gpu = prepared.elapsed();
        SUBMISSION_US[0].fetch_add((prepared - started).as_micros() as u64, Ordering::Relaxed);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<std::sync::Arc<str>> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        // The host resets a device whose submission runs for about 2 s.
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<std::sync::Arc<str>> = runs
                .iter()
                .flat_map(|l| l.pipelines.lock().unwrap_or_else(|e| e.into_inner()).clone())
                .collect();
            let ms = gpu.as_millis();
            let list_count = runs.len();
            trail(|| {
                let sample: Vec<&str> = pipelines.iter().take(8).map(|name| name.as_ref()).collect();
                format!("slow host submission: {ms} ms over {list_count} lists, pipelines={sample:?}")
            });
            tracing::warn!(ms, lists = list_count, ?pipelines, id = "E-GPU-HOST-SLOW-HOST-SUBMISSION", "slow host submission");
        }
        // SAFETY: a plain query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs),
                last_notes(runs)
            ));
        }
        submitting(3, runs.len());
        stage.next("submit: copying back");
        // What shaders wrote goes back before the bottom-of-pipe writes,
        // which tell the title the GPU is done; each range once per
        // submission, however many dispatches declared it (the world's
        // passes declare the same big ranges dozens of times).
        let copying = std::time::Instant::now();
        // For copies in the card's memory the compare has run there: the
        // pieces that differ are fetched and merged.
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
        let back = crate::picked::with(declared, &picked.written);
        hand_back(&back);
        if let Some(card) = card {
            self.card_done(card);
        }
        #[cfg(feature = "diagnostics")]
        if !back.is_empty() {
            crate::copystat::add(crate::copystat::C::BackSubmissions, 1);
        }
        // Nothing of this submission goes back to the title: no range of
        // shader writes, no value written when it is done. The wait for
        // such a one is only for order and for what the card still holds.
        #[cfg(feature = "diagnostics")]
        if back.is_empty() && runs.iter().all(|l| l.deferred().writes.is_empty()) {
            use crate::copystat::{C, add};
            add(C::NothingBack, 1);
            add(C::NothingBackUs, gpu.as_micros() as u64);
        }
        COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
        for list in runs {
            // Read backs first: a value written at the bottom of the pipe
            // may be what tells the title that they are there.
            read_backs(list);
            for &(at, what, bytes) in &list.deferred().writes {
                what.write(at as *mut u8, bytes);
            }
        }
        self.log_messages();
        submitting(0, 0);
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_ends(lock);
        // With the relay: nothing is in the air now, so no fetch still to
        // be merged is older than the sends to card copies so far, and
        // their notes can go.
        if relay() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        batch.give_back();
        working(was_working);
        None
    }
}
