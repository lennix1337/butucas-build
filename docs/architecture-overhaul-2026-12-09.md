# Native translation architecture: migration plan

Status: incremental overhaul, not a performance result. Reference: LarpCity
v1.3.0 and its audited successor commits; local starting point `26bcaab8`
plus the existing uncommitted experiments. The title remains native x86-64.
The objective is native p99 <= 16.667 ms at the requested Series X quality,
without frame generation, omitted required work, or lower graphics settings.

## 1. Why the current architecture needs to change

The baseline `nativep99-pgo-checkoff-1209-1456` is 26.6 / 34.9 / 39.8 ms
p50/p95/p99, 749 intervals and 37.43 base FPS. Reducing the p99 to 16.667 ms
requires a 23.13 ms (58.1%) reduction; reducing the median requires 9.93 ms.
The intrusive 1500 trace is not a performance control. Its joined submission
p95 is 19.42 ms, refresh ahead 12.25 ms, spreading 12.07 ms, own refresh
5.92 ms, asking 3.09 ms and landing unions 16.13--17.87 ms. Ten sampled GPU
bins report about 21.65 ms/frame of title-kind work; that is incomplete GPU
attribution, not full GPU busy. These durations overlap; do not sum them or
infer an achievable gain from their sum. See [measuring.md](measuring.md).

The release audit [larp-130-review-2026-12-09.md](larp-130-review-2026-12-09.md)
covered 59 release commits and 20 subsequent non-merge commits. Many were
already equivalent or reliability fixes. The expensive differences were not
portable as individual patches. Specifically, LarpCity's `descriptor/stage.rs`
uses global staged views, immutable index vectors and recording serials;
`heapfeed.rs`, `wcheap.rs` and `copyback/readbacks.rs` separate known producer
and readback ownership; `queues.rs` and `barriers.rs` maintain queue and
layout-specific contracts; its shader cache tracks feature dependencies.
Its own FAQ describes these choices, but its RAM and FPS claims are not
measurements on our hardware. We have no qualified matched LarpCity capture.

Local code already has native index vectors (`draw/native.rs`, optional),
`native_kept.rs`, incremental heap spans, per-list staging, sparse kept slots,
root CBV promotion, direct memory paths, merged submissions and exact shader
rewrites. Do not create a second implementation of these. Previous trials
of NATIVE_DRAW, HEAP_INCREMENTAL, mapped lazy landing and broad shader
replacements were neutral, worse, or visually incorrect. Revisit only when
the underlying ownership or ABI contract changes. See [tried.md](tried.md).

## 2. Target architecture and invariants

```
native title + console ABI / HLE
    -> typed command stream + exact object generations
    -> immutable recording plan (commands, accesses, descriptors, hazards)
    -> submit admission: validate title writes, resolves, alias/layout and waits
    -> ordered host encoding / bounded independent preparation
    -> host queue execution / GPU-owned data remains local
    -> exact CPU-visible writes materialized before guest-visible completion
    -> independent retirement of descriptors, allocations and PSOs by fences
```

Shader pipeline: container -> decoded native IR -> validated SSA/CFG and lane
semantics -> interface/dependency plan -> target-specific lowering -> validated
DXIL + binding ABI -> device-specific PSO. Maintain one source of resource
access facts across the translator and runtime. Title facts are explicit,
versioned, locally verified and outside the tree except the approved inputs.

The compatibility layer must not treat Xbox UMA as a discrete GPU with a
global mirror on both sides. Every resource has an exact generation, range,
aliasing class, authoritative representation and declared consumers. Unknown
means general coherent fallback, not GPU-only. GPU-to-GPU dependencies stay
on the GPU; only proven CPU-visible writes land. A submission's facts may be
prepared early, but contents and bindings written by the title up to submit
must still be validated. Do not advance guest fences or reuse slots while
an older recording may read the resource. Preserve ordering on every queue
and across waits, errors, remaps and split lists. Avoid new persistent copies
unless their measured savings justify their RAM/VRAM and bus cost.

## 3. Workstream A: descriptor stage and command binding

First prerequisite: one recording lifetime for all parts, including recording,
verification/retranslation, queued waits, submission, completion and discard.
`draw::State` moves into the last `list::Detached` part; `release_tables` is
called by the existing fence-complete path. Start with a shadow lifetime
ledger (`descriptor/stage_lifetime.rs`, `VICTORY_STAGE_LIFETIME=1`, off).
It reports the ended-owner prefix, live and peak recordings and oldest age;
it does not authorize reclamation. State drop and abandonment are counted
separately from the existing completion path; synchronous submit errors are
not independently propagated by all legacy callers. The review found and
fixed observational holes in abandoned pooled thin recordings and synchronous
held submissions. Audit duplicate submission, failed submission, checked
fence values and retranslation before the ledger can control anything.

Next, reuse the optional native index-vector ABI instead of inventing another
binding ABI. Extract a device-free table-fill plan with exact heap generation,
part, recording, root slot, size, layout, indexed selections and record words.
Compare previous fill with full construction; reject mismatches, short arrays,
unknown views, constant-window changes and refused views. Do not reuse a hash
as proof of equality. Record avoided work by kind; do not read the previous
vector back over BAR. New changed vectors must be immutable for old commands.

Only after the plan is qualified, migrate immutable views from per-list
resolution to an event-invalidated shared stage allocator. A record names a
generation, not a GPU slot that can be reused under it. Resource release,
buffer copy replacement, remap, texture generation and placed-range changes
invalidate lookup before retirement is stamped. Pin the resource and slot
until every recording that could have seen it has completed; a recording
stuck open must bound retention or cause new staging to fall back, never
force early retirement. Keep dynamic CBV bytes and required `readable`, mirror,
texture, UAV and `thin::looked_at` obligations at their existing points.

