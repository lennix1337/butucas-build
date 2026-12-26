# Is the title's order on two queues right: the 74 pairs, one by one (24 December 2026)

**Result: of the 74 pairs, 62 are the title's own work on both sides and the title's own fences run them side by side;
12 are ours and lacked a wait in the replay's plan. With those waits added the two queues still take 0.9 ms of card a
title frame less than the plain replay (four repeats on a busy PC, not the eight asked for; single repeats from -2.0 to
+0.3). The order is right by argument for the replayed frame. Live it is not built: the layer's waits are per submission
and two live tries lost.**

RTX 4070 SUPER, the turning view recorded with rays (`turn-card3-1120`, two title frames). No game run, no code changed: the
arms are copies of the capture whose `deps.txt` or `queues.txt` differ. Scripts in `<data folder>\lab\title-order`
(`pairs2_3.py`, `fence.py`, `arms2.py`, `turn.sh`). The model is the declared ranges of
[findings-title-queues-2](findings-title-queues-2-2026-12-24.md), run again with the same counts (107 entries, 74 pairs),
with one change: the source reads of the layer's batched argument clamp are told apart from the title's.

## The pairs

| pairs | the drawing side | what orders them |
|---:|---|---|
| 50 | title work, both sides the title's commands | nothing, on the console either (below) |
| 8 | the title's own copy lists (20,480 and 288 bytes read out of the heap, whose declared range in the compute lists is all of it) | the same |
| 4 | title lists where only the layer's argument clamp is named (it reads the argument records of that list's own indirect calls, inside the same part of the list) | the title's waits, which the clamp cannot pass: a list is cut at each |
| 5 | a list of compares of ours | **ours**: the drawing queue waits for the compute list before it |
| 7 | a list of state moves of ours (a texture out of or into the unordered access state) | **ours**: the drawing queue waits for the compute list that used the texture |

## The title's pairs: its own fences say the two run side by side

For each of the 62 title pairs (50 + 8 + 4), checked by script: the compute list's own waits stand before the drawing
list, and a **later** list of the drawing queue takes the compute list's completion by a title wait (compute list to the
first such drawing list, by number: 80 to 136, 81 and 91 to 138, 172 and 193 to 211, 195 to 229, 197 to 248, 435 to 489,
436 and 446 to 491, 524 to 563, 547 to 581, 549 to 601). The drawing list of the pair lies between. So the title puts both
on its two queues at the same time and takes the result later. A range that one writes and the other touches there is
either wider than what is touched, or a race the title has on the console too. Which of the two, pair by pair, is not
determined and does not change what order a PC needs.

What that rests on:

- **Every wait of the title in a list is in `deps.txt`.** Read in the code: the two list methods that wait for memory cut
  the host list (or stand at its head), and the recorder notes each part's waits (`list.rs`, `replay/snap.rs`).
- **The title makes no queue wait for a fence.** The layer logs the first 8 (`a queue is told to wait for a fence`):
  none in 362 logs of this PC, 343 of which have the line for a list's wait at the same log level.
- **The signal is not weaker here.** A value is written when the whole part has run, never earlier.
- Not looked at: whether the title relies on time (a compute list that is done long before the drawing reaches its reader
  without a wait). The fences above give it no right to.

**The three waits without a writer** are all of the drawing queue, at place 1 of submissions 2, 9 and 56 (lists 7, 71
and 425). List 7 is the first frame's twin of list 363, which waits for compute list 305: its writer is the frame before
the capture. Lists 71 and 425 are the same pass of the two frames (copies and three compute programs) and no list of the
capture writes what they wait for, in either frame: it is written by the title's processor, or by something the recorder
does not note (a timestamp or a query). Which, is not determined. No order hangs on it: the plan makes the drawing queue
wait for everything the compute queue was sent before each of the three.

## Ours: what was missing

The plan of `--two-queues` had a wait of ours for compute behind the drawing lists of its own submission, at the copies of
the processor's writes and at the state moves around a compute list. It did **not** have the two waits of the table: a
compare or a state move of ours on the drawing queue after a compute list, in a later submission, ran unordered with it.
The -1.16 ms of the earlier page was measured so. The arm `ours` adds them: 30 waits (the 12 pairs, and every other list
of compares, after the compute list before it; most are implied by one another).

