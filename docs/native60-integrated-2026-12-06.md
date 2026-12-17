# Native 60 FPS, Series X / 1440p: integrated PGO round (2026-12-06)

## Fixed goal and evidence standard

Target: RTX 4070 SUPER, Ryzen 9800X3D, 32 GiB RAM, Series X,
2560x1440, DLSS Performance, LOD 1.0, Frame Generation **off**.
The target is sustained native 60 FPS, displayed-frame p95 <=16.67 ms
without stutter, without removing effects or changing shader semantics.

CPU/QPC frame intervals, PresentMon DXGI/API intervals, GPU timestamps,
and actual display-change/scanout are **different measurements**. None
can silently substitute for displayed-frame p95. The full-display
PresentMon 2.6 and FrameView collectors returned no CSV in an elevated
D3D11/DXGI stand-in test on this Windows host. PresentMon 2.6
`--no_track_display --no_track_gpu` produced 385 valid CPU/API rows
(stand-in frame p95 31.0776 ms), but no display or GPU columns. The new
`-Collector ApiOnly` is explicitly opt-in and always marks displayed
p95/p99 `UNMEASURED`.

## Pre-existing gameplay reference

`D:/VIctory-data/profile/native60-full-20261206-1206-0130`:

- Exactly 2,700 QPC-derived frame intervals during a 60-second window,
  `AT=240`, gameplay gate passed; p50 **21.5 ms**, p95 **32.5 ms**,
  p99 **40.4 ms**, maximum **136.6 ms**.
- 2,348/2,700 intervals (87.0%) above 16.667 ms; one above 100 ms.
- The process-applied log (not merely the saved panel) showed Series X,
  1440p, DLSS Performance, DLSS preset `m`, LOD `1`, FG `0`, FG_X `0`,
  and title frame generation `0`. The panel saved LOD 0.75 and FG2;
  these values were overridden in the process. When repeating, **force
  the exact effective values** rather than trusting the panel print.
- No independently verified displayed-frame p95 or p99.

## GPU replay observation, not a gameplay p95

The previously captured `D:/VIctory-data/rec1203/capture-2` was replayed
five times offline with `--timing detailed --awake`. GPU medians were
18.73 / 17.90 / 17.56 / 17.40 / 17.45 ms, for a **17.56 ms** median.
Submissions accounted for 16.96 ms; the reproduced presented image's
bytes matched the original. The replay omits two drawing queue waits and
nine items on other queues. It is one old frame, not a live p95, and
already exceeds the 16.67-ms GPU budget on that frame.

Dispatch work cost 4.71 ms, indirect mesh drawing 2.87 ms, indirect
compute 2.83 ms, and PC-to-GPU buffer copies 1.15 ms. A proposed safe
adjacent `ExecuteIndirect` merge was rejected: earlier diagnostic census
found **zero legally mergeable commands out of 3,926** because root
constants, signatures or intervening state differed. Do not weaken
hazard/fence or title shader correctness to fabricate speedups.

## Implemented intervention and instrumentation

- `VICTORY_POOL_FENCED_SWEEP=1`: experimental, **off by default**.
  Out-of-order scan occurs only during periodic sweeps, and never
  retires an uncompleted GPU fence. Allocator regression tests passed.
- `VICTORY_POOL_RETIRE_AUDIT=1`: reports logically ready pieces hidden
  behind a FIFO head and blocks released by a sweep. Logical bytes are
  not equal to OS-reclaimed RAM, and physical block release is not an
  isolated causal saving without A/B.
- `VICTORY_GPU_PASS_TRACE=1`: sampled GPU timestamps/QPC frame hints;
  finite release rings; GPU gaps are not automatically queue idle.
- `VICTORY_PIECES_QUEUE_PROFILE=1` when `VICTORY_PIECES=1`: CPU wall
  planning, copy submissions, fence/enqueue census; not GPU fence latency.
- `cpu_chain_diagnose.py`, `wpr-window.ps1`: QPC/ETW CPU running,
  waiting, ready and hard faults over the **covered subset** of frames.
- `presentmon-window.ps1 -Collector ApiOnly` and
  `presentmon_api_diagnose.py`: process/stream/window validation without
  claiming display timings. The helper retries partially written PID/t0
  markers and uses an exclusive status-file claim.

## Build and offline gates

- PGO rebuilt with `scripts/pgo.sh use`; process exit **0**.
- Output: `D:/VIctory-data/pgo/use/release/victory.exe`, SHA-256
  `474DADF92658188DEAFE14FAC4F6F3D3F998000E211B44E5B51E22157F7C4897`.
- Previous launcher EXE/PDB backed up, without replacement, in
  `D:/VIctory-data/build-backups/before-integrated-pgo-20261206-095354`.
- `cargo test --workspace --locked -- --test-threads=1`: passed;
  GPU **974 pass/50 ignored**, shader **440 pass/8 ignored**.
- `cargo clippy --workspace --all-targets --locked -- -D warnings`: pass.
- `cargo xtask policy`: **586 files OK**.
- `python -B -m unittest discover -s scripts/capture -p 'test_*.py' -q`:
  **73 tests OK**; `git diff --check`: pass.

## First integrated gameplay attempt: rejected before measurement

Run: `D:/VIctory-data/profile/native60integ-1206a-1206-0957`,
PGO output above, `RELEASE=1 PANEL=1 FRAME_DIAGNOSE=1 AT=240 MEASURE=60`;
explicit LOD1/Series X/1440p/DLSS Performance/FG OFF, GPU pass,
pieces-queue and pool audit all opt-in. The game did launch and showed
world draws, but the measurement gate at 245 seconds saw foreground
Chrome PID **16648** instead of game PID **8900**. An `AppActivate`
retry did not restore focus, so `capture.sh` stopped the game with
**no `window` marker and no valid measured frames**. PresentMon and WPR
were pre-armed but did not obtain a measurement window. This run is
**INVALID for an A/B or new FPS/p95 claim**. Its warm-up logs can be
used for exploratory phase and allocation census only, separately
labelled.

Next: make the Windows foreground activation robust but still fail
closed, then repeat the same AT/MEASURE/settings with a valid focus,
obtain and correlate the CPU/API/GPU/memory metrics, choose the next
safe intervention and remeasure. Specifically do **not** enable
`POOL_FENCED_SWEEP` in the control run. Keep FG off and source/launcher
changes reversible. No commit or push is authorized.

### Preliminary diagnostics from the aborted warm-up (not comparable FPS)

The invalid run still produced **223 periodic pool audits**, with a
maximum **255 pieces / 15 MiB of logical capacity** ready behind a
blocked FIFO front; summed logical MiB across periodic samples was 95,
which is *not* a time-integrated RAM saving. An individual sweep freed
up to 704 MiB of physical blocks, including up to 64 MiB of PC blocks;
because `POOL_FENCED_SWEEP=0`, these releases cannot be attributed to
the new mode. Small FIFO candidates are **not** evidence for a major
RAM or p95 reduction.

For samples after 13:00 UTC (a later warm-up subset, **no valid window**),
there were 31,032 copy-queue submission census rows, of which 369 had
nonzero `copies`. Those rows accumulated 53,001 microseconds of
`send_wall_us` and 833 microseconds of `planning_us`; among 6,917
nonzero-wall rows, individual call p95 was 60 us, p99 115 us. These
are per-call CPU enqueue times, not critical-path per-present GPU
durations. No >0.3 ms p95 opportunity is proven in this planner.

The GPU-pass offline parser had **no `gpu_pass` records** in this
warm-up log, despite opt-in trace arguments, and refused to synthesize
pass timings. This is a live instrumentation limitation to investigate;
the historical offline replay remains the only independent GPU time.

The preflight of a non-game DXGI stand-in confirmed a guarded Win32
`AttachThreadInput`/`ShowWindowAsync`/`SetForegroundWindow` sequence
can acquire foreground: synthetic PID 15432, unrelated foreground PID
9636 beforehand, and PID 15432 afterward. It does not prove a real
VIctory capture will pass the existing focus check.

## Second integrated attempt: valid gameplay window, not clean A/B

Run: `D:/VIctory-data/profile/native60integ-1206b-1206-1006`. Identical
PGO EXE SHA-256 `474DADF92658188DEAFE14FAC4F6F3D3F998000E211B44E5B51E22157F7C4897`.
The guarded external focus watcher confirmed the game foreground at 235 s,
and `capture.sh` independently verified PID **2532** before its 60-second
window marker (`1796562647 1796562707`). This does **not** certify
continuous focus throughout the window (`continuous_focus_verified=false`).

- 2,333 QPC intervals: p50 **25.4 ms**, p95 **36.7 ms**, p99 **41.3 ms**,
  max **49.4 ms**; **2,185/2,333** above 16.667 ms. No freeze or
  device-removed crash reported.
- Resident RAM ~**18.9 GiB** (13.1 GiB private), commit **24.8 GiB**,
  VRAM **8.0 GiB**, ~3.9 GiB extra PC/shared memory mappings.
- Elevated WPR CpuGpu recorded the last 15 s: `cpu-hardfault.etl`
  (1,034 MiB), WPR status COMPLETE and recorder subsequently idle;
  hard-fault correlation is pending.
- PresentMon API-only recorded 2,333 raw events, but its online validator
  rejected a three-hour CSV/runner clock difference. The validator now
  accepts **both UTC collector start/stop anchors** and requires a unique
  15-minute-increment time offset satisfying two strict stream boundaries.
  This adjusts timestamp alignment only: the original CSV and all
  FrameTime values remain unchanged. A clock conflict still fails closed.
- Recovered offline at `presentmon-ApiOnly-offline-recovery.json`:
  **2,320 selected API events**, **99.283645% window coverage** and
  independently calibrated **+10,800 s** clock offset. API Present
  FrameTime p50 **25.3535 ms**, p95 **36.6493 ms**, p99 **41.2654 ms**;
  CPU Present start intervals closely agree. Monitor-displayed p95/p99
  remain **UNMEASURED**.
- The daytime `screen.png` shows a person, truck, vegetation and outdoor
  lighting with no catastrophic visible corruption in this one frame.
  It **does not** validate black skin/faces at night or fragmented fog.
  Window screenshot size 2474x1392 is not evidence that the internal
  2560x1440 render target was or was not used.

**A/B limitation:** diagnostic instrumentation generated ~62 MiB of
game logs and ran GPU/pieces/pool probes plus short WPR. The old reference
had different instrumentation and potentially a different scene. Its
p95 of 32.5 ms vs this run's 36.7 ms is not a causal regression claim.
NVIDIA SM utilization was high in both captures: **97% median across
57 sampled values** for the diagnostic run and **98% median across 57
sampled values** for the light run. This is evidence of heavy GPU load,
not proof of GPU-only end-to-end p95 causality or a specific safe shader fix.
The next lightweight run will omit expensive census/ETW probes while
retaining the same actual game preset and independently measured CPU/API
Present interval stream. The corrected parser's Python suite passed
**75 tests**, policy reported **587 files OK**; no Rust source changed
since the PGO build and no commit/push was made.

## Third attempt: valid light gameplay benchmark

Run: `D:/VIctory-data/profile/native60light-1206a-1206-1014`, using the
**same PGO executable SHA-256 `474DADF...`** and process-applied preset,
60-second world window after the 240-second warm-up. This run kept frame
QPC and independent PresentMon API-only collection, but **disabled**
per-pass GPU sampling, verbose pieces queue and pool audit, extra copy
send stamps, and WPR. `VICTORY_PIECES=1` stayed unchanged. The capture
was accepted by its world-draw and foreground PID gate (PID **18076**).

| Measurement | QPC source | PresentMon API-only |
|---|---:|---:|
| Selected intervals | 2,371 | 2,354 intervals from 2,355 events |
| p50 | 25.0 ms | 24.9775 ms |
| p95 | **34.4 ms** | **34.4282 ms** |
| p99 | 38.8 ms | 38.7452 ms |
| Maximum | 59.5 ms | 59.5371 ms |
| >16.667 ms | From QPC source report | 2,233 / 2,354 API intervals |
| Source coverage | Valid 60 s measured world window | **99.212825%** of that window |

The API clock was independently calibrated by +10,800 seconds using
both UTC anchors. `presentmon-status.txt` finished with
`state=COMPLETE_API_ONLY` and `displayed_p95_p99=UNMEASURED`. There were
zero reported freezes or crashes. Memory: resident **18.4 GiB**, private
**12.5 GiB**, committed **24.7 GiB**, dedicated VRAM **7.9 GiB**, PC/shared
memory mapped **3.8 GiB**. `game.log` was **1.04 MiB**, vs 62+ MiB in the
diagnostic run.

Diagnostic p95 36.7 ms versus light p95 34.4 ms is a **2.3 ms observational
difference, not an optimization result**. Reviewed screenshots show a
different camera position/orientation in the same outdoor neighborhood,
so even these two executions are *not scene-identical A/B*. The earlier
baseline's p50 21.5 / p95 32.5 ms was also not controlled for matching
scene or instrumentation. Do not attribute changes to the source, to
GPU-pass logging alone, or to CPU/GPU hardware limits. This round does
not show 60 native FPS and cannot certify displayed-frame p95.

One daylight frame from each successful run appeared visually intact:
skin, vehicle, ground, trees, lighting and nearby houses. The earlier
night-time **black skin/faces** and **square-pixel fog** have **not**
received a representative nighttime/fog gameplay validation. Preserve
this as a release/launcher qualification gate, not an implied fix.

## WPR CpuGpu / ETW correlation from integrated run

Offline outputs: `native60integ-1206b-1206-1006/cpu_chain_diagnose/`.
**534/2,333 QPC intervals** were fully covered by ETW in the last
recorded ~15 seconds; that subset had p95 **37.9 ms**, compared with
whole-window p95 **36.7 ms**. No ETW buffers/events were lost; **376
hard faults** occurred in the QPC-covered intervals (~5.32 MB of faulted
pages). The PID had 644 hard faults across the whole ETW subset.

Slowest 5% versus fastest 50% of covered frames: mean submit-thread
`ready` difference **+0.109 ms**. Submit blocking had a larger observed
difference (+12.05 ms), but its trace was dominated by **7.93 seconds
of `WrAlertByThreadId`** over the ETW window, plausibly idle handover.
The accumulated running/blocked/ready times for **parallel threads are
not additive frame critical path**. Hard faults overlapping a slow frame
are not proof that their I/O caused the slow frame. **NO-GO** for reducing
fences, changing synchronization, or asserting a >0.3 ms improvement
based on this ETW capture.

## GPU-pass trace phase bug corrected (later source revision)

`VICTORY_GPU_PASS_TRACE=1` emitted zero events in the diagnostic run,
despite existing GPU flight instrumentation. The flight sampler counts
`PRESENTS` (one in four by default), while the new QPC trace selected
`FRAME % 16 == 0`; these counters can retain different modulo-4 phases,
causing **all** pass events to be filtered. The fix now selects a
window of `card_every` frames within every sixteen, covering every
possible sample phase while preserving the existing stamped workloads,
GPU ring bounds, and original scheduling/fence behavior. Specific
deterministic Rust regression passed, Clippy passed, and capture unit
suite reached **77 Python tests PASS**. This is a **measurement fix**,
not a demonstrated FPS optimization. New nonzero live GPU-pass records
remain to be verified against the next PGO before quoting gameplay
GPU pass p95 or attributing GPU idle.

`cargo fmt --all -- --check` is **not clean** because it proposes broad
reformatting of pre-existing dirty shaders and other agent-owned files.
The formatting check made no changes. Do not autoformat those files
without their ownership; the targeted regression, Clippy `-D warnings`,
asset policy, Python tests and `git diff --check` passed.

## Capture focus fallback

An earlier capture was rejected because Chrome remained foreground after
the original COM `AppActivate`. Two succeeding runs used an **external**
guarded Win32 focus watcher, and the runner independently verified
foreground PID. For future runs, `scripts/capture/focus-window.ps1`
provides a conditional fallback after failed `AppActivate`, with
explicit `game.pid`, `t0`, allowed executable path and process start
verification. **`capture.sh` still calls `GetForegroundWindow` again**
and fails closed if the foreground PID is wrong. PowerShell AST, Bash
syntax and synthetic missing-marker refusal tests passed. The native
fallback itself has not yet been exercised by a full captured game run;
only the same underlying P/Invoke approach was validated on a DXGI
stand-in and by the external watcher in two completed captures.

## Remaining qualification / next evidence

- Obtain a **single exact scene/camera** A/B with warm-up and matched
  process-applied preset, preferably with automatic fixed-camera control
  (not manual input), to isolate source or feature improvements.
- Validate GPU-pass QPC trace with nonzero events in a fresh executable
  and quantify causal GPU passes across slow frames. The old replay
  demonstrates one 17.56-ms frame, **not** live GPU p95.
- Do a safe `POOL_FENCED_SWEEP=0/1/0` A/B only if the audit shows enough
  physically releasable blocks to plausibly affect paging; the observed
  FIFO-ready maximum (15 MiB logical) is too small to justify default ON.
- PresentMon API-only successfully validates CPU/DXGI Present cadence,
  but **cannot certify displayed p95**. Full-display collector / driver
  instrumentation remains unresolved; do not equate API to scanout.
- Check black skin/faces in **nighttime gameplay** and fog fragmentation
  under identical settings and camera before declaring visual correctness
  or replacing the installed player build without another review.
- No commit or push authorized. Preserve dirty worktree, PGO binaries,
  backups and external capture logs/ETLs.

## Final PGO build and GPU trace smoke, 2026-12-06

The final `scripts/pgo.sh use` release compilation completed using
`-Cprofile-use=D:/VIctory-data/pgo/merged.profdata` and copied its EXE/PDB
from the target triple folder into `D:/VIctory-data/pgo/use/release`.
The new PGO EXE SHA-256 is
`F7AA185F08F02D3FEE33C2D4922394A8EFB4FCF7D1074761E689562FDB61B3DA`
(22,470,656 bytes), and PDB SHA-256 is
`4815AF3EECCB9E6D406BA0C56788CA0E214636D359826C59300F0ECFF33929F2`.
No `.rs` source was newer than this build when inspected. The prior PGO
`474DADF...` and its PDB were also backed up in
`D:/VIctory-data/build-backups/before-gpu-pass-phase-fix-20261206-102333`.

New **GPU trace verification only**, not a 60-second comparable FPS A/B:
`D:/VIctory-data/profile/native60gpusmoke-1206a-1206-1027` ran the
same process-applied Series X / 1440p / DLSS Performance preset `m` /
LOD1 / FG OFF, with `AT=150` and `MEASURE=20`. The gameplay/focus gate
passed (PID 18324); 927 QPC frame intervals in the short window had
p50 **21.5 ms**, p95 **29.1 ms**, p99 **32.6 ms** and maximum **34.8 ms**,
zero reported freezes/crashes. Different scene, shorter warm-up/window,
and GPU trace overhead make these **invalid for a gain comparison**.

The previously empty `VICTORY_GPU_PASS_TRACE=1` channel now emitted
**10,923 parsable sampled GPU events**, with 7,314 CPU frame boundaries,
and `gpu_pass_diagnose.py` produced `gpu_passes.csv`,
`gpu_pass_summary.json`, `gpu_pass_report.md`, reporting **zero parser
issues**. It measured sampled `direct/part` p95: DLSS **1.6907 ms**
(366 samples), `send_copies` **0.0235 ms** (1,886), `send_hashes`
**0.0133 ms** (1,886), `send_passes` **0.0082 ms** (1,886), and
`present_rest` **0.0317 ms** (464). These are **labelled subintervals
only**, not all game shaders, entire GPU busy time, or GPU idle. In
release, individual title host-list timestamps remain gated behind the
`diagnostics` build feature; the missing total work prevents identifying
a safe multi-ms render optimization from these numbers alone. Recorded
QPC calibration still has unbounded drift relative to scene time.

Before user gameplay resumed, the final targeted Rust trace test,
Clippy `-D warnings`, asset policy **588 files OK**, Python **77 tests
OK**, Bash/PowerShell syntax checks, and `git diff --check` passed.
The *full* Rust workspace suite had already passed **before** the small
GPU trace fix; attempting to repeat it afterward was stopped by a
preflight because an interactive game session had started. Do not
misreport that final full rerun as completed.

At **10:31:26 local**, a new `victory.exe` was launched through
`Play-VIctory.cmd`: PID **13156**,
path `D:/VIctory-data/profile/runner/victory.exe`, with SHA-256
**identical to the `F7AA185F...` PGO**. **Correction after cross-session
reconciliation:** this PID was the prime agent's authorized
`native60gputrace-1206a-1206-1028` automated gameplay capture,
not independent user gameplay. The PID 18324 immediately before it
was this capture's cold preloader; a different short `native60gpusmoke`
run was also recorded separately. The no-build/no-install rule was
still honored while the game was active. `D:/victory-gta6/target/release/victory.exe` still
has the older SHA-256
`156733E5EFE562B4F2373693D5732DCCDE29457C1D5FE87FD7E84239D0CBAAE8`.
Do **not** replace this installed executable/PDB while the game runs.

**Outcome:** reliable GPU/Present API/ETW measurement infrastructure
and one safe opt-in allocator improvement were implemented; live frame
rate does **not** prove 60 native FPS p95, full-display scanout remains
unmeasured, matching-scene causal optimization A/B remains unproven,
and nighttime skin/fog still needs visual regression. No commit/push.

## Lighter independent gameplay capture

Run: `D:/VIctory-data/profile/native60light-1206a-1206-1014` with the
**same executable hash** as the diagnostic capture, same effective
Series X/1440p/DLSS Performance preset `m`, LOD 1.0, FG off, and
the same scripted navigation and `AT=240` / `MEASURE=60` timing.
Heavy pieces-queue/pool/GPU pass tracing and WPR were disabled;
`game.log` was only about **1.04 MiB** instead of 62+ MiB. The focus
checker verified the game PID before the 60-second window; a separate
foreground watcher observed its start. Neither independently proves
continuous focus for the complete window.

- **2,371 QPC frame intervals**: p50 **25.0 ms**, p95 **34.4 ms**,
  p99 **38.8 ms**, p99.9 **49.7 ms**, max **59.5 ms**, with
  **2,251/2,371** over 16.667 ms. No freeze, 100-ms spike or crash.
- PM2.6's independent `ApiOnly` collector **completed on line** with
  **2,355 selected rows**, **99.212825% temporal coverage** and
  independently authenticated CSV clock offset **+10,800 seconds**.
  API FrameTime p50 **24.9775 ms**, p95 **34.4282 ms**,
  p99 **38.7452 ms**, max **59.5371 ms**. The API stream and the
  emulator's QPC intervals agree to rounding; actual displayed
  frame metrics remain **UNMEASURED**.
