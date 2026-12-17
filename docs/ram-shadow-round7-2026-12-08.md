# RAM, texture reserve and shadow translation follow-up (2026-12-08)

The warmed release capture after round 6 completed 2,151 base intervals in
60 s: p50 26.7 ms, p95 40.5 ms, p99 53.5 ms, max 139.9 ms, throughput
35.85 base intervals/s. No crash or device removal. The native switches
were Series X, 1440p, DLSS Performance m, LOD 1.0, both FG paths and Reflex
off. The report's string comparison rejects `1.0` against `1`; this is not
a numeric LOD difference. This is not display timing or full image fidelity
certification: draws were dropped. The initial unpreloaded run ended in a
null-write exception at the known watchdog site; the cause of its lack of
progress is unproven. The warmed run's 448 s preload was not gameplay.
The capture audit now accepts the exact decimal spellings of one (1, 1.0,
1.00), but not approximate or invalid values; five preset tests passed.

The end memory sample was 23.0 GiB private commit, 12.1 GiB working set,
7.5 GiB local GPU and 2.2 GiB nonlocal. A periodic sample contained 768 MiB
of fully empty texture blocks, 128 MiB mapped blocks, 128 MiB card blocks
and 96 MiB BAR blocks. They are capacities, not additive with OS or DXGI
usage, and the old audit does not distinguish virgin from previously used
blocks. The mapped pipeline library is about 8.85 GiB of file, not another
8.85 GiB of private commit. Do not unmap a live D3D12 library or remove the
title's kept-freed protection to make a memory number smaller.

## Implemented changes

- `VICTORY_TEXTURE_VIRGIN_LEAN=1` is opt-in on hosts with at most 32 GiB.
  The default 12-block ahead target becomes four, without changing resource
  sizes, alignment, fences or reuse. The sweep can detach up to four
  never-cut blocks older than 30 s per pass, only above that same target.
  Previously used blocks and resting pieces keep the existing policy.
  Driver references detached by this new path drop outside the pool lock.
  `texture_virgin_bytes` is a separate capacity counter in the RAM audit.
  Maximum difference in default speculative capacity is 512 MiB; neither
  this population nor latency of cold creation is established in gameplay.
  A local allocator test preserves used and recent blocks, and the actual
  device test releases two never-cut 64 MiB heaps: DXGI local usage
  215,658,496 -> 81,440,768 bytes (128 MiB), with the remaining heap usable.
- XMA and Opus decoder slots now own boxed decoders only while active.
  Inactive XMA slots no longer embed the decoder's sample/history arrays;
  inactive Opus slots are pointer-sized. Audio command order and decoding
  are unchanged. The two targeted footprint/lifecycle tests passed. No
  process-level RAM saving has been measured for these changes.
- The existing `VICTORY_WAVE_RECOVER=1` route (launcher enabled) now
  removes an unreachable far-jump arm before rebuilding links/SSA, but
  only when it has exactly one predecessor. An ordered four-instruction
  jump is required; terminal barriers or other SOPP side effects are not
  mistaken for a return. Synthetic tests cover both stripped forms, shared
  predecessors, terminal barriers and recovery off. No global widening,
  loop-guard relaxation, or approximate half-wave route was enabled.

## Upstream shadow review

| PR | Disposition |
| --- | --- |
| #432, #2431, #3121 | Narrow far-jump/SSA correction above. Existing scalar parking and phi fixes were already present. The LARP gone-state lowering and per-program paired routes are not equivalent to the local translator. The upstream loop-guard relaxation was reverted after a hang. |
| #710, #1957 | Race and format fixes to an upstream replacement. The local translated producer and actual host view must be proven before altering the store/atomic or type. |
| #1293, #1860 | Integer-only consumers are not proof of an integer descriptor (float-bit reinterpretation is legal). No broad format heuristic or forced classifier UINT views. |
| #3096, #3854, #2840 | Coordinated atlas writer, history and lighting reader contract; not a standalone encode fix. Local replacement path differs. No quality-setting workaround. |
| #3958 | DXC HLSL replacement ballot moved into divergent branches; local direct DXIL translation is different. No corresponding replacement imported. |
| #3765, #3813 | Inline DXR flags and replacement loads cannot be transplanted to the local software BVH node instruction. The existing node-word path already reads four dwords at a time. The BVH builder remains off, due to observed streaming overlap and memory pressure. |
| #1003 | NVIDIA workaround reduces shadow settings; not an acceptable quality fix. |

The private pipeline book contains all 19 requested shadow control containers;
they were selected by stored content digest into an external evidence folder.
The installed round-6 binary emitted, validated and created a compute PSO for
all 19 under the launcher defaults on the RTX, but three distinct controls
reported successful approximate local-wave forms (four diagnostic lines).
Other controls also reported inexact SCC-per-lane retry. This is direct
evidence of a remaining translation-quality problem, not a visual comparison.
No game or replacement bytes, identifiers from their contents, or private
cache artifacts are added to the repository. Translation and PSO creation
alone cannot prove visual quality or a change in FPS. A representative sunlit
scene and local-light/denoising capture are still required.

## Gates

Serial locked workspace tests: 2,227 passed, 71 ignored, zero failures.
Clippy for all targets with default and all features, diagnostics check,
asset policy and diff whitespace check passed. The prior player and PGO
executables, PDBs and merged profile are backed up outside the repository.

PGO release build with the existing profile completed successfully. The
profile SHA-256 is unchanged; 17 control-flow profile mismatch warnings
discarded stale counts. No training run was performed. Candidate executable
SHA-256: `3F90B9EBE4BC250C4AC6C2780E8FF5AA9A68B9AE9EE219D574E540375902D661`.

On the RTX 4070 SUPER, the candidate emitted, validated and created PSOs
for 19/19 shadow controls and 23/23 prior regression controls. Emission
lines (including output digests) match their respective baseline runs.
The default shadow run still reports four approximate-route lines across
three controls. An isolated run on those three with paired lanes enabled
and local-wave approximation disabled emitted, validated and created all
three PSOs, reporting paired translation and zero approximate-route lines.
This is offline feasibility evidence only; paired lanes remain off by
default pending scene, correctness and performance checks. No gameplay
capture or measured frame-time improvement for the candidate is claimed.
