# NVIDIA D3D12 Hotpaths — VIctory Runtime Attack Playbook

Use this reference when editing `victory-gpu` (`host.rs`/`host/`, `shadow.rs`/`shadow/`, `watch.rs`/`watch/`, `lazy.rs`, `port.rs`, `inplace.rs`, `list.rs`, `list/enhanced.rs`, `descriptor/host.rs`, `draw.rs`, `residency.rs`, `pool.rs`, `texture/`, `indirect.rs`, `dlss.rs`) or `victory-hle` (`xmem.rs`, `fidelityfx.rs`).

## 1. Submitting Thread & CPU–GPU Coherency Wall

On console, CPU and GPU share unified memory; on PC discrete GPUs, every cross-side access costs one of four things: **noticing** title writes (`watch.rs`), **noticing** shader writes (card hashes + CPU compares), **moving** bytes, and **waiting** on fences.

### Proven leverage levers
- **Zero-copy in-place pages (`inplace.rs`, `port.rs`):**
  - Title windows outside buffers (vertex/index/constants, ~1.96 GB across ~4,350 windows) are CPU-write, GPU-read only. Opening a *separate* view of the title's section via `OpenExistingHeapFromAddress1` lets the GPU read directly without write-watch, copies, or guards while keeping the title's own views free to unmap/reprotect.
  - **Next big win in `port.rs` (`VICTORY_PORT_POOL=1`):** watch the frame-rate log line `the pool's windows in place` — if rejections for *"of more than one place"* dominate, implement `xmem::arrange` for the page pool (matching the 32-bit heap strategy) so `XMemMapPhysicalPages` maps contiguous section runs.
  - **Never place GPU-hot title buffers (e.g., skinning) in system RAM:** measured skinning cost was 50.5 ms in sysmem vs 4.5 ms in VRAM (card reads PCIe at ~27 GB/s vs 212 GB/s+ inside VRAM).
  - **Never run card compare/hash passes or tile mappings over an `OpenExistingHeapFromAddress` heap:** causes `DXGI_ERROR_DEVICE_REMOVED`.
- **Lazy shader copyback (`lazy.rs`, `VICTORY_LAZY_BACK=1`):**
  - Shaders write ~66 MB/frame back to VRAM buffers (e.g., a 21 MB buffer touched by 10 fullscreen passes) that the CPU rarely reads.
  - Leaving changed pages in VRAM and protecting title memory `PAGE_NOACCESS` (landing on first CPU fault via `watch.rs` + `safecopy.rs`) removes both the GPU→CPU copyback and the next frame's redundant CPU→GPU upload.
  - **Strict preconditions:** only defer private `PAGE_READWRITE` whole 4 KiB pages with no pending upload and no aliased section view, and only when `VICTORY_SAFE_COPY` is active (kernel `ReadFile` into `PAGE_NOACCESS` fails instead of faulting).
- **Submitting thread pipelining (`host/submit.rs`, `host/card_steps.rs`, `host/send.rs`):**
  - Keep `ExecuteCommandLists` batched (`VICTORY_JOIN_PARTS=8`, `VICTORY_JOIN_COPIES=1`); each submission carries fixed WDDM/driver overhead.
  - Overlap preparing submission `N+1` while submission `N` is being sent; keep retirement drops (`RETIRED`) and list resets off the submitting thread (`host/aside.rs`, `relay`).
  - Keep `card_dirty` scoped strictly to card copies actually touched since last submission, and skip `stale_under_flights` refreshes for ranges no shader can write.

## 2. Command Lists, Allocators & Barriers (NVIDIA Driver Behavior)

