# The title's own order on two queues, on a frame with ray tracing (24 December 2026)

**Result: in the replay the title's order takes 1.16 ms of card a title frame less than the plain replay (25.12 to 23.95;
1.32 less than the same plan on one queue), but that order is not proven. A model of what the lists declare leaves 74
pairs of a compute list and a drawing list unordered although one queue writes what the other touches. With a wait for
each of them the two queues take 0.92 ms more than the plain replay. So -1.16 is the time of an unproven order, not a gain
the layer can take. Not measured live, where the layer waits far more than this arm (last section).** RTX 4070 SUPER, the
turning view recorded with rays (`turn-card3-1120`, two title frames). No game run.

## The lists the capture says it lacks are not the title's

`notes.txt` says 20 lists sent to another queue than the drawing one are not in the capture. Read in the code: with
`VICTORY_ASYNC_COMPUTE` unset every title list, compute included, is made a direct list and sent to the host's drawing
queue (`async_compute::engine_for`), and the recorder leaves out only lists sent to a queue whose type is not direct.
So the 20 are lists of the layer on copy or compute queues of its own (which queue each was on was not determined). The
title's compute lists are in the capture, 23 of them, with 48 waits whose writer is known and 3 without. The recorder
needs no change and no new recording is needed for this.

## The tile mappings the capture says it lacks

`notes.txt` also says `UpdateTileMappings` was called 9 times and is not recorded. The replay takes a reserved resource
in whole, as committed memory (`record::create_reserved`), so it has no mapping to make and none of the waits a mapping
causes live: there a compute part behind a mapping waits for the drawing queue, and an unmapping makes the drawing queue
wait for compute work (read in the code, `async_compute::note_tiles`, `before_tiles`). The arm's order is short of those
waits, and it cannot show a list that reads a tile before it is mapped. Which resources the 9 calls mapped, and what
their waits would cost the arm, was not looked at.

## What the arm lacked on this frame, and what was mended (`replay/`)

- It could not record one of the compute lists: a buffer left in the generic read state holds the index buffer bit,
  which a compute list may not name. A state is now mapped to its compute bits.
- A compute list did not wait for the lists of the layer in front of it in its own submission (the changed bytes it
  reads, the state changes of its textures). The debug layer named 3 uses of a resource by both queues at once. It now
  waits for them (18 times in the capture). Without this wait the arm was not run for times.
- The plan joined lists of different submissions into one `ExecuteCommandLists`, so that a buffer had not decayed when
  the next submission's copies wrote it (with every list on one queue the debug layer showed 5 errors 538 and 13 errors
  527 where the plain replay shows 10). No run is joined across a submission now: 120 calls on one queue, 160 on two.
- Under `--debug-layer` resources carry their number and name, a resource used by both queues gets a line of its own,
  and a list that cannot be closed says why.

The plan for the two title frames: 23 lists on the compute queue, 46 title waits between the queues, 3 lists that wait
for everything before them, the drawing queue waits for every compute list at 9 copies of the CPU's writes, 7 textures
moved out of the pixel-shader state before compute lists and 70 back after them.

## Card times

The mended plan, the arms in turns, `--awake --loops 6 --buffers vram --only-buffers name=submission`, the median of
each process, then the median of the processes. `plan, one queue` is `--two-queues` on a copy of the capture whose
`queues.txt` marks every list for the drawing queue. `two queues, 74 waits more` is `--two-queues` on a copy whose
`deps.txt` also has a wait for every pair of the model (the later list of a pair for the earlier). Two turns of the card,
three processes an arm in each, other agents building.

| arm | two title frames, ms, each process | median | ms a title frame |
|---|---|---:|---:|
| plain replay | 50.48, 50.46, 49.92, 50.08, 50.38, 49.87 | 50.23 | 25.12 |
| plan, one queue | 50.73, 51.47, 50.60, 50.49, 50.17, 50.04 | 50.55 | 25.27 |
| `--two-queues` | 47.97, 48.94, 56.35, 47.85, 47.41, 47.78 | 47.91 | 23.95 |
| two queues, 74 waits more | 52.22, 52.33, 52.07, 52.05, 52.06, 51.96 | 52.06 | 26.03 |

One process of `--two-queues` read 56.35 (loops of 68 and 56 ms among loops of 48.5 to 49); why was not looked for.

With a stamp a command (three processes each, ms a title frame, one turn):

