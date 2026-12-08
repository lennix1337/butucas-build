# LARP memory activation and native frame validation

### Activation review (2026-12-07)

The owner requested enabling all four pending switches in the shared launcher
defaults (each retains a code-default OFF and explicit `=0` override):
`HEAP_KEEP_SPARSE`, `KEPT_MOVE`, `SEND_IDLE_TRIM`, `POOL_MAPPED_PRESSURE_ZERO`.
The earlier fixed-state and texture-read switches remain enabled. The startup
frame log now records all six process-inherited values for capture auditing.

Review corrections: the locked descriptor guard now clears the stale dynamic
ownership hint under its existing slot lock when taking its reference, and
an already-empty replacement repairs that hint. Concurrent pin replacement,
full occupancy, first page publication and partial-page bounds have additional
tests. Sparse pages are stable and can cost more than dense at full occupancy.
The read cap now uses transient full-size large reads and preserves the small
TLS cache; it bounds the requested geometric capacity and also clears any
oversized cache left by the old policy. Speculative pool growth rechecks the
current target and empty count after driver creation, dropping a never-used
block outside the lock when it is no longer needed. Idle send timestamps start
at insertion under the spare mutex; trimming explicitly requires pressure.
No GPU retirement order or quality settings were changed by this review.

Validation: GPU diagnostics 1,180 passed, 57 ignored; full locked workspace,
both strict Clippy modes, asset policy (609 files), and diff check passed.
The isolated PGO release built successfully using the existing raw profile;
some changed functions discarded mismatched profile counters. EXE SHA-256
`A2AD1156C3DD0A0509711C20AD139422FB7F56B51A1F961D8D9D2B8D0A860B90`.
The original player and both existing external PGO binaries were preserved.

One preflight attempt (`review-four-native99-1207-1207-1824`) stopped
before title entry because `DISPLAY_WIDE=0` is not a valid dimension.
The corrected invocation omitted that variable and reused the successful
shader preload. No gameplay sample from the failed invocation is used.
`review-four-native99-corrected-1207-1207-1826` accepted a 60-second world
window after the 240-second warmup (median 7,740 draws/frame). Process
settings confirmed Series X, native 1440p, DLSS Performance M, LOD 1,
both frame-generation paths and Reflex off, and all six recent switches
set to 1. DLSS was supported and successful in the recorded world samples.
QPC: 2,259 intervals, no batch fallback; p50 26.8, p95 38.3, p99 43.1,
p99.9 50.1, max 72.5 ms; 2,055 above 16.667 ms, 71 above 40 ms, three
above 50 ms, zero above 100 ms in the window. No crash/device loss or
world freeze; one 1,311 ms load freeze outside the window. Displayed
intervals and GPU busy per frame were not measured; focus was checked at
window entry, not continuously. The screenshot shows an outdoor scene
with rendered geometry and textures, not a complete fidelity test; the
draw-drop counter remains nonzero and nighttime faults are not certified.
Memory snapshot: WS 18.37, private WS 11.22, commit 24.26, dedicated GPU
7.76, shared GPU 3.71 GiB. System available RAM mean 901 MiB, minimum
406 MiB, pages input mean 2,201/s; average SM usage 94.9%, not per-frame
GPU busy. This is a pressure-confounded observation, not an A/B: the
previous native light run had Reflex on, different scene/build and p95
34.4/p99 38.8 ms. No performance improvement can be attributed to the
switches, and neither native p95 nor p99 meets 16.667 ms. All four remain
enabled in the launcher at the owner's request, with separate overrides.

### Follow-up: lossless view registry and bounded memory scratch (2026-12-07)

The owner requested enabling the existing snapshot-pressure and idle-mip caps
and adapting the LarpCity memory candidates at main `590f3e7`. The launcher
sets `VICTORY_SNAPSHOT_PRESSURE_CAP=1` (64 MiB idle snapshot capacity under
host pressure) and `VICTORY_MIPS_KEPT_CAP=1` (target-based idle mip ceiling,
no explicit MiB override). Existing retirement and active texture rules stay.

