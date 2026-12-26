# Flights, landing, read-backs and what the title is told when

Part 06 of the map of how a frame of the title is rendered by this layer. It is
about what happens after a submission has been sent to the card: how the layer
keeps it in the air, how the bytes the shaders wrote come back into title
memory, and when the title is told that the work is done. Read
[01-frame-and-threads.md](01-frame-and-threads.md) for the threads,
[05-submission.md](05-submission.md) for how a submission is prepared and sent,
[04-memory-copies.md](04-memory-copies.md) for the host copies and their
refreshes. Everything below was checked against the code on branch
claude/fps30-integ; what is inferred says so.

## 1. What it is for

The title runs on a console where CPU and GPU share one memory. Here the
shaders write to the card, and the title's CPU reads title memory. So after the
card has run a submission, what its shaders wrote must be put back into title
memory before the title can look at it, and the title must be told "done"
(fence values, bottom-of-pipe writes) only after that.

The layer does not wait for each submission. It sends it as a "flight", keeps
going, and one thread (the relay, `victory-relay`) lands the flights in order:
it fetches and merges what the shaders wrote, does the read-backs, then writes
the values and signals the fences. Whatever could observe a flight's result
waits for that thread at the point where it would observe it.

`VICTORY_LAND_RANGE_PLAN=1` (off) reuses the union of dirty and newer-sent
exclusions across pieces of a same-copy landing run; it preserves the old
relative complements and falls back for invalid exclusions. No fetch, byte,
mapping or fence policy changes. `VICTORY_LAND_RANGE_STATS=1` separately
counts exclusions and the old scan upper bound, not elapsed time.

`VICTORY_LAND_BORROWED=1` (off) takes the same job keys and same-copy
merge runs directly from the relay's immutable metadata. The job pool joins
before the relay reuses its fetch buffer; the merge lock and dirty/sent
snapshot are unchanged. Same-copy block indices are stably sorted in place.
The periodic receipt counts omitted nonempty vectors, their payload bytes
and omitted written-byte atomic additions (the receipt itself adds one
counter update per card job). It does not measure allocator capacity,
GPU transfers or elapsed time. The existing landing timers measure time.

`VICTORY_OWNERSHIP_OBSERVER=1` (off) is an opt-in loader diagnostic with
build-specific private facts. It observes candidate buffer lifecycle events
without affecting landing. A creation flag or lock mode is not evidence of
exclusive ownership; physical aliases and complete reader/release coverage
must be established before changing this contract.

## 2. Where it sits

Input
- Flights come from the submission side: `host/submit.rs::Host::execute_late` and
  `host/submit.rs::Host::execute_parts` (called by the lane thread of
  `queue/behind.rs`, jobs Run and Joined), through `host/submit.rs::Host::send_late`
  (calls `submit_cut`, then puts the flight in the line). The present's own
  copy comes in as a flight through `host/submit.rs::Host::execute_own`.
- Fence signals of the title: `queue.rs::signal` and `queue/behind.rs::signal`
  end in `host/early_signals.rs::late_signal`.
- Bottom-of-pipe writes: collected per list (`deferred().writes`), put in the
  line by `host/early_signals.rs::tell_writes`.

Output
- Title memory (merged shader writes, read-back texels and buffers, values of
  bottom-of-pipe writes), the title's fences (`fence.rs::set`), the state of the
  host copies (`Shadow::copy_back_done`), the lists given back
  (`host/settle.rs::land`, `list::recycle`), `FINISHED` (`finished_flights()`), which
  lets retired objects go (`host/retire_queue.rs::bury`).

Entry points of the landing
- `host/relay.rs::relay_worker`: the thread's loop.
- `host/relay.rs::Host::relay_land`: one landing of the first things in the line.
- `host/relay.rs::Host::relay_card_back`: fetch and merge for copies in the card's memory.
- `host/relay.rs::RelayBack::look` and `merge`: the same for copies in the PC's memory.
- `land.rs::each`, `ordered`, `jobs`, `piece`: the merge on a pool of threads.
- `shadow/land_pieces.rs::Shadow::land_card` and `Shadow::land_back`: the per-copy side of a job.
- `host/read_backs.rs::read_backs` and `texback.rs::land`: read-backs.

Entry points of the waiters
- `host/settle.rs::settle_now` (reasons are the `WHY_*` places), `settle_for_present`,
  `settle_for_fence`, `Host::settle`, `Host::settle_stale`, `late_blocked`,
  `late_met`, `relay_wait`.

Name clash: `VICTORY_MEMORY_LAND_SENT` (`memory.rs`, `host/submit.rs::submit`) is not part
of this. It puts by-address memory stores into the CPU side before the sends.

## 3. Threads

| Thread | What it does here | Locks it takes |
|---|---|---|
| title threads | call the queue entry points; may wait for the relay | none of the host's |
| `victory-submit` (lane, `queue/behind.rs`) | runs `execute_parts`, puts flights in `LINE`, waits (`relay_wait`) at the points of 5.1 | submission lock (`Host::submitted`, `Host::hold`), `LINE`, `QUEUE_ORDER`, `CARD_WORK` while planning |
| send thread (`host/send_thread.rs`) | records and executes the lists; makes the card plan of a flight later (`CardLate`) | `QUEUE_ORDER`, `CARD_WORK`, `LINE` briefly |
| `victory-relay` (`relay_worker`) | lands flights in line order | `LINE` (briefly: to take, to finish); `QUEUE_ORDER` while its fetch goes to the drawing queue; `CARD_WORK` in `card_done` (and in `relay_card_back` without `CARD_WORK_SIDE`); in the jobs, per copy `Shadow::merging` (read) and `Shadow::before`. It never takes the submission lock. |
| `victory-land-N` (pool of `land::each`) | merge jobs of one landing; the relay is one of the workers | the same per-copy locks, and the guards' lock through `land::piece` (`watch`) |
| `victory-under-N`, `victory-take-N` (`land::each_under`) | pools for the title's bytes under flights' writes (04); not the landing itself | per copy |
| `victory-late-wait` (`late_helper`) | with the relay it wakes only on a poke: resets landed lists (`land()`) and looks at what queues hold (`queue::release_held`). Without the relay it waits for the card and settles. | `LINE`; the submission lock only without the relay |

Who waits for whom
- The relay waits for the card: `SetEventOnCompletion` on the host's fence for
  the first flight not yet run (`relay_worker`, the `Err(target)` branch), then
  for its own fetch (own fence and event, `RelayFetch`).
- Waiters wait for the relay on the condvar `LINE_LANDED` (`relay_wait_as`). The
  relay is told of new things on `RELAY_MOVED`. `LINE_MOVED` is the helper's word.
- A waiter may hold the submission lock while it waits (the `HOLD_*` kinds,
  counted in `LOCK_HELD`). That is safe because the relay never takes that lock.
  A settle outside a submission lets the lock go first (`SETTLE_UNLOCKED`, on),
  and a bake's upload list is waited for without it (`SYNC_FLOWN`, on; 05).
- The relay joins its merge jobs: `land::each` returns when all ran
  (`Pool::each_with`; one batch at a time, `Pool::turn`).
