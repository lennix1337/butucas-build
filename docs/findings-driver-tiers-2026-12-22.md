# The driver's two codes of one pipeline (22 December 2026)

RTX 4070 SUPER, the recorded street frame (`r1219b`, 1,425 pipelines), the resident replay, the picture the same in every
line below. Found by looking for why two mesh programs looked slower in one set than in another that held the same bytes.

**The driver hands out a quickly compiled code first and compiles the pipeline again behind.** All 1,425 made for the
first time under a new executable path, the same programs, the lists recorded anew at each time:

| after the first loop | card, ms a title frame |
|---|---:|
| 0 to 27 s | 21.9 |
| 52 s | 21.4 |
| 96 s | 21.1 |

- **A list keeps the code its pipelines had when it was recorded** (the lists of the start stay at 21.9). The game records
  each frame, so it takes the better code as it comes.
- **No draw is needed.** Left alone for 150 s after the last pipeline was made, the first loop is at 21.2.
- **It is kept on disk for the next process of the same path**: the first loop of the second process is at 21.1.
- **A pipeline let go does not stop it** (released right after creation: 21.3 after the wait).
- **It ends with the process.** `victory preload` ended right after its last pipeline, so the work was left for the game,
  on about four threads of the driver beside the title's.
- Direct3D's `SetBackgroundProcessingMode(ALLOWED, COMMIT_RESULTS, event)` signals after 1.4 s and says nothing of those
  threads (still 21.9). What tells is the process's own processor time: with nothing of ours at work, the driver is done
  when it stops (96 and 137 s, 347 and 498 s of processor, for the 1,425; 4.5 s when they were finished before).

**Changed.** The preload loads the pipelines whose code was not finished under this driver and executable path and waits
for the driver (`apps/victory/src/warm.rs`, `finish_driver`): five minutes at most before a game, an hour when the preload
is what was asked for (`VICTORY_DRIVER_WAIT` in seconds; 0: not at all). A wait cut short goes on the next time. The replay
waits the same way before it records lists with pipelines it has just made.

**What it is worth.** 0.8 ms of card in this frame with every pipeline new: a new player's first sessions, and in part the
first one after a change of the translator (the pipelines it changed) and every place seen for the first time. Nothing once
the driver is done. How long it took in the game before is not measured; there the driver's threads also had the title's
and ours beside them.

**What it means for older figures.** A set of shaders compared right after its programs were compiled read up to 0.5 ms a
title frame too slow. Verdicts of 22/12 of under that size on sets with newly made programs, taken before this change, are
worth asking again when they matter: "slower" may be the first code.

## A process that compiles nothing (later the same day)

The wait was taken only when something had been compiled. A process that loads all its pipelines from disk records its
lists at once, and it is a lottery which code they get. Four processes one after the other, one executable path, one set;
the dearest mesh pass in ms, at once and with the lists recorded again after 20 s of rest:

| process | at once | the first lists, 20 s on | lists recorded then | processor used in the 20 s |
|---|---:|---:|---:|---:|
| 1 | 1.43 | 1.48 | 1.46 | 0.5 s |
| 2 | 1.46 | 1.45 | 1.44 | 0.3 s |
| 3 | 1.94 | 1.90 | 1.45 | 0.9 s |
| 4 | 1.97 | 1.87 | 1.87 | 3.1 s |

The frame as a whole read 21.2 ms a title frame in the first two and 21.7 to 21.8 in the others, at once.

A second run recorded again 3, 6, 10, 15 and 21 s after the first answer. One process had the slower code up to 10 s and
the faster one from 15 s (1.45, 1.50). The other still had the slower one at 21 s (1.93). So two recordings that agree
say nothing (they agreed on the slow code for 10 s), and no time that is long enough has been seen yet. The processor
figures of that run hold the requests' own work and do not tell when the driver was done.

**The cause, found the same night.** The driver's own threads, "D3D Background Thread", at priority -15 (idle). A copy of
the replay at a new path, the pipelines all loaded from disk, one process left to run: the four threads worked, lists
recorded at once, 20 s and 100 s later read 1.87 to 1.95 ms; the next three processes of the path the same, the threads at
work in each. Raised to normal priority (from outside, `SetThreadPriority`) they used 2 to 3.6 processors and were quiet
117 s later, after 324 s of processor; lists recorded then read 1.47 and 1.50 ms. The next four processes of the path had
no work in those threads and read 1.44 to 1.51 ms recorded at once. On a busy PC at idle priority they got half a
processor, at normal priority 3.7.

