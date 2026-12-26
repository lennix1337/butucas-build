# 05 - Submission: the line, joining, preparing, steps and sending

Part of the map of how a frame of the title is rendered by this layer. Read
01-frame-and-threads.md first for the thread names. This part starts when the
title calls ExecuteCommandLists, Signal, Wait or Present on one of its queues,
and ends when our lists are on the host queue with a fence value signalled
behind them. What happens after that (landing, copy-back) is in
06-landing.md. Recording of the lists is in 02-recording.md; descriptors and
constants in 03-descriptors-and-constants.md; the copies of title memory in
04-memory-copies.md; the present itself in 09-present-indirect-rt.md.

Everything below was read in the code on branch claude/fps30-integ. A
statement marked "inferred" is not stated in a comment or shown by a run.

## 1. What it is for

The title was written for a console where a submission is a handful of words
the card reads when it runs. Here every submission must first be turned into
host lists, the copies of title memory it reads must be brought up to date,
the ranges its shaders may write must be declared, and only then do the host
lists go to one D3D12 queue. This part orders that work, cuts it where the
title's own waits cut it, joins small pieces into one preparation, and sends.

The title's queues are a model: their waits and signals are kept in order in a
line, and a thread of ours (victory-submit) prepares each submission, one at a
time, on the one host direct queue. The title's thread that submits goes on at
once. What tells the title the work is done (fence values, bottom-of-pipe
writes) is told later, when the card has run it (06-landing.md).

## 2. Where it sits

Input, from the title's threads (recording threads, render thread, streaming
threads): the queue methods in queue.rs. Output: ExecuteCommandLists and
Signal on the host queue (host.rs::Host and host/send_thread.rs::Job::run),
and a Flight in the line of flights (host/line.rs LINE) that the landing thread
takes (06-landing.md).

Entry points, by stage:

| stage | entry point |
|---|---|
| title call | queue.rs::execute (also execute_x, with a frame token), queue.rs::signal, queue.rs::wait, queue.rs::present, queue.rs::copy_page_mappings |
| into the line | queue/behind.rs::submit, behind.rs::signal, behind.rs::wait, behind.rs::present |
| the thread of the line | queue/behind.rs::Lane::serve, Lane::step, Job::take_along, Job::go |
| host side of a submission | host/submit.rs::Host::execute_parts (also execute_late), host/submit.rs::Host::send_late, host/submit.rs::Host::submit_cut |
| steps done on the card | host/card_steps.rs::Host::card_steps, host/card_steps.rs::Host::group_reads, host/card_steps.rs::Host::group_steps, host/card_steps.rs::cut_for |
| copies at their place | host/place.rs::Placed (made at recording; used in submit_cut through run_deferred) |
| states of textures | host/lists.rs::HostList::prelude |
| the send | host/send_thread.rs::hand_over, send_thread.rs::Job::run, send_thread.rs::worker |
| waits for flights | host/settle.rs::settle_now, host/settle.rs::Host::settle, host/late_helper.rs::relay_wait, host/early_signals.rs::late_met, host/early_signals.rs::late_signal |

Which path runs is chosen in queue.rs::execute_tagged, in this order:
behind::on() (the line), else queue::cuts() (submit_cut, a queue holds
submissions part by part), else waits() && split() (submit_split), else a
whole submission held for an unmet value, else Held::Run behind a fence, else
Host::execute at once. The launcher sets VICTORY_THIN=1, which turns the line
on (see section 6). So the line is the path of a shipped run; the others are
fallbacks and A/B baselines. They still exist, are described in section 5 as
"the older paths", and a change of the line's rules must be checked against
them only if a switch below sends the run there.

## 3. Threads

| thread | what it does here | locks |
|---|---|---|
| the title's threads | call execute/signal/wait/present; put entries in the line; may wait for room, at a present, or in a drain | LANE state (brief) |
| victory-submit (behind.rs::started, name set in the spawn) | Lane::serve: the only thread that takes entries out of the line, prepares them, and calls Host::execute_parts | LANE state (brief, not while it works); Host.submitted (the submission lock) in Host::submit_cut; LINE (brief) |
| victory-send (send_thread.rs::start) | takes Jobs (and queued calls such as Present) in order; runs the tail, the recording, ExecuteCommandLists, Signal | STATE of send_thread (brief); none of the host's other locks, by rule of the module |
| victory-relay (host/relay.rs::relay_worker) | lands flights in order (06-landing.md) | never the submission lock |
| victory-late-wait (host/late_helper.rs::late_helper) | resets landed lists, calls queue::release_held, settles when the relay is off | HOLD_CARD_DONE kind of submission lock when it settles (only without the relay) |
| victory-front-N (front_ahead.rs::serve), off by default | refreshes in front of a submission while it stands in the line | no line lock while it copies; reads the line through Lane::front |

Who waits for whom:

- A title thread waits for room in the line: behind.rs::room, when more than
  VICTORY_SUBMIT_DEPTH submissions (default 64) are in the line (Lane::wait_runs).
- A title thread waits at its present: behind.rs::present calls
  LANE.wait_presents(VICTORY_SUBMIT_FRAMES), default 1. So the title may be one
  frame ahead of what victory-submit has done. With BVH size queries in the
  submission (crate::memory::needs_size_sync) the submit call itself waits for
  its ticket to leave the line (behind.rs::sync_queue_ticket, at most 8 rounds
  of drain plus settle_for_present) or, if blocked by another queue's signal
  not yet given, the wait moves to the next present (DEFERRED_SIZE_SYNC).
- A title thread waits in Lane::drain (queue.rs::before_sync) before anything
  that must see earlier submissions: Host::execute (any synchronous submission
  of ours), a blocking wait on a fence without an event
  (fence.rs::set_event_on_completion then host/settle.rs::settle_for_fence), and
  external.rs::finish_submitted. victory-submit itself never drains: the
  thread local OURS (no_drain_here) turns it into a no-op.
- victory-submit waits inside Host::submit_cut for: the submission lock; the
  heaps' records of the round (descriptor, 03-descriptors-and-constants.md);
  landings (relay_wait with a WHY_ reason) when it reads title memory a flight
  may still write; the send thread (send_thread::wait_idle, wait_taken_at,
  wait_placed).
- victory-send never waits for anything of the host, so the submitting thread
  can wait for it while holding locks (send_thread.rs module text, order
  rule 3 and the closing paragraph).
- Lock order worth knowing: QUEUE_ORDER is held by the submitting thread in
  card_before while it calls send_thread::wait_idle; the send thread therefore
  must never take it. Host::hold ("the submission lock") is held from
  submit_cut until the Flight is in LINE (the guard is returned from submit and
  dropped at the end of send_late).

## 4. Data

Where the bytes are in this stage: almost nowhere. By the time a Job exists
send::take (04-memory-copies.md) has taken what the submission reads. The
moves of bytes made by this stage are the refreshes (title memory to the
CPU side of a copy, once), the sends (CPU side to the card side, in a list of
ours at the head of the submission), and the fills/copies done on the card
(card_steps). Each has its owner in 04-memory-copies.md; this part decides
when, in what order, and behind which wait.

### The line (queue/behind.rs)