- Fetch order: on the drawing queue the relay reads `line().target` and then
  waits for the send thread (`send_thread::wait_idle`), so it does not claim to
  have run behind a flight it overtook (comment in `relay_card_back`). On the copy
  queue (`RELAY_COPY=1`) it does not wait for the send thread.

## 4. Data

The legacy relay (`VICTORY_LAND=0`) reports failed stores after the existing
mapping retries, retaining those ranges in its old reference so a later relay
still sees the difference (upstream 2edf4a74, #5122). An absent title mapping
at the initial read keeps the existing CPU-side policy. The optimized LAND
path uses its own fault-aware merge and take-on-absence policy.

### The line (`host/line.rs`)

`static LINE: Mutex<Line>`. Items are `Late`:
- `Late::Run(Box<Flight>)`: one submission on the card.
- `Late::Write(address, Written, bytes)`: a bottom-of-pipe write that belongs
  behind the flight before it.
- `Late::Signal(fence, value)`: a title fence value that belongs behind the
  flights before it.

`Flight` (not the `Flight` of `host/beside.rs`, which counts jobs of one group):
- `number`: the submission number. `fence`: the value signalled on the host's fence behind it.
- `lists`, `order`: the title's host lists, taken from the title (which may reset
  its own). Held until landed: dynamic descriptor slots, upload memory and scratch
  chunks live in them.
- `back: Vec<Declared>`: per host copy, the ranges its shaders may write, as declared.
- `card` / `card_late`: the plan for copies in the card's memory (`CardPlan`);
  `card_late` is where the send thread puts it (`resolve_cards` takes it at landing).
- `own`: lists of ours that ran ahead (card steps). `texture_back_ranges`: title
  memory the texture read-backs write.

`Line` fields that matter:
- `written`: title memory flights' shaders or texture read-backs may write (joined,
  sorted); what `late_blocked` and `late_met_in` look at. Made by `join_ranges` at the
  send, again at the end of each landing, and in `publish_land_early`.
- `target`: the host fence value behind the last flight. `lists`: host lists in the air.
- `settling`: a landing (or a settle without the relay) is under way. `poke`: the
  helper has work.
- `in_hand`: writes of the things being landed, not yet published; `late_met_in`
  still counts them. `landing`: what the landing's card steps write (`card_steps::Writer`).
- `landed_total` and `landing_n`: with `line.len()` they say how many things were
  ever put in (`put_in_line`), so a settle can wait for exactly those.
- `landed`: lists of landed flights, waiting for the helper to reset them.

Other statics: `QUEUE_ORDER` (count of sends of changed ranges to card copies; a
fetch sent with the count at N ran behind sends 1..N and ahead of every later one),
`FINISHED` and `STARTED`, `RELAY_STATS`, `LATE_STATS`, `LATE_WAITED`, `LOCK_HELD`.

### The compare's results (`host/card_work.rs::CardWork`, `CardPlan`, `CardRange`)

- `CardWork.differs`: one dword per 64 KiB piece compared, in PC memory, mapped.
  Bit 0 says the piece differs, the upper 31 bits are its hash (`torn::flagged`,
  `torn::folded`). The compare stores the hash it made, so each flight's compare
  flags what changed since the compare before it, whenever the pieces are fetched.
- `CardWork.taken`, `out`, `live`, `plans`: dwords held by plans in the air, by plan
  number (`limit`, `wrapped`, `turn`, `read`).
- `CardRange`: `shadow` (the copy), `span` (its pieces), `at` (its first dword in
  `differs`), `compared` (the card compares it; if not, every piece is fetched),
  `picked` (looked at, not declared: a change found is only noted by `crate::picked`
  and never landed).
- `CardPlan.sent_as`: the `QUEUE_ORDER` number of the send the flight ran behind.
  `CardPlan.results`: its number in `CardWork.live`.
- Every declared span is compared, every submission, but for pieces in memory that
  was never committed (below). `hot.rs` keeps history only; `COMPARE_RARE` would
  narrow the compare and is unsound (tried.md, "Unsound or refused").
- `VICTORY_COMPARE_UNCOMMITTED` (on, `=0` off; `lazy/unread.rs`, needs
  `LAZY_POOL_RESERVED`): a declared piece of the title's card-only pool that was
  never committed is left on the card at its first declaration and left out of the
  compare (`CardPlan.unread`). No processor code can see it without a fault that
  commits it, and that lands it first; a commit by a call faults nowhere, so it
  is told (`unread::committed_by_call`, `title_memory::pool_pages_committed`). A
  flight that left it out looks again when it lands (`unread::owed`: committed
  meanwhile, fetched), and a piece committed after it was left out is fetched at
  every declaration, its hash being stale. A landing with nothing committed (a
  change of mapping) is no touch: the piece is left again. Each copy keeps the
  runs left so (`Held::reserved`), and the learned declarations count them as
  written by shaders, nothing ever saying otherwise (`hot::assumed`).
  ([findings](../findings-compare-less-2026-12-24.md))

### Relay's own fetch (`RelayFetch`)

A list (`Prelude`), a fence and an event of its own, the copy queue if asked, a
buffer that grows in steps of 16 MiB (`shared_buffer`, PC memory, mapped),
`suspects` (torn pieces, `torn.rs`), `had` (`land::Had`, what earlier fetches
brought, for `LAND_SKIP`).

### Where the bytes are, hop by hop

Copy in the card's memory (a title buffer whose working copy lives on the card):
1. Title memory: the title writes.
2. Our PC copy (the "CPU side", `Shadow::data`, mapped PC memory; also the
   reference, `held`): refreshes take the title's bytes (04).
3. Card: changed ranges are sent up to the copy's card buffer ahead of the lists (05).
4. Card: shaders write the card buffer.
5. Card to PC memory: the compare writes `differs` (a few dwords per piece).
6. Card to PC memory: `CopyBufferRegion` of the flagged pieces into the relay's
   fetch buffer. The one big hop over the bus. Only flagged pieces, only declared bytes.
7. PC memory to title memory and to the CPU side: `land::piece` merges by dword,
   only where the fetched bytes differ from the CPU side (`safecopy::merge`); title
   memory is read only where they differ. The CPU side takes the same bytes, so the
   next flight's compare is against them. Nothing goes back up: the card holds these
   bytes or newer ones, and sending could undo a later flight's write.

Copy in the PC's memory (the card reads it across the bus; shaders write it in place):
1. Shaders write the PC copy.
2. `RelayBack::look` (`shadow::find_all`) finds the 64 KiB pieces that differ from
   the snapshot (`Shadow::before`), on several threads, without a lock.
3. `Shadow::land_back` merges them into title memory and into the snapshot. The copy
   itself is never written: a later flight may be writing it (`shadow/relay_prep.rs::merge_piece`).

Read-backs:
- Buffers: `HostList::defer_read_back` copies card memory into a read-back buffer
  of ours (PC memory; pooled with `VICTORY_READBACK_POOL`). `read_backs` maps it and
  copies the rows into title memory.
- Textures: `texback.rs` copies the texture into a read-back buffer in the list;
  `texback::land` tiles the texels into title memory. With `REMAP_LAND_LATER` texels
  that meet a change of mapping are copied out and tiled by a later landing
  (`texback::land_pending`). The water maps are up to 15 such landings a frame (3.7 MB). The
  title makes them linear (tile mode 0, read in its code). The landing tiles into a buffer the
  thread keeps, and reads title memory first only where the subresources are not all of the
  allocation (else a byte of each page is looked at).

