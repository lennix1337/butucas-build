# LARP memory follow-up (2026-12-07)

8/12 activation: at the owner's explicit request the six reviewed switches
are set to 1 in the shared player defaults. Runtime code defaults remain
off and explicit 0 remains available. This changes no title quality setting;
the gameplay, residency and visual parity gates remain unmeasured.

Isolated branch `gpt6/larp-memory-1207`, base `c86e9ee3`. LarpCity upstream
HEAD `d4ebcd8b`, plus fetched open PR heads. Reviewed against both this base
and the concurrently modified main checkout; changes already being developed
there are not duplicated here. No game run, player executable replacement,
or quality change is part of this worktree.

## Adaptations

| Upstream | Local change | Limit of the evidence |
| --- | --- | --- |
| #2131 `54526b92`, `5bf6f764` | `VICTORY_MIPS_GOING_FIFO`: count logical retiring bytes incrementally; prune a monotonic prefix only after the existing submission and frame gates. | CPU bookkeeping; no new physical retirement rule. |
| #3035 `bf9db29b` | `VICTORY_MIPS_TRIM_ONCE`: recheck frame under store lock; skip redundant submission trim; keep still trims and unsent reaper retains its rolling scans. | Fewer locks and scans; no direct RAM saving promised. |
| `5822a150`, `75195474`, `51ed1128` | `VICTORY_MIPS_BC_BASE`: smaller exact block-aligned BC bases on legacy hosts, retaining the title mip, descriptor and subresource mappings. | Only exact 2D/array shapes; no forced change of mip selection or quality. |
| #3320 `afd4ab6a`, `717754eb` | `VICTORY_SPARSE_SPARE_TRIM`: use the existing once-per-second pool budget sample to drop the wholly free sparse heap under pressure; release outside pool lock. | At most one 128 MiB idle heap at a time; logical heap capacity, not OS residency. |
| #2712 `d6f648d4` | `VICTORY_MIPS_OVERBUDGET_DRAIN`: after ordinary reserve policy, bounded extra idle LRU eviction for actual overage minus pending logical drops, at most once per frame and capped by the reserve plus the last whole texture. | Only idle entries; no live texture changes or guaranteed block release. |
| #2578 `8048490c` | `VICTORY_UPLOAD_SINGLEFLIGHT`: serialize misses for the existing 32 MiB upload arena, recheck after acquiring the creation gate, and keep driver creation outside the queue lock; diagnostics measure gate wait and avoided creations. | Avoid redundant concurrent arena creations; no extra preallocated arena. Wait-time tradeoff unmeasured. |
| #1836 `3b064aeb`, `738f3097` | Forget native descriptor slot pools at the exact host heap generation; take pending writes on terminal init; move diagnostic ranges to a bounded 64-entry scalar history on CPU host heap drop. | No descriptor slot or resource is reused earlier; no additional COM references. DRED prefers live containing ranges and marks historical records. |
| `072ad729` | DirectStorage cache index read in chunks of at most 64 KiB; fallible growth only for distinct valid hashes; stop accepting writes and release pending bytes on terminal failure. Keep exclusive file handles while READY readers still use the store. | Map still scales with distinct valid entries; old pending queue cap was 256 MiB, not a demonstrated saving. |
| #3328 `1c8b4f0e` | Charge successful eager WC heap commits only. Keep failed allocation extents to protect shared pages if the fault handler commits later; free subtracts the exact charge. | Counter is page-rounded eager allocation charges (shared pages counted per allocation), not actual OS commit. |
| #2995 `fa30d361` | Frame report summarizes host-memory samples in the selected window. Win32 query success flags preserve legitimate zeros and reject failed samples independently. | Sampled peak/minimum, not continuous peak; logical/cumulative traffic distinguished from residency. Older dual-zero pairs remain ambiguous. |

