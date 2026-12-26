# What the sibling projects published that we lack (22/12)

Read in a bare clone outside this repository: commit subjects of every range below, bodies and diffs of what is in the
tables, a few open pull requests. Nothing of theirs was run, no game run, no replay. Ours is the batch of 22/12
(`bea1e9435`). Numbers are theirs unless said. What was built from it, and the finding made on the way, are in
[findings-siblings-2026-12-22.md](findings-siblings-2026-12-22.md).

## Sources

All the readable ones are GPL-3.0-or-later, so code may be adapted with the source named.

| Project | Read | Since (our last look) | New commits |
|---|---|---|---|
| maren-halv/VIctory-Fast | `da834fefe` | `d95fd17ca`, 27/11 | 7 |
| Kemerd/Broadside-RT (was VIctory-NVIDIA-RT) | main `2ae8887bd`, dev | 27/11 (its history was rewritten) | 110 on main; marked no longer maintained on 11/12 |
| ka1qux/clancy-larp | `d9efb9d6b` | v1.7.8, 12/12 | 560 without merges |
| skuza-oss/vodka | `e71f45ab5` | v0.8.1, 19/12 | 284 without merges |
| MandyFR/mandy | `cfde18e1d` | no dated review; read from 10/12 | 934 without merges, the measured ones only |
| larp-more-better/larp-more-better | `82a3657af` | the review of this morning | none |

Not readable: gamingwithhomie/larp, larpcity/larp, readmet3xt-lab/foxhound and tyr0nsur/Darner (blocked by GitHub
after a takedown notice, 15 to 16/12); Marvisak/VIctory, DexNom, fxceless, myokex, trustno1-coder and ivall/xcl
(blocked the same way, 1 to 3/12); avatarmanz/VIctory-7900XTX, Belobug, codec-d/cool_fox and CNF-Larp (gone). No
mirror of a blocked repository was looked for. FQY55kai/ZJOU-VICTORY (last pushed 27/11) was not read again.

Open pull requests: VODKA has some 1,300, larp-more-better 70, Clancy 11, Mandy 2. An open one is nobody's proof;
only the ones about a crash or a flicker were looked at.

## Frame time and 1 % lows

Nothing here is both proven for this PC (8 cores of one kind, RTX 4070 SUPER, card-bound) and judgeable without the
card, so nothing of it was built.

| Item (source) | Gain and their evidence | Have it? | For us |
|---|---|---|---|
| Recording phases longest first (Clancy `c36dc8941`, `43b986fde`) | 6 fast cores, processor-bound: 49.4 and 56.5 fps against 43.6 and 48.7, a frame 1.4 to 2.8 ms shorter; nothing when the card is the limit | no: `subrender.rs` keeps the title's order | for processor-bound PCs; a hook on the title's task ring and a game run; medium to large |
| The title's thread priorities capped at above normal (Clancy `a5988698e`, `31e13340f`) | 20 threads, two kinds of core: 49.1 and 47.6 against 46.1 and 45.8 fps, p99 26 against 29 to 32 ms. On 16 threads of one kind it cost about 10 fps | no | refused for this PC by their own number; worth a measurement on a hybrid CPU only |
| Translator: one raw load for adjacent constant dwords (Mandy `151243160`) | RTX 3090 with ray tracing: graphics queue p50 -1.0 ms, p99 45.25 to 44.1; RTX 5070 Ti -0.37 ms | not found in `victory-shader` | for the translator branches (`emit/`); predict on our programs before building |
| Translator: paired waves exchange through two buffers in turn (Mandy `626890a0b`) | 4070 laptop +3.4 % fps, RTX 3090 +0.3 %, p99 -0.2 ms, same picture | not found | the same |
| Texture heap compaction and six memory switches (Mandy `52af30334`, `d6b457e5b`) | 8 GB laptop 4070: card memory -277 MB, p99 -8 ms; alone on a 4060 8 GB: -4.5 % fps, +34 ms p99 | alias tiles and compaction in other forms | cards of 8 GB; at 12 GB nothing predicted |
| Holds released and bytes copied outside the submission locks (VODKA `48490e350`, `c54de2c3b`, `0474d9eb1`), AVX2 shadow scan (`01a41319b`) | no number | our structures differ; not compared line by line | a candidate list for a submit-thread profile |
| A thread refused 16 times by a full streaming pool yields (Clancy `920c68eff`) | no number | no | small; `pager.rs` is being changed by another branch |
| Device-removed data off (Clancy `ffbf0bb2c`) | an RX 6650 XT at 18 fps instead of 30 with breadcrumbs on | the player's build keeps the page-fault data only | not the same setting; the cost of ours alone was never measured |
| Storage workers at normal priority on 12 threads or fewer (Clancy `9b2a620ef`) | reads waited 120 to 165 ms on a six-core | yes: normal unless `VICTORY_DSTORAGE_PRIORITY` | nothing to do |
| Ask the working set before `VirtualQuery` in the zeroing-loop emulation (Clancy `9cab924bf`) | 1 to 18 ms a query on blocks of 0.3 to 2 GB | no | processors without `clzero` only, and only the loops the patch leaves |
| Zlib streams inflated whole (Clancy `73a4017ae`) | 1.05 to 1.33 GB/s on one core | no | refused before (under 0.1 ms, `tried.md`) |

## Crashes and wrong pictures

