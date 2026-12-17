# Xbox RDNA2 Wave64 → NVIDIA Wave32 DXIL & PSO Pipeline Reference

Use this reference when editing `crates/victory-shader/` (`emit/lower.rs`, `emit/wave.rs`, `emit/mod.rs`, `emit/bitcode/`, `resource.rs`, `structure.rs`, `ir.rs`) or `crates/victory-gpu/src/pipeline/` (`library.rs`, `host.rs`, `make.rs`).

## 1. Translation Pipeline Overview

1. `ir::build` — native GCN/RDNA2 (GFX10) instructions → SSA IR (1:1).
2. `structure` — eliminates `EXEC`: lane masks become per-lane booleans, wave-wide mask tests become per-lane branches, vector ops keep guards only where lanes can enter with `EXEC == 0`.
3. `resource` — traces descriptors and scalar memory addresses to root parameters (table, heap, root descriptor, constant); resolves waterfall loops (`v_readfirstlane_b32` / `v_cndmask_b32` / divergent if-else) into single-pass non-uniform heap indexing.
4. `emit/{wave.rs,lower.rs,lower/,mod.rs,bitcode/}` — lowers symbolic whole-wave sections and instructions into SM 6.6+ DXIL bitcode validated by `emit/validator.rs`.

## 2. RDNA2 Wave64 → NVIDIA Wave32 Pitfalls

NVIDIA Ada/Blackwell GPUs expose `WaveLaneCountMin = 32, WaveLaneCountMax = 32`. Console shaders assume 64-lane lockstep waves (`EXEC` is `u64`).

### Guard & join-edge soundness (`resource.rs`, `structure.rs`)
- **Always include per-instruction lane guards (`lanes.guards[b][i]`) when pruning dead join edges** in `resource::Tracer::descriptor()` and `live()`. Omitting them under Wave32 `without_early_outs` drops valid compute shaders (e.g., transmission prefilter mips), zeroing downstream buffers and producing black squares / broken dual-source blending.
- **Keep `VICTORY_WAVE_WIDE` off by default:** naive loop widening to emulate 64 lanes across dual warps risks infinite loops and GPU TDRs on NVIDIA.
- **Scalar-copied wave64 masks:** when a shader saves `EXEC` into scalar copies and restores it later, preserve the mask tracking across the restore (`20baee1`); truncating upper 32 bits corrupts ballots and `FirstBitLow` / `cttz` scans.

### Whole-wave symbolic sections (`emit/wave.rs`)
- Code between `s_or_saveexec -1` (or `s_nand_saveexec 0`) and mask restore executes across inactive lanes to implement HLSL reductions and prefix sums (`v_cndmask` identity fill → DPP / `v_permlanex16` / `v_readlane`).
- Lower these symbolically into native DXIL wave intrinsics (`WaveActiveSum`, `WavePrefixSum`, etc.) so NVIDIA executes them natively in Wave32 without cross-warp emulation.
- Respect non-associativity of FP16 (`v_add_f16` / `Op::AddH`): only fold balanced buddy trees (`buddies()`).

### Pixel shader helper lanes & quad operations (`emit/lower.rs`, `emit/mod.rs`)
- Helper lanes (inactive pixels kept alive in $2 \times 2$ quads for `ddx`/`ddy`/texture LOD) do **not** participate in standard wave reads on all hardware/modes, causing square holes and dashed edges in shadow/post-process shaders when lowered as generic wave intrinsics.
- **Rule:** Lower intra-quad `ds_swizzle`, `quad_perm`, and pixel `DPP8` moves whose sources stay inside the same $2 \times 2$ quad directly to DXIL quad operations (`QuadReadAcrossX`, `QuadReadAcrossY`, `QuadReadAcrossDiagonal`, `QuadReadLaneAt`).
- Verify helper-lane semantics with `crates/victory-shader/src/emit/helper_lane_tests.rs`.

### Typed integer buffer ops (`d16` vs general typed loads)
- On NVIDIA D3D12, typed integer views (`VIEW_INTEGER` / `VIEW_SIGNED`) require integer DXIL buffer ops (`bufferLoad.i32` / `bufferStore.i32`) for `buffer_load_format_d16_*` and `buffer_store_format_d16_*` (facial deformation / wrapped meshes).
- **Scope rule:** Restrict typed integer branching strictly to `d16` format loads/stores. Broadening it to non-`d16` typed loads causes shading regressions and invalidates the `VICTORY_TRANSLATOR` shader cache.

### Known math & resource traps already solved (do not regress)
- DXIL `Log` is base 2 (affects cube-map reflections / LOD).
- Normalized buffer format codes must match exact step alignment (off-by-one corrupts materials).
- Ray-tracing dispatch flag distinguishes thread counts vs group counts (mismatch misses every ray).
- **Low-ROI shader micro-opts already measured as noise (<1 ms total):** wave-size tweaks, FMA, fast reciprocals, `VICTORY_SHADER_OPT=127` (4-dword scalar loads), `VICTORY_RDNA_FLOAT` (0.8 ms). Focus shader work on **correctness, Wave32 coverage, and avoiding dropped pipelines**, not micro-peepholes.

## 3. PSO Stutter & `ID3D12PipelineLibrary` (`pipeline/library.rs`, `pipeline/host.rs`)

PSO compilation on first encounter caused 200 ms+ p99 frame spikes (270–660 s of sessions).

### Hard invariants in `pipeline/library.rs`
1. **Keep the mapped file handle open (`VICTORY_LIBRARY_HANDLE=1`, default):** `ID3D12PipelineLibrary` points directly into the memory-mapped blob (`VICTORY_LIBRARY_MAP=1`, saves ~1.35 GB private RAM vs heap read). Saving writes a new file and renames over the old path. If the old file handle is closed, Windows zeroes evicted pages on re-fault → NVIDIA driver receives a zeroed PSO blob → instant `DXGI_ERROR_DRIVER_INTERNAL_ERROR` TDR.
2. **Thread-safe parallel loads without a global lock (`VICTORY_LIBRARY_LOCK=0`, default):** D3D12's pipeline library is internally thread-safe; serialize only concurrent loads of the *exact same* pipeline name (`same_name`). A global mutex starved 8 workers (87–96% lock wait).
3. **Cache key integrity:** Hash translated DXIL bytes + host root signature + graphics state so any translator change cleanly misses instead of loading stale PSOs; preserve cache compatibility when editing `emit/` unless a translator bump is intentional.
4. **Warm-up workflow:** Pre-compile pipelines used in prior runs with `victory warm --used` after driver updates or translator changes, and reserve a fraction of worker threads for slow PSOs so loading/streaming does not stall gameplay.

## 4. Shader Verification Commands

- Fast unit suite (no game dump needed):
  ```powershell
  cargo test -p victory-shader --locked
  ```
- Validate translated shaders & host PSO creation against a user-supplied dump (outside repo):
  ```powershell
  target\diag\victory.exe translate --jobs 1 --validate --pipelines <shader_path>
  ```
- Compare shader variants turn-by-turn on a recorded frame:
  ```powershell
  target\diag\victory.exe replay <capture_dir> --retranslate <out_dir>
  target\diag\victory.exe replay <capture_dir> --compare --shaders <dir_a> --shaders-b <dir_b>
  ```
- Dump DXIL for a failing pipeline in replay (to a folder outside the repo):
  ```powershell
  target\diag\victory.exe replay <capture_dir> --dump <pipeline_name_substr>
  ```
