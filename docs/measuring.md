# Building, running and measuring on this PC

Facts below were measured on this PC (RTX 4070 SUPER, Ryzen 9800X3D, 16 logical CPUs) in late November 2026. Run names are capture folders under `<data dir>\profile\`. Older numbers in `docs/findings.md` from the RX 7900 XTX and i9-12900K era do not transfer. A bullet marked "uncertain" was not proven. A switch described as "compiled only" was never run in the game and must not be reported as a win. A switch marked "not in the tree" has no reader in `crates/`, `apps/`, `scripts/` or `docs/` of the main checkout (it may live in an unmerged worktree). Check with `git branch --contains` before relying on it.

## Measuring on this PC (what the runs of 27-28/11 taught)

These are facts a run cost hours to learn. Check them before you trust a number.

- **PresentMon is the judge** (`<data dir>\tools\presentmon`, started elevated by `tools\fps60\pmq.sh`; `abreg.py` reads its GPU busy per A/B phase). The layer's own frame meter stamps when the submitting thread reaches the present and alternates long and short (lag-one autocorrelation -0.5); PresentMon gives the screen's intervals, the card's busy time (sd of a 6 s phase 0.1 ms: the sharpest A/B measure for a cut of the card) and the present mode. "Composed: Flip" means the desktop recomposes each frame; the launcher's full screen window flips ours (`VICTORY_SCREEN_SWAP`).
- **Measure at 60, without frame generation.** The title's own frame rate setting is 30, and `Play-VIctory.cmd` turned `VICTORY_FRAME_GEN=1` on until 28/11 (it now defaults to 60 without frame generation). A run held at 30 sits near the 30 Hz tick, and a cut that takes the frame below 33.3 ms does not show in its median. Measure with `VICTORY_FRAME_INTERVAL_MS=16.667 VICTORY_FRAME_GEN=0`: the loader then patches the title's rate to 60 (three sites, logged). Do not use 0 there, because it removes the indirect light (see the memory notes). Baseline at 60 without frame generation: 30 ms median (cpu4ab60-1128-0124), against 29.8 fps held at 30.
- **Levels on demand darkened interiors.** `Play-VIctory.cmd` set `VICTORY_LEVELS_ON_DEMAND=1`, so every capture had it. The cell lit only by bounce light was a silhouette with it and lit without it, at the same frame time (runs 1128-0220 and 1128-0237, p50 31.0 and 30.1 ms). All launchers now leave it at 0. Check it before blaming another switch for a dark scene.
- **A diagnostics build is a feature, not a profile.** `--profile quick-diag` alone builds the same exe as `quick`, and `VICTORY_AB` then does nothing: the log has no "A/B phase" lines. Build with `--profile quick-diag -p victory --features ab` (or `diagnostics`, which includes it), and check that the exe contains the string `A/B phase` before you queue it.
- **Every exe built to play needs the DLSS SDK.** In a worktree, set `VICTORY_DLSS_SDK` to the local copy (the `third_party\dlss` folder of the main checkout). Without it the title falls back to its own FSR4 at 960x540 and dies about 50 s in with an integer divide by zero (`0xc0000094`). That looks like a bug of the game, and the runs of 26/11 that died there all had this cause. After the build, check that the exe does not contain "but this build has no DLSS".
- **Process Lasso spoils a run and the game itself.** Its SmartTrim empties every working set once RAM load passes 80 % (checked every 10 minutes): sep-old-1129-1031 lost 17 GB in the middle of the measure (18,845 MB to 1,737 MB), then paged in 10,000 to 26,000 pages a second, and the standby list was purged too. Its ProBalance lowers the game's priority whenever another window is in front (that run: 143 s of 264 s). The same exe that measured p50 29.2 / p95 38.8 ms on the morning of 28/11 (allon-1128-0956, RAM load just under 80 %) measured 35.7 / 62.3 with it. Every run in its log from 28/11 22:57 to 29/11 09:55 that was long enough was trimmed, so compare nothing measured then. Stop the `ProcessGovernor` service, or exclude victory.exe from both, before a run: `capture.sh` marks a run that had it.
- **Nothing else runs during a capture.** A build or a recursive grep, even at low priority, takes the cores the frame waits for: stutter60-1128-0126 measured 25.9 fps against 33 with nothing beside it. The window matters too. The same build measures 3-4 ms faster at 240-270 s than at 120-150 s, so compare within one run (`VICTORY_AB`), never across windows.
- **An A/B needs pairs, not a verdict from a few.** With 9-11 pairs a switch read -5.7 ms (cpu4ab60f-1128-0202), and with 59 pairs in park60-1128-0208 the same switch read 0.0. `abfx.py` now starts five phases after the first world phase. Trust a switch only with 40 or more pairs and a median that keeps its sign in two runs. By that rule, `VICTORY_WIDE_ADAPT`, `RETIRE_BATCH`, `CLEAN_FAST` and `CLAIM_PARK` are all flat at 60 fps without frame generation (±0.5 ms). They cut CPU off the frame's serial chain, and the submitting thread's cycle did not move.
- **One command for an A/B, and a phase is a whole turn of the camera.** `python -I scripts/lab/lab.py ab <name> --switch VICTORY_X` checks the build and the settings before the start, runs one game with the switch changing in random pairs, confirms the settings in the process's own log and gives the difference with its interval ([lab.md](lab.md)). Frame times repeat every 2.2 s while the capture's camera turns: phases of 1.2 s spread a pair's difference 2.8 ms with nothing changed, phases of 2.2 s 1.3 ms (83 runs of 19/12 cut into phases). The live run of the command itself is still owed.
- **Do not build through `cmd /c start /low /b /wait cargo`.** It hangs without ever starting cargo. If the rustup proxies in `~/.cargo/bin` stop starting, put the toolchain's own `bin` first in `PATH`.
- **Where the frame goes** (ETW trace prof2-1128-0019, GPU timing gt-base): the card is busy 21.6 ms a frame, and the bus is not the limit (more card memory and smaller textures left PCIe reads unchanged at ~5 GB/s). The CPU is what holds the frame:
  - 14.8 of the 16 logical CPUs are busy, and about 40 % of the critical chain is ready threads waiting for a core;
  - victory-submit is about 97 % busy and never idles, so its cycle is the frame (`VICTORY_SUBMIT_FRAMES=2` cannot shorten it);
  - the title's threads run at priority 12-15, ours at 11.

  Cut CPU demand and lock traffic, not bytes.
- **A pipeline just made is slower for a while** (up to 0.8 ms a frame, 1.5 minutes for 1,425 of them): the replay waits for the driver's second compile; in the game, only a preload that was let finish does ([findings-driver-tiers](findings-driver-tiers-2026-12-22.md)).
- **The driver's shader cache must not fill up.** At 6.4 GB of ours in `%LOCALAPPDATA%\NVIDIA\DXCache` it stopped keeping new entries, and the driver recompiled every session: the four "D3D Background Thread"s took 1.8 cores. The NVIDIA control panel's shader cache size is set to unlimited. On 19/12 a pipeline taken from our library cost 45 to 220 ms instead of 2.5 because the driver had dropped its code for it, which a run of the game can cause: `victory preload --if-needed` times a sample and loads them all again when it is slow, so do not measure with `PRELOAD=0` ([findings](findings-rt60-2026-12-19.md), last sections). Look at `loads=<n>/<ms in all>/<longest>` before comparing two runs.
- **Profiling.** `capture.sh PROFILE=1` records `scripts/capture/cpu.wprp`, which holds CPU samples, context switches and readying with stacks, big kernel buffers (0 events lost), and DXGI's Present events. The wait-chain analyser lives outside the repo, in `<data dir>\tools\waitchain`:
  - `extract` reads a trace;
  - `report` gives the average critical path;
  - `report-long` covers frames over 1.4 times the median.

  Frame bounds taken from CPU samples miss short presents and fake 100-300 ms frames, so use the DXGI events.
  - A console title gets 7 of the 8 cores.
  - The HDR mode result reads 0 unknown, 1 enabled, 2 disabled, so `display.rs`'s guessed 0 for "enabled" was wrong.
  - A compute wave on the console takes derivatives from quads of lanes, and our compute lowering samples implicit-LOD images at level 0.

## Machine and environment

- The title's facts and files are embedded in the executable (`victory_core::title`), so a rebuild is what changes them. The replacement programs are embedded only when the build is given their folder (`VICTORY_REPLACE_PACK_DIR`, below): in a build without them, host ray tracing runs the translator's programs (`VICTORY_RT_AUTO`) and the water program is not replaced, so its numbers are not comparable.
- This box has an integrated AMD GPU as adapter 0. `cargo test` picks it by default, so GPU tests must choose the high-performance adapter. A claim that `ExecuteIndirect` ran only the first command of a run came from this, and two tests that fail on main have the same cause (commit `f4ae2a3`, "make card test devices on the high-performance adapter").
- The 9800X3D has 8 physical cores and one CCD, with no efficiency cores. `cores.rs` `keep_on_fast_cores` does nothing here. The 16 logical threads are not 16 cores, and a busy frame leaves about 0.1 idle CPUs (prof2-1128-0019, `wf_5e2b2aba`).
- Usable VRAM is about 11.1 GB. With RT and frame generation on, VRAM sits at 9.7 to 10.5 GB. Frame generation alone costs about 1.5 to 2 GB (uncertain, not re-checked).
- Paging and low free RAM void runs. Runs with free RAM were the 34 to 35 fps ones. Windows trimming working sets cost about 3.5 ms of critical path. Before measuring, check free RAM and the process list.
- A stray background scan counts. A forgotten whole-drive `find` ran for over an hour and cost about 3 ms of the critical path. Use Grep with explicit paths.
- SSH sessions run in Windows session 0, which has no desktop. A game started from there gets a device on a different adapter, NGX says unsupported hardware, and the title dies at about 60 s. It can also save an empty pipeline library over the good one (rt1-timing). `capture.sh` now detects session 0 and starts the game and screenshot through an `/it` scheduled task on the logged-in desktop. It needs someone logged on (otherwise "NOT RUN, no task on the desktop"), and `PROFILE=1` does not work over SSH. What is started through the task scheduler must be at normal priority (`scripts/capture/desk.ps1`): `schtasks` alone starts it at low disk and memory priority.
- `git push` also fails from session 0 and the `gh` token is invalid. Push through `schtasks /create ... /it` and `/run`, with the push inside a `.cmd`. From Git Bash set `MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*'`. A task does not inherit your variables, so write them as `set` lines. Only `origin` is ours. `fast`, `kemerd` and `v7900` belong to third parties and are never pushed to.
- If the rustup proxies in `~/.cargo/bin` stop working, `rustup self update` repairs them, or put the toolchain's own `bin` first in `PATH`.
- For static reverse engineering use `npx -y rea-agents@6.10.1 <cmd>` from the home folder, with `GHIDRA_INSTALL_DIR` set to the versioned Ghidra folder. The global install and the scoop `current` junction are broken. Notes live in `<data dir>\rea`.
- A temporary `.cmd` wrapper cannot run an `if` read from a variable, so launcher settings were not applied to a `victory warm` run that way. Use the real launcher or a PowerShell wrapper.
- Public sources that paid off were Mesa and AMD ISA and PM4 docs. No console profiler exists for the PC process, so use Windows ETW.

