# Upstream LARP parity audit (2026-12-05)

Source reviewed: [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp), GPL-3.0-or-later,
local read-only snapshot at commit `459db139`. Baseline in this private checkout:
`07a24228`. The source is not vendored. We compare behaviour and independently
adapt small changes to the layer's own architecture. This list distinguishes
an implementation from a measured improvement; a feature in the tree does not
prove it was run safely in a title session.

| Upstream change | VIctory state | Next acceptance condition |
|---|---|---|
| #335: keep one-time decoration and lighting LUT PSOs from being dropped | **Ported, offline only**: the two decoration classes were already recognised; six lighting LUT classes were added to private title facts, with a separate 10 s scene wait deadline shared by the frame (`VICTORY_SCENE_PIPELINE_WAIT=1` in launchers) | Cold world-entry log with zero omitted one-time producers, correct skin/hair and interior lighting on-screen; no 30 s watchdog |
| Pipeline wait budget for ordinary materials | **Already implemented differently**: `VICTORY_PIPELINE_WAIT_MS`, shared deadline, backlog and once-only skip; the player's default is 500 ms rather than the upstream 8 ms experiment | Keep the proven local pacing policy; changing the deadline requires in-run latency and picture evidence |
| Worker PSO prewarm and pipeline caches | **Already present**: `victory preload`, library segments and adapter/driver rejection; upstream moved to scoped individual PSO blobs | Compare invalidation, memory and warm-start cost before adopting a different cache format |
| NVIDIA 616.x problematic replacement shader | Under review; external replacement shaders cannot be imported as title assets | Confirm affected NVIDIA driver and failure mechanism before a driver-scoped workaround |
| Finite pixel loop bounds and LUT integration | **Ported, offline only**: `VICTORY_COUNTED_LOOPS` now defaults on, with conservative proof to 4,096 passes and `=0` escape hatch; final shader suite 440 passed (8 ignored), including wrap/unreachable-bound tests. Existing shader cache fingerprints invalidate translations | Rebuild/preload shader cache; replay or capture identical lighting LUT/skin pixels and compare WARN/TDR counts before visual claim |
| Wave64 stall-guard retries, cross-page accesses and GPU shader replacements | **Cross-64 KiB mapping bug fixed** for global load/store vectors, scalar loads and fast-memory BVH: 26 hardware GPU cases verified correct values (shader suite 440/0/8). Wave32 lane guards and existing retries already exist; replacement assets and unproven alternative mappings were not copied | Missing second pages/inactive lanes, root descriptor buffer bounds and visual/game replay remain separate validation gates |
| GPU host copy batching, write-watch and retirement hot paths | **Partial port, offline**: `host/pieces_queue.rs::copy_runs` now fast-paths disjoint destinations and reuses range scratch, producing identical copy batches. Differential test passed for fixed and 2,000 generated scenarios; existing write-watch and retirement mechanisms retained | No real copy frequency or p99 gain demonstrated; confirm command equivalence and runtime on the exact preset |
| Disjoint GPU readback ranges | **Not imported**: LARP buffer readback expects title hooks and ownership absent from the current texture/host readback path | Implement resource ownership and fence coverage before adapting its readback algorithm |
| Texture and staging pressure controls | **Already present, often stronger**: 8 MiB staging pools, growth backoff, page/commit/VRAM pressure gates and alias lifetimes. Out-of-pool-lock staging growth was rejected (max theoretical 0.07 ms p95 wall, first-creation lock remains) | Separate 4 KiB texture pool, `poolheap` aliases and memory policy swaps require fragmentation and fence proofs |
| Raw mouse, keyboard bindings and device prompts | **Already present in part**: `VICTORY_MOUSE`, `VICTORY_PROMPTS`, controls and key rebinding; no additional default needed | Input ownership/short tap and focus transitions still need player-device testing |
| DualShock/DualSense HID and adaptive triggers | **Rumble port, offline**: DualSense USB/Bluetooth motor packets now use correct report IDs, HID output lengths and Bluetooth CRC; DS4 still supported. Final serial HLE gate: 238 passed, 3 ignored | Test with actual controller on USB/Bluetooth; adaptive triggers and lightbar intentionally not forced |
| CPU DSP convolution/reverb | **Present and corrected**: `victory-hle::modules::dsp` already runs by default; input command's start/end gains now interpolate through a convolution block and output ticket uses release ordering | Check real phone/reverb audio and frequency/sample-rate against the title |
| Phone audio decode, XMA2 overlap/carry, sample-rate conversion | Existing APU and XMA decode/ring tests; complete upstream carry/resume is not in this code path | Format-level proof and overlap tests before port; don't add unsupported codec assumptions |
| Lifecycle/constrained suspend notifications | **Ported, offline**: unregister cancels a future invocation from the current notification pass and waits for callbacks running on other threads; tests cover ordering and cancellation | Real title suspend/relaunch path after user-approved session |
| Custom 1440p/1080p output and title UI pool size | Under loader/display review | Exact title facts from user's private folder and native 1440p test; never embed title offsets in Git |
| HDR10 output and exposure | **HDR10 already implemented**, only enabled on confirmed HDR display when requested | Keep SDR displays SDR; verify colour space on an actual HDR monitor before changing player defaults |
| DirectStorage workers, staging, preload timing | **Indexed destination and staging safety port, offline**: reads tracked from acceptance through completion/cancel, duplicate intervals and exact overlap preserved; file reads bounce before guest writes and reserve staging for raw file, two-stage decompression and physical destination. An HLE test found a deterministic access violation when writing into a transiently read-only guest page; bounced data now lands through checked `NtWriteVirtualMemory` with bounded retries, avoiding a direct Rust memcpy and `WriteProcessMemory`'s large-allocation query overhead. Serial HLE suite passed 238/0/3 afterward | Frame-time impact, disk pressure, and game-level interactions still unmeasured; device test still required |
| D3D12 device-removal diagnostics | **Already present**: opt-in DRED and per-frame diagnostics | Follow logs; do not increase routine memory use without a crash |
| Frame generation and pacing | Already implemented (DLSS/Streamline) and separately audited; FG off in native-p99 target | Test separately with motion vectors/depth, visual frames and present order; avoid making FG a performance proxy |
| 9-language UI, window mode/refresh, ultrawide HUD | Under launcher and display inventory | UI and monitor tests; never force HDR, refresh or unsupported aspect ratio |
| AMD, Proton, 30-series-only FG unlocks and mod loader | Hardware-specific or outside this NVIDIA Windows task | Feature-detect and keep conditional; no universal default on mismatched hardware |

The title's hashes and image addresses stay in `VICTORY_TITLE_DIR`, outside Git.
The corrected scene selection was audited against the private file for list
membership only; game scene equivalence has not yet been verified.

