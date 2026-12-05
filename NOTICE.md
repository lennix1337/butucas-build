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

The streamed-memory allocator and the texture band choice (`VICTORY_STREAM_PAGER`, `VICTORY_TEXTURE_DROP`) are ported
from the fork CNF-Larp by recklessfish, as are the reserved buffers and the pieces of streamed geometry
(`VICTORY_PIECES`, not wired yet), the card memory budget of the mip port (`cardmem`), its host textures cut from this layer's pool (`texheap`), the card-only mip levels and loaded textures under handles (`mips`, with `VICTORY_STREAM_PAGER`) with the front end that replaces the title's mip functions (`apps/victory/src/mips.rs`), the registry of their host textures (`texevents`, the handle part only), the drain of their copies (`host/mips_queue`), the detiling of levels into upload memory (`texture::detile_into`) and the transient buffers' destinations in the storage queue (`victory-hle` `dstorage`).
CPU copy-back replacement, video plane statements and heap capacities (`VICTORY_COPYBACK`, `VICTORY_VIDEO_PLANES`,
`VICTORY_CAPACITIES`) are ported from **CNF-Larp** by recklessfish.

Not covered by that licence: NVIDIA's DLSS, Streamline and Reflex files, which are NVIDIA's, are not in this repository and are loaded at run time.
Cargo dependencies keep their own licences.

This is a modified version. It was changed from November 2026 on; what was changed and when is in
[docs/findings.md](docs/findings.md) and [docs/tried.md](docs/tried.md). It is published as one commit, without the earlier history.
