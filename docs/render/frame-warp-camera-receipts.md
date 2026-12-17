# Frame Warp: camera publication and composition admission

Status: independent native runtime probe reported successful on the local RTX
4070 SUPER. This is not live title camera, image, or latency qualification.
No updater hook is installed. An opt-in observation producer now captures
the actual postFX dispatch; the native warp consumer remains unconnected.
No matrix polling, predicted pose, or launcher option is used.

## Rendered and late camera receipts

The existing certified dispatch reader (`fg_cam::verify_dispatch_with_facts`)
uses the dispatch thread's actual TLS selector, checks the selected record,
its independently supplied near/far/FOV and pixel jitter, world position,
and current or latest saved full/rotation-only view-projection. It repeats
the reads and rejects inconsistencies. `docs/measuring.md` records the live
dispatch certification evidence. The global updater can repeat or advance
independently of the rendered dispatch. The old one-bit history toggle is
not a monotonic producer sequence and can repeat after two writes.

The local-only version-one `xess-camera-trace.txt` certificate validates
eight updater/postfx instruction signatures and record/selector/position
locations. It does not identify a callable updater ABI, all publication
exits and writers, the final write boundary, ordering against other
writers, or a non-reused camera/world/continuity incarnation. No camera
publication hook is installed by the loader or HLE. The general title
detour machinery requires verified function signatures and entry/call
facts; the existing record certificate does not satisfy that contract.
No new title addresses, byte signatures, or game-derived data are added.

Before installing a producer hook, require local, build-bound evidence of
the complete update and publication boundary, all writers and exits, its
calling convention and register preservation, and the actual camera and
world/origin incarnation. Publish an immutable raw view/projection receipt
only after completion, with a non-reused monotonic generation and timestamp
on the same clock as the rendered dispatch and late latch. Cuts, mode
changes and rebases must invalidate the continuity epoch. Associate the
rendered receipt with the exact selected postfx record, dispatch, submitted
color/depth and actual ordered present. Validate the latest producer's
identity against the active camera; do not infer it from the presenter
thread's TLS, controller input counts, or historical matrices. A matching
double read of arbitrary memory is not evidence of a complete producer
publication.

`WarpTemporalGate` is a pure consumer-side prerequisite: reject unknown or
different incarnations, the wrong dispatch/present, repeat/regression,
non-advancing producer receipts, a publication not strictly after the
rendered dispatch and at/before the latch, and age beyond caller-supplied
limits. The watermark advances only after admitted submission, not an
eligibility query. This gate cannot authenticate matrices or certify GPU
resource ownership; its inputs must come from independently proven sources.
It intentionally does not supply an age policy, extrapolation or fallback
pose. Refusal means the original native rendered image, with no warp.

## Narrow N+1 dispatch alternative

`VICTORY_FRAME_WARP_CAMERA_RECEIPTS=1` enables the independent observation
path in both FidelityFX HLE providers, even with FG off. It reserves the
candidate frame at dispatch entry, captures the TLS-selected postFX role
with the existing verified record checks plus a repeated origin read, and
publishes only an accepted HLE recording/call. It preserves the verified
raw RH view and projection with checked jitter removed, plus the LH
reversed-depth conversion. It uses an immutable publication serial and
process-monotonic nanosecond timestamps; the two-slot ledger rejects
duplicates, out-of-order completions, missing captures, context destruction,
cuts and gaps. The reader uses try-lock and never waits for N+1.

An HLE acceptance is not a successful GPU evaluation/submission. The
candidate ordinal `presents_asked()+1` is not independently authenticated
as the frame of that dispatch. The N+1 observation can be useful when the
actual next title frame is already published ahead of host N, but only
after both observation serials are bound to the actual dispatch/origin
receipts and the camera/world/continuity identities are proven. The
adjacency check requires consecutive dispatch and present IDs, advancing
origin tokens, same context/provider, unchanged origin bytes, extents and
unjittered projection, and strictly later capture/publication within the
caller's age budgets. The current HLE does not expose such a complete
origin/continuity binding. No assumption that adjacent candidates alone
are adjacent actual frames is made. Unsupported intervals stay unwarped;
the resulting eligible rate is unknown until measured.

## Bounded physical-list diagnostic join

With both `VICTORY_FRAME_WARP_CAMERA_RECEIPTS=1` and an existing
`VICTORY_WORKLOAD_RECEIPT` V2 capture, the native NGX HLE path logs the
camera observation serial only after a successful SR evaluation recording,
alongside the existing immutable workload recording ID and exact output
host-copy serial (the COM identity must match). A separate publication row
confirms that the camera observation was accepted by the two-slot ledger.
Join the recording ID to the V2 `L` rows and their `G`/`E` groups, and to
the independently qualified normal signal/observation receipts. Missing,
repeated, ambiguous or unqualified occurrences must not be treated as a
unique completed execution. The trace does not modify the V2 command fold.

The actual present path separately retains the first-plane origin token
and the base host-copy serial with its `Shown` job, logging them just before
the host present call. Behind-mode holds the exact copy; synchronous mode
requires a matching native resource identity. Supplemental logging is
capped at 8192 rows and adds no GPU commands or waits. These rows provide
allocation identity, not pixel lineage, present success or scanout proof.

The title's submission token is currently used by latency markers before
the list is detached or queued; it is not retained on each submitted
recording occurrence through thin translation, split, cut and held paths.
The actual SR output may also be composited/copied into another presented
resource or overwritten before the present. Even equal allocation serials
do not prove unchanged contents. An authoritative binding requires the
origin token on the exact submitted occurrence and ordered write/copy/
composite provenance through the actual displayed target. The diagnostic
does not supply these missing proofs or enable warp admission.

