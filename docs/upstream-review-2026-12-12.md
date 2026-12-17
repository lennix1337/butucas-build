# LarpCity 1.3.1 and Clancy-Larp 1.7.8 review (12 December)

The comparison starts at local main `82f9c4e8`. LarpCity's `v1.3.0..v1.3.1`
contains 255 non-merge commits and 80 merges. Clancy's last integrated
`f81d38a8..v1.7.8` contains 147 non-merge commits and three merges. The complete
485-entry inventory (including paths, merge-only changes and provisional
dispositions) and detailed subsystem reports are retained outside Git. A
path classification is not proof of local behavioral equivalence. Sources:
[LarpCity v1.3.1](https://github.com/larpcity/larp/releases/tag/v1.3.1),
[Clancy-Larp v1.7.8](https://github.com/ka1qux/clancy-larp/releases/tag/v1.7.8).

No new performance gain is established by this source review. The RTX 4070
SUPER target is unchanged: Series X image, 16.667 ms native QPC p95, no
interval over 50 ms, no frame generation.

The QPC receipts, independent CPU probes, compute preload coverage gap, exact
packed IA/rectangle differential, cross-process cache exclusion and verified
library-only restart reuse underpin the v2-v4 PGO comparisons. The repeated
control is faster than the initial candidates. The old frame/host meter
timestamp join is invalid; corrected publication-local comparisons remain
proxies. V4 H1 exposes anchored submission/landing dependencies, but workload
receipt coverage is partial. V4 A2's 11.77s freeze is confirmed by the in-process
watchdog; targeted driver reload of eight PSOs precedes A3's 79.76ms maximum,
not a causal guarantee. Z1 omitted 6.02GB of logical zero writes, not committed
memory. Fifteen real containers pass offline DXIL/PSO qualification, including
two packed VS; actual gameplay recovery is unproven. No candidate passes the
integral gate; no new experimental performance default is qualified.

## Existing or inapplicable mechanisms

- Larp #5470, #5399, #4726, #4178, #4014, #5461, #5356 and #5464:
  sharded shadow retirement, unique upload retirement, invalidation of heap
  span publications, weighted realtime streaming, file reference custody,
  disk budget, and exact update layout/overlap checks are already local.
- Clancy #5930 and #4620: circular descriptor search and retryable pool
  growth are already implemented with regression tests.
- Larp #4650: upstream measured a large improvement under 8 GB residency
  pressure, but its shared render-target pool is absent here. Our tiered
  residency hints have a separate ownership model. No default change based
  on a different card and allocation architecture.
- Clancy alias initialization (`6944a2d`, `848fdc1`): a global discard queue
  is not an admissible transplant. It could discard live aliased contents;
  the local first-use and ownership order needs a separate proof.
- Clancy OMM `7bb8501`: restricts older NVIDIA devices; it does not repair
  the alpha predicate or lifetime gaps recorded in `tried.md` on 11/12.
  No OMM enablement on the strength of device capability alone.
- AMD-specific small-copy packing, root signatures and Wine upload paths
  do not target this Windows RTX configuration. The local compiler already
  covers parts of the upstream CFG and BDD mechanisms, but its IR differs;
  the remaining rewrites require local equivalence and performance evidence.
- No production dependency optimization in the release ranges: Larp has
  no Cargo/toolchain change; Clancy's added archive libraries serve launcher
  downloads, and zlib-rs is for corpus tests. Do not import title-derived
  manifests or shader lists into the repository.

## Current local changes

- Manifest SizeMB (`84fbcede`, `4b6d243`): checked saturation instead of a
  wrapping shift. Eight HLE runtime-filtered tests passed, including the new
  boundary case. Correctness only.
- Texture alias copy footprints (`7038c2a`, #1998): retain both complete
  resource descriptions, not only format and part count. Regenerate when
  either description changes. Existing command-list ownership retained.
- BVH prebuild (`683c31f`, #4927): avoid calling an unavailable import,
  report refusal and return the zero-size answer; avoid the format-maximum
  placement estimate only for an empty index stream.
- Integer half operands and implicit VGPR reads (`2267bac`, `6cd8acf`):
  distinguish inline f32 bits from f16 literals, and reject false lane
  uniformity caused by implicit accumulator/destination inputs. A first
  uniformity attempt failed its constant-MOV positive control because SSA
  adds a preservation read for every VGPR write. The revision separates real
  operands from preservation reads and retains required accumulator checks.
- Texture readback (#2259): validate the flattened subresource against the
  resource's mip, array and plane counts before recording a copy.
- Packed RT indices (#2004): carry the actual stream extent and vertex count
  into the decode pass and prevent malformed records from reading beyond
  either. A hardware differential fixture is included.
- Fence receipts (#3372): require a completed target value, not just a wait
  return; distinguish device removal and failed waits from completion. No
  queue dependency or fence is removed.
- DirectStorage: reuse the size already queried at open for the retained
  read-only file object; retain the original per-request query on open-time
  metadata failure. This removes one shared-handle metadata call per eligible
  request without changing the bounds check, read bytes or queue priority.

- DPP row masks: use the actual console wave64 row for a split wave32 host,
  leaving the host lane for the in-wave shuffle and bank. A synthetic
  64/128-thread output regression passed.
- Reliability: require executable protection and instruction-cache flush
  before publishing a fresh loader stub; clamp crash path lengths; refuse
  unknown writable disk space, overflowing prompt ranges and relative
  environment-derived cache roots.

Validation: the initial shader suite had 516 passes, one failed positive
control (above) and 11 ignored tests. The revised `cargo test --workspace
--locked` passed (517 shader tests passed, 11 ignored). After the DPP and
reliability additions, their targeted shader test and the core, game, loader
and HLE suites passed. Clippy with warnings denied passed on all six changed
crates; asset policy passed (874 files). No performance gain is yet credited.

## Retained evidence and baseline

R4 used XeSS SR, with omissions in structure/decal work. Its 43.786 ms p95
and 12 intervals over 50 ms do not qualify as a visual or performance
baseline. The old seed and cache paths are no longer present. A new save
seed is copied outside the tree (123 files, 1,179,057,189 bytes), with a
fixed runner path, separate cache and explicit Series X, 1440p, LOD 1,
DLSS Performance preset m, both frame-generation paths off. The capture
runner enforces 200 seconds total game lifetime and a 30-second measured
window. The new control cannot be compared causally with R4.

R4 memory evidence does not authorize a new reclaim: at 135 s the texture
pool had 425,005,056 bytes of holes and no empty blocks; the card pool had
51,118,080 bytes of holes and no empty blocks. The cold DXIL retention
peak of 614,038,846 bytes was already below 1 MiB by the measured window.
No physical duplicate backing or live reader lifetime has been established.
Keep all such backing until a new proof and capture justify removal.

The retained R4 lock trace also does not justify changing ownership: nine
submit-thread acquisitions waited 98.62 ms in total (maximum 15.77 ms),
while other list threads were waiting for dependencies. The trace lacks
lock-holder spans, so a precise overlap and cause cannot be established.
Live line reads, publication tickets and snapshots cannot be moved across
the lock without an ordering proof. The next diagnostic must include both
holder and waiter spans. Streaming's reported 13.8 seconds is cumulative
request wall time, not exclusively CPU time or physical disk latency.

## New DLSS control (12 December)

`upstream1212-control-1212-0151` used the preserved player PGO binary,
SHA-256 verified by the capture script. World and camera were acknowledged,
followed by a 30-second rotating settle and a 30-second measurement. The
game process ended within the 200-second cap; preload took 32 seconds.

| QPC p50 / p95 / p99 / maximum | 27.4997 / 38.9469 / 43.0442 / 150.9883 ms |
|---|---|
| Intervals / above 50 ms | 1066 / 2 |
| Above 16.667 ms | 1047 |
| Post-window working set / private commit | 18.117 / 21.8124 GiB |
| Post-window local / shared GPU memory | 7.4721 / 2.1374 GiB |
| System minimum available RAM | 833 MiB |
| System pages input (mean / peak per second) | 1734.1 / 13035.1 |

There was no crash, but there was a world freeze. GPU SM utilization in the
unaligned dmon samples averaged 83.9%; that is not per-frame GPU Busy.
Warnings identify a 617 ms cumulative pipeline-wait window, paging and
translation/landing work. They do not identify individual-frame causes.
The host log also confirms rendering omissions, including three RT passes
without the structure builder. This is a diagnostic control, not a complete
Series X fidelity result. No comparison against R4 or a performance promotion.

## Warm control and candidate (12 December)

Both arms started from copies of the same cache and save, with the same
Series X/DLSS/FG-off settings and 30 s rotating measurement. The control
preloaded in 10 s; the candidate rebuilt 2,033 PSOs after the translator
fingerprint changed and preloaded in 182 s. The candidate PGO used the
retained profile and emitted control-flow hash mismatch warnings; this is
not a newly trained profile. The installed player was not replaced.

| QPC metric | Awarm | Bwarm |
|---|---:|---:|
| p50 (ms) | 26.7575 | 26.8932 |
| p95 (ms) | 37.8051 | 38.6385 |
| p99 (ms) | 41.7703 | 42.3360 |
| Maximum (ms) | 45.9398 | 46.5765 |
| Intervals / above 50 ms | 1111 / 0 | 1103 / 0 |
| Working set (GiB) | 11.4261 | 11.7342 |
| Private commit (GiB) | 22.7634 | 22.8392 |
| Local GPU (GiB) | 8.0293 | 8.2257 |
| Shared GPU (GiB) | 2.5418 | 2.5590 |
| System minimum free RAM (MiB) | 7780 | 8058 |
| Mean system page-ins/s | 513.1 | 992.6 |

Captures `upstream1212-Awarm-1212-0202` and
`upstream1212-Bwarm-1212-0205`. Both completed without a crash; both
reported one world freeze outside the selected intervals. Near the end,
the log shows 5372/5434 draws per frame and 350.0/354.2 dropped. Neither
arm qualifies for full fidelity. The candidate p95 is 2.2% higher and
VRAM 0.1964 GiB higher in these snapshots. No speed or memory promotion;
the difference is not an isolated causal result for any individual fix.

The new control's seven flight traces showed no recorded material lock
acquisition spans; the final severe-drop trace had 1,208 holder spans,
all on victory-submit (2,768.23 ms aggregate). The host meter attributed
12–16.1 ms/frame to actual submission work, with 0–0.4 ms waiting for the
GPU/landing. Do not optimize the mutex instead of the work. The 617 ms
PSO wait was six overlapping waiter intervals for two already-making
PSOs (126/129 ms make time). An internal PSO change avoids repeated atomic
RMW on the first-bind flag and unnecessary Arc leases for readiness-only
queries; 44 focused tests passed. Its independent speed gain is unknown.

The packed-index GPU fixture passed with diagnostics and the D3D12 debug
layer. A separate guarded graphics wave-branch recovery candidate remains
outside this PGO build pending validation. 300 of 429 latest shader
failure entries are wave-wide branches; another 88 are opaque masks.
The archived graphics replay needed to prove real cohort admission is
missing. No approximate vote, forced wave mapping or opacity shortcut is
accepted as fidelity restoration.

### Guarded graphics skip and diagnostic corpus

An exact, narrow PS/VS lowering now accepts a forward single-entry VALU
body only when all writes are guarded VGPR writes retaining their previous
value and BDD implication proves that the guard implies the mask vote.
No scalar writes, memory, exports, derivatives or cross-lane operations
are admitted. Direct emission tested positive and wrong-polarity/scalar
negative cases. The complete parallel shader suite then exited with
STATUS_ACCESS_VIOLATION (cause unknown); a serial rerun passed 519 tests,
11 ignored, and clippy and policy passed. The synthetic proof is not an
actual title draw-admission result.

`VICTORY_PIECES_REJECT_DUMP=1` is opt-in, for a diagnostic capture only.
When a piece shader fails translation, its content-addressed container is
retained beneath the external pipeline cache's `rejected-pieces` directory
(maximum 512 new records / 128 MiB attempted per process; no overwrite).
The directory is checked against asset policy before and after creation.
The bounds/deduplication test and GPU crate clippy passed. This allows
offline retranslation of inputs missing from the known-pipeline book when
creation was refused before registration. Do not enable this during a
performance comparison; no game-derived inputs belong in Git.

`upstream1212-Cdiag-1212-0222` used the guarded PGO candidate, with the
dump enabled and detailed pipeline logs. It completed its 30-second
rotating measurement: p50/p95/p99/max 26.9594/39.1212/43.7892/48.8999 ms,
1,091 QPC intervals, zero above 50 ms, two world freezes outside the
selected window, no crash. This is diagnostic, not a clean A/B arm.
The capture retained 512 unique rejected containers (8,702,955 bytes),
and the logs had 17,240 distinct successful and 808 distinct unsuccessful
shader translations. All 808 previously rejected shader identities were
still rejected; none was newly admitted. 653 failures were wave-wide
branches, 91 opaque lane masks. The narrow guarded rule therefore has no
demonstrated title benefit, despite its synthetic correctness test.

The ignored external-corpus test `rejected_wave_branch_shapes` passed in
9.06 seconds with 408 PS and 104 VS inputs. It counted 830 backedges or
non-forward skips, 281 shared entries, 180 non-forward chains, 131 nested
branches/exits, and 118 unguarded vector writes. None of the examined
branches satisfied the narrow proof. These counts are branch occurrences,
not shader or draw counts. Any recovery must prove exact loop or shared
region semantics; a global inexact lane split is not a fidelity fix.

Offline A/B on all 512 external containers, using the preserved B and C
executables, exact lane split, NVIDIA wave32 and the DXIL validator,
confirmed zero emitted DXIL out of 510 resource-tracked graphics programs
in both arms (all 512 reached IR and structure; two failed resource tracking).
The guarded rule is now opt-in (`VICTORY_GRAPHICS_GUARDED_SKIP=1`) in
the source, with the switch included in the shader cache fingerprint.
Its focused regression, shader/GPU Clippy and asset policy passed again.
The archived C executable predates this gate and remains diagnostic only.
No player installation or remote branch was changed in this cycle.

### Whole-gameplay timing reanalysis and qualification

The previous 30-second gate excluded real world freezes. Re-reading the raw
QPC batches from each historical camera-start marker through its window end
gives the following conservative, non-qualified retrospective evidence:

| Capture | Intervals | p95 ms | p99 ms | >50 ms | Max ms |
|---|---:|---:|---:|---:|---:|
| Cold control | 2223 | 38.9433 | 44.2871 | 7 | 254.1386 |
| Warm A | 3377 | 38.4713 | 42.5986 | 5 | 290.8646 |
| Warm B | 2967 | 39.2650 | 43.3286 | 9 | 360.3844 |
| Guarded C | 2848 | 39.1725 | 43.4943 | 5 | 525.3690 |

The scopes differ in length and do not include verified world entry before
the camera marker or an explicit inspection boundary. The old runs therefore
cannot qualify. No FG counters were nonzero. The new runner records verified
world entry, required end and pre-inspection boundaries, waits for the last
QPC batch, reports missing coverage and preserves the old settled metrics.
An exact adjacent-QPC interval crossing world entry is included conservatively;
inspection work is outside the scope. Freeze warnings inside the scope also
refuse the hitch gate. The 35 frame-analysis, 3 ladder-receipt and 30 gameplay
runner synthetic tests passed. No new gameplay or performance gain is claimed
by this measurement change.

### Independent CPU probes (same PGO executable)

The ranged sparse refresh walks only journal notes above a complete copied
range's stamp, revalidates that certificate under the copied-state lock, and
falls back to the unpruned dense planner if it disappeared. It never removes
a copy, barrier, or dirty-page check on the strength of an uncertified range.
The 256-case planner equivalence test and actual byte-copy test passed with
the switch both off and on. `VICTORY_REFRESH_RANGED_SPARSE=1` remains opt-in.

`VICTORY_PSO_READONLY_PROBE=1` isolates first-bind relaxed load-before-swap
and non-owning readiness probes; recording still acquires its original lease.
`VICTORY_DSTORAGE_CACHED_FILE_SIZE=1` isolates the open-handle metadata reuse
and retains per-request metadata failure handling when off or unavailable.
Both remain opt-in. The permanent/reloadable/refused readiness test and
DirectStorage open-handle lifetime test (both settings) passed; GPU/HLE
all-target Clippy passed with warnings denied.

The candidate was built in 3m45s with the retained Thin LTO PGO profile:
SHA-256 `b9464796e1a0f75051f8a84e4ecb0d385eeb085b29b6911a59214c098fe1c9a3`.
The compiler discarded nine stale PE counters and one executable allocator
counter; this does not vary between the same-binary arms. The player remains
untouched. The cache seed was copied from the candidate's prior cache, preloaded
in 35s, then warmed by a full world run. Every arm gets an independent clone
of that post-warm seed, not a cache modified by an earlier comparison.
The A1 clone preloaded in 5s.

| Capture | Whole QPC intervals | FPS | p95 ms | p99 ms | >50 ms | Max ms |
|---|---:|---:|---:|---:|---:|---:|
| probes-warm | 3216 | 36.01 | 38.6834 | 42.9421 | 7 | 140.9422 |
| probes-A1 (all off) | 3531 | 36.18 | 38.6712 | 43.0513 | 6 | 102.2444 |

Both have complete QPC evidence and zero FG counters. The warm run's 19 world
samples reported zero pipelines being made; A1 also had zero in the settled
window, but 355.6 dropped draws/frame at its worst settled sample. Neither
receipt is eligible for visual qualification. These are exploratory timing
comparisons with known omitted work, not a claim of full fidelity or a
promotable performance improvement. The unobserved tails to inspection
(536ms and 627ms) are reported, not silently counted as completed frames.

### Repeated control and compute preload coverage

The R1 refresh-on arm did not complete its measurement; its last logs
include a pending compute-pipeline wait. The repeated all-off A2 arm, with
the same executable and independent seed clone, completed 2098 gameplay
intervals: 21.2851 interval FPS, p95 33.6128ms, p99 41.3095ms, eleven
intervals above 50ms and a maximum of 20038.4306ms. The settled window
alone reports 32.7236ms p95 and one interval above 50ms. FG counters are
zero, but dropped draws reach 346.6/frame in a settled sample. Available
RAM falls to 2089 MiB and mean system page-ins reach 3454.6/s. A2 is not
a valid causal comparison with A1; the shorter p95 hides long freezes.

All three arm preloads considered 2835 records from the frozen book of
103465 entries. A2 logged eight ten-second waits on the same compute PSO.
That exact record was present before the arms ran but absent from the
seed's early, slow, heavy and refusal lists. The book contains 2734
complete single-compute records, of which 934 occur in the used list.
The newly implemented `VICTORY_PRELOAD_COMPUTE=1` adds the remaining
known compute cohort to both the offline compilation and library phases,
without changing live dispatch/wait policy. The inventory receipt includes
this policy, so an old used-only receipt cannot certify the expanded set.
The classifier and eight warm tests passed. This establishes a preload
coverage gap, not a proven scheduler fix or measured hitch reduction.
The option remains off pending actual library and gameplay qualification.

### Compute cohort experiment, first matched executable

The PGO build with the compute cohort completed in 3m47s. The retained
profile again discarded nine stale PE counters and one allocator counter.
The isolated executable SHA-256 is
`494c058f945c5a68b80aa348855da92b9a0507552c1fb2664a33636c1d818acb`.
Both arms use this same binary and independent copies of the original
frozen seed, with the three runtime probes off. All 25985 translated
shaders were found in the C1 cache. C1 considered 4635 title records
(4302 exact host names), stored 1696 new names, no failures; C0 considered
2835 (2612 host names), stored six, no failures. Thus the expansion adds
1690 distinct host names relative to C0, not 1800 distinct PSOs. C1 grew
the seed library from 226079472 to 469647412 bytes across six segments.
The extra mapped-file size is not a measurement of private commit.

| Whole gameplay | C1 compute on | C0 compute off |
|---|---:|---:|
| Preload seconds | 26 | 14 |
| Intervals | 3756 | 3671 |
| Native interval FPS | 37.08 | 35.45 |
| p95 ms | 38.4788 | 38.9687 |
| p99 ms | 50.8982 | 42.7075 |
| Maximum ms | 545.3261 | 98.8932 |
| Intervals >50 ms | 44 | 5 |
| Freeze warnings | 5 | 0 |
| Settled median working set GiB | 16.1918 | 12.0491 |
| Settled median private commit GiB | 22.0900 | 22.8936 |
| Minimum available RAM MiB | 2425 | 7465 |
| System page-ins/s mean | 1767.3 | 739.1 |
| Settled median draws/frame | 4413.5 | 5532 |
| Worst settled dropped draws/frame | 333.4 | 358.6 |

Both have complete QPC receipts and zero FG counters. C1 requested the
exact old compute timeout key (new entry in its early list), with zero
compute timeout warnings. C0 did not request that key, also zero compute
timeouts. Four C1 freezes involve waiting on graphics PSOs; the fifth
has no named phase. Initial system commit differs (19.0 vs 20.5 GiB),
and scene work, paging and working sets differ. The evidence is not
causal or a guarantee of eliminated compute waits. No default is promoted.
The C1 post-run cache is retained separately as a new exploratory seed;
subsequent arms must clone it, not update it in place.

### Exact SCC waterfall experiment

The first proposed SCC waterfall proof was not admissible: optimistic
VGPR copy propagation can equate a predicated move with its input even
for a lane that retained its old value. The revised experimental proof
requires raw SSA identity for the compared key, a width-matched direct
retry phi, a single preheader with actual EXEC initialization, exact
selected guards and preservation reads, no escaping loop scalars or
mask values, and no offset-only certificate replay. Raw/global/UAV
loads are excluded; explicit-LOD samples only in a shader without
stores/atomics. The synthetic resource/retry and direct pixel emission
tests passed, including DXIL validation and the different-key refusal.
The real offline corpus examined 512 graphics programs, resource-tracked
459, certified zero SCC loops, emitted zero and validated zero. The
tested change is archived externally and removed from production source
to avoid a pointless translator/cache change. Neither the earlier
guarded skip nor this synthetic success restores any measured draw.

The native RT compacted-size gap also remains: the staging slot
interception publishes a raw mapped qword, not a generation-joined
producer/readback/getter/allocation/consumer receipt. A private postbuild
receipt or a generic fence cannot prove the title's allocator consumed
the matching generation and extent. No OMM/RT enablement on that basis.

### Repeated control and combined CPU probes

Six arms used the same archived PGO executable, independent clones of the
C1 post-run seed, Series X, DLSS and FG off. The following are complete
confirmed-gameplay QPC receipts, not the settled-only windows:

| Arm | p95 ms | p99 ms | Maximum ms | Intervals >50 ms | Settled draws/frame (median) |
|---|---:|---:|---:|---:|---:|
| A3 control | 38.5415 | 42.2198 | 120.4440 | 4 | 5640.5 |
| A4r repeated control | 39.9049 | 45.0408 | 65.9672 | 9 | 5675 |
| R1 ranged sparse | 33.8051 | 39.5427 | 77.1397 | 2 | 4721 |
| P1 readonly PSO probe | 32.3103 | 37.2922 | 57.1644 | 3 | 4359.5 |
| D1 cached file size | 33.8615 | 39.4091 | 96.7436 | 5 | 4614.5 |
| ALL1 combined | 35.4979 | 42.9181 | 87.8654 | 15 | 4742 |

ALL1 has 4389 intervals and 40.60 native interval-throughput FPS; its
settled p95 is 32.7626 ms with no >50 ms interval there, but the integral
gate still fails. Its settled median private commit/working set are
22.5227/11.7785 GiB, minimum available RAM 7298 MiB, mean system page-ins
1682.63/s, final local/shared GPU memory 7.9189/2.5587 GiB. No visual
qualification: the log still records disabled structure-builder draws
and a missing host dispatch pipeline. No default is promoted on this data.

The external `compare-executed-work.py` joins complete five-second meter
windows to the anchored QPC intervals and compares actually executed draws,
list calls, lists, refreshes, landed pieces, mesh groups, barriers and
copy/readback bytes, rather than matching on time or FPS. Across 38 control
windows, with 10% per-count and 15% mesh/byte tolerances, the one-to-one
match counts are R1 1/20, P1 0/18, D1 0/20, ALL1 1/20. The two matches
have lower p95 but increased submit, list and refresh CPU time. These
proxies cannot certify identical shaders/scene work. The retained log and
script remain outside Git. No causal performance improvement established.

### Library readiness, actual driver operations and priority

The legacy name receipts grew from 2606 distinct names in the seed to 4302
after C1, then 4428 after A4r. All 1696 C1 additions remain in the latter;
the A4r preload took 5 s (126 additional names), ALL1 6 s. A name receipt
alone does not prove a future driver's LoadPipeline will succeed.

The new `preload --verify-library` checks exact known compute descriptions
using immutable library segments; no PSO creation/store fallback and no
dispatch submission. Exact successful driver loads and successful stores
are distinct outcomes. A v2 readiness manifest binds the name file to
the actual adapter LUID and complete certified segment content hashes;
missing, changed or truncated certificates fail closed. The readiness
inventory also binds to the manifest token. Legacy names remain warming
hints; migration attempts actual library loads before compiling misses.
The first direct debug verifier run accepted seven driver segments and
loaded all 111 of the 111 host names that matched existing receipts;
2507 of 2618 names did not match and did not load. That run omitted the
launcher's default environment layer and used a different build, so it
does not establish loss of the archived cache or justify rebuilding the
1696 PSOs. Repeating on a fresh C1 clone with all 342 logged effective
launcher variables (isolated cache/data/log paths and no game execution)
loaded all 2618 distinct compute host names, representing 2734/2734
title records, no unnamed or failed loads; 2618/2618 matching receipt
names actually loaded. The driver accepted seven library segments
(478661332 bytes). The verification took 21.65 s in debug; process
private bytes at completion were 3374129152, not gameplay RAM. This is
actual matching host identity despite the changed executable. No PSO
compilation or store fallback was available in the verifier. It does
not prove that every title dispatch binds the correct PSO at runtime.

Early used pipelines now take priority over expensive slow/heavy ones,
then optional extra compute coverage. Both warming and storage select
these same classes; grouping shared shaders may not cross priority
classes. This corrects the former omission of slow/heavy work in the
isolated used-only warming stage. No measured frame-time gain yet.

Clancy #3271 (`08ced49`): the call-stub port rejects empty stubs and
mismatched target bytes before allocation, checks executable protection
and instruction-cache flush, and reserves the relay slot only on a
successful target patch under the pool lock. Two focused loader tests
and loader Clippy pass. This is robustness, not a measured speed gain.

## Follow-up: exact recovery and persistence

The packed vertex IA differential exercised 4096 vertices on each of the
RTX hardware and WARP, comparing all 16384 channel bits per device. Two
actual refused vertex programs subsequently validated and created D3D12
PSOs with auxiliary pixel shaders. Neither establishes actual title draw
execution. CPU rectangle expansion is an additional unqualified path;
packed formats are not currently handled by its component reconstruction.
The switch remains opt-in. The proposed interleaved Wave32 min/max lowering
was not integrated: recomputing a reduction in a different active-lane
region is not exact, and helper-lane participation/result provenance is
not yet proved.

The PSO writer lease was exercised across separate processes: a live
exclusive Windows handle refused a concurrent warm with OS error 32;
the same command succeeded on release. This was an isolated empty cache,
not a simultaneous gameplay-reader stress test. Receipts now require
sorted unique names; writer initialization before the directory exists
cannot permanently cache a failed lease. A debug full-preload migration
attempt was stopped after 116s because the title scan was unnecessary for
the intended library test. The new explicit `preload --library-only`
reconciles the selected known PSOs without certifying shader readiness or
scanning the title. The original archived seed and installed executable
were not changed.

On the isolated effective-environment clone, `--library-only` reconciled
4771/4771 selected title entries (4428 distinct exact host names), with
4428 driver loads, zero new stores, zero failed or unnamed entries, in
71.02s including process startup. A second independent invocation took
3.52s, with all 4428 names already certified and zero loads/stores.
All seven driver segment SHA-256 digests were unchanged across both runs.
The manifest was newly published; this is restart reuse, not game timing.

Grouped write-watch queries and sparse landing patches have focused tests
passing. The new `VICTORY_SUMMARY_FUSED_SPANS=1` candidate combines the
first-touch front and full refresh span fold for eligible lists, retaining
separate first-refresh order and falling back for unsupported lists.
`VICTORY_LIBRARY_MAP_WRITABLE=1` retains a deny-write/share-delete mapped
input for the small writable library segment rather than copying it into
private heap memory; the test verified every old byte after two successive
replacements. In the retained ALL1 cache the exact eligible input was
9,013,920 bytes (8.60 MiB); that is a potential allocation avoided, not a
measured process-memory delta. Both new switches remain off by default.
The focused fold and file replacement tests, ten warm tests, loader/HLE
tests and Clippy for GPU/HLE/loader/app passed. No gameplay gain is yet
attributed to these changes.

Upstream #5129 storage tests pass; #5128 refusal now clears the caller's
lookup handle (ANSI/wide/null tests); #4970 closes the parent's inherited
handle duplicate after spawning; #4359 confines title DLL resolution to
the canonical title directory and normalizes current-directory aliases.
These changes have focused validation, not a new gameplay result. #5233
strict GFX END validation is deferred until the actual title movie is
available for compatibility qualification, rather than risking loss of
the prompt replacement. No new dependency is required.

ALL1's fifteen >50 ms intervals were located, but the three retained
flight traces do not have enough valid QPC/TSC anchors to identify exact
causes. The early five-second region has no reported PSO wait; a later
22ms graphics PSO wait is a possible contributor, not proven attribution.
Only one comparable workload bucket out of twenty was found against A4r;
its normalized list/submit/notes/refresh costs increased. Future matched
captures should enable the existing `VICTORY_FLIGHT_QPC_ANCHOR=1` and retain
the full entry-to-end interval. The native 16.667ms p95, zero-hitch and
complete fidelity goals remain unfulfilled.

The RT placement reservation now retains the observed release journal
before the guest allocator range lookup, promoting the original epoch to
a recording ticket only after placement. An older refusal cannot retire a
newer recorded or pending destination. Both focused ABA tests pass; no
new wait or lock across the guest lookup is introduced. This does not prove
unobserved guest allocation incarnations, post-submit reader lifetime, or
exclusive ownership of the staging write read by the title getter. Native
RT/OMM remains unqualified.

The packed draw diagnostic now retains the same prepared host PSO owner
through the physical direct/indexed call, bounds real IA views, and joins
a bounded per-recording ticket to native list execution, normal signal,
and fence settlement. The focused rejection of pending/device-removed
fence values and Clippy passed. No indirect/merged/async execution or GPU
index contents are certified by it, and CPU-expanded packed rectangles
are excluded. Actual gameplay receipts remain necessary.

### PGO persistence/refresh v2 ladder

One isolated PGO executable was built with the unchanged archived profile;
LLVM rejected stale control-flow counters in nine PE functions and one app
function. The installed binary was not replaced. A0, G1 and N1 each used
an independent clone of the reconciled library and the same Series X,
1440p, LOD 1, DLSS performance and FG-off configuration. Full title
preload was deliberately avoided; compute library preload remained on.
The flight QPC anchor was enabled. G1 enabled grouped notes, sparse
landing, fused spans and writable-library mapping; N1 enabled grouped
notes alone (including the notes floor/max query path).

| Arm | Complete anchored intervals | Native interval FPS | p95 ms | p99 ms | Max ms | >50 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| A0 | 2845 | 35.22 | 39.7399 | 44.3907 | 147.8741 | 10 |
| G1 | 3688 | 41.23 | 35.1037 | 41.8984 | 101.8800 | 9 |
| N1 | 3344 | 40.39 | 34.4492 | 41.5789 | 99.2156 | 7 |

All three receipts cover verified entry through the last anchored frame,
with zero required-end gap. The unobserved tails before inspection were
23.5 ms, 1027.3 ms and 921.4 ms respectively, not certified gameplay.
None satisfies the integral p95 or zero-over-50-ms gate. N1's settled
window alone had a maximum of 41.8 ms, which is not a zero-hitch receipt
for the integral interval. No capture crashed.

The strict executed-work comparison found zero G1 matches (16 complete
windows vs 14 control windows); settled median draws were 4289 vs 5608.
List/submit normalized costs increased, while compare cost decreased.
N1's host meter publication was displaced by approximately one second
from the frame meter and yielded no complete comparable windows under
the same 50-ms publication criterion. Do not widen that criterion or
silently join different workload windows to manufacture a gain.

Correction: the frame-rate logger and host meter do not reset the same
counters. The host meter resets approximately every second and prints its
full line every five seconds; nearby emission timestamps do not certify a
shared five-second interval. The old comparison therefore cannot be used
as a workload/latency join. A publication-local comparison replaces it,
with operation-count proxies only for historical captures. New host meter
markers carry the actual present QPC start/end and raw counters from the
same reset, independently of logging cadence. Worker counter samples still
do not certify identical GPU shader work or precise worker execution times.

| Arm | Working set GiB | Private GiB | Commit GiB | VRAM GiB | Shared GiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| A0 | 12.4085 | 11.5209 | 22.6671 | 7.9508 | 2.5299 |
| G1 | 12.4141 | 11.5392 | 22.7717 | 7.7835 | 2.9159 |
| N1 | 12.2653 | 11.3193 | 22.9130 | 7.9129 | 2.8300 |

These are post-window snapshots, not controlled memory deltas. No new
performance switch is promoted by these captures. External evidence is
retained in the three v2 capture directories and compare-v2 reports.

The actual native RT readback investigation also identified a dedicated
eight-byte title allocation, a staging-to-readback copy keyed by the
batch's compact ordinal, and a getter of the same resource and offset.
The wrapper can rotate command lists, and the original allocation and
resource-visible address can differ. Retaining a COM resource alone does
not pin its separately owned title allocation. A lazy-shadow CPU copy
could precede the GPU producer; this remains a hypothesis requiring an
ordered production receipt. Fixing this path requires actual ownership,
alias, writer, rollover, release and getter coverage, not a guessed size
or additional global synchronization.

After the v2 captures, `VICTORY_MARKS_INTERVAL_SPLIT=1` was integrated as
an additional default-off candidate. It merges clipped full-byte coverage
and shared-piece intervals and emits contiguous runs through the same
mark assignment and comparison path, rather than searching both streams
for every piece. Input validation and the full-range lookup now occur
once per copy, with legacy fallback for unsupported inputs. The retained
ALL1/A4r observations involved roughly 11.3k visited pieces per frame;
this is work eligible for reduction, not measured CPU savings. Both
focused tests passed (including 1000 randomized differential cases,
skewed partial pieces, duplicates and invalid input refusal), as did
GPU all-target Clippy with warnings denied. This change is not included
in the archived v2 PGO binary and has no gameplay qualification yet.

### Follow-up: repeated control, exact EXECZ recovery and PSO work

The independent v2 A1 control has 3227 complete gameplay intervals,
40.55 native interval FPS, p95 34.1754 ms, p99 39.4659 ms, maximum
56.139 ms and five intervals above 50 ms. Required end gap is zero;
the unobserved inspection tail is 6.375 ms. It is faster than G1/N1
without those switches. Its final working set/private/commit/local/shared
memory is 12.0053/11.1450/22.7610/7.9116/2.7997 GiB.
The corrected historical comparison has 76/76/85/78 host publications
for A0/A1/G1/N1, 15/15/17/16 full operation-count samples. It matches
G1 and N1 to A1 in 14 and 11 approximate workload buckets respectively,
but the normalized costs vary in sign; there is no causal frame-time
or memory gain. No switch promotion is based on these observations.

The new Wave64 graphics mask-phi rule proves the raw two-word SSA join
is consumed only by ORN2/AND with the identical tested EXEC. Only the
direct EXECZ incoming edge has its otherwise unmaterializable mask
replaced by false, which cannot affect that consumer. AND may use either
operand order and the join may contain an independent scalar load/wait
prefix, with no EXEC writes or other raw uses. Changed EXEC and escaping
phi values fail closed. Both synthetic rule suites passed. Six previously
rejected actual programs (five PS, one VS) translated, structured, emitted
DXIL, passed the validator and created six offline PSOs with auxiliary
stages. All six have zero opaque-mask operations. The correction is
opt-in (`VICTORY_EXECZ_MASK_PHI=1`); actual effects and paired title PSOs
remain unqualified. The earlier zero-admission SCC rule was not revived.

The packed rectangle regression passes on NVIDIA hardware and WARP:
three corner permutations, direct/indexed and counted indirect draws,
nonzero base/start/argument/count offsets, analytic RGBA32F output and
bit equality across command forms. Packed inputs require the exact
VS-output rectangle GS; unsupported CPU reconstruction is not claimed
as recovered. Packed indexed and indirect draws retain the same PSO owner
through preparation and physical recording; held/merged packed indirect
runs are excluded. Actual title executions still need qualification.

The PSO scheduler avoids slow-lane metadata lookup where it cannot affect
the request or queue state, and avoids a redundant DONE notification when
the result is already published. The immutable Arc segment snapshot
avoids allocating a new segment vector for each driver load; rotation
retains the same order and exclusive write lock. These are unconditional
work eliminations, not demonstrated FPS improvements. Scheduler tests:
44 passed, one explicit hardware probe ignored. Library tests: 11 passed,
one counter test failed due to unrelated parallel increments of global
counters; the corrected isolated-counter test passed. GPU, shader and app
all-target Clippy with warnings denied and debug build passed. No driver
lookup or wait policy is skipped.

Remaining upstream #5312 now treats whitespace-only log overrides as
absent, preserving explicit nonempty invalid values; focused test passed.
#4355 already has the required cache durability/empty checks. Exact
objects for several residual rows were unavailable; no guessed ports.
Logical R2/R4 page identifiers alone do not demonstrate duplicate physical
backing: the existing section reservation and commit code already excludes
covered native pages.

The RT allocation investigation finds that the eight-byte dedicated
readback has an owned raw allocation separate from the COM resource.
The existing retirement queue uses a different allocator selection, so
deferring its raw free there is not valid. A possible production seam is
replacement of the allocation only at the uniquely scoped constructor,
preserving the original ownership flag, initialization and destructor,
with corresponding free interception and allocation lifetime retained
through the real typed copy. The compatible address/heap/alias ownership
proof is still missing. No RT/OMM behavior is enabled from this analysis.

The v2 isolated sparse-landing S1 arm has 2600 complete intervals, 33.47
native FPS, p95/p99/max 40.7085/47.8896/104.4327 ms, 19 intervals over
50 ms, no crash and zero required-end gap. The final 597.73 ms to
inspection is not certified. This is not a gain over the repeated
control, and sparse landing remains opt-in. Neither the faster control
nor this arm establishes identical scene work.

The nested EXECZ extension proves identical raw paired SSA through MOV,
saved EXEC results and every incoming forward-only phi edge (bounded
proof; no loop-carried equivalence), and adds NAND with the same tested
EXEC. The positive AND/NAND and wider-restoration refusal tests pass.
One additional real PS emitted, validated and created a PSO; one real
VS structured without opaque masks but stopped at a descriptor outside
the heap. Thus seven real programs have completed the offline admission
gate, not eight. The VS appears to require the existing paired-heap
layout retry, which the stage-census CLI does not exercise. Do not infer
runtime admission without testing that actual path.

The two-target packed qualification now records a bounded, private
pipeline-statistics query around the exact physical draw, with separate
64-ticket budgets, no recycled query slots, same owner through binding,
normal queue Signal success, completion and device-health checks. Replay
and unsupported async execution refuse invocation attribution. The real
hardware fixture reports IA/VS 3/3 for direct and 6/3 for counted indirect
on one list with two distinct PSOs. Fifteen packed-filtered tests passed;
the separate ignored hardware fixture passed explicitly. The external
receipt checker has 15 passing synthetic tests. An indirect query can
certify positive VS invocations for its physical ExecuteIndirect, not
each GPU-generated record or input index; actual gameplay targets and
visual equivalence remain separate gates.

The mandatory deferred-step walk no longer acquires a separate summary
just to count steps. It borrows matching cached counts under its existing
guard or counts in the walk already required; missing/stale summaries
need no extra construction. The retained ALL1 count is 229 deferred
walks/frame. The exact eligibility of individual lists is not measured.
The new stale/absent/valid regression and GPU/app all-target Clippy pass.

## PGO v3 and actual packed qualification attempt

The separate v3 release build with the existing profile completed in 3m54s;
LLVM discarded stale counters (nine PE functions, one allocator function).
The installed executable was not replaced. The isolated v3 library-only
warm reconciled 4,771/4,771 entries in 17 s: 4,428 previously certified exact
host names, no driver reloads, no newly stored entries, no failures or
missing host names. This is persistence evidence, not a new driver probe.
The complete effective environment has packed and EXECZ enabled.

F1 used an independent clone of that seed, both exact packed target hashes
in the environment, no additional performance candidates, and frame
generation off. Its receipt checker accepted the executable identity
and gameplay boundaries but found zero recorded tickets for either target
(exit 2); no device-removal markers, global errors or allocation failures.
Thus the synthetic hardware evidence does not establish actual title
invocation or recovered visuals. There is no basis to enable the switch by
default. Target selection, pipeline eligibility and draw occurrence need
separate evidence before repeating the same route.

F1 integral: 3,053 complete QPC intervals, 41.9063 interval FPS,
p50/p95/p99/max 23.9212/32.5065/36.8497/232.708 ms, one interval over
50 ms (also over 100 ms), zero required-end gap, 491.9276 ms unobserved
to inspection. The 30-second settled window has 1,268 intervals, p95
32.033 ms, p99 36.6012 ms, maximum 45.7643 ms, zero over 50 ms. There
were no reported freezes or crashes. Post-window WS/private/commit/local/
shared 18.8472/10.7431/21.9567/7.4306/2.3987 GiB. This is not a causal
comparison with v2 or a full-fidelity qualification.

## Repeated v3 control and further exact changes

The first v3-A0 attempt did not start a game: a single argument was
split into characters by the PowerShell/Bash handoff. Its directory is
retained but excluded. A0r used the same archived v3 executable and an
independent clone of the original warmed seed, with no performance
candidate enabled and packed draw receipt logging disabled. Integral:
2,805 complete intervals, 38.3383 FPS, p50/p95/p99/max
25.6169/37.4505/44.3394/97.2217 ms, 16 over 50 ms, zero required-end
gap, 485.7657 ms unobserved to inspection. Settled: 1,158 intervals,
38.616 FPS, p95/p99/max 35.0908/41.237/51.642 ms, one over 50 ms.
Post-window WS/private/commit/local/shared 12.026/11.0794/22.2801/
7.7413/2.4275 GiB. No crash or freeze warning. The controls do not
establish equal workload or a causal speedup.

All 16 A0r hitch intervals were anchored by frame QPC, but every
retained flight trace ends before the first gameplay hitch. F1's sole
232.708 ms interval likewise falls outside the retained flight traces.
The exact responsible operation remains unidentified. F1's reported
360260 us cumulative mip staging allocation maximum precedes that hitch;
it motivates a separate allocator-lock experiment, not an attribution.
The original two packed refusals occurred at boot before world entry;
neither title draw demand nor full graphics PSO companion identity was
proved. F1's newly appended book/refusal rows contain neither target.

Two further distinct real pixel shader containers with identical
executable semantics now translate, validate DXIL and create an offline
test pipeline. The rule eliminates only a missing preserved half of an
unguarded adjacent complementary mixed-FP16 write pair in the same
block, with exact EXEC SSA equality and the second write as the first's
sole reader, excluding arithmetic source overlap. Regression includes
refusals for same-half, intervening use, self-read and EXEC change.
This raises offline admission to nine real EXECZ/FP16 containers, not
including the separately recovered VS that still lacks validator/PSO
certification. Its retained translated cache entry independently proves
the paired heap retry emitted a VS, not merely a cache hit.

The front refresh plan now avoids the extra deferred-length lock walk
when summaries suffice. Its fallback preserves the inclusive 4096
threshold without overflow. The unreachable mapped RT slot shortcut
and empty global mutex probe are removed, leaving ordinary copies and
real GPU staging writes intact. This does not restore RT. All three
new directed tests, GPU/shader/app all-target Clippy with warnings as
errors, debug build, and the two-container offline DXIL/PSO gate passed.
The installed executable and archived v3 are unchanged.

M1 (interval-split marks alone, archived v3, independent clone): 2,508
complete integral intervals, 34.1695 FPS, p50/p95/p99/max
29.201/39.9787/45.735/88.4493 ms, eight over 50 ms. Required-end gap
zero, 90.8474 ms unobserved to inspection. Settled: 1,066 intervals,
35.5255 FPS, p95 38.3617 ms, max 56.8128 ms, two over 50 ms.
Post-window WS/private/commit/local/shared 11.9539/11.0068/21.8418/
7.4627/2.1989 GiB. No crash. All eight hitch QPC endpoints lie beyond
the retained flight traces. Same-publication operation-cost proxies
are in the private A0r-M1 comparison; they do not certify identical
work. M1 does not qualify for default enablement.

## Further shader recovery, real staging ownership and v4

The production translator diagnostic reproduced the real nested heap-pair
and BFM64 retry and emitted, validated and created the offline PSO for the
previously unresolved VS. Its raw DXIL is not byte-identical to the older
cache artifact. The PC-relative constant-table VS, with exact BFE/shift
alignment and descriptor/code bounds, also validated and created a PSO.
The new per-dword ordinary SGPR XOR64 cancellation preserves exact raw
SSA identity through three-XOR pair swaps; it admits one additional real
PS through production translation, DXIL validation and offline pipeline
creation. The clobbered-half counterexample and origin regression passed.
The retained manifest contains 12 such recovered containers plus two
packed containers. None of these counts establishes gameplay restoration.

Production staging/detiling now has opt-in exact active-row zero-fill
elision, outside-lock growth, and allocation-free grouping of already
placed slice footprints. The dirty-padding, original/relocated byte and
grouping-order tests passed. The relay positive-key range walk replaces
per-piece membership searches without altering the positive union, range
order or clipped bytes; differential test passed. In F1 one publication
reported 11,099 compared and 626 fetched pieces/frame; these are not the
exact number of searches removed. No measured timing gain claimed.

Actual PostSlot staging CopyBufferRegion retains its own typed source and
destination shadow through recording lifetime, with COPY_DEST->COMMON
normalization before later reads and private post-buffer state restored.
The isolated RTX test passed same-list and same-execute-group two-list
reads of two qwords (0.22s); it does not prove title allocator incarnation,
exclusive writer, getter or actual BVH execution. Candidate-side effects
and first-hit/instance-dependent material semantics remain OMM blockers.

Canonical effective PSO identity and schema-1 workload receipts passed
six identity tests, four receipt Rust tests and six external parser tests.
Receipts count selected native title operations, bind/copy quantities,
exact PSO digest and submitted list occurrences with multiplicity; they
explicitly exclude GPU completion, dynamic resource contents, helper
streams and actual GPU-generated indirect argument values. The external
integral frame exporter reproduced all 2,508 M1 intervals (including the
crossing entry) without missing anchors. The next schema is designed to
join normal direct-fence completion separately, not claim GPU timestamps.

All-target GPU/shader/app Clippy and debug build passed after XOR64 and
relay changes; the subsequent RT hardware test and Clippy passed. Isolated
PGO v4 built in 3m57s with the retained profile; ten stale function-counter
warnings (nine PE, one allocator). The installation hash is unchanged.
The v4 independent seed reconciled 4,771/4,771 library rows in 17s, 4,428
previously certified names, zero new stores or failures. The 14 exact
offline containers were warmed successfully in that seed. F2 is a separate
packed provenance capture (synchronous logging), not a clean speed arm.

## V4 integral controls, submission dependencies and targeted PSO reuse

Independent copies of the same v4 warm seed and title save, FG off. H1
is a diagnostic arm with detailed workload and hitch tracing; F2 is
provenance-only. A3 uses a learned copy of A2's cache, not the same initial
cache. None of these observations establishes full image equivalence.

| Capture | Integral intervals | Native interval FPS | p95 ms | Max ms | >50 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| F2 | 2948 | 39.72 | 35.73 | 86.22 | 13 |
| H1 | 2488 | 32.88 | 41.17 | 92.74 | 14 |
| A2 | 2350 | 32.00 | 35.34 | 11773.63 | 5 |
| Z1 (staging no-zero only) | 3115 | 39.87 | 34.97 | 548.57 | 6 |
| A3 (learned cache) | 3558 | 36.00 | 39.05 | 79.76 | 3 |

All five integral receipts are complete through their last anchored
interval, with no required-end gap. The unobserved inspection tail is
separate (H1 12.48ms, A2 715.82ms, Z1 0.054ms, A3 1315.28ms). The A2
settled window max of 47.4ms must not be substituted for the integral
11.77-second in-process freeze. Its watchdog confirms pipeline waits and
missed dispatches/draws. Several PSO creations took over ten seconds;
hard faults and low physical-memory headroom coincide, not proven as the
sole cause. Exact A2/F2 affected title keys are retained privately.

The independent A2 cache copy was targeted to eight affected entries.
All eight had exact book records. Library-only preload selected exactly
eight, actually reloaded eight distinct host names from the driver,
stored zero new names and reported no failures in 3s. Its original
early/slow/heavy metadata was restored before cloning for A3. A3 had no
watchdog freezes and zero intervals over 100ms, but its p95 is worse than
A2 and three intervals still exceed 50ms. This is encouraging reuse
evidence, not a causal guarantee or sustained-performance pass.

Z1's final cumulative mip staging counter reports 6,023,869,952 bytes of
zero initialization omitted, with 117,357 pooled uploads and 45 fallback
attempts. This is eliminated logical writes, not 6GB of allocation or OS
reclaim. No experimental switch is promoted on this non-repeated pair.

H1 retains actual anchored gameplay hitch traces. Its 92.7414ms frame
includes 86.07ms union of submission-lock holding and 63.93ms nested
title-bytes-under-flight-writes work; relay card landing overlaps 79.82ms.
The intervals must not be added. The stale-page spread is not a GPU fence
wait; a different 56.155ms frame includes a list thread's actual sync
settle while holding the submission lock. Neither supports dropping
synchronization. Previous ALL1/F1/A0r/M1/F2 traces cannot retrospectively
establish their exact hitch causes. The serial stale-page result fold now
removes only private per-page result slots/locks and atomic stop in the
already serial branch, retaining page order, shared budget and publication.
Its two exhaustive/prefix regression tests passed. Runtime cost unproven.

The H1 schema-1 receipt stopped at capacity after 53,760 complete groups
and 262,136 title-list occurrences. There are no explicit gap rows, but
only 907/2,488 integral intervals are eligible for selected command
metadata. The next schema adds normal direct-fence completion observation,
with async, rescue, failed signal, ambiguity and incomplete coverage
excluded. It is compiled; real qualification is still pending. It does
not certify resource bytes, GPU indirect contents or GPU timestamps.

The fixed-CBV scalar compare certificate recovers a further actual
Wave64 vertex container: production emission, DXIL validation and offline
PSO creation all succeeded. The conservative copy-origin fallback advances
another real refusal to a missing descriptor, not an admission. The count
is now 15 offline-qualified containers, including two packed ones. The
new recovered-stage proof requires exact container/effective DXIL and
positive stage-specific invocations after the normal fence. Its tests pass;
real draws remain unproven. F2 found no requests/builds/draws for either
exact packed target. Private stock association identifies two distinct
transform families and eight registered deferred pipeline combinations,
not a scene demand or interchangeable container. A bounded family
provenance mode now distinguishes exact stock, exact piece and alternate
containers; format/identity tests pass. No RT/OMM enablement or visual
fidelity claim follows.

The conservative copy, uniform-SCC certificate, recovered-stage identity,
terminal texture receipt, bare executable path policy and serial/family
provenance tests pass. GPU/shader/core/app all-target Clippy passes. The
residual upstream REVIEW set has 40/40 classified entries, including
deferred and inapplicable cases; classification is not implementation or
runtime qualification. The installed player and earlier archives remain
unchanged. The full integral 60 FPS, p95 <=16.667ms, zero >50ms and fidelity
gate remains unmet.

### PGO v5 reconciliation and live packed identity (12 December)

The archived v5 release and PDB were verified; the build completed in
4m00s with nine PE and one allocator profile-hash warnings. The installed
player remains unchanged. An independent copy of the learned A2 seed
translated all 15 previously qualified containers under the new translator
fingerprint (15 new translations, zero refusals, 12.8s). Library-only
reconciliation selected 5,035 title records: 4,613 distinct host names
were actually reloaded by the driver, eight were previously certified,
zero were newly stored, zero failed or lacked a host name (49s).

F3 used v5, synchronous family provenance, FG off and an independent
cache/save clone. The diagnostic located two alternate piece containers:
each received three live graphics-piece requests at boot and one later
live-other request before world entry, all successful handouts. The
packed-input switch changes the reconstructed input signature: it adds
two previously omitted uint4 rows per container, 79 bytes in each case.
The private deterministic reconstruction matches both exact live digests;
native program parts and output signatures remain byte-identical. Both
new live-format variants emitted production DXIL, passed validation and
created offline PSOs with v5. They are variants of the two previously
counted packed shaders, not two additional distinct recovered programs.
There are no matching build, lookup, physical draw or completed invocation
events in F3. Successful handout is not effect restoration. A subsequent
exact-target capture must select the live-format digests, not the old
pre-correction container digests. All identities remain private.

F3 integral gameplay: 2,761 intervals, 35.170 native FPS, p95 41.2508ms,
p99 52.4327ms, max 102.3507ms, 38 intervals over 50ms, no watchdog freezes.
The required-end gap is zero; the separate inspection tail is 12.89975ms.
The settled window (1,094 intervals, p95 37.793ms, max 60.602ms) is not the
acceptance gate. Synchronous provenance/logging makes this a diagnostic
arm, not a clean performance control. The final memory snapshot was WS
12.1319, private 11.2519, commit 22.6279, local 7.7873, shared 2.7178 GiB.

F4 repeats the boot/preload route with the exact live-format targets and
the correction enabled. Its separate preload completed 5,035/5,035
library records with 4,621 previously certified names, zero physical
reloads, zero stores and zero failures. It must not be counted as another
driver reload. Gameplay completed below; positive invocation qualification remains pending.

F4 finalized: 2,711 integral anchored intervals, 32.382 native FPS,
p95 42.9436ms, p99 49.8775ms, max 167.57ms, 27 over 50ms. Required-end
coverage gap zero; inspection tail 960.97625ms. Eight exact live-format
requests and successful handouts, zero matching translated or executed
draws/positive completion. F4 is diagnostic, not clean control. Do not
repeat the same boot-only route as proof of packed restoration.

Current tree (post-v5): integrated bounded V2 admission/draining and exact
indirect positive link, Wave32 CFG unspill, local uniform CBV SCC region,
compact descriptor keys v2, shared stock backing/single-flight and linear
stale-note merge. Twelve focused shader/GPU tests passed before additional
patches. Debug build completed in 39.55s. Real VS local SCC region emitted
production DXIL, validated and created offline PSO (one additional program,
16 distinct offline-qualified programs total). The real PS previously
refused at descriptor 0x8d60 now fails at 0x2fc (wave-wide branch where not
every lane runs); no claim of PS recovery. Combined translate exit 1.

Additional integrated patches: bounded owned watch-answer reuse using
existing scan-reuse switch; in-place first card-run vector adoption under
VICTORY_UNDER_MOVE_RUNS; opt-in actual async link signal/retire proof with
explicit direct Host ambiguity and no extra GPU synchronization; opt-in
packed record-time owner lifecycle trace, distinct from execution proof.
Rebased the overlapping helper insertion without changing behavior. Git
diff --check passed. Six additional focused tests and all-target Clippy passed in session 1715; no runtime benefit or full workload coverage claimed.

A5/Z2 archived v5: independent cache clones and save roots, same executable,
FG off, provenance/workload receipt disabled. A5 2263 integral intervals,
32.378 FPS, p95 42.4786ms, p99 48.1966ms, max 100.9088ms, 13 >50ms.
Z2 no-zero 2521 integral intervals, 34.685 FPS, p95 42.0677ms, p99
52.6532ms, max 85.2831ms, 35 >50ms. Both complete through required end;
inspection tails separately 758.39305ms and 540.24115ms. No crashes or
watchdog freezes. Z2 113568 pooled uploads, 64 fallback attempts, and
5810267648 cumulative logical zero bytes skipped. This repeats actual CPU
write elimination, not resident memory reclaim. Scene work equivalence
unproved; no default promotion given worsened hitch frequency. A5 and Z2
flight trace QPC spans end before all integral >50ms intervals, so no causal
attribution of these hitches to sampled phases. Neither passes target.

Pending v6 integrated after Z2: packed exact query-ticket/owner/PSO/root
identity join and lifecycle regression; bounded opt-in movement diagnostic
with camera translation receipt (not proof of avatar movement), not a
rotating control; V2 later normal same-direct Ld signal/healthy observation
binding for completed direct-only jobs, preserving rescue ambiguity and
admission cutoff. No extra GPU signal or wait. Tests pending session 66772.

## v6 integral controls and v7 preparation

The archived v6 executable and isolated retained profile were preserved and
verified by hash. Independent cache/save clones used Series X, native FG off.

| Capture | Integral intervals | Native FPS | p95 ms | Max ms | >50 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| W1 (full receipt, hitch diagnostic) | 2371 | 30.549 | 44.6023 | 108.9349 | 25 |
| F5 (packed and movement diagnostic) | 2332 | 30.242 | 43.9182 | 116.5569 | 33 |
| A6 (clean reference) | 2479 | 31.690 | 43.1110 | 163.6161 | 24 |
| Z3 (W1 instrumentation, mip no-zero only) | 2536 | 33.983 | 42.4532 | 523.2682 | 37 |

All four complete the required integral interval coverage. W1/F5/Z3 V2
selected direct physical submissions are fully attributed/completed for the
integral intervals, with respectively 24/14/13 unobserved groups outside
that attribution. Helper queues, actual indirect arguments/invocations and
resource equality remain unproved. W1/Z3 strict and coalesced signature
comparison has zero matched units at every tier; no workload-normalized
speedup established. A6 has no full workload receipt by design.

F5 again had eight exact requests and successful title handouts, but no
positive execution receipts or matched record-time owner events. The five
input phases do not establish avatar displacement; the camera diagnostic
logger was not enabled in this runner. Screenshots show a changed indoor
viewpoint only. No packed visual restoration claim. The new separate v7
runner enables the camera diagnostic target; v6 controls remain unchanged.

Z3 skipped 6,641,506,816 cumulative logical zero bytes, 118372 pooled uploads,
75 fallback attempts. Two watchdog world freezes: pipeline waits of 500ms,
one dropped draw in the first freeze; three late title keys preserved
privately, absent from prior seed early/slow/heavy lists. Frame 5317's
523.2682ms QPC interval contains 509.59ms union of list-1 translation,
including one 501.46ms span. Second 519.1099ms interval not fully covered
by retained trace anchors. Low physical/commit headroom coincides; exact
worker/driver subphase not established. Mip no-zero stays off.

Integrated after F5: broadcast SCC data, borrowed send runs, immutable
landing edges, zero-mark early exit and invalid readback owner dedupe.
Broad GPU tests initially 1497 passed, 60 ignored, 2 failed: subprocess
landing marker and mesh library test with no writable isolated cache.
Both corrected and isolated tests passed. Mesh test checks the returned
PSO load result, not the global counter. Full suite not yet repeated.

After Z3: adjacent EXECZ clips, exact uniform half SCC, RT post receipt
revocation on failed/rescued signal, scalar BCPack record fusion and front
span owner index reuse. Focused regressions passed. Uniform-half fixture
uses the actual literal operand form; no proof weakening. Production
broadcast SCC recovered two real VS containers; uniform half SCC recovered
one real PS, all three emitted, validated DXIL and created offline PSOs.
19 distinct offline-qualified programs across the retained manifests.
Adjacent EXECZ target still refuses at an earlier opaque mask (0xc10);
separate cache-keyed opt-in extension, off by default. No live restoration
established. Rejected cooperative donation due to actual budget exhaustion
non-equivalence; rejected broad physical streaming memcpy due to writable
residency and kernel-copy failure semantics. No speculative synchronization.
The front-index candidate eliminates a second owner walk/hash table only
where the retained full-span index covers current nonempty ranges; fallback
preserves legacy fold. BCPack fusion is scalar BC1/3/4/5 only, retains cap
and failure publication behavior; actual path exposure still unmeasured.

All new experiments remain off pending appropriate measurement. No physical
RAM/VRAM reclaim or sustained 60 FPS qualification inferred from logical
work elimination, offline pipelines or test results. No installation/push.

### v7 candidate, targeted PSO reload and guarded A7 attempt

The isolated retained-profile release build completed successfully in 4m52s. The archived v7 executable SHA-256 is `FA80BC19DB2E2CCFA19E139FC8C865739EC50A2F65F0B3B2AFF1D01C4110E017`; PDB `3EF6E17B87362D14785102F422ED7CBEB46190CF0FFA65B60E5464A7BA1F86CB`. Both retained and original profiles match `42DEA466704D31EBDF9CB5CF238107358B7BB3FC746B80CB866248C7409D599A`; archived v6 remains unchanged. Some old profile counters were rejected for control-flow hash mismatches: this is retained-profile PGO, not fresh training.

The v7 seed was cloned from Z3's learned cache (141231 files, 6695599511 bytes), with five catalog/list hashes checked. Exact late keys `8c13dc3cb0201be005178fd05600cb03`, `93ee3ce01aefa3bef0f6f1de64e07c01`, `d268c331a1ab500566d1a76648cb0580` were selected in the private clone. Prior receipt files were preserved separately and not used as reload evidence. `v7-targeted-preload.log` proves three actual driver reloads, zero new stores, zero previously certified, zero failed/unnamed. All three were mesh/pixel PSOs. Early/slow/heavy lists were restored byte-exact; old receipts remain archived, not restored over potentially changed segments.

A7 (`v7-A7-clean-1212-1427`, exit 1) was stopped at 56 seconds by continuous foreground/process identity guard after successful initial acquisition. No confirmed world entry; menu/loading 60 fps is invalid for the target. No performance baseline or default promotion. Game PID exited and capture lock cleared. Browser was foreground with recent user input, so no automatic reacquisition. Preserve the failed capture and its cache as evidence, not as seed input. Next independent baseline must use a fresh clone and a distinct arm name.

The subsequent local mask-select SCC certificate is opt-in (`VICTORY_LOCAL_MASK_SELECT_SCC=1`), with its exact synthetic regression and Clippy passing. Production on the actual `1e27dc9f6c732039a8848b6203a858dc8be557b8145d8801804635ed90889307` PS nevertheless refuses at `0x1418` (lane mask read as data); zero emitted, validated or created. Do not count it as recovery or repeat without new evidence. The 19-program offline manifest remains unchanged. The v7 executable predates this experiment. RT destination admission remains external only: same-list receipt/lifetime proposal does not yet prove cross-list producer execution and exclusive destination write ownership.

Full GPU recheck after both earlier test corrections and subsequent changes: `cargo test --locked -p victory-gpu --lib` finished with 1502 passed, 0 failed, 60 ignored, exit 0 (v8-gpu-full-recheck.log). No active game/build and no capture lock at final verification; foreground browser had input 20 seconds earlier. No forced reacquisition.
