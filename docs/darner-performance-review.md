# Darner performance review (2026-12-03)

Source reviewed: [tyr0nsur/Darner](https://github.com/tyr0nsur/Darner),
including its README, GPU/HLE code and findings. These are code and
measurement comparisons, not a benchmark performed on the same machine.

## What the fast videos and settings mean

The project reports roughly 26–30 frames rendered per second in its opening
scenes on an RTX 5070 with a Ryzen 9800X3D using DLSS Quality. Its optional
2x–6x frame generation produces displayed frames, not additional title
frames. Its fastest presets also lower internal resolution, select the
lighter console profile and disable ray tracing, replacing some lighting
with an estimate. These options cannot establish faster native rendering
at the same picture quality as VIctory.

VIctory's recent measured baselines in [findings.md](findings.md) are
different workloads: a Series S PGO release had 16.67 ms median present
interval and 18.66 ms p95, with the last few seconds deteriorating under
paging; a Series X 4K-output/DLSS-Performance capture had 29.2 ms median
and about 33.7–34.0 ms p95, with GPU SM utilization near 95%.
The latter is predominantly GPU-limited. Eliminating 6 ms of submission
CPU time cannot alone turn its 29 ms GPU-bound frames into 16.7 ms frames.

## Opportunities compared with VIctory

| Darner mechanism | Evidence from Darner | VIctory verdict |
|---|---|---|
| GPU-read-only title memory clipping (`DARNER_GPU_RO_SKIP`) | RTX 3080, DLSS Performance, controlled two-run comparison: median 48.00 → 41.45 ms, 20.80 → 24.15 FPS; roughly 206 MB/frame removed from speculative shader write declarations and 74% fewer card-side fills | **Highest priority for a focused, guarded port.** Not present in the VIctory `xmem.rs` / `shadow.rs` path. A/B on the user's hardware required; CPU gain may be hidden by GPU time in Series X |
| Background descriptor/texture sweep (`DARNER_SLOT_EVICT_ASIDE`) | Darner says the foreground sweep previously took up to 104 ms in an interval | VIctory already has `host/sweep_worker.rs`; compare invariants and counters before duplicating |
| Sparse 64 KiB upload pages (`DARNER_PAGE_BUFFERS`) | Darner has experiments with adverse GPU time as well as lower peak transient memory | Do not import wholesale. Requires a per-submission byte and queue model and an A/B; another reserved/committed buffer can worsen memory pressure |
| In-refresh send recording (`DARNER_SEND_ONEPASS`) | Plausible reduction in CPU-side work, but no controlled speedup that transfers to VIctory | Investigate only after mapping submission-time verification and descriptor coherence; current title writes remain legal until submit |
| GPU-owned resource path (`DARNER_GPU_OWNED`) | Experimental route for avoiding unnecessary CPU round trips | Compare against VIctory's card-owned, port and lazy-landing paths; do not add duplicate host copies or break title CPU reads |
| Shared shader warm cache (`DARNER_WARM_SHARED`) | Removes repeated preload when the translator, driver and cache agree; no reported per-frame gain | Startup optimization only, optional after current FPS and memory targets |
| NIS/CAS sharpening and DLSS plane-order fix | Image-treatment and upscaler correctness proposals, with limited or no isolated game A/B | Separate visual-quality work; sharpening adds GPU work and does not establish faster native FPS |
| Native PlayStation movie prompts | A startup UI feature with no recurring frame work after movie replacement | **Ported** in this change; see [playstation-prompts.md](playstation-prompts.md) |

## The first performance experiment to implement

The GPU-read-only interval mechanism is more compelling than copying
unmeasured scheduler or upload code. Darner classifies page protections
in `darner-hle/src/modules/xmem.rs` and tracks merged ranges in
`darner-gpu/src/shadow.rs`. It clips from *inferred shader UAV writes*
only the intervals whose graphics protection is read-only or
execute/read. Explicit GPU copy destinations stay writable.

For VIctory the corresponding changes would be in
`crates/victory-hle/src/modules/xmem.rs` and
`crates/victory-gpu/src/shadow.rs`: capture the effective graphics
protection on allocation, protect, replacement and free; maintain an
ordered disjoint interval set; intersect a UAV's title-memory range
with the writable complement when planning presumed shader writes.
Page permissions must win over inferred UAV write access, but an
explicit copy destination and a later writable remap must never be
silently dropped. Add a `VICTORY_GPU_RO_SKIP` switch disabled until
verified, and a separate checking mode that retains the old writes
while measuring whether any excluded bytes actually changed.

Use synthetic tests for adjacent spans, split placeholders, remap,
write-protection transitions, overlapping UAV views, page free and
explicit GPU writes. Predict the affected byte volume and expected
CPU time from the current run's counters before a build. Then, with
the owner's approval for a confirmation capture, use an in-process
A/B with the same executable, frame generation off, no reduced
image settings, and verify that hair, vegetation, decals and lighting
match. Measure CPU submit, GPU busy, p50/p95/p99 and paging separately.
Until that is complete, Darner's 6.55 ms is evidence about its own
setup, not a measured VIctory gain.
