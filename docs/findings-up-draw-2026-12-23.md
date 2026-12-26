# What a draw pays when the title said nothing new (claude/up-draw, 23/12, no game run)

The question: what does a list thread do again at every draw and indirect execution for slots that did not change, and is
there an exact skip worth 2 thread ms or more at the game's counts? **Measure first: not shown.** A whole binding can never be
kept (counted). The parts that can be skipped one by one add to about 0.9 ms at the bench's hot prices; their price in the
game is not measured. No skip is built.

The scripts and the sample files behind every table here: `D:/VIctory-data/lab/draw-split/`.

## What arrives between two draws (counted: the recorded frame of 19/12, two title frames, host commands)

16,343 draws and dispatches, the argument clamp's left out. The host list holds only values that changed: a word the title
sent again with the same value is not in it.

| Root arguments changed since the draw before | 0 | 1 | 2 | 3 | 4 | 5 or more |
|---|---:|---:|---:|---:|---:|---:|
| Share of draws and dispatches | 1 % | 13 % | 21 % | 14 % | 13 % | 38 % |

| Kind | Calls, median (p90) | Draws with none |
|---|---|---:|
| root constants (the user data words) | 1 (2) | 1 % |
| descriptor tables, root SRV tables among them | 1 (1) | 36 % |
| root SRVs | 1 (5) | 33 % |
| root UAVs | 0 (0) | 93 % |
| a pipeline | 0 (1) | 61 % |

No draw of the frame had neither a new root argument nor a new pipeline. So the words built for a draw are new at almost
every draw, and nothing that covers a whole draw can be skipped.

## The game's counts (counted: the same listing against the translator's interfaces of its programs)

A title frame: 10,100 stages (12 % of the pipelines' stages have no interface file, so a floor), 21,900 constant buffers
of a table (`table_cbvs`), 4,200 root SRVs of the title's, **no root UAV and no root constant buffer of the title's**,
4,500 stride tables, and **17 stages that read title memory by address**. The game's logs of 19/12 agree on the last:
7 dispatches and 5 to 10 quiet calls a frame.

## The split (measured: the list bench, `LISTBENCH_STILL=1`, mimalloc, stack samples of its six list threads)

The bench runs the player's switches but for four (`scripts/lab/listbench.py`); among them `VICTORY_NATIVE_R2` is 1 there
and 2 with the wide layout in the game. The runs
here had the root-word memo on, as the player's defaults then did.

A still title costs 14.1 and 12.9 thread ms a frame against 24.3 and 23.9 (two alternating pairs). The bench has about
25,300 `table_cbvs` and 12,700 stages a frame (computed from its mix); the milliseconds below are of the sampled run, 13.8.
`bind_inner` is 36 % of the running samples in the still case, 42 % otherwise (two sampled runs, within 0.4 points).

| Stage of `bind_inner`, still case | share | bench ms | each | game a frame | game ms, if every one were skipped |
|---|---:|---:|---:|---:|---:|
| `memory_ready` | 10.1 % | 1.4 | 110 ns | 17 | 0.00 |
| `table_cbvs`, 28 % of it once a list (below) | 8.3 % | 1.1 | 32 ns without that | 21,900 | 0.7 |
| user data words | 5.2 % | 0.7 | 57 ns | 10,100 | 0.6 |
| per-stage head (ray tracing, marks) | 3.1 % | 0.4 | 34 ns | 10,100 | 0.3 |
| the title's root SRVs (probe below) | | | 130 to 150 ns | 4,200 | 0.6 |
| `State::tables` (not this front's) | 2.3 % | 0.3 | | | |
| pipeline, heaps, textures, UAVs of ours, the rest | 6 % | 0.8 | | | |

Outside `bind_inner`: the argument clamp's batch 12 %, the look-up of a buffer's copy (argument, vertex and index
buffers) 5 %,
under the bar already (`docs/tried.md`, `shadow::lookup`).

95 of the 341 samples of the `table_cbvs` stage are the allocator taken and begun, which a list pays once and not for
each constant buffer. The price of one evaluation is the rest.

The running samples outside `bind_inner`, two thirds of the still case (`rest-split.py`, the same sampled run):

| Outside `bind_inner` | share of all running |
|---|---:|
| indirect execution: ExecuteIndirect, counts, held barriers, refresh notes, pipeline | 13.6 % |
| the argument clamp's batch | 12.1 % |
| close of a list | 9.2 % |
| first command of a list (allocator begun, list reset) | 8.6 % |
| direct dispatch, the call included | 5.3 % |
| look-up of a buffer's copy | 4.8 % |
| refresh | 3.6 % |
| draws, walking the words, the rest | 7.0 % |

These rows are not split further here. What each holds and its price in the game: [the rest of a
list](findings-cpu-lists-rest-2026-12-22.md) (the clamp's passes are five times fewer in the game than in the bench).

The bench has no root views of the title's, so they were priced with a probe not kept in the tree: one root SRV of the
title's per compute and vertex stage in place of the memory views, set once a list, so every draw is a hit. The stage of
the root views went from 1.5 % to 9.3 and 10.1 % of the running samples (two runs, 13.7 ms a frame).

**The bench's `memory_ready` is not the game's.** Every stage of the bench reads title memory by address; 17 a frame do
in the game. Its 1.4 ms is the largest stage here and nothing there.

## Price of an exact skip in the game (model: the counts above times bench costs)

- User data words: not skippable. Root constants changed at 99 % of draws.
- `table_cbvs` unchanged: about 10,000 a frame at most (inferred: 21,900 evaluations, some 11,000 recorded calls), 0.3 ms.
  The record is read for the second look in any case.
- The title's root SRVs: at most 4,200 hits, 0.6 ms. `VICTORY_ROOT_SRV_FAST`, the small form of it, was already refused.
- **Together about 0.9 ms at hot prices**, before the cost of knowing what may be skipped (a title copy or a barrier makes
  a refresh necessary again). The counts are upper bounds; the unit prices are not: the bench runs with a warm cache and
  the game does not. Game prices 2.2 times the bench's would reach the 2 ms bar.

## What the game has said, on older trees (measured then, not on this one)

- Profile of 3/12 (`uswide-1203-1334`, [findings.md](findings.md)): `root_srv_table` 4.2 % inclusive of the list threads,
  **3.9 ms a frame**, against the 0.6 ms modelled above for its hits. The 3.9 holds misses and refresh uploads too, and
  the tree has changed since: it does not show a 2 ms skip, and it does not allow ruling one out.
- Profile of 4/12 (`spinpf2-1204`, [design](design-list-translation.md)): `bind_inner` 73.6 ms inclusive, of it
  `State::tables` 50.4: some 23 ms of binding outside the tables, where the bench has little.

**What settles it:** one stack sample of the list threads in the game, on the present tree, reading self and inclusive
time of `State::bind_inner` and `root_srv_table` (`State::tables` taken apart). Before that no skip is worth writing.

## What this leaves

- `VICTORY_ROOT_WORD_PAYLOADS` is taken out of the player's defaults: its memo was looked up and filled at 1,490 stages a
  frame and hit 1.3, 6 at most (counted: 9,102 windows of its line in the game logs kept in
  `D:/VIctory-data/profile`). The words written are the same without it. Model: about 0.1 ms of list time.
- A dirty mask of our own was not built or timed: it waits for the sample above.
- The largest block of list time stays `State::tables` (another front).
