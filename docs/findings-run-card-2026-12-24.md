# The card's time by pass, asked of the running game (claude/run-card, 24 December 2026)

Two openings of the game prepared, neither run. Opening two names the card's time in the turning view (live, rays and DLSS
on); opening three records one turning frame with rays, to work on without the game. Scripts, executables and readers are
outside Git (`D:\VIctory-data\lab\run-card\`). Neither opening is a gain: they say where to cut.

## What could not be asked before

| Tool | Gives | Short of the question |
|---|---|---|
| flight recorder, `VICTORY_GPU_PASS_TRACE` (release) | the card per submission, DLSS and our send passes as probes | no pass of the title |
| `VICTORY_GPU_TIMING_LITE` (diagnostics) | per pipeline sums, the 40 dearest every 5 s | no list, queue, order or holes; builds, barriers, clamps and DLSS fall into whatever command is named next; a text a command |
| `VICTORY_GPU_TIMING_LISTS`, `VICTORY_FLIGHT_CARD_EVERY` | per list or submission | no pass |
| `victory replay` | every command | one recorded frame: no DLSS, and the one on disk has no rays |

## What was built

- `VICTORY_CARD_PASSES=<folder>` (`ab` and diagnostics builds, off; `replay/passes.rs`, docs/replay.md): a timestamp after
  each draw, dispatch, indirect execution, copy, immediate write, clear, barrier and ray tracing build or copy of the first
  4 frames of every 150, DLSS as one command, with the pipeline's name, the list, the queue and the frame. The kinds and
  names are the replay's. In the other frames the hooks look and leave.
- A diagnostics build that records (`VICTORY_RECORD`) keeps the ray tracing counters on the card, as the player's does. In
  PC memory every atomic add of a shader crosses the bus, and a replay of the recorded frame would have kept them there. The
  report's card counts read zeros in such a run.
- `capture.sh`: `END_FILE=<path>` ends a run, unmeasured, when the file appears.

## Checked without the game

Replay of the recorded street frame (`r1219b`, RTX 4070 SUPER) under the player's load and programs (`aliascast`,
`sets/player`, `--buffers vram --only-buffers name=submission`), diagnostics build (`lab\run-card\stamps.py`, `compare.py`):

- The new stamps against the replay's own (`VICTORY_REPLAY_STAMPS`), both in one process: 322 of 336 lists with work
  matched (the `.tsv` also holds the replay's own restoring lists); every pass within 0.009 ms a title frame, every program
  within 0.014 ms, sums 22.25 against 22.30.
- **A stamp a command costs some 2.3 ms of card a title frame**: 41.25, 41.45, 41.46 ms a capture of two title frames without
  stamps and 45.62, 45.98, 46.73 with them (three processes an arm in turns, the median of 6 loops each). The picture's digest
  is the same in all six. Live, only the stamped frames pay, and the reader holds them against replay stamps that pay it too:
  a live total is that much high.
- On a constructed ray scene the stamps gave top levels, updates and structure copies within 0.001 ms of the replay's own. A
  bottom-level build is not in that frame: read in the code only.

## The two openings

| | Opening two | Opening three |
|---|---|---|
| Script | `run-hold.sh 2` | `run-hold.sh 3`, then `read-3.sh` |
| Executable | `exe-ab`: the player's build (profile of the last pgo build, mimalloc, the pack) with `--features ab` | `exe-diag`: release with diagnostics and the pack (the recorder is diagnostics only) |
| Capture | `LIVE_LADDER` (world, focus, camera acknowledged), 5 s settle, 15 s measured, game capped at 160 s; stamps 4 frames of every 40 | no window: `END_FILE` ends the game when the recorder says the frame is captured, or failed |
| The camera turns | the ladder's trigger and the game's line | `watch-3.sh` writes the trigger when the world is drawn and waits for the same line |
| Reading | `read_passes.py`, frames inside the window | `read-3.sh`: three processes with the load of the reference, the median |

Both start from the save of 19/12 (on the owner's newest the view never turned on 23/12); opening two's script ends with
`lab\draw-count\views.py`, which says whether the view turned.

One `run-hold.sh preload` (no game) preloads both, after any other preload that uses the runner's path. `run-hold.sh` needs
the session on the PC's own screen: it holds the builds and the card only while nobody uses the PC, and starts the idle probe
when none runs.

`VICTORY_LEGACY_MUL_WATCH=2` goes into **neither**. The switch is part of the translation (`alu_helpers.rs`: a store after every
guarded multiply, and a root view for programs that had none), so the passes timed in opening two would not be the player's,
and the frame recorded in opening three would hold the watching programs and their root signatures. It needs an opening of its
own, or a switch that watches the three fog programs alone (not built).

## Where the openings are not the player

- Opening two: the `ab` build adds its counters on the processor (cost not measured). 4 frames of every 40 pay the stamps
  (one in ten at some 2.3 ms of card): **the run's frame times are not to compare with another run's**, its p95 above all.
- Opening three: diagnostics translations count lanes at the ray sites our translator writes (`sites::counted`); the programs
  of the pack are compiled already and do not. What those adds cost in the recorded frame is not measured: after the opening,
  release translations of the same frame (`pass.py rtr`) can be held against the recording's own.

## Not measured

- The preload of these executables and the length of the two openings.
- Whether the title's structures serialize (some 1,300 to 1,700 of them) and the recorded frame with rays replays whole:
  only the constructed scene says so so far.
- The DLSS stamp: the replay has no DLSS.
