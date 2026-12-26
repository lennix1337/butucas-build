# The long passes: what binds them (23/12, claude/shape-long)

Replay only, frame `rec\r1219b\capture-1`, RTX 4070 SUPER. Arms built, nothing of the real thing. Times are ms of card a
title frame. All indirect executions made direct (`VICTORY_REPLAY_DIRECT`, `lab\pass\argsf.txt`), so a program form
that changes a result does not change what the next pass runs.

## The arms

The `VICTORY_LAB_FORM` forms are in the translator of claude/shape-long alone.

| arm | what it does |
|---|---|
| `VICTORY_REPLAY_X=clip` | no primitive reaches the raster: what is left of a graphics pass is its geometry |
| `twice=<hash>,..` | each work command of the named programs runs twice: a pass whose time does not grow was not full |
| `VICTORY_LAB_FORM=empty` | a group does nothing: the fixed cost of the groups |
| `VICTORY_LAB_FORM=p2` / `p2m64` | two of the fold's four passes, 64 vertices set; 128 / 64 declared as the most. Same work, half the output memory |
| `VICTORY_LAB_FORM=cs` + `thin`, `VICTORY_REPLAY_X=meshcs` | the mesh program runs as a compute program that writes its outputs to a buffer, one dispatch in front of the run of draws; the mesh program only reads them back |

## The 25 dearest passes (10.7 of 20.1 ms)

Passes that run the same programs are one row. "twice" is the growth of the pass when its programs run twice.

| what | ms | what binds it (measured) |
|---|---|---|
| geometry, 1280x720, 3 targets, 89a622 adc5c6 fe660f 903776 (11,488 groups a capture) | 1.4 | mesh group work under output memory. No group work: 0.05. No raster: 1.80 of 1.93 stays. twice +91 %. 64 declared in place of 128, same work: 0.98 to 0.56 |
| geometry, 3 targets, a6a670 df4b2c (3,596) | 1.0 | the same; no raster 0.95 of 1.02; declared maximum 0.62 to 0.40; twice +81 % |
| geometry, 6 targets, 0a2ea8 fd08d2 18bbb9 bad29c, two passes (2,670 each) | 0.83, 0.80 | the same; fixed cost of groups 0.29; raster and pixels 0.15; declared maximum 0.53 to 0.34; twice +51 % |
| compute, 348e1e (14,400 groups), c7fecc, 8bbcbd, bc6ca7, 915ed8 | 1.46 | throughput (chain of dependent loads 6, about 190 live values in the two 8x4 programs); twice of three of them +40 % of the pass |
| compute, be6ce5 and five small (1,785 groups of 8x16) | 0.52 | its own program: 115 group barriers, 289 texture loads; twice +63 % |
| compute, 5dc3b2 (13 and 7 groups of 8x8, 154 group barriers) | 0.39, 0.20 | **latency, not throughput: twice costs 0.** 832 threads at most; the card stands beside it |
| compute, 2dc364 940c26 (28,800 groups); 0a5ecf 5cf00d (28,800) | 0.33, 0.15 | throughput (twice +85 % for the first) |
| full-screen draw e340da, 2560x1440 | 0.37 | pixels only |
| ours: argument clamps (197 dispatches, a barrier each); hash and compare (517) | 0.41, 0.40 | the clamps their barriers; hash and compare already overlaps (2.4 alone) |
| copies (101, 32 and 130 commands) | 0.45, 0.19, 0.17 | the copy itself |
| shadows 1024x4096, depth only (ff2afa, a vertex program) | 0.20, 0.15 | geometry; no group work 0.06 of 0.20 |
| smaller graphics: 1c4517.. , 38ad58.., b7a81f.., a vertex pass with 2 targets | 0.25, 0.19, 0.18, 0.16 | raster and pixels for the first and the last; output memory for the third (0.16 to 0.11) |

## Output memory does bind the dear geometry passes

[findings-mesh-outputs-2026-12-22.md](findings-mesh-outputs-2026-12-22.md) said the frame is not bound that way, from the
time of four waves a group against one. Its own probe's law holds in the frame after all: with the same code and half the
declared maxima the graphics of the frame goes from 5.43 to 4.37 ms, and 4.92 to 4.16 in a second process (`p2+clip` against `p2m64+clip`), and the meshcs arm
below, which takes the work out from under the output memory, takes 3.1 ms off the graphics.

The declared maxima cannot be lowered in place: they are the console's and a meshlet's size is known only on the card.

## Change of form, by measured ceiling

| change | measured | exact? |
|---|---|---|
| **mesh work as a compute pass in front, a thin mesh program** | two processes: frame 20.55 to 19.24 and 20.61 to 19.31; graphics -3.07, -3.10; compute +1.85, +1.86 | yes: the 14 programs write no UAV and hold no group memory; picture equal |
| overlap the few-group compute passes (5dc3b2) with neighbours | ceiling 0.59, not measured | yes if the hazards allow (front claude/shape-async) |
| lower declared maxima alone | 0.76 to 1.06 on the half-work form | no |

`meshcs`, 14 programs, 24 pipelines, 1,536 draws a capture: the mesh passes go 1.48 to 0.12, 1.02 to 0.31, 0.84 to 0.48 (twice), and the dispatches in front cost 1.50. Spread of the loops 0.12 to 0.23.

The arm pays a compute dispatch that nothing overlaps (the barrier in front and the one behind it). What the graphics
loses (3.1) is the ceiling were the compute work free; it was not measured.

## What would have to be built

1. Translator: the compute form and the thin mesh form of a mesh program (`Shader::lab_form` is the sketch: it needs a
   tight layout, about 19 KiB a group in place of the lab's 32, and every output type and dynamic row handled or the
   program left as it is). A census over all mesh programs for UAV writes, group memory and wave-wide reads comes first.
2. Runtime: a compute list in front of each run of draws with no barrier (the argument clamps' place), the draw's
   tables and constants bound on the compute side too, `ExecuteIndirect` of dispatches with the title's own arguments,
   and each draw's place in the buffer summed on the card from those arguments.
3. A buffer on the card of 100 to 200 MiB (the dearest run has 5,345 groups): it counts against the VRAM goal.

Risks: group counts are known only on the card (place allocation, overflow must fall back to the mesh form, not draw
wrong outputs); a root signature that binds one register for two stages; list threads bind each mesh draw twice (about
800 draws a title frame, some 0.3 to 0.6 ms of thread time at 92 ns a command, a model); translating every mesh program
anew. Proof: the replay with every texture equal to the reference, all mesh programs converted.

Live: not measured. The card's cut moves p50 and p95 by up to the same amount only in frames the card bounds.

## Do not repeat

- `meshcs` without the root signature filtered to what the mesh stage sees (a graphics signature may bind one register
  for two stages; the compute one is then refused and the draws read a buffer nobody wrote: the card hangs).
- Reading "four waves are slower" as "output memory does not bind".
