# The recorder keeps ray tracing (claude/record-rays, 23 December 2026)

Until now the recorder dropped the builds and nulled the views of structures, so the replay ran the street frame without
rays, and the 2.1 ms they cost live had no detail. A frame recorded with rays on now replays with them
([replay.md](replay.md) "Ray tracing"). No game run and no new recording of the title: it is built, and checked on a
constructed scene only.

## What the recorder left out, and what it keeps now

| What | Before | Now |
|---|---|---|
| Build and copy calls | counted as "not recorded" | commands of the capture, addresses by buffer and offset |
| Structures standing at the frame's start | their buffers copied as bytes (not allowed for this state) | D3D12 serialized form, deserialized before each loop, bottom levels first |
| Views of structures | null | by buffer and offset |
| Card addresses in upload memory (the instance pass's table and marks) | as recorded | named by the layer, rewritten by the replay |
| Tracing programs, the layer's input passes, scratch, post-build sizes | kept already | the same; the input passes have names now |

Two card addresses of a structure the title allocated are also its title name. So title memory keeps the recorded
address, the table keeps it as its key, and only the table's value is rewritten.

The capture's format did not change: `rays.bin` and `structures.bin` are files of their own, and a capture without them
opens as before.

## Checked

`tests/replay_rays.rs`: bottom levels built before the frame (one of them updatable), a compaction and an update in the
frame, a top level standing at the start and one built in it from the layer's own instance pass, traced through a root
view and through a view in a heap; after the capture the originals are built over with other triangles.

- The replay's written bytes are the frame's, under the debug layer, with the recorder in both modes (copies and
  `VICTORY_RECORD_STREAM=1`).
- With the rewriting of addresses switched off, the second trace of the replay hits nothing (seen): the check can fail.
- `tests/replay.rs` passes with the debug layer when its window is left out: this shell cannot make a swap chain.

## What refuses a capture, and what is only said

- Refused: a build the recorder cannot keep, a build on a queue other than the drawing one (`VICTORY_ASYNC_COMPUTE`, off
  by default), a structure standing where no structure buffer was seen made, a structure buffer the replay cannot make,
  a top level that a view names, that the frame does not build again and that lacks a bottom level.
- Said: standing top levels with gone bottom levels that the frame builds again or that no view names (nothing can trace
  the latter); a view of a structure in no known buffer (null in the capture).
- A view in a heap that nothing rewrote can name an old top level: the replay would then refuse a capture that is whole.
  The refusal is the replay's, so the capture stays and the rule can be looked at again (inferred, not seen).
- `notes.txt` counts the top and bottom levels that stood at the frame's start. At the first real recording hold the sum
  against the layer's "structures alive", and have the written bytes and the picture equal before using any time: no
  check runs the layer's own three notes of what it built (`rt/record.rs`, `rt/calls.rs`, `rt/pool.rs`), which need a
  title's builds; they are read in the code only.

**Only a real recording can show:** that the title's some 1,300 to 1,700 structures serialize and deserialize; that the
set the recorder keeps holds all that the frame traces (the written bytes and the picture equal); that the driver takes
the builds as recorded; the card memory of the replay (the structure buffers are committed whole: 500 MB of arena where
25 MB are mapped live, in a run of 19/12); the time the capture stands the title.

## What is known of the 2.1 ms

- **The figure:** two different live runs of 19/12, rays on less rays off, +2.1 ms of card, good to about 1 ms
  ([live-gap](findings-live-gap-2026-12-22.md)).
- **Traces:** a timing run of 13/12 (diagnostics, Series X, DLSS Performance) reads 1.0 ms a frame in the programs that
  walk structures, of the 13 listed ones. The trace of the visibility buffer alone is 0.64 of it, in 3 dispatches. Read
  from the log; another day and another view than the 2.1, so the two are not to be subtracted with any precision.
- **Builds and the layer's passes:** not measured. No log times them.
- **How much is built,** a frame, from the counters of two diagnostics runs of 19/12 (seen):

| | |
|---|---|
| top levels built (whole, not updated: the counter is of builds of top levels) | 5 |
| instances in one (from the run of 23/12: 6.15 million in 3,080 builds) | some 2,000 |
| bottom levels updated | 9 to 12 |
| bottom levels built | 2 to 4 |
| streamed structures rebuilt ("rehydrates") | 2 to 4.6, of them about 1 where one stands already |
| compaction copies | 1 to 2 |
| packed index buffers decoded | 53 to 91 |
| quantised geometries decoded (their vertices) | 6 to 11 (7,000 to 22,000) |
| structures alive (their size) | 1,310 to 1,430 (139 to 153 MB) |

- **Rebuilt with nothing changed:** read in the code, one case. The title rehydrates a streamed blob again while a
  structure stands at its address (1.09 a frame), and the layer builds it anew; `rt/record.rs` says the console writes
  the same bytes there. That the geometry is the same was not checked. Whether an update's vertices are unchanged, or a
  top level's instances, is not known from any counter.

## What to measure first when the recording exists

1. `victory replay <capture> --timing detailed`: the split into `ray tracing builds`, `updates`, `top levels`,
   `structure copies`, the `host ray tracing: ..` passes and the tracing dispatches. This alone says whether the rest
   of the 2.1 is builds.
2. Which of the 5 top levels a program of the frame traces (`--flow`). One that is built and not traced in its frame is
   the first cut to look at (inferred: nothing says there is one).
3. The trace of the visibility buffer: it is the largest named piece.
4. An update or a rebuild left out (`VICTORY_REPLAY_X=omit=<file>`) with every written texture equal was work for
   nothing in that frame.

By the counts alone the builds are small work (some 10,000 instances and a few thousand leaves a frame); that is an
inference, and the recording settles it.
