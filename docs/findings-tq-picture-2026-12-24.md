# The picture fixes of tequila (claude/tq-picture, 24/12)

Source: github.com/recompdev/tequila, head `520ac57d5` (v0.6.0, GPL-3.0-or-later). Its code was read, never built or run.
No game run here. Its figures are of another PC.

Gates: `clippy -D warnings` on the workspace (all targets), and on `victory-gpu` and `victory-shader` with
`victory-gpu/diagnostics`; `victory-shader` tests 564 passed (19 ignored); the `victory-gpu` tests of the touched modules
239 passed (8 ignored); `victory-core` 37 passed; `cargo xtask policy` passes. None of the changes in Git was seen on a card or in the title.

## Came in

| What | Fault in our tree | Off with | Proved by |
|---|---|---|---|
| A read back lands only the region copied, at its corner; with no box, the extent of the source's subresource (a chroma plane has its own) | read in code: the whole footprint was landed, a corner refused | no switch: the form kept is the one of claude/tq-player, which does the same (this branch's own was dropped at the merge) | one test of constructed sizes |
| A root view of a constant buffer (`VICTORY_ROOT_CBV=1`) gives zeros to a read at a fixed offset past the view's end | read in code: a root view has no size | `VICTORY_CBV_BOUNDS=0` | the 1,359 programs of a recorded frame: the same DXIL as with it off |
| A buffer view shaders pick by index is made again when its memory gets another host copy | read in code; seen in logs (see below) | `VICTORY_HEAP_SLOT_FOLLOW=0` | compiled, existing tests |
| A refused HDR10 swap chain ends HDR for the run | read in code: the title stayed in HDR on an SDR chain | `VICTORY_HDR_REFUSED=0` | compiled only |

**Constant buffers.** The translation says where the furthest read at a fixed offset of each root view ends, and a
view shorter than that gets a copy of its bytes with zeros after them (the log counts them: `constant buffers: a program
reads past`). No root signature and no pipeline changes. A piece shaders wrote is left as it was.

**Open: reads at a computed offset.** `VICTORY_CBV_BOUNDS=1` keeps those entries in their tables. It is off, for three
reasons. It does not give zero: a table's view ends at the next 256 bytes, not at the view's size. It costs processor
time: of the 1,359 programs of the recorded frame `r1219b`, 341 change (290 compute, 48 pixel, 2 mesh, 1 vertex), and 543
of 3,799 root views go back to the table; claude/tq-card counted 1,829 of 16,540 draws and dispatches of two title frames
using such a program, some 1 thread-ms a title frame by arithmetic (not measured). And no picture fault is tied to it.
How many programs really read past a view is not known.

**Heap slots.** A slot is made once for each record the title writes, and the copy answering for its memory can change
under it (a buffer registered or released, a window cut again): the slot then showed the old copy. The counter was
here (`HEAP_VIEWS_ELSEWHERE`, the memory line of diagnostics builds): of 118 logs with it, 8 are not zero (seven
recordings of 19/12, from 42 to 534 at the end of each; one log with 1). It counts sightings, not slots, and the cause
in each is not traced. Now the heap pass makes such a slot again once the lists recorded before have run (3 frames,
then every submission begun or queued by then), and the log says how often (`heap views: a slot made again`), in the
player's build too. Not followed: constant buffer views picked by index, and bytes only the card wrote into the old
copy. A view the host refuses is tried once a wait.

- The refused HDR10 swap chain: what the title has already drawn in HDR stays wrong until it asks for the mode again.
  Whether it asks in play is not known here. F1 does not say it; the log does.

## For the owner: the PS5 Pro profile writes two texture limits below the title's

`title.toml`, `profile.ps5pro.detail`: `57c` and `580` (people and their props) are 2. Tequila writes 3
(`28e36a4`), and says that is the title's own value on Series X; `610` (weapons) is 1 here and 2 there. No value of
the three is noted in `rea` as read from the title. A change of `title.toml` needs a new approved digest in
`xtask/src/policy.rs`, which is the owner's to give, so it is not in. The player's console is Series X: the profile
does not touch it.

## Nine shadow samples

The sources of two local shadow denoisers (`compute` group) added nine samples and did not average them. Mended in
`<data dir>\shaders-replace\src\compute` (outside Git, not compiled: the group is off, `VICTORY_SHADER_REPLACE=water`).

## The replacement programs: mended the same day by another branch, nothing to copy

The lamp shadows that break into dark 8x8 blocks (`2339fcd`) are mended in the player's pack by claude/tq-translator, on
the texts the pack is built from (its findings page; five programs, old files in `out.bak-1224-tq`).