- Resident RAM about **18.4 GiB** (private 12.5 GiB), commit **24.7 GiB**;
  dedicated VRAM about **7.9 GiB**, with another 3.8 GiB shared/mapped.
- The screenshot shows similar sunlit scenery without obvious rendering
  corruption, but **not the same camera position** as the heavy capture.

The lightweight p95 is **2.3 ms lower** than the heavy run; however,
the camera angle, workload and instrumentation were not identical.
The lightweight p95 is also **1.9 ms higher** than the historical
32.5-ms reference, which had different instrumentation and scene.
**Neither difference is a proved causal performance gain or regression**.
60 FPS native and displayed-frame p95 <=16.67 ms were not reached or
verified. A repeatable in-game camera/save path is required for reliable
code-level A/B at this scale.

## CPU ETW analysis of the diagnostic capture

Offline `cpu_chain_diagnose.py` produced
`native60integ-1206b-1206-1006/cpu_chain_diagnose/` from the 1.034-GiB
CpuGpu trace. **534 of 2,333** QPC intervals were entirely covered;
their p95 was **37.9 ms** vs 36.7 ms across the full diagnostic run.
ETW lost **zero events/buffers**; 644 hard faults were observed for
the process (376 fell within completely covered frame intervals).
Across all covered blocks, submit-thread waits were overwhelmingly
`WrAlertByThreadId` (~7.93 s), which can be ordinary idle handoff, not
recoverable frame time. Slowest 5% vs fastest 50% of covered frames:
submit-thread *ready* time changed by only **+0.109 ms/frame**, and
the many other thread wait/running intervals overlap in time. Even the
ETW block with **321 hard faults** had p95 **37.9 ms** versus a block
with only 24 faults and p95 **37.3 ms**; temporal overlap cannot prove
faults caused the p95. **NO-GO** to removing locks/fences, unmapping
resources early or claiming a paging fix from this profile.

## GPU-pass instrumentation follow-up

`VICTORY_GPU_PASS_TRACE=1` produced **no records** in the first
diagnostic capture despite other per-frame diagnostics. Code review
found a likely gate mismatch: the flight recorder sampled from
`PRESENTS % card_every`, while the trace printed only when
`FRAME % 16 == 0`; their relative phase can suppress every trace.
Source changed to accept a `card_every`-wide window per 16 title
frames and added a deterministic modulo-phase test. This fixes a
**telemetry defect, not an FPS bottleneck**. It requires a new PGO
build and an actual trace run to establish GPU pass times; no gain
may be attributed to the fix.

Repo-wide `cargo fmt --all -- --check` reports extensive formatting
differences in many preexisting shared source files. These are not
regressions shown by the new instrumentation. Do not run blanket
`cargo fmt` over all agents' modifications merely to silence this
check; prefer targeted tests, Clippy, policy and `git diff --check`.

## Fourth run: long GPU pass trace and missing main submission starts

`D:/VIctory-data/profile/native60gputrace-1206a-1206-1028`, PGO EXE
`F7AA185F...`, 60 s gameplay after a cold preload and `AT=240`, same
quality settings with `VICTORY_GPU_PASS_TRACE=1`, flight/card sampled,
no WPR or verbose copy/pool census. Foreground and world-draw gates
passed. `frame_diagnose`: **2,162 QPC intervals**, p50 **27.3 ms**,
p95 **36.7 ms**, p99 **40.7 ms**, max **55.2 ms**, no freeze/crash.
PresentMon API-only: **2,121 events**, **97.97056%** window coverage,
p50 **27.2852 ms**, p95 **36.6156 ms**, p99 **40.7455 ms**;
still **no scanout/display timestamps**. Its higher p95 than the light
capture is not an FPS regression proof: scene and instrumentation differ.

The corrected GPU trace produced **20,023 parsable GPU records across
the entire run**, and zero parser issues. A read-only exploratory join
(`D:/VIctory-data/tools/native60_gpu_window_20261206.py`) restricted
events to QPC endpoints in the measured world window. It selected
**4,502 GPU events**: 135 complete DLSS intervals (p50 **1.4603 ms**,
p95 **1.6794 ms**), 804 `send_copies` (p50 **0.0093 ms**, p95
**0.0389 ms**), 805 `send_hashes` (p50 **0.0082 ms**, p95
**0.0112 ms**), 805 `send_passes` (p50 **0.0011 ms**, p95
**0.0092 ms**), and 135 `present_rest` (p50 **0.0287 ms**). These
are sampled labelled GPU intervals, **not** full GPU busy time.
DLSS's slow-frame vs fast-frame medians were **1.4613 vs 1.4582 ms**:
not evidence that degrading DLSS would fix p95. The large missing
piece is **end-only** GPU submissions with zero start tick: 759
`title_direct`, 118 `title_compute_kind`, 805 `send`, 135 `layer`
events in the window. Their true GPU duration cannot be reconstructed
from an end timestamp alone or gaps between host lists.

To measure that missing interval without changing actual work, a
subsequent **opt-in-only** `VICTORY_GPU_PASS_TRACE_START=1` option
was implemented in `crates/victory-gpu/src/host/stamps.rs`, requiring
`VICTORY_GPU_PASS_TRACE=1`: on already sampled direct-queue
submissions it reuses the *existing pre-created* start timestamp list
and the ordinary trailing list. The same code path already supports
timestamp starts for the detailed diagnostic timeline. It adjusts
existing list indices through the established `Host::submit` logic,
does not skip/modify barriers, fences, title commands or shaders, and
does not add extra GPU lists in normal operation with the flag OFF.
When both it and `VICTORY_FLIGHT_SEND_START=1` are set, it inserts
only **one** start list per sampled send, never duplicates it.
The extra start stamp has **unmeasured instrumentation overhead**, so
new diagnostic p95 is not a clean FPS A/B. Four targeted GPU tests,
including the default-OFF gate, passed, alongside targeted Clippy
`-D warnings` and `git diff --check`. The new PGO rebuild and live
validation of nonzero submission start ticks are separate gates;
**no GPU performance gain has been demonstrated**.

## Fifth run: full direct-queue GPU submission timestamps in gameplay

The subsequent release PGO with **opt-in submission brackets** built
successfully (exit 0) into `D:/VIctory-data/pgo/use/release/victory.exe`,
SHA-256 `432183B6A0C76B4DD1152948F64BE45267FDACC3EF5418906C12DF74DC14E481`.
Its prior `F7AA185F...` PGO and PDB were backed up to
`D:/VIctory-data/build-backups/before-gpu-pass-submit-brackets-20261206-103943`
with hashes. The installed player's `target/release` EXE/PDB have **not**
been replaced. The new Rust sources were not newer than the compiled PGO
at the pre-capture check, and the runner's per-capture SHA-256 matches.

Run `D:/VIctory-data/profile/native60gpu-bracket-1206a-1206-1044`:
Series X, 2560x1440, DLSS Performance preset `m`, LOD1.0 and FG OFF;
`AT=240 MEASURE=60 FRAME_DIAGNOSE=1`, external PM2.6 API-only collector
and focus watcher; both `VICTORY_GPU_PASS_TRACE=1` and new
`VICTORY_GPU_PASS_TRACE_START=1` enabled, but WPR, verbose pool/copy
profiles and `VICTORY_FLIGHT_SEND_START` disabled. World-draw and
foreground PID 18376 gates passed. The game did not crash or report a
freeze. This is **a diagnostic instrumentation run, not a clean FPS A/B**.

- **2,453 QPC intervals**: p50 **24.4 ms**, p95 **34.7 ms**,
  p99 **39.2 ms**, p99.9 **45.0 ms**, max **49.2 ms**;
  **2,178/2,453** exceeded the native 16.667ms target.
- PresentMon API-only independently selected **2,419 events**, time
  coverage **98.5135167%** and verified +10,800s CSV clock calibration:
  p50 **24.3775 ms**, p95 **34.7372 ms**, p99 **39.2334 ms**;
  displayed/scanout p95 remains **UNMEASURED**.
- Resident RAM **18.83 GiB**, private **12.89 GiB**, committed
  **24.74 GiB**, dedicated VRAM **7.78 GiB**, shared **3.68 GiB**.
  System-wide pages input ~**1,617/s** across the sampled window and
  available RAM minimum ~3.5 GiB; this does not identify faults on the
  frame's critical CPU path. GPU and memory require separation.
- Daylight screenshot shows a character, vehicles, vegetation and
  lighting without an obvious catastrophic render failure; **nighttime
  black skin and fog fragmentation are still unverified**.
- Error ledger contains six `E-GPU-PERF-DROP` warnings plus one loader
  optional pool-check warning and the expected Streamline message that
  FG's plugin was not requested. Do not suppress warnings. Device loss:
  none. The gameplay screenshot and selected window do **not** establish
  continuous foreground focus over the whole 60s.

`gpu_pass_diagnose.py` parsed **20,818** sampled GPU records with no
parser issues. Whole-run, sampled *individual direct-queue submission*
p50/p95: `title_direct` **3.958/8.695 ms** (3,333); `title_compute_kind`
**1.285/7.864 ms** (655); ordinary layer **0.034/0.050 ms** (766),
and sends **0.026/0.052 ms** (3,661). These are **GPU timestamps**
between real opt-in query commands, not guessed from CPU thread sleeps.
Unlike the prior run, all sampled submission categories now have
nonzero start timestamps and measurable durations.

Read-only window-filtered exploratory analysis saved outside the repo:
`gpu-pass/gpu_window_exploratory.json`. In the 60s window it selected
**4,506** sample records. Direct `title_direct`: **571** intervals
entirely contained inside a CPU Present QPC interval had p50
**3.314 ms** / p95 **8.631 ms**, excluding **141** crossing its
boundary; `title_compute_kind`: **122** contained p50 **1.284 ms** /
p95 **7.854 ms**, 11 crossing. Other labelled parts remain smaller;
the DLSS sample p50/p95 was **1.458/1.686 ms** (151 intervals).

A second exploratory script, external
`D:/VIctory-data/tools/native60_gpu_union_20261206.py`, groups only
the complete direct-queue `kind=send` brackets by **where their GPU
end tick falls on the CPU Present QPC axis**, clips out submissions
that cross CPU frame boundaries, and computes the **union**, not an
incorrect sum that would count a DLSS part twice inside a layer send.
In **200 sampled CPU Present intervals** with >=5 bracketted submissions,
the selected GPU union had median **12.536 ms**, p95 **17.132 ms**,
maximum **23.529 ms**. Of those, 87 intervals in the faster half of
CPU frame times had median sampled union **7.609 ms**; only ten in
the slowest 5% of CPU frame times had median **13.036 ms**. These
are **not** complete GPU busy/frame p95, and are **not** a causal
timestamp for the displayed frame: title frame hints, CPU present
boundaries, asynchronous playback, sampling and unbounded QPC clock
projection drift prevent that inference. Some GPU work is not sampled,
and other queues may contribute. Nevertheless the expensive measured
groups are **actual title drawing and compute submissions**, not the
layer's small copy/hash work or a uniquely slow DLSS pass.

### Optimization decision and remaining gates

The large GPU submissions are not one safe removable overhead. Historical
`TIMING=lite` and detailed replay split the title's instructions across
many indirect draws and dispatches, and the exact shader/program costs
can vary with scene. Historical same-quality async-compute experiments
worsened p95, adjacent indirect merge had **0/3,926 safe candidates**,
and removing argument clamps/barriers or queue waits would violate
known memory/lifetime semantics. GPU saturation (roughly 96% SM in
prior long captures), the old single-frame 17.56ms replay, and these
live sampled title submissions make a sizeable GPU bottleneck plausible,
but **do not prove a quality-preserving multi-ms fix**. Therefore
**NO-GO** for turning on unsafe flags or declaring an FPS gain.
`VICTORY_POOL_FENCED_SWEEP` and the two GPU pass trace switches stay
OFF by default; the latter are diagnosis, not speed switches.

Next material proof would be a scene-identical per-title pipeline
GPU-command breakdown, followed by a shader-semantic differential
test/replay and a controlled paired 60s lightweight gameplay A/B.
The initial frame QPC/Present API p95 was nowhere near 16.67ms;
the user-requested *displayed* p95 still cannot be certified without a
real display/scanout provider. Preserve original PGO installation and
backups until nighttime skin, fog, render fidelity and performance
gates are independently passed. No commit or push is authorized.

### Final post-instrumentation regression gate

The **full** `cargo test --workspace --locked -- --test-threads=1`
completed with exit **0** after the `VICTORY_GPU_PASS_TRACE_START` change.
`cargo clippy --workspace --all-targets --locked -- -D warnings`
also exited **0**, the offline capture/Python unittest suite passed
**77 tests**, `cargo xtask policy` accepted **588 files**, and
`git diff --check` exited **0** (Git warned only about future LF/CRLF
conversion for a PowerShell script, not a whitespace error). These
gates do not replace live nighttime render/FG-off/Streamline checks.
The baseline physical installation and previous PGO backups remain
untouched, and this integrated round made **no commit or push**.

## Sixth run: per-command GPU timing in a separate diagnostics build

To determine whether a single shader/pipeline explains the expensive
`title_direct`/`title_compute_kind` submission intervals, we built
`cargo build --locked --profile diag -p victory --features diagnostics`
with **exit 0**. This uses a separate binary
`D:/victory-gta6/target/diag/victory.exe`, SHA-256
`7777E3704A2700AA4D6162A0BD3D9ECF5AF2E944DC1E6D0D56F3017707456B12`.
It did **not** overwrite `target/release` or the PGO in the external
profile folder. The old diagnostics log was copied, with identical
SHA-256, to `D:/VIctory-data/profile/native60-command-diag-backup/`.

Capture `D:/VIctory-data/profile/native60cmdlite-1206a-1206-1101`
ran with `TIMING=lite`, `AT=160`, `MEASURE=25`, Series X/1440p/
DLSS Performance (`m` requested)/LOD1/FG OFF passed explicitly
as invocation arguments. The scripted title reached gameplay, and
its world/focus gate accepted PID **496** and the 25-second window
`1796565844..1796565869`. The diagnostic logger **did not emit the
release process-effective `switches in this process` line**, so those
arguments cannot be independently attested by that log. The report's
saved panel still says LOD0.75, FG2 and DLSS preset `e`; those are
not the explicit invocation overrides. This run is **not** a certified
same-preset visual/performance A/B.

The diagnostics timing added GPU stamps per command and much more
memory/recording work. Its **646 legacy batch-selected frame intervals**
had p50 **40.0 ms**, p95 **55.4 ms**, p99 **63.9 ms**, max **109.4 ms**;
batch boundaries are uncertain. The process held ~22 GiB resident/
16.2 GiB private, 27.1 GiB commit, 7.7 GiB dedicated GPU memory and
7.1 GiB PC/shared GPU mappings. **Never compare these p95 values to
the release PGO as if they were a regression**. No device removal or
freeze was reported. The diagnostic error ledger did record **28**
`E-GPU-HOST-DROPPED-FRAME-WITHOUT-HOST` indirect-pipeline warnings,
**one** pipeline-being-made warning, and three performance-drop
warnings, plus the expected Streamline notice about FG not requested.
Those warnings must remain visible; the run is not proof of perfect
rendering or gameplay output.

In its **25-second accepted gameplay window**, `TIMING=lite` attributed
~**21.3 ms of title command GPU work per frame** across **1,510
command kinds/pipelines**: **12.3 ms** in ~5,532 indirect commands,
**6.0 ms** in ~1,596 dispatches, **1.5 ms** in ~807 mesh commands,
and **1.0 ms** in ~182 draws. These are *timed diagnostic* per-command
intervals, and cannot be added directly to PGO CPU-frame times or used
as an independent scanout metric. The 5-second log windows just before
the measured finish were broadly stable at ~20.7-21.3 ms of timed
commands, rather than suggesting a single intermittent shader spike.

Largest pipeline labels in that window were:

| Label | Attributed ms/frame | Critical qualification |
|---|---:|---|
| `indirect [vertex 61f630a887402a5e, pixel 726626738728f2e7]` | 1.49 | Historical `TIMING=lite` source audit proved this label absorbs a subsequent **unlabelled DLSS evaluation**; the shader itself was <0.04ms in replay. **Not** a 1.49ms shader optimization opportunity |
| `indirect [compute be6ce5d849d51127]` | 0.76 | Candidate for isolated semantic/replay study, but even eliminating all its GPU cost would be far short of the missing ~18ms of native-p95 budget |
| `dispatch [compute 34fb51b8a0312e82]` | 0.61 | Earlier attribution audit found this label includes an **unlabelled ambient pass**; cannot assign all 0.61ms to its compute shader |
| Multiple indirect mesh pipeline families | 0.2-0.6 each | Costs are distributed among hundreds of calls/frame and depend on title geometry/picture; no legal merger/semantic shortcut shown |

The first and third apparent leaders are **known attribution pitfalls**
from `docs/findings.md` and `docs/tried.md`; they must not be ported,
skipped or rewritten on the strength of these label totals. The new
per-command trace reinforces the earlier live submission findings:
the GPU workload is distributed across **thousands** of indirect and
compute commands, not one expendable layer pass. A redesign that
preserves output would need a command-level semantic proof and
per-target image/replay differential, plus a same-scene 60s release
PGO A/B after warm-up. **NO-GO** for one blind shader change,
unsafe barrier/fence removal, lossy preset changes, or a claimed FPS
improvement in this round.

**Final state:** the safely gated allocator sweep and CPU/GPU/API
instrumentation are implemented; Rust workspace tests, Clippy strict,
77 Python tests, asset policy and `git diff --check` passed after
the final PGO code change. The latest PGO is still
`D:/VIctory-data/pgo/use/release/victory.exe` (`432183B6...`), not
the user's installed `target/release/victory.exe` (`156733E5...`).
Neither native 60 FPS p95 nor displayed scanout p95 was proved.
Night-time black skin and fragmented fog remain **open visual
regression gates**. No file cleanup/reset, commit, or push is authorized.

## Seventh follow-up: diagnostics runtime-settings evidence gate

The sixth run left its effective preset unverified because the
`switches in this process:` line was emitted only inside the
`#[cfg(not(feature = "diagnostics"))]` release frame-rate path in
`crates/victory-gpu/src/frames.rs`. The diagnostics build gets its
frame-rate lines from `host::Meter`, so this logging omission was a
build-mode bug, not evidence that the launcher ignored its overrides.

Made `switches_once` available in both modes and call it on the first
diagnostics presentation (still once per process). The release path
retains its existing first-frame-rate-line behavior. It reads the
already-present environment switches and emits an info log only;
**no game command, shader, resource, GPU fence, graphics state or
rendering option was changed**. `cargo clippy --locked --profile diag
-p victory --features diagnostics -- -D warnings` and
`git diff --check` completed with exit **0**. The previous sixth-run
diagnostic capture remains **uncertified**: its already-recorded log
cannot be retroactively changed. This patch itself is neither an FPS
optimization nor a demonstrated gameplay/visual fix. A newly built
diagnostics executable would be needed to observe the added log line;
the player's `target/release` executable was not replaced.

## Read-only follow-up: reject unproven GPU and night-scene shortcuts

An independent review of `indirect/merge.rs` and the existing
`rec1203/capture-2` evidence found **zero semantically joinable
ExecuteIndirect commands out of 3,926** in the recorded frame. The
frequent root-constant changes, different pipelines, signatures and
intervening hazards mean the nominal cost of thousands of commands
is **not** a legal merging opportunity. `CLAMP_PROVED` already failed
to establish a p95 improvement in historical paired runs; do not
remove its barriers or apply unsafe state shortcuts. The title's
indirect/mesh workload remains a major analysis target, but no safe
command deletion or multi-ms win was established in this review.

The 0957 invalid warm-up's opt-in pool census saw up to **15 MiB**
of logically ready MAPPED pieces blocked behind a FIFO head; this
is **not physical RAM reclaimed** and does not justify claiming
`VICTORY_POOL_FENCED_SWEEP` reduces p95 or RSS. The positive
pieces-queue planning path had p95 **15 microseconds** per positive
submission, so it is not a demonstrated source of the missing
roughly 18 ms/frame of native p95 budget. No new capture was run.

For night-time black skin, the last logged
`E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW` on slot 0 shows a possible
null-view substitution in `draw.rs`, **not** proof that the lost
descriptor feeds skin or a scene LUT. Scene-pipeline wait support
from the earlier #335 investigation also does not prove that the
needed LUT was produced and sampled correctly. The fog artefact
likewise has no known last pixel-writing pass in existing captures;
the already-tested indirect-ambient surface-block fix is not a
fog reconstruction test. Both visual issues remain **NO-GO for
speculative code changes** until a defective nighttime `frame.bin`
supports a pixel/slot/producer flow comparison. Preserve interior
lighting and avoid hiding the issue by blur or reduced quality.

### Display certification remains blocked by the collector, not by a missing label

Read-only inspection of previous full PresentMon 2.6 and FrameView
attempts, including the elevated independent DXGI stand-in, found no
usable display-tracking CSV. The API-only PresentMon trace reports
valid DXGI `Present` intervals but **no** `MsBetweenDisplayChange` or
`PresentMode`; the existing xperf DXGI API events also lack an
observed, display-linked DxgKrnl PresentHistory/MMIOFlip/VSyncDPC
sequence. An ETW event name in a provider manifest is not evidence
of a recorded flip. Existing tools cannot certify displayed-frame p95.
The future gate is a short, separately approved ETW run confirming
real display-linked events, loss-free PID/swapchain/flip correlation,
then a verified decoder with at least 100 display changes and >=95%
interval / >=90% time-window coverage. Even that certifies
**display-change intervals**, not physical scanout without additional
hardware/display attribution. No new ETW, display or gameplay test was
performed here.

### Final replay candidate verdict

The labelled `indirect [compute be6ce5d849d51127]` **0.76ms/frame**
from the sixth run is not a confirmed isolated shader duration:
`TIMING=lite` can charge later, unlabelled work to the preceding
command. Neither inputs/outputs nor an equivalent replacement have
been proven. **NO-GO** for rewriting that kernel on the label alone.
The strict merge path would need around **250 legally joinable
ExecuteIndirect calls/frame** at the historical ~1.2us/command to
offer a 0.3ms raw ceiling; the recorded frame had **zero**. Both this
candidate and barrier/clamp removal therefore fail the evidence and
synchronization gates. If a future capture identifies actual eligible
joins, first prove immutable per-draw root descriptors, byte-identical
all-target replay output, alias lifetime and fences; only then run a
same-scene uninstrumented paired gameplay A/B. There is **no safe
multi-ms FPS optimization substantiated by this round**.

## Eighth follow-up: night-material producer classification and diagnostic trace (2026-12-06)

