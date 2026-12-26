# Two queues: the frame's graph, its schedules, and what they cost on the card (23 December 2026)

**A second reader (23/12):** the loss repeats (+0.65 for all compute lists, -0.23 for two runs). The model's ceilings do not count as ceilings: it charges nothing for a wait, and the
card read +0.73 where it said -1.4. The title's own order of waits, which gave -1.5 on a recording of 2/12, cannot be tried on this one: it lacks the queue of each list. So: not
shown to pay, not shown to be impossible. The arms are on the branch `claude/shape-async`.

RTX 4070 SUPER, Ryzen 9800X3D, the recorded street frame `r1219b` (two title frames, ray tracing off). No game run.
Arm: `VICTORY_REPLAY_X=sched=<file>` ([replay.md](replay.md)), which runs the frame on a drawing and a compute queue with fences.
The planner reads captures and stays outside the tree (`<data folder>\shape-async\model`). All figures are ms a title frame.

## The title's assignment

The layer runs the title's compute lists on the one drawing queue and joins them into its submissions. `r1219b` does not say
which queue a list was meant for. The recorder that writes it down (`queues.txt`, `deps.txt`) was on `claude/card-xlate` only; it is
back on `claude/title-queues` (last section).
On its recording of 2/12: 24 of 345 lists, 2.0 ms of run; on a compute queue with only the title's own waits for memory
values the card took -1.5 ms, same picture ([findings.md](findings.md), "Overlap in the replay"). This recording's run showed
3.0 ms on the title's compute queue. It has 41 lists a frame with only compute work (6.0 ms): the arms below move those.

## The graph (model, from what every command reads and writes)

| | ms |
|---|---:|
| all on one queue | 20.3 |
| critical path, no limit of queues | 14.1 |
| two queues, free order: compute lists' dispatches may move | 18.9 |
| the same, every dispatch | 18.0 |
| the same, with buffer copies and barriers | 15.7 |
| two queues, each in the frame's order: all compute lists | 19.3 (82 waits a frame) |
| the same, the best subset of them | 18.9 (82 waits) |

The model charges nothing for a wait or for running side by side. Its hazards are the declared ranges, so some may be false.

## The card (three processes each, median)

| arm | waits a frame | ms | against one queue | compute ran / beside drawing / idle |
|---|---:|---:|---:|---|
| one queue, through the same arm | 0 | 20.38 | | 0 / 0 / 0.34 |
| all compute lists on the compute queue | 82 | 21.19 | +0.81 | 6.22 / 1.04 / 1.20 |
| the model's best subset | 82 | 21.11 | +0.73 | 4.83 / 1.26 / 1.30 |
| all compute lists, waits only at list edges | 52 | 20.98 | +0.60 | 5.86 / 0.52 / 1.18 |
| two runs of them | 5 | 20.09 | -0.29 | 0.60 / 0.21 / 0.35 |

Picture: the same bytes in every arm (not the recorded one: the plain replay of this capture differs from it too).
A first turn of the card read +0.70, +0.52 and -0.19 for the first two and the last. The model said -0.19 for the last.

Where the gain goes, "all compute lists": 1.04 ms run side by side; 0.9 ms more idle than one queue (the queues stand for each
other at fences); the lists themselves run 0.2 ms longer on the compute queue and the drawing lists 0.4 ms longer beside them.
With dispatches moved one by one (290 waits a frame) the frame was 29 ms: about 30 us of idle a wait.

The debug layer names 17 buffers a frame written on one queue while the other's work was in flight, none with one queue. The
planner's hazards are not proven whole, though the picture held.

## Why the live tries lost

- **3/12 (+0.27, p95 +0.49).** The queues did not overlap: 0.03 ms of 5.2 in the queue trace. The layer's own waits (handoffs,
  the sends' list, copies and steps, direct tails) put the compute part on the critical path; the drawing queue waited 4.5 ms.
  With those waits dropped (`VICTORY_ASYNC_NO_ORDER`, bytes may be wrong) 2.5 ms overlapped and the card took 0.8 ms less.
- **19/12 (p50 29.1 to 31.6, p95 38 to 64, one run each).** The same order, ray tracing on: the drawing lists did not shrink;
  6.3 waits of the drawing queue, 8.1 of the compute queue and 8.4 handoffs a frame. Async also turns off joining across queues,
  the late fence, compare sharing and marks (`two_queues::on`): the submitting thread worked 16.3 against 11.4 ms a frame
  (the logs' medians). The 2.5 ms are not split between these.

## Verdict

Closed as a change of the layer's schedule. With fences for every hazard the card loses 0.6 to 0.8 ms, before anything of the
live path. The cheap schedule wins 0.2 to 0.3 ms, under the lab's line of 0.5. One thing could open it again: a recording with
the title's queues and waits (the last section; record with the next allowed run)
where the title's order alone again gives -1.5 ms. Live, the best bound so far was -0.8 ms of card with the frame unmoved.

## The title's order can be recorded and run again (claude/title-queues)

The recorder writes `queues.txt` and `deps.txt` again, and the replay has `--two-queues` and `--skip-compute-queue` on today's code
([replay.md](replay.md)). **The gain of the title's order is not measured**: no recording has the two files (those of 2/12 are no longer on
disk, and `r1219b` never had them). The next allowed game run has to record one.

The arm of today is stricter than that of 2/12, so it is a lower bound of the gain. The copies that stand for the CPU's writes wait
for every compute list before them, and the compute lists after them wait for the copies. A wait whose writer the capture does not
know waits for everything sent before it to the other queue. Without the first of these the card hung once on a made-up schedule
(device lost), and the debug layer named a buffer written on one queue while the other still wrote it.

The arm was run on a copy of `r1219b` with a made-up schedule in which the queues never run side by side: 53 compute-only lists on the
compute queue, 87 waits, a wait at every change of queue. Against one queue no written texture differed: of 526, 79 vary by
themselves and show nothing. With all waits but one marked as writer not known: 81 vary, the others equal. The picture's hash was
the same. The debug layer showed the same 10 errors 527 on one queue and on two, and no other. That shows the plumbing runs, not
that the title's order holds, and equal textures are weak proof of an order: each loop starts from the frame's start contents,
which in a still scene are nearly what the frame writes, so a list that runs too early reads nearly the right bytes. On the new
recording: compare the textures again, and look at the debug layer's messages; the lists of the layer on the drawing queue have no
fence of their own towards a compute list.