### NVIDIA allocator memory retention
- The NVIDIA D3D12 driver retains ~0.7 MB+ of process memory per `ID3D12CommandAllocator` + list created (up to 16 MiB for heavy recording) and does **not** return it immediately on `Reset()` or drop: process RAM tracks the **peak concurrent live lists**.
- **Rules:**
  - Acquire host lists lazily on first recorded command (`VICTORY_LIST_LAZY=1`, including `VICTORY_THIN` worker lists) — never on title list creation or reset.
  - Pool preludes (`VICTORY_PRELUDE_POOL=1`) rather than attaching one per host list.
  - Bound `IDLE` list count and kept scratch bytes via `list::idle_list_budget`; recycle allocators only after their submission fence completes.
  - Do not chase per-allocator shrink hacks without first checking `vmscan.py` and the `host lists given back` diagnostic log line.

### Barriers (`list/enhanced.rs`, `host/texture_states.rs`)
- Every unrecognized enhanced barrier group in `list/enhanced.rs` currently falls back to a **global UAV barrier (`ResourceBarrier` with `pResource = nullptr`)**, which flushes all NVIDIA L1/L2 UAV caches and stalls concurrent SM work across the GPU.
- **Optimization path:**
  1. Inspect logged barrier group shapes (diagnostics in `list/enhanced.rs`) to verify the console's texture barrier stride (currently only `n == 1` is parsed at 64 bytes; `n > 1` falls back to wait).
  2. Elide barriers where `sync_before == 0` or pure read-after-read with no write hazard (`needs_wait`).
  3. Batch multiple host transitions into a single `ResourceBarrier` call (`--merge-barriers` in `replay` measures the headroom first).
  4. When moving host lists to native D3D12 Enhanced Barriers (`ID3D12GraphicsCommandList7::Barrier`), keep Sync/Access/Layout minimal (avoid `D3D12_BARRIER_SYNC_ALL` and `D3D12_RESOURCE_STATE_GENERIC_READ` over-flags) and preserve `replay` recorder support (`docs/replay.md` notes enhanced barriers are not recorded yet).
  5. Always strip console-only state bits (`host::pc_state` masks `0x01ff_ffff`; `host::texture_state` strips buffer-only bits `0x1 | 0x2 | 0x100 | 0x200`).

### `ExecuteIndirect` & Argument Clamps (`indirect.rs`, `indirect/batch.rs`)
- Batch indirect argument clamp dispatches (`VICTORY_INDIRECT_BATCH=2`) so clamp barriers run once per batch instead of per draw.
- Keep `VICTORY_INDIRECT_REST=0` so a single oversized indirect record does not exhaust a list's budget and zero out subsequent draws (cause of outdoor geometry/tree flicker).
- Never exceed 65,535 dispatch groups per dimension (causes blocky patches on host D3D12).

## 3. Bindless Descriptors & Dynamic Slot Lifetimes (`descriptor/host.rs`, `draw.rs`)

- Shaders directly index host shader-visible heaps at the title's slot indices (`Tier 2/3` allows up to 1,000,000 CBV/SRV/UAV descriptors; Sampler heaps cap at 2,048).
- **Zero-contention design:**
  - Keep dirty-slot tracking lock-free (`Slots` atomic bitset) and per-slot rebuild locks sharded (`Made::LOCKS = 512`). A single heap lock previously stalled worker threads for 5+ ms/frame.
  - Cache view-kind/stride metadata (`SLOT_TABLE_STRIDES = 252`, `heap_strides`) to avoid rescanning unchanged tables.
- **Preventing NVIDIA dynamic descriptor slot exhaustion (~262k dynamic pool):**
  - Call `Detached::release_tables()` immediately upon GPU fence completion — never hold dynamic descriptor slots across `bury_lag()` (16 submissions).
  - On dynamic slot exhaustion in `draw.rs`, retry via `settle_for_fence()` before dropping a draw.
  - Keep pending bake slots (`prepare_bake_slot` / `publish_uploaded_slot` / `flush_for_bake`) immune to premature overwrite with `neutral()` until their synchronous upload completes.

## 4. NVIDIA 12 GB VRAM Residency, ReBAR & 32 GB Host Commit (`residency.rs`, `pool.rs`, `texture/`)

