# CPU bookkeeping in refresh and landing, 2026-12-14

Two independent A/B candidates, off by default. Neither changes which bytes
move, which copy owns them, when they move, or what the GPU renders.

- `VICTORY_REFRESH_MASK_RUNS=1`: one interval per contiguous run of 4 KiB
  bits in a 64 KiB write-watch page instead of one interval per bit. Dense
  alternating masks use the fixed walk. The all-full early exit is unchanged.
- `VICTORY_LAND_COMPACT_ORDER=1`: sort each same-copy block in the index
  buffer already allocated for the plan. Count overlapping bytes locally and
  add their sum to the same counter at the end of the plan. The per-block
  order of mixed copies and the surviving input index on address ties stay
  the same. No changes to GPU fetches or fence decisions.

## Offline checks

The mask test checks all 65,536 masks against the previous walk, including
complementary masks, adjacent full pages, partial edges, and first-copy
ranges. The landing test checks exact output tuples against the old planner,
including equal starts, overlaps, adjacency, gaps and mixed copies.

Microbenchmarks directly called the production planning helpers in an
optimized Rust build on Linux x86-64-v3, AMD EPYC 9V74. Each pair alternated
old-first/new-first (13 samples of 200 calls per version). Median duration
per call, in microseconds:

| Synthetic input | Old | Candidate |
|---|---:|---:|
| 4,096 refresh pages, 95% full masks | 86.60 | 8.91 |
| 4,096 refresh pages, one or two dirty bits per page | 69.94 | 33.63 |
| 4,096 refresh pages, all full / alternating bits | 1.13 / 75.90 | 1.13 / 75.72 |
| 3,072 landing pieces, shuffled same-copy blocks | 77.98 | 66.17 |
| 3,072 landing pieces, mixed-copy blocks | 71.23 | 64.32 |
| 3,072 landing pieces, blocks already in order | 25.97 | 16.91 |
| 3,072 landing pieces, one per block | 56.13 | 56.24 |

These are planner timings, not frame-time or memory savings. For runtime
qualification, compare each flag independently against both off, then both
on, with the same native workload, frame generation off and unchanged
visual settings. Check the refresh and landing phase costs and native
p50/p95/p99, intervals above 50 ms, memory and image. Do not promote either
default based only on these synthetic samples.
