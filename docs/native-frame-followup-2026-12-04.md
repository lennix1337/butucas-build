# Native frame-time follow-up: 4 December 2026

## Status and limits of the two captures

The target is **native 60 fps at p95 (16.667 ms)** on the RTX 4070 SUPER,
without frame generation, device loss, freezes, missing image content, or
reduced visual quality. **This goal has not yet been demonstrated.**

The investigation covered ten frame-time surfaces, but did **not** produce ten
proven FPS optimizations. The safe changes made so far principally improve
measurement, error reporting and debugging. Fences, synchronization, shader
semantics and visual quality have not been relaxed to manufacture a gain.

**The second 60-second capture was contaminated by player input.** After the
capture, the player explicitly reported starting to play during the test and
suspected that this spoiled the comparison. Its final screenshot shows the
weapon wheel open over a blurred scene, unlike the earlier capture's outdoor
scene without a menu. Input, scene and workload therefore were not controlled;
the screenshot alone cannot establish when the menu first opened. This player
confirmation is decisive new information, not an inferred screenshot label.

The QUICK release and recompiled PGO samples also used **different build
profiles**. The PGO compile emitted approximately **63 stale LLVM profile
control-flow hash warnings** in the GPU crate. Therefore **QUICK-to-PGO is not
a valid controlled A/B**. The values below are real observations of each run,
not proof of code/PGO performance gains, regressions, memory leaks, or
differences caused by a particular code change. Both runs requested Series X,
1440p, DLSS Performance, FG off and a 60-second window. QPC timestamps are
CPU present boundaries projected onto estimated UTC, not measured scanouts.

| Observed measure | QUICK `native-frame60-1204-1204-2259` | PGO `native-frame60-after-pgo-1204-1204-2335` |
| --- | ---: | ---: |
| QPC-selected intervals | 1,740 | 1,753 |
| p50 | 33.8 ms | 32.8 ms |
| p95 | 49.2 ms | 54.2 ms |
| p99 | 68.3 ms | 68.8 ms |
| p99.9 | 71.8 ms | 93.9 ms |
| Maximum | 73.4 ms | 99.3 ms |
| Frames above 50 ms | 81 / 1,740 (4.66%) | 118 / 1,753 (6.73%) |
| Average available RAM | 3,828 MiB | 1,134 MiB |
| Minimum available RAM | 3,714 MiB | 439 MiB |
| Mean system Pages Input/sec | 1,478 | 24,867 |
| Process working set | 18.77 GiB | 21.91 GiB |
| Process private | 9.73 GiB | 12.11 GiB |
| Process commit | 23.61 GiB | 25.95 GiB |
| Dedicated VRAM | 8.75 GiB | 9.22 GiB |
| Shared GPU memory | 3.51 GiB | 5.03 GiB |

Neither the PGO's **1.0 ms lower p50** nor its **5.0 ms higher p95** is a
causal comparison. Working set, private, commit, shared and dedicated GPU
memory overlap and **must not be added**. Page-ins are measured for the
**whole system**, not attributed to a process or individual frame. The PGO
run logged one 844 ms load-phase freeze *outside* the 60-second window; no
over-100 ms freeze or crash was recorded *inside* it. A clean measured window
does not establish long-run stability. The freshly compiled PGO executable
remained isolated: the player's installed `target/release` binary was **not
replaced**.

## Correlations, graphics faults and attribution caveats

Within the PGO run, approximate one-second bins (56 joined bins) show
system Pages Input/sec correlations of **+0.440 with per-bin p95**, **+0.362
with p99**, and **+0.480 with the fraction of frames above 50 ms**. The
low/high paging quartiles had 26/412 (6.31%) versus 37/396 (9.34%) frames
over 50 ms; a block-bootstrap 95% interval for that percentage-point
difference was **[-1.17, +9.1]**, crossing zero. Excluding the greatest
page-in spike lowers the p95/p99 correlations to approximately +0.280/+0.219.
This is an **outlier-sensitive moderate association**, not proof that game
hard faults caused frame-tail stalls. Clock projection is estimated; process
HardFault stacks and a valid elevated ETL were unavailable.

