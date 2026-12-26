# Building, running, measuring and debugging

Part 10 of the map of how one frame of the title is rendered by this layer.
It is the only part about tools, not about the frame. The parts about the
frame are [01-frame-and-threads.md](01-frame-and-threads.md),
[02-recording.md](02-recording.md),
[03-descriptors-and-constants.md](03-descriptors-and-constants.md),
[04-memory-copies.md](04-memory-copies.md),
[05-submission.md](05-submission.md), [06-landing.md](06-landing.md),
[07-textures.md](07-textures.md),
[08-pipelines-and-shaders.md](08-pipelines-and-shaders.md) and
[09-present-indirect-rt.md](09-present-indirect-rt.md).

Checked against the tree of 2026-12-01 (branch claude/fps30-integ, commit c5d42b6a and later).
A statement marked "inferred" was read from code but not run.

## 1. What it is for

A change to this layer is judged by two things: the picture and the frame
time. Both come from a run of the game, which is noisy, so the tree has a
build recipe, a run script, an in-run A/B, a set of probes that name who waits
or what bytes were wrong, a frame recorder with a replay, and a log whose
lines can be grepped. This part says which tool answers which question, and
gives a playbook for five kinds of fault.

## 2. Where it sits

The tools hang on the frame; they are not stages of it.

| tool | entry point | fed from |
|---|---|---|
| in-run A/B | `ab.rs::presented` | called by `queue.rs::frame_ends` when the title's present ends (`ab` builds) |
| switch readers | `switch.rs` macros `toggled!`, `toggled_off!`, `asked_for!` | every switch of the layer |
| frame lines | `frames.rs::presented` (builds without `diagnostics`), `copystat.rs` (diagnostics builds) | the present |
| freeze watchdog | `freeze.rs::presented` starts it, `freeze.rs::enter` marks phases | the present, and every named span |
| timeline | `timeline/record.rs`, `timeline/report.rs` | spans, waits, wakes, card stamps |
| card time per list | `host/card_time.rs`, `host/card_split.rs` | `HostList` stamps, the heaps' wait |
| up-copy check | `host/upcheck.rs` (`on`, `record`, `at_rest`) | `host/submit.rs::submit_cut` and the refreshes |
| pop watch | `popwatch.rs` | every presented frame in the asked seconds |
| recorder, replay | `replay/record.rs`, `replay/play.rs`, `apps/victory/src/replay.rs` | the host's D3D12 objects (hooked) |
| card time by command, live (`VICTORY_CARD_PASSES`, `ab` or diagnostics; docs/replay.md) | `replay/passes.rs` | the host's lists and queues (hooked) |
| burn probes | `burn.rs::spin`, `host/burn.rs`, `cores.rs::burn_frame` | stage entry points (below) |
| run script | `scripts/capture/capture.sh` | the launcher `Play-VIctory.cmd` |

Output: lines of the log (stderr and `VICTORY_LOG_FILE`), files named by a switch,
and the run folder of capture.sh.

## 3. Threads

- `ab::presented` runs on the thread that ends the title's present (the line's
  thread of 01). It takes the one `PHASE` mutex. At a phase change it calls the
  `change` closure of `frame_ends` (leaves the async submit lane when
  `VICTORY_ASYNC_SUBMIT` goes off, switches D3D12 background work), then stores
  the new bits (`BITS`, relaxed atomic). Other threads read the bits with no lock.
  Every reader of a switch therefore sees a flip at some moment inside a frame.
- The freeze watchdog is two threads, `victory-freeze` (looks every 50 ms) and
  `victory-freeze-card` (card and memory snapshot). They are started at the first
  present, only if `VICTORY_FREEZE_MS` is not 0. `enter` is two relaxed stores in the
  calling thread's own slot: no lock.