### Measured NVIDIA RTX hardware facts (RTX 4070 SUPER / 5090)
- **BAR1 / ReBAR bandwidth asymmetry:** CPU write via BAR ≈ 22 GB/s; CPU write sysmem ≈ 25 GB/s; **CPU read via BAR ≈ 0.1 GB/s (200x slower!)**; GPU read sysmem over PCIe ≈ 27 GB/s; GPU VRAM-to-VRAM copy ≈ 212 GB/s+.
- **40-bit VA barrier:** NVIDIA maps BAR above 1 TiB (`> 0x100_0000_0000`), while Xbox title descriptors and BVH builders assume 40-bit addresses. Therefore `VICTORY_WINDOWS_BAR_MB` cannot give direct zero-copy BAR pointers to the title and consumes scarce VRAM — keep `VICTORY_WINDOWS_BAR_MB=0` on 12 GB cards and reserve >=20% VRAM headroom (`shadow::mapped_room`).

### Eviction & commit admission rules
- **Fragmentation-aware VRAM eviction (`texture.rs`, `pool.rs`):** a freed texture inside a partially occupied heap block frees zero OS VRAM until the whole block is empty. Count holes as used when evaluating budget and evict textures from the **emptiest blocks first**, releasing empty reserve blocks past the eviction line.
- **Two-tier host RAM pressure (`residency.rs`):**
  - *Mild pressure* (entry: `<=3 GiB` free phys or `<=4 GiB` avail commit; exit hysteresis: `>=5 GiB` / `>=6 GiB`): throttle speculative staging (e.g., 16–32 MiB/frame), release spare blocks, but **keep `VICTORY_UPLOAD_AHEAD` and one spare staging block alive** so world textures do not stall on `neutral()`.
  - *Critical commit* (`<1536 MiB` commit or `E_OUTOFMEMORY`): back off new 64 MiB block allocations for 500 ms (`RETRY_UPLOAD_AT`) while still reusing free slices inside already-committed blocks; keep protective floors (`has_upload_reserve`: 256 MiB bake / 512 MiB non-bake; `has_growth_reserve`: 256 MiB bake / 1024 MiB speculative).
  - Sample `GlobalMemoryStatusEx` at most once per 32 ms during long sweeps.
  - Route one-shot ped/decoration material bakes through the dedicated synchronous upload path (`BAKE_UPLOAD`) with post-upload descriptor publication (`VICTORY_SHOW_AFTER=1` prevents texture page-fault device loss).

## 5. NVIDIA DLSS / NGX Upscaling (`dlss.rs`, `external.rs`, `victory-hle/src/modules/fidelityfx.rs`)

- VIctory intercepts `amd_fidelityfx_loader_xbox.dll` and redirects its dispatch to NGX DLSS Super Resolution (`VICTORY_DLSS=ngx`; `=1` is the Streamline path; optional `VICTORY_DLSS_MODE`, `VICTORY_DLSS_PRESET=J|K|L|M`).
- **Contract checklist when modifying DLSS or external dispatches:**
  1. **Resource states before `EvaluateFeature`:** Color, Depth, Motion Vectors, and Exposure (if manual) must be in `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`; Output must be in `D3D12_RESOURCE_STATE_UNORDERED_ACCESS`.
  2. **Command list state restoration:** NGX `EvaluateFeature` mutates bound root signature, descriptor heaps, and compute PSO on NVIDIA drivers — invalidate/rebind VIctory's cached command-list state immediately after any `external` dispatch.
  3. **Temporal accuracy:** Pass the exact per-frame camera jitter offset (in render pixels), motion-vector scale/sign (check Y inversion and `low_res_motion` / `jittered_motion` flags), inverted-depth flag (`1` near, `0` far), `reset` on camera cuts, and `pre_exposure` / `auto_exposure` matching HDR linear input.
  4. **Build isolation:** NGX SDK lives in git-ignored `third_party/dlss` (fetched by `scripts/dlss/fetch.sh`). Always keep `#[cfg(not(dlss))]` stubs compiling cleanly so CI (`--all-features` and default) never requires the proprietary SDK.
