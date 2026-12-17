# LARP open PR hotpath review

The upstream main at `645cc197` and the actual heads of the open PRs were
checked against the local `c86e9ee3` tree. The goal is native p99 at or below
16.667 ms without dropping draws or reducing picture quality. The last
controlled native run had p50/p95/p99 of 25.6/36.3/46.0 ms and only 428 MiB
available physical RAM at its low point. No subsequent measured gain is
attributed to these changes.

## Pipeline and streaming worker policy

- #3291: the opt-in `VICTORY_PIPELINE_CLASSIFY_ONCE` decodes each program
  once for both existing store predicates and memoizes the immutable builder
  classification. The local address predicate remains Flat/Global-only.
  `Translated.tables` already shares the table plan; pipeline-specific
  root indices cannot be shared by shader alone. The early blob warm skip
  does not fit the local segmented D3D12 pipeline library.
- #3221: `VICTORY_DSTORAGE_AVAILABLE_CAP=6` replaces the fixed launcher
  default of six workers. At scheduler start it caps the automatic worker
  count by installed memory and available physical memory, to 1/2/4 below
  2/4/8 GiB available, and never above six. An explicit worker override
  retains its previous precedence. A transiently low startup snapshot
  may reduce later decompression throughput; it is not a dynamic controller.

## Recording and streaming hotpaths

- #3043: `VICTORY_DRAW_BIND_LEAN=1` reuses the indirect call's already
  resolved and kind-checked pipeline, skips the table offset scan for
  non-table words and uses the recorded shadow offset instead of querying
  the live COM buffer. For dedicated buffers, biased views and placed
  buffers, the existing offset includes precisely the bias from the GPU
  base. Zero-VA cases retain the old query. The common signature kinds and
  aligned strides through 256 bytes use a fixed 256-cell canonical cache;
  uncommon keys and the control path retain the original owned lookup.
  Held indirect runs still own both buffer and signature. #3042's related
  fed heap, carried-record and Memo scheme is absent here, so its broader
  refresh shortcuts are not copied.
- #3072, #2950 and #2891 rely on upstream SlotTable, Built, Lasts and owed
  entry structures not present in the local descriptor recorder. Local
  table word reuse and list-owned descriptor tracking are different; the
  local recycler drops its draw state, so no upstream spare-state pool
  can be trimmed. Do not emulate those changes by skipping refreshes.
- #3092: `VICTORY_MIPS_MAKE_AHEAD=1` adds a single low-priority creator
  with a 256-item weak-reference queue and a 64 MiB/256-texture early
  occupancy budget. Only existing pool ranges may be used. No growth,
  committed fallback, upload or descriptor publication takes place early.
  A private resource is published only at normal demand; the original
  failure and store membership behavior is preserved. The early lease
  survives until the drain or retirement. The code skips pressure and
  records actual demand waits. A failed attempt can still be created by
  the ordinary path. The feature is fixed for the process.
- #2886: local retirement already batches descriptor resources and sends
  completed releases to the existing bury thread; its watch journal
  already releases locks around kernel operations and maintains per-range
  reservations. The upstream stage cache and release-only reaper protocol
  differ; the proposed lock changes are not transplanted. No proven local
  benefit justifies changing the retirement order or weakening reservations.

## GPU correctness and rejected direct replacements

- The lighting correction from `3782be1c` is adapted with external title
  facts and `VICTORY_IDLE_LDS_READS`. Inactive lanes read a safe LDS dword;
  their destination remains masked. A synthetic hardware regression passed
  all 21 cases (seven control, seven safe, seven stale-address cases).
  The isolated external list of 16 existing compute programs translated
  with the previous executable: 11 approximate local-wave translations
  became wave-wide translations, all 16 validated and created compute
  pipelines. This is not yet a test of the combined new executable or
  an image comparison in the title.
- #2890: no direct HLSL replacement. The PR's dual-heap layout and rewritten
  deferred-lighting implementation require a binding and pixel-equivalence
  proof. The previous local shader replacement experiment saved 0.28 ms
  in replay but caused live dark tiles/black rectangles. Keep the global
  replacement path off; no title-derived shader material enters Git.
- #3028, #3170, #3183 already have local equivalents. #3145 originated in
  related local optimizer work and its broad rewrite was previously rejected;
  see `larp-audio-tail-2026-12-07.md`.

No title gameplay, quality changes or new performance measurements are
authorized by this document. The external captures and facts remain outside
Git.

## Descriptor and retirement follow-up

The owner's next request extends this build to descriptor correctness and
resource retirement. The last native capture had about 14,000 table
allocations a frame, 279 watch requests a frame and 428 MiB minimum available
RAM. Prior measurements show that 78 percent of views are new each frame;
the across-list table cache and heap incremental experiment did not pay
(the latter had three freezes). Existing `TABLE_WORDS_REUSE`, `TABLE_LEAN`,
`INDEX_HEAP_SPANS`, sparse backing and owned-reference transfer remain on.

- `VICTORY_TABLE_ENTRY_CURSOR=1`: advance through the sorted declarations
  during the ascending slot walk, preserving gaps and first declarations.
- Correctness: distinguish fresh-table readers by translation identity,
  root slot, store classification and tested depth, and invalidate readiness
  using the existing list, copy and texture stamps. A staging deferral does
  not mark a table ready. Full masks include slots above 63.
- Submit verification retains differing observations of one descriptor even
  when its words return to their first value. Identical observations are
  deduplicated within the same chunk; the 16-byte direct map remains bounded.
- `VICTORY_RETIRE_FENCE_KEYED=1`: eligible explicit COM resource references
  may pass a blocked newer submission stamp. The original burial boundary,
  generic destructor gates and asynchronous release worker are preserved.
  Counters track references, not unique allocations or physical memory.
- `VICTORY_LIST_RESOURCE_KEEP=1`: a lazy 512-entry direct-mapped exact-pointer
  cache, 4 KiB per recording that uses it, deduplicates typed resource holds
  at nine selected call sites. Strong references remain in the original list
  hold vector until reset. A collision is a safe miss. Heterogeneous holds
  and descriptor heap references are unchanged; cumulative hit/miss counts
  are collected on completed or discarded recordings.
- No new cross-frame cache, split hazard epoch, source heap remap or weaker
  lifetime protocol. Adjacent destination copies are already coalesced; main
  and twin source slots alternate, so the proposed contiguous-source merge
  has no opportunity in the current layout. Prior pool audit found at most
  15 MiB logical capacity behind its FIFO head (223 samples), with no proven
  physical reclaim attributable to the sweep; keep `POOL_FENCED_SWEEP` off.

The first hotpath stack passed 2,131 workspace test results (71 ignored),
including the isolated child test in that log, before this follow-up.
The final integrated stack passed 2,141 reported test results (71 ignored,
including the isolated child test), Clippy with warnings denied, asset
policy (617 files) and diff checks. The existing-profile PGO release build
completed successfully; some stale profile counters were discarded by LLVM.
The final binary translated, validated and created all 16 selected compute
pipelines with the external candidate facts and idle-LDS switch enabled;
no approximate Wave32 fallback was reported for that set. The player EXE,
PDB and external facts were installed and their hashes verified against
the staged inputs; the previous files were backed up outside Git.
No gameplay or matched performance measurement was performed. Nighttime
visual parity and the native p99 goal remain unverified.