- Dip probes record on the list threads (they run inside the list's recording),
  and read back on the thread that resets the list, after the list has run.
  The output file is one `BufWriter` under one mutex.
- Pop watch reads frames back and makes them small on a thread of its own.
- `victory-sample` (timeline) samples the title's threads; the timeline hooks wrap
  the waiting functions of both the title's imports and ours, so a run with the
  timeline is another run.
- `victory-card-burn` (host/burn.rs) and the CPU burn threads (cores.rs) are
  started at the first present when their switch is set or named in `VICTORY_AB`.
- capture.sh waits for nobody in the game; it waits for `capture.lock` (below).

## 4. Data

The title facts and files are embedded in the executable (`victory_core::title`): a worktree or a test needs no folder. `VICTORY_TITLE_DIR` overrides them for a developer.

### 4.1 The switch macros (switch.rs)

- `toggled!("X")`: on unless the variable is `0`. Read once in a `OnceLock`.
- `toggled_off!("X")`: off unless the variable is set and not `0`. Read once.
- `asked_for!("X")`: off unless the variable is exactly `1`. Read once.
- All three tell the flight recorder what they read (`flight::read`): the switches line and the
  dump name each as `on`, `off` or `ab`.
- In a build with the `ab` feature, each of the three first asks
  `ab::bit(name)`. If `VICTORY_AB` names the switch, the static keeps the bit
  number and every call reads `ab::on(bit)` (live). The switch's own variable
  is then not read at all. Without the feature the value is read once, forever.
- Plain `switch::on(name)`, `std::env::var(..)` inside a `OnceLock`, and `switch::parsed` are
  not live: `VICTORY_AB` cannot name them. docs/measuring.md lists switches that act
  at load and cannot be flipped; trust that list only as far as the reader is
  checked (the file says its list came from a draft).
- `ab::pick` and `ab::bit` are the older direct readers (`ab::pick(name)` returns
  `Option<bool>`).

### 4.2 ab.rs

- `VICTORY_AB=<seconds>[r],<switch>[,<switch>..]`. Seconds must be above 1.0
  (above 0.4 with `r`). Up to 8 switches, up to 24 with `r`. A value that does not
  parse gives no phases and no message (the run of findings.md "fct1" was void
  for this: `VICTORY_AB=1` has no seconds above 1 and no switch). Names are the full
  `VICTORY_*` names; abrun.sh adds the prefix for you.
- Phase number is `floor(elapsed / seconds)` since the first present. Without `r`,
  switch n is on in the phases whose number has bit n: phase 0 has every named
  switch OFF, whatever the launcher or the variable said, and all combinations
  follow in turn. With `r`, phases come in pairs (2k, 2k+1) that are exact
  opposites; phase 0 is all off, phase 1 all on, the rest drawn by splitmix64.
- Left out of a phase: its first second (first 0.3 s with `r`). With `r`, the
  first phase restarts until the average frame has 1,000 draws, so the load is
  no phase. Without `r` it is not skipped: abfx.py has `--from` for that.
- One line per phase, target `victory_gpu::frames`:
  `A/B phase N bits B on [..]: F frames, mean .. ms, median .., p90 .., p95 .., p99 .., D draws a frame, cpu ms a frame list .. submit .. wide .. ours .. rest ..`.
  The `cpu` part is the thread cycle time per group (names `victory-list-*`,
  `victory-submit*`, `victory-wide*`, other `victory-*`, the rest), from
  `QueryThreadCycleTime`.
- Features: `ab` (crates/victory-gpu/Cargo.toml; apps/victory forwards it through
  victory-hle) is enough for `VICTORY_AB`. `diagnostics` includes `ab` and adds the
  heavy probes. The comment there says a diagnostics build doubles the cost of
  translating a list, so an A/B in it weighs the wrong thing: use an `ab` build
  for timing (findings.md uses "quick `ab` builds").

### 4.3 What a run leaves (capture.sh)

Folder `<data dir>\profile\<name>-<mmdd-hhmm>`: `game.log` (copy of the log),
`window` (two Unix times: the measured window), `t0`, `memstart.txt`, `mem.txt`
(working set, commit, VRAM, shared), `gpu.txt` (nvidia-smi dmon),
`paging.csv` (typeperf), `screen.png` (taken after the window, because a
screen copy stalls the present), `victory.exe` and its pdb, `report.md` (made by
scripts/capture/report.py), `errors.json` (the error ledger tool, if present),
and with the video wrapper `game.mp4`, `video.json`, `pops-right.csv`.
The run's exe is copied to one fixed path (`...\profile\runner\victory.exe`) so the
driver's shader cache, keyed by exe path, stays warm.
Bytes: none of this touches the frame's bytes except the probes in 4.4.

### 4.4 Probes: where their bytes are

| probe | what the card writes | who reads it | size |
|---|---|---|---|
| `GPU_TIMING_LISTS` (card_time) | 4 timestamps per host list into a query heap, resolved into a read-back buffer at list close | the PC, once per landing | 32 B per list (a 64 KiB block each: some 40 MB for 600 lists, per its doc) |
| `card_split` | one timestamp before and one after the heaps' Wait, and around the hash/compare/ambient passes | the PC when the line is made | 8 B a stamp; tiny closed lists made ahead |
| `UPCOPY_CHECK` | a compare dispatch of card words against the CPU side before each send, and a whole-copy compare at rest | the PC (log) | the bytes go up twice more |
| `CARD_BURN_US` | a counting dispatch on our queue, once per frame | nothing; stamps only | a 256 B buffer |

In every probe the title's CPU bytes are read with `read_into` (the fault-safe
reader) on the thread that prepares the submission: that is a copy from title
memory into our PC memory, so a probe adds a hop. That is why a run with a
probe is not a count (4.5 and 9).

### 4.5 Flicker counting is outside the tree

<data dir>\tools\flicker\pops.py reads game.mp4 and video.json, scales to
a grey 476x260 picture of 10x10 blocks, keeps frames that differ from the one
before, and counts frames that differ from both neighbours while the
neighbours agree (the "reversal" of a block above `--thresh`). `--from-x 0.62`
looks at the right 38 % of the picture and writes `pops-right.csv` (else
`pops.csv`). It also splits the bad frames by the A/B bits it finds in game.log.
`tools/fps60/real.py <run>..` keeps pops with score above 450 (the character's arm
moves score under 400). `tools/fps60/absent.py <run>..` counts video frames in
which two fixed regions (ferns, pot plants) lack high-frequency energy, which
catches stretches of several frames that the one-frame count cannot.
`tools/fps60/flx.sh <name> <exe folder>` runs 62 s of video of an older exe through
the present launcher and prints the count. `tools/flicker/acf.py`, `hist.py`
are frame-time statistics of the `frame times, ms:` lines inside the window.
These scripts hard-code regions of the street save: they are valid only there.

## 5. Step by step

### 5.1 Build

1. Player build: `cargo build --release --locked -p victory`, with
   `VICTORY_REPLACE_PACK_DIR` naming the folder of replacement programs (step 4);
   without it the exe holds none, the ray tracing walks are the translator's (`VICTORY_RT_AUTO`), and `capture.sh` refuses it.
2. A/B build for timing: `--profile quick --features ab` (inferred from
   Cargo features and findings.md; the capture.sh name for it is `QUICK=1 RELEASE=1`).
3. Diagnostics build: `cargo build --locked --profile diag -p victory --features diagnostics`
   (`QUICK=1` is `quick-diag`). The profile alone does not build the probes.
4. In a worktree set `VICTORY_DLSS_SDK`, `VICTORY_REPLACE_PACK_DIR` (the
   absolute path of `shaders-replace/out`, where it exists) and a shared
   `CARGO_TARGET_DIR` (AGENTS.md). Check the exe: `A/B phase` must be in it for an A/B, and
   "this build has no DLSS" must not be.
5. Profile-guided release: `scripts/pgo.sh train` builds an instrumented exe in
   `$PGO/train` (`<data dir>/pgo`), you play or capture with it (counters every
   20 s), then `scripts/pgo.sh use` merges them and builds `$PGO/use` with
   `-Ctarget-cpu=x86-64-v3`. It needs `VICTORY_DLSS_SDK` and `llvm-tools`.
6. Gates (AGENTS.md): two clippy runs, `cargo test --workspace --locked`,
   `cargo xtask policy` (xtask/src/policy.rs: the asset policy).

### 5.2 One measured run (capture.sh)

`[RELEASE=1] [QUICK=1] [TIMING=1|lite|lists] [PROFILE=1] [TIMELINE=1] [MEASURE=20] [AT=s] capture.sh <name> [VAR=value ..]`

1. Pick the build dir from the flags; refuse ("NOT RUN", exit 2) if any
   `crates/**/*.rs` is newer than the exe. `apps/` is not looked at.