Not covered by the model: the vertex and pixel programs of 307 containers not found, unbounded tables past 64 slots, and
resources or waits of the live layer that the replay does not have (tile mappings: 9 calls in the frame).

## Times

The arms in turns, `--awake --loops 6 --buffers vram --only-buffers name=submission`, ms of card a title frame, the median
of each process. Other agents were building and a game campaign took the card twice: the PC was not quiet.

| arm | repeats 1, 4, 5, 6 | median | against plain |
|---|---|---:|---:|
| plain replay | 29.00, 27.26, 26.11, 25.12 | 26.68 | |
| the plan, one queue | 30.18, 26.02, 26.18, 43.59 | 28.18 | |
| `--two-queues` (the title's waits) | 28.31, 24.54, 23.69, 25.08 | 24.81 | -1.87 |
| `ours` (the title's waits and ours) | 28.82, 25.29, 24.57, 25.46 | 25.38 | -1.31 |

Paired by repeat, `ours` against plain: -0.18, -1.98, -1.54, +0.34 (median -0.86). With the least loop of each process
(after the first), which the other load moves less: -1.29, -0.61, -1.83, -0.61 (median -0.95). `ours` against
`--two-queues`: +0.51, +0.75, +0.88, +0.39, so what our waits cost is about 0.6 ms. Laid on the quiet session of the
earlier page (-1.16 for the title's order) that leaves about -0.5 (inferred). One process of repeat 1 (plain) is from an
earlier turn than its other three.

- **Debug layer**, one loop: plain and `ours` each give 10 errors 527 and nothing else.
- **Outputs**, plain against `ours` by `frame.py`'s rule: 532 textures and the 142 buffers that compute lists write;
  none differs beyond what one queue does by itself (149 vary by themselves). Weak, as before: each loop starts from
  the frame's start contents. The picture checks nothing on this capture (the same 16 dB from the recorded one in every
  arm).

## What the layer would need to do the same live

Read in the code (`host/async_compute.rs`, `queue/behind.rs`, [05](render/05-submission.md)); nothing was run.

| the replay's order | live today |
|---|---|
| a title wait is a wait of the card on the list that writes | the processor holds the part until the value lands, or passes it when a flight in the air will write it, and then the other queue waits for the whole flight (`value_passed`). Needed: a fence value a list's part, not a submission |
| the queues wait for nothing else of each other's textures | a submission waits for the other queue's last one that names a texture it names (`Why::Texture`), sampled or not. `VICTORY_ASYNC_READS` narrows it: built, never run |
| state moves and compares wait for the one compute list before them | covered by coarser waits: the handoff list and its wait, the sends' list, the steps on the card. The compare of a submission that ends in compute runs on the compute queue already |
| copies of the processor's writes wait for compute work | the sends' list, by piece with `VICTORY_ASYNC_RANGES` (built) |
| the frame's fences and landings (rule 2) | holds: a copy queue signals the host fence only when both queues' parts have run, and the fetch waits for the compute parts. It tells the title no earlier than one queue does |
| a list translated late | holds its own queue in the line only; the other queue's head goes on. A drawing part behind a title wait for it stands until it is sent. With two queues the line joins nothing across queues and the late fence is off: on 19/12 the submitting thread worked 16.3 against 11.4 ms a frame (not split) |
| ray tracing | the frame builds 40 structures on the compute queue (two lists). Live, builds wait for the other queue's earlier traversals and builds, traversals for its last builds, and a submission with both marks both queues: coarser than the title's waits. Not measured |
| tile mappings | not in the replay. Live: the drawing queue waits for all compute work before a mapping, and the next compute part waits for the mapping. 9 calls in the two frames |

The best live bound measured so far, with the layer's waits dropped (`VICTORY_ASYNC_NO_ORDER`, 3/12): -0.6 to -0.8 ms of
card and the frame not moved. Two live tries lost (3/12, 19/12).