So the wait is for those threads and not for a time: `Player::settle_driver` (`docs/replay.md`, "Lists recorded too soon
after a load"). Differences of some 0.6 ms a title frame between two processes that compiled nothing, in any table from
before, can be this and not the programs.

## "A pipeline made late keeps the slower code": not late, but after many others (23 December 2026)

The section that stood here said a pipeline made after the first frames keeps the driver's slower code. **That is not so.**
Every slow reading in the ledger had a big set (`xl-mul-self`) recorded and run earlier in the same server, and every
fast one had not. Reproduced at will (`VICTORY_REPLAY_LATE`, `replay/play/late.rs`, a process a trial; the dearest mesh
pass in ms; the target pipelines loaded late, finished for the path, after the frame's own lists had run):

| before the late pipelines were made | pipelines recorded or run by then | late set | ms |
|---|---:|---|---|
| nothing (3 trials) | 1,425 | `batch1222` | 1.43 to 1.46 |
| `batch1222`, `xl-mul-guard` run (3) | 1,828 | `tier-f126` | 1.52 to 1.61 |
| `xl-mul-self` run (3) | 2,289 | `batch1222` | 1.88 to 1.94 |
| `xl-mul-self` recorded, never run (3) | 2,289 | `tier-f126` | 1.69 to 1.80 (late alone: 1.58) |
| `shape-idx` run (1) | 2,619 | `tier-f126` | 1.75 |
| `shape-idx` made, never recorded (3) | 1,425 (2,619 held) | `tier-f126` | 1.51 to 1.56 |

- **The event is the number of different pipelines lists have been recorded with**: between 1,828 and 2,289 the
  pipelines made from then on are slower on the card. Making them without recording them does not count, and neither does
  time, the first list or `ExecuteCommandLists` (`Present` not tried), a rest of 60 s, or (1 trial) 1.5 GB more of the card's memory
  taken (budget not passed). Whether it is the count or the code's bytes is not separated.
- `xl-mul-self` "not slower when late" was simply made while the count was still low: it was itself what raised it.
- **It is the first code against the better one.** (An earlier version of this section said it was not: wrong.) A
  pipeline loaded at a finished path still gets the first code, and the driver's background threads then make the better
  one, quickly, from its store: 2 to 4.5 s of their processor time for the `batch1222` late set. Past the count they use
  0.00 s and the pipelines read slow. The same reading comes with nothing recorded first when that work is switched off
  (below), so the missing pass is what costs. What stops it inside the driver is not known. With the small late sets
  (`tier-f126`) the processor time does not tell: some fast trials read 0.00 s too.
- Pipelines that lists were already recorded with stay fast whatever is recorded later. So do pipelines **made** before
  the count and first recorded past it (below).

The pass itself, `batch1222` late after the frame's own lists ran, 3 starts each (the replay raises the threads to normal
priority; `before` = the late pipelines made and waited for, then `xl-mul-self` recorded and run, then they are):

| case | recorded before the late lists | threads, late pipelines | ms |
|---|---:|---:|---|
| nothing first | 1,425 | 2.2 to 4.1 s | 1.42 to 1.49 |
| nothing first, `DISABLE_BACKGROUND_WORK` before the load | 1,425 | 0.00 s | 1.89 to 1.97 |
| the same, allowed again after the load | 1,425 | 0.00 s | 1.87 to 1.97 |
| `xl-mul-self` run first | 2,289 | 0.00 s | 1.88 to 1.90 |
| the same, then 60 s of rest | 2,289 | 0.00 s, and 0.00 s in the rest | 1.91 to 1.93 |
| `before`, `xl-mul-self` run | 2,289 | (made early) | 1.44 to 1.46 |
| `before`, nothing else | 1,425 | (made early) | 1.42 to 1.47 |

So the pass is dropped, not put off, and allowing the work again does not bring it back.

**Cures tried on the 2,289 case, 3 trials each, `batch1222` late (1.88 to 1.94 without, 1.45 with no earlier set): none helps.**
Made a second time after release, or beside the first (3 s); the earlier set's pipelines released first; a 60 s rest;
`SetBackgroundProcessingMode` with `COMMIT_RESULTS`, `COMMIT_RESULTS_HIGH_PRIORITY`, `ALLOW_INTRUSIVE_MEASUREMENTS` with
`DISCARD_PREVIOUS`, and `DISABLE_BACKGROUND_WORK` (the last two orders before the late creation, the others after; all
return `S_OK`; developer mode is on here, a player's PC refuses the high priority and disable ones). A helper process
does nothing more: the path's store already held their finished code. The driver's threads were at normal priority in all.

**Since answered** ([late game](findings-late-game-2026-12-23.md)): the open case below is fine (with a positive control
in the same process), and what counts is compiled code, some 255 MB, not the number of pipelines. So the warning below,
which counts pipelines, can come after the limit, and no line or `made_late=0` does not rule it out.

**The game (inferred from the replay, nothing run in the game):** it makes its pipelines at the title's creation of them,
during loading (a session of 19/12: 2,678 loaded before the world drew, 3,354 by the first world frames), and lists have
recorded only the menus' few by then. So the world pipelines of a session's start should be on the fast side. **One case
is open:** the game's driver threads are at idle priority and were seen at work until about 140 s. Pipelines made early
whose pass has not run when the count passes 2,000 were not tried; the replay waits for the pass before it goes on. A
long session through many places could record more than 2,000 different ones; whether it does is not measured, so
nothing is changed for it. **The player's log now says it** (`pipeline/host.rs`, `Recorded`; compiled and linted, not run
in the game): the warning `E-GPU-PIPELINE-MANY-RECORDED` once when lists have been recorded with 2,000 different host
pipelines, and again at the 1st, 2nd, 4th, 8th .. one recorded that was made after that (`made_late`), some twelve lines
at most. The flight record counts the latter (`pipelines.recorded_made_late`). One long session answers most of it: no
line, the count is never reached; only `made_late=0`, nothing made past the count was drawn with (the open case above
is not seen by it); `made_late` of hundreds, the slow side is paid, and the next step is to time the dear mesh pass in
that session.

The lab's rule that starts the server again for a set it has not loaded (`resident.fresh`) still protects: a server that
has recorded several sets is past the count. Within one request the server makes every arm's pipelines and waits before
it records any list (`resident.rs`, read), which is the `before` case: fast, also with more than 2,000 in all.

The stand-alone probe (`late-code-probe`, outside the tree) showed the driver's background threads at work after every
heavy compute pipeline, early or late, and none after its own mesh pipelines: it does not reproduce this.

## Storing the finished code in our library spares nothing (23 December 2026)

The library the game keeps (`pipeline/library.rs`) stores a pipeline right after it is made, so with the driver's first
code. Would storing it after the driver is done spare the background work (38 thread ms a frame in three game runs of
19/12)? **No.** The frame's 1,427 pipelines, a library stored after the driver was quiet, loaded by processes of new
executable paths (`replay --warm`, the driver's threads at normal priority, other builds on the PC):

| process | wall | processor in the wait |
|---|---:|---:|
| made them all, waited, stored | 267 s | 392 s (the last 108 s) |
| a new path loads that library (3 starts) | 204 to 206 s | 709 to 726 s |
| a path already finished loads it | 5 s | 5 s |

Compiled none in any load, and still the driver did all its work again at a new path. With six heavy compute pipelines
(3 trials, no library of ours between) the serialized library was byte for byte the same stored before and after, and a
path already finished did no work whichever it loaded. **What decides is the driver's own store for the executable's
path**, not what our library holds: the preload's wait is where that work is spared, and our library stays as it is.
**Nor does it decide the card's code at a finished path.** A library stored right after creation (a temporary build of the
replay, as the game stores) and one stored after the wait, both loaded at the path that had compiled and finished them,
three processes each in turn, the card's turn: the dearest mesh pass 1.48 to 1.64 ms against 1.55 to 1.68 (two readings a
process), the two frames 42.4 to 42.9 ms against 42.4 to 42.9, the picture the same, no driver work to speak of. There is no
reading of that pass on first code in the same request to set them against (1.87 to 1.97 with the background work off,
above). Mesh pipelines' cached blobs did change after the wait for 2 or 3 of 7; no case is known where that reached the card.

**Changed:** `wait_driver_quiet` raises the driver's threads from idle priority itself (only the replay did). The preload
waits there: at idle priority a busy PC gave the threads half a processor instead of 3.7, and threads that get nothing
read as quiet, after which the preload noted their pipelines as finished. Same pipelines, same code.
The player's own pipelines (some 3,300) may still not fit the five minutes a preload takes before a game; it goes on at
the next one. With the threads raised a busy PC can spend more processor in a preload, and the wait can run to its limit
where it used to end early on threads that got nothing. Not timed in a real preload.
