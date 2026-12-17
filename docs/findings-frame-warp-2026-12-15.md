# Native Frame Warp: qualification and admission (2026-12-15)

## Independent hardware results

RTX 4070 SUPER, driver 621.24, DXGI LUID 00000000:0000f787.
Locally acquired from Steam, NVIDIA Authenticode valid, runtime 310.7.0.0,
931,952 bytes, SHA-256
`4CD075C1602458F731480DB39C8C84965FB15C36E77C5ECC3304A6C199A893D2`.
NGX's own log confirmed this exact local runtime was selected, not an OTA
replacement. The proprietary DLL and synthetic test binaries are outside
the repository; no redistribution or public release is implied.

The independent native D3D12 probe used an actual direct queue and debug
layer, an exact completion fence before each readback and retirement, and
distinct UAV output initialized to a sentinel. NGX feature requirements
reported support bits zero, and feature 15 creation succeeded.

| Synthetic test | Result |
|---|---|
| 1280x720 RGBA8 and R32F depth, ordinary Z | 3/3 evaluations; passthrough and identity zero RGB mismatches; rotation 858,763/921,600 RGB changed; no sentinel or debug errors |
| 2560x1440 RGBA8, full R32F vs 1280x720 R32F and R32G8X24_TYPELESS depth, reversed Z | 5/5 evaluations; constant depth, small yaw; both smaller inputs bit-identical RGB to full reference (3,686,400 pixels); no sentinel or debug errors |
| 128-byte matrix buffer, identity when recorded, actual transform written before queue execution | 6/6 evaluations including preceding format checks; pointer and late-buffer each 14,400/14,400 central analytic samples match within one source texel; 3,619,425/3,686,400 RGB changed; no sentinel or debug errors |

External receipts: `issues/reflex2-native-probe/runtime-logs-first`,
`qualify-formats/result.log`, `qualify-formats/result-late.log` and matching
NGX logs. The typeless depth was initialized via D32_FLOAT_S8X24_UINT DSV
clear (both planes), not a packed CPU upload. Actual depth subrect sizes
were passed to NGX; no conversion needed for this synthetic case.

The analytic reference is a small pure yaw on constant depth in the
central half of the picture. It does not test scene disocclusion,
translation parallax, object motion, jitter, alpha/UI, every format, HDR,
native-frame latency or generated presents. No FPS or memory gain claimed.

## Integration contract

See [camera receipts](render/frame-warp-camera-receipts.md) and
[present](render/09-present-indirect-rt.md). The community wrapper's
documented contract is independently verified above. Its GPU-buffer path
uses 128 bytes: inverse(target view * projection) * rendered view *
projection and its inverse, row vectors. An upload may change after
recording but before actual execution; the memory must remain immutable
while GPU reads it. This probe does not validate a cross-queue late-latch
wait. Never wait for a camera producer that depends on the same queue.

The native NGX backend shares the existing one-time init, pins a validated
explicit local runtime, verifies feature requirements and module identity,
and retains feature, matrices and resources until a physical completion
or proven discard. It is not a Reflex latency implementation by itself.
No production warped Present until exact color/depth/camera,
UI, queue and frame identity receipts are available. The title's Series X
scene already includes an interface composite; extracting UI by subtracting
the HUDless image is not generally invertible. Do not lower the console
profile or warp final blended UI to make the feature appear functional.

The in-crate diagnostics smoke test also passed on the same physical GPU
with the existing VIctory ProjectID. Initial NGX discovery refused the
extended-length DOS path spelling; normalizing the SDK search directory
while retaining canonical file pinning and provenance fixed that failure.
NGX's secure-load receipt selected the qualified 310.7.0 local DLL. Three
720p evaluations (identity, yaw, identity again) produced zero RGB
mismatches on both identity images, 858,711 changed pixels of 921,600 for
yaw, and zero untouched sentinel pixels. No device removal or D3D12 debug
errors were observed in that test. External log: `rust-smoke-retry.log` in
the probe directory. This validates the actual Rust backend, not the title
presentation route or Reflex latency scheduling.

The later Rust session tests passed on the same adapter: 720p identity,
yaw, identity again (zero identity mismatches, 858,711 changed RGB pixels,
zero sentinel pixels), and the 1440p/720p reversed-Z D32S8 late-matrix
test (both rotated outputs match 14,400/14,400 central analytic samples,
zero sentinel pixels). These exercise the session's actual NGX evaluations
and fence retirement, including a pre-submit late matrix write. External
logs: `rust-session-smoke.log`, `rust-session-late-matrix.log`.
The focused GPU suite passed 92 tests, with one separate test ignored.

The diagnostic application route now admits the pinned native runtime
without Streamline, and observes native SR camera/origin submission joins
and the recorded interface pipeline with V2 workload receipts. The native
launcher exposes a default-off qualification mode using the ordinary Jogar
button and a capability-checked diagnostic executable. It does not enable
warped gameplay. Submission identity alone cannot establish final scene
color/depth lineage, camera continuity or correct interface replay. No
native Reflex sleep/marker integration or combined FG path is certified.

