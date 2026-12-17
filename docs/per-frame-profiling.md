# Per-frame diagnosis: CPU, GPU, paging and presentation

This is an **instrumentation procedure**, not a performance optimization. The
release target remains native 60 fps (16.667 ms per frame, p95), without frame
generation or missing pixels. No setting in this procedure reduces the picture.

## Instruments and what their numbers mean

| Source | Resolution and scope | What it does **not** prove |
| --- | --- | --- |
| `VICTORY_FRAME_TIMES=1` | Frame intervals, rounded to 0.1 ms, emitted in approximately five-second batches by `frames.rs` | The log line's UTC stamp is a **batch emission**, not an individual frame timestamp |
| `VICTORY_FRAME_QPC=1` with frame times | QPC tick sampled at each completed `frames::presented()` call; the ticks match the interval ordinals, one batched log line and one bracketed UTC anchor per five seconds | A CPU presentation boundary is not a DXGI display flip, scanout, GPU completion, or the title's logical frame token |
| `flight.rs` in release | CPU thread spans and presentation marks, sampled GPU submission timings; default one stamped frame in four | GPU stamp intervals are not a per-draw GPU cost or a guarantee of coverage for every frame |
| `cpu-hardfault.wprp!Cpu` | Elevated ETW: CPU sampled stacks, context switch/ready stacks, process/thread, hard-fault stacks and DXGI Presents | A sampled CPU stack is not elapsed wall time; faults and Present need to be associated by PID and timestamp |
| `cpu-hardfault.wprp!CpuGpu` | Above plus DxgKrnl GPU scheduler/Present events | GPU scheduling is not a GPU shader execution-time measurement |
| `paging.csv`, `mem.txt`, `gpu.txt` | Windows **system-wide** page-ins (1 Hz), available/committed RAM; post-window process RAM/VRAM; untimestamped NVIDIA utilization | System-wide disk pages are not process hard faults; working set, shared, private, commit and VRAM are **not additive**; SM utilization is not per-frame GPU busy time |

The QPC flag is **off unless explicitly requested**, and is meaningful only
when `VICTORY_FRAME_TIMES=1` writes the release log. On every present, the extra
work is one QPC read and one `u64` appended to a second five-second `Count`
vector (roughly 2.4 KiB for 300 frames). The vector may occasionally grow
under the **existing** `Count` lock. There is no additional file write, disk
flush or *new* hot-path lock per frame. At the block boundary it logs
`frame ends, qpc hz=...` and a `frame qpc utc anchor` sampled between two
QPC reads around one UTC clock read. The analyzer labels a UTC projection from
that bracket as an **estimate**, bounded by its QPC width and also subject to
Windows clock accuracy; it never substitutes that for a directly observed UTC
timestamp. A missing, non-monotonic or implausibly broad bracket is rejected.
The flag's actual frame-time overhead still needs a controlled measurement.

`flight.rs` is already on in release unless `VICTORY_FLIGHT=0`. Its lock-free
per-thread rings hold up to 32 MiB combined. Dump snapshots retain **at most**
20 seconds, often less for a busy thread (a prior run retained about 4.5 s),
and can be overwritten. `VICTORY_FLIGHT_CARD_EVERY=1` adds stamps to all frames
instead of one in four. The code estimates at least ~0.1 ms/frame of additional
submission work in that mode, **not** a measured baseline overhead. Do not
turn it on to establish baseline p99. `TIMING=lists` uses diagnostics builds,
costs roughly 40 MiB for 600 live host lists plus GPU timestamps, and must be
measured separately. `TIMING=lite` also instruments commands; `TIMING=1` breaks
up lists and changes scheduling. None is a neutral release FPS measurement.

## Offline use (no game required)

From `D:\victory-gta6`:

```powershell
python -B -I scripts/capture/test_frame_diagnose.py -v
python -B -I scripts/capture/test_hardfault_profile.py -v
python -B -I scripts/capture/frame_diagnose.py D:/VIctory-data/profile/<capture-name>
```