The user requested another integrated round preserving the previously measured
Series X / 2560x1440 / DLSS Performance preset `m` / LOD1 / FG OFF baseline,
with highest priority on the real nighttime black-skin and blocky-fog defects.
At entry: `main` remained `07a24228`, **ahead seven** of `origin/main`, with
all existing dirty and untracked work preserved. There were no game, Cargo,
Rust compiler, linker or PresentMon processes, no active WPR recording and
no active capture lock. External PGO SHA-256 was
`432183B6A0C76B4DD1152948F64BE45267FDACC3EF5418906C12DF74DC14E481`;
the untouched player installation was
`156733E5EFE562B4F2373693D5732DCCDE29457C1D5FE87FD7E84239D0CBAAE8`.

### Proven code gap in a first-scene bake (limited correctness fix, visual gate open)

`draw.rs` already recognizes two private-title `draw.bake_geometry` shaders
as shared geometry for one-off ped/decoration bakes, including graphics
pipelines whose pixel shader is a new/unlisted variant. Previously
`pipeline/make.rs::scene_input` classified only `pipeline.scene_input` and
`draw.bake_pixel`; a valid bake PSO identified through its geometry alone
received the normal graphic-pipeline first-use priority and could lose its
one-shot producer to the shorter frame budget. The title facts contain 12
scene shaders, two unique geometry bake shaders, and seven listed bake pixels.

Changed **only the classification logic** in
`crates/victory-gpu/src/pipeline/make.rs`: the cached, deduplicated
scene list now also contains `draw.bake_geometry`, and a pure
`matches_scene_input` helper makes that rule directly testable. The existing
pixel-shader classifications remain. Prewarm/early priority follows the
existing semantics of scene producers; the **up-to-10-second shared worker
wait** still requires `VICTORY_SCENE_PIPELINE_WAIT=1`. The change does not
alter the deadline, shaders, descriptor contents, UAV/alias barriers, fences
or GPU memory. On a cold build, more recognized scene PSOs may be promoted
and may wait for a worker, so startup latency must be observed rather than
assuming a free FPS gain. The nearby reporting correction treats a completed
`Pending::made=Some(None)` as a **refused** pipeline, not `made=yes`.

Deterministic source tests include
`an_unlisted_bake_pixel_still_gets_the_scene_wait_from_its_geometry`
(known geometry + deliberately unknown pixel, scene gate ON/OFF)
and `refused_scene_pipeline_is_not_reported_as_made`.
This proves a **classification bug and its regression protection**, not a
causal proof that this exact variant was missing in the player's black face.
**Black skin remains OPEN** pending a defective nighttime pixel and its
actual producer-to-LUT/descriptor chain. The archived issue's single
`E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW` WARN on slot zero is likewise not proof
that the corresponding null view feeds the face shader.

### Bounded opt-in missing-view evidence, not a rendering change

In `crates/victory-gpu/src/draw.rs` added
`VICTORY_MISSING_VIEW_DETAILS=1` (**OFF by default**) for cases where a
shader-declared table view resolves to `None`. It retains the existing
`host.make_null(index)` and original
`E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW` WARN exactly as before. When enabled,
the additional `E-GPU-DRAW-MISSING-VIEW-DETAILS` WARN identifies the title
frame, pipeline address, root-table slot, descriptor offset, original table
address, cached/title source, declared resource kind and stage/hash list.
It reports only the first 256 unique `(pipeline, root slot, descriptor
offset)` identities, with no per-frame unbounded log allocation; tests
cover uniqueness, identity and the cap. The new ID is registered in
`crates/victory-core/src/errid.rs`. Logging cannot prove that the pixel
was black; compare its shader and descriptor against the pixel replay.

The first full workspace test exposed that the new WARN ID was missing from
the registry (`errid::tests::every_id_in_the_sources_is_registered_and_every_row_is_used`,
exit 101), so the ID was added before repeating the gates. This failure is
preserved in `D:/VIctory-data/issues/night-causal-capture-20261206/rust-workspace-tests.log`;
do not report the initial run as a pass.

### Nighttime replay entrypoint and unresolved limitations

Existing screenshots (`issues/black-skin-review-20261206/scene-previous-build.jpg`
and the 1006 gameplay sample) show **daytime, normally colored** skin. Existing
`frame.bin` files in `rec1202`/`rec1203` record unrelated older scenes and
omit lists on other queues; there is **no captured defective nighttime pixel**.
The fog's last writer is unknown. `ambient::Air`/`March`, water-volumetric
Wave32 local memory, implicit compute-mip LOD and texture-page residency
remain distinct **hypotheses** that cannot justify a shader, mip or blur fix.
Keep the prior interior lighting improvements and `LEVELS_ON_DEMAND=0`.

Outside Git, a focused manual nighttime recorder is prepared under
`D:/VIctory-data/issues/night-causal-capture-20261206/`:
`start-night.ps1 -Defect skin|fog`, `trigger-night.ps1`, and `README.txt`.
It requires a **dedicated diagnostics executable** at
`D:/VIctory-data/tgt-night-render-1206/diag/victory.exe`, aborts on an
active game/build/capture lock/WPR, checks the target executable before
triggering, and saves one `VICTORY_RECORD` frame in a unique external folder
while the user holds the real defect on screen. It forces Series X, 1440p,
DLSS Performance `m`, LOD1, FG OFF, logs opt-in missing-view context, and
preserves the previous diagnostic log. Its PowerShell AST checks passed.
The capture is **not** a performance comparison: it may stall for seconds
and needs many GiB; `frame.bin` plus `notes.txt` must exist, otherwise
`failed.txt` is evidence of incomplete recording. Once present, compare
affected face/fog pixels and adjacent normal pixels with
`victory replay <capture> --pixel X,Y --bound-slots 8` (repeat for
good and bad pixels), then use `--flow 3..7 --flow-draws --flow-slots 64`
on identified list numbers, `--slots 3:42` for an identified command,
and `--images <outside-repo-folder>` for the relevant output resources.
These are separate replay invocations; `--slots`, `--flow` and `--images`
each require an argument. Inspect the last writers, descriptors,
resource mips/slices and producer barriers,
then construct a deterministic shader/descriptor regression. The scripts
are prepared; **no new gameplay, nighttime recording or image fix has yet
been verified in this follow-up**.

### Performance and release gates remain separate

Independent read-only GPU review of the existing 1044 bracketed 20,818
events and 1101 `TIMING=lite` output again found no safe substantial
quality-equivalent GPU shortcut. The `be6ce5...` 0.64-0.83ms labelled
interval is not an isolated shader time; `61f...` absorbs DLSS and
`34fb...` absorbs ambient. Indirect merge, clamps, root repeats and
send/copy work are already bounded or rejected, not newly optimized.
**GO only for the narrowly proven scene classification and opt-in
diagnostic context; NO-GO for speculative fog, shader/buffer, barrier,
alias/lifetime, or GPU-speed changes.**

There was no new uninstrumented 60-second matched-scene A/B: the current
native QPC/API baseline remains p95 **34.4ms**, not p95 16.67ms. Neither
QPC nor PresentMon `--no_track_display --no_track_gpu` measures actual
display scanout. The user-requested **displayed-frame p95/p99** remain
**UNMEASURED**. Frame Generation was off in the available native captures;
the historical Streamline FG/`DXGI_ERROR_DEVICE_REMOVED` incidents remain
**UNVERIFIED** after these changes. All WARN/ERROR sources stay visible.
No commit, push, release, reset, clean, global formatting or replacement
of the player installation or previous PGO was performed.

### Final gates, separate diagnostic binary and reproducibility

After fixing the registered WARN ID, the second full Rust run still caught
an **alphabetical ordering** error in `errid.rs` (the new `MISSING` row
preceded `MESH`); the sorted registry tests then passed. A later full run
reached the asset-policy gate, which rejected the test fixture's quoted
16-digit hexadecimal placeholder in `pipeline/make.rs`. It was changed to
clearly synthetic non-hex fixture labels; no private title hashes or title
assets were added to Git. All three failed intermediate logs and the final
passing log are preserved outside the repository in
`D:/VIctory-data/issues/night-causal-capture-20261206/`.

The **final** validation was:

| Gate | Command | Result |
|---|---|---|
| Rust workspace incl. doc-tests | `cargo test --workspace --locked -- --test-threads=1` | **PASS**, exit 0; victory-gpu 978 passed/50 ignored, victory-shader 440 passed/8 ignored; new bake/descriptor/registry tests passed |
| Clippy strict | `cargo clippy --workspace --all-targets --locked -- -D warnings` | **PASS**, exit 0 |
| Capture/Python regression | `python -B -m unittest discover -s scripts/capture -p 'test_*.py' -q` | **77 PASS**, exit 0 |
| Asset policy | `cargo xtask policy` | **588 files OK**, exit 0 |
| Git whitespace | `git diff --check` | **PASS**, exit 0; only existing future LF-to-CRLF warning on `presentmon-window.ps1` |
| Night recorder script grammar | PowerShell parser on `start-night.ps1`, `trigger-night.ps1` | **PASS**, both ASTs valid |

The isolated build (no player install, no game) used:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-night-render-1206
```

Result: **exit 0**, `D:/VIctory-data/tgt-night-render-1206/diag/victory.exe`,
29,267,456 bytes, SHA-256
`9CD89D41103F6544906B66BE4D4329518D34D41E9973AAD66DC8875879A433A9`.
`victory --version` returned `victory 0.1.0` exit 0; `victory replay
--help` exposed the expected `--pixel`, `--bound-slots`, `--flow`, `--slots`
and `--images` parameters. This only validates executable startup/CLI,
**not** a night render, VRAM budget, defect cure or p95 improvement.

The manual script's first real `-PreflightOnly` attempt caught a PowerShell
reserved-variable error from using `$home`; both scripts now use
`$captureHome`. The second syntax check and a **live read-only preflight**
returned `NIGHT_CAPTURE_PREFLIGHT_OK` with the new diagnostic hash and
exit 0. The `-PreflightOnly` mode launches no game, makes no recording
folder and changes no file. The actual nighttime trigger still requires
a visible defective scene controlled by the player; no such capture or
nighttime screenshot was claimed.

Post-build hash verification reconfirmed, unchanged:

- Player: `D:/victory-gta6/target/release/victory.exe`,
  `156733E5EFE562B4F2373693D5732DCCDE29457C1D5FE87FD7E84239D0CBAAE8`
- External PGO: `D:/VIctory-data/pgo/use/release/victory.exe`,
  `432183B6A0C76B4DD1152948F64BE45267FDACC3EF5418906C12DF74DC14E481`
- Previous diagnostic install: `D:/victory-gta6/target/diag/victory.exe`,
  `7777E3704A2700AA4D6162A0BD3D9ECF5AF2E944DC1E6D0D56F3017707456B12`

At post-build inspection, `victory`, `cargo`, `rustc` and `link` were idle
and WPR was not recording. Neither a game nor a 60-second performance
A/B was run during this follow-up. **Night black skin OPEN; square fog
OPEN; FG/DEVICE_REMOVED OPEN; native p95 goal NOT MET in prior light
baseline; displayed p95/p99 UNMEASURED.**

## Ninth follow-up: independent offline visual/GPU audit and evidence correctness (2026-12-06)

This continuation deliberately **did not launch the game, overwrite a
recording, or perform the operator-dependent nighttime `trigger-night.ps1`**.
Initial reconciliation: `main` at `07a242287c50c754392cfab1c42aad95df217705`,
seven commits ahead of `origin/main`; 42 pre-existing modified tracked files
and the existing untracked sources/data documentation preserved. No active
`victory`, `cargo`, `rustc`, `link`, WPR, xperf or PresentMon process; WPR
reported `WPR is not recording`, capture lock absent and capture queue empty.
All four executable SHA-256 values remained unchanged from the preceding
section: player `156733E5...`, separate PGO `432183B6...`, installed old
diagnostics `7777E370...`, isolated night diagnostics `9CD89D41...`.
`frames.rs` effective-settings diagnostics logging, `pipeline/make.rs` bake
classification, and `draw.rs` `VICTORY_MISSING_VIEW_DETAILS=1` all remained
in place. No Git/reset/clean/format/commit/push/release was performed.

### Real offline bake-input failure *condition*, not yet a live bad-face cause

In `crates/victory-gpu/src/draw.rs::State::bake_sources` (lines ~4336-4401),
`range = None` is recreated for **every shader stage**. CBV constants are
read in the current stage, but the structured SRV buffer scan runs only for
the last/pixel stage. Therefore when geometry supplies a record interval
and pixel supplies the SRV without repeating that CBV, the interval is
forgotten and the scan falls back to the first 64 KiB of the buffer.
An in-memory synthetic example used 300 records of stride 304; one texture
slot only in record 250 (offset 76,000), with a CBV range `[250,251)` in
the geometry stage. The current cross-stage selection misses that source;
selecting the matching interval reaches it. This is a **provable conditional
control-flow omission**. The `bring_bake_sources` loop then has no way to
upload a source whose slot never appeared in the candidate set. But the
archived live logs do not record `t.used`/CBV/SRV assignments of each stage
for the offending ped material, and there is no bad nighttime pixel writer.
The archived replay listings only establish unrelated compute scene
producers; the log's real mesh/pixel bake PSOs do **not** prove their CBV
layout. It would be unsafe to propagate an unrelated stage's range into
all pixel buffers: this could scan wrong records, upload extra textures,
consume VRAM and still miss the real material. **NO-GO on changing the
renderer** until matching stage/resource metadata and a regression
exercising the *actual* `State::bake_sources` are available. No speculative
test-only duplicate of the production scanner was added.

### GPU-work architectural screen: no legally deletable work proven

Read-only parsing of the **verified** older `rec1203/capture-2/frame.bin`
(40,365,257 bytes; exact replay wire version; older scene, with nine
other-queue lists and two swapchain waits omitted) counted 31,906 commands,
2,007 direct dispatches, 526 mesh dispatches and 3,926 indirect executions.
Zero direct/mesh dispatches have a zero dimension and zero indirect calls
have maxCount=0: an exact empty-command skip would save **0 ms**.
There are 1,312 neighboring *GPU-work operations* with equal opcode and
argument words, but **zero literally consecutive equivalent GPU commands**;
1,125 have intervening state-setting calls. The frame also holds 9,535
root-set operations, 4,114 descriptor-table sets, 2,748 root views,
977 UAV barriers, 2,317 legacy resource transitions and 175 enhanced
barrier calls. Identical dispatch arguments do **not** imply equal descriptors,
input generations, output buffers or absence of side effects; an attempted
reuse/reorder would need a proven shader/resource version and alias DAG.
Existing 1044 brackets give `title_direct` sampled p95 8.695 ms and
`title_compute_kind` p95 7.864 ms, **whole-submission durations**, not
independent kernel costs or additive p95 bounds. The labelled `be6ce5...`
interval remains confounded. **NO-GO for deleting/reusing/reordering
indirect/dispatch work or changing sync based on these records; no
material GPU p95 improvement is established.**

### Displayed-frame provenance: real history does not prove flip or scanout

A read-only full-event examination of existing
`D:/VIctory-data/profile/native60integ-1206b-1206-1006/cpu-hardfault.etl`
used xperf's DxgKrnl provider dumper, counting only real events **after
the manifest header**, not provider schema names. Over a 16.67-second
record it found 2,916,516 DxgKrnl events, **zero lost events/buffers**,
995 `PresentQueuePacket` start/stop pairs, 996 `PresentHistory Info`,
995 `PresentHistory Stop` and 967 `PresentHistoryDetailed Start` events.
This corrects an overly broad statement that *no PresentHistory events*
were recorded; real producer-to-DWM history data exists. The trace has
**zero actual `MMIOFlip`, `VSyncDPC` or other Flip events**. Its many
`VSyncSmoothenedTime` events are DWM scheduler estimates, not independent
physical display changes. The sample includes VIctory PID 2532, DWM PID
1960 and unrelated Chrome PID 3716; correlating a historical token to
DWM consumption would establish a software path, **not** monitor scanout.
No defensible displayed-frame p95/p99 can be calculated from it. An
appropriately focused capture with real display-linked flip events and
verified PID/swapchain/monitor coverage remains the gate. The original
PresentMon API-only CSV remains explicitly **API-only**. Official PresentMon
`MsBetweenDisplayChange` requires display tracking; it is not present here.

### Corrected offline analysis integrity: PID reuse and saved-panel mismatch

`scripts/capture/dxgi_etw_fallback.py::diagnose` previously paired
`Microsoft-Windows-DXGI/Present` events by numeric PID and thread alone.
Across a long ETL, Windows can reuse a PID; another application could then
be silently included in the same stream. The parser now remembers the
recorded process name case-insensitively, rejects mixed names for one PID,
and includes `process_name` in the API-only result. Two synthetic tests
cover PID reuse and case-insensitive continuity. The metrics remain
DXGI **call** intervals, not displayed frames or scanout.

`scripts/capture/report.py` formerly labelled every difference from the
saved panel as `not a matching quality baseline`. That was misleading for
intentional A/B overrides: the 1044 saved panel specified DLSS `e`, LOD
`0.75` and FG `1`, yet **the actual process log recorded DLSS `m`, LOD
`1`, FG `0` and Series X/1440p**. New pure
`scripts/capture/preset_audit.py::{read_process_switches,native60_core_status}`
and `test_preset_audit.py` verify the required *runtime* core fields, and
`report.py` now presents panel differences as overrides rather than
automatic invalidation. Offline audit of that 1044 log returned
`('MATCH', [])`. Missing runtime fields fail closed; present but wrong
values return `MISMATCH`. The match certifies **only core settings**, not
scene/camera, water/RT fidelity, actual DLSS output, frame pacing, focus or
scanout. The saved panel has water disabled and differs from the requested
benchmark, so do not silently adopt it or change the user's choices.

The capture Python suite passed **83 tests** after this change (including
four new preset tests and two PID tests), `cargo xtask policy` passed
with **590 permitted files**, and `git diff --check` passed; it emitted
only the pre-existing line-ending advisory about
`scripts/capture/presentmon-window.ps1`. These were offline analysis
changes, not GPU runtime/shader modifications. No new build or FPS
benchmark was claimed for them.

**Status remains distinct:** black skin nighttime **OPEN** (no bad pixel
producer); square fog **OPEN** (no proven last writer); FG/Streamline
`DXGI_ERROR_DEVICE_REMOVED` **OPEN** (not exercised); native p95 target
**NOT MET by prior 34.4ms light reference** (no comparable new A/B);
displayed-frame p95/p99 **UNMEASURED** (API presents and PresentHistory
do not establish physical display changes). No resolution/LOD/fidelity
reduction, additional VRAM allocation, or claimed FPS gain was made.

### Streamed mips, fog and the actual launcher defaults

The offline shader/texture revisit found a **documentation vs launcher
default distinction**, not a proven shader corruption: bare `victory-gpu`
defaults the streamed-mip pager off, but the player defaults file now
requests `VICTORY_STREAM_PAGER=1` alongside pieces/video/capacities.
Commit `da1d5d26` introduced that request on **December 5**; the original
square-fog/night-skin complaint occurred **December 4**, before this new
default. It cannot be caused by that later default alone. Furthermore
`apps/victory/src/run.rs` only arms the pager if required title facts and
streaming hooks match; request != installed hook. There is no archived
defective-pixel `frame.bin` or producer-to-streamed-SRV proof. Existing
`texevents::from_level` remaps 2D/3D MostDetailedMip, MipLevels and
MinLODClamp, whereas the Air froxel postprocess uses 3D R11G11B10 UAV and
the March clamp uses 2D RGBA16F mip0. Their resource handles are not
proven to originate from streamed-mip resources in the affected run.
**NO-GO** for disabling the pager, changing mip levels or applying blur
without a real bad-pixel resource/descriptor chain. The accompanying
texture documentation was corrected to distinguish internal defaults,
player launcher requests and actual armed runtime behavior.

The older `smoke-A-base` / `smoke-B-mem` samples quoted by the current
player defaults are **one paired exploratory run** (100 seconds with only
last-30-second means); their logs show `VICTORY_DLSS=ngx` and
`VICTORY_NATIVE_1440P=-`, unlike the required native-60 Streamline 1440p
DLSS `m` baseline. The quoted change in mean frame time (36.0 -> 30.8ms)
and working set is **not** a verified full-quality Series X 1440p native
p95 or displayed-frame gain, and must not replace the 34.4ms reference.

### New ETW software-history attribution (separate from displayed frames)

An additional **offline-only** processor was added at
`scripts/capture/etw_present_history.py`, with ten synthetic tests at
`scripts/capture/test_etw_present_history.py`. It consumes *existing* xperf
DxgKrnl text (`-add_fieldnames`) stored **outside Git**, not a fresh ETW
recording. The source ETL was
`D:/VIctory-data/profile/native60integ-1206b-1206-1006/cpu-hardfault.etl`.
Its processor requires strict time order, one pending producer per reusable
token, consistent Model/TokenData/Flags/CustomDuration/VmBusChannel,
victory PID/process name, exactly one nearby same-PID/thread
PresentQueuePacket/Start and Present/Info within 100 microseconds, one
window/context/dimension set and a completed DWM PresentHistory/Stop. It
rejects overlapping token uses, changing processes/windows, failed presents
and missing pair components instead of guessing an origin. No source ETL,
game data or private window identifier is stored in the repository.

Offline command form, with a private existing export only:

```powershell
xperf -i D:/VIctory-data/profile/native60integ-1206b-1206-1006/cpu-hardfault.etl -a dumper -provider '{802EC45A-1E99-4B83-9920-87C98277BA9D}' -add_fieldnames -o D:/VIctory-data/issues/native60-etw-history-review-20261206/history.txt
python -I -B scripts/capture/etw_present_history.py D:/VIctory-data/issues/native60-etw-history-review-20261206/history.txt --pid 2532 --json D:/VIctory-data/issues/native60-etw-history-review-20261206/history-summary.json
```

The already examined trace had **513/513 matched** VIctory producer starts
and DWM stops, producer PID **2532**, DWM PID **1960**, one window,
2560×1440, plus **481 paired other-process events**. One initial orphan
stop and one final incomplete Chrome start were excluded at the trace
boundaries. Distinct process histories reused only **two tokens**; the
strict ordering and payload tests, not token equality alone, established
the software pairing. Nearest-rank, QPC-relative interval from
`PresentHistoryDetailed/Start` to `DWM PresentHistory/Stop`:

| Historic software handoff | Value |
|---|---:|
| Samples | 513 |
| p50 | 15.076 ms |
| p95 | 21.683 ms |
| p99 | 24.966 ms |
| maximum | 25.749 ms |

**These are not frame intervals, monitor-display changes, rendered FPS,
scanout times, or the requested displayed-frame p95/p99.** DWM completion
can precede or differ from physical scanout. The original ETL contains
no real flip/VSyncDPC chain to prove monitor timing. The parser also
assumes its near-simultaneous same-process/thread window Present/Info
belongs to the same producer history, an association supported by unique
order/context but **not by an HWnd on the DWM Stop itself**. Keep this
limitation visible; do not conflate p95 **21.683ms software handoff** with
the still-unmet native frame p95 **34.4ms** reference or the unmeasured
displayed p95/p99. The synthetic ETW tests passed **10/10**.

### Test-artifact contamination found and preserved outside Git

While adding the Python diagnostics, a syntax-only `python -B -m py_compile`
call wrote `.pyc` bytecode despite `-B`. The first full Rust workspace
test run reached `xtask::policy::repository_passes_policy` and failed
**only** because three bytecode files under
`scripts/capture/__pycache__/` violated the no-binary asset policy.
Those three generated files, and one additional generated by the concurrent
ETW analyst, were **moved without overwrite** to
`D:/VIctory-data/issues/native60-offline-gates-20261206b/generated-pyc-preserved/`.
Nothing else in the cache, saves or repo was reset/cleaned/deleted.
After preservation, `cargo xtask policy` reported **592 files OK** and
`python -I -B scripts/capture/test_etw_present_history.py` passed 10 tests;
the complete offline `python -B -m unittest discover -s scripts/capture
-p 'test_*.py' -q` passed **93 tests**. Do not report the first aborted
workspace run as a pass; its log remains
`D:/VIctory-data/issues/native60-offline-gates-20261206b/workspace-tests.log`.

### Deeper, state-aware indirect/dispatch resource audit — NO-GO

The standalone **read-only** offline DAG audit was saved outside the repo
under `D:/VIctory-data/issues/native60-dag-review-20261206/` as
`dag_offline_worker5_1142.py`, `dag_review_worker5_1142.json` and
`dag_review_worker5_1142.md`. The parser consumed the entire validated
40,365,257-byte VICFRAME v1 capture; counts agree with the recording's
71 submissions/336 lists/31,906 commands. It compared command opcode,
arguments, active pipeline, the **correct root type**, constants, descriptor
tables and heap epochs, then possible UAV output generations and intervening
work/barriers. This is stricter than counting repeated dispatch arguments.

Across 2,499 successive occurrences of the same opcode/argument words,
**zero** were immediately adjacent commands; 1,793 also retained the same
pipeline. With the actual graphics/compute root selected from the command
signature, only **five** pairs retained all inspected state, all direct
compute dispatches. A previous preliminary count of 48 additional indirect
pairs was rejected after identifying the `DISPATCH_MESH` indirect signature:
it binds **graphics** roots, not compute roots. The best still-matching pair
was submit 4, list 15, commands 516 vs 548, dispatch (23,13,1), same
pipeline and root binding, but an intervening dispatch, indirect dispatch,
UAV barriers and transitions changed possible output generations of both
bound UAV resources (1 -> 3). The other four pairs cross hundreds to
thousands of GPU commands, barriers and title-memory deltas. Exactly
**zero** operations were proved semantically redundant or side-effect-free;
no shader, barriers, waits or resource allocation was modified.

There were 29,770 placed resources in 385 shared heaps; no exact
heap/offset aliases or buffer-interval overlaps were found, but texture
allocation extents and the nine unrecorded cross-queue lists make a
complete global alias/resource-lifetime proof impossible. The nominal
ratio of five candidate pairs to 6,459 recorded dispatch/mesh/indirect
operations is 0.077%, **not a speed-up prediction**: there is no isolated
GPU timestamp for their individual cost. The **proved deletable-work
bound is zero operations / zero milliseconds**, and no representative
native p95 A/B was conducted. Revisit only with shader read/write/atomic
reflection, exact resource versions and cross-queue fences and then
byte-for-byte replay images/raw buffers before any source change.

### Final integration gates and isolated diagnostics build (ninth follow-up)

No game process, current measurement, pending manual night trigger or active
WPR recording was present at either admission or final inspection. The
changes in this follow-up are exclusively analysis/diagnostics scripts,
their deterministic tests and documentation, plus `#[cfg(test)]` tests of
the **existing** `texevents::from_level` implementation. There is **no
production renderer, shader, barrier/fence, pager, VRAM or gameplay change**.
The prior `frames.rs`, `draw.rs` and `pipeline/make.rs` changes are preserved.

