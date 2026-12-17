# Subpage GPU readback for the direct relay, 2026-12-14

## Why this path

The fl6 profile in [findings](findings.md) reported 14.8 MB fetched by the
relay per frame in 3,748 4 KiB pages. Only 1,973 pages (7.7 MB) had a new
byte. Fetch waits took 2.8 ms and merging took 3.63 ms on the relay's
critical path. The 2.8 ms includes queue delay, not just transfer time.
About 7.1 MB/frame is the historical gap attributable to unchanged pages,
not a measured saving from this patch. This figure predates the reviewed
candidate and the strict admission below can keep a significant part of it.

## The path

The single, joined and marked GPU compares still dispatch one 64-thread
group per 64 KiB piece. Four lanes cooperate per 4 KiB page and reduce each
digest locally. A compare result still fits in one dword and bit zero still
means changed; a tagged 16-bit mask carries the dirty pages. The digest
buffer grows from 16 to 256 bytes per potential 64 KiB piece (about 3.75 MiB
extra per GiB of covered buffers, excluding alignment and edge padding).
The old and new digest layouts are never mixed in a process.

The original direct-queue synchronization, wide merge and lazy eligibility
stay in place. Only after ordinary gathering, lazy eligibility and
coalescing does the relay consider shrinking an existing full, single-copy
64 KiB request. It unions every compare of that piece in the landing
batch: a later zero never clears an earlier positive. A partial span,
uncompared span, missing tag or incompatible layout cannot certify a cut.
For dense or fragmented masks the original copy wins; at most three
contiguous transfers replace one full copy. Clean spans are compared
against the held bytes with the same merge lock and exclusions as the
normal landing when auditing. The copy queue, torn checks, store-marks
diagnostic check and separate compute queues use the old layout. Early
signals, aliased lazy landing and the legacy Had skip do not get sparse
fetches.

## Qualification

Restart the process for each mode; do not switch the digest format in-run.

1. Unset `VICTORY_RELAY_SUBPAGE` for the old digest and old fetches.
2. `VICTORY_RELAY_SUBPAGE=whole` isolates the new GPU compare from transfer
   savings while retaining the original fetches.
3. `VICTORY_RELAY_SUBPAGE=audit` retains every original fetch and checks
   proposed omissions exactly. Check the relay's **subpage** line for
   actual eligible bytes, observed disagreements and workload coverage.
4. `VICTORY_RELAY_SUBPAGE=1` starts with whole fetches and audit. It cuts
   only after 32 eligible landing batches and 4,096 checked spans with no
   disagreement, samples every sixteenth qualifying batch, and vetoes all
   further sparse fetches in the process on the first mismatch. This is a
   safety check, not a claim that unobserved data or future flights match.

Use identical save, scene, preset, build, cache and native frame generation
off. Compare native p50/p95/p99, the count over 50 ms, readback bytes,
fetch/merge time, added digest residency and image. The `whole` and old
controls are needed to detect any new GPU-compare cost. Check the image
through camera input and streaming/scene transitions, not only a static
view. Keep the setting off until those gates pass.

Coverage includes all 65,536 masks, overlapped compare results, incomplete
evidence, and the audit admission/veto. Windows tests compile the single,
joined and marked variants with the shipping FXC profile and dispatch the
single variant on the software adapter with constructed changes. No native
gameplay measurements are claimed.
