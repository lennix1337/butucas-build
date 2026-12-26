# The long frame and the short one behind it (23 December 2026, branch claude/beat)

The question: in the live run of 23/12 many frames over 38 ms are followed by one under 25 ms. Is part of p95 pace and not
work? Read from the logs and traces that exist and from the code; no game run, no code changed. Scripts outside Git
(`lab\beat`, the later ones in `lab\beat\fix`).

**Answer.** The long frame of a pair has more for our line thread to do, and the line also waits longer for work in it. The
short frame behind it finds its work already standing: the title ran ahead, and the line takes it without the usual wait.
With the player's settings (Reflex off) our frame clock holds no frame. Making only the pairs even would take **2.5 ms** off
p95 (40.9 to 38.4 on the street, 39.8 to 37.3 with the camera turning). Whether the screen shows the pair is not measured.
Nothing was built.

## What the intervals are, and what of p95 is the pair

"frame ends" (and every live p50 and p95 here) is stamped by our line thread after it handed the finished frame to the send
thread (`frames.rs`, from `Meter::frame`). It is not the time of `Present` (the send thread, later) and not what the screen
shows ([measuring.md](measuring.md) already says PresentMon is the judge).

| Street window of the run | whole (24 s) | camera turning (14 s of it) |
|---|---:|---:|
| frames | 796 | 467 |
| p50 / p95 | 29.8 / 40.9 | 29.7 / 39.8 |
| over 38 ms, then under 25 | 28 of 66 | 12 of 29 |
| under 25 ms, all frames | 14 % | 10 % |
| p95 with only those pairs made even | 38.4 | 37.3 |
| p95 of two-frame means | 37.6 | 36.2 |
| the same, frames shuffled inside blocks of 16 | 38.3 | 37.1 |

A two-frame mean lowers p95 by 2.6 to 2.7 ms with the neighbours shuffled away; the real neighbours add 0.7 to 0.9 ms to
that. A longer mean lowers it more (8 frames: 35.1 and 33.6), so none of these means is a limit of what pacing could do.

## How the pair comes about

The line thread's spans in the 22 world traces at hand (flight dumps of 19/12 and 23/12; "no span" is time the trace
records nothing for the line, "standing" is a first job begun under 0.5 ms after the frame end before it; the line's own
waits, 0.2 to 1.1 ms, are the rest of the interval):

| Frame (ms) | interval | line at work | line in no span | its first job was standing |
|---|---:|---:|---:|---:|
| 27 to 34, all traces | 30.6 | 13.9 | 16.1 | 30 % |
| long one of a pair | 47.8 | 25.8 | 21.8 | 36 % |
| short one behind it (228) | 19.2 | 11.4 | 7.0 | **83 %** |
| 27 to 34, Reflex off (4 traces) | 30.0 | 12.8 | 16.7 | 21 % |
| long one of a pair | 42.9 | 19.2 | 23.3 | 30 % |
| short one behind it (27) | 18.9 | 9.0 | 8.8 | **89 %** |

The trace of 23/12 alone has four such pairs; all four short frames began on work already standing.

**Which records these are** (added by claude/long-line): 18 of the 22, with 200 of the 228 pairs, are of the world's appearance
(loading, camera still), the record of 23/12 among them. The table and the bullets below are mostly of loading, not of the
camera turning; what the turning records say: [long line](findings-long-line-2026-12-23.md).

- **The short frame** is short because its wait is gone (8 to 9 ms less in no span) and, on average, because it also has less
  line work (2.5 to 4 ms less).
- **The long frame** has 6 to 12 ms more line work and 6 ms more in no span. Against a frame of 27 to 34 (all traces): asking
  the write watch 6.2 against 3.4 ms, the landing spread over threads 4.9 against 1.7, title bytes under flights' writes 5.3
  against 1.9, faults looked at 1.0 against 0.1 (these spans nest, do not add them). Why the line also waits longer for the
  title's work in that frame is not recorded.
- **The line's time is mostly not given back.** A ms more of line work makes its own frame 0.95 to 1.04 ms longer. The next
  frame gives back 0.04 ms of it in the four traces with the player's settings, 0.24 without the first four frames of each
  (they follow a stall), and 0.34 to 0.46 over all world traces. A frame end that was only stamped late would be given back
  whole.
- **The card takes up part of the pair.** The composite of a frame ends on the card 20.1 ms after the frame's stamp on average
  (449 stamped composites, one frame in four): 15.9 ms after a frame over 38 ms, 24.1 after one under 25.

## The candidates

