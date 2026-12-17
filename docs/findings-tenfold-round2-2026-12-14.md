# Tenfold follow-up, round 2 (2026-12-14)

The goal remains native p95 <= 16.667 ms and no world interval above 50 ms, with Series X fidelity and frame generation off. This round changes the source, not the installed player. There is no new matched gameplay result.

## Candidates

| Switch / change | Exact work removed or invariant strengthened | Evidence and limits |
|---|---|---|
| `VICTORY_DIRECT_READY_SLOTS=1` | Replace the per-entry readiness map with bounded two-way receipts keyed by host heap incarnation, slot, producer record, kind/depth and readiness stamp. O(1) invalidation; skip staging for already-ready prefixes. | Previous census: about 138k memo hits/frame, not 138k newly avoided operations; 29.6k mirrors remain. Collisions fall back to normal resolution. |
| `VICTORY_REFRESH_WORD_RUNS=1` | Exact aligned AVX2 word scanning of refresh ranges, legacy fallback for edges; stack range for a whole send. | Prior log: 16,816 deferred refresh steps/frame and 2.25 ms front refresh; actual eligible work and gain unknown. |
| `VICTORY_UNDER_MASKSTORE_SKIP=1` | Omit only zero-mask stores in the existing fused under-flight scanner. | Prior log: 101 under-flight pages and 20,174 changed runs/frame; 0.66 MB changed. Up to 6.31 MiB page input and 206,848 vector positions/frame; actual empty masks unknown. |
| `VICTORY_INDIRECT_BATCH_REUSE_SCRATCH=1` | Reuse one list-private 64 KiB argument backing across eight slots, with existing transitions and held-call flush. | One resource and final transition avoided per additional eight batches in a list; extra wrap serialization can regress GPU time. Allocation count is not resident VRAM. |
| `VICTORY_INDIRECT_BATCH_SKIP_EMPTY_GROUPS=1` | Uniform return for groups beyond the finalized table count, before initialization and group barriers. | Does not remove dispatches or title executions. Previous 239 clamp passes/frame imply at most 717 empty groups if all passes are batched; actual occupancy unmeasured. |
| `VICTORY_RT_LIVE_UPLOAD_REUSE=1` | Reuse the pair of immutable BLAS table uploads within a batch for exactly the same `Arc<Live>`. | Per hit: two scratch allocations and the table/offset upload bytes; no mutable instance translation omitted. |
| `VICTORY_MIP_READER_FINISHED_UPLOAD=1` | After the upload fence, a reader may use an existing, complete, immutable upload rather than GPU readback. | Only when the holder still exists, flags permit no UAV/RT/depth writes, and no resource object was ever admitted. No new retention. Prior log had a slow mip readback submission during a paging/list-translation hitch; causality and hit rate remain unknown. |
| Exact compute PSO startup indexing | Scan binary title keys once for all selected compute keys, retaining unique-match and full identity checks. | 112,587 book records, 3 selected keys in the prior capture: 337,761 vs 112,587 record visits by the model. Startup only, not frame time. |
| RT publication/lifetime | Retain TLAS leases in bindings; verify continuous backing incarnation and monotonic deferred publication; retire only the exact publication; retain copy dependencies and publish copied TLAS. | Correctness work; TLAS relocation still disabled. |
| Invalid indirect batch preflight | Reject invalid first record before opening a clamp; validate source before advancing scratch state. | Correctness and avoided empty work only for that rejected path. |

All seven new performance switches default off. The existing lifetime and validity checks remain; no title quality knob, resolution, synchronization fence, or title rendering work is removed speculatively. Indirect diagnostics now distinguish finalized table work, actual backing allocations and candidate empty groups. The mip reader counts avoided readbacks and extents. Neither counter alone proves a GPU-completed frame-time win.

## Qualification

Local validation: `cargo test -p victory-gpu --lib --locked` finished with 1,578 passed, 0 failed, 61 ignored. The focused `host_list_batches` test also passed in a fresh process with both scratch reuse and empty-group switches enabled. The WARP empty-group comparison and exact AVX2 run/byte comparisons passed in the full suite. These are functional tests, not title throughput measurements.

Clippy passed in both normal and diagnostics configurations with `-D warnings`; asset policy passed (905 files), and `git diff --check` is clean.

Compare independent warm controls, then individual switches and a combined candidate with the same build, save, Series X configuration, and FG off. Confirm completed work, image/RT correctness, frame intervals, private commit and local/nonlocal GPU use. The previous archived marks-check control lost foreground before verified world entry; do not treat it as a qualified A/B or infer a new FPS number from these candidates. No live capture is made in this round.