Telling the title:
- `Written::write` (`queue.rs`) stores the value (4 or 8 bytes, or a timestamp) into
  title memory at the address the title named; `fresh::own` notes it.
- `fence::set` moves the fence's `real` and `value`, sets the events that waited and
  wakes threads polling with `WaitOnAddress`.

Landings and the heap feed: `watch::landing` is told before the bytes go into title memory and `landed_beside` after; both
name the pages to `heapfeed` (`layer_will_write`, a frame late; `layer_wrote`), because a fed region of the graphics heap is not
asked of the kernel, which would have seen the store (04, 4.4). A landing path that did not tell the watch would be a missed
page there.

### How a piece is merged (`land.rs`)

- Units: 64 KiB of title memory (`BLOCK`), pages of 4 KiB (`PAGE`), jobs of about
  256 KiB (`JOB`).
- `ordered`: sorts pieces by block; pieces of one copy that overlap or touch in a
  block become one (`TWICE` counts the bytes asked twice). `jobs` never splits a block.
- `piece`: if a view of ours of the title's physical pages exists
  (`inplace::beside`, `LAND_BESIDE`) the bytes go through it and the guards stay
  read-only; `watch::landed_beside` notes the blocks afterwards (`Notes::flush`).
  Else the guards of the pages that differ are opened once for the piece
  (`watch::landing`) and the bytes go through the title's address. A page that is not
  mapped is retried after the runtime's mapping change (`watch::again_after_change`);
  what is still missing counts in `MISSING`.
- `LAND_NEWER` (`newer_kept`): a dword that is neither what the CPU side held nor what
  the card wrote was written by the title since; it stays, the older shader bytes do not land over it.
  Where that look at the title's page fails (the page is not there, through the title's address), no
  merge is tried: it would fail the same way. The retry after a change of mapping and the take stay,
  and with no change since before the look the take is a copy from the fetched bytes (one access
  violation a page that is not there, where it was three).
  The fused pass (`LAND_NEWER_FUSED`, `safecopy::merge_newer`, through our own view) holds the same
  predicate: a dword the title holds with the card's value already is no write of the title's, and the
  CPU side takes it. Before 23/12 it left the CPU side behind, and the next new dword the card wrote
  there was then read as the title's and never landed.
- `LAND_TAKEN` (`Shadow::landed`): a block landed beside the guards whose bytes the
  copy already held is noted as up to date, so the next refresh does not copy it and send it again.
- `LAND_ECHO` (`shadow/merge_back.rs::land_echo`): a refresh of watched memory compares only the
  pages a landing was noted in and sends nothing of them up if they are the landing's alone.

## 5. Step by step

### 5.1 A submission becomes a flight

1. A lane job reaches `Host::execute_parts`. The group may be cut where a part reads
   what the parts before it write (`card_steps::cut_for`, `split`). `late_threads`
   starts `victory-late-wait` and `victory-relay` once.
2. `send_late` calls `submit_cut`. It returns the submission lock value and `Sent`
   (number, card plan or `card_late`, `back`, `own`, texture ranges, `writes`).
3. Under `LINE`: `join_ranges(written, hot::hazards(back) + texture_back_ranges)`,
   `lists += n`, `target = fence value`, push `Late::Run(Flight)`, then `tell_writes`
   (a `Late::Write` per write; with `EARLY_SIGNAL>=2` they are written at once).
4. `RELAY_MOVED.notify_one()`. Then, tested in this order: writes while
   `LATE_WAIT_WRITES=0` settle (`WHY_WRITES`); a submission with sizes asked settles
   (`WHY_READ`); at `late_most()` lists in the air (256) the thread waits until there
   are fewer (`relay_wait(WHY_MOST)`, relay stage 2) or settles all (stage 1); else
   `wake_late_helper`. `late_poke::after_send` pokes the helper.
5. Before a submission is prepared, `submit` checks the line (order inferred):
   - `late_blocked` (title buffer copy, fill of upload memory, texture, a step of ours
     that reads title memory a flight may write) gives a `WHY_*` and the submission
     waits (`relay_wait`) until the flights that declared that memory have landed
     (stage 2: only those; stage 1: all).
   - `stale_under_flights` and `settle_stale`: the title wrote a page of a range a
     flight may write. Stage 2 puts only the title's changed bytes in under the flight's
     writes (`Shadow::merge_under_writes`, 04). Where it cannot, `settle_stale` waits
     (`WHY_STALE`) until `writes_pending_in` is false for the range, three tries, then
     settles all.
   - `card_results_low`: if the compare's results area is half taken by plans in the
     air, `settle` all flights, counted as `WHY_MOST`. See `RESULTS_RING`.

### 5.2 A fence signal or a wait arrives

1. `queue::signal` (or `behind::signal` through the lane, or `Held::Signal`) calls
   `late_signal`. It returns false, and the caller sets the fence at once, if late is
   off, if `EARLY_SIGNAL` is on, or if the line is empty and nothing is settling.
2. Otherwise it pushes `Late::Signal` behind everything in the line and counts
   `LATE_STATS[14]`. The landing sets the fence after the flights before it.
3. A queue that waits for a memory value calls `late_met` (`late_met_in`): met if a
   flight's `Written::Value` at that address satisfies it (the part behind the wait then
   goes to the card behind that flight); unsure if flights may write the address
   another way, then `settle_now(WHY_VALUE)`; not met if nothing in the line concerns it.
4. The title blocking on a fence without an event: `fence.rs::set_event_on_completion`
   calls `queue::before_sync` and `settle_for_fence` (`WHY_FENCE`), then polls up to 250 ms.

### 5.3 The landing (one pass of `relay_worker`)

1. Wait on `RELAY_MOVED` while the line is empty. Read the host fence's completed
   value. `landable` says how many things from the front can land: everything ahead
   of the first flight the card has not run. A later flight never lands before an
   earlier one; a write or signal never before the flight it follows.
2. If none: wait for the first flight's fence value (`RELAY_STATS[2]`). Else set
   `settling` and `landing_n`, take the items, fill `in_hand` and `landing`, call `relay_land`.
3. `relay_land`: `resolve_cards`. If there is a flight: device-removed check (fatal,
   names the lists), collect the plans and the declared ranges of copies in the PC's
   memory (`relay_hand_back`: ranges joined, each byte once).