2. Copy the exe to the run folder, take a ticket in `capture.queue/`, wait for
   `capture.lock` (the oldest live ticket only). Wait while another victory.exe
   runs; end orphan copies under `profile\`.
3. Wait up to 60 s for rustc/cargo/link; if one still runs the run is marked
   "a build was running" and its numbers are void.
4. Preload (every shader translated, known pipelines built) when exe plus
   switches differ from the last preloaded set (key in `runner/preloaded`);
   `PRELOAD=0|1` forces. Then `scripts/clean-memory.ps1` unless `CLEAN=0`.
5. Start `Play-VIctory.cmd` (diag build: `Play-VIctory.cmd diag`) with
   `VICTORY_KEYS` pressing Enter through the menus (until `KEYS_UNTIL`, 120 s).
   Over ssh (session 0) it uses a scheduled task on the desktop.
6. Wait for a steady world: lines with at least `WORLD_DRAWS` (1000) draws a
   frame, `WORLD_SETTLE` (6) of them, then three within 10 %. Give up at 240 s
   (no load dip) or 270 s. `AT=<s>` holds the start. Under `MIN_FPS` (5): stop.
7. Measure `MEASURE` seconds: write `window`, start nvidia-smi and typeperf, the
   optional wpr trace (`cpu.wprp`), then screenshot, memory, copy the log, kill
   the game, `report.py`, then the error ledger tool.
8. The release build logs `warn,victory_gpu::frames=info` and `VICTORY_FRAME_TIMES=1`
   (`CAPTURE_LOG` overrides). The diag build logs `info` to `last-diag.log`.

Wrappers outside the tree (`target/` is not in git): `target/fps-measure.sh` (sets the bench
data folder, `PRELOAD=0`, `VICTORY_FRAME_INTERVAL_MS=16.667`, calls capture.sh),
`target/fps-visual.sh` (adds a video of the game window by `target/fps-video.ps1`),
`<data dir>\abrun.sh <name> <seconds> "SWITCH SWITCH" [VAR=value]` (a factorial
run with `VICTORY_AB=1.2r,...`, then abmany.py for p50, mean, p95, cpu, list, submit,
ours). `target/` is git-ignored, so `cargo clean` or a fresh clone loses them.

### 5.3 Reading an A/B

1. `python -I scripts/capture/abfx.py <run>` pairs off/on phases of like draw count
   (tolerance 10 %, at least 5 frames, 1,000 draws) and prints the median of
   the pair differences. `--min-pairs 40` is its default; `--from N` skips the
   load; `--window-only` keeps only the capture window.
2. For many switches at once (`r` mode): `abmany.py <run> --what p50|mean|p95|list|submit|wide|ours|rest|cpu`.
   It fits a drifting level plus one effect per switch; effect divided by its
   error of 2 or more is a finding. `<data dir>\tools\abmain.py <run> [from]` does a
   main-effect fit for phases that set several switches (needs the `cpu` part).
3. Bars (docs/measuring.md): 40 or more pairs and a median that keeps its sign
   in two runs; under 1 ms is noise; both median and p90 not worse.

### 5.4 Record and replay one frame

1. Diagnostics build. `VICTORY_RECORD=<folder>` (outside the repo), plus
   `VICTORY_RECORD_AT=<s>|f<frame>` or the file `<folder>\go`.
   `scripts/capture/visual-bug.sh arm|go|check|look|pixel|skip|all <name> [X,Y]`
   wraps it (captures to `<data dir>/rec/<name>`).
2. The title stands still about 5 s: the card is drained at the frame's first
   submission and its memory copied out (8 GB of card memory in the made-up
   frame of replay.md), then drained again before each later submission to
   write what the CPU changed. `frame.bin` means done, `failed.txt` means not,
   `notes.txt` lists what could not be recorded (read it first). With host ray
   tracing on, the builds, the standing structures and their addresses are kept
   too (docs/replay.md "Ray tracing").
3. `victory replay <capture> [--loops N] [--timing detailed] [experiment]`
   (apps/victory/src/replay.rs, crates/victory-gpu/src/replay). Experiments are
   in docs/replay.md; the ones used most: `--pixel x,y` (which commands write a
   texel), `--skip-shader`, `--flow`, `--slots`, `--images`, `--diverge`, `--upcopies`.
4. Replay is of CARD work only: a fault that is in how the CPU side prepared
   bytes is already inside the recording. A race between flights is not
   reproduced: the replay merges copies so as not to put a recorded run's atomics
   over its own (`--no-merge` removes that).

### 5.5 Each diagnostic, in one line

- `VICTORY_FREEZE_MS=<ms>` (default 250; 0 off; read once; both builds): the
  watchdog logs, target `victory_gpu::freeze`, `frozen: no frame presented for N ms; thread T (name) in 'phase' for N ms; ...`,
  then `freeze over: the frame took N ms; seen every 50 ms in: ...`, and an
  info line `the card and the PC: ...; commit left ..`. They are WARN only once the world is up
  (`pipeline::failures::world_up`); in the load they are INFO, which a default
  `warn` level hides. The `frozen` lines' `in:` are the longest phases; where all phases together cover
  less than half of the stand the line says for how long no thread of the layer was in one. The watchdog also logs
  `where threads stand in a freeze:` (id E-GPU-FREEZE-STANDING): the threads in a fault or waiting for a page, and, in
  a stand of 2 s or more that the phases do not cover, the line's, the send thread, the relay and the title's threads
  (12 at most).
  Wrap new long waits in `freeze::enter("name")`.
- `VICTORY_FREEZE_FENCE_WAIT=1` with `VICTORY_LOG=warn,victory_gpu::freeze=info` adds the active fence identity, value and elapsed time at instrumented host waits to the watchdog snapshot (up to 16). It does not change queue signals, waits or lifetimes. A completed-value removal sentinel is reported as such.
- **The flight recorder** (`flight.rs`, always on in every build; `VICTORY_FLIGHT=0` off,
  `VICTORY_FLIGHT_CARD=0` leaves out the card's timestamp lists). One run tells what each
  part did, with no A/B and no diagnostics build:
  - memory: up to 96 thread rings and two card rings: 1 MiB of events for each of the first 32 threads and
    the card's two, 256 KiB for the 64 after them (48 MiB of threads at most, made as threads record).
    Published rings stay alive for recorders and dump readers. A candidate that loses
    the atomic slot registration was never published; its ring and event buffer are
    freed immediately, rather than being abandoned beside the bounded registry.
  - a line a second, target `victory_gpu::flight`: `flight: <fps> fps over <s> s; card <ms>
    ms/frame (<n> submissions: ours <ms>, title compute queue <ms>), <ms> idle between ours (cut by
    what it waited for: the title's next call, ours before the hand-over, the send thread, after the call),
    longest <ms>, <n> stamps lost; <n> sends, <n> events kept and <n> spans too short to keep a frame; recorder
    about <ms> ms/frame of CPU; counters/sum: name=n/sum`. The card's figures are over the frames stamped (one in
    four: `VICTORY_FLIGHT_CARD_EVERY`, 1 for all; a stamp list costs the sending thread 7 to 15 us); a submission is
    dated from its send or the end of the one before it, with the end stamped by one list behind it. A second
    line, `flight pole: the slowest frame of the second took <ms>: the presenting thread '<name>' waited <ms> in
    '<span>'; most work of its own in it: '<thread>' <ms> ('<span>', <ms>), ...`, is worked out beside the title from
    the rings (span names, self time; the diagnostics timeline's report does it from waits and wake-ups).
    `VICTORY_FLIGHT_DUMP_AT=<s>[,<s>]` writes the rings (reason `at`) when the run is that old; `capture.sh` and
    `pmq.sh` set it to the middle of the measure window (`FLIGHT_DUMP_AT=0` for none).
    `card ? ms (no stamps read yet)` is the first 120 frames (the lists are made then, on a thread
    of their own) or `VICTORY_FLIGHT_CARD=0`. Counters are those that moved in the second.
  - at the first present, `flight recorder on ...; VICTORY variables set in this process: ...`
    (every `VICTORY_*` the process has, with its value): the answer to "was `X` on".
    A switch read through `toggled!`/`toggled_off!`/`asked_for!` also comes out in `flight: switches
    read so far` (later in the run) and in every dump, as `NAME=on|off|ab`. A switch read with a
    plain `std::env::var` is only in the first list.
  - `crate::tally!("switch.what", amount)` counts what a switch did at a place (not per draw: a
    shared atomic). Give the unit in the name. Counters now: `present_deadline.held_us`,
    `.card_not_done`, `.late_us`; `async_submit.pushes`; `async_compute.split_submissions`;
    `fence_park.waits_asked`. A switch that does something new adds its own where it acts, and
    says at the same place when it falls back and why (`switch.fell_back_<why>`).
  - dumps: the rings (the last 32 K events a thread, and of those only the last 20 s, 5 us spans and longer, a mark at each
    present, the card's submissions as two threads of their own) as a Chrome/Perfetto trace
    `flight-<run>-<reason>-<n>.json` beside the run log (`VICTORY_LOG_FILE`) or in the folder of
    victory.exe: on the first three freezes (`freeze`), a crash (`crash-<run>.flight.json` with
    the other crash files), the F10 key (`key`) and at exit (`exit`). With
    `VICTORY_FLIGHT_ON_SEVERE_DROP=1` a separate one-shot dump (`severe-drop`) is taken
    after the first world window with p95 at least 100 ms, outside the startup freeze quota.
    `otherData` holds the
    switches, the variables and the second-by-second history.
  - `python -I scripts/flight/list_waits.py <trace>...` prints what the frame waits for list translation: the
    line's idle time cut by whether the title had submitted and how many list threads translate meanwhile, read
    two ways (the records do not say which call a job came from), with the what-ifs for frames the present holds and
    frames it does not.
  - since 22/12: a stale pass of 4 ms or more leaves numbers in its thread's ring (instant events
    `stale pass: ...` with `args.value`: copies, calls, pieces left on the card and not read, stale
    pages, us asking / finding / locks / page loops / reading title memory / comparing / noting);
    spans `a touch lands what was left on the card`, `waiting for a copy's merge lock`, `waiting for
    a pool's turn`, `a pool's last jobs`; counter `lazy.landed_at_a_touch`.
  - **names for what a write fault waited for, and the whole run** (`VICTORY_FLIGHT_NAMES=1`, off by default;
    `watch/names.rs`, `flight/stream.rs`; 23/12, [findings](../findings-fault-names-2026-12-23.md)): each fault on a
    guarded page as an event with its page, writing instruction, who guarded it, each lock waited for and who held it
    since when; every hold of those locks of 5 us or more; and every ring appended to `flight-<run>-whole-0.bin` beside
    the run log, so that a long frame is never outside the record. With `VICTORY_JOB_TIMES=1` the title's jobs are in it.
    Reading: in a fault's event, landing and protection time leave each other and the waits for our locks out; a holder at
    `watch/ring_soft.rs` is a fault that waits for block claims under the shared guards, not the cause.
  - **what a stall was** (`flight/dispatch.rs`, `flight/sampler.rs`; 22/12, on with the recorder). Press F10
    while it is slow (or take the dump of a freeze or a severe drop), then
    `python -I scripts/flight/summary.py <dump> [--stalls N] [--exe victory.exe]`. It says the worst long frames
    and long spans in words, and a table by cause. What the dump holds for it:
    - every span or timed driver call of 5 ms or more: `ran_us` (on a processor), `switches`, `waits` (a bit
      for each `KWAIT_REASON` of the switches inside it) and the large allocations of its thread
      (`made`, `made_kib`, `freed`, `freed_kib`: 64 KiB or more through the global allocator, not the card's
      heaps nor `VirtualAlloc`);
    - `stack of a long span`: a list chunk or reset that stood 8 ms, looked at once or twice: `state` and `wait`
      (the thread's state and `KWAIT_REASON` just before the look), `at` (module and offset), `syscall` (just
      past a `syscall` instruction), `through` (modules of the stack), `ours`
      (return addresses in our executable, unwound);
    - `process memory: faults, commit MiB` every 4 ms and `process hard page faults` once a second, in the
      sampler's ring: whole process, not the thread;
    - `long frame: us, median us`: a frame over 1.5 x the median of the 64 before it and 8 ms past it (not
      behind another window, not an interval of 2 s or more); counter `frame.long_us` in the flight line.
    Reading it: off the processor, the looks name the cause: ready is `had no processor`, waiting is its reason.
    `from the disk` is said only for a look that waited (`Executive` or `PageIn`) outside a `syscall` while the
    process's hard faults rose. `waited for another thread` is a lock, condition, park or channel. Without a
    look (under 8 ms, or another thread than a chunk's or reset's) the bits hold no durations: one kind is
    said as the cause, more as `more than one reason`. Spans that wait by design (`BY_DESIGN` in the script)
    are listed apart. `worked while the process took many faults or ...`: 1,000 faults meanwhile or 4 MiB
    made and freed, which switch no thread.
  - `python -I scripts/flight/summary.py <trace>` prints the history and the busy time of each thread;
    `--window T0 T1` narrows it, `--diff A0 A1 B0 B1` compares two windows per frame (card, threads,
    spans, counters). Spans are inclusive: a thread's busy time is the union of its spans.
    `<trace...> --walls [MIN_MS]` gives each stage of the CPU chain (line, list threads, relay, send) in ms a frame, waits apart (only spans named in the script's `WAITS`; a new wait span goes there),
    p50/p95/p99 over the frames of all the traces given, or over those of MIN_MS or more.
    Pipeline waits are spans of their own (`waiting for a host ... pipeline`), so a long chunk with no span
    inside it did not wait for a pipeline.
  - since 22/12: work of ours at a place in a title list (`list::external`: the upscaling, ray tracing builds) is
    the span `work of ours in a list`; the upscaling inside it is `the upscaling of a
    list`, with `DLSS: the inputs prepared`, `waiting for Streamline's calls`, `waiting for a Streamline frame
    token` (both waits in `--walls`), `slEvaluateFeature` (a timed driver call) and `frame generation: the inputs'
    snapshot` inside.
  - since 22/12: a driver call timed by `freeze::call` that took 1 ms or more is a span under its name (committed
    buffers and heaps made, `CreateCommandAllocator`, `reset of a command allocator` / `list`, `release of ...` by the
    sweeps and of host lists let go, `reset: ...` the two parts of a host list's reset that call the driver); 5 ms or
    more also goes into the slow calls of the log's lines. Each second of the dump's history has `ram_free_mib`,
    `commit_left_mib`, `page_faults` (that second's), `card_used_mib` / `card_budget_mib` (the freeze sampler's last)
    and `ram_pressure` (`residency::pressured`); `summary.py` prints them beside the frames, to date a full card, a PC
    short of memory or paging against what got slower ([findings-late-session](../findings-late-session-2026-12-22.md)).
  - Cost: 14 ns a span too short to keep (two clock reads), about 22 ns a span that is kept; the card's
    lists cost two more lists in each `ExecuteCommandLists` (measure with `VICTORY_AB=2,VICTORY_FLIGHT_CARD`).
    Memory: 1 MiB a recording thread, 32 threads at most, made at a thread's first event.
- `VICTORY_TIMELINE=<file>` or `<from s>[+<from s>..],<frames>,<file>` (diagnostics;
  `_AT` default 60, `_FRAMES` default 3): a Chrome/Perfetto JSON plus a `.txt` chain of
  work and waits for each present. capture.sh `TIMELINE=1` is `85,3,<run>\timeline.json`.
  Log: `the timeline begins`, `the timeline is written`.
- `VICTORY_GPU_TIMING` (diagnostics, read once; `_AT=<s>`, `_SYNC=1`): each list timed
  alone. It changes the frame; `_LITE` stamps each command without splitting;
  `_LISTS` stamps only each list and prelude and also prints the split of the card's
  span into our lists, waits of ours and the rest. `_LITE` and `_LISTS` are live in
  `VICTORY_AB`. Lines: `the card's time by host list (VICTORY_GPU_TIMING_LISTS)`,
  `the card's time split, direct queue, per frame`, `the card's time by command`.
- Always-on stats (diagnostics builds, every 5 s): `<fps> fps, <ms> ms/frame (<cpu> preparing: copies .. textures ..; .. on the GPU; ..), N draws/frame, dropped N without a host pipeline (N being made) ..`,
  `the card's clock per frame: nothing of ours queued .. ms (the card about N% busy by this count) ..; the submitting thread stood waiting for the card .. ms`,
  `waited for flights, per frame: .. ms in .. waits for <kind> +<len> (last at ..)`,
  `the line's thread in this window, ms: worked .. empty .. stuck .. title at presents .. room ..`,
  `frame times, ms: ..`. The release (no `diagnostics`) build prints
  `<fps> fps, <ms> ms/frame (release), N draws/frame, N dropped, N pipelines being made`
  and `frame times, ms:` only with `VICTORY_FRAME_TIMES=1`; with `ab` it adds
  `marks:`, `compare hot:` and the `tables made ..` family.
- `VICTORY_POP_WATCH=<from>-<to>[,..]` (diagnostics; seconds since start; `_POP_FOLDER`,
  `_POP_ALL=1`): reads back every frame in the window, 640x360, 16x16 blocks,
  and counts blips, steps and lone blocks. Line `pop watch: frame N at S s: .. blips ..`.
  It ties to `VICTORY_KEEP_SHOWN` and `VICTORY_UPLOAD_AHEAD` in its summary; it was
  written for texture pops, and the flicker investigation used video instead.
- `VICTORY_UPCOPY_CHECK=1` (read once, not live): see 8. It turns the send-behind
  path off (`host.rs` `aside` test) and the echo path, so a checked run is not a normal run.
- `VICTORY_BURN_TITLE|BURN_LAND|BURN_SUBMIT|BURN_LIST` (`ab` builds, `toggled_off!`,
  so live in `VICTORY_AB`): `burn::spin` for `VICTORY_BURN_US` us (250) at the
  present, the landing, the submission, a list's recording. `VICTORY_BURN_CARD` calls
  `host::awake::burn`. `VICTORY_BURN=<n>` (diagnostics) spins n threads of ours;
  `VICTORY_CARD_BURN_US=<us>` (`ab` builds) puts a counting dispatch on our
  queue. A stage whose burn moves the median is on the frame's critical path.
- `VICTORY_D3D12_DEBUG=1`, `VICTORY_D3D12_DRED=light` (also `replay --breadcrumbs`),
  `VICTORY_FAULT_BOOK` (scripts/faultbook.py), `VICTORY_FETCH_CHECK=1`
  (`host/torn.rs`: counts fetched pieces that were not what their flight ended with),
  `VICTORY_CARD_STEPS` (a feature, not a probe; stage 2 in the launcher).
  With `VICTORY_D3D12_DRED=light` explicitly set, release builds also ask
  the runtime for automatic operation breadcrumbs and page-fault data, but not
  the debug layer, marker text or diagnostics-only list notes. The default
  stays page-fault data only: breadcrumb tracking has an unmeasured cost and
  is for one diagnostic run, not the normal player build. If a device is lost,
  the resulting report may identify the interrupted list/operation; it does
  not necessarily identify the source of the failure.
  Full diagnostics preserve the complete marker text; UTF-16 marker strings
  of up to 120 code units use stack storage instead of a separate allocation.

### 5.6 Probes kept as a patch (flicker-probes-1201.patch)

The flicker probes are not in the tree. The patch is
`<data dir>\patches\flicker-probes-1201.patch`; apply it with `git apply`
on commit c5d42b6a. All need an `ab` build. What each one shows:

- `VICTORY_DIP_WATCH=<file>` (`host/dip.rs`): a pipeline-statistics query over
  each list, one line `L` a list and frame (input assembly, vertex, clipper,
  pixel, compute and mesh counters), and `F` for each present.
- `VICTORY_DIP_DRAWS=a,b`: each mesh draw of the pipelines named counted alone (`D`
  lines), with the ranges it reads as the title had them when recorded, when
  submitted and as the card read them.
- `VICTORY_DIP_BEGINS`, `_DIP_INPUTS`: the card side of small ranges before a shader
  writes them and of the ranges the list refreshes (`B`, `A` lines); `_DIP_STEPS=<f>`
  writes a list's steps (`S`).
- `VICTORY_CROSS_WATCH=1`: refreshes that take bytes a flight may write through
  another copy of the same title memory; `VICTORY_KEPT_WHERE=1`: where
  `LAND_NEWER` kept the title's dwords over the card's.
- `VICTORY_PRESENT_HOLD=1|2` (`behind::probe_hold`): at each present wait until
  the card has run all that was sent (2: landed too). It answers whether a fault
  needs two frames in the air.
- Also in it: the `SEND_ONCE`, `ROUND_INSIDE`, `THIN_AFTER` and `THIN_LOOKED`
  switches (tried.md).

The dip probes change the timing: a query a list raised the flicker count
(wcd2 372 in 2,343 even with `WC_NO_BACK`) and allm1 (a query on every mesh draw)
took 108 ms a frame and showed no vanishing. A run with one is not a count.

## 6. Switches

Defaults are those of `Play-VIctory.cmd` (the launcher clears every `VICTORY_*`
variable of the shell first, per AGENTS.md; pass by `-More` or as `VAR=value` to
capture.sh). "live" means the reader is one of the three macros and
the switch can be named in `VICTORY_AB` in an `ab` build.

| name | launcher | what it changes | read |
|---|---|---|---|
| `VICTORY_AB` | not set | in-run phases, section 4.2 | once (`OnceLock`) |
| `VICTORY_LOG`, `RUST_LOG` | `info` for diag, else `warn` | log filter (`EnvFilter`), e.g. `warn,victory_gpu::frames=info` | once |
| `VICTORY_LOG_FILE` | not set (diag: stderr to `last-diag.log`) | appends to a file | once |
| `VICTORY_LOG_ASYNC` | 1 | log lines queued to a thread | once |
| `VICTORY_LOG_WINDOW` | not set (capture.sh sets 0) | the launcher opens a tail window | launcher |
| `VICTORY_FRAME_TIMES` | not set | the frame-times line in a build without diagnostics | live (`toggled_off!`) |
| `VICTORY_FRAME_INTERVAL_MS` | 16.667 | the title's rate patched to 60 | once, loader |
| `VICTORY_FREEZE_MS` | not set (250) | watchdog threshold, 0 off | once |
| `VICTORY_FREEZE_FENCE_WAIT` | unset (off) | exact active host fence waits in INFO freeze snapshots; no synchronization change | once |
| `VICTORY_FLIGHT`, `VICTORY_FLIGHT_CARD` | on | flight recorder; its card timestamp lists | live with `VICTORY_AB` |
| `VICTORY_TIMELINE`, `_AT`, `_FRAMES` | not set | timeline | once |
| `VICTORY_GPU_TIMING`, `_AT`, `_SYNC` | not set | per-list timing (diag) | once |
| `VICTORY_GPU_TIMING_LITE`, `_LISTS` | not set | cheaper timing | live (`asked_for!`) |
| `VICTORY_POP_WATCH`, `_POP_FOLDER`, `_POP_ALL` | not set | pop watch (diag) | once |
| `VICTORY_UPCOPY_CHECK` | not set | the up-copy check | once, exactly `1` |
| `VICTORY_FETCH_CHECK` | not set | torn-fetch counter | once (`var_os`) |
| `VICTORY_BURN_TITLE/LAND/SUBMIT/LIST/CARD` | not set | time burned at a stage | live |
| `VICTORY_BURN_US` | not set (250) | length of one burn | once |
| `VICTORY_BURN`, `VICTORY_CARD_BURN_US` | not set | thread and card burn | live when named, else once |
| `VICTORY_RECORD`, `_AT`, `_FRAMES`, `_ALWAYS` | not set | frame recorder (diag) | once |
| `VICTORY_D3D12_DEBUG`, `_DRED` | not set | debug layer; DRED page faults by default, exactly `light` opts into release breadcrumbs | once |
| `VICTORY_PRELOAD_ONLY`, `_PRELOAD_AUTO` | not set / not set | launcher: preload and stop; auto-preload (0 never) | launcher |
| `VICTORY_CLEAN_MEMORY` | auto | 0 skips clean-memory.ps1; 1 retains unconditional cleanup; auto skips if at least 20 GiB physical and 24 GiB commit headroom are available | launcher |
| `VICTORY_RUNNER` | not set | the exe the launcher runs | launcher |

Switches that the flicker probes move (all in docs/tried.md): see section 8.4. The probes themselves are a patch (5.6).

Writer census (`VICTORY_ANNOUNCE_CENSUS=<folder>`, diagnostics build, `announce.rs`): who writes and reads title memory, by
code address. Needs `VICTORY_NATIVE_R2=0` and `VICTORY_LAND_ONLY_READ=0`; resolve with `scripts/announce-resolve.py`.

## 7. Invariants and races

- A switch named in `VICTORY_AB` ignores its own variable, and starts OFF in phase
  0. A launcher default of 1 does not apply to it in an A/B run. A reader that
  caches the flag in its own static (not through the macros) is not flipped:
  the A/B then measures nothing. Check the reader first.
- A bad `VICTORY_AB` string is silently ignored (4.2).
- An A/B cannot see slow effects (caches, residency) and its phases share
  one scene only if the camera is still: the benchmark keeps sending buttons
  (findings.md, "paired-before1" entry) and `AT` fixes the window.
- Probes change the run. Known: a pipeline-statistics query a list raised the
  flicker count (findings.md, "wcd2 372 in 2,343 even with WC_NO_BACK");
  `UPCOPY_CHECK` turns the echo path and the recording behind off;
  `GPU_TIMING` runs every list alone; the diagnostics build is 5 to 10 ms
  slower than a player's (docs/measuring.md); the timeline wraps the waits. A count taken
  with a probe is not a count of the plain build.
- One game at a time: `capture.lock`. Never delete it or kill a game that is not
  yours (AGENTS.md). Do not start a capture while someone plays.
- Process Lasso (SmartTrim, ProBalance) and builds beside a run void it.
  capture.sh marks both.
- A cold start (new translator, new driver or exe path) poisons a run: zero
  draws dropped for pipeline and zero pipelines being made is the warm test.
- Known gaps in the tools, from reading:
  - `freeze` lines before the world are INFO and hidden by the default level.

## 8. How to look at it, and the playbooks

### 8.1 Grep words (strip colour first)

`sed 's/\x1b\[[0-9;]*m//g' game.log | grep -E "..."`. Run Python with `-I`.

| question | grep |
|---|---|
| frame rate, draws, dropped draws, pipelines being made | `ms/frame` |
| frame times | `frame times, ms:` |
| A/B | `A/B phase` |
| a freeze | `frozen:`, `freeze over`, `where threads stand` |
| who the submitting thread waits for | `waited for flights`, `the line's thread` |
| card busy or waiting for us | `the card's clock per frame`, `the card's time split`, `the card's time by host list` |
| stale or older bytes | `up-copy check`, `dwords the title had written over` |
| the late-landing machinery | `marks:`, `compare hot`, `pages sent whole`, `fills that read a copy at its place` |
| memory | `memory at the start` (memstart.txt), `commit left` in the freeze snapshot |
| errors | `WARN`, `ERROR`, ids `E-GPU-..` (docs/errors.md) |

Targets in use: `victory_gpu::frames` (36 call sites), `victory_gpu::freeze`,
`victory_gpu::frame`, `title`, `streamline`. Set
`VICTORY_LOG=warn,victory_gpu::frames=info` to see the stats and A/B lines in a
release build.

### 8.2 Tests that cover this area

- `ab.rs` has one unit test (parse, random pairs, summary). `switch.rs` tests
  `value_is_on`.
- `cargo test -p victory-gpu --features diagnostics` runs `tests/replay.rs` (a
  small program replayed byte for byte; `VICTORY_TEST_D3D_DEBUG=1` adds the
  debug layer). `tests/replay_big.rs` is `--ignored`. GPU tests must pick the
  high-performance adapter (the machine has an AMD iGPU as adapter 0).
- No test covers the dip probes, cross watch, or the capture scripts (not found).
- `play/bound.rs` prints are unit tested on made-up values; the recipe of
  `visual-bug.sh` was "not run against a real capture" when replay.md was written.

### 8.3 Playbook: wrong picture

(dark, slabs, speckle, a mirror showing sky, missing texture; docs/visual-fault.md has the long form)

1. Look at `screen.png` of a capture run, and `grep "ms/frame"` for dropped draws and
   pipelines being made. Many dropped or being made: a cold start. Run once
   more warm before anything else. Also check `VICTORY_LEVELS_ON_DEMAND` and
   `VICTORY_FRAME_INTERVAL_MS` (0 darkens: it removes the indirect light).
2. Record the frame (5.4) with the fault on screen, then
   `visual-bug.sh look` and `pixel <name> X,Y`. The last command that writes the
   texel is the pass. A format, swizzle or a constant naming the wrong slot is
   in what it printed. If replay draws the fault too, it is card-side: fix
   there. If replay draws it right, the bytes were wrong only in the game: go
   to the flicker playbook.
3. `skip <name> X,Y` leaves out each shader that wrote it, one run each; the one
   whose removal removes the fault makes it. Then compare the translation with
   an independent translation (outside the tree).

### 8.4 Playbook: flicker (one frame in which something that stands still is missing)

The worked example is findings.md, "The flicker and the frame, 30/11" and the
entries of 1/12 (runs dipb, dipe, wcn1, so2, th1, ta1, lk2, vf3 ...). There were
two faults with the same picture. The added one (`EARLY_SIGNAL`, `MARKS`,
`PLACED_FORWARD`, `RESULTS_RING`: a landing over ring memory the title gave to a
new frame) is still open with the first two, which stay off (`RESULTS_RING` is on
again since 5/12). The launcher's own (some 10 in
108 s) was found last and is mended. Order of the steps, and what each answer
meant there:

1. **Count it with video, not with the eye.** `target/fps-visual.sh` or `flx.sh`
   (a 60 to 120 s window), then `pops.py <run> --from-x 0.62`, `real.py`, and
   `absent.py` for stretches. Count per 1,000 distinct frames. A count under
   about 0.5 is the floor; before the mend the launcher's own was 2 to 3 per 1,000.
   One run is small: the entries use 25 to 118 s and say "small counts".
2. **Does it need frames in the air together?** `VICTORY_LATE_WAIT=1|2` (or the
   present-hold probe of the patch, 5.6). In the example, hold 1 gave 5 in 2,059
   frames against 105 in 4,914 for the added flicker; `LATE_WAIT=0` gave 0 in
   1,559 for the launcher's own too. Meaning: a race between submissions in
   flight, or a timing that hides a fault. Step 8 shows it was the second.
3. **Which switch moves it?** `VICTORY_AB=2,<a>,<b>,..` with the video running, and
   `pops.py` splits the bad frames by switch. In the example it found
   `EARLY_SIGNAL`, `PLACED_FORWARD`, `RESULTS_RING` raise it, `MARKS` less, and
   the other 14 or so shortcuts do not. Treat a switch that "only moves the
   timing" as a symptom, not a cause (entry "no switch is the cause").
   Beware confounded sets (switches that were nearly always on together) and
   a probe that raises the count itself.
