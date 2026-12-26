# The dearest compute and pixel programs, looked at as a PC renderer would write them (23 December 2026)

**Corrected by the second reader (23/12); where the text below says more, this holds.** The card's multiply in the three programs of the fog gather, without the card's min and max: -0.42 ms of frame
(three starts), the pass 1.345 to 0.893. It is the main part of a gain already known (findings-legacy-mul), not a new one. Besides 0 times infinity or NaN the sign of a zero differs, and 323 of the
guarded products can reach a divisor: a live watch must count signs too (`VICTORY_LEGACY_MUL_WATCH=2`). The figures for the final gather, the tree cull and the hair mask are of a run the lab
rejected: not measured. No program was rewritten by hand.

RTX 4070 SUPER, the recorded street frame (`r1219b`, two title frames), replay only, no game run. Times are ms of card a
title frame, by stamps. Replacement programs and scripts are outside the tree.

## The answer

- One lever is left in these programs: **the card's own multiply in the three programs of the gather** (one source, three
  tile classes). The pass goes from 1.31 to 0.88 ms (-0.44; the whole frame -0.39, range -0.55 to -0.30). Everything it
  writes is byte for byte the same in this frame, the two froxel volumes too (below). It is **not exact**: zero times an infinity or a NaN gives NaN, where the
  console gives +0. Not on anywhere; it needs the live watch of the guard (`VICTORY_LEGACY_MUL_WATCH`) on these three
  programs and a look at the video before it is.
- Everything tried that keeps the arithmetic gives nothing: keeping the guard only where the card's multiply could differ
  (-0.005 ms), hoisting what does not change in a loop (-0.03), one meeting in place of two for a first-lane read, each
  host wave's own read, and the paired form (the sky program stays at 0.578 to 0.590 in every form).
- No program was rewritten by hand in HLSL. A hand rewrite that keeps the arithmetic has nothing to take: what the arms
  above remove, the driver either removes itself or does not pay for. One that uses the card's multiply is the arm above.

## The two froxel volumes

Nine rays of the 240x136 grid write each froxel of the two 80x46x68 volumes and the last one wins, so with the player's
programs alone 22,700 to 30,900 texels of 250,240 differ between two runs. With the programs edited so that one ray in
nine writes (the others' stores go outside the volume, which the card drops), both volumes are **byte for byte the same**:
player against player, card's multiply against itself, and player against card's multiply (two runs each). So the card's
multiply changes nothing that this frame writes. (With the race left in, its faster pass shifts which ray comes last:
27,200 to 35,200 texels differ against the player, with differences of the same sizes.)

## The ten

| program | what it computes | ms | what the cost is | as a PC renderer would | what that can save |
|---|---|---:|---|---|---|
| gather, three tile classes | froxel volumes and 240x136 targets from the light grid, shadows and noise | 1.31 (pass) | a long loop a ray; the class with 25 groups lasts as long as the one with 355, so it waits on one wave's chain (inferred); a third of it is the multiply's guard (measured) | the card's multiply; renew at 30 Hz (another front) | 0.44 measured |
| sky and clouds | volumetric transmission, 640x360 and froxel volumes | 0.59 | does not move with the code's form: texture reads (inferred) | fewer reads is a lower picture; reuse over frames is another front | 0 by code |
| tonemap (pixel) | final grade at 2560x1440 | 0.36, of which shading 0.34 | arithmetic and reads over 3.7 M pixels; no legacy multiply; 67 raw constant reads a pixel in the translation | grade by a baked table (changes the picture); constants by a view (needs another root signature) | not measured; a same-arithmetic rewrite: about 0 (inferred) |
| sun shadow mask | cascade shadows in screen space, 1280x720 | 0.34 | 210 sample sites, 24 of them with compare | compare sampling for the rest, if they are depth tests (not read) | card's multiply -0.04 (one process, no proof); finite proof 0 |
| tree culling | a compute cull of tree instances | 0.28 | not read | not looked at | card's multiply -0.01 (one process) |
| sort, two passes | screen tiles sorted by class | recording 0.21 + 0.17, player 0.06 + 0.05 | a group barrier for each access of one thread | the paired form, already on | done: -0.34 |
| final gather, two tile classes | indirect light, 1280x720 | 0.20 + 0.12 | 676 thousand threads of real arithmetic ([compute](findings-compute-2026-12-22.md)) | nothing found | card's multiply -0.03 each (one process, no proof), textures equal |
| hair shadow mask | hair's shadows | 0.14 | already in the paired form with early exits | nothing more | card's multiply 0 (one process) |

Half precision is not a way here: the card runs 16-bit and 32-bit float arithmetic at the same scalar rate (vendor's
figures, not measured). The gather already runs one console wave as one host wave.

## The arms

Three process starts each, turn by turn, one hold of the card (mean, lowest to highest):

| arm | gather pass | sky | shadow mask | frame |
|---|---|---|---|---|
| the player's programs | 1.313 (1.297 to 1.331) | 0.589 | 0.334 | 21.155 |
| card's multiply in the gather | 0.877 (0.874 to 0.883) | 0.589 | 0.338 | 20.762 |
| exact finite proof in the gather | 1.308 (1.262 to 1.336) | 0.589 | 0.333 | 21.150 |
| exact finite proof in sky and shadow | 1.336 (1.319 to 1.362) | 0.588 | 0.338 | 21.162 |

The finite proof: by data flow, which values can be an infinity or a NaN, taking what is loaded from a buffer or a
texture as finite. A guard goes where neither factor can be, and no use of the product tells -0 from +0. It removes 140
of 597 guards in the first program of the gather and shortens 114 more; the ones it keeps carry the cost.
(24/12: the set timed had the loops hoisted first; the proof alone gains 0.14: [fog-mul](findings-fog-mul-2026-12-24.md).)

## The hand-written sort pass that exists is wrong here

The sibling project's HLSL for the first sort pass, compiled by `scripts/compile-replace-shaders.py`, takes 0.003 ms in
this frame and **15 written textures differ**. It is one of the programs the picture fault of 5/12 with
`SHADER_REPLACE` could not be tied to (no capture held it then). `VICTORY_SHADER_REPLACE=water`, what the player runs,
does not include it.
