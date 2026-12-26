# The lab: testing a theory in the running game

`scripts/lab/lab.py` is the one command for a question of the form "does this
switch make the frame faster". It refuses a run that cannot answer, starts the
game once, changes the switch inside it in pairs, confirms from the game's own
log that the run was what was asked for, and prints one line and one JSON
object. Everything below was measured on the runs of 19/12 (RTX 4070 SUPER,
Series X, host ray tracing, `quick` builds) unless it says "not run".

## Why separate runs cost so much

`lab.py census --last 150` reads the run folders (150 runs, all of 19/12):

| | |
|---|---|
| runs | 150: 100 gave a number, 50 void |
| of the 100 | 26 carry a flag against comparing them |
| wall time | 293 min: 69 min waiting for a turn and preloading, 224 min of game |
| game time in void runs | 65 min (29 %) |
| a usable run | 116 s: 21 wait and preload, 22 launch to the first frames, 35 menus and load, 17 settle, 5 window, 16 close and report |
| measured | 3.8 % of the game's running time |

Void: 14 never started (a batch stopped while it waited), 13 reached the world
and were stopped before a window (28 min), 10 lost the card (12 min), 7 never
reached the world (16 min), 6 others. Flags on runs that gave a number: 13 had
pipelines still being made inside the window, 10 had under 100 frames in it, 5
asked for a replacement set of which 0 files were installed, 2 asked for the
card's time per command in a build that does not print it, 1 set a variable
twice.

Two runs of one executable and one configuration differ by 0.5 ms of p50
(standard deviation, the eleven sets of three or more with no outlier) and by
3 to 6 ms of p95. Three runs a side therefore give p50 to ±0.8 ms; ±0.3 ms
needs 21 a side, 81 minutes.

## The in-run A/B and the length of a phase

An `ab` build (`--features ab`, not `diagnostics`: a diagnostics frame is 5 to
10 ms longer) changes switches while the title runs (`VICTORY_AB`,
`crates/victory-gpu/src/ab.rs`). With `<s>r` the phases come in pairs drawn at
random, one of each pair with the switch on. Both sides see the same process,
the same driver cache, the same build running beside the game.

With the capture's camera turning, frame times have a period of 2.2 s
(autocorrelation of 0.2 s bins: -0.28 at 1.1 s, +0.44 at 2.2 s, +0.37 at
4.4 s). Cutting the world seconds of 83 runs into phases with nothing changed:

| phase | spread of a pair's difference of medians | window for ±0.3 ms | for ±0.5 ms |
|---|---|---|---|
| 1.2 s | 2.81 ms | 806 s | 290 s |
| 1.8 s | 1.54 | 365 | 131 |
| 2.2 s | 1.29 | 312 | 112 |
| 2.6 s | 1.18 | 309 | 111 |
| 4.0 s | 1.36 | 630 | 227 |

Phases of 1.2 s, the length used until now, see opposite halves of a turn and
need 2.6 times the window. The lab uses 2.2 s. One game then answers to
±0.5 ms in 3.7 minutes (80 s to the world, 8 settle, 115 window, 16 close),
to ±0.3 ms in 7 minutes, to ±1 ms in 2.3 minutes: 8 to 11 times less than
separate runs at the same resolution, and a void run is void for both sides.

## Commands

Build once (Git Bash; the lab refuses an executable older than the sources, and one without the replacement
programs, `docs/measuring.md`):

    export VICTORY_REPLACE_PACK_DIR=D:/VIctory-data/shaders-replace/out   # the folder of the compiled programs
    cargo build --locked --profile quick -p victory --features ab

A file outside Git holds this PC's settings of every lab run, one `KEY=value`
a line: `<data dir>\lab\base.env` (`VICTORY_LAB_BASE`). `{run}` in it is the
run's name. It may set `VICTORY_*` variables and capture.sh's `SAVE_FROM`,
`SAVE_TO`, `WORLD_DRAWS`, `CLEAN`.

    python -I scripts/lab/lab.py ab <name> --switch VICTORY_X [--resolution 0.5] [--set VICTORY_Y=1]

What it does, in order:

1. Preflight, under a second, nothing started. Refused: no `local.cmd` in the
   checkout; no executable, or one older than a source file, a title file it
   embeds or the replacement programs' folder; an executable without the in-run
   A/B, without its frames line, with diagnostics, built without the DLSS SDK,
   or without the replacement programs (`--allow-empty-replace` if that is
   meant); a switch read nowhere; a switch read once at the start
   (only those read through `toggled!`, `toggled_off!`, `asked_for!` or
   `ab::pick` change in a run: 414 names); a setting given twice; the switch
   under test also set; a replacement folder with no `.dxil` file.
