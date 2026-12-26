# The frame by function, and what nobody uses (23 December 2026)

RTX 4070 SUPER, the recorded street frame (`r1219b`, two title frames, ray tracing off), `victory replay`. No game run. The
table by function, with targets and ms, is `pc-game\pc-table.tsv` outside the tree. Functions are named by the entry points the
title's programs carry (the few without one by their targets and place: inferred). Ms by function are stamps: the time from the
command before to the command's own end, so a command after a wait carries the wait. A cut is worth what an arm says.

## The frame

20.14 ms a title frame by stamps. The capture also holds the last lists of the frame before it (0.48 ms of compute: the
transparent layer's volumes and the small passes beside them). They are in neither of its two frames, so a replay's ms a
title frame is some 0.24 ms high (read in the lists).

| Function | ms |
|---|---:|
| Depth and geometry buffer | 5.40 |
| Clouds and fog: the froxel march and its reconstruction (one dispatch is 1.32) | 1.42 |
| Global illumination: probes, irradiance cache, the title's software rays | 1.11 |
| Sun shadow, four cascades (0.20, 0.16, 0.49, 0.04) | 0.90 |
| Water simulation | 0.64 |
| Culling on compute | 0.61 |
| Sun shadow mask; shadow tile classification | 0.52; 0.50 |
| Ours: argument clamps, compare and upload, ambient stand-in, present | 1.27 |
| Buffer copies, queries, markers | 0.48 |
| Alpha depth prepass | 0.46 |
| Light written as R32U copied to its R9G9B9E5 twin (the port's, not the title's) | 0.46 |
| Volumetrics seen through water and glass | 0.43 |
| Sky and atmosphere tables, sky light probes | 0.40 |
| Tonemap and grade at 1440p | 0.37 |
| Skinning, faces, hair strands on compute | 0.36 |
| Final gather; transparent forward; reflection resolve and denoise; particles | 0.33; 0.31; 0.31; 0.30 |
| Deferred tile shading; bloom; wind; exposure | 0.28; 0.26; 0.25; 0.19 |
| Clouds' maps; decals; weathering; hair shadow mask; material masks; transparent lighting; depth of field | 0.14 to 0.19 each |
| Everything else (under 0.13 each), and 0.35 of list tails | the rest |

## Nobody reads it

A walk back from the final picture, the buffers the processor reads and what a frame takes from the one before, over the
graph of reads and writes, then `VICTORY_REPLAY_X=omit=<file>` leaving those commands out, three base runs for the noise. The
final picture at 1440p and the written textures compared byte for byte: 80 of 526 vary from run to run by themselves and
say nothing. Buffers are not compared.

| Left out, picture and every other steady texture equal | stamps, ms |
|---|---:|
| A depth copy at 1440p and two clears beside the output (the title's upscaled depth: the copy has no reader, the pass before it has one) | 0.032 |
| Two copies of the geometry buffer made for decals | 0.018 |
| Forty draws into a 16x8 depth target | 0.010 |
| Clears and small dispatches into targets and buffers nobody reads (post, reflections, others) | 0.038 |

**Measured: -0.17 ms** (three process starts: -0.22, -0.05, -0.22). "Nobody" means in this frame: a copy made for decals or a
small depth view may have a reader when the scene has one. None of these can be cut live without the title's condition for it.

The graph misses reads of programs whose bindings no file names, so it only proposes; the arm decides. Refused by the arm
though the graph found no reader: the exposure grid, and one depth clear and draw of the colour pyramid (each changes about
a fifth of the picture's pixels). The first frame's own interface plane and present look unread and are what is shown.

Work for something the PC replaced: none found beyond what is already answered with nothing (the upscaler's reactive mask).
No antialiasing pass stands in front of DLSS: the temporal resolve before it makes half-resolution history that reflections
and lighting read (read in the graph). No decompression pass shows.

## Run twice with the same result

Commands of the second frame whose targets are equal, byte for byte, at the end of both frames, closed so that no kept
command writes them: 101 commands, 0.27 ms by stamps. Left out, the picture and the steady textures equal the base. **Measured:
-0.12 ms** (-0.15, -0.04, -0.16).

| What stayed the same | stamps, ms | Holds while |
|---|---:|---|
| Foam, flow and ripple maps | 0.115 | nothing moves the water: not a rule, a frozen one judders |
| Tone curve and grading tables | 0.040 | the display settings and grade stay: a safe keep behind a check of the inputs, no flicker |
| Mips of the weathering textures | 0.020 | the weather stays |
| Small passes, clears, one motion blur step | the rest | the same view |

**The camera of the recording is almost still** (the two pictures differ by more than 8 levels in 8 pixels), so this is the
upper end for these commands, and it says nothing about a moving view. It compares outputs, not constants and sources.

Both lists left out together: **-0.39 ms** (-0.38, -0.39, -0.41), picture identical.

## The copies to the R9G9B9E5 twins

The console has one memory with two views; we copy (`VICTORY_ALIAS_CAST`, one copy a level). Of 213 copies in the two
frames, 147 (0.34 ms by stamps) have their source untouched until the last read of the twin, 10 have it written first, 56
have no reader in the graph. A view of the source itself could serve the first and last kinds. **The bound, all copies left
out (`noalias`, picture wrong): -0.25 ms** (-0.32, -0.19, -0.24). Not built: it needs the layer to know, at the time it
writes a descriptor, that the source will not be written while it is read.
