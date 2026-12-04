# Findings of 26 and 27 November 2026

Moved out of [findings.md](findings.md) when it passed the size the policy allows; nothing here was changed.

## In-run A/Bs, uncapped (RTX 4070 SUPER, 2026-11-27)

`VICTORY_FRAME_INTERVAL_US=8333`, 2 s phases, paired by `scripts/capture/abfx.py`
(median of the on-off differences; p90 the same of the phases' nine tenths).

| Switch | Median | p90 | Pairs better | Run | Now |
|---|---|---|---|---|---|
| `VICTORY_PORT_GUARD` | -1.15 ms | -1.05 | 23 of 32 | ab3 | on |
| `VICTORY_WIDE_MORE` | -0.85 ms | -1.85 | 24 of 32 | ab3 | on |
| `VICTORY_HEAPS_ON_CARD` | -1.10 ms | -0.90 | 34 of 45 | nv6 | on |
| `VICTORY_JOIN_BARRIERS` | -0.10 ms | -0.70 | 29 of 49 | nv6 | on |
| `VICTORY_REFRESH_SKIP_INPLACE` | +0.10 ms | +0.20 | 12 of 31 | ab3 | left out |
| `VICTORY_GUARD_LOOK_SHARED` | +0.10 ms | 0.00 | 23 of 49 | nv6 | off |
| `VICTORY_UP_QUEUE` | 0.00 ms | -0.50 | 24 of 48 | nv6 | off |
| `VICTORY_JOIN_MORE` | -0.10 ms | +0.80 | 25 of 45 | nv6 | off |
| `VICTORY_PORT_CBV_CARD` (with `VICTORY_PORT_CBV=1`) | +0.55 ms | -0.30 | 10 of 36 | nv6 | off |
| `VICTORY_BATCH_PAST_WAITS` (with `VICTORY_INDIRECT_BATCH=2`) | -0.15 ms | -0.10 | 18 of 30 | clampab2 | off |

With the first two on, the world's frame stood at 31.5 ms median (nv6), from 34.5 (ab3).
`VICTORY_INDIRECT_BATCH_RUNS` changes nothing for this title: none of its executions has
a count buffer or several records, so it was not merged. The refreshes' wall is the
guards' exclusive lock (9-14 ms a frame over all threads), not the copies (7 ms).

## Calls to the queues, counted and joined (RTX 4070 SUPER, 2026-11-27)

The frame line "queue calls per frame" (`host/sends.rs`) counts them per frame, by which
of the switches below are on. World, uncapped, 30 fps: the title makes 2.0
`ExecuteCommandLists` a frame and the host 2.0 submissions of them (with
`VICTORY_JOIN_PARTS=8`). On the host (direct) queue that is 3.9 `ExecuteCommandLists` of the
submissions (a call for each part joined) plus 1.0 of the list that sends changed copies
to the card, 2.0 `Signal` of fences plus 2.0 of the card's clock, and 1.0 `Wait` (the heaps'
records). Copy queues: 0 to 1.5 of the texture workers, none of the relay's (it waits on
the host queue's fence) or the upload queue. Compute queue: 13 to 18 `ExecuteCommandLists`
and as many `Signal` of the thread that keeps the card awake. The submitting thread makes
about 5 calls and 4 signals a frame, under NVIDIA's ~10, so there was little to join.
Three switches, one in-run A/B (`ecl-1127-0526`, 300 s, 2 s phases, phases 40 to 208, 84
pairs each, noise sd 4-6 ms):
- `VICTORY_JOIN_SENDS`: a submission is one call, the list that sends first, the parts in
  order, the compare last (the numbering of the sends is held until the call).
  Direct-queue calls 4.9 to 2.0 a frame. on-off -0.20 ms median, p90 +1.00, 50 of 84 better;
  from phase 80 -0.15 / +1.00, 38 of 64. The list that sends no longer reaches the card
  while the rest of the submission is prepared, which is the likely cost in the tail. Off.
- `VICTORY_SKIP_CLOCK`: no `Signal` for the card's clock after each send (2 a frame) and no
  wake of its thread; the frame line's idle times stay 0. +0.05 ms median, p90 +0.35. Off.
- `VICTORY_AWAKE_LONG`: the awake thread's lists carry 4 dispatches (compute calls 13.7 to
  3.4 a frame). +0.20 ms median, p90 +2.60, 33 of 84 better: the card is kept awake worse
  with the longer lists. Off.
Frame 31.4 ms, no 0x887A0006, `screen.png` whole. None reaches the 1 ms bar (nor does
joining the calls help the tail), so the calls are not a wall; what the submitting thread
spends is in the preparing, not in the number of calls. Not merged (patch kept outside the
repo, join-sends-a62e01a).

## Helpers at the submitting thread's priority, and mimalloc (RTX 4070 SUPER, 2026-11-27)

Two cheap CPU ideas from a related fork (its pull requests #22 and #11).

**Priority** (`VICTORY_HELPER_PRIORITY`, `cores::Priority`). The thread that prepares
submissions (`victory-submit`) runs above normal; the threads it waits for ran at
normal: the refreshes' pool (`shadow::wide`), the pools of `land` (landing, heap records
and views), `victory-heap-sync` and `victory-aside`. Raised, each runs at the priority
the submitting thread last reported (`cores::note_submitter`, in `Host::submit`), never
above it and never below what it had, and re-checks before each piece of work, so
`VICTORY_AB` flips it inside a run. The list translators and the title's own threads
are left as they are. Run `prio-ab` (diagnostics build, 120 s, 2 s phases,
`VICTORY_FRAME_INTERVAL_US=8333`, other sessions' builds ran during it, which loads both
sides alike):
- `abfx.py --from 50` (phases 50-111): on-off -1.01 ms (median -0.90, sd 2.91, 31 pairs,
  23 better; p90 median -0.60). From phase 98 (the first the script picks, after a slow
  phase): -0.16 ms (median -0.70, 7 pairs, 4 better, p90 +0.30), too few pairs to say.
- Frame p50 34.0 ms over the window (RAM 16.9 GB, 22.4 GB committed, VRAM 9.6 GB), no
  0x887A0006, `screen.png` whole. That is not comparable with the 30.9 ms of the release
  baseline (diagnostics build, another window).
Median and p90 are both better, 23 of 31 pairs, so it is on in `Play-VIctory.cmd`;
the gain is under the 1 ms bar, one run, 16 logical processors where the fork had 12.
Not measured: a release run with it on (the release build reads the switch once).