The two sampled GPU flight dumps do not necessarily cover the exact QPC
window or equal portions of the frame. Approximate QUICK/PGO GPU kind-sum
means were **54.87/55.60 ms**, p95 **61.00/64.11 ms**, graphics title lists
**32.74/30.72 ms**, and compute **1.43/2.83 ms**. These category sums and
parallel spans do **not** equal serialized GPU critical-path wall time.
`Our sends` measured **20.59/21.94 ms** while their effective GPU work
was approximately **0.209/0.244 ms**: the label includes wait/drain, not
22 ms of copying. CPU `ExecuteCommandLists` spans were roughly
**5.39/7.31 ms** and relay-copy spans **6.22/8.30 ms**, in different
workloads. Landings in slow frames can wait **30-48 ms** for outstanding GPU
work. Do not sum nested or parallel measurements or treat this as a PGO
regression.

The new `VICTORY_DROP_REASONS=1` counter found approximate *unweighted*
per-window means of **172.5 calls/frame** in a structure-builder stage that
is disabled by existing configuration and **1.0 call/frame** missing a host
pipeline. About **99.4%** of those two observed categories belongs to the
disabled stage, not an unexpected PSO compilation failure. That a stage is
deliberately off does **not** prove it is visually safe.

**Four graphics PSOs still fail `E_INVALIDARG` (`0x80070057`).** Their
captured host descriptors use triangles, one integer
`R32G32B32A32_UINT` target, `D32_FLOAT_S8X24_UINT` depth, zero input-layout elements,
one sample and nonempty VS/PS. A translated pixel shader writing floating
`SV_Target0` into a UINT RTV is a **hypothesis, not a diagnosis**.
Inspect actual DXIL output signatures, stage linkage, root signature and
complete PSO state before touching RTV formats or shader code. PSO creation
failures are material to image correctness, but existing evidence does not
make compilation waits the dominant p99 cause.

## Ten investigated surfaces: remaining tests and criteria

| Priority / surface | Evidence and decision | Required proof before accepting a change |
| --- | --- | --- |
| P1 — 1. Graphics lists and barriers | Substantial GPU title-list time; barrier share not isolated. Keep synchronization. | Separate diagnostic GPU timestamps and a visually identical replay identify a specific redundant barrier. |
| P1 — 2. Landings/fences | 30-48 ms may await real GPU work. Never publish a title fence or return its bytes early. | Correlate list, submission, GPU completion, copyback and fence boundary with timestamps. |
| P1 — 3. Send queue | `Our sends` primarily measures wait/drain, not memcpy. | Isolate exclusive queue/driver work with a >0.3 ms predictive model and controlled paired A/B. |
| P1 — 4. Frame pacing/Present | Long/short QUICK pacing pattern is at CPU present boundary, not display timing. | Capture PresentMon and DXGI displayed intervals, distinguish GPU busy, preserve presentation ordering. |
| P1 — 5. Translation/descriptors | Parallel `State::tables` and nested costs; prior table optimizations already active or rejected. | Obtain exclusive CPU hot symbols and ReadyThread/CSwitch stacks; consult `tried.md` before proposals. |
| P1 — 6. Join/preparation | ~10 ms label includes downstream work; joinable-only previously ~0.24 ms. | Time exclusive join work, prove dependent copies/order unchanged before switch-gated refactor. |
| P1 — 7. Relay/copyback | Waits and nested merge/copy, with strict title fence semantics. | Trace bytes, owners and completion, with exact memory/replay consistency. |
| P1 — 8. Driver `ExecuteCommandLists` | CPU span varies, but no fair build/scene comparison. | Elevated sampled/ready/CSwitch and queue timeline isolate driver blocking. |
| P0 — 9. Dropped draws/PSOs | Disabled builder stage dominates drop count; four unexpected graphic PSOs rejected. | Validate real translated DXIL output against integer RTV and root/stage contract; confirm full correct image. |
| P0 — 10. RAM/residency/paging | Minimum free RAM 439 MiB and 24,867 system page-ins/s; no owner or safe amount proven. | Elevated per-process HardFault stack plus independent RAM/VRAM/staging/pool owner census. |

### Cross-cutting visual and memory correctness

