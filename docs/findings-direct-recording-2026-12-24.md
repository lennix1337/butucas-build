# One record for a run of like draws (claude/direct-recording, 24 December 2026)

No game run, no card, no build. Read: the title's bucket loop for mesh draws through the decompiler, the recorded street frame of 19/12
as host commands and descriptor heap, and the pages linked below. Marks: [code] read, [data] counted here, [bench] a figure of an
earlier bench, [inferred] arithmetic.

**Result: no title hook. Nothing is built.** A record made by the title's loop would tell the translator nothing its words do not
already say; what it would save by itself is writing and walking words, 0.4 to 1.7 thread ms. What the translator could share
between like draws needs no hook. At the bench's prices that is 2 to 6 thread ms a frame, under the 10 asked for; the game's unit
prices are not measured, so this half is "measure first", not "rejected".

## What the title knows at its draw loop [code]

For each entry of a bucket, at one level of detail, the loop:

- takes the entry's pass pipeline and compares it with the one set, by the pipeline record and then by each shader. Dirty bits are
  set only for what differs (and "send the clean tables again" at every change of pipeline);
- sets a few render-state values and puts them back, again only where they differ;
- binds the material, which writes the title's own context. Its resources are compared with the ones set; **its constant buffers
  are not**: each set marks its table slot dirty, and a dirty slot without a prebuilt table is allocated and filled anew;
- sets two views of the culling, in one of its two branches only when the object is another one;
- calls one function that sets two root words, flushes the dirty groups and records one draw or one indirect execution.

The flush sends only what is marked ([next-clean-slots](findings-next-clean-slots-2026-12-23.md)). "Same pipeline as before" is the
absence of a pipeline word. A hook that handed over a run would also have to do the title's flush itself: its dirty masks and its
table allocation and fill.

## Runs in the recorded frame [data]

A follower is a work command after one of the same kind and pipeline with no barrier, target, root signature, copy or other state
change between. The argument clamp's own commands are left out. A frame is half of the two recorded ones.

| A frame | all | graphics |
|---|---:|---:|
| draws, mesh dispatches, dispatches, indirect executions | 8,172 | 5,076 |
| followers | 4,759 (58 %) | 3,409 (67 %) |
| followers that set no table | 1,800 | 449 |
| followers that set only root constants | 700 | 192 |

34 % of the work commands stand alone and 24 % are in runs of 33 or more.

## A follower's "new table" is ours, not the title's [data, code]

2,960 of the 3,409 graphics followers set a descriptor table, and **every one sets only a one-view table of a title root SRV**: a raw
view from an address to the end of one of the large geometry blocks (the same block as the draw before for 2,329 of them). We make
it (`State::root_srv_table`): a root descriptor has no size, and a mesh shader reading past the copy reaches what lies after it.
`VICTORY_ROOT_SRV_DIRECT=1` goes back to root descriptors.

- In the frame, the host list sets 4,123 such tables for graphics draws, 3,695 of them a view new in its list: a dynamic slot, a map entry, a
  `CreateShaderResourceView` and its retirement each. [up-draw](findings-up-draw-2026-12-23.md) priced the title's root SRVs as
  hits (0.6 ms); they are mostly misses. In the game the function was 3.9 thread ms inclusive on 3/12, the copy's refresh
  included, on an older tree.
- So D3D12 does not stop a run from being one `ExecuteIndirect`: a record can carry root constants and root SRVs (not tables). What
  stops it: the bound of the root SRV; the argument clamp, which writes each draw's arguments alone and would have to write its
  constants and addresses beside them; and the card, which [gains nothing](tried.md) from merging (22/12: an isolated command costs
  8 to 50 ns).
- An exact form without a view a draw: one view of the whole block, the byte offset in a user-data word added by the shader. The
  translator does that for root UAVs only (`root_bias`). For SRVs every translation is made anew, and a read path left out draws
  wrong geometry. Saving: part of the 3.9, under the 10 asked for. **Not built.**

## What a run could save [bench, inferred]

Left to do once a run: comparing pipeline, root signature and heaps, finding the argument buffer (0.1 us), the counts, held
barriers and refresh notes (some 0.3 us, a row that holds more than them), the head of each stage (34 ns). Left for every draw:
its geometry view, its constants, its root views, the clamp of its arguments and its host command.

| Saved a follower | thread ms a frame | turning view (about 1.3 times the draws) |
|---|---:|---:|
| 0.5 us, the parts above | 2.4 | 3.1 |
| 1.0 us, everything an execution with nothing new pays but its clamp and its command | 4.8 | 6.2 |

These are warm bench prices, and the game's are higher ([up-draw](findings-up-draw-2026-12-23.md)). At a little over twice, the
second row would reach 10. It is a generous row (not all of it can be skipped), and no price here is the game's.

None of it needs a hook: the translator reads the words in order and can see the sameness itself. The hook alone removes the
writing and walking of words, 0.4 to 1.7 ms on the list threads and 0.15 to 0.3 on the recorders
([jobs-recorders](findings-jobs-recorders-2026-12-23.md), inferred there).

**The line's wait.** It stands 2.81 ms for lists in translation in the longest tenth of frames
([last-lists](findings-last-lists-2026-12-24.md)). Taken as proportional to the list threads' 90 to 102 ms, a cut of 2.4 to 6.2 ms
is 0.07 to 0.19 ms of that wait. Over all frames, at 0.05 to 0.095 ms of p95 a thread ms
([said-lists](findings-said-lists-2026-12-22.md), upper bounds of a model): 0.1 to 0.6 ms, the upper end only if every follower
saved all of the second row.

## Recording on the title's own threads

A PC game calls the API from its recorders. Here the call is our translation: 102 thread ms a frame over five recorders is some
20 ms more on each, in front of a 16.7 ms frame [inferred]. Before the words were written down, recording took 55 of 65 ms
(`list/thin.rs`, head).

## Why the native draw lost

It changed how a table reaches the shader, not who calls what ([num-lists](findings-num-lists-2026-12-23.md)):

- the card reads a number before each descriptor: +0.8 to +1.1 ms of card (replay), about +0.2 for graphics programs alone;
- the first form made its views anew in every list: +5.6 ms of list time (live);
- with views and constants kept, whole runs read +1.0 to +1.2 ms of mean frame, one run each, more than the card's price explains;
- the form for graphics alone saves 1 bench thread ms for +0.2 ms of card.

No statement of the title's found then removes the bulk of a table's cost ([said-lists](findings-said-lists-2026-12-22.md)).

## Not measured

- The game's price of the shared parts and of the root SRV tables. One stack sample of the list threads in the game
  (`VICTORY_PROFILE`, diagnostics build) gives both: `State::bind_inner` with `State::tables` taken apart, and
  `State::root_srv_table` with the refresh taken apart; [up-draw](findings-up-draw-2026-12-23.md) asks for the same.
- How often the material's constant buffers are set again with nothing changed, so the title makes an identical table and we resolve
  it again. The host list cannot show it (the constants are root views and are sent only when they change): 1,300 graphics followers
  a frame change none, a ceiling if their materials have constant buffers in tables. A counter in `State::tables` (the table equals
  the last one of its root parameter in the list) settles it. A compare in the title's setter would be the patch; not written,
  nothing says yet that it happens often.
- Runs in a turning view: the recorded frame stands still.

The counts: `python -B -I D:\VIctory-data\lab\direct-recording\runs.py` and `tables.py` beside it (outside Git).
