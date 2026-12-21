# What was tried, and the verdict (index, 2026-11-30)

One line a switch or idea. The numbers and the run names are in
[findings.md](findings.md): grep the name there before repeating one. All of it
is the RTX 4070 SUPER / Ryzen 9800X3D / 32 GB PC, the street save. "ms" is the
frame; a negative number is faster. A pair of runs is worth about +-1 ms, an
in-run A/B of 60 pairs +-0.1 ms. The PC's memory went from 6400 at 1:2 to 6200
at 1:1 on 30/11 at 20:28: frame levels before and after are not compared.

Add a line here for every switch measured, also for what failed. Branches whose
worktrees were removed, with what each tried and its verdict, are in
[archived-branches.md](archived-branches.md).

## Current Status & Next Fronts (2026-12-14 — start here)

**Player trial policy (owner, 14/12):** Enable completed optimization candidates in the installed player's launcher defaults for the owner's combined gameplay testing, including candidates without a matched live qualification. The round-8 installed build now runs with all 27 implemented round 1–8 candidate switches and both prerequisite switches enabled in `apps/victory/play-defaults.txt`. The prior off-by-default statements below describe historical qualification status and raw-run defaults, not the current launcher configuration. Diagnostic-only switches, rejected paths with known correctness/fidelity failures and unimplemented ideas are excluded; no quality or synchronization settings are weakened. BC7 fused scratch is enabled for the owner's trial despite the measured synthetic throughput tradeoff. Activation does not establish a performance or fidelity result. Preserve reversible switches and compare actual gameplay evidence before claiming gains.

**19/12 The card is the wall, and what a recorded frame lacked:** [findings-lab-2026-12-19.md](findings-lab-2026-12-19.md). `VICTORY_BURN_CARD` is 1.19 ms, not 4: verdicts drawn from its slope are void. Captures made between the native R2 memory and 19/12 read zeros for culling, geometry and constants: verdicts on card time from them are void.

**19/12 VODKA v0.7.7:** [what was ported, what was refused and why](vodka-ports.md). Memory, lifetime and correctness ports, on by default; times and memory of the runs with ray tracing, and the card fault looked for in them, are in [findings-rt60-2026-12-19.md](findings-rt60-2026-12-19.md). `VICTORY_WAIT_RESIDENT=2` measured there: no gain (p50 30.4 against 31.5 ms, p95 44.9 against 41.9, 9 and 12 runs); stays off.

**14/12 round 8:** [immutable PSO components, private mip overwrite and BC7 scratch](findings-tenfold-round8-2026-12-14.md). Three opt-in candidates, exact fallback and existing ownership retained. Synthetic BC7 scratch 32 to 16 bytes/block but median output throughput 105.5 to 99.6 MB/s (-5.6%); remains off. No new qualified gameplay result. RT transform micro-candidate rejected, physical slot publication and list identity still require proof.

**14/12 round 7:** [cold shader reload coalescing, stock scratch, learned graphics waits, position-owner retention and alias census](findings-tenfold-round7-2026-12-14.md). Four opt-in candidates and a diagnostic-only census. Existing alias copies can implement a distinct writable-source snapshot; no production backing merge. The most recent ordinary player log predates the installed round-6 candidate. No frame-time or RAM/VRAM gain established.

**14/12 round 7 probe:** [relaxed format cast on one texture](findings-tenfold-round7-cast-probe-2026-12-14.md). Actual RTX 4070 SUPER hardware: committed and dedicated placed arms each passed 16,384/16,384 bit-exact float4 readbacks after two distinct UAV writes, SRV Load/point sample and direct fence completion, no debug warnings/errors. First run correctly rejected ignored initial buffer state; fixed with explicit COMMON-to-UAV transition. Diagnostic only; no production alias-copy removal or performance result.

**14/12 round 6:** [bounded private mip input, list-local RT uploads and pure root payloads](findings-tenfold-round6-2026-12-14.md). Three opt-in candidates remove exact repeated allocations, copies or materialization; original resource checks and fences retained. Cross-format alias-copy shortcut rejected. 1,593 GPU and 57 DirectStorage tests passed; normal/diagnostics Clippy and policy clean. Separate cumulative PGO archive built, player intact. No world qualification.

**14/12 round 5:** [warm cache copy removal, refusal-only Wave64 recovery and capture receipts](findings-tenfold-round5-2026-12-14.md). Two rejected compute containers emitted and passed DXIL validation with the existing paired path; selective fallback remains opt-in. Direct cache reads remove the encoded temporary and DXIL copy on eligible hits. Release receipts and strict preload gate are measurement correctness, not performance improvements. 547 shader, 1,589 GPU, 1 focused app and 31 capture tests passed, normal/diagnostics Clippy clean. No live qualification or player replacement.

**14/12 round 4:** [whole-work removal in mip detile, tables, RT payloads and GPU compare](findings-tenfold-round4-2026-12-14.md). Four opt-in candidates, exact fallback and existing fences retained. BLAS range class/resource identity is also corrected. 1,587 tests passed; separate PGO archive built, player untouched. Control rejected before world entry (foreground loss); two compute preload refusals and loading memory pressure identified. No qualified gameplay result.

**14/12 round 3:** [whole-work removal and integral evidence](findings-tenfold-round3-2026-12-14.md). Read-only ring table plan reuse remains opt-in; exact submission observations stay intact. RT scratch admission and backing generation corrections are separate from performance claims. The standalone PGO archive predates these changes; its control lost foreground in the menu, and the optimized arm remains unused. The workload V2 parser rejects that capture rather than claiming gameplay coverage.

**14/12 round 2:** [additional exact candidates and RT lifetime corrections](findings-tenfold-round2-2026-12-14.md). Seven performance switches remain opt-in. No new qualified gameplay result; do not count modeled or diagnostic savings as measured frame-time gains.

**14/12 follow-up:** [five-front audit and candidates](findings-tenfold-2026-12-14.md). The archived marks-check A/B control was rejected at 25 s for loss of foreground, before verified world entry. The five-second `frames` logger and one-second host meter in that archived build drain the same store-mark counters; the latter reports about 2,198 whole pieces/frame, not 450. The earlier 59,336-to-450 comparison is not a matched measure of actual hash work. Likewise `CLAMP_PROVED` counts barrier-proof candidates before the quiet/layout gates; it does not count physical straight executions. The new direct identity, indirect fast-return and new BLAS lease-build candidates are opt-in until qualified.

**Verified PGO baseline** (RTX 4070 SUPER 12 GB / Ryzen 7 9800X3D / 32 GB RAM, Series X, 1440p, DLSS Performance, FG off, 16.667 ms tick):
- **RT Host DXR 1.1 + `store_marks` (`rt-host-marks-check-1214-1214-1452`, PGO `sha256=1dc56e6b870abcf9...`, 1440p Series X, DLSS Performance, FG off, 664 frames, with `VICTORY_STORE_MARKS_CHECK=1` overhead still on):** `p50 29.8 ms / p95 39.0 ms / p99 48.2 ms / max 58.5 ms`, `0` world freezes (`0/1,608` >100 ms), `0` crashes/TDRs, `14/14` DXR shaders replaced (`0` refused), `CHECK: 0.00` missed pieces/frame, `pieces compared whole` `~449–455/frame` (was `59,336` without `store_marks`), `victory-submit 11.8 ms`, `relay 9.4 ms`, VRAM `8.1 GB` (`+2.5 GB` nonlocal), RAM `12.8 GB` (`11.4 GB` private), clean `screen.png`. Beats RT Native v8 (`31.7 / 46.1 / 59.3 / 67.1 ms`, VRAM `9.4 GB`, RAM `14.4 GB`) across every metric.
- **RT Native v8 (`rt-native-v8-pgo-1214-1214-0613`, `sha256=2b4e498313613a7b...`, daytime rotating camera, 633 QPC frames; `Option<Box<draw::State>>` in `List`/`Detached`):** `p50 31.7 ms / p95 46.1 ms / p99 59.3 ms / max 67.1 ms`, `0` load freezes, `2` world freezes, VRAM `9.4 GB` (`+2.7 GB` nonlocal), RAM `14.4 GB` (`13.0 GB` private), `0` crashes, `0` VRAM/mip/alias-pool/memory WARNs. In `quick-diag` (`rt-native-boxed-state-1214-1214-0604`), boxing `draw::State` cut `UNFOLDING` `-77%` (`3.00 -> 0.68 ms`), `victory-submit` `17.0 -> 13.88 ms` (`-3.12 ms`), `p50 31.9 -> 30.4 ms` (`p95 41.0 ms`, RAM private `12.0 GB`, VRAM `8.7 GB`). Prior PGO v6 (`rt-native-v6-pgo-1214-1214-0527`, 633 frames): `p50 31.6 / p95 44.0 / p99 48.8 / max 56.7 ms` (was v3 `35.3 / 50.8 / 68.2 / 273.6 ms`).
- **Measured floors ([findings-floors-2026-12-10.md](findings-floors-2026-12-10.md) + `rt-native-timing-lite-1214-1214-0404`):** title CPU floor `16.7 / 16.9 ms`; layer CPU floor (`NULL_GPU`, RT off) `22.0 / 31.0 ms` (~330 ms summed across 12/16 threads: 155 title + 95 `list` + 23 `relay` + 16.7–18 `submit` + 11.6 `wide`); RT Native GPU floor `21.8 ms/frame` in `TIMING=lite` across 1,592 command kinds (`12.3 ms` in 8,627 indirects, `6.1 ms` in 1,623 dispatches, `2.1 ms` in 1,772 mesh draws, `0.7 ms` in 142 draws; single largest command `1.45 ms`) + `7–10 ms` GPU idle behind `victory-submit` (`pwr 88–94 W`, `mem 10–11%`, `DXGI shared 6.1 GB`, `rxpci 4.1 GB/s`).