The analyzer writes `<capture>/frame_diagnose/{frames.csv,blocks.csv,summary.json,report.md}`.
Use `--out D:/VIctory-data/profile/<separate-analysis>` to keep the original
capture intact. With a valid QPC/UTC anchor, it parses the **whole log** first
and selects each frame by its bracketed UTC **estimate** in the exact
`[window_start, window_end)` interval. This includes frames from a five-second
batch whose *log emission* is after the capture window; it excludes preceding
frames in batches that cross the start boundary. Without valid ticks/anchor,
the **legacy** behavior remains: select the *whole batch* by its log emission
time. This cannot precisely determine membership at the window boundaries.

`frames.csv` retains the per-interval ordinal, source log line, source
ordinal **within its original batch**, measured duration, real QPC end tick
(when present), `selection_method`, optional `frame_at_utc_estimate` and
`window_bracket_edge_ambiguous`. The **observed** `frame_at_utc` is always
empty: the UTC value is estimated, not directly recorded. Its numeric
`utc_estimate_uncertainty_ms` covers **half the QPC bracket only**; it cannot
bound Windows wall-clock error, drift, time jumps, or ETW clock conversion.
`summary.json.frame_selection` counts QPC selections, batch fallbacks, full
source/selected batches and brackets touching either window edge.

`blocks.csv` distinguishes original `source_frame_count` from selected
`frame_count`. It joins system paging only between successive **batch log**
timestamps, not to a frame or an individual fault. A nearby WARN is an
**emitted-in-anchor** association, never proof that it caused a frame. A folded
`E-GPU-PERF-DROP` preserves that its PSO wait, process hard-fault count and
thread-phase observations belong to the *worst five-second window* of a run,
not to every frame or even to the entire run. `summary.json` explicitly records
missing inputs, temporal alignment and the provenance of each metric.
`capture.sh` invokes `frame_diagnose.py` before `report.py`; the standard
report uses the fresh, capture/window-verified `frames.csv` so their frame
counts and p99 agree. Without an analyzer run (or with stale output), the
standard report retains its legacy batch-emission result.

The existing corrected 04/12 PGO capture has **7,553** frame intervals in 36
batches: p50 **23.4 ms**, p95 **34.9 ms**, p99 **42.4 ms**, p99.9 **61.5 ms**;
6,784 intervals exceed 16.667 ms, 19 exceed 50 ms, and one exceeds 100 ms.
That old executable did not emit per-present QPC ticks or an ETW hard-fault
trace, so the existing capture **does not isolate a causal per-frame stall**.

The later `native-frame60-1204-1204-2259` QUICK run has a 60-second
measurement window. The earlier batch-emission parser reported 1,600 frames
over 11 blocks (~55 seconds). Filtering the original `game.log` by QPC UTC
estimates yields **1,740 frames in 12 source blocks** (p50 33.8 ms,
p95 49.2 ms, p99 68.3 ms, p99.9 71.8 ms, 81 over 50 ms).
The exact `frame60-exact-utc-estimate.csv` retained outside Git is the
regression reference; do not treat these QUICK results as an A/B regression
from the different PGO executable. The anchor's narrow QPC bracket does **not**
prove a sub-microsecond-accurate Unix timestamp.

**04/12 follow-up:** the next `native-frame60-after-pgo-1204-1204-2335`
run selected 1,753 QPC intervals, but the player explicitly reported
starting gameplay during the measurement and the final screenshot shows the
weapon wheel. This was **not a controlled QUICK-versus-PGO A/B**. The values
remain observations, not a proven performance change. The ten remaining
investigations, memory/PSO evidence and future tests are in
[native-frame-followup-2026-12-04.md](native-frame-followup-2026-12-04.md).

## Future owner-authorized capture only

No run should be started solely because the tools have been added. First build
the appropriate new **release** or **quick release** with the QPC source; the
previous PGO executable used for the 04/12 comparison remains installed and
must not be silently replaced. Use an elevated Windows session if ETW is
needed. In Git Bash (without `MSYS2_ARG_CONV_EXCL='*'`, which breaks `cmd //c`
invocations), one example after explicit authorization is:

```bash
RELEASE=1 FRAME_DIAGNOSE=1 ETW_HARDFAULT=Cpu ETW_SECONDS=20 \
AT=240 MEASURE=180 FLIGHT_DUMP_AT=405 \
CAPTURE_LOG='warn,victory_gpu::frames=info,victory_gpu::flight=info' \
scripts/capture/capture.sh p99-per-frame \
VICTORY_FRAME_GEN=0 VICTORY_FRAMEGEN=0 VICTORY_FRAMEGEN_X=0 \
VICTORY_FRAME_INTERVAL_MS=16.667
```