The six performance switches default to off in code and to on in the
player launcher after the 8/12 activation. The cleanup and error
accounting fixes are unconditional within their existing paths.
Buffer placement also checks alignment arithmetic before requesting spare
blocks, avoiding overflow on an impossible size (#3169 review).

Independent review corrected terminal DirectStorage writer handle lifetime
and moved descriptor heap lookup behind registry removal/exclusion. The
shadow-window eviction proposal was withdrawn after review. Workspace tests
passed on the earlier snapshot; strict GPU/HLE all-target Clippy passed
again after the last GPU changes. No gameplay or runtime memory comparison
was performed.
Before the critical-review follow-up, GPU library tests: 1100 passed, 50
ignored, zero failed. Frame report tests: 31 passed. Asset policy: 615 files
OK. Git diff whitespace check passed.

## Critical-review follow-up

The index now reserves for unique valid records only (duplicate and bad-record
test spans 32 chunks). The memory sample flags, bounded DRED history, arena
wait telemetry and bounded over-budget policy address the independent review.
The additional mip eviction can matter when existing free holes satisfy the
normal reserve policy but the driver still charges the complete heaps; it does
not claim that a logical eviction empties a heap. Counters distinguish extra
evictions from normal/cap evictions and track later reloads.

Live A/B is allowed for trim-once, over-budget eviction, sparse-spare trim
and arena singleflight; residency and in-flight requests can carry over
between phases, so long settling windows and repeat measurements are needed.
FIFO accounting and BC shape are fixed for the process. The A/B parser rejects
a phase configuration that names either, including grouped switches, rather
than reporting fictitious on/off phases. Use matched fresh-process comparisons
for these two and retain that limitation in the results. The BC test compares
driver copyable footprints on WARP for all held levels and array slices; it
does not establish rendered image parity on the target card.

Final review gates on the isolated source: strict GPU/HLE Clippy with
all targets, both all-features and standard configuration, passed.
The targeted BC/WARP footprint test passed. The complete locked workspace
test suite passed: GPU library 1103 passed / 50 ignored; HLE 261 passed /
3 ignored; shader library 448 passed / 8 ignored. Frame diagnosis tests:
32 passed. Asset policy: 615 files OK; staged whitespace check passed.
No gameplay, native frame-time or physical residency comparison was made.

During validation main advanced to `7a0422b6`. The isolated merge with
that base was checked again: GPU/HLE all-target all-features Clippy,
1109 GPU library tests passed / 50 ignored, 261 HLE tests passed /
3 ignored, asset policy 617 files OK and staged diff check all passed.

## Already present or different architecture

- Host RAM floor auto, BAR pool, snapshot pool cap on pressure, sparse
  descriptor keeps, mapped pool pressure zero, idle send trims, compact view
  registry and in-place range/fault scratch: see the preceding memory
  activation report. LARP's always-64-MiB snapshot cap trades reuse for
  RAM even without pressure; local already uses the cap under pressure.
- Early mip maker (#3092), CardWork fetch and video caches, DirectStorage
  available-RAM worker cap (`09e19aca`), retirement/resource keep and pipeline
  persistence work were being developed separately in main when reviewed.
- #1717 owned slabs, #3288 D3D12MA priorities, alias pool and poolheap: local
  texture/buffer allocations and resource-state contracts differ. Overlap
  reuse needs layout/aliasing proof; the current non-RT/DS texture pool and
  committed target priorities already implement the applicable parts.
- #2776: local native indices already pack dwords; upstream scratch ABI and
  global index binding differ. #2226: local copyback uses `by_copy` and a
  single work vector; upstream's redundant sources vector is absent.
- #1491/#3091: title working-set query absent in measured title calls; local
  memory identities/aliases are not reusable like upstream's physical slices.
  #3320 XAsync fixed cap/timer cannot preserve dependent callback scheduling
  and cancellation. Existing explicit pipeline worker setting can reduce
  compilation concurrency; eviction of immutable borrowed PSOs is unsafe.
- #3231: changes title streaming budget and its category budgets; not a
  quality-neutral memory reduction. No automatic cap imported.
- #887 `9d68c338`: accelerated shadow window eviction was considered and
  removed in review. The local windows may be UAV-writable, and observational
  write flags cannot prove that the GPU has no unreported stores. Retain the
  existing timeout and retirement protocol until a stronger proof exists.
- #3118 heap event scratch is in an upstream diagnostic app absent locally.
  Readback cap and cardzones depend on upstream-specific structures; local
  readback spare cap is already 32 MiB and the local copyback path differs.
- #2640 and #905 rely on different descriptor ownership and null-kind tracking;
  local mirror already resolves null views and an early release is not proven.
  #2016 translation leases: local already drops cached DXIL after 30 seconds;
  live stages borrow immutable metadata. #2135 drawn-pipeline admission and
  `fa75fd47` root-signature cache cap concern modes not present locally.
  #3028 adds cached map extrema to structures absent here.
- #339 already charges plain file reads to staging. #1544 would retain up to
  64 MiB of idle TLS scratch; #998 broadens file caching and changes I/O
  semantics. #2689 alters the title's streaming-category budgets. #2338
  targets a buffer-object table absent locally and retains high-water scratch.
- #2634, #3169, #604 and #2999 use distinct alias/slab/heap layouts. #1795
  documents or refactors different heap internals; #2774 and #2566 create
  extra memory ahead of demand. #2346 lowers the streaming budget and is not
  a fidelity-neutral memory cut. The local upload arena already uses 32 MiB.

## Measurement gate

The prior native 1440p capture had minimum available RAM 428 MiB, post-window
working set 18.63 GiB, private working set 12.86 GiB, commit 24.46 GiB,
dedicated GPU 7.43 GiB and shared GPU 3.87 GiB. It was not an A/B. Do not
subtract the logical ceilings above from these numbers or claim FPS gains.
Use the same executable, identical quality, warmup, scene and a qualified
window; compare per-switch memory residency/commit, paging, GPU shared/local
budget and native frame percentiles. BC shape changes additionally require
texture/replay parity. Gameplay is deferred to the owner's explicit consent.