Other **P0 visual faults** remain: black/dark skin or faces, bright hair, diffuse
lighting and possible missing structure/ray-tracing passes. Investigate via
[visual-fault.md](visual-fault.md) and replay; the disabled builder stage must
not be declared harmless just because it is intentional. Never hide WARNs,
silently alter materials, skip passes or force an unproven PSO format change.

For memory, distinguish working set, private commit, shared GPU mappings,
logical `texture::STAGED[1]` metadata, actual uploads, residency, section
ownership, and pool blocks held behind fences. The three PC pools together
can hold **at most 160 MiB of entirely empty spare capacity**; that is
not a measured reclaimable amount and cannot explain multi-GiB pressure.
`STAGED[1]` can remain counted after the upload is released, but no measured
hit of the suspected 1 GiB prefetch throttle exists. Loosening prefetch may
increase RAM and page-ins. Keep the existing `STAGING_DROP_UPLOAD` and
`SWEEP_SLOT_BUFFERS` work; no new safe RAM reclaim (0 MiB) or p99 gain
(0 ms) was proven by this audit. Consult [tried.md](tried.md) and the
native RAM audit in [findings.md](findings.md).

## Actual implementation preserved with this investigation

- `draw.rs`/`frames.rs`: seven-category dropped-call opt-in and frame
  QPC logging, plus more faithful worst-window p99 WARNs. The preexisting
  `VICTORY_CARD_ACCOUNTING` setting became opt-in with explicit `=1`;
  its runtime cost/gain has not been controlled-measured.
- `pipeline/host.rs`: opt-in four-per-process, sanitized, bounded failure
  description; original graphics PSO refusal is not suppressed or fixed.
- `scripts/capture/frame_diagnose.py` and tests: exact QPC estimated-UTC
  window selection and honest legacy fallback; individual frames in late
  batches are retained without inventing observed UTC.
- `capture.sh`/`report.py`: same-window summaries and safe flight JSON
  copies using a verified executable path, PID, modification time and
  complete JSON; no overwrite of stale or unrelated dumps.
- `cpu-hardfault.wprp` and tests: optional short CPU/HardFault/DXGI trace,
  or `CpuGpu` GPU scheduler variant. It still needs **real elevated
  validation**: no ETL was collected (`0xc5585011`, WPR not elevated).
- `host.rs` and host tests: explicit `VICTORY_D3D12_DRED=light`
  opt-in release breadcrumbs/page faults without detailed marker contexts.
  This is diagnostic instrumentation, not an established device-loss fix.
- `pool/allocator.rs`: `VICTORY_POOL_FENCE_STRICT=1`, off by default,
  makes pool reclamation wait for submission burial. Unit tests cover the
  original and strict paths; in-game memory retention remains untested.
- `apps/victory/src/translate.rs`: avoid out-of-range layout access
  for sentinel/raw resource indices in offline translation census.
- Supporting docs on render semantics, measurements and rejected experiments
  are retained. **None of these constitutes ten proven FPS cuts.**

## Priorities for a future, separately authorized run

1. **Controlled baseline:** same save, scene, camera, progress, time-of-day,
   resolution, build/profile and settings; no game inputs, weapon wheel,
   menu or player interference. FG off, 1440p, DLSS Performance, same warm-up.
   Use in-process `VICTORY_AB` pairs for a switch instead of QUICK-vs-PGO.
2. **Independent memory diagnosis:** elevated ETW HardFault events/stacks by
   PID/thread and CPU sampled/ReadyThread/CSwitch, together with
   `VICTORY_MEM_CENSUS=1`, `VICTORY_RAM_LEDGER=1`, texture/pool memory
   counts, current upload bytes and cap-hit counter. ETW/census adds overhead,
   so run it **separately** from the neutral FPS measurement.
3. **GPU/CPU critical path:** align GPU queues, fences, submit/relay/list
   spans and displayed DXGI Presents; measure exclusive work, not overlapping
   totals. Account for QPC, flight dumps, WPR start and PresentMon overhead;
   mark/exclude induced spikes, and verify UTC clock/domain assumptions.
4. **Visual correctness:** inspect the four invalid PSOs' actual DXIL
   signatures and PSO compatibility offline, synthetic tests and replay,
   then a permitted game image/stability check. Do not exchange image
   fidelity for FPS or change RTV format based only on a suspicion.
