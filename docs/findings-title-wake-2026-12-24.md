# From the end fence to the title's next frame: the wait is our park, and its wake is under the floor (24 December 2026)

Claude/title-wake. No game run, no build, no code changed. Read from the title's code, the layer's code, the game logs
and the whole flight records of eleven runs of 15 s: `set1224-1224-1446`, `-1450`, `-1456`, `-1824`, `-1830`, `-1832`,
`-1826`, `-1828`, `-1833` and `cuts1224-1224-1452`, `-1454`.

**Verdict: nothing to build.** The title sleeps in a wait of ours (`VICTORY_FENCE_PARK`, on in the player's settings) and
is woken by the address it sleeps on. Nothing predicts 0.3 ms from a mend of that wake: the telling, the wake and the
title's own code up to its first write take 0.10 to 0.16 ms together in the fastest tenth of the frames (runs without the
card cuts) and 0.23 to 0.26 at p50 with the short landing. The rest of the stretch is the title's code by the order read.

## How the title waits (read; the park's calls seen)

The step that ends a frame waits for the end fence of the frame before. It first asks the fence for the value's address
(our `gpu_address`), then loops in its own code: read the value, the processor's monitor wait, **`Sleep(0)`**, read again.
`apps/victory/play-defaults.txt` sets `VICTORY_FENCE_PARK=1`: the loader puts a call of `fence_park::park` where that
`Sleep(0)` was. So the title's render thread:

- sleeps in `WaitOnAddress` on the value, with a cap of 1 ms (up to about 2 ms at the 1 ms timer the layer asks for, inferred);
- is woken by `fence::set`'s `WakeByAddressAll`, on the relay, right after the value is written. The other two places of
  ours that write a fence value (a list's bottom-of-pipe write, `VICTORY_FENCE_NOW`) wake too.

No poll of a timer's grain, no event and no third thread is in the wake. The park ran in all six runs where it was
counted (`fence_park.waits_asked` in the logs, 1446 to 1456, 1832, 1452, 1454): 1.7 to 6.2 calls a frame. How each call
ended is not in these logs (the hook's own line is filtered out).

`VICTORY_FENCE_PARK=0` gives the title's spin back. Measured on 2/12 ([findings.md](findings.md), "VICTORY_FENCE_PARK"):
0.22 CPU more, the frame within 0.3 ms, at a level of 20 ms (that page ends "kept off"; `play-defaults.txt` has turned it
on since).

After the wait, on the same thread and in this order: the frame counter moves, the title deletes what it had queued,
releases two rings of per-frame lists, and goes on into its next work. The next update begins on other threads.

## The times (seen; ms)

The marker is the end of the relay's merges ("ranges done with" and the texture copies behind it). The telling follows
it: at once with `VICTORY_LAND_SHORT`, after the release of the lists' tables (0.06 to 0.12 ms) without. The telling's
own span is not used: the recorder keeps no span under 5 us, and most tellings of the short landing are missing. The
title's render thread is the one that calls DirectStorage's Submit and faults on guarded memory; its first such fault
after the marker is the first sign of it (an upper bound of the wake, with the title's own code in it).

The executables: "afternoon" is d4349e958, "15:19" c6e79a0da, "short landing" dbfe0c7f5. Runs 1824 to 1833 were taken
in turn, with the screen watched from afar and a 3D editor of the PC's owner open.

| run | executable | card end to merges done, p50 / mean | to the render thread's first write, p10 / p50 | to the first task of the next update, p50 |
|---|---|---|---|---|
| 1826 | short landing | 0.34 / 0.37 | 0.11 / 0.23 | 1.43 |
| 1828 | short landing | 0.30 / 0.35 | 0.12 / 0.25 | 1.37 |
| 1833 | short landing | 0.35 / 0.38 | 0.13 / 0.26 | 1.47 |
| 1824 | 15:19 | 0.41 / 0.42 | 0.12 / 0.24 | 1.56 |
| 1830 | 15:19 | 0.39 / 0.38 | 0.15 / 0.28 | 1.47 |
| 1832 | 15:19 | 0.36 / 0.39 | 0.10 / 0.18 | 1.39 |
| 1446 | afternoon | 0.34 / 0.38 | 0.10 / 0.22 | 1.42 |
| 1450 | afternoon | 0.39 / 0.44 | 0.16 / 0.41 | 1.79 |
| 1456 | afternoon | 0.39 / 0.41 | 0.14 / 0.27 | 1.41 |
| 1452 | afternoon, card cuts on | 0.46 / 0.54 | 0.18 / 0.67 | 2.40 |
| 1454 | afternoon, card cuts on | 0.40 / 0.46 | 0.11 / 0.35 | 1.79 |

The means of the last two columns are higher (in some frames the first write or the update comes much later) and are not
a wake's cost.

- **No timer's grain.** The starts of the next update have no phase at 0.5, 1 or 15.6 ms in any of the six runs tried
  (1446 to 1456, 1832, 1452, 1454: strength 0.06 at most, chance reaches 0.07). Their distance from the telling is a
  broad hump with its peak near 1 ms.
- **The workers of the update wake together.** In the frames looked at one by one, five or six start within 10 us.
- **Threads in between.** Of ours: the present in the line and on the send thread, the relay's next landing, the list
  reset helper. **Jobs of the title's do run in the stretch**: two of about 0.1 ms each in about half the frames of 1832,
  and in 1446 and 1832 some job of the title's is running for 0.2 to 0.35 ms of it at p50 (1.2 to 1.45 at p90). Whether
  the update waits for them is not known.

## What is left between the card's end and the fence told (seen, runs 1826, 1828, 1833, with the short landing)

Mean 0.35 to 0.38 ms to the marker; the telling itself is mostly too short to be in the record.

| ms | what |
|---:|---|
| 0.10 to 0.11 | fetch of what shaders wrote, copy queue |
| 0.07 to 0.08 | the landing's own part of the copies in the card's memory |
| 0.06 to 0.08 | spread over the landing pool |
| 0.04 to 0.05 | merging |
| 0.03 to 0.04 | under no span of the relay: its wake and the gaps between steps |
| 0.03 to 0.04 | ranges done with, texture copies into title memory, last pool jobs |

The releases that `VICTORY_LAND_SHORT` moved after the telling are gone from the stretch (0.06 to 0.08 ms before the
telling in the three runs of the 15:19 executable, taken in turn with these; 0.008 at most now). What the title's CPU reads has to
be there before it is told; the console has one memory and pays none of this.

Telling the fence before our present's composite would save the composite's time on the card, and the composite reads
the title's image, which the title may write once it is told. Not proposed.

## Ours on the title's thread in the stretch

Its write faults on the journal's guard (our view record, a memory copy, the title's release of its lists): 3 a frame,
7 us each at p50, 0.026 ms a frame by the spans (mean, run 1832). Cheap. **Not measured:** the time of our code under its
other calls (views made, objects released): no span covers them.

## The step that could be handed on (not built)

The next update starts 1.4 to 1.5 ms (p50, short landing) after the merges are done, and in that time the title's render
thread does its own end of frame and the start of the next (the order read in its code; how the time splits between them
is not measured). The console runs the same code. To start the update at the telling, the title's handover from render to
update would have to move in front of that work, past the frame counter's step, which the update's buffers are chosen
by. Where the handover is was not found. The ceiling is under that time, and it belongs with the frames-in-flight work,
not with a wait of ours.

## The evening pages' figures

[findings-live-cuts](findings-live-cuts-2026-12-24.md) gives 1.3 to 2.1 ms for card end to fence told and 1.7 to 2.0 for
the title's wake. Their marker for the telling is not written down with its reader. Up to the marker above the first
part reads 0.30 to 0.46 at p50 (the release comes on top without the short landing); card end to the update's start reads
1.7 to 2.3 at p50 in ten runs and 3.0 in run 1452.

## Checks when the PC is free

1. Our share of the render thread's work outside its wait (one run, the diagnostics build `capture.sh` makes by default):
   `WHY="render thread between the end fence and the next update: 1.4 ms a frame, our share not measured"
   scripts/capture/capture.sh tailprof "VICTORY_PROFILE=<from>,<to>,0.5,D:/VIctory-data/lab/title-wake/tail.prof"`
   (Git Bash; from and to: seconds from the start of the game, inside the measured window). In the file, the thread
   whose stacks are mostly the park's wait: of its samples outside that wait, the share with a frame in `victory.exe`.
2. The table above for any run with names on:
   `python -I D:/VIctory-data/lab/title-wake/ext.py <run folder> <out.pkl>`, then
   `python -I D:/VIctory-data/lab/title-wake/chain.py <out.pkl>`.