Exact source edits/additions for this follow-up:

| Source | Change |
|---|---|
| `scripts/capture/dxgi_etw_fallback.py::diagnose`, `test_dxgi_etw_fallback.py` | Refuse API-event PID/name reuse across different applications; expose name and two new synthetic tests (same-name restart still requires separate lifetime evidence) |
| `scripts/capture/preset_audit.py::{read_process_switches,native60_core_status}`, `test_preset_audit.py` | New fail-closed check of Series X, native1440p, DLSS Performance preset m, LOD 1.0, both FG paths off (four tests) |
| `scripts/capture/report.py` | Show requested panel and applied runtime settings separately; report overrides, not automatic invalidation; safely import sibling under `python -I` |
| `scripts/capture/etw_present_history.py::diagnose`, `test_etw_present_history.py` | Private offline DxgKrnl software history analysis only, strict PID/window/context/token/queue pairing, ten tests; does not claim display timing |
| `crates/victory-gpu/src/texevents.rs::level_view_tests` | Three Rust tests exercising real `from_level` 2D/3D clamp placement, mip bounds and invalid-view rejection; no production code changes |
| `docs/render/07-textures.md`, this report | Clarify pager module vs player launcher default and dated incident, failures, hard evidence, NO-GO and reproducibility |

Validation command sequence with `VICTORY_DLSS_SDK=D:/victory-gta6/third_party/dlss` for Rust:

```powershell
cargo test -p victory-gpu --locked level_view_tests -- --test-threads=1
cargo test --workspace --locked -- --test-threads=1
cargo clippy --workspace --all-targets --locked -- -D warnings
python -B -m unittest discover -s scripts/capture -p 'test_*.py' -q
cargo xtask policy
git diff --check
```

Final **all PASS / exit 0**: targeted three Rust mip tests; workspace
tests including 981 GPU/50 intentionally ignored, 440 shader/8 ignored
and all other crate/doc-tests; Clippy strict; 93 Python tests; policy
**592 files OK**; `git diff --check`. The only diff output was Git's
pre-existing LF/CRLF advisory for
`scripts/capture/presentmon-window.ps1` (not a failure, no global
formatting). Logs of the first **failed** workspace policy run and final
passing gates are retained separately in
`D:/VIctory-data/issues/native60-offline-gates-20261206b/`, notably
`workspace-tests.log` (failure before preserving generated Python bytecode
outside Git), `workspace-tests-final.log`, `clippy-final.log`,
`policy-final.log` and `diff-check-final.log`.

With no active game/build or WPR recording, the standalone build was:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-offline-1206b
```

**PASS**, exit 0 (`diag` optimized + debuginfo). Exact outputs were
written **only** into the new directory, with no overwrite:

- `D:/VIctory-data/tgt-native60-offline-1206b/diag/victory.exe` —
  29,267,456 bytes, SHA-256
  `69EBB66C9078130AA2FC85C7AE78CA4D4B1B3201423F75F9EE78D8254C161F74`;
  `--version` printed `victory 0.1.0`, exit 0.
- Matching isolated `victory.pdb` — 89,141,248 bytes, SHA-256
  `44D6DBAC9F7C4F6280D5E27D8DA3DB37313E3FABCAF655E61B6824BBC8EB4D2D`.

**Post-build hashes rechecked byte-for-byte unchanged**: player
`target/release/victory.exe` SHA `156733E5EFE562B4F2373693D5732DCCDE29457C1D5FE87FD7E84239D0CBAAE8`;
external PGO `432183B6A0C76B4DD1152948F64BE45267FDACC3EF5418906C12DF74DC14E481`;
old `target/diag/victory.exe`
`7777E3704A2700AA4D6162A0BD3D9ECF5AF2E944DC1E6D0D56F3017707456B12`;
earlier isolated night diagnostics
`9CD89D41103F6544906B66BE4D4329518D34D41E9973AAD66DC8875879A433A9`.
`main` still at `07a24228`, ahead seven. WPR inactive, no
game/Cargo/Rust/link process or capture lock/queue entry. All dirty,
untracked, saves, recordings, screenshots, source and build PDBs are kept.
No commit/push/release/reset/clean or replacement of a player binary.

**Final GO/NO-GO by independent concern:**

| Concern | Verdict / missing proof |
|---|---|
| Black skin/faces at night | **OPEN**; conditional omitted bake SRV is real logic risk but not proven used by the defective shader/pixel; no nighttime bad `frame.bin`; manual operation still required |
| Fragmented blocky fog | **OPEN**; Air/March/3D-vs-2D mip/LOD relationships reviewed, no causal bad-pixel writer; no blur or fidelity cut |
| Streamline FG / `DXGI_ERROR_DEVICE_REMOVED` | **OPEN**; no new FG gameplay, DRED or device-removal reproduction; native benchmark uses FG OFF |
| Native 60 FPS p95 <=16.667 ms | **NOT DEMONSTRATED**; last valid light reference p95 **34.4ms**, no same-scene/warmup/focus 60-second A/B this follow-up; no validated material GPU optimization |
| Displayed p95 and historical p99 <=16.667 ms | **UNMEASURED**; API/QPC and DWM software handoff are not scanout, missing actual display-linked flip events and coverage |

Further progress requires either the **operator's real defective
nighttime scene** followed by pixel/descriptor/producer replay, or a
new, independently authorized and fully controlled same-scene native
60-second A/B **only after** a shader/resource-equivalent improvement
with isolated measurable GPU cost is identified. No old invalid capture
was relabelled as new performance evidence.

### Proven volume-mip correction and independent architectural/display audits (tenth follow-up)

**Scope and admission, 2026-12-06:** branch `main`, HEAD
`07a242287c50c754392cfab1c42aad95df217705`, seven commits ahead of
`origin/main`. All previous tracked edits and untracked work are retained.
The player release and external PGO/diagnostic builds were untouched.
No game, current A/B capture, WPR session, or nighttime operator capture
was present before the Rust gates; the manual night-capture request
remained open when checked. This is **offline production-code correction
and validation**, not a claim of visual repair or performance uplift.

**Proven D3D12 descriptor geometry bug:**
`crates/victory-gpu/src/texevents.rs::make_shape` rebased width, height
and mip count by calling `resource::placed_desc_from` but had kept the
original `depth_or_array_size` field for hosted `Texture3D` mip handles.
For a 16x8x8 volume with five mips, rehosting from mip 2 produced
**4x2x8 / three mips** when mip 2 really is **4x2x2 / three mips**.
In the host texture descriptor, lower 16 bits of word 7 encode depth
for `TEXTURE_3D` but array size for 1D/2D. The minimal production fix
replaces only the `Tex3d` low-half depth with
`(layout.desc.depth >> base).max(1)`, leaving the high-half mip count
and every 2D array slice count unchanged. The actual host resource
creation (`Hosted::make`, `placed_host_desc`, `placed_host_texture`) and
copyable footprints use this patched host description. Source review
also verified `first=0`, `first>=mips`, non-power-of-two depths and
the uncompressed R11G11B10 fixture; no other shape, barriers, shaders,
fences or effects were changed.

**D3D12 coverage defect repaired:** the previous SRV test called
`Texture3D` had used enum `5`, actually `Texture2DArray` in Windows
SDK 10.0.22621 and 10.0.26100. Now `Texture2D=4` checks clamp word
7, `Texture2DArray=5` word 9, and real `Texture3D=8` word 6;
sentinel words and mip bounds are asserted. The new regression calls
the **actual** `make_shape` function, with a 3D volume and 8-slice
2D-array counterexample, not a clone of its algorithm.

**New source gates, all exit 0** (`D:/VIctory-data/issues/native60-gates-20261206c/`):

| Gate | Evidence |
|---|---|
| `cargo test -p victory-gpu --locked level_view_tests -- --test-threads=1` | **5 passed**, including real 3D host-depth and 2D array nonregression |
| `cargo test --workspace --locked -- --test-threads=1` | Complete workspace and doc-tests PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS |
| `python -B -m unittest discover -s scripts/capture -p 'test_*.py' -q` | **93 passed** |
| `cargo xtask policy` | **592 files OK** |
| `git diff --check` | PASS; only pre-existing Git LF/CRLF advisory for `presentmon-window.ps1` |

The independent adversarial review found no new proven regression in
the fix. Other functions (`ResourceDesc::at_level`, `mips::shifted_layout`)
have superficially similar 3D-depth questions, but a reachable broken
runtime path there has **not** been demonstrated; they were left alone.
The December 4 broken fog **preceded** the December 5 player default
`VICTORY_STREAM_PAGER=1`. Neither occurrence of the bug in that night
scene nor correction of its visible pixels has been shown.

**Bake/black-skin NO-GO:** `draw.rs::State::bake_sources` can discard a
geometry-stage CBV range before examining pixel-stage SRVs, falling
back to the first 64 KiB. A conditional record 250 x stride 304 starts
at offset 76,000, outside that fallback. This was reproduced as a
synthetic logical possibility, and actual bake mesh+pixel PSO pairs
exist in archived logs; however their exact `t.used` CBV/SRV stages,
root slots, stride and resource identity are unavailable. Propagating
ranges cross-stage could read wrong records, miss textures or increase
VRAM. **No code was changed** for this hypothesis; no night pixel or
view-to-producer chain proves it caused black skin. The opt-in missing
view diagnostics and the original WARN remain preserved.

**Independent host/CPU architecture audit — NO-GO for an unimplemented
>=0.3ms p95 improvement:** the recorded frame had 2,948 PSO state sets
(one immediate duplicate), 1,726 root-signature sets (16 repeats),
9,535 root-constant and 4,114 descriptor-table sets. Existing
`root_hit`/`consts_hit`/binding invalidations already dedupe eligible
state; historical `duppso+dupheaps` removed only 17 calls without a
replay timing win. Based on measured driver command costs, even the
unrealistic elimination of *all* calls has only ~0.318ms CPU/frame
hot-path gross work; applying the **historical, not causal for this
intervention** CPU-list-to-frame slope gives <=~0.058ms p95 ceiling.
Per-table staging, direct CBV address, in-place table and thin-list
variants have already been measured as flat/worse or guarded by title
write epoch correctness. Inclusive `bind_inner/tables` CPU totals
cannot be summed as independent savings. No new source optimization
was justified, no speculative caches/sync changes made.

**Independent display-source audit:** 159 historical PresentMon CSVs
exist under `D:/VIctory-data/profile`; **155** have FULL
`PresentMode`, `MsBetweenDisplayChange`, `MsUntilDisplayed`, and
**149** have >=100 positive display-change intervals. The best
Independent Flip example, `fcpark2-1202-1826/presentmon.csv`, has PID
14016, one swapchain, 14,524/14,584 valid internal intervals
(**99.59%**), p50 **19.4333ms**, p95 **27.9651ms**, p99
**35.5165ms**. This is **historical OS-inferred display change**, not
raw scanout or photons. That session ran **LOD 0.3** and lacks proven
continuous focus; `gfr1-1201-2122` likewise lacks full focus proof.
The five exact 60s FULL old windows `fd1`, `spin0`-`spin3` are all
Composed Flip and LOD 0.3. The **four recent** PresentMon outputs
are API-only, while the 06/12 ETL lacks actual MMIOFlip/VSyncDPC/Flip
events for a linked output. A provider manifest is not evidence of
captured flip events; DWM composition/desktop duplication/OBS PTS are
not physical scanout. **GO only for labelled historical OS display
change; NO-GO for current LOD1/DLSS m/FG-off displayed p95 or p99.**

**Status after this round:** black skin at night **OPEN**; fragmented
fog **OPEN** despite fixed 3D mip geometry; Streamline FG/device
removed **OPEN** and distinct from native FG-off testing; native
60 FPS **NOT MET/NOT DEMONSTRATED** (clean light QPC reference p95
**34.4ms**, target <=16.67ms); displayed-frame p95/p99 for the
current target configuration **UNMEASURED**. No new game, A/B, image
comparison or representative displayed-frame capture was performed.

**New isolated diagnostic build, exit 0:** after verifying no active
game, Cargo, Rust, link, PresentMon, xperf or WPR and no capture lock,
the preexisting target path was deliberately **not** reused. The build
command with `VICTORY_DLSS_SDK=D:/victory-gta6/third_party/dlss` was:

```powershell
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-mip3d-1206c
```

The isolated new outputs are:

| Output | Size | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-mip3d-1206c/diag/victory.exe` | 29,267,456 bytes | `477F55B50C385210311BA0B5E15C0393A2D25321EA6EA8F311F375BDEC6B0E83` |
| `D:/VIctory-data/tgt-native60-mip3d-1206c/diag/victory.pdb` | 89,141,248 bytes | `50B1B0FBB5BB592EA00C89513AFD5F7FD414EF469D24E8AED5D649AE379AB073` |

The new executable's `--version` returned `victory 0.1.0`, exit 0;
that is a **CLI smoke test**, not gameplay or validation of night
rendering. The standalone build log is preserved at
`D:/VIctory-data/issues/native60-gates-20261206c/diag-build.log`.
Reference SHA-256 hashes were rechecked byte-for-byte unchanged for
player `target/release/victory.exe` (`156733E5...BAAE8`), external PGO
(`432183B6...14E481`), night diagnostic (`9CD89D41...A433A9`),
previous independent diagnostic (`69EBB66C...4C161F74`), old
`target/diag/victory.exe` (`7777E370...7456B12`) and the previous
diagnostic PDB (`44D6DBAC...4D2D`). The new binary was **not
installed** into the player's launcher or PGO and was never run in the
game. No commit, push, release, reset or clean was performed.

### Descriptor publication recovery and new independent checks (eleventh follow-up)

**Fresh scope, 2026-12-06:** continued from HEAD
`07a242287c50c754392cfab1c42aad95df217705` on `main` (seven
commits ahead of `origin/main`), without undoing any tracked or untracked
work. Before changes, no title, build process, PresentMon, xperf, WPR
recording or capture lock was active; player release, PGO, prior mip3D
diagnostic EXE and its PDB still matched their recorded SHA-256 hashes.
The nighttime-capture request remained **OPEN**, and this agent did not
start its scripts or operate a camera. No in-game frame was recorded.

**Proven production fault, distinct from the earlier 3D mip correction:**
`crates/victory-gpu/src/descriptor/host.rs::mirror_inner` can set the
`made` and `quick` record keys even when `make_twinned` returns `None`
and a null host descriptor is installed. `resource.rs::hosted_as` can
refuse a texture transiently when `pool::no_hole_now()` holds. Later,
`draw.rs::bring_bake_sources` can upload that source and ask
`HostHeap::publish_uploaded_slot` to expose it; previously the method
returned immediately on matching `made == key`, even when that host
slot had **no retained resource**. By contrast, existing
`texture_slot_made_from` correctly required both the key and
`kept_present(index)`.

**Minimal correction:** `publish_uploaded_slot` now skips a publication
only when both `made.get(index) == Some(key)` and the host resource is
present, via `HostHeap::bake_slot_published` and the production
`bake_slot_published_state` guard. This allows one real republishing
attempt **after the explicitly requested bake upload** when a matching
record key still names a null host slot. It does not change the
global `mirror_inner` fast path, which could otherwise retry texture
allocation on every draw under sustained VRAM pressure. Crucially,
`make_twinned` returns `Some(None)` for valid sampler descriptors,
distinct from its failure `None`; neither the sampler path nor shader
semantics, fences, barriers, texture budgets or lighting are changed.

**New regression and gates, all exit 0** in
`D:/VIctory-data/issues/native60-descriptor-gates-20261206d`:

| Verification | Result |
|---|---|
| `cargo test -p victory-gpu --locked a_bake_publishes_again_when_the_same_record_has_no_host_resource -- --test-threads=1` | 1 PASS; exercises the same production decision headlessly, including short-circuiting key mismatches |
| `cargo test -p victory-gpu --locked bake_publish_retries_a_null_slot_even_if_its_record_key_matches -- --test-threads=1` | 1 PASS; `HostHeap`/real retained-resource fixture validates key matched + null resource, held resource, differing generation and release |
| `cargo test --workspace --locked -- --test-threads=1` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS |
| `python -B -m unittest discover -s scripts/capture -p 'test_*.py' -q` | 93 PASS |
| `cargo xtask policy` | 592 files OK |
| `git diff --check` | PASS; only preexisting LF/CRLF advisory for `presentmon-window.ps1` |

**Air/March causal boundary:** `draw.rs::State::march` checks SRV
bindings at slot 1 offsets 96/112 but discards the SRV's mip selection;
`resource.rs::HostTexture::march_uav` clamps only `MipSlice=0`.
For a hypothetical March SRV whose `MostDetailedMip>0`, the shader
could read mip N while the clamp modifies mip 0; the mismatch follows
from the real code, but **no observed title binding** proves that March
uses such a mip. Do **not** patch or blur the ambient pipeline based
on that possibility. Actual 3D Air UAV bounds and the HLSL `z`
dispatch were inspected without finding a new proved indexing error.
The mip-handle Texture3D pager fix from the prior round is a distinct
path, not proof of visible fog restoration.

**BRDF/LUT/skin status:** scene-input PSOs and texture aliases were
examined without finding a new bound shader→descriptor→pixel causal
chain. The earlier cross-stage `bake_sources` issue remains NO-GO
without actual per-stage `t.used` metadata, and the new publication
fix **is not** a demonstrated cure for black skin. The historical
`E-DRAW-TEX-NO-CARD-ROOM` messages in the December 4 crash do not
establish that this newly fixed null-slot state occurred in the
reported nighttime pixel.

**Display provenance, new strict comparison check:** all six archived
06/12 sessions with verified Series X, 1440p, DLSS Performance `m`,
LOD1 and both FG controls off had 60-second windows, but the two
`native60-full` windows (PIDs 10560 and 21592) had `NO_CSV`, and the
four `integ`, `light`, `gputrace`, `gpu-bracket` windows (PIDs 2532,
18076, 13156, 18376) have **API-only** PresentMon rows, not display
changes. API coverage 99.28%, 99.21%, 97.97%, 98.51% respectively
does not imply any display coverage. All lack certified continuous
foreground focus; available CpuGpu ETLs cover only approximately
the last 15 seconds and do not show a linked physical flip chain.
The historic 155 FULL CSVs were not repurposed into a current preset
benchmark. **Current displayed p95/p99 remain `UNMEASURED`.**

