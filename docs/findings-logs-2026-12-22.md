# The warnings of real play (22 December 2026, claude/log-clean; logs and code, no game run)

Read: the player's log of 20/12 (the newest, 36 minutes, ends in the freeze), two player sessions of 19/12 (support
packages), the 40 newest capture runs of 19/12, `crashes.log` and the crash of 20/12.

## The newest log, counted

The player's log of 20/12: 107 WARN lines, no ERROR.

| Lines | Message | Where below |
|---:|---|---|
| 56 | `E-GPU-PERF-DROP` | the next section |
| 24 | `E-GPU-STREAMLINE-EVENT`: 19 `Exceeded VRAM budget`, 4 `Out of order frame`, 1 `Couldn't lock the mutex` | changed (the first), open (the card over budget; skipped presents) |
| 8 | the placement miss of host ray tracing, no id (`-` in the summaries) | changed |
| 7 | `E-GPU-PERF-SUMMARY` | the 5-minute account of the bad windows; no fault of its own |
| 6 + 1 | `E-GPU-FREEZE-FRAME-PRESENTED-MS`, `E-GPU-FREEZE-FREEZE-OVER-FRAME-TOOK` | the freeze of 4.2 s (open) and the crash |
| 3 | `E-GPU-PERF-DROP-MEMORY` | answered; said at a severe drop |
| 1 | `E-PIPE-PIECES-NOT-MADE` | nothing lost: the title builds these pipelines from their containers (claude/pieces-form) |
| 1 | `E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-CARD` | open (the card over budget) |

## `E-GPU-PERF-DROP`: the most frequent, all open

A line is a run of 5 s windows whose p95 was over 16.7 ms by a tenth (60 s at most), so 56 lines are about 35 minutes:
the session was over the target from end to end (the last summary: 409 of 410 windows).

| `cause=` | Lines | What it says | Who has it |
|---|---:|---|---|
| `phase:translating a list's calls` | 44 | p50 23.5 to 49.6 ms (median 36.6); 39 have a frame over 50 ms, the worst the 4.2 s freeze | see below |
| `pipeline` | 10 | draws stood 52 to 224 ms in a window for a pipeline still being made (compiles of 27 to 108 ms; 17 of 19 named were with a worker, 2 asked too late for one; 17 first seen in this run); none dropped | no branch of today was found (none changes `pipeline/make.rs` for it) |
| `paging` | 1 | at 46 s, after the load: 481 hard faults, a frame of 158 ms | open, not looked into further |
| `phase:streaming: a request` | 1 | one window | not looked into further than the line |

The `phase:` name is the phase with the most thread time summed over all threads, and six list threads translate side by
side: it is not proof of what holds the frame. The flight records of this same session were read by another branch of
today (`claude/batch-1222`, findings-cpu-chain-2026-12-22.md, five records of two sessions of 20/12): in 1,069 of 1,350
frames the line stands 10 ms or more in the present, waiting for the card's queue; at the median it stands 16.4 ms there
and the busiest list thread works 16.7 ms. So the card holds most frames, with the list threads next. The list translation is `claude/cpu-lists`'s, the card's time `claude/our-card`, `claude/card-floor`
and the translator branches'; nothing of either was changed here. The line's wording was left as it is: saying what holds
a window needs the present's wait set against the list threads' time a frame, which the window does not measure.

## The crash of 20/12

It is the title's watchdog and nothing else: the faulting instruction is its deliberate store to address 0 (title facts
`watchdog.b`), 30 s after the last present (02:24:44Z, report at 02:25:14Z). What stood is the chunk pool deadlock
(findings.md, claude/r2-chunks, corrected there). The report read as a fault of ours; it now says whose it is.

## Answered before this branch

| Message | By |
|---|---|
| chunk pool freeze | `VICTORY_NATIVE_R2`'s ring added to R2 (claude/r2-chunks); `E-GPU-FREEZE-CHUNK-POOL` |
| `severe-drop DXGI process memory` with no id | `E-GPU-PERF-DROP-MEMORY` |
| device removed (two control runs of an old build on 19/12; in `crashes.log`, 13 to 14/12) | the one known cause is corrected by `behind_takes` (findings-rt60-2026-12-19.md); that these runs died of it was not checked |