| Item (source) | What and their evidence | Have it? | For us |
|---|---|---|---|
| (ours, met while checking the row on anisotropy) The title's point samplers were drawn bilinear | its converter writes anisotropic point at 1 for a point filter; we took that for anisotropic | yes, a fault of ours | **fixed** ([findings](findings-siblings-2026-12-22.md)) |
| A save is asked again while another program holds its folder (Clancy `d7085e957`, from ReVIctory `330fd13`) | the save is lost on the first refusal; shown here by a test on this Windows | no | **built** |
| Distant windows flicker or vanish at night (Clancy `af36e1977`; VODKA `ae220087f`, players' #3340) | their finding: nothing orders the culling dispatch's writes before the draws that read them; both added a global barrier | our argument clamp does: a draw after a dispatch opens a new window or batch, and its clamp waits on a global UAV barrier before it reads (`indirect.rs::first_wait`, `record_clamp_after`, `indirect/batch.rs`); the draw reads the clamp's output | not shown to apply, not built. Arguments are read without that wait only under `CLAMP_PROVED` (on in `play-defaults.txt`), and it needs a barrier of the title's own that publishes that buffer. A condition on any change that takes the clamp's wait away |
| A pool of 16-byte elements runs out after about an hour (larp-more-better PR 505, issue 345; open) | two sessions of 61 and 69 minutes end at one `int3` | the title's code is the same in ours (decompiler); nothing watches that pool | see the findings file |
| Anisotropic samplers keep point mips (Clancy `d6e5fa8b4`) | our translated shaders' samplers kept them, the title's heap samplers did not | half | **built**; whether the title has such a sampler is not known |
| The title's reactive mask given to DLSS (Clancy `b43a0972f`, `42c7341aa`) | ghosting on particles and glass; no number | no: `fidelityfx_ngx.rs` does nothing with it | picture; needs the card to judge |
| DLSS history started anew after a long gap (Clancy `e942f829e`, VODKA `a73b329eb`, Mandy `8a7b21602`) | smears after a pause or a hitch | not checked | picture; needs the card |
| Ultra global illumination has three empty ranges in the title's table (Clancy `bfe47e6a4`, VODKA `f00685be4`) | reflections and indirect light wrong on Ultra, their reading of the file | no | only if the player picks Ultra; a title patch with facts |
| Shadow tile mark atomic; tile lists read as integers (Clancy `b7b395b5f`, `8fa21c22f`) | a mark lost; wrong tiles | not checked | translator branches |
| A commit refused at the commit limit is asked again (Clancy `6c7390b90`, `64075abf9`) | no number; the idea is from ravana | no | this PC's page files can grow, so it could apply; no refusal in any crash log kept here |
| A present forces only the presenting queue (Clancy `622c50f92`) | another queue ran past a wait that was not met | ours forces the oldest held head when a present is in line (`queue/behind.rs`) | no fault of ours on record; a change of queue order needs its own front |
| A texture alias refreshed after any write of its source (Clancy `e32b60a1e`) | a stale picture through the alias | not compared | barriers, other branch |
| A freed buffer view slot keeps its descriptor while lists live (Clancy `328cc9f4f`) | a list reads a slot turned null | partly (`VICTORY_SLOT_DEFER`, off; counts early frees) | read the counter before building |
| A console line that cannot be written aborts the run (Clancy `c275f418c`) | `println!` panics, and under a hook of the title's that is an abort | no | needs a closed pipe or a full disk; rare |
| A panic in a storage or texture worker strands its waiters (Clancy `424ce1bc9`, `e95627fac`) | a hang | pipelines yes, storage and textures no | no such panic on record; find the panic, not the net |
| Night glass flicker, one gate a lighting part (VODKA `7de8424a4`) | players' #5123 | no lighting parts here | does not apply |
| 48-byte records written at address 0, XAsync blocks reused, null queue handle, sampler fields out of the host's range, storage reads retried | various | yes, all five | nothing to do (their reads wait 6 s and reopen the file, ours 0.25 s) |
| Stale XMem reservations (VODKA `3d4510e6b`), low 4 GiB reserved before drivers load (Clancy `ae6837132`), mip read-back kept until its fence (VODKA `2757e8ca0`), descriptor table carry and heap retry (VODKA `6a6695161`, `3bf6b1258`), relaxed-cast mirror and pool holes (Fast `da834fefe`) | correctness, no numbers | their structures differ or were not compared | no fault of ours points to them |

## Comfort

| Item (source) | Have it? | For us |
|---|---|---|
| Raw mouse taken back after an overlay lets it go (VODKA `ff08ad609`, `e9debac0d`; players' #4069) | no | **built** |
| Queued wheel taps dropped when the wheel turns back (VODKA `c9d12afba`) | no | small, next time the mouse is touched |
| Anisotropy floor, 16x for world samplers (Clancy `305adda7f`, VODKA `951d0324e`) | `VICTORY_FORCE_ANISO`, off | a player's option already |
| Kemerd/Broadside: DLSS 5 neural rendering, small-PC launcher, stream pacing (off) | no | not wanted or off in theirs |
| Fast: its DXR lighting parity, FSR HUD | our RT differs | nothing to take |
| Launchers, photo, HUD layouts, mods, translations | not read | |

## Not read

AMD, Intel, Linux and Wine commits; launcher and overlay commits; the bodies of most commits outside the tables; all
but a handful of the open pull requests; Mandy's commits without a measured number beyond their subjects from 18/12.
