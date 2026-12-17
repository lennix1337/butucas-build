# Pending policies and open LARP PRs (8 December)

See [the follow-up PR review](larp-pr-ports-2026-12-08.md) for subsequent
adaptations and the disposition of all 20 reviewed patches.

The owner requested activating the pending memory and shader policies in the
player launcher. Mip upload retirement now composes with once-per-frame store
trim; its optional holder audit is independent of retirement. Fetch and allocator
idle trim, bounded PSO interning and all-segment library trim are enabled.
The latter offers mapped file pages, not private committed bytes.

The quantized reciprocal, mask restriction, empty-EXEC skip and selected
load-skip transformations are enabled. The latter still has no certified terrain
selection. Water tile allocation and initialization/restore switches are set;
initialization and restoration require certified external facts. The mixed LDS
guard is restricted to selected idle-LDS programs in the player; the global
diagnostic mode remains available. Neither a general shader replacement nor a
global heavy-wave override is enabled.

The previous standalone PSO test used a wave setting overridden by translate's
configuration. The translate and warm commands now share host configuration and
accept the existing `VICTORY_HOST_WAVE` alias, with the canonical maximum-wave
setting taking precedence. With the correct 32-lane target and all candidate
facts, 15 of 19 distinct programs emitted, validated and created a PSO; four
water initialization certificates refused emission. Do not install the rejected
initialization or restoration facts merely to enable the switches.

## Open PR review

- #3702: count-only texture tiling queries no longer write through a null output
  pointer; the existing subresource layout and count bounds are preserved.
- #3641: decode packed image gradients independently of packed coordinates and
  both wrap-atomic operands. Decoder correctness only, not new lowering support.
- #3667: bound the temporary descriptor fill block by the actual heap size;
  the local sampler-table tail has different ownership, so preserve null fill
  of the entire heap. Do not import the fork's buffer-slot bitset protocol.
- #3586: clamp negative ray TMin to zero before comparing with TMax, reject NaN
  in the original TMin and preserve the diagnostic ray as actually traced.
- #3640: both local free-run implementations already search across the cursor.
- #3632: the existing pressure/age-gated allocator trim retains a warm minimum;
  an unconditional cap is not established to improve gameplay.
- #3690: the existing native scale path already preserves ordinary output
  dimensions; the fork's grid-quantization fix is not directly applicable.
- #3732: the fork's late-read state machine and byte reservation are not present
  in the local texevents path; no direct patch.
- #3785: the replacement targets an AMD single-wave LDS ordering and typed UAV
  issue. The local translator and binding contract need independent proof.
- #3769: relocation of live streamed textures requires a local ownership,
  descriptor invalidation and fence proof; the fork's allocator is different.
- #3770: idle PSO release requires converting borrowed ready-pipeline references
  to owned leases through the recording and retirement paths before eviction.

No new gameplay measurement or quality certification is implied by these
changes. Private commitment at or below 16 GiB and native frame pacing remain
unverified.

Validation: the activation workspace suite, strict Clippy and asset policy
passed. The subsequent PR corrections passed the three new decoder tests,
the texture tiling regression, final workspace Clippy and asset policy
(635 files). The final existing-profile PGO executable passed compilation;
all 23 distinct selected compute programs emitted, validated as DXIL and
created D3D12 PSOs with the staged idle-LDS and tile-allocation facts on
Wave32. Four rejected initialization certificates and the unmapped terrain
selection remain absent from the installed facts. No title run was made.
