# The ceiling of two frames run through each other (23 December 2026, claude/empty-card)

**Corrected by the second reader (23/12):** these are times of two forms, not a proven ceiling of two frames run through each other: the doubled command asks for the same units of the card twice, and a
pair of different passes was not measured. What weighs against it: on the drawing queue compute and draws do not overlap; with a second queue perfect arithmetic allows some 11 ms, but the declared
dependences between the frames hold the gain at 1.3 ms in the model (2.5 even with the exposure value alone; 6.2 with none), and the only trial of two queues on the card came out 2.1 ms worse than its
model. One volumetric pass did not double, so the halves read some 0.25 ms low. The repeat gave 15.1 and 16.1 where the table says 14.8 and 15.7.

The card is busy 98.7 % of the frame and its shader units do 9 % of what they could. If the reason is that each small command
waits for the one before, the commands of the next frame could fill the holes: pass k of one frame beside pass j of the next,
between the same waits. Before a design: what is the most that could give? Replay only, RTX 4070 SUPER, the recorded street
frame (`r1219b`, two title frames; no ray tracing, no DLSS), the player's programs, `aliascast`. No game run, nothing for the
layer built.

**Verdict: the ceiling is over 14 ms. Not worth a design for that goal.** Every draw and dispatch issued twice takes 29.57 ms
against 20.66 once: half is **14.8 ms**, 15.7 with the copies and clears a second frame needs too. Both are optimistic. With
the second issue one group between two waits later (some 18 us, mostly one command: not two frames a pass apart), half is **17.4 ms** (18.0 with copies).

## The arms

Words of `VICTORY_REPLAY_X` (`crates/victory-gpu/src/replay/play/times.rs`). `x2`: each dispatch, draw and indirect execution
twice in succession, same state, no barrier between. `fixargs`: every indirect execution reads what it read in a run of the
frame as it was (10,795 executions a capture, 133 KB, kept in a buffer of ours), so a culling pass issued twice does not double what
runs after it.

ms a title frame, three process starts an arm, the arms in turn in one turn of the card:

| arm | ms | against once | half (or third) |
|---|---:|---:|---:|
| the frame through the arm, plain | 20.82 | | |
| `fixargs`, once | 20.66 | 0 | |
| draws and dispatches twice | 29.57 | +8.91 | **14.8** |
| only dispatches twice | 24.26 | +3.60 | |
| only draws twice | 26.04 | +5.38 | |
| draws and dispatches three times | 38.80 | +18.14 | 12.9 |
| twice, copies and clears too | 31.39 | +10.73 | **15.7** |
| twice, the second a group later | 34.87 | +14.21 | 17.4 |
| only dispatches, the second a group later | 28.28 | +7.62 | |
| twice with copies, a group later (second turn: once 20.62, at once 31.21) | 35.95 | +15.33 | 18.0 |
| three times, copies and clears too (third turn: once 20.70) | 42.12 | +21.42 | 14.0 |

The runs of one arm lie within 0.6 ms. `fixargs` alone leaves the picture the same bytes. The doubled arms' pictures are wrong
and differ from run to run, as expected where nothing orders the two issues.

**A copy of the frame costs about 9 ms that does not hide, whatever the number of copies:** once, twice and three times read
20.7, 29.6 and 38.8, so some 11.7 + 9 a copy (with copies and clears, 10 + 10.7). That is the floor of a frame run through others:
9 to 10.7 ms even with no end of them. Three frames with their copies would make 14.0 each, at best.

## Is the work doubled

Pipeline statistics of the whole capture, one run an arm (`stats`; the queries slow the frame, so no times from those runs):

| | once | twice | three times |
|---|---:|---:|---:|
| compute and mesh invocations, mesh primitives, vertices in | 1 | 2.000 | 3.000 |
| pixel invocations | 1 | 1.985 | 2.958 |
| primitives out of clipping | 1 | 1.958 | 2.88 |

So the depth test rejects little of a second draw. The primitives short of twice come with the doubled dispatches (only draws
twice: 2.000; only dispatches twice: 0.98 of once where 1 is due): what compute hands the mesh programs changes a little.
With the second issue a group later the dispatches and mesh invocations are 2.000 too, pixels 1.975, primitives out 1.93.
Loops inside a shader that depend on data are not counted. One pass is seen to run short: the volumetrics behind water and
glass, 0.20 to 0.03 ms in one of the two title frames with dispatches doubled and in both with copies too, so its data changed.
The ceiling errs low by up to some 0.2 ms from that.

