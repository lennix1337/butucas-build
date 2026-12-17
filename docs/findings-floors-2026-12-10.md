# The three floors in Series X (10/12 evening)

Moved out of [findings.md](findings.md), which is at its size limit.

## The three floors in Series X (10/12 evening): the title makes 60, the CPU chain 21.8 ms, the card 23 ms

Series X, 1440p output, XeSS SR from 720p, LOD 1, both frame generations off, 16.667 ms interval, the seven
cumulative player switches on, the restored save seed, rotating camera after the 30 s settle, the game on the
desktop (the shell was in session 0, so the whole capture ran as a desktop task). PresentMon 2.6 recorded each
window; its helper refused both CSVs (`PARTIAL_CSV`), yet each has one row a frame and was read directly. Every
frame is "Composed: Flip" (a window, not the full screen swap).

**Control, the profile-guided candidate (`floor-ctl2-1210-1210-1802`, 30 s, 1,173 intervals, the first run of the
seven switches together).** Base QPC p50/p95/p99/max 25.0/33.0/37.6/113.3 ms, three world freezes. PresentMon:
`GPUBusy` p50/p95/p99 23.05/25.27/25.73 ms, `GPUWait` 1.57/8.24/12.84, `CPUBusy` 24.76/32.67/37.58. The card
drew 103 to 118 W at 69 to 94 % SM. The system paged in 2,002 pages a second on average (7,704 at most), 7.1 GiB
stayed available at the least, and the system's commit reached 40.1 of its 47.9 GiB limit (the game's own
24.9 GiB on 16.5 GiB already committed before it started). One run: its p99 is not compared with the 44 to 59 ms
of the earlier sequential controls.

**Floors, a quick `ab` build, one run (`floor-null-1210-1210-1806`, 64 s window).**
`VICTORY_AB=3,VICTORY_NULL_DRAWS+VICTORY_NULL_COMPUTE,VICTORY_NULL_GPU+VICTORY_NULL_GPU_CS`: phases of 3 s, the
first second of each left out, five phases an arm inside the window. PresentMon rows by phase:

| Arm | Frames | Frame p50 / p95 / p99 ms | `GPUBusy` p50 / p95 | `GPUWait` p50 | `CPUBusy` p50 |
|---|---:|---|---|---:|---:|
| control | 358 | 27.4 / 38.9 / 49.7 | 24.0 / 25.8 | 3.1 | 26.9 |
| all of our CPU work, no command on the card (`NULL_GPU`, `NULL_GPU_CS`) | 508 | 22.0 / 31.0 / 35.6 | 6.3 / 7.0 | 15.6 | 21.7 |
| no draw and no dispatch reaches a host list (`NULL_DRAWS`, `NULL_COMPUTE`) | 682 | 16.7 / 16.9 / 21.7 | 1.9 / 2.3 | 14.6 | 16.4 |
| both | 583 | 16.7 / 16.8 / 48.8 | 1.9 / 2.3 | 14.6 | 16.4 |