Migrate the upstream prior-fill/parallel planning work (#3844/#4031) and
incremental stage retirement (#3986) on that foundation. Parallelize pure
resolution plans only after side effects are explicit and ordered. Do not
duplicate the existing 512 sharded locks or sweep workers. Test both shader
ABIs, root limits, raw twins, nulls, descriptor generation, aliases, textures,
CBV writes, duplicate submits, waits, failed submissions and old list reuse.
The old physical table path remains the fallback. Historical volume is roughly
23k tables/92k entries per frame; copying the index words alone is not a
material frame-time win. Avoided resolution and driver work are the objective.

## 4. Workstream B: memory authority and landing

1. Observe ownership at allocation, registration, lock/unlock, announcements,
   alias/remap and free. Extend existing `Shadow` and resource registries; do
   not add a second complete address registry. Classify exact generation/range
   and consumers: CPU-final upload, GPU-owned, CPU readback, or unknown/shared.
   Account watch, refresh, comparison, snapshot and landing work by class and
   count why it is unqualified. Address alone is insufficient.
2. Port specialized readback ownership from upstream first. Require proof of
   every CPU reader and writes on read-lock close, retain exact copy/fence
   identity and old merge as an oracle. Dedicated readback objects can avoid
   generic mirror work only for intervals with the complete contract.
3. Migrate CPU-final graphics heap announcements (`heapfeed`) and GPU-owned
   producer ranges (`wcheap`) after local producer/consumer proof. Record an
   oracle of differences across announcements, submissions, aliases and ring
   reuse. Retain generic watch/refresh/landing for unknown/mapped/aliased pages.
   Do not transplant title hook addresses, skip reads or suppress writes.
4. For general landing, evaluate producer-side exact compare/changed-run
   packing and bounded in-flight fetch tickets. Upstream uses a bounded ring
   with fallback. Preserve later brought intervals, newer CPU bytes, fault-safe
   merge, mapping transitions and fence ordering. No host read from BAR to
   save a PCIe transfer; no extra long-lived whole-buffer copy. Benchmark bytes,
   transfer latency, merge wall and tail, and fallback frequency before enabling.

Files: `shadow.rs`, `watch.rs`, `host/refresh.rs`, `host/summary.rs`,
`host.rs`, `land.rs`, `copyback.rs`, `inplace.rs`, `port.rs`, resource and HLE
memory registration. Existing pending experiments remain separate. Historical
readback estimates and CPU sums are only upper bounds, not predicted FPS.
Prove exact byte parity with synthetic aliases, overlapping GPU/CPU writes,
partial page boundaries, remaps, cancellation, failed copies and queue waits.

## 5. Workstream C: recording, submit and queues

Make `Recording`/`Detached`/`Joined` carry a compact immutable semantic plan
from existing recorded `Step`/`Touch`/summary data. Include resource generation,
access intervals, read/write/unknown, layouts, queue waits/signals, lifetime
leases and alias classes. First compare with existing serial gathering and
validation; bound retained metadata and never trust incomplete classification.
Keep ordered publication, title write verification and dynamic root bindings.

Consume the manifest serially, then separate pure range preparation from
ordered refresh/submit. `host/prep.rs` currently models tickets and hazards;
PREP_WORKERS does not implement concurrent preparation. Old model admitted
only ~12% of groups and showed ~0.6 ms potential; admitting more requires
virtual writes, exact range conflicts, RESET journal ordering, flight
publication before later work and tail leases. Recompute the model with the
new manifest; if justified, implement two bounded lanes on the existing queue.
Do not relax queue ordering or early signals to obtain admission.

After proven serial semantic parity, add generation-keyed texture/subresource
layout transitions (use exact enhanced barriers where supported, legacy fallback
otherwise), copy queue for CPU-final upload, then independent graphics/compute
DIRECT queues with per-queue fences and dependency graph. Unknown bindless
aliases force dependency edges. No broad barrier elision; historical full
removal ceiling is ~1 ms and safe subset is much smaller. Previous ASYNC_COMPUTE
failures and the thin descriptor freshness requirement remain relevant.

Files: `list/thin.rs`, `list.rs`, `queue/behind.rs`, `host/prep.rs`,
`host/summary.rs`, `host/card_steps.rs`, `host/send_thread.rs`, `list/enhanced.rs`.
Compare old/new command and resource access traces, test interleaved waits,
split/reused lists, stale descriptors, alias barriers and fence order.

## 6. Workstream D: shader compiler and cache

Separate native decoding, validated semantic IR, exact interface plan, feature
dependencies, target lowering and host PSO admission. Current whole-source
fingerprint is conservative but creates avoidable cold rebuilds. Implement
upstream feature-scoped cache identity only with a complete conservative
classifier after title patches and all retry/lowering paths. Unknown features,
new source files, changed compiler, flags, binding ABI, driver/runtime target
or incomplete inventory use the full identity. Compare DXIL and metadata with
full-key builds across corpus, host wave modes and switches; never accept a
stale key. Separate shader metadata and DXIL from driver PSO blobs, with durable
readiness receipts and actual creation results. Cold preload improvements are
not evidence of warm gameplay p99 improvements.

Reduce repeated compiler work with exact readonly BDD queries and batched phi
retry (the upstream #2675 change is later than the 1.3.0 tag). Retain SSA
dominance, EXEC/SCC/VCC, helper lanes, wave size, divergence, NaN/inf/signed zero,
resource and store classification. Use deterministic ordering, byte-for-byte
DXIL/error/metadata equivalence where expected, validator and corpus/replay.
No title shaders, hashes or replacements are copied into this repository.

For actual GPU time: add per-pipeline GPU cost attribution to existing capture
tools with bounded sampling, rank hot passes by critical wall cost and frequency;
target exact lowering of costly wave, LDS, memory and descriptor chains. Prefer
general exact transforms to title-specific guesses. A replacement interface may
be admitted independently only with verified root layout, resources, stores,
heap variants, shader stage and outputs; the previous broad replacement failed
live visuals. Classify permanent dropped work (mostly disabled RT builders in
1456, plus one missing dispatch), restore required work only with proof and
replay/live image validation. Do not use drop counts as a speed optimization.
Full Series X parity is not yet certified; the title's RT remains a separate
correctness gap.

Files: `victory-shader/src/{ir,structure,resource,emit}`, `shader_cache.rs`,
`pipeline/{make,replace,library}.rs`, translation CLI. Include exact wave32/64
synthetics, malformed containers, compiler retries, DXIL validator and actual
replay output before a native timing claim.

## 7. Workstream E: RAM, VRAM, streaming and HLE

Use one budget/ownership ledger across existing pools, resource and PSO
registries, distinguishing logical bytes, allocated heap size, resident local
VRAM, nonlocal residency, CPU private commit and physical working set. Charge
shared sections once. Bound stage arena, queue manifests, readback ticket ring,
staging, scratch and deferred retirement. Release cold empty blocks behind the
existing fences; use pressure hysteresis, not eager eviction of demanded
resources. Keep learned hot PSOs resident within budget and disk-backed cold
PSOs; don't repeatedly reload used PSOs. Avoid optional compiler or upload
work under pressure but keep demand progress. Check host memory pressure and
DXGI budgets at the same gameplay window; 32 GB target and eventual 16 GB
support without paging are separate gates. Keep native HLE passthrough where
the ABI agrees; audit title timing, storage, allocation and synchronization
only where traces identify critical-path cost. No broad memory trim that
causes reallocation/stutter, no resolution or LOD change.

## 8. Qualification and implementation order

Establish a cross-engine reference first: exact v1.3.0 binary and settings,
same hardware, OS/driver, save copy, actual Series X internal/output dimensions,
upscaler mode, graphics and RT settings, frame cap and no FG. Record real input
camera response, 30 s rotating settle and 20 s measured world window; <=200 s
per gameplay test. Match warm caches, scene and run path; verify binary and
configuration fingerprints. Use external frame timing if comparable, explicitly
label native QPC intervals versus displayed frame time. Report p50/p95/p99,
samples, stalls, dropped-work categories, CPU/GPU work, physical/commit/VRAM
and image checks. Cross-engine differences in omitted passes or rendering
settings prevent a performance-parity verdict. Do not elevate ETW or start a
game without the applicable authorization and process check.

Phase 0: keep the baseline, implement comparison and recording/ownership
contracts, obtain a qualified reference and identify per-stage work volume.
Phase 1: descriptor prior-fill plan, shared-stage lifetime, readback ownership
oracle and compiler dependency groundwork. Independent equivalence tests.
Phase 2: qualified persistent descriptor stage and specialized CPU/GPU memory
classes, one by one; exact GPU shader lowering and restore needed work.
Phase 3: immutable semantic submission plans, bounded prepare pipeline, then
queue/layout migration only where justified. Phase 4: integrated A/B and
pressure/stress tests, PGO candidate, visual and native tail verification.
Promotion requires actual benefit (above measured noise) with no material
regression to tails, image, dropped work, memory or stability. Target both CPU
and GPU below the 16.667 ms frame envelope with slack for synchronization;
no allocation of additive phase budgets from overlapping traces. Do not call
the goal achieved until a qualified native p99 meets it and independent image
checks confirm the requested fidelity.

All runtime changes default off until qualified; the existing player remains
intact until replacement is approved. Build and test per affected crate,
clippy -D warnings, workspace tests for cross-crate changes, asset policy and
diff check; replay before expensive live tests where applicable. Record rejected
architectures and the proof required to revisit them in findings/tried.

## 9. First implementation increment

- `VICTORY_STAGE_LIFETIME=1`: recording owner observation integrated into
  `draw::State::bind`, reset/drop, thin abandonment, existing descriptor
  completion paths and periodic stats. Five device-free tests passed on
  the GPU crate (out-of-order endings, serial exhaustion, duplicate end,
  moving the owner, dropping an older owner). No actual staged view reuse.
- `VICTORY_BDD_READONLY_IMPLIES=1`: compiler implication query can use an
  immutable paired-cofactor search with an exact-key bounded memo and work
  budget; the old constructing query is the fallback. The runtime cache
  fingerprint includes this switch. Synthetic truth-table and budget tests
  passed (all 65,536 ordered pairs of three-variable truth tables against
  the legacy query and mathematical subset, plus terminal/budget cases).
  Corpus/DXIL validation and performance measurements are still pending.
- Ownership classification is not yet activated. Review found no complete
  generation, interval, mapping/alias and CPU access evidence at the clean
  candidate boundaries. Reuse `victory_core::finals` rather than create a
  duplicate registry, after verifying the actual producer/consumer contract.
- Prior-fill vector planning and shared stage allocation remain next work;
  neither existing native index-vector path nor the new lifetime observer
  qualifies as a complete port of upstream stage tables.

Validation of this increment: GPU crate's five lifetime tests, shader crate's
two readonly implication tests, asset policy (677 files) and diff check passed.
No complete workspace suite, release build, replay or gameplay capture was
performed for this increment; the existing player binary was not replaced.

## 10. Second implementation increment

- `VICTORY_NATIVE_STAGE_EPOCH=1` (off): retain an unpublished shared view
  until the ended-owner prefix passes its stamp, in addition to the old age
  delay and host retirement. Registration and stamps share a lock. No raw
  reference escapes the lookup API; the removed allocation is reconstructed
  as a Box only at retirement. Admission is bounded to 32,768 shared live
  and retiring objects; refusal uses the existing list-owned path. Null or
  failed materializations cannot enter the epoch cache. The prefix is not
  an independently verified GPU fence watermark.
- `VICTORY_NATIVE_PRIOR_FILL=1` (off): requires the native index ABI, stage
  epoch and active lease. Up to eight previous root fills of 64 words per
  recording. Re-resolve every eligible declared SRV, preserve readiness and
  mirror work, compare exact records, indices, plan/root/heap/list/recording
  and epoch. Reject constants, UAVs, computed selections, incomplete or
  refused views. Identical vectors reuse the previous immutable run and
  rewind the unused reservation. No BAR read or old vector mutation. Thin
  verification observes both raw record reads, including a negative tag.
  This does not eliminate per-entry driver/resolution work; the existing
  fresh-table cache remains separate.
- `host/prep.rs`: the opt-in preparation model folds its group Manifest
  from existing immutable summaries when available, retaining joined writes,
  copy destinations, opaque Run and conservative per-copy refresh envelopes
  including gaps. Missing summaries use the old walk. Admission, blocked-by
  and queue rules remain. This is not a dispatcher or alias proof.
- `VICTORY_BDD_BATCH_GIVEN=1` (off): one bounded walk finds forced literals
  across satisfying BDD paths, accounting for skipped variable intervals.
  Restrict together in one memoized pass; retain terminal cases and legacy
  fallback before mutation on budget exhaustion. Runtime cache fingerprint
  includes the switch. Corpus/DXIL and performance qualification remain.

The local title-side readback audit is recorded outside the repository in
`rea/readback-ownership-2026-12-09.md` and the RE index. It confirms creation
flag packing, synchronous ring factory/partial failure cleanup, generic
full-range Map despite upper-layer modes, a direct-address bypass, CPU
write before unlock and a release path. The exact ring/lock mode and
exhaustive alias/reader lifetime contract still need proof. No generic
copyback work was suppressed. Next: certified creation/lock/unlock/release
hooks with generation and alias identity, rather than a guessed Map flag.

Validation: 21 focused GPU tests passed (eight native descriptor tests,
eight preparation-model tests, five lifetime tests). Full shader library
suite: 498 passed, zero failed, eight ignored; the new BDD tests directly
exercise both algorithms. Asset policy: 678 files; diff check passed.
No full workspace suite, release/PGO build, game capture or runtime speed
qualification in this increment. Existing player and launcher defaults remain.

## 11. Third implementation increment

- `VICTORY_NATIVE_STAGE_LOCAL=1` (off, requires stage epoch and active lease):
  replace the legacy 131,072-entry per-thread readiness cache with a bounded
  4,096-entry local cache. A hint must validate the current publication, heap
  and record identity. Readiness also checks the recording lease, list epoch,
  depth test, registry and source-change stamps. On a miss, bypass the inner
  hash-only READY_VIEWS cache so stale readiness cannot be recertified.
  The estimated cache storage is about 256 KiB versus 2 MiB per thread; the
  exact size and hit counts are logged. This is not measured RSS or FPS.
- `VICTORY_LAND_RANGE_PLAN=1` (off): union dirty/newer-sent exclusions once per
  same-copy landing run and reuse the relative complement buffer for each
  piece. Invalid exclusion intervals take the old path. No change to bytes
  selected, fetches, locks, mapping or fence rules. `VICTORY_LAND_RANGE_STATS=1`
  (off) counts run and exclusion cardinalities and the old scan upper bound;
  it does not measure time. The retained trace shows about 0.6–0.7 ms gather
  versus 9–10.7 ms merge wall time; a gather rewrite alone has insufficient
  demonstrated headroom. The new plan reduces metadata work, not transfer size.
- `VICTORY_SHADER_PAIR_EQ=1` (off): exact packed 64-bit equality/inequality
  can become comparisons of both 32-bit halves with AND/OR. Only recognized
  zero-extended, nonoverlapping packs or literals qualify; runtime cache key
  includes the switch. Four audited hot disassemblies did not show the form,
  so no material GPU-time gain is established.
- `VICTORY_OWNERSHIP_OBSERVER=1` (off): four title lifecycle hooks, gated by
  build, expected instruction bytes, decoder and field layout, arm a bounded
  diagnostic generation ledger only when all four are installed. Partial
  installation attempts rollback; dormant wrappers forward the original.
  Records candidate creation, lock interval/mode, unlock and release; does not
  prove exclusive ownership or suppress landing. The separately audited local
  facts are saved outside the repository and are not merged into the active
  title facts. Complete reader/release coverage, physical alias identity and
  CPU writes during locks remain unproven. Live arming and event collection
  are prerequisites to any ownership-based transfer reduction.

Validation: 18 focused GPU tests (12 native descriptor, one range-plan,
five lifetime), two shader pair tests and four loader observer tests passed.
The 12 native tests were repeated after the readiness review correction.
Clippy of the three libraries identified an eight-argument signature (fixed
by grouping recording identities) and a pre-existing collapsible-if in
heap_sweep.rs. The follow-up passed with that specific lint disabled; strict
Clippy remains blocked by the unrelated warning. Asset policy: 680 files;
diff check passed. No full workspace suite, release build or live capture.
Player binary, preset and default switches unchanged.

## 12. Fourth implementation increment

The existing summary fold is now consumed by a second, immutable close-time
preparation plan in the real submit path, not by the parallel-prep model.
`VICTORY_PREP_FRONT_PLAN=1` (default off) binds each ordered front touch to
its already-owned Shadow in the same Summary. It stores a u16 index, not
another Arc, and is bounded at 4096 touches/list, 16384 touches/group and
8 MiB of persistent index storage process-wide. Temporary join room is
bounded and reused per thread; the one-list path needs no join hash table.
The multi-list path uses one lookup per touch and clones surviving owners
only. First-touch order, part resets, write-only touches and live early bits
remain unchanged. Close-time plan construction is restricted to the existing
thin-list summary path; late, changed, coming or oversized groups use the
legacy join. Both plan_front branches and refresh_front without an existing
plan use the new join. Freshness, texture dues, watch answers, mappings,
refresh bytes, waits and fences are still determined at their original sites.
This is a bounded metadata reduction, not an independently scheduled queue.
The existing flat join already reuses scratch; the new plan must prove its
close-time cost and submit savings in a matched capture. No material gain
is inferred from the old join profile or from the total gather time.

`scripts/capture/ownership_diagnose.py` correlates the actual observer event
stream with the same process's LAND_CENSUS, MEM_CENSUS and WALLS_TRACE logs.
It distinguishes object generations, reused locks, unknown raw modes,
virtual interval overlap and possible aliases; periodic bytes and consumer
lists retain their original aggregation scope. Mixed runs suppress interval
joins, missing process headers and sequence gaps are incomplete, and stream
end and full consumer coverage cannot be certified. All matches are candidate
overlaps, never GPU-only classifications or attributable transfer bytes.
The external capture recipe requires verified private facts, a diagnostic
binary, a matched control and observer-only instrumentation; there has been
no live observer qualification. Output must be outside the repository.

**Copyback decision.** The retained trace examines about 27.7–28.3 MiB of
page-equivalent spans/frame but reports only 0.7–0.8 MiB of changed 32-byte
blocks and 0.32–0.39 MiB of written dwords. Merge wall time is 9.19–10.67 ms.
These are not measured PCIe traffic numbers. The card comparison maintains
128-bit hashes per 64 KiB, updated at producer compare, not exact CPU-held
reference bytes. Store marks are may-write, not changed-byte masks. The
copy queue can observe later flights, and dirty/sent changes, aliases and
torn recovery can make the eventual held bytes differ from the comparison
baseline. Therefore no narrower payload was enabled. A full exact reference
for the 1.5 GiB card span could cost another 1.5 GiB of VRAM; an eventual
bounded delta protocol must retain exact reference generations through the
actual fetch and landing, acknowledge cumulative changes, preserve page
merge/fault ordering and fail closed on unknowns. Lossless full-snapshot
compression at the direct fetch site is not yet a solution for the default
copy queue or CPU merge cost. No speculative fence or protection edits.

**Shader decision.** A broader audit of the 20 most expensive timed replay
pipelines found packed eq64 sites in four mesh pipelines (90 static sites,
0.69 ms combined pipeline time, under 0.25% of their static instructions).
This corrects the narrower sample in section 11, but does not establish
material benefit. An upstream loop-invariant handle motion candidate is
present in a hot lighting pipeline: 35 invariant-index sites in the outer
loop, only six dominating every exit and backedge. The clean pipeline time
is about 0.67 ms; a 0.3 ms improvement would require about 45% savings.
Zero-trip/lane-ending semantics, handle validity, driver hoisting and live
ranges remain unproved. Do not port the broad LICM transform. Qualify the
existing local HOIST handle experiment in alternating replay first, using
exact image comparison and detailed timings; only pursue a narrow transform
if measured evidence supports it. No new shader rewrite in this increment.

Validation after integration and scratch review: 14 Summary tests passed
(including three prepared-plan tests, 200 randomized group comparisons,
part/early behavior and missing-plan fallback); eight Python analyzer tests
passed. Clippy of victory-loader, victory-gpu and victory-shader libraries
passed with `-D warnings`, both standard and `--all-features`. The previous
heap_sweep collapsible-if warning was fixed without changing the predicate.
The asset-policy run initially detected two generated Python bytecode files;
only those files were removed, tests repeated with `python -B`, and policy
then passed (683 files). Diff check passed. No release/quick/PGO player was
built or installed, no title/replay run, no full workspace tests, and no new
native p99, VRAM/RAM or visual qualification. Last matched native p99 remains
39.8 ms; the overhaul remains an unqualified, default-off experimental set.

## 13. Driver-side qualification and replay correctness

The replay comparison formerly saved each arm's final image by reading the
shared player's live resource after the last B run. Consequently the final
A PNG and recorded-byte check could describe B. It now retains the actual
per-arm last readback; the two PSO sets are still prepared before timing, and
no extra GPU readback is introduced into the timed loops. Shared merge and
debug totals are labeled combined A/B. Exact `--retranslate-target` and
`--require-shader` options permit isolated substitutions and reject missing
targets or PSO failures, recording the admitted replacement's full digest.
The recorded pipeline name in detailed timing is not a replacement digest.

Driver 621.24, RTX 4070 SUPER, one retained frame: the existing HOIST=8
variant decreased the selected lighting shader's static heap handle count
63 to 61. The main loop still contains six mandatory invariant handles.
One exact substitution (one admitted pipeline of 1282, zero refusals),
21 loops per arm, detailed timestamps: A/B 18.43 to 18.31 ms; B/A 18.38 to
18.32 ms (B then A). Selected pipeline: A 0.65/0.66 ms, B 0.68/0.67 ms.
Final raw picture comparisons against the recording passed for both arms;
all per-loop RGB hashes agree. This is noise, not a useful GPU win, and it
does not establish native driver LICM. Do not enable HOIST on this evidence.

The extracted Nsight Graphics 2026.4 toolset documents SASS retrieval via
feature-gated shader code/analysis queries. A local native MCP feature probe
against the actual public-release executable confirms the live schema has
only code_files/source/binary (bytecode) and no SASS query; the analysis
schema has no SASS line dependencies. No target was launched. Prior fresh counter capture was
denied under the current non-elevated account; public NVAPI headers expose
no generic D3D12 PSO native ISA getter. Existing offline traces are not a
matched capture of these variants. DXIL disassembly and GPU timings alone
cannot certify the native driver's instructions or loop-hoisting decision.

The separate `VICTORY_SHADER_LOOP_HANDLES=1` experiment (off, runtime and
offline cache identities included) performs actual loop-invariant motion.
It recognizes only an already evaluated, literal-bound CBV word plus an
integer add, shift and optional existing clamp, followed by uniform resource
heap handle creation and annotation. A unique unconditional preheader and
finite mandatory-reach proof exclude zero-trip paths, avoiding cycles,
nonuniform indices, lane-ending and unknown calls. Original SSA IDs move;
no read, write, lane operation, branch or phi is moved. Nine synthetic
accept/reject cases pass. The selected lighting DXIL retains 229 reachable
blocks and 63 total heap-handle sites, but 35 to 29 in its main loop and
2 to 0 in each of two inner loops (ten sites moved). The baseline DXIL is
byte-identical to the previous baseline. Both replacement PSOs were admitted
without fallback. Detailed replay, 21 loops per arm, A/B 19.96 to 19.75 ms,
B/A 18.95 to 18.82 ms; selected pipeline A 0.68/0.66, B 0.69/0.68 ms.
All 84 raw picture checks match the recording; all four PNGs match. On 40
warm pairs the mean delta B-A is -0.002 ms (median +0.065 ms). This is no
material GPU benefit, not proof of identical native ISA or all-input parity.
Keep the experimental pass off; do not broaden LICM on this evidence. The
original HOIST and loop-motion logs, DXIL and diagnostic receipts are kept
outside the repository. No title run or installed player replacement.

The more useful architectural result here is the reliable shader experiment
boundary: strict target admission, independent per-arm picture snapshots,
per-loop exact recorded-byte counts, and truncation/alpha-aware row checks.
Further material GPU work should attack the measured command and memory
costs or other verified hot shader shapes, rather than extrapolating a
dynamic instruction saving from static handle count alone.

Final validation: shader library 501 passed / 8 ignored; replay unit
tests 7 passed; synthetic GPU capture/replay integration passed, including
deliberately different A/B images and per-arm exact-byte counts. Strict
Clippy for victory-shader, victory-gpu and victory with diagnostics and all
targets passed; asset policy passed (684 files); git diff --check passed.
Only the quick-diag executable was rebuilt for the measurements. No release
or quick player replacement, no live title measurement, no change to the
last matched native p99 (39.8 ms).

## 14. Close-time fold and exact copyback observation

Re-audit of the retained instrumented trace (185 complete, QPC-anchored
intervals) gives p95 19.395 ms for joined submit, 11.987 ms refresh ahead,
5.767 ms own-copy update, 3.039 ms asking, 1.053 ms gathering and 16.135 ms
relay merge. Refresh/merge overlap p95 is 6.070 ms, so these are not additive.
The reference native p99 of 39.8 ms is from the XeSS SR baseline (1280x720
scene, 2560x1440 output, Series X, LOD 1, FG off, POOL_CHECK off); do not
silently substitute DLSS from the earlier measurements.

`VICTORY_PREP_FRONT_PLAN=1` now folds the ListFront and binds its owner
indices together, using one keyed map instead of the original refresh-owner
map, touch-fold map and separate index-binding map. Preserve both first-touch
order and first-refresh owner order (including refresh after write), textures,
the old 4096-touch bound and 8 MiB plan budget. An oversized or late list
still uses the legacy fold; no new freshness or queue decisions. Tests
exercise write-first, empty/zero-length and capacity cases plus 200 randomized
groups and exact owner/index parity. The ignored CPU-only benchmark calls
the real close and join paths, alternates order, and separately measures
plain fold, separate fold+binding and fused fold as well as submit joins.

`VICTORY_LAND_MERGE_ORACLE=1` (off) samples roughly one in 64 completed
card-fetch pieces under the existing merge lock, only before the actual
landing and only within the existing eligible dirty/sent complement. It
reports exact differing bytes and contiguous byte/cell runs, clipped 32-byte
cell payload, excluded bytes, an illustrative 8-byte/run encoding cost and
scan time. Excluded bytes are counted geometrically, never read. No title
memory access, added locks, payload reduction, or changed landing decisions.
Only the card-fetch path is eligible, never the potentially still-written PC
copy. The results are sample totals, not a producer certificate or actual
PCIe savings; diagnostic scan/cache overhead and logging-interval races are
explicit limitations. Run in a separate diagnostic arm with info logging and
the same settings as its control; leave ownership and other experiments off
for the first isolated measurement. No change to normal player defaults.

The new cross-block raw SRV load CSE candidate was also inspected in 26
available shaders of the 20 most expensive retained pipelines: only 47 of
5523 eligible calls are exact dominated duplicate candidates in the conservative
audit. Six stages were unavailable, the corpus is not a live launcher match,
and there is no material measured GPU-time benefit. Do not port on that
evidence. The larger unresolved costs are actual refresh, landing, and
descriptor/readback ownership rather than the metadata join itself.

Validation so far: 16 Summary tests, four merge oracle tests, strict Clippy
for GPU and app all targets with diagnostics, asset policy (686 files) and
diff check passed. No gameplay, production build or native p99 remeasurement.

Optimized quick-diag CPU benchmark, two runs with JOIN_FLAT=1 (launcher
setting), 21 rounds x 32 repetitions per case. Combined close+join median
savings relative to plain close+legacy join, in microseconds per group:

| Case | First run | Repeat |
|---|---:|---:|
| Single, 61 touches | 1.122 | 1.419 |
| Single, 1623 touches | 18.100 | 17.641 |
| Eight lists, high overlap | 9.053 | 10.359 |
| Eight lists, low overlap | 4.141 | 9.822 |

The fused close is consistently faster than both plain fold and separate
fold+binding in these synthetic cases. The multi-list join alone is mixed:
the first run regressed by 0.878/5.231 us, the repeat improved by 0.809/0.397
us (high/low overlap). No reliable multi-list join win. JOIN_FLAT=0 repeat
shows combined savings 3.116/35.150/13.956/20.887 us respectively, but that
is not the launcher control. All three optimized benchmark invocations
passed. These are CPU microbenchmarks, not frame-time savings; keep the
experimental switch off pending matched native capture. Next isolate the
oracle on/off under identical conditions and use the eligible changed-byte
and run distributions to decide whether exact compact copyback is worth
designing; the diagnostic itself does not reduce transfer volume.

## 15. Immutable snapshot transport

Increments 1--14 were pushed to the private main at `70474467`. Queue and
memory ownership may be redesigned, but fidelity and coherent publication
remain mandatory. Distinguish two contracts. Transport-only captures the
current relay group's exact physical fetch layout into private immutable
DEFAULT storage, preserving later-flight/torn observation semantics and
the existing landing. Ordered capture requires an actual executed DIRECT
queue boundary after preceding writers and before later ones, not merely
the reserved QUEUE_ORDER count. Per-flight producer snapshots require a
separate generation/ACK protocol; never advance global RELAY_FETCHED past
older pending snapshots or regress a reference advanced by placed_copy.

The test-only `host/snapshot_protocol.rs` models two slots of up to 16 MiB,
exact ticket/epoch/generation, distinct producer/encoder/recovery fences,
FIFO CPU publication and retirement only after a certified joined landing.
Saturation refuses admission before submission; no post-submit cancellation
or live-source recovery. Device removal and ambiguous submission quarantine
slots. This is a reference, not a proof of actual D3D12 queue ordering.
The real adapter must hold exact resource identities and ranges, establish
barriers, dependencies and actual executed watermark, and validate every
packet before publishing. Keep raw data for same-snapshot recovery; do not
wait under submission, LINE or CARD_WORK locks.

`VICTORY_SNAPSHOT_PROBE=1` (off) observes exact contiguous physical ranges
of completed relay fetches, including auxiliary full pieces for torn
checking. It checks the fence, capacity, pointer arithmetic and layout
before reading. One coherent counter update per fetch; 1/64 tiles up to
4 KiB, at most 1 MiB scanned per fetch. It reports requested physical fetch
bytes, sample coverage and packet sizes for two full-snapshot formats:
VSR word runs (8-byte header), and VSP1 zero/repeat/raw 32-byte cells
(32-byte header and aligned tag plane). Unsupported alignment/tails are
costed raw. These are packet-size observations, not PCIe counters or deltas
against CPU held. No changes to the actual fetch, merge, guards or retirement.

The first quick-diag control (oracle off) stopped at 148 s because steady
world median was 3.9 FPS, below the 5 FPS gate; no admitted window. It had
cold translation (12,374 misses/zero hits at 50 s), 38,918 synchronous log
lines, LAND_CENSUS mutex instrumentation, different build profile and a
non-foreground game. Low rate persisted after the PSO queues drained, so
cold compilation alone cannot explain it. No B arm and no new native p99.
Next live control must be warm, current optimized non-diagnostics or PGO,
same save, verified foreground, FG off, narrow log filter, census and
experimental switches off; then isolate observation switches.

RTX 4070 SUPER / NVIDIA 621.24, standalone VSP1 experiment: immutable
16 MiB DEFAULT source, mapped CUSTOM WRITE_BACK L0 destinations, same
DIRECT queue, explicit transitions and checked completion. 4096 4-KiB tiles,
11 alternating warm pairs per fixture. All byte and unused-slot sentinel
checks passed. Raw DMA GPU time about 0.633 ms.

| Fixture | Packet bytes | GPU pack to L0 | CPU decode |
|---|---:|---:|---:|
| Zero | 262144 | 0.031 ms | 0.321 ms |
| Repeated words | 2359296 | 0.101 ms | 0.917 ms |
| Dense | 16908288 | 78.969 ms | 0.560 ms |
| Mixed | 6520812 | 23.034 ms | 0.782 ms |
| Tie/raw | 16908288 | 79.422 ms | 0.538 ms |

Reject shader stores to L0 for dense/raw fallback. The mixed fixture is
also catastrophic. Reserved capacity remains worst-case; these synthetic
distributions are not title compression rates. Next test bounded local
DEFAULT contiguous packing, metadata readback, one bulk DMA of the validated
packet extent and exact CPU decode, including the extra dependency and
validation cost. Compression alone does not eliminate held/current merge.

The second standalone experiment implements that local-packing path. A
bounded atomic allocation per tile places packets contiguously in DEFAULT
VRAM, with a separately copied control plane (32776 bytes at 4096 tiles).
CPU validation requires exact non-overlapping contiguous coverage before
one payload DMA; the same immutable snapshot is the source. All five
fixtures passed byte equality and independent packet-size checks across
warmup and 11 alternating pairs. Both submissions run on the DIRECT queue.

| Fixture | Encode + control GPU | Bulk DMA GPU | Raw end-to-end | Packed end-to-end |
|---|---:|---:|---:|---:|
| Zero | 0.027 ms | 0.007 ms | 1.213 ms | 0.762 ms |
| Repeated words | 0.027 ms | 0.088 ms | 1.369 ms | 1.049 ms |
| Dense | 0.065 ms | 0.639 ms | 1.354 ms | 1.480 ms |
| Mixed | 0.032 ms | 0.246 ms | 1.366 ms | 1.283 ms |
| Tie/raw | 0.065 ms | 0.638 ms | 1.365 ms | 1.517 ms |

End-to-end includes CPU materialization, recording, both waits and control
validation (0.066--0.067 ms); excludes the common initial immutable-source
upload. This avoids catastrophic dense shader stores to L0, but still costs
an extra submission and worst-case local capacity (16908288 bytes per
16 MiB input). No title-side speedup, concurrency gain or PCIe byte count
is demonstrated. Qualify actual compression distribution with the probe,
then implement a bounded real adapter only if it earns its dependency,
allocation and decoding costs. Do not promote any new runtime switch.

Validation: 26 snapshot-filtered library tests (including the new codec,
probe and seven protocol tests), two CPU transport contract tests, both
explicit GPU experiments, eight Python merge-oracle analyzer tests.
The failed gameplay control remains invalid; the player binary is intact.

## 16. Transport crossover and control qualification

The retained December 6 physical-fetch samples report 17.9--21.8 MiB/frame
across 4.4--5.1 waits/frame. The standalone 16 MiB raw DMA measured 0.633 ms,
so at that transfer rate even eliminating every one of those bytes would
save only approximately 0.71--0.86 ms of transfer time, not frame time.
More than 25.3 MiB/frame would need to disappear for a 1 ms transfer-only
saving. This is a conditional arithmetic bound, not a measured throughput
of the title. The actual fetches are smaller and scattered; local immutable
capture, metadata, queue dependencies, capacity and decoding add work.
The current mapped-buffer merge also avoids the synthetic raw materialization
copy. Do not extrapolate the zero-tile experiment to live traffic. Keep the
transport experimental; prioritize ownership and critical-path waits.

`snapshot_probe_diagnose.py` validates coherent counter invariants, retains
only conservatively bounded complete reporting periods, and distinguishes
sampled packet ratios from hypothetical control bytes and physical requested
extents. It does not extrapolate unobserved tiles or predict FPS.
`drop_reasons_diagnose.py` classifies complete release reporting periods,
keeps missing-host states a subset, and distinguishes missing coverage from
observed zeros. Policy labels are not fidelity certificates. Independently
sampled rounded rates can have residuals; no fabricated event counts.

The current PGO release control (ca26f363, without diagnostics) built
successfully. The isolated executable is 24,426,496 bytes; two old-profile
function hash mismatches caused their counts to be discarded. Preload took
26 s, processing 21,021 of 21,193 pipeline-library entries with no reported
failure. `snapshot-pgo-control-1209-2333` stopped at 97 s (median 3.0 FPS),
before a measurement window; queue snapshots were zero. The memory series
shows 0/95 foreground samples (another app remained foreground), versus
123/129 in the historical control. The final 29 samples had median available
physical RAM 4.29 versus 11.56 GiB and available commit 6.55 versus 10.76
GiB. Save data was copied to an isolated directory; equality with the older
historical live save is not established. Neither cold compilation nor a
source-code regression alone can explain these uncontrolled observations.
The capture harness attempted foreground activation only after the minimum
FPS gate, so it never attempted activation on this failed run. No B arm,
no native p99, no runtime transport changes, no player replacement.

The live ladder now performs a bounded, identity-checked foreground
acquisition after the first rendered sample, before world admission. It
checks two new world samples after acquisition, camera start/acknowledgement,
and the minimum-FPS and window gates. It retains the 30 s rotating settle
and hard 200 s game cap. Observed foreground loss or missing recent samples
rejects a window; 1 Hz samples do not prove continuous foreground ownership.
The helper checks exact creation ticks as well as executable path and PID.
An explicit `REFERENCE_SHA256` mode permits archived live release controls
only after verifying the copied executable's SHA-256, and labels them as
not built from the current checkout. Normal source freshness checks remain.

Two further controls used the same isolated save seed, settings, disabled
experimental switches and warm library. `snapshot-pgo-focused-1209-2339`
confirmed foreground acquisition and 68/68 subsequent live samples (excluding
the shutdown sample), but stopped at 92 s, median 3.4 FPS. The archived
historical 39.8 ms baseline executable was hash-verified and run with the
finalized focus protocol as `snapshot-pgo-reference-hash-1209-2342`: it also
stopped, at 93 s and median 3.0 FPS, with 70/70 post-acquisition live samples.
Both had zero pending pipeline builds in the slow world reports. Final 29
live samples had median available RAM 5.07/4.99 GiB and available commit
6.56/6.50 GiB respectively. These are failed gates, not matched frame-time
measurements. The severe slowdown is reproducible on the archived binary;
it cannot be attributed exclusively to the overhaul or to missing focus.
System memory pressure, current save/workload and other environmental changes
remain confounds; no causal attribution yet. Do not run an observation arm
or promote runtime changes until the reference control is restored.

Validation: PGO release build succeeded, 29 offline gameplay-gate tests and
113 diagnostic Python tests passed, Bash syntax and diff checks passed.
The installed player executable has not been replaced.

## 17. Investigating the sub-10 FPS collapse

The archived 1456 executable reproduces the 3 FPS collapse with the old
isolated seed and no cleaning, as does the current PGO executable. Flight
comparisons show large wall-time spans across independent translation,
submission, streaming, landing and driver calls in both. The severe
reference capture contains ExecuteCommandLists calls up to 114.8 ms and
the current one up to 80.3 ms; neither proves exclusive GPU execution time.
Late stalls persist with few reported hard faults. Do not assign these
inclusive waits to one root cause or sum them as frame savings.

The old isolated seed is not equivalent to the current live save: two
save containers have different versions/content, while storage and temp
files matched. A new isolated seed of the current save was copied and
hashed (103 files), never modifying the user's live save. Exact historical
1456 save bytes and pre-launch command are unavailable. The late controls
also began with materially more system commit and less physical headroom.

`EARLY_TELEMETRY=1` adds bounded, opt-in 1 Hz NVIDIA dmon and host
performance counters from launch, including rejected controls; normal
window telemetry is unchanged. The existing game deadline limits sampling
and both cleanup paths stop only their own running sampler jobs. No ETW or
elevation. GPU counters are adapter-wide, not title-exclusive.

Restoration control `regression-ref-current-save-1209-2351` used the exact
archived executable, the new save clone, the usual unprivileged CLEAN=1
pre-launch working-set trim, warm preload and existing rendering settings.
The trim did not close unrelated applications or change system commit
materially. The run completed a 20 s rotating window with 359 QPC intervals
(99.91% coverage), 20/20 foreground samples, median 8115 draws/frame,
zero pending PSO builds and no crash. p50/p95/p99 = 55.1/78.6/92.3 ms,
interval throughput 17.97 FPS (p50 reciprocal 18.15 FPS). It is a measured
gameplay window but still fails the strict fidelity/admission receipt due to
pipeline drops (max reported 515.2/frame). It is not a matched replacement
for the 39.8 ms historical reference.

| Median within observed window | 1456 historical | Restored archive |
|---|---:|---:|
| Available physical RAM, GiB | 11.53 | 3.77 |
| Available system commit, GiB | 10.71 | 4.05 |
| Process private commit, GiB | 22.61 | 22.88 |
| GPU SM utilization, % | 83 | 97 |
| GPU graphics clock, MHz | 2700 | 2700 |
| GPU power, W | 107 | 79 |

The restored archive has median host CPU utilization 81.42%, processor
performance 114.43% (relative to nominal), and system page input 2331/s.
GPU dmon coverage is 17 historical window samples and 19 restored window
samples, not continuous occupancy. No observed sustained low GPU clocks or
CPU frequency limit; RAM/commit and workload remain confounds, and paging
alone is not proven causal. High adapter utilization is not proof of
arithmetic saturation or of title-only work.

The current PGO control `regression-pgo-current-save-1209-2354` used the
same new save and settings, CLEAN=1, warm preload, and near-identical
prelaunch commit (20.8 versus 21.0 GiB) and available RAM (21.9 versus
22.2 GiB). World reports reached 33.2, 36.5, 30.9 and 30.9 FPS, but the
run stopped at 67 s on an observed foreground change before the settled
window. One repeat stopped at 22 s when independent foreground verification
failed. No additional focus attempts, admitted current p99, or runtime
switch promotion. These partial results establish that the current build
can exceed 10 FPS in the restored environment; they do not establish a
matched A/B improvement or which change restored the archive. Next repeat
with an undisturbed desktop and comparable commit headroom, isolate the
save and prelaunch-memory variables one at a time, and examine the
high-utilization/low-power GPU workload and cross-thread waits using
qualified captures. No change to graphics settings or installed player.

## 18. Unattended restoration and real snapshot sample

The user confirmed the previous focus losses were caused by their own
desktop interaction and made the desktop available for an unattended test.
All subsequent captures use the same isolated current-save seed, Series X,
XeSS Balanced 1280x720 to 2560x1440, LOD 1, FG off, POOL_CHECK=0, prelaunch
unprivileged CLEAN=1, early telemetry and a 200 s process cap. No rendering
switch was newly enabled except the read-only snapshot probe in its own arm.

| Capture | QPC intervals | Throughput FPS | p50 / p95 / p99 ms | Max ms |
|---|---:|---:|---:|---:|
| Historical 1456 (different save/environment) | 749 | 37.43 | 26.6 / 34.9 / 39.8 | 46.6 |
| Current PGO, unattended 0002 | 693 | 34.65 | 28.2 / 38.3 / 46.7 | 59.0 |
| Archived PGO, unattended 0005 | 668 | 33.40 | 29.0 / 42.0 / 56.9 | 77.5 |
| Current PGO + probe, 0009 | 702 | 35.05 | 28.1 / 38.3 / 44.6 | 57.2 |

All three unattended runs completed rotating gameplay windows without
reported freezes, crashes or device loss. Current PGO startup headroom was
24.3 GiB physical available / 14.0 GiB system commit, archived 22.6 / 15.8,
probe 23.9 / 15.2. Current window had 19/19 foreground samples; both others
20/20. Current and probe had zero pending pipelines in window reports;
the archived arm still reported up to eight pending. The severe 3 FPS
collapse no longer reproduces under these restored conditions. This is
not an isolated causal proof: the save, headroom, preload/cache warmth
and scene are not all matched to 1456; the three new runs are sequential.
The current 46.7 ms p99 is 17.3% above the historical 39.8 ms, and 17.9%
below the archived arm's 56.9 ms, but neither difference is a qualified
architecture effect. All receipts still reject promotion/visual admission
because of pipeline drops, and camera response has not been independently
verified. Reciprocal p50 is not average FPS or measured display scanout.

For the 0002 current window the strict drop analyzer retained two complete
reports: mean of report means 492.05 drops/frame = 491.05 disabled structure
builder + 1 intentionally left-out host dispatch. No observed unexplained
residual, transient or refused host pipeline in those reports. The single
bounded identity detail in the retained log and private title facts identifies
the excluded decal heap relocation compute. An existing narrowly gated
decal defrag patch may bypass the explicit exclusion only when the original
container satisfies exact eligibility; no actual selected-container or
live equivalence proof was obtained here. Do not remove the exclusion
globally. The disabled structure builder changes actual ray-traced lighting
and cannot certify Series X fidelity; old partial builder and full-builder
attempts have correctness and memory/performance issues. Treat this as
a separate correctness workstream rather than an optimization.

The 0009 probe arm retained 18 complete counter reporting periods, 3,875
valid fetches, 20,947,559,348 requested physical bytes (not measured bus
traffic), 5,178,590 tiles and 81,277 samples covering 328,829,104 bytes.
Sample coverage was 1.5695% of tiles and 1.5698% of bytes. No capped samples
or invalid fetches; 2,431 sampled tiles unsupported by VSP and modeled raw.
VSR modeled packets totaled 236,163,420 bytes (71.82% of sampled bytes),
VSP 250,616,912 (76.21%). Packed tile fractions 45.98% and 36.74%,
respectively. Hypothetical separate metadata for all observed tiles is
41,459,720 bytes at eight per tile plus eight per valid fetch; this is not
measured traffic or an observed batch layout. Total scan wall duration
152.48 ms across retained reports, including fetch traversal, not exclusive
CPU cost. Sample packet ratios are not full-population savings or proof of
GPU encoder throughput. The p99 of the probe arm is a separate sequential
observation, not evidence of performance improvement from the probe.

Decision: do not integrate or enable the compacted transport on these
results. The size model indicates modest reduction, not the near-total
compression of the zero/repeat synthetic fixtures, and capture/encoding/
metadata/landing must still be paid. Prioritize exact ownership and
critical-path work, and qualify the decal/fidelity path separately. Current
player remains unchanged; no new native 60 FPS claim.

## 19. Critical-path measurement and reservation authority

The PGO diagnostic `arch-native-chain-1210-0018` completed 667 QPC
intervals, p50/p95/p99/max 29.1/39.8/47.4/59.5 ms, with no reported
freeze or crash. The retained flight overlaps only about 5.53 s of the
20 s measurement. `flight_overlap_diagnose.py` projects retained spans
using genuine QPC/TSC anchors, admits adjacent measured frame boundaries
inside the common retained extent, and unions intersecting spans before
computing per-frame quantiles. Four new synthetic tests exercise its
accounting. This is observed wall occupancy, not a causal critical path
or exclusive CPU/GPU time. Unanchored or missing spans are not idle time.

The real trace has 1,484 anchors and 183 admitted frame intervals. Its
frame p95 is 40.455 ms. Per-frame observed span union p95 (ms):

| Span | p95 |
|---|---:|
| Submission | 19.844 |
| Refresh | 11.839 |
| Write-watch ask | 2.969 |
| Gather | 1.226 |
| Merge fetched pieces | 18.364 |
| Fetch | 3.246 |
| Submission intersect merge | 10.120 |
| Refresh intersect merge | 6.111 |
| Union of selected spans | 29.757 |

These values overlap. Do not add them or claim the full duration is
removable. GPU starts are not authoritative in this sampled flight.

The retained replay capture was also enumerated: 3,926 indirect commands
across four work-only signatures; no contiguous same-buffer/signature
argument offsets, even ignoring intervening commands. Allowing only root
constant writes and redundant identical bindings between candidates yields
233 possible edges in 50 runs (283 commands, longest 35), before semantic
qualification. At the previously measured 1.2 us per-command floor, the
optimistic bound is only 0.28 ms/frame before packing, synchronization,
and root-state restoration. Do not prioritize this batching variant.

### Source fanout and absent pages

`VICTORY_SOURCE_FANOUT=1` adds an off-by-default, bounded observation of
source reads at existing shadow-copy sites. It keys sampled section/offset
identities by observed map epoch, differentiates checked-success and opaque
reads, records destination identities and counts unobserved/overflow/busy
cases. A mapping epoch is not a content epoch. It grants no reuse rights
and retains no source pointers.

The non-PGO instrumented `arch-source-fanout-1210-0027` completed 695
intervals, p50/p95/p99/max 28.2/39.8/52.1/67.3 ms, 34.71 FPS throughput,
without reported freezes or crashes. Eighteen interior reports show
mean-of-report means in MiB/frame: attempted 16.542, mapped sample 8.702,
same-destination repeat 7.233, cross-destination duplicate 0.000
(also maximum 0), checked-success 0.753, unknown backing 5.238, busy
1.732, partial/capped 0.870 and table/destination cap 0.847. These are
bounded, lossy observations and independently reset counters; they do not
prove absence of duplication among excluded reads. There is no evidence
here for broad cross-shadow snapshot sharing. Same-shadow rereads may
still be required for freshness. No runtime reuse was enabled.

The same interior reports contain 53,927 final-missing slices and 53,927
post-access ordinary-reserve state observations, with no other state.
Unweighted report means of phase durations are 2.290 us snapshot, 2.096 us
first merge, 0.079 us retry and 2.298 us final take. These are not exclusive
frame costs and a post-access query is not proof of absence at the access.

`land/absence.rs` is a test-only ownership model, not a live switch. It
requires an exclusive reservation domain, generation/revision matching,
all writer classes enrolled, no aliases/materialization/handler effects,
and a read lease spanning the exact absent extent. Mutations must acquire
exclusive authority before the OS operation and publish its actual result;
uncertainty, abandoned transactions, stale generations and unknown writers
fail closed. The certified absent merge is a pure slice operation under
that contract. Twelve tests passed, including 1,024 differential cases
against the legacy merge on actual Windows uncommitted reserved pages.
The test compares retained bytes, presence and write/block statistics;
it does not prove title eligibility, publication bookkeeping, or timing.

Existing XMem/native commits, capacity allocator and exception-handler
materialization paths are not covered merely by the existing mapping
epoch. Do not wire the fast path into live landing until the reservation
owner, complete mutation coverage and absence of handler effects are
established. This is a correctness contract, not an optimization that
can safely be enabled based on VirtualQuery alone.

### Actual reservation origins

`VICTORY_LAND_FAULT_ORIGINS=1`, with `VICTORY_LAND_FAULT_SAMPLE=1`,
classifies the already-observed ordinary-reserve result by allocation base,
type, protection and capacity-range membership. The fixed 64-entry table
uses a nonblocking diagnostic lock, reports busy/overflow counts, and never
uses those results to skip an access. The allocation base is not a physical
identity. The instrumented non-PGO `arch-reserve-origins-1210-0032` run
completed 682 intervals, p50/p95/p99/max 28.7/40.6/49.4/77.7 ms, no reported
freeze or crash, 15.0 GB in use, 23.2 GB committed, and 7.7 GB VRAM plus
2.2 GB mapped host memory (capture report units).

Eighteen interior reports contained 49,623 ordinary-reserve post-access
observations. Of these, the bounded origin table classified 8,941 across
414 distinct virtual allocation bases: all MEM_MAPPED, PAGE_READWRITE
allocation protection, outside the capacity range. It reported 40,667
overflow and 15 busy observations. Only about 18% were classified; no
assertion about the type of excluded observations is warranted. These
are independently emitted counters, not a linearizable allocation ledger.

This directs the next ownership work toward the physical-section mapping
contract, not a global private-reservation fast path. The XMem alias pool
uses SEC_RESERVE on Windows; `Section::commit_shown` leaves pool views
reserved, and its access-violation handler can commit a page through a view
without publishing to the existing `Section::committed` bits. Those bits
therefore cannot certify pool-page absence. The same section page can be
committed through a different virtual alias. The classified observations
are consistent with this mechanism, but do not independently identify a
particular section or prove that its handler is irrelevant to landing.

The production contract must bind a section lifetime and offset to the
executed mapping generation, cover every alias and commit/materialization
entry point, and preserve handler, read-ban and publication effects. In
particular, do not substitute an unchecked bitmap test for a fault that
may materialize data, and do not hold an exclusive mapping lock across a
handler that must acquire the same lock. Unknown backing, pool state,
generation or in-flight producer remains on the legacy path. The private
reservation test model is not yet applicable to these mapped observations.
No runtime fast path or quality change has been promoted.

Validation: 12 absence tests (including real reserved-page differential
cases), 2 fanout tests, 1 origin-table test, all 190 Python capture tests,
all-targets/all-features GPU Clippy and quick build passed. The instrumented
runs are sequential diagnostic observations, not matched speedup results.
They do not meet the 16.667 ms p99 target or the complete visual-fidelity
gate. The installed player has not been replaced.

### Integrated landing and fidelity qualification (10/12)

The candidate PGO build uses the existing December 4 training data (not a
fresh training run). LLVM reported two profile hash mismatches and discarded
the affected counts. Candidate SHA-256: `6e4a62a5c8fe5fb05ef34c54d9342debf2ef77f008b842f91ac759032380820b`.
The installed executable was not changed.

Sequential same-binary, same-save native captures, Series X settings, FG
disabled, 30 s windows after world/camera admission, bounded to 200 s:

| Metric | Control 0121 | Vector + equal 0124 |
| --- | ---: | ---: |
| Intervals | 1081 | 1089 |
| p50/p95/p99 (ms) | 27.1/36.7/43.4 | 26.8/37.7/50.2 |
| p99.9/max (ms) | 66.1/76.6 | 56.2/66.5 |
| Merge wall mean (ms/frame) | 10.869 | 10.932 |
| Merge aggregate CPU (ms/frame) | 39.456 | 39.877 |
| Missing pages/frame | 5321.536 | 5480.036 |
| Direct pieces/frame | 623.393 | 624.143 |
| Beside pieces/frame | 28.821 | 27.536 |
| Commit (GiB) | 23.242 | 23.396 |
| VRAM (GiB) | 7.891 | 7.677 |

Receipts: `landing-pgo-control-1210-0121` and
`landing-pgo-vector-equal-1210-0124`. Landing means are calculated from 28
complete interior one-second reports per arm. B omitted 251.117 equal slices
and 403195.592 bytes/frame. No material merge gain; do not promote either
switch. Neither arm is a fidelity-qualified result: builder exclusions
remain (approximately 471 and 486/frame), plus the single explicitly
excluded decal dispatch. Median draws differ (8267 vs 7808); camera
acknowledgement is not independent camera motion verification. Both have
zero world freezes and no crash; B has one load freeze. This does not prove
that the switches caused the p99 difference, nor that either meets the
native target. Do not use the small sequential VRAM difference as a gain.

The physical pool premark has real Windows SEC_RESERVE alias/commit and
retirement differential tests; the test VEH is not proof of production
handler ordering or full writer enrollment. Native BVH compact admission
now refuses stale source generation, pending records, invalid extents or
missing current compact size rather than cloning. This does not certify
GPU completion, guest visibility or native builder output equivalence.
The selected decal replacement has 39 hardware differential cases against
the original translation and CPU oracle, including contended cases; live
title inputs and execution ordering remain unqualified. Keep builder and
decal restoration gated. The structural target remains actual physical
page ownership and safe fault/materialization reduction, not arithmetic
optimization alone.

Integrated workspace validation: 2,481 passed, zero failed, 76 ignored
(including hardware/external fixtures that require explicit selection).
The 39 decal hardware cases and two physical alias fixtures were run
separately; all-target/all-feature strict Clippy passed for the changed
crates. Asset policy: 704 files accepted. The installed executable SHA-256
remains `3c1cfb250b59824d7b3ff3e996370d3ffd3936bed84071720fd17df819bdd886`.

### Fresh PGO, same integrated source (10/12)

The isolated PGO directory `issues/regression-20261209/pgo-1210-fresh`
contains only newly generated profile counters from this source revision.
Training capture `arch-pgo-train-fresh-1210-0137` completed 684 intervals,
without crash or freeze. Instrumentation p99 was 71.9 ms and is not a
performance comparison. The raw profile is 8,831,200 bytes; merged profile
8,866,072 bytes. The optimized build completed without profile mismatch
warnings. The previous profiles and installed player were preserved.

The fresh candidate SHA-256 is
`de6c0f9b5c2de687d95f9dd48cea3d932dfe97449f9975c5aeb39772127f3b49`.
Same-save capture `arch-pgo-fresh-control-1210-0144`, 30 s window,
Series X settings with XeSS SR, both FG paths off, experimental landing
switches off: 1099 intervals, 36.64 FPS throughput, p50/p95/p99/p99.9/max
26.7/37.2/44.6/57.1/60.5 ms; no crash or freeze. 1075 intervals exceeded
16.667 ms. Post-window WS/commit/VRAM/shared 16.6947/23.2652/7.8067/2.2357
GiB. QPC coverage 99.985%, 29 foreground samples, median draws 7931.
The receipt still rejects visual qualification (up to 475 dropped calls,
zero pending PSOs; independent camera response not verified). The core
configuration checker also expects DLSS, whereas these controls use XeSS
SR. Neither displayed FPS nor complete fidelity is certified. The fresh
profile alone has not shown a p99 gain over the old-profile 43.4 ms control.
Do not install or promote as a native-60 delivery.

### Production handler differential and decal capture admission (10/12)

The next integration adds positive physical commit history separately from
the attempted-commit marks. No absent-page skip is authorized by either.
The HLE fixture `pool_production_handler_differential` executes the actual
watch and capacity handlers in both registration orders, with the audit
on and off (four isolated child processes). Two real SEC_RESERVE aliases
remain reserved after the landing-style fault-safe read and merge attempts;
the final take changes the held reference without committing the guest
page. A subsequent genuine CPU read commits a zero-filled page, not the
discarded GPU payload. The fixture checks positive receipts, a second-page
write through both aliases, mapping reader/retirement exclusion and reuse
at the same virtual address. All four cases passed. Consequently neither
early commitment nor replaying held bytes into the first demand access is
an equivalent replacement for the existing fault path. Unknown native
writers and per-access handler effects still prevent a general landing
authority lease. No reduction in absent-page faults is claimed.

The private direct-submission DXR fence fixture passed on RTX hardware:
build, compact, update and fresh geometry rebuild, with ray query results
compared against an independent CPU triangle reference. It is not the
title's actual guest size publication or rehydration path. Native builder
remains off until that path has exact destination ownership and ordered
consumption proof.

The first real capture-only decal attempt reached the world but produced
no complete capture: two recordings lacked complete UAV binding proof and
two had ambiguous binding/group shape. The run stopped at 153 seconds
without a qualified timing window; minimum sampled free physical memory
was about 100 MiB, and the translation/pipeline cache was cold. Do not use
its low throughput as an A/B result. The capture now selects a fresh
dynamic-table diagnostic binding via the normal descriptor materialization
and refresh path, explicitly refusing unsupported shape or backing. Its
four live permits are acquired only after binding proof; an abandoned,
never-submitted recording releases its permit. Actual direct submission and
an exact private fence completion remain required for publication. This
is an alternate diagnostic binding, not evidence of default mutable
direct-slot ownership or full visual equivalence. The private replay
parser and four receipt/admission tests passed. The installed player is
unchanged.

### Real decal replay and isolated PGO (10/12, later)

The second capture-only run produced four complete, private VDECAP03
snapshots, each after the exact direct submission and private fence. The
run used the fresh dynamic table, not the normal mutable title-slot path.
The independent replay now checks the observed 16-byte allocation unit,
8-byte boundaries, exact terminal extent, and reciprocal size words. Both
scans read only the first boundary word; the admission permits differing
adjacent marker words only for a wholly free heap, where no relocation
can execute. The full byte comparison is unchanged. Three focused CPU
tests and all four isolated NVIDIA replay tests passed. All four real
captures contained one free block and no allocated source or relocation;
they are evidence for the no-move case only. Normal decal execution stays
disabled pending actual nontrivial relocation and binding qualification.

The new isolated PGO train run `arch-round-train-1210-1214` completed
219 intervals (instrumented p99 226.2 ms) without crash, with eight world
freezes. It is not an A/B performance sample. The profile file includes
the preceding instrumented preload, as well as periodic gameplay writes;
the weighting of these two workloads is not independently established.
The optimized build completed with SHA-256
`0f3301d5b9fc4ad4b5c8600b8e8c6a99f2e729ac4f76d5e68614133d2bc25bbf`.
No installation was made. The installed player retains SHA-256
`3c1cfb250b59824d7b3ff3e996370d3ffd3936bed84071720fd17df819bdd886`.

Same-binary A/B (`arch-round-A-1210-1227`, `arch-round-B-1210-1230`)
used the fresh PGO candidate, restored seed, FG off, 30 s window. A had
both retry-prefix and thin-looked-move disabled; B enabled both.

| Measurement | A | B |
|---|---:|---:|
| QPC intervals | 1081 | 1087 |
| Throughput FPS | 36.03 | 36.23 |
| p50 / p95 / p99 ms | 27.2 / 37.2 / 49.1 | 27.0 / 38.6 / 50.6 |
| p99.9 / max ms | 58.0 / 58.1 | 63.2 / 70.5 |
| Intervals above 16.667 ms | 1063 | 1052 |
| Post-window WS / commit GiB | 15.913 / 23.185 | 16.720 / 23.272 |
| VRAM / shared GiB | 7.647 / 2.350 | 7.770 / 2.230 |
| System pages input/s (mean) | 1797 | 1545 |
| Mean missing landing pages/frame | 5393 | 5206 |
| Mean aggregate list translation ms/frame | 91.64 | 89.37 |

No crash or freeze in either run. The B logs show about 1.471 MB/frame
of omitted immutable retry-prefix comparisons, 1.619 MB/frame not
appended to descriptor observations, and 2.347 MB/frame of capacity
released (not necessarily returned by the allocator to the OS). These
are work counters, not evidence of a frame-time or resident-memory gain.
Scene work differs (median draws 8234.5 vs 7984); neither receipt qualifies
for visual review (maximum dropped calls 476.7 vs 479.1, no pending PSOs,
independent camera response not verified). A/B QPC coverage was complete
within the timestamp alignment uncertainty. The candidate's p99 does not
improve the previous 44.6 ms control, and the combined switches do not
improve the new control's tail. Keep both off by default; no promotion or
installation. Final workspace: 2498 passed, 0 failed, 77 ignored;
strict all-feature/all-target Clippy and asset policy (706 files) passed.

Late-world capture: `VICTORY_DECAL_CAPTURE_WAIT_GO=1` makes the selected
capture-only path wait for `go` in its validated private output directory.
Polling is limited to ten times per second and latches once started;
suppression and the existing four-slot/fence admission are unchanged.
In `decal-late-1210-1239`, the trigger was created after three consecutive
world draw samples. Four complete captures followed; all four again had
one reciprocal free block, zero allocated sources, and no relocations.
All four isolated NVIDIA full-byte replays passed. The run ended without
crash or freeze; it was a diagnostic collection, not a frame-time sample.
Five focused capture tests, strict GPU all-feature/all-target Clippy,
quick-diag build and policy passed. The gate is opt-in and does not
authorize restoration of the title dispatch or a native-fidelity claim.

### Bounded upstream adaptations and producer investigation (10/12)

`VICTORY_ALLOCATOR_THREAD_AFFINITY=1` is a shared-pool hint, not a
private per-thread pool: prefer a matching open allocator within the last
eight entries, otherwise keep LIFO/full-pool order. The token is stamped
at take, not close; reset still requires exclusive ownership.
`VICTORY_SHADOW_DROP_UNLOCKED=1` releases the removed map owner outside
BUFFERS after invalidation. `VICTORY_MIPS_RETIRE_UNIQUE=1` deduplicates
COM references within a drain while the operations retain the resources;
each pooled piece lease is retained independently. All three switches
default off. Reference counts do not establish reclaimed physical bytes.

RT updates require an exact matching host layout, an older current source
generation, the same resource and address, and a fitting ticket extent.
Refused updates cannot silently become larger builds in compact storage.
Overlapping destination intervals within a batch receive a UAV barrier.
No speculative cross-queue changes were ported. Host layout compatibility
does not prove index content, guest ownership or actual execution order;
native stays disabled.

Static analysis identified a candidate decal allocator dispatch that
splits free blocks, and the title readback-to-arena-allocation-to-compact
call chain. Existing decal snapshots do not establish that the allocator
ran on the same heap. The BVH chain does not establish actual host size
publication, allocation incarnation or runtime consumption. Private
identities, addresses and analysis artifacts remain outside the repo.
Driver memory and hot lighting reviews found no proved material reclaim
or recurrence transformation. No new p99, resident-memory or visual
equivalence claim. GPU diagnostics suite: 1469 passed, 0 failed, 61
ignored; strict all-feature/all-target workspace Clippy passed.
The full workspace suite reported 2505 passes (77 ignored; includes
the isolated child result). The previously built diagnostics test binary
also completed the private DXR build/compact/update/rebuild differential
on the hardware; that fixture does not exercise the title's guest path.

### Post-producer decal diagnostic

The optional `VICTORY_DECAL_PRODUCER_CONTAINER` selects the exact external
producer container in capture-only mode. The first selected bind anchors a
live shadow and view identity. The producer follows the ordinary direct
dispatch path, with a post-dispatch private heap/CBV readback only for a
fresh dynamic binding. Four attempts, 16 MiB cumulative payload, one
pending attempt and a ten-second spacing limit bound the diagnostic.
The existing private fence is required; only a complete nonfree reciprocal
heap state may publish `VDPROD01` and admit a subsequent matching selected
capture. That capture needs a later actual submission and independent
nonfree layout check. The selected title dispatch remains suppressed.

This is post-state evidence, not proof of producer mutation or a move;
the existing full replay oracle still decides equivalence. Unsupported
bindings refuse the diagnostic without replacing the producer binding.
The private run requires `ROOT_CBV=0`, `TABLES_INPLACE=0` and explicit
`CARD_STEPS=0` for deferred scratch CBVs. A still-live old anchor can
prevent sampling a different allocation; it is not treated as identity
proof. No default enable or visual claim.

Validation: strict GPU all-feature/all-target Clippy, six focused capture
tests, non-diagnostics check, quick-diag builds with and without diagnostics,
and offline cs_5_1 gather compilation passed. The bounded private run
`decal-producer-1210-1210-1312` armed both selectors, opened the world gate
and established the selected allocation anchor. It emitted no exact
producer-seen event or positive snapshot. This does not prove absence of
the producer: the observer covers only eligible direct dispatches reaching
that binding path. No crash or freeze; 11.8 GB working set, 22.2 GB commit,
8.2 GB VRAM (diagnostic settings, not a comparable timing measurement).
No new replay input or native decal qualification. Keep suppression in
place; inspect indirect and alternate producer call paths before repeating.

### Exact descriptor observation, commit custody and producer paths (10/12)

Direct-table translation now takes one exact three-word title descriptor
observation and carries it through staging, mirror fallback, null handling
and the verification record. Previously an A/B/A descriptor change could
leave verification comparing A while the mirror had actually read B.
Regression tests cover both ABA and failed materialization/null fallback.
This is a correctness change, not a measured translation speedup.

`VICTORY_LAZY_FAULT_INDEX=1` (default off) is a 32 KiB conservative
membership index of the authoritative lazy-debt registry. It can omit the
registry lookup only, not a title access, guard, materialization, alias
fault or physical-page test. Insertions publish the index before protection
changes; removals happen under the same registry lock. Collisions and large
ranges fall back to the original lookup. Concurrent and collision tests
passed. The batched omitted-lookup counter is a lower bound, not a count
of OS faults removed. An additional real SEC_RESERVE differential fixture
holds actual mapping custody and excludes enrolled commit writers while
an explicit alias commit and a CPU access fault are pending. Both commit
zero-filled pages after release, including the revoked/unknown writer
case. This does not close all title/native/OS commit paths: the lease is
fixture-only and there is no production absence-based landing skip.

The opt-in mip retirement path now borrows upload buffer references from
the live operation owners and deduplicates before taking the retirement
COM references. Each piece lease remains independently retired at the
same boundary. The allocator affinity audit counts open, matching,
displaced and full-pool acquisitions; it does not estimate physical RAM
or VRAM savings from those counts.

The exact producer observer now sees direct and indirect requests before
admission, distinguishes refusal, merged/held and ordinary recorded
commands, and supports eligible counted direct or immediate indirect
normal bindings. The private `VDPROD02` metadata does not infer a GPU
executed indirect count from the maximum argument count. Candidate UAV
observations require an exact matching live heap identity; they are
recording evidence, not GPU execution or mutation evidence.

The first-path guest BVH observer (`VICTORY_BVH_GUEST_OBSERVE=1`, off)
uses external exact build/signature facts and typed call wrappers. It
tracks successful getter results and arena allocation incarnations,
invalidates on free/recreation/ambiguity, and correlates unique tuples at
the compact thunk. Original calls remain unchanged; partial installation
is unarmed. It does not publish host sizes to guest memory or certify GPU
build generations, all source lifetimes, queue admission or execution.
Native BVH stays disabled. Private facts and captures are not in Git.

In the bounded diagnostic `decal-producer-next-1210-1210-1342`, the
selected anchor and guest observer armed; there were two new ordinary
recorded full-heap UAV candidates, one indirect and one direct, but no
exact selected allocator request, positive nonfree producer receipt,
selected snapshot or correlated BVH tuple. The candidates' private
disassembly suggests relocation-consumer and free/coalescing work, not
proof that a live allocation was created. No repeat of the all-free
replay. No crash or freeze. Diagnostic RAM 17.0 GB (11.6 GB private),
commit 22.4 GB, VRAM 8.0 GB (+2.8 GB mapped system memory); not an A/B
performance sample. The broader hooks still cannot prove all title paths.

Final integrated workspace: 2514 passed, 0 failed, 77 ignored (includes
one isolated child result). Seven focused decal capture tests passed,
strict workspace all-target/all-feature Clippy, quick-diag build and
asset policy passed. The fresh PGO training run excluded preload and
reached rotating gameplay: 734 base intervals, instrumented p99 67.5 ms,
no crash or freeze. The merged IR profile has 24494 functions and 360638
blocks with nonzero counts. Instrumented timings are not release results.

### Fresh PGO A/B and isolation attempts (10/12)

The new profile was trained without preload on the same cloned seed, then
merged into a separate release PGO build. The installed player was not
replaced. All release captures below use this same candidate, Series X,
XeSS SR, FG disabled, POOL_CHECK=0, 30 s measurement, 200 s cap,
camera-input acknowledgement and rotating settle, and RAM audit enabled.
They are native base QPC intervals, not displayed frames. A/A2 have all
four new switches off; B/B2 have allocator affinity, unlocked shadow drop,
unique mip retirement and lazy registry index on.

| Run | n | p50 ms | p95 ms | p99 ms | QPC FPS | median draws | max drops/frame | private commit GiB | VRAM GiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| A | 1076 | 27.3 | 38.4 | 50.0 | 35.88 | 8216 | 485.6 | 23.44 | 7.90 |
| B | 1103 | 26.7 | 35.4 | 38.6 | 36.78 | 8149.5 | 476.4 | 22.94 | 7.54 |
| A2 | 1078 | 27.2 | 36.3 | 49.7 | 35.92 | 7915.5 | 483.9 | 23.26 | 7.81 |
| B2 | 1092 | 26.9 | 36.4 | 51.1 | 36.39 | 7745 | 492.5 | 23.34 | 7.87 |

All four completed without reported freezes/crashes. QPC coverage was
within 0.05% of the window; foreground samples 30/29/30/29. Independent
camera response and complete fidelity remain unverified. No pending
pipeline builds in the windows, but dropped work remains substantial.
The A/B median draw counts differ by 0.8%; scene/workload, page residency
and environment are not identical. The p99 difference is a promising
observation, not a causal proof for any individual switch.

A/B one-second window means: missing pages 5144.37/5127.93,
merge wall 10.787/10.827 ms, aggregate merge CPU 38.886/38.981 ms,
list translation CPU 87.84/86.68 ms. B omitted about 15930 registry
lookups/frame; no physical fault was skipped by that index. Between the
first and last in-window mip counter samples, B retired 498 unique COM
references instead of 1698 per-operation references. Allocator affinity
displaced 34842 open-pool choices over the corresponding two samples;
allocator counts were 107/110, no trim. These are work counters, not
physical reclaim. Pages Input/sec means 2130/1707; minimum available RAM
6.90/6.19 GiB. Post-window working sets 15.52/16.53 GiB, private working
sets 11.00/10.95 GiB. Aggregate card interval sums and queue waits overlap;
do not interpret them as a critical-path bound.

C (only lazy index) and D (other three switches) both ended before a
gameplay window at 92/81 s respectively with the title's deliberate
watchdog null store. The same signature exists in 13 older crash logs
predating these changes. The freeze traces show long initial list
translation and present waits, then resumed menu presentation; they do
not establish the root cause of the later watchdog. C and D have no
qualified frame-time sample and cannot be used to isolate the gain.
In particular the failure with lazy index off rules out assuming the
signature uniquely identifies that switch. A2 reproduces A's tail.

B2 does not reproduce B's improvement: p99 51.1 ms versus A2's
49.7 ms, with slightly lower median draw counts. A2/B2 one-second
window means: missing pages 5041.7/5087.0, merge wall 10.004/10.003 ms,
aggregate merge CPU 36.625/36.435 ms, list translation CPU 85.910/85.237
ms. B2 omitted 15608 registry lookups/frame; between the first and last
samples, 1798 per-operation mip references became 415 unique retirement
references and affinity displaced 35017 open-pool choices. Allocators
made 109/116, no trim. Pages Input/sec means 1020/2321; minimum available
RAM 5.11/5.34 GiB. Post-window working sets 17.97/17.94 GiB. The
physical-fault and merge measurements remain essentially unchanged;
the initial B p99 and memory advantages are not reproducible.
None of the four switches qualifies for promotion, individually or as a
group. Keep all four off by default and preserve the installed player.
The candidate PGO, correctness fixes and guarded diagnostic work are
separate from performance promotion. Complete fidelity and the 16.667 ms
p99 target remain open. Further work requires a new, demonstrably safe
architectural mechanism, not another identical A/B ladder or empty-heap
capture.

### Translation admission, parked close and journal answers (10/12, next)

The retained diagnostic flight contained 280 close waits (1021.069 ms
aggregate), including 235 waits that were not local claims (842.466 ms
aggregate; p95 8.320 ms; max 13.894 ms; 196 >= 1 ms). These are overlapping
occupancies, not an estimate of the frame-time saving.

`VICTORY_THIN_SUBMITTED_FIRST=1` prioritizes already-submitted work by
first admission age, not by a GPU fence or a reordered submit lane. The
speculative quota is bounded; a recording can yield only at a chunk
boundary with its original scheduled token and observations preserved.
`VICTORY_THIN_SUBMITTED_PROBE=1` observes admission with old ordering.
`VICTORY_THIN_PARK_CLOSE=1` parks the translator only at terminal CLOSE
while the exact aside heap pass is running. Publication and wake are
atomic under the Coming lock; its continuation owns the same recording,
stream, allocator and steps. The original close executes before summary,
verification/replay and done publication. Unstarted/local/late-coming
work and special capture paths retain their original synchronous route.

Adapted the applicable zero-allocation scan portion of upstream Larp
#5646 to this fork's sharded watch journal. `VICTORY_WATCH_SCAN_REUSE=1`
reuses bounded per-thread answer capacity, avoids intermediate piece
vectors and tests ahead-note predicates directly. Never-taken pages are
still stale even without a note. No expanded coverage or suppressed
physical access. The upstream card-dirty hint and heap claim changes
were not transplanted over this fork's exact touched-ID and per-heap
custody mechanisms. The #5681 copyback adaptation rejects invalid mip
and array indices and failed footprint sentinels, including padded
footprint arithmetic overflow, before allocation or recording.

The actual Pooled hardware fixture passed eight sequential three-thread
record/close rounds with exact 64 KiB readback after each fence. The
parked-close tests also passed concurrent publication, abandonment,
once-stream custody, publication race and work-panic cases. These tests
are necessary but not a live equivalence or latency result. All new
performance switches remain off by default.

For fidelity diagnosis, ordinary whole-success CPU copies can now be
joined to the actual semantic BVH getter/arena/compact tuple using
committed buffer incarnations and an observed destination qword.
Requested, joined, taken, spliced, stale and alias-ambiguous copies do
not certify. This is an observation of a real copy, not proof of the GPU
producer, last writer or admission to native BVH. The native restoration
remains disabled. `VICTORY_CAMERA_MOTION_DIAG=1` independently samples
the existing certified dispatch orientation even in SR-only operation;
the bounded post-ack rotation evidence is not a proof of input causality.

### Owner-authorized cumulative player defaults (10/12)

The owner changed the promotion threshold: accumulate even small observed
improvements rather than wait for individually large p99 wins. This
supersedes the earlier launcher-off decision, not the fidelity, correctness,
crash, rollback or measurement requirements. The shared player defaults
now request all four memory-arm switches and all three translation-arm
switches. Their low-level raw-run defaults remain off, and explicit zero
overrides each independently. No quality or frame-generation setting changed.

The completed memory arm improved p50 by 0.6 and 0.3 ms respectively;
p99 was 50.0/38.6 and 49.7/51.1 ms. It removed about 15.6–15.9k lazy
registry lookups per frame (not physical faults), and reduced the observed
mip retirement COM reference totals from 1698 to 498 and 1798 to 415.
The translation arm measured A/B/A2 p99 58.9/46.1/57.2 ms and p95
40.7/36.5/44.5 ms, with FG off. The first B2 was rejected for focus loss;
its retry stopped at 102 s before measurement with the title's deliberate
watchdog null store (a signature also observed in older builds). Neither
failure establishes a causal performance or stability result. The two
bundles are now cumulative player trials, not proven per-switch speedups,
not a qualified seven-switch capture, and not a full-fidelity receipt.
Use the new cumulative configuration for subsequent comparisons; retain
explicit individual kill switches and the prior binary for rollback.
