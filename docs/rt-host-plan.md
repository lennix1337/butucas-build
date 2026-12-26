# Host ray tracing (DXR 1.1): plan

A third-party fork of this layer (CNF-Larp, GPL-3.0-or-later) builds the title's
structures with the host's D3D12 ray tracing and replaces the walks of the
title's programs with inline ray queries. Its code is ported here behind
`VICTORY_RT_HOST=1` (off in the code, on in `play-defaults.txt`). The translated route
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
`host ray tracing (VICTORY_RT_HOST): ...`. The sites table is `rt_sites.toml`,
embedded from `compat/`. It records no walk's cap: a listed program is lowered with the
cap and the count of passes its own code compares, read by the recogniser
(`emit/sites.rs`, `Entry::complete`), and is left with its walks where they cannot be read.

Replacement shaders that trace the host structures lie in `shaders-replace/src/rt`
outside the tree, with their `.views`, `.userdata` and `.interface` files;
`scripts/compile-replace-shaders.py` compiles them into `out/rt`, which a build
packs into the executable (`VICTORY_REPLACE_PACK_DIR`) and which is taken
with `VICTORY_RT_HOST=1` alone (`pipeline/replace.rs`). The heap slots that hold a
structure view show the host top level (`descriptor/host.rs`, `rt::show`).
`rt_walkers.txt` (embedded from `compat/`) names the walkers for the diagnostics report and for the decision below.

**All or none.** Once the host takes the title's builds, nothing writes the memory the console's walks read. So host
ray tracing is on only where every walking program known has a site in `rt_sites.toml`, a replacement program of the
`rt` group that this run can load and `VICTORY_RT_PACK` takes (its files, the store marks it writes, view heaps of the
portable size without raw twins) or, with `VICTORY_RT_AUTO`, host queries the translator made from its console code:
`bvh::on` (`bvh/cover.rs`), decided before any hook and said in one line. Known are the programs of `rt_walkers.txt`
and every walking program the last preload met in the title's files.

**What the preload records** (`bvh/found.rs`, `apps/victory/src/walks.rs`). With `VICTORY_RT_HOST=1`, `victory preload`
translates each walking program with host queries where it can, and writes `rt\walks.txt` in the cache folder: which
programs walk, which were translated with queries, and the files they were in with the executables beside them. It says
in one line how many walk, how many are translated, taken by the replacements and left with their walks; a refused one
has its `RT-HOST` line with the reason. A program whose translation panics, or whose code cannot be built beside a
node test, is recorded as left with its walks. The record holds for the same translator, switches and files; a new version of
the title, or a new build, is read again by `preload --if-needed`. Without a record the gate knows only
`rt_walkers.txt`. A substituted program rounds its f32 to f16 results to nearest, as its console code asks
(`lower::with_f16_nearest`). Otherwise the run is one
without `VICTORY_RT_HOST`. A replacement refused later, at its pipeline, cannot give the builds back: it is logged as
`E-GPU-RT-REPLACEMENT-REFUSED` and kept in the cache folder (`rt\refused-<pack>-<translator>.txt`), and the next
start of that executable is off. `rt_walkers.txt` does not name every walker (the replacement set holds more programs
than it lists): before a preload has read the title's files, a folder that holds only the listed ones passes and still
leaves walks out.

**On by itself.** `VICTORY_RT_AUTO=1` is in `play-defaults.txt`, so a build without the replacement pack, as a player
gets it, has host ray tracing on once its preload has read the title's files. Both launchers and `victory play` run that
preload before the title starts, with the same defaults. Every walking program is translated (64 of
64) and on the card it was proved on each equals its replacement over the harness's inputs, or a corrected copy of it
where the replacement is wrong. Three are not judged on NaN or infinite inputs, and nothing of it has run in the game
([findings.md](findings.md)). The gate counts a translated program as covered. A build with the pack takes its programs as
before: one the pack replaces is translated without the recogniser, under the same key. Without a preload, or with the
switch at 0, a build without the pack leaves host ray tracing off and says so.

**What the recogniser refuses** (`emit/sites/recognise/settings.rs`): a compare of the walk it cannot name that reads
the ray's settings or the triangle test's result, that tells one instance or triangle from another (instance index, hit
group, geometry, primitive), that holds one of the walk's values against one from outside it without being the bound of
its passes, or that bounds a count below 256; and a walk with no compare of opacity whose word of flags it does not
read. A program with one is left with its walks and counts as not covered.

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

- Which programs hold a walk, and where, is a fact of the title: the table is
  the approved `compat/rt_sites.toml`, held to its digest. Replacement HLSL and
  what is compiled from it never go in the tree.
- A structure's memory may be given back only when no list that names it is in
  flight, and no top level built over it lives.