**mimalloc** (cargo feature `mimalloc` of `victory`, `mimalloc` =0.1.52 with
libmimalloc-sys 0.1.49, MIT, both from May 2026). It sets the global allocator of Rust's own
allocations; the title's memory and our buffer pool are `VirtualAlloc`'d and are not
touched (only `copystat`'s counting allocator uses `std::alloc` directly). A diagnostics
build keeps that counting allocator, so the feature takes effect in a release build only.
Not measured, and so off by default: the one capture (`alloc-on`, release, 90 s) began
its window in the loading screens (the run's steady-state check was fooled by the
first samples; world not yet reached, p50 8.5 ms, 16.0 GB in use) and its numbers say
nothing; the second capture of the pair was not run, by the limit on captures. The fork
reports 24.5 to 26.9 fps and 3 ms less preparing on an RTX 4090 (its own build and
scene). To measure it: `cargo build --release -p victory --features mimalloc`
against one without, two `MEASURE=90 RELEASE=1` captures back to back, p50/p95/p99 and RAM.

## The heap-view pass, looked at ahead (RTX 4070 SUPER, 2026-11-27)

The pass over the heap's buffer views (`draw.rs` `heap_buffer_pass`) is one a frame, on the
aside thread, with three helpers. It looks at the slots written since the last pass plus a
sixteenth of all buffer slots (~9,200 of ~147,000), ~19,700 slots a frame, 4,800 of them left to
a draw's table. Diagnostics build, uncapped, 2 s phases:
- It is parallel already: 41 ms of thread time over 11 ms of wall (3.8 threads). The wait at
  the lists' close was 2.5-3.5 ms a frame here (the 10 ms of the older line is not there now).
- What costs is not the count of slots. ~24 looks a frame take 100 us or more each in
  `HostHeap::mirror` (making a slot): 20-26 ms of thread time between them (~1 ms each), against
  ~2 ms of `buffer_copy` for the whole frame. Most of the pass is those, a few slots a chunk.
  What they wait for is told in the entry below (the slot's lock, not a host copy).
- `VICTORY_HEAP_DRAIN=1` (off by default; changes inside a run with `VICTORY_AB`): after each
  round of the heap-records thread, the slots written are looked at on the aside thread, ahead of
  the pass (`draw.rs` `drain_buffer_changes`). It took 8-10,000 slots a frame out of the pass
  (the pass's changed slots 10,400 -> 1,050; its looking on the wall 10.8 -> 7.2 ms) and left the
  frame as it was: heappass (300 s, 31 pairs) median -0.20 ms, p90 -0.30, 18 better; heappass2
  (300 s, 75 pairs from phase 45) median 0.00, p90 +0.40, 36 better. The slow makes only move
  to the drain and the pass's wait at the close did not fall (2.5 ms both ways). No 0x887A0006,
  the screenshot is whole. Left off; the lead is what the slow makes wait for.

## What the slow makes of the heap-view pass wait for (RTX 4070 SUPER, 2026-11-27)

Diagnostics build (`slowmake.rs`: each make of the pass timed by part, a make of 100 us or
more split among the parts, per frame on the frame line). Capture mirror0, uncapped:
~14,300-15,200 makes a frame, 33-37 of them 100 us or more, 26-31 ms of thread time in those.
- Not a host copy: `copy_buffer`, `card_for`, a pool block made, the lock of all copies and the
  copies of a view's own bytes together are under 0.3 ms of those 26-31 ms. (The first suspect
  was wrong.) `make_twinned` is 1.2-2.1 ms.
- The slot's own lock (`Made::lock`, 512 locks) is 15-19 ms of them, and `note_buffer` 5-6 ms,
  all of it the heap's two locks (the spans of placed textures 2.4, the queue of textures 5.3),
  taken for every slot written or made, with the slot's lock held.
- Who held the slot's lock when the pass waited for it (diagnostics, 20 us or more): the pass's
  own other threads 13-15 ms a frame, the heap-records threads' makes 5-6. The pass takes every
  sixteenth slot a round, in pieces of 256: by `index % 512` they lie on 32 locks, and pieces
  512 slots apart are on the same lock at the same step, so its threads went together and made
  each other wait.
- `VICTORY_MADE_SPREAD=1`: the lock of a slot is a hash of its index. `VICTORY_NOTE_FAST=1`: a
  slot that is no texture's and is in neither the queue nor the spans leaves their locks alone
  (a bit per slot, read without the lock, changed with the structure). Both off in code,
  change inside a run with `VICTORY_AB`. Per frame in the steady phases of mirrorab2, none /
  note / spread / both: makes of 100 us or more 39.4 / 28.7 / 37.4 / 26.5, their thread time
  29.2 / 22.5 / 27.9 / 21.4 ms, the slot's lock in them 17.2 / 14.9 / 14.4 / 12.3 ms.
- Frame (mirrorab2, 420 s, 2 s phases, 24 pairs; a build ran beside part of it, so noisy):

| Switch | Median | p90 | Pairs better | Run | Now |
|---|---|---|---|---|---|
| `VICTORY_NOTE_FAST` | -0.10 ms | -1.50 | 14 of 24 | mirrorab2 | on |
| `VICTORY_MADE_SPREAD` | -0.30 ms | -1.65 | 15 of 24 | mirrorab2 | on |

  `VICTORY_NOTE_FAST` alone (mirrorab, 11 pairs): median -0.10, p90 -0.20, 6 better. A small
  gain, near the noise of 24 pairs; neither is worse in median or p90, and the diagnostics show
  the waiting it was made for shrink. No 0x887A0006, the screenshot is whole. What is left:
  the holders still wait for the queue's lock (2.8 ms of the slow makes) and the heap-records
  threads' makes hold slot locks 5-9 ms a frame; the next step is not to hold a slot's lock
  while those are taken.

## The slot's lock let go of before the queue's locks are taken (RTX 4070 SUPER, 2026-11-27)

`VICTORY_NOTE_AFTER=1` (off; changes inside a run with `VICTORY_AB`): a write or a make of a
slot (`HostHeap::mirror`) keeps its stride and the buffer sets under the slot's lock, and leaves
the note for the texture queue and the placed spans until the lock is let go of
(`note_slot` / `note_queues`). The notes of one slot are applied in the order of its makes: a
ticket per slot taken under the lock, applied in ticket order (`Notes`), so a slot is never in the
queue as an older write made it. Test: `a_later_make_is_not_queued_by_an_earlier_one_applied_after_it`
(red without the wait for the turn).
- Diagnostics (slowmake lines, `VICTORY_NOTE_FAST` and `VICTORY_MADE_SPREAD` on, in-run phases
  of 2 s, slotlock, 300 s): the slow makes of the pass, off / on, per frame: 20-21 ms of
  thread time / 16-17 ms; the slot's lock in them 12-12.5 ms / 5-7 ms; `note_buffer` 2.3-3.0 ms /
  4.2-5.5 ms. The waiting moved from the slot's lock to the queue's locks, and shrank by a fifth.
- Frame (slotlock, `VICTORY_FRAME_INTERVAL_US=8333`, 30 pairs, phases 148-208): on minus off
  +0.38 ms mean, median +0.15, sd 1.09, p90 median +0.45, 12 of 30 better. Not a gain: the
  slot's lock was not what the frame's wall waited for. No 0x887A0006, the screenshot is whole.
  Left off, not merged (patch kept outside the repo, note-after-fddb3c1). The heap pass's wait
  is the queue's and the spans' locks themselves, taken by every
  write and make; the next step would be to shard or batch those, not to move them.

## The texture queue in shards (RTX 4070 SUPER, 2026-11-27)

`VICTORY_QUEUE_SHARDS=1` (off; changes inside a run with `VICTORY_AB`): the queue of textures
picked by index (`TextureQueues`, `descriptor/host.rs`) is 64 queues, each with its own lock, a
slot in the one its hash picks; write numbers come from one counter, so the order the pass
serves slots in is the single queue's. The pass takes its due slots and counts shard by shard
and orders them after the locks are let go of (it held the one lock while it counted and sorted
tens of thousands of slots). Off, every call takes one lock of the whole first, as before; the
slots are in the same shards either way, so the switch can change at any moment and no slot is
lost or doubled. The placed spans are left alone: with `VICTORY_NOTE_FAST` their lock was taken
0.00 ms a frame in the slow makes (only a placed view takes it); the texture queue's was 2.5.
Tests: `the_sharded_queue_serves_what_one_queue_serves` (same order and counts as one queue, the
two ways mixed), `the_sharded_queue_keeps_the_newest_write_of_a_slot` (8 threads on the same
slots: every slot there once, as its newest write left it; red with a counter per shard).
- Slow makes of the pass per frame (shard, 300 s, 2 s phases from 59, 127 / 130 lines, off / on):
  makes of 100 us or more 21.0 / 16.6, their thread time 17.6 / 11.6 ms, the slot's lock in them
  11.0 / 7.0, `note_buffer` 2.7 / 1.0, the queue's lock in it 2.5 / 0.8.
- Frame (`VICTORY_FRAME_INTERVAL_US=8333`, 71 pairs from phase 47; a build of another session ran
  during the measure): on minus off mean +0.02 ms, median 0.00, sd 3.17, p90 median -0.30,
  35 of 71 better (from phase 59: 65 pairs, median 0.00, p90 -0.40, 32 better). No 0x887A0006,
  the screenshot is whole.
- The waiting the shards were made for is gone (a third of the slow makes' thread time), and the
  frame did not move: the pass's wait at the lists' close and the submitting thread are not
  held up by these locks. Left off, not merged (patch kept outside the repo, queue-shards-a6ef2ab).

## What a freeze waits on (2026-11-27)

`VICTORY_FREEZE_MS` (250 ms by default) names each thread's phase while no frame is
presented. In a 60 s capture with builds beside it (14 freezes), the freezes of seconds
came in loading: landing and heap-view jobs making new card memory, `MakeResident` slow
while the PC's free RAM fell to 0.4-5 GiB (commit 53.5 of 61.2 GiB, hard faults); the
submitting thread waits on the heap views and the present waits behind it. Freezes of
250-800 ms were the present waiting for the one before it, with `MakeResident` beside it.
Not the write watch, not `VirtualProtect`. A release run alone (rel-0227, 60 s at the
title's cap) had no frame over 84 ms.

## The buffer pool in release (2026-11-27)

Two release runs, 60 s at the title's cap, a build beside each: `VICTORY_BUFFER_POOL`
0 / 1. Freezes (`VICTORY_FREEZE_MS`) 10 / 7, their total 11.3 / 6.4 s, the worst 5.4 /
3.0 s; the world's p95 52.3 / 50.7 ms, p99 61.0 / 57.3, max 96.3 / 68.9. Its cost: RAM in
use 15.8 / 17.3 GB, committed 20.5 / 22.0 GB, PC memory the card maps 3.9 / 5.8 GB. On
by default in `Play-VIctory.cmd`; one run each, so the RAM figure is the one to confirm.

## Memory by owner, for a PC of 16 GB and a card of 8 GB (RTX 4070 SUPER, 2026-11-27)

The dev PC has 32 GB and 12 GB on the card, and other builds and games ran beside every run
below, so RAM in use moves with what else is running (one release run read 9.8 GB in use,
the next ones 15-17 GB: Windows trimmed the first). Commit (private bytes) and the memory
line hold still. `VICTORY_MEMORY_MAP=1`, two diagnostics runs with the launcher's defaults
(memmap, memmap2): 22-24 GB committed, 15-17.5 GB of it in memory.

| Owner | Committed | In memory |
|---|---|---|
| The title's heaps (console addresses) | 3.1 GB | 1.4-1.9 GB |
| Views of the title's pages, and its page pool (mapped) | 5.3 + 4.0 GB | 3.0-3.6 GB |
| Copies of title memory, the PC's side, blocks of 64 MiB (`VICTORY_BUFFER_POOL`): 67-69 blocks | 4.3-4.5 GB | all of it |
| Command allocators in the driver: 3 reservations of 1 GiB | 1.9-2.1 GB | nearly all |
| Write-combined blocks of 64 MiB (116-122; our upload buffers lie in some, 3.3 GB; the rest are the driver's) | 10.4-11.0 GB | 1.1 GB |
| Process heap segments | 1.0 GB | 0.9-1.0 GB |
| The driver's shader cache and our pipeline library (mapped files) | 4.9 GB | 2.3-2.6 GB |
| Programs and libraries | 0.7 GB | 0.2 GB |

The title's own memory, the driver's files and the title's page pool are 8-9 GB of the
in-memory total and are not ours to shrink. Ours: the copies of title memory (4.3 GB of
blocks for 2.5 GB held: windows 2.0 GB, title buffers 0.5 GB; 1.76 GB free in holes, 237 MB
of that in ranges under 1 MiB, no block empty, so none ever went back), the allocators (the
1 GiB reservations followed the lists alive at once, 680 at most: 268 in flight, 212 held by
the title's lists, the idle ones capped at 128; giving allocators back is in *Measured and not
worth it*), and our upload buffers (list scratch 1.2 GB committed, texture staging 0.7, what a
submission sends up 0.6, of which 1.1 GB in all is in memory). Allocators weigh most in commit,
not in memory: the write-combined blocks are 10-11 GB committed and 1.1 GB touched.

The card at the same time (budget 10.9 GB): 9.2-9.7 GB in use, 6.7-7.0 GB of it blocks of
textures that hold 5.0-5.2 GB (1.5-2.0 GB of holes), 0.7 GB blocks of card buffers, about 2 GB
render targets, DLSS and the rest; and 5.6-6.0 GB of the PC's memory mapped by the card.

Two switches, not merged (patch kept outside the repo, copy-pool-apart-cap-254ff69):
- `VICTORY_COPY_POOL_APART=1`: title buffers' copies (3,700, made all through loading and
  never let go) are cut from blocks of their own, windows' and views' copies, which come and
  go, from the others. In one pool a title buffer lies in nearly every block, so none empties.
  Apart (run memon8, diagnostics): 11 blocks hold the 629 MB of title buffers with 74 MB free;
  but the windows' blocks stay as full of holes as before (48 blocks 3,072 MB, 1,800 MB held,
  1,271 MB free, none empty): the holes are windows that went, not the buffers.
- `VICTORY_COPY_POOL_MB=N`: the windows' and views' pool makes no block past N MB; a copy is
  cut from the holes there are, else it is a buffer of its own that takes its own bytes.
  At 3,072 the pool stopped at 48 blocks (4,288 MB of both pools before, 3,776 MB with both
  switches, the cap not reached by the buffers).

Measured (all with `VICTORY_FRAME_INTERVAL_US=8333`; diagnostics runs 40 s measured, release
runs 180 s):

| Run | Switches | p50 / p95 / p99 ms | Committed | In use (private) | Card |
|---|---|---|---|---|---|
| memmap, memmap2 (diag) | none | 34.0 / 48.0 / 61.5; 32.4 / 50.5 / 55.6 | 22.5; 21.7 GB | 15.0 (9.9); 17.1 (10.8) | 9.5 (+5.9); 9.2 (+5.6) GB |
| memon8 (diag) | apart, 3,072, card budget 7,000 | 31.9 / 38.3 / 48.8 | 19.5 GB | 16.5 (10.5) | 7.4 (+5.3) GB |
| membase (release) | none | 32.1 / 47.6 / 55.9, max 265 | 22.6 GB | 9.8 (6.6) | 9.8 (+5.9) GB |
| memon (release) | apart, 2,048 | 37.6 / 71.6 / 133.2, max 519 | 22.0 GB | 15.2 (9.6) | 9.3 (+5.6) GB |
| memon2 (release) | apart, 3,072 | 33.5 / 52.6 / 66.9, max 1,061 | 22.2 GB | 16.7 (10.7) | 9.8 (+5.3) GB |

Read: the pools shrink as the switches say (above), and commit fell 0.4-0.6 GB in the release
runs with them (22.6 to 22.0-22.2 GB), less than the pools' numbers allow; the allocators and
the driver's blocks do not move. The frame columns are no verdict: the PC paged during the
cap runs (memon: 63,600 pages in a second on average against 3,200 for membase, free memory
down to 1.1 GB; memon2: down to 0.1 GB) because other games and builds ran beside them, and
the run with the cap at 2,048 is the worst of them (p95 71.6 against 47.6 ms), at 3,072 p95 is
52.6 against 47.6 and 50.5 (diagnostics, no switch), inside what the base shows between its
own runs. A second base to pair with memon2 was not run (the capture queue was nine runs
long); no frame cost of the cap is shown, none ruled out. So: both left off, not in
`Play-VIctory.cmd`. A fair frame test is an in-run A/B (`VICTORY_AB=2,VICTORY_COPY_POOL_APART`
moves where the next copies go while the title runs) on a PC with nothing else running; the
cap is read once and has none.

The 8 GB card (`VICTORY_CARD_BUDGET_MB=7000`, memon8, diagnostics): 7.6 GB in use of a 7.0 GB
budget (the textures' blocks went from 6.7-7.0 to 4.9 GB, 3.5 GB held; 6,814 passes made no
textures for lack of room against 4,038), p50 / p95 31.9 / 38.3 ms. The sweep follows the
budget but ends 0.6 GB over it; on a real 8 GB card (some 7.3 GB of budget) that is paging.
That overshoot, and the 1.4 GB of holes in the blocks of textures, are the next thing for the
8 GB card.

What would take the game to 16 GB is not in these pools: 15-17.5 GB in memory carries 8-9 GB
of the title's and the driver's, and 2.5 GB of copies that exist because the card reads the
PC's memory over the bus. Windows in place (`VICTORY_PORT_POOL`) added commit when it ran. The
allocators weigh most in commit (the write-combined blocks), not in memory.

## Fewer argument-clamp passes (2026-11-27)

What ends the argument clamps' passes (diag build, gameplay, `VICTORY_INDIRECT_BATCH=2`,
frame line "clamp passes ended"): 130 passes a frame, of them 83 a title barrier that waits
after dispatches (all enhanced barrier groups; none that waits for nothing), 15 an
execution that follows dispatches with no barrier between, 26 a record the pass cannot take
(not one of its four copies, or its table is full; half of those after dispatches), 6 a
draw that stores; copies 1, list ends none. A barrier on textures only is 12 of the 83
and does not make buffers visible. A switch tried on a branch (`VICTORY_BATCH_PAST_WAITS`, not merged) left a pass open past
barriers that cannot show it the arguments (textures only; buffers that do not overlap the
four copies the pass reads; no wait): 130 to 94.5 passes a frame (barriers 83 to 24; the
refusals rise to 30, as passes now live longer). In-run A/B (clampab2, 30 pairs): -0.15 ms
median, 18 pairs better, sd 0.70: inside the noise, not the 0.7 ms the passes' ~20 us each
would give. No 0x887A0006, the screenshot shows no artifact. Not merged. What is left to
attack is the refusals (a pass that takes more than four copies or 256 jobs) and the
24 barriers on the arguments' own buffers.

## The submitting thread (RTX 4070 SUPER, 2026-11-26)

At the title's 30 fps cap the frame is the one thread that prepares and sends the
title's submissions: it works 31-39 ms a frame, and past 33 ms the title waits at the
present (up to 12 ms). That is the p95. Its parts (frame line "preparing per frame"):
write watch 3, title bytes under flights' writes 3, lists' steps 13-24 (refreshes 8-17 on
the threads beside, half of it copying bytes that changed, a quarter finding that nothing
did, a quarter locks and the kernel), copies in the card's memory 4-5, planning steps on
the card 3, sending 1.

What helped:
- Idle host lists kept under memory pressure (`list::idle_list_budget`): at 32 the pool
  let some 750 lists a second go and made them anew with their budget and batch buffers,
  each waited for until mapped (2,000 buffers a second); the driver kept what they held
  anyway. p95 53-57 to 46.8 ms, p99 62-65 to 53.8 ms; lists alive at most 1,124 to 682.
- Thin LTO and one codegen unit for release builds: p95 2-3 ms lower (two runs each).
- `VICTORY_PORT_POOL=1` ran in game for the first time: no device removal, 628 windows in
  place in 256 regions; not placed: 3,755 views of more than one place, 3,338 views that
  hold a part, 1,434 over the 256 regions. p95 49.1 ms, within noise.
- Then with the page pool arranged in section order, holes committed in our views and
  2,048 regions (a branch, dropped): 3,676 windows in place (366 MB), but the refreshes a
  frame stayed (12,261 against 12,278), p95 40.2 against 40.0 ms for the base the same
  hour, 260 MB more commit, and one run stalled 2.5 s under host memory pressure. Windows
  in place do not take work off the submitting thread.

- Refreshes told from each copy's last answer (`VICTORY_REFRESH_MEMO=1`, off by default;
  run memo-ab2, 20 paired 2 s phases past 80 s, `VICTORY_FRAME_INTERVAL_US=8333`): of
  ~17,000 spans a frame the memo told 92 % known to copy nothing, and the threads'
  questions fell from 9.0-9.5 ms to 0.5 ms (all threads); but asked on the submitting
  thread they cost it 1.9 ms, its wait for the threads fell only from 8.2-9.0 to 6.4-7.2 ms,
  and the frame stayed (39.9 off, 40.4 on, median of pair differences 0.0). What the
  threads' work waits for is the refreshes that copy (15 ms summed, ~990 a frame, 45-50 MB),
  the longest single one 4.6-7.5 ms, and the guards (3-5 ms waiting for their lock, 3.5 ms
  changing protections). The branch then asks large flushes' memos on the threads and
  can give long spans first (`VICTORY_REFRESH_BIG_FIRST=1`); not measured yet.

## What the submitting thread waits for in a flush (2026-11-27)

Timeline of 3 frames (diag build, `TIMELINE=1`, run tl0), 232 flushes that spread over the
threads, 8 pool threads each: of their 797 ms of capacity, 45 % in a job (waits inside
included), 23 % in flushes they never joined, 15 % joined late, 16 % idle at the end. The
submitting thread is idle 38 % of the flush (waiting for the last job), copies itself 26 %.
The median flush is 94 us, the slowest ten (of 273) are 29 % of the wall, up to 5.4 ms.
What those few do: one job alone (a refresh in a lock, or in the kernel, with every other
thread done): lock waits inside refreshes are ~20 % of the refreshes' time (`Asking::hold`
7 ms, a copy's lock 7 ms, the nested split's join 6 ms, guards 2.5 ms, of 145 ms over the 3
frames); the title thread's `VirtualProtect` of a 64 KiB block took up to 6 ms (102 calls,
38 ms) beside them; and the PC was paging (5-25 thousand pages in a second, 3 GB free) during
the run. First thread to join the work: 10 us median; the later ones 150-770 us.

