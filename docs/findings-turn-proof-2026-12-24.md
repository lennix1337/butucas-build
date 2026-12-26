# The turning frame recorded with rays: does it replay (claude/turn-proof, 24 December 2026)

The capture `D:\VIctory-data\rec\turn-card3-1120\capture-1` (two title frames, rays on, DLSS Performance at 1440p, taken
while the camera turned) replayed on the RTX 4070 SUPER. No game run, no new recording. Executable:
`lab\run-card\exe-diag` (release with diagnostics and the replacement pack).

**Verdict: usable for the card's time by pass and for comparing written textures. The presented picture checks nothing.**

## The presented picture

The upscaler's work goes by the driver's own calls, which the recorder does not see: the upscaled texture (2560x1440) is
only read by the capture's commands. So a replay presents the upscaler's output of before the capture.

- The replay's picture is the first presented one (`frame-0.png`), not the last: 42.2 dB against it, 0.1 % of pixels off
  by more than 16; 16.0 dB against `frame-1.png`, which the report compares with.
- With every mesh draw left out (`--skip-shader "[mesh "`, 14,480 commands) the picture has the same bytes.

So `picture same` between two arms says nothing here. Compare written textures (`frame.py --outputs`). To see what the
replay draws, look at the upscaler's input: `--images`, the 1280x720 `f10` texture shows the street with the car, turned
further than `frame-1.png` (the drawing runs ahead of the present).

Mended for later: the recorder now notes that the upscaler's work is not in the capture (`record::upscaled`, built and
clippy-clean, not seen in a recording), and `frame.py` says `picture same (checks nothing on this capture: use
--outputs)` when the report has that note or the unchanged picture is under 30 dB from the recorded one. A still view of a
capture made before today can pass 30 dB and still check nothing. `frame.py --frame` also takes a capture folder, so a
capture need not be in `lab\frames.txt` (this one is not: every run of the list would take it on).

## Rays

- Structures: 6 top and 2,297 bottom levels stood at the start (notes), 2,303 put back (replay report, 268 MB
  serialized). No top level names a bottom level the capture lacks (the report would say so).
- The live log's nearest reports say 1,317 and 1,365 structures alive. The difference is read in the code, not counted:
  the recorder forgets a structure when another overlaps it, its memory is unmapped or its buffer dies; the layer also
  ends structures when the pager takes their memory back (`rt/structures.rs`, `released`), which the recorder is not
  told. The extra ones cost card memory and nothing else.
- Each title frame has 16 tracing commands of 13 programs of the pack. They hit: a 640x360 16-bit integer texture they
  fill shows the street's silhouette and holds 255 everywhere with those 13 left out. With them left out 8 textures and
  10 buffers that two controls agree on change (more may: a texture that the controls write differently cannot tell).

## Stability

- Restore between loops (`--check-written`): three runs, every part that is restored is back byte for byte. Six
  resources are changed and not restored: three scratch buffers, a back buffer, and one piece in each of two prebuilt
  structure buffers.
- The picture's digest is the same in all loops of four processes.
- Two identical processes (`--images --raw`): **127 of 532 textures and 26 of the 57 buffers that the tracers bind for
  writing differ**. Means of the ones looked at agree within 2 %. The street frame without rays had some 80 of 526
  (`frame.py`). The cause was not looked for. `frame.py --outputs` judges such a texture by the control's own spread, so
  a change in one of them can pass unseen.

- `frame.py` with the same build on both sides and `--outputs`: `FLAT +1.41 ms` (27.84 to 29.24 ms a title frame, spread
  2.16; other agents were building), `outputs same (532 textures, 125 vary by themselves)`. So the judge raises no false
  alarm here, and a time under 2 ms needs a quieter PC or more runs.

## What is missing or refused

Nothing is refused. In the report: one resource died as the frame started (which one is not said); 20 lists went to
another queue; 9 `UpdateTileMappings` calls and 4 waits of the drawing queue are not recorded; the two resources seen only
in use (`NOT FAITHFUL`) are 2560x1440 `f28`, the swap chain's size. The upscaler is not there at all.

Card memory: 10,140 MB of a budget of 11,150. An arm that needs more beside it (two queues, a resident server with many
arms) may page.

