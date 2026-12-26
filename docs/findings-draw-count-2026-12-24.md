# Why one run draws 5,300 and another 6,900 (claude/draw-count, 24 December 2026)

The street drew 6,500 to 7,700 a frame in release runs and 5,100 to 5,750 in diagnostics runs. On the save of 19/12 **it is another view,
not another build**: the release captures turn the camera; the diagnostics runs, the one that recorded the replay's frame included, stood
still and looked one way. **0 ms of waste found in the difference between the two counts.** Waste that is the same at every heading (what
occlusion queries would leave out) is not measured. Read from the logs of 19/12 and 23/12 and from our code; no game run, no build,
nothing changed in the layer. `D:\VIctory-data\lab\draw-count\views.py` (outside Git) computes the run medians, the opening view and the
swing of a run.

## What shows it (seen; Series X runs)

| | draws a frame |
|---|---|
| Same executable, camera still / turning (only the set of replaced programs differs) | 5,482 / 7,115 |
| Another executable, still / turning (censuses, Reflex and the DLSS path differ too) | 5,182 / 6,576 |
| All runs since 19/12, median of each run's median: still (13 runs) / turning (226) | 5,398 / 6,807 |
| One-second windows of a still run (2 runs): spread (standard deviation) | 113 and 125 |
| The same while the camera turns (`am-2`, `aq-1`, `sg-w-rtonly`) | swings between some 5,300 and 8,400 |

- **The swing is the camera.** The capture turns the camera once in 2.14 s. A sine of that period fitted to the one-second draw counts
  (`host meter begin` lines) explains 0.76 to 0.98 of their movement in 19 runs of 19/12, with an amplitude of 1,400 to 1,900 (median
  1,700) around some 6,900. The period came out 2.137 to 2.154 in 18 of them (1.94 in one).
- **The still view is at the light end:** mean less amplitude is some 5,200; the still runs draw 5,090 to 5,550.

## The opening view (seen)

For some 8 s after the world appears a third view stands, then one black second, then the views above. It draws some 8,600 a frame: the
median of 203 turning runs is 8,587 (quartiles 8,452 and 8,668); three still runs have the black second too. **Compare, time and record only after the
black second.** The run of 23/12, from a newer save, had no black second and drew 6,616 to 7,411 before the camera trigger.

## The other explanations

| Explanation | The number | Verdict |
|---|---|---|
| The two count differently | both lines read the same counter (`draw::drawn`: draws, mesh dispatches and executions recorded, whether or not the card's culling empties them) | no |
| Our layer records lists twice | 0 to 6 of the 106 to 419 recordings a frame are translated anew: a median of 0.3 %, 2.5 % in the worst 5 s window | no |
| A faster processor side, or a shorter frame, makes the title draw more | still runs at 29 to 44 ms a frame draw 5,090 to 5,550 | not the 30 % |
| A diagnostics build | a still run of a build without diagnostics draws 5,482 | no |
| Hour, crowd, streaming | within one still run the windows go from 4,839 to 5,481, or from 5,275 to 5,882 | some 12 %, not the 30 % |
| Something answered late makes it draw more while turning | the files cannot say: a part that is the same at every heading is not excluded (below) | open |

## What the view costs: not measured

Inside the turning runs of 19/12 the whole frame follows the heading: 0.82 ms for 1,000 draws more (median of 153 runs, 4,323 windows;
quartiles 0.53 and 1.12; correlation 0.39), and 2.0 ms each way with the turn (332 stretches of six turns; 0.5 at periods that are not
the turn). The card's share of that is not measured. Between runs it does not hold: the only pair on one executable turns at 7,115 draws
and 30.7 ms a frame (29.4 less the card's idle time) and stands at 5,482 and 31.1 (30.7), the other sign, with another set of replaced
programs. So nothing is taken off the "4 ms of live card with no name" of [live-set](findings-live-set-2026-12-23.md). The heaviest
headings of the 19/12 save draw some 8,600: a p95 target has to be met there, not on the recorded view.

## The run of 23/12 very likely did not turn

The camera was triggered and the game window was in front, but after the trigger its 13 one-second windows swing by 127 draws at 2.14 s
(the sine explains 0.11). The 182 turning runs that can be judged have a median of 1,644 and a fifth percentile of 1,261; this one is the
lowest of them. So its p50 29.7, p95 39.7 and card 29.1 ms are not figures of a turning view (inferred: or the place draws the same every
way). Its 26.3 and 26.4 ms "standing" were read in the first seconds of the world, at 6,600 to 7,300 draws: 29.1 against them is not
turning against standing. Its frame times do not swing either (0.34 ms at 2.14 s, 0.38 and 0.87 at 1.61 and 2.9 s), but that alone proves
nothing: some turning runs of 19/12 (`az-11`, `az-13`) swing by 1,600 draws with under 0.5 ms in the frame times.

Two things set it apart from the runs that turned. Neither is shown to be the cause:

- **Its log shows no game pad.** It is the one camera run of 285 without the line of a Sony pad. With no pad at all the turn goes to our
  stand-in pad alone, which does publish it (`gameinput.rs`, `State::poll`, read); whether the title turns by that pad is in no log.
- **It started from a save written on 20/12,** after every run of 19/12. Its opening is another, and the title may hold the camera there.
  The next prepared run copies the same save.

## What the next opening must show

1. **That the camera turned**, from its log, after the run: `python -B -I D:\VIctory-data\lab\draw-count\views.py <capture folder>`. A
   swing of 1,000 draws or more is a turn, under 500 is none; without a turn its frame times are not those of a turning view. Nothing is
   added inside the measured window: a screenshot there stalls the present for a second or more. The script's own picture comes after.
2. **With the game pad connected,** as in the runs that turned. A turn then points at the pad, none points at the save.
3. **Whether turning itself adds draws** needs what no log has: the draws of each frame and the angle of its view, so that a turning
   frame at the starting heading stands beside a still one. One line in `frames.rs` beside `frame times, ms`; not built.
4. **How many occlusion queries the title asks a frame,** in an opening whose build takes a code change: the sum of `count` over the
   resolves of kinds 0 and 1 in `list.rs`, `resolve_queries`, printed beside `draws/frame`; not built. What the title would leave out at
   an "unseen" is a second question, answered in its code by the readers of the results, not by the count.

## Not measured

- **The title's occlusion queries.** It asks them for effect probes and gameplay checks only
  ([findings-occlusion](findings-occlusion-2026-12-24.md)). We answer every one "visible" (`list.rs`, `resolve_queries`). That is the
  same still or turning, so it is not this difference; how many it asks a frame is not counted.
- The card's time of a heavy heading against the light one: no timed run turns the camera in a form that can be compared.