4. **What did the card draw?** The dip probe (patch, 5.6; `L` lines): in a bad frame
   the same list had the same mesh groups as its neighbours and 10 to 15 %
   fewer primitives past the clipper. So culling and arguments were right; a
   draw read wrong input.
5. **Which draw, what did it read?** The draw probe (`D` lines): compare
   `recorded | sent | seen` for each part. In every bad draw the list began 1, 2 or
   4 entries in: a counter that should have been 0 held an earlier flight's value.
6. **Who wrote it?** The range and step probes (`B`, `A`, `S` lines),
   `UPCOPY_CHECK` (older values sent up), the cross watch and the kept-where probe
   of the patch. In the example, the first two corrections said "not that"; the
   last ones showed the mechanism of the added flicker: a landing of an earlier
   flight's results over memory the title had given out again, plus a page sent
   whole over what the card wrote since.
7. **Test a fix by count and by looking at neighbours.** `WC_NO_BACK=1` cut the
   count (9 in 2,756 against 105) but pictures showed plants gone for
   whole stretches, which only `absent.py` and the eye see. "A count alone is no verdict".
   `SEND_ONCE` and `ROUND_INSIDE` were tried the same way and taken out.
8. **The launcher's own: bisect the timing knobs, then record what was read.**
   Everything above followed the added flicker; the launcher's own stayed after
   the four switches were off. Each run changed one knob of the late parts and
   was counted over 100 s or more: `THIN=0` 0 of 3,076 (th1; 35.7 ms p50 against
   22 to 23); `THIN_THREADS` 1, 2, 3 0 (tt1, tt2, tt3), 6 some 10, at any frame rate
   from 25 to 43; `SUBMIT_DEPTH=1` with six threads 11 (sd1), joining off 14 (jn0),
   `PRETAKE=0` 10, `LATE_WAIT_LISTS=1` 1: not how far the title is ahead nor the
   landing; six threads with 600 us burnt per recording 0 (bl1): slowing the
   translation hides it. `THIN_AFTER=1` (a recording translated only once
   submitted) 0 of 4,536 (ta1). So something a translation reads before the
   submission is not final. `THIN_LOOKED=1` (a probe that read what each
   translation read again at the submission, lk1, lk2) named it: the title writes
   descriptor records again between the translation of a list and its submission,
   79 lists a second, the same few table slots every frame, so a draw got another
   draw's constants or views. `THIN_VERIFY=1` keeps the early translation and
   looks again once submitted (02, section 5.2): 0 of 4,546 frames, ferns absent 0
   of 6,480, 24.3 ms p50 / 35.2 p95 against 10 vanishings at 22.9 / 33.2 (vf3,
   pt0). On in the launchers. THIN_AFTER and THIN_LOOKED were taken out.