## Before believing a difference between shader sets

In the replay, under 0.5 ms from one process is no proof: the driver runs a new pipeline's quick code first, and lists keep the code they were recorded
with. Three processes, or lists recorded again half a minute after the load: [findings-remeasure-2026-12-22.md](findings-remeasure-2026-12-22.md),
[findings-driver-tiers-2026-12-22.md](findings-driver-tiers-2026-12-22.md).

## Comparing shader sets in the running game (`VICTORY_AB_SHADERS`)

A translation change tried live without a new game executable, a preload or a new session: the game keeps running its own translation, and a set of the changed programs is compared with it in turns (`pipeline/ab_shaders.rs`). Both arms share the session, the scene, the memory and the temperature. Not yet run in the game (22/12): proved on a card with a made-up program pair, through the draw state's bind in both arms and the lists' stamps (the ignored test in `pipeline/ab_shaders/tests.rs`), never with the title's scene. The check of the phases' timing (`ab.rs` holding and restarting them) is by reading alone.

1. **The game's executable**, once, from the tree as it is (no translator change in it): `cargo build --locked --profile quick -p victory --features ab`, with `VICTORY_DLSS_SDK` set. Its translator is the player's, so it retranslates nothing. It serves every comparison until the layer itself changes. (A diagnostics build also works and weighs the wrong CPU side.)
2. **Start it** from a `cmd` window, with no other build running:

       set VICTORY_RUNNER=<target>\quick\victory.exe
       set VICTORY_AB_SHADERS=D:\VIctory-data\lab\pass\sets\live
       set VICTORY_LOG=warn,victory_gpu::frames=info
       Play-VIctory.cmd

   The folder may be empty. Do not set `VICTORY_AB` (unset, it is `2.2r,VICTORY_AB_SHADERS`).