**FG/device-removed remains separate:** the December 4 crash log
records missing Streamline depth/motion tags (43 of each), four
out-of-order frame messages, and the subsequent async present failure
`0x887A0005`; this chronology alone does not prove a causal chain.
The local Streamline programming guide requires frame-based tagging,
and `streamline.rs` **already** sets its required
`USE_FRAME_BASED_RESOURCE_TAGGING` preference flag. No speculative
streaming, token, present, barrier or SDK change was made.

**Objectives remain separate:** black skin at night **OPEN**; square
fog **OPEN**; FG/`DXGI_ERROR_DEVICE_REMOVED` **OPEN**; native 60 FPS
**NOT DEMONSTRATED** (clean light QPC p95 **34.4ms**, target 16.67ms);
displayed p95/p99 for the target preset **UNMEASURED**. No FPS claim
is assigned to the descriptor patch absent matched same-save/focus
60-second A/B. No gameplay, screenshot, night-frame, commit, push,
release, reset or clean occurred in this follow-up.

**Isolated build of this descriptor fix — exit 0:** after rechecking
process exclusivity, inactive WPR and absent capture lock, built with
`VICTORY_DLSS_SDK=D:/victory-gta6/third_party/dlss` by:

```powershell
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-descriptor-1206d
```

The previously unused target directory contains:

| Output | Size | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-descriptor-1206d/diag/victory.exe` | 29,267,456 bytes | `276FBA30F960ACA4BEA134DBCC90EFE903B6910D2652941C19D88B0371350368` |
| `D:/VIctory-data/tgt-native60-descriptor-1206d/diag/victory.pdb` | 89,141,248 bytes | `180ACE0D0285E689BFB3B57DDB698D58BC46411587E0E58C9C23067B6546ACED` |

The executable's CLI `--version` returned `victory 0.1.0` with exit
0. It was **not installed or run as a game**. Build log:
`D:/VIctory-data/issues/native60-descriptor-gates-20261206d/diag-build.log`.
SHA-256 of the player's `target/release/victory.exe` (`156733E5...`),
external PGO (`432183B6...`) and the immediately preceding isolated
mip3D EXE/PDB (`477F55B5...` / `50B1B0FB...`) were verified unchanged.

**New critical-path submission audit — NO-GO for a further safe
>=0.3ms native p95 optimization:** examined existing, fully identified
offline traces without collecting new ones. In
`native60gpu-bracket-1206a-1206-1044/flight-18376-freeze-1.json`,
1,190 `line: submissions joined` spans total 1,185.532ms of CPU wall
(per-span p95 3.433ms), 1,135 `submit: lists' steps` total 444.961ms
(p95 0.617ms), and 2,369 `ExecuteCommandLists` calls total
446.410ms (p95 0.718ms). These spans overlap and cannot be summed
or directly subtracted from frame p95. The earlier integration's
4,661 `ExecuteCommandLists` in `native60integ-1206b-1206-1006`
total 4,842.471ms and have per-call p95 2.330ms (including 910
compute-queue calls p95 2.551ms); this is driver work, not a proven
eliminable serial dependency. `host.rs:8617-8680` imposes a queue wait
for cross-thread heap descriptor visibility. The diagnostic 1101
recorded about **0.01ms per frame** of such GPU wait (different,
not fully qualified preset), so removing fences is neither supported
by critical-path cost nor safe for render correctness.

GPU submission brackets in 1044 show `title_direct` p95 8.695ms and
`title_compute_kind` p95 7.864ms, but they encompass actual workloads
and do not isolate any unnecessary command. Async compute historically
worsened frame p50 0.62±0.19ms and introduced additional waits;
changing shared-buffer transition order lacks semantic proof. The
independent 1006 ETW CPU-chain covered only 534/2333 QPC frames
fully; a ~63.82ms difference in **summed parallel** list-thread CPU
between slow and fast groups is not 63.82ms of removable serial
frame latency. `WrAlertByThreadId` includes idle handoff and cannot
be charged to a shader or queue as an optimizable wait without the
per-submission chain.

**Precise next evidence gate, not executed:** correlate for the *same*
slow and fast frames (and same clock domain) TitleExecute →
translation/list ready → SubmitPrep → SendThread dequeue →
`ExecuteCommandLists` return → GPU direct/compute start/end with
resource/fence wait site → Present. Only an isolated serialized
>=0.3ms p95 opportunity with unchanged alias, UAV, generation,
descriptor and queue ordering would justify a new source change and
subsequent representative same-scene A/B. No such opportunity is
currently proved. This is a new exclusion of a proposed intervention,
not an assertion that CPU or GPU has no bottlenecks.

### New independent round: lazy host-view recovery, real March binding bounds and display-source exclusion

**Fresh workspace reconciliation (06/12, after the previous descriptor
build):** `main` remains at `07a242287c50c754392cfab1c42aad95df217705`,
seven commits ahead of `origin/main`. No existing modified/untracked
files were removed or reset. Rechecked unmodified reference hashes:
player release `156733E5...BAAE8`, external PGO `432183B6...14E481`,
prior mip3D diagnostic EXE `477F55B5...B0E83`, descriptor diagnostic
EXE `276FBA30...50368` and PDB `180ACE0D...6ACED`. No game,
Cargo/Rust/link runner, PresentMon, WPR recording or capture lock was
active before starting this round; the **human-only night step**
`ur_1v07u9r1k9ul` was **OPEN** and its expected recording marker absent.

**New production fault, distinct from `publish_uploaded_slot`:**
`crates/victory-gpu/src/descriptor/host.rs::mirror_inner` tries to make
an SRV/UAV immediately when `for_draw=true`. If a host texture cannot
be allocated temporarily, `make_twinned` returns `None`; the host slot
becomes null but `made/quick` are recorded with the live view generation.
Unlike the `for_draw=false` path, this failed draw registered **no**
`descriptor.rs::WAITING` handle. When another consumer subsequently made
the same texture, `descriptor::texture_made` signaled its creation but
`make_waiting` had no failed-draw handle to repair. Even if the handle
was registered, an unchanged `quick` key could skip reconstruction.
`resource.rs::hosted_as` confirms an allocation can fail transiently
under `pool::no_hole_now()` without setting `refused` permanently.

**Minimal event-driven correction:** `descriptor/host.rs::mirror_inner`
now calls `descriptor::wait_after_failed_draw` only for an actual failed
host-view creation whose texture still qualifies for future host
creation. `descriptor.rs::wait_for_inner` shares the existing deduplicated
WAITING map with normal waiting descriptors but uses `eager=false` for
these draw failures, so hitting the historical 64-slot threshold does
**not** force a repeat allocation. On subsequent `texture_made`,
`make_waiting` calls `HostHeap::mirror_texture_created`, which invalidates
the *negative cache only if* the same current record key has no retained
resource, then uses the normal `mirror` implementation to remake it.
Already valid views and other record generations are not reset. A draw
that does not receive a creation event still takes the cheap cached-null
path; repeated attempts under sustained VRAM pressure are not introduced.
This patch does **not** modify `publish_uploaded_slot`, shaders,
lighting, descriptor formats, texture budgets, GPU barriers or fences.

**New Rust regression commands (exit 0):**

```powershell
cargo test -p victory-gpu --locked failed_draw_registration_remembers_each_slot_once_for_later_creation -- --test-threads=1
cargo test -p victory-gpu --locked a_new_host_texture_rearms_only_its_missing_view -- --test-threads=1
cargo test --workspace --locked -- --test-threads=1
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo xtask policy
git diff --check
```

Both new tests passed. The `descriptor::remember_waiting` test exercises
the exact production deduplication and per-resource list; the real
`HostHeap` test verifies null `made=key` rearm, quick-key invalidation,
already-held-resource preservation and mismatched-generation rejection.
Full workspace, Clippy `-D warnings`, 592-file policy and diff-check
all passed (the latter retained only the earlier advisory about
`presentmon-window.ps1` line endings). Logs are outside Git in
`D:/VIctory-data/issues/native60-lazy-view-recovery-20261206e/`.
Python files and analyzer behavior were unchanged; the earlier Python
93-test proof was not pointlessly rerun. These unit tests demonstrate
the state-machine correction, **not** reproduction of a bad night
pixel or measured FPS improvement.

**March actual-mip inquiry — NO-GO for any clamp change:** decoded all
ten existing complete `frame.bin` files from `rec1202*`/`rec1203` using
the production `replay/wire.rs` representation (`Frame.resources`,
`DescriptorHeap.runs`, `Submit.views`). Each contains four candidate
`Texture2D` resources of size **180×102**, DXGI format 10
(`R16G16B16A16_FLOAT`), `MipLevels=1`; all **42–65** recorded SRVs of
those resources have `MostDetailedMip=0` and `MipLevels=1`. For example,
`rec1203/capture-2` resource IDs 39283, 39286, 39290 and 39292 are
represented in heap 109 slots 9867/9868/9871/9873. Other f10
resources genuinely have higher mip SRVs (e.g., resource 38089 with
256×256, five mips, first 1–4), **but no trace establishes that March
consumes them**. The current replay format saves host resource IDs and
SRV desc, **not title generation**, while its compute pipeline hashes
cannot be unambiguously connected to `Role::March` and the translated
`t.used` bindings at root table 1 offsets 96/112. Thus the earlier
conditional mismatch (`draw.rs::march` discards SRV desc;
`HostTexture::march_uav` selects mip 0) is not proven reachable in an
actual March draw. No patch, blur or scene-lighting alteration was made.

**New independent displayed-frame evidence inquiry — NO-GO:** the
existing 1006 `cpu-hardfault.etl` DxgKrnl detailed `xperf tracestats`
contains `SchedulingLog` (13), `VSyncSmoothenedTime` (1,149,830) and
`VSyncSmoothenedPeriod` (574,915) events but no `Flip`, `MMIOFlip`,
`IndependentFlip`, hardware `VSyncDPC` or `VSyncInterrupt` records in
the detailed summary. Smoothed scheduler values do **not** identify a
frame that reached the monitor; the ETL also spans only ~15 seconds.
Archived NVIDIA `NvTelemetry`/FrameViewSDK logs are service/config
events from unrelated dates, `gpu.txt` is dmon utilization/clocks,
and monitor EDID identifies a display rather than per-frame scanout.
Available DxgKrnl/DWM/DXGI/Win32k analytic channels are disabled and
offer no 06/12 display-event records. No independent source with the
necessary combined runtime preset, PID, sustained focus, 60-second
window, display-change timestamps and coverage was found. **Displayed
p95/p99 remain `UNMEASURED`; physical scanout is unverified.**

**Separate objectives:** black skin at night **OPEN**, square fog
**OPEN**, FG/`DXGI_ERROR_DEVICE_REMOVED` **OPEN**, native p95<=16.67ms
**NOT DEMONSTRATED** (valid prior QPC light p95 34.4ms), and displayed
p95/p99<=16.67ms **UNMEASURED**. Neither offline resource repair was
validated in night gameplay. The manual capture is still the next
source of defective-pixel evidence; no game, night script, camera,
title assets or user launcher was touched by this round.

**New time-joined critical-path evidence (1044, independent of earlier
aggregate timings):** decoded the existing
`native60gpu-bracket-1206a-1206-1044/flight-18376-freeze-1.json` by
matching **same thread/TSC nesting**, not by adding overlapping CPU
spans. All **1,180** `present` markers, submission-line present spans
and `Host::Present` spans matched 1:1. The present-line p95 was
**4.1568ms**, host Present p95 **4.0069ms**, and the *serial pre-host*
piece p95 **1.4513ms** (post-host p95 only 0.0328ms). Among **218**
pre-host pieces >=0.3ms, **214** contained
`submit: gathering what to ask about`, and **189** had gather itself
above 0.3ms; gather p95 across all presents (zero when absent) was
**1.3375ms**, maximum **35.8998ms**. Outlier pre-host spans at
35.99/32.56/19.39ms had 35.90/32.37/19.29ms nested gather on the
same thread. `host.rs:8282-8328` reveals this stage contains
`shadow::preparing`, `pieces_queue::send`, `mips_queue::send`,
`Batch::copy_spans`, `plan_front` and `gather_ranges`; **no individual
reducible suboperation or hazard-safe substitution was timed**. This
is a new **GO to investigate a specific stage**, but **NO-GO for a
production optimization claiming >=0.3ms p95** without that isolation.

**Separate GPU/QPC interval matching:** the 1044 QPC frame-end ticks
and GPU brackets were joined only by complete containment within the
same frame's QPC interval, never by ordinal `frame_index`. **306**
intervals held complete direct brackets, **200** held >=5; in ten
slow title-frame intervals >=34.7ms, sampled direct GPU serial time
was p50 **13.0359ms**, p95 **15.9144ms**. Example frame **2138** was
42.6ms QPC with seven brackets totalling 12.64ms, leaving 29.96ms
**unattributed**, not proved CPU wait or GPU idle. One pair of direct
GPU brackets overlapped, so summing all brackets as busy time would
also be incorrect. The 1044 flight `present` p50/p95
16.6666/16.8129ms is a software-present cadence, **not** displayed
frames or the requested title-frame QPC p95.

**Why the GPU submission chain still cannot be authenticated:**
`flight::sent` encodes host fence as `ExecuteCommandLists.args.a`,
whereas `flight::card` and `gpu_pass` use a **circular 0..255 GPU
slot**, without slot generation (slot 197 occurs three times). The
TitleExecute/LaneReady/Present markers have `args.a=0` and no
`submission_uid`, `title_ticket` or `present_seq`. Flight uses a
relative TSC clock and GPU pass/frame use QPC; there is no captured
**same-instant TSC/QPC anchor** to join them by assumed UTC. ETW
1006 (PID 2532) and cmdlite1101 (PID 496) are different executions
from 1044 (PID 18376). `frame_hint` is a recording hint and does not
identify the frame the monitor displayed. A future, explicitly
authorized measurement gate would assign monotonic UIDs to each
producer/host/send/GPU-slot+generation/present hop, pair both clocks,
and split `gather`'s named suboperations before deciding if a safe
>=0.3ms improvement exists. No speculative queue/fence, barrier,
alias, shader or VRAM change was made in this performance track.

**New isolated diagnostic build of the lazy-view recovery (exit 0):**
after again verifying exclusive free runner, no WPR recording and no
capture lock, created a **previously unused** target directory; did
not touch the player's installed EXE/PGO or prior diagnostics:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-lazy-view-1206e
```

| Output | Size | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-lazy-view-1206e/diag/victory.exe` | 29,268,480 bytes | `4706636CE0FDFE4A1FECE911C18B4B34CF4FD24F6FC9B62548C0A6EFD6F557EA` |
| `D:/VIctory-data/tgt-native60-lazy-view-1206e/diag/victory.pdb` | 89,141,248 bytes | `88A05C1C1712D3172E243B27C10FEC5B02BF2EFDB37C29E20C919C46099F4EAC` |

`victory.exe --version` returned `victory 0.1.0` (exit 0), solely a CLI
smoke; **no game, 60-second A/B or nighttime image was produced**.
Build output is preserved in
`D:/VIctory-data/issues/native60-lazy-view-recovery-20261206e/diag-build.log`.
The original player release EXE SHA `156733E5...BAAE8`, PGO
`432183B6...14E481`, 3D mip diagnostic EXE `477F55B5...B0E83`,
previous descriptor EXE `276FBA30...50368` and PDB
`180ACE0D...6ACED` were **rehashed unchanged** after the build.

### Instrumented Present gather and shader-real invalid-light regression (eleventh follow-up)

**Scope and state (2026-12-06):** Branch main at
`07a242287c50c754392cfab1c42aad95df217705` (ahead seven from
origin/main). A clean runner was established before tests: no victory,
cargo, rustc, link, PresentMon, WPR or xperf process; WPR not recording;
no capture or Git lock and no active night capture. Historical worktree
changes and every external artifact were preserved. Manual night
request `ur_1v07u9r1k9ul` remains **OPEN**. No game, operator
camera/time control, capture, commit, push, reset, release installation
or player PGO replacement occurred in this follow-up.

**Independent diagnosis of the serial gather, not a new FPS benchmark:**
the existing 1044 flight dump
`D:/VIctory-data/profile/native60gpu-bracket-1206a-1206-1044/flight-18376-freeze-1.json`
contains **681** `submit: gathering what to ask about` intervals
on one thread (tid 12656) among 140,793 complete X spans. **Zero**
of the 681 had a fully nested same-thread X subspan. Of these gathers,
283 were contained in present lines, 398 in submissions-joined lines.
Across this distinct 681-gather sample: measured wall sum **854.887ms**,
p50 **0.4454ms**, p95 **4.1300ms**, max **35.8998ms**;
409/681 exceeded 0.3ms. The 283 present-contained gathers had p95
**3.1280ms**, the 398 submissions-joined had p95 **4.5779ms**. These
distributions are **not** the earlier p95 1.3375ms aggregate per present
(including zero-gather presents); they are also **not** title-frame
or displayed-frame percentiles. The existing 1044 trace cannot isolate
shadow, pieces, mips, refresh planning or copy work: **0ms recoverable
critical-path cost has been proven**, so no production queue/memory
optimization was attempted.

**New opt-in production-path instrumentation, OFF by default:**
`crates/victory-gpu/src/flight.rs` and `host.rs::submit_cut`
implement `VICTORY_SUBMIT_GATHER_FLIGHT=1`. A monotonic submission UID
is allocated under the submission lock; it is **not** a title-frame,
GPU-slot, present or display ID. The existing operations retain their
order/return values, including `shadow::preparing`,
`pieces_queue::send`, `mips_queue::send`, prep/watch guards,
`Batch::reused`, `copy_spans`, fresh marks, `plan_front`,
`gather_ranges` and a `gather: total` covering either watch-once
branch. The new clock mark brackets one QPC read with TSC reads and
reports QPC tick and width; the dump includes QPC frequency. A TSC/QPC
pair is only a clock calibration and never a valid GPU/scanout identity.
The flight recorder drops spans below approximately 5us; missing
subphases are **UNKNOWN**, not zero or removable cost.

`scripts/capture/gather_phase_diagnose.py` joins only exact
submission UID and thread, validates parent and subphase boundaries,
order, exclusivity and unambiguous within-total clock anchors, and
reports observed distributions without inferring displayed FPS.
Its eight deterministic synthetic regressions in
`test_gather_phase_diagnose.py` passed. The
`flight::gather_probe_off_preserves_call_order_and_return_values`
and OFF clock no-op Rust tests passed. This instrumentation needs a
future **authorized** trace with the opt-in enabled before identifying
any >=0.3ms phase for optimization; the old flight JSON cannot acquire
subspans retroactively. Existing `VICTORY_PIECES_QUEUE_PROFILE=1`
can add internal queue information only in a future controlled run.

**Real shader correction with an executed GPU fixture:**
`crates/victory-gpu/src/ambient.rs` had inconsistent semantics:
`RAISE::left_at` rejected invalid violet/magenta packed RGB when
spread=0, but `smooth_luma` averaged those colors via `luma_at`
before applying the reader. The minimal production change shares
`filtered_luma(unpack(light[p]))` between both readers, excluding
invalid RGB **before** the smoothed box sum while leaving sky and
neutral colors unchanged. This touches neither Air/March shaders nor
BRDF/LUT, descriptors, fences, residency, blurred fog or the interior
lighting strength. The new real-HLSL D3D12 fixture uploads a
32x32 R32_UINT packed-light image and invokes `RAISE::smooth_luma`
and a TEST_LEFT_AT-only entry point, checking spread 12, spread 0,
invalid violet/blue/magenta and valid sky/neutral. The GPU regression
`violet_is_rejected_before_smoothing_real_packed_light` **PASSED**.
Its first compiler attempt exposed an invalid optional UAV descriptor
argument type (E0308); this new test fixture was corrected to
`None::<*const D3D12_UNORDERED_ACCESS_VIEW_DESC>`, then the gather
test and shader test were rerun and **PASSED**. The initial failure
log remains preserved; no unproven production repair is claimed.
There is **no captured night pixel proving invalid packed RGB caused
the reported black skin or square fog**; both visual issues remain OPEN.

**New completed validation gates:**

| New-source gate | Result |
|---|---|
| `cargo test --workspace --locked -- --test-threads=1` | **PASS / exit 0**, including shader GPU and gather tests plus doc tests |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | **PASS / exit 0** |
| `python -B -m unittest discover -s scripts/capture -p 'test_*.py' -q` | **101 passed / exit 0** |
| `cargo xtask policy` | **594 files OK / exit 0** |
| `git diff --check` | **PASS / exit 0**; only preexisting LF/CRLF advisory about `presentmon-window.ps1` |

Logs from these gates and the initial corrected compiler issue are
retained under `D:/VIctory-data/issues/native60-gather-luma-20261206f/`.
They verify compile/test behavior, not gameplay, A/B speedup or
nighttime visual correctness.

**Independent displayed-frame evidence source check:** Windows
Graphics/Display/DWM/RDP event channels and preexisting display-related
ETL filename inventory yielded no new same-PID, preset, continuous
foreground-focus, 60-second **display-change** evidence for the native
test. RDP session events are not flips of the local monitor. Prior
PresentMon, API-only, and DWM audits were not repeated. A Present API
call, DWM handoff, OS-inferred display change and physical scanout
are separate evidence classes; **displayed p95/p99 remain UNMEASURED**.

**Five independent goals remain open after this offline round:**
night black skin **OPEN** (new invalid-light shader inconsistency fixed
offline, but not validated on defective night pixels); square fog
**OPEN** (no blur or demonstrated runtime root cause); Streamline FG /
`DXGI_ERROR_DEVICE_REMOVED 0x887A0005` **OPEN** (historical logs only,
no new FG run); native p95 <=16.67ms **NOT DEMONSTRATED** (last
qualified QPC baseline p95 **34.4ms**, no valid new 60s A/B); displayed
p95/p99 <=16.67ms **UNMEASURED**. Neither a gain in FPS nor a
black-skin/fog cure is claimed.

**Isolated diagnostic output verified:** with all full gates passing
and no competing process, WPR recording, capture lock or active
night capture, this previously nonexistent target was built:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-gather-luma-1206f
```

Build **PASS / exit 0**, optimized + debug info, with no compiler WARN
or ERROR in this build log. No launch/gameplay; CLI-only
`victory.exe --version` printed `victory 0.1.0` (exit 0).

| New output (only isolated target) | Bytes | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-gather-luma-1206f/diag/victory.exe` | 29,280,256 | `4757C5E224D179D91DF64473DC2F87946462CA32E30F4D3B6C6B3F19A963574D` |
| `D:/VIctory-data/tgt-native60-gather-luma-1206f/diag/victory.pdb` | 89,174,016 | `1B43F97BB92ECB7ADA87A7D01DA002EBF7B3C21449B34023EFD77877E2F7FBE1` |

