# The set in the game for the first time (23 December 2026)

One run of the player's kind of build (`claude/batch-1222`, profile-guided), the settings of the last runs of 19/12 (ray tracing on, DLSS Performance,
no frame generation, Reflex off), with the job namer, the streaming figures and info logging on. It was stopped by its own script 14 s after the camera
trigger (the camera very likely did not turn, below): 85 s of measuring did not fit in the 200 s it was given. No screenshot was taken, so the picture was not looked at.

| First seconds after the camera trigger | frames | p50 | p95 | p99 | over 50 ms |
|---|---:|---:|---:|---:|---:|
| 19/12, first run (16 s) | 551 | 29.0 | 40.2 | 52.2 | 7 (1.3 %) |
| 19/12, second run (16 s) | 564 | 27.3 | 41.0 | 63.9 | 17 (3.0 %) |
| **23/12, the set (14 s, no turn)** | 466 | **29.7** | **39.7** | **47.0** | **2 (0.4 %)** |

- **p50 and p95 did not move** (one short run of another view, some 3 to 5 % more draws, extra logging). What was foretold for the set, 0.1 to 0.4 of p50 and 0.8 to
  1.3 of p95, is under what such a run can show. The longest frames look fewer: 0.4 % over 50 ms against 1.3 and 3.0.
- **The card holds the frame.** It stood idle 0.0 to 2.5 ms a frame between our sends, at 29 to 31 ms a frame. The recorded street frame takes
  20.8 to 21.3 in the replay, and the sum of the known differences gave some 25: about 4 ms of the live card have no name.

## What it answered

| Question | Answer |
|---|---|
| Stands of the line at bakes with new textures | none: every bake went behind (`bake.sent_behind`), no `bake.waited` in 20 s |
| Sending ready lists early | `line.stand_lists_ready_prefix_us` is some 0.45 ms a frame, the bar was 2: **not built** |
| Tables read by number | 15 to 17 thousand views lists a frame, some 5,000 with placed views, about 65 % of those new: the smaller gain (some 5 thread ms) for +0.31 ms of card. **Closed** |
| The title's job pools | named for the first time: 120 to 138 thread ms a frame inside jobs (own time), 36 of them in one trampoline, the next ten 2.7 to 13.8 each. Table outside Git, in the notes on the title's code (index, 23/12) |
| Streaming | 117 to 129 MB/s written, 0.43 to 0.49 of one worker, 84 % of its processor time in zlib |
| Pipelines past the driver's limit | the log line did not come in this short session |

Not answered: thread time by name (the sampler had followed the preload), stacks (they were to begin at 140 s), the picture.

## Read to the bottom (four readings, each attacked by a second reader)

- **What holds p50: the card.** Frame less the card's idle time: 26.4 ms in the first seconds of the world (26.3 by the stamps of 24 frames), **29.1 after the camera trigger** (an upper
  bound: gaps between lists count as busy, 1.6 to 2.3 ms on 19/12). Foretold: 24.4 to 24.9 (replay 20.8 to 21.3, DLSS 1.5, rays 2.1). About 4 ms
  have no name.
- **Corrected on 24/12 ([draw-count](findings-draw-count-2026-12-24.md)):** the draw counts after the trigger do not swing as a turning camera's do, so
  29.7, 39.7 and 29.1 are not figures of a turning view (inferred), and 29.1 against 26.4 is not turning against standing. The recorded frame is one view of
  5,300 draws; this run drew some 7,000: not the same scene, and what that costs is not measured.
- **The card's gains since 19/12 do not show live.** The same method gives 29.3 for the run with rays of 19/12, which still had the dear decal program and the
  alias copies through a buffer (some 2 ms in the replay). One run each, another build profile, camera paths not checked. Looked into: the run had the replay's translations, and that pair of runs
  cannot say whether the gain is there ([findings-live-programs](findings-live-programs-2026-12-23.md)).
- The flight line's "card 44 to 52 ms" is not busy time: a stamp without a start counts from the hand-over, so the backlog is in it twice.
- **What makes p95: single long frames, not a slow stretch.** 29 of 467 frames are over 38 ms; 12 of them are followed by one under 25. In seconds with more long
  frames the card stands idle more (r +0.67 to +0.75), so the delay is on the processor's side (inferred). 41 of the street's 66 long frames came after the
  record ended: no name.
- Named: a shared buffer that took the driver 28.9 ms (in the frame of 59.0) and a ray-tracing buffer of 37.7 (in the one of 56.7); 19 slow creations of one 32 MB
  upload buffer on a title thread (5 to 25 ms each, effect on frames not shown); the landing's gathering before the fetches, 6.9 to 2.9 ms a frame in the first
  seconds of the world, 1.1 to 2.5 after.
- **The title's jobs are the title's own work.** Of some 122 to 127 thread ms, waits in our fault handler are about 8.7 on the pools; the recorders wait 18.6 more
  there. Fewer such faults moved the frame by 0.0 before (`NATIVE_RING`), so nothing is promised. The slices' inner functions were not named: a "0" in the facts
  the reader takes only as "0x0", mended in the notes' folder.

**16.67 is not in reach with what is known.** The card would have to lose 12.4 ms of 29.1; what is confirmed and not yet in is 1.3 (the geometry's work by compute).

## What the way there taught

- **A task of the scheduler is born slow.** `schtasks` gives priority 7: below normal for the processor, low for the disk and for memory, inherited by all it starts.
  The preload of this run stood for over ten minutes that way and takes 4 s at normal priority with its store on a sound disk. `capture.sh` started from a
  shell without a desktop did the same to the game; it now uses `scripts/capture/desk.ps1`. The runs of 19/12 above were started from the desktop itself.
- **Where the driver's store lies matters.** On this PC the system disk answered 4 KB reads in 8 ms (p95 260) after months over its temperature limits; the
  other disk takes 0.08. It comes and goes: twenty minutes later the same disk read in 0.17 (p95 0.33), and copied 10.5 GB at 54 MB/s. The store of a program can be put elsewhere with a junction in `%LOCALAPPDATA%\D3DSCache`: the runtime follows it.
- `capture.sh` refuses a window that cannot fit before it opens the game.