`VICTORY_REFRESH_WARM=1` (off by default; `VICTORY_REFRESH_WARM_US`, 400): the pool's threads
are woken and spin until the submission's planning gives them the flush. Timeline with it
(tl1): joined late 119 -> 86 ms, never joined 182 -> 149, flush wall 99.7 -> 94.7 ms. In-run
A/B (`VICTORY_FRAME_INTERVAL_US=8333`, 2 s phases):

| Switch | Median | p90 | Pairs better | Run |
|---|---|---|---|---|
| `VICTORY_REFRESH_WARM` | -0.10 ms (mean -0.14) | -0.40 | 29 of 57 | refab |
| `VICTORY_REFRESH_WARM` (beside the next) | -0.25 ms (mean -0.20) | +0.55 | 13 of 24 | refab2 |
| `VICTORY_REFRESH_BIG_FIRST` | 0.00 ms (mean -0.08) | +0.60 | 10 of 22 | refab2 |

Within noise; no 0x887A0006, the screenshot shows no artifact. Not merged (patch kept outside
the repo, refresh-warm-0b6982c). Waking the threads
is ~5 % of the flush; the rest is the few long jobs. Not tried: a flush that does not wait
(its copies are read by the next title write, copy, run or shader write, which come at once in
most lists), and cutting the locks' waits (`Asking::hold`: spans of different copies that
share a 64 KiB page ask one after the other).