| arm | wall | drawing ran | compute ran | both ran | neither ran |
|---|---:|---:|---:|---:|---:|
| plan, one queue | 26.08 | 25.30 | 0 | 0 | 0.79 |
| `--two-queues` | 24.77 | 22.97 | 3.42 | 2.79 | 0.85 |
| two queues, 74 waits more | 26.84 | 22.44 | 3.08 | 0.13 | 1.46 |

## What shows that the order holds, and what does not

- Debug layer, one loop an arm: the plain replay, the plan on one queue, two queues and two queues with the 74 waits each
  give 10 errors 527 and no other message. None says that a resource was in use by the other queue.
- Outputs, by `frame.py`'s rule (the plain replay against `--two-queues`, with the old side's timing controls): 532
  textures and the 142 buffers that compute lists write. None differed beyond what one queue does by itself; 150 of them
  vary by themselves and prove nothing.
- The picture has the same bytes in every run (it checks nothing on this capture).
- Weak: each loop starts from the frame's start contents, so a list that ran too early would read nearly the right bytes.
- **Not settled, and the gain hangs on it.** A model of the declared ranges, outside Git, finds in the plan 107 entries
  of a resource and a kind of hazard on 91 resources (38 entries on textures): 68 compute writes against drawing reads,
  28 writes against writes, 11 drawing writes against compute reads. They make 222 entries by pair of lists, 74 distinct
  pairs; 16 of the entries are a list of the layer (copies and barriers alone) that writes what a compute list touches.
  A declared range is wider than what a shader reads, so many may be false. None is shown false, and the debug layer
  does not see reads through descriptors. The model is not whole either: it has no interface for the vertex and pixel
  programs of 307 containers not found, and it reads an unbounded table as 64 slots. The arm with the 74 waits is
  therefore not a proven order; it is the order with every pair the model sees, and it gains nothing.
- What would settle a pair is what its shaders really touch. That takes instrumented programs, which the replay has not.

## What the layer needs to do the same live

Nothing is worth building for this until the pairs are settled. The queue itself is built (`VICTORY_ASYNC_COMPUTE`, with
`VICTORY_ASYNC_RANGES`; both off). The layer's own waits kept the queues from overlapping: in the 3/12 trace 0.03 ms of
5.2 ran side by side. The run of 19/12 lost too, one run a side, and its loss was not split between its causes; that the
waits were the larger part is inferred. In that run (medians of its log's window lines, a frame) the drawing queue waited
6.1 times and the compute queue 7.9, by reason copies 6.3, textures 3.8, steps 1.6, the sends' list and tiles 1.2, **the
title's own values 1.7**, with 8.1 handoffs.

| the replay's order | live today | state |
|---|---|---|
| a texture both only sample orders nothing | any texture both name makes the later submission wait | built: `VICTORY_ASYNC_READS=1`, off |
| copies of the CPU's writes wait for compute work (9 in two frames) | the sends' list and hash chain, by piece with `ASYNC_RANGES` | built |
| states move back after a compute list, on the drawing queue, 3 lists in two frames | a handoff list and a wait, 8.1 a frame | not built |
| no compare on the compute queue | the compare of a submission that ends in compute runs on the compute queue | kept: the copy-back reads what it finds |
| steps wait for nothing | card steps wait for the other queue's last submission | kept: not shown safe |
| no tile mappings | a wait each way around a mapping | kept |
| one queue's costs elsewhere | two queues turn off joining across queues and the late fence; on 19/12 the submitting thread worked 16.3 against 11.4 ms a frame (not split) | not built |

`VICTORY_ASYNC_READS` does nothing unless `VICTORY_ASYNC_COMPUTE=1` was set at the start too. Its one test covers the
wait rule alone. **The judgement of which textures a submission only samples (`two_queues::probe`), where a mistake
would corrupt the picture, is untested**: it was never run in the game and the replay does not run that path. A further
risk: a part of the layer that moves a title texture in a list of its own on the drawing queue, outside the lists'
states, is no longer covered by the wait a sampled texture gave. A run of it needs the debug layer first
(`VICTORY_D3D12_DEBUG=1`, no error 1047), then `VICTORY_ASYNC_COMPUTE=1 VICTORY_ASYNC_RANGES=1 VICTORY_ASYNC_READS=1`
against all three unset: the `async compute per frame` line must show fewer `textures` waits, and the video must be
looked at. No live gain is predicted.
