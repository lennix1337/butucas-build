# What list translation costs the frame, and the changes of shape judged (22 December 2026)

No game run, no card run, no build of the layer. Read from the five flight records of 20/12 that
[findings-cpu-chain-2026-12-22.md](findings-cpu-chain-2026-12-22.md) reads (1,350 frames, all dumped at drops or
freezes, frame generation 2x), from the stats lines of six logs of 19/12 and from the code. Marks: [record] a flight
record, [log] a stats line, [code] read in the tree, [model] arithmetic. The record's tables:
`python -I scripts/flight/list_waits.py <trace>...`.

**Verdict.** Nothing was built. The list threads' busy time (busiest p50 16.7, p95 29.4 ms) is not all time the
frame waits for them: they are a pool that runs beside the title. The wait is still large enough to matter. With all
of it gone the interval's p95 is 3.6 to 4.1 ms lower over all frames of the records, and 9 to 13 ms lower in the
281 where the present does not hold, which is the state card cuts lead to. No change of shape is *proven* to give any
of it; the ones with a mechanism have bounds over 0.3 ms, so their bounds do not reject them.

(A first version of this note said "at most 1.7 ms" and rejected segments and 8 threads as under 0.3. Its script dated
a submission already queued behind the line's job to a later call and booked the line's wait for it as "the title had
not submitted". Review found it; the figures below replace those.)

## What the frame waits for

"Waits" is the submitting thread (the line) in no job while a submission the title made is not yet run. The records do
not say which call a job came from, so it is read twice ([`list_waits.py`](../scripts/flight/list_waits.py)):

- **dated**: from the title's call, or from the previous job's end where the next job is a submission and no call was
  open in the gap (so it was in the line already). It can still understate: a submission queued behind that job while
  a later one is called in the gap is dated late.
- **upper**: every moment the line is in no job while a list thread is in a chunk. It overstates: it holds the title not
  submitting and stands at a memory value.

Each pair below is dated / upper.

| [record] ms a frame | all (1,350) | present holds, 10 ms or more (1,069) | present does not hold (281) |
|---|---:|---:|---:|
| interval, p50 / p95 | 29.1 / 37.6 | 28.8 / 36.2 | 30.4 / 46.1 |
| wait for translation, mean | 2.6 / 4.1 | 1.6 / 2.1 | 6.4 / 11.75 |
| wait, p50 | 1.6 / 2.2 | 0.7 / 0.8 | 4.9 / 10.9 |
| wait, p95 | 8.0 / 15.2 | 5.0 / 7.4 | 16.7 / 23.8 |
| interval p95 with no wait at all | 34.1 / 33.5 | 33.8 / 33.6 | 36.8 / 32.8 |

- [log] The line's own counter (`rec-d`, `-h`, `-j`, `-k`, `lite-a`, `hairrt-on` of 19/12, card-held, 31 to 34 fps):
  oldest entry at a translation **0.07 to 1.3 ms a frame**; at a memory value 0.6 to 2.7; nothing in the line 8 to 14.
  "Some entry waiting for a translation", whatever the oldest stands at: 0.8 to 3.8. These are other runs than the
  records; in card-held frames they are below both readings.
- With all of the wait gone, over all frames: interval p50 29.1 to 26.8 / 25.5, p99 46.4 to 38.4 / 36.4, frames over
  50 ms 9 to 6 / 5. So the 13 ms of "busiest list thread over budget" is not there to win in these frames, but 3.6 to
  4.1 of p95 is, and more once the card no longer holds.
- The 281 frames without the present holding are of bad moments and their p95 rests on some 14 of them.

Indirectly the list threads also cost processors (62 to 176 thread-ms of spans a frame). The slopes measured for
that are 0.013 to 0.09 ms of frame a ms; it needs a mechanism that removes CPU, and none was found here.

## The threads themselves [record]

- Work grows with the frame: 62, 82, 105, 136, 176 thread-ms a frame (shortest quarter, median band, p75-90, p90-97,
  top 3 %), in 269 to 502 chunks of 233 to 351 us.
- They run all together or not at all: no list thread busy 30 % of the time, all six 31 %.
- A chunk is not dearer with more of them at once (mean 348 us alone, 266 us with six busy; not the same mix). Locks,
  the allocator and memory bandwidth among the list threads do not show as the limit. What limits them is that there
  are six, on 16 logical processors the title and the rest of the layer already fill.
- The longest run of one list that ends it, a frame: p50 6.1, p95 11.2, p99 21 ms. It is translated as its words are
  handed over, beside the title's recording.

## The changes of shape, by bound on p95

What each takes off the interval's p95, ms, dated / upper. These are bounds, the wait taken off in full [model].

| change | all frames | present does not hold | confidence it gets there | verdict |
|---|---:|---:|---|---|
| (c) long runs as ExecuteIndirect | loss | loss | high | rejected |
| (b) work kept from frame to frame | about 0 | about 0 | high | rejected |
| the line takes the list it waits for | 1.2 / 2.4 | 3.0 / 5.8 | low (a guess at which list) | not built: design below, measure first |
| (a) any backlog split six ways | 1.1 / 1.7 | 1.9 / 3.4 | high that it is out of reach | no mechanism |
| 25 % less work a list | 1.0 / 1.9 | 2.7 / 4.1 | low | no mechanism found |
| (a) 8 threads | 0.5 / 1.0 | 1.3 / 1.6 | low (needs processors that are not free) | not built; measured before, no gain shown |
| (a) one long list cut into segments | 0.4 / 0.7 | 1.7 / 2.1 | low | not built, for its cost and design; open |
| (d) priority, affinity, less of our background work | not predictable here | | low | nothing proposed |

**(a) Segments.** By the script's guess (the run that ended last before the line went on) the awaited list had 2 ms or
more left at the start of the wait 0.16 times a frame, 0.52 ms (0.33 times and 1.37 ms where the present does not
hold). The bound takes all of that wait off; a cut into segments shortens it at best by the segments that run side by
side. The price is large: a segment needs the root signature, heaps, pipeline, root arguments, targets, viewports,
resource states, the held indirect run and its own summary and steps at its start, and the words hold no checkpoint of
any of them [code]. That, not the arithmetic, is why it is not built. "Split every backlog six ways" counts waits
spread over many short lists, which segments do not touch. Look at it again when the card no longer holds the frame
and after step 1 of the design below, which is cheaper and aims at the same waits.

**(a) More threads.** A quarter off every wait with all six busy, with processors free for two more. They are not free:
4, 6 and 8 threads were measured on 28/11 (8 against 6: p50 30.5 against 29.9, p95 39.4 against 38.7, separate runs,
whose bar is 1 ms; 4 was worse at p95), and `VICTORY_LIST_MORE` cost 9 ms of CPU for no gain. Those runs were card-held
and say nothing about the frame after the card cuts. Nothing to build: `VICTORY_LIST_MORE` in an `ab` build or
`VICTORY_THIN_THREADS=8` is one arm of a run that is made anyway then.

**(b) Work not done again.** A host list can be kept only if the words and every record they name are the same. Words
repeat in 57 of 224 lists, but the table handle differs in 6,402 of 6,496 draws of lists with the same bones and 0 to
4 of 5,550 draws are in a list equal to one of the 16 frames before
([design-list-translation.md](design-list-translation.md)): share of the time about nothing. Rule 1 would also ask
for every record of a kept list to be read again. Smaller units are kept already (`ENTRY_ONCE`,
`TABLE_WORDS_REUSE`, the card fills once) or were measured flat (`VIEWS_PERSIST`; views still made new, 16,000 to
17,000 a frame of 47,000 asked [log]). Bundles cannot set the root arguments that differ.

**(c) To the card.** An indirect execution can set root constants and root views but no descriptor table, and tables
differ from draw to draw: 127 of 4,118 same-pipeline runs have none inside. On the card a compute execution with root
arguments or more than one record costs 1,260 ns against 40 for the plain form (card-floor, 22/12). Without tables
(index tables) the card paid +0.8 to 1.1 ms. It buys list time with card time, and the card holds the frame.

**(d) Preemption.** These records cannot say how much of a span was a thread waiting for a processor: the time on a
processor of a chunk of 5 ms or more is in records from 22/12 on, and such chunks are 2.4 % of the translation time.
The list threads are at the highest priority of the class (`VICTORY_LIST_HIGH`, -0.6 ms measured), affinity was flat
in six switches, the readers' priority flat. No arm is predicted to pay.

## Retranslation

Lists translated anew at their submission: about 1 a frame of 205 with ray tracing [log] (0.33 to 0.35 on 10/12).
It is on the critical path by construction and rule 1 asks for it. In the records, lists of 1 ms or more that began
after the wait did make 0.19 / 0.40 ms of wait a frame (0.67 / 1.44 where the present does not hold). That holds the
retranslations and also lists merely taken late, and the records cannot part them, so this is neither a size of the
retranslations nor a rejection of work on them. Not pursued.

## Above 50 ms

The one gameplay frame where a list thread is the hole (101 ms) is not translation volume: two list threads stand in
one chunk each for 91 and 39 ms with no span inside, both end at the same instant, and the line and the title's
Present wait for them. A chunk is 1,024 words and its p99.9 is 4.6 ms. In the same record two list closes of 29 and
34 ms also end together. The record does not hold what they stood on. A record of 22/12 or later tells work from a
stand (the chunk's time on a processor); that is the next reading, before any change.

## The one design left: the line takes the list it waits for

**Claim to test.** The awaited list sometimes waits in `thin::READY` for a list thread while the line, which is idle
and already awake, could run it. By "the run that ended last before the line went on", it began 100 us or more after
the wait did 0.66 / 0.80 times a frame, 0.89 / 2.42 ms (1.32 / 1.69 times and 2.55 / 8.14 ms where the present does not
hold), with a list thread idle for 45 to 63 % of that time. The guess is weak when six threads are busy, and the
line's counter puts the whole translation stand at 0.07 to 1.3 ms in card-held frames. Do not build before step 1.

1. **Measure (no behaviour).** `queue/behind.rs`: where a stand's cause is a translation (`Ask::Lists`), count its
   microseconds by the state of the first recording not done: in `READY`, being translated, parked at its close,
   waiting for a submission (`once`). `list/thin.rs`: `Recording::stand_state`, lock order `Inner` then `READY` as
   `yield_to_older` has it. Put the four counts in the line's stats line and the flight recorder's counters.
   **Go on only if "in READY" is 0.5 ms a frame or more in frames the present does not hold.**
2. **Take it.** `Ready::take(&Recording)` removes the entry under `READY`'s lock: the `scheduled` token passes to the
   line, which calls `run()` with no lock of the line held.
3. **Invariants.** One translator a recording (the token). The line must not yield it to an older one half done, or
   must give it back to `READY`. A parked close keeps its own token. Submissions run in the order they had. Rule 1 is
   untouched (the same look at the records).
4. **The hazard, to be proved away first.** A translation may stand for things the line itself produces: a landing
   of a flight not yet sent, a memory value, the submission lock, the send thread behind the line. `queue::drain`
   already does nothing on the line's thread; every other wait reachable from `translate` must be listed, and the
   line must not take a list that can reach one. If the list cannot be closed, do not build it: waking a kept thread
   that only takes the oldest submitted recording is the fallback.
5. **Proof.** A unit test on `Lane` with a fake `Work` (a queued recording is run once, by one of two takers) and one
   on `Ready::take`; then an in-run A/B in frames the card does not hold, reading the line's translation stand.

### Step 1, built (claude/line-takes): how to read it

`queue/behind.rs` and `list/thin.rs::stand_state`. No switch and no change of behaviour; a list thread pays one relaxed
load a recording it takes, the line pays an add at each present, and the rest runs only while it stands.

After a play session read the **last** line of `%LOCALAPPDATA%\victory\logs\last-run.log` that begins with
`submit line:` (a start from `Play-VIctory.cmd` with this PC's `local.cmd` writes `D:\VIctory-data\data\last-play.log`
instead). The launcher overwrites that file at the next start. The line is printed once a minute on stdout, past the
log's filter (the player's is WARN), and holds everything since the world began, so only the last minute is missing from
it. Frames count from the first one of the world on, later menus and loading screens included. The figure that decides step 2 is the first one: **"Present did not hold, N frames: X in the ready queue"**, 0.5 ms
a frame or more to go on. N says whether there were enough such frames to mean anything.

The same is in every flight dump, second by second for the last 600 s (`line.list_*_free_us`, `line.list_*_held_us` as
[count, microseconds], `line.frames_free`, `line.frames_held`).

What the figures are:

- A stand is the time the line waits in `Lane::serve` with nothing free to run; it counts here when the oldest of the
  queues' first entries is a submission being translated, by the first recording of it not done. "Behind a wait for
  something else" is a stand whose oldest head is at a fence or memory value while a younger one is at a translation.
- "Held": the present's job of that frame took 10 ms or more, the card's queue or the frame cap; as `list_waits.py`.
- "In the ready queue" ends where a list thread took the recording. The other states are read at each look: every
  20 us for the first 1.5 ms of a stand, then every 1 to 2 ms.

No figure is expected ahead of the line's. The records of 20/12 were taken with `VICTORY_THIN_SUBMITTED_FIRST=1` (all
five name it; a default since 10/12), by which a thread gives up a younger list at the next chunk (233 to 351 us) for a
submitted older one. The "late 0.89 / 2.42 ms" above is therefore measured with that yield already in the run order,
and the switch is no reason to expect less.

