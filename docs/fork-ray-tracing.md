# Ray tracing in this fork: what the title does and what has been built

Host ray tracing (DXR) is planned in [rt-host-plan.md](rt-host-plan.md).

Status, 2026-11-27: **with `VICTORY_BVH_BUILDER=1`, `VICTORY_BVH_ONE_ARENA=1`,
`VICTORY_BVH_FAST_MEM=1`, `VICTORY_BVH_SIZES_SYNC=1`, and `VICTORY_BVH_FAULTS_ALL=16384`,
RT GPU cost on an RTX 4070 SUPER drops from ~48-50 ms/frame to ~4.2 ms/frame** (total
card 27.7-28.4 ms/frame; `RaytraceVBuffer` 33-42 ms -> 1.97 ms, `ScreenProbes_TraceRays`
4.9-6.3 ms -> 1.09 ms, release build 18.0 fps / p50 55.7 ms under 10.3 GB VRAM + 5.9 GB
shared PCIe paging, 0 crashes). Still off by default until residual streaming-burst
dynamic-BVH overlaps and 12 GB VRAM pressure are resolved. **`VICTORY_AMBIENT=1`** puts
an estimate of that light in its place when RT is off (below) and steps aside cleanly
while the builder runs.

## What the title does

The title's indirect light (probes, bounce, reflections) and the
shadows of its lamps and sun are ray traced. Without them, anything the sun
does not hit directly is black: interiors, the shadowed side of a face, rooms
lit only by lamps.

The title does not use a ray-tracing API:

- Traversal is ordinary compute-shader code: a per-thread stack in shared
  memory, and loads through raw 40-bit addresses of title memory.
- The static world's acceleration structures ship pre-built in the title's
  data, in the console GPU's native node format (64-byte nodes: box nodes with
  four children and 16-bit float bounds, 128-byte box nodes with 32-bit float
  bounds, triangle nodes, instance nodes). They are unpacked on the GPU.
- A set of builder programs (from the title's `XboxBvhBuilder.dll`, 52 compute
  programs) builds and refits the dynamic structures on the GPU every frame.
- Only the per-node test is hardware: the instructions
  `image_bvh64_intersect_ray` and `image_bvh_intersect_ray`. One call tests a
  ray against a box node's four children (returning the hit children, nearest
  first) or against a triangle node (returning the intersection's numerator,
  denominator and barycentric numerators).

So mapping this onto the host's own ray tracing (DXR) is not practical: the
layer would have to know the geometry behind structures the title never
describes to it, and the traversal loops live in 64 of the title's own
programs. This fork runs the title's builder and traversal as translated
shaders and emulates the one instruction.

## What this fork adds

1. **The builder programs translate** (all 52, with host pipelines on the RX
   7900 XTX; the title creates 53 such pipelines). They pass buffer addresses in a spilled parameter table
   rather than in descriptors. Added: the spilled user-data table, root
   unordered-access views (translator and host binding), byte and 16-bit buffer
   accesses, and several control-flow shapes.
2. **Title memory by raw address from shaders.** A directory with one entry per
   64 KiB of title address space leads a shader to the layer's host copy of
   that memory; loads, stores, atomic add/sub and float min/max go through it.
   Before a dispatch the host makes ready the memory its root views and root
   constants name.
3. **The ray test, emulated in DXIL.** Four slab tests and a sorting network
   for box nodes; a watertight ray/triangle test for triangle nodes; both forms
   of the instruction. A plain Rust reference lives in
   `crates/victory-shader/src/bvh.rs`; tests run the emitted DXIL on the GPU
   over 311 ray/node cases and compare with the reference bit for bit.
4. **The trace and shading programs translate** (59 of 64 trace programs, and
   the irradiance-cache shading program). This needed lane masks treated as
   plain numbers on some paths, and exact forms for programs written for
   64-lane waves running on a GPU with 32-lane waves.
