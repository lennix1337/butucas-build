# Mesh work in a compute pass, with the executions kept indirect: the place and the overlap (23/12, claude/geo-place)

Replay only, frame `rec\r1219b\capture-1` (two title frames), RTX 4070 SUPER, 14 mesh programs, 24 pipelines, 1,968 draws
a capture (draws of no group included). Arms only; nothing of the layer is changed. Times are ms of card a title frame,
against the player's form in the same process.

## Result

| arm | exact | against the player's form |
|---|---|---:|
| a group takes its place by itself; the mesh program keeps its body for a group with none; clamps in front; tight | yes | **-1.25, -1.35** (-1.58 on a busy machine) |
| the same, 32 KiB a group | yes | -1.18, -1.21 (-1.46) |
| a small dispatch a draw makes the place; a second indirect draw as fallback; clamps in front; tight | yes | -0.95, -0.99, -0.98 |
| the same, 32 KiB a group | yes | -0.92, -0.86, -0.86 |

The best is 21.1 to 19.85 ms. It is still over 16.67.

## The place (measured, three processes; no root argument is set by the card anywhere)

Every dispatch is `ExecuteIndirect` of the plain dispatch signature over the draw's own argument record, and the mesh draw
is the title's execution as it was. The processor knows the number of the draw in its block, so the draw's row is a root
view at an address the processor computes.

| form (no clamps moved, 32 KiB) | against the player's | exact |
|---|---:|---|
| a group adds to a counter, writes its place in the draw's row, the mesh group reads it | -0.93 to -0.99 | no: full buffer |
| the same, the mesh program keeps its body and runs it where the group has no place | -0.91 to -0.95 | **yes, group by group** |
| one dispatch a draw reads the record, adds to the counter, writes the draw's place | -0.80 to -0.82 | no: full buffer |
| the same, and it writes two argument records; the draw is recorded twice, thin and as it was | -0.63 to -0.68 | yes, draw by draw |

- **The kept body costs nothing** on the path that does not take it. So the fallback needs no second draw, no pipeline
  switch and no dispatch in front. A second indirect draw with two pipeline switches costs 0.15 ms.
- A fixed place a draw was rejected by counting the recorded arguments, not built: group counts reach 1,531, and rows of
  256 leave 10,923 of 76,550 groups outside.
- Exactness was checked with the buffer made too small (32 KiB and 8 MiB for the second-draw form, 8 MiB, 256 groups a
  block, for the kept body): every written texture is the player's, within what the player's form varies by itself.
- Indirect against direct executions: not resolved. The direct runs (`VICTORY_REPLAY_DIRECT`) were on a busy machine and
  their differences (-1.11, -1.37, -0.90 for the kept body) lie around the indirect ones.

**Traps.** Every lane of a group runs an atomic addition: only one may add the group's bytes, and all take its answer
(`WaveReadLaneFirst`), or the group writes in 32 places. The replay makes pipelines again for every set: a helper made
once is missing from the second set, the dispatch runs another program and the card hangs.

## The overlap

- A run's dispatches read that run's clamped records, so they can start no earlier than its own clamp. Between the clamp
  and the draws there is only a barrier.
- Runs with nothing but argument clamps between them can share one block: the later clamps go in front, the wait for shader
  writes stays where it was. 30 clamps move, 40 blocks become 24. **0.24 ms** (bat: 0.25, 0.22, 0.25 in the same processes).
- Runs with a culling chain between them were not moved: that moves the title's own dispatches.
- The compute work costs +1.9 to +2.4 ms of compute passes and takes 3.0 to 3.2 ms off the graphics. What is not hidden
  today is therefore at most about 1.9 ms more.

## The layout

Outputs take 5,632 to 29,184 bytes a group (16,394 on average over this frame's groups), with a triangle's three indices
in one dword (8 bits each; 16 bits were not built, they take more). Against 32 KiB a group: about 0.1 ms. Largest block of this
frame: 3,850 groups, 97 MiB tight, 120 MiB at 32 KiB. The arm keeps 200 MiB and 32 MiB of rows; a real one can keep less,
since a full buffer is exact.

## What a real one needs

1. Translator: the compute form, and the mesh form that reads or runs the body (`Shader::lab_form`, forms `cs-atom`,
   `both-atom`). The programs must be the 32-lane fold. A census of all mesh programs for unordered writes, group memory
   and wave reads comes first.
2. Layer: a block in front of each run of draws with a wait for shader writes before and after; the counter of a block
   cleared once a list; the draw's tables and constants bound on the compute side; a row a draw (8 KiB in the arm).
3. The wait in front also covers compute. Enhanced and split barriers were not audited.
4. Processor: a second binding of each draw on the list threads. Not measured (0.3 to 0.6 thread ms by estimate).

Not measured: the game, and the list threads.

## Run again

The forms named here are made by the translator of this branch alone. The one of claude/geo-build makes the forms of
`VICTORY_MESH_COMPUTE` (`<hash>.dxil`, `<hash>.cs.dxil`), which the arm runs with no word beside `meshcs`.

`VICTORY_REPLAY_X=meshcs[+mcmerge]` (`mcdraw`, `mcfall` for the per-draw forms), `VICTORY_REPLAY_MESHCS=<hash>,..`, a set
holding `<hash>.dxil` (`VICTORY_LAB_FORM=both-atom`) and `<hash>.cs.dxil` (`cs-atom`), `VICTORY_LAB_TIGHT=1` for the tight
layout (`replay/play/shape.rs`). Compare written textures, not the picture's digest. Some textures differ by a few pieces
between two runs of the player's own form: run the player's form as a candidate too before a difference is believed.
