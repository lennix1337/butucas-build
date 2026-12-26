# Credits and licences

This work is licensed under GPL-3.0-or-later ([LICENSE](LICENSE)). It stands on the work of others. Those whose commits it
contains are named in [CONTRIBUTORS.md](CONTRIBUTORS.md), and the READMEs of the lines it comes from are kept in [docs/README-upstream.md](docs/README-upstream.md),
[docs/README-foxhound.md](docs/README-foxhound.md) and [docs/README-fxceless.md](docs/README-fxceless.md):

- **VIctory** by Marvisak and its contributors: the loader, the runtime services, the Direct3D 12 back end, the shader recompiler.
- **foxhound** by readmet3xt-lab; **VIctory-NVIDIA** by trustno1-coder; **VIctory-NVIDIA-RT** by Kemerd; **victory-fork** by fxceless;
  **VIctory-7900XTX** by avatarmanz; **cool_fox** by codec-d; **VIctory** by DexNom; **VIctory-Belobug-AMD** by Belobug; **Mandy**; and the
  others those READMEs name.
- **CNF-Larp** by recklessfish: three of the places where the title's constant blocks are asked for 256 bytes
  (`VICTORY_CB_ALIGN256=1`; the places are facts in `title.toml`).
- **CNF-Larp** by recklessfish: the hooks of the title's descriptor table fills and global table binds, and the reading of its table layouts.
- **CNF-Larp** by recklessfish: more recording threads (the loader's patching, moved data and replay thunks, and their use in
  `apps/victory/src/subrender.rs`) and the other parts ported from it.
- **CNF-Larp** by recklessfish (GPL-3.0-or-later): host hardware ray tracing (`rt.rs`, `bvh.rs`,
  `sparse.rs`) and the replacement shaders' mechanism (`VICTORY_SHADER_REPLACE`).
- **CNF-Larp** by recklessfish (GPL-3.0-or-later), from its release at commit `1c2a608`: the data of
  `compat/rt_sites.toml` (where programs walk ray-tracing structures), `compat/rt_walkers.txt` (the walkers' hashes and
  names) and `compat/subrender.toml` (the tables for more recording threads), and the ray-tracing replacement programs
  that a local build packs into its executable (`VICTORY_REPLACE_PACK_DIR`; adapted to this layer's root signature,
  neither their source nor the compiled files are in this tree).
- **Clancy-Larp** (GPL-3.0-or-later), by ka1qux and the contributors named in its
  [NOTICE](https://github.com/ka1qux/clancy-larp/blob/f81d38a8d/NOTICE): adapted DirectStorage file ownership,
  XAsync completion ownership, unaligned pipeline-stream bytecode reads and window close handling.
  Also adapted compact pixel export routing, monitor selection, native VSync and the DXR capability probe.
  Source commits: `82c43071`, `38c9a8d5`, `e4c06ce0`, `35364149`, `82fd0f60`, `9db62779`,
  `b1bfd981`, `c550b2e0`, `c34dd8e5`, `4daf60b7`, `568d8d1f`, `b194d52c`, `2edf4a74`,
  `ae6ab488` (shared refresh ownership adapted to deferred lists), `593f44fa` (sequential XMA indexing),
  `839768dc` (XeSS-FG HUD-less copy state), `76725083` (Vulkan aperture probe, adapted to exact adapter LUID).
  The sequential XMA adaptation includes a local same-address refill guard. The local PSO provenance and shared ownership-observer hooks are not a port of the sibling's BUFOBJ/FED allocator.
  The post-R4 publication-prefix and landing flag-key changes are local adaptations of this tree's queue and relay; they do not constitute a port of the sibling's backing allocator or native compaction path.
  The deliberate raw-mouse prompt activity behavior is adapted from Clancy-Larp commit `248d74bf`; existing GameInput and capture ownership are retained. The optional wave leader ticket prologue is a local translator change.
- **VODKA** by skuza-oss and its contributors (GPL-3.0-or-later): the ports listed in [docs/vodka-ports.md](docs/vodka-ports.md).
  Source commits: `354bac4`, `efcd2ae`, `2bfa923`, `08aa0a4`, `aa9281b`, `c446437`, `ec760fe` (allocator tuning, which had it from
  DarlingLucia), `7132b81`, `658fe2e`, `bcda79b` (from larpcity/larp#3635), `45c0aaf`, `7fc23cf`, `f5377c8`, `30e05ef`, `ad61e45`, `ce75e9b`.
  The water replacement program that a local build packs into its executable is VODKA's as well (`b487da3`; its source
  is not in this tree).

- **larp** (github.com/gamingwithhomie/larp, GPL-3.0-or-later), source commit `82a3657af`: the pattern of the two places
  that hold DLSS multi frame generation to Blackwell cards, and its checks (`crates/larp-gpu/src/mfg.rs`), adapted in
  `crates/victory-gpu/src/mfg/gate.rs` and `mfg.rs`.
- **Universal MFG Unlocker** by dashdogy (github.com/dashdogy/MFG-Unlocker, MIT, Copyright (c) 2026 Michael Robles): not
  in this repository. On RTX 30 and 20 cards its release 1.7.3 is downloaded from its author after the player says yes,
  and loaded at run time. Its DLL also holds program data derived from Intel's XeSS SDK, which its MIT licence does not
  cover and which stays under Intel's terms (the project's `NOTICE.md`).