References: upstream fixes `c048b3a` (#335), `9150c78` (cross-page views),
`7d96eac` (host hot paths), `eb7ea1f` (disjoint readback) and `8a9372e`
(PSO blob scope). See `docs/tried.md`, `docs/findings.md` and
`docs/bug-journal.md` for measurements and the live validation gate.

## Second review: scope and false negatives

The second review was requested because several earlier ports were tried as
groups and may have been **incorrectly implemented**. The comparison uses
the pinned upstream main tree (213 reachable commits, 298 Rust sources) and
our tree (444 Rust sources); source counts are not feature counts.
Regex inventory of Rust sources found 166 distinct `LARP_*` environment names
versus 1,069 `VICTORY_*` names. Of the 166, 114 do not match by changing the
prefix alone. This **does not mean 114 features are missing**: naming,
configuration, hardware targets and implementations differ. Review the
source/callers and the exact matching runtime behavior, not variable names.

| Historical experiment or default | Evidence and renewed decision |
|---|---|
| Seven-switch LARP port group (`COUNTED_LOOPS`, `SELF_MUL`, `STREAMED_FINAL`, `SLOT_DEFER`, `RAIN_RANGE`, `PHASE_WAIT`, `SHADER_PATCH`) | 05/12 spin off 32.5/48.4/63.9 ms p50/p95/p99 and 2 freezes; group on 36.5/61.1/83.5 ms and 12 freezes. **Confounded:** the group result cannot condemn each switch, nor can any switch be activated solely because upstream ships it. Each is audited independently. |
| `COUNTED_LOOPS` | Translator previously left a provably finite 256/512-pass lighting loop under the 128-pass pixel hang guard. New limit analysis tests cover finite/dynamic/multistep/excessive loops; source correction defaults on, `=0` escapes. This is a correctness decision, **not** an isolated FPS result. |
| `HEAP_INCREMENTAL` | The separate 60 s runs regressed observed p99 48.4 to 51.6 ms with different draw counts/paging (not causal). Source audit found a conditional stale-descriptor invalidation risk: `shadow::register` marks `REGISTERED` but `copies_mark` ignores that epoch under `FOUND_KEEP=1`. Keep **OFF** until that interaction is corrected and replayed; not evidence that incremental work is inherently bad. |
| `PAIRED_LANES`, `WAVE_WIDE_LAST` | Previously produced missing vegetation/hair or a large GPU stall. Keep off; translating a different GPU wave architecture is not a safe performance toggle without lane/EXEC and fence evidence. |
| `NATIVE_DRAW` index-table reads | A/B replay showed a measured ~0.8-1.1 ms additional card cost, offsetting less-important CPU work. Reject by measured GPU bottleneck, not merely an incorrectly implemented switch. |
| `SHADER_PATCH`, external replacement shaders | Earlier live test rendered black rectangles; the external shader/asset path cannot be treated as a safe default or added to the public tree. Needs program-specific proof and lawful private assets. |
| `PORT_DESCRIPTORS`, `STREAMED_FINAL`, `SLOT_DEFER`, `RAIN_RANGE`, `PHASE_WAIT` | Prior runs contain combined tests, sparse validation and potential correctness faults. Static race/hook/lifetime audit is mandatory before any return to the default stack. |
| `COPY_BATCH`, `VIEW_MIRROR`, `LIST_REUSE`, `RELEASE_HELD` | Upstream hotpaths are not drop-in replacements: this tree has different host ownership, deferred releases and descriptor snapshots. Require exact command, fence, alias and timing proof; only the disjoint-copy planner was ported as a narrow identical-stream fast path. |
| `STORE_MARKS`, `POOL_SPARES_LEAN`, `STREAMED_FINAL` | Historical A/B attribution was incomplete: a STORE_MARKS comparison enabled both arms and involved a hash-check issue; spare caps made part of the POOL_SPARES_LEAN test a no-op; STREAMED_FINAL observed zero actual refresh skips. None proves a safe frame-time improvement. |
| `NATIVE_R2` versus upstream `heapfeed` | The local BAR-backed approach had an observed 0.5-2.5 fps cost; upstream GPU copy-queue heapfeed is a **different design**, not ruled out by that result. It remains an architectural port requiring coherency/fence proof. |

## Functional gaps intentionally not switched on

| LARP source/feature | Why there is no unconditional on-by-default port |
|---|---|
| `apps/larp/src/nvprofile.rs`, `advisor.rs`: NVIDIA shader-heap profile and RAM-speed advisor | This tree already checks RTX/driver status in setup/panel, but has no identical shader-heap profile command. Persistently writing driver profiles can affect other applications and must be opt-in after querying the current GPU/driver. A read-only advisor remains a useful UX gap. |
| `apps/larp/src/ziplogs.rs` | Our launcher already has Copy Diagnostic/Open Logs Folder; a filtered archive command is still absent. An archive must avoid title files, full paths and credentials, and is not a renderer default. |
| 9-language overlay localization | Our WPF launcher currently uses Portuguese and English. Adding all upstream localizations needs UI and font-fallback validation; it cannot fix shader pixels or be called an FPS optimization. |
| Adaptive triggers, lightbar and Sony pad speaker | Actual Sony HID hardware and effect protocol validation required; motor rumble alone is now tested. Do not send advanced packets to other pads or make Sony prompts global. |
| Keyboard-driving and mouse camera/vehicle hooks, map mouse, first-person mode | User input/pacing semantics and private title hooks vary; do not install title-specific offsets or change controls silently by default. |
| `LARP_FG_PACE_MADE`, DittoSR, MVFG, MFGUnlocker | Different frame-generation backends and pacing; native 60 FPS target explicitly excludes generated frames. Need FG-specific display/scanout, optical-flow and ordering tests separately. RTX 30-series unlock behavior is not relevant to a 4070 SUPER. |
| AMD-specific replacement/heap fixes, Wine/Proton sparse buffers and worker stacks | Hardware/OS-specific. On NVIDIA Windows unconditional activation would add risk, not benefit. |
| Native HDR10 and aspect ratio | Both already supported in this tree with gating (HDR only on a capable, HDR-enabled monitor; keep aspect on supported displays). Never force HDR on an SDR monitor or a fixed refresh rate. |
| Mods/trainer and extra shaders from title-specific files | Not a generic correctness improvement; cannot import proprietary program/data resources or silently inject mods into the title. |
| `heapfeed.rs`, `wcheap.rs`, buffer `copyback/readbacks.rs` | Substantial upstream mechanisms still missing. GPU-owned uploads and disjoint readbacks require title write notifications, queue/fence ownership and resource coherency; texture copyback does not implement buffer copyback. |
| `poolheap.rs`, dedicated 4 KiB allocation, 13-class `hostmem` ledger | Physical aliases need alias barriers and lifetime proof; upstream poolheap is restricted to lower GPU budgets, while previous local small-block work suffered a DRED page fault. The existing ledger has fewer classes, a diagnostics gap rather than a demonstrated FPS gap. |
| Water LDS/EXEC mosaic and XMA carry/resume | Shader `first_thread_init`/empty EXEC behavior and `victory-formats` XMA carry are not fully equivalent; need focused shader/codec semantic tests before adoption. |

## Second-review corrections found in live code (offline validation)

- **Guest GPU waits (`7f6b7a3`)**: the 32-bit wait callback had the wrong ABI
  signature (`reference:u64` rather than `reference:u32, mask:u32, flags:u32`)
  and compared the unmasked memory word. Updated both direct and thin
  command-list paths, `ValueWait::holds_for`, logging and 64-bit flags
  argument. A mask can affect equality and inequalities across queues; test
  synthetic masked values and GPU queue ordering before accepting visual
  correctness. This is not an FPS tweak.
- **Texture-heap VRAM admission**: the initial snapshot fix still allowed
  concurrent creators to spend the same headroom and overlooked that one
  `take_ripe` can allocate two 64 MiB blocks. A provisional RAII permit now
  accounts for outstanding claims and the maximum inline-ahead growth; tests
  cover three competing threads, overflow, snapshot timing and permit refund.
  This is **not** a hard 12 GiB cap: mandatory texture fallback and different
  resident-worker modes need separate runtime evaluation.
- **Scene PSO waits (`c048b3a`, #335)**: independent review identified
  out-of-order list arrival using the newer frame's deadline to discard an
  earlier frame's one-shot draw; the revision now retains bounded absolute
  deadlines for recent frames. Scene-classified compute also uses the
  shared deadline before the general compute wait. Both need final
  regression gates and cold-world visual verification.
- **Resource, save and streaming correctness**: second-pass work includes
  cross-64KiB shader mappings (`9150c78`), raw placed-mip row prefixes
  (`57e94fd`), exact DirectStorage staging accounting and file bounce
  (`af51f8f`), and complete save-blob/slot checks before pruning
  (`d522834`, `4a13f4b`). These are tracked as code fixes, not
  measured FPS reductions.

New fixes discovered in this second pass are kept in the implementation and
reviewed below only after tests; all statuses are as of the pinned source
snapshot, not a claim that every upstream commit is desirable on this hardware.

## Gate receipts and remaining runtime boundary

- `cargo test -p victory-shader --locked`: **440 passed, 0 failed, 8 ignored**, including 26 actual GPU cross-page tests (not hardware skips).
- `cargo test -p victory-hle --lib --locked -- --test-threads=1`: **238 passed, 0 failed, 3 ignored** after fixing Rust cast parsing in the new destinations module and the protected-page file-bounce regression. The ordinary parallel run initially terminated with `0xC0000005`; a serial run identified `a_read_into_memory_guarded_for_a_moment_is_tried_again`, and that test was subsequently reproduced/fixed and passed isolated with the final NT copy path.
- `cargo test -p victory-gpu --lib --locked` focused: all six `cardmem::tests`, one `texheap::tests`, two `value_wait_mask_tests`, differential disjoint copies and scene-compute shared deadline passed.
- `cargo test --workspace --locked -- --test-threads=1`: **exit 0**; GPU 968/0/50, shader 440/0/8, HLE 238/0/3, plus application, core, formats, pipeline, integration and doc tests all passed. This serial gate avoids the earlier timing-sensitive write-watch failure under competing test loads; it does not prove the concurrent run is always stable.
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: **exit 0**. `cargo xtask policy`: **573 files ok**. `cargo build --locked -p victory`: **exit 0**, development build only, not a player PGO install or release.
- No game, capture, on-screen skin/fog verification or native p99 measurement has occurred during this review.
- The LARP comparison remains **selective parity, not 100% feature equivalence**. All new correctness ports remain uncommitted in the review working tree; no release/push/PGO installation is implied.

## Upstream refresh: 2026-12-07

The comparison was renewed from upstream `459db139` through
`16a6aa1f` (231 additional commits, 188 changed files) after advancing
this checkout's private `main` to `6c23ed99`. Four independent audits
covered shader/pipeline, texture/formats, HLE/audio/DirectStorage and
launcher/scripts. The upstream source was read from a separate clone;
its tree, third-party assets and title data were not copied here.

| Upstream source | Adapted local behavior | Acceptance boundary |
|---|---|---|
| `dd93db6` | Depth-plane pass sets its invariant D3D12 heap, root signature, PSO and topology once before drawing the subresources (`host.rs`). | Same commands and picture still require a D3D12 replay or authorized game validation. No FPS win measured. |
| `95df338` | A dead window handle retires in-flight Presents, requires both frame-generation resizing paths to consent and creates a new swap chain for the current window (`host/present.rs`). | Window destruction/recreation has not been exercised live. |
| `a398502` | An explicit placed SRV/UAV create makes the host slot again even when normalized shape and address yield the same record key (`descriptor.rs`). Shader-visible heap locking, pending slots and submit-side descriptor rechecks remain intact. | Prove live texture retirement and image correctness; this is a source-level stale-descriptor fix, not an explanation of every black square or black skin frame. |
| `0d9d55f` | Audio heap bounds use checked addition, rejecting pointer-length overflow (`modules/audio.rs`). | Synthetic bounds regression and HLE gate. |
| `a9a94f5` | DirectStorage may bypass an oversized blocked queue head up to four times, keyed by lane and sequence; adaptive worker count respects physical RAM and explicit overrides (`modules/dstorage.rs`). | Synthetic fairness, priority and resource accounting tests; no new disk/FPS measurement. |
| `17f7c2f`, `5ed69ae` | GFX10 opcode-name decoding uses const lookup tables and container hashing uses fixed stack padding, each retaining the old answers (`victory-shader`). | Exhaustive opcode comparisons, original-hash differential tests and workspace gates. |
| `7060e4d` | `VICTORY_VIEW_LIMIT` accepts whitespace around its value (`apps/victory`). | Build validation. |
| Local hardening from the replacement-shader review | Shader replacement compiles to `.dxil.part` and atomically replaces a working DXIL only after the new file exists and compilation succeeds. | Four synthetic cases passed: failed compilation, missing output, bad source, successful replacement. |

Changes deliberately not transplanted include `e108d24`'s thick 3D mip
layout (contradicts this tree's AMD addrlib golden layout), `a582c51`'s
first-slab typed-view placement (the exact-shadow path already covers those
views), `99dfaf2`'s BC scratch buffering (already implemented with BC2
support), sampler/pipeline cache behavior already protected here, and new
Wave64/quad/int-load rewrites without input-equivalence proof. Upstream's
F10 export/import, overlay, advanced controller effects and cache wiring
depend on a different settings/UI and input architecture; integrating
those requires their own feature design and hardware validation.

The existing runtime baseline and render-fault investigations remain
independent of this source review. Until a controlled in-game run checks
the image and PresentMon measures native output, none of these ports
establishes 60 FPS p95 or resolves the nighttime skin/fog reports.

## RAM attribution follow-up: 2026-12-07 (actual Series X panel)

Upstream source for this comparison is `refs/remotes/larp-audit/main` at
`16a6aa1f`, **not** the clone's older working tree at `459db139`.
The panel actually saves 1440p Series X, DLSS Performance E, LOD 0.3,
Streamline FG 2x and Reflex Boost. The previous 34.4 ms p95 native baseline
(DLSS preset m, LOD 1, FG off) is therefore not a valid A/B partner.

The capture `larp-uma-1207-panel-1207-0115` was stopped during its nominal
60 s window after a new operator limit of **200 s maximum game time**.
Its 496 available QPC intervals had p50/p95/p99 of 27.4/38.7/52.2 ms,
but this is a partial diagnostic subset, **not** a completed 60 s acceptance
window. SDK FG counted 712 shown frames for 356 base frames; it supplies
neither scanout timing nor native 60 FPS proof. The process ended before
`mem.txt` was sampled, making its process-specific memory result unavailable.
The report's whole-run `dmon` and `typeperf` averages include time after the
process stopped and cannot serve as gameplay memory or GPU averages.

The separate short census `larp-ram-census-1207-1207-0125` used the exact
saved panel, `GAME_MAX_S=175`, `AT=100`, `MEASURE=35`, `WORLD_TIMEOUT=125`,
and opted into `VICTORY_MEM_CENSUS` and `VICTORY_RAM_LEDGER`. The game stopped
at **126 s**, because the world/steady-draw gate was not met; **no qualified
frame-rate window exists** for this capture. Before its stop, the log reported
18,311 MB process resident, 24,760 MB process committed (24,786 MB peak),
860 MB in 3,480 two-sided host copies (703 MB with an instrumented CPU read),
and 123 MB of BAR windows. It reported 4,929 live PSOs, 3,120 not bound
for over 60 s, and a *non-attributed* 4,519 MB of valid pages within
5,824 MB of private commitment in 1 GiB reservations. The latter number
is **not** measured PSO ownership or reclaimable PSO memory. CPU-read
instrumentation also does not cover every unhooked CPU/GPU consumer.
These outputs are private logs under the external data directory, not Git.

Four parallel source audits compared PSO cold/blob lifetime, heapfeed's
17 title-specific write detours, sparse residency, pooled textures and
HLE Section/shadow ownership. The LARP claim of ~11.7 GiB saved from ~95k
*its own* cold PSOs does not transfer directly: this VIctory run counted
4,929 live objects, and the local pipeline library is a disk-backed mapped
file rather than an equivalent number of private committed bytes.
`OnceLock` and borrowed host-PSO references plus asynchronous/non-universal
blob persistence prevent safe untested eviction. The cold/warm PSO policy
is therefore **NO-GO** without valid rehydration, lifetime and driver-memory
tests. The full LARP heapfeed is also **NO-GO** without complete write
notifications and queue/fence ordering. Existing sparse/tile and 64 MiB
texture-pool infrastructure must not be duplicated. Historical texture
fragmentation and host-snapshot diagnostics do not prove 2 GiB reclaimable
RAM under the current panel; BAR/VRAM aliases, mapped Section views and
disk cache must not be summed as separate private RAM.

The runner now offers opt-in `GAME_MAX_S` (20–200 seconds), a per-run
process-identity watchdog, per-gate deadline checks, and rejection of
measurements whose game exits before the window ends or which cannot fit
before the deadline. Its shell syntax, synthetic gameplay tests and diff
whitespace checks passed; the watchdog's maximum-duration kill path has
**not** yet been exercised by a live expiry. In the short census the
world-timeout gate stopped the game first. Continue with an owner-tagged
memory census, not speculative eviction or an assertion that the RAM delta
was explained. No player release/PGO executable was replaced and no
commit/push was made.

### Second short census and failure boundary

The follow-up `larp-ram-census-valid-1207-1207-0129` corrected a runner
logging oversight: custom `CAPTURE_LOG` filters previously removed the
`victory_gpu::frames=info` lines required to prove gameplay. The runner now
always retains that target for quick/release captures; its synthetic filter
regression passed. The second game ended after **83 s** with an unhandled
title-side access violation (write through null), before world verification
or measurement. `game.log` and `crash-2880.log/.dmp` are preserved outside Git.
Its last pre-crash census reported 19,329 MB process committed and 19,312 MB
resident, and 2,299 PSOs alive; these are still world-entry values, not
steady-state gameplay. The crash cause and relationship, if any, to opt-in
diagnostics remain unproven. No further game was started on this evidence.
The player release and PGO binaries remain untouched.

The crash review found the same null-write title stack in archived crashes
from **2026-12-04**, predating this memory census. The ledger walks process
memory with read-only `VirtualQuery`/`QueryWorkingSetEx`, but temporal
proximity alone neither clears nor implicates the diagnostic switches.
The title crash is unresolved and should not trigger another blind game run.

A parallel runner review also found a deterministic post-window wait bug in
the *new* watchdog: bare Bash `wait` waited for the sleeping deadline
subshell even after the owned game had exited. The runner now stops/reaps
that watchdog before `wait` and again in exit cleanup. The original PID's
UTC start ticks are saved alongside `game.pid`, compared in every liveness
check, and required by the watchdog, so recycled PIDs are not mistaken for
the capture. Offline success-path and PID-reuse regressions passed. Neither
the watchdog-expiry path nor complete on-screen gameplay after these changes
has been verified in a live test.

## 2026-12-07 continuation: per-reservation diagnostics and controls recovery

The subsequent owner-by-owner audit used upstream LARP at
`16a6aa1ff575a852311550f4ecc712c8a19d0101` through its remote Git ref,
not the stale clone working tree. The existing private census measured eight
`MEM_PRIVATE` allocations whose complete reservation is 1 GiB each:
8,192 MiB virtual allocation size, **5,824 MiB committed**, **4,519 MiB
sampled valid** and 1,305 MiB committed but not sampled valid. The remaining
2,368 MiB is not committed. The validity census samples at 64 KiB stride;
its figures are diagnostic estimates, not byte-for-byte physical residency
or reclaimable memory. The disk-backed PSO library is `MEM_MAPPED`, therefore
it is not directly the 1 GiB `MEM_PRIVATE` category. That category could
include driver pipeline/list storage or the process allocator; the existing
walk records no native creation stack, so none of the 4,519 MiB is identified
as safely disposable. The *proven* saving is still 0 MiB, not the claimed
~10 GiB.

The opt-in `VICTORY_MEM_CENSUS=1` now reports each 1 GiB allocation base
separately with its committed and sampled valid bytes, including the
working-set share count information. A synthetic test proves that separate
bases are not merged and that shared/zero-share classifications retain their
original accounting. It changes no allocation, fence or GPU command and is
not a measured speedup. Logs with actual allocation addresses remain under
the private data root, never in repository documentation. A complete owner
tag still requires allocation-create stack or API identity and observation
through last COM/CPU reference and GPU fence.

HLE Section accounting found only 77 MiB committed across 140 Sections
(2,233 MiB reserved), all owned and shown, with **0 MiB** released-but-held
or owned-unshown eligible for splitting. Shadow copies and pager uploads
retain actual readers and queued-work dependencies; their gross allocation
sizes cannot be claimed as free RAM. Upstream heapfeed's 17 hooks, initial
fill, GPU-owned exclusions and copy-queue ordering still preclude a partial
operational port. The LARP PSO cold/hot mechanism remains distinct from the
local file-backed library and `OnceLock` pipeline lifetime; no safe dynamic
eviction was made. No 0.3 ms p95 exclusive optimization was demonstrated by
the available partial QPC and non-aligned GPU traces.

An independent functional change *was* ported from LARP's `db2e75e`:
`keybinds.rs` now reads the player's `controls.txt` as bytes and recovers
UTF-16 LE/BE by BOM, UTF-8 with BOM, and files containing non-UTF-8 bytes
in comments without discarding valid ASCII control settings. Invalid
bindings still go through the existing validator, and the default path
remains unchanged. Synthetic regressions cover both UTF-16 orders, UTF-8
BOM, lossy comment recovery, plain UTF-8 and an empty file. This removes
a reproducible file-format fallback; it is **not** a claim of FPS or RAM gain.

The game runner's verification now also scopes its normal `Stop-Process`
and final screenshot/memory sampling to the capture's original PID and
exact UTC process start ticks, rather than the reused executable path alone.
It rechecks that identity at the end of the measurement window and after
the final memory sample. Synthetic tests cover refusal without ownership
and PID recycling. `GAME_MAX_S` remains an opt-in 20–200 s watchdog, not
an excuse to relax the existing gameplay draw gate.

The earlier `0xc0000005` title-side null-write stack has been correlated
with its already documented internal heartbeat watchdog: its fatal branch
follows roughly 30 unchanged heartbeat ticks. That identifies a terminal
failure mechanism, **not** which producer, queue or wait prevented forward
progress. No title watchdog bypass, speculative fence change or night-only
claim has been made. An acceptance capture on the actual Series X/FG2 panel,
within 200 s of game process time, is still needed for new QPC/scanout and
memory evidence. FG SDK counts are not displayed scanout timestamps.

### First complete short gameplay and RAM-census measurement

The `larp-ram-per-base-1207-1207-0145` capture under the private profile
directory completed with exit 0, no crash or device removal. The isolated
`quick` executable had SHA-256
`D59718A68CB88D92B70FAC4C944C650C081E55F8A60702A3A23E71ED847F6097`.
The runner used `PANEL=1`, `AT=100`, `MEASURE=30`, `GAME_MAX_S=175`,
`VICTORY_MEM_CENSUS=1`, and the saved Series X, 2560x1440, DLSS Performance
preset E, LOD 0.3, FG 2x, Reflex Boost, ambient 1.5, 16.667 ms, windowed
configuration. The original process identity was PID 16068 with recorded
start ticks; the window began about 106 seconds after capture start and ran
for 30 seconds. The window had a median 5,388 title draws per frame, proving
gameplay instead of a menu. Foreground ownership was checked at the window
boundary; continuous focus throughout the interval was not proven.

QPC base-frame intervals: **996**, p50 **29.2 ms**, p95 **40.6 ms**,
p99 **50.4 ms**, maximum **500.8 ms**; 957/996 (96.1%) exceeded 16.667 ms,
and 256/996 (25.7%) exceeded 33.333 ms. The SDK selected 853 base presents
and reported 1,706 FG2 presents: this 2x SDK ratio is **not** displayed
scanout, for which p95/p99 remain unmeasured. PresentMon API-only data were
not collected in this run. The historical partial p95 38.7 ms, or any
different-preset capture, is not a controlled A/B comparator.

The end-of-run runner snapshot showed roughly 19.1 GiB working set, 24.2
GiB process commit, 7.7 GiB dedicated VRAM, and 3.6 GiB GPU-mapped PC
memory. One per-reservation census sample counted eight private 1 GiB
reservations with individually rounded committed/valid MiB pairs:
985/625, 924/571, 1019/1003, 295/125, 114/110, 1009/627,
366/358, and 1019/866. The rounded line sum (5,731/4,285 MiB) differs
slightly from a later aggregate (5,734/4,289 MiB). The sample's 64 KiB
working-set stride and distinct times prevent asserting exact page
residency or allocating ownership by these numbers. **Proven reclaim: 0 MiB.**
The `paging.csv` PDH stream has 27 samples timestamped 01:48:00 through
01:48:30 local time, with available physical memory from 114 to 2,455 MB
and a maximum of 9,292 Pages Input/sec. These values confirm substantial
memory pressure during part of the measured window, but neither identify
the responsible allocations nor quantify paging's exclusive contribution
to p95.

Two reported world freezes involved roughly 305 ms (including a 254 ms
DirectStorage Submit span) **before** the measured window, and 546 ms
(overlapping heap-view note/landing spans about 425 ms) **inside** it.
The latter corresponds in time to the roughly 500.8 ms QPC outlier near
the beginning of the window; causal thread attribution is still pending.
The saved `flight-16068-freeze-{0,1,2}.json` dumps were produced during
early startup (their original file creation times were before the two
reported late freezes). Their `dumped_at_us` clocks are relative to the
flight recorder's first event, not capture `t0`: none is a same-frame
thread-causality trace for the 996 QPC intervals. The first-three-freeze
flight cap was already consumed. A future capture would need deliberately
scheduled in-window flights with a verified QPC/flight time anchor; any
instrumented p95 is not an uninstrumented A/B comparator.
Timings accumulated across threads must not be summed as exclusive wall
time. Five `E-GPU-PERF-DROP` messages included early
paging pressure and later translating-list/heap-view and title-frame-wait
contributors, even when reported free RAM rose to 2.3 GiB. Two Streamline
out-of-order-present warnings occurred **before** the measurement window.
Neither proves a D3D12 crash in this run. A single daytime screenshot
showed plausible gameplay but cannot certify night skin or fog rendering.

The p95 target of at most 16.667 ms is **not reached** (40.6 ms base,
23.93 ms beyond budget). No RAM saving, frame-time gain or cause of the
older title heartbeat stall was proved by this capture. The next work is
producer/lifetime attribution for the private reservations and exclusive
critical-path correlation of QPC, flight-recorder and paging events, before
any new memory retirement, fence change or confirmation game run.

An additional runner safety audit found that an abrupt capture-script exit
could bypass `stop()` and leave the original child behind even while releasing
the exclusive capture lock. `cleanup()` now invokes the existing
PID-and-UTC-start-ticks-scoped `kill_mine()` only when its function has been
defined; before game creation it performs no process stop. The watchdog is
cancelled first, and scheduled tasks are retired before releasing the lock.
The offline regression exercises cleanup both before child ownership exists
and with a stubbed owned child. Bash syntax, 17 capture tests and
`git diff --check` passed. This is a runner safety fix, not a measured FPS
gain; an actual forced-abort game run was not performed.
The subsequent asset-policy check passed for 602 files after preserving an
untracked generated Python bytecode artifact outside the repository under
the private profile root; no source file or shared change was discarded.

For a *subsequent* justified diagnosis, preserve the launcher preset and a
single exclusive `GAME_MAX_S <= 175` capture. The 0145 flight dumps were
already exhausted before the actual 30-second QPC window; any further
flight sampling needs explicit in-window trigger times, confirmation of the
flight's first-event-to-capture clock offset, and QPC matching by the same
frame/thread, rather than adding `dumped_at_us` to capture `t0`. The
`E-GPU-PERF-DROP` and freeze messages accumulate overlapping thread time,
and cannot supply an exclusive p95 cost without this join. An uninstrumented
same-scene control and a presentation/display trace would be needed to
claim a frame-time or displayed-FPS improvement; this round collected
neither and therefore makes no A/B or scanout claim.

The bounded offline 0145 QPC review refined that verdict: the 305 ms
pre-window freeze ended at 04:47:54.525 UTC; the 500.8 ms in-window base
interval ended at 04:48:01.676 UTC, aligned to the roughly 546 ms late
freeze report. Removing the single largest interval leaves p95 at 40.6 ms;
removing the two largest yields p95 40.5 ms, only 0.1 ms below the full
window. Blocks 1-2 contained 190 frames with p95 50.4 ms and high paging,
whereas blocks 3-7 contained 806 frames with p95 38.6 ms at lower sampled
page-in rates. These are associations, not exclusive paging penalties.
No PSO wait was recorded in the in-window WARNs, and no source-level
fence/descriptor reorder has a measured >=0.3 ms p95 benefit. The causal
optimization verdict therefore remains NO-GO pending synchronized flight
and QPC traces.

### Passive mimalloc page-map attribution follow-up

The exact quick-profile allocator dependency is mimalloc 0.1.52 with
libmimalloc-sys 0.1.49. Its C v3 runtime exposes
`mi_is_in_heap_region`, which checks whether the allocator registered a
page; this does not test a live allocation or ownership of an entire
virtual reservation. An opt-in callback in `memcensus.rs` now probes at
most 16 distributed addresses across the *committed private spans* of each
1 GiB reservation, reporting only the count of pages recognized by
mimalloc; unrecognized regions stay unknown. The app registers the callback
only with its mimalloc allocator and `VICTORY_MEM_CENSUS=1` enabled. No
allocation, decommit, fence, graphics command or runtime behavior with the
diagnostic off changes.

A Windows synthetic test proved a live 2 MiB Vec allocation is recognized,
while an unrelated `VirtualAlloc` 1 GiB address reservation with only 1 MiB
committed/touched is not. The reservation is released after the test.
The bounded-probe helper also has deterministic disjoint-span coverage.
Both targeted Rust tests passed, as did targeted `-D warnings` Clippy
for `victory-gpu` and `victory` and scoped diff-check. The new API's C
linkage was exercised by the real test. No new game capture has exercised
the classifier against the eight VADs from 0145, and no allocator origin
or **reclaimable bytes** of those reservations are yet demonstrated.

After this diagnostic, workspace-wide
`cargo clippy --workspace --all-targets --locked -- -D warnings`, asset
policy (602 files) and `git diff --check` all passed. An isolated
`cargo build --profile quick --locked -p victory` also passed, generating
the new SHA-256 `9BAF06A8E64319BAD088E5CA80DE70986FD8C1532B1A160A73E1DAB7FE0675AD`
for `target/quick/victory.exe`. The complete gameplay capture above ran
the **previous** quick binary; its measurements are not a runtime test
of this mimalloc classification. Neither player release nor PGO were
replaced.

The complete GPU-library regression suite after the new classifier also
passed: **1,017 tests passed, zero failed, 50 ignored** (single test
thread). Bash runner syntax and 17 capture-script regressions passed.

### Follow-up: bounded kept mip cache and independent critical-path audit

Review of the actual LARP upstream ref `16a6aa1ff575a852311550f4ecc712c8a19d0101`
found a reachable cache-retention issue in the local streamed mip store.
The prior `Store::release` adds idle textures to `kept`, while `Store::trim`
would skip additional releases in the same frame and, in the absence of
global card-budget pressure, retain the idle cache without an independent
ceiling. The actual 0145 gameplay installed five stream-pager hooks and
25 mip hooks, so the mechanism is active, but the capture did not measure
the kept cache's contribution to private commit or dedicated VRAM.

`crates/victory-gpu/src/mips.rs` now implements an **opt-in**
`VICTORY_MIPS_KEPT_CAP=1` policy (default off), modeled on upstream:
idle mip bytes are capped at `clamp(card_target / 24, 128 MiB, 512 MiB)`
including multiple releases in one frame. The existing global budget
trim remains in place; no-budget behavior still drops all idle textures.
The eviction path remains `Store::drop_oldest`, which only takes entries
with zero shown users and retains the existing GPU submission/linger
retirement protocol. Three targeted synthetic regressions passed: adaptive
caps, multiple same-frame releases (seven 96 MiB releases, 288 MiB kept,
384 MiB retired against a 320 MiB cap), and zero-budget idle release.
These are **test fixture bytes**, not measured game RAM/VRAM savings;
there is no evidence yet of physical heap blocks returned to the OS.

The independent analysis of the 0145 frame window remains **NO-GO** for
speculative list, descriptor, queue, or fence reordering. The 3,827 ms
heap-view lock number is multi-thread aggregate, not an exclusive frame
penalty; the measured 806 later intervals retained p95 38.6 ms after
paging pressure declined. No in-window per-frame GPU busy, synchronized
flight span, or ETW scanout exists to establish an exclusive >=0.3 ms
improvement from changing those dependencies. The historic title
heartbeat watchdog is terminal, but no cause of the stalled producer
has been proved; it is left intact.

An unrelated proposed LARP `fread` scratch-buffer port was **rejected**:
the local `files.rs::fread` already holds `kernel_writing` while the CRT
reads, and `watch.rs` already unprotects those pages and prevents rearm
during the kernel write. Existing tests cover guarded kernel writes, while
no failing production state or performance benefit of an extra read/copy
was demonstrated. The extra scratch allocation and copy were not added.

### Follow-up: passive XMem creation/retirement origin tags

`crates/victory-hle/src/modules/xmem.rs` now optionally records an observed
source of **successful large XMem reservations** (`VICTORY_MEM_CENSUS=1`):
the effective/requested allocation kind, flags, protection, allocation
base returned by `VirtualQueryEx`, requested size and a bounded native
call stack of up to eight addresses (private logs only). Only a real
`MEM_RESERVE` of at least 1 GiB is tagged. A successful full
`VirtualFree(MEM_RELEASE)` drops the recorded origin; partial commit and
decommit do not. Placeholder-preserving and failed release operations
cannot be mistaken for whole-reservation retirement. This tracks the
XMem API path, not all native or driver allocations, and a matching
address never proves the entire allocation is idle or reclaimable.

The production Win32 synthetic test passed: a 1 GiB **virtual** XMem
reservation (without committing 1 GiB), a 1 MiB partial commit and touch,
`VirtualQueryEx` base matching, decommit without losing the origin tag,
and final full release removing it; an unrelated raw `VirtualAlloc`
reservation was not tagged. A separate small fixture covered the
`XMemFreeDefault` direct release path. The focused test passed (1/1),
as did the HLE suite (246 passed, three ignored, plus one integration)
and HLE `-D warnings` Clippy, per agent validation. No recovery of RAM
or p95 benefit is yet asserted; classification of the eight observed
reservations depends on the next bounded live census.

### Complete gameplay of the opt-in XMem/mimalloc and kept-mip build

The single short `larp-mips-xmem-1207-1207-0214` capture completed with
exit 0, verified world draws (median 5,409 per frame), no crash or device
removal, and the exact saved windowed Series X / 2560x1440 / DLSS
Performance preset E / LOD 0.3 / FG 2x / Reflex Boost / ambient 1.5 /
16.667 ms panel. The quick executable SHA-256 was
`6F76733B4918F37729C1F119D95CDE7BB46BA60F805B927176DE057943D701B7`.
The run had `FRAME_DIAGNOSE=1`, `VICTORY_MEM_CENSUS=1`,
`VICTORY_MIPS_KEPT_CAP=1`, a bounded `GAME_MAX_S=175`, and requested
in-window flight dumps. Its measured 925 QPC base-frame intervals were
p50 **29.8 ms**, p95 **47.9 ms**, p99 **84.2 ms**, maximum **1,242.6 ms**;
881/925 exceeded 16.667 ms. A single world freeze reported about
1,261 ms, including a DirectStorage Submit span of 1,174 ms. The SDK
reported 752 selected base presents and 1,504 FG presents, not scanout;
displayed p95/p99 remain unmeasured. Foreground PID was verified at the
window boundary but continuous focus was not proven.

The process snapshot gave 19,620,270,080 B working set, 25,313,980,416 B
process commit, 7,974,940,672 B dedicated VRAM, and 3,975,421,952 B
GPU-mapped shared PC memory. Eight distinct private 1 GiB VADs again
appeared (sum of rounded line values **5,731 MiB committed** and
**4,886 MiB sampled valid**; later aggregate **5,734 MiB committed /
4,890 MiB sampled valid**). The mimalloc page-map API recognized at
least one sampled page in **four of eight** VADs, a total of **49 positive
among 128 probes**. The four other VADs had zero positive probes; this
does not exclude allocator ownership of other pages. The XMem origin
instrument recorded seven successful large creation events and two full
release events, but **none of the eight VAD AllocationBases matched an
observed XMem creation base directly**. An independent containment check
also found zero of the eight private VADs inside the full requested XMem
reservation ranges. Those events cannot assign the eight private VADs
by proximity or size. Their actual creators, live consumers and lifetime
remain partially unresolved. **Proven reclaim: 0 MiB.** Allocator/native
creation-time stack attribution (including `VirtualAlloc` /
`NtAllocateVirtualMemory`, mimalloc segments and driver/private allocators)
is needed before any reclaim decision; CPU/GPU readers and fences would
still need independent verification.

The actual pager and mip hooks were active (five plus 25 installed), but
`kept mip textures per frame` did not appear: that counter and its
`kept_bytes`/miss/reuse/texheap details are compiled only with the Rust
`diagnostics` feature. Adding a debug log filter to a quick release
cannot enable them. Hence real kept bytes, physically released texture
heap blocks and VRAM savings are **unmeasured**, not zero. Keep the new
cap **opt-in OFF by default** until a qualifying performance/memory A/B
and a measurement of full heap blocks returned prove a benefit without
streaming misses or visual regressions. Two Streamline warnings about
skipping a sync present appeared, but neither a causal link to the cap
nor an observed device removal was established. One daytime screenshot
showed visible geometry, skin, vehicles, vegetation and HUD without an
obvious gross defect; it does not certify nightly skin/fog or all frames.

The measured p95 of 47.9 ms is **not a valid regression A/B** against
0145's 40.6 ms: new instrumentation, cache switch and potentially different
scene/timing are confounded. The target of base p95 <=16.667 ms remains
open; FG2 counts cannot close it. Do not begin another game run simply to
repeat either p95. Source and flight/QPC-specific follow-up should seek a
measured exclusive >=0.3 ms critical-path cut first.

Final repository gates after the XMem and mip ports: GPU library tests
**1,020 passed / 0 failed / 50 ignored**, HLE full tests **246 passed /
3 ignored** plus one integration, Clippy workspace `-D warnings`
**exit 0**, asset policy **602 files OK**, `git diff --check` **exit 0**,
and quick build **exit 0**. A capture-generated `preset_audit` Python
bytecode file was preserved in the private 0214 capture folder rather
than left as a prohibited untracked artifact in the source tree.
No player release/PGO binary was replaced; no commit, push, reset, stash,
clean or global formatting occurred. The capture ended with no running
game/build process and no `capture.lock`. Three requested `flight-at`
artifacts were copied without errors, but do not claim frame-level
critical-path coverage from their existence alone; their timeline needs
alignment to the QPC window and submission/frame identifiers.

The final bounded flight/QPC audit determined that the **original**
`flight-8084-at-{3,4,5}` files were made during the QPC window, unlike the
early startup freeze dumps. Each retained hundreds of thousands of
events, but some per-thread 32,768-entry rings were saturated, including
list workers and eventually the submitting thread. The largest QPC interval
(about 1,242.6 ms) ended around 05:16:31.553 UTC; the late flight dumps
recorded a title-thread DirectStorage Submit span of about **1,379 ms**
overlapping that episode. The logger's 1,174 ms DirectStorage span and
1,021 ms work-spread span are not additive or necessarily bounded by one
QPC frame. Five list-worker translation spans of roughly 68-72 ms also
ran in parallel after the long Submit. The flight recorder has no
QPC-to-TSC gather anchor or reliable continuous Present marks across the
freeze gap, so none of those inclusive spans proves the **exclusive**
cost of a particular mutex, queue, or frame. Removing the maximum QPC
outlier leaves p95 **47.7 ms**, and removing two leaves **47.2 ms**;
the persistent p95 remains the central problem. Blocks 1-4 (460 frames)
had p95 60.4 ms; blocks 5-7 (465 frames) p95 38.2 ms; the last two
blocks (293 frames) p95 36.0 ms, still above budget after lower paging.

The next causal probe, if authorized for a subsequent run, is a bounded
QPC/TSC and submission-UID split of the existing HLE `DirectStorage Submit`
span into scheduler-mutex acquisition, lane submission and wake, joined
to exactly the same Present/frame IDs and card timings. The current code
releases the scheduler mutex before each worker executes its I/O; changing
queue order, lock type, or fences without a measured serial owner is
**NO-GO**. No such behavioral patch was made during this round.

## 2026-12-07 follow-up: bounded native allocation and frame-clock evidence

The working checkout remains `main` at `6c23ed99`; previous shared dirty
changes are retained. The native 60-fps target is still **IN_PROGRESS**:
the most recent confirmed gameplay base-frame p95 is 47.9 ms in the 0214
capture (925 intervals), not an A/B improvement over the 0145 p95 of
40.6 ms. FG SDK-generated frame counts do not establish display scanout.

An opt-in `VICTORY_FLIGHT_QPC_ANCHOR=1` records a QPC/TSC pair on the first
Present and every 64th thereafter. It makes no QPC call for this purpose
when disabled. The offline `scripts/capture/flight_qpc_join.py` refuses
uncalibrated or extrapolated associations, excessive clock brackets,
overlarge gaps and spans crossing base-frame QPC boundaries. Four synthetic
tests passed. The previous 0214 flight correctly fails this join because
it lacks two retained anchors: neither thread overlap nor an inclusive
DirectStorage span is an exclusive p95 contribution. Ring saturation may
still censor relevant samples even with sparse anchors.

`VICTORY_MIPS_KEPT_CAP=1` remains OFF by default. Its new bounded, periodic
quick-build counters distinguish idle retained bytes, cache hits/misses,
logical eviction bytes, cap evictions, and reloads confirmed by bounded
history. The history can miss older evictions, so reload count is a lower
bound. Pool occupancy is reported separately; eviction from the logical
mip cache is **not** evidence of physical VRAM or OS memory reclamation.
The production Store tests (5/5), GPU targeted Clippy and local diff
check passed; no fresh runtime memory delta has been measured.

The passive native VAD census now tracks committed/reserved spans and
appearance/commit deltas across walks by AllocationBase. A real Win32
negative test distinguished a reserved 1 GiB region, its 1 MiB committed
portion, decommit (not release) and final MEM_RELEASE. `VirtualQuery` does
not retain native allocation creation stacks, and mimalloc page probes
identify sampled pages only. Stale maker evidence, ABA base reuse,
unknown aliases and missing CPU/GPU lifetime/fences prevent claiming
ownership or reclaim. **Proven recoverable memory: 0 MiB.**

The LARP `16a6aa1` 3D thick-mip layout port remains **NO-GO**: its
`first_tail_mip` expectation conflicts with the existing independent
addrlib fixture for 16x16x64 SW_64KB_S. Do not modify production layout
or the fixture until a second independent console-layout oracle resolves
the discrepancy. The UTF-16/ANSI controls recovery is already integrated,
so it is not a new candidate to duplicate.

The historical null-write `0xc0000005` is a deliberate watchdog
termination after 30 stalled one-second heartbeat checks; its underlying
blocked owner is not yet known. Do not patch the title, or infer a
DirectStorage lock is at fault from temporally overlapping spans.

DirectStorage phase instrumentation, cross-crate gates, quick build and
any justified single gameplay capture are tracked as subsequent
verification, not as measured improvements in this section.

### Integration gate and one bounded diagnostic run

`VICTORY_DSTORAGE_SUBMIT_PHASE=1` now splits the existing HLE Submit path
into scheduler-lock acquisition, `lanes.submit`, and worker wake without
reordering those operations. It emits QPC/TSC-bracketed observations with
monotonic call UID through a bounded 512-slot ring and periodic reporting
off the caller thread. Its three named timeline spans reach the regular
flight recorder in Windows quick builds. These marks are **not** GPU
submissions, frame ownership, or exclusive frame time. The ring explicitly
reports overwritten entries rather than silently treating its samples
as complete. The switch remains OFF by default.

The Rust Present-anchor test first exposed the invalid selection of
present number zero by `is_multiple_of(64)`; a guard was added and the test
then passed. Targeted cross-tests passed: Present-anchor 1/1,
DirectStorage phase 2/2 including scheduler failure-to-recovery, and mip
Store 5/5. Python flight join 4/4 and capture runner 18/18 passed, as did
shell syntax validation. The capture runner was hardened to check the
initial PID, executable path, and process StartTime ticks before stopping
or sampling its process; a same-path replacement PID cannot be killed.
Workspace Clippy `--all-targets -D warnings` passed, `cargo xtask policy`
reported 604 files OK, `git diff --check` passed, and quick build passed.
The full Rust workspace test was **not fully green**: GPU 1023 passed,
one `watch::bits::parked_waiters_get_the_claim_after_release` failed on
the median wake-latency threshold (101.0311 ms); the same test passed
when repeated in isolation (0.62 s). Do not misstate that timing-sensitive
failure as a proven regression or claim a fully green workspace suite.
An independent workspace rerun excluding that test still failed a
different GPU test, `dirty::tests::a_resting_block_is_never_certified`
(`Copied(0, false)` versus `Waiting`); it passed when run alone.
Parallel-suite reliability remains unresolved rather than certified.

One diagnostic game run with the saved launcher panel and quick build was
attempted under `GAME_MAX_S=175`, with sparse flight anchors, DStorage
phase tracing and passive memory census. The runner stopped after 92 s
because the title watchdog terminated the game via its previously known
deliberate null write. It never reached the requested qualified 60 s QPC
measurement window: **no new p50/p95/p99 or A/B result exists**. The
last startup frame log observed 17 draws/frame, below the gameplay gate;
neither a stable gameplay scene nor valid base-frame p95 was established.
The private run directory is under `VICTORY_DATA_DIR/profile/` named
`native60-qpc-dstorage-1207-1207-0233`; no private captures, program
identifiers, dumps or images belong in Git.

The new DStorage reporter ran and emitted measured samples. In its last
reported 149-call batch, the retained p95 values were 0 us for lock
acquisition, 23 us for lane submission, and 17 us for wake. An earlier
512-call batch declared 145 lost samples. These values are **only the
retained observed calls**, with QPC quantization, opt-in overhead and no
matched base-frame boundaries; they do not prove the stalled title thread
or an exclusive p95 opportunity. Before the watchdog termination the log
also recorded repeated compute-pipeline wait timeouts at the existing
10-second cap. They merit independent causal investigation, not a
speculative lock or fence change. Three startup/freeze flight dumps were
preserved, one with 18 sparse anchors, but no qualified frame CSV was
produced: frame joining is therefore **NO-GO** in this run.

Read-only review of the compute wait found multiple 10-second waits for
the same still-Pending pipeline, with potential overlap across caller
threads; `Pending` does not distinguish enqueued, worker compiling or
worker stopped. The make path has a completion notification and a worker
rescue mechanism, but the captured log does not identify a failed worker
or a unique stalled title-thread dependency. The pre-watchdog timing is
compatible with, not proof of, a shared cause. Changing the wait timeout,
dropping compute dispatches earlier or adjusting worker scheduling is
**NO-GO** without worker-specific lifecycle/queue evidence and a visual
equivalence test. The first causal follow-up is passive per-Pending
queue/build start/completion correlation with heartbeat and title stack,
not another identical gameplay run.

The runner cleaned up safely, the capture lock was absent afterwards, and
no protected player release or external PGO binary was replaced. The
native 60-fps objective remains **IN_PROGRESS**.

## 2026-12-07 independent integration follow-up: queue ABI, wait age and memory gates

This follow-up starts from `main` HEAD `6c23ed99`, preserving every
pre-existing dirty change. The LARP comparison uses the real ref
`refs/remotes/larp-audit/main` at `16a6aa1ff575a852311550f4ecc712c8a19d0101`.
No previous measured p95 is reinterpreted as an A/B gain: the most recent
qualified base-frame p95 remains 47.9 ms in 0214, and no displayed
scanout p95 was established. The overall 60-fps target is **IN_PROGRESS**.

### Production functional port from LARP

LARP commit `e428eb9` includes queue suspend/resume methods that VIctory's
old and newer vtables lacked. `crates/victory-gpu/src/queue.rs` now maps
the corresponding old slots 21/22 and newer slots 23/24, invokes the
existing `host::settle_for_present()` on suspend, and returns success on
resume. This reuses the already implemented GPU settle path instead of
editing the shared `host.rs` or inventing a new fence policy. A synthetic
vtable test verifies both layouts. This is a **functional compatibility
port, not a measured FPS improvement**; a game-level shutdown/suspend
validation is still outstanding.

### Pipeline waiting and concurrency investigation

In `pipeline/make.rs`, the optional WAIT_ONCE logic can derive its front
queue age from a queued pipeline already completed synchronously before a
worker popped it. The age then represents stale completed work rather
than a worker backlog and can classify a newly requested material
pipeline as `Skip::Behind`. A narrow correction filters completed front
entries and refreshes the cached hint upon synchronous completion;
the associated synthetic test exercises an old refused head and a young
pending request. The change does **not** alter worker scheduling, GPU
fences or the existing compute wait timeout. Any speedup or picture
improvement remains unmeasured until a controlled comparable run.

Two previous workspace-suite failures, a parked waiter latency threshold
and a dirty retry timestamp oracle, were examined separately. The tests
were updated to avoid relying on OS scheduling latency: a test-only
handshake now observes entry to the contested claim path before release,
and the retry test re-bases its simulated deadline after a fresh event.
No production wait/dirty synchronization was changed. These revisions
still require the current follow-up's Rust gates before being described
as validated.

### Native memory owner and LARP RAM claim

The 0214 census observed eight 1-GiB private reservations with about
5,734 MiB committed and 4,890 MiB sampled valid, 49 positive mimalloc
probes of 128 among four reservations, and zero exact or range matches
with seven XMem creations. The 0233 crash run has no equivalent complete
VAD census, so no longitudinal lifetime conclusion can be drawn.
`VirtualQuery` does not expose the native creation stack and sampled
mimalloc pages cannot establish ownership of an entire reserve. Without
proven live object, alias mapping, CPU/GPU readers, fence and retirement
path, **safely recoverable memory remains 0 MiB**.

An independent bounded triage found the stream pager's 1,600 MiB all
committed and handed out with no resting slack, the send path at
314 MiB committed (its earlier lean optimization is already in use),
and staging spare capacity below 160 MiB. Texture upload arenas held
2,045 MiB committed against 1,499 MiB valid, but this difference is
**not free space**: submissions and GPU readers can still own those
arenas. The data do not prove a ≥512 MiB safe OS/GPU release. No
VirtualAlloc/NtAllocate hooks, decommit, speculative PSO eviction or
memory reclamation was introduced. The approximate 10 GiB LARP/VIctory
difference remains unexplained causally across matched configurations.

The prior 3D mip tail port remains NO-GO against the addrlib oracle;
UTF-16 controls, sparse/texheap, cap counters and capture process
identity guards are already integrated and were not duplicated.

Integration gate results and any new valid gameplay measurement must be
recorded separately below; the existence of changes and synthetic tests
alone does not constitute a performance result.

### Integration gates and bounded runtime decision

The four focused GPU tests passed after integration: the production
`completed_requested_head_does_not_drop_a_new_material_wait` regression,
the `suspend_and_resume_have_their_slots_in_both_queue_tables` ABI test,
and both formerly timing-sensitive `parked_waiters_get_the_claim_after_release`
and `a_resting_block_is_never_certified` tests. The first two tests exercise
the new production behavior; the latter two exercise revised test oracles.

The standard parallel `cargo test --workspace --locked` did **not** pass:
the GPU crate had 1,023 passed, 3 failed and 50 ignored. The failing
tests were `a_carried_asking_leaves_no_write_unnoticed`,
`a_thread_beside_leaves_the_journals_one_asking_alone` and
`askings_beside_each_other_answer_under_their_own_numbers`. Each passed
when repeated alone. A single bounded serial GPU run
(`cargo test -p victory-gpu --lib --locked -- --test-threads=1`) was
**green: 1,026 passed, 0 failed, 50 ignored**. This is consistent with
test interference under parallel execution, but does not prove that
production journal/write-watch concurrency is flawless; the parallel
workspace gate remains not green. Re-running without changing a causal
invariant would add little evidence.

`cargo clippy --workspace --all-targets --locked -- -D warnings` passed,
`cargo xtask policy` passed (604 files), `git diff --check` passed,
and `cargo build --profile quick --locked -p victory` passed. The new quick
build contains the queue and wait-age corrections; protected player
release/PGO executables were not replaced.

No new gameplay capture was launched in this follow-up. The previous
0233 capture aborted under the title watchdog before reaching the draw
gate, with multiple still-Pending compute builds. Neither new production
patch addresses that known startup obstruction or proves a faster base
frame: rerunning the same scene without worker lifecycle evidence would
repeat a known inconclusive and potentially crashing experiment. The
next high-impact causal instrument must distinguish per-Pending request,
queue handoff, actual worker compilation start/completion, notification
and title heartbeat, and retain QPC-calibrated coverage before a
controlled ≤200-second gameplay attempt. No FG SDK count may be treated
as displayed scanout.

## 2026-12-07 next integration: queued compute boost, placed-texture cache and upload lifetime

The following is a **new** source and implementation round, starting from
the unchanged `main` HEAD `6c23ed99` with the prior dirty work intact.
The upstream source is `refs/remotes/larp-audit/main` at
`16a6aa1ff575a852311550f4ecc712c8a19d0101`; previous ports are
neither reverted nor re-applied.

**Compute/scene waiting:** `pipeline/make.rs::wait_for_worker` previously
waited for a worker without calling `note_starved`, whereas the ordinary
material wait calls that routine to signal the existing pool of extra
pipeline workers. Now an unfinished compute or scene wait that has
lasted at least 100 ms signals starvation using the same bounded
mechanism after a wait wake-up (the loop has an existing ≤1-second
polling interval). The code preserves the absolute 10-second deadline,
the title's watchdog, the original pending/failed/ready outcomes and
all GPU ordering. A two-waiter, refused-build recovery test was added
against the real `Pending`/`wait_for_worker` implementation. This is a
source-level production fix for an omitted worker-wake path, **not proof
of the cause of the 0233 watchdog** and not a measured p95 reduction.

**Real LARP port `1b3a83d`:** `resource.rs::texture_at` has a
`VICTORY_TEXTURE_AT_CACHE=1` opt-in bounded thread-local lookup cache
(16,384 successful entries maximum per thread, default OFF). It
preserves `VICTORY_PLACED_FILLER` key canonicalization and the original
registry/diagnostics behavior, never caches unsuccessful creations,
and falls back to the shared registry for nested invocations. The
append-only resource registry retains the resource identity throughout
the process; host texture eviction is separate from that identity.
The new tests exercise cache hit/miss/canonical key/limit/reuse and
the real table result; no p95 or resident-memory saving is claimed.

**Parallel Rust failure investigation:** the three watch journal tests
that failed when run in parallel were already protected against *each
other* with `ASK_ONCE_TEST_LOCK`. However other watch mapping tests
modify the global journal/carry-break state outside that same lock.
In particular `title_memory_changed` can invoke `carry_break` for a
concurrent mapping event and invalidate a test's outstanding carry.
That supports possible cross-test interference but does not settle
whether any production race exists; no speculative lock reset or
global journal change was made. DirectStorage LARP `a9a94f5` was
also verified already integrated: fairness-bound bypass, staging
release and their production tests are present locally (with a
stronger `(lane,sequence)` identity check). No duplicate port.

**Native memory attribution:** mimalloc's upstream C v3 uses 1-GiB
default arena reservations on 64-bit systems; this makes the eight
private 1-GiB VADs a plausible allocator hypothesis, but the observed
49/128 positive page probes across only four reservations still do
not prove that mimalloc owns all eight. The 0214 sample contained
about 5.7 GiB committed and no matching XMem ranges; 0233 contains
no matching longitudinal VAD samples. A Win32 real negative control
verified that MEM_DECOMMIT leaves a 1-GiB reservation present and
MEM_RELEASE removes it. OS reclaim remains **0 MiB proven** pending
specific live resource/fence retirement evidence.

The optional mip-upload retirement investigation is handled separately
below when the fence/reader proof, targeted tests, and new gate results
are known. Do not infer returned OS memory from a released COM reference.

### Final integration gate and qualified gameplay capture: 0305

The `VICTORY_MIPS_UNSENT_REAP=1` production path is now implemented in
`mips.rs:1626-1713,1725-1760,2723-2763` (default OFF). The original
`level_image` and bounded retirement scan share the exact fence condition
`sent != 0 && host::submissions().1 >= sent`. The scan visits no more
than 64 live-generation slots per submission under the existing MIPS
mutex, removes each completed `Loading.unsent` clone once, and passes
the buffer to `host::retire_resource` *after releasing that mutex*.
GPU copies and fence accounting remain unchanged; an incomplete upload
or one not yet sent still retains its CPU-readable memory. A finite
rolling aggregate reports holders, unique COM identities within the
sample, logical buffer capacities, completed holder references and
cumulative releases. These are not distinct OS allocations or returned
physical bytes. Four targeted tests passed: exact fence, no upload/
failure and later CPU read, destruction outside mutex, 64-slot bound
and generation reuse. The prior dirty kept-mip cap and its tests were
preserved untouched.

The other new targeted tests passed: compute two-waiter failure/recovery,
the LARP placed-texture cache with canonical hits/misses and bounded
eviction, the real WARP placed-texture identity test, the earlier
completed queue-head regression, and two DirectStorage phase tests.
The new **parallel** `cargo test --workspace --locked` completed with
exit 0, including GPU **1,032 passed, 0 failed, 50 ignored** and HLE
**248 passed, 0 failed, 3 ignored**. This run did not reproduce the
previous three journal/write-watch test failures; those remain a
possible test-interference limitation, not a proven production fix.
Workspace Clippy with `-D warnings`, asset policy (604 files),
`git diff --check`, and isolated quick build all passed. Clippy initially
detected needless borrows and an unnecessary `mut` *in the new resource
cache test*; both were corrected and the gate rerun successfully. The
quick exe SHA-256 is
`de14bcfc325e9b9afe349c4413bb1b88c245902f3449d111ce4e3d5f7d80f5b4`.
Protected release and PGO binaries were not replaced, and no commit
or push was made.

One exclusive, draw-gated **real game** confirmation was completed:
`profile/native60-integ-reap-cache-1207-1207-0305` (private data folder),
`PANEL=1`, quick non-diagnostics, `GAME_MAX_S=175`, AT=90 and
MEASURE=60, with QPC frame diagnose and sparse flight anchors. The
saved launcher was **Series X, 2560x1440, DLSS Performance preset E,
LOD 0.3, FG 2x ON, Reflex Boost, ambient 1.5, frame interval 16.667ms,
windowed**. The world passed the recent-draw gate, with a median
**4,714 draws/frame** during the window. It produced **2,363 real
base-frame QPC intervals** (zero batch fallbacks): p50 **25.4ms**
(39.4 base FPS at the median), p95 **33.2ms**, p99 **37.7ms**,
p99.9 **44.2ms**, max **45.9ms**. **2,274 of 2,363** intervals (96.2%)
exceeded 16.667ms. No crash, device removal or recorded freeze.
The F1/UI frame-generation count around 79 FPS is an SDK figure,
not measured scanout. PresentMon/ETW display were not run;
**displayed p95/p99 remain unmeasured**. A daylight screenshot showed
no obvious missing world geometry or black skin in that single view,
but cannot validate nighttime faces/fog or visual parity across a run.

The post-window memory snapshot was resident working set **16.93 GiB**,
private **11.06 GiB**, process commit **23.07 GiB**, dedicated GPU
**8.23 GiB** and shared GPU/PC **2.31 GiB**; these overlap and cannot
be added. The two VAD walks within the same live run both observed the
same eight private 1-GiB reservations: at 06:07:35 UTC they summed
**5,749 MB committed / 5,027 MB valid**, and at 06:08:35 UTC
**5,773 MB committed / 4,972 MB valid**; both had **52/128** sampled
mimalloc-positive pages. This is observed one-minute continuity,
not a retrospective native allocator stack, a proof of ownership of
the entire reserves or a reclamation receipt. Windows-visible OS
memory **actually recovered: 0 MiB demonstrated**.

With eager mip retirement enabled, logs reported 410 sampled holders
across four unique 32-MiB COM buffers on an early rolling scan;
282 holder references were queued for safe retirement in that sample.
The late aggregate reported **14,550 cumulative holder references**
retired; a later sample counted only one 32-MiB COM identity. Refs may
share the same backing allocation and the driver may retain memory;
neither 14,550 references nor sampled capacity is a measurable OS
commit reduction. A matched in-run OFF/ON memory A/B and last-clone
accounting would be required before any memory-saving claim.

Startup did contain a separate paging-related perf drop at 32-42s,
including 1,010 process hard faults and a 1,677ms maximum *outside*
the accepted window. The steady 42-102s warning reported list
translation as the aggregate dominant phase, with no pipeline waited
for in that warning and only 13 reported process hard faults. One
queue-behind waiting warning and two Streamline `Out of order frame`
warnings remain open, despite no crash or freeze. No 10s compute
Pending stall was reported in this run, but it cannot be attributed
causally to the worker-starvation patch without matching controls.

The offline `flight_qpc_join.py` matched retained **same-frame** submit
spans to base QPC intervals on three independent flight dumps: at-3
10,182 spans/4 anchors (3,624 unanchored), at-4 7,571 spans/3 anchors
(5,954 unanchored), at-5 10,011 spans/4 anchors (3,706
unanchored); zero crossing accepted. `submit: refreshes ahead of
writes` p95 within retained spans was **2.43/2.49/2.35ms**;
write-watch asking **0.86/0.86/0.82ms**; gather **0.19/0.19/0.18ms**.
These are **individual-thread sampled spans**, not additive exclusive
base-frame critical path or GPU busy. The submit flight tail is
partial/censored, and an attempt to match compute waits retained zero
such spans; absence in the ring is not proof of no waits. GPU engine
busy and scanout were not measured.

The new p95 **33.2ms** is numerically lower than the earlier 0214
**47.9ms** and 0145 **40.6ms**, but scene, timing, startup state,
instrument overhead and enabled switches differ: **NO matched A/B
speedup is claimed**. The closest next bottleneck is the sustained
list-translation/host-submit CPU wall, including refresh and write-watch,
with a separate GPU busy measurement required to establish exclusive
headroom. Do not restart blind captures or change shader/LOD quality.
The native 60-FPS p95 <=16.667ms objective remains **IN_PROGRESS**.

## 2026-12-07 further integration: bounded pipeline stream and CRT read ordering

Source remains private `main` at `6c23ed99`, with every shared dirty change
preserved. The latest qualified gameplay is still 0305 (base p95 33.2ms,
not a matched A/B). No player release/PGO binaries, title watchdog,
GPU fences, or launcher quality settings were changed in this round.

**New real LARP port:** upstream `refs/remotes/larp-audit/main` at
`16a6aa1`, commit `bd86052`, accepts a final pipeline BLEND subobject
with 332 actual bytes (normally 336 padded) or a final SAMPLE_DESC with
12 actual bytes (normally 16 padded). `victory-gpu/src/pipeline.rs`
now checks stream extent/overflow before dereferencing shader or host
graphics fields, allows exactly these missing *final* padding bytes,
and rejects short data bodies, missing internal padding and unknown
subobject kinds. Its real `create_stream` entrypoint test passes for
padded/unpadded finals, error cases, overflow and error-to-success
recovery. This is a functional correctness port, **not an FPS win**.
The separate upstream 3D mip-tail layout remains NO-GO against addrlib.

Two post-0305 source changes require a new quick build: XMA packet-bit
packed reads and next-frame fast parsing passed two differential tests
against the former bitwise implementation, including truncated EOF and
packet boundary cases. The new `victory-hle/src/modules/files.rs`
`fread` TLS scratch path reads up to 1MiB per kernel/CRT operation and
copies only returned bytes into title memory with write-watch notices.
Review caught that multiple CRT reads could interleave with another
caller using the **same FILE***. The implementation now uses one CRT
`_lock_file` across all chunks with `_fread_nolock` inside and RAII
`_unlock_file`, preserving per-call stream ordering without holding a
GPU kernel-write guard during the CRT read. Three real CRT/Win32 tests
passed: >2MiB/partial EOF, error-then-new-stream recovery and concurrent
two-thread 3MiB reads from one shared FILE*. No p95 gain is claimed,
and the tests do not prove all possible lock-order interleavings.

The ignored offline XMA microbenchmark was run explicitly on this host:
300,000 identical synthetic 15-bit reads took 56.8778ms via the old
bitwise path versus 4.6637ms via the packed path in the test build,
with matching result checksum. This is a microbenchmark of one parser
operation in a debug test binary, **not an end-to-end audio/CPU-frame
or native-p95 speedup**.

**Bounded re-analysis of retained 0305 flight at-5:** four authentic
QPC/TSC Present anchors cover 192 base-frame intervals with a usable
calibration for selected spans. `translating a list's calls` contributed
60,733 *fully contained* sampled spans; 338 cross-frame and 59,295
unanchored spans were excluded. The **cross-thread wall-time union**
(not sum) within sampled frames had p50 18.638ms / p95 25.026ms;
the separate sum of *parallel CPU work* had p50 76.004ms / p95
103.186ms. These numbers are **not exclusive critical-path latency**.
`submit: refreshes ahead of writes` wall union had p50 5.397ms / p95
8.281ms (1,087 matches), and `submit: asking the write watch` p50
1.813ms / p95 2.471ms (1,093 matches). Those overlap other stages;
they cannot be added, and removing a phase need not reduce base p95 by
its wall occupancy. The trace is partially censored and GPU engine busy
is UNMEASURED. The 0233 DStorage startup lock spans had no qualified
frame CSV, so speculative lock/fence changes and causal watchdog claims
remain NO-GO pending a proven serial dependency.

Across the 192 frames with all four selected phase categories retained,
simple Pearson correlations between actual base-frame intervals and
union wall time were 0.741 for list translation, 0.564 for submit
refresh, 0.559 for write-watch asking and 0.681 for landing card-memory
copies. These positive associations refine prioritization but **do not
isolate causation**, because title load, stage overlap and censoring
can jointly vary with frame time. No predicted exclusive delta follows.

**RAM outcome:** 0305's eight private 1GiB VA reservations persisted
across walks; their per-base committed bytes were 5,749 -> 5,773MiB,
sampled valid 5,027 -> 4,972MiB. `mi_is_in_heap_region` identifies
sampled allocator pages, not entire reservations or last owners.
14,550 retired mip upload COM holder references are not OS allocations
returned, and aliases/CPU readers/GPU fences/last holder are unproven.
**Safe recoverable memory proven: 0MiB**; no >=512MiB reclaim GO.

New global Rust/Clippy/policy and quick-build receipts, and any distinct
single game-level confirmation, must be recorded separately after
they finish. The native 60-FPS p95 <=16.667ms target remains
**IN_PROGRESS**.

### Final gates and single new functional gameplay confirmation: 0918

All new integration gates completed with **exit 0**: targeted production
pipeline, XMA differential and CRT/Win32 fread tests, full
`cargo test --workspace --locked`, workspace Clippy `--all-targets`
with `-D warnings`, `cargo xtask policy` (604 assets checked), and
`git diff --check`. Python regression counts: anchored QPC join 4/4,
capture runner 18/18. No shared files were reset, committed or pushed.
The new isolated `cargo build --profile quick --locked -p victory`
produced SHA-256
`233867f610a333fce3fca67aa4db5b290445d9f63524aefd620eb68748fafd70`.
The capture copied that same quick executable; no release/PGO build or
replacement command was run.

Exactly one bounded new **functional** real-game smoke capture was
performed using the hardened exclusive runner, no elevated ETW or
PresentMon, `GAME_MAX_S=170`, PANEL=1/QUICK=1, AT=90 and MEASURE=60:
private profile `native60-larp-pipeline-fread-1207-1207-0918`.
The saved launcher and process matched Series X 2560x1440, DLSS
Performance E, LOD 0.3, FG 2x ON, Reflex Boost, ambient 1.5,
16.667ms windowed. The old native60 *reference switch* reports a
mismatch against its separate `m`/LOD1/FG OFF measurement preset;
that does not mean the user's saved panel changed.
The real-world draw gate passed (median 4,539 draws/frame), with
2,215 QPC base intervals (zero batch fallbacks): p50 27.1ms, p95
34.8ms, p99 38.7ms, max 44.5ms; 2,178/2,215 (98.3%) were slower
than 16.667ms. There were no crashes, device removals, or completed
250ms freezes in the capture; two >100ms intervals occurred between
world start and shutdown, outside the qualified-frame summary.
Two Streamline out-of-order-frame warnings remain, and the two
perf-drop windows included initial paging plus later aggregate list
translation; no new error kinds against 0305. FG SDK reported 2x
output counts, **not** actual display scanout. GPU busy and displayed
p95/p99 remain UNMEASURED.

The post-window process snapshot was resident working set 18.52GiB,
private 12.64GiB, process commit 23.86GiB, dedicated VRAM 7.40GiB
and shared GPU/PC 3.54GiB (overlapping measures, not additive).
The single inspected daytime screenshot retained geometry, the
character and visible skin shading without an obvious new artifact,
but cannot establish nighttime faces/fog or full image parity;
the QA JPEG was stored only alongside private capture data. Capture
lock was released and no game/compiler process remained.

Compared numerically with 0305's p95 33.2ms, this new p95 34.8ms
is **not** a qualified A/B regression or speedup: opt-in switches,
runner memory state, phase coverage and other launch conditions
differ. The purpose was integration/recovery safety. Memory physically
reclaimed with provenance remains **0MiB**. No new safe, exclusive
CPU/GPU optimization for the remaining ~18ms of p95 budget was
proven; **60 FPS native p95 <=16.667ms remains IN_PROGRESS**.

**Post-capture harness hygiene fix:** `report.py` had imported
`preset_audit` under `python -I` (isolated paths but bytecode writes
still enabled), generating an untracked `__pycache__/*.pyc` and a
transient asset-policy failure. The exact new file was moved intact
to a private folder of this capture rather than deleted; it was never
staged. The four Python invocations in `scripts/capture/capture.sh`
now use `python -B -I`, which suppresses bytecode generation without
altering helper arguments or capture/runner lifecycle. An offline
regression in `test_capture_gameplay.py` checks all four calls and the
report invocation. **19/19 capture tests**, Git Bash syntax check,
policy **604 files OK**, and `git diff --check` all passed after
this script-only patch. The previous Rust workspace/Clippy receipts
remain valid because no Rust code changed after them; no second game
capture was launched.

## Long-session RAM/VRAM policy follow-up (2026-12-07)

Reviewed actual upstream `7c24b49b` and adapted four policies rather than
replacing the local renderer or reducing the title's streaming budget.
All new experimental policies are opt-in, with launcher defaults unchanged.

| Upstream | Local adaptation | Enable before launch |
|---|---|---|
| `e15cd818` | Optional card-local shadow admission uses available physical RAM; unset, invalid or zero disables the query, unavailable sample allows admission. Mandatory uploads and CARD_ALL fallback unchanged. | `VICTORY_HOST_RAM_FLOOR_MB=768` |
| `ed3d31d0` | Idle snapshot buffers: at most 64 MiB aggregate capacity while host pressure is active, respecting the existing configured count. On borrow/return, discard excess outside the pool mutex. Active snapshots and normal 512 MiB/largest-buffer policy unchanged. | `VICTORY_SNAPSHOT_PRESSURE_CAP=1` |
| `e1594294` | Existing opt-in per-keep idle mip LRU ceiling gets an explicit MiB override (0 drains idle entries, invalid falls back to target/24 clamped to 128–512 MiB; no budget keeps none). Existing pressure and fence retirement still apply. | `VICTORY_MIPS_KEPT_CAP=1`, optional `VICTORY_KEPT_MIPS_MB=256` |
| `6308c71d` | HIGH on committed RT/depth, depth twins, HUDless FG copies and real sparse/card buffer heaps; elevated on committed UAV textures and physical BAR heaps; LOW on physical system-memory buffer heaps; sampled textures retain NORMAL. Existing unified BVH heap HIGH unchanged. | `VICTORY_RESIDENCY_PRIORITY=1` |

The WDDM API is best-effort and applies only to a successful committed
allocation or explicit physical heap, never an individual placed/reserved
resource. SDK allocations, diagnostic FG check textures and dedicated
committed host staging/UAV buffers are not included in this subset. The
large host module is already close to the asset-size policy cap. A refused
priority hint is not an allocation failure. Priorities affect eviction
preference, not the number of allocated bytes.

The snapshot bound is enforced on subsequent pool activity, not by a
background sweep of an untouched idle pool: the existing sweep can run
under the submission lock, and dropping large allocations there would add
unmeasured submission latency. The nominal cap difference is
448 MiB; neither that difference nor the capacity of discarded vectors is
measured physical RAM returned to Windows. The physical RAM gate may
increase PCIe traffic and CPU snapshot/commit costs if it refuses an otherwise
useful card copy. Mip eviction can lead to later reloads. These tradeoffs
require matched A/B captures before changing defaults.

No duplicate port of the spare upload pool policy was added: existing
once-per-second reclaim, sized empty-block bounds and fence retirement
already cover the local architecture. Per-heap descriptor cleanup, ownerless
view bounding, mimalloc and DirectStorage worker caps are already present.
No proven local equivalent of the remaining upstream descriptor padding
leak, named-object map or draw-owned slab leak was found. A partial heapfeed,
dynamic PSO eviction, and the title-specific range-allocator lock change are
not safe without additional coherency, lifetime or title-contract evidence.
Upstream RAM claims are not matched measurements on this renderer.

Initial GPU suite: 1,059 passed, 50 ignored, zero failures. After adding
the explicit physical-buffer heap classifier, the seven residency tests
passed; the hardware test explicitly confirmed all three priority hints
were accepted by D3D12 for a real heap and committed UAV allocation.
The Python frame analyzer passed all 27 tests. Final `cargo test --workspace
--locked -- --test-threads=4`, both workspace Clippy modes (all targets,
with and without all features, warnings denied), and `cargo xtask policy`
all exited 0; policy checked 608 files.
No gameplay, player binary replacement or quality change is part of this
implementation-only round; native p95 and long-session commit recovery remain
unverified in live use.

## Exact NVIDIA release v1.2.4 audit (2026-12-07)

The official NVIDIA release points to `00af3db5`, published at 17:31 UTC;
v1.2.3 points to `eb85fe36`. Both tags were fetched as audit refs. There
are 207 commits reachable from the new tag but not the old one (including
merges), and the tag is not an ancestor of the previously audited main
tip `7c24b49b`. Thus a main-only audit is insufficient. The release notes
describe 47 reviewed PRs and a functional RTX 3070 Ti run, not a matched
gameplay FPS A/B. The source changes include a full shader-cache rebuild.

| Change actually in v1.2.4 | Local decision |
|---|---|
| `f9ca48bb` | Port: `Lanes::submit` drains pending commands in place, preserving allocation capacity, sequence, status handling and publication. Retains high-water memory by design. |
| `d30dae38` | Port: monotone cursor over the sparse RT instance table; producer and consumer enumerate the same job vector in ascending order. Linear work rather than a repeated scan; no ownership changes. Host RT is opt-in, so no normal-preset FPS claim. |
| `dc8fb7bd` | Selective port: tag the existing open-addressed BDD unique slots with high hash bits, preserving node IDs, probe order, equality and memo policy. Differential old-lookup oracle checks numbering and all nodes. The upstream 27–34% translation CPU reduction is for a much larger change set, not this component or gameplay FPS. |
| `bc0ba8de` | No wholesale port: local texture layouts also support XOR swizzles and distinct validation. A macro-tile path needs separate differential full-buffer tests with these layouts. |
| `81f6c0ec` | No direct replacement: local clamp already accumulates by group, uses a different budget layout and REST policy; preserve refusal semantics and diagnostics. |
| `04020574` | Existing upload queues already signal their fences immediately after submission and run during prep; no speculative reordering. |
| `3bf768cf` | Changed-root-word-span path is not equivalent to the existing full-parameter dedupe; requires complete invalidation audit and measured gain. |
| `ecbd66eb`, `111bb0da` | Warm manifest/catalog/shared state differ from local cache identity, pipeline lifetime and persistence. No unproven PSO retention or eviction changes. |
| `ea831c54`, `1045aa35` | Existing disjoint-copy proof partially covers this; further direct streaming allocation removal has all-run planning census p95 2 us, max 74 us (not qualified gameplay). Not a meaningful native-p95 lever. |
| `fbe7875b`, `0e17413b` | Local range merge already has in-place alternatives; no matching second clock-lock acquisition. |
| `8d824aba` | Drive-mask bypass would only affect unmounted host drives, not the known mounted title paths; no measured call mix. UNC/verbatim/root-path correctness requires separate tests. |
| `00779b82` | Wave32 pixel lane fix for wave64 hosts, not a Windows NVIDIA wave32 FPS lever; not merged in this round. |

An additional upstream change, `39909649`, corrects the logged FPS headline
from a last-second sample to a weighted multi-second aggregate. This is
telemetry, not improved execution. Local comparisons must use actual QPC
frame intervals rather than those headlines. The explicit no-budget mip
override `524087cb` was not adopted: local policy deliberately fails closed
when the video budget is unavailable. Sample Series X launcher diffs only
change the displayed fork name; they do not establish identical effective
runtime settings between builds. No title assets, game logs or private
addresses are part of this audit.

The three selected ports have focused differential/production-path tests;
all three passed. The full workspace test command passed, including GPU
1,061, shader 443 and HLE 253 tests with zero failures. Initial Clippy
flagged the placement of the new RT test module; it was moved to the end
of the file without changing production logic, its targeted test passed
again, and both workspace Clippy modes (all targets, default and all
features, warnings denied) and asset policy (608 files) exited 0.
No game or player executable build was authorized for this comparison.
The full release performance gap remains unmeasured on the local hardware;
no improvement in native p95, memory or gameplay FPS is claimed.

## Three v1.2.4 hot-path follow-ups (2026-12-07)

Four workers, disjoint file ownership, preserved the previous parity
patches and added these narrow adaptations:

- `bc0ba8de`: `texture.rs`, `VICTORY_TEXTURE_MACRO_WALK=1` (off).
  Four adjacent 16-byte rows of a thin non-XOR pattern are one 64-byte
  tiled line, proved from the existing shared pattern. Copy directly in
  macro-block order with safe slices, without extra staging. Keep the old
  walk for XOR, thick/volume, MSAA, mip tails and incompatible edges.
  The differential test compares complete buffers and errors (all listed
  swizzles, element sizes, odd pitch, array slices, BC, mip chains,
  malformed inputs); explicit eligible-case assertion prevents a vacuous
  fallback comparison. Passed. Release-mode synthetic 8 MiB standard
  texture benchmark, ABBA, medians of 15 useful samples per block:

  | Macro walk | Detile us | Tile us |
  |---|---:|---:|
  | off | 335.2 | 453.1 |
  | on | 195.5 | 192.8 |
  | on | 172.8 | 168.0 |
  | off | 288.8 | 592.3 |

  Mean of the two block medians: detile 312.0 to 184.15 us (-41.0%),
  tile 522.7 to 180.4 us (-65.5%). This is only a synthetic cache-locality
  throughput receipt, not streaming critical-wall or frame p95. The
  actual title's fraction of compatible layouts has not been measured.
- `81f6c0ec`: `indirect.rs`, `VICTORY_INDIRECT_ALL_FIT=1` (off). Local
  shader already charges one CAS per group; this port pre-sums with
  sticky saturation at BUDGET+1 and takes the all-fit path only after
  successful charge (or all-zero costs). For partial groups the original
  REST order remains, including refusal and largest-cost words and census.
  No new barriers, no budget-layout change or clamp bypass. The group
  competition oracle permits only legal group orderings and checks all
  16 budget words and full active record strides. The targeted hardware
  test passed (0.81 s). Extra pre-sum may cost
  more on partial groups; no GPU time receipt yet.
- `dc8fb7bd`: `emit/lower.rs` now reuses retry-invariant phi/definition
  maps, lazy reader/descriptor indices and all-lane block facts per
  lowering invocation. Immutable lookup-only maps use exactly the old
  builders; missing-phi retry data stays separate. Fresh-index oracle
  compares emitted bytes, metadata, error or retry on synthetic inputs.
  `emit/mod.rs` independently adds `VICTORY_WAVE_DEEP_REUSE=1` (off) for
  the deep skip form, even its refusal, in the same proof scope when a
  last-resort retry may reuse it; diagnostics keep old behavior. Tests
  exercise the production memo helper. These three targeted shader tests
  passed. Existing reader indexing and tagged BDD are not duplicated;
  upstream live_edges and first-round widen reuse were not ported because
  local join propagation and waterfall-proof scopes differ. No change in
  cache identity rules (source changes require retranslation); no measured
  local translation speedup or complete corpus comparison.

The full workspace test command passed: GPU 1,062, shader 446, formats
71, HLE 253 passed, zero failures; both Clippy workspace modes with
warnings denied and asset policy (608 files) passed. The optimized
formats-only benchmark did not build or replace the player executable.
No launcher default, title asset, player or PGO binary change; no game
run or gameplay claim. Existing p95 goal remains open.

## Integration review before player build (2026-12-07)

Reviewed the day's changes from `6c23ed99` through `cd4769a4` and the
uncommitted parity follow-ups, with four independent subsystem reviews.
Two concrete findings were addressed before the next player build:

- `xasync.rs`: a provider reentering its own synchronous cleanup could
  wait for itself after the call became discoverable during completion.
  Track the completing thread, return pending for that thread's blocking
  status query, and reject scheduling or dispatching work already known
  to be completing. Other threads still await terminal publication. This
  does not redesign the pre-existing cross-thread provider contract.
- `pieces.rs`: refuse an unreadable initial upload instead of publishing
  a piece with incomplete bytes. The normal retirement path removes
  only that generation and the caller keeps its system address. Failed
  reservations only debit their own drain epoch. Later fills keep the
  existing behavior; they need separate recovery semantics.

Review limits: retrying the same requested mip level after a failed
upgrade is not proved to reload missing levels; the existing old-texture
fallback is retained. Reflex queue overload, complete shader-corpus
identity, and live memory/FPS improvements remain unverified. The
experimental memory, macro-walk, clamp and deep-form switches remain
off by default. The review did not authorize a game run or public release.

Final offline review gates passed: three initial-upload regressions and
the reentrant-cleanup regression; full locked workspace tests (GPU 1,064,
HLE 254, shader 446, formats 71 passed, zero failures); both workspace
Clippy modes with warnings denied; asset policy (608 files); 54 Python
regressions and the launcher logging regression. These are correctness
checks, not a live gameplay performance or long-session memory result.

## LarpCity main and open branches (2026-12-07)

Reviewed against upstream `ec5e99e4` and the existing private checkout.
The previous crash-recovery work is preserved, not replaced by upstream code.

Adapted ports:

- `d165fd6`: 64-byte resource description 1 ABI, correct allocation-query
  stride, canonical descriptor keys and preservation of console color formats.
- `bf9a1d7`: sparse unmaps order after already-submitted pieces copies.
- `e60de8a`, `11fa6ff`: global-memory UAV barrier classification and checked
  signature row bounds before allocation (no arbitrary 32-row cap).
- `5e6f497`, `4869b47`: checked TLS relative calls and XMA end sentinel.
- `7d92e86`: diagnostic realloc accounting removes the old record before
  realloc and restores it on failure.
- `47b5bf7`: optional 2 MiB retained texture scratch cap, not a read limit.
- `54bf91a`, `5c43fe6`: optional exact fixed-function state deduplication and
  depth-bounds interface caching; no viewport/scissor or broader state changes.

Not imported wholesale: `dc45c3f` duplicates host descriptor validation and
could reject console layouts; `709f863` is covered by existing checked CLWB
arithmetic. `a076d7a` and the other readback scratch path lack corresponding
idle arenas in this implementation. `dba3c97` is adapted below without its upstream release semantics;
`f8b7c25` overlaps existing specialized retirement and would change locking.
`d964563` cannot safely use the local wait-cut predicate to skip lists;
`5807999` and `16e056f` diverge in submission/worker lifetime and ordering.
`2502e45` lacks bit-exact proof for the local translator. `7c24b49` needs
independent verification of title lock/entry facts before any hook.
The native frame-generation and HDR branches do not directly apply to the
Streamline proxy. The legacy scaled UI target has neither per-present SDK
lease ownership nor the required fitted-plane reconstruction. The existing
optional tag guard remains; no unsafe shared-target handoff was introduced.

The fixed-state deduplication and texture scratch cap remain off in code
but are now enabled in the shared launcher defaults at the owner's request.
`VICTORY_HEAP_KEEP_SPARSE=1` is a separate opt-in, fixed at heap creation:
allocate stable 64-slot ownership pages lazily, using the same per-slot mutex
or atomic pin as before. The free-slot sweep skips missing pages and the
prefetch only touches resident pages. The upstream eager release on slot
return is not imported: a returned slot retains its resource until rewrite
or the existing two-pass null sweep, with unchanged retirement fences.
Pages remain until heap destruction; full occupancy adds directory overhead.
No quality setting, game launch, or player executable replacement is part of
this source integration. No frame-time, physical-memory or crash-cure claim
follows from these code changes alone.

Offline gates: locked workspace tests passed (GPU 1,073, HLE 254, shader
448, formats 72, loader 56, and the remaining suites); diagnostics GPU
1,172 passed, zero failures. Both workspace Clippy modes with warnings
denied, asset policy (608 files), and diff whitespace checks passed.
Test logs are outside the repository in `issues/larpcity-ports-20261207`
under the local data directory. The original player and isolated crash-fix
PGO executable hashes were preserved.

Follow-up descriptor validation (2026-12-07): the D3D12 kept-store test
exercised dense and sparse backing, each with mutex and atomic-pin slots,
on the host device. It checks actual slot guards, identical-resource
replacement, bake publication after missing ownership, concurrent pin/write,
independent neighboring slots, dynamic slot return without dropping the
resource, two observations before null sweep and subsequent slot reuse.
For the synthetic heap (128 title slots plus 262,144 dynamic slots), the
mutex store allocated 4,196,352 bytes dense versus 100,400 bytes sparse
after touching two pages; the atomic store allocated 2,098,176 versus
99,376 bytes. These are backing-array sizes, excluding allocator overhead,
other heap metadata, GPU descriptors and process residency. They are not
a game memory saving; touched pages persist for the heap's lifetime.
The diagnostics GPU suite passed 1,174 tests (57 ignored, no failures),
including the lazy-page, kept-store, fixed-state, depth-bounds and texture
scratch tests. The locked workspace passed again (GPU 1,075, shader 448,
HLE 254, launcher 41, and all remaining suites); both Clippy modes with
warnings denied, asset policy (609 files) and diff checks passed. Logs:
`issues/larpcity-sparse-kept-20261207` under the local data directory.
The player and both external PGO executable hashes were unchanged. No
gameplay or release build was performed in this follow-up.
