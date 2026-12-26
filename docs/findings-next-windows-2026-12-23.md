# Views of a draw's constants without looking anything up (23 December 2026)

**Not merged (23/12):** `claude/cpu-tables` built the same cut (`descriptor/host/window.rs`), which is in the set. The page stays for its bench.

No game run, no card time. RTX 4070 SUPER, Ryzen 9800X3D. Times are the bench on the real `State::tables`
(`scripts/lab/listbench.py`, the player's switches, mimalloc), other builds running beside it.

## What it is

In the recorded street frame 82,600 records go into 10,600 tables. 38,200 of the 68,900 buffer records, and 9,246 of the
9,450 new views, point into the one R2 buffer that lives on the card (counts given to this task, not counted again). The
title copies a draw's constants to fresh bytes and places a view over them. Its host descriptor depends on the record
alone (shape and address). The long path still did for each: find the view in the thread's map, build it (copy lookup,
driver call, keep the resource), write it, ask whether it is up to date (a second copy lookup that ends in "nothing to
do").

`VICTORY_R2_VIEWS` (on for the player; `descriptor/host/r2_views.rs`): a range check on the record's own words; the
descriptor from a thread's 4,096 last made, or made now on the R2 buffer by the same code the long path uses
(`buffer_srv_on`); a copy, batched like the others. No copy lookup, no map, no readiness, no hold. Off the list: typed
or structured views off their elements (they need a copy of their own), unordered declarations, hosts with raw twins,
and tables that are not made afresh (the title's slots).

The same picture by construction: same code, same buffer, same offset (the bench asserts that the offset in the buffer
is the copy's). Not checked on the card or in the game.

## Different from what was dropped on 30/11

The descriptor cache shared by all threads (list -0.5 ms, frame 0.0) and "constant buffers not looked up among the
list's views" (0.0) added or moved a look. This one has none left for these records: it takes out the copy lookup and the
readiness check too, which needed R2 in the card's memory (later than 30/11).

## Measured

The bench now places the share `LISTBENCH_R2` of its buffer views in the card's memory, each named by four records close
by (before, none lay there). `LISTBENCH_ARMS=1` runs one ring of frames off and one on in the same process; the figure is
the median of the pairs. Six threads, 100 pairs a run, three runs each. Thread ms of one bench frame (29 to 39 by the
machine's load):

| tables made afresh, views in R2 | on less off, three runs |
|---|---|
| 73 of 100, 55 of 100 | -1.4, -1.3, -1.6 |
| 90 of 100 (as the game), 55 of 100 | -2.8, -2.7, -2.3 |
| 90 of 100, 92 of 100 (as many records as the frame's 38,200) | -3.9, -4.8, -5.1 |

That is 7 to 15 % of the bench. Of the game's 55 thread ms: **4 to 8 ms (inferred, not measured in a game)**.

Tried and taken out: the same without the kept descriptors (the driver asked for every record): 0.0 to -1.7 ms, against
-1.2 to -4.7 with them, the same process and mixes. A descriptor made into the shader's heap cannot be copied from, so
each repeat was made again.

## The 53 % of records that repeat

For R2 records the small memory is the above: find, write and check become one compare and one batched copy. For the
others the memory exists (`ListViews`, `ReadyViews`); a front cache for it was not built (the cost of a look is the cold
line, and carrying views measured nothing, [findings-cpu-tables-2026-12-22.md](findings-cpu-tables-2026-12-22.md) on
`claude/cpu-tables`).

## The book-keeping, by function

Stack samples of the bench's six list threads (`tools/ustack-bench`, 900 Hz, 20 s, switch off, 73 of 100 afresh), share
of `State::tables`; ms are that share of 55 (inferred):

| part | share | ms |
|---|---:|---:|
| `emit_direct_tables` (tables kept in place; its mirror, lock and views) | 31 % | 17 |
| `emit_fresh_group`: `make_listed_with_view` | 31 % | 17 |
| `emit_fresh_group`: `readable`, `readable_now` | 20 % | 11 |
| `emit_fresh_group`: its own loop, key hash, `fresh_tables`, `tested` | 12 % | 6.4 |
| `dynamic_waiting` (slot taking) | 1.7 % | 0.9 |
| `flush_copies` | 1.6 % | 0.9 |
| `note_listed` | 1.1 % | 0.6 |
| `classify_table_groups` | 0.8 % | 0.4 |
| ring proof (`direct_ring_proof`) | under 0.7 % | |

The bench's direct share is larger than the game's (about 1,100 tables of 11,800 there).

**What the title's flush makes unnecessary** (code, the note on its table fillers): it allocates a table only when a root
slot changed and never writes a made table again. So a table could be named by address and allocation serial (the ring's
allocation is hooked) with no hash of its records: about 1 % of the samples. The records must still be read to fill the
table, and the second look at submission goes only if the ring's slab cannot be given back first; on the bench that was
put at 0.9 thread ms (`claude/said-lists`). Not built.

## Verdict

Built and on: 4 to 8 thread ms (bench, inferred for the game). **The goal of 25 from 55 is not reached and no path of
this form reaches it**: it leaves textures, unordered views, the views into title memory, and the tables kept in place.
What takes out more is the form of [shape-cpu](findings-shape-cpu-2026-12-22.md) (the card reads the title's records),
which costs card time today.