| Candidate | Verdict | Evidence |
|---|---|---|
| Our 16.667 ms clock | **no**, with Reflex off | The 69 title waits recorded in the world trace of 23/12 last 0.2 ms at most. A wait for a tick that passed ends at once, and the poll that starts a frame has time-out 0 (`frame.rs`). The phase of frame ends against the tick says nothing either way: the line's own variation wipes a phase |
| The title's own limiters | no | The exit-path one is off. It has a second, record-based one (spin until a frame's start plus its time) on its submit thread; its mode is only ever written 0, so it does not wait (read in its code, not seen running) |
| The present path | no | The pacer was off. The present deadline was on and held no present in the street window (its count of presents ready before the tick stands still from the window's first second to its last) |
| Frames in flight | **yes, the short half** | The table above: the next frame's work waits for the line while it is on the long one |
| Work that alternates | not seen in the run's trace, not excluded | Line work, 17-frame trend out, one frame apart: -0.04 in the trace of 23/12, -0.01 to -0.36 in the four traces with the player's settings (that one among them), -0.23 over all world traces. The interval itself: -0.35 on the run's street, -0.48 to -0.54 in the turning windows of four runs of 19/12 |

In the traces of 19/12 with Reflex boost, the title's "frame wait" spans sleep for some ms about once a frame. Those sleeps
do not stand on our tick (R over runs of 16 waits: 0.06 to 0.90 in ten world stretches of seven runs, against 1.00 wherever
the clock holds 60 a second), so they are not read as the clock's. The span also covers the Reflex sleep the same function
can make (inferred). They say nothing of Reflex off.

## The model

Title, line, card, the clock where `frame.rs` has it (at the title's flip wait, before its present) and the present deadline.
The line's time of each frame is the measured one (513 frames of four runs); title and card are a time with a spread; the
title stands at most N frames ahead of the card. Five values are fitted to seven measured figures: mean, p50, p95, share of
long-then-short, autocorrelation one frame apart, and mean and spread of the composite's end after the stamp. That the model
meets those is the fit, not a check. Ten fits stand within 1.5 of the best error (title 22 to 26 ms, card 30 to 30.5, two
frames). What was not fitted:

| | measured | model (ten fits) |
|---|---|---|
| composite's end after the stamp, after a long / a short frame | 15.9 / 24.1 | 14.9 to 19.6 / 20.5 to 25.4 |
| given back by the next frame of a ms of line time | 0.04 to 0.46 | **0.90 to 0.92** |

The second fails: the model lets title and card hide the line's time far more than they do. So it names no stage, and its
figures for the card's side are not used: they move with the card time fitted, which is above the card's measured busy time
(26.4 to 29.1; held at 29.1 the fit is worse, error 4.0 against 1.1).

What it says of clocks, with that limit:

- **16.667, 8.333, no clock, or "no sooner than 16.667 after the one before":** the same. No frame waits at this load.
- **33.333:** p50 33.3 to 33.4 in place of 29.6 to 30.2. p95 of the stamps 40.1 to 43.0 (from 1.6 ms under to 0.4 over the
  present clock, fit by fit): no sure gain.

Without the model, from the run's own frame ends at 30 a second (each interval taken as that frame's work, which errs high
for the line): ticks missed a minute with 0, 4, 8 and 16.7 ms of slack are 296, 129, 77, 19 with the camera turning and 338,
179, 104, 42 on the street.

**Even pacing of presents** (`scripts/lab/pacer-sim.py` on this run's frame ends): p95 between `Present` calls 41.9 to 37.8,
p50 29.9 to 29.7, 7.2 ms added on average and 15.9 at p95 (over half a frame there). On a 160 Hz screen 43.8 to 37.5. The
live pacer works from the card's ready time, not from these stamps: what it gains on the screen is not known. It stays an
option ([frame-pacer](findings-frame-pacer-2026-12-22.md)).

## Why nothing was built

No clock is predicted to gain 1 ms of p95 at the same p50. Holding presents to even them is built already (the pacer), and
what it gains on the screen is not shown. The long frame has more line work and more waiting: that is where p95 can be taken
down.

## What a run must show

The screen's intervals beside the stamps of the same run (PresentMon, `scripts/capture/presentmon-window.ps1`): p95 and the
share of frames over 38 ms followed by one under 25, both ways.

- The screen has fewer pairs and a lower p95 than the stamps: the card hides part of the pair. Judge p95 by the display.
- The screen matches the stamps: the player sees the pair. Then run the pacer (`PACER=1`) with PresentMon.
