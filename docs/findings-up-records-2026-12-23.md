# Records said by the title, on top of the eight processor fronts (23 December 2026)

No game run. `VICTORY_PORT_DESCRIPTORS` stays off. RTX 4070 SUPER, Ryzen 9800X3D, two other builds allowed beside the bench.

## Added to renderer port 2 (all of it only works with the switch on)

- Marks are taken eight slots to one locked exchange; a copy or a fill marks eight to one locked operation.
- The title's imported `memset` marks, beside `memcpy` and `memmove`.
- What the landing of card writes puts into the heap marks (`land.rs`, `port_descriptors::landed`), and so does what lazy
  landing puts there at a touch (`lazy.rs`, on by default); the port line counts both. With the switch off it is one load a
  changed 4 KiB page or landed piece. Not covered: the path behind `VICTORY_LAND=0`. Both counts will likely read 0: the heap
  is in the title's CPU-written ring region, where an earlier census saw no shader write in about 5,000 frames.
- A mark of our own calls (mirrored views and descriptor copies) is a plain byte store, as the title's stubs make it.
- The `heap-sync` line is printed with the switch on when no page was looked at.

## The writer list is not known to be complete

The sweep of the title's code for writers of a record saw only:

1. vector load and store pairs: a record copied as four 8-byte moves was never a candidate;
2. through base registers other than the stack and frame pointers;
3. in runs of exactly 32 bytes: an unrolled copy of several records, or `rep movs`, was never a candidate.

So the fallback stays as it was (an unmarked view record latches the look at every page), and only a run says it.

## Bench

`descriptor::sync_bench` (the real `sync_heaps` and records pool, the player's switches, mimalloc, frames advancing so the
fallback runs), 330 changed pages, 96,000 records written and 24,000 new a frame, marking timed (without the trampoline of the
title's stores). Thread ms, mean (lowest to highest), two series of six alternating pairs, 900 rounds a run:

| a frame | series | off | on | gain a frame, mean (pairs) |
|---|---|---:|---:|---:|
| 15 rounds of 22 pages | 1 | 2.05 (1.59 to 2.55) | 1.82 (1.44 to 2.26) | 0.23 (-0.04 to 0.58) |
| | 2 | 1.79 (1.56 to 1.99) | 1.63 (1.44 to 1.81) | 0.16 (-0.13 to 0.49) |
| 8 rounds of 41 pages | 1 | 1.49 (1.38 to 1.71) | 1.28 (1.14 to 1.56) | 0.22 (0.04 to 0.45) |
| | 2 | 1.44 (1.27 to 1.86) | 1.34 (1.05 to 1.74) | 0.10 (-0.23 to 0.33) |

A round: 0.12 to 0.19 ms off, 0.11 to 0.17 on.

**The gain depends on the load of the PC.** A second person ran the same bench executable (6 off/on pairs a series, 900
rounds, 15 rounds of 22 pages): a calmer series gave 2.10 off and 1.89 on (gain 0.21, pairs 0.08 to 0.35); a series under
other builds gave 4.04 off and 3.17 on (**gain 0.87**, pairs 0.40 to 1.22, positive in 6 of 6); without the player's
switches 0.12 (pairs -0.20 to 0.48). So 0.1 to 0.2 thread ms a frame on a calm PC, about 0.9 in one loaded series. Load was
not controlled, and the game keeps the processor busy: only a game run decides.

The bench is kinder than the game: it marks on the thread that takes the marks, so no cache line moves between cores; it
writes records in runs of eight, the best case for taking by words; and it leaves out the trampoline of the title's stores.

In the first four series, asking the watch goes (0.04 to 0.05 ms a round); reading and comparing does not get cheaper (0.06 to 0.10 both ways); taking
costs 0.02 to 0.03 ms a round, marking under 0.01. No view record was missed. The bench's writer is not the title's.
(Under load the second runner saw reading and comparing fall too, about 0.13 to 0.11 ms a round.)

The 0.4 to 1.3 ms of [the earlier page](findings-next-said-records-2026-12-23.md) was against a records pool that forked every
round, and multiplied a 20-page round by 7 to 9 rounds where 330 pages a frame make 15.

## Model for the game (inferred, not proven)

The split of 19/12, wall of a frame's rounds: 1.77 ms asking, 1.17 reading and comparing. The game pays for asking some
twice what the bench does a round. Less the fallback's asking (one frame in 8, at most 0.2) and its 16 pages (0.06), the
taking (0.3) and the title's marks (0.1 to 0.2): **about 0.9 to 1.1 thread ms a frame**, if the asking is all processor time and no
refresh that reads the same blocks pays it instead. Comparing fewer slots could add to it; only the loaded series shows a
sign of that. The model also assumes that the fallback finds no miss. The 1.2 to 2.0 ms of the earlier model is withdrawn.

## What a run has to show

The one live run with the switch on (05/12, [tried.md](tried.md)) found **one** changed view record that no mark had named.
Its writer is not known: the last write fault on its block was in a runtime DLL, which names no writer of that slot. It may
have been a race (the fallback reading between a store and its mark), and the fallback now waits two frames before it calls a
miss; no run has shown that this was the cause. One confirmed miss makes the fallback look at every changed page every frame
for the rest of the run, and the gain is then gone. If the miss appears again, the next step is to find that writer.

`VICTORY_PORT_DESCRIPTORS=1` with `_EVERY=1` and `_CHECK=100000`: `0 view records missed` in the port line. Then, without
those two, the thread ms of `victory-heap-sync` and `victory-records` against the switch off.
