# Cumulative native-frame architecture trial (9–10 December 2026)

The current goal is Series X fidelity at base-frame p99 <= 16.667 ms,
without FG or a picture-quality reduction. The previous 39.8 ms native
p99 with POOL_CHECK off is a historical reference, not a matched control
for every subsequent capture. See [the architecture record](architecture-overhaul-2026-12-09.md)
for the individual investigations, negative results and exact custody rules.

The four-switch memory arm (allocator affinity, unlocked shadow drop,
unique mip retirement, lazy registry index) measured A/B/A2/B2 p50
27.3/26.7/27.2/26.9 ms, p95 38.4/35.4/36.3/36.4 ms and p99
50.0/38.6/49.7/51.1 ms. Both median improvements are small; the tail
improvement did not replicate. The index omitted roughly 15.6–15.9k
registry lookups per frame, not physical faults. The two measured mip
retirement intervals reduced COM reference totals from 1698 to 498 and
1798 to 415. No physical RAM or VRAM reclaim is inferred from these counters.

The next candidate prioritizes verified submitted translations by age,
parks terminal CLOSE only while its exact heap pass is running, and
reuses bounded journal answers (adapted from upstream #5646). Copyback
footprint and bounds checks (#5681) are a separate correctness change.
Recording ownership, descriptor verification, close/summary order and
fence retirement remain intact. The actual three-thread D3D12 recording
fixture completed eight rounds with exact 64 KiB readback after each fence.
This is not a live visual equivalence test.

The PGO candidate ran Series X, 1440p output, 720p XeSS SR input, LOD 1,
POOL_CHECK=0 and FG fully off. Each admitted window lasted 30 seconds;
capture attempts were capped at 200 seconds. The same candidate binary
and save seed were used for the following three-switch trial:

| Run | Base intervals | p50 ms | p95 ms | p99 ms | p99.9 ms | QPC FPS | Median draws |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| A | 1035 | 28.1 | 40.7 | 58.9 | 66.8 | 34.52 | 8544 |
| B | 1084 | 27.3 | 36.5 | 46.1 | 55.3 | 36.12 | 8206.5 |
| A2 | 1025 | 28.1 | 44.5 | 57.2 | 66.0 | 34.14 | 7943 |

B improved observed p99 by 12.8 ms versus A, but draw counts and paging
also differed. A/B private commit medians were 23.55/23.29 GiB and local
VRAM usage 7.92/7.83 GiB. These are observations, not causal per-switch
savings. The first B2 attempt lost foreground focus. A retry ended at
102 seconds before its world measurement with a deliberate title watchdog
null store, a signature also present in older builds. Neither supplies a
valid B2. All admitted windows report FG off; independently observed
camera rotation after an input acknowledgement does not prove causality.
Dropped work still prevents a full-fidelity receipt.

**Cumulative player trial defaults:** `VICTORY_ALLOCATOR_THREAD_AFFINITY`,
`VICTORY_SHADOW_DROP_UNLOCKED`, `VICTORY_MIPS_RETIRE_UNIQUE`,
`VICTORY_LAZY_FAULT_INDEX`, `VICTORY_THIN_SUBMITTED_FIRST`,
`VICTORY_THIN_PARK_CLOSE`, and `VICTORY_WATCH_SCAN_REUSE` are now requested
as `1` by the shared player configuration. This follows the owner's
decision to accumulate even small measured improvements rather than
require each candidate to deliver a large p99 reduction alone. Set any
one to `0` to restore its previous route. Raw-run defaults remain off;
the combined seven-switch configuration has not been measured yet.
The last installed player is preserved, and no public release was made.

Fidelity work: the exact ordinary CPU copy witness joins actual committed
buffer incarnations and the observed qword to the guest BVH semantic
chain; it does not prove a GPU producer, last writer or native compact
execution. Native BVH stays disabled. Decal relocation and water restores
remain incomplete; diagnostics and private replay are not restoration.

Validation before the player-default change: locked workspace tests passed
(GPU 1381, shader 508, HLE 284, policy 8 passing tests), strict Clippy and
the actual recording and ordinary-copy fixtures passed. One earlier placed
texture claim test was intermittent and passed five isolated retries and
the later workspace run; its cause is unconfirmed. The uninstrumented
all-feature test link failed on the PGO runtime symbol, not a passed gate.
Separate instrumented train and PGO-use builds succeeded. The subsequent
player-default test verified that all seven switches are on and that each
individual zero override leaves the other six on. No full-fidelity or
60 FPS p99 result is claimed.