Keep the same isolated save, scene, 1440p and DLSS Performance configuration
for a subsequent controlled comparison. The 180-second frame series captures
late p99 drift; **only its final** `ETW_SECONDS` are profiled to constrain ETL
size. `ETW_HARDFAULT=CpuGpu` adds GPU scheduler activity, but costs more and
does not replace true GPU timestamps. The ETW start is itself inside the
window: mark/exclude frames near `start_requested_unix` rather than mistaking
WPR startup work for title stutter. A flight dump also copies ring memory and
does background JSON I/O; mark/exclude its surrounding frames. The flight
dump's requested age is measured from the recorder's first event, not the
capture script's `t0`. It may lack the moment in question.

**Flight destination:** the game/launcher can override `VICTORY_LOG_FILE`.
The flight recorder may then write JSONs under `profile/runner`, even if
`FRAME_DIAGNOSE=1` put `game.log` in this capture. `capture.sh` now records
`game.pid` from the **exact runner executable path** and, after the game
exits, copies only complete `flight-<that PID>-<reason>-<n>.json` files whose
modification times belong to this run. Other PIDs, stale/invalid JSONs and
collisions are never copied/overwritten. Originals remain under runner;
`flight-copy-status.json` records copied/skipped filenames and
`flight-copy-errors.txt` any helper failures. If a crash interrupts an
asynchronous dump, the collector rejects the incomplete JSON. With
`FRESH_PATH=1`, the runner is the capture directory and no copy is needed.
This verification/copy is **after** the measured window, not in the frame path.
The `--copy-flight-only` CLI is strictly for a PID previously verified by
`capture.sh`, not an arbitrary historical process.

PresentMon is **not** started automatically: enabling another sampler without
a controlled overhead measurement would change the baseline.

`ETW_HARDFAULT` intentionally does **not** invoke UAC or call `wpr -cancel`.
Without Administrator elevation it writes
`etw-hardfault-status.txt: result=SKIPPED_NOT_ELEVATED` with the known WPR
`0xc5585011` restriction. If WPR is busy or fails it writes `etw-start.log`
and does not stop another trace. After a successful start the capture stops
its own session at the end, including on early exit, and writes
`cpu-hardfault.etl` and `etw-stop.log` outside the repository. Check the status,
ETL existence, possible lost events and PID in `game.pid` **before** drawing
conclusions. `PROFILE=1` remains the older independent mode and must not be
combined with `ETW_HARDFAULT` in a run. The new WPRP was schema/profile-checked
without elevation, but has **not** been validated by a successful real ETL.

The ETW process hard-fault event and its thread/stack are the source for a
process-specific fault attribution. Overlay DXGI Present and sampled
CPU/scheduler activity in WPA; correlate QPC/UTC boundaries with the same
clock domain, while checking the title's list/submit and the host's send/relay
spans from flight. Do not sum overlapping threads to obtain frame latency.

For translation and paging together, add `VICTORY_FLIGHT_QPC_ANCHOR=1` to
that capture. Retain a flight dump covering the short ETW interval. After
`frame_diagnose.py`, join the retained dump and ETW by the same base-frame
rows, naming the list threads present in the dump:

```bash
python scripts/capture/cpu_chain_diagnose.py <capture-dir> \
  --flight <capture-dir>/flight-<pid>-<reason>-<n>.json \
  --translation-thread victory-list-0 --translation-thread victory-list-1
```

`cpu_chain_diagnose/frames.csv` puts process `hard_faults` and
`translation_observed_wall_ms` beside `frame_ms`. The latter is the union of
the selected list threads' retained translation spans clipped to the frame,
so concurrent spans are not counted twice. Blank cells lack common coverage;
zero is not proof that no work occurred. Check ETW losses and the selected
streams before interpreting slow rows. This join does not prove dependency,
page ownership, or time that removing the fault or span would save.

If a particular GPU command remains suspect, collect a **separate** diagnostics
trace (with its own overhead) rather than claiming it is release frame time.

No game files, ETL, logs, screenshots, executable, PDB or title-specific
signatures belong in the Git tree; all measured outputs stay in the data
directory. No change here, by itself, improves FPS, RAM or rendering.