**Reference hashes independently rechecked unchanged**:
player release `156733E5EFE562B4F2373693D5732DCCDE29457C1D5FE87FD7E84239D0CBAAE8`;
external PGO `432183B6A0C76B4DD1152948F64BE45267FDACC3EF5418906C12DF74DC14E481`;
3D mip diagnostic `477F55B50C385210311BA0B5E15C0393A2D25321EA6EA8F311F375BDEC6B0E83`;
descriptor diagnostic `276FBA30F960ACA4BEA134DBCC90EFE903B6910D2652941C19D88B0371350368`;
prior lazy-view EXE `4706636CE0FDFE4A1FECE911C18B4B34CF4FD24F6FC9B62548C0A6EFD6F557EA`
and matching PDB `88A05C1C1712D3172E243B27C10FEC5B02BF2EFDB37C29E20C919C46099F4EAC`.
Hash verification exit 0, all six byte-for-byte unchanged.

Final per-gate log review: the only new compiler diagnostic was the
**earlier resolved E0308** from the first isolated test-fixture
compile; subsequent targeted, full-workspace and diagnostic build
logs have no compiler WARN/ERROR. The only current warning in the
complete gates was Git's already recorded LF/CRLF advisory, not a
build error. Raw logs are kept in
`D:/VIctory-data/issues/native60-gather-luma-20261206f/`
(`workspace-full-gate.log`, `clippy-workspace.log`,
`python-workspace.log`, `policy-new.log`, `diff-new.log`,
`diag-build.log`, `integrity-final.log` and targeted test logs).
The isolated binary was **not installed** over the player's launcher
or the PGO; no gameplay or causal 60s A/B was run.

### Original-flight clock proof, DXGI Present failure reporting and new source checks (twelfth follow-up)

**New offline round, 2026-12-06:** `main` still at
`07a242287c50c754392cfab1c42aad95df217705`, seven commits
ahead of `origin/main`. Release, external PGO and previous
`tgt-native60-gather-luma-1206f` EXE/PDB hashes reconciled unchanged.
The existing 117,250-byte report was retained before appending this
section. No game, generic capture, WPR recording, night scripts,
camera/time control, commit, push, release installation, global format
or asset cleanup. The manual request `ur_1v07u9r1k9ul` is **OPEN**.

**Important correction of the *validity domain* of old 1044 flight
statistics:** `flight-copy-status.json` documents that the two flight
JSONs in the `native60gpu-bracket-1206a-1206-1044` folder were
copied from `D:/VIctory-data/profile/runner` for PID 18376.
`scripts/capture/frame_diagnose.py` copies their bytes, not their
original modification times; a copied-file mtime around 13:49:27 UTC
must **not** be taken as the dump time. The unchanged **original**
files have:

| Original runner file | Last-write UTC | `otherData.dumped_at_us` | Reconstructed flight clock origin (approx. UTC) |
|---|---|---:|---|
| `flight-18376-freeze-0.json` | 2026-12-06 13:44:33.780277 | 741,567.4 | 13:44:33.038710 |
| `flight-18376-freeze-1.json` | 2026-12-06 13:45:09.183486 | 36,144,453.7 | 13:44:33.039032 |

The two independent origins agree within **0.322ms**. Their UTC
positions are inferred from filesystem write time minus relative
flight timestamp, not QPC/scanout clock identities. `flight.rs::start`
and `dump_to` use a flight-relative TSC. Therefore the 1,180
pre-existing Present spans at relative `ts=16.048..35.799s` map
approximately to **13:44:49..13:45:09 UTC**, before the recorded
world start (~13:45:13 UTC, `report.md` world at 54s) and long
before the qualified QPC gameplay window **13:48:21..13:49:21 UTC**
(`frame_diagnose/summary.json` epoch 1796564901..4961).
The original `681` gather measurements, host Present p95
`4.0069ms`, aggregate gather p95 per Present `1.3375ms`, and
other flight times are **valid boot/loading observations only**.
They do **not** identify the p95 bottleneck of the qualified
60-second gameplay window. This newly proven scope corrects the
interpretation of older 1044 subsections; their raw counts, calls
and files are kept and not repeated.

**Independent critical-path candidate screening (old 1044, boot
only):** 70,565 `streaming: a request` spans total 27,812.99ms
of summed wall time across six **parallel** DirectStorage workers;
the sum is not a serial frame cost. 2,266 `the title's frame wait`
spans total 14,081.88ms and are pacing. 4,761
`translating a list's calls` spans total 976.89ms (per-call
p95 0.272ms); 4,689 submission-heap spans total 346.08ms
(p95 0.115ms). 2,369 send-thread `ExecuteCommandLists`
spans total 446.41ms (p95 0.718ms/call); the calls do necessary
GPU work and no eliminable semantic duplicate was proven. The
1044 flight does not contain same-window game p95 or gather
subtimers; reflex Present gating prevents unsafe reordering.
**NO-GO** for claiming a >=0.3ms *gameplay* p95 improvement.
A future authorized capture would require concurrent same-window
QPC/TSC anchors, unique submission→Present identity and phase
costs under the correct preset before any optimization A/B.
No speculative fence/alias/shader/VRAM or queue changes.

**New deterministic observability defect in the *actual* DXGI calls:**
both `crates/victory-gpu/src/host/present.rs::present_planes_with`
and `host/send_thread.rs::queue_present` previously discarded the
return from `IDXGISwapChain3::Present(0,0)`. This lost the first
driver HRESULT and the calling route before later Streamline/DRED
reports. A small error-only helper
`host/present.rs::note_present_result` now reads the **raw
`windows::core::HRESULT`** (Windows 0.62 API), logs
`E-GPU-HOST-PRESENT-FAILED` with title frame, route
`direct`/`send_thread`, exact 8-digit hexadecimal status, and
device-removed/hung/reset/driver-internal/other category on failure.
`host/send_thread.rs` passes the frame into the existing queued
closure solely for that diagnostic. The stable ID was registered in
`crates/victory-core/src/errid.rs`. Successful Presents do not log;
both calls, send queue, FIFO ordering, hold/release, fences,
drop guards, Streamline tag calls, barriers and GPU work remain
unchanged. Do **not** query DRED synchronously here while the
presenter or sender holds locks: existing failure paths handle it.
The new real-source Rust regression
`host::present::present_result_tests::present_errors_keep_distinct_device_loss_reasons`
checks success status, raw failure bits and the four device-loss
classes. This is an instrumentation/observability repair, **not**
a crash fix or a proven device-removal root cause.

**Historic FG symptoms separated from causes:** the 2127 crash log
reported 43 pairs of missing Streamline Depth/MotionVectors tags
between 00:10:37.549 and 00:27:22.951, preceding asynchronous
Present failure at 00:27:40.354 by 17.4 seconds; host removal
context follows at 00:27:40.356. In the separate 2005 crash,
host removal was logged at 23:05:48.359 **before** the asynchronous
present failure at 23:05:48.364. Out-of-order frame warnings were
earlier, not adjacent causal events. `streamline.rs` explicitly
tags or clears Depth/Motion according to fresh upscales and handles
async failures; logs lack per-token/tag HRESULT and GPU breadcrumb
identity. **NO-GO** for modifying Streamline, enabling FG in the
native 60FPS measurement, or claiming FG caused/remedied device loss.
The new direct/queued Present HRESULT will clarify the first
observed DXGI call failure in a future operator-authorized run.

**Additional independent source screens, NO-GO for visual fixes:**
`draw.rs:5737-5764`, `descriptor/host.rs:7803-7819`,
`ambient.rs:1677-1743`, `resource.rs:3180-3209` and
`host.rs:9686-9713` retain the March host texture via Arc,
use per-HostTexture view heaps and tracked UAV/SRV barriers through
execution. Air checks size/dimension and dispatch bounds; no
new reachable stale-view condition or real malformed night resource
was demonstrated. `dstorage.rs::into_pages` contains a conditional
partial-write/failure-notification hazard, but inspected 2005,
2127 and 1044 logs contain no corresponding DirectStorage
REQUEST_FAILED/physical-destination/retry/page warning, so it was
not patched. Deferred ped material slots can be read with
`draw.rs::slots_text` diagnostic, but no night-pixel shader hash
and actual BRDF/LUT source↔root/descriptor identity exists. The
known `emit/lower.rs::fill_phis` strict-join mode can refuse about
40 programs if enabled, including unrelated vehicle paint and
foliage. A conditional material-tint issue is not a license
for speculative compiler/shader changes: no proof ties it to
nighttime black faces. Existing approved texture-view/mip/luma
corrections and interior lighting remain intact. No fog blur.

**New-source validation and failure audit:** targeted Rust initially
failed E0308 because the DXGI `Present` binding returns a raw
`HRESULT`, not `Result<()>`; the helper now handles raw status.
Targeted v2 **PASS**. First full Rust workspace run revealed
two policy-test failures because the new error ID was placed before
`E-GPU-HOST-PIPELINE-DRAW-DEPTH-PLANE` instead of alphabetically
after it; entry moved without touching existing IDs. Full workspace
v2 **PASS / exit 0**. First Clippy strict found
`items_after_test_module`; moving only the new regression module
to the end of `host/present.rs` fixed this. Clippy
`cargo clippy --workspace --all-targets --locked -- -D warnings`
v2 **PASS / exit 0**. `cargo xtask policy` **594 files OK**;
`git diff --check` **PASS**, retaining only the pre-existing
LF/CRLF warning on `scripts/capture/presentmon-window.ps1`.
All failures and successful gate logs are preserved in
`D:/VIctory-data/issues/native60-present-failure-20261206g/`;
no errors were hidden. There were no Python source changes, so
the previously verified 101 Python tests were not rerun solely to
reproduce that result.

**Objectives stay separately OPEN:** (1) nighttime black skin
**OPEN**, no captured defective pixel or end-to-end material binding;
(2) square-block fog **OPEN**, no new proven Air/March writer cause;
(3) FG / `DXGI_ERROR_DEVICE_REMOVED (0x887A0005)` **OPEN**,
now with improved Present error reporting but no tested fix;
(4) native p95 <=16.67ms **NOT MET/DEMONSTRATED** (last valid
light QPC reference **34.4ms**, no controlled new 60s A/B);
(5) displayed p95/p99 <=16.67ms **UNMEASURED** (neither
present API, DWM handoff nor unqualified OS display-change proves
full same-PID/preset/focus scanout). Manual nighttime task remains
human-operated and open. The new diagnostic binary is not a
validated game-performance or visual result.

**New isolated diagnostic build and final integrity results:** after
confirming no `victory/cargo/rustc/link/PresentMon/wpr/xperf`
runner, WPR recording, capture/index lock or active night script,
the formerly absent target directory was created by the following
build, with no installation:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-present-failure-1206g
```

`diag` optimized + debuginfo build **PASS / exit 0** (no compiler
WARN/ERROR); `victory.exe --version` CLI-only returned
`victory 0.1.0`, exit 0. No game or display test.

| Isolated output (12th follow-up) | Bytes | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-present-failure-1206g/diag/victory.exe` | 29,281,280 | `76954EDD18FDD506F402541A7043C683AC15E528D34ADAC0369E4C2925ADA284` |
| `D:/VIctory-data/tgt-native60-present-failure-1206g/diag/victory.pdb` | 89,174,016 | `DF56209325FC01DF543875FD803437A9F3DB19041C032B421DB707F46B9CC18D` |

Independent byte-for-byte SHA256 rehash after build confirmed unchanged
player `target/release/victory.exe`
`156733E5EFE562B4F2373693D5732DCCDE29457C1D5FE87FD7E84239D0CBAAE8`,
external PGO
`432183B6A0C76B4DD1152948F64BE45267FDACC3EF5418906C12DF74DC14E481`,
prior `tgt-native60-gather-luma-1206f` EXE
`4757C5E224D179D91DF64473DC2F87946462CA32E30F4D3B6C6B3F19A963574D`
and PDB
`1B43F97BB92ECB7ADA87A7D01DA002EBF7B3C21449B34023EFD77877E2F7FBE1`.
The initial failure logs (raw HRESULT type E0308, registry sort/test,
Clippy module placement) and corrected clean `workspace-gate-v2.log`,
`clippy-workspace-v2.log`, `policy-new.log`, `diff-new.log`,
`diag-build.log` and `integrity-final.log` all remain at
`D:/VIctory-data/issues/native60-present-failure-20261206g/`.
No additional runtime WARN/ERROR observation is implied by a build.

### New independent gameplay-flight, joined title-copy and FG resize safety round (thirteenth follow-up)

**Scope and preservation, 2026-12-06:** working tree is still on
`main`, HEAD `07a242287c50c754392cfab1c42aad95df217705`
(`ahead 7`), with old modified/untracked work preserved. At start:
no `victory/cargo/rustc/link/PresentMon/wpr/xperf` process, WPR
recording, Git index/capture lock or active night recording. The
player release, external PGO, `tgt-native60-present-failure-1206g`,
`tgt-native60-gather-luma-1206f` and earlier diagnostics are
protected. No current game/play/capture/forced night, driver/admin,
install/release, reset, clean, commit or push.

**New real gameplay-clock evidence, not the old pre-world 681
gathers:** original `D:/VIctory-data/profile/runner/flight-*-at-*.json`
files were matched *by original file timestamp + relative
`dumped_at_us`* to the *same run's* 60s QPC gameplay window, without
equating individual TSC samples, GPU stamps, UID or Present API with
physical scanout:

| Captured 60s gameplay run | Original 20s flight within window (approx. UTC) | QPC 60s p95 | `a list's close waits for the heap's views` (count; p95/call) |
|---|---|---:|---:|
| `full-0130`, PID 21592 | `flight-21592-at-3.json`, 04:35:24–04:35:44, gameplay 04:35:02–04:36:02 | 32.5ms | 221; 4.642ms |
| `full-0112`, PID 10560 | `flight-10560-at-3.json`, 04:17:40–04:18:00, gameplay 04:17:20–04:18:20 | 37.9ms | 225; 4.126ms |
| `1014`, PID 18076 | `flight-18076-at-2.json`, 13:19:19–13:19:39, gameplay 13:18:57–13:19:57 | **34.4ms** | 262; 3.763ms |
| `1006`, PID 2532 | `flight-2532-at-3.json`, 13:11:10–13:11:30, gameplay 13:10:47–13:11:47 | 36.7ms | 387; 4.592ms |

These are *20-second CPU samples inside 60-second QPC windows*;
their individual wait percentiles and summed wall times are **not**
60s gameplay p95, not exclusive per-frame cost, and not displayed
timestamps. The 1,095 waits sum approximately 454.879ms (0130),
448.619ms (0112), 452.906ms (1014) and 846.669ms (1006) on
parallel list threads: summing/subtracting from frames would be wrong.
`host/aside.rs::Coming::wait` waits on a Condvar that releases its
mutex; the awaited `draw.rs::State::heap_buffers` pass prepares
descriptors and the `Step::Refresh` ranges that
`host.rs::take_coming` inserts at their original order. The
title-side `VICTORY_HEAP_PASS_CLAIM=1` was **already enabled** in
all four run environments and `apps/victory/play-defaults.txt`.
Only 26/1095 waits (2.37%) executed the self-claim nested pass;
the other 1,069/1,095 awaited work already claimed by the aside
worker. Omitting this wait would risk stale GPU views and
incorrectly ordered title-memory refreshes.

All four flights lack `victory-aside` X spans despite existing
`beside: the heap's views` instrumentation: `flight.rs` has
32 CPU recorder rings already saturated by active thread labels,
and routine waits do not emit the aside queued/began/ran values
because `aside.rs` logs breakdown only for waits >=50ms.
No proven last-list→submission→Present QPC identity; no proof of
**>=0.3ms safely removable p95**. Further useful signals are a
reserved aside recorder ring, per-Coming lifecycle/job/list ID and
phase data, and simultaneous QPC/TSC anchor, not repeating old
1180 pre-world joins. Seventeen logged `E-GPU-PERF-DROP` windows
intersecting the four QPC intervals reported
`pipelines=[none waited for]` (0112 five, 0130 eight, 1014 one,
1006 three). This excludes a *logged* PSO wait in those windows,
not every possible unobserved stall. Native p95 baseline stays
**34.4ms**, and no new FPS A/B/scanout proof is claimed.

**Additional independent residency exclusion:** in player defaults
`VICTORY_WAIT_RESIDENT=0` (`apps/victory/play-defaults.txt:206`);
`host/resident.rs::wait_resident` and `host/paged.rs::enqueue_resident`
therefore bypass async `MakeResident`/queued waits for that mode.
Four target gameplay logs did not contain corresponding residency
calls or warnings, and no residency-timed span was identified.
Run-specific overrides cannot be fully disproved without a
captured effective environment; removing `paged_before` would
break fence order when residency is explicitly enabled.
**NO-GO** for a 0.3ms p95 residency cut.

**New deterministic production correctness correction for joined
CPU copies:** `VICTORY_JOIN_COPIES=1` is set in the player's
defaults at `apps/victory/play-defaults.txt:17`. Before this
round, `host/deferred_work.rs::HostList::defer_copy` merged two consecutive
non-overlapping `Step::Copy` ranges and returned after only
adding the second `written` entry. Unlike the unjoined branch,
it did **not** call `Deferred::title_written`, leaving
`refreshed`/`gpu_written`/`filled` optimistic caches and
`inplace_hazard` stale, and failed to invoke
`HostList::changed_something` (which advances the epoch checked
by `draw.rs::ready_stamp`). This is an algorithmic invariant
violation on the enabled branch independent of capture timing.
`Deferred::record_copy` now unifies join and ordinary copies:
same byte ranges/step order/forward invalidation, identical
`title_written` notification in both cases, and the caller
always advances list epoch; it **still joins** adjacent copies
as before. Deterministic production-helper regression
`host::deferred_copy::tests::a_joined_copy_invalidates_everything_the_second_plain_copy_would`
compares joined vs unjoined recorded ranges, full
refresh/gpu-written/filled invalidations and in-place hazard,
without relying on a game, synthetic shadow shader or a
duplicate implementation. **Targeted Rust PASS**. This is
a correctness fix, **not** evidence of black-skin cause or
measured frame-time improvement; archived joined-counts were
rounded to zero in some runs and no defective night pixel links
it to skin. Shader/lighting/BRDF/LUT paths were not altered.

The initial all-workspace run exposed a **repository asset-policy
limit**, not a functional test failure: placing the production helper
and test in the existing `host.rs` made it **657,121 bytes**,
exceeding the 655,360-byte per-source cap. New code was moved without
changing its semantics into
`crates/victory-gpu/src/host/deferred_copy.rs` and imported with
`mod deferred_copy`; `host.rs` became **654,474 bytes**.
The original policy failure log remains preserved; the relocated
production-path regression was rerun and **PASSED**. No preexisting
test, cache, list path or untracked file was removed.

**New deterministic FG resize and mode-state hardening:** two
independent callers, `fg.rs::resizing` and
`streamline.rs::resizing`, previously ignored the result
of a real SDK `slDLSSGSetOptions(OFF)` call, set their internal
`on=false`, then let `host/present.rs::present_planes_with`
invoke `IDXGISwapChain3::ResizeBuffers`. For an SDK error,
the layer would claim FG was off without SDK acceptance.
`fg.rs::present_start` also cached mode/sizes despite rejected
SDK options, preventing appropriate retry. New production
`streamline::fg_options_applied` accepts `0` or documented
`39` (warning: out of VRAM but options applied);
`disable_for_resize` updates state **only on acceptance**.
Both `fg::resizing` and `streamline::resizing` now return
a boolean, retain prior state on refusal, and emit stable
`E-GPU-FG-FRAME-GENERATION-RESIZE-OFF-REFUSED` or
`E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-RESIZE-OFF-REFUSED`
WARN; the host checks **both** after its existing settle/send
waits and returns without `ResizeBuffers` if either failed.
`fg::record_mode_if_accepted` keeps the last accepted mode,
dimensions and retry ability on rejected options, reporting
`E-GPU-FG-FRAME-GENERATION-MODE-REFUSED`. IDs were added
alphabetically in `crates/victory-core/src/errid.rs`.
Source-executing Rust mocks test rejected, accepted, warning39,
already-off, mode retry and both-route gate. New targeted
regressions **PASS**, including five resize-filter tests,
`a_refused_mode_retains_last_accepted_dimensions_for_retry`.
SDK code values are test inputs, not a claim an actual driver
returned them in either archived crash. The 2005 and 2127
crash logs lack rejected SDK OFF/resizing events. Both FG
controls OFF skip these paths at startup, so this fix is
not a native FPS optimization and does not prove a cure for
`0x887A0005`. No queue/fence/barrier or resource-retirement
ordering changed.

**New bounded material/BRDF/LUT chain:** the twelve initial-scene
PSO hashes in `D:/VIctory-data/title/title.toml:116-129`
were first translated/bound (six compute hashes with one to
three user-data entries, six LUT pixel hashes with `user_data=0`)
in archived `agents-mem-clean.log`, frame ~3114–3115; some
LUT integrators used 256/512 shader iterations. The actual
stage/root mapping through `pipeline/host.rs:1060-1263`,
`draw.rs:3354-3746` and descriptor generation
`descriptor.rs:2017,2087-2099` has no demonstrated mismatch.
The logs do **not** provide a same-frame LUT
producer-target→material consumer view/CBV generation→defective
night pixel binding. First-bound is not proof of pixel content;
no GPU night causal `frame.bin` was assumed. **NO-GO** for
modifying BRDF, shader translation, textures, lighting, fog
or descriptor generation to guess a black-skin fix. Existing
interior-lighting improvement and `RAISE::filtered_luma`
remain untouched.

**Five goals remain separate:** night black skin **OPEN** (human
task `ur_1v07u9r1k9ul` still OPEN, no night frame proven);
square-block fog **OPEN** (no blur or newly bound causal Air/March
input); FG/device removed **OPEN** (the above hardening is offline
and conditional, not validated against the crashes); native
60FPS p95/p99 <=16.67ms **NOT DEMONSTRATED** (last qualified
QPC p95 34.4ms, no comparable 60s new A/B); displayed-frame
p95/p99 **UNMEASURED** (no new same-PID, preset, continuous
focus, full-60s display-change or physical scanout evidence).
The two source fixes have no claimed FPS benefit.

**Thirteenth follow-up: integration gates and isolated binary completed
(2026-12-06).** The second complete Rust-workspace test run
(`cargo test --workspace --locked -- --test-threads=1`) passed with
**exit 0**, including the relocated production joined-copy regression,
all workspace tests and doc-tests; preserved log:
`D:/VIctory-data/issues/native60-fg-resize-20261206h/rust-workspace-new-v2.log`.
The initial run's `host.rs` asset-policy failure (657,121 bytes above
655,360) and subsequent relocation into `host/deferred_copy.rs` were
retained in the historical logs, rather than hidden or discarded.
The remaining post-change source gates all finished **PASS / exit 0**:
`cargo clippy --workspace --all-targets --locked -- -D warnings`
(`clippy-new.log`), `cargo xtask policy` (**595 files OK**;
`policy-new.log`) and `git diff --check` (`diff-new.log`). Diff check
reported only the pre-existing LF-to-CRLF advisory for
`scripts/capture/presentmon-window.ps1`; it did not fail. No source
files were reformatted for this advisory.

