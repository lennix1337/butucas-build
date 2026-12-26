# Does the game leave its pipelines on the driver's first code? (23 December 2026, claude/late-game)

**Not the ones made before the limit, also when their second compile had not run as the limit was passed.** RTX 4070
SUPER, the recorded frame, `VICTORY_REPLAY_LATE`; before: [driver tiers](findings-driver-tiers-2026-12-22.md). Nothing was
run in the game.

## The game's case

403 pipelines of the frame are the late set. A second set of 864 makes the recorded code pass the limit (below): its
better code is waited for first, so it counts when it is recorded. 13 pipelines of the dearest mesh pass, made after
everything under root signatures the driver had never seen, are the positive control of the same process. Order: the 864
made and finished, the driver's threads stopped, the 403 made, the 864 recorded and run (154.3 MB of the frame's own and
136.4 MB of theirs), the threads let go (0.00 s of processor while stopped, 2.6 to 4.0 s after), the 403 recorded, the
control made. Dearest mesh pass, ms, three processes each, all in one turn of the card:

| case | the 403, made before | control, made after |
|---|---|---|
| their second compile waiting when the limit was passed | 1.43, 1.43, 1.42 | 1.96, 1.93, 1.84 |
| the same, without the 864: nothing past the limit | 1.45, 1.44, 1.47 | 1.46, 1.43, 1.43 |
| threads never stopped: their second compile done before the limit | 1.42, 1.45, 1.46 | 1.89, 1.94, 1.88 |
| the 864 recorded while the threads stood, so on first code | 1.46, 1.46, 1.45 | 1.45, 1.42, 1.48 |

**What was waiting in that table.** The executable stood at a path the driver had already finished, so the 403's second
pass was mostly a read from the driver's own store (inferred from 1.0 to 4.0 s of its threads after they were let go).
The case of a new player or a changed translator is a real compile. It was run too: the first row with a copy of the
replay at a path never used, three paths, one process each.

| second pass of the 403, waiting when the limit was passed | the driver's processor time after letting go | the 403 | control |
|---|---|---|---|
| a real compile | 349, 359, 351 s | 1.47, 1.42, 1.44 | 1.90, 1.92, 1.89 |

- **A pipeline made before the limit gets the better code, also when its compile was still waiting.** The control read
  slow in the same processes, and fast when nothing had passed the limit. Tried with the threads let go seconds after,
  not minutes. How the driver decides it is not seen from outside.
- **The last row had not passed the limit at all.** The first version of this page rested on that order; its rows proved
  nothing, and the verdict stands on the first row alone. The row also says that code recorded with on the first code does
  not count.
- Lists that already held one of the 403 while it waited: not measured. In that order the replay lost its device
  (`0x887A0005`, no driver reset in the system log), 5 starts of 5, one of them with those lists held and one under the
  debug layer (whose messages are only read in the report, which that start did not reach). Cause not found.
- So the load's pipelines are safe (inferred for the game: its menus record little), and nothing has to raise the threads
  or wait for them. Not built.

## What the driver counts

**The compiled code of the pipelines lists are recorded with, not their number.** MB as `GetCachedBlob` gives them; the
frame's own 1,425 hold 154.3. One to three processes a line, a value each; the processor time of the threads for the late
pipelines is 0.38 s or more on the fast lines and 0.00 s on the slow ones.

| recorded and run before the late pipelines were made | MB in all | ms |
|---|---:|---:|
| the title's compute programs, 468 more pipelines | 251 | 1.45, 1.42 |
| the title's compute programs, 528 more | 262 | 1.92, 1.90, 1.87 |
| 650 made-up programs | 242 | 1.46 |
| 800 made-up programs | 262 | 1.89 |
| 900 made-up programs | 276 | 1.96 |
| the same 900, recorded before their better code was ready | 276 | 1.42 |
| 1,100 tiny programs (1,913 compute pipelines in all) | about 154 | 1.46 |

- **Between 251 and 262 MB** (a limit of 256 MB in the driver would fit: inferred). The number of pipelines, of compute
  pipelines and of programs is not what counts. Root signatures were not varied.
- Only the better code seems to fill it (the line of the 900, and the last row of the table above).
- The blob holds more than code, so the figure is this measure's, and it may differ with another card or driver.

## What is left

- A pipeline **made after** lists have been recorded with that much stays on the first code (60 s of rest did not change it,
  [driver tiers](findings-driver-tiers-2026-12-22.md); the life of the process: inferred). One view of one street records
  154 MB, so a long session through many places probably gets there (not measured), and the title's lazy ones after that
  pay (up to 0.8 ms of card a title frame if all the frame's were such).
- No cure is known from outside the driver. What keeps away from it: make before, or less compiled code.
- **The log of one game run does not rule the limit out.** `E-GPU-PIPELINE-MANY-RECORDED` counts 2,000 pipelines, and the
  limit is in bytes: at the frame's mean (108 KB) 2,000 are some 216 MB, at the big set's (158 KB) 255 MB are passed at
  some 1,600. So no line, or one with `made_late=0`, can come from a session whose late pipelines are on the first code.
  Above the count, `made_late` leaves out what was made before and recorded after, rightly. The count is left as it is:
  1,425 calls of `GetCachedBlob` took 0.60 to 0.65 s in the replay (between two of its log lines, three starts), too dear
  for the threads that record. Summing the bytes on a thread of its own would settle it; not built.

The arms are `hold`, `finished`, `control=<folder>`, `peek` and `codes=<folder>@<n>` (`replay/play/late.rs`); the made-up
programs are outside the tree.