- Job: what a title queue puts in the line.
  - Wait(fence, value): the queue waits for a title fence.
  - Value(queue, ValueWait): a part of a submission waits for a memory value
    (a GPU wait the title recorded in a list, list.rs::ValueWait: address,
    comparison, reference, wide).
  - Run(queue, Vec<Detached>, order): a submission or a part of one.
    Detached (list.rs) is the host side of a title list, taken from it, with
    its upload memory and draw state (its dynamic descriptor slots) kept until
    it has run. The title may reset its list at once.
  - Lists(queue, recordings): a submission whose lists are still being
    translated by the thin recorders (list/thin.rs); "folded". Unfolded into
    Run/Value parts when all recordings are done (Job::unfold, jobs_of).
  - Joined(queue, lists, order, parts, signals): several Runs of one or more
    queues taken together by Job::take_along; parts says where each begins,
    signals are the title signals that were behind them.
  - Signal(fence, value) and Present(texture, overlay, Shown).
- Entry: number (the title's order, parts of one submission share it), queue,
  what, mark and stamp (renderer port #7 and the fresh.rs freshness stamps; 0
  when those switches are off).
- State (under the LANE mutex): items (the line, in the order of the title's
  calls, whatever the queue); running (queues being done now); asked/served
  (looks asked for and finished: the drain protocol); presents and runs (counts
  in the line, bound by VICTORY_SUBMIT_FRAMES and VICTORY_SUBMIT_DEPTH); floors
  and met (per queue, marks of the waits it went past); doing (with
  VICTORY_FRONT_AHEAD, the facts of the lists taken out and being done).
- Lane<W: Work> is generic so the tests can use a small T; the real one is
  static LANE: Lane<Job>.

Order rule (Lane::step): the line is a set of queues. Within a queue the
order is the title's. Between queues only waits and signals order. A queue's
head entry may go when its ask is met (fence completed, memory value met, or,
for Lists, all recordings done). A present is ready only when it is the oldest
entry of all (everything before it goes first, met or not), unless
VICTORY_WAIT_FORCE=0. If nothing is ready and a present is in the line, the
oldest head goes forced (counted as "waits not met at a present").

### Waits and what "met" means

- Only a present passes a wait nothing meets (`behind.rs::Lane::step`). A title
  thread that waits on the CPU for a fence whose signal stands behind such a
  wait never reaches its present, and the title's watchdog ends the run after
  30 s of no progress (public issue 3: five identical crashes in the first
  story intro, the title's crash text names an unsignalled cross-queue barrier).
  `Lane::stood_long` says after 4 s where each queue stands; with
  `VICTORY_STUCK_WAIT_MS` it also lets the oldest go.

- A title fence wait is met when crate::fence::completed(fence) >= value. The
  fence value the title sees (fence.rs value) is what we have told the title,
  not what the card has run (fence.rs real). Told late, on purpose.
- A memory value wait is met when the value is in memory (ValueWait::met reads
  through read_into, which does not fault), or, with host::late(), when a
  flight in the air has a bottom-of-pipe write that will meet it
  (host/early_signals.rs::late_met_known, which looks at LINE.line and LINE.in_hand). If
  flights may write the address in a way not known (shaders, timestamp, another
  width) the answer is None and late_met settles (WHY_VALUE) and asks memory
  again.
- Waits the line "passes" because a flight will meet them are not mirrored on
  the card: the part behind goes to the card behind that flight, on the one
  queue, which is the order the wait asks for. On two queues (async compute)
  that wait must become a real wait: two_queues::value_passed records it.

### The host side (host/submit.rs and its neighbours)

- Host.submitted: Mutex<u64>, the "submission lock", whose value is the last
  host fence value reserved. Held<'_> wraps its guard and counts holders
  (LOCK_HELD by HOLD_* kind).
- Sent: what submit_cut hands back for a submission it sent and did not wait
  for (number, card plan, declared writes, own lists taken, texture
  read-back ranges, bottom-of-pipe writes).
- Flight: Sent plus the Detached lists, the order and the fence value. It goes
  into LINE (Late::Run). Late::Write and Late::Signal follow in order.
- Line (static LINE, a Mutex): line (Late items), written (title ranges flights
  may write, joined), lists (host lists in the air), target (last fence value
  signalled), settling, poke, landed, in_hand (relay: unpublished writes),
  landing, landed_total, landing_n. 06-landing.md owns its landing half.
- send_thread::Job: lists (as ID3D12CommandList), cuts (where another
  ExecuteCommandLists call begins), fence, before (Work: recording queued by
  Later), tail (the card_before work), ops (async compute calls).

### Where the bytes are at each hop of this stage

| hop | where | who |
|---|---|---|
| title writes constants, vertices, records | title memory | title threads |
| refresh (front, ahead of steps, last refreshes) | title memory to CPU side of a copy | Batch (host/refresh.rs), pool threads, or victory-submit |
| copy at its place in a list | card side of the destination copy, in list order | the card; title memory takes the copy at submission too (place.rs::Placed::prepare), except a source the title's CPU wrote into the card's memory (`VICTORY_PLACED_NO_BAR_READ`): then only if a later step of the submission reads or writes there (`VICTORY_PLACED_OWED`, deferred_work.rs::pay_owed), else at the landing |
| fills and copies taken by card_steps | host copy on the card to our buffer to the destination copy, in a list of ours before the submission's lists | the card |
| send of changed ranges | CPU side to card side, by a list of ours (card_before) | card_before inline, or the send thread in the Tail |
| upload of a texture decided at submission | staging to host copy in the prelude (VICTORY_PRELUDE_UPLOADS) | HostList::prelude |

"One move per byte" is kept by the order rule: the refresh brings a range up
to date once for the submission (or once for a joined group; each half of a
job that was cut asks for itself, and finds what the front brought up to date
clean), and the send takes what changed since the last send.

The card steps' private 4 MiB `between` buffers and lists return to their
own pool only after the relay has completed the flight. With
`VICTORY_CARD_STEPS_IDLE_TRIM=1`, the periodic sweep under host or local
memory pressure detaches excess entries idle for at least ten seconds,
keeping the newest two for reuse. A buffer still held by dynamic slots or
another owner stays reusable until its COM count is one. The log counts
the detached private buffer capacity, not a measured change in OS commit.

## 5. Step by step

### A. A title call becomes an entry (title thread)

1. queue.rs::execute_tagged. For a DIRECT queue it first calls
   streamline::title_submits(token) (Reflex, a no-op without the switch).
2. behind::submit(this, lists): front_ahead::start() (starts the front threads
   once if the switch is on). With list::thin::on() (the shipped case):
   list::thin::submitted(lists) gives recordings (lists the thin recorders are
   translating) and BVH size queries. With VICTORY_THIN_VERIFY (launcher 1) it
   also marks each recording submitted and puts it at the front of the
   recorders' queue (thin::submitted_recordings): a recording is done only
   after its descriptor records were looked at again, so the line waits a little
   longer for it (02, section 5.2 steps 6a to 6c). QUEUED += 1 and Job::Lists is put in the
   line with LANE.push_ticket. Without thin: jobs_of(this, lists) cuts at the
   first list that waits for a memory value (list::cut_list) and builds
   Run/Value jobs with list::detach and list::detach_parts; QUEUED += runs.
3. behind::room waits if the line holds more than VICTORY_SUBMIT_DEPTH
   submissions. push_ticket notifies the work condvar and front_ahead::wake.
4. queue.rs::signal: behind::signal. LANE.push_behind adds Job::Signal if the
   queue has anything in the line or running, otherwise it sets the fence now
   (host::late_signal puts it behind flights in the air, else fence::set).
5. queue.rs::wait: behind::wait. Adds Job::Wait only if the queue has
   something in the line or the fence is not reached; else nothing.
6. queue.rs::present: builds the base (and overlay) texture reference, with the
   state u32::MAX for thin (lists not translated yet; the state is read when
   the job runs), and calls behind::present. It pushes Job::Present and
   waits in LANE.wait_presents(frames_most()). If a size sync was deferred it
   waits for 0 presents, settles, then records the sizes.
7. copy_page_mappings is not in the line: it maps at once on the title's
   thread. Its comment says "every earlier submission has run", which is
   written for the older path; with the line, submissions the title already
   made may not have begun (inferred; nothing in queue.rs orders the mapping
   against the line).

### B. The line's thread takes an entry (victory-submit)

8. Lane::serve loops: waits on the work condvar, or 1 ms when entries stand
   but none is free (the title may write a fence or value with no call of
   ours); then Lane::look(limit) which repeats Lane::step. With
   VICTORY_LINE_SPIN (on in the launcher) it looks every 20 us for the first
   1.5 ms of a stand in which a head waits for a fence or a memory value; a
   stand at translations alone sleeps, and the list thread that ends the
   translation wakes it (queue::line_moved).
9. Lane::step: collects each queue's head; asks Work::ready of the heads in
   line order; takes the oldest ready one (or forces, see section 4).
10. A folded head (Job::Lists) is unfolded in place when its recordings are
    done; Lane::step then returns true and looks again.
11. Joining. After taking a Run, with W::across() (VICTORY_JOIN_QUEUES) the
    thread takes the next entries of any queue up to a present, otherwise only
    of the same queue, and offers each to Job::take_along:
    - a Value is taken if met, or met by a flight in the air, or will be met by
      a list already in the group (host::will_meet); else refused NJ_VALUE;
    - a Wait is taken if met, or its signal is in the group; else NJ_FENCE;
    - a Signal is kept (given after the group runs);
    - a Run is taken if the group has fewer than VICTORY_JOIN_PARTS parts and
      VICTORY_JOIN_LISTS lists, and host::joinable says the next part reads
      nothing the group before it writes (or only fills, with
      VICTORY_JOIN_READS) and writes no title memory on the CPU; else NJ_STEPS,
      NJ_READS, NJ_PARTS, NJ_LISTS;
    - Present, Joined, Lists, anything else: NJ_OTHER.
    host::joins() returns (1, 1) unless host/refresh.rs::ahead_of_writes() is
    true (VICTORY_REFRESH_AHEAD on, wide refresh, watch::light), so a join
    switch does nothing without the refreshes ahead.
12. Before go: Work::marked sets the highest mark of what is in the group and
    the waits its queue went past; fresh::set_mark sets the stamp for the pass.
    With joint front (VICTORY_FRONT_JOINT) and not FRONT_AHEAD,
    front_ahead::joint is called with Lane::standing(&job).
13. Job::go. For Run or Joined: prep::dispatch(queue, STOPPED) tells prep.rs
    why the join stopped; two_queues::take_after and two_queues::for_title
    wrap the send; then host.execute_late(lists, order) or
    host.execute_parts(lists, order, parts). Joined also sets the title
    signals behind it (late_signal or fence::set). For Signal: late_signal or
    fence::set. For Value: two_queues::value_passed (if not forced). For
    Present: shadow::next_frame, then the present through
    queue.rs::show_planes (09-present-indirect-rt.md), then
    host::early_bound (nothing unless VICTORY_EARLY_SIGNAL). QUEUED is
    decreased; STATS[BUSY] adds the time.

### C. Host::execute_parts and submit_cut (victory-submit, submission lock)

14. execute_parts: late_threads() starts the helper (and relay) once.
    card_steps::cut_for(runs) may name a place where the submission is cut
    (a copy at its place in an earlier list writes what a later list's step
    reads; VICTORY_PLACED_ORDER). If so, split (host/joins.rs::split) runs the front
    and the back as two submissions, recursively.
15. send_late calls submit_cut(runs, parts, late = true, &mut cut, ...). It returns
    (submission lock guard, Sent). A cut asked by group_reads in submit_cut
    comes back through cut and send_late splits the same way. So does the
    front of a job for a card about to run dry (VICTORY_SEND_FIRST_PART, on):
    admit_submission, after group_reads and before anything of the submission
    is done, asks of a joined job whether at most one flight of ours is
    unfinished (the fence's value + 1 reaches the last value signalled). If so
    it cuts in front of the part that begins nearest the middle of the lists
    (host/joins.rs::first_part_cut), unless a list stands on both sides or
    joinable says the rest may not be prepared behind the front (a title buffer
    copy or a step of ours in it, or a read of what the front writes that is no
    fill the card does). Once a job: neither piece is cut again for this (the
    rest would find the card at most one flight behind, its front, and go a
    part at a time). The piece group_reads left in front, and its rest, may
    still take the job's one cut. The cut costs one more asking of the write
    watch, one more pass of the steps and one flight more.
16. submit_cut, in order (the stage names are the timeline spans; grep them in
    a timeline):
    - "submit: the submission lock": Host::hold(HOLD_SUBMIT). With
      VICTORY_JOIN_READS and a group of parts, group_reads decides, before
      anything is done, whether the card can do the fills of a part that reads
      what the parts before it write (card_steps take_steps checks, "dry"). A
      refusal returns the place to cut.
    - Later::new(late && send_thread::behind()): the recording left to the send
      thread (VICTORY_RECORD_BEHIND). prep::Timer::begin and prep::group are
      the model of prep.rs (off by default). take_coming, sets::begin, and the
      upscale and hudless ids go to streamline.
    - heaps mark: port_journal::needed, else begin_sync_heaps if
      heap_sync_first (off by default).
    - "submit: steps given to the card": card_steps::views (which constant
      buffers the card reads in their host copy), then card_steps (the plan
      and list of reads done on the card in front of the submission's lists,
      VICTORY_CARD_STEPS=2) and group_steps for the parts of a group.
    - "submit: waiting for flights it reads from": a synchronous submission
      settles all (WHY_SYNC). A submission sent ahead waits only if
      late_blocked says it reads title memory a flight may write and the card
      did not take the read: relay_wait(WHY_READ, ...) with relay_exact, until
      the flights that declared that memory have landed, not for all.
    - the heaps' records round begins (begin_sync_heaps, or after the mark).
    - the lists of own steps are put first in runs (and one in front of each
      part in a group); two_queues::probe if planning two queues.
    - "submit: the sweep": host::sweep (idle copies, staging, textures let go)
      only when nothing is in the air. With late_free_present, a settle at most
      each 1.5 s is forced to make that moment.
    - STARTED += 1 (this_submission); shadow::preparing(number).
    - "submit: asking the write watch": with watch::once (default on),
      batch.copy_spans, plan_front, gather_ranges and watch::ask_once (the asking's kernel call goes through
      `heapfeed::ask` (04, 4.4): the heap's fed regions are answered from the title's statements, not the kernel).
    - "submit: title bytes under flights' writes": send_thread::wait_placed;
      if flights are in the air, the stale pass finds title bytes under ranges
      flights may write (stale_from_spans with VICTORY_STALE_FROM_SPANS, or
      stale_under_flights), optionally beside (stale_beside, VICTORY_STALE_BESIDE).
      A non-empty answer is settle_stale: relay_wait(WHY_STALE) up to 3 rounds
      with relay_exact and card steps, else a full settle.
    - "submit: refreshes ahead of writes": batch.refresh_front, or
      refresh_ahead (the refreshes of copies shaders write, together, before
      the steps).
    - "submit: the lists' steps": each run's run_deferred does its CPU steps
      (title buffer copies, fills of upload memory, runs of code of ours, copies
      at their place with Placed::prepare); prelude_uploads; HostList::prelude
      (below); lists get pushed in order.
    - "submit: the last refreshes": batch.flush (or flush_with_fills with
      VICTORY_GROUP_PASS); batch.wait_beside; memory::landed refreshes with
      VICTORY_MEMORY_LAND_SENT; watch::ask_once_end.
    - "submit: snapshots": shadow::take_snapshots.
    - "submit: copies in the card's memory": with the relay, if the results area
      is low (card_results_low) settle WHY_MOST first. Then picked::declare and
      Shadow::writing declare what shaders may write (declared_writes). This
      must come last, so that no refresh of this submission leaves it alone.
    - tile mappings pending (memory::tile_maps_pending): flushed on the host
      queue; with async compute the compute queue is told first.
      Sparse unmaps also order the direct queue after the already-published
      pieces copy fence, under the submission lock. New mappings do not take
      this dependency; future copies cannot be included in the waited fence.
    - card_before: the sends of changed ranges and the compare to run after
      the lists. Inline on the submitting thread, or, when VICTORY_CARD_BEHIND
      conditions hold (see invariants), as a Tail for the send thread, with the
      plan filled in a CardLate slot before the fence is signalled.
    - "submit: waiting for the heaps' records": VICTORY_HEAPS_ON_CARD makes the
      card wait on the records thread's fence (queue_wait, WaitSite::Heaps); on
      error the thread waits itself (descriptor::wait_round).
    - "submit: sending": *submitted += 1 reserves the fence value. Job::new,
      with_before(later.take()), with_tail(tail); then send_thread::hand_over
      (or Job::run here if the thread is off). async_compute::flight builds ops
      for a submission that has a compute part or waits for one.
    - "submit: noting what is in the air": builds Sent; returns (guard, Sent).
17. Back in send_late: under LINE, join_ranges(written, ...), flying += lists,
    target = fence value, push Late::Run(Flight), tell_writes (or write them at
    once with VICTORY_EARLY_SIGNAL=2). Then, by what is true:
    - told && !late_writes (VICTORY_LATE_WAIT_WRITES=0): settle WHY_WRITES;
    - asked sizes: settle WHY_READ;
    - lists in the air >= late_most (VICTORY_LATE_WAIT_LISTS, 256): relay_wait
      WHY_MOST until fewer (relay_exact) or settle;
    - else wake_late_helper.
    Then drop the lock, late_poke::after_send, prep::commit.

### D. HostList::prelude: states of textures before a list

18. For each list of the submission (host/lists.rs::HostList::prelude, called from
    submit_cut). It records what must run before the list on the card: moves
    each texture from its real state to the state the list starts with and
    sets the real state to what the list ends with (copy.state.swap); twin
    copies for depth textures with a colour twin; alias copies due
    (copyskip); texture uploads decided at submission. Returns (handoff,
    prelude): a handoff list for a compute list (VICTORY_ASYNC_COMPUTE) and the
    prelude list. With later behind and no uploads the recording is queued as
    Work for the send thread. The states lock is not held while recording.
    The prelude comes from PRELUDES / prelude_pool_of(engine), is reused after
    the list landed.

### E. The send (victory-send, or victory-submit without the thread)

19. send_thread.rs::worker pops an Item. Job::run: runs before (the recording,
    constant slots), then tail (card_before in the Tail, marks "took" so waiters
    for the take are woken, adds the sync list at its place), then
    paged_before, then ExecuteCommandLists for each cut range, then Signal(fence,
    value). With ops: async_compute::run does the calls to the two queues and
    the retire queue's signal. After: awake::sent, host.card_sent. If a panic
    skipped the signal, the worker signals it; the signal always happens.
20. Item::Call is a call queued behind the jobs (VICTORY_PRESENT_BEHIND:
    swap_chain.Present is called here after the present's copy list).
21. The fence value is not complete until this thread signals; every wait and
    landing goes by completion. That is why the Flight can go into LINE before
    the send.

### F. The older paths (only when the line is off)

- submit_cut (queue.rs): lists before the first that waits for a memory value
  run at once (late: execute_late; else host.execute and tables_done); the rest
  is held part by part in Queue.held (Held::Value then Held::Run) and run by
  release_held when the values are in memory.
- submit_split: as above but cut list by list (waits_by_list).
- plain: the whole submission is held behind an unmet fence or value, else
  Host::execute at once.
- release_held(all): runs what a queue holds as far as its fences/values are
  met, for each queue in WAITING, in order; at a present all=true passes the
  waits (a wait is not kept across frames) with a WARN
  (E-GPU-QUEUE-WAIT-MEMORY-VALUE-MET and E-GPU-QUEUE-QUEUE-STILL-HELD-SUBMISSION).
  With the line, release_held only wakes the line.

### G. Waits and their names

Host::settle(why) and relay_wait(why) take a reason (consts of host/line.rs):

| const | value | name in the log | who asks |
|---|---|---|---|
| WHY_SYNC | 2 | a synchronous submission or present | Host::execute path, settle_for_present, the sweep, upcheck |
| WHY_CARD_DONE | 3 | the card had run them | late_helper (only without the relay) |
| WHY_VALUE | 4 | a wait for a memory value | late_met when the flights' writes are not known |
| WHY_STALE | 5 | title memory changed under shader writes | the stale pass (settle_stale, or settle) |
| WHY_READ | 6 | title memory read | late_blocked (buffer copy, fill of upload memory, texture; counted apart in LATE_STATS 15-17); sizes asked; HOST_READ |
| WHY_RUN | 7 | a step of ours | late_blocked, ReadOf::Run |
| WHY_MOST | 8 | lists in the air | send_late; card_results_low |
| WHY_WRITES | 9 | bottom-of-pipe writes | send_late with VICTORY_LATE_WAIT_WRITES=0 |
| WHY_FENCE | 10 | a blocking fence wait | fence.rs::set_event_on_completion with no event; draw.rs and descriptor/host.rs bake and slot waits; external::finish_submitted |

With the relay on (the shipped case), Host::settle does not settle:
relay_wait(why, |line| line.line.is_empty() && !line.settling) waits on
LINE_LANDED until the landing thread has landed everything in the air.
host/settle.rs::settle_now (every settle from outside a submission) takes the
lock only to count the things put in line, lets it go and waits for those
(VICTORY_SETTLE_UNLOCKED, on; 0 holds it through the wait). A list thread's
texture bake (execute_sync_internal) sends its upload list as a flight
(execute_own) and waits for the landing of everything up to it, also without
the lock (VICTORY_SYNC_FLOWN, on; 0 is the old settle and card wait under it).
A bake that moves no slot and remakes no view does not wait at all
(execute_unwaited, docs/render/07 case 10): the flight's order on the queue is
what its readers need. That is the direct queue's order: with
VICTORY_ASYNC_COMPUTE execute_unwaited waits for the landing itself.
Before that the bake settles once (draw/bake.rs flush_for_bake), never in a
loop: a settle cannot clear flips of lists not yet submitted, and without the
lock each further one would wait for what was submitted during the last. A
source whose upload is on a list submitted meanwhile is published after the
bake's wait (HostHeap::flip_waits).
Where a slot does have to be pointed elsewhere, nobody stands either
(VICTORY_BAKE_BEHIND, on; 0 is the wait above): the descriptor is made aside
(HostHeap::show_later_than_the_card) and copied to its slot at a point of the
drawing queue (Host::behind_the_card: the queue signals a fence and waits on
another; `victory-behind-card` waits for the first, writes, signals the
second). The lists sent before have run and read what the slot held; the
bake's list and all after it start when it is written, after the upload. The
flips still in the air are shown the same way, so the settle goes too. A slot
written again before the point, from the same record too, is left as that write
made it (Made::set_aside: any publication cancels what was made aside). Left
waiting: views to be made again (levels on demand), a slot that shows no
texture now, whose old view the title released, or with a raw twin, a view that
could not be made, and, with VICTORY_BAKE_LISTS_GROW=0 only, all 8 upload lists
in the air (bake.lists_full; unset, one more is made: bake.lists_past_the_kept). The work
behind the card takes no lock that is held while somebody waits for the card.
What still waits under the lock is the submitting thread's own: title memory it
must read or refresh (WHY_READ, WHY_STALE), lists in the air (WHY_MOST), card
results (card_results_low) and the old synchronous submission (host.execute,
execute_sync_internal without the relay). Timeline span names for relay_wait are
"waiting for landings: ..." with the reasons above. LATE_WAITED[why] gets the
microseconds; each holder of the lock is counted in LOCK_HELD by kind
(HOLD_SUBMIT, HOLD_SYNC, HOLD_VALUE, HOLD_FENCE, HOLD_OTHER, HOLD_CARD_DONE).

Unrelated names that look alike: prep.rs has its own Why (admission of a
group: another queue, a wait not met, a present between, refreshes still to
come, its steps write title memory, the steps before wrote it, it reads what
the one before writes), and two_queues.rs has Why for waits between two
planned queues (Card, Steps, Texture, Value, Tiles, Handoff, Ours).
behind.rs NJ_* is the third list (why a join stopped).

### H. Presents and two queues, in one paragraph each

- Present: the title's present is an entry in the line. When its turn comes
  show_planes copies the frame to the back buffer. With late_free_present
  (late stage 3, which the relay gives) the copy is a flight of its own
  (Host::execute_own) and Present is queued behind it
  (VICTORY_PRESENT_BEHIND, send_thread::queue_present); the line's count of
  presents stays up until the call ran (hold_present, release_present), so
  VICTORY_SUBMIT_FRAMES still bounds the frames in flight. Details in
  09-present-indirect-rt.md.
- Two queues (async_compute.rs, VICTORY_ASYNC_COMPUTE=1, off): a title compute
  list is recorded as a compute host list (engine_for) and goes to a compute
  host queue; fences ld (direct) and lc (compute) order the queues; a copy
  queue (retire) signals the host fence in order so that "it reached N" still
  means everything up to N ran. two_queues.rs is the plan (VICTORY_ASYNC_QUEUE=plan:
  counts only; "=1" is not built and plans). Lane::across() is false while
  two_queues::on(), so no join across queues while it is planned or on.
  With actual async compute, RT builds and copies wait for earlier RT reads
  and writes on the other queue; traversals wait for the last writer there.
  A later read does not erase the last writer. Mixed submissions conservatively
  mark both queues (upstream b194d52c, #5507). The unsafe no-order diagnostic
  can still suppress these waits.

## 6. Switches

Defaults are what Play-VIctory.cmd sets ("set" with the value) or "not set"
(the code default applies, given in the second column of "what it changes").
Reading: "once" is read once (OnceLock); "live" is a toggled!/toggled_off!/
asked_for! switch that VICTORY_AB can flip in ab and diagnostics builds, and
that is read once in the shipped build (the macros say so in switch.rs).

| name | Play-VIctory.cmd | what it changes | read |
|---|---|---|---|
| VICTORY_THIN | set 1 | list::thin::wanted: also turns the line on (behind::on), provided started() finds late_free_present (relay, late stage 3) and cuts | once |
| VICTORY_ASYNC_SUBMIT | not set | =1 turns the line on without thin; needs late_free_present and cuts or a warning E-GPU-QUEUE-BEHIND-VICTORY-ASYNC-SUBMIT-1 and no line | once; live with VICTORY_AB in ab builds |
| VICTORY_QUEUE_WAIT | not set (on) | =0: queues do not wait for fences; every submission runs when made | once |
| VICTORY_SPLIT_WAITS | not set (on) | =0: submissions held whole behind a memory value | once |
| VICTORY_CUT_WAITS | not set (on) | =0: lists not cut at their waits (the line needs it: started() fails) | once |
| VICTORY_WAIT_FORCE | not set (on) | =0: a present does not pass unmet waits; the title can stop for good | once |
| VICTORY_STUCK_WAIT_MS | not set (off) | N ms: the line stood at waits nothing meets with no present in it for N ms: the oldest goes regardless, as a present would send it. Unset: the line only says so after 4 s (`E-GPU-QUEUE-BEHIND-LINE-STUCK`, with what each queue stands at) | once |
| VICTORY_SUBMIT_DEPTH | not set (64) | submissions in the line before the title's thread waits | once |
| VICTORY_SUBMIT_FRAMES | not set (1) | presents in the line before a present call returns | once |
| VICTORY_SUBMIT_HIGH | set 1 | victory-submit at time-critical priority (toggled_off!, default off in code) | live |
| VICTORY_JOIN_QUEUES | set 1 | Work::across: join entries of any queue up to a present; not while two_queues::on | live |
| VICTORY_JOIN_PARTS | set 16 | most parts in one group (code default 1); only with ahead_of_writes | once (ab: live through JOIN_PARTS and JOIN_MORE) |
| VICTORY_JOIN_LISTS | set 96 | most lists in one group (code default 48) | once |
| VICTORY_JOIN_MORE | not set | ab only: 32 parts and 256 lists while on | live |
| VICTORY_SEND_FIRST_PART | not set (on) | =0: a job of the line is prepared whole and sent once; on: with at most one flight unfinished the first submissions of a joined job are prepared and sent first, once a job (step 15) | once (live in ab) |
| VICTORY_JOIN_READS | set 1 | a part that only fills what the parts before write can join (needs CARD_STEPS and relay_exact) | live |
| VICTORY_REFRESH_AHEAD | not set (on) | =0: refreshes of copies shaders write are not done together ahead of the steps; also turns joins to (1,1) | live |
| VICTORY_REFRESH_FRONT | not set | refresh everything in front in one go (also on when JOIN_PARTS > 1) | live |
| VICTORY_FRONT_AHEAD | not set (off) | threads refresh the front while the submission stands in the line | live |
| VICTORY_FRONT_JOINT | not set (off) | the submitting thread does it for all standing submissions at once | live |
| VICTORY_FRONT_AHEAD_THREADS | not set (2) | 1 to 8 front threads | once |
| VICTORY_LATE_WAIT | not set | 0 off, 1, 2, 3 (stages of "late"); unset gives 3 when the relay is on | once |
| VICTORY_RELAY | set 2 | the relay thread lands flights; 1 the first stage, 2 waits only for the flights that declared the memory | once |
| VICTORY_RELAY_COPY | set 1 | the relay fetches over the copy queue (needed for RECORD_BEHIND) | once |
| VICTORY_LATE_WAIT_LISTS | not set (256) | host lists in the air before WHY_MOST | once |
| VICTORY_LATE_WAIT_WRITES | not set (on) | =0: a submission with bottom-of-pipe writes settles at once (WHY_WRITES) | once |
| VICTORY_SETTLE_UNLOCKED | not set (on) | =0: a settle outside a submission holds the lock through its wait | live in ab |
| VICTORY_BAKE_WAIT_SOURCES | not set (off) | =1: a bake waits for the card only where one of its own source slots moves; the flush settles nothing | once |
| VICTORY_BAKE_BEHIND | not set (on) | =0: a bake that moves a slot stands for the card instead of writing it behind the lists in the air | live in ab |
| VICTORY_BAKE_LISTS_GROW | not set (on) | =0: with 8 bake upload lists in the air a list thread waits for the whole line | live in ab |
| VICTORY_SYNC_FLOWN | not set (on) | =0: execute_sync_internal (bake uploads) settles all and waits for the card under the lock | live in ab |
| VICTORY_LAND_EARLY | not set (off) | the landing tells title-memory waiters early | live |
| VICTORY_HOST_READ_WAIT | set 1 | a host read of title memory waits for flights (WHY_READ) | once (asked_for) |
| VICTORY_EARLY_SIGNAL | set 0 | 1: title fences set at the send, 2: bottom-of-pipe writes too | live |
| VICTORY_HEAPS_ON_CARD | set 1 | the card waits for the heaps' records, not the thread | live |
| VICTORY_SEND_THREAD | set 1 | the send thread (only exactly 1; late() needed) | once |
| VICTORY_RECORD_BEHIND | set 1 | recording of own lists done by the send thread; needs RELAY_COPY and no compute | live in ab |
| VICTORY_SENDS_BEHIND | set 1 | the sends' list recorded by the send thread | live |
| VICTORY_SEND_IDLE_TRIM | 1 (code default off) | under host pressure, release returned send uploads idle for at least five seconds; never touch submissions in flight | once |
| VICTORY_CARD_BEHIND | set 1 | card_before done by the send thread (the Tail) | live |
| VICTORY_PLACED_BEHIND | set 1 | copies at their place prepared by the send thread too | live |
| VICTORY_PRESENT_BEHIND | set 1 | swap_chain.Present called on the send thread | live |
| VICTORY_COPIES_IN_PLACE | not set (on) | =0: title buffer copies all at submission on the CPU | once |
| VICTORY_PLACED_FORWARD | not set (off) | a fill after a placed copy reads the copy's source | live |
| VICTORY_PLACED_ORDER | not set (on) | a placed copy only blocks what is behind it; cut the submission there | live |
| VICTORY_CARD_STEPS | set 2 | 1 constant buffers, 2 also title buffer copies, done on the card behind the flights | once |
| VICTORY_FILL_TITLE | not set (off) | small fills the title wrote do not wait for flights | once |
| VICTORY_ASK_ONCE | not set (on, =0 off) | one write-watch asking for the submission | once |
| VICTORY_STALE_FROM_SPANS | set 1 | the stale pass from the refreshed spans | live |
| VICTORY_STALE_BESIDE | not set (off) | the stale pass on a thread beside the refreshes | live |
| VICTORY_PREP_WORKERS | not set (1) | 2 or 3: tickets in order (nothing is prepared beside anything yet) | once; ab live |
| VICTORY_PREP_MODEL | not set (off) | times the sections and prints the model lines | live |
| VICTORY_PREP_OTHER_QUEUE | not set (off) | the admission test of the prep model does not refuse a group for being on another queue than the one before; the model line prints that rule beside the strict one | once |
| VICTORY_ASYNC_COMPUTE | not set (off) | the title's compute lists on a compute host queue | live |
| VICTORY_ASYNC_QUEUE | not set | plan: counts how it would go; 1 is not built | once |
| VICTORY_PRELUDE_UPLOADS | not set | texture uploads decided at submission, in the prelude | once |
| VICTORY_THIN_VERIFY | 1 (code default off) | recordings are done only after being looked at again once submitted | once |
| VICTORY_WAIT_SPLIT | set 1 only in the diag launch | stats only: landing wait split by card run or not | live |
| VICTORY_GPU_TIMING_SYNC | not set | with GPU timing: =1 turns late off (every submission waited for) | live |
| VICTORY_REFLEX | not set | the first direct submission and the present are marked | live |
| VICTORY_AB | not set | flips the "live" switches above in a run (60 pairs, +-0.1 ms) | once |

Notes on reading this table: VICTORY_ASYNC_SUBMIT is documented in
behind.rs as the switch, but the launcher never sets it: the line is on by
VICTORY_THIN=1 (behind::on, "|| thin::wanted()"). The comment on
VICTORY_SUBMIT_HIGH says off by default; the launcher turns it on. The doc of
VICTORY_ASK_ONCE (watch/asking.rs, before "once()") says off by default; the function
is on unless =0.

## 7. Invariants and races

What must hold:

1. Order within a queue is the title's. Lane::step takes a queue's head only;
   take_along takes only entries behind it in the same queue (or any queue
   with across, up to a present, never past a wait not met).
1a. A recording is done (Recording::done) only after it was looked at again
   once the title submitted it (VICTORY_THIN_VERIFY): descriptor records read at
   its translation are read again, and it is translated anew if one changed. The
   line therefore never unfolds a recording translated from records the title
   had since written.
2. A submission's host lists must be taken from the title's lists
   (list::detach) before the title can reset them. The Detached carries the
   upload memory and the dynamic descriptor slots until the host has run them.
   Cost of breaking it: the title resets a list the card has not read.
3. Nothing in the line is told to the title earlier than the card has run
   it. Fence values and bottom-of-pipe writes are told by landings (06), in
   order. VICTORY_EARLY_SIGNAL breaks this on purpose and is off.
4. The Flight is in LINE before the next submission looks at it, and the
   fence value is signalled by the send thread. Waits go by completion, not by
   a "sent" flag. A job is always signalled, even after a panic or an empty
   list (send_thread::worker).
5. Submissions are prepared one at a time, under the submission lock, in the
   order of the line. prep.rs tickets (T-A plan, T-B declare, T-C stale, T-D
   send) check this order; with one thread they are always at once.
6. Declared shader writes (Shadow::writing, picked::declare) come last in
   preparing, so no refresh of the same submission leaves a range alone
   without knowing. Any step of ours that reads title memory a flight may
   write has to wait for the flights that declared it, or run on the card.
7. A title fence wait without an event must drain the line and settle first
   (fence.rs::set_event_on_completion), then poll up to 250 ms.
8. A CPU thread must never wait for the line from inside the line:
   no_drain_here sets OURS for victory-submit, and sync submissions of ours
   from worker threads use execute_sync_internal (no drain). It returns when
   its list and everything given to the card before it have landed; the card
   order it needs (bake uploads ahead of the title list that samples them) is
   the queue's, not the lock's.
9. behind.rs const assertion: NJ_VALUE, NJ_FENCE, NJ_OTHER must equal
   prep::STOP_VALUE, STOP_FENCE, STOP_OTHER. Add a new NJ_ value only after
   those.
10. The shipped combination needs: late() (relay stage 3), cuts() (not
    QUEUE_WAIT=0, SPLIT_WAITS=0, CUT_WAITS=0), late_free_present for the line.
    VICTORY_RECORD_BEHIND also needs RELAY_COPY and no async compute; CARD_BEHIND
    needs RECORD_BEHIND and SENDS_BEHIND and the Tail conditions in
    submit_cut (flown, no compute lists, no probe, no model, not upcheck).

What breaks, known faults and measured dead ends (headings in docs/findings.md
unless said):

- Whole-submission holds made queues wait for each other (the reason for
  VICTORY_SPLIT_WAITS and VICTORY_CUT_WAITS): runs 27-30 and 33 are cited in
  the doc comments of queue.rs; a title reached its present after about 2.5 s.
  Not in findings.md; in the code comments only.
- VICTORY_EARLY_SIGNAL=1 with VICTORY_MARKS: meshes vanish for a frame; off in
  the launchers since 1/12 (docs/tried.md "On in the launchers (gained)";
  findings.md "1/12, morning: what made one frame in four long, and what is
  left", section "The cause of the flicker (dipe-1201-1207)"). The cause found
  there is a landing over memory the title has given out again, with
  a page that goes up whole between two submissions; WC_NO_BACK takes it away.
  Inferred: this is the landing half (06-landing.md) of a fault of send order.
  The launcher's own vanishings had another cause, a translation that read
  descriptor records too early; `VICTORY_THIN_VERIFY` mends it (02, 5.2).
- VICTORY_LATE_WAIT_LISTS=1024 breaks the picture (gv1 in findings.md 1/12).
- VICTORY_FRONT_AHEAD (+0.3 to +0.6 ms) and VICTORY_FRONT_JOINT (+2.15 ms) are
  listed as measured worse in docs/tried.md ("The submitting thread").
- Preparing two groups at once was tried and dropped: "The end of a submission
  on a thread of its own, again" and "...declared writes per submission"
  (2026-11-27). The state a submission declares into (the per-copy pending
  lists) is shared, so two submissions cannot be prepared whole beside each
  other. prep.rs is the preparation of that design (tickets and the model);
  its dispatcher is not written (findings.md "Submission groups prepared
  beside each other").
- VICTORY_JOIN_SENDS (one call per submission), VICTORY_SKIP_CLOCK: off,
  findings.md "Calls to the queues, counted and joined".
- A wait that is not met at a present is passed with a WARN:
  E-GPU-QUEUE-BEHIND-QUEUE-STILL-STOOD-WAIT (the line) or
  E-GPU-QUEUE-QUEUE-STILL-HELD-SUBMISSION (older path), once per run. If it
  shows, the title's signal was lost or came after the present.
- A job that reaches the send thread out of order warns four times
  (E-GPU-HOST-SEND-THREAD-SUBMISSION-REACHED-THREAD-SENDS) and is still sent,
  because holding it would leave its fence unsignalled.
- A race the code leaves on purpose: the title's CPU may write a fence or a
  memory value with no call of ours. The line's thread looks again each ms when
  it stands at something (Lane::serve), so a wait can be met up to a
  millisecond late. IDLE_STUCK in the log counts it.
- Known surprise: lists named twice in one submission that waits for memory
  values run once (detach_parts logs E-GPU-LIST-LIST-NAMED-TWICE-SUBMISSION).
- The wait for a memory value that a flight in the air will write is
  declared met without waiting. That is correct only if the flight's write
  of that value is the last write to that address in the flights before it
  (late_met_in checks "unsure" for shader or other writes); inferred: a
  title that reuses a label before the write is published is covered by
  host/line.rs::publish_relay_write (tests relay_predictions_*).

## 8. How to look at it

Log lines (grep these words; all are per frame, printed every few seconds by
the frame-rate line in host/meter_window.rs):

- "submissions prepared by a thread of ours, per frame (VICTORY_ASYNC_SUBMIT)":
  submissions and presents a frame, line depth, thread work in ms,
  title waits for room / at presents / in drains, "waits not met at a present",
  parts prepared together.
- "that thread stood": ms with nothing in the line and ms with entries not free.
- "submit line: since the world began, ...": a plain line on stdout once a minute, in every build and past the log's
  filter. The stands for a list translation by where the first list not translated was (ready queue, being translated,
  parked at its close, no translator), apart for frames the present held (its job took 10 ms or more) and did not;
  since the world began, ms a frame. The flight dumps hold the same per second (`line.list_*`, `line.frames_*`). How
  to read it and why it is there: [findings-list-next-2026-12-22.md](../findings-list-next-2026-12-22.md).
- A thread that waits for the line (`drain`, `before_sync`, a submit's or a present's wait) holds no lock of the layer.
  Nothing checks it; a translation on the line would turn a breach into a deadlock (same file, step 4).
- "submissions that took nothing more along, per frame, by why": the NJ_* list.
- "jobs cut so that their front goes to a card about to run dry, per frame (VICTORY_SEND_FIRST_PART)": cuts made, and jobs left whole by joinable, by why.
- "submissions sent ahead per frame": sends, settles by WHY_ reason.
- "of the waiting for the card in settles, per frame, by what settled": ms by
  reason.
- "the submission lock held per frame, by holder".
- "the relay per frame (VICTORY_RELAY=1)", "landings that told the waiters",
  "host reads of title memory", "waits for landings over title memory read or
  changed" (VICTORY_WAIT_SPLIT=1).
- "submissions sent by a thread of their own per frame (VICTORY_SEND_THREAD=1)",
  "copies in the card's memory prepared by the send thread",
  "presents called by the send thread", "recording and constant slots done by
  the send thread".
- "prep model", "model:", "prep tickets a frame" (VICTORY_PREP_MODEL=1).
- "title buffer copies at their place in the lists, per frame".
- "waits for the copies put in lists, made to the point per frame (VICTORY_PLACED_PRECISE)": waits made and left out for the puts of copies at their place (`host/placed_wait.rs`).
- "refreshes in front done ahead, per frame (VICTORY_FRONT_AHEAD)".
- "two host queues, planned per frame", "async compute per frame".
- First-use INFO lines: "a submission is given to its queue part by part",
  "lists of a submission are held for a memory value", "a queue is told to wait
  for a fence", "a queue waits for a fence not reached yet", "submissions are
  prepared and sent by a thread of ours", "submissions are sent to the card
  without a wait for each", "submissions sent ahead are sent by a thread of
  their own".
- WARN ids: E-GPU-QUEUE-BEHIND-VICTORY-ASYNC-SUBMIT-1,
  E-GPU-QUEUE-BEHIND-QUEUE-STILL-STOOD-WAIT,
  E-GPU-QUEUE-WAIT-MEMORY-VALUE-MET, E-GPU-QUEUE-QUEUE-STILL-HELD-SUBMISSION,
  E-GPU-HOST-CARD-TOLD-WAIT-HEAPS,
  E-GPU-HOST-SEND-THREAD-SUBMISSION-REACHED-THREAD-SENDS,
  E-GPU-HOST-CARD-STEPS-JOIN-READS-CHANGED, E-GPU-HOST-SLOW-HOST-SUBMISSION
  (synchronous path, over 250 ms).

Timeline spans (the timeline module, diagnostics): "the title's
ExecuteCommandLists", "the title's queue Signal", "the title's queue Wait",
"the line: a submission" (also "submissions joined", "a present", "a signal",
"a wait that is met"), "a submission waits for room in the line", "a present
waits for the one before it to be sent", "waiting for landings: ..." and the
"submit: ..." stages listed in section 5.

Probes and diagnostic switches: VICTORY_AB (in-run A/B, the way to compare
any "live" switch); VICTORY_WAIT_SPLIT; VICTORY_PREP_MODEL; VICTORY_BURN_TITLE, VICTORY_BURN_CARD,
VICTORY_BURN_SUBMIT (ab: add CPU or card load at a point to get a slope);
VICTORY_LATE_WAIT=0 (every submission waited for: a run with no flights; the
picture of reference when a flicker is looked for, as in "orc1" of the 1/12
entry); diagnostics builds write SUBMIT / RUN / WAIT lines through
capture::op into the frame's ops file.

Replay: victory replay (docs/replay.md) records and replays card work. The
submission here is CPU work (the line, the preparation, the declares), so a
change in this part needs the game; replay can only show what the lists do
once sent. (docs/replay.md: "a change of CPU code needs the game".)

Tests that cover it (cargo test, from the file's tests module):
- queue/behind.rs: a_submission_needs_what_was_written_before_it_and_its_queues_waits,
  wait_acceptance_* (4 tests), marks_waits_for_a_republished_* (2),
  queues_keep_their_order_and_wait_for_each_others_fences,
  push_ticket_and_count_up_to_track_blocked_queue,
  submissions_take_those_behind_them_along,
  a_present_goes_behind_everything_before_it_met_or_not,
  the_title_goes_on_and_is_told_in_order. They use a test type T for Work.
- queue.rs: queue_signals_complete_at_once, console_queues_are_created_as_on_pc,
  timestamps_and_values_are_written.
- host/relay_tests.rs tests: a_settle_waits_for_what_was_in_the_line_and_no_more,
  flights_land_in_the_order_they_were_sent, relay_predictions_*.
- host/send_thread.rs: rising_fences_are_in_order,
  a_plan_number_of_zero_is_ignored, a_lower_plan_number_is_flagged,
  a_repeated_or_lower_fence_is_flagged.
- host/prep.rs: the model and the tickets (one_worker_is_the_sum_of_everything,
  tickets_keep_each_sections_order, ...).
- host/two_queues.rs and host/card_steps.rs (steps_that_depend_on_one_another_are_taken_in_order,
  copies_at_their_place_stand_in_the_way_of_what_is_behind_them, ...).
Not covered: Lane::serve with the real Job (the tests use T), submit_cut as a
whole, the order between victory-submit and victory-send, the thin recorders'
Job::Lists path. (inferred from the test lists; no test of these names found.)

## 9. Costs

All on the RTX 4070 SUPER, the street save, quick or release builds as named in
findings.md. A pair of runs is worth +-1 ms; an in-run A/B of 60 pairs
+-0.1 ms (docs/tried.md).

- The line's thread, victory-submit: 11 to 15 ms of CPU a frame; each group
  takes 2.4 ms to prepare and 2.05 to run (ntm2, docs/tried.md "What holds
  the frame"). Its cycle is near the card's.
- Gains of the switches that moved work off the submitting thread (docs/tried.md,
  "On in the launchers (gained)", frame ms, negative is faster): RECORD_BEHIND
  -0.8 and SENDS_BEHIND -0.6; JOIN_QUEUES -0.77 (es7, once the fences were set
  at the send; -0.41 in fb1), JOIN_READS -0.39 (es7); PLACED_BEHIND -0.50 and
  PRESENT_BEHIND -0.53 (es3; mixed in others); SUBMIT_HIGH -0.39 to 0 (es4).
- Measured worse and left off (docs/tried.md): FRONT_AHEAD +0.3 to +0.6,
  FRONT_JOINT +2.15, WRITES_BESIDE +0.48, ASYNC_COMPUTE +0.62 +-0.19 (ac2) and
  +0.71 +-0.06 (nk9), pipelined end of a submission +0.44 (pipe1) and -0.83
  mean with median +0.35 (pipe2) in "The end of a submission on a thread of its
  own, again".
- JOIN_PARTS: in code comment, run submit-1 (the dorm), 12 of 28 parts joined at
  eight: the thread worked 51.4 ms a frame instead of 54.8, the frame was 0.6 to
  3 ms shorter (host/joins.rs). Group counts: "some 61 submissions a frame, 21
  groups stayed" before JOIN_QUEUES (fj2-1129-1849, behind.rs).
- PLACED_FORWARD: 2,200 fills forwarded in 5 s; with RESULTS_RING, p95 31.17 to
  25.00 (g5fwd) with EARLY_SIGNAL and MARKS on; without them p90 -0.4 and -0.5
  (docs/tried.md, "Measured 1/12, off"). The waits it removes: about 55 to 65
  waits of 14 ms in 5 s (g3names-1201-0930).
- Waits of the submitting thread in the long frames: 9.7 ms more than in the
  short ones, 7.1 of it in relay_wait at submit_cut for title memory read and
  2.6 in a settle for card_results_low (f60tr16, findings.md 1/12 morning).
- Settles outside the lock (VICTORY_SETTLE_UNLOCKED): noise in lock1-1127-1716,
  where only submissions held the lock. The flight records of 20/12 have list
  threads holding it across their waits (547 of 550 ms of the line's waits of
  2 ms or more), so it is on since 22/12 (findings-line-spikes-2026-12-22.md).
- The calls to the host queue: the title makes about 2 ExecuteCommandLists a
  frame; the host 3.9 with parts joined plus 1 of the send list (2026-11-27,
  "Calls to the queues, counted and joined"). Not a wall.
- What the frame is bound by today: with none of our draws the frame holds
  the 60 Hz clock (f60cut-1201-0133); as it is p50 about 20 ms. The part of
  that which this stage owns is not measured as one number: use the
  "submissions prepared by a thread of ours" line (work, waits) and
  the "submissions sent ahead" line (settles by reason).
- prep.rs model ("model: X -> Y ms"): not measured in any run listed in
  findings.md ("Nothing here is measured yet").
- Priority and cores: CORE_SPLIT gives the last core to victory-submit and
  victory-send (findings.md 1621: cs0..cs2, p50 about 30 ms in the 28/11 base,
  no clear gain; inferred from the three p50 values only).