2. `capture.sh` with `QUICK=1 RELEASE=1 LIVE_LADDER=1 LAB=ab PRELOAD=1`, the
   window computed from the resolution, `VICTORY_AB=2.2r,<switch>` and
   `VICTORY_AB_FRAMES=1`. `LAB=ab` marks a build beside the run instead of
   stopping it, and lets the game stay up to 600 s.
3. Confirmation from the log: every variable asked for is in the process with
   that value (`VICTORY variables set in this process`), the switch was read as
   `ab` (`switches read so far`), the world was reached and kept, no pipeline
   was being made in the window, 3 GiB stayed free, a replacement set installed
   programs, the card was not lost. With a blessed run (`lab.py bless <run>`) the
   baseline is held against it: any variable, switch or line of the start that
   differs and was not declared makes the run void.
4. The verdict. Pairs before the camera's start and its settle are left out. For
   each pair, the switch's phase less the other's: the mean over pairs with a
   95 % bootstrap interval for the median; p95 and p99 over all frames of each
   side, whole pairs resampled; the CPU of each group of threads. `FASTER` or
   `SLOWER` needs the interval clear of 0, the difference at the resolution or
   over it, and the trimmed mean to agree; `FLAT` needs the interval inside the
   resolution; anything else is `INCONCLUSIVE` with the bound it does give and
   the pairs that would settle it. Draws a frame more than 3 % apart between
   the sides make it void (a pass missing on one side), unless
   `--work-may-differ`.

    LAB ab VALID FASTER VICTORY_X: p50 -0.52 ms [-0.78, -0.27], p95 -0.68 [-1.22, -0.15], p99 -1.09 [-2.33, +0.07] (on minus off; 73 pairs)
    LAB ab VOID VICTORY_X was read once as on: its phases changed nothing

Exit code 0 for a valid answer, 1 for void, 2 for not run. `--json` adds the
object; `ab` also writes it to `lab.json` in the run folder.

For what cannot change in a running game (a replacement set, a build):

    python -I scripts/lab/lab.py pair --a <runs> --b <runs> --differ VICTORY_SHADER_REPLACE_DIR

Each run is confirmed as above, each side must be one configuration, and the
two sides may differ only in what `--differ` names (`build` for the
executable). On the runs of 19/12 it calls the sets with an empty replacement
folder void, and gives p95 of three runs a side as inconclusive at ±5 ms. A
change of the card's work alone belongs in `victory replay`
([replay.md](replay.md)): `lab.py frames` lists the recorded frames, their size
(5.6 GiB for the one of 19/12) and what changed in the layer or the translator
since each was taken.

`verify <run>`, `diff <a> <b>`, `judge <run>` (an A/B that exists),
`plan --resolution <ms>`, `preflight` and `census` are the parts on their own.

## What it cannot see

- A pass the code leaves out without a variable, a switch or a line of its own.
  On 19/12 any value of `VICTORY_SHADER_REPLACE` switched the water restore
  off inside the code while its variable stayed 1: both sides lacked the pass,
  the logs were alike, and `pair` calls that comparison valid. The 3 % rule on
  draws a frame does not see one pass of a few dispatches. What would: a line
  a frame window naming each pass of ours that ran and how often, compared
  with the blessed run's. Not written.
- Whether the camera turned. The run is stopped when the trigger is not
  acknowledged; the picture is not looked at.
- The screen. These are intervals between presents on the CPU's clock, not
  displayed frames.

## Not run

Nothing here has started the game: another capture held the machine. The
arithmetic of the phases comes from cutting existing runs, the judge was tried
on lines made up in the layer's format (with nothing changed, 4 of 60 made-up
runs had an interval for the median that left 0 out, 3 a wrong verdict before
the trimmed mean had to agree), and `verify`, `diff`, `pair`, `census` and
`frames` on the folders of 19/12. `LAB=ab` in `capture.sh`, the
`VICTORY_AB_FRAMES` line and the command as a whole have only been compiled
and dry-run.

## Weighed and not built

- **A session that stays in the world** and takes commands from a file: saves
  the 104 s of start and close for every theory after the first, 1.8 of the
  3.7 minutes at ±0.5 ms, for switches that change in a run. A set of
  replacement shaders would need both pipelines of each program made, to change
  at a bind. After the A/B above has been seen to work.
- **An offline run of our CPU chain.** `VICTORY_TRANSLATE_REPLAY`
  (`list/thin/replay.rs`) already translates each list twice in the run, off
  and on, with the same words and memory; the submitting thread has nothing
  like it. This week the card was the limit and CPU cuts moved nothing, so the
  recorder of list words and the memory they read was not started.
- **A faster way into the world.** Of the 57 s, 13 are from the launch to the
  first present (7.8 of them the card's heap below 4 GiB being made) and 35 are
  the title's menus and load, walked with Enter held 3 s in every 5. A
  tighter key schedule and no screenshot at the end might give back 15 to 25 s
  a run. Small beside not starting the game eleven times.