What the log of run fg1 (RT on, open world) says of the front (2026-11-27, read, not run): the
title's bytes under flights' writes (4.3 ms) is the merge, not a scan: finding copies in the
lists' refreshes is 0.34 ms of it, so indexing the scan cannot give the 4 ms (`VICTORY_UNDER_SPREAD`
is the unmeasured switch for the merge). Of the front's 9.6 ms, 7.7 is the wait in the threads'
work and ~1.6 the serial planning; telling the 92% known costs 8.6 ms on the threads together but
the memo (ab3/ab4, on) left the thread's wait at 8.4-9.8 ms, so the wall is the copying spans.
`VICTORY_REFRESH_HOT_FIRST=1` (off) starts the spans whose copy took 64 KiB or more at its last
refresh first (`Shadow::heat`); not measured in game.

## Fewer protection changes in the write watch (RTX 4070 SUPER, 2026-11-27)

The lock waits in a flush trace back to `VirtualProtect` (the address space's lock, alone): a
frame has ~256 write faults, each opening one 64 KiB block with a call of its own, and the
refreshes make the same ~257 blocks read-only again (5-7 ms a frame of all threads, with 90
askings a frame that spend 2.5-2.8 ms in it while they hold their range, which is what the
spans of other copies on the same page wait for in `Asking::hold`: 3 waits, 0.9 ms a frame of
all threads). Two switches, both off:
- `VICTORY_OPEN_AHEAD=1` (`VICTORY_OPEN_AHEAD_BLOCKS`, 8): a fault in the block after one a
  fault opened in the last 20 ms opens the next guarded blocks too, with one call. They count
  as written at the next asking (as a block that rests), so nothing is missed; the cost is
  a copy of blocks the title did not write. Only blocks of one view of their page. With it
  on, 65-88 blocks a frame were opened ahead, yet the frame line's faults did not fall (246 a
  frame in the seconds with it, 205 in those without; the scenes differ): the run stops at the
  first block shown at two addresses (904,510 guarded blocks had other views since the start)
  or not guarded.