- **Clancy-Larp** (GPL-3.0-or-later), again: a save's rename asked again while another program holds the folder
  (`d7085e957`, there from ReVIctory `330fd13`), and the point mip filter of anisotropic heap samplers (`d6e5fa8b4`).
- **VODKA** (GPL-3.0-or-later), again: raw mouse input taken back after an overlay lets it go (from `ff08ad609`).
- **tequila** by recompdev (github.com/recompdev/tequila, GPL-3.0-or-later), read at `520ac57d5`, adapted and rewritten
  here: the pairing of the motion task's node lock (`41e52f4`, `victory-loader/src/node_lock.rs`); a pad press kept between
  two title reads (`191058d`, after larpcity/larp `a5be5808`; `gameinput/taps.rs`); the order of real-time streaming reads
  (`9375e00`, after VODKA `e06be485` and `3336f7ce`; `dstorage.rs`).
- **larp-more-better** v0.6.3 (GPL-3.0-or-later), ported into tequila by Whiskey (`nerofrizzy`, `00fedb5`), adapted here:
  the larger pool of job contexts, its factor and the hook on the pool's size lookup (`apps/larp/src/jobpool.rs`,
  `crates/larp-game/src/hooks.rs`; `victory-loader/src/title_pools.rs`). The wait tequila added later (`12b3d9d`) is not taken.
- **Tequila** (github.com/recompdev/tequila, GPL-3.0-or-later), by recompdev: no heap made under the reserved buffers'
  lock (`34711ee`), and the ideas, written anew here, of keeping what recent use needed (`d8ec9d4`), of making card memory
  ahead (`5118fb6`, `2373360`), of destroying no heap on a frame's thread (`2fa71e6`, there from VODKA) and of keeping the
  card awake behind menus, with its measurement (`accf510`).

- **Tequila** (github.com/recompdev/tequila, GPL-3.0-or-later) by recompdev, with nerofrizzy and the others its
  `ATTRIBUTION.md` names, read at `520ac57d5`: the hand-written replacement programs of its `shaders/replace` that a
  local build can pack into its executable (adapted to this layer's root signature by
  `scripts/compile-replace-shaders.py`; neither their sources nor the compiled files are in this tree) and the shapes of
  their sidecar files that the script reads (`b2c6155`, `630508d`, `89c9817`, `8917faa`, `337da2c`, `3e5c6c8`, `9c0cd54`).
  Its lamp shadow tile fix (`2339fcd`) is VODKA's, by hodenbaer (`2d978926`), and the two group barriers of its
  checkerboard shadow trace (`9c0cd54`, from larp-more-better v0.6.3, GPL-3.0-or-later) are in the text of the local
  pack.