## Passes: the replay beside the live ones of the same view

Three processes with stamps: 25.19, 25.15, 25.07 ms a title frame (frame on the card, two title frames: 53.34, 52.89,
52.87 ms). Live (`card2-1116`, 28 frames): 30.05 summed, from 21.7 to 47.2 a frame. The live side has 28 headings of the
turn, the replay two; the commands a frame differ accordingly.

**Corrected the same day:** the live column was cut by the title's frame count. Cut at the card's own frame the sum is
25.54, depth and geometry 5.68 and the probes 2.12 ([slow-card-frames](findings-slow-card-frames-2026-12-24.md)).

| ms a title frame | live | replay | commands a frame, live and replay |
|---|---|---|---|
| depth and geometry buffer | 6.18 | 6.68 | 3,503 and 4,484 |
| indirect light: probes and irradiance | 2.75 | 2.88 | 529 and 378 |
| copies | 1.57 | 1.65 | 1,415 and 1,551 |
| DLSS | 1.62 | absent | |
| sun cascade 3 | 1.09 | 0.91 | 1,935 and 1,570 |
| GPU compute on buffers | 1.02 | 0.87 | 790 and 716 |
| sun shadow mask | 1.00 | 0.73 | 5 and 4 |
| light classification | 0.90 | 0.66 | 94 and 70 |
| our card compare | 0.80 | 0.62 | 652 and 526 |
| volumetric clouds and fog march | 0.73 | 0.37 | 1.1 and 0.5 |
| our argument clamp | 0.68 | 0.54 | 151 and 132 |
| sun cascade 1 | 0.65 | 0.45 | 959 and 763 |
| traces | 0.63 | 0.52 | 22 and 16 |
| volumetric lighting by tile | 0.54 | 0.12 | 315 and 135 |
| bottom-level builds | 0.35 | 0.35 | 6 and 4.5 |
| top levels | 0.19 | 0.16 | 6 and 5 |
| structure updates | 0.06 | 0.11 to 0.27 | 16 and 10.5 |
| structure copies | 0.02 | 0.10 to 0.15 | 2 and 1 |

- **Agree:** the large passes, the builds, and the indirect light, which was the largest difference against the street
  frame without rays (0.47 there): it is the view with rays, not a live artefact.
- **Differ by the heading:** the passes whose command counts differ. That their ms differ for that reason alone is
  inferred.
- **Do not trust:** DLSS (absent), updates and structure copies (several times the live cost, and updates vary between
  processes; why is not known), the picture.
- Both sides pay the stamps (some 2.3 ms a stamped frame, measured on the street frame).

## Commands

From Git Bash. No `VICTORY_*` is needed: the capture carries the pack's programs. `E` is a `quick-diag` or diagnostics
build with `--features diagnostics`.

```sh
C=D:/VIctory-data/rec/turn-card3-1120/capture-1
E=D:/VIctory-data/lab/run-card/exe-diag/release/victory.exe
L=D:/VIctory-data/worktrees/turn-proof/scripts/lab    # frame.py with --frame <folder>

# A change against the unchanged frame, time and every written texture (takes the card's line itself):
B='arg=--buffers vram --only-buffers name=submission'     # the load of the passes' table below
python -B -I $L/frame.py NAME --frame $C --both exe=$E --both "$B" --b shaders=<folder> --outputs
python -B -I $L/frame.py NAME --frame $C --both exe=$E --both "$B" --b arg=--no-barriers --outputs

# The passes by the rules of the live tables, three processes, the median (read-3.sh):
bash D:/VIctory-data/lab/run-card/read-3.sh $C

# A single replay, or the textures to look at, through the card's line:
python -B -I D:/VIctory-data/rea/rt-native/tools/card-line.py NAME "C:/Program Files/Git/bin/bash.exe" -c \
  "$E replay $C --awake --loops 3 --timing detailed --buffers vram --only-buffers name=submission"
#   ... --images <folder> [--raw] [--texture <id>]
```

The A/A above ran without the `B` line. Not measured: the shaders translated anew (`--retranslate`) on this capture; `--two-queues`; a resident server.
