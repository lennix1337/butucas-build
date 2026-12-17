# Series X interface composition evidence

`VICTORY_FRAME_WARP_UI_PROBE=1` is an opt-in **diagnostics build** probe,
not a Frame Warp enable switch. It makes no GPU commands, changes no
descriptor, and extends no lease. The process admits at most 16 candidate
draws and 128 binding events per candidate; the end record says whether
the actual `DrawInstanced` was recorded and whether the event budget ran
out. Non-diagnostics builds do not compile these hooks.

The candidate must have the existing configured vertex/pixel pair, with
one triangle, one instance, one color target, no depth and no rectangle
geometry stage. A shape match alone is not admitted. The probe starts
before preparation and the success line occurs only after the actual
native draw call (not on a refused pipeline, failed binding, or null-GPU
path). The actual bound RTV key, corroborating texture serial/state,
draw arguments, effective viewport/scissor (including frontend overrides),
blend factor and pipeline identity are logged. Root arguments/constants
are observed at their native resolution/dedupe boundary, not reconstructed
by rereading root state after the draw. The table offsets and sampler
blocks are observed at bind time; fresh native index tables additionally
report source record generations and returned physical indices, and
legacy table creation reports observed source records/destination slots.
At successful host PSO construction the same switch logs at most 16
matching PSOs: effective blend (including alpha/write/logic fields),
sample mask/count, raster/depth state, RTV formats, static sampler
descriptions and the exact immutable sampler-tail subruns selected at
construction. The PSO/root identities join those definitions to the
recorded draw; an unlogged PSO is not a match by shape alone.

Table reuse, indexed reads, descriptor substitution, deferred constants
and resource content may still be unresolved; absent observations are not
proof of absence. The translated sampler descriptions are not a
certificate of directly indexed title sampler contents; those remain to
be joined to the actual bound heap and generation.

Use the existing `VICTORY_WORKLOAD_RECEIPT` to join the recording ID to
physical submission and fence records. An observed recording is not an
execution, even when the draw succeeded in recording. Do not enable the
feature on an exhausted probe or if identity, content, all later target
writes, repeated occurrences, and present linkage are not established.
Keep local logs/descriptor records outside the repository.

## Qualification boundary

For Series X, the historical one-triangle interface composite in
`docs/dlss.md` is only a candidate. Establish the effective host blend
description (including alpha, logic, sample and channel masks), exact
shader behavior, physical immutable source SRV/CBV/sampler incarnations,
and complete viewport/scissor/RT format. Prove the unique physical draw
and all later writes through the matching present. Then compare exact
pixel and alpha output of an original composite replay or a transparent
UI-plane render against the original scene composition, including wide
placement and nontrivial alpha. No subtraction from final scene pixels;
no shape-only source selection; no speculative descriptor retention.

The separate-plane path already exists in `host/present.rs` and
`compose::Composer::record`: the actual base and optional overlay are
passed as distinct SRVs with their formats, state transitions and existing
premultiplied composition/placement. This is the safe alternate to qualify
first, not permission to infer a plane on Series X. Require a genuine
separate overlay from that present, matching camera/depth/scene identity,
known source state and exact format/size contract, independently owned
warp output and existing ordered direct-queue composition, with the
original overlay unchanged. Retain source/overlay/output/SDK owners through
their proven GPU completion. Refuse aliasing, HDR color-space conversion
until qualified, missing receipts, unknown later writes or async ordering.
Host panel/menu rendering must still follow composition. The current
probe supplies no authorization for that path either; it does not modify
`present.rs` or `streamline.rs`.
