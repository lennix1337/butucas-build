# Follow-up review of open LARP PRs (8 December)

The player retains the same graphics settings. No title run was made in this
round. The following are source-level adaptations, not measured frame-time or
memory savings. This note supersedes the corresponding open items in
`larp-activation-2026-12-08.md`.

| PR | Local disposition |
|---|---|
| 3571 | Partial architectural equivalent: ordinary pool spares, periodic trim and allocation-failure cooldown already exist. The sparse heap is card-only; the fork's extra 60 s PC heap hold is not applicable there. No new retention or serial creation wait without evidence of contention. |
| 3586 | Already ported: ray TMin clamp before ordering; NaN handling retained. |
| 3632 | Adapted: age and exclusive-owner allocator trim also runs without pressure; warm limits 32 normally and 8 under pressure. Existing player switch stays on. |
| 3633 | Not applicable: local HLE pager has an explicitly requested title budget, not the fork's automatic VRAM-derived budget. |
| 3638 | Added nested self-termination regression. Local termination does not wait on an outstanding-work counter; the fork's specific deadlock is absent. External synchronous termination semantics remain separate correctness debt. |
| 3640 | Existing free-run search crosses the cursor. |
| 3641 | Already ported: packed gradient and wrap-atomic operand decoding. |
| 3667 | Already adapted temporary descriptor fill bound; retain complete local sampler initialization. |
| 3690 | Adapted: DLAA returns exact output dimensions, including sizes not exactly representable as f32. |
| 3700 | Not applicable: TLSF search and test-only C++ shim are absent. Local ordered size index starts at the requested length and continues past alignment failures. |
| 3702 | Already ported count-only tiling pointer guard. |
| 3726 | Existing input-ready cache deduplicates host input bindings and is enabled in the player. |
| 3728 | Enabled existing heap-quiet policy; periodic rechecks remain. Prior A/B was flat. |
| 3732 | Fork late-read byte reservation protocol absent locally. |
| 3746 | Deferred: local pager refusal path differs; five recent light-run reports had no budget, map or room refusals. Do not add a delay to title allocation without a causal trace. |
| 3769 | Experimental local texture compaction, described below. |
| 3770 | Experimental idle graphics PSO retirement, described below. |
| 3772 | No corresponding environment-hashed warm manifest locally. |
| 3784 | Deferred: external decoder replacement needs dependency review and exact decoding tests (including local table override and invalid inputs); retain the existing decoder. |
| 3785 | Partial diagnostic/retry improvement only. Native typed UINT descriptor and LDS ordering must be proved per program; no handwritten global shader substitution. |

## Experimental memory policies

`VICTORY_MIPS_COMPACT=1` is off unless explicitly requested. The sweep may
select only complete, uniquely named BC 2D textures with no CPU reader,
loaded handle or open changes, and no separate compute queue tracking. It
copies the full subresource set on the existing copy path, with identical
host dimensions, format, layout and flags. It checks the handle again under
the streaming lock before publishing. The copy stays on the GPU; no CPU
reupload is added. Destination allocation is restricted to a strictly fuller
ripe existing block, no new heap, at most 8 MiB per move and one outstanding
move. The sweep requires at least 192 MiB of aggregate holes and no host
pressure; replay recording is excluded. Readers and retirements use the
ordinary exchange/fence path. A whole heap is reclaimed only when all its
pieces retire. This does not prove that any heap actually empties in play.

`VICTORY_PIPELINE_IDLE_S` is zero/off unless explicitly requested. Ready
pipelines now have owned CPU leases; recorded lists independently keep the
PSO and root COM owners until the fence. A single worker considers cheap,
previously requested triangle graphics pipelines, not scene/screen/compute
producers, failed or rescued generations, active makers or CPU readers. It
removes stale queue aliases before resetting the generation. An evicted
pipeline is requested and waited for on reuse rather than following the
ordinary speculative draw budget. A reload can still stall or fail. With
eviction off, or for an ineligible pipeline, the permanent OnceLock returns
a borrowed lease without the additional Arc allocation or readiness lock.
Neither experimental policy is enabled in the player defaults until a
qualified runtime comparison establishes correctness and acceptable pacing.

## Shader certificates

Water initialization continues to require the exact SSA mask shape, tracked
EXEC pair, acyclic path, split host LDS and private exchange pair. A divergent
initial form now requests the existing whole-lane retry rather than returning
a generic shape refusal before convergence is checked. This does not waive
any proof. Rejected title facts remain outside the installed configuration;
terrain selection is still unmapped. No assets or derived title data belong
in this tree.

## Validation

The final source passed the serial locked workspace suite (2,205 passed,
zero failed, 71 ignored), strict workspace Clippy, asset policy (636 files)
and diff whitespace check. The diagnostics feature also passed `cargo check`.
The new tests cover placement in a fuller ripe block, owned and permanent
pipeline readiness, refusal retention, queue alias cleanup, worker completion,
and nested queue termination. These are not a gameplay A/B or a memory trace.

The release PGO build using the existing profile finished successfully in
4m14s. Some stale profile counters were discarded because function control
flow changed. On the RTX 4070 SUPER, the installed-facts Wave32 control
translated, validated and created D3D12 pipelines for 23 of 23 compute
shaders. The separate water-facts candidate translated all five containers
and emitted, validated and created pipelines for three of five programs
(two newly accepted and one previous control). The two remaining programs
refused emission: the initial lane-mask exchange is not convergent, and
the whole-lane retry reaches a selected LDS initialization after a
potentially divergent loop exit. Approximate local waves do not provide
the required split LDS host form. The candidate facts were not installed:
pipeline creation is not evidence of image equivalence. No gameplay was
started and no new performance or memory saving is claimed.