5. **A safety rule on the host side.** The builder's stages run only while
   every builder pipeline the title has created has a host pipeline; otherwise
   none run (`VICTORY_BVH_BUILDER=1` asks for it; `VICTORY_BVH_QUARANTINE=1`
   also keeps the builder's stores out of title memory, for a first test). A
   partly working builder wrote garbage bounds into title memory and crashed
   the title.

## The structures (from dumps of the arenas, `VICTORY_MEMORY_DUMP`)

- Header, 64 bytes: dword 0 the version 6 in the low half and marks in the high
  (0x8000 bottom level, 0x4 compacted, 0x2 rehydrated, 0x100 still packed),
  dword 1 the size in 64-byte nodes, 3 the number of elements, 4-9 the bounds,
  10 the offset of the box nodes, 12 the root's node pointer, 13 the offset of
  the elements, 14 the offset of the parent table (from the header; the static
  ones' index counts the leaves too, so it is negative).
- An instance is 128 bytes at the top level's offset 13: a 3x4 matrix in dwords
  0-11, id and mask, flags, the root pointer (bit 30 set for static ones), the
  bottom level's address in 256-byte units.
- The static world's structures are shipped **packed ("dehydrated")** and
  unpacked in place, once, by DecompressHeader, Box32/Box16Rehydration and
  LeafRehydration when they have been streamed in (3,000 in the opening).
- Dynamic ones are built, their compacted size read back by the title from a
  small buffer, and copied to a place of that size.

## How title memory by address is held (`memory.rs`)

Pages of 64 KiB in arenas on the card, whole title buffers in their own copies,
pages with small title buffers as windows of title memory. The module's
comment has the rules. In short: what the builder stores stays on the card
(only small title buffers it was given to write come back); a packed structure
goes up whole when the builder comes to it; title buffers take its stores only
after it was given them as an unordered access view.

| variable | does |
|---|---|
| `VICTORY_BVH_BUILDER=1` | the builder's stages run |
| `VICTORY_BVH_ONE_ARENA=1` | backs raw-address pages with one 1,984 MiB reserved buffer + direct-dirty uploads (skips `GetWriteWatch` on directory/arena) |
| `VICTORY_BVH_FAST_MEM=1` | read-only trace shaders load `copy == 0` pages through root SRV `SLOT_ARENA` (non-coherent L1/TEX) with a division-free fault hash |
| `VICTORY_BVH_SIZES_SYNC=1` | drains and settles streaming `GetBVHCompactedSize` (`mode == 1`) bursts (`>= 8` queries or zero slots) on submit / deferred at `present`, skipping small steady-state queries |
| `VICTORY_BVH_FAULTS_ALL=<n>` | caps total fault-mapped raw-address pages over a run (default 2048; 16384 recommended with RT on) |
| `VICTORY_BVH_FENCES=0` | no fences around the builder's buffer atomics (beloooo's 72e748ea has them too) |
| `VICTORY_BVH_SIZES_WAIT=1` | submissions that ask for structures' sizes are waited for (off: no help, slow) |
| `VICTORY_BVH_BOUNDS=0` | the builder's accesses are not bounded |
| `VICTORY_BVH_TRACE=1` | logs what sizes are asked, when they came, and the copies (diagnostics) |
| `VICTORY_BVH_QUARANTINE=1` | nothing it stores comes back to title memory |
| `VICTORY_MEMORY_CARD_MB` | the most of it on the card (4096) |
| `VICTORY_MEMORY_DUMP=<folder>` | a file `go` there writes the arenas out (diagnostics) |
| `VICTORY_UPLOAD_LOW=0`, `VICTORY_LENT_HEAP=0` | lists' upload memory above 2^40, no view heap for lists without one, as before |

Every ten seconds the log has a line "title memory by address: ..." with pages,
dispatches, faults and what came.

## Known gaps

- Dynamic structures overlap each other on heavy streaming bursts. `VICTORY_BVH_SIZES_SYNC=1`
  syncs streaming bursts (`>= 8` queries or zero slots) at submit (deferring cross-queue
  fence-blocked lists to `present`) while skipping small steady-state rotating queries (`<= 7`
  populated slots), reducing initial streaming overlaps from 37 (`rt-base`) to 9 (`rt-p3`) /
  0 of 233 (`rt-p4` frames 1275-1631) and steady-state faults to 45-59/frame. Residual overlaps
  still occur during large scene-load bursts when the title's main/streaming CPU thread reads
  the compacted-size buffer before `list_reset` while the submit thread is still settling.
- What a structure that was written over says of its size sent the builder's
  copy of it through gigabytes of other structures; bounded now
  (`VICTORY_BVH_BOUNDS`). Pages touched that are not there: 2,500 a frame
  before, 45-59 after (`rt-p4`..`rt-p6`, with `VICTORY_BVH_FAULTS_ALL=16384` and
  `VICTORY_BVH_SIZES_SYNC=1`).
- The card's time on an RTX 4070 SUPER with `ONE_ARENA=1` + `FAST_MEM=1` (`rt-p3`, `TIMING=1`,
  all commands 27.7 ms): `RaytraceVBuffer` 1.97 ms (was 33.0-41.7 ms), `ScreenProbes_TraceRays`
  1.09 ms (was 4.9-6.3 ms), `GatherAlphaVBuffer` 0.30 ms, `Primary_GatherVBuffer` 0.22 ms,
  `IrradianceCache_GatherVBuffer` 0.21 ms, `ConstructBVH4` 0.20 ms, `CopyForBVHUpdate` 0.19 ms
  (~4.2 ms total RT GPU cost). On a 12 GB card, the ~1 GB pinned BVH arena pushes total VRAM
  to ~10.3 GB (+5.9 GB shared), causing PCIe paging in release (`rt-rel`: p50 55.7 ms).
- Captures made on 2026-11-25 (builder on or off) hang the card in a replay
  (cause unknown; do not try).
- Five shadow-mask trace programs do not translate (a structure's address out
  of a descriptor picked from the heap by a computed index: the host would have
  to give a table of addresses by slot). The title did not create them in any
  run so far.
