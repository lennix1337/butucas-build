# Credits and licences

This work is licensed under GPL-3.0-or-later ([LICENSE](LICENSE)). It stands on the work of others. Those whose commits it
contains are named in [CONTRIBUTORS.md](CONTRIBUTORS.md), and the READMEs of the lines it comes from are kept in [docs/README-upstream.md](docs/README-upstream.md),
[docs/README-foxhound.md](docs/README-foxhound.md) and [docs/README-fxceless.md](docs/README-fxceless.md):

- **VIctory** by Marvisak and its contributors: the loader, the runtime services, the Direct3D 12 back end, the shader recompiler.
- **foxhound** by readmet3xt-lab; **VIctory-NVIDIA** by trustno1-coder; **VIctory-NVIDIA-RT** by Kemerd; **victory-fork** by fxceless;
  **VIctory-7900XTX** by avatarmanz; **cool_fox** by codec-d; **VIctory** by DexNom; **VIctory-Belobug-AMD** by Belobug; **Mandy**; and the
  others those READMEs name.
- **CNF-Larp** by recklessfish: three of the places where the title's constant blocks are asked for 256 bytes
  (`VICTORY_CB_ALIGN256=1`; the places are facts in the title folder, not in this tree).
- **CNF-Larp** by recklessfish: the hooks of the title's descriptor table fills and global table binds, and the reading of its table layouts.
- **CNF-Larp** by recklessfish: more recording threads (the loader's patching, moved data and replay thunks, and their use in
  `apps/victory/src/subrender.rs`) and the other parts ported from it.
- **CNF-Larp** by recklessfish (GPL-3.0-or-later): host hardware ray tracing (`rt.rs`, `bvh.rs`,
  `sparse.rs`) and the replacement shaders' mechanism (`VICTORY_SHADER_REPLACE`).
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

The streamed-memory allocator and the texture band choice (`VICTORY_STREAM_PAGER`, `VICTORY_TEXTURE_DROP`) are ported
from the fork CNF-Larp by recklessfish, as are the reserved buffers and the pieces of streamed geometry
(`VICTORY_PIECES`, wired to certified buffer hooks, now shared with the local diagnostic observer), the card memory budget of the mip port (`cardmem`), its host textures cut from this layer's pool (`texheap`), the card-only mip levels and loaded textures under handles (`mips`, with `VICTORY_STREAM_PAGER`) with the front end that replaces the title's mip functions (`apps/victory/src/mips.rs`), the registry of their host textures (`texevents`, the handle part only), the drain of their copies (`host/mips_queue`), the detiling of levels into upload memory (`texture::detile_into`) and the transient buffers' destinations in the storage queue (`victory-hle` `dstorage`).
CPU copy-back replacement, video plane statements and heap capacities (`VICTORY_COPYBACK`, `VICTORY_VIDEO_PLANES`,
`VICTORY_CAPACITIES`) are ported from **CNF-Larp** by recklessfish.

Not covered by that licence: NVIDIA's DLSS, Streamline and Reflex files, which are NVIDIA's, are not in this repository and are loaded at run time.
Cargo dependencies keep their own licences.

This is a modified version. It was changed from November 2026 on; what was changed and when is in
[docs/findings.md](docs/findings.md) and [docs/tried.md](docs/tried.md). It is published as one commit, without the earlier history.