4. `relay_card_back` (copies in the card's memory):
   1. Read `differs` (without the lock with `CARD_WORK_SIDE`).
   2. Per plan, per range not `picked`: a piece is wanted if the compare flagged it (or
      the range was not compared), or `torn::Suspects` says so. `flagged_pieces` makes a
      piece flagged under one range of the plan fetched under all. `hot::changed` notes it.
   3. `Had::holds` counts, and with `LAND_SKIP=1` skips, pieces an earlier fetch behind
      the same flight brought whole. `lazy::fetching` may leave pieces on the card.
   4. `land::ordered` puts the pieces in landing order. Stat `GATHER` ends.
   5. `make_relay_fetch` (once): own list, fence, event; the copy queue if
      `RELAY_COPY=1` and it exists, else the drawing queue (with a warning).
   6. With `FETCH_CHECK` on the copy queue, `torn::Check` makes pieces come whole to be hashed.
   7. Record `CopyBufferRegion` per piece into the fetch buffer, execute, signal the
      fence. Copy queue: no order against later sends; `behind` is the largest `sent_as`
      of the plans. Drawing queue: `async_compute::before_fetch`, and `QUEUE_ORDER` is held
      across the call.
   8. While the fetch is on its way (`meanwhile`): `RelayBack::look` for the PC copies
      (stat `SCAN_BESIDE`). Then wait on the event.
   9. Merge: `land::jobs` over the pieces, `land::each` runs them; each job calls
      `Shadow::land_card` per run of one copy, then `Notes::flush`. `land_card` leaves
      out dwords the title put up (or is to put up) behind the fetch (`card.dirty`,
      `card.sent.near(fetched_after, ..)`).
   10. `Had::fetched`, `shadow::relay_fetched(after)`.
5. `RelayBack::merge`: `look` if not done, jobs ordered by block, `land::each`,
   `Shadow::land_back`. With `LAND=0` both merges run piece by piece on the relay
   thread (`card_merge_relay`, `relay_merge`).
6. Ranges done: per flight `hot::landed` and `Shadow::copy_back_done` (a range two
   flights declared stays closed to refreshes until both are done: `shadow/relay_prep.rs::Flights`).
   Stat `DONE`. `COPY_BACK[0]`, the frame line's "copying back", is added here, so it
   stops at this point.
7. With `LAND_EARLY`: `publish_land_early` rebuilds `Line::written` without these
   flights' declared ranges, keeping the read-back destinations, and notifies `LINE_LANDED`.
8. (Before step 3, `VICTORY_EARLY_CLEAN_SIGNAL`: from the front of `items`, up to the
   first flight with `Flight::owes_nothing` false, each `Write` and `Signal` is told at
   once and skipped here; see the comment at `early_stop` in `relay_land`.)
   In line order, per item. `Run`: `read_backs` per list, `fresh::own`. `Write`:
   `publish_relay_write` (retire the prediction from `in_hand`, then write).
   `Signal`: `fence::set`. Stats `READ_BACKS`, `TOLD`. What of a flight is our
   own (`Host::put_away`: `card_done`, which gives the plan's lists back to the
   pools and calls `CardWork::read`; `own.landed()`; `release_tables`) writes no
   title memory and nothing the title is told hangs on it: with `LAND_SHORT`
   (on) it waits for step 9, with `=0` it follows the flight's read-backs.
9. `texback::land_pending`; then `put_away` for each flight of the batch, in
   line order; then `FINISHED.fetch_max(last)`, `bury(last)`, `log_messages`. Stat `REST`.
10. Under `LINE`: `landed_total += landing_n`, clear `in_hand` and `landing`, move the
    lists to `landed`, recompute `written` and `lists` from the flights still in the
    line, `settling = false`, `poke = true`. Notify `LINE_MOVED` and `LINE_LANDED`. The
    helper resets the lists.

### 5.4 The present and the hold

- Without the lane (`queue.rs::present`, not `behind::on()`): below stage 3 the present
  settles twice (`settle_for_present`); at stage 3 it only releases held queues.
- With the lane (`behind::on()`: `THIN=1` or `ASYNC_SUBMIT=1`, and a started thread)
  `Job::Present` calls `show_planes` (`host/present.rs::present_planes_with`). The copy to the
  back buffer is a list of ours, sent as a flight by `execute_own` (a slot of
  `p.ahead` whose last flight is at most `FINISHED`, else a new list). Then
  `Present` is called, by the send thread when `PRESENT_BEHIND` is on (queued behind the
  copy; `wait_presented` guards the back buffer index). A frame that is saved or
  listed is presented the old way (diagnostics; `read_now`).
- `host::early_bound` runs after the copy (with `EARLY_SIGNAL`: wait until the card has run what
  was sent at the previous present).
- The present hold: the title's own `Present` call returns when at most
  `VICTORY_SUBMIT_FRAMES` (default 1) presents are in the line (`LANE.wait_presents`).
  With `PRESENT_BEHIND` the count stays up until the swap chain's call has run
  (`hold_present`, `release_present`). A deferred size sync makes it wait for 0 and
  call `settle_for_present`. `behind::sync_queue_ticket` also calls `settle_for_present`.

### 5.5 Stages of `LATE_WAIT` and `RELAY`

`late_stage` (once): `VICTORY_LATE_WAIT=1|2|3`; unset with `shadow::relay()` it is 3; any
other value 0. Also 0 when `VICTORY_GPU_TIMING` is set and `VICTORY_GPU_TIMING_SYNC` is on.

| Stage | Adds |
|---|---|
| 1 | submissions are not waited for; settles at the six points listed in the doc of `late()`; the helper settles when the card has run all |
| 2 (`late_exact`) | the title's bytes go in under flights' writes where possible instead of settling (`WHY_STALE` only where it cannot) |
| 3 (`late_free_present`) | the present is a flight; no settle at the present; the black-frame look is left out; one settle each 1.5 s for the idle sweep |

`relay()` is `late_stage() > 0 && shadow::relay()`: on by default, `RELAY=0` off, not
with kept snapshots, and the crate's tests run without it. `relay_exact` (stage 2 of
the relay; default, `RELAY=1` asks for stage 1): a submission waits only for the
flights that declared the memory it reads, and `late_most` waits for fewer lists, not
none. The doc of `relay_exact` says why: the walls of the first room were found drawn
in every run with stage 1.

## 6. Switches

Play column: whether `Play-VIctory.cmd` sets it. Code: what the code does when unset.
Read: `once` is a `OnceLock`. `toggled!` is on unless `0`, `toggled_off!` is off unless
set and not `0`, `asked_for!` is off unless `1`; the three are live only when
`VICTORY_AB` names them in an `ab` or diagnostics build (`switch.rs`).