- `VICTORY_COVER_RUNS=1`: the other views of a run of guarded blocks are made read-only with
  one call for the blocks that follow one another, not one for each.

In-run A/B (`VICTORY_FRAME_INTERVAL_US=8333`, 2 s phases, 300 s, run locks; another build ran
on the PC during it):

| Switch | Median | Mean | p90 | Pairs better |
|---|---|---|---|---|
| `VICTORY_OPEN_AHEAD` | 0.00 ms | +0.08 | -1.40 | 12 of 26 |
| `VICTORY_COVER_RUNS` | +0.20 ms | +0.31 | +0.20 | 11 of 25 |

Within noise (sd 1.4-1.6 ms), the second one on the wrong side. No 0x887A0006 (the screenshot
not looked at). Left off and not merged (patch kept outside the repo, open-ahead-cover-runs-9adf9f8). The tests only prove the blocks written are told as written (a regression
test goes red for the semantics, not for the number of calls). What is left: the faults on
blocks shown at two addresses (`open_given` leaves the other view read-only and not clean, so
neighbours with views need their views' claims, tried), and the hold of `Asking` itself, which
waits for `guard` and its protections, not for a wake-up (spinning before the condition was
not tried: the waits average 0.3 ms).

## The end of a submission on a thread of its own, again (RTX 4070 SUPER, 2026-11-27)

The two-stage pipeline that was dropped twice (`VICTORY_SUBMIT_PIPELINE`: the line's thread
prepares a submission, a thread of its own does the copies in the card's memory, the wait for
the heaps' records and the sending, while the next is prepared) was put back on today's main
and measured again, now with the frame line's waits by reason. Switch on, in-run A/B
(`VICTORY_AB=2,VICTORY_SUBMIT_PIPELINE`, `VICTORY_FRAME_INTERVAL_US=8333`, 2 s phases):
- pipe1, one submission finished at a time (the old design): from phase 80, on-off +0.44 ms
  mean, median +0.50, p90 -0.60, 14 of 64 pairs better (from phase 179: +1.06 / +0.35, 14
  pairs). Frame p50 31.4 ms.
- pipe2, up to two handed over and not done (`VICTORY_SUBMIT_PIPELINE_DEPTH`), a submission
  waiting only for the newest of them that holds what it needs: from phase 80, mean -0.83 ms
  (sd 5.1, a build ran beside it), median +0.35, p90 -0.60, 26 of 80 pairs better; phase
  medians 31.2 off, 31.4 on. Frame p50 31.5 ms.
No 0x887A0006 in either, the screenshots are whole. No gain in the median.

Why, from pipe1's frame lines (a frame has 18 submissions here, not 2: the host's 28 lists
are 18 sends, 10 of them joined into others): the finishing thread works 8.4-9.1 ms a frame, and
only 3.1-3.8 ms of that runs beside the next submission's beginning. The line's thread waits
3.9-4.9 ms for it a frame: a shader write of the same range 4.0 times a frame (0.9-1.5 ms), a
read of what it writes 1.0 (0.6-0.9), a refresh under its writes 0.6 (0.2), the line with nothing
free to run 15 (1.5-1.9, mostly the title not having given more), a present (0.25), and at each
handover the wait for the thread to take the lock (1.3-2.0 ms). Beginning's own parts do not
shrink (steps 12.9 on and off, write watch 3.0, title bytes 3.5, planning 3.0) and the line
thread works 30.3 ms on, 30.1 off: what it hands over comes back as waits. Depth 2 removes the
handover wait and not the others (the line's waits 3.0 ms a frame, overlap 0.7), and the median
stays. What blocks is real: a submission's declared shader writes are ranges of the copies'
shared `pending` lists and the flights' declarations, and the heap's refreshes span them, so
the next submission cannot declare, refresh or read where the one being finished writes until
that is in the line; the world declares the same big ranges in nearly every submission.
Not merged (patch kept outside the repo, submit-pipeline-depth-451e197; its ordering tests, 9
in `host/pipe.rs`, pass). What would have to change for a gain is the per-copy state a
submission declares into, to be per submission, so that two can be prepared whole beside each
other; the present's own submission also drains the pipe, so the last of each frame's
submissions never overlaps.

## The end of a submission on a thread of its own, declared writes per submission (RTX 4070 SUPER, 2026-11-27)

Were the waits real hazards? From the code: not the shader write declared over the same range
(4 a frame, 1.2-1.8 ms). `Shadow::writing` is bookkeeping of the copy (the range in
`pending`, counted for the submission in `flights`, the snapshot of the parts no earlier
range holds), done in stage A in submission order, and made for several submissions to
declare one range at once, as flights do while the landing thread works (`Flights::done`
frees a range when all that declared it are copied back; there is a test for it). The end
of the one handed over writes only ranges it declared. So that wait needed no per-submission
copy of the state. Nor was the refresh under its writes (0.6 a frame): a refresh leaves what
is declared alone, and only the title's bytes put in beside the writes
(`merge_under_writes_with`) compare title memory with the copy's reference (snapshot, or the
CPU's side of a copy in the card's memory), which the end of the one handed over fills first
(`placed_copy`, the changed ranges taken), at its start. What stays real: a read of what it
writes (1-4 a frame), a step that writes title memory, and a CPU read of what a copy done on
the card writes.

`VICTORY_PIPE_DECLARE=1` (off; needs `VICTORY_SUBMIT_PIPELINE=1`): the declared writes go
beside the one handed over, and a refresh over what it writes waits where it matters, before
the title's bytes are put in (`pipe::before_merge`, until the end of the one handed over has
filled the references, `references_done`; 0.15 ms a frame), not at the beginning. Tests: 3
new in `host::pipe` for the verdicts and the milestone, one in `shadow` (title bytes under
writes find nothing to send after a copy at its place, and take its bytes for the title's
before it, which is why they wait).

