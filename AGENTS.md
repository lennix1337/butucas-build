# AGENTS.md — VIctory

If `AGENTS.private.md` is here, this is the private checkout: read it before a commit, a push or a publication.

Xbox Series D3D12.X → Windows D3D12 / NVIDIA RTX compatibility layer and shader recompiler in Rust.

**The goal:** native p95 at or below 16.667 ms (60 fps), zero intervals above 50 ms in qualified gameplay, substantial RAM and VRAM reduction, without frame generation and with nothing missing from the Series X picture. Architectural replacements are authorized within these constraints. Where it stands
is the table in [README.md](README.md); a number that moves is changed there and in `docs/findings.md`.

## How a frame goes

| Stage | Thread | Code | Part of [docs/render/](docs/render/README.md) |
|---|---|---|---|
| 1. The title's list calls are written down as words | the title's | `list/thin.rs` | 02 |
| 2. The words become host lists, beside the title's recording; descriptors are read here | `victory-list-*` | `list/thin.rs`, `draw.rs`, `descriptor/` | 02, 03, 08 |
| 3. At the submission those descriptors are looked at again; a list that changed is translated anew | `victory-list-*` | `thin.rs::verify` | 02 |
| 4. Submissions stand in one line, are joined and prepared: title memory to its host copies, constants, our card work | `victory-submit` | `queue/behind.rs`, `host/submit.rs`, `host/joins.rs`, `host/card_work.rs`, `shadow.rs`, `shadow/update.rs`, `watch.rs`, `watch/asking.rs` | 04, 05 |
| 5. Lists are sent; the card runs them | the send thread | `host/send_thread.rs` | 05 |
| 6. What shaders wrote goes back to title memory, then the title's fences are set | the relay | `host/relay.rs`, `host/line.rs`, `land.rs` | 06 |
| 7. Present, upscaling | the line | `queue/behind.rs`, `streamline/` | 09 |

Three rules hold it together. A change that bends one is the first suspect of any fault:

1. **The title may write what the card reads until it submits the list.** A read before that is a guess: look again at the
   submission.
2. **The title may write it again once it is told the list has run.** What we still owe that memory is settled before we tell.
3. **A byte of the title moves to the card once, and only if it changed.** Who compares, against which copy, is part 04.

Textures and memory budgets are part 07, pipelines and shaders 08, tools and fault playbooks 10. `Play-VIctory.cmd` is what
runs: a comment in the code that says "off by default" is about the code alone.

## Project Skill

- **D3D12 runtime, NVIDIA RTX performance/residency, Wave64→Wave32 shader translation, DLSS/NGX, `unsafe` Rust soundness, and replay/capture measurement:** read [`.agents/skills/victory-d3d12-nvidia/SKILL.md`](.agents/skills/victory-d3d12-nvidia/SKILL.md) before editing `victory-gpu`, `victory-shader`, or `victory-hle`.

## Repo Invariants

