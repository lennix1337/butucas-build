# Host ray tracing (DXR 1.1): plan

A third-party fork of this layer (CNF-Larp, GPL-3.0-or-later) builds the title's
structures with the host's D3D12 ray tracing and replaces the walks of the
title's programs with inline ray queries. Its code is ported here behind
`VICTORY_RT_HOST=1` (off by default). The translated route
(`docs/fork-ray-tracing.md`) is unchanged without the switch.

## What it has to beat

With the translated route the ray-tracing programs cost about 4.2 ms of card
time a frame on the 4070 SUPER, the title's memory by address holds about 1 GB
more of the card, and structures overlap on streaming bursts. Host ray tracing
could remove the builder's programs, the by-address arena and the overlaps. How
much card time it gains is not known: nothing here has measured it. The picture
must stay the same as with the title's own rays.

## What is in the tree (compiled; not run in the game)

| part | where |
|---|---|
| structures, instance and position passes, compaction sizes | `victory-gpu/src/rt.rs` |
| the builder's four calls | `victory-gpu/src/bvh.rs`, `victory-hle/src/modules/bvh_builder.rs` |
| title structure memory (allocate, free) and pager release hooks | `apps/victory/src/run.rs` |
| reserved buffers mapped where used (whole with `VICTORY_ASYNC_COMPUTE`) | `victory-gpu/src/sparse.rs` |
| what the fork's code needed and this tree lacks | `victory-gpu/src/rt_deps.rs` |
| inline ray queries in listed programs, bound at draw and dispatch | `victory-shader/src/emit/sites*`, `rayquery.rs`, `draw.rs`, `pipeline/host.rs` |

The hooks are placed together or not at all: the switch, tier 1.1, the four
imports from the title's DLL and the facts `rt_host.*` of `title.toml`. The log
then says `installed 7 hooks`, and every ten seconds of builder calls a line
`host ray tracing (VICTORY_RT_HOST): ...`. The sites table is `rt_sites.toml`
in the title folder.

Replacement shaders that trace the host structures lie in `shaders-replace/src/rt`
beside the title folder, with their `.views`, `.userdata` and `.interface` files;
`scripts/compile-replace-shaders.py` compiles them into `out/rt`, which is taken
with `VICTORY_RT_HOST=1` alone (`pipeline/replace.rs`). The heap slots that hold a
structure view show the host top level (`descriptor/host.rs`, `rt::show`).
`rt_walkers.txt` in the title folder names the walkers for the diagnostics report.

Differences from the fork:

- A build's scratch is a buffer of the layer's, kept for later calls, not the
  title's scratch range: the fork's range lies in memory the card alone owns,
  which this tree does not have (a copy here is uploaded from title memory and
  copied back).
- A build, rehydrate or copy is recorded when the list's words are translated
  (`list::external`). Until then it is pending, so that a later copy, free or
  release of the title's sees it (`rt.rs`, "the order of the title's calls").
- Streamed memory has no layer allocator here: a prebuilt structure ends at the
  title pager's release of its resource map, and the window no structure buffer
  may meet is the title's own (`rt_host.window`).

Not run in the game: the whole of it is built and compiled only.

## Constraints

- Which programs hold a walk, and where, is a fact of the title: the table goes
  in the title folder, never in the tree. So does any replacement HLSL.
- A structure's memory may be given back only when no list that names it is in
  flight, and no top level built over it lives.
