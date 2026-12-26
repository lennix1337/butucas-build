# claude/session-growth (22/12): what grew in the 36-minute session of 20/12 (log, flight files and code; no game run)

Measured in the player's log (Series X, 1440p, 2x frame generation):

- The card: 7,983 MB at 46 s, 9,436 at 8 min, 10,104 at 15 min (budget 11,562), over the budget at 36 min
  (Streamline says so). Non-local D3D memory stayed at 2.6 to 2.8 GB: our copies in the PC's memory did not grow.
  Commit went from 21.0 to 26.9 GiB; card bytes are charged to commit one for one, so the card's 3.6 GB is most of it.
  The title's stream pager went from 1,584 to 2,641 MB.
- The one owner the log sizes: the heaps of the streamed geometry's pieces, 128 MB while loading, 968 MB at 4 min,
  1,276 to 1,332 from 6 to 30 min, 1,452 at 32 min, 1,748 at 36 min (1,356 taken). It follows the pieces alive (116,686
  at the end against 25,070 six minutes before), which go up and down with the scene: growth, not a leak.
- Host ray structures alive: 1,015, 1,735, 1,670: flat. The sweep's texture pass took 4 to 7 ms a second from 8 to 36 min.

By the code, each owner looked at has a rule that lets it go. What is kept on purpose, and so can rise in a long
session: host textures a title descriptor slot still shows (a released mip handle's texture too, until the title writes
the slot again); mip textures kept by name while the card is under its target; texture heaps, which go back only whole;
empty texture heaps while the card is under 82% of its budget (two spares stay above that, none at the budget); host pipelines while the card is under its pressure mark (idle ones go after 30 s past it: `VICTORY_PIPELINE_IDLE_S`,
`VICTORY_PIPELINE_IDLE_PRESSURE`, both on for a player); title texture records
(a few hundred bytes each, for the run); the by-address arena's chunks (under 2 GB).

Not known: how the 3.6 GB divides between these. No line of that build named the owners. `E-GPU-MEMORY-OWNERS`
(`host/owners.rs`, every three minutes and at a severe drop, in every build) does: read the first and last of a long
session and take the difference. "the rest" is what no owner of ours counts (the driver, Streamline, ray tracing's
scratch, buffers of their own).

One reference leak found on the way, in a path the player runs (`VICTORY_AMBIENT_FAST=1`): `ambient.rs` `uav_barrier_of`
cloned the resource into a barrier that never released it. It held little: two of its buffers live for the run anyway,
and of the third only the smaller one from before each growth of the image stayed.

## claude/session-vram (22/12): what each kept thing can hold, and what was left alone

No game run. The judged items, with the numbers there are:

- **The title's pool budget [code].** `0x142479690` sets it at start by console model, whatever the PC's card: 6,236 MB
  on Series X, 3,977 MB on Series S (`0x149c3e060`; ten category budgets at `0x1498d26e0`, the largest 1,855 and 1,029
  MB). Levels are picked against what is free in it (`0x143e44840`: budget less used less one more count at
  `0x1498cc298`, into `0x143e44d50`), and when they do not fit, `0x143e45000` walks a list from the low-priority end and
  lowers the levels of those entries until the deficit is covered. That this list is the texture streamer's is an
  inference. If it is, a lower budget does not only cache less: where it binds, the title draws coarser levels. Not
  lowered, and `VICTORY_STREAM_BUDGET_MB` stays off. Where it does not bind it gives nothing back.
- **What its used count holds [code].** The writers of `0x1498d26d8` are the allocator the pager replaces (the resource
  maps' chunks, the CPU's as well as the GPU's, and the 64 KiB pages of the small ones) and the pair `0x14221c0c0` /
  `0x14221c130`, by which the mips' level changes add and give back (`0x1443c50a0` adds in 64 KiB units). So the pool is
  not card memory, and the pager's `MB handed out` is a part of it: the rest is the mip levels at the console's sizes.
- **Whether the title's filling can outgrow this card is not known.** No line says how full the pool was in the
  36-minute session, or how much of the hand-outs reaches the card. No hand-out was refused for the budget (37 pager
  lines, all `0 budget`).
- **Targets, kept textures, geometry.** `data-run-rec-k/last-diag.log` in the data folder (19/12, 21:10 to 21:13 by its
  stamps; the frame recorder on, so the up queue off; pieces on), at its end: card 7,851 MB of a budget of 11,229, and
  render targets 1,325 MB in 656 textures (`copystat`, `memory of textures`; 1,323 to 1,325 from 50 s on); texture heaps
  2,240 MB, 1,741 taken, of which the kept cache 435 under a cap of 438 (`mip cache cap`: `pool_heap_bytes`,
  `pool_taken_bytes`, `kept_bytes`, `cap_bytes`; the cap is a twenty-fourth of the target, between 128 and 512 MB);
  geometry heaps 1,152 MB, 1,044 taken (`pieces:`); windows shown by descriptor slots 120 MB (`windows outside
  buffers`) and CPU-mapped blocks 264 MB (`card memory the CPU maps`). In `data-run-rec-d/last-diag.log` (19:22 to
  19:25, an executable that refused `VICTORY_PIECES` with the recorder) those last two were 2,858 and 3,216 MB: with
  pieces on, as the player runs, they are not held.
- **Textures only a slot still shows.** Size not known: the slot holds the resource after the `Hosted` is gone, and
  no count set it apart. Not let go: between a handle's release and the title's write over the slot nothing of ours proves no
  list reads it, and a null view there would be a black texture where the console showed the old bytes. It is bounded
  by the slots the title has, not by time.
- **Texture heap holes** (499 MB in rec-k, about 240 of them in partly filled blocks and the rest empty blocks; 19 to
  502 MB at the end of the nine logs `rec-b` to `rec-k`, runs of 1.7 to 3.3 minutes) already have their compaction on
  (`VICTORY_MIPS_COMPACT=1`). Above 82 % of the card's budget (a card of 12 GiB or less) only two spare empty blocks
  stay, and none at the budget. **Geometry heap slack** (392 MB at 36 minutes, ray tracing's pieces and the one spare of
  128 MB inside it) is free space the next pieces take; smaller heaps were not built: with no trace of which chunks were
  live, no figure for what they would return.

Nothing was found that is both safe by the code and known to return memory, so nothing that frees was built. The card
cost of our copy against the console's bytes (alignment, padding, twins) was not measured. Added, for the next long
session: the pager's line once a minute ends in `the title's pool N MB of M MB`, and `E-GPU-MEMORY-OWNERS` says `N mip
textures alive (MiB)`. Read the first and last of each, and read them so:

- `the title's pool` less `MB handed out` (same line) is the mip levels at the console's sizes. The pool alone rises
  with the hand-outs too, CPU chunks included, so its rise says nothing of levels.
- `mip textures alive` less the kept (both on the owners line) is our card bytes for them. Against the figure above it
  reads high for us: alive also holds the loaded textures, whose console bytes are among the hand-outs. If both rose
  together, the title holds more levels; if only ours rose, look at what the layer keeps.
- `texture heaps held` (bytes taken in the blocks, free space not counted) less mip textures alive less title-filled is
  a floor under what else lies in the blocks, released textures a slot still shows and those waiting to be let go among
  it. It is loose: textures too large for a block are subtracted and were never in the first figure, and a result under
  zero says nothing.