3. **The exe that translates** has to be a diagnostics one (`replay` is in no other): `--profile quick-diag -p victory --features diagnostics`. Two of them: one of the game's own tree, kept for the control, and one of the changed tree. `pass.py rtr -w` (the translator alone, `xlate.exe`) **cannot be used here**: it writes no `.iface` and no `translation.txt`, and what it writes is not compared.
4. **Control first**, with exactly the programs of the change and the unchanged translator: `python D:\VIctory-data\lab\pass\pass.py rtr live <hash>.. -e <diagnostics exe of the game's tree>`. `ab-result.txt` must end up saying `0 programs taken` and `N as the game's own` for those N (`not bound by the scene yet` has to reach 0: stand where the programs draw). A program that is not the game's own here cannot be compared with that command: the lines `translated with another switch` name what differs; give it to `rtr` as `KEY=VAL` and run the control again. Two cases have no remedy: a program whose translation depends on `VICTORY_USER_ZERO` (the launcher sets it, `--retranslate` refuses it: the control shows it `refused` in `user_data`), and one with host ray-query sites (a diagnostics translation adds their counters to its interface).
5. **The change**: the same command and hashes with `-e <diagnostics exe of the changed tree>`. The game takes the set in within a second.
6. **Read** `sets\live\ab-result.txt`. Its head says which set it is (number, time taken in, how many programs taken, other switches and sources); the programs compared stand at the end with the digest of their code. Between head and list: set minus game, median of the paired phases, of the card's time, p50 and p95, and both arms' own p50 and p95. Negative is better. The frame-rate line shows `AB CARD -0.42 N12`. Stand still: a pair whose draws differ by more than 10 % is left out. While nothing is measured the file says why in place of numbers, so numbers in it are always of the set in the folder.
7. **How long**: a pair is 4.4 s, so half a minute gives 6, enough for a difference of a millisecond; for one of 0.3 ms take 40 pairs (3 minutes). The card's time is the number to trust; p50 says nothing while the frame stands at the 60 fps cap.
8. **Next idea**: translate into the folder again. The set is dropped at once and the new one compared from the start; only what that translation wrote is in it, whatever else lies in the folder. Delete `translation.txt` to stop.