## Actual title-origin and physical SR receipt

The native NGX HLE observation now carries an owned `WarpRecordingClaim`
into the exact thin recording and the actual SR job. `execute_tagged`
passes the title's direct submission token to that immutable recording;
untagged or repeated admission poisons the claim. A successful SDK
evaluation records the matching host output allocation on the real
`HostList`. The submission batch carries the same claim to the matched
native `ExecuteCommandLists` occurrence and its successful normal direct
queue `Signal`; repeated, ambiguous, non-direct or unmatched occurrences
are refused. It works without enabling the V2 sidecar. Non-thin and
unsupported submission routes deliberately do not obtain this receipt.
This is a physical queue-admission receipt, not a GPU completion receipt.

The actual first-plane PresentX token and base allocation are retained
in a bounded eight-entry ledger. The nonblocking `warp_physical_pair`
at the host present boundary joins both N and N+1 by their actual tokens,
not the candidate ordinal. It requires independently accepted adjacent
dispatches, newer normal direct-queue fence and physical submission,
both actual title presents and a strictly later already published pose.
It may conservatively skip many or all frames; no measured coverage is
claimed. An opt-in bounded present trace reports a match or refusal.

`WarpPhysicalPair::camera_eligible` additionally requires separately
certified camera/world/continuity identities and exact actual bindings,
and revalidates the live claim/ledger. It is not a pixel lineage gate:
the actual displayed base may have other writers, copies or composites.
There is no production caller that asserts such a proof. No numeric
identity or camera continuity is manufactured from the submission token,
stream or postFX selector. A production warp still refuses until these
independent prerequisites are met.

## 15/12 capture and corrected asymmetric late-input gate

The qualification capture contains 189 camera publications and matching
SR recording rows. 187 unique recording IDs join the retained V2 native
groups with normal signal and completed fence observation; two are outside
the retained V2 tail. All SR output allocations differ from the two base
present allocations. The old physical N+1 diagnostic reported zero matches;
its log omitted per-claim rejection stages, so no exact per-frame reason
can be reconstructed retrospectively.

Requiring a physical future SR execution before showing the current image
is structurally too strong for the same ordered title queue: its present is
a boundary ahead of subsequent list work. `warp_late_input` now requires
the actual physical N receipt and actual first-plane origin, but only an
already published, certified postFX N+1 camera attached to an actual tagged
immutable title list. The title's next origin token must be exactly the next
issued frame token, independent of the candidate present ordinal. The next
title present, if already known, must match; neither future present nor
future GPU execution is necessary for the camera-only target. It rejects
regressed/duplicate tokens across distinct recordings, gaps, discontinuous
dispatch metadata and future timestamps. Nonblocking present diagnostics
report explicit refusal stage and bounded claim states alongside the old
physical-pair trace. No new GPU wait or predicted pose.

Local static review confirms the existing global updater reads raw camera
records and writes derived matrices, and the selector flip is not an atomic
raw-record publication or continuity proof. Its helper releases a semaphore
before flipping. No new title hook is safe based on these facts alone.
Detailed build-specific notes are kept outside the repository. The new
asymmetric candidate is still not an admitted warp: separate actual
camera/world/continuity identity, color/depth lineage and UI proof remain
mandatory. No live coverage measured for the new route.

## Actual UI composition

Series S: `queue.rs` carries the separate plane descriptions through the
ordered present. `host/present.rs` resolves the base and overlay and records
`compose::Composer::record` into the present list. The composer binds the
two exact SRVs, places the output/UI, and handles the existing premultiplied
SDR or HDR composition. A native warp could supply a distinct eligible UAV
output as the base SRV, retaining the original overlay, source states and
color-space contract. Host panel/menu rendering follows composition. The
existing pacing hold occurs after the present copy/compose submission;
move the hold before late camera acquisition and warp/compose submission
when that feature is qualified. Keep the native ordered direct queue,
disable asynchronous present-behind for this route, and retain all private
resources and feature ownership until GPU completion. Do not wait for a
future title camera publication that depends on this queue.

Series X: `draw/interface.rs::before_shown_target` checks a one-color-target
draw without depth; `streamline::before_target_draw` uses known shader
identity and the presented target to copy the scene before the interface
composite. That HUDless copy preserves no independent UI texture. The
`HostPipeline::over` heuristic checks only enabled blend and source/dest
RGB factors, not all blend operations, alpha semantics, masks, or sampled
resources. `draw::State` has root bindings and the table materializer has
descriptor generation/ownership paths, but no certified UI plane receipt
is exported today. The pre-draw callback also runs before `prepare_owner`
and before the actual draw is proven to execute. A shape match is therefore
not sufficient evidence of a complete interface composition.

A feasible Series X investigation is to identify the exact successful
composite shader and its real input descriptors at binding/submission,
retain the immutable resource incarnation, subresource, view, samplers,
constants, actual blend and viewport/scissor state, and prove the remaining
writes through present. Only then can a certified independent plane be
composed or the exact original composite be replayed after warp. Do not
recover UI by subtracting the HUDless scene from the final pixels (the
blend is not invertible without alpha and may be nonlinear). Do not warp
the already composited UI, substitute a shape-only draw, or overwrite the
title's target speculatively. Until this is proven, refuse Series X warp.

The title's inverted, potentially render-sized typeless depth and the
output-sized color are not equivalent to the probe's equal-sized synthetic
R32_FLOAT and RGBA8. Require separate analytic ground-truth tests of the
actual depth plane, view/projection convention, extents, color encoding,
disocclusion and masks. Do not infer Frame Generation coexistence from the
isolated runtime or enable both without a separate supported contract.