5. **PGO and acceptance:** re-train after code flow changes (the old PGO
   profile is stale). Require a numerical model above ~0.3 ms A/B noise,
   repeated same-scene paired improvement of p95/p99, safe RAM/paging and
   fence behavior, no device loss, and no visual regression. The end target
   remains **native p95 <=16.667 ms**, not a median-only FPS gain.

## 5 December: full-detail preset and spin-capture comparability

The saved launcher panel requests Series X, 2560x1440, DLSS Performance,
Reflex Boost, 16.667 ms pacing, **LOD 1** (the title's full far-geometry
distance), RT off and Streamline Frame Generation 2x. `capture.sh` runs
`Play-VIctory.cmd` directly and does not read `panel.json`; its archived
05/12 logs do not establish every effective console and FG option. All four
do confirm `VICTORY_LOD_SCALE=0.3`, which shortens distant detail and is
**not** the saved full-detail setting. A run made at 0.3 cannot certify the
no-quality-loss acceptance target.

| 05/12 quick capture, 60 s | Frames | p50 | p95 | p99 | Max | Frames >40 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `spin60-native-1205-0014` | 1,799 | 32.2 ms | 51.7 ms | 61.8 ms | 92.8 ms | 364 (20.23%) |
| `spin60-tailfix-1205-0038` | 1,776 | 33.6 ms | 47.3 ms | 54.3 ms | 63.4 ms | 262 (14.75%) |
| `spin60-tailfix2-1205-0049` | 1,835 | 32.4 ms | 42.8 ms | 51.3 ms | 127.8 ms | 171 (9.32%) |
| `spin60-tailfix3-1205-0107` | 1,925 | 30.3 ms | 46.0 ms | 53.3 ms | 72.9 ms | 255 (13.25%) |

These are CPU present intervals from QPC-estimated windows, not display
scanout or generated frame counts. Available system RAM averaged only 466,
725, 853 and 1,085 MiB, respectively. The executables, conditions and RAM
pressure are not controlled in one in-run A/B. The varying p95 and >40 ms
counts therefore do **not** prove a causal speedup.
The offline analyser and the capture's main report now count frames strictly
above 40 ms (exactly 40.0 ms is allowed).

The release frame logger now records the inherited console, native output,
upscaler, DLSS mode/preset, LOD, simulation cap, Reflex and both FG paths
alongside per-batch **real rendered present intervals**. It also records
monotonic SDK-reported FG-on presents and frames shown, separately: these
are not DXGI scanout timestamps. `streamline::line` already reports the
SDK's FG status and whether it actually ran. A capture must inspect that
status before inferring that FG2 output was produced.

The last flight's slow frames have more parallel command-list translation
work; its aggregate GPU category time also exceeds the frame interval and
includes waits. Neither identifies a proven removable critical-path delay.
For a diagnostic-only sampled capture, `VICTORY_FLIGHT_SEND_START=1` adds a
GPU timestamp ahead of K_SENDS in the existing flight stamp ring (one extra
closed list per sampled send, default off); the end stamp remains unchanged.
The resulting difference brackets actual GPU send work, leaving the earlier
CPU-send-to-GPU-start gap identifiable as queue/backlog time. This probe has
no measured FPS benefit and adds overhead, so it must not be enabled in
the acceptance A/B itself.
Memory-pressure policy already operates below 3 GiB available, with no new
safe multi-GiB reclamation found. The archived original shaders for the four
refused graphic PSOs have UINT `SV_Target0` outputs and matching VS/PS linkage,
compatible with their integer RTV. The *translated DXIL actually passed to*
`CreateGraphicsPipelineState` remains unverified. A diagnostics run with the
D3D12 InfoQueue is needed before changing shader signatures or target formats.

For the next controlled measurement, apply and record **the actual saved
LOD 1 preset**, keep the same executable/save/camera/scene, and distinguish
rendered from generated frames. Acquire exclusive use of the game before the
run; use CPU ReadyThread/CSwitch, per-process HardFault and GPU timeline
evidence to locate a removable critical-path cost. Verify a code change with
an in-run A/B and visual comparison; no success at native p95 <=16.667 ms or
zero frames >40 ms has yet been shown. The fourth capture had no crashes or
freezes, but still refused four graphics pipelines and reported no valid
per-process ETW trace. The player preset's native rate and displayed FG rate
remain unverified in a representative spinning-camera capture.

