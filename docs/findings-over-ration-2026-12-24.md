# Card work over the title's own measure (claude/over-ration, 24 December 2026)

No game, no replay, no card: code, the two recordings (`turn-card3-1120`, turning with rays; `r1219b`, street, standing),
their command listings and the argument records that earlier fronts dumped. Scripts: `D:\VIctory-data\pc-game\over-ration`.

**Verdict: no second fault of the probes' kind was found.** In the recorded frames every amount looked at that the card
decides, outside the light probes, is a split of the screen that adds up, a count that goes to zero with nothing to do, or a
number the title's own code explains. The probes are [probe-life](findings-probe-life-2026-12-24.md). The one gap of ours
seen, a coarse shading rate that we do not set, is not asked for at the player's settings: 0 ms (below). A second reader
checked this page the same day.

**Limits.** Both frames of the turning capture carry the constants fault of probe-life; its mend was not re-counted here for
other passes. A count shows how much work ran, not whether each pixel's history was kept: a rejection per pixel inside a
full-screen pass cannot be seen this way. The turning capture starts after its first frame's first lists: the cloud march, the
sky, the deferred apply and the diffusion mask are recorded once there, not twice.

## Looked at and cleared

`f0`, `f1`: the two title frames. ms: the replay's stamps of the turning frame, which puts overlapping dispatches on the
last one.

| suspicion | what the recording shows | ms | verdict, and by what |
|---|---|---:|---|
| Final gather takes its dear class everywhere | two tile classes, 22,536 + 6,264 groups of 32 (f1 22,608 + 6,192; street 21,120 + 7,680, 21,216 + 7,584) = 1280x720, each time | 0.35 | cleared: the split adds up to the screen |
| Cloud march takes its dear class everywhere | four of the 32 classes run: 529 + 197 + 270 + 24 = 1,020 groups of 32 = 240x136 (street, both frames, the same total); the highest numbered one that runs has 24 (street 25) | 0.37 | cleared: every tile once, the rest empty |
| Sun shadow tiles all in the dear class | the bulk is in the class named as checkerboard, half the threads a tile: 1,959 and 2,030 groups (street 1,399, 1,397); the full-rate class of the same family has 6 and 8 (street 2); all classes 2,302 and 2,375 of 3,600 tiles of 16x16 (inferred from the group sizes) | 0.75 | cleared as far as counts go: the dear class is nearly empty |
| Water-and-glass volumetrics with none on screen | 0 groups in the turning view | 0 | cleared: the count falls to zero |
| Ray hit shading: dispatches of (X, Y, 1) with X·Y far above the rays | the title's program that writes them: X = groups of the largest bin of a material, Y = that material's bins; lanes past a bin's count leave | 0.49 (the resolves) | cleared: the title's own layout; X falls between frames (133 to 73), so it is reset |
| Lighting draws of every material class | one fixed grid a class, 1 instance where the material is present, 0 where not | - | cleared: the title's condition |
| Water simulation | the simulation's direct dispatches are the same in both frames; its patch and screen classes follow the view | 0.31 (its compute) | cleared: the title's, no substep that grows |
| Particle sort of 13,600 groups with almost no particles | direct dispatches, the same in all four frames; the update runs 18 to 21 groups | 0.04 | cleared: decided on the processor, a fixed capacity |
| A counter never reset | standing view: compute groups 836,011 then 877,254; what grows is the wind volume's every-other-frame update | - | cleared for the indirect arguments |
| Occlusion queries answered "visible" | a recording cannot show it: the layer drops `BeginQuery` and `EndQuery` (`list.rs::query_mark`) and answers at the resolve | - | not by these recordings; [occlusion](findings-occlusion-2026-12-24.md) read the title's users: small probes of effects and checks only, about 0 ms |
| A clear of ours that is missing | `E-OBJ-METHOD-UNIMPLEMENTED` in none of the 35 newest run logs | - | cleared for calls the list does not have; not for the ones it ignores in silence (slot 0x470, purpose unknown) |
| The shading rate image | the slot that binds it is not implemented and never logged; no such image is written in the frames | - | cleared: the title does not use the image here |
| Constants filled in front of a list whose shader or immediate write changes them | no compute root unordered view of the list points into a fill's source; no immediate write lands in one | - | cleared for those two; views in tables and graphics views not checked |

## The shading rate by draw class: not asked for at the player's settings

- **Console (read in the title's code and its built-in table).** It has two ways to shade coarsely: an image of rates, and a
  rate by kind of draw. A setting of its own picks which. The second gives, of the three kinds of draw whose code asks for
  it, two the rate 2x2 and one 2x1 and 1x2 in turn with the frame's parity.
- **The setting is off.** The gate of the rates by draw is written in one place, only when that setting is on [code]. The
  settings file in the player's data folder has it off [seen]. So the title asks for 1x1 and we shade as the console does.
  [shading-rate](findings-shading-rate-2026-12-24.md), a front of the same day, came to the same verdict by its own reading.
- **We.** `RSSetShadingRate` did nothing, and said nothing: a player who turns the setting on gets full shading with no sign.
- **Built (not compiled):** the first call that asks for other than 1x1 warns once, `E-GPU-SHADING-RATE-IGNORED`, with the
  rate and the combiners. No switch: nothing that draws changes. It costs a compare on a call the title makes only when its
  rate changes.

## A label to mend

The run-card pass table calls two programs "distant shadow atlas filter" (0.42 to 0.50 ms). One is the second probe set's
gather copy and the other a min/max pass; neither filters a shadow atlas.
