# Round 7: isolated castable alias qualification (2026-12-14)

The cumulative round 6 executable remains archived unchanged. This round adds only `crates/victory-gpu/examples/castable_alias_probe.rs`, a synthetic hardware diagnostic, not a runtime change or a default switch.

## Result

On the RTX 4070 SUPER, the D3D12 debug layer, enhanced barriers, relaxed format casting, Device10, required typed UAV store and SRV load/sample support were available. One native 64x64, one-mip, single-sample, UAV-capable texture with an explicit R32_UINT/R9G9B9E5_SHAREDEXP cast list was exercised by two distinct full writes and subsequent SRV Load and point SampleLevel reads. The reference decodes the exact written RGB9E5 bit patterns into binary32. Both write phases use disjoint output ranges; all results are read after a direct-queue fence. No texture copy is used in this test.

The initial diagnostic failed closed before dispatch because the debug layer warned that the default output buffer starts in COMMON rather than its requested initial UAV state. The buffer now explicitly starts in COMMON and transitions to UAV before dispatch. The corrected example passed strict Clippy and the hardware test (exit 0): committed 16,384/16,384 float4 comparisons bit exact; placed 16,384/16,384 bit exact; both fences completed, no debug warnings/errors. The dedicated placed heap used Device12 cast-aware allocation info (65,536 bytes and alignment), not an inferred size. The original failing receipt and corrected receipts are retained separately outside the repository.

## Scope and next admission gate

This establishes exact results on this hardware for the particular compatible-format pair, the tested shape and access pattern, committed and dedicated placed allocations, and point sampling at texel centers. It does not establish equivalence for all title views, formats, subresources, mip/array/sample layouts, resource lifetimes, sharing, render targets, filtering modes, simultaneous read/write patterns, or heap aliases. A production replacement needs explicit format/shape admission, cast-aware allocation, descriptor/backing identity, compatible state tracking, correct producer/consumer transitions and lifetime rules, and fallback for every unqualified case. Do not assume the approximately 215 alias-copy operations per reference frame (including approximately 44 already omitted) are eligible. No production copy removal, VRAM saving, GPU timing improvement, or visual equivalence has been measured.

Reproduce outside gameplay: `cargo clippy -p victory-gpu --example castable_alias_probe --locked -- -D warnings`, then `cargo run -p victory-gpu --example castable_alias_probe --locked -- --placed`. The probe requires hardware and the D3D12 debug layer and fails closed on unsupported features, debug warnings/errors, fence failure, or any readback mismatch.