In-run A/B (`VICTORY_AB=2,VICTORY_SUBMIT_PIPELINE,VICTORY_PIPE_DECLARE`, 4 combinations in
turn, `VICTORY_FRAME_INTERVAL_US=8333`, 2 s phases, 37 cycles from phase 48; another build ran
beside it, sd 4.2-5.3 ms). Per frame on the frame lines of each combination's last second:

| | Line thread works | Handed over, overlap | Line waited for the end | Waits: write, refresh, read |
|---|---|---|---|---|
| Off | 33.0 ms | - | - | - |
| Pipeline | 31.4 | 18.1, 1.0 ms | 4.9 ms | 1.19, 0.36, 0.95 ms |
| Pipeline + declare | 31.7 | 18.0, 1.6 ms | 4.3 ms | 0, 0.15, 1.76 ms |

| Pairs | Median of medians | Mean | p90 | Better |
|---|---|---|---|---|
| declare on, in the pipeline | -0.30 ms | +0.46 | -0.70 | 21 of 37 |
| pipeline + declare, off | -0.10 | -0.60 | -0.60 | 19 of 37 |
| pipeline, off | +0.30 | -1.06 | -0.50 | 12 of 37 |

No 0x887A0006, the screenshot is whole, frame p50 33.2 ms. The waits for writes and refreshes
are gone and the overlap grew from 1.0 to 1.6 ms, but the waits move to the reads (the same
submissions then stop at a read of what the one before writes: 1.0 to 1.8 ms) and the line
thread's work does not fall (31.4 against 31.7). Within noise. Not merged (patch kept
outside the repo, submit-pipeline-declare-af8c97b, on top of main af8c97b with the pipeline
in it; Play-VIctory.cmd unchanged). What is left is the reads: the world declares whole
heaps written (a root view has no size), and a read of title memory anywhere in one waits for
the one before to land; what would help is shaders' declared ranges known to the byte, not the
copies' state.

## DLSS Frame Generation through Streamline (RTX 4070 SUPER, 2026-11-27)

`VICTORY_FRAME_GEN=1` (off by default; `src/fg.rs`, `src/streamline.rs`, SDK 2.14.16 from
NVIDIA-RTX/Streamline's release page by `scripts/streamline/fetch.sh` into
`third_party/streamline`, `VICTORY_STREAMLINE_SDK`) puts Streamline's proxy of the DXGI factory
under the presenter's swap chain (manual hooking, the device and queue stay native), sends the
title's depth, motion vectors and camera (fov, planes, jitter, cut: from the FSR dispatch, not a
fixed value) for the frame whose present follows, the scene and the interface as two planes, and
Reflex's markers and sleep around Present. NGX is started first, in Streamline's folder, so that
DLSS Super Resolution and DLSS-G share one NGX.

One capture, FG on (`MEASURE=90`, `VICTORY_FRAME_INTERVAL_US=8333`, release; the off numbers are
main's: p50 30.9 ms, p95 44.5, p99 52.5; a build of another session ran during the measure):
- Rendered frame p50 35.0 ms (28.6 fps), p95 46.0, p99 58.3, max 495.5 over 2466 frames. VRAM 9.1
  GB dedicated, +6.3 GB of PC memory mapped. No 0x887A0006. No crash.
- Streamline started, DLSS-G supported (driver 621.24, Ada), constants and tags accepted, mode on
  for every present of the world (and off in the load and the menus, which have no upscale to
  tag).
- Presented rate: not measured. Streamline logged "DLSS-G disabled: window not focused" at the
  first present with it on: the window of a capture is not in front (the screenshot shows another
  window over it), so no frame was generated and the 28 fps shown are the rendered ones. The
  generated frames cannot be seen by the capture script's stats (they count the host's presents);
  the layer's own line (`frame generation: N frames shown a second for M rendered`, target
  `victory_gpu::frames`) counts DLSS-G's `numFramesActuallyPresented`.
- Rendered p50 +4 ms against main with generation not running: not explained (one run, a build
  beside it, Reflex's sleep and the proxy swap chain's own present are in the path); not a gain.
- DLSS-G reported `numFramesToGenerateMax` 1 on the 4070 SUPER when asked before it was on (read at
  runtime; 2 is expected on Ada once on).
- Seen in Streamline's log: the tagged depth is cloned with an alignment it overrides (harmless);
  the interface plane is not the back buffer's size, so the planes are not tagged (the
  interface would be interpolated with the scene) and the warning now prints both sizes.
- Latency, artifacts and ghosting: not judged (no frame was generated in the one run).
Not on in `Play-VIctory.cmd`. Next: a run with the window in front (the script's AppActivate comes
mid-measure; a focused window or a full-screen game would do), and the interface plane's size.

## The title's button prompts are drawn as meshes, not textures (2026-11-27)

Looked for the pad-button icons (A, B, X, Y, bumpers, ...) among the
textures the title uploads, to draw keyboard keys over them. There are none.
`VICTORY_DUMP_DETILED=<folder>` (diagnostics builds) saved the first level
of 19,305 distinct textures from the start to about a minute in, all
formats a sprite sheet would use (BC1, BC3, BC7, R8G8B8A8 and R8/A8), and
none holds a button icon: the white-and-outlined 64x64 BC7 sheet is the
phone's and the map's (blips, apps, emoji), the R8 font atlas is a signed
distance field of a Helvetica-like face, not the prompt font.

Frame 145 of the account screen ("SELETOR DE CONTA (Y) PLAYER (A)", frames
128 to 175; `VICTORY_CAPTURE_FRAMES` with `VICTORY_DUMP_TARGETS=1` and the
ops listing) says why: the prompt's text and its button icons are indexed
meshes of 1,700 to 4,400 indices a draw, with one vertex shader, one pixel
shader that reads no texture, a 1,536-byte constant buffer a draw (colour
in it) and alpha blending. The letters and the circle with the letter cut
out are tessellated outlines made on the CPU, so there is no pixel to change.

What a keyboard prompt takes instead: find the CPU code that makes the
button's outline (it picks the glyph by the pad button), or replace the
mesh a draw reads by its vertex and index data (the format is in the
vertex shader's input; the draw's constants carry the colour and the
transform). The second is done, see the next section. `KEYS` and `keycaps()` in
`crates/victory-hle/src/modules/gameinput.rs` hold the key for each
control, and `victory_gpu::set_key_caps` hands them to the GPU layer.

## A cold start's pipelines, in the order the picture needs them (RTX 4070 SUPER, 2026-11-27)

Report: indoor light "takes forever to generate", keeps improving for minutes, too dark, flickering.
The diagnostics logs show "dropped N without a host pipeline (M being made)" with M at 550-700 and
only 0 some 3-4 minutes in. What M is, and when it matters:

- **Warm launches** (the library of the host's pipelines has them: 40 runs of the day, 2,500-2,900
  shader cache hits, `made=0 loaded=2594`): M is the early list handed to the workers, not draws
  waiting. It reaches 0 at 70-90 s (the world's first frame is at 40-60 s), and the draws dropped
  for a pipeline being made are 0.8 a frame (run mirrorab2); the other ~250 a frame are the passes
  left out on purpose without rays. Not the cause. (A translator hash that moved with the code of
  most shaders as it was, run nv6: 0 of 2,906 translations from the cache, 1,729 pipelines
  loaded, 726 made: 340 ms a frame waiting for 10 s, 295 draws a frame dropped at the first frame,
  none 25 s into the world.)
- **A cold start** is the report: the first launch after a build that changes what the library and
  the translation cache are keyed by (the translator's hash in `build.rs`: `victory-shader`,
  `Cargo.lock`, `shader_cache.rs`, with the code of most shaders changing, or a new driver). Made
  by copying the cache folder without `shaders/` and `host-pipelines.bin` (runs pso-cold, -fix,
  -fix2; MEASURE 60, a build of another session in the way of each): the world ran at 3.5 fps from
  its first frame to past 103 s, near black (mean luma 0.004-0.13, 95th percentile at most 0.24;
  a lit picture, 95th percentile 0.46, first at 105 s), with 1,318 draws a frame dropped for want
  of a pipeline at the worst. 586 pipelines were still queued at 103 s; made at 12-14 a second.

Two things were wrong, both in `pipeline/make.rs`:

1. The 8 workers were not all working. The new diagnostics line `host pipeline queue` says it: 2
   workers busy and 1,388 early pipelines waiting in the "slow" lane (those that took a second or
   more in any run, the longest seen kept: 1,731 of the 3,068 on the early list, the longest 56 s,
   the median 3.2 s) through the 30 s of loading, in menus, when no draw asks for anything. The
   lane was a quarter of the workers (2 of 8) so that a cold start's compiles of tens of seconds
   do not hold every worker when the world starts (run shaders-1). What that needs is a few
   workers left free for what a draw asks for, not six asleep: all but two now
   (`VICTORY_PIPELINE_SLOW_RESERVE=2`; `=6`: as before), and the old two while less than 4 GiB of
   the PC's memory is free.
2. The order. Requested pipelines were made in the order of first use, and a frame's lighting,
   probes, air and post-processing are compute programs recorded after the geometry: behind some
   thousand material pipelines they came last, and what a cold start showed for 40 s was the
   geometry with no light on it. Requested compute programs now go before the other draws'
   pipelines (after the passes over the screen; `VICTORY_PIPELINE_COMPUTE_FIRST=0`: as before).

And a smaller one: while a draw waits in vain (100 ms or more, or the frame's half second spent)
the workers run a step above the lowest priority and up to six more wake while 4 GiB are free
(`VICTORY_PIPELINE_BOOST=0`, `VICTORY_PIPELINE_EXTRA=<n>`): the title's threads wait for them. The
extra ones were mostly kept asleep by the memory check (the PC had 3-4 GB free: 14 workers busy
once, 8 after).

Three cold starts from the same early list (draws a frame dropped for a pipeline being made: the
log's line for each 5-6 s from the world's first frame):

| | before | compute first + boost | + slow reserve |
|---|---|---|---|
| lines, in order | 253, 1318, 1054, 615, 460, 659, 424, 532, 71, 140, 17 | 252, 1047, 329, 327, 192, 55, 13, 1, 6, 15 | 207, 178, 104, 61, 0.2, 6, 0.5 |
| sum / peak | 5,542 / 1,318 | 2,237 / 1,047 | 555 / 207 |
| below 1 a frame | past 113 s (57 s after the first line) | 97 s (40 s after) | 90 s (28 s after) |
| fps | 3.5 until past 103 s | 4.8 at 85 s, 31 at 118 s | 19 at 84 s |
| lit picture (95th percentile over 0.45) | 105 s | 64 s | not looked at |

One run each; the scene's own time passes slower at 3.5 fps, so pictures at one time do not match
between runs; the frame lines are the comparison. The early list's backlog is not what changed: 74
to 460 pipelines were still queued at 120-210 s in each, ones no draw has asked for yet.

Not verified: a warm launch with the new queue (no capture was left; the early list now takes 6
workers instead of 2, which should end it sooner, and it needs none of the boost), the scene's
light once every pipeline is made, and whether the stand-in is too dark (no run with the title's
own rays at the same moment to hold it against; `VICTORY_AMBIENT` is the share of the estimate,
0.8 in `Play-VIctory.cmd`, the others are in `ambient.rs`'s header). `VICTORY_CAPTURE_EVERY=<s>`
(diagnostics) saves the first frame after each multiple of that many seconds since the start: the
light at fixed times.

## Button prompts for the device in use (2026-11-27)

`VICTORY_PROMPTS=auto|xbox|ps|keys` (`crates/victory-gpu/src/prompts.rs`; unset is `xbox`, the
title's own; `Play-VIctory.cmd` sets `auto`). `auto` shows the prompts of the device touched last:
keyboard or mouse, an Xbox pad, a PlayStation pad. The three others fix it.

How a glyph is found. A UI draw (indexed, R16, stride 16, input layout colour/word/xy; found by
the pipeline's input layout, cached per pipeline) is split in shapes by the element index in
byte 2 of each vertex's word (the constant buffer's element, byte 3 is 255 inside a shape and 0 on
its alpha fringe). The shape is tessellated once in a box of +-32768 whatever size the icon is
drawn at, so a hash of the vertices (colour, x, y, fringe flag) and the triangles (as ranks inside
the shape) is the same at every size: blake3, first eight bytes (`shape_hash`). Byte 1 of the word
changes with the size and is left out. 13 glyph shapes and 3 trigger outlines are in the tables
(A, B, X, Y, LB, RB, the letters L, R, T and the arrow of trigger and stick icons); the hashes are
in the code, the shapes are not kept. An icon is a white disc, a dark ring and a dark glyph at the
same constant-buffer offset: the glyph of the disc is the face button, a letter L or R inside a
trigger outline is LT or RT, inside a disc LS or RS, and LB and RB are a bumper outline and a
text glyph. `VICTORY_DUMP_UI=<folder>` (diagnostics builds) writes the shapes a run draws, to find
those of more controls.

What replaces them. A draw that has a glyph of ours (and the device is not an Xbox pad) is built
again: its own vertices, the glyph's triangles dropped, and the new ones appended, in a copy of
the vertex and index data in the list's scratch memory; the same pipeline, constants and blend
draw it. Made shapes are not copied from anyone: the PlayStation cross, circle, square and
triangle are bars, rings and strips (a ring is two loops of equal length, no triangulation), the
text of `L1`, `R1`, `L2`, `R2`, `L3`, `R3` and of the key caps is a 5x7 dot font of rectangles,
and a key cap is a rounded plate, a rim and the label of `keycaps()` (aspect by label length, up
to 2.5). The colours and the place come from the original glyph, so a faded prompt stays faded.
The code to make a shape is `prompts/shapes.rs`; the plan (which shapes go, which come) is
`prompts/plan.rs` and is tested without a card.

Device. `gameinput.rs` looks at the pads, the keys and the mouse buttons at every poll and
remembers what it saw (`Touch`): a button, a trigger past 0.3 or a stick past 0.5 that was not
there before is a touch of that pad; a key or mouse button not held before is the keyboard's (a
key wins a tie); holding and drift touch nothing. At the first look it takes the first pad's kind,
else the keyboard. The next frame's draw reads the device (`prompts::set_device`, an atomic).
A Sony pad is read as HID (`gameinput/ds4.rs`, Sony vendor id 0x054C): the DualShock 4 as before,
a DualSense and a DualSense Edge are new (report 0x01 on USB, 0x31 on Bluetooth), in the stand-in
slot XInput leaves free, so its buttons drive the title. Mouse buttons only switch the prompts;
they are not in the key table and are not sent to the title.

Measured (RTX 4070 SUPER, diagnostics build, 2026-11-27; the title ran at 3840x2160, frame
20-30 fps, so frames were 33-48 ms):
- `VICTORY_PROMPTS=keys`, the account screen, frames 135 to 160: the Y prompt is a key cap `F`
  and the A prompt a cap `ENTER` (faded as the title's A disc is), drawn by the title's own UI
  pipeline. 2.35 icons replaced a frame at 0.16 ms (the part this module takes, in that interval).
- Cost of the title's UI meshes with prompts on `xbox` (so none of this change's work): the menus
  (account screen and after) 5 to 9 draws and 300 to 4,000 indices a frame, 0.03 to 0.2 ms on the
  submitting thread (from the start of `prepare` to the end of the draw); the loading screens 15
  to 47 draws and 22,000 to 190,000 indices, 0.1 to 0.3 ms (one interval 1.7 ms in the run with
  `VICTORY_GPU_TIMING`, which also builds a text for every command). On the card, the UI pipeline
  took 0.09 to 0.10 ms a frame in the menus (3.7 commands, the longest 0.10 ms; at the 4K target).
  In the world the script reaches (some 4,400 draws a frame) the title drew no UI mesh at all,
  in two runs. So UI drawing is below 1% of a frame everywhere that was measured: it is not worth
  optimizing for fps. Not measured: a HUD in free play (the scripted run does not get there).
- The made PlayStation symbols and key caps, drawn to a picture by the unit test that writes
  them (`dump_made_shapes`, ignored): `<data dir>\issues\prompts-ps.png`.

Not done, not verified:
- The d-pad, Menu and View icons were not on any screen of the runs that collected shapes: they are
  not in the tables, so they stay the title's own on every device.
- The PlayStation prompts were not run in the game (one capture was asked for: it was `keys`);
  the symbols are checked by tests and the picture only.
- The DualSense decoding follows the documented report layout and was not tried on a pad here (a
  DualShock 4, PID 09CC, was connected and found by the reader).
- A key cap wider than the disc (`ENTER`, `SPACE`) grows to both sides and may touch the text
  beside it.
- `VICTORY_PROMPTS` is read once at start.

## The early list in the order the picture first drew with it (RTX 4070 SUPER, 2026-11-27)

`early-pipelines.txt` now has a line a pipeline, `key frame ms`: the title's frame and the time of
its first request in the last run that drew with it, written first drawn first (a line of the key
alone: a list from before, in no order). The workers take the early list, and the slow lane among
it, in that order (`VICTORY_PIPELINE_FIRST_USE=0`: the order the title creates them, as before);
inside one frame compute programs go first; those with no time known come last, as queued. Before,
the slow lane waited behind every quick early pipeline whatever it was for. `victory warm --used`
makes them in the same order.

Cold starts, the same early list (1,557 of 3,085 timed), the library and the translations removed,
diagnostics build, one run each (pso-cold copies; `VICTORY_PIPELINE_FIRST_USE=0` is the base, run
cold3 stopped at 150 s, the other, cold2, by capture.sh at 99 s for 3.5 fps under `MIN_FPS`):

| draws a frame dropped for a pipeline being made, log line each ~6 s from 56-59 s | | sum to 95 s | peak | below 1 a frame |
|---|---|---|---|---|
| first-use order | 50, 292, 337, 509, 49, 4.5 | 1,241 | 509 | 94 s |
| as before (FIFO) | 363, 1,196, 692, 452, 83, 1.0, then 0.6, 325 at 106 s | 2,787 | 1,196 | 90 s, then again over at 106 s |

fps at 60/90 s: 3.1-3.3 / 4.0 (order) against 3.5 / 7.9 (FIFO, 26 at 96 s then a 7,287-draw frame
at 3 fps). The two frame sets are not the same scene at the same moment (3 fps world), so these are
indicators, not a proof: the drop sum halves and the peak falls to a third, the time to under 1 a
frame does not move. Time to a lit picture was not read (the frames at 53-64 s are the opening's
own scene, bright in both). What bounds a cold start is the throughput (13-15 pipelines a
second, ~950 made by the world's first frame of the ~1,500 it needs): the order only puts the
right ~950 first; the other ~600 wait for the draws.

Warm start (library present, `made=0`, FIFO, run warm1, the seed of the times): the world's first
frames, 12 s long, dropped 249-338 draws a frame for a pipeline being made, 3 fps; the library
loads 11 pipelines a second (1,041 at 24 s, 2,389 at 150 s), so a warm start has a backlog too.
Not measured with the order on (it needs a third run on a list with times; not done).

`victory warm --used` on a cache with no translations (3,085 pipelines, 10 processes, driver cache
warm): 332 s (median 279 ms, p99 9.3 s). That is more than the cold start's loss (30-60 s of drops
and a backlog of 100 s while the title shows menus and plays), so the launcher does not run it.

## The merge of the NVIDIA-RT fork turned DLSS off in the launcher (RTX 4070 SUPER, 2026-11-27)

After the merge (4b2b47d) the start-cell scene went from p50 33.2 ms / p95 44.8 to 37.0 / 62.1 ms
with frames alternating 30 and 55 ms, and the diagnostics showed the submitting thread waiting 9.5
ms a frame for flights ("title memory read"). Both were consequences, not the cause. The cause is
a word whose meaning moved: `VICTORY_DLSS=1` was DLSS straight through NGX in our tree and is
Streamline's DLSS in the fork's (needs `sl.interposer.dll`, looked for in `VICTORY_STREAMLINE_DIR`,
by default `C:\dev\sdk\streamline-sdk-v2.14.16\bin\x64`). The merge kept NGX under
`VICTORY_DLSS=ngx` (`dlss::ngx_asked`, `fidelityfx_ngx`, `run.rs`) but `Play-VIctory.cmd` still
defaulted to `1`. On a PC without Streamline the log said `Streamline: no sl.interposer.dll ...;
DLSS and frame generation stay off, the title's own upscaling ... run`, the loader took the plain
image (`cache-pareto\images`, not `images/dlss-performance`) and the title's FSR ran at its own
size.

What the title's FSR cost, from the diagnostics runs of the same build (copies of title memory per
frame, from the `traffic` and frame lines): a 21 MB buffer the FSR passes write, made at the first
frame of the world (`large buffer copied to the host start=... len=21045760`), went to the card and
back in whole, 21 MB each way a frame: copying back 47.3 MB a frame against 23.2 before the merge,
sent up 46 MB in 82,000 ranges against 31 MB in 49,000. The CPU read of that buffer is what the
flights' landings were waited for (the 9.5 ms in one run, 0 to 1.7 ms in the others; the wait came
and went, the 6 to 7 ms did not).

The fix is the launcher's default: `VICTORY_DLSS=ngx`. `=1` keeps the Streamline meaning for those
who have its files. With it, a quick-diag run showed DLSS on again, the 21 MB buffer gone and
copying back at 23.6 MB a frame; the numbers of the final release run are the coordinator's. A run that says "Streamline: no sl.interposer.dll"
in its log is not a DLSS run, whatever the settings file says.

Not the cause, looked at on the way (all measured on the merged tree): the placed-copy cut
(`VICTORY_PLACED_ORDER`, `cut_for`) refuses 0.04 to 0.3 submissions a frame, always a 32-byte copy
into the title's ring followed by the fill that reads it in the same list, which cannot be cut
between; it is the same in both trees and not what the frame waits for in the steady state. The
fork's default-on switches (`VICTORY_FRESH_OPEN`, `VICTORY_QUEUE_*`, `VICTORY_MAPPED_BY_VIEWS`,
`VICTORY_RAW_VIEW_CLAMP`, `VICTORY_EXACT_NO_WAIT`, `VICTORY_POOL_SMALL`) were not turned off one by
one.

