# The recorded frame and the added card work, corrected (19 December 2026)

RTX 4070 SUPER, Ryzen 9800X3D, Series X, 1440p output, DLSS Performance, no frame generation.

## What a recorded frame was missing

A replay of a frame recorded today took 16 ms of card a frame where the game has 28, and its picture was still the recorded
bytes. DLSS is not run again by a replay, so its output in the capture stands in the picture whatever the frame does: with no
indirect call at all the picture is the same bytes. **An equal picture does not show a capture is faithful.**

Two kinds of memory read zeros, and with them the culling, the streamed geometry and the constants: 91 to 96 % of the indirect
calls ran nothing.

| Memory | Why | Now |
|---|---|---|
| the title's heap part on the card (`VICTORY_NATIVE_R2`) | a reserved buffer made before the hooks: no heap properties to ask for | the switch is off while `VICTORY_RECORD` is set |
| streamed geometry (`sparse.rs`), textures made level by level | `CreateReservedResource` was not recorded | taken in when made, as one whole in the card's memory, with its contents |

With both, the same street takes 26.6 ms a frame in the replay against 27.8 live (ray tracing off), the costliest programs
agree one by one (1.30 and 1.20, 1.28 and 1.16, 0.34 and 0.40 ms), and loops after the first no longer lose the device. Check a
new capture that way: `--timing detailed` against a run with `TIMING=lite`, and the `verdict:` note (two resources of the swap
chain's size are expected in it).

Recording: `VICTORY_RECORD_STREAM=1 VICTORY_RECORD_FRAMES=2 VICTORY_RECORD_ALWAYS=1 VICTORY_NO_WATCHDOG=1`, a diagnostics build, the
`go` file once the world is drawn. Preload the settings before, without `VICTORY_RECORD`: a preload with it took five minutes.

## The added card work was 1.19 ms, not 4

`VICTORY_BURN_CARD` was written down as about 4 ms of the drawing queue. Timed alone with timestamps it is 1.188 ms. The slopes
taken from it are three and a half times too small, and "the card is no longer the wall" (dp1) does not follow from them.

In-run A/B of 17 pairs of 2.2 s (`scripts/lab/lab.py`, ray tracing on, camera turning):

| Added | p50 | p95 |
|---|---|---|
| 1.19 ms of card | +1.13 [+0.59, +1.56] | +2.11 [+0.27, +4.14] |
| about 2 ms of the submitting thread | +0.04 [-0.31, +0.38] | +0.67 [-2.25, +3.26] |
| 70 ms of list threads, all together | +0.94 [+0.40, +1.48] | +6.45 [+3.06, +8.61] |

So a millisecond of card is about one of the frame. List-thread time is worth 0.013 ms of p50 and 0.09 of p95 a millisecond, if the
slope holds downwards (not shown).

## A wave with no lane left walks the whole program

A wave64 program made as pairs whose early-outs the paired form cannot make was translated without them
(`ir::without_early_outs`): every wave walked the whole body with EXEC clear. The hair shadow mask (over 5,000 console
instructions, one dispatch over the screen) cost 3.3 ms a frame that way. Each early-out is now one exit of the whole console wave
(`with_early_exits`, `VICTORY_PAIRED_EARLY_EXIT=0` the way back): the console's own condition, over both halves.

Replay, three alternating runs an arm: 57.8, 57.8, 58.3 to 51.9, 52.4, 51.8 ms for two frames, 3 ms a frame. The picture is the same
bytes. The program's own outputs differ between any two runs, with or without the exit, since it takes pages in the order its
waves arrive; the 4x4 blocks of its mask are the same set in five runs of both arms. It is the one program of 1,385 of the
frame that changes.

## Rejected

- **Draws merged into one `ExecuteIndirect`, for the card's sake**: slower at every count tried (a compute record 43 ns alone, 138 to 683
  merged; a mesh record 8 against 24 to 29). It would only save CPU.
