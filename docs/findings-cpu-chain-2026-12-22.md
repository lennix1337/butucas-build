# The CPU side's chain: what the frame takes if the card takes less (22 December 2026)

No game run, no new build measured. Read from flight records that already exist and the floors of 10/12; the records
predate the code of 22/12. `scripts/flight/summary.py <trace...> --walls [MIN_MS]` makes the tables below again.

## The sample

Five records of two sessions of 20/12 (`target\release\flight-22300-{freeze-5,severe-drop-3,severe-drop-4}.json` and
`flight-16552-severe-drop-{3,4}.json`), 1,350 frames of gameplay, the player's release build and switches, host ray
tracing. **All five were dumped by the severe-drop or freeze trigger**: each gives the last 7 to 8 s before its dump, so
the tails are of bad moments (median frame 25.6 to 35.2 ms a record, against 23 to 32 ms over each record's whole
history). Left out: six records with the list threads idle at the median (menus, loading, entry), and
`flight-22300-freeze-6`, the end of the 36-minute session, with its own table below (`crash-22300.flight.json` holds the
last 7 s of the same frames). **Frame generation 2x was asked for** (`VICTORY_FRAMEGEN_X=2`): the intervals are base
frames, the line presents by itself and stands in the present, and the card's stamps leave DLSS-G out.

## Stages, ms a frame