- **Asset policy (Rule #1):** Except for the two exact approved root compatibility inputs, never commit game files, extracted tables, shaders, dumps, screenshots, or long encoded blobs (see [docs/asset-policy.md](docs/asset-policy.md)). Write derived data outside the repo (`VICTORY_CACHE_DIR`, `VICTORY_DATA_DIR`). Check with `cargo xtask policy`.
- **Title facts:** `victory_core::title` embeds the approved root inputs and allows a complete local override through `VICTORY_TITLE_DIR` or the data folder. Other title data remains outside Git.
- **Map before reading large files:** Use `ripwire` first; `victory-gpu/src/host.rs`, `shadow.rs` and `watch.rs` are split into children by responsibility (module map in [docs/field-notes.md](docs/field-notes.md)): open the child, not the parent. The translator's `victory-shader/src/emit/lower.rs` is split by responsibility into `emit/lower/*.rs` (module map in [docs/field-notes.md](docs/field-notes.md) "Code map"): read the file that names your instruction family, not the whole lowering.
- **No unmeasured wins & no dead-end repeats:** Check [docs/findings.md](docs/findings.md) (*Measured and not worth it*) and [docs/bug-journal.md](docs/bug-journal.md) before proposing runtime optimizations; gate risky changes behind a `VICTORY_*` switch documented where it is read.
- **Worktrees & disk:** Set a shared `CARGO_TARGET_DIR` when using worktrees (`[profile.release]` uses `lto = "thin"` and `codegen-units = 1`). `third_party/` (DLSS SDK) is not in Git: in a worktree set `VICTORY_DLSS_SDK=<main checkout>\third_party\dlss` before building, or the title crashes without DLSS.
- **Captures:** one game at a time (`scripts/capture/capture.sh` holds `D:\VIctory-data\capture.lock`; never delete it or kill a game that is not yours). The script copies the exe when the run is asked for and runs that copy, so rebuild before asking, not before the run starts; with a shared `CARGO_TARGET_DIR`, build and queue in one command, since another worktree's build replaces the exe. Run `capture.sh` and `scripts/pgo.sh` through Git Bash (`"C:\Program Files\Git\bin\bash.exe" -lc ...`), not WSL `bash` (`cygpath` missing), and `unset CARGO_TARGET_DIR` when building or capturing from the main checkout's `target/`. Pass `VICTORY_*` overrides as positional `KEY=VAL` arguments to `capture.sh` (for `DIAG=1` runs, pass both `CAPTURE_LOG='warn,victory_gpu=info'` and positional `VICTORY_LOG=warn,victory_gpu=info` so `local.cmd` does not filter the `INFO` draw lines). Prefer in-run A/B for live-safe switches; for the authorized experimental ladder use the protocol below.
- **The game is the last resort, and the script holds to it:** `capture.sh` asks `scripts/lab/gate.py` first: a reason with a number (`WHY=`), 3 runs a day, nobody at the PC for 5 minutes, the player's settings (Reflex off). Of 360 runs on 19/12, 141 measured nothing. Do not go around it or raise the limit; the owner does.
- **Agents and worktrees:** an agent resumed after its worktree was removed works in whoever's checkout it finds: it must run `git rev-parse --show-toplevel` first and stop if that is not its own. Never `git add -A` in a checkout another agent may be writing in.
- **Memory is part of the frame:** the PC runs close to its commit limit; under 3 GiB free the layer pages and freezes. Read [docs/tried.md](docs/tried.md) before adding a pool, a spare or a copy that outlives its use.
- **Fast iteration:** build A/B runs with `--profile quick` (or `quick-diag`) and run them with `QUICK=1 capture.sh`: no cross-crate link step, minutes less per rebuild. Only the final number goes on a `release` build. One capture at the end of a task, not one per step; run the gates once before the commit, not after every edit.
- **Prove first, run once:** settle a question with the code (ours, and the title's through the decompiler) and with `victory replay` (seconds, picture checked), not with game runs. No run "to see what happens". Normally a task ends with at most one confirmation run, started only when the task's owner allows it. An explicitly authorized experimental ladder is an exception and may use multiple controlled captures for attribution. Explain a crash or wrong number from the log, dump and code before retrying.
- **The title's side through the decompiler, and the summary kept:** a question about what the title does (who writes a value, when, how often, which path a setting takes) is settled in its code with fast-decomp (`E:\cargo-target\fast-decomp\release\fast-decomp.exe`, built from `E:\Projetos\fast-decomp`; run it in `D:\VIctory-data\rea\fd` on the title's image there, whose project of names and notes sits beside it; `serve` for many questions; seconds, where Ghidra runs out of memory on the image), not guessed from our logs. Read `D:\VIctory-data\rea\INDEX.md` first, and add every finding to it (address, what it does, the note's file) in the same task. A brief for an agent says both.
- **Predict before building:** a switch is built and run only when a model with numbers predicts a gain above the noise (~0.3 ms in an in-run A/B): the counters of logs that exist, the code, an offline microbench of what the code cannot tell (kernel calls, driver calls, memory and bus costs), and the title's side through the decompiler. When that model predicts zero, a loss or less than the noise, the idea is rejected on paper and goes to `docs/tried.md` with the arithmetic, not to a run.
- **Gains come from the emulator side:** how the title's work, memory and submissions reach the card (hooks and patches of the title included). Never lower the picture (detail, distances, shadows, resolution, quality knobs) to win time.
- **Gates before a commit:** the build, `cargo clippy -p <changed crate> --all-targets --locked -- -D warnings`, the existing tests the change touches, `cargo xtask policy`. The whole workspace (`cargo test --workspace --locked`) when a change spans crates. For script changes (matching CI's `script-tests` job): PowerShell suites via `Get-ChildItem scripts/test-*.ps1 | Sort-Object Name | ForEach-Object { powershell -NoProfile -ExecutionPolicy Bypass -File $_.FullName; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE } }` and Python suites via `python -B -m unittest scripts/test-compile-replace-shaders.py` and `python -B -m unittest discover -s scripts/capture -p 'test_*.py'`.

- **Public tree:** nothing personal (user names, e-mails, home paths) and no name of the game, its publisher or its people in code, comments, docs or commits: write "the title". [LEGAL.md](LEGAL.md) holds what may be here. This PC's own paths go in `local.cmd` (not in Git; copy it into a worktree that starts the launcher).

## Read when the case comes up

- **A change only the card sees** (a pass of ours, barriers, a program): [docs/replay.md](docs/replay.md). Try it in `victory replay` on a recorded frame, in seconds, before any game run. A change of CPU code needs the game.
- **Before any change of `victory-gpu`:** [docs/render/README.md](docs/render/README.md) (the whole pipeline, which part to read, the open faults), then the part it names. Correct the part in the same commit when the change makes it untrue.
- **A build, a game run, an A/B or a number to compare:** [docs/measuring.md](docs/measuring.md), before the first one of the task. Compare with the switch off in the same executable, except build-profile candidates whose build inputs must otherwise match.
- **Before designing, proposing or repeating an optimization:** read the top **Current Status & Next Fronts** section of [docs/tried.md](docs/tried.md) first (current PGO baseline, promoted defaults, do-not-repeat list, and priority fronts), then [docs/field-notes.md](docs/field-notes.md) (code map, threads, dead ends already measured), and `docs/findings.md` by grep of the switch or pass. A shortcut that was taken out is named where it was: read that file's head and its `git log` before adding one like it.
- **A wrong picture** (dark, flicker, slabs, speckles): [docs/visual-fault.md](docs/visual-fault.md), and section 8 of [docs/render/10-tools-and-debugging.md](docs/render/10-tools-and-debugging.md). Count what is missing (`absent.py`) and look at hair and beard in the video: a count of pops takes a plant gone for ten seconds for a steady picture.
- **A WARN or ERROR of the layer, or a console format or layout:** [docs/errors.md](docs/errors.md).
- **Any change in `crates/victory-shader/src`, `Cargo.lock` or the toolchain:** every translation is made anew (36 s of `victory preload`; any other rebuild preloads nothing, and settings preloaded before are remembered), and the host pipelines of the shaders it changed; gather such changes into one commit. A run right after it is cold: `PRELOAD=0` with `AT=130` and `VICTORY_NO_WATCHDOG=1` measures it without the preload.
- **A build for the player:** `scripts/pgo.sh use` via Git Bash (with `unset CARGO_TARGET_DIR`, `VICTORY_DLSS_SDK` set, and the existing profile), then copy `victory.exe` and `.pdb` from `D:\VIctory-data\pgo\use\release\` to `target/release` of the main checkout (what `Play-VIctory.cmd` opens) when no `victory.exe` runs from there; keep the old one. A new executable asked for by the owner holds
  everything done until then: every finished branch of the task merged into main first (agents still running are waited
  for, not left out), and a change built during the task goes in as built, without asking again. Say in the report
  which branches went in and which switches the build leaves off.
- **A translation change that is not exact for every input** (NaN, inf, -0, denormals): a replay with an identical picture is not
  enough (`LEGACY_MUL_PLAIN` passed two captures and made plants vanish live). Prove it exact, or find the programs it changes
  (`VICTORY_SHADER_CENSUS` in `victory replay --retranslate`, `VICTORY_LEGACY_MUL_WATCH` live) and check the video once.
- **Memory (RAM, commit, paging):** the working set counts section views and card (BAR) windows twice: read the census
  (`VICTORY_MEM_CENSUS=1`, `VICTORY_RAM_LEDGER=1`, `CAPTURE_LOG=...,victory_hle=info`) and `docs/findings.md` "claude/ram-32",
  "claude/ram-cuts". A section page is given back only with the whole section. The target is a 16 GB PC with no paging.
- **A player's report** (low fps, a missing folder, controls): [AJUDA.md](AJUDA.md) / [HELP.md](HELP.md) and the launcher's
  copy-diagnostics text; a default switch whose title facts are missing is listed in `scripts/title-facts.txt` and warned
  (`E-TITLE-FACTS-MISSING`). A release is a tag `vYYYY.MM.DD[.n]` on the public tree (`.github/workflows/release.yml`); the
  tag's message is the "Novidades" line the launcher's update button shows.

## Working on this code (from the Kemerd fork; read after the invariants above)

For anyone changing this repository, person or coding agent. It is short on
purpose. Read it before the first edit, and read `docs/architecture.md` and
`docs/asset-policy.md` after it.

This layer runs a console title's own machine code on a PC and stands in for
the console's graphics and system interfaces. The title was written for a
machine where the CPU and the GPU share one memory. A PC with a discrete card
does not have that. Nearly every hard problem here, and nearly every slow
frame, comes down to one question:

**Where are the bytes, and who moves them?**

If you cannot answer that for the code you are about to write, you are not
ready to write it.

## Know your copies

A buffer of the title's can exist in up to four places: the title's own
memory, a copy of ours in PC memory, an upload heap, and the card. Each hop
between them is a memcpy somebody pays for every frame, and the hop to the
card crosses the bus.

Before adding code that touches such bytes, write down (in the comment, not in
your head):

1. Which of those places the bytes are in when your code runs.
2. Which hops your change adds, removes or repeats, and how many bytes a
   frame go over each.
3. Who reads the result: a shader on the card, the title's CPU, or us.

Rules that follow from it:

- **One move per byte, at most.** A byte that streams in from the title goes
  to the card once. It does not go title -> ours -> staging -> upload -> card
  because four people each added a convenient buffer.
- **Data the card made stays on the card.** If a shader wrote it and a shader
  reads it, the CPU has no business in between. Reading card memory back is
  for the few bytes the title's own CPU code reads, nothing else.
- **Work on GPU data is GPU work.** Write a compute pass and record it into
  the title's command list (`ambient.rs` shows the pattern). Do not map,
  loop on the CPU and upload again.
- **The bus is the cost.** A heap in PC memory that shaders read looks like
  "no copy" and is the slowest option on a discrete card: every load crosses
  the bus. The tree has the measurement (one list went from 50.5 ms to
  4.5 ms when its copies moved onto the card). "In place" and "on the card"
  are different things; say which one you mean.
- **No staging buffers by habit.** A `Vec` you fill and then copy out of is
  a copy you chose. Write into the destination.

## Cast, do not copy

The title hands us structures by address. They already have a layout.

- Describe it once: `#[repr(C)]` struct, fields named, a `const` size
  assertion under it. Then read it where it lies. No field-by-field
  `from_le_bytes` over a byte copy, no intermediate `Vec<u8>`.
- Title pointers are untrusted and unaligned: `read_unaligned`, null checks,
  bounded counts. Where the memory may not be mapped at all, read it through
  the fault-safe readers (`host::read_into`, `host::read_there`), once, into
  the buffer that is kept.
- A layout you worked out from a run goes in the struct's doc comment with
  how it was worked out. A guess is labelled a guess.
- Every `unsafe` block gets one `// SAFETY:` line that says why it holds.

## Threads

- **Never stall the title's threads.** The title has a watchdog: a frame
  that stands for 30 seconds ends the run, deliberately. Anything that can
  take long (shader translation, host pipeline creation, big allocations)
  goes to workers, started as early as its inputs are known, in parallel.
  A loop that makes fifty pipelines one after another on a recording thread
  is how a run was lost; do not write the next one.
- Take a lock, do the small thing, release it. No translation, no D3D12
  object creation, no kernel calls in a loop under a lock other threads
  need every frame.
- Know which thread you are on: the title records on several, we submit and
  land on others. State it in the function's doc comment when it matters.
- Per-frame work is budgeted in milliseconds. If yours is not free, it gets
  a number in the periodic stats line of its module.

## Fix the cause

- Patch a value where it is produced, not a copy of it on its way somewhere.
  A fix applied to our copy of the title's data leaves the title's own CPU
  code (culling, level of detail, anything derived) working from the old
  value, and the two disagree from then on.
- Do not paper over a missing implementation by answering success. A method
  that is not implemented fails honestly and logs what it was given, so the
  next person can write it.
- No placeholder data, no "simulate for now", no TODO left behind. Finish
  it or leave the old behaviour in place and say what is missing.
- Smallest change that is correct. Do not reformat or reorganise what you
  did not need to touch.

## Switches

- New behaviour comes behind a `VICTORY_*` environment variable, off by
  default, read once. With it unset the layer must behave exactly as before
  your change.
- Describe the switch in a comment where the code reads it. If a player
  should be able to change it, add it to the F1 menu (`host/menu.rs`).
- The launcher clears every `VICTORY_*` variable of the shell before it
  applies its own: test through `-More @{ VICTORY_X = '1' }`, not by
  exporting.

## Measure, then claim

- "Should be faster" is not a result. Put the number before and after in
  the comment or the stats line, and say which run it came from.
- Build loop: `cargo check -p victory-gpu`, the crate's tests, then
  `cargo build --release` and a real run through `scripts\play-nvidia.ps1`.
  Each run writes a log under `%LOCALAPPDATA%\victory\logs`; read it.
- Nothing is done until it has run in the game. Say plainly what you
  verified in a run and what you only compiled.
- Tests use bytes you construct. See the next section for why.

### Live experimental ladder (owner-authorized)

- Start with one current baseline, all candidates explicitly off, existing accepted defaults on. Use the same save copy, runner path, visual preset, build/profile, camera direction, warm-cache policy and measurement duration for every comparable capture. Keep frame generation off for native-frame performance; never lower quality.
- Detect rendered-world entry from consecutive world draw-count samples, not elapsed startup time, menu FPS or a fixed key schedule. Stop menu navigation and verify input activation. World draws and a published GameInput reading alone do not establish controllable gameplay: cinematics can also have thousands of draws. Before qualifying a baseline, independently verify player camera response (a verified title-side control-state/yaw signal, or reviewed camera response to controlled directional input). Exclude at least 30 seconds of confirmed rotating gameplay before measuring. Require recent world draws and sampled foreground ownership during the window; disclose the sampling limit. If the world, focus, camera response, cache warmth or process identity fails, preserve the diagnostic capture but do not promote it.
- Report QPC native frame p50, p95, p99, maximum, sample count, count strictly above 50 ms, long frames/freezes, dropped work, private commit, working set, local/nonlocal GPU memory, paging and visual checks. Use exact adjacent QPC deltas for the timing gate; rounded durations cannot certify it. Do not call QPC intervals displayed FPS. No simultaneous build or other capture. No elevated ETW without separate authorization.
- First compare the combined experimental set against the single baseline. If it regresses, isolate candidates (or interacting groups) against the last accepted configuration, using the same executable unless the build profile itself is the candidate. A measured improvement with no material regression in tails, stutter, memory, correctness or image becomes the new baseline; retain its capture and settings rather than re-running the original. A neutral or inconclusive change does not earn promotion. Apply the existing noise thresholds and never infer individual wins from a group result.
- Investigate regressions using the logs, phase counters, code and replay before altering a switch. Correct and retest a proven cause; otherwise disable the candidate and record the observed regression and what is known versus uncertain. Never re-enable an old NO-GO just because a code default is off. Document the ladder, candidate verdicts and limitations in findings/tried (or a linked report). Keep the player's executable and save intact until a separately authorized replacement.

## Nothing of the game in the repository

`docs/asset-policy.md` is not optional. No captured bytes, shader hashes
from a capture, disassembly, memory dumps or screenshots in the tree, in
tests, or in comments. Work on such data outside the repository and bring
back only what you learned, in your own words.

## Comments and names

- Plain lowercase prose that explains why, in the voice the files already
  have. No exclamation marks, no sales language, no banners.
- Comment where the reasoning is not obvious from the code, and at every
  layout, lock and thread boundary. A run that taught something gets a
  sentence where the code changed because of it.
- Before naming or adding anything, search for what exists. Do not invent
  an include path, a helper or a second type for something the tree
  already has.

## For coding agents in particular

- Read the files you are about to change, and the callers. Do not edit
  from a guess about what a function does.
- Do not launch the game, kill it, or run a release build while someone is
  playing; the running game holds the binary.
- Other people have uncommitted work in the tree. Do not revert, stash or
  check out over anything you did not write.
- Report what failed as plainly as what worked.