### Step 4, settled on paper: what a translation can wait for

`Recording::run` and what it calls (`translate`, the list methods, the close). "Line" says whether only the line can end
the wait, so that a line that translates would wait for itself. Read in the code, not tested by a run.

| wait | where (`crates/victory-gpu/src/`) | who ends it | line |
|---|---|---|---|
| flights in the air to land | `draw/bake.rs:213`, `:654`; `descriptor/host/slots.rs:1223`; to `host/settle.rs:36` | relay, send thread, card; a flight is in the relay's line with its lists already with the sender | no |
| a list of our own run inside a translation (bakes) | `draw/bake.rs:651` to `host/submit.rs:23` | submission lock, card; does not drain the line | no |
| `Host::execute` from external work | `queue.rs:462` `before_sync` | returns at once on a thread marked `no_drain_here` (list threads and the line) | no |
| dynamic descriptor slots, 4 ms at most, then the draw is dropped | `descriptor/host/slots.rs:1215`-`1240` | lists landing; **lists still in the line cannot be sent while the line translates** | partly |
| host pipeline: up to 10 s, or the frame's budget, or made on this thread | `pipeline/make.rs:1633`, `:1644`, `:1651`, `:1657`, `:754` | pipeline workers or this thread | no, but the line stands |
| the heap's views, made aside | `host/aside.rs:366`; a close may park instead (`list/thin.rs::arm_close`) | the aside thread, or the waiter does the work itself | no |
| texture uploads on their way | `draw/bake.rs:206` to `texture/ahead.rs:258`; `texture.rs:1538` to `ahead.rs:282` | the copy queue's thread | no |
| a fault reading title memory left on the card | `lazy.rs:617`, `:1018` | a queue of our own, behind the host queue's last signal | no |
| pages claimed by another copy | `watch/bits.rs:219` | the claim's holder; the line holds none between jobs | no |
| locks of the recording and of the pool | `list/thin.rs` (`Inner`, `READY`, `BACKS`, `WORDS`) | held for a few moves | no |