Adapted `0fcc421` and `e7cffed` as `VICTORY_VIEW_HASH_INDEX=1` and
`VICTORY_VIEW_SHAPE_COMPACT=1`, fixed at registry initialization. Hash
collisions compare canonical full keys; generations, resource ownership,
and ownerless FIFO remain unchanged. The compact shape holds seven raw
words, 21 byte dictionary codes and both flags in 52 bytes rather than 116.
Dictionary saturation stores a full shape at the same inline ID, not an
evictable ownerless entry. A full fallback record adds 116 bytes; the
combined compact shape and hash index have a substantial structural saving
only for nonwide entries. Actual process RAM and CPU cost require measurement.
Diagnostic memory reporting distinguishes vector capacity and estimated tree
node storage. No shader or resource layout change.

Adapted `fbe7875` to shadow range union (`VICTORY_JOIN_RANGES_IN_PLACE=1`),
keeping the old sort and exact merged intervals, reusing the consumed vector.
Adapted `f8685f5` as `VICTORY_MEMORY_FAULT_SCRATCH=1`, a lazy 32,760-byte
fault snapshot vector under the existing memory mutex, preserving volatile
read/clear, order and duplicate faults. All switches default off in code.

Not ported: `bf16568` requires reusable numbered copy objects absent from
our append-only memory directory; `ac496ca` lacks its object table here;
`92949ff` lacks its redundant source vector. `f432179` and `af1a69d` target
the fork's per-PSO blob writer, not our native segmented mapped D3D12 library;
`f9ca48b` is already integrated. `1cc17e1` compute scatter has a single fed
heap and separate producer timeline, not our multi-destination pieces and
captured map/copy/unmap fence chain. Direct port is unsafe; a single producer
with exact fallback ordering would need separate proof and GPU parity tests.
Existing COPY_BATCH had negligible measured benefit. No new GPU barriers,
shader changes or quality reductions were introduced.

Validation: GPU diagnostics 1,186 passed, 57 ignored; both strict Clippy
modes passed. Locked workspace code suites passed (GPU 1,087, shader 448,
HLE 254), with the initial policy test failing only because findings.md
exceeded its size limit. This document preserves the relocated history;
the isolated xtask rerun passed 8/8 and policy passed 611 files. Diff check
passed. PGO build used the existing profile with some mismatched counters
discarded, EXE SHA-256
`3A07CF46A08E2E807BC0EF247CBFB88DC8BA7BD416303BF9D34C5975F1DCD11A`.

Capture `larp-compact-native99-1207-1207-1851`: all twelve recent switches
confirmed in process log; same native core preset as the preceding run,
60-second window after 240 s, 7,178 median draws/frame. 2,272 QPC intervals,
no batch fallback: p50 25.6, p95 36.3, p99 46.0, p99.9 55.3, max 58.1 ms.
2,220 above 16.667 ms, 43 above 40 ms, nine above 50 ms, none above 100 ms.
No crash, device loss or freeze in the run. The screenshot shows the world
and character rendered; nonzero dropped draws, no pixel equivalence or
nighttime certification. Focus checked at entry only, displayed p99 and
per-frame GPU busy unmeasured. Median consecutive interval difference
4.4 ms (previous 7.1), p95 15.5 ms (previous 22.0).
Post-window WS 18.63, private WS 12.86, commit 24.46, dedicated GPU 7.43,
shared GPU 3.87 GiB. Available system RAM mean 786 MiB/min 428 MiB,
pages input mean 2,577/s; SM utilization mean 94.2% (not GPU busy time).
Relative to the preceding observation, p50 improved 4.5%, p95 5.2%, p99
worsened 6.7%; private WS increased 1.65 GiB, dedicated GPU decreased
0.33 GiB. Different scene workload and pressure confound the comparison;
not an A/B and no demonstrated net RAM or p99 gain. The diagnostic-only
registry occupancy meter was not active in this release run. Native 60
remains unmet. Switches retain individual overrides; no player binary
replacement or push.
