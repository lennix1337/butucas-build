# The day's translator ideas measured again (22 December 2026, evening)

Every set of programs measured on 22/12 before the evening may have been drawn with the driver's first, slower code
([driver tiers](findings-driver-tiers-2026-12-22.md)), so the rejected ones were measured again. Recorded street frame
(`r1219b`), resident replay, `pass.py ab`, ms of card a title frame, picture the same bytes in every row.

| Idea (set) | Against its own base | Verdict |
|---|---|---|
| group-uniform part of a mesh program out of the fold's loop (`xl-hoist-a`, `-a24`, `-l`, `-p`) | +0.01, +0.13, +0.07, +0.05 (one run) | stays rejected |
| the same, another choice of loads (`xl-hoist-w`) | -0.15, -0.26, -0.09 (three runs) | no gain: the base was in its slow state in two of the three (below) |
| loads joined (`xl-loads-joins`) | -0.13, -0.23, +0.02 | the same |
| loads by `alu`, `samedup` | +0.18, +0.46 (one run) | stays rejected |
| two 1,024-thread programs in the paired form (`pair-two-on`) | -0.33 | was already in: `VICTORY_PAIRED_LOOPS`, 0.21 to 0.06 and 0.17 to 0.05 ms |
| every program as the merged translator makes it (`batch1222`) against the recorded ones | -0.37, -0.45, -0.43, -0.25, -0.41, -0.44, -0.36 (seven starts, 23/12) | the player's gain where the pipelines get the driver's better code |
| no LDS meeting for one thread, in all programs (`cs-top-all` against its base) | -0.04 | stays rejected |
| the same as first built (`ldsfix-a` against `-b`) | -0.15 (both sets hold one stale program, +1.3) | no gain |
| mesh programs of 128 lanes in four waves instead of one (`VICTORY_MESH_WAVE32=0`) | +1.33 | the default stays |

Still to ask: `xl-mul-plain` beside `-guard` (one request of the three ended with the device removed while nothing was submitted, cause not
known; `-self` alone: -0.21 and -0.33 to -0.40 against the player, that is 0.0 to 0.1 worse than `batch1222`).

## A difference under 0.5 ms from one process is no proof

The dearest mesh pass (256 commands) read 1.45, 1.66 or 1.9 ms with the very same programs, all of it in one or two
pipelines. It is not the set and not the translation: sets that read 1.9 in one process read 1.46 in the next, beside each
other. It is the process: lists keep the code a pipeline had when they were recorded, and a process that loads its
pipelines from disk and compiles none recorded at once. Four starts with one set: 1.43, 1.46, 1.94, 1.97 ms at once; with the lists
recorded again 20 s later 1.46, 1.44, 1.45 and still 1.87 (that driver was at work yet: 3.1 s of processor in the 20). The game
records its lists every frame, so it should have the good code after some seconds; that is reasoned, not measured.

Since 23/12 the lab warms sets off the card and starts its server again for a set it has not loaded
([driver tiers](findings-driver-tiers-2026-12-22.md), last section: a pipeline made after the first frames keeps the slower code). A
difference under 0.3 ms still wants three starts. Compute passes (`cs`) repeat to 0.05 ms and need no such care.