After checking no `victory/cargo/rustc/link/PresentMon/wpr/xperf/python`
runner, no WPR recording, no Git-index/capture lock and no active
night recording, a previously absent output directory was used for
an **isolated** build:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-fg-resize-copy-1206h
```

Build **PASS / exit 0** (`diag` optimized with debuginfo; 5m 27s),
with **0 compiler warning/error lines** in `build-diag-new.log`.
The new EXE was run **only** as `victory.exe --version`, which
returned `victory 0.1.0`, **exit 0**; no game, launch, render, FG,
night, present or performance run occurred. New artifact measurements:

| Isolated 1206h output | Bytes | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-fg-resize-copy-1206h/diag/victory.exe` | 29,283,840 | `799A16F5A8DDA7F48E7C5F434D52522B823B9FEB2DC93CD01649B9F515539769` |
| `D:/VIctory-data/tgt-native60-fg-resize-copy-1206h/diag/victory.pdb` | 89,174,016 | `B0BDC9B4596C516733ADE91C9AE9F8E9A223C8EF067B93F001A8035837952413` |

The post-build SHA-256 comparison **matched all six protected
references**: player release EXE
`156733E5EFE562B4F2373693D5732DCCDE29457C1D5FE87FD7E84239D0CBAAE8`,
external PGO EXE
`432183B6A0C76B4DD1152948F64BE45267FDACC3EF5418906C12DF74DC14E481`,
earlier `1206g` EXE/PDB (`76954EDD18FDD506F402541A7043C683AC15E528D34ADAC0369E4C2925ADA284` /
`DF56209325FC01DF543875FD803437A9F3DB19041C032B421DB707F46B9CC18D`),
and earlier `1206f` EXE/PDB (`4757C5E224D179D91DF64473DC2F87946462CA32E30F4D3B6C6B3F19A963574D` /
`1B43F97BB92ECB7ADA87A7D01DA002EBF7B3C21449B34023EFD77877E2F7FBE1`).
Verification details: `D:/VIctory-data/issues/native60-fg-resize-20261206h/verify-new.log`.
The previous diagnostic targets, player release and external PGO were
not built into, installed over or otherwise modified. No new runtime
WARN/ERROR conclusions follow from a clean compiler/build log.

The new production fixes remain **offline-validated only**, with no
claim of visual-night, fog, historical `DXGI_ERROR_DEVICE_REMOVED`,
native p95/p99 or physical scanout improvement. Qualified native QPC
p95 remains **34.4 ms**, displayed-frame p95/p99 are **UNMEASURED**,
all five goals remain **OPEN/not met**, and human-operated night
request `ur_1v07u9r1k9ul` is still **OPEN** with no confirmed
`frame.bin` defect evidence. No release/PGO installation, game run,
capture, commit, push, reset or clean took place in this integration.

**Final post-build reconciliation:** `main` remains at
`07a242287c50c754392cfab1c42aad95df217705`, tracking
`origin/main [ahead 7]`, with **52 modified tracked files** and
**25 untracked files** retained (77 dirty entries; no staging or
commit). All relevant `victory/cargo/rustc/link/PresentMon/wpr/xperf/python`
processes had exited; WPR reported **not recording**; neither
`D:/VIctory-data/capture.lock`, `.git/index.lock`, nor the active
night-recording marker existed. Both new diagnostic EXE/PDB remained
present. The final report-addendum policy recheck still reported
**595 files OK**, and `git diff --check` exited **0** with only the
previously known LF/CRLF advisory. New report text had no trailing
whitespace and ended with a newline. The human night capture is
still **OPEN** and was not executed by this session.

### New independent FG accepted-tag history and gameplay flight censorship round (fourteenth follow-up)

**Scope and initial reconciliation (2026-12-06):** resumed from the fully
validated 1206h FG OFF/ResizeBuffers and joined-copy integration, without
rebuilding or rehashing that completed diagnostic merely to repeat it.
`main` initially remained at `07a242287c50c754392cfab1c42aad95df217705`
(`ahead 7`) with **52 previously modified tracked** and **25 untracked**
files. The source, document, release/PGO and prior 1206h diagnostic paths
were retained. No gameplay, night recorder, camera/time automation,
WPR recording, launch, commit, push, release/install, reset, clean,
global formatting or asset deletion was authorized or performed.
The manual night-pixel task `ur_1v07u9r1k9ul` remains human-operated
and OPEN. The new changes in this round are restricted to
`crates/victory-gpu/src/fg.rs` and two newly created Python capture
diagnostic scripts, plus this appended report.

**NEW deterministic conditional FG accepted-tag bookkeeping defect (GO
minimal correctness patch, not historical crash attribution):** previously
`fg.rs::tag_upscale` called `Tagged::first_constants(frame)` then advanced
`LAST_TAGGED`, `RENDER` and `EVER_TAGGED` **before** obtaining a live
Streamline frame token and receiving acceptance from
`slSetConstants` and `slSetTag`. On a rejected token, constants or tags,
the frame was not inserted into the accepted `TAGGED` ring, yet the
next frame's `connected(last, frame)` falsely saw the rejected attempt as
its immediately prior successfully tagged frame. That suppressed the
necessary camera cut/reset following a failed tag, and the stored render
size could describe an unaccepted frame. Production helper
`fg::record_accepted_tag` (`fg.rs:490+`) now computes reset against
the **last SDK-accepted frame** and advances all three atomics only after
token acquisition, constants and tags all succeed. `tag_upscale` uses
that real helper and inserts into `TAGGED` only on acceptance; the stable
SDK refusal warning is preserved and the constants-success info line is
not emitted on failed tags. Importantly `Tagged::first_constants`
**remains reserved before the SDK calls**: retrying the same frame after
partially successful `slSetConstants` could trigger the SDK's
`eErrorDuplicatedConstants`; there is deliberately no unsafe same-token
replay. Regressions calling the production helper with injected token
None, constants-refused, tags-refused and accepted-next-frame returns:
`fg::tests::only_fully_accepted_sdk_tags_advance_camera_history` and
`fg::tests::first_success_publishes_all_history_after_sdk_confirmation`,
both **PASS / exit 0** (`fg-tag-targeted.log`,
`fg-tag-first-success.log`). The existing FG OFF refusal/resize,
retry/cooldown and joined title-copy fixes remain untouched.

**Other Streamline fault branches (new bounded NO-GOs):**
`streamline.rs:2177-2262` advances `PRESENTED_ID` before SDK constants
and tags are accepted, so a failure could consume a submitted upscaling
ID. But retrying the same token or promoting last-frame input resources
to a *different* present lacks a demonstrated safe SDK duplicate-constants
and fence/lifetime contract. No speculative retry or reset was patched.
`host/present.rs:450-499` records HRESULT and sends completion markers;
`streamline.rs:2403-2412` logs device-removal callbacks and host
termination ultimately handles device removed. The preserved 2005 and
2127 crashes do not record an OFF refusal or this newly detected tag
state fault; 2127 records **43 missing Depth and 43 missing
MotionVectors global-tag SDK errors**, but no corresponding SDK
`slSetTagForFrame` rejection return or the failed token-to-present
identity. Therefore neither historical `DXGI_ERROR_DEVICE_REMOVED
(0x887A0005)` nor those SDK missing-tag warnings are causally attributed
to the new guard. The native measurement target has **both FG switches
OFF**, so this conditional path is not a native-performance fix.

**NEW quantified flight-ring coverage/trace semantics (not old 681
pre-world gathers):** the *original* `runner/flight-*-at-2/3.json`
files in four actual QPC gameplay runs have a nominal **20-second**
global cutoff, but each CPU ring holds at most **32,768 X/i events**
(`flight.rs:150-154,226-240`); thread metadata M does not consume
these event slots. Each original `victory-submit` ring reached the
capacity **exactly**, preserving only the last 6-7 seconds, as independently
verified by the new Python tool:

| Qualified 60s QPC run | Original flight | Submit X+i retained | Submit event span | Saturated CPU rings |
|---|---|---:|---:|---:|
| `1006`, PID 2532, QPC p95 36.7ms | `flight-2532-at-3.json` | 32,482+286=32,768 | 6.188398s | 7/32 |
| `1014`, PID 18076, QPC p95 **34.4ms** | `flight-18076-at-2.json` | 32,484+284=32,768 | 6.924733s | 6/32 |
| `full-0112`, PID 10560, QPC p95 37.9ms | `flight-10560-at-3.json` | 32,521+247=32,768 | 7.239374s | 5/32 |
| `full-0130`, PID 21592, QPC p95 32.5ms | `flight-21592-at-3.json` | 32,498+270=32,768 | 6.915150s | 9/32 |

The corresponding `victory-send` rings retained 17,296/16,165/
15,243/17,643 X events (their first-to-last spans 19.999/19.996/
19.981/19.996 seconds), still **not** proof of complete samples.
The nominal 20 seconds neither represents 20-second coverage by
`victory-submit` nor a full 60-second QPC/displays p95.

The source has a second critical interpretation trap:
`host.rs:8652-67,8743-49` takes the timestamp before a cross-thread
submission handoff, and `send_thread.rs:468-539` completes the work
later. `flight.rs:419-435` emits the `victory-send` spans named
`ExecuteCommandLists` and `ExecuteCommandLists (title compute queue)`
using the **other thread's start timestamp**. Their 2-5ms sample
durations include scheduling/queue/handoff and are **not D3D12 API
exclusive CPU wall time**. The spans' `args.a` is a fence, not an
authenticated per-frame QPC UID. No savings can be claimed by removing
that pseudo API-duration.

**New safe offline evidence-guard tooling (GO diagnostic only):**
`scripts/capture/flight_coverage_diagnose.py` reads an original
Chrome flight JSON and reports per native CPU TID the `thread_name`,
X/i counts, observed timestamp extent, and explicit `censored` when
the ring capacity is reached. It excludes `card:` GPU pseudo-rings,
flags missing M metadata, refuses to claim complete 20 seconds even
for apparently full spans, and labels both send-thread ECL spans as
`cross_thread_handoff_to_completion`, **NOT API self time**. It only
writes text or JSON to stdout, never modifies traces and never
manufactures UTC/QPC/frame/scanout joins. Synthetic regressions in
`scripts/capture/test_flight_coverage_diagnose.py` run the actual
analyzer and CLI, including capacity hits, quiet/missing/invalid
metadata, GPU pseudo-rings and both cross-thread labels: **8 tests
PASS**. Independent single read-only application to the four original
files exited **0**; log:
`D:/VIctory-data/issues/native60-fg-tag-20261206i/flight-coverage-originals.log`.

**Additional new-scope CPU/Present and GPU exclusions:** four source
and original-log subsets inside the qualified gameplay QPC windows
had **8,930/8,930** timestamped Present deadline counters late over
their measured ~55-second subwindows, and **zero** early: the deadline
`frame.rs:434-465` was not artificially holding those Presents.
In the short retained `victory-submit` ring, every `the line: a
present` contained exactly one same-thread `the host's Present`.
Using one fixed `floor(0.95*(n-1))` p95 rank for each sample, the
outer/host/residual (subtracting nested host+meter *per observation*)
were `1006` 2.538/2.288/0.267ms, `1014`
2.946/2.785/0.264ms, `0112` 5.366/4.928/0.374ms and
`0130` 2.936/2.797/0.168ms. The 0.374ms only upper-bounds
miscellaneous *necessary* record/compose/copy work in this 7s subset,
not proven redundant p95 in the 60s frame chain. The host span
includes unseparated `send_thread::wait_idle`, Streamline/Reflex
and DXGI Present; no isolated eliminable 0.3ms established.
New 1101 GPU-lite isolated 1 actual indirect draw each frame for
vertex `61f630a887402a5e` / pixel `726626738728f2e7`, ~1.49ms
mean and 1.76ms max, but that run used FG2, DLSS preset `e`
and LOD0.75 rather than the target; it is real necessary graphics
work, no semantic equivalence/proven FPS gain. The parallel
`translating a list's calls` spans across six host list worker
TIDs cannot be added or joined to a QPC frame; prior state-batch
optimizations were rejected. **NO-GO** any new proven exclusive,
semantically eliminable **>=0.3ms gameplay p95** change; proven
savings **0ms**, not a claim that no future optimization exists.

**New visual and displayed scope exclusions:** the actual character
one-shot bake through `descriptor/host.rs:6838-7209,7339-7372`
has no recorded erroneous root consumer generation/visible pixel.
The title fact `title.toml:166` labels the fog
`CS_ReconstructRaymarchClassified` family but supplies no captured
defective output binding or producer PSO hash. The translation
`resource.rs::code_join` handles that two-table fog sample-offset
control-flow case already; no title-specific failed shader fixture
was found. No shader, descriptor, mip, BRDF/LUT, Air/March, fog,
blur, lighting, sync or residency path was changed on speculation.
A fresh OS-artifact filename/metadata search in independent
`C:/PerfLogs`, `ProgramData/Microsoft/Windows/WPR`,
`Users/Public/Documents`, `Windows/LiveKernelReports` and
`ProgramData/Microsoft/Windows/WER/ReportArchive` found no new
relevant independent 60-second display-change event evidence;
this limited search cannot prove universal absence. Prior invalid
PresentMon/DWM/ETW sources were **not** re-counted.
**Displayed p95/p99 remain UNMEASURED**, not derivable from QPC,
Present API or DWM.

**New integration gates already observed:** both new FG production
regressions **PASS**, `cargo test --workspace --locked --
--test-threads=1` full workspace including doc-tests **PASS/EXIT0**,
`cargo clippy --workspace --all-targets --locked -- -D warnings`
**PASS/EXIT0**, the eight Python guard unit tests **PASS**,
`cargo xtask policy` **597 files OK / EXIT0**, and
`git diff --check` **EXIT0** with only the preexisting advisory
about LF->CRLF in `scripts/capture/presentmon-window.ps1`.
Logs are preserved under
`D:/VIctory-data/issues/native60-fg-tag-20261206i/`; the
previous 1206h integration logs/results are retained unchanged.
This round's isolated diagnostic build, CLI/hash and final
integrity reconciliation are documented separately below.

**New isolated diagnostic 1206i build and CLI verification:** after the
source and policy gates, an exclusive-runner check found no
`victory/cargo/rustc/link/PresentMon/wpr/xperf`, capture or Git lock,
active human night marker or WPR recording. The previously nonexistent
target `D:/VIctory-data/tgt-native60-fg-tag-1206i` was built **once**:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-fg-tag-1206i
```

**PASS / EXIT0** (5m 32s, optimized + debuginfo) with **zero** new
compiler `warning:` / `error:` lines (`build-diag-new.log`).
CLI-only `diag/victory.exe --version` printed `victory 0.1.0`,
**EXIT0**; this did not initialize or run the game. The newly built
artifacts were measured exactly:

| Diagnostic 1206i output | Bytes | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-fg-tag-1206i/diag/victory.exe` | 29,283,840 | `8E38FC3C185DAF79F27412CBD01E82F6C7F71B34B1808F3199C5BB097DA0EC68` |
| `D:/VIctory-data/tgt-native60-fg-tag-1206i/diag/victory.pdb` | 89,174,016 | `77A80F2EF130ABB1A08CF1624AB16ED545BB8F94FA24A4B0112CF0D36B7F4DC0` |

The protected player release, external PGO, earlier 1206f, 1206g,
and 1206h diagnostic EXEs all **still existed** at the reference paths
with expected reported byte sizes; they were **not** build targets or
installed over. The post-build check intentionally **did not rehash**
previously approved protected binaries or repeat their complete gates
without material evidence of a modification. Existing reference SHA-256
values are in the prior follow-ups, not newly asserted as independently
verified again this round. Exact verification is preserved in
`D:/VIctory-data/issues/native60-fg-tag-20261206i/verify-new.log`.
There were no new runtime WARN/ERROR observations; a clean compiler
log is not a game-crash or render validation.

**Five independent goals after this new offline round:** black skin
at night **OPEN** (human `ur_1v07u9r1k9ul` still required; no
defective pixel/frame recorded), fragmented square fog **OPEN**
(no bad fog writer or subtitle reconstruction descriptor proven),
Streamline FG/device-removed **OPEN** (only accepted-tag history
integrity improved offline, no proven historical crash fix),
native 60 FPS p95/p99 <=16.67ms **NOT DEMONSTRATED** (last
qualified QPC p95 **34.4ms**, no comparable new 60s A/B), and
actual displayed-frame p95/p99 **UNMEASURED** (no independent
continuous same-PID/preset/focus full-60s display coverage).
No new gameplay/capture/installation/commit/push or quality
reduction occurred.

**Final worktree/runner reconciliation after the 1206i build and new
report:** still `main` at
`07a242287c50c754392cfab1c42aad95df217705` (`ahead 7`);
**52 modified tracked and 27 untracked files** (the two new flight
coverage scripts account for the untracked increase from 25 to 27;
the report was already untracked). Relevant
`victory/cargo/rustc/link/PresentMon/wpr/xperf/python` processes
exited, WPR was **not recording** and Git/capture/night active locks
were **absent**. New isolated 1206i EXE/PDB, previous 1206h,
player release and external PGO paths remained present.
Post-report `cargo xtask policy` again reported **597 files OK**,
`git diff --check` returned **EXIT0** (only the previously known
LF/CRLF advisory), and the appended section passed newline and
trailing-whitespace validation. Human night-capture request
`ur_1v07u9r1k9ul` was rechecked and remained **OPEN**; no
nighttime gameplay was inferred or initiated. No git staging,
commit or push took place.

### New independent recovery and error-path integration (fifteenth follow-up, 1206j)

**Initial non-destructive state:** `main` and HEAD remained
`07a242287c50c754392cfab1c42aad95df217705`, `ahead 7`,
with 52 tracked modifications and 27 untracked files; no new untracked
artifact in the repository was discarded. The already-approved 1206i FG
accepted-tag history, 1206h OFF/ResizeBuffers and `VICTORY_JOIN_COPIES`,
the earlier 1206f/g diagnostic builds and installed player release/PGO
were preserved, not reconstructed or rehashed merely to repeat their
gates. Initially no game/compiler/recorder process, WPR recording or
capture/index/night-run lock was present. No gameplay, nighttime script,
camera/time manipulation, capture, installed binary replacement, commit,
push, release, reset, clean or global format was performed.

**NEW deterministic defect 1 — permanent negative DLSS optimal-settings
cache (GO, only Streamline retry eligibility):** previously
`crates/victory-gpu/src/streamline.rs::record` wrote
`(output, mode, None)` to `Calls::optimal` after
`slDLSSGetOptimalSettings` returned a nonzero result or zero optimal
width. The next frame's lookup returned that stale `None` and never
called the SDK again for the same mode and output, even after an SDK
recovery. `plan::pick_mode` can then have no eligible mode, making
`evaluate` report an unrecorded DLSS upscale and leave its output
unchanged. The new real production helper
`streamline::optimal_cached` (`streamline.rs:1721-1738`) stores
**only accepted nonzero width AND height**; unsuccessful queries are
retried rather than made permanent. The existing mode selection,
`slDLSSSetOptions`, frame tokens, SDK warnings and
FG OFF/ResizeBuffers behavior are unchanged. New directed Rust
`optimal_cache_tests` exercise error, zero width, zero height, SDK
recovery, cache hit and separate output/mode keys through this same
production helper. Historical 2005/2127 logs contain no matching
optimal-query failure return, so this does not demonstrate a crash fix
or a frame-time improvement.

**NEW deterministic defect 2 — NGX failure left title resources in
temporary shader states (GO, error-path restoration):**
`crates/victory-hle/src/modules/fidelityfx_ngx.rs::upscale` originally
called `victory_gpu::external::Work::texture` in sequence for colour,
depth, motion, optional exposure and output. The real
`external.rs:49-63` `Work::texture` records a resource-state
transition when it succeeds. Any later failed input/output acquisition,
`dlss::Feature::new`, or `Feature::evaluate` returned `Err`
via `?` **before** the sole success-only loop of
`Work::put` calls. The enclosing `external::record` job still
lets the title's subsequent list commands record after the failed
upscale; the frame may then inherit temporary read/UAV states.
New production `fidelityfx_ngx::with_restored_textures` in the
same module tracks only successfully transitioned resource indices
in a fixed five-entry stack array, without frame-path allocation,
and restores their supported original title states on any error.
On success it **retains the previous exact loop semantics**,
restoring every non-null entry in original slot order, including
optional/non-NGX-used slots 4 and 5. It does not assume unsupported
`host_state` mappings, mark a failed NGX output as written, or
replay a failed evaluation. A new Rust regression invoking the same
production helper injects failures at each acquisition, feature
creation and evaluation, plus successful no-exposure processing;
it checks exact restoration order and that untouched optional
slots are restored only on success. No shader, descriptor, queue,
fence or resource allocation policy was changed. No preserved crash
log proves that this failure branch fired in the player's runs.

**NEW deterministic defect 3 — direct Present failure falsely
returned an accepted frame (GO, result propagation only):**
`crates/victory-gpu/src/host/present.rs::note_present_result`
previously logged a negative HRESULT but returned no success status.
`Host::present_planes_with` therefore returned `Some(false)`
after a failed direct `IDXGISwapChain::Present`, contrary to its
documented `None` when nothing was shown. The helper now returns
the real HRESULT success decision, used by the synchronous path to
return `None` after a failed Present. The existing error log ID
`E-GPU-HOST-PRESENT-FAILED` and distinct device-removed/hung/reset
categories remain; `streamline::present_returned`,
`streamline::present_ends`, `fg::present_end` and the
frame-meter cleanup **all still run before that return**.
The send-thread queued Present cannot report its asynchronous result
to this caller; its path is unchanged. The new Rust regression calls
the same production decision helper for HRESULT 0, S_FALSE 1 and
`0x887A0005`, and checks the resulting frame `Option` status.
This is a reporting-contract fix, **not** GPU-device recovery or a
claim that the driver stopped failing.