| Switch | Play | Code; what it changes | Read |
|---|---|---|---|
| `VICTORY_LATE_WAIT` | no | 3 with the relay; 1, 2, 3 stages; 0 off | once |
| `VICTORY_RELAY` | 2 | on (2); 1 first stage; 0 off | once |
| `VICTORY_RELAY_COPY` | 1 | off; fetch on the copy queue | once |
| `VICTORY_LAND_SHORT` | no | on; our own objects are put away after the title is told ([findings](../findings-cw-land-short-2026-12-24.md)) | toggled! |
| `VICTORY_LATE_WAIT_LISTS` | no | 256 lists in the air before waiting; 1024 breaks the picture | once |
| `VICTORY_LATE_WAIT_WRITES` | no | on; `0` settles a submission with bottom-of-pipe writes at once | once |
| `VICTORY_SETTLE_UNLOCKED` | no | on; a settle outside a submission lets the lock go before it waits | toggled! |
| `VICTORY_LAND_EARLY` | no | off; waiters for title memory released before read-backs and telling | toggled_off! |
| `VICTORY_LATE_QUIET_WAKE`, `VICTORY_LATE_POKE_BATCH` | no | off; fewer wakes of the helper | toggled_off! |
| `VICTORY_EARLY_SIGNAL` | 0 | off; 1 title fences set at the send, 2 bottom-of-pipe writes too | toggled_off! (the value 2 test: once) |
| `VICTORY_RESULTS_RING` | 1 | code default off; results area goes around behind the oldest plan | toggled_off! |
| `VICTORY_CARD_WORK_SIDE` | 1 | off; the landing thread does not wait for `CARD_WORK` | toggled_off! |
| `VICTORY_LAND` | no | on (needs `safecopy::on()` and `EXACT_BACK`); `0` merges piece by piece on the relay | once |
| `VICTORY_LAND_THREADS` | no | processors / 4 clamped 1..4 (asked: 1..16) | once |
| `VICTORY_LAND_BESIDE` | no | on; write through our view of the title's pages | once |
| `VICTORY_LAND_ANYTIME` | no | on; use our view even while the runtime changes a mapping | once |
| `VICTORY_LAND_TAKEN` | no | on; note copies up to date after a landing beside the guards | once |
| `VICTORY_LAND_SKIP` | no | off (counted either way); leave out pieces an earlier fetch held | once |
| `VICTORY_LAND_SERIAL` | no | off; the caller does the first jobs, forks after 100 us | toggled_off! |
| `VICTORY_LAND_NEWER` | 1 | off; keep dwords the title wrote since | toggled_off! |
| `VICTORY_LAZY_MAPPED_FETCH` | no | off; own the completed demand readback until both CPU copies finish | once |
| `VICTORY_LAZY_LANDING_ALIASED` | no | off; pieces in pages the title shows at several addresses stay on the card too (last section) | toggled_off! |
| `VICTORY_LAND_ECHO` | no | on; refresh of a landing's pages sends nothing | toggled! |
| `VICTORY_LAND_EQUAL_BESIDE` | no | on; a page of a completed fetch equal to the CPU's side is not read from title memory nor merged (beside path) | toggled! |
| `VICTORY_EARLY_CLEAN_SIGNAL` | no | on; signals and bottom-of-pipe writes in front of the first flight that is owed something are told before the merges | toggled! |
| `VICTORY_EXACT_BACK` | no | on; `0` writes first-to-last changed byte and turns `LAND` off | once |
| `VICTORY_WIDE_BACK` | 1 | on; find changed pieces on several threads | once |
| `VICTORY_WIDE_MERGE` | no | off; only the non-relay settle path | once |
| `VICTORY_FETCH_CHECK` | no | off; hash fetched pieces, find torn ones (needs `RELAY_COPY`) | once |
| `VICTORY_HOST_READ_WAIT` | 1 | off; a CPU step that reads title memory waits for flights | asked_for! |
| `VICTORY_REMAP_LAND_LATER` | 1 | off; texel read-backs held while a mapping changes | asked_for! |
| `VICTORY_WC_NO_BACK`, `_MIN_KB`, `_RANGE_KB` | no | off; shader writes in write-combined copies stay on the card | once |
| `VICTORY_SUBMIT_FRAMES`, `VICTORY_SUBMIT_DEPTH` | no | 1 present, 64 submissions in the line | once |
| `VICTORY_SEND_THREAD` | 1 | needs `late()`; only `1` is on | once |
| `VICTORY_PRESENT_BEHIND` | 1 | off; `Present` is called by the send thread | toggled_off! |
| `VICTORY_BURY_LAG` | no | 16 submissions on limited RAM, else 64 | once |
| `VICTORY_RETIRE_FENCE_KEYED` | no | 1 in launcher; explicit resource references by eligible submission stamp, generic destructor gates preserved | once |
| `VICTORY_COMPARE_HOT` | 1 | history of changed pieces only; does not narrow the compare | toggled_off! |
| `VICTORY_CARD_COMPARE_SHARE` / `_CENSUS` | no | same live copy, disjoint byte declarations sharing an unmarked piece in one flown direct relay plan can share its result slot; logical ranges and fences preserved; census counts recorded physical groups, not completed execution | asked_for! |
| `VICTORY_COMPARE_RARE` | no | off; unsound, for measuring | toggled_off! |
| `VICTORY_WAIT_SPLIT` | no | off; stats only | asked_for! |
| `VICTORY_CARD_STALL_TIME` | no | off; probe, needs `ab` or diagnostics | asked_for! |

Related, in other parts: `PLACED_FORWARD` (off; with `RESULTS_RING` it raises the
flicker, findings 1/12), `MARKS` (0), `VICTORY_UNDER_THREADS` (6), `VICTORY_RELAY_CORE` and
`VICTORY_CORE_SPLIT` (placement of the relay thread: `cores.rs`, `placement.rs`).
`scripts/play-framegen.ps1` sets `LAND_THREADS` for 16 and 24 processors.

## 7. Invariants and races

What must hold
- Landing order is line order, by one thread. A later flight's results never reach
  title memory before an earlier one's (`landable`; test `flights_land_in_the_order_they_were_sent`).
- Title memory is complete before the title is told anything: `Write` and `Signal`
  items are handled after the ranges done and the read-backs of the items before them.
- The relay's merge never stores into memory the card may be writing (`merge_piece`,
  `land_back` read `now` once and write only the snapshot and title memory). A merge
  that stored back the value it read could undo a later flight's write.
- A range declared by two flights stays closed to refreshes until both are copied
  back (`Flights` counts). Without it the first flight's end re-opened the range while
  the second wrote it.
- Sends to card copies are numbered (`QUEUE_ORDER`, `sent_as`), so a merge can tell the
  title's bytes the card had not received (left out) from bytes the card wrote.
- Pieces of one 64 KiB block of title memory are in one job, in the order given
  (`land::ordered`, `jobs`). A landing's copies in the card's memory come before its
  other copies. A landing is whole before the title is told and before the next starts.
- A fetch on the drawing queue reads `line().target` before `send_thread::wait_idle`,
  never after.
- `publish_relay_write` retires the item from `in_hand` before the write is visible.
  After it, `late_met_in` would count a value the title already saw and may have reused
  (test `relay_predictions_leave_before_publication_and_label_reuse`).
- The relay never takes the submission lock, so a thread may wait for it while holding it.
- `LATE_WAIT_LISTS` bounds the lists in the air: their descriptor slots, upload memory
  and scratch chunks stay until landed. A frame's lists held all at once ran the slots out (run 45, comment of `late_most`).

Known faults and what is not settled
- Flicker (vegetation, hair, ground markings gone for a frame). Two causes: the
  launcher's own was a translation that read descriptor records too early, mended
  by `VICTORY_THIN_VERIFY` (02, 5.2; findings.md, vf3); the added one, below, is
  open. findings.md, "The
  flicker and the frame, 30/11" and the entries of 1/12 (dipe-1201-1207, wcn1,
  cmpA/cmpB, hold1/hold2). Cause as found: a landing wrote an earlier flight's results
  over ring memory the title had already given to the new frame. It needs the title to
  be told before the landing (`EARLY_SIGNAL`) and more frames in the air
  (`PLACED_FORWARD`, `RESULTS_RING`). A correction in the same section: the title's own
  clear removes most of that, and what is left is not explained ("what is left is the
  input of the culling"). `WC_NO_BACK` hides it but is not a fix (hair and plants gone
  for stretches, so2). `EARLY_SIGNAL`, `MARKS`,
  `PLACED_FORWARD` stay off; `RESULTS_RING` is on again since 5/12: with
  `THIN_VERIFY` on and `EARLY_SIGNAL` and `MARKS` off, the two others showed
  nothing (fr1, 0 of 4,749 frames; findings.md, 1/12).
