# Which card work makes a slow frame slow: none much; the card stands (24 December 2026)

Read from records of the day only: no game run, no replay, no build. The figures that split card work by frame and said
"31 to 34 ms at p95, 21.7 to 47.2 ms a frame in the stamped run" cut the card's time by a counter of the processor's.

## The fault in the reading [code, data]

The stamps file (`VICTORY_CARD_PASSES`, `replay/passes.rs`) writes beside each submission the count of frames the title had
begun when it was sent. The card runs behind the title, so one number often holds the work of two frames and the next one
next to none. In the run `card2-1116`, 10 of the 28 "frames" held two sun shadow masks, a pass of once a frame. The reader
also dropped the drained numbers (under 0.8 of the usual lists) and kept the doubled ones, so its mean was high too.

Cut on the card, from one DLSS evaluation to the next, the same file gives 28 frames with exactly one of each once-a-frame
pass. The reader (`lab\run-card\read_passes.py`, outside Git) cuts there now.

| card work a frame, `card2-1116` | by the frame number | cut at DLSS |
|---|---:|---:|
| least to most | 21.7 to 47.2 | **23.1 to 27.3** |
| mean | 30.05 | **25.54** |
| slowest quarter against middle half | +11.2 | **+1.16** |

The whole flight records say the same [data]: 35 openings of the day, 19,431 frames, every submission stamped
(`VICTORY_FLIGHT_CARD_EVERY=1`), cut at the end of a submission of lists of ours alone on the card (the present's;
ones closer than 4 ms count once). Such a submission also carries settled copies, so some frames are cut in two: 268 of the
19,431 have under 15 ms of work. Joined to the next one they give a median p95 of 28.5 and, in the table below, +1.6 of work
and +10.7 of standing.

| p95 of card work a frame, over the openings | least | median | most |
|---|---:|---:|---:|
| cut at the card's own frame | 25.9 | **28.3** | 32.7 |
| cut at the processor's presents (the same spans) | 32.7 | 35.0 | 39.3 |

Two other openings were left out, disturbed by other programs (2.7 frames a second; p95 of 59 ms).

## What the long frames are [data]

The longest 5 % of card frames (end of present to end of present) against the middle half, all 35 openings pooled:

| ms a frame | middle | long | grows |
|---|---:|---:|---:|
| period | 26.42 | 38.23 | +11.81 |
| card work | 25.95 | 27.07 | **+1.12** |
| card standing | 0.47 | 11.16 | **+10.69** |

95 % of the long frames have over 3 ms of standing. p95 of the period is 34.2; with every frame's card work capped at the
median it would be 33.0 (a ceiling for anything that evens the card's work, the title's passes included); with no standing
29.3. A span of the recorder starts at the send or at the end of the one before, so a wait on a queue fence inside it
counts as work: the standing is a floor.

The goal is measured between the title's presents, so the same was asked of those intervals. The longest 5 % of them are
15.5 ms longer than the middle half; the card stands 8.0 ms more inside them (the rest of the card's time in them is
work already queued, running on through a longer interval [inferred]). The mean work of the card frames around such an
interval (from three before the one that ends after its present to one after it) is 0.05 to 0.77 ms above the middle ones:
on the mean, a long interval has no card frame of much work behind it.

In four openings (`set1224-1519`, `1527`, `1806`, `1809`; 114 long frames) the gaps of a long frame come to 7.9 to 11.1 ms,
nearly all of it in front of the list of our sends. Held by (ms a long frame): the line's own job 3.7 to 4.7 (in it: its wide
pool 0.6 to 1.6, asking the write watch 0.65 to 0.84, gathering pieces and mips), the title not yet having submitted 1.5 to 4.6,
list threads not yet at the list 0.9 to 1.2, translating it 0.2 to 0.45. That is the processor's side, not a card pass.

## The card's work by pass [data: 28 stamped frames of one 15 s window]

The slowest quarter has 1.16 ms more than the middle half: the indirect light's probe atlases +0.68, depth and geometry
+0.36, sun cascade 3 +0.16, ray tracing's bottom-level builds +0.11. Ours: +0.09, copies +0.03.

- **Ours does not come in bursts.** Compares, clamps and the rest of ours: 1.08 to 1.58 ms a frame (median 1.25). Copies,
  the title's and ours: 1.15 to 1.72 (median 1.32). The structures' updates are 0.05. The card's clock read 2,700 MHz
  throughout (sampled once a second). So there is nothing of ours to spread or join on the card for the tail.
- **The title's passes vary**: probe atlases 1.35 to 3.35 ms, sun cascade 3 0 to 1.70, cascade 1 0 to 0.90, bottom-level builds
  0 to 0.67. The stamped frames come two or three in a row, so a rhythm of four frames cannot be ruled out from them.
- The probes: cells with no probe yet are traced all at once, outside the title's budget of 256 a frame
  ([light-pace](findings-light-pace-2026-12-24.md), from its notes, not read again here). The console runs the same code
  [inferred]; nothing seen that we spread differently. The open doubt on that page (more new cells than a probe's life allows) stands.

## Figures to correct

The live column of [three openings](findings-live-three-openings-2026-12-24.md), the live column of
[turn-proof](findings-turn-proof-2026-12-24.md), the 2.75 ms of the probe atlases quoted in other pages of the day and the
per-frame figures of [feed-card](findings-feed-card-2026-12-24.md) came from the reader as it was. Against the recorded street frame (20.32 ms; still,
no rays, no DLSS) the turning view is **25.54 ms of card a frame, +5.2, not +9.7**: DLSS 1.46, ray tracing 1.10, probe atlases
2.12 against 0.47, the rest small and both ways (clouds and sky -1.2). Geometry 5.68 (not 6.2), shadows of cascades 1 to 3 and
the mask 1.99 (not 2.7), our compares and clamps 1.21 (not 1.5), copies 1.35 (not 1.6).
Feed-card's holes, cut the same way (15 stamped frames with a stamped successor): 2.32 ms a frame between submissions and
1.09 within, median between 0.89.

The frame time the project reports (between the title's presents on the processor) is not changed by any of this.

## Not measured

- What a frame costs on the card without the stamps' own 2.3 ms cannot be split by pass; the flight records carry no passes.
- Whether the standing of a long frame would shorten the frame one for one if taken away (the loop with the title's fence).

Scripts and tables: `lab\slow-card-frames` (`reseg.py`, `compare.py`, `flightcard.py`, `decomp.py`, `longgaps.py`,
`presentidle.py`, `second.py`).