This branch had made the same mend on `shaders-replace\src`. **Do not copy it over the pack**: the pack is not built
from `src`, and `src` has another shadow-mask byte layout. What it did show (proof harness, strict float rules, the
shapes of `rea/rt-native/join/shapes-final`, one turn of the card): the eight programs of the staged texts write what the
translation writes, 8 of 8, 0 words differ and none changes from run to run. With the old texts the 64-thread lamp
program changes 4 words from run to run. The ray start below 0 was in already: the compile script clamps it.

## Was in already

- A ray start below 0 in the replacement programs: the compile script clamps it.
- Draw distance that the title puts back: `quality.rs` writes `LOD_SCALE` at every present.
- Interface smeared in generated frames: interface colour and alpha are tagged for DLSS-G (`VICTORY_FRAME_GEN_UI=1`).
- Distant street lamps: `emit.cube_arrays`.
- Sun tile squares, local wave body, submerged volume columns, water init, rounded point samples: title rules.
- Stale promoted rows on NVIDIA: `USER_ZERO=1`; our promoted constants are raw reads (inferred).
- Shared memory past the allocation: `lower/lds.rs` (claude/fix-translator, 22/12).
- Committed-hit guards in translated programs: `VICTORY_RT_COMMITTED_GUARD`.
- DLSS model by card: their change is for RTX 20 and 30; here `VICTORY_DLSS_PRESET` already chooses.

## Left out, and why

- **Sky squares (ray-tile sort scan and loop limit):** measured here on 22/12 (`tried.md`, claude/fix-translator): in the
  replay the sort keeps every key, in order; its loops pass 128 times of 4,096.
- **Phone photos black or skewed:** only under `VICTORY_COPYBACK=1`, which no preset sets. The three call sites are checked
  against our image and written down outside Git (`D:\VIctory-data\rea\photo-reader-sites-2026-12-24.toml`).
- **Black dots before DLSS (a NaN or infinite texel):** no such dot is on record here, and the upscaler's input is not in a
  capture. It costs card time on every frame. Count such texels in the DLSS input first.
- **A released texture placed again** (their `c0c52ee`): not here. The resource of a placed texture lives for the run
  (`resource/placed.rs`), and a slot made null because another view took the memory forgets its record, so a copy of
  the record makes it again.
- **Typed views off the host copy's grid** (their `ed6af51`): in already. A view off its copy's elements gets a copy of
  its own bytes (`view_home`, `VICTORY_VIEW_BYTES`).
- **Their 0.5.2 flicker and ground fixes with full memory** (staged views, promoted stage entries, the alias pool's tiles):
  faults of their own subsystems, which this tree does not have.
- **Swapped views, painted-over layers, fog constants, group vote:** faults of their own later rewrites; we translate
  those programs.
- **Sun shadow edge averaged over four angles:** not the title's picture, and card time.
- **Stripes at native 4K:** needs more than 5,592,405 traced pixels; 1440p cannot reach it.
- **Trees vanish above medium:** nothing here raises the tree fields.
- **Series S stripes and noise:** Series S only. A named option for a Series S player, not built.
- **Inf times 0 on mirrors:** needs the fast multiply, which is off.
- **Weather stuck:** a watchdog with chosen limits, not a cause, and not a fault of the picture.
- **Committed-hit guards in replacement programs:** their source's fault is AMD RDNA 4 only.
- **Hair in the sun's hair tiles, water disturbance order:** the title's own settings produce the first; the second is off
  even in their tree.

## Beer RR, Ray Reconstruction guides, water guides, raw shadows: not built

`VICTORY_DLSS_RR=1` here loads and reports Ray Reconstruction and draws nothing (`docs/dlss.md`, "Ray Reconstruction").
Their raw reflections need, in this order:

1. Ray Reconstruction that draws: its evaluate call at the title's upscale, with its guides (normals and roughness, diffuse
   and specular albedo, hit distance, the camera matrices).
2. The guides made from the title's G-buffer (their `rr/`: about 2,900 lines).
3. Raw sibling programs of the title's reflection passes, made by the translator (their `lower/rr_raw.rs`), and the runtime
   that binds them and keeps their history (their `rrraw/`: about 11,500 lines).
4. Video memory: their own note says it takes more than Ray Reconstruction alone; the card here has 12 GB.

It changes the picture and adds card time, and the card is the wall (25.7 ms of 26.3). A named option, off, and a feature of
its own if the owner asks.
