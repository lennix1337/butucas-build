# Rust `unsafe` / D3D12 Soundness & Measurement Playbook

Use this reference when auditing or writing `unsafe` Rust / COM / Windows VM code, debugging crashes/TDRs/flicker, or verifying any change in VIctory.

## 1. Rust + `windows-rs` D3D12 Soundness Rules

`victory-gpu` holds ~1,895 `unsafe` occurrences and `victory-hle` ~447. `Cargo.toml` denies `unsafe_op_in_unsafe_fn` and `unused_must_use`, while temporarily allowing `undocumented_unsafe_blocks` (11 legacy blocks). **Every new `unsafe` block must carry a concrete `// SAFETY:` comment stating the invariant and who upholds it.**

### COM & D3D12 threading boundaries
- **Free-threaded (safe across threads with external protocol):** `ID3D12Device`, `ID3D12CommandQueue`, `ID3D12Fence`, `ID3D12Heap`, `ID3D12Resource`, `ID3D12DescriptorHeap`, `ID3D12PipelineLibrary`.
- **Single-writer (must never record concurrently):** `ID3D12GraphicsCommandList` and `ID3D12CommandAllocator`. One thread records at a time; reset an allocator only after its fence value is observed completed on the GPU.
- **Deferred retirement (`host/retire_queue.rs::RETIRED`):** Never drop a host `ID3D12Resource`, `ID3D12Heap`, or `ID3D12PipelineState` while any in-flight submission can still reference it on the GPU. Push it into `RETIRED` keyed by the current submission fence (`STARTED`); dropping early causes a GPU page fault / device hang.
- **Unaligned guest memory:** Title structs (e.g., `D3D12_BARRIER_GROUP`, descriptors, indirect args) come from guest pointers with no alignment guarantee. Always read via `.read_unaligned()`, check null/bounds (`<= MOST`), and fall back conservatively on unknown layouts.

### Windows Virtual Memory, Write-Watch & VEH (`watch.rs`, `lazy.rs`, `port.rs`, `safecopy.rs`)
- **`OpenExistingHeapFromAddress` vs `VirtualProtect` / `GetWriteWatch`:**
  - Never call `VirtualProtect`, `VirtualFree(MEM_DECOMMIT)`, or `GetWriteWatch` on pages actively owned by an `OpenExistingHeapFromAddress` D3D12 heap — it desynchronizes NVIDIA's `nvlddmkm.sys` residency state and triggers TDRs or silent corruption.
  - That is why `port.rs` opens its D3D12 heap on a *separate* view of the section (`MapViewOfFile*`), leaving the title's own view free to change protections, and tears down in-place placements in `inplace::title_memory_freeing` when the title remaps.
- **`PAGE_NOACCESS` fault-driven landing (`lazy.rs`):**
  - Only arm `PAGE_NOACCESS` on private `PAGE_READWRITE` 4 KiB-aligned pages when `safecopy::on()` is enabled (raw kernel syscalls fail instead of triggering the VEH handler).
  - Suspend sibling threads (or enforce strict exclusion) during the `PAGE_READWRITE` → copy-in window so no thread observes half-landed bytes.
- **Memory-mapped files (`pipeline/library.rs`):**
  - Keep the backing `HANDLE` open for the full lifetime of any file mapping that may be replaced via atomic rename, or Windows zeroes evicted pages on re-fault.

### Lock ordering & poison discipline
- Never hold a coarse heap/pool mutex while calling blocking D3D12 creation (`CreateCommittedResource`, `CreateGraphicsPipelineState`) or `WaitForSingleObject` on a fence.
- Prefer atomic fast paths (`AtomicBool` / `AtomicU64` bounds checks like `port::BOUNDS` or `lazy::ANY`) before taking a `Mutex` or `RwLock` on paths called 30k+ times/frame.

## 2. Build & CI Gates

Share `CARGO_TARGET_DIR` across worktrees to avoid duplicating multi-GB `target/` builds (release uses `lto = "thin"`, `codegen-units = 1`).

