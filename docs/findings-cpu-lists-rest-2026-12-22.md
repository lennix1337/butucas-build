# The list threads' other half (claude/cpu-lists-rest, no game run)

What a list thread does besides `State::tables`: walking the words, root arguments, pipelines, barriers, indirect
executions, the driver's time in recording, reset and close. All times here are from a bench. Nothing was run in the
title.

## How it was measured

- `list::thin::list_bench` (ignored; `LISTBENCH_TEST=lists python scripts/lab/listbench.py <test exe>`): 208 lists
  and 8,736 draws and dispatches a frame, recorded as words and translated by the list threads on the card, then looked
  at again and given back. The frame's total is the threads' own cycles. `LISTBENCH_CALLS=1` counts every host command
  (`list_bench/calls.rs`). `examples/list_call_bench.rs` prices them one by one.
- Stack samples of the six list threads of the bench (700 a second, 20 s).
- The test executable now allocates with mimalloc, as the player does. On the system heap it priced every allocation
  too high.

What the bench does not have, against the game:

| | bench | game |
|---|---|---|
| indirect executions clamped | all 5,152 (its argument copies are not on the card) | 5,380 of 10,795 (recorded frame of 22/12) |
| clamp passes a frame | 1,077 | 197 (same frame) |
| root views the title sets | none | yes (`root_srv_table` was 4.2 % on 3/12) |
| descriptor tables | few and small (`tables_bench` is their bench) | 65 % of list samples on 3/12 |
| buffers, heaps | few | thousands of buffers |

## Where it goes (bench, the tree after the first round of cuts, 17.2 thread ms a frame, six threads)

| What, with all under it | Share | ms | A frame | Each |
|---|---|---|---|---|
| indirect execution: bindings (`bind`) | 29.3 % | 5.05 | 5,152 | 0.98 us |
| indirect execution: the argument clamp (`batched`) | 14.8 % | 2.55 | 5,152, in 1,077 passes | 0.49 us |
| indirect execution: ExecuteIndirect | 4.5 % | 0.78 | 5,152 | 0.15 us |
| indirect execution: the argument buffer's look-up | 2.9 % | 0.50 | 5,152 | 0.10 us |
| indirect execution: the rest (counts, held barriers, refresh notes, pipeline) | 9.8 % | 1.69 | 5,152 | 0.33 us |
| direct dispatch, bindings included | 17.8 % | 3.07 | 2,957 | 1.04 us |
| direct draws, bindings included | 4.8 % | 0.83 | 627 | 1.3 us |
| first command of a list (allocator taken, list reset) | 3.6 % | 0.62 | 208 | 3.0 us |
| close of a list | 4.6 % | 0.79 | 208 | 3.8 us |
| copies, barriers, words looked at again, the rest | 7.9 % | 1.36 | | |

Inside those rows (they overlap them): card fills 5.7 % (2,740 copies, 0.36 us each), `shadow::lookup` 7.7 %,
`memory::ready` 4.4 %, `bind_pipeline` 2.5 % (4,470 pipelines set).

**The clamp path in the game.** A pass costs about 1.3 us on a list thread and a clamped record about 0.07 us. With
the recorded frame's 197 passes and 5,380 clamped records that is about 0.6 ms a frame, not the 2.6 ms of the bench.

