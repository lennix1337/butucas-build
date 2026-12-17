# Native upstream review follow-up — 2026-12-12

Sources: LarpCity/Larp main `4be145aa9e9d46584297523860a56adea0e145de` (973 commits in the inventory since v1.3.1), Clancy-Larp main `2586a0c646d494143de91ed3f7c3fa8a84c76c93` (46 since v1.7.8). The commit inventories and recent PR metadata are retained outside the repository. This is a targeted review of relevant memory, graphics, shader and streaming changes, not certification of every upstream commit.

## Native adaptations

| Source | Local change |
| --- | --- |
| Larp #6124 | Construct BLAS live snapshots directly and retain each shared backing once; preserve per-BLAS range/lease/span ownership. Drop displaced cache ownership outside locks. |
| Larp #6276, #6291 | Move mip zero allocation and shadow RAM query out of global critical sections, rechecking shadow ownership before eviction. |
| Larp #4448 | Copy mip bytes outside the global lock while retaining the staging owner and COM resource; reuse existing footprints. |
| Clancy #32, #35 | Use exact BC7 anchor mask; retain mip barrier vector capacity without changing barriers or order. |
| Larp #5970 | Resolve homogeneous resource-heap composite descriptor stride through the actual selected index. Mixed/unknown origins retain the old path. |
| Larp #6294 | Existing implementation; additional permlane-only PSV regression. |
| Larp #6123 | Early CPU fence settling does not initialize the GPU host. |
| Larp #6285 | Certify deferred rectangle piece generation and bounds; invalidate before pager reuse/decommit, retaining existing zero fallback on failed reads. |
| Larp #6324 | Share the zero CBV for missing root CBVs; retry allocation failures on later frames. Fail closed on unresolved unbounded SRVs or missing required stride heaps rather than binding stale state. |

## Already covered or not directly transferable

- Existing native equivalents include #3035, #6267, #2416, #6050 (opt-in), #6358, #3832, #6369, #6288 and the relevant Clancy #31/#34/#35 mechanisms.
- #6272's reported multi-GB saving depends on an upstream alias pool absent locally. The native placed-resource lifetime and alias barrier proof is not established. #6273 uses different physical ownership. #6282 is UMA-specific. #6367 and #6195 target different zero-buffer/reaper paths. #3056 targets a different diagnostic storage structure. #5708 did not demonstrate private-commit reclaim. Do not infer GiB savings from these.
- Clancy's dense 40-bit directory adds memory; its unbounded TLS scratch retention is not an automatic RAM win. #6390 compiler caps and #6316/#6315/#6286 synchronization changes lack local performance or ordering proof.
- #6164/#6313/#6234/#6302 use title-specific replacement/fixture mechanisms, not proven native fixes. #4114 and #5982 require local convergence/descriptor proofs. #6284/#6235 are not locally benchmarked. #6391/#6204/#5655 are Wine-specific. #6364 retains decoded BLAS indices and assumes unchanged geometry contents; skipping update-size production conflicts with local exact generation receipts. #6248 lacks local descriptor evidence. #6127 resolution clamp is excluded by fidelity requirements.
- Clancy HDR sanitization and positive ray TMin floor change valid shader/ray results. Ray Reconstruction and late warp require verified guide resources, camera and lifecycle semantics. They are not enabled by this review.

No game-derived replacement assets imported. No speculative barrier/fence removal, quality/resolution reduction, or RT enablement. No measured gameplay RAM, VRAM, FPS, or visual improvement is claimed. Shader translation changes require cache requalification before a new player build is deployed.

## Validation

51 targeted tests passed (four ignored). Clippy passed for victory-gpu, victory-hle, victory-shader and victory-formats with all targets and warnings denied. Asset policy passed (898 files); git diff --check passed. No gameplay capture or new player executable was produced in this pass.