An isolated diagnostic game run subsequently admitted the pinned native NGX
runtime with Series X, 1440p output, 720p scene, RT on and FG off. It used
copies of the save/storage and cache. The process exited at 93 seconds with
device removal (0x887a0006); no warped Present was attempted. The log has
189 camera publications and matching SR recording rows, 2,861 host-present
inputs and 2,861 refusals of the N+1 pair (zero successes). The exact UI
candidate/recording probe produced no rows. The V2 sidecar is 16,230,884
bytes. Only two consecutive world draw-count samples preceded the crash;
the gameplay measurement gate was not met. At removal the card reported
7,642/11,229 MB local memory, 2,950 MB shared, 2.1 GiB free RAM and 50,269
process hard faults. Neither the faulting GPU command nor causality with
the new diagnostic path is established. FG is not necessary for this
failure to occur. No latency, performance or stability promotion follows.
External capture: `game-qualification-1215` under the probe directory.

## Round 2: native Reflex confirmed by the driver in the game

The official NVAPI R620 SDK (pinned NVIDIA/nvapi revision
`51e5aae4bc40c3ccd3fb7d4dfd94256e7bfc496e`) is an optional local build
dependency. Native NGX qualification can opt into `VICTORY_NATIVE_REFLEX=on`.
Sleep is gated on the certified input caller and a unique title serial;
no full marker chain is synthesized. The isolated device smoke returned
successful SetSleepMode and Sleep (264 us), but low_latency=false, so its
activation assertion failed. The actual warm game capture supersedes that
device-only observation: low_latency=true and game_sleep=true from the
300-sleep sample onwards. The last periodic status recorded 1,200 sleeps,
1,199 exact inputs, zero actual markers, max sleep 30,251 us. At title
present 6,300, 1,164 exact input joins had been recorded. These are not
physical presentation latency or complete Reflex 2 certification.

Three RT ordering defects were corrected: packed geometry decode after
UAV writes, mixed BLAS/TLAS batches with potential read/write dependence,
and overlapping position-copy UAV writes. No CPU wait or quality reduction
was added. Forty focused CPU tests and the integrated diagnostic check
passed. The diagnostic executable SHA-256 was
`3527e2c3da496f8c6931a39b6f2f1a6673e60c12b5bf84a2fd27956a951bfe39`.
The original installed release, diagnostic executable and launcher remain
unchanged. A default-off `VICTORY_UNDER_DIRTY_MOVE=1` candidate reuses an
owned dirty-range vector when the destination ledger is empty, preserving
the same ordered overlap folding. A standalone 74,108-range benchmark
reported medians 224.1 vs 55.1 us and p95 287.1 vs 66.4 us; this is not
an in-game FPS improvement or an A/B promotion.

The first cold diagnostic capture ended at 151 s without verified world
gameplay. D3D12 readiness took about 125 s. The second, using the same
binary and already-read isolated cache, reached D3D12 readiness in about
0.15 s and completed its world measurement window without device removal.
The cause of the cold delay is not isolated. Both runs used copies of the
save and cache, RT on, Series X, 1440p output, DLSS Performance, LOD 1 and
FG off. The warm report has a 10 s world window, two sampled FPS lines
(median 28.8 FPS), and no per-frame time series: the diagnostics build
does not emit the release-only frame-times batches. The whole-world
p95 and count of intervals above 50 ms are therefore not certified.
An earlier perf-drop report has worst-window p95 70.4 ms and max 262.7 ms,
including a 250 ms pipeline wait. The warm measurement window reported
16.8 ms/frame submission preparation, 9.4 ms/frame relay landing,
17.6 MB/frame uploaded and 18.7 MB/frame fetched. Memory availability
averaged 2,073 MB and pages input/sec averaged 2,757.5. These overlapping
costs must not be added as though serialized. No stability or speed claim
extends beyond this instrumented capture; full visual fidelity was not
certified by the settings alone.

The camera gate now permits an independently admitted N+1 CPU observation
without requiring its future physical GPU execution. In the warm capture
it still refused every observed pair: 5,137 missing rendered observations,
1,243 next observations unavailable, 48 rendered physical unavailable,
3 next title admission unavailable, 1 discontinuous dispatch. The latest
observation at host present N generally remained N, so the next postFX
dispatch is too late for this schedule. A separately certified earlier
camera producer and continuity proof are required; inventing a pose or
delaying presentation is not an acceptable fix. No warped Present ran.

Independent UI discovery produced 256 world title-present rows with two
planes and 2,600 world present-plane writer rows. The recurring observed
fullscreen triangle writes the base plane; overlay writer candidates also
exist. This resolves the old zero-observation diagnostic issue, not the
final scene color/depth lineage or correct overlay preservation. V2 receipt
admission reached its cap; the retained proof is not exhaustive. Do not
promote these candidates as the actual HUD composite.

External captures under the probe directory:
`round2-validation/captures/warp-reflex-rt-r2-1215-0105` and
`round2-validation/captures/warp-reflex-rt-r2-warm-1215-0108`.

NVIDIA's December 9, 2026 launch announcement says DLSS Frame Generation
is not currently compatible, recommends above 70 native FPS and uncapped
rendering, and says public SDK release is forthcoming. Community
experiments are not certification of DLSS-G physical present ownership.
Keep existing FG operational independently and do not claim simultaneous
Frame Warp + FG from the native NGX probe.

Sources: [NVIDIA launch announcement](https://www.nvidia.com/en-us/geforce/news/reflex-2-frame-warp-available-now-in-the-finals/),
[NVIDIA Reflex SDK](https://developer.nvidia.com/performance-rendering-tools/reflex),
[Warp Lab](https://github.com/chasmlol/reflex2-warp-lab) (MIT),
[community FG experiment](https://github.com/chasmlol/reflex2-framewarp-reshade) (MIT).