- An access to a page that is not there is lost (a read gives zero, a store is
  dropped).
- Not publicly documented, and assumed: the instruction's rounding, the order
  of two boxes entered at the same distance, and the result for a ray exactly
  through an edge.

## Without rays: the stand-in (`crates/victory-gpu/src/ambient.rs`)

Without structures every ray misses. The title's program that resolves the
diffuse light of its screen probes (the probe temporal resolve program, list
184 of a frame) then leaves the sky's light outdoors, nothing indoors, and in
blocks of tiles what the probes' memory held. `VICTORY_AMBIENT=<share>` raises
it to an estimate right after that program: the title keeps, for its own screen
traces, the light visible surfaces send out (the screen-space radiance cache program,
1280x720, the frame before); its mean in 64x36 cells is gathered at 160x90
points, each cell weighted by the share of the surroundings it covers, as a
directional value; each pixel takes it between the points by depth, with its
normal and a shade in creases. So level and tint follow the hour, the room and
its lamps. What the program left counts up to four times the estimate.

Where it can be put, and the crease shade, are beloooo's (VIctory-Belobug-AMD
06031237, 4f45ab88, cd9f78ce); `VICTORY_AMBIENT=constant:<level>` is that
fork's constant.

| variable | does |
|---|---|
| `VICTORY_AMBIENT=<share>` | the estimate, 1 all of it (unset: the title's own) |
| `VICTORY_AMBIENT=constant:<level>` | the same light everywhere |
| `VICTORY_AMBIENT_SHADE=<strength>,<metres>` | the creases (1,0.6) |
| `VICTORY_AMBIENT_AIR=<multiple>` | what the air scatters is bounded by a multiple of the light around (off: the brown veil in the day room stays with it, light-14) |
| `VICTORY_AMBIENT_TRUST=<factor>` | the title's leftover light counts for at most this times the frame's typical multiple of the estimate (1.5; 0: up to 4 as before) |
| `VICTORY_AMBIENT_BACK=<share>` | the least share of the room's mean light a surface gets whichever way it faces (0.5; 0.2 as it was: silhouettes against a doorway) |
| `VICTORY_AMBIENT_CUT=<times>` | a change of the picture's light by more than this in one frame replaces the slow mean at once (1.6; 0 never) |
| `VICTORY_AMBIENT_AIR` in `constant:` mode | the air clamp now runs there too, capped at the multiple of the constant (before, it was skipped); NaN and infinite froxels are zeroed with or without the switch |
| `VICTORY_AMBIENT_MOST=<multiple>` | the most the title's own result may keep, as a multiple of the estimate (4 unset, as before; above 1) |
| `VICTORY_AMBIENT_MARCH=<multiple>` | the in-scatter marched along rays (the classified raymarch reconstruction program) is held to a multiple of the room's slow mean before it is rebuilt (off; needs the estimate, not `constant:`; about 1 to begin with, unmeasured; ported from DoubleGhosty, compiled, not run in the game) |
| `VICTORY_AMBIENT_SETTLE=<ms>` | the slow mean follows by a time constant (the same share of the way a second at any frame rate) instead of 0.04 a frame (off; large jumps are `AMBIENT_CUT`) |
| `VICTORY_AMBIENT_V2=1` | a brighter estimate for window-lit rooms: own bounce only plus the later bounces in closed form (`1/(1-bounce)`), a floor from the luma-weighted slow mean, a higher back share. Off by default; not yet run in the game |
| `VICTORY_AMBIENT_V2_BOUNCE` / `_FLOOR` / `_BACK` | 0.45 / 0.3 / 0.75 |
| `VICTORY_AMBIENT_SPECULAR_NODEPTH=1` / `_CAP=<multiple>` | a miss variant with no depth of the picture is held to the multiple (3) of the room's slow mean instead of keeping the sky's light; with `VICTORY_AMBIENT_SPECULAR` (off; compiled, not run in the game) |
| `VICTORY_AMBIENT_SPECULAR_ALPHA=2` | the alpha layer (glass, TV) is held to that bound instead of replaced (`1` replaces it, `0` leaves it) |
| `VICTORY_AMBIENT_PROBES=<multiple>` | the in-scatter volume of the transparent gather-and-shade programs is held to a multiple of the light around, like the air (off; a guess at the white specks) |
| `VICTORY_AMBIENT_ROOM=<share>` | the least light a surface gets, as a share of the room's slow mean (off) |

`docs/interior-light.md` has the symptom to switch table and the order to try them in.

It is off while the builder runs.

## Where to look

- `crates/victory-shader/src/bvh.rs`: the reference for the node test.
- `crates/victory-shader/src/emit/lower.rs`: the lowering of the two
  instructions and of memory by address (`Lower::memory`).
- `crates/victory-shader/src/resource.rs`: address tracking for descriptors
  and raw addresses.
- `crates/victory-gpu/src/pipeline.rs`, `draw.rs`: the builder rule and the
  host side of root views and title memory.