Not reachable from a translation: `pieces::wait_for_room` (`pieces.rs:859`, title hooks only; it ends when the line takes
a submission, so it would be a 1 s stand if it ever became reachable), `heap_events::setters_done`, `wait_round`
(`descriptor.rs:616`, the line's own submissions), the resident wait (`VICTORY_WAIT_RESIDENT=0`, `host/paged.rs`).

**The other direction: a thread that waits for the line while holding a lock a translation takes.** With list threads
translating, such a thread is only late. With the line translating it is a deadlock. All such waits today: `before_sync`
from `rt/pool.rs:528` (`make_empty`, from a builder hook, no lock of the layer held; it is inside `READY`'s `OnceLock`,
which a translation only reads), from `fence.rs:160` (the waiters' lock is dropped first, `:159`), from
`external.rs:219` (`streamline.rs:2093`, before `calls()`; `fidelityfx.rs` has let go of its contexts); and on the
title's submit path `queue/behind.rs` `translate_size_predecessors`, `sync_size_prefix`, `sync_queue_ticket`, `room` and
the present's wait, none holding a lock. None is a fault today. The rule to keep: **a thread that waits for the line holds
no lock of the layer.** Nothing checks it.

**Verdict: step 2 can be made safe, and should not be made on the line.** No unbounded wait of a translation needs the
line. Two bounded ones hurt it: at a pipeline (up to 10 s) the line forwards nothing, where today it sends what other
queues free meanwhile (signals the title waits for among them); at the dynamic slots it cannot send the lists whose
landing would give slots back, and a draw may be dropped. A line translating at the highest priority also looks at no
memory value until it hands the recording back. The design's fallback has none of this: **a kept thread that takes only
the recording the line waits for** (`Ready::take` under `READY`'s lock, one translator a recording as now), woken by the
line, on the processor the line leaves idle. It costs one wake (tens of us against stands of ms) and needs none of the
list above. If step 2 is built on the line all the same, it has to hand the recording back at each chunk boundary when
the line was asked to look, and it still keeps both bounded stands.

## Not looked at

Fewer microseconds inside `State::tables` and the binding (claude/cpu-lists has -10 % of the tables, not merged) and
the steps of the design note. The records of 20/12 are of bad moments with frame generation; a record of steady play
without it would tighten every figure here.
