# Why the card takes longer live than in the recorded frame (22 December 2026)

RTX 4070 SUPER, Ryzen 9800X3D, Series X, 1440p, DLSS Performance, no frame generation. No game run was made: the live
numbers are from the logs of 19/12 (`lite-a-1219-1652`: ray tracing off, timed by command and by list; `hairrt-on-1219-1820`:
host ray tracing, the same), the recorded numbers from three replays of the frame of 19/12 (`r1219b`).

"Card time" here is the union of the host lists' spans, per title frame. The idle time between lists is not in it.

**Window rule, for every figure below taken from a game log:** the mean over all the full windows in the world, those after
the last window with under 200 host lists a frame (the load and the cut into the world): seven 5 s windows of `lite-a`
(card means run from 27.7 to 28.4 ms) and four of `hairrt-on` (26.8 to 27.4), and the flight lines of the same stretch.

## The recorded frame, then and now

| replay of the same frame | ms with the gaps between lists | without |
|---|---|---|
| as the build of the live runs made it (the recording's own programs, alias copies through a buffer) | 26.27 (26.62 by the loop) | 25.50 |
| with today's translations | 22.40 (22.28) | 21.38 |
| and alias copies straight (today's build) | 21.36 (21.42) | 20.64 |

The pictures are the same bytes. "Today's build" is the one before the merge of `claude/batch-1222`: the barrier joining that
came with it (`VICTORY_JOIN_BARRIERS`, at most -0.27 ms, findings-our-card) is not in 20.64.

Things that were ours and are gone make 4.86 ms of it: 4.12 in two programs (the hair shadow mask without its early exit and
a decal classification program in the paired form; each alone was 2.9 to 3.3 and 1.3 in findings-lab, which adds to a little
more than the two together) and 0.74 in alias copies through a buffer. The two programs are in the player's build of 21/12;
the alias copies are not yet (merged here, not in that executable).

## Live against recorded, ray tracing off

| ms a title frame | |
|---|---|
| recorded frame, today's build | 20.64 |
| the two programs as the live runs had them | +4.12 |
| alias copies through a buffer | +0.74 |
| DLSS, which a replay does not run | +1.47 |
| not attributed | +1.04 |
| **card time live, `lite-a`** | **28.01** |
| idle between lists | +2.82 |
| live frame | 30.83 |

The flight recorder's frame time over the same stretch is 30.83 ms. **About 1 ms stays open.** Live, the named commands less
DLSS are 24.4, 1.1 under the replay of then (25.50), and 2.1 ms stand outside any named command (preludes 0.8, list heads
and the like 1.3) that a replay stamps as commands; 2.1 less 1.1 is the open part. The programs also differ up and down by
the view (the live camera turns, the recording is one view). Only a live run of today's build with command stamps and a
frame recorded in that run can split it.

With host ray tracing (`hairrt-on`, hair mask fixed, decal and alias still the old ones) the card time was 27.0. Against
`lite-a` less the hair mask (28.0 - 3.1 = 24.9) that is **+2.1 ms for ray tracing**, two different runs, so good to about
1 ms. How it divides between the programs that walk structures, the other passes that come with rays and the builds is not
in these logs: they list only the forty longest commands of a window.

So today's build at that place should take about 20.6 + 1.5 + 2.1 + 1.0 = **25 ms of card with rays**, and the frame is that
plus the idle time. The release runs of the evening (p50 27.3 and 28.3 ms, rays on, without the straight alias copies) would
have about 26 of card and so 1.3 to 2.3 of idle. The timed run had 3.7, but it is another build profile and a p50 is not a
mean, so those runs neither confirm nor refute the prediction.

(Corrected on 24/12: those release runs turn the camera and draw 6,500 to 7,000 a frame; the recorded frame and the timed runs above stand still at
5,200 to 5,400. The comparison of the timed runs with the replay holds; this last one compares two views ([draw-count](findings-draw-count-2026-12-24.md)).)

## What it is not

- **The title's compute lists** (4.8 ms a frame without rays, 3.3 with, by the flight line) do not run beside the drawing
  queue: `VICTORY_ASYNC_COMPUTE` is off, they are part of the one queue's time, nothing overlaps and nothing is slowed. The
  trial beside it was a loss (rt60 findings).
- **Clock and power:** 2,700 MHz live and in the replay; nothing throttles (114 W live, 75 W replay).
- **Card memory:** 8.0 GB of a budget of 11.2 in these short runs. A long session goes over (session-growth findings).
- **Presents:** 0.07 ms.
- **Our compares, hashes and copies:** compare passes 0.3 ms live without rays and 0.5 with them, hash passes 0.05, the
  list of our sends 0.15. The replay has 0.4 of compares and hashes, so they are not larger live in a way that matters.
- **More submissions or lists:** 12.7 sends (14.7 with rays) and 215 lists plus 70 preludes a frame live; the replay has at
  least as many boundaries (342 lists a title frame).

## The idle time

| ms a title frame, by the length of the gap | `lite-a` | `hairrt-on` |
|---|---|---|
| under 20 us (some 270 list boundaries) | 1.08 | 1.08 |
| 20 us to 1 ms | 0.87 | 1.22 |
| over 1 ms (one in two to five frames) | 0.88 | 1.36 |
| all | 2.82 | 3.66 |

(Corrected on 24/12: the live holes are ceilings. Each live stamp path records `ResolveQueryData` in the list after its
closing stamp, so the hole to the next list holds that resolve as well as the boundary; the replay resolves once, at the
end. How much of the first row is the resolve is not measured ([one-list](findings-one-list-2026-12-24.md)).)

The first window of `lite-a` after the load has 2.2 ms of gaps over 1 ms; the other six give 2.6 in all. The first row is in
the replay too (0.7). The rest is the card waiting for the processor side: of the 1.2 ms the flight line counts idle between
sends (it does not see gaps inside one), nearly all is "sent by another path". Nothing of it can be shown or cut without the
title.

## The flight line's "card" figure is not card time

It says `card 34.3 ms/frame` in `hairrt-on`, where the lists' union is 27.0 (rays off: 32.4 against 28.0). Its "our sends"
kind starts at the end of the send before, so 5.1 of its 5.2 ms are waits (2.8 of 3.0 rays off). Its title and compute
kinds are spans of whole sends, the gaps between their lists included: with the present they add to 29.1 (29.5 rays off),
still 2.1 (1.5) over the union. Read them as upper bounds of the work, and of "our sends" only the part "in the list of our
sends".

## Left to cut

Nothing on the card was found that a replay can prove and that is not already done. Of what is ours: the straight alias
copies (-0.74 here) wait for the player's next executable; argument clamps are 0.4 ms of the recorded frame and protect
the card from unbounded arguments; DLSS is the picture.

## Changed here

Release captures dropped the flight line (`VICTORY_LOG=warn`), so the newest runs could not say card or idle at all.
`capture.sh` now asks for `victory_gpu::flight=info` (one line a second, stamps that every build takes already) and
`report.py` writes the window's means under "The card by the flight recorder". Checked on the log of `hairrt-on`, not in a
new run.
