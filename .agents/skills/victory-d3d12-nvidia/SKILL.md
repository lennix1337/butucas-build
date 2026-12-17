---
name: victory-d3d12-nvidia
description: Optimize, debug, and harden VIctory (Xbox Series D3D12.X → host D3D12/NVIDIA RTX compatibility layer in Rust). Use when attacking frame time (submitting thread, GPU time, stalls), RAM/VRAM residency or OOM/paging on NVIDIA GPUs, CPU-GPU coherency (write-watch, in-place/port heaps, lazy copyback), command lists/allocators/barriers/ExecuteIndirect, bindless descriptors, RDNA2 Wave64 → NVIDIA Wave32 DXIL shader translation, PSO library stalls, DLSS/NGX upscaling, or unsafe Rust/COM/VEH soundness and TDRs.
---

# VIctory — D3D12 / Rust / Xbox → NVIDIA Engineering Skill

Turn measured bottlenecks in `victory-gpu`, `victory-shader`, and `victory-hle` into verified frame-time, memory, and correctness wins on NVIDIA RTX hardware (Ada/Blackwell, 12 GB+ VRAM, 32 GB+ host RAM).

## Workflow

Execute these steps in order. Do not advance past a step until its completion criterion holds.

1. **Locate & check prior measurements.**
   - Run `ripwire` on the target crate/module (`ripwire . --for="<task>"` or `--rank-by=churn-decay`) to map callers and hot symbols before reading large files (`host.rs` is split into `host/`, each child under 3k lines; `lower.rs` is 13k+ lines).
   - Check [docs/findings.md](../../../docs/findings.md) (especially *Measured and not worth it*) and [docs/bug-journal.md](../../../docs/bug-journal.md) so you do not re-implement a reverted or negative-ROI experiment.
   - **Done when:** you name the single wall you are attacking (CPU submit thread, GPU card time, VRAM/commit residency, PSO stall, or shader/visual correctness) and the exact file/symbol budget it owns.

2. **Load only the matching branch reference.**
   - **D3D12 runtime, CPU submit wall, coherency, barriers, descriptors, residency, DLSS:** read [references/nvidia-d3d12-hotpaths.md](references/nvidia-d3d12-hotpaths.md).
   - **RDNA2 Wave64 → NVIDIA Wave32 DXIL translation, helper lanes, quads, `d16`, PSO library:** read [references/xbox-wave64-shader-pso.md](references/xbox-wave64-shader-pso.md).
   - **`unsafe` Rust / COM / VEH soundness, `replay`, `capture.sh` / `abfx.py`, CI & policy gates:** read [references/rust-unsafe-and-measurement.md](references/rust-unsafe-and-measurement.md).
   - **Done when:** every subsystem you will touch has its branch reference loaded.

3. **Design switch-gated and fence-scoped.**
   - Gate behavioral or performance changes behind a `VICTORY_*` env switch (read once via `OnceLock`, documented in a doc-comment at the read site) so `VICTORY_AB` and `scripts/capture/abfx.py` can measure on/off delta in-run.
   - Keep default settings safe until a controlled capture or replay proves the win without visual regression or TDR.
   - **Done when:** the change has a clear kill switch, bounded memory/slot lifetime, and an identified regression test or replay/capture check.

4. **Implement and run narrow → workspace gates.**
   - Follow the soundness rules in [references/rust-unsafe-and-measurement.md](references/rust-unsafe-and-measurement.md) for every `unsafe` block, COM handle, and `VirtualProtect` / write-watch / `OpenExistingHeapFromAddress` boundary.
   - Run targeted crate tests first, then clippy (standard + `--all-features`, `-D warnings`) and `cargo xtask policy`.
   - **Done when:** all unit/device tests, clippy gates, and asset-policy checks pass green.

5. **Measure before claiming a win.**
   - Static code inspection proves soundness only; runtime wins require `victory replay --compare` (GPU-side) or `scripts/capture/capture.sh` + `report.py` / `abfx.py` (end-to-end CPU+GPU+RAM+VRAM+visual).
   - Treat single-run differences under 5% across non-identical scenes as noise; use median p50/p95/p99 and visual inspection (`screen.png` / `replay.png`).
   - Record concrete before/after numbers (or a negative verdict) in `docs/findings.md` or `docs/bug-journal.md`.
   - **Done when:** every claimed speed, memory, or visual improvement is backed by a measured receipt, or explicitly marked `not verified` if no dump/GPU run was executed.

## Ranked Hotspot Attack Map (Highest Leverage First)

Ranked from git churn, `ripwire` centrality, and measured profiles (`de5e4c3` baseline: ~33.5 ms p50 / 50.9 ms p95 / 59.0 ms p99, 11.2 GB private WS, 21.0 GB commit, 8.7 GB VRAM on RTX with DLSS Performance):