**NEW bounded causal exclusions:** the device-removed shutdown review
found no proven new lock-order inversion or recoverable D3D12 GPU
command fault in the preserved 2005/2127 logs.
`host/counters.rs::fail` remains intentionally terminal after removal,
and `host/send_thread.rs` and `host/paged.rs` retain existing
failed-signal/fence handling; no speculative device recreation,
fence bypass, async Present reorder or retry of an SDK token was
introduced. The independent alias/descriptor/root lifetime review
examined `resource.rs::alias_of` and host-copy retention,
`draw.rs` root-cache invalidation and descriptor heap holding, and
`descriptor/host.rs` persistent-view generation checks. It found
no concrete faulty producer-to-consumer title binding in existing
qualified gameplay logs. This is **NO-GO** for changing skin,
BRDF/LUT, Air/March, fog, shaders, descriptor binding or lighting
without a defective nighttime pixel/proven producer. User-operated
`ur_1v07u9r1k9ul` remains OPEN; no `frame.bin` inferred.

Performance critical-path and new code-validation results for this
same round follow below, separately from the five gameplay goals.

**NEW independent native title-thread CPU critical-path review (bounded
NO-GO for a >=0.3ms eliminable p95 opportunity):** to avoid the
already-censored `victory-submit` 32,768-event rings and the
cross-thread `victory-send` handoff-duration mislabel, this analysis
used the *same native TID* carrying the real title-side
`queue.rs:625-653` `the title's ExecuteCommandLists` span in
each original flight JSON from the qualified 1006, 1014, full-0112
and full-0130 gameplay windows. These are per-call durations in the
available flight subset, **not** 60-second frame-matched p95s:

| Existing gameplay run | Title-native TID | Original 20s-flight title ECL calls | p95 per call | Calls >=0.3ms |
|---|---:|---:|---:|---:|
| `1006` | 18120 | 5,007 | 0.027ms | 1 |
| `1014` | 17188 | 4,111 | 0.030ms | 0 |
| `full-0112` | 15812 | 5,531 | 0.023ms | 0 |
| `full-0130` | 5152 | 5,192 | 0.032ms | 1 |

All four sum to **19,841 actual title-thread ECL calls**, of which
only **two** reached 0.3ms. Their `the title's queue Signal`
per-call p95 lay between 0.042 and 0.052ms, none reaching 0.3ms.
The separate `frame.rs:240-280` title wait has p95
19.237-23.289ms but is tick/timeout/pacing and cannot be
declared wasted. `queue/behind.rs:1762-1777` prior-present
ordering wait occurred only 5/2/4/1 times respectively in these
flights, not a recurring proven 60-second p95 cost.

A new bounded read-only look at full-0130
`cpu-hardfault.etl` used `xperf -i ... -a dumper`.
Its subprocess was intentionally **interrupted to release the
exclusive compiler runner** (reported exit 4294967295), so its
1,628,758 CSwitch, 729,043 ReadyThread and 130,634
SampledProfile events are a **prefix only**, not a complete ETW
run or a 60-second QPC-derived percentile. Native title queue-owner
TID 5152 was supported by title-image samples and had
READY p95 about 0.022ms per wake in this prefix; its RUNNING
p95 about 1.776ms represents work, not proven dispensable
delay. Other title-image threads showed per-wake READY p95 around
0.96-1.08ms, but lack a producer/fence/frame dependency tying
their wake latency to the frame's critical path. Multiple
threads cannot have their wait times added, priority manipulation
may shift contention, and no legitimate same-window
UID/QPC/TSC/GPU/Present or scanout join was found. Existing
ETW eligibility is incomplete (1006: 534/2333 QPC frames fully
covered; full-0130: 653/2700; 1014 has no ETW); the older
coverage audits were not rerun. Neither a safe 0.3ms p95
optimization nor positive displayed-frame coverage was proven.
The probe's xperf PID was confirmed **exited** before the Rust
integration work; the source ETL was not edited and WPR did not
record anything.

**New directed code tests, before the all-workspace gate:**
`cargo test -p victory-gpu --locked --lib optimal_cache_tests`
ran **2 passed** (SDK error/invalid size retry and key separation);
`cargo test -p victory-hle --locked --lib
upscale_restores_only_successful_transitions_on_every_result`
ran **1 passed**; and `cargo test -p victory-gpu --locked --lib
direct_present_hresult_gates_returned_frame` ran **1 passed**.
Each exited 0, with raw logs in
`D:/VIctory-data/issues/native60-retry-cleanup-20261206j/`.
These are *real production helper* regressions with synthetic
failures, not an execution of the game or a proof about the
historical night artifact/crash.

**New full-source Rust integration and strict lint gates:** the
newly edited code passed `cargo test --workspace --locked --
--test-threads=1` including workspace doc-tests, **EXIT0**.
The first `cargo clippy --workspace --all-targets --locked --
-D warnings` correctly **failed EXIT101** on a single new
test-only syntax pattern in `fidelityfx_ngx.rs:785`:
`assert_eq!(result.is_ok(), false)` was rejected by
`clippy::bool_assert_comparison`. The failed Clippy log is
preserved; this run is **not** counted as a pass. Only that
assertion was changed to semantically identical
`assert!(!result.is_ok())`. The **affected NGX regression
passed again / EXIT0** after this edit, and the subsequent
strict workspace/all-targets Clippy **passed / EXIT0**.
No production transition, SDK, fence or resource logic changed
to address the lint. Raw files:
`rust-workspace-new.log`, `clippy-strict-new.log`,
`test-ngx-restore-after-clippy.log`,
`clippy-strict-fixed.log` in
`D:/VIctory-data/issues/native60-retry-cleanup-20261206j/`.
The initial full workspace suite preceded only that test
assertion spelling change; the reexecuted directed test
and strict Clippy verified the final source. All older 1206i
gates were left untouched.

**New isolated diagnostic 1206j, not a player installation:**
after checking zero `victory/cargo/rustc/link/PresentMon/wpr/xperf`
processes, no capture/Git/night-run locks, WPR not recording and an
unused target folder, ran:

```powershell
$env:VICTORY_DLSS_SDK='D:/victory-gta6/third_party/dlss'
cargo build --locked --profile diag -p victory --features diagnostics --target-dir D:/VIctory-data/tgt-native60-retry-cleanup-1206j
```

`cargo build` completed the optimized/debuginfo diagnostic target
with **EXIT0** (5m 39s) and **zero new compiler warning/error lines**;
`diag/victory.exe --version` printed `victory 0.1.0`,
**EXIT0**. The version command did not initialize the game.

| Only new 1206j output | Bytes | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-retry-cleanup-1206j/diag/victory.exe` | 29,284,864 | `C0240081592F89C2DA6B51EB30345505B021C5FE3F6050C4B971F894A2F695A9` |
| `D:/VIctory-data/tgt-native60-retry-cleanup-1206j/diag/victory.pdb` | 89,182,208 | `D896D366E9A4AC362750F932CEDE37D8464BAF6DDC55DB627D0A7F6E0A6D8CDC` |

The player release, external PGO and earlier 1206f/g/h/i
diagnostic EXEs remained present at their protected paths
and were not overwritten or rehashed. The new artifacts and
logs are outside Git; exact verification is retained under
`D:/VIctory-data/issues/native60-retry-cleanup-20261206j/`
(`build-diag-new.log`, `verify-diag-new.log`).
No live runtime WARN/ERROR observation was collected in this
round: a clean compiler log and CLI version check are not a
valid gameplay, crash or shader-rendering test.

**Five independent targets remain unproven:** (1) nighttime
black skin still requires user-held defective pixels and
the manual task `ur_1v07u9r1k9ul` remains **OPEN**;
(2) square/fragmented fog still has no proved last-writer
resource or defective pixel replay; (3) Streamline FG and
`DXGI_ERROR_DEVICE_REMOVED (0x887A0005)` remain unresolved
at runtime despite the three newly verified offline
error-handling guards; no causal identification of the old
driver fault exists; (4) native Series X 2560x1440
DLSS Performance preset `m`, LOD1, both FG OFF, full
quality 60 FPS p95/p99 <=16.67ms remains **NOT
DEMONSTRATED**, baseline qualified QPC p95 **34.4ms**,
no new same-scene A/B; and (5) independent actual
displayed-frame 60-second p95/p99 still **UNMEASURED**,
without complete PID/preset/focus/display-change/scanout
coverage. No FPS reduction or increase has been credited
to these source fixes.

**1206j final integration reconciliation:** `cargo xtask policy`
reported **598 files OK / EXIT0**, `git diff --check`
**EXIT0** with only the already-known LF/CRLF advisory for
`scripts/capture/presentmon-window.ps1`; the new report section
contains no trailing whitespace and ends with a newline.
`main` remained at
`07a242287c50c754392cfab1c42aad95df217705`
(`origin/main [ahead 7]`) with **53 modified tracked files and
28 untracked status entries**, none staged or discarded.
Compared with the initial **52/27**, the additional tracked
edit is the authorized NGX `fidelityfx_ngx.rs` patch;
the untracked `worktrees/` entry is part of the shared worktree
and was not modified or removed in this round. The two active
`python.exe` processes identified at final reconciliation were
separate `plane-mcp-server.exe stdio` service processes,
**not** victory, cargo, rustc, link, xperf or a new recording
process; no such game/compiler/ETW runner was active. WPR said
**not recording**, capture lock, Git index lock and manual
night-recording marker were absent. The 1206j diagnostic
EXE/PDB and all protected previous diagnostic/player
release/PGO paths were present; earlier hashes were not
rechecked or overwritten. Logs, ETLs, samples, backups and
the shared worktree remain preserved. The manual night
step is still OPEN; no commit, push or installation occurred.

### New independent texture upload retry / resource-state audit (sixteenth follow-up, 1206k)

**Initial state and protected work:** the new offline investigation
started with `main` at
`07a242287c50c754392cfab1c42aad95df217705`,
`origin/main [ahead 7]`, 53 tracked modifications and 28
untracked status entries. WPR was **not recording**, no game,
compiler, PresentMon or xperf job and no capture/Git/night task
lock was active. The 1206j, 1206i, 1206h, 1206g and 1206f
diagnostic artifacts, player release, external PGO and every
existing tracked/untracked file were preserved; none of their
previous PASS gates, hashes or analyses was repeated merely to
reconfirm it. No script controlling a night scene, game,
capture, camera, time or player EXE/PGO installation was run.

**NEW deterministic error-path bug — cleaned upload buffer,
failed reallocation, stale cache inhibits recovery (GO, bounded
texture correction):** in the effective default
`VICTORY_STAGING_DROP_UPLOAD=1`,
`crates/victory-gpu/src/texture.rs::let_go_idle` can take
`Last.upload` from an **idle, clean, previously uploaded**
staging record while keeping its metadata, hash and recorded
GPU texture alive (`texture.rs:1005-1047`). When title bytes
later change, the hash branches in `Staging::refresh_locked`,
`refresh_unlocked`, `refresh_exact_unlocked` and
`Staging::fill` record the new `Last.hash` or
`Last.asked` **before** invoking `Staging::detile`.
The real `Staging::ensure_upload` may return `None` when
both pooled staging and `host.upload_buffer` fail under
allocation pressure (`texture.rs:2394-2416`). Previously
`detile` then returned **without staging the new bytes and
without dirtying the host copy**, but left the new hash/stamp
in place. A following refresh could skip on the accepted
hash, write-watch stamp, one-shot or guard shortcut, leaving
the previous GPU texels indefinitely until another independent
invalidation. This is a reachable software-state divergence
from code; **the archives do not prove that a staging OOM
occurred in the player's nighttime or crashed frames**.

The production `texture::on_missing_upload` helper now
invalidates `Last.hash` and `Last.asked` and sets
`Staging.exact=true` **only on actual missing upload data**,
so the next refresh bypasses guards/one-shot skips and can
retry reading the title after memory becomes available.
It deliberately leaves `uploaded` and `dirty` unchanged
until a real successful detile and copy. No allocation occurs
in the successful existing upload path. The other half of the
bug was `PreludeUpload::finish_refresh`: its previous
`claim_upload` mutated `uploaded=true` and `dirty=false`
**before** `PreludeUpload::record` found
`last.upload=None` and silently recorded no GPU copy.
New production `texture::claim_ready_upload` requires an
actual upload buffer **before claiming any due copy**,
invalidates the stale read metadata on absence, and returns
`None` without claiming or inventing GPU bytes. Clean
already-uploaded textures still skip cheaply **without even
reacquiring the staging lock or swapping dirty/uploaded
flags**. The short staging lock is released before the
zero-fill and on-demand/tile code. There is no descriptor,
shader, fence, alias, lifetime, pool-budget or extra
resident-VRAM policy change.

The existing `Staging::detile` behavior for a **different
kind** of failure, a console-layout detile error, is left
untouched deliberately: when an unzeroed piece is used the
code deliberately zero-fills the failing and remaining
subresources; changing that fallback to generic reattempt
could alter intended error semantics. This is **NO-GO**
for blindly treating every layout decode failure as OOM.
New deterministic Rust regressions call both real production
helpers and inject a missing upload followed by availability:
`texture::prelude_upload_tests::
missing_upload_rearms_hash_and_write_watch_without_phantom_claim`
and `first_upload_without_bytes_is_not_claimed_then_recovers`.
They assert hash/watch invalidation, exact retry, no phantom
dirty/uploaded claim, successful eventual claim and cheap
clean skip. Together with two existing prelude tests,
`cargo test -p victory-gpu --locked --lib prelude_upload_tests
-- --test-threads=1` passed **4/4 / EXIT0**, raw log
`D:/VIctory-data/issues/native60-texture-retry-20261206k/
texture-tests-new.log`. These synthetic failures execute
production helper logic, **not** a game or a live allocator OOM.

**NEW distinct failure and graphics NO-GOs:** the native
`host/send_thread.rs::queue_present` branch
(FG intentionally off; `VICTORY_PRESENT_BEHIND` on)
records `E-GPU-HOST-PRESENT-FAILED` on asynchronous DXGI
Present rejection, but `Ran::Drop` increments a **completion**
counter and releases the queue hold even on failure.
`wait_presented` waits for completion, not success; the
next buffer can be queried without a distinct latched error.
This is a narrowly identified loss of *deferred status*,
not proof of deadlock/UAF or the historical
`0x887A0005` (those two crash logs show **Streamline FG
async** failures, not this FG-off send-thread branch).
Adding a latch checked before `GetBuffer` would change
cross-thread error propagation, so **NO production edit**
was made without a proved failure/recovery contract and
dedicated callback+waiter tests; it must not mutate
`PRESENT_RAN` completion semantics, retry a failed Present
or skip cleanup. An independent root-CBV audit
(`draw.rs:3604-3732,9041-9047`,
`descriptor/host.rs:6988-7135`) found size-sensitive keys,
list/epoch/copy-generation invalidation and zero fallback
for failed promoted CBVs; a speculative missing-root
resource could retain a previously bound parameter in one
branch, but **no verified title producer/consumer PSO or
synthetic failure through the actual State path** established
a visual defect. No root binding, BRDF/LUT, material,
lighting, Air/March or fog modification was authorized.
Streamline `Calls.last` early update after SetOptions
was also examined: a later rejected evaluation can
suppress *change telemetry* on a subsequent successful
frame, but no rendering, resource safety or historical
crash defect is established from that metadata alone,
so it was **not patched**.

**NEW qualified gameplay critical-path NO-GO (not the old
19,841 title ECL or 32,768 ring audit):** the original
flight traces overlapping four certified QPC gameplay
runs (1006, 1014, full-0112, full-0130) were screened
for a new descriptor/heap-sync, prelude texture refresh
and card-copy path. Independent `victory-heap-sync`
early background rounds: 3,241 / 3,448 / 2,962 / 3,060,
raw p95 **0.972 / 0.955 / 0.946 / 1.506ms**;
after subtracting the union of nested work on the **same
TID**, residual p95 **0.300 / 0.293 / 0.352 / 0.371ms**.
That thread performs actual dirty descriptor records
(`descriptor.rs:336-397,487-593`) and is **not
authenticated as frame-critical**. Required CPU-to-GPU
heap completion still uses `SyncedHeaps::on_card` and
the D3D12 wait; the short censored `victory-submit`
ring contains only **6 / 3 / 5 / 2** explicit
`submit: waiting for the heaps' records` events with
p95 **0.016 / 0.017 / 0.013 / 0.012ms**.

`submit: refreshes ahead of writes` raw p95
1.995 / 2.080 / 2.592 / 2.310ms falls to **0.077 /
0.083 / 0.092 / 0.083ms exclusive residual** after
subtracting same-thread child X intervals; it protects
coherence of title memory before GPU execution
(`host.rs:8413-8443`, `host/refresh.rs:1456-1587`).
`victory-send` `copies in the card's memory: taken`
raw p95 0.453 / 0.401 / 0.676 / 0.441ms falls
to **0.237 / 0.233 / 0.292 / 0.226ms residual**;
source CPU dirty copies must precede commands/fences
(`host.rs:6281-6304`, `send_thread.rs:468-539`).
Both remain necessary on observed paths and no duplicate
bytes or GPU wait frame identity was shown. None
demonstrates a **semantically eliminable >=0.3ms p95
critical-path saving** across a qualified whole
60-second frame window; sums of overlapping worker
times, GPU fence timestamps and censored 20s flight
events were **not** misjoined to QPC or scanout.

The final new-gates/build reconciliation for 1206k
follows below. **All five goals remain independently
open** pending runtime evidence; in particular, native
QPC p95 is still **34.4ms baseline**, displayed-frame
p95/p99 are **UNMEASURED**, and human night task
`ur_1v07u9r1k9ul` remains OPEN with no causal
nighttime `frame.bin` provided.

**New 1206k integration gates (not a replay of 1206j):**
with the texture-only source patch, the actual
`cargo test -p victory-gpu --locked --lib prelude_upload_tests
-- --test-threads=1` ran **4 PASS / EXIT0**, including
the two new error/retry regressions.
`cargo test --workspace --locked -- --test-threads=1`
then passed **EXIT0**, including workspace doc-tests;
`cargo clippy --workspace --all-targets --locked -- -D warnings`
passed **EXIT0**, with no new Clippy error. Both gates ran after
checking an exclusive runner and no capture locks. Raw logs:
`D:/VIctory-data/issues/native60-texture-retry-20261206k/
texture-tests-new.log`, `rust-workspace-new.log` and
`clippy-strict-new.log`.

**Isolated 1206k diagnostic, interrupted first attempt preserved:**
after a fresh exclusive-runner and WPR/locks check, the first
`cargo build --locked --profile diag -p victory --features
diagnostics --target-dir
D:/VIctory-data/tgt-native60-texture-retry-1206k`
was interrupted when the controlling connector session became
unavailable. No compiler was still active, the log contained
only the compilation of `victory-gpu` and `victory-hle`,
and neither new EXE nor PDB existed. This incomplete attempt
is **not reported as PASS**; its original log
`build-diag-new.log` remains preserved. After confirming
all relevant runner processes had exited, WPR was not
recording and all three capture/index/night locks were
absent, the same new isolated target was resumed **without
clean/reset** in a separate `build-diag-resumed.log`.
The second command completed `diag` optimized/debuginfo
with **EXIT0** (5m25s); `victory.exe --version` printed
`victory 0.1.0`, **EXIT0**, and the successful build log
contained **zero compiler warning/error lines**.

| Only new 1206k output | Bytes | SHA-256 |
|---|---:|---|
| `D:/VIctory-data/tgt-native60-texture-retry-1206k/diag/victory.exe` | 29,285,376 | `A49460B55256F14986AD2670089FB448BDA0A8E17ED33D4DD9ACA1CABABD86EA` |
| `D:/VIctory-data/tgt-native60-texture-retry-1206k/diag/victory.pdb` | 89,182,208 | `FB1DC834B2AF8F561D3C07C94EC0915E6F043F95AF8658694106F2517669F7AE` |

The player release, external PGO and previous 1206f/g/h/i/j
diagnostic EXEs still existed at their protected paths and
were **not** build targets, installed over or rehashed.
`verify-diag-new.log` records the exact new SHA-256 and
the protected-file existence check; no game was initialized.
There were no new *runtime* WARN/ERROR observations in
this offline-only run, and the compiler's lack of warnings
does not establish that any visual/crash/FPS defect is fixed.

**Five objectives after 1206k remain separate:**
(1) night black skin **OPEN**, user-operated
`ur_1v07u9r1k9ul` still needed to supply a defect-visible
causal frame; (2) square/block fog **OPEN**, no verified bad
pixel producer/shader path; (3) Streamline FG and
`DXGI_ERROR_DEVICE_REMOVED (0x887A0005)` **OPEN**,
without causal DRED/device-loss command evidence; (4)
native sustained 60 FPS Series X, 2560x1440, DLSS
Performance preset `m`, LOD1, both FG OFF and full
lighting/quality **NOT DEMONSTRATED**, last qualified
QPC p95 remains **34.4ms** without any new matched
60-second A/B; (5) physically displayed frames p95/p99
**UNMEASURED**, no independent continuous same-PID,
preset, focus and display/scanout coverage for a whole
60-second interval. The new upload-retry fix is an offline
correctness improvement, **not** a proven native-frame
latency/visual/crash repair.

**Final 1206k gates and shared Git reconciliation:** after this
report and the texture source fix,
`cargo xtask policy` returned **597 files OK / EXIT0**,
and `git diff --check` returned **EXIT0** with only the
pre-existing LF-to-CRLF advisory for
`scripts/capture/presentmon-window.ps1`; the new
report section had no trailing whitespace and ended in
a newline. Final inspected local branch/HEAD is still
`main` at
`07a242287c50c754392cfab1c42aad95df217705`,
with **54 modified tracked and 28 untracked** entries
retained (82 total, no staged files). The only new
tracked source change of 1206k is
`crates/victory-gpu/src/texture.rs`; previous dirty
source/document/script files and the shared
`worktrees/` entry were not reset, moved or discarded.
The isolated diagnostic 1206k and all protected older
EXE/PDB/release/PGO paths remained present.
Relevant game/build/ETW processes had all exited,
WPR reported **not recording**, and the three
capture/index/night active locks were absent.

**Material remote-reference change (read-only,
not resolved here):** during the final check,
`origin/main` was no longer at the common ancestor:
Git reported **`main...origin/main [ahead 7, behind 1]`**.
The new remote-tracking commit was
`806a9bc0af21dc17f659cd40b07ff080b2f5a032`
(`Launcher: opção de motor Larp (instalar, escolher versão,
atualizar) (#2)`), touching `AJUDA.md`, `HELP.md`,
`README.md`, `scripts/larp.ps1`, `scripts/panel.ps1`
and `scripts/test-larp.ps1`, not the newly edited
`texture.rs`. This was discovered by read-only
`git log HEAD...origin/main` and `git diff-tree`;
**no merge, rebase, pull, push, commit, fetch or
reset** was performed to incorporate/discard remote
or local work. The report preserves the branch
divergence for a later explicitly authorized Git
integration. No claim about remote live deployment
was inferred. The user-operated night capture remains
OPEN, and all five runtime performance/visual/crash
goals remain unresolved.