- **Tequila** (github.com/recompdev/tequila, GPL-3.0-or-later) by recompdev, which stands on VODKA and larp-more-better:
  adapted and rewritten to this tree, the driver's command memory taken at the start (from `eed2bc6`;
  `VICTORY_COMMAND_MEMORY_AHEAD`, off). Its hand-written replacement programs are not in this tree.
- **tequila** (github.com/recompdev/tequila, GPL-3.0-or-later) by **recompdev** and **Xmarc**, from its v0.6.0 (`520ac57d5`),
  adapted to this tree: a read back that writes only the region copied, at its corner (`4c2fc50`, `702ab48`); constant
  buffers read at computed offsets kept out of root views (off unless asked), and zeros for a read at a fixed offset past a root view's
  end (`a777eb6`, `abfdbaa`, `24d0938`); a heap slot made again when its memory gets another host copy (`e50b3a2`);
  SDR after a refused HDR10 swap chain (`8857803`, there from VODKA `72eb4356` and `39d5729d`, by man4red). For the
  replacement programs a local build packs (not in this tree): one decision a tile in the
  lamps' shadow programs (`2339fcd`, there from VODKA `2d978926`, by hodenbaer) and a ray start of 0 or more
  (`844d2b4`, there from VODKA v0.7.0), and nine local shadow samples averaged (`6e6c3fd`).

The streamed-memory allocator and the texture band choice (`VICTORY_STREAM_PAGER`, `VICTORY_TEXTURE_DROP`) are ported
from the fork CNF-Larp by recklessfish, as are the reserved buffers and the pieces of streamed geometry
(`VICTORY_PIECES`, wired to certified buffer hooks, now shared with the local diagnostic observer), the card memory budget of the mip port (`cardmem`), its host textures cut from this layer's pool (`texheap`), the card-only mip levels and loaded textures under handles (`mips`, with `VICTORY_STREAM_PAGER`) with the front end that replaces the title's mip functions (`apps/victory/src/mips.rs`), the registry of their host textures (`texevents`, the handle part only), the drain of their copies (`host/mips_queue`), the detiling of levels into upload memory (`texture::detile_into`) and the transient buffers' destinations in the storage queue (`victory-hle` `dstorage`).
CPU copy-back replacement, video plane statements and heap capacities (`VICTORY_COPYBACK`, `VICTORY_VIDEO_PLANES`,
`VICTORY_CAPACITIES`) are ported from **CNF-Larp** by recklessfish.

- **Tequila** (github.com/recompdev/tequila, GPL-3.0-or-later), by recompdev and the others its `ATTRIBUTION.md` names,
  for what the player touches: read-backs that land only what the copy wrote (from `4c2fc50`, `702ab48`), pad presses
  kept between two of the title's reads (from `191058d`; its taps come from larpcity/larp `a5be5808`), the turn back of
  the mouse wheel (from `a8b9333`, there from VODKA `48246e66` and `c9d12afb`) and the card kept busy behind a menu
  (from `accf510`), each rewritten to this tree.
The lamp-shadow programs of a local build's replacement pack join the two halves of a tile's wave and read the atlas entry
by lane: from **VODKA** `2d978926` by hodenbaer (their pull request 2460) as **Tequila** by recompdev carries it
(`2339fcd`), both GPL-3.0-or-later (the sources are outside this tree). The two group barriers of its checkerboard
shadow-ray program are **larp-more-better** v0.6.3's native mend (GPL-3.0-or-later) as **Tequila** carries it
(`9c0cd54`, committed by nerofrizzy).

Not covered by that licence: NVIDIA's DLSS, Streamline and Reflex files, which are NVIDIA's, are not in this repository and are loaded at run time.
Cargo dependencies keep their own licences.

This is a modified version. It was changed from November 2026 on; what was changed and when is in
[docs/findings.md](docs/findings.md) and [docs/tried.md](docs/tried.md). It is published as one commit, without the earlier history.
