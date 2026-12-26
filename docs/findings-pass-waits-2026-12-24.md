# Waits that order nothing between the card's passes (24 December 2026, claude/pass-waits)

**Verdict: no patch of the title.** No call site of the title is known to wait for nothing in every frame. All the compute
waits the census lets go are worth about 0.3 to 0.4 ms of card a frame together (turning: a ceiling of 0.32 from stamps;
street: -0.35 to -0.40 in the replay), and they are not a list of call sites: which ones are free is read in each frame's
descriptors. Naming the resource instead of waiting for everything is worth nothing on this card. The long
frames gain about nothing. Nothing built, no code changed. Records, scripts and the title's code only: no game run, no
replay.

**Corrected by the second reader (24/12):** the first form said the title's own call sites were worth about 0.1 ms at the
most. That number was the ten largest free program pairs, not the call sites, and the recording cannot tell the call sites
apart (below). It also summed the shorter neighbour of each wait as a ceiling for many waits together, which it is not.

## What a wait can become

- **A narrower wait is the same wait.** The probe of [cs-tail](findings-cs-tail-2026-12-22.md): a barrier that names the
  written buffer, one that names another buffer, an enhanced buffer barrier, a compute-to-compute scope and a split barrier
  cost the same as the global one, to the nanosecond. Scoped buffer barriers live (`VICTORY_BARRIER_PRECISE`, findings.md):
  nothing. So "name the resource and let unrelated passes run together" is not to be had: only a wait left out gives time.
- **Three passes side by side** needs commands moved between each other, not a call skipped: every wait of one chain holds
  the other. That was tried in the replay ([shape-compute](findings-shape-compute-2026-12-23.md)): at most -0.46 ms, picture
  not exact.

## The turning frame

Live stamps of the passes run, camera turning, rays and DLSS (`run-card`, card2-1116), the 28 frames inside its window. A
run is the work between two barrier calls. One wait taken out alone gives at most the shorter of its two runs. Waits taken
out together can give more than the sum of that (long, short, long: all but the longest), so the ceiling of a set is, for
each chain it joins, the sum less the longest run.

| waits taken out | ceiling, ms a frame |
|---|---:|
| between two different passes (dependent ones included) | 0.54 |
| compute, free every time in the street census | 0.40 |
| the same, without the one pair known to be false | **0.32** |
| and every pair the street frame does not have, but not those behind a pass of ours | 0.73 |
| every compute wait | 4.70 |
| between two runs of draws, needed or not (no census of them) | 0.43 |

The compute waits one at a time, by what the descriptor census of the recorded street frame says of the same two programs:

| the pair in the street census | waits a frame | shorter run, ms |
|---|---:|---:|
| dependent every time | 304 | 1.43 |
| free every time | 98 | 0.37 |
| sometimes free | 26 | 0.06 |
| behind a pass of ours (argument clamp, compare) | 49 | 0.16 |
| not in the street frame (rays, mostly) | 69 | 0.38 |

- **The largest "free" pair is false.** 0.07 of the 0.37 is an indirect-light copy and the integration that follows it: the
  integration runs no group in the street recording (no rays), so the census sees it touch nothing. With rays it runs.
  A list of waits taken from one recording would have dropped this one.
- A wait behind our argument clamp costs nothing to leave in (cs-tail).
- The street census itself: 155 (strict) to 169 of 571 compute waits free; all of them out measured -0.35 to -0.40 ms in
  the replay (shape-compute, more than the 0.28 to 0.32 the script's one-neighbour sum gives), and the schedules of that
  census still differ in 23 textures.
- Draws and dispatches do not overlap on the drawing queue, so a wait at their seam gives nothing (shape-compute,
  `cs-overlap-probe`). Waits between two runs of draws are in no census. The largest by far is one a frame between the tile
  draws of the lighting by material class (0.13 ms at most); whether it is needed was not read.
- **Long frames: about nothing.** Their extra time is the card standing for the processor side (+10.7 ms against +1.1 of
  work, [slow-card-frames](findings-slow-card-frames-2026-12-24.md)).

## The title's code

- The barrier with a pair of states and no resource is built by one routine for each of two list classes. Each routine has
  its own set of callers (a dozen and eleven functions in the export's text): batch ends of compute work, their twins on the
  other list class, generic helpers that move one resource or a list of them (some with no reference found in the image),
  and a few single passes. Only the batch ends were read. They wrap one dispatch a batch, make up to six calls round it in
  one open group (one wait a batch), and each call publishes a buffer of that batch (arguments, counters).
- **The recording cannot say which waits are these.** The layer records every title group that waits, whatever its kind
  (global, buffer or texture), as the same unordered access barrier with no resource named. The enhanced global barriers
  seen in the recording are the layer's own, beside some of them. So what the title's global calls are worth, site by site,
  is not measured; it is bounded only by the whole class above.
- Batches of one kind are dispatches of one program: dropping every wait between two dispatches of one program was measured
  at -0.10 and +0.03 ms, with a wrong picture (shape-compute, `samepso`).
- The other waits at pass boundaries come from the tracker's resource transitions. Leaving one out moves the transition's
  wait to "the next wait there happens to be" before the resource's next reader. That holds or not by the order of the whole
  frame, which changes with settings and weather (there is no frame graph: passes are hand-ordered job calls). A guard per
  call site would have to know the next reader. No fact of the kind was written.

## What already takes the same time

- **Two queues in the title's own order** put compute beside drawing: -0.86 to -1.31 ms of card in the replay
  ([title-order](findings-title-order-2026-12-24.md)). The live form (claude/order-live, uncommitted when this was written)
  is off, not compiled, and on paper costs the submitting thread more than the card gains.
  With compute beside drawing, a wait taken out of a compute chain shortens the frame only where that chain is the longer
  side (inferred).
- Waits cut at list seams and one-list joins are answered (tried.md) and are other waits.

## Not measured

- The free share of the programs that only the frame with rays runs. It needs that capture's graph: the `--dag` dump is on
  claude/shape-compute only; build that, then
  `victory replay <data folder>\rec\turn-card3-1120\capture-1 --dag > dag.txt`, the indirect group counts of that capture
  for `dag.py`, and `lab\pass-waits\census.py` on the two. Even all of it free leaves the class near 0.7 ms at most, and
  the class is a census of every frame's descriptors in the layer, not a fact of the title.
- No ceiling here was checked by a run: they are arithmetic on stamps.

Scripts: `lab\pass-waits` (`waits_w.py` the waits and pass seams, `census.py` the free waits, `turn3_w.py` the turning
frame one wait at a time, `joint_w.py` the ceilings of sets, `draws_w.py` the waits between draws).
