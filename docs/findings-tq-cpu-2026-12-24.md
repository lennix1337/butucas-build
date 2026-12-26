# The sibling tree's processor, loader and stability work (claude/tq-cpu, 24/12)

Source: tequila `520ac57d5` (v0.6.0, GPL-3.0-or-later), a descendant of this layer. Read as data; nothing of it was
built or run. Nothing below was run in the title, and no frame time was measured: with the card holding the frame,
none of it is expected to move p95. The gain here is stability, streaming bursts and input.

## Came in

| What | Off with | Needs title facts | From |
|---|---|---|---|
| Real-time streaming reads start in submission order; one the title polls goes ahead of the oldest, at most 3 times in a row | `VICTORY_DSTORAGE_ORDER=0` | no | `9375e00` (from VODKA `e06be485`) |
| A pad or keyboard-pad press that begins and ends between two title reads is kept for the next one | `VICTORY_PAD_TAPS=0` | no | `191058d` (from larp `a5be5808`) |
| The motion task node lock the title can leave taken, or give back twice, is paired | `VICTORY_NODE_LOCK_PAIR=0` | yes, `races.node_lock.*` | `41e52f4` |
| The pool of job contexts is made 4 times as large | `VICTORY_JOB_CONTEXTS=1` | yes, `pool_marks.job_size` | larp-more-better v0.6.3, ported into tequila in `00fedb5` |

**The last two do nothing until their facts are in `title.toml`.** New places of the title do not go into Git without
the owner; they are written down outside it, with their bytes compared against the image.

- **The job pool is the one with evidence here.** The title makes 3 contexts and traps when a fourth batch wants one.
  14 of the 16 run logs of the card2, card3, set1224 and cuts1224 sets of 24/12 that hold the "title pools" line saw
  3 of 3 in use (16 of 20 over every run log of ours with the line). No crash log of ours holds that trap yet.
- **The streaming order rests on tequila's word about the title**, not checked here: that the slots of its texture ring
  come back in the order they were filled. Our logs show 17 queues, all real-time. The 17th now waits behind the ring's
  backlog unless the title polls it. In the first run, compare the longest wait of `VICTORY_DSTORAGE_STATS=1` with
  `VICTORY_DSTORAGE_ORDER=0`, and watch the streaming.
- **A kept press has a second reader.** The input update reads each pad once and takes the buttons from that reading.
  The title's pad manager also reads the current reading while it has no pad assigned, and a press it takes first can
  miss the update, as every such press did before. Telling the two apart needs the reader's identity, another fact of
  the title or a stack walk at each read; not done.
- **The node lock** was read in the title's code (the driver and both halves): nobody gives the lock back when the answer
  to "leave this task out?" turns between the halves. It is not seen in a run of ours, and theirs saw one stand in 35.9
  minutes, cause likely and not proven. One difference from theirs: a note of a held lock is the task's, not only the
  node's. With notes by node alone, a task of the same node that is left out from start to end drops or gives back the
  lock another task holds (read in their code; whether two tasks ever share a node is not read). Not covered by either:
  the driver returns without asking when the task's node is gone, with whatever it held.

## In already

- The range allocator's race: fixed at its cause (`VICTORY_RANGE_LOCK`, on), which also covers their vehicle free-list
  guard.
- Room in the draw record pool (`record_room`), the rain height range, a save's rename asked again while another program
  holds the folder, raw mouse input taken back after an overlay, Sony pad output off the reading thread, XMA split and
  sound threads, more recording threads (`VICTORY_SUBRENDER_WORKERS`, off), `insertq`, `monitorx`, `clwb` and `clzero`
  emulated, the VODKA ports of [vodka-ports.md](vodka-ports.md).

## Not there to port

- **Decoding the title's code on several threads for static TLS** (`665487e`): our loader does not decode it. It matches
  bytes in one pass (`victory-loader/src/tls.rs`).

## Left out

- **Script, parachute and freed-child guards** (`3914159`, `d91f881`, `a890793`): they guard at the faulting read; who
  empties the object is not known. None of their places is in our crash logs.
- **Record set, full pool and vehicle repair guards** (`10574d6`, `8a65aaa`, `327d69b`): they drop records or leave an
  object unmade, or serve mod menus. Read the "largest record set" mark first.
- **Their wait inside the pool trap's handler** (`12b3d9d`): a retry at the symptom. The larger pool is the capacity
  where it is made.
- **The growth of their 32-byte record pool**: our logs of 24/12 show at most 2979 of 14000 in use.
- **The second half of the node wait watcher** (`5dcf377`): it forces the lock after 15 s. Its first half, naming who
  sleeps on a node lock, hooks seven more places for a fault not seen here.
- **Clocks up behind the pause menu** (`accf510`): the fault is likely ours too (`VICTORY_AWAKE_REST=1` counts nothing
  in a menu), but it is not measured. Theirs asks the driver for the low latency mode's boost, which our player runs
  off. Measure first: the frames of the 2 s after a menu closes, in a run that opens one.
- **Shorter sleeps while a save loads** (`e063058`): loading only, their 0.6 to 0.8 s is an estimate, it needs the title's
  sleeping places. Measure with `VICTORY_SLEEP_WATCH` first.
- **The job and lock rewrites** (`larp-recomp`, `6995186`), **XMem, join wake and descriptor hook speed** (`f519449`,
  `e949ba2`, `cde8452`, `57af204`, judged by their messages and the parts read): they cut title CPU time in paths that
  differ here or are off here. All of our HLE was 5.5 % of the title's thread samples (2/12).
- **Audio DSP, SILK, Opus, XMA, BC7 and a C inflate** (`5459167`, `larp-deflate`): not on the recorders or the
  submission line; a decoder twice as fast is 0.03 ms of p95 ([tried.md](tried.md)).
- **Tick hold and latency at generated frames**: with Reflex on, mostly with frame generation; our player runs both off.
- **Large guest pages, in-place `insertq` patching, placement on slow cores or two cache groups, the reader priority
  shield, retry on a Windows memory shortage, keys asked only after an input event, render targets mapped in one piece**:
  refused here before, for other processors, or a retry at the symptom.

## For the owner

- The two facts above (file outside Git, listed in the report). Three things go in one commit: the lines of
  `title.toml`, its digest in `xtask/src/policy.rs`, and the two lines of `scripts/title-facts.txt` that the same file
  holds. Without the last, a build or folder without the facts says nothing as `E-TITLE-FACTS-MISSING`. They cannot go
  in before the facts: a test of `victory-core` holds `title.toml` to every key listed there.
- Features or title fixes not assessed in depth: weather stuck after a mission (`c9927c7`, `be81e62`; their release time
  limits are chosen, not measured), DualSense speaker, haptics and lights, silent audio behind a virtual router.