- `LAND_NEWER` guards the part a landing can see: dwords the title wrote since stay.
  Where it keeps dwords in today's set (kw1): 3 or 4 pages of two small tables, none in the ring.
- `LATE_WAIT_LISTS=1024` breaks the picture (gv1). `128` stopped the submitting thread
  twice a frame (runs 158, 159, 162, comment of `late_most`).
- Torn fetches (`torn.rs`): on the copy queue a fetch can bring a piece while a later
  flight is at it. The compare does not flag a piece cleared and filled with the same
  bytes, so the CPU side could keep the in-between bytes. `FETCH_CHECK` was written for
  this and is off. Runs orc2 and orc3 showed the flicker with `RELAY_COPY=0` and with
  `RELAY=1` too, so torn fetches are not all of it (findings 1/12).
- Freezes of the landing: the title's `CopyPageMappings` holds `watch::MAPPING` for write
  across system calls (150 to 707 ms) while the relay's texture read-backs wait for it
  for read, and every fence behind them waits (findings, "Title's CopyPageMappings /
  XMemMapPhysicalPages against the landing (A2, 28/11)"). `REMAP_LAND_LATER` is the
  mitigation (on in the launcher; "not run in the game" when written). `LAND_ANYTIME`
  keeps pieces from opening guards during a mapping change.
- The relay's long waits are its own copy-queue fetch (41 ms in 25 of 68 long frames,
  stutter60e-1128-0154) while the card stalls as a whole; "every relay wait is required"
  (findings, "Read-back and hash buffers used again, and what the relay waits for").
- Results area: without the ring it starts again only when no plan is out, which does
  not happen with a flight always ahead; the submitting thread then waits for all
  flights each time half is taken (`card_results_low`; f60tr16: 33 in 190 frames, 2.6 ms each).
- `HOST_READ_WAIT` off means a CPU step that reads title memory flights may write reads
  an older value; on, it also drops that submission's card-step plan.

## 8. How to look at it

Log lines (`%LOCALAPPDATA%\victory\logs`; grep the words):
- `submissions sent ahead per frame:` flights, settles, and why (the `WHY_*` places).
- `of the waiting for the card in settles, per frame, by what settled:` ms by reason.
- `the submission lock held per frame, by holder`.
- `the relay per frame (VICTORY_RELAY=1):` flights, landings, ms waiting for the card,
  ms waiting for fetches, ms landing in all.
- `landing per frame (VICTORY_LAND=` and `landed per frame:`: the stages of `land::stat`
  (`GATHER`, `SCAN_BESIDE`, `SCAN`, `CARD`, `BACK`, `LOCK`, `NOTES`, `DONE`, `READ_BACKS`,
  `TOLD`, `REST`), pieces, pages, bytes, `BESIDE` and `DIRECT`, `MISSING`, `TWICE`, `HAD`.
- `blocks landed in beside the guards per frame` (`LAND_TAKEN`).
- `landings that told the waiters for title memory early`, `host reads of title memory`,
  `waits for landings over title memory read or changed` (`WAIT_SPLIT=1`),
  `fetched pieces checked per frame` (`FETCH_CHECK`), `title bytes put in under
  flights' shader writes`.
- `host copies in the card's memory:` (pieces compared on the card, fetched, ms of
  waits) and `our passes over copies in the card's memory per frame`.
- The frame line `... copying back N MB)`: `COPY_BACK`, the relay's time up to ranges done.
- Start-up: `submissions are sent to the card without a wait for each` and `what shaders
  wrote is copied back by a thread of its own`.

Timeline spans and freeze phases (diagnostics, `VICTORY_FREEZE_MS`): `landing: ...` (what
is to be looked through, copies in the card's memory, copies in the PC's memory, ranges
done with, read-backs, telling the title, fetching pieces, merging fetched pieces, the
rest), `waiting for landings: ...` (by reason), and `waiting for the card: a landing's
fetch` (copy queue variant too) and `... the relay's wait for a submission`.
In every build's flight record: `landing: pieces left for the first time` (the copy's CPU side, list to go up and left
pieces held by `lazy::defer`; `a` is how many pieces were tried), with `lazy: pieces asked about`, `lazy: region queries` and
`lazy: us in region queries`; and a wait, on the submitting thread or its helpers, for one of those three locks, whoever
holds it: `waiting for a copy's CPU side`, `... list to go up`, `... left pieces`.

