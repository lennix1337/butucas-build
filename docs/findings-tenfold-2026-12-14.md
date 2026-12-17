# Five-front runtime audit, 2026-12-14

The target remains Series X fidelity, native p95 at or below 16.667 ms,
no interval above 50 ms, and lower RAM/VRAM. No change to image settings.
No 10x end-to-end speedup has been demonstrated. The archived RT-host
marks-check PGO report has a legacy 20 s window (664 frames, p95 39.0 ms,
max 58.5 ms); full-fidelity and integral timing gates are not satisfied.

## Store marks

`VICTORY_STORE_MARKS_CHECK=1` deliberately reads every compared piece;
the ordinary marked shader can leave an unmarked piece unread and skip
its reduction (`host/card_join.rs`). The archived binary has two log
consumers of the same resetting counters: the one-second meter reports
roughly 8,700–9,100 marked and 2,197–2,199 whole pieces/frame, while the
five-second frame line often reports about one fifth of those values.
Do not compare the latter against counts from a different consumer.
The new source has one `marks::line` consumer. Zero printed misses in
the sampled check is useful evidence, not a global correctness proof.

Two independent copies of the existing warm cache (147,074 files each,
same principal pipeline-library digest), one archived PGO executable
and one replacement-shader snapshot were prepared on a separate volume.
The control used a fresh copy of the saved scene, FG off, DLSS Performance,
Series X, and a 200 s process deadline. Preload succeeded; the capture
`tenfold-marks-check-1214-1720` was stopped at 25 s. The process identity
held, but the foreground returned to the browser after acquisition.
There was no verified gameplay window. No check-off comparison is claimed.
The separate arm remains unused and available for a matched run.

## Residency and backing

The prior RT-host log has about 8,319 MB local usage against a 10,615 MB
budget, with texture admission already above its reserve threshold
(9,577 vs 8,492 MB). The 1,023 MB host-card copies are active (14.7 MB
sent, 18.7 MB fetched in 433 pieces per frame in the sampled line).
The existing hot-window move checks exclusive ownership and no writes;
blanket migration or pinning is not justified by aggregate telemetry.
The earlier system-scratch acquisition rate of 0.578 MiB/frame gives
only a ~0.022 ms one-pass PCIe model at 27 GB/s, not a GPU traffic measure.
The new archive supports `VICTORY_SHADOW_BACKING_AUDIT=1` and
`VICTORY_SCRATCH_TIER_AUDIT=1`: use them in a distinct diagnostic run,
with `VICTORY_MEM_CENSUS=1` if needed. These report backing identities,
logical extents and acquisitions, not actual shader traffic or OS commit.
No relocation or backing removal has been admitted from this evidence.

## Descriptors

`VICTORY_DIRECT_IDENTITY=1` (off; requires `VICTORY_DIRECT_COPY_BATCH=1`)
resolves already captured tag/index/generation records of a bounded
direct batch under a single registry read guard. Consecutive identical
identities share a resolved value; no persistent cache, reference to
registry memory or driver operation escapes the guard. Existing made-key,
readiness, submission verification and fallback paths remain. The prior
census suggests at most about 9,800 quick registry acquisitions/frame
could be consolidated, fewer when the batches are not eligible. No
driver-copy or frame-time saving is inferred. Synthetic identity test
covers stale/reused generations, inline constants, invalid tags and repeats.

## Indirect execution

The latest marks-check log has 8,618 indirects/frame, 4,795 candidates
blocked by the pipeline-quiet guard, 3,824 unnamed, and zero straight
selector admissions in the sampled line. The former `proved_read`
counter was taken before admission. The renamed candidate counter and
opt-in `VICTORY_INDIRECT_PATH_CENSUS=1` distinguish selector admissions
from actual host recordings by argument backing. Maximum record counts
are not actual GPU invocations or completion receipts. The old timing-lite
capture had 4,812 selector admissions, 3,776 unnamed and 239 clamp passes;
the historical replay bound on removing all clamps is about 0.5–1.18 ms
GPU, not the 12.3 ms of title indirect work. No barrier or quiet gate was
relaxed. `VICTORY_INDIRECT_BATCH_FAST_RETURN=1` (off) skips window
eligibility/lookup after a successful batch already cleared the window;
the recorded command, scratch range and refresh remain unchanged.

## Native RT

The latest RT census reports about 13 size placement misses and 21
unresolved instance references per frame. The former includes placement
misses recovered by the existing compaction lease fallback. The new
`VICTORY_RT_HOST_BLAS_LEASE_BUILD=1` (off, with the existing
`VICTORY_RT_HOST_LEASE_FALLBACK=1`) admits a new full BLAS only for a
known undersized guest allocation. An existing leased BLAS keeps its
actual host VA and capacity, including compatible updates; a different
generation, unknown placement, insufficient capacity or invented update
source is refused. Compaction verifies actual host interval disjointness.
No new TLAS lease relocation: existing top-level bindings do not retain
the independent lease. Counters separate placement failures from leased
operations actually recorded, not completed. The number of recovered
instances and visual equivalence still require a matching GPU receipt.

## Integrated validation

`cargo test -p victory-gpu --lib --locked`: 1,570 passed, zero failed,
61 ignored (1,631 total). This includes the new descriptor identity,
indirect recording attribution and BLAS backing identity tests. No
runtime acceptance or improvement is inferred from these unit tests.

Clippy with `--all-targets --locked -- -D warnings` passed both with
and without `--features diagnostics` after moving the new test module
to the end of its source file. `cargo xtask policy`: 904 files OK.
