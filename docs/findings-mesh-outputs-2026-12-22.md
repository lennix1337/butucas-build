# Mesh outputs: what bounds the mesh groups in flight, and what is left to remove (22/12, claude/xl-outputs)

Nothing built. Probe: `D:\VIctory-data\tools\mesh-output-probe` (`gen.py` writes a long mesh program, one thing varied at a
time; `p.cpp` times `DispatchMesh(N)`; `abq.py` is `lab/pass/pass.py ab` holding the card once for all its runs).
RTX 4070 SUPER, frame `rec\r1219b\capture-1`, `base.exe`.

## The law, on a synthetic program

128 lanes, 4 x 64 loads in a chain that stay in the L2 (1 MiB), 128 vertices and 128 primitives declared, one wave of 32
taking the lanes 32 at a time (the translator's fold) unless said. us per group between 1,024 and 2,048 groups:

| scalars a vertex (with position) | 8 | 20 | 36 | 52 |
|---|---|---|---|---|
| one wave, 128 vertices declared | 0.20 | 0.18 | 0.34 | 0.67 |

- 36 scalars with 64 or 32 vertices declared: 0.16, 0.20. With 128 lanes as four waves (8 or 36 scalars): 0.17, 0.16.
  Two waves: 0.17, 0.21. 64 live floats instead of 8: no change. So a group's **output memory** bounds the groups in flight, and
  it is held for as long as the group runs (the fold holds it four passes). The numbers fit about 48 KiB an SM:
  `floor(48 KiB / (declared vertices x scalars x 4 B))` groups an SM. Read from the slopes, not from a counter.
- **Counted by component, not by row:** 12 `float2` = 6 `float4` = 8 `float3` = 24 `float` (68 "in flight" each in the first,
  memory-mixed probe). Packing attributes buys nothing.
- **Attributes the pixel program does not read cost nothing:** 48 scalars written of which the pixel program reads 4 or
  none gave the time of 4 written. The driver drops them when it makes the pipeline (the values were still computed, into the position).
- **`SetMeshOutputCounts` below the declared maxima changes nothing** (3/1, 64/64 and 128/128 set: 1,423, 1,428, 1,424 us).
  Only the declared maxima size the memory. Primitive maxima alone change nothing.
- With chains through 64 MiB (all misses) the memory bus is the bound first (about 7 G loads a second); such a probe says
  nothing about groups in flight above about 80.
- A chain of dependent arithmetic (1,024 mads a lane a pass): every shape the same throughput (80 to 89 us for 1,024 groups).
  Interleaving 2 or 4 passes of the fold in one wave gains nothing past 15 % there or with all misses; where output memory
  binds it gains like four waves do (36 scalars: 0.34 to 0.16), by holding the memory for less time.

## The frame

- Every one of its mesh programs declares 128 vertices and 128 primitives (the console's own numbers; findings, 3/12),
  and the translation sets those counts for every group, with every primitive first written degenerate.
- Scalars a vertex that the pixel program reads, position included, over 1,782 mesh commands with a pixel program: median 24,
  p10 12, p90 40, max 57. 15 % of the written scalars are read by no pixel program (dropped by the driver, above). The
  dear programs have 24, 28 to 29, 40 and 46 to 49.
- **(23/12: wrong, see [findings-shape-long-2026-12-23.md](findings-shape-long-2026-12-23.md): output memory does bind the dear passes.)** **The frame is not bound the way the probe is.** Waves a group, on the same frame, picture `eda64058` in every run:

| mesh fold | graphics ms of card (two-frame stamps) | programs of 46 to 49 scalars (two of them) |
|---|---|---|
| one wave of 32 (as shipped) | 8.72 / 9.20 (two sessions) | 0.33, 0.29 / 0.34, 0.30 |
| two waves (`numthreads` 64, two passes; temporary knob, not kept) | 9.62 (against 9.20) | 0.34, 0.26 |
| four waves (`VICTORY_MESH_WAVE32=0`) | 10.05 (against 8.72) | 0.37, 0.32 |

  Were the dear passes bound by output memory, four waves a group would be up to four times faster for the programs of 25 KiB
  a group (one group an SM). They are slower. Fewer scalars would not help either.

## The dear passes' time is group work, not draws

Every indirect execution turned into one group (`VICTORY_REPLAY_X=eitiny`, compute executions too; 2 rounds, spread
1.5 ms a frame, the picture is then another): the passes of 256, 244, 411 and 403 commands took 0.51, 0.31, 0.24 and 0.23 ms
against 1.65, 1.05, 0.86 and 0.85. About two thirds to three quarters of each goes with the number of groups. With the
table above: it is not the number of groups held in flight by their outputs. **Not found: what a group's time is made of in
the frame** (arithmetic, loads, or the fixed stages behind the mesh stage); no counter here says it, and the probe's shapes
do not tell these apart.

## Verdicts

| idea | verdict |
|---|---|
| remove outputs the pixel program never reads | the driver does it |
| pack attributes | no: memory is by component |
| true vertex and primitive counts instead of 128/128 | no effect on memory or time; a lower *declared* maximum would, but the console declares 128/128 and a meshlet's size is known only on the card |
| drop degenerate or culled primitives before the outputs are computed | not built: the culled slots cost nothing measurable (above), and sparing their vertices' attributes needs the lanes to meet, which undoes the one-wave fold (worth 1.3 ms here) |
| interleave the fold's passes, or two waves | no (table above) |