The rule from it: a fault that goes away with fewer threads, a slower
translator or a translation made later is a read made too early. Do not hunt it
in the landing or the card. Put a probe where the early read happens that keeps
what it read, read it again at the end of the window the title may change it in,
and count the differences a second. Also: two faults with one picture are told
apart by the count at the launcher's own set, before a mechanism found on the
set that makes more of them is trusted for the rest. A probe can raise the count
itself (the dip query a list did), so a run with a probe is not a count.

First three things to run for a new report: (a) `flx.sh` or fps-visual with
the launcher defaults, to get a count and an exe hash; (b) the same with
`VICTORY_LATE_WAIT=0` and with `VICTORY_THIN_THREADS=1`, to learn if it is a race
of flights or a read made early; (c) `VICTORY_AB=2r,<suspects>` with video and `pops.py`.

### 8.5 Playbook: late frame (stutter, a heap of slow frames)

1. `grep "frame times, ms:"` and the histogram `tools/flicker/hist.py <run>`
   (or ftper.py, ftime.py). Two heaps (one at 14 to 21 ms, one at 25 to 33)
   mean something waits at a fixed place; one long tail means freezes.
   In findings.md the second heap was 9.7 ms more submit-thread standing in the long
   frames, almost all in `relay_wait` at `submit_cut` and a settle.
