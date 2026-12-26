# Steady frame pacing (22/12, branch claude/frame-pacer)

The player's option `VICTORY_FRAME_PACER` (F1 "SMOOTH FRAMES (ADDS DELAY)", launcher "Frame pacing"), off by default.
A finished frame that came early is held until the beat. It trades input delay for evenness; it does not make any
frame faster and it moves no figure the layer measures. How it works: [render/09](render/09-present-indirect-rt.md)
5.1.1. Why tried.md's paper rejection of 3/12 was wrong: it looked only at the short frame after a long one; the frames
before a long one can be held as well.

**Not run in the title.** Verified: the controller's unit tests, the offline simulation, build and clippy. The present
path (a swap chain on a queue of its own, the composite into a picture, the copy and `Present` on the pacer's thread)
is compiled only.

## Simulated on recorded sessions

`python -B -I scripts/lab/pacer-sim.py <captures> [name ...] [--refresh HZ ...] [--sweep]` (the same rules as
`pacer.rs`; over the 255 sessions, 791,892 frames, the two agree to within 7 ns). Frames of the world (1000 draws a frame or more), milliseconds, from the "frame ends, qpc" lines.

**Between `Present` calls** (what the controller sets; not what a screen shows):

| session | p50 ready → paced | p95 | p99 | median step, frame to frame | over 50 ms | added delay mean / p95 / p99 / max |
|---|---|---|---|---|---|---|
| fin-new1-1219-2103 | 28.0 → 28.3 | 41.5 → 36.9 | 59.5 → 52.0 | 6.0 → 0.9 | 54 → 30 | 6.9 / 15.2 / 17.2 / 29.0 |
| fin-new2-1219-2107 | 27.0 → 27.2 | 39.4 → 34.9 | 59.8 → 54.0 | 4.9 → 0.8 | 45 → 31 | 6.0 / 15.0 / 16.7 / 24.9 |
| rx-off2-1219-2033 | 27.8 → 28.0 | 40.6 → 35.0 | 57.6 → 51.0 | 5.4 → 0.8 | 46 → 27 | 6.7 / 14.7 / 16.6 / 25.4 |
| all 255 sessions with frame ends, pooled | 30.8 → 31.0 | 51.5 → 46.5 | 74.1 → 69.9 | 5.2 → 0.8 | 14,613 → 9,661 | 7.0 / 16.9 / 19.7 / 33.2 |

The mean frame time is the same ready and paced (28.8, 27.9, 28.4, 34.4 ms). On the three newest, 4 to 6 % of frames
are held over 15 ms (12.6 % over all sessions, which are slower); no hold is longer than half a beat.

**On a screen of fixed refresh** (a model, not measured: each present at the first tick at or after it, one overtaken
before that tick never seen). The delay here is ready to screen, the refresh's own wait included, so the pacer's share
is paced less ready.

| rate, sessions | p50 ready → paced | p95 | p99 | median step | over 50 ms | ready to screen mean / p95 |
|---|---|---|---|---|---|---|
| 159 Hz (this PC's mode), three newest | 25.2 → 25.2 | 44.0 → 37.7 | 56.6 → 50.3 | 6.3 → 6.3 | 177 → 114 | 3.1 / 5.9 → 9.6 / 19.0 |
| 159 Hz, all 255 | 31.4 → 31.4 | 50.3 → 44.0 | 75.5 → 69.2 | 6.3 → 6.3 | 18,395 → 12,260 | 3.1 / 6.0 → 10.2 / 20.7 |
| 144 Hz, three newest | 27.8 → 27.8 | 41.7 → 34.7 | 62.5 → 48.6 | 6.9 → 6.9 | 119 → 73 | 3.5 / 6.6 → 10.0 / 19.4 |
| 120 Hz, three newest | 25.0 → 25.0 | 41.7 → 33.3 | 58.3 → 50.0 | 8.3 → 8.3 | 110 → 65 | 4.2 / 7.9 → 10.6 / 20.5 |
| 75 Hz, three newest | 26.7 → 26.7 | 40.0 → 40.0 | 53.3 → 53.3 | 13.3 → 0.0 | 216 → 123 | 6.6 / 12.6 → 13.1 / 24.4 |
| 60 Hz, three newest | 33.3 → 33.3 | 50.0 → 33.3 | 66.7 → 50.0 | 16.7 → 16.7 | 82 → 51 | 8.0 / 15.8 → 14.5 / 27.0 |
| 60 Hz, all 255 | 33.3 → 33.3 | 50.0 → 50.0 | 83.3 → 66.7 | 0.0 → 0.0 | 8,729 → 6,356 | 8.2 / 15.8 → 15.3 / 28.6 |

So on a screen the gain is in the long gaps (p95 at most rates, p99, the count over 50 ms), and the change from one
frame to the next is mostly the refresh's own step, which the pacer does not remove. The controller does not aim at the
display's ticks.

## The controller chosen

Beat = mean of the last 12 ready intervals; release = last release + beat - 0.1 x (last wait - 4 ms), never before
ready, held at most half a beat, never leaving more than 48 ms between two pictures, released at once when the next
frame is ready. Intervals of 2.5 means or more are not learnt, but three in a row are the new pace and the beat is
learnt anew (before, 45 ms frames after 16.7 ms ones were never learnt and nothing was held again); one of 100 ms or
more forgets the beat (nothing is held until four new ones). Nothing is held while the mean is within 5 % of a cap: the title's own interval, or the
display's refresh where that is longer (the sessions above ran capped at 60, and the script takes one cap, `--clock`).

Least added delay for a given steadiness, on the three sessions pooled (sweep over history, gain, wanted wait and the
hold's limit):

| added mean at most | p95 | median step | added p95 | history, gain, wanted ms, hold of a beat |
|---|---|---|---|---|
| 4 ms | 36.9 | 1.3 | 11.6 | 8, 0.2, 0, 0.4 |
| 5 ms | 36.2 | 1.0 | 12.1 | 12, 0.1, 0, 0.4 |
| 6 ms | 35.5 | 0.9 | 12.3 | 12, 0.1, 6, 0.4 |
| 7 ms | 35.2 | 0.8 | 15.1 | 12, 0.1, 6, 0.5 |
| 8 ms | 34.8 | 1.0 | 15.3 | 16, 0.2, 8, 0.5 |
| 10 ms | 34.8 | 0.5 | 19.5 | 16, 0.05, 8, 0.65 |

The values taken (12, 0.1, 4, 0.5) sit between the 6 and 7 ms rows: past about 7 ms each further millisecond of delay
buys 0.1 ms of p95 or less. Also tried and no better: median, trimmed mean and 60th percentile as the beat; a
different gain above and below the wanted wait. A controller without the hold's limit waits about twice as long (13.6
ms mean) for 0.8 ms less p95.

## What the figures take for granted, and what they leave out

- A hold changes no ready time. The layer holds on a thread and a queue of its own for this; whether the card's
  scheduler lets the pacer queue's one copy in while the host's queue is busy is not known (inferred: at the next list
  boundary; the host's lists are 1 to 2 ms).
- The ready time used is when the presenting thread handed the frame over (the processor's side). Live it is the
  composite's fence, which comes later by what the card still has queued, and jitters by it.
- Variable refresh is not used. Microsoft's page "Variable refresh rate displays" requires the tearing flag on both the
  swap chain and `Present`; ours has neither, so the display is taken as fixed (the second table). Whether a driver
  setting varies the refresh all the same is not measured: PresentMon's MsBetweenDisplayChange settles it. Asking for
  tearing needs to know the display runs variable refresh now, or it tears; not built.
- The compositor is not modelled.
- Added delay is display delay: the picture shows that much later than it could have.

## Where it stands down, and what measures see

- Frame generation (DLSS-G, XeSS-FG): their SDKs pace both kinds of frame inside their own `Present`; a second pacer in
  front would only add delay. Frame generation that is loaded ready but off (`VICTORY_FRAMEGEN_X=0`, what `victory
  play` does) is not loaded with the pacer, so picking a factor in F1 applies at the next start.
- Reflex: it exists to cut the delay the pacer adds. V-Sync: the display paces.
- At a cap (menus at 60, or a display slower than the frames): the clock or the display paces; the flip tick of `VICTORY_PRESENT_DEADLINE` still applies.
- The frame times, perf-drop lines, captures and `report.py` judge the frames as they are ready (taken where the frame
  is composed). `capture.sh` and the launcher's measurement set `VICTORY_FRAME_PACER_OFF=1`, because PresentMon sees
  only presents (`PACER=1 capture.sh` runs with it on on purpose). The pacer's own line gives both, side by side.

## Cost

One more full-screen copy on the card a frame (14.7 MB at 1440p, inside the card's memory) and three pictures of VRAM
(44 MB at 1440p). On the processor: a thread that sleeps, plus up to 0.6 ms of spin at the end of a hold.

## To check in the first run with it on

1. The `frame pacer, 5 s:` line: presented p95 and step against ready; "cut by the next frame" should be rare.
2. PresentMon with `PACER=1`: MsBetweenPresents should follow the presented figures, MsBetweenDisplayChange the second
   table; a flip that waits for the host queue's lists would show as worse than it.
3. The picture, the F1 menu and the F3 panel, a window resize and Alt+Tab (the chain is flushed and resized).
