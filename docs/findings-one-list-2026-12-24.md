# Fewer host lists (24 December 2026, claude/one-list; stamps of earlier live and replay runs, no game run)

Question: the card stands at each of some 270 list boundaries a frame (1.08 ms live, findings-live-gap, some 4 us each).
Make fewer host lists.

**Verdict: nothing built in the layer. In the street replay, every list of a submission played as one gives 0.24 ms a
title frame (measured on the card), under the 0.5 asked for.** The turning frame with rays and the live price of a
boundary are not measured.

## The live holes are inflated by the stamps themselves

Every live instrument of the layer records `ResolveQueryData` into the list **after** its closing stamp: the command
stamps of the passes run (`replay/passes.rs`, `list_close`), the per-list stamps (`host/card_time.rs`, `stamp_end`) and
the timing modes (`host/lists.rs`). So each live hole between two lists holds the first list's resolve as well as the
boundary. A replay's own stamps are resolved once, in a list at the end, and its holes do not hold one.

- **So 1.21 ms, 4.4 us a boundary (below) and the 1.08 ms of 22/12 are ceilings, not the price of a boundary.** (Which
  of the three instruments fed the table of 22/12 is inferred; all three resolve the same way.)
- What points the same way, weakly: the live hole is longer after a list with very many stamps. Median of the holes
  inside a submission by the stamps of the list before: 3.1 us at 1 or 2, 4.1 at 3 to 32, 3.1 at 33 to 64, 5.1 at 65 to
  128, 12.3 above (the replay's: 2 us or less in every group). Larger lists may also have dearer boundaries, so this is
  not a measure of the resolve.
- **The resolve's share of the 4.4 us is not measured.** Live it would take stamps resolved by a list of their own after
  the submission's lists. Not built: the hook would need lists and allocators of its own, and only a game run would use
  it.
- A replay with the live hook on (`VICTORY_CARD_PASSES`; a diagnostics build has it) against the same replay without it
  would say what the resolve adds, in the replay: **queued for the card, its turn did not come.**

## Which boundaries they are (live stamps of the passes run of 24/12, camera turning, rays and DLSS)

101 frames with every list stamped, mean of a frame: 332 host lists, 216 of them with no draw and no dispatch (133 only
barriers, 81 copies and barriers). Holes under 20 us between neighbours of one submission: 1.21 ms, 277 boundaries.
By what stands on the two sides (W: draws or dispatches; b: barriers only; c: copies):

| pair | ms a frame | boundaries | | pair | ms a frame | boundaries |
|---|---|---|---|---|---|---|
| W then b | 0.32 | 60 | | b then b | 0.10 | 32 |
| c then W | 0.24 | 52 | | c then c | 0.09 | 20 |
| b then W | 0.18 | 43 | | **W then W** | **0.05** | **8** |
| b then c | 0.18 | 48 | | the other two | 0.06 | 14 |

Between submissions, apart from those: 0.41 ms in 44 short holes, of them W then W 0.12 ms in 11.

- **Two title lists with work are seldom neighbours.** With the frame's lists as they are now, joining work list to work
  list is worth at most 0.05 ms inside a submission, and 0.12 more only if two `ExecuteCommandLists` calls became one.
  Both figures count only while our preludes and card fill lists stand between the title's lists: fold those away and
  more work lists become neighbours. Not built for that reason (translating neighbouring title lists into one host list
  is the hard part: the order is known only at the submission, and six threads translate).
- A list with work has in front of it, typically, a prelude of ours and the list of its card fills. The card fills' list
  is recorded by the list thread while the title records and cannot move into another list, so two boundaries a work
  list stay whatever else is joined.

## The replay

The stamps of an earlier replay of the street frame of 19/12 (`r1219b`, 685 lists in two title frames), a title frame:

| boundaries | count (two frames) | ms a title frame |
|---|---|---|
| inside a submission | 600 | **0.24** (0.8 us each) |
| between submissions | 84 | 0.46 (0.25 in the 73 under 20 us) |
| all | 684 | 0.70 (0.49 under 20 us) |

Joining lists inside a submission takes none of the second row. The 0.24 is under the 0.5 asked for, by holes alone.

### The join arm on the card (`VICTORY_REPLAY_JOIN`, docs/replay.md)

The same recorded frame, unchanged and joined turn by turn in one process, 11 pairs of loops after the first; a loop is
two title frames; the picture of the joined arm is the same bytes as the unchanged one.

| arm | host lists from 685 | joined minus unchanged, ms a title frame: median | range |
|---|---|---|---|
| `all` (every list of a submission into one) | 85 | **-0.24** | -0.57 to -0.07 (all 11 pairs faster) |
| `into` (each list that binds a pipeline with those before it) | 224 | -0.31 | -1.29 to +0.51 (noisy) |

- `all` is the bound for any join inside a submission, and it equals what the holes hold (0.24): no sign that work runs
  over a removed boundary for more than that. `into` joins less than `all`; its larger median is within its own spread.
- Under the 0.5 asked for, so no join is built in the layer.

Not run (the card's line did not reach them): the live hook against the replay's own stamps, and `all` on the turning
frame with rays (`turn-card3-1120`, timing only). Both in one turn:
`python -B -I D:/VIctory-data/rea/rt-native/tools/card-line.py one-list "C:/Program Files/Git/bin/bash.exe" D:/VIctory-data/lab/one-list/turn2.sh`.
Holes near 4 us with the hook, against 0.8, would put most of the live difference on the resolve.

## What was tried in the layer and left out

One join is small and needs nothing of the title: the prelude's state moves recorded at the end of the list of the card
fills of the same title list. Written, clippy clean, **never run**, and left out: at most 48 boundaries a frame, so at
most 0.18 ms by the live stamps (inflated, above) and 0.03 by the replay's, under the noise; it moves those lists' close
to the submission and holds their allocators until then (memory not measured). The patch is outside Git
(`D:\VIctory-data\lab\one-list\layer-one-list.patch`).
