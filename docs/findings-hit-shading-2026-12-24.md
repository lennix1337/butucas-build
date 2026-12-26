# The two programs that shade the probe rays' hits, read line by line (claude/hit-shading, 24 December 2026)

Code only: the owner was at the PC. **Nothing here was compiled, replayed or run.** Read: the translations as dumped in the
morning (the world probe cache's program A and the second set's program B, letters of [probes](findings-probes-2026-12-24.md));
the console's code was not disassembled (no tool for it is at hand without a build). Counts are static, from the dumped DXIL.

**The answer.** One rule for the translator is written: a light loop the console walks by the whole wave is walked by each
lane over its own lights. The values are exact by construction (read, not run). **Its gain is not measured.** It takes B
and not A.

## What the console's loop costs here

Both programs light a hit from lists of up to 256 lights: per word of 32 lights they OR the lanes' masks over the wave,
take the union's bits from the lowest, and run a light in a lane only where the lane's own mask holds the bit. A warp
therefore takes a turn for every light any of its lanes has. The lanes are rays' hits, which lie far apart. With the
rewrite a warp takes as many turns as its busiest lane has lights (plus the union's last), the lanes' different lights side
by side in one turn (inferred). The gain is that difference in turns, times the body; it is nothing where one lane holds
the whole union. Neither count was read from the recorded frame: **not measured**.

**How much it can be.** B takes 0.63 ms of card live and F, which has the same loops, 0.09 ([probes](findings-probes-2026-12-24.md));
two more of the 40 dearest programs are smaller than B. Only the empty turns of that can go. The evening's one live pair got
0.3 ms of frame from 1.55 ms of card ([live cuts](findings-live-cuts-2026-12-24.md)), so the frame may not show it: judge it on
the replay's card time.

Each of A and B has 10 such ORs; 4 loops of each are gated by the lane's own bit, and they are the heavy ones (in B: 3,366,
1,376, 1,218 and 1,182 IR instructions). The other 6 light every lane with every light of the union; there a lane's result depends on the union (read), so they stay.

## The rewrite (`emit/bitcode/lane_loops.rs`, on; `VICTORY_LANE_LIGHT_LOOPS=0` off)

The lane walks `own | top`, `top` being the union's highest bit, without `waveReadLaneFirst`.

- **Why it is exact.** The lane takes its own bits in the order it did. A turn it no longer takes is one whose branch it did
  not enter; the pass checks that such a turn changes nothing the loop carries. Its last turn is the union's last turn, so
  every value that leaves the loop, the reused temporaries too, is the one it had.
- **What it rests on outside the loop.** Lanes now leave after different numbers of turns. The other 6 loops of a program
  light with a whole union, so where one follows a rewritten loop its picture needs the lanes together again there. D3D12 does not promise
  it on paper; the translation already counts on it after any loop a lane leaves by its own branch (read:
  `emit/lower/flow.rs`, a branch not taken wave-wide is the lane's). The compare of written textures is the check.
- **What it checks**, and leaves the loop alone otherwise: one way out (the last bit) besides the translator's turn limit; the
  way past the branch empty; every carried value unchanged on it; the walked mask read in the loop by the walk's own steps
  alone; no ways joining between the wave's OR and the loop's entry; no store, barrier, group memory or wave operation in
  the loop; every `waveReadLaneFirst` in it reads a value that comes from the light's number and wave-wide values only (then
  each lane reads its own).
- Resource handles made in the loop are marked non-uniform: the lanes of a turn now hold different lights.
- Compute programs only.

**How far it reaches**, by the same checks written again in Python and run over the 1,628 dumped translations of a frame
(outside Git; it is a model of the pass, not the pass): 187 compute programs have the loop, 168 get at least one rewrite, 345
loops. Left: 36 loops with a second condition to leave, 1 with a first-lane value of another kind. Of the 40 dearest compute
programs of the live turning view: B (4 loops), F (4), and two more (4 and 3 loops; 0.24 and 0.15 of B's time). One more
(0.32 of B's time) has 3 loops with the second condition. A is not reached.

**Not reached: A.** It is a console wave of 64 as two host waves. Its loop asks both halves through group memory in every
turn (4 group barriers a turn), and its body is predicated, not branched, so "a turn without the lane's bit changes nothing"
has to be shown through the selects. Its 4 gated loops look like the same source loops as B's (inferred). That is the next step if B's
measurement pays.

## The other things looked for

| what | count (B; A) | cost | exact to remove | verdict |
|---|---|---|---|---|
| Work for lanes with no hit | B: 619 instructions, 11 loads before the first per-lane branch. A: 7,929 instructions, 97 loads, 14 samples run by every lane | A's samples: under 0.1 ms even if all were for nothing (arithmetic: 137 sample calls by 340,000 lanes) | yes (explicit level) | rejected on paper |
| Non-uniform handle indices | 0 of 280; 0 of 136 | none | | nothing there |
| Waterfall loops | first-lane reads 34; 28 | 0.00 ms ([waterfall](findings-waterfall-2026-12-22.md)) | yes | rejected before |
| Loads repeated | 1,086 loads, 545 distinct, 55 in a dominating block; 976, 560, 209 | the driver removes the dominated ones; the rest: not measured | yes | rejected before ([loads](findings-loads-2026-12-22.md)) |
| Constants read by every lane through the heap | 631 loads at a constant offset; 503 | a bound only, in [loads](findings-loads-2026-12-22.md) | yes | no slot for a constant view |
| Divergent sampling | all samples at an explicit level | | | nothing there |
| 64 lanes in two halves | A: 138 group barriers | 0.33 ms in one start of the inexact half form; fewer barriers 0.00 | not as written | the loop above is the exact part worth having |
| The multiply's zero guard | | 0.25; 0.23 ms | no exact way found | closed ([probes](findings-probes-2026-12-24.md)) |
| Predicated writes (selects) | 7,049; 17,601 | not sized | | no rule proposed |

## To check when the PC is free

Script outside Git: `lab\code-only\hit-shading-check.sh` (clippy, the translator's tests, `xlate`, the five programs of the
turning frame translated with the switch off and on, `victory translate --validate` on their containers since `xlate` asks
no validator, then `frame.py --outputs` on the recorded turning frame). Nothing is to be merged before it passes: the build,
the validator taking the rewritten programs, the written textures equal, and the time of the two dispatches of B and of F.
The whole workspace's gate is owed before a merge.
