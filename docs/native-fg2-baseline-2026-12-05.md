# Exact-preset FG2 measurement

## Exact launcher FG2 baseline, 5/12 (authorized game capture, no code A/B)

`seriesx-exact-preset-input-1205-1205-2103` measured the **actual selected panel**:
Series X, 1440p, DLSS Performance preset E, LOD 0.75, FG 2x, Reflex off,
60 Hz frame-interval request. A preceding attempt was deliberately stopped
before measurement because its scripted input failed to advance the start
screen; neither that attempt nor earlier LOD1/Reflex Boost runs is a baseline
for this preset. The valid run used quick profile (capture binary recorded
in its private receipt), 110 s world window, 3,565 real-QPC base frames.

Native base-frame intervals: **p50 29.5, p95 38.2, p99 45.9, p99.9 58.6,
max 73.8 ms**; 127/3,565 above 40 ms, 775/3,565 (21.7 %) above
33.33 ms, no completed frame above 100 ms in the window, no freeze or crash.
Sampled SDK counts: 3,414 base presents -> 6,828 SDK-reported FG frames,
**not confirmed actual display changes**. The output p99 and stutter-free
60 Hz goal remain **unverified**: PresentMon 2.6 trace initialization returned
access denied without elevation, and neither SDK counts nor the game's frame
meter are screen-scanout timestamps. Do not infer 60 displayed FPS from 2x.

The capture's nvidia-smi samples averaged SM 91.8 % (utilization, **not GPU
busy ms/frame**). Frame-window system page-ins averaged 960/s, max 5,240/s,
available RAM minimum 3,604 MiB. End snapshot: process WS 18.85 GiB,
private 13.59 GiB, private commit 25.83 GiB, dedicated VRAM 8.27 GiB,
shared GPU mapping 4.11 GiB; these values **are not additive**. No per-frame
causality from system page-ins follows from their alignment at 1 Hz.

One bounded offline parse of the flight saw GPU stamp categories per sampled
frame: title 22.613 ms, compute 3.974, own 0.101, sends 5.760. Compute ran on
the **direct** queue (`VICTORY_ASYNC_COMPUTE=0`), so it must not be dropped as
if overlapping asynchronously; category sum 32.447 ms is a **sampled GPU
accounting model**, not a per-frame QPC duration or displayed-p99. Prior
ASYNC_COMPUTE live A/B regressed, so it was not enabled. The flight's six list
workers accumulated 34.677 s of translation CPU across 229 observed Present
spans, **parallel inclusive work**, not serial latency. Submission stages
also nest: joined steps and refresh/asking totals must not be summed as
independent frame costs. The one `E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW` needs
descriptor/epoch evidence before attributing a missing view or changing the
null fallback; the one Streamline present-lock warning does not prove a
recurrent FG stutter cause.

Follow-up scopes examined `thin.rs`, `State::tables`, enhanced GPU barriers,
empty pool trims and shadow refresh. No new switch cleared the quantitative
and correctness gates: `VICTORY_LIST_STAGED` already failed a 67-pair live
A/B despite a large synthetic benefit; dynamic aliasing blocks broader UAV
barrier removal; under pressure all empty pool spare capacity is bounded by
464 MiB before counting what is truly free/committed, and aggressive trims
already caused pauses. `VICTORY_POOL_READY_SCAN` stays **off** in the launcher.
No new GPU/CPU performance win, released RAM, or displayed p99 can be claimed
from this run. A meaningful next gate is an elevated, focused DXGI/ETW
capture with GPU queue stamps and frame-aligned CPU waits; first establish
whether the p99 tails are GPU work or queue starvation before changing fences
or launching another rejected experiment.

## Gameplay-gated capture follow-up (5/12, no speed A/B)

`seriesx-focused-display-1205-1205-2117` entered the world, but the
pre-window guard at +242 s incorrectly demanded a 10% FPS stability band
during continuous camera movement. Its high draw count showed gameplay; no
measurement was recorded, and the run must not be included in p99 comparisons.
The second guard was corrected to require **recent consecutive world draws**
without demanding a stable FPS; menu checks and the initial load-settling
gate remain strict. Synthetic tests check 27-34 FPS camera spins and a return
to the 13-draw menu.

`seriesx-focused-final-1205-1205-2122` then completed a 100 s gameplay
window on the same saved panel and quick binary. The run's `focus-status.txt`
verified its PID was foreground at the **start** only; continuous focus was
not established. QPC native-base results over 3,129 frames: **p50 30.8 ms,
p95 39.8 ms, p99 50.2 ms, p99.9 62.1 ms, max 69.0 ms**; 150/3,129
above 40 ms, 788/3,129 (25.2%) above 33.33 ms, no crashes or freezes.
2,983 sampled base presents produced 5,966 SDK-reported FG frames, still
**not screen display intervals**. Median draws/frame in the window: 8,292.
NVIDIA dmon SM averaged 94.8% (not GPU busy per frame). System paging
averaged 1,632 pages input/s, up to 6,544; minimum available memory 3,897 MiB.
Post-window snapshot: private commit 26.07 GiB, WS 18.45 GiB, VRAM 8.33 GiB
and GPU-shared 3.81 GiB, which must not be added together.

This is **not a controlled performance A/B** against the previous 45.9 ms
p99: the scene/time span and instrumentation differed, and no runtime
performance patch was enabled. `TIMING=lite` on a release-profile executable
did not yield per-command GPU timings. The explicit elevated PresentMon
helper was prepared but no admin approval or CSV was recorded during this
window, so **actual displayed p99 remains unknown**. One `Streamline`
present-lock warning is not evidence of a recurring frame pacing cause.
No speculative shader, copy or fence change was made; identical-image,
per-queue GPU timing and an elevated focused display trace remain necessary
to identify a safe material cut rather than re-running rejected alternatives.