Probes: `VICTORY_AB=2,<switch>` (in-run A/B, `ab` build; 10-tools-and-debugging.md),
`VICTORY_WAIT_SPLIT`, `VICTORY_CARD_STALL_TIME`
(stamps around the fetch: "the card did not start it", "ran it slow", "our thread woke
late"), `VICTORY_UPCOPY_CHECK` (`host/upcheck.rs`),
`VICTORY_BURN_LAND` (spin in `relay_land`, for causal slopes), `VICTORY_WALLS_TRACE`
(read-back values the title is handed), `VICTORY_NO_WATCHDOG=1` in long captures.

Replay: `victory replay` runs recorded frames on the card. It is not known to exercise
the landing (inferred: the landing needs the title's memory and fences). Use the game
with an in-run A/B (docs/measuring.md).

Tests: `land/tests.rs` (pool calls each number once, a panic reaches the caller, ordered
pieces hold the same bytes, `Had`, a piece lands what the card wrote, waits for a change
of mapping, landings beside the title lose nothing; `what_landing_costs` is ignored and is
a measurement). `host/relay_tests.rs` (order of landing, settle counts, write predictions,
flagged pieces under all ranges). `host/late_tests.rs` (`continues`, `touches`, `join_ranges`).
`shadow/land_pieces.rs::land_tests`. Nothing tests the relay thread end to end without a card (inferred).

## 8b. Census of what is read back every frame, and who reads it (10/12, from the code and the logs of findings.md; not re-measured)

Counters: `landing per frame` / `landed per frame` (this file, 8), `copy-back census per
frame` (`VICTORY_LAND_CENSUS=1`, per copy and by reason), `left on the card per frame`
(`lazy.rs`), `host copies in the card's memory`.

| Read-back | Bytes a frame (last numbers in findings) | Decided by | Can the title's CPU read it? |
|---|---|---|---|
| Pieces of copies in the card's memory (the one big bus hop) | 14.8 MB fetched of 11,290 pieces compared, 3.3 MB new (findings 3/12, fl6) | declared shader writes (`flight.back`), then the card's compare per 64 KiB piece | Unknown per copy. Proof by fault where the copy is private (`lazy`: left on the card, no access until touched: 32 to 35 MB a frame not fetched, 0 faults). Not provable for the page pool (mapped, aliased, 90 % of the bytes put) and the heap copy |
| Pieces of copies in the PC's memory | scan of every declared range against the snapshot, bytes put as above | declared writes; `find_all` | the shader wrote them in place, so title memory is the only other copy: yes |
| Buffer read-backs (`defer_read_back`) | small (rows of tiny targets) | recorded by the list | yes, the reason they exist |
| Texture read-backs (`texback`) | textures of the kinds the title reads | `back_wanted` kinds | yes |
| Bottom-of-pipe writes and fences | a few words | the title | yes |

What is already removed: pieces of private copies the CPU has not touched stay on the card
(`LAZY_LANDING`, `LAND_ONLY_READ` per 64 KiB). What cannot be removed from the code alone:
the pool and heap copies, whose pages have several title addresses, so no fault on one view
proves a read through another (findings 3/12, "Not done, with the reason"). Part of what
is fetched is not new: 3,748 pages of 4 KiB came down, 1,973 had a new byte, and
`VICTORY_LAND_EQUAL_BESIDE` (now on) stops the merge from reading the title for the rest.
A compare per 4 KiB page on the card would also save the bus; it is a change of our
compare pass and is not built.

## 9. Costs

From docs/findings.md, as written there; none re-measured for this document.
- Before `crate::land` (run record-1): landing was 58-60 ms of a 104 ms frame, about 1,500
  pieces of 64 KiB, 98 MB (comment in `land.rs`).
- 2026-11-26, "Cutting the copy-back": the relay's landing 10.7 ms and 23 MB a frame, with
  16-18 ms a frame waiting for the card with nothing to land; the submitting thread was
  the frame. The landing adds 1.5 ms to the 42-48 ms the title's fence signals take.
  Each landing made 0.9 ms longer moved the frame +0.5 ms over 10 pairs (inside noise).
- "Prepared HOT0 baseline and the BAR census": relay landing 11.06 ms a frame, in
  parallel; submission lock held 23.10 ms a frame, 1.69 ms of it waiting.
- Causal slope (burn1, 29/11): +1.3 ms in the landing thread gave -0.10 ms of frame. The
  landing is beside the submitting thread and is the frame only when the line waits for it.
- `LAND_EARLY`: comment says 3.9 of 11.4 ms a frame was read-backs and lists (tl30);
  hh1: mean -0.29 +-0.15, p95 -0.76 +-0.61, not settled, off.
- `LAND_ANYTIME`: through the title's address 5,000 protection changes a frame, frame 105
  to 140 ms (comment; runs textures-4, n03).
- `LAND_TAKEN`: some 900 blocks a frame landed beside the guards, of 103 MB a frame that went up (record-1).
- `LAND_ECHO`: 14.4 MB a frame of one copy of 90 MB sent again before it (submit-2).
- `LAND_SERIAL`: +0.12 ms (fb1), flat (es5): off.
- `EARLY_SIGNAL`: -1.35 ms (p0ab3, 48 pairs, `PAIRED_LANES=0`), p95 -5.96 +-1.52 (es2);
  later +0.2 p50 and +2.2 p95 of one pair of runs (comment in Play-VIctory.cmd); off since
  1/12 because of the flicker.
- `RESULTS_RING`: alone +0.09 +-0.06 (g2ring); with `PLACED_FORWARD` p95 31.2 to 25.0
  (g5fwd) with the fences early; off.
- `SETTLE_UNLOCKED`: noise (lock1-1127-1716); settles held the lock 0.0 ms there. On since
  22/12: in the flight records of 20/12 a list thread's fence wait held it 16 to 23 ms at a time.
- `HOST_READ_WAIT`: -0.10 and -0.10 ms median (abfast-1128-0950, abnight1); on.
- `PRESENT_BEHIND`: -0.53 ms in es3, mixed in others (tried.md).
- `WC_NO_BACK`: 360 of 730 MB a frame of compared ranges lay in write-combined memory and
  36 MB a frame came back (comment in `shadow.rs`, log of 2026-11-26).
- f60tr16-1130-2342: of 754 ms of excess in 81 long frames, 191 ms is the relay's wait for
  the card's fence.
- Bytes over the bus for fetches in a current run: not measured (the 23 to 38 MB of
  2026-11-26 are old).

## Demand readback recovery (2026-12-07)

`inplace.rs::Rig::fetch_many` retains one fence-completed readback of at most
1 MiB. A fitting request reuses it; after a larger allocation's OOM, the
completed buffer and a new remainder can serve the packed ranges. Both exist
before the dependency wait, and all copies are in one list and one fence
wait. Separate GPU submissions could observe different source bytes. Failure
after submission remains fatal, not a reason to retry or publish stale data.
The actual terminal request size in the old log was not recorded.

`VICTORY_LAZY_MAPPED_FETCH=1` is an opt-in alternative CPU ownership model.
The same one-submission readback and exact OOM remainder are mapped only
after the fetch fence completes. Both mappings must succeed before any
title page is opened or the CPU side modified. The snapshot owns the
resources, not the reusable rig; neither can be reused during the two
destination copies. Packed ranges crossing the remainder boundary are
copied from both segments in order, with no allocation, cache lock, Map or
Unmap during the sibling-thread suspension. The first copy reads every
mapped source byte while siblings still run; this is not a residency pin.
The rig lock is released when the completed snapshot is returned, before
either CPU copy; cache return occurs after resumption and never waits for
the rig. All eligibility, protection,
fault and fence rules are unchanged. The optional completed small buffer
returns to the idle cache only after unmapping, without waiting for a
concurrent fetch; otherwise it is released. The old vector-payload path
remains the default, including its original two direct copy loops and no
extra slice-metadata allocation. For N bytes demanded this removes the separate N-byte
private payload allocation and one full N-byte CPU copy (plus small range
metadata); it is not a reduction of the GPU readback itself. Concurrent
demands can hold distinct readbacks until their copies finish. The idle
cache remains at most one MiB. This is a pressure-spike candidate, not a
measured p99 or sustained RAM/VRAM improvement; prior captures rarely
faulted on lazy landings. Hardware and gameplay qualification are pending.

`VICTORY_FETCH_IDLE_TRIM=1` (off) additionally covers the private buffers of
the synchronous card-back and relay paths. Their completion stamp is published
only after the fetch fence and joined CPU merge; reuse clears the stamp. The
sweep uses the card-work mutex without waiting, or runs on the relay owner.
An idle buffer must be at least 64 MiB and idle 5 s (16 MiB and 2 s under
pressure). The exact fetch fence must have completed without device removal.
The counters report logical allocation lengths, not measured RAM returned.

`VICTORY_PREP_FRONT_PLAN=1` (off, once; requires close-time list summaries)
stores one immutable owner index per ordered front touch. The actual
`Batch::plan_front` and `Batch::refresh_front` joins consume it when all
lists are eligible; a missing, late or invalidated plan falls back as a
group. Limits: 4096 touches/list, 16384/group, 8 MiB persistent index
bytes, plus bounded thread-local scratch. The early join reads the current
done bits at the original fold point; no bytes, freshness, texture dues,
watch results, writes, queue ordering or retirement are pre-certified.
The existing join remains the default. No qualified performance claim.

The ownership observer's offline analyzer (`scripts/capture/ownership_diagnose.py`)
joins candidate virtual intervals only within a single process's log. It
does not establish exact reference identity or physical aliases, apportion
periodic transfer counters, or classify any candidate as GPU-only. The
card compare hash and whole-piece store marks cannot prove omitted bytes
equal to the live CPU-held reference at landing; the full transfer remains.

`VICTORY_LAND_NEWER_VECTOR=1` (off) compares the three stable CPU snapshots
in AVX2 lanes, with the same conflict predicate and byte tail as the scalar
path. Completed immutable fetches can fuse the card copy with the conflict
calculation. Live GPU mappings still copy before calculating. The separate
`VICTORY_LAND_EQUAL_BESIDE` (on since 10/12; `=0` turns it off) omits the title
snapshot and merge of an exactly equal fetched slice through our own view
with newer handling enabled, with or without the mapping read lease (for an
equal slice the merge stores nothing whatever title memory holds). The direct
and mutable-source paths remain as they were.
This removes CPU work, not the GPU transfer or any shader dispatch.

`VICTORY_POOL_COMMIT_AUDIT=1` (off) tracks precommit attempts against fresh
physical section identities and offsets, with bounded alias publication and
retirement. A mapping/external mutation conflict or unknown writer revokes
the observation rather than blocking a handler. Clear bits are not a
certificate: unobserved native writers and handler effects have not been
ruled out. No production landing skips a fault based on this audit.

Positive commit receipts are issued only after an exact successful OS
commit, independently of the premark. They record backing materialization
history, not virtual protection or permission to access or skip an alias.
The audit observes the actual alias handler, section windows and temporary
views, with retirement before unmapping; direct HLE free/protection paths
also invalidate uncertain observations. Unknown native writers and lazy
placeholder mappings still prevent a general materialization fast path.

`VICTORY_LAND_RETRY_PREFIX=1` (off) resumes an aligned immutable fetched
slice's merge at the exact block at which the previous real access failed.
Earlier blocks are already equal in the immutable input and exclusively
held reference; the legacy retry would compare those blocks but would not
touch title memory. The failed block, actual fault and retry admission,
newer handling, mapping changes and final take remain unchanged. The counter
reports comparison bytes omitted, not avoided faults or transfer bytes.

## Lazy landing through aliased views (10/12, built, not run: `VICTORY_LAZY_LANDING_ALIASED`, off)

What it is for. `VICTORY_LAZY_LANDING` leaves a piece of a copy in the card's
memory on the card, behind no access, when the title's memory there is private
(one view). The pieces that remained fetched were the title's page pool and its
big heaps: physical pages that the runtime shows at several addresses
(`inplace::Views`, `pages_of`), where "a fault on one view proves nothing about
reads through another". This section is the rule that makes them lazy too. Code:
`lazy/aliased.rs`, its call sites in `lazy.rs` (`defer`, `fault`, `land_taking`,
`forget`), `watch.rs` (hooks below) and `land.rs::piece_at`. This worktree's part
06 has no section 8b (the census); the numbers below are the ones of the
request, not re-measured here.

How a piece is left (`lazy::defer`, only for a copy that is not one private
region, with the switch on): the same conditions as before (changed on the card,
the CPU's side equals title memory, nothing of it to go up, not placed over, whole
4 KiB pages), and then `aliased::plan`: every 64 KiB block of the piece is shown
by the runtime's books (`inplace::pages_of`, at most `MANY_VIEWS` views, the
enumeration `watch::cover` uses to write-protect all views of a page), each view
is one region of committed `MEM_MAPPED` memory, none is a view kept in the
runtime's books alone, all blocks of the piece in every view are guarded
(read-only, `watch::guard_state`) or all are open, and the views do not overlap
the piece or each other. `aliased::register` notes the piece and its alias
ranges (refused where another piece or alias is) before any protection changes;
`aliased::hold` makes every view read-only, compares title memory with the CPU's
side, checks that no kernel write is listed over them (`watch::kernel_busy`),
makes every view no-access, and checks again; any failure puts every view back.
The journal is told of the write at once (`watch::landing`, or
`watch::landed_beside` for guarded pieces, which must not open the guards).

Rule 1 (the title may write what the card reads until it submits). Unchanged:
the piece is left only after the compare found the CPU's side equal to title
memory, in a landing that already followed a submission.

Rule 2 (what we owe that memory is settled before we tell). A read or write of
the title's CPU through any view faults (no access in all of them); the handler's
first act is `lazy::fault`, which translates an alias address to its piece
(`aliased::translate`), fetches the card's bytes, and in one suspension of all
other threads writes the CPU's side and title memory and gives every view its
protection back (read-write, or read-only for guarded ones, as a landing beside
the guards leaves them). The title's write then proceeds: it waited behind the
landing, so the card's bytes are under it, in the order the flights were landed.
`LAND_NEWER`'s purpose is kept by the same ordering: nothing the title wrote
exists before the landing to be kept or lost. A later flight's results over the
same piece stack as for private pieces: the piece stays on the card and the next
compare finds it changed again; a piece already left "stays" (no fetch, no
protection call); a piece partly overlapped by a changed piece is fetched as
before and its merge lands the run (`land.rs::piece_at` lands before it merges).

Rule 3 (a byte moves once, and only if it changed). Nothing is added: what is
left does not go up (`lazy::cut`, `held_in`), and what lands is what the card
holds now.

Fault cost guard. Reused, not rewritten: a copy that was touched is not left
again (`Held::touched`), or with `VICTORY_LAND_ONLY_READ` the 64 KiB cells that
were read (`Held::read`); the line says how many pieces were refused for that
(`pieces fetched as before after a touch`, copies left through views only).
Neither mark expires. A landing the layer asks for itself (`aliased::land_range`,
`land_for_kernel`, `forget`) marks as a touch does; the census counts it apart from
the faults and names the instruction or our line once.

The layer's own readers and writers of title memory, and how each is handled:
- user-mode reads through a title address (refresh compares and snapshots,
  `copy_mapped`, texture uploads and hashing, `read_into`): fault, land, go on;
  `read_sparse` only runs after such a read failed.
- the merge of another piece through our own view of the section (`land.rs::piece_at`
  with `beside`): no fault, so `aliased::land_range` lands what lies there first.
- `watch::kernel_writing` (file reads, DirectStorage raw requests): lands first.
- DirectStorage page destinations through the section's own window
  (`xmem::page_window`, `write_physical`, `fill_physical`): `aliased::pages_writing`
  lists the addresses in `KERNEL_WRITES` and lands first; nothing is left over
  them until it is dropped.
- changes of mapping (`title_memory_unmapping`, `_remapped`, `_splitting`,
  `_made_real`, a view mapped over the pages in `views_mapped`) and memory freed
  (`lazy::forget`): land first, the pages are still shown.
- `watch::unguard` (every opening of a guarded block): lands first.
- the guards (`protect_here`, `protect_alias`): refused over a piece or its view
  by `lazy::overlaps`.
- views in the runtime's books alone (soft views): not eligible; one mapped
  later is a view mapped (`views_mapped`) and lands the piece.

Open. A kernel-mode read of such memory (a file write or a driver's copy from a
title buffer) fails where a fault would land it: the shortcut of private pieces,
not closed; no such call was found in the HLE (`WriteFile` is only the pad's report),
the driver's user-mode copies fault into the handler. A DirectStorage write racing a
piece found changed in the same instant is a race the title's protocol has too. How
many pieces qualify is not known from this tree: pages in more than `MANY_VIEWS` views,
pieces whose blocks differ in guard state, or views guarded in one place and not in
another, stay fetched.
