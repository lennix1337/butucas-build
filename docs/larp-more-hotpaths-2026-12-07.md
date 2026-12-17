# Additional cache, memory and translation hotpaths

Local upstream refs were compared with the current implementation. Existing
water/lighting and descriptor candidates remain separate. No title run or
matched performance comparison is part of this change.

- Pipeline persistence uses one owner for serialization and atomic writes.
  Periodic requests do not queue or wait; a forced save drains the previous
  owner. Periodic saves defer under critical commit. The explicit diagnostic
  library lock still serializes calls. One snapshot buffer (256 MiB hard cap,
  128 MiB rotation), one sealed segment awaiting durable write, and 1024
  deferred references plus one drain are bounded separately. Reference counts
  do not bound driver memory. Failed writes retain dirty ownership; successful
  open snapshots acknowledge only their captured additions. An oversized
  segment disables binary persistence for this process, preserves older disk
  files and allows metadata-only saves. Runtime PSO ownership is unchanged;
  omitted cache-only stores may require compilation on a later run.
- `VICTORY_FETCH_IDLE_TRIM=1` (off): synchronous card-back and relay-owned
  fetch buffers publish completion after the existing GPU fence and joined
  CPU readers. Reuse disarms completion. Trim requires the exact completed
  fence (not device-removed MAX), 64 MiB/5 s normally or 16 MiB/2 s under
  pressure. The relay rechecks buffers eligible under pressure while idle.
  Reported sizes are allocation lengths, not measured physical reclaim.
- `cardmem.rs::Look::refresh` invalidates the timestamp before sampling and
  publishes heap bytes and DXGI figures together under the existing mutex.
  Heap-before-DXGI order is preserved, including unwind/recovery.
- `VICTORY_RECT_INPUT_LAYOUT=1` (off): immutable per-slot vertex layout for
  CPU rectangle expansion, preserving order, duplicates, per-instance
  exclusion, deferred reads and bounds. Deferred work owns metadata only.
- `copystat.rs` replaces temporary diagnostic vectors/strings with fixed
  arrays and one output string; fields and sampling are unchanged.
- `VICTORY_CONSOLE_DECODE_CACHE=1` (off): 16-entry per-thread cache, exact
  RIP and complete readable byte window including lookahead. The same
  snapshot is used for decode and compare-and-patch. No new permission
  cache or negative entries. Replay/TLS thunks check executable protection
  and instruction-cache flush before publication; failed unpublished
  allocations are freed.
- Clancy 1719c2c: retain distinct uniform/nonuniform heap indices during
  phi, common-expression and same-block load reuse.
- Kemerd 411a2746: partial non-d16 image writes only for a proven static
  table entry used by a single-channel integer atomic. Red receives its
  compact source or zero if omitted. General partial typed-buffer and
  multi-channel/d16 image stores remain refused: current resource metadata
  does not prove all format, component and out-of-bounds semantics.
- `VICTORY_RAW_CBV_DIAMOND=1` (off): removes the identical raw load arms only
  in the certified resource-heap scalar-load case. The root stride-SRV
  advertisement and other load forms are retained.

Memory-fault scratch, texture read cap, fixed-state deduplication, copyback
source deduplication and bounded storage counters already have equivalents.
No unproved video address-reuse invalidation, generic partial typed store,
new descriptor reaper or broad barrier weakening was added.

## Validation

Loader/shader test run: 532 reported passes, eight ignored. Integrated
workspace test run: 2,169 reported passes (including the isolated child
result), zero failures, 71 ignored. Workspace Clippy with all targets and
warnings denied passed after moving the fetch-cache test module below the
production items. Asset policy: 627 files accepted; diff checks clean.
The previous water candidates' synthetic tests passed as part of these
suites; the actual selected title shader corpus and live picture were not
validated. No player executable, installed facts, gameplay or FPS measurement
was changed or produced in this round.

The subsequent player integration enables the exact rectangle layout,
console decode cache and certified raw CBV load simplification in launcher
defaults. Fetch idle trim and the experimental memory and water policies
remain opt-in pending matched live validation. No measured frame gain is
claimed for the enabled switches.