## Which passes are empty and which are full

Stamps, three runs an arm, copies doubled too. A "run" is the work between two barrier calls: 1,124 a title frame. Stamped,
the frame is 1.6 ms longer (22.3 once).

| runs that, doubled, take | runs a frame | once | twice |
|---|---:|---:|---:|
| under 1.25 of once (empty) | 613 | 6.35 | 5.83 |
| 1.25 to 1.75 | 348 | 8.76 | 13.37 |
| over 1.75 (full) | 164 | 6.43 | 13.12 |

| by kind of run | once | twice | ratio |
|---|---:|---:|---:|
| compute | 10.98 | 14.58 | 1.33 |
| draws | 7.68 | 12.68 | 1.65 |
| copies | 1.60 | 3.13 | 1.95 |
| both | 1.28 | 1.92 | 1.49 |

| by what the run does | once | twice | ratio |
|---|---:|---:|---:|
| depth and geometry buffer | 5.57 | 9.91 | 1.78 |
| copies and clears | 1.67 | 3.22 | 1.93 |
| clouds and fog, froxel march | 1.59 | 2.35 | 1.48 |
| global illumination | 1.34 | 1.99 | 1.48 |
| sun shadow cascades | 0.92 | 1.26 | 1.36 |
| culling on compute | 0.71 | 0.85 | 1.20 |
| our argument clamps | 0.53 | 0.46 | 0.87 |
| sun shadow mask | 0.52 | 0.91 | 1.74 |
| shadow tile classification | 0.49 | 0.53 | 1.09 |
| alpha depth prepass | 0.45 | 0.49 | 1.09 |
| our hash and compare | 0.40 | 0.47 | 1.17 |
| tonemap | 0.37 | 0.70 | 1.91 |
| particles | 0.31 | 0.32 | 1.03 |

A run's time is from the end of the run before to the end of its last command, so work that a barrier does not hold back can
hide in its neighbour (the upscaled depth behind the tonemap reads 0.15 once and 0.02 doubled). Single runs are not to be
read to the last hundredth.

## Why a group later is worse

Neighbouring runs differ in length and often in kind. Beside its own copy a run waits for nothing; beside the run before, the
slot takes at least about the longer of the two (the sum of the longer of each pair of neighbours is 37.9 ms against 21.5 of the
runs alone, stamped). The changes between compute and graphics work go from 194 a title frame to 322 (only dispatches later:
232).

## Changes between compute and graphics

194 a title frame, 169 of them at a barrier call and 25 without one. Price of one, from the probe `tools\cs-overlap-probe` (600
dispatches and 6 draws, one block after the other against in turns): **12 to 15 us** (+0.12 to +0.15 ms for 10 more changes),
which also holds what the split draws lose by not overlapping each other. So 25 free changes are at most 0.4 ms. What grouping
the 169 would give was not measured: they stand where the title's barriers are, and no arm reorders draws.

## What it means

- **No design for 14 ms.** At the best, two frames through each other make 14.8 ms of 20.7 in the replay, with warm caches for
  the second issue, its state shared, no second upload of what the CPU wrote, and no passes that must wait for the frame before.
  Ray tracing and DLSS are not in this frame.
- **The ceiling is not small.** 5 ms (at once, with copies) is more than the known cuts together (some 1.6 at the most, with the
  multiply that is not exact; the geometry's part waits for its runs to stay whole,
  [clamps-ahead](findings-clamps-ahead-2026-12-23.md)). With the second
  issue a group apart it was 2.6 to 3.2 ms in the replay, for up to a frame of delay and the targets twice. Whether a
  better pairing than one group apart exists was not measured.
- **The frame is not only holes.** About 9 ms of it is work that a second copy cannot share, 5.4 of it draws; the depth and
  geometry buffer alone adds 4.3 ms when doubled.

Data and scripts, outside the tree: `<data folder>\empty-card` (`arms.py` the runs, `passes.py` the runs of work).
