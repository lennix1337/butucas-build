# Is there a second way to draw, or a depth pass to drop? (claude/geometry-path, 24/12)

Code, the recorded street frame's command listing and existing stamps only: no build, no replay, no game. Marks: [code] read in
the title's code with the decompiler, [data] counted in a listing or a stamps file, [inferred]. A second reader checked it the
same day and corrected the depth pass's price, what clearing its bits does, and the verdict on a depth pass of ours.

**Answer: no patch of the title.** No switch of the title that was found changes how the main view's geometry is drawn at an
equal picture. The most a patch could take is the draws of the depth pass before the geometry buffer, 0.06 ms of card in the
replay and 0.08 live, and the occlusion culling would pay for it.

## The "visibility" way

- It is not a second renderer: there is no target of triangle or instance names that is shaded later. It is instance culling on
  the card, one draw item at a time: in its first step an item becomes one compute dispatch of (instances + 63) / 64 groups,
  which writes the indirect arguments; in its second the item is drawn by an indirect execution with them. An item with no
  instance data is left out of both steps. [code]
- It is chosen per draw list, not by console model or a setting: the scene phase adds lists of this form for the buckets that
  have something in them. In the lists the title records from the processor, the second step's opening is behind a flag that
  the renderer's start sets for good, so it never opens there. [code]
- **Its first step is opened nowhere in the recorded frame:** its opening records a reset dispatch of 256 groups, and the 14
  such dispatches of the listing are all the ocean transform; no dispatch has its root constants either. [code] [data] There
  is no switch to turn on: it takes items with instance data in the buckets those lists draw. A view with such items would
  open it, and it is then the title's own culling on the card.
- The technique names with "visibility" in them are entries of the list the title looks material techniques up in; no program
  of the recorded frame's draws has one. [code] [data]

## The depth pass before the geometry buffer

One title frame of `r1219b\capture-1`, the main view (`rea/geometry-path/main_view.py`, outside Git):

| | draws | of them empty | mesh groups | card, replay |
|---|---:|---:|---:|---:|
| depth only, the draws alone | 247 | 23 | 3,905 | 0.061 ms |
| geometry buffer (10 lists) | 2,433 | 720 | 18,832 | 5.88 ms |

The list that holds the depth pass is 0.156 ms: 0.072 of culling dispatches before the draws, the draws, and 0.023 of depth
pyramid after them. The second title frame reads 247 / 24 / 4,022 draws and groups, 0.063 ms of draws in a list of 0.155.
Live, turning (card2-1116, 156 lists), the draws are 0.081 ms (median; 0.056 to 0.165; 387 indirect executions) and the card
is at the pyramid 0.17 ms after the list starts (`draws_alone.py`, beside the other reader). [data]

- It draws three bucket groups only, with mesh programs and no pixel program, then builds the depth pyramid, in the form that
  also takes the processor's own occlusion picture, before the geometry buffer is drawn; a second pyramid is built after it for
  what reads it later. [code] [data] So the culls of the geometry buffer have this frame's first draws to test against. [inferred
  from that order; the culls' bindings were not read]
- So this is not the two-phase form (last frame's visible set, then a second test of the rest): it is an occluder pass of
  this frame, a usual way on PC too. 720 of the geometry buffer's 2,433 draws come out with no group (30 %). [data] No input of
  the culling was seen to be missing: the pyramid program keeps the console's multiply, and the processor's occlusion picture
  is filled in the recorded turning frame (read by claude/occlusion the same day, not read again here).
- What decides: one byte of the scene phase, set on every frame by the phase's own update; three of its bits are the three
  groups, two more the pyramid. **Clearing the three group bits skips the pyramid too**: the step returns at its first test,
  before it builds anything (unless a second flag of the renderer is up, whose meaning was not read). [code] The culls of the geometry buffer would then test against what the last frame left in the
  pyramid, not moved to this frame's camera. [inferred] That risks a picture fault while turning, for 0.08 ms. Not built.
- The draws come again in the geometry buffer, with their full programs: two of the three groups are drawn by other steps of
  the same phase [code]; the third was not traced. That is the normal price of the pass.
- On the processor the 247 draws are a few thread ms at most. [inferred, not timed] The card is the wall in this view, so
  trading them for culled geometry would cost more than it gives.

## A depth pass of ours over every draw: not built, its ceiling not measured

The title has no switch that does it, so it would be ours: a position-only program for each mesh program, the geometry
buffer's 2,433 draws recorded twice, and alpha-clipped things testing their alpha twice.

- The three heaviest geometry buffer lists (4.5 of the 5.88 ms) take the same time with no pixel (the lab's reading of 22/12,
  `D:\VIctory-data\lab\pass\README.md`, replay): a depth pass saves them nothing and costs them their positions again.
- The other seven lists hold 1.35 ms, geometry included. Only their overdraw can come back.
- Positions alone over all the draws are about 0.3 ms (the 0.061 ms above scaled by groups [inferred]).
- So the card's ceiling is under 1.05 ms by these figures, and the real one is the overdraw share of it, which is not known.
  Measure before anything: the replay with no pixel, list by list, gives the pixel part of the seven (`clip`, with the
  executions' arguments known; Git Bash, the card free):

```
VICTORY_REPLAY_X=aliascast+clip VICTORY_REPLAY_DIRECT=D:/VIctory-data/lab/pass/argsf.txt \
VICTORY_REPLAY_STAMPS=D:/VIctory-data/rea/geometry-path/clip.stamps D:/VIctory-data/lab/pass/base.exe replay \
D:/VIctory-data/rec/r1219b/capture-1 --loops 40 --awake --timing detailed --buffers vram --only-buffers name=submission \
--shaders D:/VIctory-data/lab/pass/sets/player
```

  then the same with `aliascast` alone into `base.stamps`, and `python -B D:/VIctory-data/rea/geometry-path/main_view.py`
  on each. Lists 171 and 181 to 200 together under 0.6 ms of difference end the question.

## Two other things that are not levers

- **Variable rate shading.** The title has a rate image path, but the byte that turns it on starts at zero and its only direct
  writer writes zero [code]. A second path, a fixed rate per draw group, hangs on a saved setting that is off by default
  (claude/shading-rate's reading, the same day). So nothing is shaded coarser, and our layer ignoring the rate call changes
  nothing today.
- **Occlusion queries.** The recorded frame asks none (its 29 queries are all timestamps), so our answering "visible" costs
  it nothing. [data] Where the title does ask them: claude/occlusion.

The geometry buffer's 720 empty indirect draws are not a lever either: the stamps' intervals before them add to 0.03 ms of
the replay (`empty_draws.py`; 1,347 indirect draws with groups add to 5.08). [data] Groups that draw nothing and primitives
that reach no pixel were measured before (claude/empty-groups, 23/12): rejected.

## Not measured

- What the depth pass saves in culled geometry (no patch asks for it).
- The list threads' time for the depth pass.
- The overdraw of the seven light geometry buffer lists (the command above).
- A moving or an indoor view: every count above is from the standing street frame, except the live times.