2. `grep "waited for flights|the line's thread"`: the kind of the wait
   (lists in the air, a synchronous submission, a blocking fence) and its
   size at one address; "worked / empty / stuck" says if the line's thread
   waits for the title or the title for it. The example found 55 to 65 waits of 14 ms in 5 s
   on a fill of 240 bytes, which led to `PLACED_FORWARD`.
3. `VICTORY_BURN_*` in an A/B says which stage the frame waits for;
   `GPU_TIMING_LISTS` says if the card is idle between lists (then it is CPU);
   a wpr trace (`capture.sh PROFILE=1` and `tools/waitchain`) gives the critical path.
   Frame bounds must be DXGI present events. Do not conclude "bus bound" from nvidia-smi.

### 8.6 Playbook: freeze (no present for 250 ms or more)

1. `grep -E "frozen:|freeze over|where threads stand"`. The thread and
   phase named are what to look at (example above: `victory-late-wait` in
   "helper: landed lists reset and given back", paging at 0.7 GiB free). The
   first run of `report.md` also counts freezes as boot, load and world.
2. Read the "paging:" tail and "commit left": under about 3 GiB free the layer
   pages (AGENTS.md). Many hard page reads: memory, not code.
3. The flight recorder writes `flight-<run>-freeze-<n>.json` at the freeze's start: what every thread
   did in the seconds before (`scripts/flight/summary.py`, or Perfetto).
