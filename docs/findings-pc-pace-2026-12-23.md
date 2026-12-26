# The console's pace: which passes could be renewed every second frame (23 December 2026)

**Corrected by the second reader (23/12); where the text below says more, this holds.** Half pace assumes a view at 60: at today's frame of some 30 ms "every second frame" is 16 renewals a
second, under the console's 30, so the rule must go by time and spares nothing before the frame is near 17 ms. Shadows of moving things in cascades 1 to 3 would step at 30 against a thing that moves
at 60, which the console never shows. The arm that skips all passes (-2.60 ms) counted the transmission one and a half times. The final picture's hash says nothing about these skips: without the
cascades' draws the shadow mask changes widely and the hash stays. The water is a simulation with state, not a safe skip.

No game run, nothing built in the layer. The question: the title renews every pass each frame and was made for 30 a second, we
ask 60; which parts can be renewed every second frame while view, geometry, light shading and post run each frame? On the bigger
console those parts are renewed 30 times a second, so a part that does not depend on this frame's camera loses nothing by it.

Source: the recorded street frame (no ray tracing, no DLSS), per-command stamps (some 21 ms a title frame), the title's own
entry names read from its shader containers, and its code. Notes on the code are outside Git.

## What a skip costs and saves

ms of card are a title frame; "saved" is the average over two frames (half of the pass).

| Part | Now | Saved | Camera of this frame? | State |
|---|---:|---:|---|---|
| Shadow cascades 1 to 3 (the nearest stays at every frame) | 0.75 | 0.39 | yes: the matrices must be kept | own target; the atlas clear must be narrowed |
| All four cascades | 1.00 | 0.50 | yes | the nearest one's shadows trail at 30 under a 60 view |
| Water surface simulation (ocean transform and shallow water) | 0.6 | 0.3 | no | its own job; the time step must be doubled |
| World-space indirect light cache (probe updates) | 0.45 | 0.22 | no | swaps two atlases a frame |
| Sky, clouds, ambient and sky probes | 0.3 | 0.15 | altitude only | cloud cache is already sliced by the title |
| Colour table bake, puddle detection | 0.1 | 0.05 | no | |
| Volumetric fog raymarch and froxel lights | 1.45 | 0.7 | **yes** | needs reprojection or the old matrices in the readers |
| Transmission volumetrics | 0.42 | 0.2 | **yes** | the same |

Safe without reprojection (water, probes, sky, tables): **some 0.7 ms**. With the cascades, whose matrices the title must keep:
**1.1 ms**. With the two camera-bound volumetrics, if reprojection holds: **2.0 ms**. The live frame needs some 12 ms.

Full-skip bounds in the replay, three process starts an arm in one turn (base 21.78): raymarch -1.24, transmission -1.00,
water -0.57, sky and probes -0.26 (noisy; a one-process run read -0.81), **all four together -2.60** (18.38 to 19.27 against
21.16 to 21.87). The cascade raster left out read -0.87 ms of graphics in one process.

## What the frame showed that a skip must respect

- The shadow atlas is cleared whole, once, before the first cascade. A cascade that is kept is wiped unless the clear is narrowed.
- The froxel volumes and the screen-sized transmission targets are cleared before they are filled: a skip takes the clear too.
- Several parts swap between two targets every frame (probe cache atlases, froxel volumes, raymarch history, water min/max). A
  skip must hold the swap in the title, or copy the last written one forward (some 30 to 40 MB a skipped frame for the probes).
- No target of these parts is copied over by an unrelated one in this frame: the only copies are casts of the same memory. Each
  has its own host texture already, so keeping it costs no memory.
- The wind field simulation already alternates between even and odd frames: nothing to take there.

## Processor

Only the cascades take work from the threads: their lists hold 1,367 of 6,391 draw commands, so half of cascades 1 to 3 is some
550 commands a frame. By share of commands that is 5 to 12 thread ms (inferred, not measured), and only if the title does not
record them: a layer that drops them keeps the title's share. The other parts are compute, under 1 thread ms together.

## Split so that frames are alike

Even frames: cascade 2 and the water (1.13 ms of passes). Odd frames: cascades 1 and 3, the probe cache, sky and tables (1.09).
The volumetrics, if taken, are cut in two the same way.

## Not taken

Hair strands (0.05 ms) and hair shadow masks (0.16, bound to the screen), particles (0.3; sorting is camera-bound and motion at
30 under a 60 view stutters), light lists (0.06, camera), weathering tiles (0.11, they write this frame's geometry buffer),
exposure grid (0.16, screen-bound). No mirror pass is in this frame, and no shadow map other than the cascades of any size.
Acceleration structures are not in this recording: their card time is not measured.

## Order

1. The water job (its own job in the title, camera-free): 0.3 ms. Seen if wrong: slow or stepping waves, floating things off the surface.
2. Cascades 1 to 3: 0.4 ms and the only processor gain. Seen if wrong: shadows that slide with the camera, a cascade missing, a
   seam between cascades; the job that records their draws is still to be found.
3. Probe cache with sky and clouds: 0.37 ms. Seen if wrong: light that pulses at 30, or that takes twice as long to settle.

The volumetrics are the largest and come after a replay design of the reprojection; a wrong one shows as fog and light shafts
that lag the view when the camera turns.