- **Work graphs for the empty calls**: at 0.12 to 0.27 microseconds an empty one the bound is 0.3 to 1 ms, less what a graph costs.
- **A 30 fps lock in the test runs**: none. Intervals spread from 12 to 60 ms, 5 to 10 % lie within 0.7 ms of 33.3, and a run without
  draws holds 60.

## Recorded frames in one command, and what it answered the same evening

`scripts/lab/frame.py <name> --b shaders=<folder>` (or `exe=`, `arg=`, `VICTORY_X=v`) runs the recorded frames of
`lab\frames.txt` with the sides in turn and ends in one line: the difference in ms a title frame, the spread of a side's own
runs, and whether the picture is the same; `--outputs` compares every texture the frame writes, against three runs of the
old side (one pair blamed an innocent change: 60 of 526 textures vary from run to run by themselves). One asker has the
card at a time, in the order asked, behind any game; a process that dies leaves no lock. 35 s an answer.

Street frame of 19/12 (2 title frames, ray tracing off, quick-diag), ms a title frame on the card:

| question | answer |
|---|---|
| the paired form's early exit (`VICTORY_PAIRED_EARLY_EXIT`, on) | -2.9 (28.8 to 25.9), outputs vary no more than the old side's own |
| the decal classification program in the wide form | -1.3 (29.2 to 27.9), outputs the same |
| indirect executions that run nothing (2,538 of 5,400), left out, with their barriers | -0.5: a bound, nothing can be built for it |
| every unordered-access barrier left out (a bound) | -0.6 |
| adjacent barriers merged | -0.1 |
| the views' data declared static (`VICTORY_REPLAY_ROOT=7`) | +0.4, flat |
| mesh programs with several returns folded | 0 |

So what is left of the card's 24 ms is the title's programs themselves, in a flat list: the two largest are 1.3 and
0.6 ms a frame, the rest under 0.6.

The wide form of the decal program needs its digest in the title facts' `emit.wide_kernels`; the tree's `title.toml` is an
approved input by digest and was left as it is.

## Reflex makes the frames uneven

Every run of the Series X profile until this evening asked for `VICTORY_REFLEX=boost`; the player's default is off. Same
executable, host ray tracing, camera turning, in turn, intervals between presents in ms:

| run | p50 | p95 | p99 | above 50 ms | change to the next frame, p95 |
|---|---|---|---|---|---|
| boost 1 | 29.7 | 48.8 | 61.8 | 61 of 1,602 | 34.0 |
| off 1 | 28.4 | 40.5 | 54.9 | 33 of 1,852 | 24.6 |
| boost 2 | 28.9 | 46.2 | 58.8 | 63 of 1,790 | 31.0 |
| off 2 | 28.3 | 39.9 | 53.2 | 29 of 1,885 | 24.6 |