4. `VICTORY_FREEZE_MS=55` finds smaller ones (memory note "mini freezes").
   A stall with no named phase: add `freeze::enter` there, rerun.
5. A freeze that goes on in the world also says the title's chunk pool (`E-GPU-FREEZE-CHUNK-POOL`): 0 free and many
   "in lists not submitted" with the card idle is a recorder waiting for a chunk that cannot come back (the freeze of
   20/12, docs/findings.md "Native R2's ring"). The same numbers are in the `native r2:` line every window.

### 8.7 Playbook: memory

1. `memstart.txt`, `mem.txt` and `paging.csv` of the run; `mem.txt` says whether the
   card is full (VRAM near 10.5 to 11 GB with frame generation).
2. `python scripts/capture/vmscan.py [pid]`: commit by kind (private, mapped,
   image) and by region size, largest regions. Then docs/tried.md and
   docs/field-notes.md "Memory and the card" before adding a pool or a spare.
3. A paging run: compare `Pages Input/sec`; under Process Lasso the numbers are
   void. `scripts/clean-memory.ps1` before a run; `CLEAN=0` to see without it.

## 9. Costs

- Diagnostics build: 5 to 10 ms slower than a player build (docs/measuring.md).
  `g1diag`: 47 ms a frame (findings.md, 1/12).
- Recorder: 3 to 10 ms a frame while on, 5.4 s standing, 9 GB capture, on a
  made-up frame of the title's size (docs/replay.md; not a run of the game).
- `GPU_TIMING_LISTS`, `_LITE`: compiled and run only on 28/11, "their own
  cost not measured" (docs/measuring.md).
- Dip probes (patch, 5.6): not measured as such; the pipeline-statistics query a list raised
  the flicker (wcd2 372 in 2,343).
- `SEND_ONCE` (removed): 6,000 pages (25 MB) a frame more over the bus (so2). `WC_NO_BACK`
  p95 30.5 ms, no gain in time.
- Burn probes: `BURN_LIST +2.61 +-0.17` ms for 22 ms of CPU (g7burn), a hint only
  (the run had a broken switch on, void as a level).
- Preload: 36 s for 25,985 shaders on all cores (docs/measuring.md); a run is
  about 105 s plus the wait for the world.
- A/B noise: a single-run A/B 1.4 to 3 ms; 60 pairs about +-0.1 ms (docs/tried.md).