CPU a frame from the phase lines (medians of the phases, ms): control list 95, landing 23, submit 13.5, wide
11.6, ours besides 56, the rest of the process (the title's threads) 155; without card work list 91, submit
11.8, ours 21, the rest 148; without draws list 8.4, submit 1.7, ours 23.5, the rest 127.

What it says:
- The title alone holds the 16.667 ms tick in Series X (p95 16.9): its real floor is under the tick and this
  run cannot say by how much. The stalls left in those arms (p99 21.7 and 48.8 ms) are not explained.
- Our CPU chain alone, the card free, is 22.0 ms at the median and 31.0 at p95: 5.3 ms over the budget before
  the card does anything.
- The card is busy 23 to 24 ms of a 25 to 27 ms frame and waits 1.6 to 3.1 ms. Taking its commands away gives
  back 5.4 ms of the median, not 23: the two walls overlap, and each alone is over 16.667 ms.
- With draws the process uses about 330 ms of CPU a 27 ms frame (12 logical processors of 16); the title's
  threads take 127 ms a frame at the floor, most of a 16.7 ms frame on 7.6 processors.
- The quick build's control (27.4) is not the candidate's (25.0): compare arms inside the one run only.

## 11 December: acceptance and tail attribution

Owner acceptance is now native p95 <= 16.667 ms, zero intervals > 50 ms in
qualified gameplay, and substantial RAM/VRAM reductions at unchanged Series X
fidelity. The exact adjacent QPC deltas of the retained control above yield
1,173 intervals, p50 25.0326, p95 33.0506, p99 37.5989, p99.9 48.7455 and
maximum 113.3064 ms. Counts: 1,161 > 16.667 ms, eight > 40 ms, one > 50 ms.
FG counters are zero. Both timing criteria fail, and dropped work prevents
full-fidelity qualification. This is an offline reanalysis, not a new run.

The CPU-only p95 of 31.0 ms is 14.33 ms over budget; the observed GPU busy
p95 of 25.27 ms is 8.60 ms over budget. These costs overlap and cannot be
added. The retained memory snapshots show private commit about 23.15 GiB,
working set 14.21 GiB, DXGI local 7.65 GiB and nonlocal 2.22 GiB; these are
different, overlapping accounting categories. The measured internal holes
of texture/card/mapped/BAR pools total roughly 394 MiB, a theoretical ceiling
before relocation and retirement costs, not a measured reclaim. Another
roughly 656 MiB of empty blocks is reserve, not proven waste. Trimming alone
cannot establish the requested large memory saving.

The previous submission-lock span included work after lock acquisition. Split
it at acquisition, and add opt-in actual holder spans for holds >= 1 ms.
The previous hitch dump waited until the five-second reporting window ended;
busy flight rings could already have overwritten the offending frame. Add an
opt-in immediate dump at a world interval > 50 ms, retaining the existing
bounded quota/cooldown. Both changes are diagnostic only. The receipt now
checks exact QPC deltas rather than rounded intervals for the timing gate and
reports memory and paging separately. No new frame-time or memory improvement
is claimed.

### Integrated candidate, 11 December

The cold run (`clancy-shared-A-1211-1211-0115`) was refused: 2.9 FPS, 876 pending PSOs and 0.7 GiB available RAM.
After explicit preload, `clancy-shared-Awarm-1211-1211-0126` (same binary, all three new integration switches off)
measured 1,107 native intervals in 30 s: p50 26.6, p95 34.8928, p99 39.4, maximum 49.7 ms. Zero intervals > 50 ms,
no crash, 99.956% QPC window coverage, FG counters zero. Private commit 23.05 GiB, WS 16.92 GiB (window medians),
local/nonlocal 7.65/2.24 GiB (post-window), paging 1,878 pages/s mean. No comparable GPU busy trace was captured.
The maximum drop counter in the window was 456.6/frame; the cause lines identify disabled structure-builder
stages and one intentionally missing dispatch pipeline, not pending pipeline creation. Camera response and
image equivalence remain unverified. No default promotion or GiB-scale saving follows from this run.

### Shared refresh R2: isolated live comparison, 11 December

Same PGO executable `b658719bd287ee54147bfe9054eeec89bd7613a1826469cc8f68f221b00e5ea6`,
preload, Series X/XeSS SR 720p to 1440p, LOD 1, FG counters zero, pool-growth and XMA cursor off.
Both 30 s windows completed without a crash; the only requested switch difference was shared refresh.

| Native base-present measure | A: off, 0140 | B: on, 0143 |
|---|---:|---:|
| Adjacent QPC intervals | 1,008 | 931 |
| Throughput (FPS) | 33.60 | 31.04 |
| p95 exact (ms) | 40.0246 | 42.5450 |
| p99 (ms) | 51.8 | 47.0 |
| Maximum (ms) | 59.6 | 57.0 |
| Above 50 ms | 13 | 3 |
| Median private commit (GiB) | 22.4944 | 22.4293 |
| Median working set (GiB) | 17.4317 | 17.6602 |
| DXGI local, post-window (GiB) | 7.2664 | 7.3042 |
| System paging mean (pages/s) | 7,426 | 2,160 |
| Maximum dropped draws/frame | 500.2 | 492.0 |

`clancy-shared-r2-A-1211-1211-0140` and `clancy-shared-r2-B-1211-1211-0143` have complete
QPC coverage, no pending PSOs, and observed camera rotation, not independent causal input verification.
Mean parked CLOSE count/resumptions changed from 0.669/0.666 to 5.7/5.7 per frame; suspended
time sum from 1.77 to 14.52 ms/frame (overlapping, not a wall-time delta). Send span fell
11.14 to 6.93 ms, idle between sends rose 8.82 to 12.30 ms, urgent READY wait sum rose
104.52 to 117.97 ms/frame. No causal improvement established: one pair, differing system paging,
lower throughput, worse p95 and unqualified visuals. Keep shared refresh opt-in; no RAM/VRAM
saving credited. No installer replacement, public release or default promotion.

### Transport and graphics correctness, 11 December

`VICTORY_SEND_BAR_DIRECT=1` avoids the UP_QUEUE bounce only for a successful GPU_UPLOAD allocation
of the submission's own immutable send bytes. Both recording paths retain the same Memory in
CardPlan until completion; ordinary upload fallback retains the existing copy-queue path. Four
64 KiB real GPU readbacks, including copy and scatter and alternating Own/Sends recording, matched
every byte. This does not establish a gameplay speedup or permanent backing savings. The option
and SEND_BAR remain opt-in.

The Vulkan probe (`VICTORY_REBAR_PROBE=1`) uses a unique exact DXGI LUID on a discrete adapter,
valid single-node identity, and CPU-visible device-local memory types/heaps. The real adapter
reported 12,579,766,272 bytes; that is aperture evidence, not a BIOS read or allocation permission.
D3D12 OPTIONS16 and actual successful allocation remain the GPU_UPLOAD authority.

XeSS-FG HUD-less ONLY_NOW tagging now brackets the resource in exact COPY_SOURCE and restores
its incoming state even on a refused tag. The RTX 4070 SUPER SDK 3.0.2 smoke fixture with a
separate HUD-less COPY_DEST source passed in immediate and deferred modes (ten generated presents
each). No claim of complete live visual equivalence or native performance improvement.

An isolated real-driver library ownership probe mapped two immutable segments (167,307,440 bytes),
created and released their actual D3D12 pipeline library objects twice, with mappings retained.
Private commit fell 901,120 and 905,216 bytes respectively on release; first creation 108.33 ms,
second 7.15 ms. Working set fell substantially only after unmapping. This does not test loaded PSOs;
do not convert the mapped cache file sizes into reclaimed private commit, or force cold reopen.

### R3 transport live comparison, 11 December

Same executable `8bce1c4cd448fc6dc0d9ea612e37b1649797e325fb90c49a8b0655805853a782`,
using the retained PGO profile (profile mismatch warnings remain). The same save and Series X,
XeSS SR 720p to 1440p, LOD 1, FG off, preload, and 30 s world window were used. A requested
SEND_BAR=0; B requested SEND_BAR=1, with SEND_BAR_DIRECT=1 in both. This compares the combined
BAR/direct path with the ordinary upload path, not the direct switch in isolation. Shared refresh,
pool growth and XMA cursor were off. No crash; no concurrent builds.

| Native base-present measure | A: 0203 | B: 0206 |
|---|---:|---:|
| Intervals | 1053 | 1022 |
| Throughput (FPS) | 35.09 | 34.06 |
| p50 (ms) | 27.6134 | 28.3025 |
| p95 (ms) | 41.3396 | 42.0356 |
| p99 (ms) | 52.0322 | 55.7774 |
| Maximum (ms) | 62.9249 | 69.7291 |
| Above 50 ms | 17 | 26 |
| Median private commit (GiB) | 22.9882 | 23.1469 |
| Median working set (GiB) | 16.8577 | 15.3334 |
| DXGI local post-window (GiB) | 7.5672 | 7.7868 |
| DXGI nonlocal post-window (GiB) | 2.2496 | 2.1445 |
| System paging mean (pages/s) | 2679 | 2852 |
| Minimum available RAM (MiB) | 6187 | 8189 |
| Maximum dropped draws/frame | 475.6 | 487.9 |

Captures: `clancy-transport-r3-A-1211-1211-0203`, `clancy-transport-r3-B-1211-1211-0206`.
Both receipts have complete adjacent QPC intervals, zero FG counters and no pending PSOs in the
window; neither passes the visual gate or native timing gate. GPU busy was not measured comparably.
The drop reasons identify disabled structure-builder stages and one explicitly excluded dispatch,
not a queue of unfinished PSOs. Independent input/visual equivalence remains unverified. System
paging and available RAM differ; the lower working set alone is not evidence of lower backing.
Keep BAR/direct opt-in: p95, p99, throughput and hitch counts all regress in this pair, private
commit and local GPU snapshot rise. Do not credit a causal GiB-scale saving or promote defaults.

Further architectural audit: fully live title page sections cannot be freed on the basis of size
alone. Dispatch fusion requires exact descriptor generation and read/write intervals, including
cross-queue dependencies. OMM needs exact alpha semantics and conservative coverage, not point
samples. Neither a cache statistic nor an excluded pass is an acceptable substitute for ownership
or rendering equivalence. These work items remain open.

## 11/12: restoration and ownership follow-up

- Console BVH diagnostic on the archived R3 executable: preload took 338 s,
  reported 21,057 library pipelines and 121 additions, with no compile failures
  in that preload. The game stopped at 64 s, before a valid world window.
  The trace ends in the title's heartbeat watchdog, not a demonstrated BVH
  fault. No builder admission, postbuild producer/consumer receipt or restored
  picture was observed. The selected older observer fixture also omitted 113
  current heap-feed/range-lock facts; the cold startup and missing hooks
  confound attribution. Do not compare it to the normal A/B or enable BVH.
- A corrected private fixture now preserves all 701 current facts and adds
  precisely 38 observer-only facts, with exact parsed-union and compression
  table equality checks. Its isolated runner was syntax-checked, not executed.
  The system drive holding the cache and save copies had only 3.23 GiB free;
  the seed alone takes 1.09 GiB. No previous candidate or capture was removed.
- Replay dependency audit: all 298 adjacent pairs of the repeated single-group
  dispatch overlap a writable view. This proves zero admissions under the
  conservative whole-view disjointness rule, not individual byte collisions.
  The measured >32-thread compute candidates require shared memory, barriers,
  wave operations or atomics; the remaining hot dispatches already use 32
  threads. No fusion, wave folding or synchronization change was admitted.
- GPU_UPLOAD geometry backing: five sparse buffers, 286 mapped 4 MiB chunks
  (1,144 MiB) in R3 B; no wholly empty buffer established. The difference
  between reserved address space and mapped chunks is not a physical allocation.
  Local buffer hooks lack the complete lock/unlock and reader ownership proof
  required by the sibling's directly borrowed write-combined path. No port
  or additional physical backing saving was certified.
- XMA packet-cursor reuse now compares the exact preceding packet bytes before
  trusting its cached frame index. Same-address refill regression covered;
  18 format tests passed (4 ignored), and 14 HLE audio tests passed with the
  cursor enabled as well as with the default configuration. No live gain
  measured; retain the experimental switch default.
- Loaded-PSO probe: reuse the production idle-generation detach operation,
  with actual COM ownership, immutable segment mappings and load-only driver
  calls; no compile/store fallback for PSOs. Three idle-generation tests pass.
  The initial probe accidentally changed the shader-cache fingerprint through
  test instrumentation; that change was removed. With normal play settings
  and in-memory shader translation, 512 parsed entries yielded 51 eligible
  names but zero exact loads in each selected segment batch (recent and older).
  No live cohort was formed and no memory figure follows. The ignored probe
  fails closed until a matching persisted cohort is supplied. Do not promote
  a more aggressive eviction policy or claim a private-commit reduction.

## 11/12: E-volume migration and R4 qualification

- New captures, save copies and PGO outputs live under `E:/victory-next-1211`;
  the old captures, candidates and installed executable are unchanged. The
  86.84 GiB shader cache and existing pipeline library remain on D:; copying
  them wholesale would exceed the free E: capacity. A new stable runner path
  is used on E:, so a D:-runner measurement is historical, not a matched A/B.
  The capture lock remains global and live save destinations cannot be reused.
  Bash syntax and all 192 Python capture tests passed.
- The corrected 701+38-fact BVH fixture was subsequently run from the archived
  R3 binary on E: (`clancy-bvh-current-E-1211-1211-0237`). Preload 24 s,
  21,057 cached pipelines, no compile failures in preload. All 17 heap-feed
  hooks and the range allocator hook installed. The observer armed. The world
  was reached, camera acknowledged, but the gate lost steady gameplay during
  settle and stopped at 95 s. At one point there were 2,757 pending PSOs and
  about 6 FPS; later available RAM fell to 0.6 GiB. A 645 ms freeze included
  304 ms waiting for BVH sizes and 204 ms landing. Actual size-sync activity
  is not a correlated getter/allocation/compact receipt. No such correlated
  receipt, watchdog crash, or verified restored picture was observed. This
  is not a qualified frame-time or fidelity result, and does not establish
  the cause of the earlier watchdog.
- The standalone ownership observer and production PIECES hooks previously
  competed for the same three entry points. The loader now preflights both
  certificates on the original bytes, installs production pieces, then uses
  its shared create/lock/release callbacks and a distinct unlock hook. If
  pieces does not install, the observer uses its original four detours.
  Mismatched or partial admission fails closed. Four ownership tests pass;
  the external 701+25-fact ownership fixture is ready for a live run. No
  backing allocation is removed and no lifetime proof is inferred from the
  installation alone.
- PSO ownership now carries actual library-load provenance through the exact
  COM deduplication cache. `VICTORY_PIPELINE_IDLE_LOADED=1` is an opt-in
  replacement for the historical timing approximation, retaining the existing
  idle/worker/reader and compile-time guards. The real-driver probe selects
  persisted names from the current driver receipt and still requires real
  loads. Of 2,500 parsed entries, 696 were eligible/persisted, 197 loaded, and
  64 distinct PSOs met the bounded cohort criterion. Live reader leases prevented
  detach; the production detach and subsequent exact reload worked. The
  private commit was 426,565,632 bytes before, while held, after release and
  after a ten-second settle. This warmed sample demonstrates no private-commit
  gain, not an upper bound on all driver memory. No default promotion.
  Pipeline suite: 113 passed, three ignored; the hardware probe passed separately.
- The next structural compute candidate is a 64-thread wave-counter pass
  measured at 0.42–0.45 ms in replay. Leader-only atomics and counter
  initialization require an exact reconvergence and group-sharing proof; the
  unsafe adjacent-dispatch fusion is not retried. Water's second divergent
  LDS initialization still fails the acyclic-region proof. Neither candidate
  is implemented or admitted as an optimization here.
- R4 instrumented build used a fresh raw profile directory on E:. Its verified
  rotating-world training window completed with 619 intervals and no crash;
  instrumented p50/p95/p99 were 47.8/67.8/80.8 ms. These timings are not a
  release comparison. The raw profile contains execution of the current source
  including actual gameplay, and may also contain preload/startup execution.

The fresh PGO release build completed with one partial-profile warning in the
GameInput reader. The merged profile is 9,370,208 bytes and the executable is
23,248,384 bytes (SHA-256 `94c05c3e0559aba7903b67134dabe632755b5e41d2731725bc3ec91cdbd9f9eb`).
All three following 30-second windows used the same E: runner, save and native
preset; no concurrent builds, crashes or pending PSOs in the windows. R4-base
and R4-XMA differ only in the XMA cursor switch. The R3 control is the archived
binary, so the R3/R4 difference includes both code and PGO.

| Arm | p50 ms | p95 ms | p99 ms | >50 ms | Commit GiB (median) | WS GiB (median) | Local VRAM GiB (end) | Pages in/s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| R3 control E: | 32.6 | 47.0848 | 57.3 | 33 | 23.5292 | 17.9435 | 7.8766 | 2409 |
| R4 base | 32.7 | 46.8573 | 60.9 | 32 | 22.6613 | 19.4181 | 7.2850 | 3737 |
| R4 XMA | 32.2 | 43.7860 | 50.8 | 12 | 22.6943 | 17.9629 | 7.2272 | 2237 |

Receipts: `r3-control-E-1211-1211-0306` (896 intervals),
`r4-base-E-1211-1211-0259` (891), `r4-xma-E-1211-1211-0303` (909).
FG counters were zero and QPC coverage complete. The XMA arm had 29 foreground
samples; both others had 30. Peak dropped draws/frame were 508.7, 493.0 and
511.6 respectively. Minimum available RAM was 4804, 2393 and 4600 MiB;
post-window nonlocal VRAM was 2.2074, 2.0878 and 2.0341 GiB. There is no
comparable GPU Busy trace; dmon utilization is not per-frame GPU Busy.
Although R4-XMA has lower observed tails and R4 has about 0.83–0.87 GiB
less median private commit than the R3 control, paging, workload and visual
qualification are not equivalent. All three fail native timing/hitch and
visual eligibility. Keep the cursor experimental; no promotion of R4 or
individual performance switches. The ownership fixture has not yet had a
live qualification run. No complete backing, BVH, water, decal or OMM
admission is claimed. Installed executable and prior artifacts are preserved.

### Post-R4: scoped publication and landing gather

- `VICTORY_BVH_SIZE_PREFIX=1` (off by default) inserts a nonjoinable marker
  after the requesting submission. Same-queue predecessor recordings are
  translated without globally draining folded queues; an ordered relay prefix
  is captured under the submission lock, then waited outside that lock. Forced
  waits invalidate the receipt. An unresolved marker is retried at present,
  not reported as a successful publication. The legacy path is retained.
  The prefix covers already-enqueued host work, not an exact per-address GPU
  producer; this is not a proof of guest allocation or compacted-size use.
- `VICTORY_RELAY_FLAG_KEYS=1` (off by default) gathers flagged piece keys
  directly and retains the sorted, deduplicated union across partial ranges.
  It avoids the intermediate full flags vector, not landing or synchronization.
- Targeted GPU crate tests passed: `size_prefix` (3) and
  `a_piece_flagged_under_one_range_is_fetched_under_all` (1). No new GPU
  readback, gameplay, PGO or default-promotion result for these changes.
- Native compaction review: the owned-address shortcut is not reachable in
  the current implementation. The ordinary shadow/copy/relay route needs a
  generation-bound actual transfer and guest allocation receipt before native
  compaction can be admitted. A private producer result alone is insufficient.
- R4 logs do not establish live duplicate CPU backing by allocation class.
  Idle snapshot capacity is only about 9–12 MiB; the card shadow span is not
  CPU snapshot backing. A complete lifetime/reader proof and actual allocation
  accounting remain prerequisites to removing backing. An external R4 runner
  with ownership-observer logging is prepared on E: for the next idle window.

The archived R4 observer run (`r4-own-E-1211`) armed the shared production
hooks with PIECES enabled. It ended at 95 s before a world measurement,
with an unhandled title null write and severe memory pressure (last brief
ledger sample: 490 MiB available RAM). Cause is not established. The 81
contiguous candidate events were all creates, totaling 1,228,368 logical
bytes; no lock/unlock/release event or lifetime proof. This is neither a
physical allocation census nor a valid performance arm. Keep all old backing.

Two independent source changes were applied after that capture:

- Deliberate relative raw mouse packets latch prompt activity only for the
  active foreground capture; release clears the latch, small packets do not
  accumulate and opposite packets cannot cancel an observed event. Adapted
  from the Clancy-Larp input/prompt behavior, without replacing GameInput.
  GameInput tests: 41 passed, 1 hardware-dependent test ignored.
- `VICTORY_WAVE_LEADER_TICKET=1` (off by default): restricted whole-group
  ticket prologue for a 64x1x1 Wave64 compute shader on Wave32, without guest
  LDS or paired-wave lowering. Only wave leaders claim the original encoded
  ticket; a private LDS receipt and two mandatory group barriers preserve
  permitted arbitration. Three focused shader tests passed (refusals,
  encoding model, CFG/optimizer and conditional DXIL validation). Actual
  translation admission and hardware replay equivalence are not yet verified.
  The shader-cache identity includes the switch and translator source; old
  cache artifacts are retained, both experimental arms require independent
  warming. No performance or visual improvement claimed.

  Hardware follow-up: a quick-diag build translated the selected actual
  program in both arms (42,896 -> 43,028 DXIL bytes). The exact override
  was required and admitted in one pipeline in each arm. On the retained
  capture, order 0/1 measured 19.93/19.84 ms, order 1/0 measured
  19.86/19.85 ms (median of 13 loops each). The target compute remained
  0.45 ms in both orders and all four arms matched the recorded presented
  bytes in 13/13 loops. No repeatable gain. The tested patch, executable,
  logs, overrides and images are archived externally on E:. Only this
  experimental patch was reversed in the working tree before R5 PGO to
  avoid a global translation-cache invalidation for an unqualified gain.