A stage's time is the union of its spans between two presents, so it holds what a thread was preempted for. A wait is a
span of standing for a landing, the card or the submission lock. Waits with no span (the send thread, a pool's turn, a
copy's merge lock) count as work.

| Stage | p50 | p95 | p99 | frames over 16.7 ms |
|---|---:|---:|---:|---:|
| interval | 29.1 | 37.6 | 46.4 | 100 % |
| **line (`victory-submit`): its jobs, less named waits** | **8.6** | **16.5** | **23.3** | 4.6 % |
| of which the stale pass (title bytes under flights' writes) | 0.8 | 2.7 | 9.2 | 0.4 % |
| line: named waits inside those jobs | 0.0 | 2.1 | 6.7 | 0.4 % |
| line: in the present job (waiting for the card's queue) | 16.4 | 24.4 | 27.0 | 47 % |
| **busiest list thread, less named waits** | **16.7** | **29.4** | **36.8** | **50 %** |
| mean of the 6 list threads, less named waits | 14.1 | 25.7 | 32.1 | 31 % |
| relay, less its fetch (the submission and the stand for the card) | 8.4 | 16.2 | 20.9 | 4 % |
| send thread in `ExecuteCommandLists` | 4.7 | 8.6 | 10.9 | 0 % |

The stale pass is work: the line and its pool merge the title's bytes into copies that shaders in the air may write. The
line stands for the submission lock while a list thread holds it across its own wait for landings, so that lock is a
wait here.

Who waits for whom:

- The present holds (10 ms or more in it: 1,069 of the 1,350 frames): the line's other work is 7 to 10 ms (quartiles) and
  it stands 15 to 21 ms in the present. The title then stands in its own Present only in some frames ("a present waits
  for the one before it to be sent": median 0.02 ms, p75 2.4, p95 6.7).
- It does not (the other 281): the line is in no job for 41 % of the frame at the median (12.8 ms of 30.4), waiting for
  the title's next submission or for its translation; the busiest list thread is busy 68 % of the frame and the mean one
  56 %. The title's own threads are not in the records beyond their waits.

## The end of the long session

`flight-22300-freeze-6`, 263 frames, at 36 minutes, when the card was over its memory budget
([findings-session-growth](findings-session-growth-2026-12-22.md)): interval 39.9 / 61.3 ms (p50 / p95), line 10.6 / 16.3
(p99 20.4), busiest list thread 26.6 / 42.8, **relay 17.8 / 26.8**, present job 1.7 / 19.0. The present mostly does not
hold there, the list threads are far over the budget and so is the relay at the median. What makes this state slower is
not split here.

## Frames of 40 ms or more (the five records, 39 frames)

p50 / p95: interval 44 / 106; line's work 17 / 86, of it the stale pass 0.9 / 64; line's named waits 0 / 27; busiest list
thread 33 / 49; relay 17 / 33. The busiest list thread is over the line's work in 34 of the 39. The nine over 50 ms:

- **two (106 and 101 ms) are the stale pass**, 67 and 64 ms of it;
- four (50 to 65 ms) have the line standing 16 to 33 ms for the submission lock while a list thread waits for landings,
  with the busiest list thread at 33 to 49 ms;
- one (101 ms) is a list thread busy 100 ms, one (57 ms) the list threads at 44 ms;
- one (110 ms) has no stage over half of it (the six DirectStorage threads are busy for most of it).

## With the card at 21, 17 and 13 ms

"Card" is the recorded frame's, 21.4 ms today; live the frame was 27 to 28 ms at p50 and 37 to 41 at p95 (19/12, no frame
generation, [findings-lab](findings-lab-2026-12-19.md)). While the card holds the frame a millisecond of it is about one
of the frame (19/12: 1.19 ms added gave +1.13 at p50 and +2.11 at p95). The CPU chain alone, with no command on the card,
was 22.0 / 31.0 ms on 10/12, and the title alone holds its 16.667 ms tick (p95 16.9). These are extrapolations, not a
model that was checked: take +-2 ms at p50 and +-4 at p95.

| Card | p50 | p95 | what holds it |
|---|---:|---:|---|
| 21 ms (today) | 27 | 37 to 41 | card |
| 17 ms | 23 | 33 to 36 | card, list threads close behind |
| 13 ms | 20 to 22 | about 30 | CPU: list translation first |

## The next fronts

**For p95 it is still list translation.** The busiest list thread needs about 13 ms off at p95 and the mean one 9 (some
55 ms of span time over the six, preemption and pipeline waits inside spans included, not CPU time). At the median the
mean thread is already busy 14.1 ms of a 16.7 ms frame. What is built for it and not merged predicts a small part of that
(claude/cpu-lists: 0.1 to 0.25 ms of p50).

**Corrected the same day (claude/list-next, [findings-list-next](findings-list-next-2026-12-22.md)):** these are busy
times of a pool that runs beside the title, not all of it time the frame waits. From the same five records the line's
wait for translation is 2.6 to 4.1 ms a frame in the mean (p95 8.0 to 15.2), and with none of it the interval's p95
would go from 37.6 to between 34.1 and 33.5. In the 281 frames where the present does not hold it is 6.4 to 11.75 ms
(p95 16.7 to 23.8) and the interval's p95 46.1 to between 36.8 and 32.8: there translation is a wall already, and it
is the state card cuts lead to. The frame has not 13 ms to win there, but up to about that where the card no longer
holds.

**The submit line is the second wall, not a stage with room.** Its work is at the budget at p95 (16.5 of 16.67) and over
it at p99 (23.3). With the lists brought down and no cut on the line, p95 could not be under 16.67 with any margin.

**On the line, and against "no interval above 50 ms", the next item is the stale pass's spikes.** Its median is 0.8 ms;
19 passes took 5 ms or more. What a pass never above 1 ms would give, as a bound:

- line's work: p95 16.5 to 15.0, p99 23.3 to 19.5, frames of the line over budget 4.7 % to 2.9 % (over 16.667 ms). With the whole pass
  gone: 14.2 and 18.7. So p99 stays over the budget either way.
- the mean frame: the excess over 1 ms is 0.51 ms a frame; at the line's slope of 0.48 ms of frame a ms
  ([findings](findings.md), burn1) about 0.25 ms, under the noise of an in-run A/B (0.3).
- frames over 50 ms: the 101 ms one should come under 50 (no other stage of it is over 34 ms). The 106 ms one is not claimed:
  its relay was busy 94 ms.

(Found the same day, after this note: [findings-line-spikes](findings-line-spikes-2026-12-22.md).)

**No fix is predicted: the cause is not known.** A record has one span over the whole fork-join. In the 65 ms pass the
relay's merge ran the same time (66 ms, from 0.5 ms later to 1.5 ms after): the pass takes a copy's merge lock for
writing and that merge holds it for reading, so this one may be a wait for the landing. The other big passes are mostly
not: of their 242 ms only 38 overlap a relay merge, and the 58 ms one ran with the relay idle. Steady lock waits are
0.00 to 0.13 ms a frame (the "waiting for the locks" figure of three captures of 19/12). The code already counts the
pass's parts (asking, finding pages, locks, comparing: `UNDER_NS`), but only an info-level log prints them; the next
step is those parts in the flight record for a pass that takes long. It gains nothing by itself.

The steady cost has been tried: rejected on paper at 0.47 ms ([tried.md](tried.md), 3/12; 1.2 ms mean here), on a thread
of its own flat (`STALE_BESIDE`), spread over copies already on (`UNDER_SPREAD`), `UNDER_SERIAL` and `UNDER_CHUNK` flat.
None of those looked at the spikes.

**The line's waits for the submission lock** are in four of the nine frames over 50 ms. The landing a list thread waits
for there has to happen anyway, so no gain is predicted until it is shown that the line could have gone first.

## The rest of the line and behind it

No item left here predicts 0.3 ms of the frame and was not already tried:

- Asking the write watch (2.5 ms mean; kernel, serial, asking in shards, in advance and in union all measured),
  refreshes ahead of writes (2.7, mostly the copies themselves and their joins: wake chains, sleepers only, atomic join
  and chunking all measured flat), the lists' steps (1.0), what to ask about (0.9, p95 2.6, p99 5.7, with no span
  inside), copies in the card's memory and steps given to it (0.8).
- Relay and landing: off the chain by the burn slope (+1.3 ms gave -0.10, 29/11). What is left is its CPU against the
  other threads, at about 0.04 ms of frame a CPU-ms (`BURN_MORE`, 3/12): halving the landing pool's 8.3 ms would give
  0.17 ms. Rejected on paper. That slope was not taken in the state of the end of the long session.
- The send thread (4.7 / 8.6): the driver's time in `ExecuteCommandLists`, behind the line.

A record of steady gameplay without frame generation, at the player's settings and not dumped by a drop, is what the next
model needs.

## Frame by frame: what the line stands for (second pass the same day, claude/cpu-chain)

Records and code, no game run. The five records above (1,350 frames) and `flight-22300-freeze-6` (263, full card).
Most frames are held by the card, so a stand of the line is not by itself a longer frame. A stand is time with no
job of the line, booked to what ended just before the line went on.

| the stand ended with, ms a frame (mean / p95) | five records | freeze-6 |
|---|---:|---:|
| a list run begun before the title's submission: translation behind the recording | 1.9 / 8.4 | 9.9 / 33.0 |
| a list run begun within 0.3 ms after a submission: translated on the chain | 1.5 / 8.2 | 10.9 / 30.0 |
| anything else: the title, a memory value, a flight | 1.3 / 6.6 | 4.8 / 22.4 |

**Slow frames where the present does not hold** (155 of the 1,350, with a present job under 5 ms; means of those
ranked 40 to 60 % by interval against 90 to 99 %): interval 33 to 57 ms, busiest list thread 21 to 38, list chunks 366
to 521 and their thread ms 111 to 190 (0.30 to 0.37 ms a chunk), relay 13 to 18, line work 15 to 24, the DirectStorage
threads busy 34 to 67 ms. More words to translate, and each chunk slower too.

**Translated on the chain.** The title's kick closes a list and enqueues it in one function (read in its code):
the console translated nothing, so it needed no time between the two, and we get none. Runs begun right after a
submission: 20 a frame, 20 thread ms. About one a frame is of 1 ms or more (3.9 to 7 ms a frame, 11 in freeze-6),
and about every other frame it holds a chunk of some 4 ms followed by four of 0.15 ms, on either queue. The
records cannot part the causes: streams that run once (our ray tracing builds and upscaling, upload memory),
retranslation (0.69 a frame of 206 lists in the stats lines of 19/12) and lists the threads had not reached.

| form | model | verdict |
|---|---|---|
| send a submission's translated lists while the line stands for the rest | replayed over the stands of the records, taking 0.5 to 0.8 of a submission's lists as ready: split after 0.5 to 1 ms, 0.3 to 0.6 ms a frame off the chain in the mean, 2 to 3.4 at p95 (more where the present does not hold), for 0.4 to 0.5 more groups a frame, each asking the write watch, sending and landing on its own. Joining groups was measured the other way (`JOIN_QUEUES`, -0.77 ms) | measure first: the share is a guess, see the third pass (`line.stand_lists_ready_prefix_us`) |
| more list threads for the burst at a submission | stands with all six busy 1.1 ms in the mean; ten threads with processors free, 0.45 at most | rejected |
| smaller chunks | stands under 0.35 ms sum to 0.24 ms a frame of 4.5 on lists | rejected |
| translate the part of a once-only stream before its once word ahead of the submission | stands for a run whose heavy chunk is not its first: 61 of 801 ms | measure first (`thin.after_submit_once_us`) |
| keep and reuse the transient buffers of a ray tracing record | a committed buffer takes 0.15 to 0.23 ms to make and 0.09 to 0.13 to let go (p50 of 300, probe outside the tree; one of 300 took 46 ms) | built, third pass |
| priorities and places of the title's and our threads | six switches already measured flat or worse ([tried.md](tried.md)) | nothing new |

## The long chunks, and what was done about them (third pass, claude/cpu-chain)

Same five records; no game run. A list chunk of 8 ms or more overlaps 16 of the 39 frames of 40 ms or more, against
69 of the 1,350: 73 chunks, 1,368 thread ms.

| what the chunk stood in | chunks | thread ms | longest, ms |
|---|---:|---:|---:|
| nothing has a span (these records hold no processor time) | 30 | 330 | 23.6 |
| a bake's own submission, waiting for every flight | 13 | 412 | 40 |
| only small spans | 13 | 339 | 91 |
| the title's Close (closing a host list 34 ms once; the heap's views made by the list that waited, some 10) | 11 | 153 | 38 |
| a blocking fence wait (the flush before a bake) | 3 | 108 | 45 |
| the heap's texture pass, a close | 3 | 27 | 10 |

The longest with nothing inside come together: at one moment three list threads stood in "closing a host list" 24 to
34 ms and were let go at once, then two more stood 39 and 91 ms and ended at once. Something they all wait at; these
records do not say what. Records since claude/stall-names carry the processor time and a stack for such spans.

**A list thread stands for the card at a decoration bake** (the flush before the draw, `flush_for_bake`, and the
bake's own upload, `execute_sync_internal`): 28 of the 1,350 frames, 9 of the 39 of 40 ms or more (each 5 ms or more),
0.29 ms a frame in the mean, three records of five. Since `VICTORY_SYNC_FLOWN` the submission lock is free meanwhile;
the thread still stands. Order alone would do for every list sent afterwards. It does not for lists already in the air:
the card reads a descriptor when it runs, and a slot re-pointed now is read by them before the upload that went behind
them. Two ways out, neither built (a wrong upload here stays on a face for the scene, and only a game run shows it):
the uploads of textures nothing was made from yet go on the copy queue (`texture::ahead`) and only that fence is waited
for; or the sources are uploaded when the title writes their records (its bake function was not looked for).

**Built: the card buffers of a ray tracing record are kept and used again** (`rt/spare.rs`, on). The decoded inputs
and the instance descriptions were committed resources made at the record and let go at the list's reset. The title
builds some 5 top levels and 3 bottom levels and rehydrates 3 a frame (game log of 19/12). How many calls, and so how
many buffers, is not counted; five to eight would be 1.2 to 2.8 ms of thread time a frame (inferred, not measured in
the title). Exact: our pass writes every byte a build reads before it reads it (every pair, every vertex, every
description). On the card with the debug layer, one buffer used four times across resets gave the right bytes and no
message (a test not kept). At most 16 buffers and 32 MiB stay idle, none when the card is pressed.

**Sending ready lists: the share that is ready cannot be read from the records.** A translated run does not name its
submission: between the previous job's beginning and a stand, 9.6 runs ended per stand, against some 3.4 lists a
submission, so most were not the stood-for submission's. Counted from now, in the flight record:
`line.stand_lists_us`, the line's stands for a translation, and `line.stand_lists_ready_prefix_us`, of them those with
the oldest submission's first list translated: the most the split could take off. Build it if that is 2 ms a frame.

**Translated after the submission**, from now: `thin.after_submit_once_us`, `_behind_us` and `_anew_us` (the count is
chunks, the sum microseconds of those that ended after their list's submission). The words that run once are upload
blocks and work of ours kept as a closure; a ray tracing record's closure changes the structure map and spends its
tickets, so such a stream cannot be translated twice as it is.

## Open

- The processor's tail with a free card (22 to 31 ms) is not reproduced: no record with a free card.
- Threads ready without a processor (the title's recorders, 6.4 ms a frame on the critical path, 2/12): the records
  hold no scheduler state for the title's threads. Priorities and places were only measured with the card holding.
- The title a frame further ahead: no model made.
- DirectStorage threads busy 60 ms or more in 13 of the 39 frames of 40 ms or more (87 of all 1,350): not examined.
- `rt.buffers_made` also counts the structures' own buffers, which live long.