## Changed here

| Message (lines counted) | What it was | Now |
|---|---|---|
| `mip handles: premises found wrong` (741 lines in 7 runs, 137 of the 159 warnings of one player session) | the check counted views of buffers in resources' chunks as textures there (description word 0 = buffer; 88,065 counted), and the line came every second the count moved | buffers are not counted; the line at a new kind and at each doubling |
| `host ray tracing: a structure's host size is larger than the range ... placement miss` (200 lines in 25 runs, no id, so `-` in the play summary) | said before the lease that serves it was tried; the player's switches have both leases on | said only when the structure is not built: `E-GPU-RT-STRUCTURE-NO-ROOM` |
| Streamline `Ignoring plugin 'sl.dlss_g'` / `'sl.reflex'` (every run) | plugins we did not ask for; only `sl.dlss` was on the list of no fault | any plugin not asked for is debug |
| Streamline `Exceeded VRAM budget` (93 lines in one run) | one a frame evaluation while over | the 1st, 2nd, 4th, ... with `times`. Only this one is thinned: every other Streamline warning is an event (a skipped present is one frame) and each line is said |
| `still frozen ... in: 'the heaps' records, early' 51 ms` (stands of 16 s) | a helper's timed round read as the cause | says for how long no thread of the layer was in a named phase |
| `a stage that does not translate` | the stage and reason were at info, which a player's log does not have | info again since claude/pieces-form: the title builds the pipeline from its containers, and a draw or dispatch lost for want of a pipeline warns on its own (`E-GPU-PIPELINE-PIPELINE-PIECES-HAS-HOST`) |
| `host fence still pending` | no id | `E-GPU-HOST-FENCE-PENDING` |

## Real and still open

- **Stages refused in pipelines from pieces.** The player's list of pieces that did not translate has 10,948 entries (of
  every translator version it has seen), 10,066 of them "a wave-wide branch where not every lane runs". In a run of
  19/12: 852 stages refused by the list at the first world frame, 776 for that reason. Not a gap in the picture: the
  title's pipelines from pieces are a cache, and on a refusal it builds the pipeline from the programs' containers
  (claude/pieces-form, [tried.md](tried.md), with the card time at stake: 0.03 ms).
- **The card over its budget** late in long sessions (findings-session-growth-2026-12-22.md): Streamline's warning and
  `E-GPU-STREAMLINE-DLSS-FRAME-GENERATION-CARD` are true. Which owner grows needs `E-GPU-MEMORY-OWNERS` of one long
  session of this build.
- **The freeze of 4.2 s at 02:06:48Z** of the same session: no layer phase for 4 s and every thread's last event at the
  last present. What the title waited on is not in the log or the flight file of that build, which logged stacks only of
  threads in a fault or waiting for a page. Changed here so that the next one can be explained: from 2 s on, in a stand
  whose phases cover less than half of it, `E-GPU-FREEZE-STANDING` also holds the stacks of the line, the send thread,
  the relay and the title's threads (12 at most). Built, not seen in a run.
- **Skipped presents** with frame generation (`Out of order frame`, `Couldn't lock the mutex on sync present`: 5 in 36
  minutes). The token lock of dlss.md is in; these remain, cause not found. The observations of
  `VICTORY_FG_PRESENT_TRACE=1` were not in that log.
- **`a queue still stood at a wait at a present`** (4 capture runs of 19/12): a memory value wait forced by the present.
  Said once a run; the count per frame is in the info line.
- **`cause=paging`** is said from 50 hard faults of ours in a window: windows with 61 and 83 in 5 to 10 s got it with 7 to
  8 GiB of RAM free, which that many faults likely do not explain. Not changed without a measured threshold.
- The frame recorder's warnings and `host fence still pending` came only in runs that recorded a frame.