(whole gameplay window; the report's shorter window says p95 48.4 and 45.0 against 38.5 and 39.3.) With it on, the title's
frame clock ticked evenly at 28.5 to 30 ms while the presents of those frames came 17 to 41 ms apart. Numbers of earlier runs
with `boost` are 6 to 8 ms too high at p95 and cannot be set against runs without it. What is left of the unevenness with it
off, the mean of four frames in a row has p95 35, is not explained yet.

## The store Windows compresses

A D3D12 pipeline library holds names; the code lies in `%LOCALAPPDATA%\D3DSCache\<program path>`. `D3DSCache.dll` asks NTFS to
compress that file each time it opens it (513 of 513 files on this PC). Compiled code does not shrink (11.12 GB in 11.09),
and the file comes off the disk at 30 MB/s in 12,000 pieces. After a game nothing of it is in memory, so the next start
measured 10 to 82 ms a load, took the code for lost, and loaded all 11,824 pipelines again: 78 to 314 s.

| Library of 11,824, nothing in memory | per load | whole preload |
|---|---|---|
| store as Windows keeps it | 59.5 ms | stopped at 45 s, a third done |
| the same, uncompressed | 1.5 to 1.8 ms | 8 to 25 s, none loaded again |

The process now declines that one request (`apps/victory/src/driver_store.rs`) and takes the compression off the store it
finds, once. The memory clean before a run is not the cause (1.5 ms right after it).

## The build of the evening against the one it replaces

Both the optimized profile, Series X, host ray tracing, Reflex off, camera turning, 25 s each (21:03 to 21:15):

| build | p50 | p95 | p99 | above 50 ms (whole window) |
|---|---|---|---|---|
| new, 1st | 28.3 | 41.0 | 54.3 | 30 of 1,850 |
| new, 2nd | 27.3 | 37.3 | 44.4 | 29 of 1,981 |
| installed | 30.8 | 43.3 | 54.1 | 39 of 1,731 |

One run of the installed build only, so the gain at p50 (2.5 to 3.5 ms) agrees with the replay's 4.2 ms of card time and p95 is within
what two runs of one build differ by. The preload took 2 s right after a game. The new one ran with the decal program in the title
facts' wide list. RAM 13.1 to 13.3 GB in use in both. The goal, p95 of 16.667 ms, is not met.

## Indirect executions in the replay of r1219/capture-2 (19/12, claude/replay-true, quick-diag, `--args-census`, loop 1)

Question: live indirect 14.4 ms in 5,344 executions a frame (TIMING=lite, lite-a-1219-1652) against 2.3 ms for 5,550 a frame in the replay. Measured: the replay runs 10,150 of its 11,099 executions with no work (91%): the title's mesh executions 2,779 of 2,779, its draws 509 of 509, its dispatches 2,242 of 2,324; the clamped ones (argument buffer a clamp's scratch window) mesh 4,080 of 4,353, dispatch 424 of 432, indexed 540 of 661. The first full frame has no groups at all in any clamped mesh execution; the second has 2,157 with 13k groups (the live clamp counts 20.9k mesh groups a frame). The counts of executions per frame match the live ones (clamped about 2,680, straight about 2,700). The first record of the same places at the start of the frame (the previous live frame's end) is empty in 1,262 of the 2,779 title mesh executions, not in all. Not the cause, each run with the census identical to the digit: `--no-merge`, `--wait-all`, global enhanced barriers around the copies (the first version read legacy states and was checked this way), lists not recorded (0 of 779). The picture does not tell: `VICTORY_REPLAY_X=noind` (no indirect execution at all) gives the same picture bytes as the base (blake3 fc7153803a183f7c), PSNR 34.7 dB against the presented one in both, the difference being the moving car and edges. Per execution the replay costs 0.4 us; the replay of 1203 (exact picture) 1.4 us; live 1.9 to 2.7 us. The chain: the culling's counters are cleared (list 7, submission 2) and the indirect dispatches that fill them (7:95, 7:98) read clamped arguments of [0,0,0], so the draws that consume them read empty; the first word that differs from the live frame before it is #3097 +0x20 (1 at the start, 0 after list 4 command 24). The cause of the empty chain is not found. Loops after the first lose the device with `--no-restore` and with `--no-merge` too, and `--check-written` says everything is put back, so the restore is not it; `--only 300..450` fails, each of its parts alone passes.

**Cause found (19/12, same capture; the fix is built, not yet run on a new recording).** Buffer #201 (182 MB, the native R2 heap on the card's memory, mapped by the CPU) was made by the layer before the recorder's hooks, so the recorder took it in as a swap chain buffer (`Recorder::resource`): no contents in the snapshot, no CPU writes kept. In the replay it holds 55k nonzero words of 45.6M, and every input of list 4 command 24 read from it (12 ranges) is zero at the start and just before the command; the culling's counters therefore stay zero and the indirect calls run empty. The recorder now takes a buffer not seen made in with its heap's properties (a GPU upload heap is a CPU buffer: saved, changes found by hash), and the replay prints a `verdict:` note, NOT FAITHFUL when any buffer has no contents. Loop 2's device loss is not explained by this and is open.

## A replay's own translations are not the player's (19/12, claude/rw-card)

`frame.py` and `victory replay` translate the capture's shaders in the process, with the code's defaults and the translation cache
of the data folder, not with the switches the player's launcher sets (`apps/victory/play-defaults.txt`: `PAIRED_REFUSAL`, `LOOP_LANE_EXIT`,
`MASK_RESTRICT`, ...). Same street frame, same executable, detailed timing, ms of the card for two title frames:

| translations | whole frame | hair shadow mask |
|---|---|---|
| in the process (default) | 57 to 59 | 6.6 to 8.0 |
| `--retranslate` under the player's translator switches, given back with `--shaders` | 52 | 0.29 |

With the player's switches that program is refused by the plain forms and made in the exact paired form with its early exits; the
replay's own run made it in the approximate local-waves form, with no early exit. The 3 to 4 ms a frame the replay "found" in it
(and the -2.9 of the paired early exit above, and a -3.3 measured again here by giving the paired form back) is therefore not in the
player's frame: the cause of the difference (cache key or switches not reaching the in-process translation) was not isolated. To
rank programs or test a translator change against what the player runs:

    set VICTORY_HOST_NVIDIA=1 and the translator switches of play-defaults (not VICTORY_USER_ZERO, which --retranslate refuses),
    VICTORY_GAME_DIR / VICTORY_TITLE_DIR set to this PC's paths, and a cache folder of its own:
    victory replay <capture> --retranslate <folder>        (50 s, 1,359 of the frame's 1,630 programs; the rest are not in the title's files)
    frame.py <name> --both shaders=<folder> --b shaders=<folder with the changed programs>

Ranked that way (two title frames, detailed timing, ms): the two heaviest programs are 2.6 each (screen-tile programs of 8x8 and
8x4 threads, one in the paired form), then four mesh and pixel pairs at 1.1 to 1.5, a decal trail program in the wide form at 1.2,
and a tail of hundreds of programs under 0.75 that is 58 % of the frame; dispatches and indirect dispatches average 4.3 us a
command. Tried on that baseline: the paired form for the wide-form decal program (+3.1 ms, picture different): rejected;
`VICTORY_PAIRED_LANES=1` for the whole frame (122 programs change, +3.9 ms before this correction was known): not repeated.

## Seven rewrites in one go (19/12, night; compiled and unit-tested, frame time not measured)

Estimates below are counted from the code, thread time a frame, none from a run.

| Part | What changed | Switch back (`=0`) | Estimate |
|---|---|---|---|
| View records | a line each, read without the registry's lock; 32,768 decoded shapes kept | `VICTORY_VIEW_LINES` | 1 to 2 ms |
| Constant fills | fills that follow each other are one copy; one lock a fill | `VICTORY_CARD_FILL_MERGE` | about 1 ms |
| Submission | one asking over the union of ranges; the last refreshed copy is remembered | `VICTORY_ASK_UNION`, `VICTORY_ADD_MEMO` | 0.3 to 0.4 ms |
| Landing | guards of touching pieces opened together; counters once a job; touching fetches joined | `VICTORY_LAND_OPEN_AHEAD`, `VICTORY_LAND_TALLY`, `VICTORY_FETCH_JOIN`, `VICTORY_RELAY_FLAG_KEYS` | 1.5 to 4 ms |
| Streaming | no zeroing before a read or an inflate; one look at the page table a window | `VICTORY_DSTORAGE_LEAN_BUFFERS`, `VICTORY_PAGE_WINDOW_ONE_LOOK` | under the noise |
| The title's waits | nothing to cut: workers sleep without spinning, the fence poll is parked already | | 0 |
| Card programs | nothing found (the section on the faithful baseline) | | 0 |

By the slopes measured before, all of it together is under a millisecond of frame.