| Rank | Bottleneck / Surface | Hot Files | Current Cost / Failure Mode | Primary Attack Lever |
|---:|---|---|---|---|
| **1** | **CPU submit wall & CPU-GPU coherency** | `victory-gpu/src/{host.rs,host/,shadow.rs,shadow/,watch.rs,lazy.rs,port.rs,inplace.rs}` | Submitting thread dominates p50/p95: write-watch scans (~1.3 GB/frame), guard waits (~10 ms), `VirtualProtect` (~4.7 ms), buffer refreshes (~11 ms), 66 MB/frame shader copyback, 1,266 upload ranges | Expand zero-copy `port.rs` (`VICTORY_PORT_POOL` + `xmem::arrange` for multi-run views), mature `lazy.rs` (`VICTORY_LAZY_BACK`) on private buffers, overlap submission prep across 2 pipeline stages, avoid CPU readbacks of GPU-only buffers |
| **2** | **Command lists, allocators & barriers** | `victory-gpu/src/{list.rs,list/thin.rs,list/enhanced.rs,host/card_steps.rs,indirect.rs}` | 36k–67k list calls/frame; NVIDIA driver retains ~0.7 MB per live allocator; conservative enhanced-barrier fallback emits global UAV barriers that stall NVIDIA SMs | Keep peak live host lists/preludes low (`VICTORY_LIST_LAZY`, `VICTORY_PRELUDE_POOL`); narrow `list/enhanced.rs` barrier decoding (scoped buffer/texture barriers instead of global UAV stalls); batch indirect clamps (`VICTORY_INDIRECT_BATCH=2`) |
| **3** | **Bindless descriptor mirroring & dynamic slots** | `victory-gpu/src/{descriptor.rs,descriptor/host.rs,draw.rs}` | ~400k slots checked, ~40k mirrored/frame; dynamic slot exhaustion drops draws on NVIDIA (~262k pool) if retired tables wait for `bury_lag` | Release `Detached` tables immediately on GPU fence completion (`release_tables`), shard locks (`Made` 512 locks + atomic `Slots`), zero-sweep stride/view-kind tracking, avoid lock contention on submit thread |
| **4** | **NVIDIA 12 GB VRAM residency & 32 GB commit** | `victory-gpu/src/{residency.rs,pool.rs,texture.rs,texture/ahead.rs}` | Paging drops frame rate to 3 fps when VRAM hits budget; texture block holes waste GBs; `E_OUTOFMEMORY` aborts Rust on 32 GB hosts; BAR1 CPU read is 0.1 GB/s | Count holes as used & evict emptiest blocks first; separate mild pressure vs `critical_commit` (<1.5 GiB) so world textures & bakes keep uploading; keep `VICTORY_WINDOWS_BAR_MB=0` on 12 GB cards; cap idle pools & staging growth under pressure |
| **5** | **RDNA2 Wave64 → NVIDIA Wave32 DXIL & PSO stalls** | `victory-shader/src/{emit/lower.rs + emit/lower/*.rs,emit/wave.rs,emit/mod.rs,resource.rs + resource/*.rs}`, `victory-gpu/src/pipeline/library.rs` | Wave32 dead-edge pruning drops shaders (`lanes.guards`); helper lanes break quad/DPP8 shadows; 200 ms+ p99 stalls from late PSO builds; unheld library file handle zeroes mapped pages → TDR | Preserve per-instruction lane guards on joins; lower intra-quad DPP8/swizzle to DXIL quad ops; scope `d16` integer branching to `d16` ops only; keep `ID3D12PipelineLibrary` mapped with open file handle + `victory warm --used` |
| **6** | **DLSS / NGX upscaling & `unsafe` soundness** | `victory-gpu/src/{dlss.rs,external.rs,safecopy.rs}`, `victory-hle/src/modules/{fidelityfx.rs,xmem.rs}` | 1,895 `unsafe` sites in `victory-gpu`; ghosting/crashes from DLSS state/jitter/MV mismatch; TDRs from premature resource release or `VirtualProtect` on driver-mapped heaps | Enforce `NON_PIXEL_SHADER_RESOURCE` inputs + `UAV` output + exact jitter/MV sign for NGX; retire host resources strictly behind fence values; never `VirtualProtect` or `GetWriteWatch` memory owned by an active `OpenExistingHeapFromAddress` |

## Non-Negotiable Repo Invariants

- **Asset policy (Rule #1):** Zero game files, extracted tables, shaders, screenshots, or long encoded blobs inside the repo. All derived data lives under `VICTORY_CACHE_DIR` / `VICTORY_DATA_DIR` via `victory_core::ensure_outside_repo`. Verify with `cargo xtask policy`.
- **Hardware reality:** Console uses unified 40-bit memory + RDNA2 Wave64; PC NVIDIA uses discrete VRAM + ReBAR (>1 TiB VA, 0.1 GB/s CPU reads) + Wave32. Every design must account for that split.
- **No blind re-tests:** If an optimization is listed under *Measured and not worth it* in [docs/findings.md](../../../docs/findings.md), only revisit it if a concrete architectural prerequisite changed.