**Look at the picture**: the arms alternate on screen, so a wrong set flickers. A translator that marks a store no longer, under the same interface, is taken and shows only so (stale copies in the set's arm).

The log and the result's list say why a program is not compared: `refused: its interface differs from the game's in <field>` (user data, root views, store marks, samplers: such a change needs a game executable of its own and the preload), `no .iface beside it`, or a hand-made program in its place. A whole set is refused when it was translated for another host, or when a `.dxil` is not the one `translation.txt` lists (written over since). `with a pipeline not made yet` in the result counts pairs left out because the scene met a new pipeline.

The card's time is the union of the host lists' spans by queue, from two timestamps a list (`card_time`); the preludes a send thread records are not in it, the same in both arms.

## Building

- Every build that is measured or played sets `VICTORY_REPLACE_PACK_DIR` to the absolute path of `shaders-replace/out` where the folder exists (`export VICTORY_REPLACE_PACK_DIR=D:/VIctory-data/shaders-replace/out` before `cargo build`; `scripts/pgo.sh` finds it beside the data folder itself). Without it the build warns `no replacement programs in this build`, the run's log says `holds no replacement programs`, and `capture.sh` and `lab.py` refuse such an executable before the run is counted (they find `replacement pack none` in its bytes; `NO_PACK=1`, or `--allow-empty-replace` in the lab, when that is meant). A run's log line `installed N programs from the executable (replacement pack ...)` says which set it had. Cargo takes a change from the files' times, and a set copied or moved back keeps old ones: `scripts/pgo.sh` and `scripts/replace-pack.ps1` also stamp the content (`VICTORY_REPLACE_PACK_STAMP`), and after a restore a plain `cargo build` needs `cargo clean -p victory-gpu` or the files touched.
- Release build: `cargo build --release --locked -p victory`. Diagnostics build: `cargo build --locked --profile diag -p victory --features diagnostics`. The profile alone is not a diagnostics build, because the feature does the work.
- A change of `victory-shader` measured on a recorded frame builds `xlate`, not `victory` (`docs/replay.md`, "A translator idea").
- `capture.sh` maps flags to builds. Default is `diag`, `RELEASE=1` is `release`, `QUICK=1` is `quick-diag`, and `QUICK=1 RELEASE=1` is `quick` (`scripts/capture/capture.sh`, `BUILD=`).
- Diagnostics builds are 5 to 10 ms slower than player builds. Never compare a diag number with a player number, and say which build produced each figure.
- Check an exe before queuing it. A diagnostics exe contains the string `A/B phase` (`ab.rs`). A playing exe must not contain "this build has no DLSS" (`dlss.rs`). Without the feature, the A/B groups were empty and six CPU cuts had no valid A/B (`integ3`).
- `capture.sh` refuses a run when any `crates/**/*.rs` is newer than the exe ("NOT RUN", exit 2). It does not look under `apps/`, so an edit there does not trigger it (reading of the script, line 36).
- Do not edit `.rs` files or apply patches while captures are queued. An early patch forced a rebuild of both quick and quick-diag.
- Give each worktree a distinct integration folder and share one target dir. Disk filled once during a heavy session, so check free space on `E:` and `D:` before big builds.
- Never use `cmd /c start /low /b /wait cargo`. It hangs without starting cargo.
- Merges of worktrees have left conflict markers in docs. Before committing, run `grep -c '^<<<<<<<' docs/findings.md`.
- Do not mix an agent's unfinished patch into a running queue. Integrate in a dedicated worktree, run the gates there, and merge only after review and one in-run A/B. Several switches (wave barrier cut, ask union, ambient v2) conflict in `lower.rs` and `shader_cache.rs` with the Kemerd port and the first-lane fuse, so order matters.
- Reviewers need a base. In `wf_7116a40e` four of six workers could not apply the main checkout's uncommitted work because git calls aimed at it are refused. A worker with no base produced nothing, and the reviewer rejected the missing patch. Take the base from `diff -rq` plus a copy commit, and say plainly if it is missing.

## Running and capturing

- `capture.sh` usage: `[RELEASE=1] [QUICK=1] [TIMING=1] [PROFILE=1] [TIMELINE=1] [MEASURE=20] [AT=<s>] capture.sh <name> [VAR=value ...]`. A run takes about 105 s plus the wait for the world (the 105 s figure is from the draft and was not re-checked). Extra `VAR=value` arguments become switches for the game.
- The measured window opens when the world is steady. That means draws per frame at or above `WORLD_DRAWS` (1000), then `WORLD_SETTLE` (6) world lines, then lines within 10 % of each other. It gives up at 240 s with no load dip and at 270 s if never steady. The world often loads late. A short A/B window with few samples after the load gave garbage (ab-ls and the `LIST_SUMMARY`+`CARD_GATHER` A/Bs).
- Gameplay gate (5/12 fix): A steady menu is never a valid frame-time sample. capture.sh now requires at least six consecutive lines with draws/frame >= 1000 and its latest three FPS lines within 10%, with an additional check immediately before opening the measurement window (after AT). No missing draw count, load dip, timeout, or steady 60-fps menu substitutes for this proof. WORLD_TIMEOUT=270 seconds defaults to a hard stop when not proven; no measured window is written. A custom camera-only KEYS=50-370:L now receives periodic Enter navigation prepended without changing camera timing, unless NAVIGATE=0; the gameplay gate always applies. Existing Enter scripts remain as supplied. scripted-keys.txt holds the effective script. focus-status.txt records the foreground PID at the start with one AppActivate attempt if needed; one sample does NOT prove continuous focus. Offline test: python -I scripts/capture/test_capture_gameplay.py.
- Correction after live stop (5/12): `seriesx-focused-display-1205-1205-2117` reached real gameplay (>8k draws/frame) but aborted before measurement at +242s: the second gate required the most recent three FPS samples within 10% while the camera was spinning. This is a false negative, not missing gameplay. The initial load-settle gate still checks stability, but the immediate pre-window gate now checks six consecutive *draw counts* only; camera FPS variation is expected and does not invalidate the world's identity. The synthetic regression includes varied 27-34 FPS world samples and a return to 13-draw menu. The aborted run is excluded from all p99 claims.
- Run reconciliation: seriesx-exact-preset-1205-1205-2102 had only 13 draws in the menu and was aborted, not a baseline. seriesx-exact-preset-input-1205-1205-2103 reached gameplay with about 8,000 draws per frame: 3,565 native QPC frames p50 29.5/p95 38.2/p99 45.9 ms. Neither SDK FG 2x count nor one foreground PID sample proves displayed-frame p99. The legacy 240/270-second "measure anyway" behavior described above was removed; the gate fails closed.
- Separately elevated PresentMon helper: start with gsudo powershell -NoProfile -ExecutionPolicy Bypass -File scripts/capture/presentmon-window.ps1 -CaptureDir <capture-directory> BEFORE the measurement window and complete UAC outside it. The helper waits for the selected run directory and its game.pid, t0 and window marker, checks process path and process start time, then records PresentMon v2 using --process_id, a unique ETW session name, and a timed bounded run. It leaves presentmon-v2.csv, presentmon-status.txt and stdout/stderr within the private capture folder, refuses stale PID, access denial, partial output and mismatched runner, and never stops another ETW/WPR session. Its start may miss the first seconds of the window; compare only overlapping timestamps. Offline: python -I scripts/capture/display_diagnose.py <capture-directory>/presentmon-v2.csv --window-file <capture-directory>/window --pid <verified-game-pid>. Never assert --foreground-confirmed from the single capture.sh focus sample: qualified displayed p99 needs operator-confirmed full-window focus (or a separately verified continuous trace).
- The same build measured 28 to 29 ms at about 240 s and 33 to 34 ms at about 120 s. `AT=<s>` holds the window. Use it for every run you compare, or use an in-run A/B (late270: 30.5 ms at 272 s). The early cost partly comes from streaming settling and is not fully explained.
- `capture.sh` copies the exe to one fixed path (`<data dir>\profile\runner\victory.exe`) because the driver's shader cache is keyed by exe path (by the path alone: other bytes at the same path are warm, another folder or name is cold; [replay.md](replay.md), "Pipelines kept on disk", which `scripts/lab/runner.py` does for replays). A fresh path each run measured a cold driver cache, with compiler threads at about 0.75 of a core (prof2-1128-0019). `FRESH_PATH=1` restores the cold behaviour on purpose.
- The script waits up to one minute for `rustc`, `cargo` or `link` and then measures anyway. Read its "a build ran during the measure" note and treat flagged numbers as void, not as slightly worse. Clean0 fell to 1 to 18 fps during six parallel builds. Core1 against core0 (39.8 against 34.3 ms) was inconclusive for this reason.
- The lock `<data dir>\capture.lock` and the ticket queue in `capture.queue\` order the runs. Do not key trigger scripts off the word "exited", because embedded log text contained it.
- `CAPTURE_ROOT=/e/victory-next-1211/profile` moves new capture directories and the fixed runner to E: without moving the existing data or shader/pipeline cache. The lock and ticket queue remain global on D: across both volumes. Roots must be simple absolute drive paths, and existing capture names are refused. The live ladder also refuses an existing save destination rather than deleting it. Compare arms from the same runner path; moving the runner can independently cool the driver cache. New PGO builds, raw profiles and merged profiles may likewise use a separate `PGO` directory on E:.
- Run folders hold `game.log`, `window`, `gpu.txt` (nvidia-smi dmon), `paging.csv`, `mem.txt`, `screen.png` and `report.md`. Lighting and missing geometry are judged from `screen.png`, taken mid-measure. `mem.txt` shows whether the card is full.
- The player's log is `VICTORY_LOG=warn`: only what should not happen. A window of the world (5 s) whose p95 frame time is over the target (16.7 ms, or the cap's interval) is one `E-GPU-PERF-DROP` line when its run ends (at, for, windows, worst p50/p95/p99/max across those windows, cause=pipeline|paging|phase:..., the pipelines waited for by key, shader hashes, compile ms and why not ready, the phases threads were in); a freeze is one `E-GPU-FREEZE-FREEZE-OVER-FRAME-TOOK` line with the same names; `E-GPU-PERF-SUMMARY` every 5 minutes if anything was bad (counts of each warning id). This worst-window p99 is not the percentile of every frame in a whole run; the complete run still needs frame-time data. Diagnostics runs add `victory_gpu::frames=info`. `capture.sh` also asks a release run for `victory_gpu::flight=info`, and `report.py` writes the card's time by kind of send and the idle time from it ("our sends" holds the waits ahead of our list: only the part inside the list is work).
- A release run prints the frame lines (`VICTORY_FRAME_TIMES=1`) and, since `capture.sh` asks for them, the flight lines. The rate line comes every 5 s so that three agreeing lines mean a steady world.
- Strip colour codes before grepping a log: `sed 's/\x1b\[[0-9;]*m//g'`. Run Python with `-I`.
- **A still view and a turning one are two scenes.** On the save of 19/12 the street drew 5,300 a frame standing still (the replay's recorded frame included) and 6,900 on the mean, 5,300 to 8,600 by heading, with the capture's camera turning. Compare card or frame figures only between runs that look the same way, after the black second that follows the world's appearance. A camera trigger is not a turn: check it in the log after the run (`python -B -I D:\VIctory-data\lab\draw-count\views.py <capture folder>`, a swing of the one-second draw counts of 1,000 or more); frame times alone do not tell, and a screenshot inside the window spoils it ([draw-count](findings-draw-count-2026-12-24.md)).
- A cold start poisons runs and screenshots. A cold pipeline library, shader cache and driver cache give a dark image for about 100 s, 5 to 8 fps and hundreds of draws dropped for lack of a pipeline (rt1-timing: p50 43 ms, p95 249 ms). The translator's cache key changes with the translator, so a translator change means one warm-up run. Zero draws dropped for pipeline and zero pipelines in the queue is the warm condition. Check both before trusting a picture or an fps.
- Pre-translate without opening the game: F1 "PRELOAD SHADERS" (`victory preload`) or `victory shaders`. All 25,985 shaders took 36 to 65 s on all cores when all are translated, 3 to 8 s when the cache has them. What is translated again (22/12/2026, the player's switches, whole set, `victory shaders` prints the count): a comment, layout or test change none; a flip only the programs that asked for the switch: `ROOT_CBV=0` 22,076, `PORT_CBV=1` 3,011, `PAIRED_LANES=1` 1,166, `WAVE_WIDE_LAST=1` 329, `BVH_FAST_MEM=1` 116, `RT_HOST=1` 7 (in the game; the preload binds no ray queries), `SHADER_BFM64=0`, `PIECES_HEAP_PAIR=0` and `PIECES_FP16_HALF=0` none; `SHADER_OPT=0` all. Before, every one of these but `RT_HOST` and `PIECES_FP16_HALF` translated all 25,985. A/B arms stay in the cache side by side, so flipping back translates nothing. If a result looks as if an old translation was served, run `victory shaders` with `VICTORY_SHADER_CACHE_CHECK=1`: it translates anew what the cache serves and counts differences. The driver's own pipeline cache is keyed by exe path and does not warm across capture copies. `victory warm --used` on a cold cache took 332 s, more than the cold start's loss, so the launcher does not run it. The translator writes the same bytes each time (two processes, 1,359 programs of a frame, none differ), and a host pipeline is named by those bytes, so a new translation of the same bytes compiles no pipeline; the driver's own cache is keyed by exe path (measured 22/12: [replay.md](replay.md)).
- Back up `host-pipelines.bin` before any experiment that could overwrite it. After a wrong-adapter run, check the cache before trusting later numbers.
- Players' logs go to `%LOCALAPPDATA%\victory\logs\play-<stamp>-<pid>.log` with the settings on the first line, and the 10 newest are kept. On this PC the developer launcher is used, so the log is `last-diag.log` (`<data dir>\data\last-diag.log` for `capture.sh`) or `VICTORY_LOG_FILE`. The crash reporter writes into that same file. `last-diag.log.start` is the marker for "this run's log" (uncertain, not re-checked).
- Frame record and replay is described in `docs/replay.md`. Recording stalls the title for about 5.4 s. Use replay to try card-side changes in seconds.
- Old `cpu.etl` files are about 1 GB each. Check free space on D: before `PROFILE=1` runs and delete only your own old etl and exe copies.

## A/B and measuring

A set of shaders or a card-side experiment on the recorded frame is not a build or a game run:
`lab\pass\pass.py log <text>` says whether it was measured, `pass.py ab` measures it in seconds against the player's
baseline and keeps the result ([replay.md](replay.md) "A resident replay").

The owner-authorized live ladder in `AGENTS.md` is an exception to the old
one-run confirmation rule. `LIVE_LADDER=1 RELEASE=1 FRAME_DIAGNOSE=1` uses a
fresh marker to stop scripted menu input and publish a horizontal right-stick
value after two successive world draw samples. It waits for the input
publication acknowledgement and at least 30 seconds of rotating gameplay,
then checks the recent world samples again. Keep the same save copy, path,
cache warmup, preset, measurement duration and build for runtime switch
comparisons. Do not repeat a qualified original baseline: promote the accepted
configuration and its saved capture instead. `ladder_receipt.py` verifies
the QPC interval coverage, sampled foreground ownership and world/PSO evidence
offline; it does not certify visual equivalence or displayed frame intervals.
The native timing gate in the receipt requires complete adjacent QPC interval
coverage, zero reported FG counters, p95 <= 16.667 ms and no interval > 50 ms.
It now uses the entire verified gameplay scope, not just the settled window.
The runner records world-entry, required-end and pre-inspection nanosecond
markers and waits briefly for the last timing batch without exceeding the
game deadline. The analysis includes the interval crossing world entry,
checks adjacent ticks, anchored continuity and coverage through the required
end, and reports the unobserved tail to inspection separately. World freeze
warnings in that scope also refuse the hitch gate. Historical camera-start
markers give retrospective lower-bound results only; missing explicit
boundaries cannot qualify. The original 30-second window remains in the
receipt as `settled_window_goal`, never as the complete timing gate.
It is separate from eligibility for visual review; a slow baseline can still
be useful. Memory reductions must be compared with matched captures using
private commit, working set, local/nonlocal GPU memory and paging, not sums of
overlapping accounting categories. No numerical memory target has been set.
For diagnosis only, `VICTORY_SUBMIT_LOCK_FLIGHT=1` records slow actual lock
holders and `VICTORY_HITCH_FLIGHT_50=1` requests bounded immediate flight dumps
after world intervals > 50 ms (with severe-drop flight logging enabled).
Do not use instrumented dump runs as clean performance acceptance runs.
Startup-only options, persistent reclamation and build-profile changes need
separate controlled processes rather than ineffective live toggles.

- Only an in-run A/B (`VICTORY_AB`) is trusted. Separate runs drifted by several ms. In ab-spread (43 pairs) two switches moved the frame by +0.74 and -0.24 ms against a standard deviation of 2.8 ms. A single-run A/B has noise of about 1.4 to 3 ms, so anything under about 1 ms is inside it.
- Merge only if median and p90 are both not worse and the pair count supports it. Report the median of pair differences (`scripts/capture/abfx.py`).
- Switches that act at load cannot be flipped live: `WINDOWS_ROOM`, `POOL_RELOCATE`, `RECT_GS_WRITTEN`, `FIRSTLANE_FUSE`, `GI_RES_SHIFT`, `GI_PATH`, `CASCADES_MAX`, the memory and arena switches, `HEAP_KEEP_FREE` and `DSTORAGE_WORKERS`. They need separate runs at the same `AT`, or all together in one run against a base (the list is from the draft; only `POOL_RELOCATE` was re-confirmed to exist). A switch read through a raw `OnceLock` or `std::env::var` is not A/B-able either. Only readers that call `ab::pick` or `ab::bit` join the A/B.
- An in-run A/B cannot see effects that build up over minutes, such as cache warming or residency.
- `abfx.py` once left zero comparable phases because a stall near the end of the run (the game closing) marked the start. It now lets only first-half outliers mark the start and leaves isolated stalled phases out. Pass `--from N` if it guesses wrong.
- Compare lighting by mean luminance of the screenshot of the same scene. Auto-exposure makes one bright window darken an interior. Attach screenshots when judging a lighting change.
- Do not conclude "bus bound" from nvidia-smi. A card at 85 to 97 % with 76 to 95 W and 9 to 14 % memory bandwidth looked like a bus problem and was not. Get per-command GPU time first. `VICTORY_GPU_TIMING` (`TIMING=1` in `capture.sh`) runs and times each list on its own, so it distorts the frame and is for diagnosis only. `VICTORY_GPU_TIMING_LITE` (`TIMING=lite`) stamps every command with a short name and does not split submissions; `VICTORY_GPU_TIMING_LISTS` (`TIMING=lists`, `host/card_time.rs`) stamps only each host list and its prelude, and prints the queues' busy time every 5 s. Both are diagnostics builds only, live through `VICTORY_AB`, and were compiled only on 28/11 (their own cost not measured).
- Reading a baseline: with the title's 30 Hz limiter, many runs sat at 29 to 30 fps. When many consecutive changes give nothing, stop and re-question the premise with a profile instead of trying another switch. Take the baseline at 60 fps without frame generation, or a cut under 33.3 ms will not show.
- Say what was run. Commit and handoff notes should state "compiled, gates passed, not run in the game" when that is the case.
- Standing bars: under 5 % is noise, under 1 ms is not worth merging, under 20 to 30 % is not worth building a merge or cache. Quote the bar when you reject an idea. A result goes into `docs/findings.md` with the run name, the switch, how many pairs were better and whether the screenshot was whole. Keep the patch of a dropped idea in `<data dir>\patches\<topic>-<short hash>.patch`.

## Profiling and reading a trace

`scripts/pgo.sh use-fat` is an experimental Fat LTO + PGO candidate inspired by
VODKA. It consumes the same local profile as `use` but writes the executable and
symbols under `$PGO/use-fat`, preserving the ordinary Thin LTO build. It is not
the player build until a matching warm workload demonstrates a benefit.

- For the opt-in per-present QPC logger, offline `frame_diagnose.py` (frame CSV/p99.9), and short WPR hard-fault/DXGI traces, use [per-frame-profiling.md](per-frame-profiling.md). It separates direct observations, clock-bracket UTC estimates and five-second correlations; no new game run is implied.
- The 04/12 QUICK-versus-PGO 60-second comparison is **not a valid A/B**: the player began gameplay during the PGO capture, its end screenshot shows the weapon wheel, and build profiles/scenes differ. Neither a gain nor a regression is demonstrated by those percentiles. See [native-frame-followup-2026-12-04.md](native-frame-followup-2026-12-04.md).
- Take a sampled CPU profile with context switches early. Hours of micro-work on the submit thread followed from reading the code's own stat lines alone. About 20 changes on that thread were each below 1 ms or in the noise.
- `scripts/capture/cpu.wprp` uses 256 buffers of 1 MiB (its header cites prof-base-1128-0011). The default WPR profile dropped about 2.7 to 3.8 million events at roughly 100k context switches a second. The 15 s wait must use `sleep`, not `timeout` (which fails without a console), and the trace must always be stopped. An elevated shell starts `wpr` without a prompt.
- Frame bounds must come from DXGI Present events. CPU-sample bounds merge short presents and invent 66 ms and 100 to 300 ms frames (stutter60-1128-0126). Do not conclude a stutter pattern from sample-derived bounds.
- `<data dir>\tools\waitchain\run.ps1 [-Etl] [-Out] [-SkipExtract]` extracts a trace (about 2 minutes, needs network once for symbols cached in `<data dir>\symcache`) and reports the wait chain. Keep `--symprocs victory.exe` or it spends minutes downloading symbols. (The tool folder is `tools\WaitChain` on disk; the flags are from the draft and were not re-checked.)
- `scripts/capture/prof.py` aggregates per-thread samples. `scripts/capture/vmscan.py [pid]` lists committed memory by kind and region. `scripts/faultbook.py` reads the write-fault books written when `VICTORY_FAULT_BOOK` is set (`faultbook.rs`).
- The freeze watchdog (`freeze.rs`, `VICTORY_FREEZE_MS`, default 250, 0 disables it) names what every thread is inside of when no frame was presented. Wrap long waits with `freeze::enter("...")`. Use it before guessing at a stall.
- Stats lines are per-window counters that reset on read: "preparing per frame, the submitting thread", "asking about title memory per frame, all threads", "the pass over the heap's views per frame", and the card's time by command. New per-frame work gets a counter there.
- Wait chains in a 15 s profile (prof2-1128-0019): `victory-submit` 41 % running and 52 % waiting, list threads about 25 % running and 70 % waiting, wide threads about 6 % running, title threads 6 to 19 %. About 25 % of all CPU goes to parking, waking and lock contention. The title-present chain over 20 frames (33 ms) was 53 % running, 30 % ready-delay and 18 % waiting, and over 270 frames 50, 34 and 16 % (`wf_5e2b2aba`). Cutting work in a thread that already waits half the time does not shorten the chain.
- Core starvation was about 40 % of the critical path (about 13 of 33 ms). Contributors were the driver's shader compiler (about 5 ms early in the run), a runaway scan and memory trimming. Average load was about 6.4 cores: title about 2, our layer about 3.5, driver about 0.75.

## Focused FG2 display-change evaluation, prepared offline (5/12)

`python -I scripts/capture/display_diagnose.py --plan` prints the protocol without starting the title, PresentMon or ETW. After a **separately authorized** capture, use an existing PresentMon 2.6 CSV from the data directory with `--pid`, `--swapchain`, `--skip-seconds` and `--duration-seconds`; append `--foreground-confirmed` **only when the operator actually kept and verified the window in focus throughout the selected interval**. The analyzer rejects mixed processes, swap chains and present modes. It separates CPU/DXGI present intervals (`MsBetweenPresents`) from observed display-change intervals (`MsBetweenDisplayChange`), reports coverage and p50/p95/p99, and only qualifies an independent-flip display-change p99 with at least 100 valid intervals and 95% coverage. Composed modes do not prove direct title scanout. Display-change timestamps are not raw scanout timestamps, and neither they nor the Streamline SDK frame counter identify whether each change was FG-generated.

For the current Series X / 1440p / DLSS Performance E / LOD 0.75 / FG2 / Reflex off preset, record the panel **and** the process-applied settings, foreground focus, monitor refresh/mode, A/B switch phase, DXGI display-change intervals, the QPC native-base frame intervals, SDK FG counts, paging/hard faults and GPU busy/queue stamps together. Require matching scene/window and no other process/build or mode transitions. The old LOD1/Reflex Boost capture, and any historical PresentMon CSV without verified focus or matching FG2 preset, cannot certify the current goal of displayed p99 <= 16.67 ms with no stutter.

### XeSS 2x continuity gate (9/12)

`VICTORY_XESS_CADENCE_TRACE=1` records the three present-level correlation events without unwinding input stacks, with a separate world-only 40,000-event cap. `python -B scripts/capture/xess_cadence.py <game.log> --first <base frame> --last <base frame>` joins the correlation eligibility, tag-history and SDK status by the exact present ID. Choose a contiguous independently verified gameplay interval, after history bootstrap. The receipt requires two SDK-reported frames for every base frame, rejects missing/duplicate records, counts each rejection reason and the longest consecutive loss. It exits nonzero for an incomplete 2x interval. It does not qualify gameplay, focus, visual quality, actual scanouts or native performance on its own. A genuine camera cut or proxy resize can require one history-bootstrap frame by SDK contract; do not interpolate across it or silently remove it from an interval.

Diagnostic baseline `xess-callsite-1209-1321` (quick, DLAA 1440p, fixed XeSS FG, trace frames 1729–3325): 1,001 of 1,597 base frames generated one additional frame (62.7%, 1.627x). There were 338 source-only misses, 27 latency-only misses, 23 with both missing, and 208 SDK history resets; the longest missed-generation streak was 209 base frames. All 208 reset statuses were SDK result 3, with no SDK error; 75 had no prior accepted history and 133 had a consecutive prior frame but a mismatched previous camera. This diagnostic interval includes unqualified transitions; it does not establish gameplay-only or displayed-frame continuity.

Follow-up `xess-stable2x-trace-1209-1209-1355` (quick, same graphics settings, scripted camera trigger acknowledged, 30 s settle, 20 s measurement): frames 3070–3502 had 256/433 additional SDK frames (59.1%, 1.591x), 172 history resets, five missing latency chains and zero missing sources. Longest missing-generation streak was six frames. Base p50/p95/p99 45.9/61.4/77.6 ms; no reported crash or freeze. The run reacquired focus at window start but did not certify continuous focus or actual scanouts. Snapshot allocation was 90 MiB with zero busy rejections during the measured interval. Do not compare the 20 s rotating interval directly with the earlier unqualified trace. The first attempt lacked XeSS diagnostics because release capture.sh uses `CAPTURE_LOG`, overriding `VICTORY_LOG`; its cadence is unqualified. The result does not qualify 2x.

Player configuration follow-up `xess-sr-stable-player-1209-1418` (quick, Series X, XeSS SR 720p to 1440p, fixed XeFG, deferred tags, certified `VICTORY_XESS_SERIAL=1`, camera trigger and 30 s settle): 337/569 additional SDK frames (59.2%, 1.592x), all 569 sources and latency chains eligible, 232 history resets, longest miss streak three. Base QPC p50/p95/p99 33.7/53.3/64.3 ms (568 intervals), no crash or freeze. Four successive active-world latency windows had 1118/1118 exact serial bindings without SDK marker errors. Invalid serials during startup and render-only transitions do not qualify; do not synthesize a simulation start. Snapshot allocation was 33.75 MiB, with no busy misses in the measurement window. The older installed player binary's manual run had 168 busy misses across eight snapshot windows. This result isolates the remaining measured loss to camera-history validation; it is not 2x or a scanout measurement. The local certificate must be validated before choosing serial mode, and absent/invalid certificates use the original callsite policy.

Camera-record evidence `xess-sr-camera-record-1209-1424`: 325/558 generated, 233 history resets, no missing input or latency in the measured window. The 23 sampled selected camera records agreed with the global or latest saved unjittered VP (maximum relative error about 1.1e-7); an unmatched dispatch's pixel jitter independently identified the selected rather than updater record. The global updater can repeat/advance independently of rendered dispatches. The exact selected record is now validated twice, including the selectors, projection, near/far/FOV, jitter, position and full/rotation-only VP; local instruction certificates remain outside Git.

`xess-sr-certified-camera-1209-1431` (same player graphics settings, quick, `VICTORY_XESS_DISPATCH_CAMERA=1`): frames 3053–3646, 594/594 additional SDK frames, exactly 2.000x, zero resets, zero missing generation streak, all 594 dispatch-certified. Base QPC p50/p95/p99 32.4/48.6/57.4 ms (593 intervals); no reported crash or freeze, 12.0 GB private, 24.2 GB committed, 8.1 GB VRAM. The sampled window was foreground at start, camera trigger acknowledged with 30 s settle, 20 s measurement. This qualifies SDK generation continuity in this measured gameplay interval, not physical scanouts or every possible cut/scene. The launcher requests this certified route by default; unsupported/unverified views keep the prior conservative route. Real cuts, context changes, skipped dispatches/presents, size/UI changes and SDK failures still invalidate history.

Installed PGO confirmation `xess-pgo-stable2x-1209-1441`: same saved panel choices, launcher defaults (no camera or serial override), frames 3097–3715, 619/619 additional SDK frames, exactly 2.000x, all 619 dispatch-certified and continuous, zero history resets and zero missing-generation streak. Base QPC p50/p95/p99 31.1/46.1/52.9 ms (619 intervals), throughput 30.97 base FPS; no reported crash or freeze. Foreground verified at window start, acknowledged rotating camera with 30 s settle, 20 s measurement; continuous focus, visual fidelity and physical scanouts are not certified. Capture binary SHA-256 matches the installed release executable. PGO compilation succeeded with two stale-profile control-flow hash mismatch warnings; affected profile counters were discarded by the compiler.

### Native p99 follow-up (9/12)

Same installed PGO and saved Series X, LOD 1, XeSS SR Balanced 1280x720 to
2560x1440, 16.667 ms target; temporary `VICTORY_XESS_FG=0` verified in the
process, no change to saved player graphics or FG choices. Warm cache reused
(`PRELOAD=0`); each process had an acknowledged camera trigger, 30 s rotating
settle and a 20 s foreground-at-start window. No elevated profiling.

| Capture | Pool checker | QPC intervals | p50 / p95 / p99 / max (ms) | Base throughput |
| --- | --- | ---: | --- | ---: |
| `nativep99-pgo-checkon-1209-1454` | 1 (eight hooks installed) | 752 | 26.2 / 38.2 / 45.7 / 60.8 | 37.58 FPS |
| `nativep99-pgo-checkoff-1209-1456` | 0 | 749 | 26.6 / 34.9 / 39.8 / 46.6 | 37.43 FPS |
| `nativep99-pgo-worldtrace-1209-1500` | 0, intrusive trace | 719 | 27.3 / 38.2 / 44.5 / 56.3 | 35.94 FPS |

The first two captures have the same executable SHA-256 as the 1441 FG
receipt. The allocator checker only inspects the title's nodes, retains
diagnostic copies and logs corruption; it does not repair allocations.
The local ignored launcher configuration now requests checker off by
default, with the explicit `VICTORY_POOL_CHECK=1` override retained. The
observed p99 reduction is 5.9 ms (12.9%), with unchanged median throughput
within noise, and no reported freezes/crashes in either run. These separate
process windows start at 96 s and 101 s respectively, not an identical
in-run A/B. The result does not certify all scenes or a 60 FPS native p99.
The checker-off window still has 737/749 intervals above 16.667 ms.

`VICTORY_DROP_REASONS=1` classifies almost all steady-world discarded calls
as disabled RT structure-builder stages (roughly 400–430/frame), with one
additional dispatch missing a host pipeline per frame and zero queued PSOs.
This distinguishes the categories but does not establish whether the latter
is intentionally left out, nor certify full Series X visual fidelity.

The third run uses `AT=115`, `FLIGHT_DUMP_AT=110,120`,
`VICTORY_SUBMIT_GATHER_FLIGHT=1`, `VICTORY_FLIGHT_QPC_ANCHOR=1`,
`VICTORY_GPU_PASS_TRACE=1` and `VICTORY_GPU_PASS_TRACE_START=1` with the
`victory_gpu::gpu_pass=info` log target. Its window is at 121–141 s, and both
late flight snapshots were copied for the verified process. The probes are
diagnostic; do not use their p99 as a neutral performance comparison.

The `at-3` snapshot provides 1,477 QPC anchors and 186 selected frame
intervals with at least eight submit phases (p50/p95/p99 27.1/38.8/43.9
ms). The submitter's interval-clipped inclusive unions have p50/p95
14.59/19.42 ms for joined submission, 7.79/12.25 ms for refresh ahead,
7.48/12.07 ms for spreading work, 3.39/5.92 ms for its own copy refresh,
2.33/3.09 ms for write-watch asking, and 0.61/1.07 ms for gathering. These
overlap and are not additive. `at-2` precedes the selected QPC window;
its independent 182 retained present-marker intervals are a separate
sample. Landing merge interval unions in the two retained marker samples
have p50/p95 11.46/17.87 and 10.42/16.13 ms respectively, also overlapping
other workers and stages. Skipping failed accesses is not sound: normal
title allocation, capacity commits and VEH materialization can occur
outside the mapping read guard. Exact SIMD of the newer-byte comparison
has not met the measured-work model for a 0.3 ms critical-path gain.

GPU logging parsed 9,371 events without parser errors. Only 90 of the 719
selected intervals have sampled direct-queue submission brackets, so the
per-frame union (p50/p95 8.37/15.33 ms) is incomplete. Ten `at-3` bins
covering 356 CPU presents report a median 21.65 ms/frame of sampled title
direct plus compute-kind GPU work (same direct queue), versus at most
0.234 ms/frame in own present/send/fetch. The title-kind total can include
upscaling; it is not a complete per-frame GPU busy or shader attribution.
Even the observed title cost exceeds the 16.667 ms budget. The trace does
not identify the missing dispatch's pipeline identity, the individual
shader cost, the exact XeSS SR GPU duration, or the no-copy refresh costs.
No GPU, landing, refresh, fence or descriptor shortcut is qualified by
these observations. Retain the certified FG path and full requested
graphics settings; investigate per-pipeline GPU timing and helper-side
refresh costs rather than suppressing work or weakening coherency.

Post-change functional FG check `xess-pgo-pooloff-verify-1209-1505` used
the saved fixed XeSS FG 2x settings and the new local checker-off default
without explicitly overriding either. Same installed executable hash,
foreground at window start and acknowledged rotating camera with 30 s
settle. Frames 3195–3777: 583/583 additional SDK frames (2.000x), all
583 dispatch-certified and continuous, zero resets or missed-generation
streaks. Base QPC p50/p95/p99/max 31.9/52.4/63.1/72.9 ms, throughput
29.18 FPS, no reported freeze/crash. This confirms the measured FG
continuity is preserved, not an FG-on performance improvement: its p99
is worse than the earlier 1441 window, with different scene/run timing
and available RAM (minimum 5797 MiB); causal attribution is unavailable.
Physical scanout and full visual parity remain unverified.