### First saved-panel LOD 1 spinning-camera baseline (5/12)

`saved-seriesx-fg2-spin-1205-0124` used the new `PANEL=1` capture path,
`RELEASE=1 FRAME_DIAGNOSE=1`, a sixty-second window beginning at or after
230 s, and scripted `L` (right stick to the right) held from 50 to 350 s.
The recorded `panel-settings.txt` has Series X, native 1440p, DLSS
Performance, Reflex Boost, full-detail `VICTORY_LOD_SCALE=1`, the 16.667 ms
frame cap and Streamline FG requested at 2x. `Play-VIctory.cmd` retains the
default DLSS preset E. This resolves the earlier LOD 0.3 baseline mismatch.
The input script demonstrates a continuous rotation request; one screenshot
cannot prove the visual camera path or compare every scene object.

The selected 1,798 QPC-estimated CPU present intervals (227 to 287 s after
start) measured **p50 32.0, p95 55.4, p99 69.7, maximum 110.7 ms**:
**437/1,798 (24.3%) were above 40 ms**, including two above 100 ms.
Median title draws were 7,248/frame. Zero reported crashes or freezes; the
four refused graphic PSOs persisted, so full visual correctness is not proven.
The screenshot shows substantial geometry, trees and shadows but is only a
single sample. No causal comparison with LOD 0.3 runs is valid.

Before launch, the memory cleanup reported 22.8 GiB physically available.
During the selected window the mean was 711 MiB and minimum 411 MiB,
with 1,180 **system-wide** page inputs per second (maximum 11,734), while
the post-window process snapshot reported 22.0 GiB working set, 11.7 GiB
private, 25.4 GiB commit, 9.0 GiB dedicated VRAM and 5.0 GiB shared GPU
memory. These overlapping figures must not be summed, and system paging
does not establish per-frame fault causality. The slow-window warnings name
list translation, streaming requests, guarded-lock waits and paging; they
are parallel/inclusive spans, not serial CPU duration.

The new release counters show Streamline FG status `0x0` and continuous
SDK-reported ratios of **one shown frame for each base present**, despite
FG 2x requested. This is an observation of the SDK's per-present state, not
evidence of 2x display scanout; focus and actual presentation need an
independent DXGI trace. The native base interval p95 is still 55.4 ms;
neither generated frames nor the requested FG multiplier count toward the
60 FPS acceptance criterion. The next step is precise CPU/GPU and per-PID
memory-fault attribution in this full-detail spinning scene, followed by a
switch-gated fix and controlled in-run A/B.

The concurrent tailfix agent has since enabled a group of off-default
switches in `play-defaults.txt` after measuring short-LOD spinning runs.
That is evidence for those runs, **not** an in-run A/B or a full-detail
visual proof at LOD 1. In particular, `VICTORY_TEXTURE_FRAME_MS=4` can
postpone texture work, so assess whether newly visible materials arrive
on their intended frame. Keep the saved panel intact; a release containing
this set needs its own quality comparison and native-frame result.

Review found a fallback fault in the existing opt-in
`VICTORY_SWEEP_NO_SETTLE`: `can_post()` can be true when the sweep worker
cannot actually accept `post()`, causing the six cleanup passes to execute
inline while submissions are in flight. `host::sweep(require_post)` now
requires a successful worker post in that situation; if it fails, the
submitting thread settles outstanding flights and retries normally. The
one-second timer is restored before the settled retry; spread sweeps and
in-place probes are excluded from the no-settle path. This corrects the
fallback protocol but has **no measured FPS gain** and does not prove
that all other off-thread reclamation paths are visually safe.
The worker also clears its busy flag with a scoped guard if a sweep panics;
otherwise a dead worker could answer "accepted" forever. A subsequent
failed channel send now reaches the settled recovery instead.

Raw logs, QPC CSVs, flight dumps, images, ETL and other captures live outside
Git under the two named directories in `VICTORY_DATA_DIR/profile/`. The
player's installed PGO executable is unchanged. Further capture work is
authorized by the user but must respect the exclusive game/capture lock,
the active agents and controlled quality/camera requirements.