```powershell
# 1. Narrow crate tests first
cargo test -p victory-gpu --locked
cargo test -p victory-shader --locked
cargo test -p victory-gpu --features diagnostics --locked   # includes tests/replay.rs

# 2. CI gates (must both pass with zero warnings)
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --locked

# 3. Asset policy (authoritative allowlist check)
cargo xtask policy
```

- **Builds:**
  - Any of these that is measured or played: set `VICTORY_REPLACE_PACK_DIR` to the absolute path of `shaders-replace/out` first (`docs/measuring.md`); without it the exe holds no replacement programs and `capture.sh` and `lab.py` refuse it
  - Release: `cargo build --release --locked -p victory`
  - Diagnostics (needed for `capture.sh`, `replay`, `VICTORY_GPU_TIMING`, `VICTORY_MEMORY_MAP`): `cargo build --locked --profile diag -p victory --features diagnostics`
- **Debug layer on device tests:** `$env:VICTORY_TEST_D3D_DEBUG = '1'; cargo test -p victory-gpu --features diagnostics --locked`

## 3. Measurement & Diagnosis Tools (Never Guess)

### A. Offline single-frame GPU & visual diagnosis (`victory replay`)
Fastest loop (seconds per experiment, no title CPU noise). Full flags in [docs/replay.md](../../../../docs/replay.md).

```powershell
# Compare an optimization turn-by-turn (median of multiple loops; ignore loop 1)
target\diag\victory.exe replay <capture_dir> --loops 5 --compare --merge-barriers
target\diag\victory.exe replay <capture_dir> --loops 5 --timing detailed --awake

# Diagnose visual bugs (flicker, black squares, wrong lighting)
target\diag\victory.exe replay <capture_dir> --pixel <x>,<y> --of 1920x1080
target\diag\victory.exe replay <capture_dir> --diverge-picture 5
target\diag\victory.exe replay <capture_dir> --upcopies
target\diag\victory.exe replay <capture_dir> --debug-layer --breadcrumbs
```

### B. Controlled live run (`scripts/capture/capture.sh`, Bash/MSYS2)
Waits for world steady-state (3 consecutive 5 s samples within 15%), measures 20 s of frame times, `nvidia-smi dmon`, Windows paging/commit/VRAM, screenshot (`screen.png`), and prints `report.md` via `report.py`.

```bash
# Always rebuild target/diag/victory.exe first (capture.sh aborts if stale)
scripts/capture/capture.sh <run_name> [VICTORY_SWITCH=1 ...]
TIMING=1 PROFILE=1 TIMELINE=1 scripts/capture/capture.sh <run_name>
```

### C. In-run A/B switch delta (`VICTORY_AB` + `abfx.py`)
Eliminates cross-run scene drift by toggling switches every `<s>` seconds in the same live session:

```bash
scripts/capture/capture.sh ab_test VICTORY_AB=10,SWITCH_A,SWITCH_B
python -I scripts/capture/abfx.py /d/VIctory-data/profile/ab_test-<stamp>
```

### D. Memory & CPU breakdown
- **Where process commit goes (while running):** `python scripts/capture/vmscan.py [pid]`
- **In-engine allocator/heap map:** run with `VICTORY_MEMORY_MAP=1`
- **CPU function hotspots from samply profile:** `python scripts/capture/prof.py <profile.json.gz> victory target/diag/victory.exe`
- **TDR / device removal breadcrumbs:** `VICTORY_D3D12_DRED=light` (or `VICTORY_D3D12_DEBUG=1` in diag build)

## 4. Acceptance Criteria for Claims

| Claim type | Required evidence |
|---|---|
| Speedup (CPU/GPU) | `replay --compare` (median >=5 loops) or `capture.sh` `report.py` / `abfx.py` with delta >5% (or statistically consistent A/B pairs) + `screen.png` / `replay.png` clean |
| RAM / VRAM reduction | `mem.txt` (`private`, `commit`, `vram`, `shared`) + `vmscan.py` or `VICTORY_MEMORY_MAP=1` before/after |
| Visual / TDR fix | Reproducer (unit test, `replay --pixel` / `--diverge`, or `translate --validate --pipelines`) red before, green after, 0 regressions |
| `unsafe` / soundness fix | Regression test or verified invariant + `cargo clippy --all-features -D warnings` + `cargo test` green |