**Against the census of 3/12** (the newest stack sample of the game's list threads; the flight records hold spans and
stalls, no census): `shadow::lookup` 6.6 to 7.2 % there and 7.7 % here; `close_bookkeeping` 4.0 % and 2.4 %;
`indirect_arguments` 3.5 % and 17 % (the bench's passes); `root_srv_table` 4.2 % and none here.

## The host calls

Counted in the bench, a frame: 26,200 root SRVs, 12,500 root constants, 5,152 ExecuteIndirect, 4,470
SetPipelineState, 4,191 ResourceBarrier, 4,034 Dispatch (1,077 of them the clamp's), 3,400 root UAVs, 2,740
CopyBufferRegion, 2,121 compute root signatures, 990 draws and index buffers, 264 each of Close and Reset.

| Call | ns (one thread / six) |
|---|---|
| SetPipelineState, the same / one of 512 | 27 / 25, 121 / 126 |
| root constants x4, root view, descriptor table | 16 / 18, 11 to 14, 17 |
| ExecuteIndirect of one dispatch / draw record | 17 / 18, 56 / 58 |
| Dispatch, DrawInstanced | 2 to 3, 10 |
| ResourceBarrier, one UAV / two transitions | 82 / 120, 278 |
| CopyBufferRegion of 64 bytes | 244 / 336 |
| reset of an allocator and a list | 1,400 to 1,600 |
| Close, empty / with draws | 550, 1,100 to 1,400 |

Count times price is 3.3 to 4.2 ms (the root signatures and a few rare calls are not priced). The driver holds 39 % of
the running samples, about 6.8 ms. **2.6 to 3.5 ms of driver time is not explained by the calls' hot price.** That it
is cold memory of the driver's own and waits for its command memory to drain is an inference.

## Cuts

None changes a host call, its order or a byte.

| Cut | What it was | Where |
|---|---|---|
| round 1: counters in per-thread lines; the heap table read through the sharded lock; one lock a quiet memory call; readiness lists on the stack; flags read before written; the pipeline's last use from the system tick; the title's argument buffer lent; no run kept for a joining that is off; `VICTORY_EARLY_QUICK` on | shared words written by six threads at every draw | `list.rs`, `memory.rs`, `indirect/`, `draw/`, `host/`, `pipeline/make.rs` |
| the clamp's scratch buffer lent | AddRef and Release at every clamped execution, 4.9 % of samples | `draw/indirect.rs` |
| a counter's line has one writer: load and store | a locked add at every execution, 2.5 % | `sharded.rs` |
| the marks question asked once | the shader crate's recording of questions looked at several times a stage, 2.1 % | `marks.rs` |
| `VICTORY_DEFERRED_REUSE=1` in the player's switches | a list's sets grown anew each recording, 1.7 % | `play-defaults.txt` |

## Measured

| What | Result |
|---|---|
| round 1 alone, player's allocator (24 alternating pairs, the review's run) | 0.94 ms median lower, 23 of 24. The 1.4 ms first written was with the system heap |
| round 2 without the set reuse, 1 list thread (30 alternating triples) | median frame -2.2 ms (29 of 30), best frame -1.3 ms (25 of 30), of 14 to 22 ms |
| round 2 without the set reuse, 3 and 6 list threads | -0.8 ms (18 of 23), -1.0 ms (11 of 14) |
| **both rounds against the tree before them**, 1 list thread (30 pairs run at once) | median frame -2.2 ms (25 of 30), best frame -1.9 ms (26 of 30), of 14 to 21 ms |
| **both rounds against the tree before them**, 6 list threads (20 alternating pairs) | median frame -3.5 ms (17 of 20), best frame -2.3 ms (16 of 20), of 17 to 23 ms |

The PC was shared with other builds: one run against another moves by 2 ms and more. Only paired runs say anything.
**Take about 2 thread ms a frame for both rounds** (the best frames, the least disturbed). The game has more buffers,
cold memory and a fifth of the bench's clamp passes; its figure is not known.

A locked instruction's cost moves. With the AddRef gone and no counter change the lock share of the samples rose from
6 % to 10 %: the next locked instruction waits for what the removed one waited for. Read the total, not the function
that lost a line.

## Looked at and not built

| What | Why not |
|---|---|
| keep a whole binding for a slot the title did not touch | the title sends only what changed: of 7,383 indirect executions in a frame of 19/12, 0 had the pipeline and the bindings of the one before (`indirect executions per frame` line) |
| a hook that says an argument record is never shader-written | the title's argument buffer `[0x1475df108]` is one placed buffer over the CPU-written rings and the data shaders write (0x141e86440); in the logs every clamped record is in a copy declared shader-written. The clamp is about 0.6 ms of list time in all |
| a call the title repeats | its indirect wrapper (`0x14248d500`) merges the dirty bits, runs a flush (`0x140032130`, `0x140032520`) for what is set, and calls ExecuteIndirect once, one record, no count buffer |
| no `Weak::upgrade` for a remembered loose window (`shadow/loose.rs`), 3 % | the look-up hands out an `Arc`; a thread's cache would have to hold buffers alive or every caller would borrow. Not a local change |
| keep the lease of a reloadable pipeline between draws (`Made::get`), about 1 % | 46 % of the work follows a pipeline change; the lease is what keeps an idle release off |

## What is left

- `bind`, about half of the list threads' time outside the tables, has no single large part.
- `shadow::lookup`: an exact table from 64 KiB cell to the buffers that cover it (model 2 to 3 ms in the game, not
  measured).
- The driver's time that the calls' price does not explain.