**Recently promoted defaults (13–14/12, active in `play-defaults.txt` / `Play-VIctory.cmd`):**
- `VICTORY_SCRATCH_BAR_VRAM_TRIM` (on by default): reclaims BAR scratch chunks at >=85% VRAM budget (`1,771 -> 0` VRAM overbudget WARNs; VRAM `>11.45 -> 8.8–9.6 GB`).
- `VICTORY_BVH_SIZE_PREFIX=1` (`Play-VIctory.cmd` when `VICTORY_BVH_BUILDER=1`): scoped BVH compacted-size sync instead of global `LANE.drain()`.
- `VICTORY_MEMORY_FAULT_PER_FRAME=512` (`Play-VIctory.cmd` when `VICTORY_BVH_BUILDER=1`; code default `128`): 4x faster RT page-fault warmup (~26 -> ~6 frames on world/interior entry); `memory.rs` also fixes `SLOT_ARENA` SRV/UAV coherency on `builds == true` and `PIXEL_SHADER_RESOURCE` on `Engine::Direct`.
- `VICTORY_KNOWN_HOLES_ALL=1`: tracks all uncommitted `MEM_RESERVE|MEM_FREE` holes (`14,803 -> 0` `VirtualQuery`/frame, `-11.9 ms` CPU, `-3.6 ms` p95).
- `VICTORY_LAZY_POOL_RESERVED=1`: leaves uncommitted `SEC_RESERVE` alias-pool pieces on the card without `VirtualProtect` (`fetched 29.2 -> 14.8 MB/frame`, merge `6.73 -> 2.15 ms`, `0` faults, `-2.4 ms` p95).
- `VICTORY_REFRESH_MASK_RUNS=1`, `VICTORY_LAND_COMPACT_ORDER=1` (PR #6): exact CPU planner cuts.
- `VICTORY_CLAMP_PROVED=1`, `VICTORY_STORE_MARKS_NARROW=1`, `VICTORY_PLACED_PRECISE=1`, `VICTORY_SWEEP_WORKER=1`, `VICTORY_DIRECT_COPY_BATCH=1`: skips `5,024` indirect clamps/frame, cuts whole-piece compares `-52%` (`1,549 -> 735`), offloads sweeps, and batches direct-table `CopyDescriptors` (`p50 35.3 -> 31.4 ms`, `p95 50.8 -> 43.2 ms`, `p99 68.2 -> 50.1 ms` in PGO `LIVE_LADDER`).
- `VICTORY_PRELOAD_COMPUTE=1`: preloads known compute PSOs into the pipeline library on start.
- `mips.rs` (`EARLY_VIEW` complete predecessor -> `INFO`), `memory.rs` (`pieces::holds`, `CopySet` under `BVH_ONE_ARENA`, residency priority cap `<85%` VRAM).

**Do not repeat (measured NO-GO / flat):**
- 19/12 ([findings](findings-rt60-2026-12-19.md)): `VICTORY_ASYNC_COMPUTE=1` + `VICTORY_ASYNC_RANGES=1` with host ray tracing (predicted -2 to -3 ms, `p50 29.1 -> 31.6 ms`); one shared root signature, denied stages, per-stage visibility or fewer static samplers (probe: under 0.01 ms a frame each, all state changes together about 0.8 ms).
- `VICTORY_WARM_AT_CLOSE=1`: burned `+7 ms` worker CPU (`1,928` no-op refreshes) and regressed `p95 44.0 -> 47.0 ms` (`rt-native-bundle1-1214`).
- `VICTORY_RELAY_SUBPAGE=1` (PR #7, integrated opt-in, off): requires `VICTORY_RELAY_COPY=0` (`fetch waits 1.6 -> 15.3 ms`), byte audit immediately vetoes omissions (`0.00 MiB avoided`), `+9.9 ms` p50.
- `VICTORY_RT_HOST=1` with `ROOT_CBV=1` (`VICTORY_RT_HOST_ROOT_CBV=1`): fixed the `0x887A0006` TDR in `pipeline/replace.rs::rt_interface` by clearing both `host.root_cbvs` and `host.table_cbvs`. Verified in `rt-host-rootcbv-fix-1214-1214-0341` (`0` crashes, `0` TDRs, `0` world freezes, clean `screen.png`, `14` DXR shaders replaced, `card_steps` fills `113.5 -> 12.7`, host copies VRAM `2,207 -> 1,024 MB`, longest direct list `5.65-6.70 -> 3.94 ms`), but still regressed frame time (`p50 37.6 / p95 52.1 ms` vs RT Native `33.2 / 43.2 ms`) because the 14 precompiled `out/rt` DXR shaders lack `store_marks` instrumentation (`pieces_whole` 3x higher: `20,643 -> 59,336`, inflating `relay` `10.9 -> 14.5 ms`) and `Memory Pages Input/sec` jumped `761 -> 4,554/s`. `VICTORY_RT_HOST_ROOT_CBV=1` and `VICTORY_RT_HOST_LEASE_FALLBACK=1` remain opt-in off until `out/rt` shaders support `store_marks`.
- `VICTORY_HEAP_REFRESH_SHARED=1`: NO-GO (`rt-native-pending4-1214-1214-0409`): sharing `CopySet` across consuming lists multiplied refresh spans 4.5x (`4,662 -> 21,188`), inflating `asking` (`2.9 -> 6.4 ms`), `lists' steps` (`6.4 -> 9.7 ms`), `victory-submit` (`17.8 -> 24.8 ms`), and `p50` (`33.2 -> 42.8 ms`, `p95 43.2 -> 56.1 ms`).
- `VICTORY_STALE_BESIDE=1` + `VICTORY_REFRESH_HOT_FIRST=1` + `VICTORY_BUFFER_GROW_OUTSIDE=1` + `VICTORY_XMA_PACKET_CURSOR=1` + `VICTORY_HEAP_FEED=0` + `UNFOLD_DEFER_DROP` (`rt-native-submit-cut1-1214-1214-0423`): flat (`p50 34.4 / p95 45.4 ms`, `victory-submit 16.7 ms` unchanged, `UNFOLDING 3.09 ms` unchanged -> not `Recording::drop`; `UNFOLD_DEFER_DROP` reverted).
- `VICTORY_DYNAMIC_SLOTS=262144` (`rt-native-dynslots-262k-1214-1214-0442` vs `rt-native-list-census-1214-1214-0436`): cut `fresh_groups` `13,799 -> 5,932` and `fresh_ns` `46.12 -> 24.00 ms` (`-22.12 ms/frame`), but `direct_ns` jumped `32.63 -> 72.36 ms` (`+39.73 ms`) because `mirror_listed` is 2x slower per slot than `fresh` (`p50 31.9 -> 33.0 ms`, `p95 41.6 -> 46.1 ms`).
- `VICTORY_DIRECT_COPY_BATCH=1` (opt-in off in `descriptor/host/mirror.rs` + `draw/tables.rs`): batches `LIST_VIEWS`, ascending-shard `Made` locks, and `CopyDescriptors` across direct-table chunks (`rt-native-direct-batch-1214-1214-0456`, `180/180` tests, clean `screen.png`): cut `direct_ns` `32.63 -> 30.33-31.54 ms` (`-1.5 to -2.3 ms`) and `p50 31.9 -> 31.3 ms` (`p95 41.6 -> 42.4 ms`, within noise; kept opt-in).
- Earlier rejected switches: `ASYNC_COMPUTE`, `WC_NO_BACK`, `GUARD_HOT`, `BARRIER_ELIDE`, `SUBMIT_FRAMES=2`, `FRONT_AHEAD`, `WATCH_LAZY`, `ASK_PRUNE`, `ASK_LINE`, `COPY_BATCH`, `VIEWS_PERSIST`, `LISTED_LEAN`, `DESCRIPTOR_FAST`, `BIND_PIPELINE_MEMO`.

**Priority next fronts to reach native `p95 <= 16.667 ms` with RT on:**
1. **Recompile `out/rt` DXR shaders with `store_marks` (for `VICTORY_RT_HOST=1 + VICTORY_RT_HOST_ROOT_CBV=1`):** TDR is now fixed (`host.table_cbvs.clear()`), VRAM drops `-1.18 GB`, and longest list drops `-2 ms`, but `pieces_whole` triples without `store_marks`.
2. **GPU indirect/dispatch flat floor (`21.8 ms` across 1,592 pipelines):** investigate why `RTX 4070 SUPER` runs at `88-94 W` (`10-11%` mem bandwidth) with `6.1 GB` DXGI shared memory and `4.1 GB/s` `rxpci` + `3,811` clamped indirect draws + `1,093` barriers/frame.
3. **List translation CPU wall (`95 ms/frame` summed across 6 `victory-list-*` threads):** largest remaining contributor to the `22.0 / 31.0 ms` CPU-only floor (`State::tables` = 62% of list CPU).
4. **`victory-submit` (`16.7 ms` + `2-3 ms` `unfold` serial):** cut `asking the write watch` (`3.0 ms`: 448 `GetWriteWatch` + 191 `VirtualProtect` + 165 page faults/frame), `refreshes` (`3.3 ms`), `copies in the card's memory` (`3.4 ms`), and identify the true `2-3 ms` cost inside `jobs_of`/`detach` (`UNFOLDING`).

## Sibling tree "clancy-larp", read for performance (10/12; no title run, nothing built as the binary)

A sibling project of the same lineage (the larp line, renamed; GPL-3.0-or-later like this tree, its NOTICE lists the same
upstreams, so code may be adapted with the source named in the commit) was read against this one: its 308 switches
against our 1,212, its 459 commits, its `PERF_PLAN.md`, and each hot module by mechanism. Its frame is 30 to 34 ms on an
RX 7800 XT with the card busy the whole frame, and it measures the same walls: its list-side work is 2 to 3 ms a frame,
and nothing of the layer's CPU moves its frame. Almost everything it has that we lack is a CPU saving of the order of
0.1 ms, or AMD-compiler work.

**Ported (ON by default, `VICTORY_RANGE_LOCK=0` turns it off; ported, not run here):**

- `VICTORY_RANGE_LOCK`: the title's range allocator is held by its own recursive lock across `slot_ensure`, which reads a
  range's size before any lock and then frees and allocates through entry points that each lock for themselves. Two workers
  on one slot both allocate its node and link it twice: a cycle (a worker walks it for ever, the watchdog ends the run) or a
  link of all ones, which is the free list `VICTORY_POOL_CHECK` was written for (crash 5/12, "candidate not proven"). Source:
  sibling commit 8e4c543 (from the VIctory project's pull request 466). Their evidence: the title hung minutes to hours into
  play at a busy place. Ours: read in the decompiler (one caller, no lock in the function, callees take only this lock,
  which counts its owner's entries), so the wrap nests as the callees nest; no byte moves, so the three rules hold. It
  lowers nothing of the picture. Needs title facts (`races.range_ensure.*`, `races.range_lock*`, listed in
  `scripts/title-facts.txt` as `range_lock`; without them the run says so and the race stays). Cost: the lock is held a
  few tens of instructions longer in `slot_ensure`. Check once: with it on, `VICTORY_POOL_CHECK` should stay silent.

**Rejected, with the arithmetic (nothing here is above the ~0.3 ms noise of an in-run A/B):**

| Candidate (their switch) | Their evidence | Ours |
|---|---|---|
| title fence spin to `WaitOnAddress` (`OPT_FENCE_WAIT`) | none given | we have it: `FENCE_PARK` (0.0 to +0.4 ms, above) |
| buffer objects and the fed graphics heap copies in mapped card memory (`BUFOBJ_MAPPED`, `FED_MAPPED`) | RX 7800 XT: copy-queue waits 0.33 -> 0.003 ms, preparing 1.65 -> 1.22 ms, +3% fps at 720p, P99 45.7-53.6 -> 43.3-44.4 | we have the family (`WINDOWS_BAR_MB`, `NATIVE_R2`, `WC_BAR`, `SCRATCH_BAR`); their version needs the title's lock/unlock and announcement hooks we do not have (the unlock's first instruction is a relative branch); our own ceiling for the write-combined class is under 0.3 ms (the table under "Predicted", 2/12); the card is the wall |
| clzero loops patched before the title runs (`ZERO_LOOPS`) | Intel + RX 7800 XT: 720p fps +9%, P99 -27% | we patch each loop at its first fault (`VICTORY_PATCH_CLZERO`); a loop whose five bytes cross 16 aligned ones stays emulated (about a quarter, if the offsets are even), Intel hosts only; this Ryzen has `clzero`: 0 here |
| `GetResourceAllocationInfo` answers kept by description | "thousands a second while streaming", no ms | about 7 call sites, one per texture creation or placement, next to a `CreatePlacedResource` that costs several times more; 1,000 a second at 2 us is 0.03 ms a frame, on worker threads |
| pipeline names shared as `Arc<str>` in the lists' used sets | none | our `used_pipeline` allocates once per (list, pipeline) first bind, about 1,500 a frame at some 0.3 us: 0.1 ms of summed list CPU, 0.003 ms of frame at the measured 0.03 ms per ms of list CPU; the type change touches `thin.rs` |
| skip an unchanged stride store (`OPT_VIEW_MIRROR`, `strides_held`) | none | their skip is a locked swap, dearer than the plain 4-byte store into write-combined memory it saves; two threads on one slot can leave the word and the table disagreeing |
| skip a null view already held (`null_kind`) | none | fires only for slots never made, which draws do not read; a new array kept in step on three paths |
| fixed-function state dedup of viewports and scissors (`54bf91a7`, 3.3 -> 3.0 ms preparing) | their preparing time | we dedupe blend, stencil, topology and depth bounds (`VICTORY_FIXED_STATE_DEDUPE`); viewports and scissors are not, because our own draws override them on the same list; per pass, not per draw: under 0.2 ms of summed CPU |
| `DirectStorage` submit wakes one worker a command | none | ours is `wake_workers` (idle count aware) already |
| Opus decode on threads of ours by default (`AUDIO_DECODE_THREAD`), XMA frame cursor, XMA workers | a Xeon's radio stutter | ours is `APU_ASYNC` (on by default, `VICTORY_APU_ASYNC=0` decodes inline; predicted -0.06 ms of p95, not measured live) and `XMA_SPLIT`; the cursor saves under 0.05 ms; work on other threads, 8 cores |
| real-FFT convolver (`dsp/fft.rs`) | no number | scalar 2048-point complex FFT twice a block today; the convolver is 0.4% of samples (~1 ms CPU a frame), the gain 0.2 to 0.6 ms of CPU on audio threads, not bit-exact; no frame gain |
| `PIPELINE_SCAN` (#4434) | upstream -14% process time with a cold driver cache | ours is `PIPELINE_SHADER_DEDUPE` (off); the preload warms the cache; 0 warm |
| `OPT_SKIP_UNTOUCHED_LISTS`, `OPT_COPY_BATCH`, merged submissions, `WAVE32_PROGRAMS`, `PREFER_FAST_TRACE`, `KEEP_WORLD_LOAD`, `PIPELINES_ALL` | measured by them: worse or flat | same verdicts here (see "Off" below) |
| translator: cross-block reuse of stride loads (`FIXED`), `JOIN_EDGES`, `LOOP_EXIT` | AMD register counts only | at most 0.1 ms on NVIDIA by our HOIST number, and every translation made again; `JOIN_EDGES` and `LOOP_EXIT` fix AMD's structurizer |
| the sibling's hand-written compute replacements (`shaders/replace`) | the one for the shadow cascades is 1.1 ms of their 26 ms and "left" | title-derived shader sources: not allowed in the tree (asset policy); the gain they record is nil |
| an announcement-fed graphics heap with no compare (`heapfeed.rs`) | P95 -1 to -2 ms on AMD at 1440p | the one idea with a real card gain (0.7 to 1.2 ms of the compare), but it needs nine title hooks and the readback classification together; not a port, a project (see `STREAMED_FINAL` and `WC_NO_BACK` above for what the heuristic version did) |
| the rest of their `larp #NNNN` ports of 9 to 10/12 (RT lifetimes, DirectStorage references, descriptor lifetimes) | correctness | their larp-side structures differ from ours (`Touch::meet`, `Shifts` and the like do not exist here); not performance |
## Clancy-Larp 1.7.5 integration, 11/12 (source review and unit tests)

Source: [Clancy-Larp](https://github.com/ka1qux/clancy-larp), `f81d38a8d59edba7b3089dfced02d9429d4c5d06`.
The fork has a rewritten history, so adapt individual changes against our current ownership and scheduling rather than merge its tree.
No title assets, addresses, derived shader source, or compiled blobs are imported.

- DirectStorage (`82c43071`): each accepted file read keeps its own reference from enqueue through the worker's last access;
  cancellation and refusal release it, outside the scheduler lock. XAsync (`38c9a8d5`): capture the completion routine and queue
  before cleanup or status publication, without rereading the caller's callback after completion. Pipeline stream (`e4c06ce0`):
  read a potentially unaligned bytecode description by value. Window close (`35364149`): send direct WM_CLOSE through the same
  suspend-and-exit path as SC_CLOSE. These are correctness changes, no frame-time saving claimed. Targeted suites: 45 storage,
  19 async, 1 unaligned stream, 13 lifecycle tests passed, one storage benchmark ignored. Clippy for GPU/HLE and asset policy passed.
- DXR 1.2 opacity micromaps (`568d8d1f`, `91683c8f`, `c15d581a`): **direct port rejected**. The source's four point samples at
  mip 0 can miss an alpha hole between the samples; its guessed channel/cutoff and UV/texture selection cannot establish the title's
  exact ray predicate. Four-state unknowns on disagreement do not fix a unanimously wrong sample. The destination/geometry key also
  lacks our allocation generation and lease, and publication at recording precedes successful execution. A sound port needs a conservative
  alpha proof over the entire reachable footprint and LOD, unknown on failure; exact descriptor/content identity, build admission and
  scratch sizing, ownership through BLAS copy/compaction and TLAS holds, and preservation of the postbuild receipt. Validate actual
  ray-query results against the original (hit, distance, primitive, barycentrics), including allocation reuse, abandoned lists, and alpha holes.
  Hardware tier and a synthetic bake are insufficient to enable this in production. No OMM pipeline or runtime change is enabled.
- Pipeline commit guard (`957001b3`, `566f6c65`): the sibling's always-kept/speculative graphics split has no counterpart in
  our maker. Our existing reloadable graphics PSOs and pressure-aware idle sweep have different admission and ownership rules.
  No direct transplant; the other fork's completion counter would not measure our pressure.
- The earlier buffer mapping and CLZERO results above remain on AMD/Intel hardware, not a local measured improvement.
- Pixel export routing (`82fd0f60`, `9db62779`): use the PS color channel mask to route a complete dense set of hardware
  exports to enabled signature rows. Keep direct routing when the mask is absent, ambiguous or missing signature rows.
  Loose-piece metadata has no mask. Synthetic cases cover all 256 target masks; the full shader suite passed (512 unit tests,
  3 source-fingerprint tests, 11 ignored). The separate upstream scalar bound uses a whole-heap view architecture absent here;
  no per-program scalar workaround or title facts copied. The visual effect still needs a live comparison; cache keys change.
- Display (`b1bfd981`, `c550b2e0`, `c34dd8e5`, `4daf60b7`): optional selected monitor, HDR on that output, supported
  monitor-native 1440-high sizes, and native VSync without frame generation. Existing defaults unchanged. Arbitrary output
  sizes and proxy VSync are not admitted; GPU upload support is distinguished from physical ReBAR, which is not probed.
- `VICTORY_RT_HW_PROBE=1` (off): when the hooked host RT path initializes, report the existing tier query and highest shader
  model accepted by the runtime. DXR tier 1.2 means OMM capability, not a working OMM implementation. SER API is distinguished
  from actual reordering, which is unknown with the current SDK bindings. No GPU execution or allocations added by the probe.
  Workspace cargo check and clippy for the four changed crates passed with these ports. DXR capability tests (4) and
  monitor selection test (1) passed; asset policy passed (869 files). No game or frame-time measurement.
- Native RT dependencies (`b194d52c`): in the async compute submission planner, track the last access and last writer
  per engine separately. Reads wait for a writer on the other engine; writes wait for any earlier access. Mark actual
  recording of RT builds/copies and query bindings, with a conservative whole-RT scope. No fence is removed.
- Legacy relay (`2edf4a74`): keep the previous reference bytes for mapped-store ranges whose writes fail after retry;
  check the returned byte count on kernel writes. Leave the separate active LAND take-on-absence contract intact.
  Adapted heap-refresh publication (`ae6ab488`, `VICTORY_HEAP_REFRESH_SHARED=1`, off pending live qualification): each
  consuming list retains the frame-keyed publication of its host heap instance, with an immutable shared CopySet at its
  original step position. A job owns the title heap until discovery ends; the cache holds only a weak reference, and lists
  release their ownership at retirement. Later closes, abandoned initiators, local claims and multiple parked continuations
  are covered, including actual host-list step insertion. The independent texture upload pass and the original per-frame
  descriptor discovery granularity are unchanged. Eight focused tests passed; no frame-time or memory gain yet measured.
- Buffer pool growth (`VICTORY_BUFFER_GROW_OUTSIDE=1`, off pending live qualification): keep D3D12 allocation/residency
  outside the ownership mutex, serialize only growth misses per pool kind (including ahead growth), recheck free space before
  and after allocation, and discard unpublished redundant allocations. Existing piece/fence retirement is unchanged.
  Sixteen pool tests passed, including blocked allocator, competing requests, and failure backoff. This addresses a possible
  source of amplified submission stalls, not the driver allocation latency itself.
- Sequential XMA packet frame indexing (`593f44fa`, `VICTORY_XMA_PACKET_CURSOR=1`, off pending live qualification):
  preserve malformed/truncated input behavior, reset on invalidation, refill, seek/loop and input switch. Reuse only a
  sequential index within the same published input. XMA parser (17 passed, 4 ignored) and audio (14 passed) suites passed.
  The overlap-buffer carry ABI is still unproven locally; do not write an upstream marker into guest memory based on address alone.

Follow-up, 11/12: the cold integrated PGO candidate (`5567a7da...`) reached 2.9 FPS with 876 pipelines still
being made and only 0.7 GiB system RAM available; the runner refused its timing window. With a 66 s offline
preload (25,985 shader entries and 21,062 pipeline-library entries), the same binary and same effective XeSS
720p -> 1440p Series X, LOD 1, both FG off preset completed a 30 s window with all three new switches off.
1,107 adjacent base QPC intervals: p50 26.6, p95 34.8928, p99 39.4, p99.9 47.9, max 49.7 ms; none > 50 ms.
Median private commit 23.05 GiB, working set 16.92 GiB, post-window DXGI local/nonlocal 7.65/2.24 GiB;
system paging averaged 1,878 pages/s. Zero pending pipelines in the window, but about 450 disabled
structure-builder dispatches/frame plus one intentionally missing host pipeline. This is a timing control,
not visual qualification, and is not proof of a repeatable change from the prior day's control.

Shared heap follow-up: retain weak publications for all live frame keys, not only the latest; attaching
another heap no longer drains the previous pass. Splice in recording order, including equal step positions;
prevent adjacent title-memory copies from merging across a pending insertion. Resumed thin CLOSE can park
again for another running pass without moving the wait to submission. Nine aside tests passed, including
three out-of-order publications on a real host list and reacquisition of still-live older keys. Five parked
close tests and the deferred-copy invalidation test passed; fourteen audio tests also passed with the XMA
cursor explicitly enabled. Frame keys still do not prove descriptor-content generations; these tests verify
the host recording, not executed GPU readback or live visual equivalence. Keep the new switches opt-in.

R3 follow-up: successful GPU_UPLOAD sources can now bypass the redundant copy-queue bounce
(`VICTORY_SEND_BAR_DIRECT=1`, opt-in), retaining the same owner until CardPlan completion. Four
64 KiB hardware readbacks with copy and scatter matched exactly. The live combined BAR/direct
pair regressed p95 (41.34 to 42.04 ms) and p99 (52.03 to 55.78 ms), so neither switch is promoted.
Exact-LUID Vulkan aperture reporting and the XeSS-FG HUD-less COPY_SOURCE correction were ported
and passed real-hardware tests. Releasing two immutable pipeline-library COM objects recovered
less than 1 MiB private commit while their file maps stayed live; no production cold-reopen change.
See [R3 measurements](findings-floors-2026-12-10.md) for full timing, memory, paging and fidelity limits.

R4 follow-up: migrated new capture/save/PGO outputs to E: with a shared global lock and no
reuse of live save destinations. The corrected BVH fixture reached the world but failed the
settle gate under severe memory/pipeline pressure; no restored-picture or compact-chain proof.
Resolved the ownership-observer/PIECES entry conflict without changing buffer backing.
The exact loaded-PSO provenance probe detached and reloaded 64 real, distinct PSOs but
recovered zero private commit in this warmed cohort. `VICTORY_PIPELINE_IDLE_LOADED` remains
opt-in, as does the guarded XMA cursor until isolated gameplay qualification. See the
[R4 record](findings-floors-2026-12-10.md); no unsafe fusion or speculative allocator admission.

R4 fresh-profile release and same-runner R3 control both completed 30 s windows. R3/R4-base/R4-XMA
p95 47.08/46.86/43.79 ms, p99 57.3/60.9/50.8 ms, >50 ms 33/32/12. The XMA arm's
paging was lower and all arms omitted graphic work, so the apparent gain is not a promotion result.

Post-R4 implemented, targeted tests passed, not yet measured: `VICTORY_BVH_SIZE_PREFIX=1`
uses an ordered relay marker and scoped wait, not a global drain; `VICTORY_RELAY_FLAG_KEYS=1`
avoids the intermediate flags vector but preserves the union across ranges. Both remain
opt-in. No native compaction admission or physical backing removal is claimed. See the
[post-R4 record](findings-floors-2026-12-10.md).

The R4 ownership observation aborted before the world gate under severe memory
pressure: 81 contiguous create events, 1.17 MiB logical, no lock/release evidence.
Not a qualification of duplicate-backing removal. Post-R4 input prompt adaptation
passed the GameInput regression tests (41 passed, 1 ignored). The optional
`VICTORY_WAVE_LEADER_TICKET=1` prologue passed three focused shader tests; actual
shader admission, hardware readback/replay and GPU timing remain required.

Wave hardware replay completed subsequently: one required actual pipeline,
13/13 exact presented-byte matches per arm, 0.45 ms target in both arms;
whole-card median 19.93/19.84 ms and 19.86/19.85 ms in reverse order. No
repeatable saving. Patch and diagnostics binary archived on E:, experimental
source hunks reversed before PGO; do not invalidate all live caches for it.

## claude/larp-sweep: the sibling LarpCity tree swept for performance, 10/12 (offline: code and diffs; no game run, no replay, nothing measured)

Source: the sibling tree's `main` of 10/12 (1,034 non-merge commits since 15/11, 100+ open pull requests), read against this one by
content; earlier reviews (`larp-130-review-2026-12-09.md` and the files before it) already took what they list. Both trees are
GPL-3.0-or-later: code may be copied with its source named in the commit; nothing from their `shaders/` replacements, `larp-game`
hooks or commit texts that holds the title's hashes or addresses may come across (asset policy). The two trees have diverged: their
`regions`, `bufobj`, `finals`, `heapfeed`, `slotfree`, `wcheap`, descriptor stripes and `HeapPass` have no counterpart here, and
ours has `host/*`, `watch` (8,000 lines against 2,800), `inplace`, `land`, `queue/behind` that they lack, so most of their
lock-free and allocation cuts were made against code this tree no longer has.

**Ported, not run here (each a commit; all exact, so no switch, except the one that changes when a wait is spent):**
- Host ray tracing counters in the card's memory outside diagnostics builds (`rt.rs`, their `1da3c203`): the shader atomic adds of the
  instance pass (and a site's hits) went over the bus to PC memory in every build, though only a diagnostics build reads them back.
  Removes bus atomics on the RT instance pass; RT is off by default (`VICTORY_RT_HOST`, launcher RT option), so nothing moves in the
  default frame. Their evidence: the commit's reasoning only.
- The transform of a bottom level's triangles read once per thread, not nine times a triangle (`rt.rs` `TRIANGLES`, their
  `8a847530`). Same values, same positions. RT builds only. Their evidence: a unit test of the text, no timing.
- `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES` on every translated ray query (`victory-shader` `emit/rayquery.rs`, their `7e0a7f08`): sound here
  because `rt::Refusal::Procedural` leaves a title description with procedural geometry without a host structure, so every host
  structure is triangles only; a site that already skips triangles keeps its flags. **Changes the emitted code of every program with a
  ray query: all translations are made anew** (gather with any other change in `crates/victory-shader/src`). Their evidence: none in
  numbers.
- A thread on an older frame takes none of a newer frame's wait budget in the per-kind pipeline budgets (`pipeline/make.rs`, their
  `a17f1384`, their issue 4270): screen passes, compute and the non-deadline graphics path reset the count whenever the frame changed, so
  two threads on two frames could each wait a whole budget; `deadline_left` already had the rule. `VICTORY_PIPELINE_WAIT_OLDER=0` restores
  the reset. Cold start only.

**Already here under another name or design (grep the mechanism):** heap pass once a frame per heap (`State::heap_buffers`'s
`buffer_frame` swap; their `7605b88d`, `549b0dfc`, `28df1ee7`); card copies taken by touched id (`VICTORY_CARD_TOUCHED`, `TOUCHED_IDS`; their
`b99238c7`); command allocators shared and thread-hinted (`host/allocators.rs`; `1a0ed804`, `09f94395`); fixed-function state dedupe
(`VICTORY_FIXED_STATE_DEDUPE`, viewports and scissors left out on purpose; `54bf91a7`); macro-tile detile (`VICTORY_TEXTURE_MACRO_WALK`;
`bc0ba8de`); the title's fence wait parked on its value (`VICTORY_FENCE_PARK`, findings "VICTORY_FENCE_PARK"; their `25234f61`,
`dc607460`); residency priorities (`VICTORY_RESIDENCY_PRIORITY`, off; `6308c71d`); the mapped-view alias lookup (`watch::views_mapped` takes
the section's range with a `PROTECTED.any` early out; `b217c7ea`); private-data release by key range (`object.rs`; `78e65bc0`'s other
cuts); the cold-branch fault ring (`memory_note_fault`; open PR 5518); carded copies registered when made (`1af474ed`'s race is not here);
shader dedupe, the PSO wait once, the empty-list `untouched` and the rest of the 9/12 review.

**Rejected on paper, with the reason:**
- Root SRVs `DATA_STATIC_WHILE_SET_AT_EXECUTE` for the stride and shift tables (`6ba21c8a`): the claim is an AMD scalar-cache one, no NVIDIA
  number, and that the tables' bytes stay as they are from the set until the list ends (the flag's contract) was not traced here. Not a model above the 0.3 ms line.
- AMD root signatures (`4f8d3968`, constants first and denied stages), geometry buffers whole on 14 GiB and larger cards (`b0d219e6`; this
  card has 12), 4 packed copies to a 256 KiB heap under 10 GiB (`7890226c`), `GPU_UPLOAD` staging under Wine (`27deb6d0`), Reflex sleep
  gate for Proton (`531e793b`): other vendors, other sizes, other systems.
- `insertq` and `monitorx`/`mwaitx` patched where the host lacks them (`d540178c`, `11b82f72`): for hosts without the instructions (their
  report is from an Intel one); an AMD host runs them as they are, and no exception count of ours says otherwise.
- Skipping empty title lists at `ExecuteCommandLists` (`d9645637`): 208 to 228 lists a frame go out in joined arrays; an empty list costs
  a few microseconds at most, so the whole 228 is under 0.3 ms even if all were empty, and the decision lives in `list/thin.rs`.
- Ns-scale list recycling cuts (`cc0d9dda`, `3731ec2a`, `13e71fe8`, `d4e012ab`, `4775a577`, `5ecd196a`, `6686d241`): their own benchmark
  figures are nanoseconds a cycle.
- Locks and allocations of subsystems this tree does not have (`60cf468e`, `73c684b9`, `e9daac5b` heapfeed; `9a119007`, `0a931de4`
  regions; `e81f3a05` bufobj; `0db921c3` finals; `419f724a` slotfree; `56e8ad00`'s `watch` cuts against their `watch`; `a9d77b86`,
  `f63a6f58` descriptor stripes; `45002a13` release_held).
- Packed linear rows up to 64 KiB in one copy (`2e99de0e`, `94468dce`): a row loop of small surfaces, no timing.
- Real-FFT convolution of the audio DSP (`63b25ff0`): this tree's is a 2048-point complex FFT; the audio thread is not on the frame path
  and its CPU was never measured (findings, "mono convolution of the audio DSP"). Open if the audio thread is ever seen late.
- Translator speed (`2d63cd79`, `841b6702`, `2c7209f4`, `5da09426`, `dc8fb7bd`, `17f7c2f2`, `5ed69ae7`, `642bcda2`): compile-time only
  (preload and cold programs, not the frame), against a translator that has diverged (`opt.rs` 4,100 lines against 6,500); and
  `eba0bf25` (mesh lowering, 9,800 lines at once) cannot be separated. A project of its own, with the translation census.
- Targeted RT UAV barriers and the sweep without a settle (`5b29228e`): RT is off by default and narrowing a barrier needs a hardware
  differential first; the other hunks are in.
- `VICTORY_*` equivalents of their `LARP_HEAP_DIRECT`, `LARP_SUBMIT_AHEAD`, `LARP_SHARED_TABLES`, `LARP_PIPELINE_SKIP_NEW_MS`, texture
  detile on the card (pull requests 5707, 5706, 5402, 5350, 5479): open, unmerged, and each lowers or reorders what this tree
  already decided (rule 1 and 2 of AGENTS.md; skipping a first compile's draws lowers the picture).

**Left for the owner (not done here):** their `e9ff69c1` lets typed buffer views reach 4 KiB past their last element, as the console
does, for a picture fault (squares in the sky from a fog list that a view cuts short). It is a picture fix, not a speed one, it
changes every typed view the layer makes, and it cannot be checked without the title: `victory replay` of a recorded frame with a
view's count and a host copy would show it. **Open pull requests worth watching** (not read to the end): 5017 (byte-identical translator
speedups), 5516 and 5515 (bitfield and quotient lowering), 5517 (a straddle load elided by residue proof), 5513 (UAV fence only where
a barrier bridges writes), 5449 (mesh shaders run as one wave of 32), 5382 (keyboard state from window events: the input thread's
247 `GetAsyncKeyState` calls a poll, 0.6 ms of CPU a frame here, off the frame path).
## Commit ledger and streaming path, 10/12 (claude/mem-stream; built, not run in the game)

Source: capture `floor-ctl2-1210-1210-1802` (`game.log` `ram_audit` lines every 10 s, `memory-series.csv`, `mem.txt`, `paging.csv`) and the code. Marks: [seen] in that capture, [code] read in code, [inf] inferred. That capture ran without `VICTORY_MEM_CENSUS`, so what is not in the `ram_audit` line cannot be split from it; the rows say so. Bytes are MiB unless said; `mem.txt` and the series are decimal GB.

**What the capture says first** [seen]: commit 24.9 GB at the end (`private_bytes` 24.85 GB), peak working set 24.2 GB, system commit never short (9.5 of 51.4 GB left at the lowest), but physical RAM available was under 1.5 GB for 42 s (51 s to 92 s, minimum 0.33 GB) while the title loaded. The working set then fell from 22.2 GB (60 to 84 s) to 14.2 GB (108 s on) with the commit flat at 23 GB: Windows took the cold pages out of the working set, not the game giving them back. In the measured window (110 to 140 s) 7.2 to 7.9 GB were free, and `Pages Input/sec` still averaged 2,002 (maximum 7,704). That counter is system-wide and also counts file reads that go through the file cache (the title's streaming reads are buffered), so 2,002 pages a second (8.2 MB/s) is not shown to be this process's memory paging; the capture has no `Pages Output/sec`, no per-process hard faults and no `VICTORY_DSTORAGE_STATS` file bytes to tell the two apart. The next capture that wants to attribute it needs those three (one line each in `scripts/capture`), not a cut.

**Ledger at 137 s** (committed = what the layer holds; needed = what is live or reused inside the next seconds; "cut" = what a change here takes off the commit):

| Item | Committed | Needed | Cut |
|---|---|---|---|
| Video memory, driver-charged to the commit (DXGI local usage) [seen] | 7,830 | all (the picture) | 0, never lowered |
| PC memory the card maps (DXGI non-local usage) [seen] | 2,272 | 1,126 (BAR window span, `shadow_card_span`) + send memory | not split: no census |
| `TEXTURES` pool (heaps of 64 MiB) [seen] | 2,240 | 1,693 held | 256 empty (kept by design while the card has room, `SPARE`) + 291 in holes |
| `CARD` pool [seen] | 1,216 | 1,032 held | 128 empty + 56 holes |
| `BAR` pool [seen] | 256 | 122 held | 128 empty + 6 holes |
| `MAPPED` pool (PC) [seen] | 552 | 369 held + 15 resting | 128 empty + 40 holes |
| `STAGING` + `STAGING_LASTING` (PC) [seen] | 32 | 3 held | 16 empty; peak 285 at 41 s, 237 of it resting 2.5 s |
| mimalloc heap [seen] | 3,302 (reserved 4,099; peak committed 3,762) | live data; not split | 460 between peak and now, which mimalloc purges itself (1000 ms purge delay, the v3 default; 200 ms since 19/12) [code] |
| command allocators [seen] | 116 made, 52 held and 52 idle at the end (69 and 32 at 77 s), `allocator_trimmed` 0 in all 14 lines | the trim's floor is 32 an engine | at most 20 allocators at the end, if the driver gives their memory back (not proved; 0.7 MB each at least, 16 MB on average of the 1.9 GB reservations): see below |
| list scratch / card-fill spare / list uploads / upload+readback spares [seen] | 59 / 13 / 0.4 / 0.9 | all in use | under 1 each |
| send memory idle [seen] | 80 | spare kept 120 s | by `SEND_KEEP_MB=256` already in the launcher |
| idle snapshot scratch [seen] | 8 | | already capped under pressure |
| pager blocks handed out [seen, `stream pager` line] | 2,148 to 2,218 | the title's | not ours |
| big piece buffers [seen, `pieces` line] | 1,096 with memory in 274 chunks | the title's | not ours |
| title sections and private heaps [seen in 3/12 census, not in this capture] | about 4,400 + 3,000 | the title's | not ours (a section page goes only with the whole section) |
| residual (24,880 MB decimal commit minus the rows above) [inf] | about 5,000 to 6,000 | not attributable here | needs one census run |

Per-thread scratch [code]: `RECORDS` in `bcpack.rs` keeps at most 1 MiB a decoding thread (6 workers under the launcher's `VICTORY_DSTORAGE_AVAILABLE_CAP=6`, so 6 MiB, not 16); `read_direct` keeps 1 MiB a thread only under `VICTORY_DSTORAGE_IO=direct` (not the default); the `TITLE` page buffers of `shadow.rs`, `BESIDE` of `files.rs` and the fault scratch are 64 KiB each. No per-thread scratch is sized for a worst case.

**Verdict on the commit: our side has no cut left that this capture supports.** Everything the layer holds and could give back is in the empty and hole columns, 1.0 GB together (empty 656 MB, holes 406 MB), and the empty part is the deliberate reserve whose re-making is a `CreateHeap` on the list or ahead worker; the holes are what the 8 MiB blocks (`COPY_BLOCK_MB`, `BAR_BLOCK_MB`) already shrank. The rest of the 24.9 GB is the picture's video memory (7.8 GB, charged as commit), the title's own memory and the pager's, and an unsplit 5 to 6 GB residual. Predicted commit after this task: 24.9 GB, or at most 0.3 GB less if the allocators' memory comes back; the other changes move no committed bytes. The 16 GB target is not reachable by trimming ours; it needs the census run first (`VICTORY_MEM_CENSUS=1 VICTORY_RAM_LEDGER=1`, 5 minutes) to split the residual, then the title-side sections in `findings.md` "claude/ram-title".

**Switches looked at** (the first two are now on by default; the others exist, off, and none saves what the ledger shows is held):
- `VICTORY_ALLOCATOR_IDLE_TRIM` (in `play-defaults.txt` already) is now on in the code too (`=0` turns it off; `host/allocators.rs`), so panel and A/B runs, which do not read the player's file, take the trim the player has. The audit's 14 lines show `allocator_trimmed` 0 with 52 idle at the end. Either the capture ran without it, or the order of reuse defeats it: `take` reused the oldest full allocator whose recordings had run, so the queue cycles through every allocator that exists, each is touched inside 30 s, and none is ever cold.
- **`VICTORY_ALLOCATOR_NEWEST_FIRST` (new, on by default, `=0` is the old order; `host/allocators.rs`):** `take` now reuses the newest full allocator whose recordings have run (`full_pick`, a reverse scan over the few dozen still on the card), so reuse concentrates on the allocators the peak number of recordings in flight needs, their memory is the warmest, and the rest sit at the front of the queue until the trim (30 s cold, floor 32 an engine, 8 under pressure) gives them up. An allocator keeps what its largest recording took (the file's head comment), so each one not grown is memory not committed. Same Reset, same rule for which may be reused. Predicted: 0 to 20 allocators trimmed at the end of a run of this kind, up to 300 MB if the driver returns it (0.7 MB each at least, 16 MB on average of the 1.9 GB of reservations: [inf], the audit has no byte count for them); no hitch added, a dry pool makes one on the list thread as before. The counters to read: `allocator_made` (116 here) and `allocator_trimmed` (0 here) in the next `ram_audit`. Unit test: `full_allocators_are_taken_oldest_or_newest_among_the_idle_ones`; the D3D12 path is compiled, not run.
- `VICTORY_POOL_SPARES_LEAN`: `STAGING` holds 16 MiB empty at the end and 285 MiB at its 41 s peak, the peak resting for the 2.5 s timer; capping at 4 blocks changes the end by 0. Rejected.
- `VICTORY_POOL_MAPPED_PRESSURE_ZERO`: 128 MiB empty in `MAPPED`; it applies only under pressure, which this capture had from 51 s to 92 s with the pool at its peak. Saves at most 128 MB, in exactly the window the title needs memory back; the pool refills from the ahead worker. Not turned on without a run that has the pressure lines.
- `VICTORY_TEXTURE_VIRGIN_LEAN`: the never-used reserve was 268 MB at 22 s and 0 from 56 s, already at its 4-block cap on this PC.
- mimalloc `mi_collect` on the sweep: purges only the calling thread's heap and is the allocator's own purge delay again (1000 ms in v3, not the 10 ms first written here; 200 ms since 19/12); the 460 MB between peak and now is its normal lag. Rejected on paper.

**Streaming path, one request** [code, `dstorage.rs` `execute`]. File request with zlib then BCPack: file (buffered, so the file cache holds a copy) -> `source` vector (zeroed, `read_source`) -> `packed` vector (zeroed, zlib) -> BCPack lanes into the thread's `RECORDS` (zeroed once, 1 to 2 x the output) -> destination in place (title pages, or a mip buffer). BCPack only: source -> RECORDS -> destination. zlib only: source -> destination in place. Plain file: bounce vector -> destination. The decoders already write into the destination; the copies left are the ones the formats need (zlib cannot stream into the lanes) and the file-cache copy.

- **Built (exact, no switch):** a plain request whose destination is a mip handle's transient buffer is read straight into it. Before: a zeroed `Vec` of the request's size, a read into it, a second copy into the buffer. After: one read into the buffer. The bytes are the same on success; on a failed read the buffer holds a prefix and `mips::landed(.., false)` marks it failed, so its levels are not uploaded, as before. Title destinations keep the bounce (their guards must not be held across a disk wait, comment in `execute`). Saves one memcpy and one allocation of the request's size per such request, and up to 6 x the request size of transient commit at once; the share of plain requests that go to mip buffers is not in any log, so no time is claimed. `cargo test -p victory-hle dstorage`: 43 passed; none of them has a mip buffer destination (`Destination::Buffer` is built by `victory_gpu::mips`), so the new branch is compiled and read, not run.
- **Rejected on paper: faster decoders.** `streaming: a request` is 5.5 s of thread time a 60 s window = 92 ms/s = 1.5 ms of a 16.7 ms frame = 0.09 of one logical CPU, of which BCPack lanes are 75 to 85 % (file read 0.22 s and zlib 0.9 s of a 5 s spin window in the 4/12 account above). At the 0.7 ms a logical CPU is worth, removing all of it is 0.06 ms; a 2x faster decoder is 0.03 ms, both far under the 0.3 ms noise. Recorded offline baseline, `cargo test --profile quick -p victory-formats --lib bcpack_throughput -- --ignored --nocapture`, on this PC with other builds running: BC1 145.7, BC4 141.9, BC7 86.9 MB/s out (54.9, 56.4, 184.0 ns a block). No decoder change was made, so there is no after.
- **Rejected on paper: zero-fill of `source`/`packed`/`RECORDS` growth.** A memset of 1 to 8 MiB is 0.1 to 0.5 ms against 15 to 95 ms of lane decode for the same request (1 to 2 %, large requests only), and `RECORDS` over its 1 MiB cap is page-faulted anew each time: 2,048 faults for 8 MiB is about 1 ms against 95 ms. A non-zeroing path needs `&mut [u8]` over uninitialised memory, which is undefined behaviour in Rust; an uninitialised-buffer type for the lanes' index writes would be a rewrite of `lanes_avx2` for under 0.05 ms. Not built.
- **Rejected: lock contention among the workers.** A request takes the scheduler lock twice (start, finish), 500 to 1,000 requests a second over 6 workers: at a few microseconds a hold that is under 0.5 % of one lock's time. The guards' lock (the real contention) is the `KERNEL_WRITE_SHARED` change of 4/12 above.

## Offline-only changes and candidates, 5/12 (no title run after these changes)

- Architecture migration (9/12): [native translation plan](architecture-overhaul-2026-12-09.md). `VICTORY_STAGE_LIFETIME=1` observes recording owner lifetimes (not a reclaim watermark); `VICTORY_BDD_READONLY_IMPLIES=1` is a bounded read-only implication query, with the old BDD construction fallback and separate translation cache identity. Both off; no qualified gameplay or compiler performance claim. Shared stage allocation and specialized ownership need further proof.

- Second architecture increment (9/12): `VICTORY_NATIVE_STAGE_EPOCH` adds bounded recording-epoch retention to existing native kept retirement; `VICTORY_NATIVE_PRIOR_FILL` reuses exact resolved immutable SRV index vectors under that lease; `VICTORY_BDD_BATCH_GIVEN` substitutes forced literals in one pass. All default off; the opt-in prep model consumes existing summaries rather than repeating the step fold. Title-side readback audit confirms generic Map alone cannot identify ownership. No generic copyback cuts or qualified runtime win; see architecture migration plan section 10.

- LARP v1.3.0 and following main audit (9/12): [larp-130-review-2026-12-09.md](larp-130-review-2026-12-09.md) classifies 79 non-merge commits and records integrated gates. `VICTORY_USER_ZERO`, `VICTORY_SLFG_CAMERA`, and `VICTORY_PIPELINE_SHADER_DEDUPE` are compiled, default off, pending root-budget/visual or cold-cache qualification. No runtime win claimed.

- P99 tail audit and player trial (8/12): see [p99-tail-2026-12-08.md](p99-tail-2026-12-08.md). Longer pressure-only PSO retirement, no repeat retirement after reload, adaptive speculative worker cap, incremental learned pipeline preload, bounded parallel texture reads and native cache metadata. No qualified runtime comparison yet; `HEAP_INCREMENTAL` remains off. The LARP submit split and draw-drop-based wait policy are not directly applicable.

- LARP memory audit and critical review (7/12, no title run): `VICTORY_MIPS_GOING_FIFO`, `VICTORY_MIPS_TRIM_ONCE`, `VICTORY_MIPS_BC_BASE`, `VICTORY_MIPS_OVERBUDGET_DRAIN`, `VICTORY_UPLOAD_SINGLEFLIGHT`, and `VICTORY_SPARSE_SPARE_TRIM` are off by default in code and enabled in the player launcher on 8/12 at the owner's request. Descriptor lifetime bookkeeping, DirectStorage index growth and failed-writer cleanup, write-combined accounting and memory diagnostics are corrected in their existing paths. See [larp-memory-worktree-2026-12-07.md](larp-memory-worktree-2026-12-07.md) for exact adaptations, rejected ports, phase limitations and validation. No measured physical reclaim or p95/p99 win; activation is not a measurement verdict.

- Follow-up 7/12 (no gameplay): `VICTORY_SEND_IDLE_TRIM`, `VICTORY_POOL_MAPPED_PRESSURE_ZERO`, and `VICTORY_KEPT_MOVE` are opt-in idle-storage and exact COM ownership cuts. See findings for capacity bounds and reallocation tradeoffs; no physical memory or frame-time saving measured. The staging warm spare, fences, and quality are unchanged.

**Runner post-0918 bytecode leak fixed:** `python -I report.py` wrote untracked `scripts/capture/__pycache__/preset_audit.*.pyc`, temporarily failing the 604-file asset gate. Moved that specific bytecode intact into the private capture folder and changed four runner Python calls to `python -B -I`; added a regression of the real shell invocation. 19/19 capture tests, Bash syntax, policy and `git diff --check` pass. No second game session and no private bytecode added to Git.

**Functional integration smoke 0918 (quick build 233867F6..., not an A/B performance verdict):** one exclusive PANEL Series X/1440p/DLSS Performance E/LOD0.3/FG2x/Reflex Boost world run, `GAME_MAX_S=170`, 4,539 median draws, 2,215 QPC base intervals, p50 27.1ms, p95 34.8ms, p99 38.7ms, 2,178 above 16.667ms. No crash/device loss/250ms freeze; existing Streamline out-of-order warnings remain, daylight screenshot alone cannot validate nighttime. Relative to 0305 p95 33.2ms, startup/memory/instrument changes prevent a matched A/B regression or gain claim. GPU/display busy remains unmeasured; 0MiB reclaim proven; 60 native FPS p95 target still IN_PROGRESS. Details in `docs/findings.md` and `docs/larp-parity-2026-12-05.md`.

**Follow-up 7/12 after qualified 0305 (one 0918 quick gameplay confirmation completed):** LARP real `bd86052` final pipeline-subobject parser is ported: only missing final BLEND/SAMPLE_DESC alignment padding is accepted while unknown/truncated parts fail before host reads; production-entrypoint negative/recovery test passed. The after-0305 XMA packet-bit/frame parser has two passing differential tests; `fread` TLS scratch chunks now hold a single CRT `FILE*` lock throughout each logical call (three real CRT/Win32 large/error/concurrent tests passed), restoring same-stream contiguous-read semantics without a kernel-write guard during CRT calls. **Not measured p95 wins.** Independent 0305 QPC-anchored at-5 list-translation wall-union p95 was 25.026ms for 192 matched frames; parallel CPU-work sum p95 103.186ms is **not frame time**, exclusive causal savings unproven. Eight large VADs and mip COM holders still give 0MiB proven OS reclaim; no speculative decommit, synchronization or quality changes.

**Follow-up 7/12, qualified gameplay run 0305 (source and data in `docs/findings.md`):** `VICTORY_TEXTURE_AT_CACHE=1` is a new LARP `1b3a83d` per-thread cache port (default OFF, 16,384 bounded entries, canonical successful lookups only); its unit and WARP identity tests passed but p95 benefit has **no matched A/B**. `VICTORY_MIPS_UNSENT_REAP=1` is a new fence-checked, 64-slot-per-submission upload COM-holder retirement path (default OFF); unit tests and one live run passed, 14,550 cumulative holder references retired but **0 MiB physical memory reclaim measured**. The default compute/scene Pending wait now reuses the existing extra-worker starvation signal after 100ms; concurrency/recovery tests passed and one 60s live world capture had no 10s compute-wait warning, but **causality for the previous watchdog is unproven**. The live 0305 base p95 **33.2ms** remains above 16.667ms; unlike an equivalent A/B this number cannot be attributed to any one of the three changes. Do not repeat the already-ported DirectStorage HoL fairness `a9a94f5`, 3D addrlib conflicting mip layout or the texture-cache experiment without new evidence.

- Guest masked GPU waits (second LARP review, not yet tried in game): the original `wait_value` callback treated the title's 32-bit `reference,mask,flags` as one `reference:u64`, ignoring the mask; `wait_value64` also lacked the flags argument. Corrected both direct/thin ABI signatures and 32-bit comparison with the guest mask, while preserving 64-bit compare. Static/synthetic regressions require the final GPU gate; wrong mask semantics may affect cross-queue ordering and picture, but no FPS gain is claimed.
- One-time scene pipeline protection (5/12, pending live verification): the upstream report of black skin after a short PSO wait identified six first-scene lighting LUT programs not covered by this PC's private `pipeline.scene_input` facts. The two decoration blend variants were already covered by private `draw.bake_pixel`. The six were added only to the local title facts outside Git, so all eight now get first-scene priority and screen workers. `VICTORY_SCENE_PIPELINE_WAIT=1` (code off, player launcher on) makes confirmed scene producers wait for workers with one shared 10 s per-frame deadline, even when an unrelated screen draw reserves its screen budget or graphics backlog is high. The six LUTs must not go into `draw.bake_pixel`: that list also enables synchronous decoration texture uploads. The change is a correctness fix candidate, not a demonstrated FPS/visual win. A failed or >10 s cold build can still leave a LUT missing; the player has not run it after this change.
- LARP finite pixel-loop recovery (5/12, default on in translator, offline tests only): `VICTORY_COUNTED_LOOPS=0` restores the previous limit. `Counted::passes` now exempts only loops with a proven scalar literal counter/exit bounded by 4,096 passes from the 128-pass pixel hang guard; the identified BRDF LUT integrators legitimately need 256/512. Dynamically bounded and excessive loops keep the guard. Focused synthetic tests for 256, 512, 1024, multistep, variable and too-long loops passed within `victory-shader` (437 passed, 8 ignored); source/settings fingerprint changes shader cache keys. The 5/12 seven-switch combined run with `COUNTED_LOOPS` among them **regressed p99 and freezes**, but cannot attribute causation to this switch. No isolated live confirmation of this default; check pixels and device losses before claiming the black-skin issue resolved.
- LARP staging growth out of the pool mutex (5/12, rejected on paper, no retained change): first texture staging creation still holds `texture::STAGING.write` over the call. The entire staging phase was 1.16 ms summed CPU/frame on the slow trace; the measured slope of <=0.06 ms frame p95 per ms list CPU puts even complete elimination below 0.07 ms p95. The proposed change only removes a fraction and can add an 8 MiB allocation in flight. A temporary opt-in prototype and synthetic tests were removed, and no switch was enabled.
- LARP `copy_runs` fast path (5/12, ported, tests only): disjoint title buffer copies now bypass the HashMap/BTreeMap overlap planner and overlapping ranges reuse one scratch vector, preserving the original order, number and bytes of GPU copy commands. A differential oracle with 2,000 generated sequences passed. This changes CPU planning only; the GPU stream is identical. No capture contains a trustworthy copy count per present for this path, so neither p99 nor >=0.3 ms WALL improvement is claimed.
- LARP DirectStorage destination index (5/12, ported, tests only): keep a refcounted index of all queued, submitted and running address ranges until completion/cancellation instead of scanning each queue. It makes the pager's `destination_in_flight` check bounded by active interval classes and exact overlaps; duplicate and overlap tests and lifecycle tests passed in the 224-test HLE suite (3 ignored). No real p99 gain demonstrated. The LARP DSP gain ramp and DualSense USB/Bluetooth rumble packets were also adapted with synthetic tests; physical pad and in-game audio remain untested.
- `VICTORY_POOL_READY_SCAN=1` (off by default): a `ONLY_REST` piece from failed placement/creation may sit first in the allocator's FIFO and block later pieces whose GPU submissions are already buried. During a periodic sweep, release each later piece only after its own fence, or the `ONLY_REST` timer; ordinary reuse is fence-strict in this mode. A deterministic synthetic case at the two-spare-block pressure cap retains 19 blocks with FIFO versus 3 with the scan (16 x 64 MiB = 1,024 MiB of **logical block capacity**, not an actual 1 GiB allocation or measured RAM reclamation). These failure/release paths exist, but the frequency of this pattern in the title is unknown. No measured paging or FPS improvement; strict fencing can also retain more memory. Do not enable by default before measuring the actual ordering, pressure and rendering safety.
- `VICTORY_POOL_FENCED_SWEEP=1` (6/12, off, offline regression only): at the same once-per-second sweep, retire later queued pieces whose GPU fence is already buried, or whose `ONLY_REST` timer expired, while leaving the existing ordinary FIFO/rest behavior unchanged. Unlike `POOL_READY_SCAN` it does not make all ordinary allocations fence-strict and never bypasses an unburied fence merely because the timer expired. The deterministic regression verifies the latter, including a front `ONLY_REST` blocker. `VICTORY_POOL_RETIRE_AUDIT=1` counts eligible bytes behind that head and complete blocks actually released (distinguishing logical capacity from system memory). The existing 1 GiB synthetic upper-bound example does **not** establish any real reclaim, paging reduction or p95 gain: inspect the audit in a gameplay capture before deciding to enable it.
- `frame::tick_after` / frame wait test: extract the unchanged tick computation for deterministic testing. A descheduled test can miss ticks, so a real wait must advance monotonically rather than necessarily by exactly one. No pacing optimization or FPS improvement is claimed.
- Staged descriptor-record walk (design-list-translation.md, part A): 5/12 offline recheck of `examples/miss_chain_bench.rs` with 20,000 identical seeded 12-record tables, fixed stack storage and equal serial/staged checksums; six 64 MiB cache thrashers. At 64/256 MiB random working sets the synthetic independent chains show 3.23–5.58x serial/staged (original baseline) and 3.27–4.18x (corrected harness). These are **not A/B gains in the real translator**, and the corrected harness itself is approximately flat against the original when the workload is matched. `State::tables` already reads/hashes words first (`TABLE_WORDS_REUSE`), while the subsequent `listed`, `readable`, epoch and texture-mirror operations have ordered side effects. Neither a representative >=2x gate nor equivalence of a reordered real pass has been proven; no runtime switch or frame-time gain is claimed.
- Additional critical-path screening on 5/12 (no runtime change): scoped submit/card-step and shadow-refresh rewrites did not establish a safe >=0.3 ms frame reduction; second submission checks protect late title writes, and a moved refresh/lookup does not remove it. For texture prep, the prior 96-frame CPU account puts `unchanged` at 280/96 = 2.92 ms/frame and staging at 298/96 = 3.10 ms/frame **summed list CPU**, not critical-wall time. Even removing either entire phase would model about 0.18/0.19 ms p95 at the documented 0.05–0.06 ms frame per ms list CPU, and would break unchanged-upload or texel/remap rules. No local hash/detile shortcut was built. `STAGED` logical bytes do not identify driver-committed pool blocks; no safe residency cap change or >512 MiB reclaim was demonstrated. These are analytical ceilings, not a live A/B of this commit.
- Texture upload-ahead concurrency fix (5/12, not run in the title): `texture/ahead.rs` now publishes `PENDING` and its registry reservation atomically under the same mutex. Before, a second claimant could see `PENDING` before `ON_THEIR_WAY.push` and miss the job, or `listed`/`drain` could leave their bounded wait while its GPU upload or callbacks had not completed. The new waiters cannot allow another upload or bake merely because 1/2 seconds elapsed; they log an overdue wait instead. Failed staging or panic cancels the reservation and wakes waiters, and `drain` cannot mistake an in-flight counter update for an empty registry. Deterministic interleaving tests cover reservation visibility, second claim and cancellation; six focused tests passed. **This is a visual-ordering and safety correction, not a measured FPS gain**. Prolonged device/worker failure can now yield a prolonged wait rather than corrupting resource order; live verification requires authorization.

## Built, off, not run in the game (5/12, ported from the fork CNF-Larp)

- `VICTORY_COPYBACK=1`: textures the card writes and the title's CPU reads come from read-back buffers (`victory_gpu/src/copyback.rs`; places in the title folder, `copyback.*`); `VICTORY_TEXTURE_BACK` is then off. Line "copy-back".
- `VICTORY_STREAM_PAGER=1`: its one run, alone, ended in a null read: mip streaming takes blocks of the title's pager itself, past the five replaced functions, and the replaced init never made that allocator's node table. It now goes in with the replacement of the mip functions as one unit, all or none, as the fork has it (render part 07, 4.3b); `VICTORY_PIECES` needs it. Not run since.
- `VICTORY_VIDEO_PLANES=1`: a movie plane goes to the card once a decoded frame (`video_planes.rs`). Line "video planes".
- `VICTORY_CAPACITIES=1`: the write-combined heap (committed as used) and the alias pool (never committed) get more than the console's (`capacities.rs`). Line "capacities".
- Not ported: the fork's `poolheap` (the pool's host copies share heap memory; it needs the title's undefined-layout barriers passed to the host, ours are translated to legacy states) and its readback objects (buffers; they need the fork's title buffer creation and lock hooks).

## Where it stands (gm5, 30/11 22:20, profile-guided release)

| | 27 to 29/11 | 30/11 afternoon (pgo30c) | 30/11 night (gm5) |
|---|---|---|---|
| p50 / p95 / p99 ms | 31 to 34 / - / - | 21.6 / 34.0 / 41.7 | 19.0 / 28.8 / 37.5 |
| RAM in use / private | 15 to 17.5 GB / - | 18.5 / 12.0 GB | 14.1 / 8.3 GB |
| Commit | 22 to 24 GB | 23.3 GB | 18.5 GB |
| PC memory the card maps | 5.6 to 6 GB | 4.7 GB | 2.0 GB |

gm5 had four freezes over 250 ms (0.35 to 0.88 s): three with the disk's
streaming requests standing, one not attributed.

The title itself, with none of our draws, is 16.5 mean / 15.0 p50 ms on this
PC (ng1), so 60 fps needs nearly all of the layer's cost gone, or less work
asked of the title.

## What holds the frame

- The card: 13.7 ms of the title's commands, some 2 ms of ours (compares 1.36), 4.7 ms idle in gaps. Bound by serial work (waits for idle 46 % of the front end, shader throughput 12.7 %, 105 W of 220): no pass stands out.
- `victory-submit`: 11 to 15 ms of CPU a frame; its cycle is near the card's. Each group takes 2.4 ms to prepare and 2.05 to run (ntm2).
- CPU: 63 % of cycles wait for memory (pmc2). The list threads are 85 to 95 ms of CPU a frame over six threads, 62 % of it in `State::tables`.
- Slopes: 1 ms of card 0.11 to 0.36 ms of frame, submit 0.24 to 0.6, list threads' CPU 0.02 to 0.03 (the last ones depend on which stage holds the frame).

## On in the launchers (gained)

| Switch | Gain |
|---|---|
| `COMPARE_HOT` | -2.7 |
| `LOD_SCALE=0.5` (the title's own LOD distance; not a default since 05/12: lowers the picture) | -2.95, p95 -7.6: the largest |
| `AWAKE_REST` | -1.4 |
| `EARLY_SIGNAL` (with `PAIRED_LANES=0`) | -1.35; **off since 1/12: meshes vanish for a frame (see findings, 1/12)** |
| `MARKS`, `PLACED_BEHIND` (with `EARLY_SIGNAL`) | -0.90, -0.50; **`MARKS` off since 1/12 (the rest of the vanishing)** |
| `RECORD_BEHIND`, `SENDS_BEHIND` | -0.8, -0.6 |
| `LIST_HIGH` | -0.64 |
| `LIST_HOLDS`, `TABLE_ENTRY_ONCE`, `TABLE_NAMED` | -0.6, -0.6, -0.4 |
| `CLEAN_FAST`, `JOIN_FLAT`, `UNDER_SPREAD` | submit -0.5 to -0.6 each |
| `DECLARE_LEARNED` | -0.6 |
| `JOIN_QUEUES`, `JOIN_READS`, `TABLE_LEAN` | -0.77, -0.39, -0.21 |
| `PRESENT_BEHIND` | -0.53 in es3; mixed in others |
| `INPLACE=0` | 29.8 -> 28.1 |
| `SECTION_MB=16` | fewer freezes of mapping; gain not proven |
| `SUBMIT_HIGH` | -0.39 to 0 |
| `FILL_BATCH` | -0.28 mean, p90 -0.67 (one run) |
| `SCRATCH_BAR_MB=1024` | 3.1 GB less PC memory |
| `BAR_POOL` | 0.85 GB less commit, 0.0 ms |
| `BAR_BLOCK_MB=8`, `COPY_BLOCK_MB=8` (2/12) | holes 1,583 to 1,042-1,173 MB, commit -0.4 GB, card -0.3 GB, RAM -0.1 GB, no freeze (mb0, mbk8) |
| mimalloc, profile-guided release | -0.3 each |
| `SPARE_LOW`, library files written once, `lazy::others_held` for running threads alone | the mini freezes and the freezes of 1 to 9 s |
| allocators shared by lists, host code out of RAM, send memory let go | RAM -4 GB (no switch to turn off but `LISTS_PER_ALLOCATOR`) |
| `CBV_SNAPSHOTS`, `LAND_NEWER`, `INDEX_HEAP_SPANS` | correctness and p99; flat in p50 |
| `THIN_VERIFY` (on since 1/12) | correctness, costs +1.4 ms: 0 vanishings in 4,546 frames, ferns absent 0 of 6,480, 24.3 p50 / 35.2 p95 (vf3), against 10 and 22.9 / 33.2 without (pt0). Descriptor records read at translation are read again at the submission; 79 lists a second were translated with others |

## Off: measured flat or worse (do not repeat without a new reason)

**Draws and tables:** `NATIVE_DRAW` M1 +1 (nd2), with constants and kept views in card memory p50 -0.5 but mean flat (nk7); again 30/11 night with the shared allocators: mean 21.1 and 21.3 on, 20.1 off, p95 31 to 32 on, 28 off (gq0, gq1, gq1b). `TABLES_FAST`, `TABLE_MEMO`, `TABLE_REST`, `LISTED_ONE`, `LISTED_LEAN`, `HOLD_LATE`, `REST_LEAN`, `DESCRIPTOR_FAST`, `ROOT_SRV_FAST`, `BIND_PIPELINE_MEMO`, `LT_VIEW_CACHE`, `LT_FIRST_USE_MEMO`, `LT_RETIRE_COARSE`, `LIST_FEWER` (+3.4 to +4.4), `LIST_MORE`.

**R2 in CPU-visible card memory, parked 3/12 (`VICTORY_NATIVE_R2`, stays off; code kept):** run fl2-1203-1203-0058 (live, everything stacked): 0.5 to 2.5 fps, the card 0.4 to 0.6 ms busy and 200 to 600 ms idle a frame. The layer's CPU read about 100 to 150 MB of R2 a frame (1,300 to 4,300 calls a second, 64 KiB each, 190 to 565 MB a second), at the 0.5 to 1.6 microseconds a scalar read of card memory costs; the heap-sync thread stood in "write watch: asking" and the submit thread waited on a held range. The reads are the heap-sync's of the descriptor pages the write watch (guards) reports written: the descriptor heaps the layer must read on the CPU to translate live in R2, so R2 in CPU-visible card memory means CPU reads by design. Ceiling was about 0.4 ms of card (replay, findings 3/12), so not worth it. Streaming loads (`movntdqa`, 60 times a scalar read in the probe) and a tally of reads by call site were added and not run. Do not repeat unless the descriptor heaps leave R2 or the title's own stores tell the changed slots. (3/12, native-mem: the descriptor heap is R0+R1+R2 and tables share chunks with constants, so only a front gap plus a title patch of the table allocation and the chunk base can split it; see findings.)

**Taken out of the tree 1/12 (patch `<data dir>\patches\flicker-probes-1201.patch`):** `THIN_AFTER=1` (a recording translated only once submitted): 0 vanishings in 4,536 frames, 25.4 ms p50 against 22 to 23 (ta1); it did not mend the added flicker (ta2: 437 of 6,480 absent); replaced by `THIN_VERIFY`, which keeps the early translation. `SEND_ONCE` (a page whole at its first refresh of a frame, with `WC_NO_BACK`): 90 in 2,900 frames and the plants gone (so1); with the owed pages sent at the frame's end 9 in 2,885, as `WC_NO_BACK` alone, for 25 MB a frame more over the bus (so2); not a fix. `ROUND_INSIDE` (copy the ranges between copies on the card): nothing to do, no ask crosses the end of a buffer (crw2, crw3) and the big copies are windows of ours (als1: 17 in 108 s, no gain). The probes `THIN_LOOKED`, `PRESENT_HOLD`, `CROSS_WATCH`, `KEPT_WHERE` and the `DIP_*` ones went with them.

**Measured 1/12, evening (PresentMon):** `SCREEN_SWAP` on (display p95 31.3 to 26.5); `EARLY_SIGNAL`, `SUBMIT_FRAMES` 2 and 3 nothing once the flip is direct (the card is the wall); the `NULL_*` bounds of the card are in findings.

**Measured 3/12, off, replay only (claude/native-passes):** `LOOP_LANE_EXIT=1` (a compute loop whose wave has no live lane leaves instead of spinning to the 4,096 guard; one program of 1,293 changes, c4183d3c 0.46 to under 0.05 ms, frame -0.46 ms in the replay, pictures equal outside the run noise); `=2` (14 programs, -0.48 ms, the 13 others under 0.02 ms). Findings, 3/12.

**Measured 1/12, off, not in the launchers yet:** `PLACED_FORWARD` with `RESULTS_RING`: p95 31.2 to 25.0 in g5fwd with `EARLY_SIGNAL` and `MARKS` on; without them p90 -0.4 and -0.5. `LATE_WAIT_LISTS=1024` breaks the picture.

**Compiled, not run (3/12, claude/alt-frames):** `LINE_SPIN` (the line thread looks again every 20 us instead of a 1 ms timed wait at a memory value the title's CPU writes; findings.md "The alternation of long and short frames"). A/B: `VICTORY_AB=2,VICTORY_LINE_SPIN`.

**Compiled 3/12, not run (claude/lane-stands):** `LATE_FENCE` (a wait for a fence that a queue signal behind flights in the air will set counts as met, as a value wait does; off, `VICTORY_AB=2,VICTORY_LATE_FENCE`) and `TABLE_PREFETCH` (prefetch of the slot state of a table's dynamic run; off, small expected gain). The line's stats now split the stands by cause (findings.md, "The line's stands split by cause").

**The submitting thread:** `FRONT_AHEAD` (+0.3 to +0.6), `FRONT_JOINT` (+2.15), `ASK_*`, `STALE_LEAN`, `STEPS_WALK`, `WRITES_FRONT`, `REFRESH_PIECES`, `GROUP_PASS`, `PLAN_ONCE`, `FILLS_BESIDE`, `WRITES_BESIDE` (+0.48), `STALE_BESIDE`, `UNDER_SERIAL`, `UNDER_CHUNK`, `WIDE_*` ways to fork and join, `LANE_CORE`, `HELPER_TOP`, `HELPERS_HIGH` (p95 +2.8), `TITLE_HIGH`, `LIST_AWAY`, `TITLE_WIDE`, `TITLE_RECORD_WIDE`, `FENCE_NOW` (crashes), `SUBMIT_FRAMES=2`, `SUBMIT_PIPELINE` (dropped three times), `JOIN_MORE`, `ASYNC_COMPUTE` (+0.6 to +0.7), `COMPARE_LATE` (-0.01), `TELL_EXACT` and `TELL_EXACT_ASIDE` (2/12, branch `claude/gpu-relay`, not run: they move some 0.45 ms of a landing's bookkeeping behind the tell, which is `TELL_FIRST` again; `ASIDE` holds descriptor slots up to 64 flights longer, the road to dropped draws; thrown away by review. The title's own fence wait is a polling loop (field-notes); measure how much of the frame it is before any work on it).

**Model only 3/12 (claude/submit-chain, 4):** `PREP_OTHER_QUEUE` lets the prep model admit a group on another queue; ceiling 18.4 to 10.1 ms of preparing a frame if all 7.3 queue refusals pass the other tests (not known yet), 11.7 with the pool contention. No dispatcher, nothing prepared beside anything.

**Not built 3/12 (claude/submit-chain, 3):** a two-stage submit lane (ask and refresh of k+1 beside the rest of k): the `PREP_MODEL` replay gives 18.4 to 17.8 ms of preparing a frame (0.6 ms), 1.2 of 9.8 groups admitted beside the one before, 7.3 refused as another queue. Hazards in findings, 3/12.

**Run 3/12, parked (claude/submit-chain):** `PLACED_PRECISE` (run sc1-1203-1203-0310: "left out 0.0", no effect) (the submitting thread's wait for the send thread's puts of copies done in lists, 2.1 to 2.5 ms a frame in stack5, made only where a put can meet the submission's spans and only up to the tail that holds it). Not repeated: asking the write watch in shards on helpers (microbench: 1 thread 0.91 ms, 2 0.84, 4 1.27, 6 8.8, 8 21.6; the kernel takes askings one at a time). Findings, 3/12.

**Run 3/12, parked (claude/submit-chain, 2):** `WARM_AT_CLOSE` (run sc1-1203-1203-0310: 7761 copies refreshed with nothing new, 11.7 ms of threads, p95 26.1 against 25.4 base, frame flat) (refresh of a list's copies on threads of their own when it closes, nothing marked done; microbench: the submission's refresh 1.54 ms cold, 0.17 / 0.44 / 0.93 / 1.54 with 0 / 10 / 50 / 100 % of the writes after the close). Findings, 3/12.

**Run 3/12, on in the launchers (claude/readback-cut, `rc1-1203-1628`, 72 pairs, quick ab):** `LAND_ONLY_READ=1` (a touch of a piece left on the card lands that piece alone and bans only it; before, one touch landed the copy's every piece and ended its leaving): p95 -0.49 ± 0.23 ms (-2.1σ), mean -0.12 ± 0.09, p50 +0.00, CPU -0.64 ± 0.60 ms, 0 crashes. `LAND_CENSUS` (copy-back by copy, diagnostics) stays off. Findings, 3/12.

**Compiled 3/12, not run (claude/submit-path):** `SWEEP_WORKER` (the whole once-a-second sweep on its own thread; flight poles fl4: idle host textures 10 ms and more in the slowest frame of 13 of 124 seconds). See findings, 3/12.

**Compiled 3/12, not run (claude/refresh-bw):** `COPY_AVX=1` (off, live with `VICTORY_AB`): copies of 16 KiB and more by 32-byte vector loads and stores with a prefetch, not `rep movsb`. Microbench: write-combined destinations +15 to +49 % on one thread, cached memory within noise; the refresh's byte moves live run at 2 to 8 GB/s a thread against 20 to 40 in the lab, so the routine is not the cost (findings, 3/12, claude/refresh-bw). The diagnostics line "moves of title memory per frame" gives the live rate by size.

**Compiled 3/12, not run (claude/card-budget):** `CLAMP_RANGE` (a title barrier that names indirect reads on a buffer no single copy covers notes its address range, so the executions reading records inside it skip their clamp: 57 such groups and 2,108 clamped executions a frame in the live line of 3/12; replay bound for all 108 clamp passes -0.50 ms, picture equal; off; needs `CLAMP_GONE`). Fresh capture `rec1203/capture-2` and the card's split by owner: ours is under 1 ms of the replay's 15.0, the title's 14.2 (findings, 3/12).

**Run 3/12, parked (claude/chain-redesign):** `ASK_LINE=1` (run al1-1203-1203-0438: 9.4 submissions asked for, 0.2 answered by the standing asking, 9.3 fresh askings holding 68.0 lists of the line besides their own, it ended 8.2 a frame at a list it did not hold; asking section 2.82 -> 3.76 ms, screen p95 25.1 -> 27.2: worse; the lists of the next submission are not in the line, translated, when the asking runs) (off, live with `VICTORY_AB`): one asking of the write watch for a submission and the translated lists behind it in the line, kept for the submissions whose lists it holds (the kernel's cost is a flush for each asking that meets a write in a 2 MiB table, not the bytes). Microbench: 9 submissions a frame asked alone 2.1 to 2.5 ms, 2 to an asking 1.19, 3 to an asking 0.91. Test `a_carried_asking_leaves_no_write_unnoticed`. Findings, 3/12. Rejected there with ceilings: cold-region guards (0.5 ms, costs title faults), blind refresh of hot regions (more bytes), a walk on a helper (the kernel is serial), joining more submissions (`JOIN_MORE` lost).

**Compiled 3/12, not run, parked (claude/chain-redesign, 2):** `FILLS_AT_CLOSE=1` (off): the fills of a list made when it closes, checked at the submission by the journal (an asking of the write watch before the bytes are read, another at the submission). Microbench (243 lists of 49 fills of 85 bytes, hot cache, one thread): the fills on the lane now 0.09 ms a frame; early 0.51 ms on the list threads at the close, 0.23 ms checking and 0.04 redoing on the lane. Hot, it loses; the live 1.4 to 1.7 ms of `fill_now` must then be cold source lines and wakes, which a read on another thread moves, not removes. Not run.

**The card:** `BARRIER_PRECISE`, `BARRIER_ELIDE` (5 % of the waits can go, 19 % at most), `BATCH_PAST_WAITS`, `BATCH_PAST_TEXTURES`, `COPY_EXACT`, `COPY_BATCH`, `STEPS_JOIN_READS`, `HAIR_SHADOW=half`, wave sizes, fused multiply-adds, `RDNA_FLOAT`, `NV_FLOAT`, series-S profile, smaller GI, `RENDER_SCALE=0.5`, `SHADER_UNIFORM_CB` 1 and 2, `BVH_FAST_MEM` for raster work, `ASYNC_COMPUTE` (+1.7 card), the title settings particle shadows, soft shadows, vehicle LOD bias and decal quality (nothing), merged ExecuteIndirect (no fixed cost to save) (2/12 night, findings).

**Not measured in the game (3/12, branch `claude/tables-inplace`):** `TABLES_INPLACE=1`, tables with constant buffers kept in place on the title's slots (this PC has no raw twins: views capped at 1,000,000, so only constants on 256 bytes; `TABLES_INPLACE_CENSUS=1` counts them). One thread, hot cache, no shaders: 2 constants and 10 buffer views a table 2.56 us afresh, 2.25 in place (-12 %); 3 constants 0.86 against 1.9. Findings, 3/12. Follow-up (4/12): `CB_ALIGN256=1` (off) makes the title ask 256 of its constant allocator at its seven sites (loader patch, facts in the title folder), so most constants qualify; the stats line gives every refusal by reason. Not run in the game.

**Not measured (3/12, branch `claude/issue-3`):** `STUCK_WAIT_MS` lets the oldest wait of the line go when nothing meets it and no present forces it (public issue 3, a hang of 30 s in the first story intro). Off; a diagnostic line (`E-GPU-QUEUE-BEHIND-LINE-STUCK`) is always on. Whether it is the cause of the player's crash is a hypothesis: see findings, 3/12.

**Memory:** `WINDOW_HOLDER`, `WINDOW_RETIRE`, `ROOT_CBV_BOUND` (no fewer bytes), `COPY_POOL_APART`, `COPY_POOL_MB`, `PORT_POOL`, `CARD_BUDGET_MB=6800` (frame 22 -> 72 ms), `CARD_ROOM_FOR_TARGETS_MB=1400`, allocators made anew at a reset, 64 KiB pages, `WC_IN_VRAM`, idle host lists let go (they cost 0.2 MB each), texture block holes (13 %), `TEXTURE_PAGES_TRIM` and `TEXTURE_PAGES_WATCH` (2/12, branch `claude/mem-tex`, not run: `VirtualUnlock` of the title's pages behind uploaded textures leaves commit as it was, our texture hash reads the pages of every sampled texture again every 8th frame, and dirty pages go to the pagefile; thrown away by review).

**Paging and the machine:** `GUARD_HOT`, `MEM_64K_PAGES`. The hypervisor stays (the owner's decision).
- `NATIVE_RING` (`VICTORY_NATIVE_RING=1` oracle only, `=2` stage 2): the title's R2 constant chunks followed by hooks at their three refills and the recycle, so the watch is told by the title's allocator instead of by guards. Frame gain 0 (in-run A/B, PresentMon: GPU busy +0.01 ms, frame -0.03 ms, both within +-0.33). Off; do not repeat unless the card stops being the wall. Census: R2 is about 2.4 ms of title-thread time a frame (protect 0.47, unguard 0.74, about 110 faults of 11 us); title faults 316 to 228 a frame. Replay: R2 read over the bus +1.4 ms on the card; as a copy source +0.2 ms card and 0.6 ms copy queue. Oracle covers 99.1 % of the writes in taken chunks (100 % with the tail node); lists reach one thread's chunks only (visible part, about 8 % of the bytes). Stage 2 A/B (nm-ab1, quick+ab, 24 phases of 6 s): GPU busy +0.01 ms, frame -0.03 ms, GPU time p95 -0.23 ms, all inside +-0.9; the card is the wall. The judge, with its trip on, gives the ring up in the load on a difference at +0x60 of the lowest allocation of a fresh chunk (traced statically, not run: the title keeps command records of 124 bytes in its own stream and patches link pointers into the slots at +0x60, +0x68 and +0x70 after the list is closed; the judge now ignores a word that became a pointer into the chunk area, from zero or from another such pointer; untested in the game).

**Compiled 3/12, not run (claude/list-driver):** `TWIN_COPY` (the raw twin of a raw buffer view copied from the view's slot, not made by a second driver call, only in the lists' own heaps; microbench: a buffer view 63 ns hot against a copy 2.8, descriptors are 32 plain bytes and the copy equals the made one; at most 1.6 ms of list-thread CPU a frame by the stacks), `FOUND_BIG` (the thread's remembered buffer finds in 8,192 places, not 1,024: `shadow::lookup` is 7.3 % of the list samples). Counters: views of lists' tables found / carried / stale / made new; asks answered by the table or the map. The driver frames of the list threads are mostly cold memory, not call counts: the frame's calls at the bench's hot prices are 2 to 3 ms of 85. Findings, 3/12.

**Compiled 3/12, not run (claude/watch-dead):** `WATCH_LAZY=1` (off, live with `VICTORY_AB`): the one asking and the refreshes go by the pieces the submission's lists read, not by the span of a copy (holes of 1 MiB or more are left, asked at the first read). Counters on the line "refreshes by pieces". Findings, 3/12. The census row "R0 asks 642 MB" is an artifact of counting a joined asking under its first address.
**Compiled 3/12, not run (claude/heap-watch):** `HEAP_WATCH=1` (off, live with `VICTORY_AB`): the heaps' records round copies of a changed page only the slots it compares (a page with none is not read); `HEAP_WATCH_ASK=1`: it asks the watch only up to the last slot with a host counterpart. Off the lane: the round runs on its own thread (the submission waited 0.00 ms for it); the cut is the pool's CPU and memory traffic, not the chain. Findings, 3/12.
**Compiled 3/12, not run (claude/copy-174):** `ASK_PRUNE=1` (off, live with `VICTORY_AB`): the write watch's answer to a refresh holds only the notes above the lowest asking after which the span's pages were taken (the 182 MB heap's 14 whole-buffer refreshes a frame, 12.7 of them empty, 4.8 ms of diagnostics thread time; the walk of 2,800 noted pages 19.5 to 1.2 us in a microbench). Card ceiling 0 (capture-2 replay 15.81 / 15.77 ms, picture equal). Findings, 3/12.
**Run 3/12, parked (nw3-1203-1203-0749, against nb0-1203-1203-0739, same exe, PresentMon 60 s):** `WATCH_LAZY=1`, `HEAP_WATCH=1`, `HEAP_WATCH_ASK=1` and `ASK_PRUNE=1` together: screen p50 19.39 / p95 25.33 against 19.12 / 25.63, flat. WATCH_LAZY split 0.1 submissions a frame (spans have few holes); HEAP_WATCH left 0.03 of 7.1 MB unread; the asking section went 2.80 to 3.62 ms. All four stay off.

**Translated, not run (5/12, branch `claude/larp-water-passes`):** `SHADER_PATCH=1` (off): code rules of the title's facts (`victory_shader::patch`). The decal heap's defragmentation walks its heap with one thread, translates a lane at a time (470 -> 307 IR instructions, no meetings of host waves) and leaves the left-out lists; the water's tiled light and volumetrics get their shared words written by every lane but stay wave-wide and behind their own switches. No card time and no picture: a capture records no dispatch of a left-out pipeline, so replay cannot show them. The other fork's hand-written HLSL for the water volumetrics was not ported (about 2,600 lines a program against its own binding interface).

**Ported, replay only (5/12, branch `claude/port-replace-shaders`):** `SHADER_REPLACE=1` or `water,compute,pixel` (off): the CNF-Larp fork's hand-written HLSL by program hash, the sources outside the repository, adapted and compiled by `scripts/compile-replace-shaders.py` (21 compute and pixel programs; its ray-tracing ones need that fork's host ray tracing). `rec1203/capture-2` records 11 of them: the same presented picture, card 16.42 -> 16.14 ms (replay `--compare`, 8 loops). What they write (`replay --images`, textures equal in three plain runs) is the translation's bit for bit except the scalarized decal resolve (about 0.1 % of a 960x540 G-buffer, by the file's own reading of lanes with no defined value). The water volumetrics are compiled and no capture records them. **Run in the game 5/12: picture faults** (a black rectangle with straight edges over sky and trees; dark tiles over water and ground; the same scene without the switch is clean). The program at fault is not known: the 11 the captures record leave the picture alone in replay, the other 10 are in no capture (191ecaed66eea3b1, b1eb5db361c10621, b8f3f7979d6bbc50, c07823591d4c66c0, 7c649c422f6208e4 and the water group's other five). The list takes hashes and `-` entries to leave out (`1,-<hash>`). Stays off.

## Instruments

- The flight recorder (`flight.rs`, 3/12, branch `claude/flight`, compiled and microbenched, not yet run in the title): always-on rings, the card's time per submission, counters of what switches did, dumps at a freeze, a crash, F10 and exit. Not an optimization: it is the way to read what a combined run did. Its one cost to watch is the two timestamp lists per submission (`VICTORY_FLIGHT_CARD`).

- The card's live time by kind (3/12, branch `claude/card-live`, compiled, not run): the flight line splits the card ms into title lists, title compute queue, own lists (present), our sends, fetch, and DLSS (timed inside the title lists). `VICTORY_PRESENT_LEAN=1` (off): clear only the bars of the back buffer. See findings, "claude/card-live".

## Unsound or refused

- `COMPARE_RARE`: a write found up to three frames late (-0.48 mean). Out of the launchers.
- `STORE_MARKS`: programs mark the 64 KiB pieces they write so the compares read only those. In-run -0.57 mean, p95 -2.5 (sm1). Its check said about 100 changed pieces a frame without a mark (sm3), but that check was wrong: it read bit 1 of the compare's result as "missed", and bit 1 is a bit of the piece's hash (half of all changed pieces). The real miss rate is not measured. Branch `claude/gpu-marks` (2/12) has the corrected check and the repair of `store-marks-2`; its review (2/12) holds it back: a registry test fails (new error ids), the check hides misses near our own copies, the A/B compares two arms that both carry the marks, and the ceiling is small (compares are 1.74 ms of the card, about half can be skipped: 0.4 to 0.7 ms). Parked. Widened on `claude/marks-wide` (3/12, behind `VICTORY_STORE_MARKS_TYPED`, `_NARROW`, `_CENSUS`; not yet run in the title): the offline census finds 87 % of the unmarked programs unmarked for the typed buffer store only; see findings.
- `TELL_EARLY`: lights flicker. `PAIRED_LANES=1`: foliage and hair vanish. `LEVELS_ON_DEMAND=1` and `FRAME_INTERVAL_MS=0`: dark interiors.
- `SWEEP_ASIDE`, `PLACED_EXACT`, `BATCH_PAST_WAITS` flipped together from the start: the title's hang watchdog in loading (agt1; which of the three is not known).

## Not possible on this PC

- The frame recorder (`VICTORY_RECORD`) is refused: it wants 1 to 10.6 GB beside the running title. `VICTORY_RECORD_STREAM=1` (2/12, compiled and tested on a made-up frame only, not yet run in the title) keeps page hashes instead of copies. A frame for `victory replay` needs more memory or a recorder that writes its baselines out.
- 60 fps from the layer alone: see the title's floor above.

- CPU-wall retest, 3/12 (cpu1-1203-1203-0409, one release run against cl2-1203-1203-0347 the same morning): `TWIN_COPY`, `FOUND_BIG`, `LIGHT_LOCKS`, `VIEWS_PERSIST`, `TABLES_FAST`, `COPY_AVX` together: screen p95 25.06 -> 25.83, CPU busy p50 19.25 -> 19.85, card p50 16.36 -> 16.86. Off; the list threads' driver share is cold memory, not call count.

**Compiled 3/12, not run (claude/mem-census):** `VICTORY_MEM_CENSUS=1` (off; diagnostics build): the census of title memory by class, a "memory census by class" line group in the periodic stats (asks, refreshes, fills, reads of ours by call site, guards, sends, fetches, card readers; per class and its heaviest regions). Instrument, not an optimization. First reading in findings, 3/12 (claude/mem-census): of the 15.0 ms of asking, refresh, fills and send, R2 is 6.8, R3 + R4 1.7, the 16 GiB reservation 2.2 and the 1.3 GB pool 2.1 (shares of the 2/12 diagnostics census over the release sections).

**Compiled 5/12, not run (claude/writer-census):** `VICTORY_ANNOUNCE_CENSUS=<folder>` (off; diagnostics build): the writer census for announcements patched into the title: code addresses of CPU writers of watched memory, of rewrites of records THIN_VERIFY finds changed, of fences and memory values, of CPU reads of card-written memory and of texture creation, writes and frees, as CSVs; `scripts/announce-resolve.py` names the functions. Instrument, not an optimization. A sample, not a trace: see `crates/victory-gpu/src/announce.rs`.

**Run 3/12, parked (lf1-1203-1203-0931):** `LATE_FENCE=1` and `TABLE_PREFETCH=1` together: 0.0 fence waits a frame went on behind a signal in the air (the lane's stands are 0.93 ms a memory value and 0.84 ms a translation not done, 0 a fence), screen p50 18.67 / p95 25.77 at card 17.1, within the run-to-run noise of ~1 ms (ar0-1203 with neither: 18.42 / 25.07). Both off.

**Rejected on paper, 3/12 (claude/list-pole): a cache of the list threads' views and tables across frames, to cut the slow-frame pole.** No switch built; no run.
- The six threads are even in the slow frames: in the last 60 flight lines of wd4-1203-1203-1020 the third list thread is 0.93 of the first on average (worst 0.85), 25.6 ms against a 27.9 ms frame. It is not one long list on one thread. Their 25 ms of wall holds some 15 ms of CPU each (85 to 95 ms over six): the rest is waiting for a core (14 of 16 logical processors busy, findings 2383).
- How many of the 30,000 views a frame repeat an earlier frame's: cpu1-1203-1203-0409 ran `VIEWS_PERSIST=1` live: of 31,000 views 3,800 to 4,400 carried over (14 %), 1,300 to 1,800 stale and made again (5 %), 24,000 to 25,000 made new (78 %). The title writes its records into new slots each frame, so a key by slot misses. A key by content is the patch `view-memo-cbv-straight-1130` (list CPU -0.5 ms, frame 0.0).
- Ceiling: views are 16 % of the list samples (12 to 14 ms of CPU). The 14 % carried is 2 ms of CPU; with the stale ones 2.7. At the causal slope of 0.02 to 0.03 ms a CPU ms that is 0.05 to 0.08 ms of frame. Taken as the pole (2 ms over six threads, times 25.6 / 15 of wall to CPU) it is at most 0.57 ms, and only if the frame followed the list threads one to one, which the burns refute. Measured: flat to +0.17 (ag1, cpu1).
- Driver calls: `TWIN_COPY` takes the 12,300 twins a frame from 140 ns cold to 3 ns: 1.7 ms of CPU, 0.05 ms of frame. All driver frames of the list threads are 9.6 % of the samples (8 ms); no call can all go, and that sum is 0.25 ms of frame.
- Lock and first-touch lines (`keep_swap`, `listed_write`, `mirror_inner`) are in `TABLE_PREFETCH`, `HEAP_KEEP_FREE`, `LIGHT_LOCKS`: flat.
- Verdict: reject all. What is left for the pole is the CPU the process takes from the six threads (waiting for a core), not what they compute.
- `ASK_REGION=1` (32 MB gap, `VICTORY_NATIVE_R2` wide; 4/12 build `c03292cd`): pieces of a submission less than 32 MB apart are one kernel asking. In-run A/B ar32-1203-1203-1034 (48 pairs): p50 +0.08 +-0.10, p95 +0.37 +-0.16, submit thread +0.77 +-0.06 ms: worse. The walk of the pages between (2 to 4 ns a page) costs more than the 8 us call it saves. 8 MB untested (the ranges are dense, so the gain would be small). Off.
- Lock-free memo read for the front's refresh spans (4/12, rejected on paper, not built): 92 % of a front's spans copy nothing at about 1 us (the memo `nothing_new_since` is on through REFRESH_MEMO and CLEAN_FAST); a seqlock in place of the memo's mutex saves about 20 ns a span, 7,676 spans a frame is 0.15 ms of work spread over the flush's threads, under the 0.3 ms noise line. The rest of the 3.5 ms is the 8 % that copy (500 spans, 57 MB a frame, real bytes) and the walks. Skipping copies a former submission of the frame took is `VICTORY_MARKS`, off since 1/12 for vanishing hair and foliage.

**Replay 3/12 (claude/card-shaders):** `LEGACY_MUL_PLAIN=1` (off; not exact: 0 times infinity or NaN is NaN, a zero keeps its sign): capture-2 -0.9, capture-3 -1.04 ms on the card, picture bytes equal in both; needs a live check of the picture before it goes on. Rejected on paper and by probe: the mesh programs' declared counts (halved maxima: mesh draws 2.86 -> 3.01 ms), a proven-finite elision of the guard (0.0), dispatch cost by program size (flat).

**Replay 3/12 (claude/card-shaders, 2):** `LEGACY_MUL_EXACT` rejected: the exact forms cost the same 5 ops as the guard (operand-select form, replay capture-2 16.06 -> 16.10) and only about 24 % of the 702,449 multiply sites are provable (about 0.2 ms, under the bar). Only `LEGACY_MUL_PLAIN` (inexact) carries the gain.
**Not built 3/12 (claude/prep-lane):** the two-stage submit lane with the range test as admission. Run prepr3-1203-1209 (the model with the refresh-over-written refusal, hazard 2): 11.3 groups a frame, 4.5 admitted, 5.3 to 5.9 read what the one before writes or have refreshes over it; line 11.7 -> 11.2 ms with 2 workers (13.1 with the parallel parts 35 % dearer, a loss), 9.6 with 3 (11.3 dearer, 0.4 ms). Less the CPU of the lanes (0.15 to 0.35 ms of frame at 0.6 to 1.0 ms a CPU, 4.6 to 6.6 ms of hand-overs, contention and wakes a frame), the net is 0.1 ms, under the 1 ms bar and the 0.3 ms noise. The 3.6 groups the first run (prepr2, without hazard 2) admitted more were refused because their refreshes touch what the group before's shaders write: letting them in needs the virtual declares, and the ceiling line (steps' refusals all gone) is the same 4.5. Not repeated: widening admission by the range test alone; only virtual declares could move the 5.3, and the model for them is the ceiling of prepr2 (3 workers 10.1 dearer, 2.4 ms before CPU), unmeasured as safe.

**Rejected on paper, 3/12 (claude/next-ms, from lm0-1203-1203-1151 PresentMon, 4,609 frames, and the flight dump flight-5548-at-2, 142 frames): no lever of 1 ms or more is predicted.** Budget and table in findings.md, "The slow 5 percent of lm0 (3/12, claude/next-ms)". One line each:
- Present pacing (hold the short frame's present so long and short even out): the pair sums to 2 intervals (lag-one -0.46, 2-frame mean p95 23.05 against 25.90 single), but holding a present can only lengthen the short frame; it cannot shorten the long one, and `PRESENT_DEADLINE` is on already (late_us 59 of 59 presents a second). Predicted 0 ms of p95. Rejected.
- Card cuts already built and off (`LEGACY_MUL_PLAIN` -0.9 to -1.04, `CLAMP_RANGE` -0.5, `LOOP_LANE_EXIT` -0.46 card ms; together about -1.9): in the slow 5 percent GPU busy is 17.81 against 16.88 in the median frames (+0.93) and the interval is 28.92 against 18.09 (+10.83); the card stands idle 6.7 against 0.9 ms (GPU wait). Causal slope 0.11 to 0.36 ms of frame per card ms gives 0.2 to 0.7 at p50 and at most 0.3 at p95. The block-level slope of 1.7 (16 and 60 frame blocks, r 0.75) is the scene, not a cause. Under the bar; each also needs a live look at the picture. Not repeated here.
- Cut one logical CPU of ours (slope 0.6 to 1.0 ms a CPU, fcburn2): needs about 18 ms of the list threads' 85 to 95 ms of CPU (20 percent) or the same from elsewhere. List threads: 52 spans a frame of 0.30 ms, 16.0 ms of 18.3 in span, 2.2 ms in gaps; no site above 1 percent (usn2 profile: driver 40 percent inclusive, State::tables 64 percent inclusive but spread). Nothing of that size is on the table.
- The send thread's `ExecuteCommandLists`: 9.8 calls a frame, mean 0.93 ms, p50 0.66, p99 3.56, max 6.12; 9.1 to 9.7 ms a frame, the same in the slow 5 percent (9.43) as in the median (9.68). It is driver time, one thread, below the card's 1.7 ms a submission; not the cause of the slow frames. Not built.
- The title's present thread waiting for the previous present to be sent: 0.75 ms a frame (0.47 median, 1.79 slow). It is the symptom of the send backlog (`PRESENT_BEHIND`, `SUBMIT_FRAMES` 2 and 3 already tried). Rejected.
- DirectStorage streaming threads (16, our emulation): 1.9 ms of thread time a frame in the median, 2.9 in the slow 5 percent; at 0.6 to 1.0 ms a CPU that is 0.1 ms of frame. Rejected.
- The title main thread's `XMemMapPhysicalPages` 0.58 ms a frame and the guard faults of two title threads 0.5 and 0.3 (about 1.4 ms of title thread time): `NATIVE_RING` took the faults down 316 to 228 for 0.0 ms. Rejected.

**Rejected on paper, 3/12 (claude/cpu-title): the title's own threads, looked at for CPU burnt waiting. No switch built; no run.** Source: ustack of usb0-1203-0744 (base; the title class 725 running samples of 203 a thread, so 1 percent is about 0.036 CPU, 0.8 ms of CPU a frame; the bar of 0.3 ms p95 is 6 ms, about 7 percent) and of usn2-1203-0746 (native R2, parked: its 22 percent function is the title's culling reading card memory, not a wait), with the code of `victory-hle`.
- The title's waits (`WaitForSingleObject`, `WaitForMultipleObjects`, `Sleep`, `SetEvent`) go to the host's kernel32 as they are; `victory-hle` answers none of them. No answer there returns early, rounds a timer or turns a wait into a spin. The waiting samples (12,460 of 13,185) are idle threads (57 percent `NtWaitForSingleObject`, 13 `WaitForMultipleObjects`), not burnt CPU.
- The one spin loop of the title in the samples was the main thread's fence wait (`FENCE_PARK`: 0.22 CPU, 5 ms of CPU a frame, predicted 0.25 ms p95, measured 0.0 to +0.4: the model holds, and a cut of this size is under what an in-run A/B reads).
- What `victory-hle` burns inside title threads, by inclusive samples: `apu` opus decode 2.8 percent (2.3 ms of CPU a frame; a decoder twice as fast saves 1.1 ms, 0.06 ms p95), `GetAsyncKeyState` of the input thread 0.7 percent (the poll is 8 ms, 247 keys a poll, 0.6 ms a frame), the `dsp` convolver 0.4, `XMemMapPhysicalPages` about 1 (tried). Together 4 to 5 percent, 4 ms of CPU a frame: even all of it gone is 0.2 ms of p95. The XMA decoder thread is 3.7 percent of our class (1.6 ms).
- Our code in title threads that is larger, the write guard faults (`KiUserExceptionDispatcher` 6.8 percent, `watch::install::on_write` 5.1: 4.6 ms of CPU a frame), is the watch's, not a wait; `NATIVE_RING` took the faults 316 to 228 for 0.0 ms.
- The title's wake and wait traffic (cprof2: about 1.3 CPU, 25 percent of its CPU) is its job system's `SetEvent` and semaphores. A cut means patching that system (or spinning before sleeping, which adds CPU); no sample names one site above 1.2 percent (`ZwSetEvent`). Timer resolution (`timeBeginPeriod(1)`) is the title's `Sleep(1)` contract; a coarser one changes what the title sees. Rejected.
- Verdict: nothing in the title's threads or in our answers to them predicts 6 ms of CPU a frame. Not built.

**Rejected on paper, 3/12 (claude/cpu-cut): a cut of the spins and polls of our threads.** No switch built; no run. CPU a frame of ours from the burnq base phases: submit 13.7, wide 8.7, ours 26.6 (49.0 ms of 245.6 in the process); spins and polls of ours: `LINE_SPIN` 2.45 ms (on, the latency cut), present hold spin at most 0.6, `wait_taken` at most 0.17, the rest off or under 0.1: 3.2 ms, which at 0.05 ms of p95 a ms is 0.16 ms, under the 0.3 ms noise line. The land pool, the relay and the send thread park, they do not poll. What is left of ours is work (driver, bytes, the kernel's write watch, audio). Findings, 3/12 (claude/cpu-cut). The A/B line now has the CPU by thread name.

**Compiled 3/12, not run (claude/cpu-lists):** CARD_FILL_ONCE=1 (off, live with VICTORY_AB): a list fills the same card bytes once while its epoch stands; counter in the native r2 line. The list threads re-ranked at 0.05 ms of p95 per ms of CPU: findings, 3/12.

**Rejected 3/12 (claude/card-shaders, live picture):** `LEGACY_MUL_PLAIN` (card -1.1 ms) makes vegetation vanish for single frames, 0.75 per 1,000 against 0 (mp1/mp0-1203); findings, 3/12. No exact form keeps the gain.

## claude/xlate-lanes: what of the translation's shape costs card time beyond the multiply guard (3/12, replay only, no game run)

Method: `victory replay <capture> --retranslate` now writes a census with `VICTORY_SHADER_CENSUS=<file>` (host instructions by kind, and `<file>.origins`: by the console instruction each was made for, with its selects, compares, guard selects and how often it was lowered). Capture-2 of rec1203, 1,252 programs, `VICTORY_HOST_MAX_WAVE=32 VICTORY_HOST_RDNA=0`. Time-weighted by the top 60 pipelines of a detailed replay (5.75 of 16.3 ms; the rest of the list is flat).

| class | share of host instructions (all programs / top 60 by time) | verdict |
|---|---|---|
| legacy multiply guard (cmp, cmp, or, select = 4 per multiply) | 19 / 16 % by tag, 30.5 / 25.8 % by origin (the multiply and its operands' bitcasts) | the only class above 0.3 ms (-0.9 to -1.1 measured with the plain form, which is not exact); no exact cheaper form found, below |
| lane predicate selects (exec guard `select(g, x, old)`) | 1.0 / 1.4 % | under 0.1 ms by share |
| boolean logic on i1 (and, or, xor) | 7.0 / 5.9 %, of which 70 % is the multiply guard's `or` | rest about 2 % |
| wave and quad operations (ballot 1,059; read-lane 21,502; reductions 1,879; quad 6,750 in all programs) | 0.3 / 0.6 % | nothing to cut |
| index clamps, loop counters | 0.1 / 0.1 and 0.4 % | nothing |
| bounds checks of constant-buffer loads (`s_buffer_load*`, ratio 3 to 37 host per console instruction) | 9.5 % static, 8.3 % by time, mostly scalar (one value a wave) | not measured; the loads are uniform, a bound would be a guess |
| NaN and zero-sign handling of min, max, max3, med3, cmp_class | 6.5 % static | each under 0.15 ms by share |

Replay arms (13 loops, card lock, both arms retranslated by the same build, picture the same bytes in all):
- `min(|a|,|b|) == 0` in place of two compares and an or in the legacy multiply (exact: DXIL's min returns the other operand for a NaN, so the smaller magnitude is 0 exactly when an operand is ±0): +0.07 ms (16.04 -> 16.11). The driver already makes the same code from the two compares. Not built.
- exec-guard selects not made at all (a bound, never exact): +2.80 ms (15.48 -> 18.28), same picture bytes. The bound is unusable: without the select a lane that is off writes its value, and loops and merges then run longer. The share of the class (1.0 to 1.4 % of instructions) is the evidence that it is small.
- Why the multiply guard has no exact cheaper form: the result differs from a plain product only where an operand is ±0 (NaN, or a signed zero, instead of +0), and a product of two non-zero finite numbers may underflow to -0 that must stay -0, so no test on the product alone (`r == 0`, `r + 0`) is exact. The test needs both operands: four host instructions, which the driver turns into FMUL, two compares (one chained) and a select. Proof-based elision (finite or non-zero operands) was already tried (card-shaders, nothing).
- Conclusion: the 3.0 to 3.4 host instructions per console instruction are the multiply guard (about a quarter of the program), then one-for-one arithmetic and its bitcasts and extracts (the DXC optimiser and the driver remove most); lane predicates and wave emulation are not where the card time is. No switch built. The census stays as a tool.


**Rejected on paper, 4/12 (claude/xlate-cost, replay of rec1203/capture-2 with a game running beside it, so absolute ms are noisy; no switch built, no game run):** a second look at the translator's output of the costliest programs, after xlate-lanes and card-shaders.
- Where the time is (`--timing detailed`, 9 loops, card 16.3 to 16.9 ms, picture 218f02ad equal): 1,347 dispatches 4.65 ms, 1,061 indirect dispatches 2.76, 2,511 indirect mesh draws 2.95, 778 draws 1.95. The single largest program is the 8x4 lighting compute (one command, 0.96 ms); the next compute commands are 0.27 (a pass of ours), 0.24 and 0.14. No translated program is over 1 ms; the 20 costliest pipelines sum to 4.7 ms, 1.0 ms of it passes of ours (argument clamps, card compare, one unnamed) and the rest mesh and pixel pairs of up to 200 commands each.
- The lighting compute, DXIL 7,460 host instructions (59 KB): 546 float multiplies, 850 compares, 550 `or`, 906 selects, 1,304 bitcasts. About 450 of the multiplies are legacy multiplies and carry the compare, or and select; the rest of the selects are the title's own conditional moves, the bitcasts are free for the driver, there are 63 view-heap handles (1 %) and 151 constant-buffer loads that read a whole register and extract (no per-dword component select). The census gave the same picture for `e71c` (3,715 of 14,903 instructions are the guard) and the 4x4x4 and 32-thread programs. Nothing but the multiply guard inflates them; the size ratio of 3.9 against the container is the guard (4 instructions a multiply) and one-for-one instructions with their bitcasts.
- The one lever left is the guard, and its exact forms are all 4 to 5 instructions (xlate-lanes, card-shaders). A deferred guard was drawn and rejected: multiply plain, test the sum once (`NaN or 0`), and run the guarded copy only in a divergent branch. It is exact only for trees of add, subtract, multiply and fused add (a NaN is absorbing there, and a non-zero sum is blind to the sign of the zeros inside it); every other consumer (min, max, compare, select, reciprocal, a store) must be a sink with its own test. Costs: the guarded copy doubles the DXIL (the pipelines that are slow to compile already carry 3.9 times the container), a zero sum is common (masked lanes, black pixels), so one lane sends its whole wave through the copy, and the branch splits the block the driver contracts into fused multiply-adds. The ceiling is the whole guard, 0.9 ms of a 16 ms frame (cs 0.7, ms 0.24, ps and vs 0.0), less two tests and a branch per tree, with a slow-path rate nobody measured. At the causal slope of 0.11 to 0.36 ms of frame per card ms that is at most 0.3 ms of p50 before its own cost. Not built.
- The compute programs that cost most run one wave of 32 per group on a few hundred groups (the lighting compute: 5 % active warps in findings 1547): their time is a long tile, not instructions, so fewer instructions cut registers and not the tail.


**Built 3/12, not run (claude/ram-title):** VICTORY_RAM_LEDGER=1 (off; log lines "ram ledger": the title page pool committed / owned / shown / freed-and-held, what 1, 4 and 16 MiB sections would give back, the address space by class, committed against resident). Instrument, not a cut. Probes: decommit and MEM_RESET do not free the pages of a section view; the title never asks XMemGetWorkingSetStatistics. Findings, 3/12 (claude/ram-title).

**Census 4/12, rejected on the observed ownership (`warnings-memory-221322-1204-1913`):**
five ledger samples have 6,653 MiB committed, owned and shown in 447 title sections,
zero freed-and-held and zero owned-but-unshown. Sections of 1, 4 or 16 MiB would
recover 0 / 0 / 0 MiB here. No section-sizing switch built. The 160 MiB of old
two-sided copies with no recorded CPU read are not proven unused: `send::take`
reads `Shadow::card_data` without a census read hook. The 2,259 pipelines unbound
for 60 seconds are not proven releasable either: `Pending::made` returns borrowed
pipelines from a `OnceLock`, and the driver's 1 GiB reservation sizes do not prove
per-pipeline ownership or returned pages. Neither discard was built. Findings,
"Warning corrections (4/12)", gives the attribution limits and the separate
310–311 MiB temporary upload-capacity correction; no frame-time gain is claimed.

**Replay 3/12 (claude/card-shaders, 3):** `LEGACY_MUL_PLAIN=<stages>`: gain by stage on capture-2: ps 0.0, vs 0.0, ms -0.24, cs -0.7; `cs-tex` (compute that stores only images) about -0.4 (capture-3 -0.52). `LEGACY_MUL_WATCH` (diagnostics) counts the guard's changes live. Not run live.

**Run watch1-1203-1511 crashed (3/12):** the first watch wrote its counters with atomics into the faults buffer, which lies in the PC's memory, and gave the faults root UAV to programs with no title memory, which the draw code binds only for programs that read title memory: an unbound root UAV that is written removes the device. Now plain stores (flags the layer reads and clears) and a stand-in buffer bound to programs without title memory.

**Rejected 3/12 (claude/card-shaders, ct1/ct0-1203):** `LEGACY_MUL_PLAIN=cs-tex` (compute that stores only images, with `LEGACY_MUL_KEEP` of the three programs the watch named): palms and bushes vanish for a frame (ferns absent 2, pot plants 29 times) against 0 and 0 for the base; a hi-Z or occlusion pyramid is image-only compute. By stage the replay gain was ps 0.0, vs 0.0, ms -0.24, cs -0.7 (image-only about -0.4); no class of programs is both safe and above 0.3 ms. All of `LEGACY_MUL_PLAIN`, `_KEEP` and `_WATCH` stay off. Findings, 3/12.

**Compiled 4/12, not run (claude/list-cpu2):** `CARD_HELD=1` (off, live with `VICTORY_AB`): a constant buffer view over a chunk of the list's card fills (`card_fill_at`, 10,000 a frame in uswide-1203-1334) does not make its slot own the chunk (the way `CBV_FAST` does for scratch chunks): no slot lock, no reference taken, no later lock and release through the retire queue when the next table takes the slot. Model: `constant_made_with` to `keep_swap` is 2.1 % of the list threads' samples (2.0 ms of 94.1 ms of CPU a frame), `listed_write` to `keep_swap` 1.1 % (the part that finds a slot owned), `retire_resource` and the clone's atomics are the rest: 3 to 3.5 ms of list CPU, 0.15 to 0.2 ms of p95 at 0.05 a ms (CARD_FILL_ONCE measured 2 times its CPU model). Under the 0.3 bar alone; built because it stacks with the three built switches of cl3 whose list CPU was measured (TWIN_COPY -0.88, TABLE_PREFETCH -0.57, LIGHT_LOCKS -0.47): together 5.4 ms, about 0.27 ms. Picture equal by construction (same descriptor written, only who owns the chunk changes). Findings, 4/12 (claude/list-cpu2).

**Rejected on paper, 4/12 (claude/list-cpu2), from the list threads' profile uswide-1203-1334 (9,238 running samples, 94.1 ms of CPU a frame, 1 % = 0.94 ms):** no cut of 28 ms exists; what the profile names adds up to under 10 ms.
- A descriptor template patched with the view's address instead of `CreateShaderResourceView` (about 36,000 calls a frame, 5.6 % inclusive = 5.3 ms, 147 ns a call): the format is the card's private one, fragile across drivers; 5.3 ms is 0.27 ms of p95 at best. Rejected.
- A content key for views across frames (`LT_VIEW_CACHE`, `view-memo-cbv-straight`): 78 % of the views are made new, ranges of the title's per-frame pools, so the content differs each frame. Measured -0.5 ms of CPU. Rejected again.
- One pass for `Summary::of` (it walks the steps for `list_front` and `refresh_spans` apart): 2.1 % inclusive, a fused pass saves a third: 0.7 ms, 0.035 ms of p95. Rejected.
- The kernel's `QueryWorkingSetEx` in `upload_from` to `mapped_bytes`: 0.8 % = 0.75 ms. Rejected.
- Borrowing the buffer copy in `shadow::find` (no `Weak::upgrade`, no `Arc` drop, no fence): `lookup` is 6.6 % inclusive, 3.4 % self (3.2 ms); the table holds `Weak` on purpose (a copy nobody holds is let go), a strong hold would stop that. At most 1.5 ms, 0.07 ms. Rejected; `FOUND_BIG` (a bigger table) measured worse.
- The per-slot hash lookups of `make_listed_with`, `listed_view`, `note_listed` (`LISTED_ONE`, `LISTED_LEAN`, off, flat); the driver's share is 26 % of samples (24 ms) but spread over `CreateShaderResourceView`, `CopyBufferRegion`, `CopyDescriptors`, barriers and draws, none above 6 %.

**Run 3/12, parked (`ti2-1203-1559`, 73 pairs, quick ab):** `TABLES_INPLACE=1` with `CB_ALIGN256=2` on top of `NATIVE_R2=2`: p50 +1.40 ± 0.10, p95 +0.46 ± 0.15, CPU +12.08 ± 1.00 ms (+7.17 list, +3.67 ours, +0.52 submit). Only 31 % of tables kept (41 % sit at slots 500k–650k above the 500k host cap, 68 % of CBVs come from a second allocator at `+0x4da8f63`), writing directly to the shader-visible WC heap via `HostHeap::mirror` is slower than `ListViews` + `CopyDescriptors`, and `cbv_made` ran `RtlCaptureStackBackTrace` on every 8th CBV. Off.

**Run 3/12, on in the launchers (`pnb1-1203-1609`, 72 pairs, quick ab):** `VICTORY_PLACED_NO_BAR_READ=1` (placed copies whose source lies in `native_r2` VRAM skip `Placed::prepare`'s BAR read on `victory-submit`, relying on `to.gpu_writes`): p50 -0.12 ± 0.15, p95 -0.33 ± 0.18, CPU -2.41 ± 0.89 ms (-2.7σ), `ours` -0.21 ± 0.09, `place.rs` BAR reads 19.3 -> ~0 calls/frame, 0 warnings. `VICTORY_PLACE_COPY_TRANSITION_ONLY=1` in the same A/B: p50 +0.05, p95 +0.38 ± 0.18: off.

**Replay 3/12, rejected (capture-2):** `VICTORY_CBUF_ROW_CACHE=1` (dynamic `s_buffer_load_dwordx2/x4/x8/x16` loads `count.div_ceil(4)+1` 16-byte CBV rows once instead of one `cbufferLoadLegacy` per dword): warm replay 14.66 -> 14.61 ms (-0.05 ms, flat; driver already coalesces the scalar loads). Reverted.

**Run 3/12 (`ru1-1203-1646`, 71 pairs, quick ab, level 17.8 ms p50 / 22.8 ms p95 / 234.2 ms CPU):** `VICTORY_REFRESH_SKIP_R2=1` (on in the launchers; skips `list.defer_refresh` for `arena_backed() && native_r2::owns` ranges that `Shadow::update` already skips): p50 -0.18 ± 0.08 (-2.2σ), mean -0.17 ± 0.08 (-2.1σ), p95 -0.11 ± 0.13, CPU -0.64 ± 0.52, list -0.38, ours -0.15 ± 0.05 (-2.9σ). `VICTORY_READY_UAV=1` in the same A/B: p50 +0.16 ± 0.08 (+1.9σ), CPU +0.48: reverted.

**Run 3/12, on in the launchers (`lt1-1203-1713`, 74 pairs, quick ab, level 17.6 ms p50 / 22.4 ms p95 / 226.9 ms CPU / 83.4 ms list / 12.5 ms submit):**
- `VICTORY_TABLE_WORDS_REUSE=1` (reuses the 12-byte records read during `State::tables` key hashing for slots < 64, skips `make_listed_with` for inline CBV records, and keys `fresh_tables` `known.ready` by `(wanted, tested_depth)` instead of `plan_ptr`): p50 -0.33 ± 0.10 (-3.3σ), mean -0.30 ± 0.10 (-3.2σ), p95 -0.30 ± 0.13 (-2.3σ), CPU -4.00 ± 0.87 (-4.6σ), list -4.74 ± 0.33 (-14.4σ), submit -0.44 ± 0.04 (-11.8σ).
- `VICTORY_NO_DEAD_TWINS=1` (skips creating raw twin descriptors in `ListViews::build` when `self.twins.is_empty()`): p50 -0.07 ± 0.10, p95 -0.24 ± 0.13 (-1.8σ), CPU -0.90 ± 0.87, list -1.28 ± 0.33 (-3.9σ), submit -0.09 ± 0.04 (-2.4σ).

**Run 3/12, reverted (`lt2-1203-1724`, 73 pairs, quick ab, level 17.8 ms p50 / 22.9 ms p95 / 228.5 ms CPU / 81.0 ms list / 12.2 ms submit):** `VICTORY_FOUND_RANGE` (8-entry MRU `[lo, hi)` range cache in `shadow::lookup`: p50 +0.08, p95 -0.02, list -0.56 ± 0.36) and `VICTORY_LISTED_ONE_LOOKUP` (returning `made.view` from `make_listed_with`: p50 +0.06, p95 +0.22, list -0.10): both flat within noise; reverted.

**Run 3/12, on in the launchers (`sxab1-1203-1846`, 78-81 pairs, quick ab, Series X, level 31.0 ms p50 / 35.7 ms p95 / 268.9 ms CPU):** `VICTORY_LOOSE_CACHE=1` (remembers `VICTORY_LOOSE_READ_FIRST` hits in `LOOSE_FOUND` and keys sized non-`any` asks in unregistered 1 MiB cells by loose window): p50 -0.21 ± 0.08 (-2.7σ), mean -0.24 ± 0.09 (-2.7σ), p95 -0.48 ± 0.29 (-1.6σ), cpu -1.57 ± 0.99, list -0.83 ± 0.35 (-2.4σ), submit -0.11 ± 0.06 (-1.7σ), ours -0.41 ± 0.18 (-2.3σ). Same A/B: `VICTORY_HELPERS_LOW` (p95 +0.50, cpu +1.80) and `VICTORY_TITLE_BOOST` (p50 +0.21 at +2.6σ, mean +0.28 at +3.0σ) rejected.

**Run & replay 3/12, reverted/off:**
- `VICTORY_BAR_ROOM_PCT=95` (`sxbar1-1203-1938`, Series X quick, with `CARD_BUFFERS_MB=2048` and `TEXTURE_ROOM_PERCENT=70`): cut PCIe RX 8,985 -> 6,036 MB/s (-33 %), shared RAM 3.5 -> 2.7 GB, and SM 94.8 -> 88.5 %, but p50 stayed flat (29.4 vs 29.2 ms, p95 34.3 vs 34.0 ms); reverted.
- `VICTORY_SHADER_HOT=1` and `VICTORY_SHADER_OPT=127` (`WIDE`) on `rec1203/capture-2` warm replay (11 loops, picture bytes identical): base 16.31 ms, `SHADER_HOT=1` 16.24 ms (-0.07 ms, flat), `SHADER_OPT=127 + SHADER_HOT=1` 16.62 ms (+0.31 ms, worse); stay off.
- Series X `NULL_GPU` split (`sxsplit-1203-1943`, 4 pairs): `VICTORY_NULL_GPU=1` cut p50 by **-19.60 ± 1.40 ms (-14.0σ)**, confirming Series X is raster-draw GPU-bound at 4K (1920x1080 internal -> 3840x2160 output).
**Run 3/12 (st5, claude/list-cpu2):** `CARD_HELD` on (list CPU -1.35, p50 -0.15); `TABLE_PREFETCH`, `LIGHT_LOCKS`, `ASYNC_RANGES` within the noise, off; `TWIN_COPY` p95 +0.33, off; `ASYNC_COMPUTE` +0.27 / p95 +0.49, off. See findings, "The stack of 3/12 evening".

**Not built 3/12 (claude/prep-other): PREP_OTHER_QUEUE.** The model lines of runs prepr2-1203-1205 and prepr3-1203-1209 (the code now in main, with the line "prep model with a group on another queue judged by the other tests") answer the open question of the 7.3 queue refusals. Of 10.3 to 11.2 groups a frame, 4.0 to 4.6 are admitted beside the one before once the queue rule is gone (the strict rule admitted 1.2 in the older run), so about 3 of the 7.3 pass. The other 3.3 to 4 fail on the steps: 3.3 to 3.4 groups "its steps write title memory" and 2.9 to 3.3 "the steps before wrote title memory"; the join stop, the wait not met, the present between and the read of what the one before writes refuse 0.0 each. The queue itself costs nothing: `submit_cut` runs every title queue on the one host queue. What is left is the steps' write of title memory, which rule 2 keeps as a refusal (what we owe that memory is settled before we tell). Sections of the line, ms a frame (prepr3): head 1.27, asking 2.32, stale 0.47, refreshes 3.64, steps 2.45, declares 0.09, send 2.02; sum 12.3 (11.7 in the other window). The model gives 11.7 to 11.0 ms with 2 workers (0.7 ms) and 10.0 with 3 (1.7), but 12.9 and 11.7 once the parallel parts cost the 35 % that the shared helper pool and the memory way charge: that is above the serial 11.7, so net gain is zero or a loss (prepr2: 13.1 to 12.2 and 14.3 with 2 workers, 11.2 and 13.0 with 3). Even the ceiling with every steps refusal gone and the range test (8.1 admitted a frame, 12.5 to 10.9, 12.9 dearer) stays at or above serial after the cost, and in prepr3 the range test admits only 4.5 and refuses 5.3 to 5.9 for reads of what the one before writes. Arithmetic: the best case before cost is 0.7 to 1.7 ms of a 11.7 to 13.1 ms line; with the 35 % cost it is -0.8 to -1.2 ms; the two lanes would also add the gate hand-overs (about 0.05 ms each, 2.0 to 2.2 ms for 40 groups of the model) and need four pieces not written (virtual declares, a plan of steps that sees the flights of the group before, the flight put in send order, a dispatcher) in the code the submission lock protects. Predicted gain on the line's critical path: below 0.3 ms, probably negative; no switch built, no run. Only a lever that removes work from the line (fewer askings, fewer refreshed bytes) is worth a run; moving it to a second lane is not.

**Rejected on paper 3/12 (claude/line-cut, submit line without placing memory):**
# line-cut (3/12, claude/line-cut): sections of the submit line outside native placement

Scope after the owner's change: head, stale pass, steps and fills, send, and asking and refresh only where the cut is not placing memory on the card. No code built; nothing predicts more than 0.3 ms of p95. Sources: pnb1-1203-1609 (current stack, NATIVE_R2=2 wide, no per-region census; the class census exists only in memcen3-1203-0631, NATIVE_R2 off), prepr3-1203-1209 sections, findings 3/12. Marks: [seen] in a log, [code] read in the code, [inf] inferred.

## What still pays on the line (pnb1, per frame) [seen]
Front refreshes 4.54 ms (10.5 flushes, 8.6k copies; spans: 8,834 looked, 7,397 copy nothing, in "elsewhere"; 0 to 32 MiB of R2 almost nothing). Kernel askings 271 a frame over 983 MB, outside R2's first 32 MiB. run_deferred 1.63 ms (246 calls, 912 fills, 25.7k refresh steps), copy spans 0.41, joinable 0.24, does 0.23. Send: 17.7 MB in 259 runs, 1.24 ms taking them out of the CPU sides. Sections (prepr3): head 1.27, asking 2.32, stale 0.47, refreshes 3.64, steps 2.45, send 2.02.

## Rejected on paper

**Skip the empty spans as a group (84 % of spans copy nothing).** The memo (REFRESH_MEMO, CLEAN_FAST) is on. The price per told span after CLEAN_FAST is not in a release log (the rstat line is diagnostics only). At 20 to 50 ns saved a span, 7,400 spans are 0.15 to 0.37 ms of thread time, spread over the flush's helpers: under 0.1 ms of line. The seqlock version was already costed at 0.15 ms (tried.md). Reject.

**Asking coarser or less often for regions the card does not read before the next write.** A walk of one submission cannot stand for the next one: a write between two submissions is seen only by a new walk (rule 1), and RESET clears what the first walk saw. Measured: ASK_LINE +0.94 ms of asking and p95 +2.1; ASK_REGION p95 +0.37; ASK_PRUNE and WATCH_LAZY flat (0.1 submissions a frame split); shards on helpers lose (the kernel takes askings one at a time: 1 thread 0.91 ms, 4 threads 1.27, 8 threads 21.6). Cold-region guards were costed at 0.5 ms and cost title faults. The remaining lever, "nothing on the card reads it before its next write", needs a reader proof per region, and the unproven regions are the ones shaders may write through undeclared views. Reject.

**Skip refreshes whose bytes did not change (rule 3 on the send).** The equal-bytes fraction of refreshed pages was never counted. Skipping equal bytes is unsound for a card copy a shader may have written (the title's rewrite of the same value must win), and windows cannot be read for the compare (a CPU read through the bar is 0.1 GB/s). It holds only for copies no shader writes: 1.9 to 2.1 MB a frame, 0.3 ms of thread time. Reject. The one measurement that would change this: count equal bytes in the sent runs of copies no shader writes (a diagnostics counter; no game run needed to write it, one run to read it).

**Send (take out of the CPU sides, 1.24 ms for 17.7 MB = 14 GB/s).** The bytes are changed bytes (rule 3). The write-combined ceiling is 27 to 28 GB/s, so the byte move at best halves to 0.65 ms, and only if the 1.24 ms were all copy; it also holds the pairs layout and the table layout (card_part: LayingOutSends, Pairs, RunsCopied, not split in this release log). COPY_AVX already covers the routine (lab +15 to +49 % on write-combined, not run live). Moving it to other threads is the rejected pool contention. Ceiling under 0.4 ms of thread time, about 0.1 to 0.2 ms of line. Reject.

**Steps and fills (2.45 ms).** The fills are 8,100 a frame but 1 MB and cold source lines; FILLS_AT_CLOSE loses hot (0.09 ms on the lane now against 0.51 on list threads). FILL_BATCH and CARD_STEPS=2 are on. The rest is 246 small calls at 5 to 7 us. No single item above 0.25 ms. Reject.

**Head (1.27) and stale pass (0.47).** The head is the plan, the flights and the lane's own work; the stale pass beside the lane was costed (STALE_BESIDE, off, flat). Even the whole stale pass removed is 0.47 ms of line; no cut that removes it exists without breaking rule 1. Reject.

## Verdict
No switch built, no commit (nothing to merge). The sections left on the line are each below the 0.3 ms noise line after the cuts already on, and the large ones (asking 2.3, refreshes 3.6) are held by the write watch's kernel cost and by rule 1, not by anything this scope may move. Cheapest next measure, if the owner wants one: a diagnostics run of the current stack for the rstat line (ms telling known-empty spans) and the equal-bytes counter above.

**Rejected on paper 3/12 (claude/tail):** spreading periodic work of ours (sweep, meter, 1/5/10 s tasks): no period in the slow frames (lag >= 3 |r| <= 0.08), each cause under 5 % of frames, 0 to 0.1 ms of p95. Not run: HELPERS_LOW, TITLE_BOOST (cores.rs), predicted 0.15 to 0.25 ms. Findings, "The p95 tail as such".

**Rejected on paper 3/12 night (claude/list-cpu3a, claude/list-cpu3b), from the PGO profile pgo1203u-1203-1810 (1 % of samples = 0.94 ms of list CPU a frame; bar 1 ms of list CPU):** the slow frames of pgo1203-1203-1746 (p95 18.66) have the card idle half the frame (GPU busy 7.9 against 15.0 ms) and come with 3,700 draws a frame against 3,300, so the list chain is the wall there; at lt1's price (0.06 ms of p95 per ms of list CPU) 2 ms of p95 would need some 30 ms of list CPU. What the profile names in `readable_now`, `mirror_after`/`mirror_inner`, `make_twinned`/`buffer_srv` and the slot mutexes adds up to under 1 ms each: an identical view copied with CopyDescriptorsSimple instead of made (17 % of 12,400 views carry over, 140 ns cold: 0.3 ms; a copy out of a shader-visible heap is 512 ns), `mirror_after` lock-free early return (0.3 to 0.4 ms, and not exact: `kept_present` is read under the lock), one `host_copy` for the texture tail of `readable_now` (0.3 ms), a one-entry memo of the second `find` after `buffer_srv` (0.25 ms), `buffer_bytes` twice (0.1 ms), a cheaper hasher in `defer_refresh` (0.15 ms). The mass left is cold reads of the title's tables in `State::tables` (12 % self). **Built, not run:** `VICTORY_LOOSE_SKIP_WALK` (branch claude/list-cpu3a, ebb8cfa8; `shadow::lookup` leaves out the buffer-map walk when `loose_mark` says no buffer was ever registered in the 1 MiB cells asked; needs `FOUND_KEEP`): the walk is 3.6 % (3.4 ms, about 20,000 walks a frame at 170 ns), predicted 1 ms of list CPU (0.3 to 2), so about 0.06 ms of p95: under the bar, not merged.

**Run 3/12 night (`sn1-1203-2027`, 85 pairs, quick ab, level 18.7 ms p50 / 23.1 ms p95):** `VICTORY_LOOSE_SKIP_WALK` p50 +0.01, mean -0.09 ± 0.06, p95 -0.58 ± 0.25 (-2.3σ), ours -0.24 ± 0.08 (-2.9σ), list -0.12: on in the launchers. `VICTORY_PLACED_FORWARD` (p95 +0.11, mean -0.02) and `VICTORY_RESULTS_RING` (p50 +0.12 at +2.0σ) flat or worse with today's defaults: off.

**Spinning the camera, 3/12 night (PGO exe of 74203a4f, keys hold the right stick from 50 s, PresentMon 60 s from 70 s; separate runs, `VICTORY_WINDOWS_ROOM` is read once):** base spin0 / spin2 frame p50 21.5 / 21.3, p95 30.7 / 29.9, card busy mean 18.94 / 18.67, p95 21.1 / 20.8; `VICTORY_WINDOWS_ROOM=1` spin1 / spin3 frame p50 20.9 / 26.4, p95 32.7 / 42.6, card mean 17.80 / 18.54 (rxpci 7.2 -> 5.8 GB/s in spin1). The card gain did not repeat (-1.1 then -0.1) and the frame was worse both times: off. While spinning the card alone is above 16.7 ms at p50; in the slowest 5 % of frames (flight dumps of spin0) each list thread translates 12 ms more (463 against 314 translations a frame, 0.345 against 0.275 ms each) while the 16 streaming workers are 4 to 6 ms a frame busier each.

**Spinning, in-run (`spinab1-1203-2108`, 49 pairs, quick ab, level 22.1 ms p50 / 31.0 ms p95):** `VICTORY_HELPERS_LOW` (the streaming readers and other helpers below normal) p50 +0.06 ± 0.19, p95 -0.28 ± 0.71, list +0.98 ± 0.72: nothing. The 16 logical CPUs are at 90 % while spinning, but who runs first does not move the frame; the readers' cost per byte is the next target (zlib and BCPack on the CPU).

**BCPack decode +17 to +33 % (e14c98cc, output identical on 295 recorded streams and 20,000 random inputs), spinning (`spin5-1203-2124`, PGO exe, one run):** frame p50 20.4, p95 30.1 ms against 21.3 to 21.5 and 29.9 to 30.7 for the bases spin0 and spin2: within the noise of separate runs. Kept: the same bytes for less CPU.

**What the card waits for, bound arms (4/12, claude/card-idle, replay of rec1203/capture-2):** texture UAV <-> SRV moves 0.0, copies and clears under 0.7, enhanced buffer barriers in place of the clamp scratch moves 0.00; only leaving out sync (UAV barriers -1.1, buffer moves -2.1, all -3.6 ms) wins, and that is a bound. No live switch (findings, "claude/card-idle").

## claude/cpu-guards: the 270 askings, the 580 MB asked, and VICTORY_GPU_RO_SKIP (4/12, on paper, no game run)

Data: the owner's 14 min log (release PGO exe of main, spinning), `native r2` lines; code read in `watch.rs`, `shadow.rs`, `declare.rs`. Marks: [seen] log, [code] code, [bench] offline.

- [seen] "kernel askings of the submissions' one asking": 266-268 askings, 877-894 MB a frame, all "elsewhere" (outside the first 192 MiB of R2). [code] One `GetWriteWatch` per cluster of ranges of a submission (`watch::ask_once`, `kernel_written`), about 11 submissions a frame: 24 askings and 79 MB walked a submission. The ranges are the spans of the copies the lists read (a copy's span is its lowest to highest range a list refreshes, `copy_spans`), 99 MB a submission, dense (the walk is 4 % over the ranges given, findings nm-origin9 and wd4). Rule 1 makes each submission ask again: a page written between two askings is found only by the second, and RESET clears what the first saw. The cost is 8 us an asking (call, 2 MiB table flushes, walk): 276 x 8 us = 2.2 ms of the submitting thread, the "asking" section of the line.
- [seen] "watch path ... asked [0-16 MiB 138, 80-96 137, 96-112 138, 64-80 60, 112-128 52, 160-176 43], copied [3.5, 1.9, 1.3, 0.7, 0.8]": 568 MB asked, 8 MB copied. [code] `ASKED` counts the length of every `update_skipping` (shadow.rs, one call per refresh span the memo did not tell clean), not work done: the journal answers it from the submission's asking (`writes_in`, `ahead`), no kernel call. 138 MB in a 16 MiB bucket is the same title pool (the per-frame pools lie at 27-43, 74-110, 110-147 MiB) refreshed by about nine spans a frame; the title rewrites pages of them every frame (8 MB found written), so the memo (`nothing_new_since`: one range and one asking a copy) never tells them clean, and each look walks the notes of the span against the pages' take stamps. The looked-at line says it: 0-16 MiB 9 spans, 0 of them copy nothing; "elsewhere" 8,700 spans, 7,300 copy nothing (the memo works there). So the 580 MB is 70 times the 8 MB moved, and costs journal walks of the written pages, not kernel time. The moves are right (rule 3: 8 MB, once); what costs is looking at a range nine times a frame for pages that do not change between two looks. `ASK_PRUNE` (the floor) is the switch that cuts the walk and was flat; no new cut is predicted without a per-span count of notes walked (a diagnostics counter, one run).
- [bench] `GetWriteWatch` on a clean range, one thread, 1 GiB write-watched reservation, run while the PC was in use (so an upper bound): 18-19 us a call whatever the range up to 1 MiB, 21 us at 3.3 MiB, 27 us at 16 MiB, 59 us for 80 MB, 138 us for 256 MB (0.5-0.7 us a MB); with 8 MB written (1,280 to 2,048 pages) 91 us for 80 MB. The in-run figure is lower (8 us an asking), so the call's fixed part, not the walk, is what 270 askings pay: 270 x 8 us = 2.2 ms, walk of 880 MB at 0.5 us a MB would be 0.44 ms.
- GPU read-only clipping (`DARNER_GPU_RO_SKIP`, docs/darner-performance-review.md): not built, it exists. `declare.rs` (`VICTORY_DECLARE_BOUND`, off) is that mechanism: the title's console protection bits 0x1000, 0x4000, 0x8000 are the GPU's read-only classes and `xmem.rs` feeds them (`title_memory_protection`); it cuts the ranges "under flights' shader writes", the declared writes, which cost the compare and merge after a flight. The 28/11 finding (findings, "Plan of 28/11") is that the title never marks a read-only class: nothing to cut. And it does not touch the askings above: those are reads of title memory by lists, which a GPU-protection bit cannot prune (the CPU may write the page, and DirectStorage writes it through another view). Reject a second switch of the same name.
- Guards' lock: since PORT_GUARD (on) a fault or a refresh takes `GUARDS` shared; the exclusive takers left are mapping changes (`title_memory_changed`: remap and unmap of title memory by the streaming threads), kernel reads, frees and the holes' look. The owner's log has no per-lock counters (release, no diagnostics); the 9-14 ms a frame of the task is not in it, and the last figure seen in a diagnostics log is 4.4 ms summed over all threads for 275 faults (findings). The freezes of the log (37, all 300-550 ms) name the host pipeline wait first and the guards' lock only for the streaming readers.
- Where the 90 % of the CPUs goes while spinning: the 16 streaming readers (zlib, BCPack), not the guards or the asking (the spinab1 A/B above: who runs first does not move the frame). The card is the wall at 18.6 to 18.9 ms. Verdict on this front: no switch built; the cuts left (fewer askings, skipping asks) break rule 1 or measured flat (ASK_REGION, ASK_LINE, ASK_PRUNE, WATCH_LAZY). The one measurement that would change it: a diagnostics-build log with the "guards' question per frame" line and the refresh's notes walked per span, during a spin.
**Why the card draws about 100 W while the frame misses 60 (4/12, claude/card-power; read from exported traces and logs, no run, no switch built).** Live spin (lg2-1203-2315, series-s, release): frame p50 24.1, p95 36.0; nvidia-smi mean 106 W, SM 84 %, clock 2,699 MHz (not throttled). Earlier spins (tried above, 3/12): frame p50 21.5, card busy mean 18.9 (p95 21.1).
- (a) The card has nothing to do: about 2.6 ms of 21.5 at p50 (12 %), and the p95 gap (frame 30 against card 21) is the whole tail: a CPU chain wait, as the 'translating a list's calls' phase says (15.9 s of thread time in 5 s is 3.2 list threads busy, not 16 s of wall). That is the work of claude/list-cpu*, not of the card.
- (b)+(c) The card is busy, but nearly empty. Nsight r8 (30/11, `GPUTRACE_REGIMES`, 8,883 ranges, 14.1 ms of busy card a frame, each range weighted by its own duration): time with SM throughput under 5 % is 34.8 % (4.9 ms a frame), 5 to 15 % 28.1 % (4.0), 15 to 30 % 8.6 % (1.2), 30 to 60 % 25.5 % (3.6), over 60 % only 3.0 % (0.4). So "really full" is about 4 ms of 14; "nearly empty" (under 15 %) is 8.9 ms. The front end stands in wait-for-idle for more than half of the range in 62 % of the busy time (8.7 ms): indirect mesh draws 17.2 % of the time, indirect draws 14.9 %, indirect computes 14.4 %, mesh 7.0 %, draws 4.4 %, plain dispatches 4.1 %. Plain dispatches (24.8 % of the time) are the only kind that mostly runs without that wait: compute warps active 25 % of peak. 640 go-idle commands a frame (card-idle) at about 13 us make the same 8.7 ms.
- Reading: a range that waits for idle is charged the tail of the work before it, so the cost sits in the drains and the dependency chain, not in the programs. That is why 100 W: the SMs hold 20 % of the peak warps for most of the frame. The bound arms of claude/card-idle say how much of it a drain removal can buy (all sync left out -3.6 ms; unordered-access waits -1.1; the sound reach of a proof 0.02 to 0.37 ms). Register pressure (warp launches stalled on registers 50 to 97 % in the big programs) caps the big computes at a quarter of the warp slots, but the heaviest ones launch a few hundred one-warp groups on 56 SMs, so every group runs at once and the time is one warp's latency chain (inferred from the group counts of r8 and findings 1547; no per-program register file was read).
- Verdict: no cut with a predicted gain above the 0.3 ms noise was found that is not a hazard question. Group shape or registers of the translation cannot shorten a tail of one warp; the drains are the title's own barriers (every console sync and every buffer barrier is already one global wait) plus the wait the ranges of `ExecuteIndirect` show (2,100 mesh and 1,060 compute a frame, max count 1 each; that the driver waits there is read from the range metrics, not proven, and that their arguments are written by the card is inferred from the title's own barriers naming them). Rejected on paper; nothing is built. A new number would need a live per-command Nsight of a spin, which a run must give.

**Card trace of the replay on the current build (4/12, claude/card-trace; replay only, no game run).** The fresh trace asked for was not taken: `ngfx` (Nsight Graphics 2026.4, `--activity "GPU Trace Profiler" --exe victory.exe --args "replay ... --loops 3000" --no-timeout`; without `--no-timeout` the connect times out while the replay loads) reaches "Presenting", then stops with "GPU Performance Counters unavailable": this user is not an administrator, `gsudo` gives a shell that is not elevated here, and the driver's counter access for all users is not set (`RmProfilingAdminOnly` is not in `NVTweak`; the traces of 2/12 in `profile\ns-replay-2/3` were taken while it was). One run as administrator, or that driver setting (a machine change, the owner's), brings it; the command is above, `--platform` must be left out (Qt reads it as its own option and fails). What exists instead: (a) the replay's own card time by program on this build (`--timing detailed`, seconds a run now the pipelines are cached); (b) the real-time shader profiler of `ns-replay-3` (capture-3, 1,572 shader rows, 844 shaders); (c) r8's ranges by program.
- Replay now, quick-diag of this branch (main e087b7bb), `--awake --buffers vram --only-buffers "name=bytes a submission sends up"`, median of 13, picture blake3 the same as presented in every arm. Capture-2: 16.34 ms (busy 15.72); by kind: dispatches 4.62 (1,347), indirect mesh draws 2.87 (2,511), indirect dispatches 2.81 (1,061), draws 1.93 (778), card-to-card texture copies 0.74, indirect draws 0.53, barriers 0.42 (2,390), clamps of ours 0.38 (108), compares of ours 0.33 (552). Capture-3 (the frame that looks like the live card, busy 19.0): dispatches 4.61, indirect dispatches 3.62, indirect mesh 3.36, draws 2.29, **compares of ours 1.69 (571)**, clamps of ours 0.69 (192), barriers 0.41. Costliest programs, capture-2: 776d compute 0.98 (one dispatch), mesh 0a2e + pixel 19ac 0.39 (161), clamp 0.38, compare 0.33, mesh 321d + pixel 4e1c 0.28, compute e71c 0.24, mesh 867e 0.22, mesh 910b 0.21, unnamed cf4d 0.19, vertex e340 0.19, mesh 29f7 0.15, compute 2dc3 0.14; the 20th is 0.10: the top 20 hold about 5.0 of 15.7 ms, the rest is a long tail (the list stops at 20 in the report).
- Cuts that are ours, bounds in the replay (same exe, same session, picture the same bytes): capture-3 `--skip-hash-passes` -1.78 (18.25 -> 16.47), `--skip-clamps` -0.91 (18.61 -> 17.69), both -2.56 (18.15 -> 15.59); capture-2: hash -0.30, clamps -0.60, both -0.91, `--no-barriers` -1.15 (capture-3 -0.95), `--merge-barriers` -0.16. The compare is bandwidth: 11,323 pieces of 64 KiB (742 MB) a frame in 1.78 ms is about 417 GB/s of the card's 504; a perfect predictor of shader writes (`--compare-oracle`) saves 0.8 to 0.9 of it (findings, 1806). Nothing new passes the 0.3 ms bar without a hazard question: the switches that take part of these bounds (`CLAMP_GONE`, `CLAMP_RANGE`, `STORE_MARKS`) are built and wait for a live in-run A/B.
- Shader profiler of `ns-replay-3`, share of SM samples by stage: compute 59.1 %, mesh 24.9 %, fragment 14.6 %, vertex 1.4 %. One compute alone holds 16.1 % (shader hash 971a19f40d020c0e in Nsight's numbering, stalls Long Scoreboard, LG Throttle, MIO Throttle: the global-load queue is full); every other program is under 2.8 %, mesh and compute stall first on Long Scoreboard (memory latency), then Wait. The 971a program is read, not proven, to be our card compare of that build (a hash kernel that reads 742 MB a frame, 9 % of busy time and many warps); the join to a DXIL name is not possible, Nsight's shader hash is not the hash the runtime names (none of the top programs of the replay is among Nsight's 844 hashes). Occupancy, active lanes and register counts are not in the exported rows (GTAPI omits them), so "what limits it" per program is read as: latency of loads in every title program; bandwidth in the compare; launch and front end in the 1,174 small computes (2.5 us each, no slope with code size, findings 2477).


**The floor of the command stream, by replay arms (4/12, claude/card-power, rec1203/capture-2, quick-diag, `--buffers vram --only-buffers "name=bytes a submission sends up" --awake`, median of 13, no other victory.exe running, picture the same bytes as presented in every arm; base 15.2 to 15.7, noise 0.3).** New words of `VICTORY_REPLAY_X` (`replay/play.rs`): `noind`, `nodisp`, `nodraw`, `eitiny`, `eimerge`, `duppso`, `dupconst`, and the census of what lies between executions.
- Census of a frame: 3,926 executions of 4 signatures (1,415 plain draw or dispatch, 2,511 mesh), none with a root constant, view or buffer view argument; 3,068 compute and 3,643 draw commands, 114 switches between them; 9,535 root constant sets, 4,114 table sets, 2,748 root view sets, 2,948 pipeline sets (1 repeats the one before), 1,726 root signature sets (16 repeat), 2,215 barrier calls (941 global unordered-access).
- Parts (ms, additive to the base 15.4): no work command at all (no execution, dispatch, draw) 3.9, of which barriers, copies and clears 1.5 and the rest is our passes and the state commands; plain dispatches 3.85; draws and mesh dispatches 2.1; executions 5.4 (`noind` 9.97).
- Floor: each execution replaced by a direct command that does no work (`eitiny`: one group, or zero instances) still costs 4.6 ms (`tiny+eitiny` 11.99 against `tiny+noind` 7.42), 1.2 us a command; the real executions cost 1.4 us a command. So about 85 % of the price of an execution is the command, not its work. `tiny` (every dispatch to one group, executions kept) 9.9, the same as `noind` 10.0.
- EI joined (`eimerge`): 0 of 3,926 joinable. The census says why: of the 3,820 executions that read the same buffer and signature as the one before, every pair has root constants set between (3,800 of them), mostly also a table, a view or a pipeline; the records lie 32 bytes apart under a signature stride of 12, so a join would also need a clone of the signature with stride 32. The constants carry the per-draw data, so the records cannot be joined whatever the records are. Rejected: 0.
- Redundant sets (`dupconst` 0 dropped, `duppso+dupheaps` 17 dropped: 15.43 against 15.24 to 15.37, noise): rejected, `ROOT_DEDUPE` already took them at record time.
- Clamps: `--skip-clamps` 14.74 against 15.36 (-0.6, the whole of the 108 passes), `--batch-clamps` -0.14. The built switches (`CLAMP_GONE`, `CLAMP_RANGE`, `CLAMP_CARRY`) take part of the -0.6 in the replay; their -1.18 live ceiling cannot be reproduced here, because the replay plays our host lists and not the title's barrier words. To go on by default they need a live in-run A/B, the stats line of title barrier groups that name indirect reads (how many mix textures or globals), and the video checked once for the picture; the clamp stays in the first 20 s and while a pipeline is queued.
- Reading: the card spends about 1.2 us in the front end on each of some 7,000 work commands plus their state, whatever the work; shortening the programs cannot touch it. A cut needs fewer commands, which is the title's own submission (its culling and draw loops), or merging records that differ only in root constants, which an execution cannot do. Nothing built; the arms stay as replay words.

**Rejected on paper 4/12 (claude/barrier-proof, `replay --hazards` on rec1203/capture-2, no run):** dropping the title's unordered-access waits where the two commands touch disjoint resources: 20 of 1,111 waits at a sound reach (64 slots from each place a root constant names), 380 at the unsound floor of one slot, against a whole-set bound of -1.1 ms: 0.02 to 0.37 ms, and 60 % of the compute programs pick views by a computed index. Every console pipeline sync and every title barrier on a buffer is one global wait on the host already (findings, "claude/barrier-proof").

## claude/slow-compile: why the biggest host pipelines compile for seconds, and the first-lane experiment (4/12, offline timings, no game run)

Data: `slow-pipelines.txt` (8,698 lines, 8,325 keys, 44 at 30 s or more) and the owner's 14 min log (warn-only: no pipeline lines). Programs made through the book (`Kept`), DXIL read with `dxc -dumpbin`, compiles timed alone in one process, cold by a one-bit change of the root signature flags (the driver keeps a compile by its bytes and state, and a repeat took 0.26 s against 21 s). Marks: [seen] output, [code] code, [inferred] a guess.

- [seen] The five worst keys (90.5, 69.1, 56.8, 56.3, 55.3 s listed) compile in 0.02 to 5 s alone; the first is a 2.3 KB vertex and a 4.7 KB pixel program (0.84 s). All 44 keys at 30 s or more took 0.002 to 1.1 s alone. [inferred] The listed times of the small ones come from the preload (24 threads, the PC in use), not from the program. A run of 60 keys at 5 to 30 s listed alone and a run of 59 on 16 threads gave the same per-key times (median 0.42 / 0.50 s, p90 5.2 / 6.5 s), so thread count alone did not raise them; not proven, no run of the preload itself was timed.
- [seen] What is slow alone is big compute programs. Listed against alone: 16.9 / 21 s (30f59f, 1.02 MB DXIL), 22.9 / 21.3 s (a7a126, 1.05 MB), 9.7 / 9.4 s (f2d725, 599 KB), 5.8 / 6.4 s (132da9, 444 KB). Cold, alone, by size: 2 KB 1.0 s (the floor of a new root signature), 280 to 450 KB 2.3 to 4.5 s, 600 KB 4.2 s, 1.0 MB 9.5 to 13 s. A 340 KB program with 93 wave operations took 3.4 s, a 369 KB one with many took 3.0 s: the wave operations are not the cost, the size is.
- [seen] The big ones are console wave32 programs of 44,416 instructions (226 KB native code), 144,000 lines of IR, 12,100 phis, 3,100 conditional branches, 10,600 selects, 8,400 bitcasts, 9,100 extractvalues. [code] The wave operations follow the source one for one (per-site count by a backtrace census of `Shaders::op`, lines of `emit/lower.rs`):

| Site | 1 MB programs / 444 KB | Why | Uniform? |
|---|---|---|---|
| 5456 via `first_lane` 5436, `v_readfirstlane_b32` 9412 | 1100 / 382 | one per source `v_readfirstlane_b32` (1100 in the code) | 351 of 1100 by `lane_uniform`; 749 read buffer loads: not provable |
| 3641 via `get` 2776 | 901 / 325 | a lane mask used as a number (`s_and_b32 x, exec_lo`, `s_bcnt1`, `s_ff1`); one per mask value (`self.ballots`), not per instruction | no: per-lane bits |
| 5480 via `v_readlane_b32` 9337 | 474 / 162 | one per source `v_readlane_b32` (480) | no |
| 3641 via 13959, 5158, 8404 | 36, 2, 9 | entry masks, flat thread id, permlane | no |

- **Rejected, measured (`VICTORY_UNIFORM_FIRSTLANE`, built and removed):** a `v_readfirstlane_b32` of a value `lane_uniform` proves alike in every lane (no exchange: the console wave is the host wave) became the value itself. 351 of 1100 reads went; DXIL 1,024,076 to 1,019,164 B (-0.5 %); cold compile of 30f59f 13.1, 13.0, 9.5 s before and 13.4, 9.4, 9.4 s after (three root-signature variants each). No gain, so no switch. The patch is not kept.
- Not measured: registers and occupancy of the programs (D3D12 gives none; no vendor profiler was tried), and any card time (no change was kept, so no replay).
- Open lead, [code] seen in the IR, not tried: the DXIL carries `waveReadLaneFirst(0)` of a constant and `unary.i32` (count bits) of a constant that the translator does not fold, 22-phi loop heads, `fdiv 1.0, x` for reciprocals, and 8,400 bitcasts. A fold of operations on constants and a pass over bitcast pairs shrinks the code for every program; compile time follows size (about 10 ms a KB over 400 KB), and a 10 % cut of the 1 MB programs would save about 1 s each. Measure with the cold timer above before building. These programs are stored in the pipeline library by the preload (`STORE_MS`), so the compile is paid offline; the live cost is the load.
**Rejected on paper 4/12 (claude/sync-flags, static reading of the title's image and the 3/12 diagnostics log, no run): `VICTORY_SYNC_BY_FLAGS`, a narrower host wait for the console's pipeline syncs (list methods 0x408/0x410, 0x418/0x420 in newer lists).** The premise was wrong: the syncs are not where the 640 go-idles of a frame come from. (1) The title calls them from three places only, all with immediate arguments (`list.rs` `sync` logs five shapes, all five found in the image): the device-init list (`0x142478440`: flags 0x700000 and 0x100000 at 0x420 with control 0, then 0xc3c0/0x80020000 and 0xc380/0x20000 at 0x418) and one wrapper (`0x141560960`: flags 0xc280, control 0x20000) reached only from the resource-creation path (`0x140186170` through `0x1415608e0`), once per list context (a guard byte at context+0x12778, cleared where the context resets). Every call has address 0 and size 0xffffffffff00 (the whole range). A steady frame makes none; the 0xc280 shape first shows a second after the others in the diagnostics logs, at load. (2) What a frame waits on is the enhanced barrier groups (method 0x490): the stats line of the 3/12 diagnostics run (`bench/data/last-diag.log`) counts 930 to 937 "waits for every earlier shader write, per frame" for "the title's barrier groups", 0 for buffer barriers, against 941 global unordered-access commands in the capture-2 listing (336 lists); the few left over are not attributed. The capture cannot tell the origin: a sync and a group are both recorded as one `Uav` command with resource 0. (3) The scopes of the groups are already read: `enhanced::needs_wait` (sync_before 0 or a read before = no wait; `WaitsSkippedAccess`, 2 to 3 a frame at load). The sync bits were not decoded to the end (they look like a cache action with a whole-range base and size, as an ACQUIRE_MEM packet; not checked against a console header), because the count a frame is zero. Not built: it could change a few syncs of a load and 0 of a steady frame. The cost of the waits stays in "claude/card-idle" and "claude/barrier-proof". The only flag-readable cut left is in the groups: shapes that `needs_wait` passes with no unordered write before them (render target to render target 0x40/0x8 to 0x40/0x8, render target to unordered access 0x40/0x8 to 0x1000/0x10). Their count a frame is unknown; count `wait_needed` by class in the diagnostics stats line before building anything.
- **Fold of calls on constants (`VICTORY_DXIL_FOLD=1`, off, `bitcode::opt::CALLS`; claude/dxil-fold, 4/12, offline, no game run): built, exact, worth nothing.** Count bits, first bit (lo, hi, signed hi), bit reversal, integer min and max and a first-lane or named-lane read of a constant are done at translation (one unit test checks each value). Capture-2 of rec1203, 1,254 programs retranslated (`--retranslate`, `VICTORY_HOST_MAX_WAVE=32 VICTORY_HOST_RDNA=0`), off against on: 706 programs change, DXIL 85,789,679 -> 85,682,803 B (-0.12 %); the largest (401 KB) lose 120 B (-0.03 %: 8 calls). `replay --compare --shaders off --shaders-b on`, 9 loops: picture 218f02ad8118fab4 in both (the recorded one), card 16.28 -> 16.07 ms (-0.21, under the 0.3 ms noise; not a gain). The cold compile was not timed: a cut of 0.03 % of the bytes is under the 10 ms a KB slope by three orders. The one-MB programs are not in the capture; the one in the shader cache (1.16 MB, old build) has 1 constant count-bits and 57 first-lane reads, none on a constant: the leads above came from a few calls, not from the bulk.
- **What the bulk is, counted on a 400 KB program of capture-2 and the 1.16 MB one of the cache** (`dxc -dumpbin`): 55.6 k / 172.6 k lines, phis 2.3 k / 9.5 k, bitcasts 7.0 k / 29.2 k, selects 6.9 k / 48.6 k. [code] Every console register is kept as i32 bits: a float operation bitcasts its operands in and its result out, and a guarded write (`v_*` under EXEC) is a select of new and old register value. So the bitcasts sit between phis and selects of i32 (the existing "there and back" rule cannot see through them) and the selects are one per register write under a lane mask. Typed webs (a web of i32 phis and selects whose inputs are all float-to-int bitcasts and whose uses are all int-to-float bitcasts becomes a web of floats; bit exact, a bitcast keeps every payload): by a text pass over the disassembly, 3,761 of 6,996 bitcasts (54 %) go in the 400 KB program, but 381 of 29,193 (1.3 %) in the 1.16 MB one, where a few nodes with an integer use join the webs into 1,065 pieces of which 48 are clean; cutting a web at those nodes adds bitcasts back. Verdict: not built. Bitcasts cost the driver no instruction, the first size cut of 0.5 % moved nothing, and the programs that compile for seconds are the ones the pass does not reach. The lever left is the count of selects (48.6 k, 28 % of the lines), which is the lane-mask model itself, not a clean-up.

**Spinning in-run A/B, 4/12 (`spinab2-1204-0010`, quick-diag with `diagnostics`, `VICTORY_AB=1.2r`, 33 pairs, level 54.7 ms p50: the diagnostics build is CPU-bound, so card cuts read small here):** `VICTORY_GROUP_WAIT_SHAPES` p50 +0.90 ± 0.64, p95 -2.0 ± 2.8: nothing; its own counter reads 3.4 render target to render target and 3.0 render target to unordered access waits a frame, 0.0 groups of several barriers, so about 6.5 waits x ~13 us = 0.08 ms at best, under the noise: stays off, rejected on the count. `VICTORY_CLAMP_RANGE` p50 -0.65 ± 0.64, p95 +2.5 ± 2.8: nothing. `VICTORY_CLAMP_GONE` p50 +1.36 ± 0.64 and the run ended in a card stall right after a phase with it ('waiting for landings: lists in the air' 16 s, then the title's own watchdog store at +0x23cf683, the same end as co2-ab2 in card-ours2): the front end read indirect arguments before their writes were visible, the case the clamp guards. Rejected; the clamp stays. The launcher defaults had CLAMP_GONE, CLAMP_CARRY and CLAMP_RANGE on until 4/12 (clamp-hang): taken out of `apps/victory/play-defaults.txt`; the code is unchanged and the switches stay off until a barrier-proof design exists (the note is per copy, not per write, and carry and range widen it across lists with no proof).

**Rejected on paper 4/12 (claude/lane-model, census of 3/12 22:54 on capture-2, 1,252 programs, no run): `VICTORY_LANE_PLAIN`, dropping the lane-mask select (`Tag::Guard`) of a VGPR write where the old value is dead.** The premise of the lead above ("the selects are one per register write under a lane mask") is wrong in the count. [seen] Census (`emit/bitcode/census.rs`, summed over the 1,252 programs): 10,571,768 DXIL instructions, 1,441,810 selects, of which `guard_select` is 107,041: 7.4 % of the selects and 1.0 % of the instructions (the biggest programs, 35 to 50 k instructions, 310 to 450 guards each, 0.9 %). The selects are the legacy multiply (693,045 by origin, 48 %; the tag counts 2,045,283 instructions, 19 % of all), `v_cndmask_b32` (244,847: the title's own conditional move), `s_cbranch_execz` (52,831), clamps, cube and class tests and constant-buffer dword picks. [code] The cheap subset is already in the structure: `Structured::guards` is `None` whenever the block's reach implies EXEC (`structure.rs` `finish`), so uniform control flow and full-EXEC writes never get a select, and `lanes.rs::lane_uniform` and `VICTORY_SHADER_HOT=32` (`opt::GUARDS`, 2,285 selects of 101,738 nodes in the eight expensive programs) take what is left that a same-condition proof can reach. What remains is a write whose EXEC is narrower than its block's reach (`s_and_saveexec`, `v_cmpx` runs), and a demand analysis over the register webs could drop only a part of those 1.0 %. [arithmetic] Upper bound with every guard gone and every bitcast beside it: 1.0 % of the lines; the fold of 4/12 cut 0.12 % of the bytes and moved the card -0.21 ms (noise 0.3), and compile time follows size at about 10 ms a KB, so 1 % of a 1 MB program is 0.1 s of a 10 s cold compile. Typed registers (float-only webs) were measured above: bitcasts are 12 % of the instructions, free for the driver, and the webs of the 1 MB programs do not close. The lever of the compile time and of the card is the legacy multiply (19 % of the instructions, 48 % of the selects), which has no exact cheaper form (`LEGACY_MUL_EXACT`, `min(|a|,|b|)`) and one inexact one that breaks the picture; nothing here is left to build. Not built; nothing changed in the translation.
**Rejected on paper, 4/12 (claude/list-cpu, from the list threads' profile uswide-1203-1334 read again per step, 94.1 ms of CPU a frame, and the play log of the owner's 14 minutes; no code, no run):** the 16 s of 'translating a list's calls' in a 5 s window of the perf-drop lines (lg2-1203-2315: 18.2, 15.0, 15.6 s, frames p50 24 ms) is 3.0 to 3.6 list threads, that is 76 ms a frame at 205 frames a window: the same 76 to 95 ms a frame as a steady scene, not a new cost. What spinning adds is the count (3,700 draws against 3,300, 463 translations a frame against 314 in the slowest 5 %) and 25 % more per translation (0.345 against 0.275 ms) while the 16 readers run; the second is cold lines, not code. Per step, ms a frame (share of samples x 94.1): `State::tables` 61 inclusive and 11.4 self (cold reads of the title's table words), views made by the driver (`NVAPI_Thunk` + `OpenAdapter10`) 15.4 self, `ListViews::build` 12.1 with `make_twinned` 11.9, `readable` 11.8, `card_fill_at` 7.8, `buffer_srv` 7.1, `shadow::lookup` 6.2, slot mutexes (`keep_swap`, first touch, no waiting) 6.1, `close` 4.5, `Summary::of` 2.0. Each of these has a built switch or a verdict above (TWIN_COPY, TABLE_PREFETCH, HEAP_KEEP_FREE, LIGHT_LOCKS, CARD_HELD, LOOSE_SKIP_WALK, TABLES_INPLACE, list-reuse, view memos). New and checked here: coalescing the card fills of a list (3,616.9 copies a frame on the card in the owner's log, 8,573 more answered by VICTORY_CARD_FILL_ONCE; `card_fill` records one `CopyBufferRegion` each, about 1.9 us a fill with the lookup, the clone and the memo): a fill whose source starts where the last one ended, in 256-byte steps, could extend its copy. Ceiling if every fill merged: 3,617 driver calls at 0.5 to 0.7 us = 1.8 to 2.5 ms of list CPU, 0.1 to 0.15 ms of p95 at lt1's 0.05 ms a ms (burn30c's 0.03 gives 0.06 to 0.08): under the 0.3 ms line before any adjacency count, which is unknown. Not built. The price of list CPU stays at 0.03 to 0.06 ms of frame per ms, so the 2 ms of p95 that the list chain costs in a spin needs about 30 ms of it, and no step above is that big; the lever left is the title's own count of draws and tables, or phase 2 (a table that needs no copy of its constants), not a cut inside `State::tables`.
**Streaming readers while spinning, where the time goes (4/12, offline, from `spinab2-1204-0010` game.log, quick-diag, no game run).** The "8 to 20 s of thread time a 5 s window" is wall time of the 16 readers, not processor time. Window of 5 s while spinning: 14,200 requests, 921 MB written, 452 MB read, 17.6 s busy (wall), 0.22 s in file reads, 6.1 s on BCPack requests (103 MB), 0 waiting, 0 turned away. The same run's "by thread name" line gives `dstorage` 36 to 45 ms of processor time a frame at 57 ms frames, about 88 frames a window: about 3.5 s of processor time a window (0.7 of a core), a fifth of the wall busy. The rest is the readers standing ready or on a lock with every processor taken (the 'mapping lock ... after waiting 1.4 s' of 4,900 map calls is the same: 0.28 ms a call, a hand-off that waits for a processor; the lock itself is held 0.28 s of 5). Model of the 3.5 s: zlib 818 MB at about 900 MB/s = 0.9 s, BCPack 103 MB at about 100 MB/s = 1.0 s, file copy 0.22 s, so about 1.4 s is the copy into the destination, the notices and the page lookups (not split by any log). Frame price at 0.03 to 0.05 ms a processor ms of list thread (burn30c, lt1): the whole 40 ms a frame is 1.2 to 2 ms, and HELPERS_LOW (spinab1) already showed that who runs first does not move the frame.
- **zlib-rs against libdeflate (offline, one core, 64 KiB chunks, level 6, 3 rounds): rejected.** Decoded blocks of 295 BCPack cases (ratio 1.18): zlib-rs 910 to 923 MB/s, libdeflate 957 to 966 (+5 %); the title's executable (ratio 2.6): 849 to 867 against 930 to 943 (+9 %). 5 to 9 % of 0.9 s is 0.05 to 0.08 s a window, under 0.1 ms of frame, for a C dependency. Not built.
- **Decode on the card: rejected on paper.** The card is the wall (18.6 to 18.9 ms busy); the readers' whole processor time is at most 1.2 to 2 ms of frame, and a card pass would add card ms to take away CPU ms at a rate of 0.03 to 0.05.
- **Left open, one number short:** the 1.4 s of copy, notices and lookups (14,000 requests, so about 100 us each; each takes the guards' lock alone twice in `kernel_writing` and its drop). `VICTORY_DSTORAGE_STATS=1` now also prints the processor time of the workers and its shares (file read, zlib, BCPack, the rest), by thread cycles, so one window of a spin settles it. Do not build a batching of the notices before that line says the rest is large: rules 1 and 2 hold on the title's memory at every request.

## claude/removal-life: the device removals of 4/12 (0x887A0005), resource lifetime audited (4/12, offline, no game run)

Question: can the card read memory of ours that was freed, remapped or reused while a list still read it (the removals of `last-run-2672` at 285 s and `last-run-5252` at 1,033 s, both driving)? Verdict from the code, the logs and the PC's own event log: **no path found, and the evidence points to another class of removal.** Nothing was changed in how objects live.

- **What the log lines say is not a cause [read].** `E-GPU-DRAW-HOST-DEVICE-WENT-WHILE(-2)` come from a poll of `GetDeviceRemovedReason` after each slot of the texture pass (`draw.rs`): the first poll that finds the device gone names the slot it is at, wherever the removal fell in the frame. The three first failures of the two runs are other calls (Streamline's present thread 1.6 ms before in 2672; our `CreatePlacedResource` 4.5 ms before Streamline's `fenceHolder` in 5252). The lines now say so, and the removal context line says when the awake thread last found the device alive (`LAST_ALIVE_US`, polled about 500 times a second while the title submits).
- **The removal is of another class than a fault [seen].** The one removal this PC logged with data on 3/12 (`watch1-1203-1511`, a fault in a program we added): reason `0x887A0006`, and the System log holds 33 `nvlddmkm` 13 ("Graphics Exception: ESR ...") and 2 `nvlddmkm` 153 events at that second (more on 2/12: 11:33 to 11:42, 14:32, 22:13). The two removals of 4/12 (local 00:23:50 and 01:00:36): reason `0x887A0005` (not hung, not reset), DRED device state unknown, **no** `nvlddmkm`, `Display`, `Dxgkrnl`, WER or LiveKernelReport entry in the System, Application or any other event log within a minute of either (only a WMI provider start 5 s after each: the panel's polling). No baseline exists of what NVIDIA's DRED reports for a page fault on this PC (the DRED line is from 4/12 on), so this is evidence, not proof.
- **Memory pressure does not separate the runs [seen].** `user-1203-2151` (14 min, no removal) went to 0.1 GiB of RAM free and commit 48.6 of 48.9 GiB; 2672 had 10 GiB of commit left 55 s before its removal, 5252 1.4 GiB. 2672 has no `E-DRAW-TEX-NO-CARD-ROOM` at all (the card had room by our count the whole run); 5252 has one, 10 min before.
- **Title memory remaps reach no host object [read].** `title_memory_remapped`, `_unmapping`, `_freed` (`watch.rs`) only forget guards and views, drop the mapped-range cache (`card_steps::invalidate_mapped_range`), the write-combined list, and invalidate texback tickets and dirty spans. No call frees, replaces or re-places a pool piece, a window copy, a staging buffer or a heap: those go only by the sweeps (idle, no list, no slot) through `host::retire` (dropped `bury_lag` submissions after the last that could read them, 16 on this PC) and, for pieces, `Pool::reclaim` (2.5 s more). Tiles: `UpdateTileMappings` is called by the by-address arena only to map (never `NULL`, heaps never released: `memory.rs`) and by `tiles.rs` (`VICTORY_LEVELS_ON_DEMAND=0` in the launcher: not run).
- **Rule 2 [read].** `VICTORY_EARLY_SIGNAL=0`, `VICTORY_LAND_EARLY` off in both runs' switch lists (`crash-5252.flight.json`): the title's fences are set after the landing; no path tells it early in the launcher's configuration.
- **NO-CARD-ROOM [read].** The draws wait with the slot held on what it showed (neutral until the upload has run: `late`, `VICTORY_SHOW_AFTER=1`); a texture made later is cut by `Pool::take_ripe` from ranges given back and `resting` for 2.5 s or until `buried`; a piece is given back only at the last COM release of its placed resource, which `retire` held `bury_lag` submissions after its last user.
- **Failed or over-budget creation [read].** A refused `CreateHeap` or `CreatePlacedResource` gives the piece back (`ONLY_REST`) and returns `None`; nothing goes on with the released object. Nothing in the tree calls `Evict`: over the budget the system pages, we never name what to leave.
- **Remaining weak spots, not shown to be the cause [read].** (1) `VICTORY_WAIT_RESIDENT=0` and `VICTORY_SHOW_NEW_LATER` unset in the launcher: the two conditions the 25/11 device losses (page faults at the first byte of a texture in a block made that millisecond) were fixed with; with `SHOW_AFTER=1` slots made by the texture pass are late, the paths it leaves out are not. (2) `VICTORY_LIST_HOLDS=1` and `VICTORY_CARD_HELD=1`: a dynamic slot no longer owns what it shows; a stale slot read through an index computed from wrong data (the n02 loss) would meet a chunk freed at the list's reset. Neither was found to produce the removals: both would be page faults, and these are not logged as such. Not changed: a switch that breaks the fix of a loss that the launcher has had for a week is a measurement for a game run (`-More @{ VICTORY_WAIT_RESIDENT='1'; VICTORY_SHOW_NEW_LATER='1' }`, then the card's memory line of `62b2a114`), not a change from the code.

## claude/removal-title: the title's side of the device removals (4/12, offline: the decompiler and our code, no game run; no code change but one comment)

Question: does the title free, unmap or reuse memory that a submitted list still reads through an object of ours (a heap or placed resource over title pages), so that the card faults on pages taken from under it? The notes are in D:/VIctory-data/rea (removal-title-findings.md, with the addresses). Verdict: **no such path exists in the launcher's configuration, and the title's own frees are gated by its end-of-frame fence wait and by the streaming device's completion count.** Marks: [code] decompiler text or our code read, [seen] logs.

- [code] The title never gives physical pages back while it plays. The page pool is made once (one allocation of the whole pool, page numbers kept packed, a CPU view and a tiled-heap view of the same pages); the graphics block (R0 to R4) is made once and released only at teardown; the 1.6 GB resource pool likewise. What the title does while playing is map and unmap views of those pages: one batch applier (op list: map, take pages, give pages back), which ends in an unmap of the CPU view and the queue's page-mapping copy for the tiled heap. No fence or frame test is in it. Our side of that call (`copy_page_mappings`, `xmem::map_alias`) changes views and books only; the section's pages stay.
- [code] What gates a texture's memory: the free of a mip goes to the allocator at once, but the record that leads to it is released (1) when the streaming device's completed-operation count reaches the count submitted when the batch ended (our DirectStorage emulation answers that count) and (2) when a frame counter reaches the record's stamp. The frame counter moves one step per frame in the end-of-frame step, which stores the frame's end fence value in a ring of two and, when two frames stand in it, waits on the older one by polling the fence's memory value, then adds one. So a free is never ahead of the fence of the frame before the last, and with `VICTORY_EARLY_SIGNAL=0` that fence is set only after the card has run the frame (rule 2 holds). The distance in frames of the stamp was not found (the writer of that field is outside the functions read).
- [code] The same wait reads the value that a removed device gives (all ones) as a lost device and stops the title by itself. The "title trapped" that follows a removal is that, not a second fault.
- [read] In the launcher's configuration no card object stands on title pages: `VICTORY_INPLACE=0`, `VICTORY_PORT_CONSTANTS` and `VICTORY_PORT_POOL` unset, `VICTORY_BVH_BUILDER=0` (the by-address arena is not used), `VICTORY_LEVELS_ON_DEMAND=0`. Windows and scratch in the card's memory (`WINDOWS_BAR`, `SCRATCH_BAR`, `BAR_POOL`) are copies of ours. The one overlap is `VICTORY_NATIVE_R2=2`, the other way round: the title's R2 to R4 pointers lie in card memory of ours. The title does not unmap or free that block while playing, and its calls over it are answered as done (a decommit only zeroes: `native_r2::wipe`).
- [seen] Both removal runs had DLSS frame generation running (cloned frame-generation output in `last-run-2672`, "DLSS Frame Generation: a present failed" in `last-run-5252`), and the first failing caller in 2672 is Streamline's present thread ("Async present failed 0x887A0005", host frame 7921) 1.6 ms before our texture pass names the slot. That is the lead that the title's frees do not explain; a game run is the only way to separate it (the same drive with generation off, in an in-run A/B of `VICTORY_FRAME_GEN`, which only the owner can allow).
- Changed: the comment of `copy_page_mappings` said "every earlier submission has run"; it did not (the call is applied at once and the line may still hold submissions). The comment now says what is true and why the card is safe.

## claude/spin-tail: what grows in the slow frames of a spin, and VICTORY_TEXTURE_PASS_CAP (4/12, offline, no game run; neither switch is merged, the code is parked on branch claude/spin-tail)

Data: `spinpf2-1204-0110` (release PGO exe of main, series-s, right stick from 50 s, PROFILE=1: frame p50 26.6, p95 39.8 on the run's own line), the flight dump of its 70-90 s (rings of 32,768 spans a thread: only the last 4.5 s hold every thread, the 143 present intervals there; the card and send tracks hold all 20 s, 689 intervals), `cpu.etl` (15 s, 528 DXGI presents, waitchain `report-long`: 79 long frames over 36.6 ms, 1,096 ms of excess). Marks: [seen] data, [code] code, [model] arithmetic. Scripts: D:/VIctory-data/tools/spintail.
- [seen] The tool failures: `cpu.etl` is 1.17 GB (the 9 MB was read while wpr still wrote it). `presentmon.csv` is missing because PresentMon 2.6 sees no DXGI present on this PC now: a plain DXGI test window (tools/waitchain/dxtest) was not seen with or without wpr, a D3D9 one was, with wpr started before, after or with it. The cause is on the PC (a DXGI session or driver), not in `capture.sh`; `pmrun.ps1` now writes "NO PRESENTS SEEN" and the frame times come from the DXGI events of the trace.
- [seen] The run was not clean: rustc 2.6 CPUs, java 0.3, Defender 0.25, wpr itself, 3.8 CPUs of others of 16 (the game 11.7). Per second, 0.6 ms of interval for each build CPU (slope 0.75, r 0.46, 16 points).
- [seen] Critical path of the 79 long frames (excess over the median 28.6 ms, 13.9 ms a frame): running 530 ms (48 %), ready without a CPU 438 (40 %: 208 of them "preempted", title threads 435 raw), waiting on another thread 128 (12 %). Over all frames about 8 game threads stand ready at every moment while 16 run, in the slow frames (352 ms of ready delay in 42 ms) as in the median ones (222 in 28): the CPU wall of sections 6 and 14 (1 logical CPU = 0.6 to 1.0 ms), not a link of its own that grows.
- [seen] What grows more than the interval does (flight, slowest 12 % against the 30-60 % band, per interval): list threads' translation +33 ms of thread time (405 against 339 spans, in step with the interval), **the heap pass over textures +7.5 ms (12.1 against 4.6, 1.3 against 1.0 passes)**, the rest under 2 ms each. The pass is 325 spans in 20 s, 118 over 8 ms, up to 65 ms (a pass of 250 ms is allowed, 750 with 1,024 due). Intervals with a pass over 12 ms (58 of 689) are 37.6 ms long against 28.2; the slope of the interval on the pass is 0.49 ms a ms (R2 0.17, lag one -0.05: no echo). In the diagnostics spin (`spinab2-1204-0010`) the pass was 2.5 s of 5, 42 % of it making the slots' views.
- [model] A cap of the frame's pass at C ms, the rest carried to the next intervals (same series, slope 0.49 / 0.30): p95 42.2 to 40.8 / 41.3 at C = 8, 41.2 / 41.3 at 10, 41.6 / 41.7 at 16; mean and p50 unchanged within 0.5; work waiting at most 105 ms (C 8), 61 (10), 50 (16). Built as `VICTORY_TEXTURE_PASS_CAP=1` (10 ms, off, ab-pickable). Predicted -0.9 to -1.0 ms at p95 against the 0.3 noise; the price is that a burst's last textures show up to about ten frames late (the neutral stand-in, as for `SHOW_AFTER`), which only the owner's eyes in the one confirmation run can accept. Not run.
- [model] Not predicted to pay, so not built: more of the 16 CPUs by cutting list work (0.03 to 0.06 ms a ms, the list threads' 3.25 CPUs would need 1 CPU out, section 14), the streaming readers (0.9 CPUs), a ready-queue fix (placement was flat in six switches).

**Follow-up, 4/12 (claude/spin-tail): where the pass over textures spends its time, and the CPU by group.**
- [seen] Diagnostics spin, `spinab2-1204-0010` 03:12:53 window (5 s, 96 frames): the pass 2,530 ms (the frame's pass 1,445, the early one before bakes 1,084), 55,355 slots taken: 577 a frame, of which 15,471 (28 %) uploaded (5,476 ahead on the copy queue, 9,995 in the pass's list), 37,606 (68 %) taken for nothing (10,616 looked at again and unchanged, 19,991 with nothing to bring up to date: 15,678 views of textures the host writes, 3,767 without a texture, 546 the host's own; 6,991 the same as their host copy). By step: views of the slots 1,051 ms (42 %; `mirror`, the slot's lock 2.2 ms and `make_twinned` 2.2 ms of the 4.9 ms over 100 us in the heap pass makes line), the rest 664 (26 %), staging 298 (12 %), `unchanged` hashing 280 (11 %), host copies 188 (7 %), 415 ms before the loops (taking the slots due 283); the queue's lock was taken 84,660 times (70,054 noting a slot's record, 54,208 more not taken) and waited for 309 ms by other threads, 30 by the pass. These ms are of a diagnostics build, wall.
- [seen] Release spin, `spinpf2-1204-0110` cpu.json.gz, 51,814 non-wait samples of the list threads, 9.3 % inside the pass, by callee (frames of image offset 0x400000 and up, symbolised with the build's pdb): `texture::unchanged` 22 %, `readable`/`upload_from` 16 %, `hosted_as`/`host_texture_as` 15 %, `staging` 6 %, `watch::writes_above` 5 %, `fingerprint` 4.5 %, `mirror_inner` 3 %; leaf: the digest closure 8.6 %, `copy_nonoverlapping` 5.7 %, `safe_copy_at` 4.1 %: the reads of title memory. Page faults and CreatePlacedResource/CreateShaderResourceView are not above 1 % of it.
- [code] Built `VICTORY_TEXTURE_SAME_GUARD` (off, ab-pickable): `unchanged` hashed the whole texture memory at every take of a slot; now the write watch's guards are asked first (as `Staging::refresh_locked` does), and a texture quiet since the look that found its host copy the same is answered without a read, except on its eighth-frame hash turn. Cost proportional to what was written, not to the size of the texture. Not on the slots of host-written textures: `VICTORY_QUEUE_HOST_TEXTURES=0` (off since 26/11, never measured in a spin; the pass makes the slot's view for them before it finds nothing to do, so leaving them out hangs on whether `mirror_after` made it at the write) is the next candidate for the 20,000 slots a window; not built.
- [model] The same replay of passes with the pass cut by a share s at slope 0.49 / 0.30: s 11 %: p95 41.7 / 41.7 (from 42.2); s 22 %: 41.4 / 41.6; s 33 %: 41.3 / 41.4; s 50 %: 40.4 / 41.3. So -0.5 to -0.75 ms at p95 if `unchanged` is the 22 % the samples say, -0.3 at 11 %. Less than the cap (-1.0), and without delay of textures; the cap stays off, not in any default.
- [seen] CPU a frame by thread group, cpu.etl of spinpf2 (slow 15 % of intervals, 42.4 ms, against the 30-60 % band, 28.0 ms), ms of CPU, slow / median: title's own threads 211 / 141, other processes 195 / 113 (rustc alone 78 / 52), list 131 / 93, other helpers 42 / 29, dstorage readers 42 / 23, submit 19.5 / 16.3, wide 17.8 / 13.6, relay 8.0 / 7.7, send 7.5 / 7.1. In cores they are the same in both bands (title 5.0, list 3.1-3.3, others 4.0-4.6, dstorage 0.83-0.99, helpers 1.0): the frame is longer and so is every group's CPU; only the readers grow faster than the interval (+0.16 cores).
- [model] Of ours that could run lower or less often: the readers, 0.83 cores in the median. Taking every one of them away is 0.5 to 0.8 ms at 0.6-1.0 ms a logical CPU; their growth in the slow frames is 0.1 to 0.16 ms. `VICTORY_DSTORAGE_PRIORITY=-2`, `VICTORY_ADAPT` (half the readers) and `VICTORY_HELPERS_LOW` (spinab1: p95 -0.28 +-0.71) exist and were flat; the rest (list, submit, relay, send, wide) are the chain. No switch added: nothing of ours has a predicted gain above the 0.3 ms line. The one other large group is not ours: other processes, 4.0-4.6 cores in this run (rustc 2.8), about 0.6 ms of interval a CPU, the cost of a build beside a measure.

**In-run A/B 4/12 (sameg-1204-0152, quick + ab of claude/spin-tail, spinning, 60 pairs, PC clean of builds):** `VICTORY_TEXTURE_SAME_GUARD` p50 -0.22 ± 0.26, mean +0.05 ± 0.20, p95 +0.80 ± 0.67, list CPU +0.06 ± 0.80, ours +0.32 ± 0.24: no gain, the list threads' time did not move although the model said 11 to 22 % of the pass. Rejected; the code is not merged (only this note).
**Barrier-proof design for the argument notes, 4/12 (claude/clamp-safe, static reading of the title with fast-decomp, the logs of `spinab2-1204-0010` and the barrier-shape lines of every profile log; no game run, built and unit-tested only): `VICTORY_CLAMP_PROVED` (off).** Correction first: the stalled phase of `spinab2-1204-0010` ran `VICTORY_CLAMP_GONE=1`, `VICTORY_CLAMP_RANGE=1` and `VICTORY_CLAMP_CARRY=1` together (the "VICTORY variables set in this process" line), and nearly all its straight executions came from CARRY (about 1,100 to 3,000 a frame "on a copy the title names in another list or an earlier frame") and RANGE (about 2,700 a frame), not from a barrier of the same list. What the title does: its resource state tracker emits whole-buffer barriers (offset 0, size all) from a table of states to sync and access bits; only a barrier with execute-indirect (0x800) in sync after and indirect argument (0x200) in access after, and the shading stages before it, publishes shader writes to the front end. The barrier shapes in the logs (a line per shape per run): unordered access to indirect (0x10 to 0x200, sync 0x1000 to 0x800), to indirect and shader resource (0x10 to 0x280), and to indirect, shader resource and unordered access (0x10 to 0x290, sync after 0x1880), and the way out of each (0x200, 0x280/0x290 and 0x210 back to 0x10). The last kind leaves the buffer readable as arguments and writable at once, so the title writes it again with only an unordered access to unordered access barrier between (0x1000/0x10 to 0x1000/0x10, also in the logs), and such a barrier publishes nothing to the front end: a note made at the first barrier is wrong from the first write after it. [code] Why the old notes were wrong: (1) a note lasted for the whole copy until a copy into it or the list's reset: a barrier that does not name indirect reads never ended it unless a call that did shared the group (`gone_words` left such calls on the legacy path); (2) a copy is more than the buffer the barrier named; (3) CARRY and RANGE stretched it over lists (list threads translate in no fixed order, so no order across lists exists at translation) and over aliasing buffers. `VICTORY_CLAMP_PROVED=1` (needs enhanced barriers, ignores CARRY and RANGE): every buffer barrier of every call is read (`enhanced::all_buffers`), a publishing one is made a buffer barrier on the host copy with the title's scopes (one global barrier where no single copy covers the buffer) and notes the title buffer's address range; any barrier ends the notes of the ranges it overlaps (a barrier that leaves the state is how the title opens a write; an overlap is how another buffer writes the same bytes); one that cannot be read or has no known bytes ends all; a copy into the range and the list's reset end it; a note made by a barrier that left the buffer writable too ends at the next dispatch, draw that stores or indirect execution (`State::proved_written`). Not covered, on purpose: a list's notes do not reach another list (the carried share is clamped again), and a texture barrier is read as touching no buffer (the title aliasing a texture over an arguments buffer inside one list is assumed away; no census says how often it happens). Replay cannot census it: the captures hold our host lists, whose barriers are ours (`rec1203` capture-2 has 175 enhanced barriers, all of ours, and none of the title's words). The stats line of the diagnostics and `ab` builds counts it live. **In-run A/B to run (owner away; one run):** `quick-diag` with `diagnostics`, spinning, `VICTORY_AB=1.2r,VICTORY_CLAMP_PROVED` (no CARRY, no RANGE, no GONE in the environment), 30+ pairs as `spinab2`; read the last tail of the stats line (`VICTORY_CLAMP_PROVED: now on, ... readable only N, readable and writable M`) against "for a copy the title's barriers did not name" (the executions still clamped) before the frame times: if N + M is under about 20 % of the executions, the same-list rule leaves nothing to win and the next step is an order across lists (resolve the clamp at the submission, which knows the order), not a wider note. Stall check: the log must show no `E-GPU-FREEZE-FRAME-PRESENTED-MS` and no `lists in the air` after a phase with it, over at least 10 phases, and the picture checked once (`absent.py` over the video: ferns 2 and pot 18 of 3,599 in co2-pm1 are the baseline). Verdict until then: unrun.


**In-run A/B 4/12 (proved-1204-0301, quick + ab of claude/clamp-safe, spinning, 67 pairs, PC clean):** `VICTORY_CLAMP_PROVED` p50 +0.09 ± 0.17, mean +0.23 ± 0.19, p95 +0.54 ± 0.69, ours -0.02 ± 0.25; no freeze line in the whole run. No gain on the frame: the spinning frame (p50 22.3) is held by the CPU (about 297 ms of CPU a frame on 16 logical processors), not by the card, so a card cut of this size does not show. Not merged; the code is parked on branch claude/clamp-safe for when the card is the wall again.

## claude/card-gaps: what the card waits for in the median frame (4/12, offline, from the flight dump of `spinpf2-1204-0110`; no game run)

Data: `flight-21392-at-1.json` (20 s, 690 frames, the PGO exe of main under a CPU trace, so frame p50 28.3 ms, not the clean 22.3). The card's stamps cover one frame in four: 173 stamped frames, 37 of them in the last 4.5 s where the line's and the send thread's spans survive. The trace has no DxgKrnl queue packets (only DXGI presents, samples and context switches), so the card's intervals are the stamps'. Script: `<data dir>/tools/spintail/card-gaps.py`.

- **The card stands idle in a few long stretches, not many short ones.** Stamped frames: busy (direct and compute) 13.3 ms, idle 10.6 ms (p50 9.8, p95 21.8) of 30.9; stretches of 3 ms or more are 1.1 a frame and 7.3 of the 9.8 ms; stretches under 1 ms are 4.8 a frame and 0.9 ms. They begin 6 to 14 ms after the host present, where the title makes no call of ExecuteCommandLists for 5 to 13 ms.
- **Idle ms a stamped frame by cause** (the stretch is cut in order: the title's next call, the line's wait for the job, its preparation, the send thread's hand-over to the stamp), median third (frame 29.4) / slowest third (39.5) / p95 of the 37 frames (two frames): the title has not called yet 2.5 / 3.6 / 7.9; called, and the line has not begun the job (translation not done, a memory value, an earlier job) 2.5 / 6.3 / 11.0; the line's preparation up to the send 2.7 / 2.9 / 4.3; the send thread's hand-over, its work and the call up to the stamp 2.3 / 3.2 / 4.1. Nothing after the call returned (0.02 ms: no cross-queue wait or driver wait shows between a call and its stamp). What grows in the slow frames is the translation wait (+3.7 of +5.9), as the list threads' 12 ms more of work said.
- **The title is not held by us, the card follows the title.** Host present to the title's first call 5.2 ms, first to last call 20.6, last call to the next host present 4.4 (the tail is ours); the frame correlates with the title's submitting span 0.73 to 0.81 (688 frames). The title thread's own cost in our calls: ExecuteCommandLists 0.035 ms a call, the frame wait 0.2 ms once a frame (it is past its clock tick and ends at once), a present waiting for the one before it 1 in 690, about 4 ms a frame in all over five threads (the page mappings and unmappings of one streaming thread are 1.8 of it), 0.6 of it on its submitting thread. Wait chains of the ETW are dominated by the trace's own stack walks and give nothing more.
- **So the cuts of our share (7.5 ms of the idle at the median) land on a path the title does not wait on.** With the slopes measured (findings, "Causal slopes": the card 0.18 ms of frame a ms with the title's reading, the line 0.24, list CPU 0.014 to 0.06), removing all four causes in full would give 0.4 to 1.3 ms of frame, and one cause 0.1 to 0.3: under the 0.3 ms noise of an in-run A/B. Rejected on paper, no switch built: (a) earlier hand-over of a list's words (`CHUNK` 1,024 to 256): 226 lists and 310 pieces a frame become about 900 handovers on the title's recording threads at some 3 to 5 us each (2.7 to 4.5 ms of the thread that is the frame) for at most 1.2 ms of idle; (b) the first lists of a joined submission in a call of their own: at most half of 2.3 ms of idle, 0.2 ms of frame; (c) the line's preparation moved ahead of the job: FRONT_AHEAD, +0.3 to +0.6 measured. The frame is the title's 20 ms of calls plus our 9.6 ms of head and tail, and the PC runs 297 ms of CPU a frame on 16 logical processors (83 percent): 16.7 ms at that load means about 75 ms less, which at 0.03 to 0.06 ms a ms is 2 to 4.5 ms of the 5.6 wanted. The one lever left is CPU, as in "claude/spin-tail".
- **Built (the measurement, not a cut): the card's idle time cut by cause in the flight recorder** (`flight.rs` `idle_why`): the flight line says "idle between sends (the title had not called yet, ours before the hand-over, handed over not taken up, the send thread's work and call, after the call returned, sent by another path)", the dump has `idle_why_ms`, and `scripts/flight/summary.py` prints it. It uses the title's call times, the hand-over time (`sending`), the send thread's start and the end of the call, all noted already or by one store; costs a clock read per title call. The causes add up to the idle time (unit test). A release run reads it for free; diagnostics builds have no hand-over time and put the rest in "another path". Not run in the game: the in-process split has the unit test only; the numbers above are the offline method's on the dump, and a run of this build tells whether the two agree.

## claude/list-design: list translation to a quarter of its cost, a design (4/12, offline: samples, decompiler, two probes; no game run, no switch built)

Design in [design-list-translation.md](design-list-translation.md). Short: the 92.8 ms a frame of list CPU (22.6 us a draw) is a chain of about eight dependent cache misses a record, not instructions. [bench] `miss_chain_bench`: 12 records with chains of 8 loads under six thrashers cost 0.86 us a record one at a time, 0.19 level by level; the live profile gives 0.55. A table's words read by another core cost 58 ns a table (0.6 ms a frame): the 11.4 ms "cold reads of the title's table words" of claude/list-cpu is the structures behind the words, inlined. [title] a table is written once at a fresh address and never edited, so there is nothing persistent to mirror (persistent heaps on a write watch, a cache of tables by address and generation, bundles: rejected across lists and frames); the table ring knows when a table is born. [bench] `heap_limits`: the card's tier 3 reports 1,000,000 as the largest view heap and refuses 1,048,576 (a CPU-only heap of 8 million is made), so the host cap cannot be lifted by a bigger heap. Pieces and predictions: A staged walk of a table (-15 to -23 ms), B table named by its allocation serial (-1 to -3), C one line a record shared by the list threads (-10 to -15), D constants by root address out of the tables (-8 to -14, card cost to be measured in replay first), E per-list costs (-3 to -6): 93 -> 56 to 32 ms, 1.1 to 3.7 ms of frame (about 2 ms central); 25 ms is not reached even by the optimistic end. Not built; each step has an offline gate.

## claude/list-staged: step A of the list design, the records of a table walked in stages (4/12; built, not run)

`VICTORY_LIST_STAGED=1` (off by default, live with `VICTORY_AB`). In `State::tables` (`draw.rs`) the loop over a table's records is unchanged; before it reaches a run of 16 records, `descriptor::host::stage_listed` reads the entry this thread made for each record (independent lookups, so their misses run together) and prefetches what the loop reads next: the rest of the entry, the descriptor it copies, the three lines of each resource object a view names (`resource::warm`). Shared borrow and prefetch hints only: no write, no change of order, so the host tables and views are the same as with the switch off by construction (the type of the stage holds no `&mut`; a hint cannot fault, a stale pointer included). A debug compare of two translations was not built: the replay (`victory replay`) sends recorded host lists and never runs the list translation, so it cannot exercise this code, and the stage has no output to compare.
[bench] `examples/staged_walk_bench.rs` (a map of entries by 12-byte words, each naming a three-line object that names a host object, 24 rounds of work a record, 12 records a table, same session, same sums): 2,048 entries (hot) 33 -> 31 ns a record (no cost when warm); 1 M entries 325 -> 140; 1 M with six thrashers 669 -> 235 (x2.84); 4 M with thrashers 960 -> 292 (x3.29).
[model] The chain that is covered is the entry and the resource object (two of the eight levels); the host object behind the resource's lock, the shadow maps and the list's own maps are not. Take x1.5 to x2.8 of the 33 ms the design gives the chain: 11 to 21 ms of list CPU. Which price applies: the card is the wall while spinning (card-gaps), so 0.03 to 0.06 ms of frame a ms: 0.3 to 1.2 ms; the CPU price (0.7 ms a logical CPU) would give 0.4 to 0.7 ms. The in-run A/B reads 0.3 ms of noise: read it by the list CPU of the stats line first.
Only a game run confirms the live gain. Not run.

**In-run A/B 4/12 (staged-1204-0351, quick + ab of claude/list-staged, spinning, 67 pairs, PC clean):** `VICTORY_LIST_STAGED` list CPU +0.52 ± 0.63 ms a frame (predicted -11 to -21), p50 -0.03 ± 0.17, p95 -0.13 ± 0.78. The microbench's miss chain is not where the live list time goes: the prefetch of entries, descriptors and resource lines buys nothing live. Rejected; code parked on claude/list-staged. Steps C and D of docs/design-list-translation.md rest on the same chain model and need a live count of misses (a hardware counter sample of the list threads) before any is built.

**claude/list-where (4/12, no code): where the list threads' CPU goes, at instruction level.** spinpf2-1204-0110, 15.8 s of samples of the six list threads resolved by line with the run's pdb (scripts D:/VIctory-data/tools/spintail/list-where/). 94.7 ms a frame busy. By leaf: ours 38.5 (locks 8.5, hash and btree walks 3.6, allocator 3.4), the NVIDIA driver 17.9, the D3D12 runtime 4.7, the kernel 4.7, and 4.2 in two interlocked instructions of the runtime's shared refcount (AddRef/Release on every device call). Flat: the top line (draw.rs State::tables, loads of a ~1 KB plan-group record) is 4.3 ms, the top 25 lines 27 ms. State::tables is 51 ms inclusive. Families: constant windows (make_twinned, buffer views, card_fill_at, CopyBatch::make) 21.8 ms, which step D of docs/design-list-translation.md removes (predicted 12 ± 4 ms of list CPU); locks, refcounts and Arc clones ~14 ms over ~25 sites, none above 1.4. Why LIST_STAGED could not help: driver view creation, locks, refcounts, kernel and allocator are 41 % of the time and outside the microbench's chain. Small sure step left, not built (under the 10 ms bar): Shadow::refresh (shadow.rs) compares two ID3D12Resource with ==, which queries IUnknown on both sides; comparing the raw pointers gives the same identity, ~1.0 ms.

## claude/list-rootcb: step D of the list design, constants by root address, stopped on paper (4/12, offline: replay capture-2 of rec1203, the spin profile, the title's shader declarations; no game run, no switch built)

Census first, as the design asks (`examples/rootcb_census.rs`, needs a `diagnostics` build: pipelines of `--listing`, each shader translated, weighted by draws and dispatches). **The gate on windows passes; the model that priced the step does not.**
- [seen] Capture-2 of rec1203, 5,532 draws and dispatches of 1,037 pipelines read (208 pipelines, 1,166 draws, have a container that is not in `rec1203/containers`: not read); 5,057 draws read a constant buffer through a table, 18,655 windows, 3.4 a draw (the play log says 3.5). Root dwords of the host signature now: 8 to 39 a pipeline (draws by bucket of 8: 0-7: 2, 8-15: 2,328, 16-23: 376, 24-31: 1,005, 32-39: 1,821). With 2 dwords more for each window the most is 54 of 64, so **100 % of the windows read fit** the root budget. No pipeline reads a table slot it computes among those.
- [seen] 99.7 % of the constant slots are constant views (ti2-1203-1559: 31 "not a constant view" of 10,050 windows kept or refused). A root SRV wants 4 bytes of alignment: the 256 bytes and the second allocator (+0x4da8f63, 68 % of the views) do not matter to it; the bytes reach the card as now, by `card_fill_at` or the scratch chunk, and the root address is their GPU address.
- [seen] **The 21.8 ms "family" of claude/list-where is a union of function names, and most of it is not constant windows.** The same samples (spinpf2-1204-0110, 547 samples a ms; stacks with the name anywhere in them), by function: `make_twinned` 10.7 (its lines 7148, 7018, 7038 are the driver calls of texture and buffer views; the constant branch is lines 6970 to 7005, 0.5 ms), `buffer_srv`/`buffer_uav`/`buffer_copy` 9.4 (buffer views of the title's buffers, not constants), `card_fill_at` 6.6, `CopyBatch::make` 1.2. What belongs to a constant window and goes away with a root address: the CBV and its slot hold (`constant_made*`, `constant_held_at`, `constant_at`) 0.39, the scratch and deferred fill of the ones not on the card (`scratch_*`, `defer_constants`) 0.26, the noting of the window for the submission's second look (`thin::LOOKED::constant`) 0.44, which stays (rule 1): union of the three 1.09 ms. `card_fill_at` (6.6) stays too: it is the lookup that gives the address.
- [model] **D alone** (constants out of the tables, the tables still made afresh): at most 0.65 ms of list CPU, 0.03 ms of frame at 0.7 ms a logical CPU on a 22 ms frame, ten times under the 0.3 ms noise of an in-run A/B. The predicted 12 ± 4 ms was the whole union. Rejected, not built.
- [model] What could pay is a different lever that D only prepares: a table with constants no longer has to be made afresh, so it is the title's own table, as `VICTORY_TABLES_INPLACE` made it for 5,461 tables a frame (+1.40 ms of frame, list +7.17 ms in ti2: the constant views were written into the shader-visible heap and `constants_inplace` ran before the fall back). Of 17,310 tables with constants a frame (street save, ti2): 7,141 lie past the host heap's 500,000 slots, 2,008 have no name of their slots, 2,699 were refused for the constant (what D would let in): at most 8,161 (47 %) could be direct with D and the launcher's dynamic block, 15,302 (88 %) with `VICTORY_DYNAMIC_SLOTS=262144` (title slots to 737,855; the bands of ti2 end at 700,000), which moves the mirror of the title's records onto the records thread: total CPU is what the frame pays for, so only the removal counts, and nothing offline prices a direct table against a fresh one (the microbench of claude/list-staged did not predict the live chain). The cut of such a table at a ceiling of 6.3 us (State::tables 50.4 ms over 8,000 tables) is 18 ms for 3,760 tables; the direct path's own cost is unknown.
- **Measure first, if the lever is wanted:** an in-run A/B of `VICTORY_TABLES_INPLACE=1` with the constant views left out of its mirror (nothing written for a constant slot), with `VICTORY_DYNAMIC_SLOTS=262144`; that needs the shader and bind change of D to be correct, so it is D's whole cost; or a counter that prices `table_entry` for a table of 8 entries against a fresh one in the live run (a stats line, no behaviour change). Replay cannot test D as asked: it re-runs the recorded host lists with their root signatures, so a shader that reads root SRVs has no signature to run under; a replay experiment would have to rewrite signatures and add the root view commands (`Cmd::RootView`) first.

## claude/tail-views: is the slow-frame growth of the heap pass the first use of textures, and can it move to the title's descriptor write? (4/12, offline, no game run, no switch built)

Data: `spinpf2-1204-0110` `cpu.json.gz` (samples of the six list threads, symbolised with the run's pdb, scripts in the data dir under `tools/spintail/tail-views`), cut by the 79 long frames of the waitchain report (3,355 ms, mean 42.5 ms) against the other 420 frames of the same window (28.6 ms): [seen].
- [seen] **The pass is 18.6 ms of list-thread CPU a slow frame against 7.7 in a median one (x2.4), and every part grows by about the same factor.** By the nearest known callee under `heap_textures`, ms a frame slow / median: `texture::unchanged` 4.14 / 1.72, `resource::hosted_as` (host texture made) 2.92 / 1.11, `draw::readable` (upload recorded) 2.90 / 1.24, `descriptor::host` (views) 2.53 / 1.12, `watch::writes_above` 1.16 / 0.39, `texture::staging` 1.16 / 0.41, memcensus 0.85 / 0.28, rest 2.2 / 1.1. So it is not one first-use step that blows up: the pass takes about 2.4 times as many slots in a slow frame (the unit cost per step is the same within the sampling), and the slots are the title's, streamed by the clock: a longer frame holds more of them. The leaves are the same as in spin-tail (the digest closure 1.44 / 0.69, `copy_nonoverlapping`, `safe_copy_at`): reads of title memory, not driver calls.
- [code] **The order the question assumes does not hold.** The pass's own comment (draw.rs, `heap_textures`, "a title writes a texture's view before its pages are mapped") and `HEAP_TEXTURES_AWAY` say the descriptor comes first and the bytes later: at the descriptor write there is nothing to upload, so the first use cannot be done there; the due slots are re-asked when the runtime maps pages (`texture_slots_remapped`), which is the earliest moment the bytes exist, and that call is on the title's streaming thread (the 1.8 ms of its page mappings; "never stall the title's threads"). The first uploads of a texture no list used already go on a queue of their own (`texture::ahead::take`). What is left in the pass is looks at slots that do nothing (spin-tail: 68 % of the slots taken, `unchanged` 22 %), which a descriptor write cannot answer either, and TEXTURE_SAME_GUARD (the write watch's answer to the look) did not move the list CPU.
- [seen] fast-decomp on the page-mapping allocator the lead pointed to (0x142216940 / 0x142216a60: a single-page map and return of a pool, `XMemMapPhysicalPages`) shows a free-list allocator of pages, not texture streaming; nothing there links a descriptor write to a completion. No title-side fact settles the order better than our own counters; not pursued further.
- [model] Price. What first-use work could leave the list threads is `hosted_as` + `readable` + `descriptor::host`: 8.35 slow / 3.45 median, growth 4.9 ms a frame; the whole pass 18.6 / 7.7, growth 10.9. It would be moved, not removed (same CPU on a helper), and the machine runs 83 % busy, so the price is the list-CPU slope: 0.014 to 0.06 ms of frame a ms (card-gaps, burn30c), 0.05 to 0.06 at p95. Growth of the first-use part: 4.9 x 0.06 = 0.3 ms; the whole pass growth: 10.9 x 0.06 = 0.65 ms; the whole pass, median part too: 18.6 x 0.06 = 1.1 ms (an upper bound that needs the pass to cost nothing anywhere). The one measurement that would favour more, the pass-to-interval slope 0.49, is confounded (R2 0.17) and the A/B of SAME_GUARD gave p95 +0.80 ± 0.67 with list CPU unmoved. Predicted p95 gain 0.1 to 0.7 ms against the 1 ms bar (noise 0.7): rejected on paper, nothing built.
- [seen] **One cheap, exact cut found in it, not built (0.02 to 0.08 ms of p95 by the same slope):** `pool::allocator::Ranges::best` scans every free range of a block, and `Pool::take_ripe` runs it on every block and again inside `take`, for each host texture and staging piece. Under the pass: `take_ripe` 2.27 ms a slow frame against 0.87 (12 % of the pass; the leaves are `next_multiple_of`, btree `LazyLeafRange`, `right_kv`; all of it is under `staging`, `hosted_as`), growing with the allocations a frame and the free ranges of a fragmented pool. An index of the free ranges by (size, start) would give the same answer (first of the size order that fits the alignment is the minimum `(size, start)`) in a few steps. Worth doing as a clean-up when someone is in that file, not as a lever.

## dstorage wakeups, watch::KERNEL_WRITES, and VICTORY_ENHANCED_TEX_CLEAN (4/12, spinning in-run A/B `f23ab3-1204-1010`, quick + ab, 54 pairs, 7,121 frames, 0 crashes, 0 freezes)

- **On in the launchers:** `VICTORY_ENHANCED_TEX_CLEAN=1` (`list/enhanced.rs`, walks multi-texture barrier groups `n > 1` at 64-byte stride and elides global UAV drains on non-UAV texture transitions): 54 spinning pairs, **mean -0.33 ms, p50 -0.15 ms, p90 -0.40 ms, p95 -0.70 ms, p99 -2.20 ms** (29/54 better).
- **Always on (exact):** `dstorage.rs` wakes `min(pending, idle_workers)` instead of `notify_all()` on all 16 workers and skips `finished.notify_all()` when `finished_waiters == 0` (`spinpf2` showed 2.44 ms/frame in `dstorage::work` condvar waits); `watch.rs` moves active kernel writes to `KERNEL_WRITES` + `KERNEL_ACTIVE` so `Drop for KernelWrite` takes no exclusive `GUARDS` lock. Combined `f23ab3-1204-1010` vs `staged-1204-0351` (same `quick + ab` spinning): p50 22.5 -> **21.0 ms** (44.4 -> 47.6 fps), `E-GPU-PERF-DROP` 5 -> 3.

## Step D + direct tables (`VICTORY_ROOT_CBV=1`, 4/12, on in `play-defaults.txt`; spinning `rootcbv11-1204-1103` & `pgo-rcbv5-1204-1200`)

- **What:** static table CBVs promoted to direct 2-dword root SRVs (`TABLE_CBV_SPACE`, 4-byte aligned, dynamic per-stage dword budget: compute `<= 60` dwords / 12 CBVs, graphics `<= 28` dwords / 8 CBVs, dynamic offsets clamped to `< 65536` in `lower.rs::bounded_raw_dwords`); promoted CBVs excluded from `TablePlan` so tables take the direct mirrored path (`tables made 0 slots 0`); bound via `Set*RootShaderResourceView` with per-list memo `ROOT_CBV_SEEN`, `slot_tabled` on promoted slots, `card_fill_any` GPU fallback for shader-written non-`native_r2` buffers, and `HostHeap::mirror_listed` copying cached descriptors from `LIST_VIEWS`.
- **Spinning (`rootcbv11-1204-1103` vs `f23ab3-1204-1010`, both `quick + ab`, 60 s spinning):**
  - p50 **21.0 ms (47.6 fps)** (same as `f23ab3`, -1.5 ms vs `staged-1204-0351` 22.5 ms; median window fps 45.5, max 48.9)
  - p95 **35.8 ms** (vs 39.2 ms in `f23ab3`: **-3.4 ms**)
  - p99 **43.3 ms** (vs 48.6 ms in `f23ab3`: **-5.3 ms**)
  - max **59.3 ms** (vs 123.3 ms in `f23ab3`: **-64.0 ms**)
  - PCIe RX **5,696 MB/s** (vs 5,989 in `f23ab3`, 6,255 in `staged-1204-0351`), GPU power **95.6 W** (vs 89.8 W), 0 crashes, 0 freezes.
- **PGO release (`pgo-rcbv-1204-1138`, 60 s spinning, 2,802 frames, 0 crashes, 0 freezes):** median window **47.3 fps** (max **50.4 fps**), frame p50 **20.6 ms (48.5 fps)**, p95 **34.9 ms**, p99 **42.8 ms**, max **58.4 ms**, jitter p50 **7.6 ms** / p95 **22.8 ms**, RAM **19.4 GB** (10.1 GB private), VRAM **7.8 GB** (+3.9 GB PC mapped), GPU **97.3 W** (3 multi-stage pipelines refused before dword budget).
- **Dword-budgeted PGO release (`pgo-rcbv5-1204-1200`, cache key `VICTORY_ROOT_CBV=5`, 60 s spinning, 2,767 frames, 0 crashes, 0 freezes):** **0** `E-GPU-PIPELINE-HOST-HOST-ROOT-SIGNATURE-REFUSED` (and 0 other GPU errors), median window **46.4 fps** (max **51.8 fps**), frame p50 **21.1 ms (47.4 fps)**, p95 **35.0 ms**, p99 **43.5 ms**, max **66.6 ms**, jitter p50 **8.3 ms** / p95 **24.6 ms**, RAM **19.2 GB** (9.8 GB private), VRAM **7.7 GB** (+3.4 GB PC mapped), GPU **96.8 W**. Enabled in `apps/victory/play-defaults.txt`.

## Shared `GUARDS.read()` in `watch::kernel_writing` (`VICTORY_KERNEL_WRITE_SHARED=1`, 4/12, on in `play-defaults.txt`; spinning A/B `kwsab-1204-1227`)

- **What:** `dstorage`'s 16 streaming workers call `watch::kernel_writing` on every read; taking exclusive `GUARDS.write()` unconditionally serialized them behind `guard_shared`'s `VirtualProtect` calls (5.54 s/60 s in "waiting for the guards' lock" in `pgo-rcbv5-1204-1200`). With `VICTORY_KERNEL_WRITE_SHARED=1`, `kernel_writing` takes `GUARDS.read()` when `!PROTECTED.any(first, last)`, using a `SeqCst` Dekker check (`KERNEL_ACTIVE` / `PROTECTED`) in `protect_here` and `protect_alias` so no block is flipped to `PAGE_READONLY` under an active kernel write.
- **Spinning A/B (`kwsab-1204-1227`, `quick + ab`, 25 pairs, 2,657 frames, 0 crashes, 0 freezes):** mean **-0.36 ms**, p50 **-0.20 ms**, p90 **-0.60 ms**, p95 **-0.50 ms**, p99 +0.60 ms; `waiting for the guards' lock` dropped out of top 3 phases (`listab-1204-1246` steady-state 60 s confirmed 5,542 -> 2,863 ms, `streaming: a request` 7,674 -> 5,501 ms); `E-GPU-PERF-DROP` dropped 3 -> 1. Enabled in `apps/victory/play-defaults.txt`.

## Targets/depth state cache in `draw::State::prepare_inner` (`VICTORY_TARGETS_READY_CACHE=1`, 4/12, on in `play-defaults.txt`; spinning A/B `listab-1204-1246`)

- **What:** cache `(list_ptr, list.epoch(), targets[..n], n, depth, depth_state)` in `draw::State` so consecutive draws in the same pass skip redundant `ensure_state` (`resource::host_copy` lock + `Arc` clone/drop + `list.states` lock) and `list.twin_use` calls whenever `list.epoch()` has not advanced.
- **Spinning A/B (`listab-1204-1246`, `quick + ab`, 32 pairs, 4,062 frames, 0 crashes, 0 freezes):** mean **-0.19 ms**, p50 **-0.20 ms**, p90 **-0.35 ms**, p95 **-0.60 ms**, p99 **-0.60 ms** (17/32 pairs better). Enabled in `apps/victory/play-defaults.txt`.
- **Rejected in the same run (`VICTORY_THIN_STATE_BATCH`, reverted):** holding `List::state` lock across consecutive pure-binding opcodes in `thin::translate` gave mean -0.16, p50 -0.20, p90 +0.10, p95 +0.00, p99 +1.50 ms (31 pairs) — no tail improvement, reverted to keep `thin.rs` simple.

## Vertex/index input resolution cache in `draw::State::prepare_inner` (`VICTORY_INPUT_READY_CACHE=1`, 4/12, on in `play-defaults.txt`; spinning A/B `inputab-1204-1255`)

- **What:** cache `(list_ptr, list.epoch(), copies_mark(), p.slots)` for vertex buffers and `(list_ptr, list.epoch(), copies_mark())` for the index buffer in `draw::State`, invalidated on `set_vertex_buffers`, `clear_vertex_buffers`, `set_index_buffer`, `replay`, and prompt redraws, so consecutive draws sharing vertex/index buffers skip `shadow::find_any`, `shadow.refresh`, and `IASetVertexBuffers`/`IASetIndexBuffer`.
- **Spinning A/B (`inputab-1204-1255`, `quick + ab`, 34 pairs, 4,032 frames, 0 crashes, 0 freezes):** mean **-0.27 ms**, p50 **-0.25 ms**, p90 +0.00 ms, p95 **-0.70 ms**, p99 **-1.15 ms** (18/34 pairs better). Enabled in `apps/victory/play-defaults.txt`.

## BCPack decode fast path + fresh PGO (`pgo-fresh-1204-1404`, 4/12)

- **What (`victory-formats/src/bcpack.rs`):** 16-byte `#[repr(C)] Entry`, 1 MiB-capped `thread_local!` `records` scratch buffer, and steady-state `fast_rounds` loop in `lanes`.
- **Offline microbench (`bcpack_throughput --release`, 14/14 unit tests ok):** BC1 `136.2 -> 152.5 MB/s` (**+12.0%**), BC4 `138.6 -> 146.0 MB/s` (**+5.3%**), BC7 `81.3 -> 89.2 MB/s` (**+9.7%**).
- **Fresh PGO release (`pgo-fresh-1204-1404`, trained on the 4/12 stack, 60 s spinning, 2,877 frames, 0 crashes, 0 freezes):** frame p50 **20.3 ms (49.3 fps)**, p95 **34.0 ms**, p99 **40.6 ms**, max **60.4 ms**, jitter p50 **7.7 ms** / p95 **23.9 ms**, GPU **81.4% SM / 97.6 W**, RAM **19.3 GB** (10.0 GB private), VRAM **8.6 GB**, `waiting for the guards' lock` gone from top 3.
- **Rejected (`VICTORY_STATE_INLINE_MEMOS`, reverted, `memoab-1204-1410`, 31 spinning pairs):** moving `ROOT_CBV_SEEN` and `ENTRY_ONCE` from `thread_local!` into `draw::State` gave mean -0.09, p50 -0.10, p90 -0.20, p95 +0.30, p99 -1.40 ms (within noise, p95 regressed, extra per-list map memory) — reverted.
- **Rejected (`VICTORY_READY_VIEWS_PLACED`, reverted, `rvpab-1204-1419`, 31 spinning pairs):** hashing `View::Placed` textures into `READY_VIEWS` gave mean +0.17, p50 +0.10, p90 +0.30, p95 +0.90, p99 +1.80 ms (`ENTRY_ONCE` already catches repeated table entries before `readable`, so hashing 24 dwords for placed textures only evicted hotter entries from `READY_VIEWS`) — reverted.

## Series X GPU levers & `sxopt1-1204-1612` A/B (4/12)

- **DLSS CNN Preset E (`VICTORY_DLSS_PRESET=e` in `play-defaults.txt`; `VICTORY_DLSS_CNN` AB-tested in `sxopt1-1204-1612`, Series X `quick + ab`, 120 s, 3,909 frames, 0 freezes, 0 crashes):** `43/47` pairs better across all world phases (`phases 24..124`): **mean -2.34 ms, median -2.00 ms, sd 1.87, p90 median -2.10 ms, p95 median -2.40 ms, p99 median -2.40 ms** (`--window-only` `34/37` pairs: mean **-2.51 ms**, median **-2.60 ms**; from phase 46 onwards `34/37` pairs: mean **-2.56 ms**, median **-2.60 ms**, p95 **-2.50 ms**); `flight` DLSS GPU time dropped from `~2.9 ms` to `~1.05–1.63 ms` with 0 `E-GPU-DLSS-CNN-REFUSED` warnings. Enabled via `VICTORY_DLSS_PRESET=e` in `apps/victory/play-defaults.txt` and exposed in `menu.rs` / `panel.ps1`; `VICTORY_DLSS_CNN` stays in `dlss.rs` as an AB switch when `VICTORY_DLSS_PRESET` is unset.
- **`VICTORY_CARD_BUFFERS_MB=1536` (on in `play-defaults.txt`):** `1024 MB` in `sxdiag-1203-1838` caused `shadow::card_room_for` to refuse 3 buffers totaling `190 MB` (`90.0 MB` shader-written -> `4.4 ms/frame` CPU snapshots + `12.2 ms/frame` under-flight work); `1536 MB` in `sxopt1-1204-1612` produced **0** buffer refusals (`VRAM 9.4 GB`, 0 freezes).
- **Rejected (`VICTORY_CLAMP_PROVED` on Series X, stays off, `sxopt1-1204-1612`):** even from phase 46 onwards (`2,140` executions/frame proved readable-only, `straight > 0` in 53/93 1 s `on` windows), `15/33` pairs better, **mean -0.11 ms, median +0.00 ms, p95 +1.10 ms** (`-0.10 ms` mean / `+0.90 ms` p95 across all 43 pairs). Code kept off by default.
- **Rejected on paper/replay (compare/hash dispatch reduction):** Series X `card_split` shows `0.08 ms` hash + `0.41–0.44 ms` compare (`0.49–0.52 ms/frame` total); `rec1203/capture-2` replay `--skip-hash-passes` (`-0.53 ms` GPU busy) and `--skip-small-compares` (`-0.24 ms` GPU busy across 361 one-group dispatches) confirm dispatch-count overhead is `< 0.3 ms`; no switch built.
- **Non-bug `TIMING=lite` attribution audit (`sxtop-1203-1855`):** `indirect [vertex 61f630a887402a5e, pixel 726626738728f2e7]` (`3.23 ms`) was `HostList::note` absorbing the subsequent unnoted `dlss::Feature::evaluate` (`3.22–3.24 ms`); `dispatch [compute 34fb51b8a0312e82]` (`0.86 ms`) was `0.08 -> ~0.32 ms` 4x pixel scaling (`960x540 -> 1920x1080`) plus `0.54 ms` of unnoted `ambient::after(Role::Resolve)`. Fixed `flight::card` (`K_COMPUTE` double-counting into `K_SENDS` when `VICTORY_ASYNC_COMPUTE=off`).

## Native Series X RAM/p99 audit (4/12, offline after 180 s player capture; no code cut)

**No proof of a further safe RAM cut or a p99 improvement:** the current PGO
release, Series X / 1440p / DLSS Performance / FG off, measured 7,553
frames at p50/p95/p99/p99.9 23.4/34.9/42.4/61.5 ms, max 101.4 ms
(`p99-native-pgo-1204-corrected-1204-2212`). First/last 90 s:
p99 39.9 -> 45.8 ms while system page-ins averaged 2,317 -> 6,093/s
and RAM free 5,536 -> 4,715 MiB; process hard faults also appear in
the bad-window WARNs. It is not a controlled causal comparison.
The old 6,653 MiB section ownership census and the current PGO run
come from different binaries/settings, so do not assign recoverable
MiB to the latter from the former.

**`VICTORY_POOL_SPARES_LEAN` alone is a no-op for idle capacity
of the three PC pools:** `Pool::sized` already caps `STAGING` and
`STAGING_LASTING` to two 8 MiB empty blocks each and `MAPPED`
to 128 MiB (160 MiB combined *maximum*, not an observed allocation);
`Pool::reclaim` uses `min(limit, self.most)`. Lean cannot make those
three limits smaller. The memory savings seen in the bundled
`memcut3` run must not be attributed to that switch in isolation.
The beneficial `STAGING_DROP_UPLOAD` and `SWEEP_SLOT_BUFFERS`
are already on and remain on. Section size, idle PSO eviction,
discarding allegedly unread two-sided copies, disabling the pooled
buffers, shrinking resource budgets and reducing retirement lag
are all **unjustified or unsafe** here (fences, title writes and
visual holes). No switch built or tested.

**Unverified metric mismatch:** `texture::STAGED[1]` counts the
metadata lifetime while `STAGING_DROP_UPLOAD` can drop its
`last.upload`, so `live_staging_bytes` may overstate active
upload buffers and trigger the 1 GiB `prefetch_limit` throttle
on <=32 GiB PCs. No cap-hit count or live-vs-upload bytes exist
for this PGO capture; bypassing the throttle could increase
RAM and paging. First obtain `texture::memory`,
`pool::memory`, cap-hit count and process hard-fault stacks,
then justify a change. `wpr` hard-fault trial without game
failed (no elevation, `0xc5585011`); no ETW trace captured.
The complete attribution and future controlled A/B gate are
in `findings.md`, "Native p99 / RAM ownership audit".

## Uncontrolled QUICK-to-PGO frame comparison (4/12; no performance verdict)

The QUICK 60-second capture (`native-frame60-1204-1204-2259`) gave 1,740
QPC intervals, p50/p95/p99 33.8/49.2/68.3 ms. The separately compiled
PGO capture (`native-frame60-after-pgo-1204-1204-2335`) gave 1,753
intervals, 32.8/54.2/68.8 ms. **The player confirmed starting gameplay
during the PGO window**, and its end screenshot shows the weapon wheel.
Build profiles and scenes differed, and PGO logged approximately 63 stale
LLVM profile warnings. This is **not a controlled A/B**, so neither the
1.0 ms p50 reduction nor the 5.0 ms p95 increase can be assigned to code.
No performance switch was accepted on this evidence. See
[native-frame-followup-2026-12-04.md](native-frame-followup-2026-12-04.md)
for all ten pending investigation surfaces and the acceptance gates.

## Series X 60 s camera-spin tail-spike cuts (5/12, `QUICK=1`, `RELEASE=1`, `AT=240 MEASURE=60`)

Controlled 60 s right-stick camera-spin captures (`VICTORY_CONSOLE=series-x`, 1440p/Series X, DLSS Performance, FG off) attacking frames above 50 ms:

- **Baseline (`spin60-native-1205-0014`, 1,799 QPC intervals):** p50/p95/p99/p99.9 **32.2 / 51.7 / 61.8 / 88.1 ms**, max **92.8 ms**, **`>50 ms: 114` (6.34%)**, `>100 ms: 0`. Top flight causes: `heap_textures` stalling `victory-list-*` up to 38.5 ms, `card_results_low` `WHY_MOST` drains (8x / 137.6 ms in 7 s), `sweep()` `WHY_SYNC` stalls, and `GUARDS.write()` waits (~2.9 s/5 s).
- **Texture cap + results ring (`spin60-tailfix-1205-0038`, +`VICTORY_RESULTS_RING=1`, `VICTORY_TEXTURE_FRAME_MS=4`, `VICTORY_DSTORAGE_PRIORITY=-2`, 1,776 intervals):** p50/p95/p99/max **33.6 / 47.3 / 54.3 / 63.4 ms**, **`>50 ms: 54` (3.04%)**. Note: `VICTORY_DSTORAGE_PRIORITY=-2` doubled `streaming: a request` (7.5 -> 13.4 s/5 s) and `waiting for the guards' lock` (2.9 -> 4.7 s/5 s) by priority inversion.
- **`+VICTORY_SWEEP_NO_SETTLE=1` + `VICTORY_HEAP_PASS_CLAIM=1` (`spin60-tailfix2-1205-0049`, 1,835 intervals):** p50/p95/p99/max **32.4 / 42.8 / 51.3 / 127.8 ms**, **`>50 ms: 27` (1.47%)**, `>100 ms: 1` (priority `-2` + low-RAM stall, `waiting for the guards' lock` 5.3 s/5 s).
- **Drop `-2` priority + `+VICTORY_WRITTEN_SKIP_UNGUARDED=1` (`spin60-tailfix3-1205-0107`, 1,925 intervals):** p50 improved to **30.3 ms**, max dropped to **72.9 ms** (`>100 ms: 0`), but 16 normal-priority `dstorage` workers oversubscribed CPU against list/aside threads (`p95 46.0`, `p99 53.3`, **`>50 ms: 50`**).
- **Accepted stack (`spin60-tailfix4-1205-0118`, `VICTORY_RESULTS_RING=1`, `VICTORY_TEXTURE_FRAME_MS=4`, `VICTORY_SWEEP_NO_SETTLE=1`, `VICTORY_HEAP_PASS_CLAIM=1`, `VICTORY_WRITTEN_SKIP_UNGUARDED=1`, `VICTORY_HOLES_SHARED=1`, `VICTORY_DSTORAGE_WORKERS=6`, 2,016 intervals):** p50/p95/p99/p99.9 **29.4 / 41.3 / 48.4 / 55.5 ms**, max **72.5 ms**, **`>50 ms: 15` (0.74%, -86.8%)**, `>100 ms: 0`, **0 / 203** `>50 ms` frames in `flight-20400-at-3.json`, `0 crashes`. Added to `apps/victory/play-defaults.txt`. Floor remaining (`15` frames): Series X native GPU load (~98% SM, `card` up to 28.5 ms/send) plus `victory-aside` (`8–19 ms`) and occasional OS paging (`available_ram ~0.9 GiB`).
- **Rejected `VICTORY_HEAP_INCREMENTAL=1` (`spin60-tailfix5-1205-0125`, +`HEAP_INCREMENTAL=1`, 1,863 intervals):** p50 **31.9**, p95 **42.2**, p99 **51.6**, p99.9 **122.4**, max **125.6 ms**, `>50 ms: 21`, `>100 ms: 3`, `freezes: 3`. Left off.




## claude/larp-races: the third-party fork's robustness items (5/12, code, logs and decompiler; no game run)

**Built, off, compiled and not run** (`victory_gpu::title_races`; test with `-More`; a line every 600 frames in the log):
- `VICTORY_SLOT_DEFER=1`: freed view slots go back to the title's pool after 3 frames and the submissions begun by then. [code] the title's free is a last-in-first-out push with no fence (confirmed); that it frees slots lists in flight still name is the fork's claim, not traced here. We write the host slot at once on reuse, so the fault is possible. Line: "freed view slots" (`early` expected 0).
- `VICTORY_RAIN_RANGE=1`: the rain depth map's height range is copied with its view. [code] confirmed: the prepare copies the view only; the build loads the range from the phase at recording. Line: "rain height range" (`moved` > 0 in rain says the title would have read another frame's range).
- `VICTORY_PHASE_WAIT=1`: the title waits at its render phase builder for our host pipelines (120 s at most, watchdog fed). For the cold start of docs/bug-journal.md (555 draws a frame dropped at the worst after the queue fixes). Costs loading time; warm logs show 0 draws dropped and one 1.3 s wait at 36 s. Line: "render phases waited" (`ms`, `left`).

**Rejected on paper:**
- Lock around the title's shared global view tables (two threads rewrite one table in a frame). [code] the race exists, but the fill copies each 32-byte record straight over the old one (no cleared state), and two threads run the same setter: same views, constant windows that differ in address and not in content. `a table entry without a view` appears in 2 profile logs. No picture fault to predict; a lock would stall the title's recorders.
- The fork's thread placement (bind the title to the host's better cores, drop the title's masks): this PC's 9800X3D is one die with one cache, so it binds nothing; masks wider or translated were measured flat or worse (TITLE_WIDE, RECORD_WIDE, CORE_SPLIT).
- Disk cache of decoded DirectStorage results: at most the zlib and BCPack share of the readers, about 1.9 of 3.5 s of processor time in a 5 s spinning window (model above), 0.4 to 0.5 of 0.83 cores: under 0.5 ms in a spin at 0.6 to 1.0 ms a CPU and about 0.1 ms standing, minus the reads of the larger decoded bytes, plus disk, and file cache on a PC that already pages. HELPERS_LOW showed the readers' CPU does not move the frame (spinab1). Reopen only if a `VICTORY_DSTORAGE_STATS=1` window shows decode far above this.

## Prediction to compare against, 5/12: title-announced memory in place of the watch (`VICTORY_STREAMED_FINAL`, compiled, not run)

On paper this was under the noise line; it was built on the owner's order after a comparison with a fork, so the
figures below are what a run has to be held against, not a measured result.

Built: streamed chunks only. A placed resource's physical chunks are final from placement to release; a copy that no
shader writes takes such a range whole once and then passes over it (`victory-gpu/src/finals.rs`; hooks in the loader,
facts `streamed.*` of the title folder; off, live with `VICTORY_AB`). `VICTORY_FINAL_CHECK=1` checksums what is passed
over and says `E-GPU-FINAL-MISSED-WRITE`. The stats line "final title memory" counts ranges, refreshes and MB passed
over, parts taken, checks and missed writes. That the title never writes a placed chunk is **not proven**: run the check
before believing a picture. The submission's asking still covers the ranges (not narrowed).

Not built: write-combined buffers from unlock (the lock of a buffer with no D3D resource hands out its memory and its
unlock does nothing, so "written only inside a lock" is not shown by the code; the unlock's first instructions hold a
relative branch, which the loader's hooks cannot move) and the fed graphics heap.

Numbers: the census of 2/12 (findings, "claude/mem-census"; nm-origin9, diagnostics, thread ms a frame, 1.6 to 2.4 times
the release's, one scene: the street save). Frame slope of submit-thread time 0.24 to 0.6, of list-thread time 0.02 to
0.03. A final range still goes up once, so "send" and the first copy stay.

| class (where it lives) | ask + refresh + steps + send | ceiling of what could go | frame at most |
|---|---|---|---|
| streamed chunks (page pool, the title's streaming pager) | 0.07 + 0.43 + 0.21 + 0.79 = 1.50 | ask + refresh, 0.50, even if every byte of the pool were final | 0.12 to 0.30 diagnostics; about 0.1 release |
| write-combined buffers (the 1.3 GB pool) | 0.27 + 1.33 + 0.17 + 0.35 = 2.12 | asks 0.27 and the 197 empty spans of 605; the 5.8 MB a frame it copies still move once per unlock | under 0.3 |
| graphics heap fed (R2, R3, R4) | R2 alone 6.8, R3 0.6, R4 1.1 | the largest, and already tried by another road | none |

- Predicted: streamed 0.12 to 0.30 ms of frame at the very most (about 0.1 in release); write-combined under 0.3;
  the fed heap nothing, since card copies for R2 cost +0.2 to +0.25 ms of card (`VICTORY_REPLAY_R2_PC`), the card is
  the wall, and `NATIVE_RING=2` measured 0.0.
- Run to settle it: `VICTORY_STREAMED_FINAL=1 VICTORY_FINAL_CHECK=1` once (missed writes must stay 0, picture checked),
  then `VICTORY_STREAMED_FINAL=1 VICTORY_AB=2,VICTORY_STREAMED_FINAL` for the number.


## Spin check of the fork switches (5/12, Series X, quick, AT=240 MEASURE=60, one run each, not an A/B)

- All new switches off (`larp-spin-off-1205-1317`): p50/p95/p99/max 32.5 / 48.4 / 63.9 / 180.6 ms, 2 freezes.
- `COUNTED_LOOPS`, `SELF_MUL`, `STREAMED_FINAL`, `SLOT_DEFER`, `RAIN_RANGE`, `PHASE_WAIT`, `SHADER_PATCH` on together (`larp-spin-on-1205-1323`): 36.5 / 61.1 / 83.5 / 157.7 ms, 12 freezes, 5 `E-DRAW-TEX-NO-CARD-ROOM`. All stay off; which one costs is not known.

## Host ray tracing (claude/larp-dxr)

- `VICTORY_RT_HOST=probe`: off; phase 1 of [rt-host-plan.md](rt-host-plan.md). It sizes what the title asks its builder for as host structures and builds nothing. `=build` (phase 2's check) also records host bottom-level builds that nothing reads; off, cost unmeasured. Inline `RayQuery` emission (`emit/rayquery.rs`) has no translated caller yet. No gain is claimed or predicted yet. Not run in the game.


## claude/larp-desc-tables: the title's table fill as the description of a table, and one host view a record (5/12, offline: code, decompiler, the profiles above; no game run)

What a third-party fork does: it hooks the title's two table fillers, takes the layout record, and no longer makes descriptor tables. A host view is made once per record in a staging region of the shader-visible heap, the table becomes a list of 32-bit slot numbers, and the shaders read the number and index the heap. That needs our translator and root signatures changed (every translation anew), a lifetime order for staged views, and the constants read raw.

- [model] **The hook alone removes nothing.** The layer already knows which slots a program reads (its plan), still has to read each 32-byte record, find its view and bring its resource up to date, and learns of a table on a list thread after the title's thread filled it. Predicted 0 ms.
- [model] **Naming a table by its fill instead of hashing its words** (step B of docs/design-list-translation.md): 1 to 3 ms of list CPU, 0.03 to 0.2 ms of frame at 0.03 to 0.06 ms a ms: under the 0.3 ms noise. Not built.
- **Slot lists are already in the tree** as `VICTORY_NATIVE_DRAW` with `NATIVE_CONSTANTS` and `NATIVE_KEPT` (`draw/native*.rs`, translator `set_index_tables`): tables are runs of heap indices the shaders read, one view a record kept across lists, off after the live runs of 30/11 (nk7 mean +0.13 ms, fin2 no difference, gq mean +1.1; findings). Nothing was built a second time. The fork's two further steps (raw views of the fed heap named by their bytes' place, constants read raw from the heap) are not in ours; they save list CPU only and sit on the same index read.
- [replay] **The card's price of the index read: +1.13 and +0.81 ms** (rec1203/capture-2, RTX 4070 SUPER, both arms retranslated by this build, 1,254 programs, median of 13 loops, `--compare`: 15.89 to 17.02 ms, and with the arms swapped 17.03 to 16.23). Picture identical in both arms, every loop (blake3 218f02ad8118fab4, the recorded one): the translation with index tables is exact. Method: `--retranslate b --index-tables S`, then `--shaders a --shaders-b b --index-identity S` (S a heap slot the capture leaves free; 999883 here). **Rejected:** a certain 0.8 to 1.1 ms of card, with the frame waiting for the card, against list CPU priced at 0.014 to 0.06 ms of frame a ms.
- Ported, off, not run in the game (5/12): `VICTORY_TITLE_TABLES=1` makes the index tables of `VICTORY_NATIVE_DRAW` (which it turns on) of the slots the title's fill or persistent table object names; `VICTORY_GLOBAL_TABLES=1` lets one thread at a time into the first bind of a global block. The index tables, one view a record and the constants stay ours; the fork's staged lists, raw views by byte place and persistent write counts are not ported (the words are still read: `list::thin::looked_at` needs them).
- Built, off: `VICTORY_TABLE_FILL=1`, a census of each table made afresh against the title's description (`victory_gpu/src/table_fill.rs`; hooks `victory_loader::hooks::table_fill`; places in the title folder, `table_fill.0` and `.1`). Stats line `table fill census per frame`. It describes what a path built on the title's description could take: the share of tables the fill describes (must be near all), reads the layout does not name or names as another kind (must be 0), tables without a constant buffer and the SRV/UAV/CBV share of entries, and the tables already made in their list. Not run in the game.

## 05/12: recording threads group against the memory defaults

`VICTORY_SUBRENDER_WORKERS=8`, `VICTORY_PLACEMENT=fast`, `VICTORY_TITLE_TABLES=1`, `VICTORY_GLOBAL_TABLES=1`, `VICTORY_SLOT_DEFER=1`, `VICTORY_PHASE_WAIT=1`, one pair of 100 s runs, all hooks confirmed installed: frame mean of the last 30 s 30.8 ms without, 31.5 ms with (no gain above the noise), peak working set 21.3 -> 20.2 GB, no crash, picture normal in the shot looked at. Placement binds nothing on this processor. Left off.

## CNF-Larp port: what has run live and what has not (05/12)

One scripted 100 s run each, picture looked at in a few shots only. Memory = the play defaults since da1d5d26.

| Switch | State | Next |
|---|---|---|
| `VICTORY_STREAM_PAGER` (with its mips), `PIECES`, `VIDEO_PLANES`, `CAPACITIES` | on by default: -5 ms and -2.5 GB, measured together only | long session with many releases; what each gives |
| `SUBRENDER_WORKERS`, `PLACEMENT`, `TITLE_TABLES`, `GLOBAL_TABLES`, `SLOT_DEFER`, `PHASE_WAIT` | run as one group: no gain; off | split only if the CPU becomes the wall |
| `RT_HOST` | run: builds no structure; off | cause being looked for |
| `SHADER_REPLACE` | run: black rectangles; off | find the program by excluding hashes |
| `WATER_LIGHT` | run alone: no rectangle seen; not judged under water | look at water by hand |
| `COPYBACK` | run alone: picture normal, no gain measured; refused with the pager | decide whether to drop or compose with the pager |
| `SHADER_PATCH`, `COUNTED_LOOPS`, `SELF_MUL` | not run since the port (SHADER_PATCH was in one worse group run) | group "shader exactness", picture first |
| `STREAMED_FINAL` (+`FINAL_CHECK`) | one worse group run only, never alone | run with FINAL_CHECK, then A/B |
| `RAIN_RANGE` | one worse group run only | needs rain on screen |
| `TABLE_FILL` | census, never read | read once |
| `PORT_DESCRIPTORS` | built before the port, no verdict | A/B |
| `DSTORAGE_CACHE` (+`_CHECK`) | never run | two runs: fill, then check "different 0" |
| `REFLEX_TICK`, `TITLE_SETTINGS_LIVE`, `TEXTURE_DROP` | never run | latency / tools, not frame time |
| `ANNOUNCE_CENSUS` | never run (diagnostics build) | the one diagnostic run for title writers |

Not ported: the fed heap and write-combined constant buffers, the fork's full descriptor table lists in the translator,
poolheap, readbacks, the title scratch range for ray tracing.

## STREAMED_FINAL and PORT_DESCRIPTORS, live (05/12)

One 100 s run each, with the play defaults; mean frame of the last 30 s of world.

| Run | ms |
|---|---|
| base, first | 30.3 |
| STREAMED_FINAL with FINAL_CHECK | 30.2 and 31.4 |
| STREAMED_FINAL | 32.0 |
| PORT_DESCRIPTORS | 31.9 |
| both | 31.7 |
| base, last | 32.0 |

The two bases are 1.7 ms apart, so no run differs from the base. Time of day changed between runs. Both stay off.

- STREAMED_FINAL: installs and makes ranges (about 8500 live), 0 missed writes, and passes over **0 refreshes**: it saves
  nothing as it is. The refresh is only taken in `Shadow::update` when the buffer is not in place, not written and keeps no
  stores; which of these excludes the streamed ranges is not measured. Count that before another run.
- PORT_DESCRIPTORS: installs (about 90 thousand slots told a frame, 0.8 ms taking), picture clean, no frame gain seen.

## 05/12: STREAMED_FINAL and PORT_DESCRIPTORS safety fixes and confirmation

The title's six descriptor record stores are present as local title facts and all six native hooks were installed in
`validation-port-final-logged-1205-1205-1743`. The streamer installed all three hooks. The `quick-diag` confirmation
used the saved Series X / 1440p / LOD1 / DLSS Performance / frame-generation 2x panel and explicitly enabled both
switches and `VICTORY_FINAL_CHECK=1`. The 20 s world window had **27.8 native fps median (36 ms)** from four 5 s
samples, about **4,568 draws/frame**, no completed freezes and no crash. The screenshot showed the vehicle, character,
vegetation and lighting without an obvious new hole in that frame. The panel choices were saved, but the process log
did not echo every effective setting, so this is **not** a matched performance A/B or a 60 fps claim.

- STREAMED_FINAL kept about 8,600 ranges live, with **zero** refresh parts skipped, zero parts taken and zero missed
  writes in the measured log. This cannot prove a runtime gain or exercise the checksum-on-skip path. Source fixes
  serialize placement/release with final refreshes, reject incomplete reads and re-copy an entire range when the
  checksum detects an unannounced write; the pager also invalidates final ranges on physical slot releases.
- PORT_DESCRIPTORS marked about 96,000 slots/frame with six installed stores. The fallback found **one** changed
  view record with no pending mark and remade it; its last 64 KiB write fault was in a runtime DLL and does not
  identify that slot's writer. This shows the six sites are installed but not proof that all writers are covered.
  The follow-up safeguard latches on the first such miss and then checks all pending write-watch pages every frame,
  even with the configured periodic budget at zero. The latch itself was **not** exercised in a new game run.
- Regression coverage: 3 `victory-core` finals tests, 6 GPU finals tests, 8 GPU port descriptor tests and 3 loader
  site tests. The full workspace initially reported **942 passed, 1 failed**: an existing guard wake-latency test measured
  16.83 ms against its 1.5 ms scheduler threshold; it passed immediately alone. The full workspace then **passed**
  with `--test-threads=4`, including that test and the new fail-safe tests. Clippy with and without all-features and
  `cargo xtask policy` passed again after the fail-safe change. Neither switch has a demonstrated frame gain; both
  remain opt-in.

## 05/12: current launcher FG2 / displayed p99 diagnosis, no title run

The saved player configuration is Series X, 1440p, DLSS Performance preset E,
LOD 0.75, FG 2x and Reflex off. The previous spin capture
`saved-seriesx-fg2-spin-1205-0124` used LOD 1 and Reflex boost, so its
1,798 native base intervals (p50/p95/p99 32.0/55.4/69.7 ms,
819 above 33.33 ms) **are not the current preset's performance**.
The capture reported 1 SDK-presented frame per base while FG2 was asked;
focus was not logged. A separate `victory upscaler-check --device --present`
on the RTX 4070 SUPER produced 180 SDK-presented frames in 180 base presents
without foreground focus, and **360 in 180 with focus confirmed**, status 0.
This proves FG2 works in the focused stand-in, not that the title displays
60 fps or that its generated frame intervals are regular. The SDK's frame
count has no scanout timestamps.

The previous native spin had 411 MiB minimum available RAM and 1,180 system
page-ins/s on average, but no per-frame attribution. Offline list spans were
45.4 s of **parallel thread time** over 606 frame waits (not a 75 ms serial
critical path). Measured GPU queue-kind sums can overlap and are not
equivalent to per-frame displayed GPU busy. Current audits found no safe
change of at least 0.3 ms/frame in the list worker path, or a proven new
1 GiB reclaim in texture/pool paths. The spare staging pool upper bound is
160 MiB before pressure, 80 MiB under pressure. No speculative fence,
descriptor or texture-lifetime shortcut was enabled.

`scripts/capture/report.py` now reports both base 16.67 ms misses and, when
the process confirms FG2, base 33.33 ms misses, while explicitly marking
**displayed p99 as unmeasured**. To test the player's target, a separately
authorized focused game capture at the exact saved settings needs per-frame
QPC, a display-present/scanout trace and fault/queue evidence. Until then,
do not claim p99 <=16.67 ms of displayed frames or absence of stutter.

Offline changes integrated after this audit: `streamline.rs` now accounts
for successful `slDLSSGGetState` queries made while changing FG multipliers,
because each query resets the SDK's count. `VICTORY_FG_INTERVALS=1` records
base/SDK counts, query failures and sampled foreground status on the existing
frame-rate line; it does not time DXGI scanout. `VICTORY_TEXTURE_RAM_AUDIT=1`
reports the live `UploadMem` slice count/bytes beside logical `STAGED` bytes
in the existing sweep, to avoid calling released upload slices retained RAM;
pooled slices still do not equal committed driver blocks. Both audits are off
by default and change neither the preset nor image semantics.

Validation without the title: `cargo build --profile quick --locked -p victory`
and `cargo clippy -p victory-gpu --all-targets --locked -- -D warnings`
(also `--all-features`) succeeded; the capture script's 30 Python tests and
`cargo xtask policy` succeeded. The workspace suite passed with
`--test-threads=1` (949 GPU tests plus other crates). An earlier unconstrained
run failed two scheduler-sensitive tests and a four-thread run failed one;
both failing tests passed alone, and the full serial suite passed. The new
quick executable's focused `upscaler-check` again produced 360 SDK-reported
frames from 180 base presents, code 0, clean shutdown. **No in-title capture,
displayed p99, frame-time gain or stutter improvement was measured.**

Third architecture increment (9/12): the retained native hot-path trace
puts gather at about 0.6–0.7 ms and merge at 9–10.7 ms wall time. A gather
rewrite alone would have to remove roughly half its measured cost to clear
the 0.3 ms noise threshold; no such exact candidate was identified. Instead
the opt-in landing range plan reuses exclusion unions, with separate
cardinality counters. Stage-local readiness uses exact publication identity
and a bounded local cache. The title ownership observer remains diagnostic
only; no generic copyback bytes are suppressed. See
[architecture-overhaul-2026-12-09.md](architecture-overhaul-2026-12-09.md)
for scope and validation. No live speed claim.

Fourth architecture increment (9/12): the default-off prepared front join
is wired into the actual refresh path, with bounded close-time owner indices
and reused scratch. The ownership diagnostic analyzer has candidate-only
interval correlation, no transfer attribution or GPU-only verdict. The
general copyback delta was rejected under current ownership/fetch semantics:
producer hashes and store marks are not the live exact held bytes, and the
fetch may see later submissions. A full exact GPU reference could add about
1.5 GiB of VRAM. The broader shader audit found invariant handle shapes but
no proved material savings; broad LICM remains unported. See section 12 of
the architecture plan. No measured native frametime or memory gain.

Driver qualification (9/12): targeted replay on RTX 4070 SUPER/621.24,
21 loops per arm and reverse order, confirmed that existing HOIST=8 reduces
two static handle sites in the hot lighting shader but has no material gain.
The new default-off `VICTORY_SHADER_LOOP_HANDLES=1` moves ten actual mandatory
uniform heap handle sites out of loops (six from the outer loop, four from
inner loops). Exact recorded pictures: 84/84. Target pipeline remains
0.66–0.69 ms; combined warm paired mean delta -0.002 ms. Leave off. The public
Nsight MCP schema does not expose SASS, so timing is not proof that the
driver already performs LICM. See architecture plan section 13. Replay
itself now retains separate final images, counts exact-byte loops, refuses
required shader fallback and reports admitted replacement hashes.

Landing PGO qualification (10/12): sequential same-executable control
`landing-pgo-control-1210-0121` vs combined `VICTORY_LAND_NEWER_VECTOR=1`
and `VICTORY_LAND_EQUAL_BESIDE=1` `landing-pgo-vector-equal-1210-0124`.
The equal path omitted 251 slices / 403 KB per frame, but mean merge wall
10.869 -> 10.932 ms, p99 43.4 -> 50.2 ms. Draw counts and workload differ,
so the p99 change is not a causal estimate. Neither switch is promoted.
Both captures remain fidelity-incomplete (builder and decal exclusions).
The dominant direct path still has 5300–5500 absent pages per frame; do
not replace actual fault/handler semantics with an unverified absence bit.

Upstream adaptation (10/12): allocator affinity is a bounded shared-pool
hint; map-owner drop outside BUFFERS and per-drain mip COM deduplication
retain existing owners and fences. All three switches default off, with
no measured reclaim or frametime gain. RT exact update layout checks and
overlap barriers guard the still-disabled native path. See architecture
plan for scope and validation.

## 10/12: the landing, what it reads back and who is told when (built, not run)

Census in `docs/render/06-landing.md`, 8b. Two changes, both on by default, both `VICTORY_X=0` to bisect:

- `VICTORY_LAND_EQUAL_BESIDE` (was off, and needed the mapping lease): a page of a completed fetch equal to the CPU's
  side is skipped in `land::piece_at` on the beside path. The old path read the title's page (4 KiB), zeroed two 4 KiB
  arrays and ran the conflict pass, to find that `merge` stores nothing where the card equals the held bytes. Arithmetic:
  3,748 pages a frame fetched, 1,973 with a new byte (findings 3/12), so up to 1,775 equal pages, at 1.5 to 3 us each, is
  at most 2.7 to 5.3 ms of landing-thread CPU a frame on the beside path; the earlier run with the lease required saw only
  251 slices a frame (0.4 to 0.8 ms). The part that is really on the beside path is not measured.
- `VICTORY_EARLY_CLEAN_SIGNAL`: in `relay_land` the signals and bottom-of-pipe writes standing in front of the first flight
  that is owed something (`Flight::owes_nothing`: no declared writes, no read-back, no ranges of the plan but picked ones, no
  copy of ours into title memory) are told before the merges, not after them. This is a moved fence, not removed CPU: the
  title's waiter is released by the length of the batch's merge and read-backs (4 to 13 ms of the landing line) for those
  fences only. It is not the old EARLY_SIGNAL: that told a flight that was still owed; here nothing owing is ahead of a
  fence that is told.

Rejected on paper: `VICTORY_LAND_SKIP` (leave out pieces an earlier fetch held): the argument that the earlier merge is
the same bytes the later landing would put is written in `land.rs::Had` but nobody proved the title cannot have written
the piece between the two landings in a way `LAND_NEWER` does not keep, and no number says how much it saves: left off.
Landing the pool or heap copy lazily: aliased mapped pages, no read proof (findings 3/12). A per-4 KiB compare on the card:
a new pass of ours, not built. Per-piece `Vec`s in `land_card`/`gather` (about 1,100 allocations a frame, 0.1 ms) and the
8 KiB zero-fill of `patched`/`seen` per page (about 0.4 ms): under the 0.5 ms floor.
## 10/12: every frame over 33 ms of the capture floor-ctl2 (read from the capture, built, not run)

Capture `floor-ctl2-1210-1210-1802` (outside the repo; one run, the window 107 to 137 s after the log began, 1,172
PresentMon rows, 1,173 QPC frame intervals; frame p50 25.0, p95 33.0, p99 37.6, max 113.3 ms). Method: every row of
`presentmon-v2.csv` over 33 ms read with its FrameTime, CPUBusy, GPUBusy, GPUWait and GPUTime; the one-second lines of
`game.log` (the log is UTC, PresentMon's CPUStartDateTime is six hours behind) with the "flight pole" of each second;
`paging.csv` and `memory-series.csv`; the four flight dumps; the second capture `floor-null-1210-1210-1806`.

What the window is: the card is the wall. A frame under 33 ms has GPUBusy 23.0 ms (p50) and GPUWait 1.4 ms; the PC is
at 40 fps with nothing waiting. The tail is not more card work: the 59 frames over 33 ms (5.0 % of the 1,172) have GPUBusy
24.0 ms (p50), the same card work, and GPUWait 8.1 ms (p50) against 1.4 for the others. So the gap from p50 to p99 is the
card standing idle inside a frame, or the frame's Present arriving after the card's work was over, and never a frame with
more to draw.

| Cause | Frames over 33 ms | Share of the 59 | Evidence |
|---|---|---|---|
| The card idle inside the frame: GPUWait 4 to 22.6 ms, the frame's GPUTime (busy plus wait) within 3 ms of its FrameTime | 27 | 45.8 % | `presentmon-v2.csv` rows 0, 29, 70, 150, 156, 160, 197, 325, 370, 371, 411, 480, 496 (43.2 ms, GPUWait 22.6), 557, 859, 877, 887, 892, 999, 1004, 1031, 1042, 1061, 1138, 1140, 1156, 1165. The stats line of each second puts the idle between submissions at 1.3 to 5.2 ms a frame and the longest gap at 9.4 to 14.5 ms, the size of these waits; of the idle, "sent by another path" is 1.0 to 3.7 ms (our own sends and fetches, which have no hand-over time to split) and "the title had not called yet" 0 to 1.4 ms. Per second, the number of frames over 33 ms follows "card ms a frame" (r 0.61) and "our sends" (r 0.47), not the translation or the landing (r 0.01 to 0.26). |
| The frame's Present late: GPUTime more than 3 ms short of FrameTime | 32 | 54.2 % | rows 99, 111, 130, 209, 260, 277 (40.3), 304, 497, 531, 545, 618 (47.4, GPUTime 34.0), 620, 690, 701, 735 (44.1), 768, 802, 854, 860 (42.7), 889 (42.7), 898 (40.3), 907, 955, 958, 968, 1034 (43.8), 1050, 1118, 1127, 1141, 1143, 1151. Seven of the eight rows over 40 ms are here. With the present behind (`VICTORY_PRESENT_BEHIND`) the Present is called by `victory-send`; the pole of these seconds names no wait of the line (the presenting thread "did not wait in a named span" or waited 0.0 ms), so the late call is the send thread's own queue (a job in front of the Present, or the call itself), not a lock the line stood at. Not told apart any further: no ring of the window exists (see below). |
| One stall of the driver | 1 (113.3 ms, the QPC frame at 21:04:16.74, the first of the window, before PresentMon's first row) | not in the 59 | the pole of that second: the line waited 88.1 ms in "submit: waiting for the heaps' records"; `victory-send` 99.7 ms with 93.1 ms in `ExecuteCommandLists`; the title's own thread 85.0 ms in its `ExecuteCommandLists`. A submission that stands 93 ms in the call is the driver or the depth of the queue, not work of ours. No dump was written (below). |

Named waits of the line in the poles of the 30 seconds that follow (the slowest frame of each, 29.7 to 48.7 ms): "submit:
the submission lock" 10.9, 11.8 and 15.5 ms at 21:04:33, :36 and :46 (the frames of 48.7, 45.0 and 39.7 ms: three of the
six slowest seconds; who held the lock the release log does not say, `LOCK_HELD` is printed only by diagnostics builds);
"landing: spread over threads" 4.2 to 11.7 ms on the relay in 9 seconds; "work spread over threads" up to 12.9 ms on the
line in 4; a list's translation 9.5 ms (:20) and 9.8 and 9.3 ms on two threads at once (:37). The slow driver calls the
perf-drop line of 21:04:30 lists: CreateHeap of 64 MB 16.1 ms on `victory-send` (the Card pool's block, made where the
pool had none empty; it ended at about 21:04:29.2, the instant of row 496, 43.2 ms, GPUWait 22.6) and two `Present` calls
of 16.6 and 20.3 ms, which were the deliberate hold of `VICTORY_PRESENT_DEADLINE`, as below.

Ruled out for this window, with the figure:

| Suspect | Why not |
|---|---|
| Paging | system pages read in per second against frames over 33 ms in the same second: r -0.14 over 27 seconds. The seconds of 5,146, 5,057 and 7,703 pages a second have 2, 3 and 3 slow frames (the mean is 2.2). Available memory 7.1 to 7.9 GiB, commit 40.1 of 47.9 GiB. |
| The once-a-second sweep | the share of frames over 33 ms by the phase of the second (100 ms bins from the stats line): 0.9 to 8.0 %, no bin that stands out; the sweep is on its own thread. |
| The memory pressure of the load | the freezes of 61, 63, 69 and 72 s (409, 578, 367, 466 ms) have `ram_free` 0.5 to 0.8 GiB and thread time in `heap views: make_twinned (a descriptor made)` (one "a slot made" of 358.6 ms in the severe-drop dump, with all six translating threads and the line standing behind it) and in the disk's streaming requests; they are before the window (107 s on) and are the load's, not the p99's. |
| The A/B harness (the second capture) | `floor-null-1210-1210-1806` has eleven of its twelve frames over 100 ms at 15:08:56.96, 09:02.96, ... 09:56.96 (UTC minus six), every 6.000 s to the 100 microseconds: the end of each phase with `VICTORY_NULL_DRAWS` on, where the next phase draws again (its first frame translates 8,000 draws anew). The flip of the harness, not a cause in the product. Those frames have GPUBusy 3 ms and GPUWait 100 to 173 ms. |

What was fixed: nothing that changes what the title or the card does, because no cause above could be proved to a line
of code with what the capture holds. The capture had no ring of the window at all: the three freeze dumps went to the
boot and the load (21:02:41, 21:02:44, 21:03:13: the first three of a run), the one severe-drop dump to the load's
window (p95 over 100 ms at 21:03:30), and the 113 ms frame and the seconds with the submission lock had none. The p99
cannot be explained further than the table until a ring exists for them. What is changed, all of it ON by default,
none of it moving a byte or a call of the title or the card:

| File | Change | Switch |
|---|---|---|
| `crates/victory-gpu/src/freeze.rs` (the watchdog, `watch`) | the freezes of the world have three flight dumps of their own, apart from those of the boot and the load | `VICTORY_FREEZE_DUMP_WORLD=0` for the old single quota of three |
| `crates/victory-gpu/src/frames.rs` (`hitch_flight`) | with `VICTORY_FLIGHT_ON_SEVERE_DROP` (on in `play-defaults.txt`): a world window whose slowest frame took 100 ms or more, though its p95 did not, writes a dump; at most three a run, 20 s apart | `VICTORY_FLIGHT_ON_HITCH=0` |
| `crates/victory-gpu/src/flight.rs` (the pole's thread) | the pole line of each second adds the driver calls of 5 ms or more that ended in it (3 at most, from the ring `freeze::call` keeps), so a second whose pole says "did not wait in a named span" can be told from a call that stood in the driver | none (log text) |
| `crates/victory-gpu/src/host/send_thread.rs` (`queue_present`), `host/present.rs` | the clock of `freeze::call("Present ...")` starts after `frame::hold_present`: the hold to the tick is ours and up to a frame long on purpose, and listed as a slow driver call it was in the freeze lines ("Present (the send thread) 20.3 ms", "364.6 ms" in the 367 ms freeze at 69 s) and hid the real ones | none (the same calls in the same order) |

Verified: `cargo check` of `victory-gpu` with and without `--features ab` and `cargo clippy --lib -D warnings` with
`--features ab`, quick profile. Nothing was run in the title. For the causes found and not fixed, what the next run has
to show and what a change of the code needs:

- The card idle inside the frame and the Present called late (59 of 59 frames over 33 ms): needs a window ring.
  Capture with the default switches (the dumps above are on) and read the hitch dump and the pole lines with their driver
  calls; the first question is what stands in front of the `Present` job in the send thread's queue in the frames of
  the second class, and which submission the idle gaps of "sent by another path" are (a note of the hand-over for
  `K_SENDS` in `flight.rs` `idle_why` would split the 1.0 to 3.7 ms a frame it cannot name today).
- The submission lock (10.9 to 15.5 ms, three seconds in thirty): the holder is not in a release log. A diagnostics
  build prints `LOCK_HELD` (`host/late_line.rs`); one run of it names the holder before any change to
  `VICTORY_SETTLE_UNLOCKED` (off; noise in lock1-1127-1716, when the lock was held 33.7 ms a frame, all of it in
  submissions).
- The 93 ms `ExecuteCommandLists` of the send thread and the 16 ms `CreateHeap` of the Card pool: the heap is made by
  the caller when the pool of 64 MB blocks has none empty, with the pool's lock held (`pool/mod.rs` `placed_buffer`);
  `VICTORY_BLOCKS_AHEAD=2` keeps two ahead, and a burst past them makes one on the send thread. More blocks ahead is
  commit the PC does not have (see Memory above): not changed without a count of how often it happens, which the new
  pole line gives.
## claude/ring-looks (10/12): no second look at records of ring tables (`VICTORY_THIN_RING_LOOKS`, built, not run)

Offline: the code, the title's table filler and flush through the decompiler (notes outside the tree, section 15 of their index), the stats lines of a 10/12 log. No game run, no replay (the replay does not run the ring). Off by default; read once a chunk, live with `VICTORY_AB`.

**What it does.** A record `looked_at` reads inside the table ring (`victory_core::r2gap`) is not stored in `Inner.looked` and not read again at the submission. Each chunk takes the 16 lap counts of the ring before its first read (`r2gap::lap`, bumped when a slab is entered again, before a byte of it is given out); a recording keeps the first lap of each slab it read from; at the submission a slab whose lap moved has the recording translated anew, as a changed record does. Records outside the ring keep the old path. The stats line says how many observations were skipped and kept and how many recordings the lap check redid.

**Proof, step by step.** (1) A table is made once, at a fresh address: the flush allocates (`0x142484aa0`) and calls the filler (`0x144d9efc0`) in the same run of instructions, only when the cached table pointer is null; the filler never edits a table afterwards; the other graphics caller (`0x14248c2a0`, the allocation at +0x160 and the filler at +0x173) and the compute one (`0x14248c6b0`) are the same shape [title, fast-decomp]. (2) The words that name a table are written after the filler returned (same title thread, program order), and reach the list thread through the chunk hand-over under a lock, so a list thread cannot read a ring table mid-fill. (3) The ring is the only writer of the gap's memory: the chunk records of the gap are marked taken (`r2gap::trimmed`), so the title's constant, node and view allocations never land there, and the entries the filler copies from live in the title's per-thread entry array, not in the table. A table is a snapshot: remaking a constant entry afterwards changes the entry, never the table. (4) A slab is given out again only in `take`, after `ready`: three presents after it was left and every submission begun by then finished (`host::FINISHED`, set at landing, after the line settled the recordings, and a recording is `done` only when verified), so every list that read a slab was verified before the slab can be entered. (5) Hence a ring record cannot differ at the submission, and the lap check is the exact condition under which it could. Table memory that fell to the title's allocator (`FELL`, `PASSED`) lies outside the gap and is not skipped.

**Where the proof leans, written down.** (a) On the ring's own rule (4), which this does not weaken: it adds a check where there was none for a slab entered again after a read (a table cached across lists would be seen). It is blind to a slab entered again before the first read of a stale table pointer, which the old look also missed unless the words differed. (b) On the claim "never edited" for ring tables, from the title's code; the writer census (`VICTORY_ANNOUNCE_CENSUS`) was never run, so the 79 lists a second that THIN_VERIFY found changed on 1/12 (before the ring existed, 3/12) are not attributed: if some came from ring tables, this switch would hide them. The first run must read "translated anew" against the same executable with the switch off (0.33 to 0.35 recordings a frame of 207 to 217, floor-ctl 10/12) and look at the picture for plants, hair and meshes missing for a frame. (c) `looked_at` is also called for handles in the title's persistent heaps; those are outside the ring and are kept.

**Prediction.** About 60,000 observations a frame (3 words of each slot a draw reads, native-mem notes), nearly all in `State::tables`, whose tables are in the ring. Each costs a probe of the 4096-entry map (a 64 KB array a thread, L2), a 24-byte push, the move at the chunk's end and the read at the submission (4.9 ns a record in a table another core wrote, 58 ns a table; cold more): 15 to 25 ns, so 0.9 to 1.5 ms of list CPU a frame and 0.5 to 1 MB of storage turnover. At the slopes of the design note (0.03 to 0.06 ms of frame a ms of list CPU) that is 0.03 to 0.09 ms of frame: below the 0.3 ms noise of one in-run A/B, so it is read on the list CPU of the stats line, not the frame. Translated-anew recordings: the proof says none of them is a ring record, so no gain there (0.35 a frame, about 0.4 ms each if all went); the lap check can only add some. Not worth a game run of its own: ride on the next run that has the ring on and read "descriptor observations of ring tables".

## claude/summary-once (10/12): `Summary::of` holds each copy and staging once (no switch, built, not run)

Offline, from the code. Exactly equivalent: what `visit`, `visit_list`, the front fold and the reads give is the same, in the same order.

**What changed.** A list's summary used to clone the `Arc` of each distinct host copy twice (the front's shadows and the span plan) and of each staging twice (the front's textures and a `Read::Texture`). Now the front owns both. A span names a copy refreshed by a step of the list's own by its place among the front's shadows (`summary::Owner::Front`, checked against the front's key when made; a copy met only through a set's members, or one the front does not hold, keeps an owned `Arc`). A read of a texture is the staging's address and bytes (`Staging::memory`, fixed fields of the staging, no `Arc`); `host.rs` `ReadOf::Texture` takes the same two numbers. `SpanPlan::visit`/`visit_list` take the summary's front; the shared plan's `visit_list` borrows instead of cloning.

**Prediction.** Per list the saved clones are the distinct explicitly refreshed copies plus the textures, each one locked increment at the close and one decrement when the summary drops. With about 228 lists a frame and (a guess: no counter exists for it) 40 copies and 10 textures a list, that is 11,000 increments and as many decrements a frame, on counts other threads write: 20 to 80 ns each when contended, 0.4 to 1.8 ms of CPU a frame, 0.01 to 0.1 ms of frame at the slopes of the design note. Below the noise of an A/B: no run of its own. First number to look at is `Summary::of` in the next profile.

## claude/typed-view-slack (10/12): typed buffer views reach 4 KiB past their last element (`VICTORY_TYPED_VIEW_SLACK`, on by default, built, not run)

Port of `e9ff69c1` of the sibling tree (GPL-3.0-or-later, as ours): the console does not stop a typed buffer access at the view's last element. The fog's ray-tile pass appends 80 x 46 blocks to a two-class list of 80 x 45 entries a class (one R32 view of 7200 elements); when every block is one class (open sky) 80 entries land past the view, the host dropped the writes and read zeros, and the blocks kept the fog and clouds of two frames before: squares in the sky while the camera turns.

Ours did not do it: `buffer_srv` and `buffer_uav` (`descriptor/host.rs`) made the view of exactly the title's count, and `buffer_view_ok` refuses a view past the host copy (the sibling clamps instead; kept ours). Now a typed view (no structure stride, not raw, not the raw window of a structured one) gets `4096 / element` more elements, after its first element is placed in the host copy, never past the copy's width (`with_slack`; the host copy of a view with bytes of its own is exact, so it gets none) and never fewer than the title's count. A UAV's extra bytes are written in place of the host copy's neighbouring bytes, as the console does. Raw and structured views are as before (the sibling's change also took them; the picture fault is typed, so this stays narrower).

Not exercised: the replay builds its own view heaps from the capture (docs/replay.md) and does not go through `buffer_srv` / `buffer_uav`, so it could not exercise this (a diagnostics exe exists under the shared target dir and no game was running, but that does not change it), and no game was run. Unit test `typed_views_reach_past_their_last_element_within_their_copy`. Cost: none measurable (one add and compare a view made). First check in a run: fog and clouds while turning in open sky, `VICTORY_TYPED_VIEW_SLACK=0` for the comparison.

## claude/shader-card: what the translated programs cost on the card (10/12, replay only, no game run)

Method: `victory replay <capture> --retranslate <folder>` with `VICTORY_HOST_MAX_WAVE=32 VICTORY_HOST_RDNA=0`, then `--compare --shaders <a> --shaders-b <b> --buffers vram --only-buffers "name=bytes a submission sends up"`, 13 loops, both orders, the same executable (quick-diag with diagnostics), both arms translated by that build, no other game running. Every arm drew the recorded picture, byte for byte, in every loop. A single `--timing detailed` run moves by up to 0.5 ms between runs on the same shaders (the plain dispatches read 4.6 and 5.0), so only the turn-by-turn compare is used to judge a change.

Where the card's time is, capture-2 of rec1203 (card 15.5 to 16.0 ms, by `--timing detailed`, roles in words): plain dispatches 4.6 to 5.0 (1,347), indirect dispatches 3.2 (1,061), indirect mesh draws 2.6 to 2.9 (2,511), draws 1.7 to 2.0 (778), card-to-card texture copies 0.75, indirect draws 0.53, barriers 0.42, our argument clamps 0.39, our compare passes 0.28. The costliest programs:

| rank | role | commands | ms |
|---|---|---|---|
| 1 | lighting compute, 8x4 groups, no barrier | 1 | 0.70 |
| 2 | large compute, 64 threads, shared memory and two barriers | 1 | 0.42 |
| 3 | our argument clamp pass | 108 | 0.39 |
| 4 | mesh and pixel pair of the main scene geometry | 161 | 0.32 to 0.38 |
| 5 | second mesh and pixel pair | 94 | 0.28 |
| 6 | our card compare pass | 552 | 0.28 |
| 7 | unnamed one-command pass | 1 | 0.19 to 0.27 |
| 8 | mesh and pixel pair | 196 | 0.22 |
| 9 | mesh and pixel pair | 20 | 0.16 to 0.23 |
| 10 | 8x4 compute, no barrier | 1 | 0.21 |
| 11 | wave64 compute with shared memory, 123 barriers | 2 | 0.19 |
| 12 | vertex and pixel pair | 1 | 0.19 |

The top 20 hold about 5 of 15.5 ms; the rest is a long tail. All 145 mesh programs of the frame have 128 threads.

**Kept: `VICTORY_MESH_WAVE32` (on, `=0` off; part of the translation and the shader cache key while off).** A mesh program of 128 threads is four waves of 32 on this card; where its threads never meet it is now one wave that takes the threads 32 at a time, with `SetMeshOutputCounts`, the group's thread number and the pure set-up before the loop. Idea, fold and test fixture from a sibling project's pull request 5449 (GPL-3.0-or-later, ported with the identity of `v_mbcnt` left out: our lowering of it makes no wave operation). 138 programs change (of the 145 mesh programs, those that translate here and whose threads never meet). Card, capture-2 (final build, PSV0 and module agreeing): 15.67 -> 15.02 (-0.65), swapped 15.12 -> 15.48 (+0.36 for the old form); an earlier build: 15.97 -> 15.43 and 15.44 -> 15.90; capture-3 of rec1202: 18.27 -> 17.66 (-0.62) and 17.81 -> 18.27 (+0.45). Indirect mesh draws 2.88 -> 2.61 ms in the one detailed pair. Picture bytes equal in 13/13 loops of every arm. Exactness: the program's threads are independent, so running them in groups of 32 one after another is a legal order of the same program: no store but the mesh outputs (each thread writes the rows its own number names), no shared memory, no barrier, no quad operation, no wave operation but the first-lane read (which reads the first lane of the 32 of its own pass, as it read the first lane of its own wave of 32 before), one return (an early return beside a first-lane read could let a thread start its next pass before the others leave this one: refused), the group's size counts declared once with constants in the entry block, and everything made from the thread number is made from `lane + 32 * pass`. The host reads a translation's group size only for compute dispatches given in threads (`draw.rs`), never for mesh programs, and the mesh group's id stride comes from the console program, so the fold changes nothing it reads; the container's PSV0 and the module both say 32 (a first form that kept 128 in PSV0 failed the DXIL validator in the unit test and was fixed; the numbers above are of the fixed build, and a run of the first form measured the same). Rule in `docs/render/08` section 6.

**Rejected, replay, same method:**
- Native float split for the normalized-format divide (sibling pull request 5515, `norm_quotient` as `fma(a, hi, a * lo)`, every code of every width 2 to 16 correctly rounded fused and unfused: tested here too): 347 programs change, exact, card -0.18 and +0.01 in two orders: nothing the noise does not hold. Taken out again; the integer form stays.
- `VICTORY_SHADER_EXACT=1` (existing, off: the exact bitfield and raw-read merging passes): 1,166 programs change, card +0.02 and +0.39 (the arm with the pass slower both times): worse or nothing; stays off. The dump of the second-costliest compute shows runs of 8 one-dword reads of consecutive constants that the pass would join; the driver joins them already.
- The same fold for compute programs of 64 to 128 threads in a line with no shared memory, barrier, wave or quad operation (53 of the frame's programs, `VICTORY_COMPUTE_WAVE32` while it existed): card -0.17 and +0.53 (worse when it was the arm). Taken out: a latency-bound compute program gains nothing from one wave doing two passes in sequence where two waves overlapped them; the mesh gain is read as coming from the launch (one wave a group, not four), not from instructions; no per-wave counter was taken to prove it.
- Sibling pull request 5516 (`v_bfe_*` and `s_bfe_*` as the native extract): our `EXACT` pass already turns the constant-field forms into the native instruction, and that pass changed nothing on the card (above). Not built. Pull request 5517 (a 16-bit read's second load removed where the byte offset is proved not to end in 3) needs a residue proof in the bitcode (209 lines) for a load shape the frame's top programs do not show; not built. 5017 (compile time) and 5513 (host side) are not card time of ours.
- The multiply guard stays the one inflating class (about a quarter of the lighting compute's instructions, 906 selects and 850 compares in it); no exact cheaper form was found again, see claude/xlate-lanes above.

**What is left.** The card's time in this frame is the launch and drain of 6,000 small commands (about 1 us each on the mesh draws, 2.5 us on the small computes), not the instruction count: every cut of instructions measured here (the quotient, raw-read merging) came out inside the noise of 0.2 ms, and the one change that moved the card removed three of four waves a mesh group launched. The biggest remaining cost is the plain and indirect compute dispatches (7.8 ms of 15.5), whose programs are one-wave groups of 32 on a few hundred groups (the lighting compute) or two waves that exchange through shared memory and barriers (the 64-thread ones). A cut there has to change the shape of the launch (fewer, larger dispatches by merging the title's consecutive small dispatches that no barrier separates; or a persistent loop that runs several of the title's groups in one) and not the code inside.
## Announcement-fed graphics heap (10/12, built, not run in the game)

Ported in shape from a sibling tree's heap feed (its commits 1e7e961, 25f2139, a7afc49, 9c93ca4, 3c55417, 90f191f): the
title's own functions are hooked (`heap_events.rs`, seventeen, all or none, every place and offset a title fact `heapfeed.*`,
each confirmed in this image with the decompiler) and tell `heapfeed.rs` which ranges of the graphics heap are final.
`VICTORY_HEAP_FEED`, on unless `0`; description in docs/render/04-memory-copies.md 4.4.

What was built is the smaller half: the kernel's write-watch answer for the fed regions (frame heaps 1, 2, 3, 5, the gpupool
region, the transient pool) is replaced by the statements' bits once a region has been audited against the kernel for 240
rounds with at most max(8, 2 %) pages unnamed; an audit frame in 16 keeps checking and a bad window sends the region back to
the old path. Frame heap 4, everything outside the regions and the readbacks are untouched.

Not delivered: the card-side saving of the sibling (no compare or hash passes for ranges only the card writes, merge at
landing, readback classification). Predicted gain here is the kernel asks over the fed regions only (part of the 2.8 ms a
frame the watch costs the submit thread); no number for it exists, and the thresholds are guesses. Known doubts: the view-finish
store also bumps two instance counters in frame heap 1 that no statement names, so the audit may keep those regions old;
`heapfeed.view.items_most` is 42 by the layout (the sibling's 23 not reproduced); a hook's thread claims were not traced.
Next step is one run with `VICTORY_HEAP_FEED_PROBE=1` to read the "heap feed" line (pages found against named), then
promotion on real counts.
## Lazy landing through aliased views (10/12, built, not run: `VICTORY_LAZY_LANDING_ALIASED`, off)

- **What:** pieces of copies in the card's memory whose title pages are shown at several addresses (the page pool, the big heap copies; 585 to 604 of 616 pieces a frame land "through the title's" view, 22 MB, 5,650 to 5,800 pages) stay on the card, every view of their pages no-access (guarded blocks: no-access, then read-only again on landing), until a CPU touch of any view lands them. Code `lazy/aliased.rs`, the account in 06 ("Lazy landing through aliased views") and 04 (invariants 4, 5).
- **Prediction (arithmetic, not a measure):** at most 22 MB a frame not fetched over the bus, about 30 ms of landing CPU over 4 threads (34 to 35 ms in the census), up to 9 ms earlier fences. That is the bound for all 585 to 604 pieces; the ones that qualify are those in at most 64 views per page with every block and view guarded alike, and the log line `left on the card through aliased views per frame` says how many (if most of the pool's pages have more than 64 views the share is small). With `VICTORY_LAND_ONLY_READ` (on in the launchers) a piece the CPU reads is fetched as before from then on, so the saving is the pieces nobody reads (0 faults in the 32 to 35 MB a frame of private pieces).
- **Verdict:** none yet. Off by default because two things cannot be closed from the code: kernel-mode reads of title memory (a failed call instead of a fault, as for private pieces) and the assumption that all views of a piece are guarded or open alike when it is compared. For one capture, `VICTORY_LAZY_LANDING_ALIASED=1`, then read `left on the card through aliased views per frame`, the fault counts and the WARN list.
- **Checked offline:** constructed two- and three-view sections (a read through the other view lands and reopens all views; a change of mapping over any view lands; a section-window write lands first and keeps pieces off; a guarded piece comes back guarded; opening a guard lands; a view with another protection is refused; one of two pieces with `LAND_ONLY_READ`), in `lazy/tests.rs`.
- **Also found:** `what_is_left_on_the_card_counts_as_written` fails in the `quick` profile alone (private pieces; `touch`'s `fetch_or(0)` is probably folded away when optimised) and passes in `dev`; this change does not touch it. `cargo clippy --all-targets` with `--features ab` alone does not build the test target (`TablePlan::new` is `cfg(diagnostics)`); with `ab,diagnostics` it does.

## 10/12: player session, four open faults (log only)

Source: the private copy of the 23:02–23:51 player log, with DLSS and frame generation on. Each record below counts one
`E-GPU-PERF-DROP` line; `windows` is the sum of the five-second windows folded into those records, not a count of bad
frames. p95 is the worst five-second p95 in that group, not a whole-session percentile. No new measurements on the screen.

| Log label | Records / windows | Worst p95 / max |
|---|---:|---:|
| Translating a list's calls | 70 / 399 | 55.8 / 116.4 ms |
| Paging | 49 / 126 | 64.5 / 1817.1 ms |
| Pipeline | 6 / 6 | 54.5 / 300.1 ms |

- **Translation:** At 200 and 210 s, p95 was 40.2 and 35.8 ms. Translation had 9,194 and 12,591 ms summed across
  threads, but the longest single translation spans were 4 and 2 ms. Slow lists took 38.8 and 26.2 ms end to end;
  system disk page reads were 28,655 and 12,924, and no pipeline wait was reported. The label picks the largest
  aggregate phase after checking pipeline and paging thresholds. Neither that label nor the list duration connects
  a particular translate span to a late present. In the separate `floor-ctl2` capture above, per-second correlations
  with translation or landing were only 0.01 to 0.26; 32 of 59 frames over 33 ms had a late Present. That is not a
  control for this session. No translation cut is supported without a matched frame/flight trace.
- **Paging:** In the worst-p95 window of the folded run from 44 s, the system read 88,702 pages from disk, the process
  had 2,256 hard faults, and the machine had 0.9 GiB RAM free and 8.0 GiB commit headroom. A 323 ms freeze nearby reported 0.5 GiB free; this was physical pressure,
  not commit exhaustion. The log does not attribute the faulted pages. The memory ledger above measured only 128 MiB
  idle in the mapped pool and found the stream pager's roughly 2 GiB was the title's, not a free layer cache. Shrinking
  spare heaps can put creation back on the frame. No safe resident-memory cut is supported without an owner census.
- **Pipeline:** At 1307 s one pipeline accounted for four waits totaling 1,059 ms, not one 1,059 ms frame. Creation
  took 288 ms on a worker; the freeze watchdog reported 307 ms. All 12 keys named across the six records were already
  on the early list; ten were in a worker when first needed and two had not reached a worker. The expensive key had
  translated shaders and was not marked slow. Each logged prefix matched one full key in the post-run early list.
  Seven matched the pre-run heavy-candidate list, including the 288 ms compile. Candidate membership is not evidence
  of a stored host PSO or a successful load. The exact host cache name, load/miss/bypass result and creation queue time
  distinguish cache coverage from scheduling. Adding an early entry again, or dropping draws while it compiles, does
  not fix the observed wait.
- **Frame generation:** The size warning reports 2560×1440 output and scene with a 3840×2160 interface. The SDK logged
  11 out-of-order presents and four sync-present mutex failures; the layer logged 25 direct camera-miss warnings.
  These are three separate observations, not a causal chain. The tree already has `VICTORY_FRAME_GEN_UI` for scaling
  the interface before tagging (render note 09). The panel saved during the session had screen-size interface enabled,
  but that is not a receipt of this process's effective setting or of a scaled texture on the warning frame.
  Earlier ordering probes in `findings.md` did not identify the SDK's internal presents.
  Verify the effective UI setting and copy/tag status, camera provenance and present identity on the same frames
  before changing tag validation or pacing.

No same-executable off/on result exists for any of the four. Do not promote these log numbers to the README table.


## 13-14/12: Ray tracing bottlenecks, VRAM/hole/pool-lazy fixes, PR #6 and PR #7

All captures on RTX 4070 SUPER (12 GB VRAM) + Ryzen 7 9800X3D + 32 GB RAM, Series X, 1440p, DLSS Performance, FG off (`VICTORY_FRAMEGEN=0`), 16.667 ms tick.

### Promoted to `play-defaults.txt` / runtime defaults
- **`VICTORY_SCRATCH_BAR_VRAM_TRIM` (on by default, `host/memory_pools.rs`, `host/retire_queue.rs`):** reclaims untouched VRAM-backed scratch chunks at >=85% DXGI VRAM budget and stops recaching above 100%. Eliminated 1,771 `Exceeded VRAM budget` WARNs; VRAM dropped from >11.45 GB to 8.7–9.5 GB.
- **`VICTORY_BVH_SIZE_PREFIX=1` (`Play-VIctory.cmd` when `VICTORY_BVH_BUILDER=1`):** scoped same-queue BVH compacted-size sync instead of global `LANE.drain()`. World freezes dropped from 5 to 0–1.
- **`E-GPU-MIPS-PREMISE` fix (`mips.rs`):** complete resident predecessor (`r.shown_whole == true`) logs once at `INFO` instead of 20 WARNs.
- **RT by-address memory (`memory.rs`):** `pieces::holds` recognized in `process_fault_pages()`; `VICTORY_REFRESH_SET=1` re-enabled under `VICTORY_BVH_ONE_ARENA=1`; `D3D12_RESIDENCY_PRIORITY_HIGH` capped under 85% VRAM budget.
- **`VICTORY_KNOWN_HOLES_ALL=1` (`watch/holes.rs`, `watch/protecting.rs`, `capacities.rs`, `xmem.rs`):** tracks all uncommitted `MEM_RESERVE|MEM_FREE` blocks in `g.held` with allocation notifications. `rt-native-holes-1213-2056` vs `rt-native-diag2-1213-2034` (`quick-diag`): hole `VirtualQuery` 14,803 -> 0/frame (`11.90 -> 0.00 ms` CPU), `victory-submit` refreshes `9.3 -> 3.2 ms`, 0 placeholder violations, `p50 35.3 -> 33.0 ms`, `p95 43.5 -> 39.9 ms`, `max 76.6 -> 55.4 ms`.
- **`VICTORY_LAZY_POOL_RESERVED=1` (`lazy/aliased.rs`, `lazy.rs`, `inplace.rs`, `xmem.rs`):** leaves uncommitted `SEC_RESERVE` alias-pool pieces (`MEM_MAPPED | MEM_RESERVE`) on the card without `VirtualProtect`; if `xmem::touched` ever commits a page, it commits `PAGE_NOACCESS` and calls `lazy_pool_committed_range` before resuming. `rt-native-pool-active-1213-2315` vs `rt-native-pool-pr6-1213-2303` (`quick-diag`, daytime): GPU->CPU readbacks **29.2 -> 14.8 MB/frame** (-49%), `merging what was fetched` **6.73 -> 2.15 ms** (-68%), `which pieces to fetch` **2.20 -> 1.47 ms**, relay fetch waits **2.4 -> 1.6 ms**, `0.00` faults, clean image, `p50 35.7 -> 34.8 ms`, `p95 46.4 -> 44.0 ms` (-2.4 ms), `p99 53.7 -> 52.1 ms`.
- **PR #6 (`VICTORY_REFRESH_MASK_RUNS=1`, `VICTORY_LAND_COMPACT_ORDER=1`, `shadow/stale.rs`, `land.rs`):** exact CPU planner cuts; 65,536-mask and landing-order tests passed, clippy clean.

### Measured and kept off by default
- **PR #7 (`VICTORY_RELAY_SUBPAGE=1`, `host/subpage.rs`, `host/relay.rs`, `shadow/land_pieces.rs`):** integrated cleanly and fixed the Windows WARP test COM pointer bug (`Some(results.clone())` instead of `transmute_copy(&Some(&results))`) plus added `subpage::log` in `host/meter_window.rs`; all 6 FXC/WARP tests pass. **Live verdict (`rt-native-pr7-active-1213-2319`, `quick-diag`):** NO-GO for default — requires `VICTORY_RELAY_COPY=0` (relay fetch waits jumped `1.6 -> 15.3 ms`), and the byte audit immediately latched `omission vetoed: true` (`0.00 MiB avoided`), regressing `p50 34.8 -> 44.7 ms` and `p95 44.0 -> 54.9 ms`. Kept opt-in (off).
- **`VICTORY_RT_HOST=1` (DXR 1.1):** `rt-host-diag-1213-2122` (`ROOT_CBV=0`, `p50 39.0 ms, p95 44.7 ms`, 75.6 MB/frame readbacks, 8 compaction refusals, speckles) and `rt-host-rootcbv-diag-1213-2154` (tested `ROOT_CBV=1` on RT replacements, `p50 39.3 ms, p95 50.0 ms`, reverted) remain ~6 ms slower than RT Native despite lower VRAM (7.7 GB) and lower compute-queue time (1.46 vs 7.32 ms).
- **Final PGO `LIVE_LADDER` verification (`rt-native-v3-pgo-warm-1213-2348`, `sha256=65638dd13178b10e...`, daytime moving camera, FG off, RT Native on):** `p50 35.3 ms` (30.9 ms in steady window), `p95 50.8 ms` (43.4 ms steady), `p99 68.2 ms`, `max 273.6 ms` (0 freezes in 30s window; 2 world-entry BVH size-sync freezes), VRAM `9.4 GB`, nonlocal `2.6 GB`, RAM WS `14.3 GB`, 0 VRAM overbudget WARNs, 0 mip premise WARNs, 0 alias-pool faults, clean daytime `screen.png`. Installed in `target/release/victory.{exe,pdb}`.
