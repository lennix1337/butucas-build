# The two card cuts in the game: six runs of one executable, and the wall behind the card (24 December 2026)

The geometry's work by compute (`VICTORY_MESH_COMPUTE`, 14 programs) and the multiply's guard out where proven (`VICTORY_LEGACY_MUL_PROVEN=1`), off and
on in turn, one executable (d4349e958), the save of 19/12, the camera turning in all six, the player's settings, 5 s to settle, 15 s measured.

| run | cuts | p50 | p95 | p99 | card work a frame (title and compute lists) | idle between sends |
|---|---|---:|---:|---:|---:|---:|
| 1446 | off | 26.4 | 35.8 | 43.8 | 25.25 | 0.97 |
| 1450 | off | 27.1 | 36.0 | 40.9 | 25.08 | 1.74 |
| 1456 | off | 26.4 | 36.0 | 40.1 | 25.06 | 1.02 |
| 1448 | on, the first after the preload | 27.8 | 45.3 | 58.2 | 23.74 | 4.21 |
| 1452 | on | 26.3 | 36.7 | 42.2 | 23.46 | 2.98 |
| 1454 | on | 26.0 | 35.6 | 41.5 | 23.53 | 2.16 |

- **The card has 1.55 ms less to do** (25.13 to 23.58), more than the replay's 1.22 to 1.25. 14 to 16 runs of compute a frame, none ended by a silent
  title barrier, no draw left to the mesh program, 1.6 to 2.1 thread ms.
- **The frame gains 0.3 ms** (mean 26.8 to 26.5, the first run left out), p95 nothing: the card waits longer for the processor side.
- So from here both sides must fall together. "The card is the wall" was true at 25 ms of card work and is not at 23.

The figures of card work are the flight recorder's (a stamp a submission): what the card waits for after a send counts as work there.

A seventh run (1441) had 2.7 frames a second: a program of somebody else computed on the card. The lab's line and the campaign script wait for such
programs since.

## Nine more: the table ring alone, and everything together

The integration branch at c6e79a0da, one executable, 15:19 to 15:35, three forms in turn: `base` (`VICTORY_TABLE_RING_OPEN=0`, no cuts), `ring` (the title's
table ring without write faults, the default), `all` (the ring and both card cuts). The camera turned in all.

| form | runs | p50 | p95 | mean frame | card work | idle between sends |
|---|---:|---|---|---:|---:|---:|
| base | 3 | 26.1 26.0 25.9 | 34.4 35.8 34.0 | 26.3 | 25.0 | 0.91 |
| ring | 3 | 26.6 25.6 25.9 | 36.7 35.2 35.0 | 26.2 | 24.9 | 0.96 |
| all | 3 | 25.7 25.7 25.7 | 35.9 36.6 36.6 | 26.1 | 23.7 | 2.02 |

- The ring opens 37 to 48 blocks a frame ahead (1.9 to 3.6 ms of the recording threads, waits for claims and processors in it); write faults fall from 191 to 215
  a frame to 136 to 170. **The frame does not move.**
- With the six runs above: the cuts leave p95 as it is or 1 ms worse (five runs on, 36.3 on the mean; six off without the cuts, 35.3). They stay off until the
  loop below is broken.

## What sets the pace

Read from the six whole records (two readers, `cpu-wall`): in 86 to 91 % of the frames one loop: the card ends frame k-1, our relay lands and tells the
title's end fence (1.3 to 2.1 ms), the title wakes and starts frame k (1.7 to 2.0), presents it, we translate and send its last lists (5.8 to 6.2 ms, 13 in
the slow ones). The title waits for the card of the frame before in every frame, so card and processor stand one behind the other. With all of the card's
standing gone the records give a mean of -1.2 (-2.5 with the cuts) and p95 35.7 to 28.7 (34.6 to 26.1): a ceiling. With a card at zero the processor side would
still need 17 to 23 ms at p50. Being built: `cw-first-part` (the first lists of a group sent before the rest is prepared), `cw-land-short` (the end fence told
sooner), `frame-ahead` (card and processor overlapping).

## A third title frame in flight, the lab form (16:48 to 17:01): the card hangs

A hook hands the title's end-of-frame step the fence of the frame before (`claude/third-frame`, not in the integration branch; heaps with two copies raised to
three, chunks raised, the stamps and bit sets that are two deep left as they are). Four runs of four hung the card 11 to 20 s after the camera began to turn, in the
title's compute lists. Before that the overlap was there (two unfinished frames at nearly every frame's end, the card's idle down to 0.0) and the frame was not
shorter: 26 to 55 ms, all counted as card work. The most the median can gain is the idle, 0.5 ms with the cuts off and 1.5 with them on. Not usable; the cause of the
hang is being looked for before anything more is built. The runs without it in this campaign were disturbed (other programs on the PC, from 16:58 on the card).

## Evening: three small cuts, and the executable of the afternoon against the present one

Nine openings (17:57 to 18:15) of one executable: `old` (`VICTORY_INDIRECT_BATCH_KEEP=0 VICTORY_SEND_FIRST_PART=0
VICTORY_LAND_SHORT=0`), `new` (their defaults, on) and `newcuts` (with the 14 mesh programs by compute and the proven
multiply). In runs 1, 2, 3 and 9 the card's video encoder ran at 8 to 15 %: somebody watched the screen through a remote
desktop. Of the five clean runs: old 27.2 / 38.2 (p50 / p95, ms), new 28.1 / 38.8 and 26.8 / 35.8, newcuts 27.5 / 39.7 and
27.2 / 38.3. The arms do not separate: no gain is shown, and none is ruled out below about 1 ms.

All nine were 1 to 1.5 ms slower than the openings of 15:19 under the same settings, so the two executables ran in turn
(18:24 to 18:35, six openings, the encoder at 17 to 20 % in all six, a 3D editor of the PC's owner open in all):

| executable | p50 of the three | p95 of the three | mean p50 / p95 | card done, mean p50 |
|---|---|---|---|---|
| 15:19 (c6e79a0da) | 27.9 27.1 27.5 | 38.2 37.3 35.9 | 27.50 / 37.13 | 26.77 |
| 17:54 (dbfe0c7f5) | 27.2 26.5 26.9 | 36.3 36.6 35.3 | 26.87 / 36.07 | 26.20 |

The present one is not slower: -0.6 ms at p50 and -1.1 at p95 in the mean, with the two groups touching (27.1 against
27.2). The slowdown against the afternoon is the PC's: the remote view of the screen and the programs open beside the game.
`lab/encoder.py` now says after each run whether the encoder ran, and `exe.<arm>=` in `run-ab.plan` runs a kept executable.
